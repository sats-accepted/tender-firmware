//! Spec 01, On-chain send flow: from a scanned address to a confirming send.

use core::fmt;

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline};

use crate::activity::Txid;
use crate::amount::{PositiveSats, Sats};
use crate::amount_entry::{self, LocalRate, Offer, Typed};
use crate::boundary::{Request, Ticket};
use crate::button::{Bar, Button, Shown};
use crate::frame::{Frame, WIDTH};
use crate::keyboard::Key;
use crate::layout::{BODY, Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, figure, text, title};
use crate::model::{Time, waiting};
use crate::pay::{NoSend, PayScreen, PayTap, SEND_SPINNER, SendFee, SentPayment, guard_elapsed};
use crate::pin::PinEpoch;
use crate::rate::{RateFreshness, sats_to_fiat};
use crate::spinner::Spinner;
use crate::style::{ACCENT, BAD, BODY_FONT, GOOD, KEY_FONT, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, wrap};

/// The rows of the longest address a send takes, 90 characters.
const ADDRESS_ROWS: usize = 3;
const TIERS_TOP: i32 = 191;
const TIER_HEIGHT: u32 = 44;
const TIER_GAP: i32 = 8;
const COLLAPSED_HEIGHT: u32 = 52;
const CUSTOM_BTN_HEIGHT: u32 = 36;
const CUSTOM_BTN_TIERS_Y: i32 = 347;
const CUSTOM_BTN_SINGLE_Y: i32 = 255;
const WARNING_TIERS_Y: i32 = 391;
const WARNING_SINGLE_Y: i32 = 303;
const LOADING_SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, 240);
const KEYPAD_TOP: i32 = 192;
const KEY_GAP: i32 = 6;
const KEY_HEIGHT: u32 = 48;
/// Maximum integer digits typed on the custom fee-rate keypad (`9999.999 sat/vB`).
const MAX_RATE_INT_DIGITS: usize = 4;
/// Maximum fractional digits typed on the custom fee-rate keypad (`1 sat/kvB` resolution).
const MAX_RATE_FRAC_DIGITS: usize = 3;

/// Fee rate in satoshis per 1,000 virtual bytes: at least 100 (0.1 sat/vB).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SatPerKvb(u64);

/// Warning threshold above which fee-bump confirmation highlights the rate in amber (25 sat/vB).
pub(crate) const HIGH_FEE_WARN: SatPerKvb = SatPerKvb(25_000);

/// Identifier of an on-chain send record in Tender (32 opaque bytes).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OnchainSendId(pub [u8; 32]);

impl SatPerKvb {
    pub const MIN: Self = Self(100);
    pub const SAT_PER_VB: u64 = 1_000;

    #[must_use]
    pub const fn new(sat_per_kvb: u64) -> Option<Self> {
        if sat_per_kvb < Self::MIN.0 {
            None
        } else {
            Some(Self(sat_per_kvb))
        }
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn is_sub_one(self) -> bool {
        self.0 < Self::SAT_PER_VB
    }
}

/// Exact sat/vB with no trailing zeros, matching `tender_core::fee_rate::SatPerKvb`.
impl fmt::Display for SatPerKvb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let whole = self.0 / Self::SAT_PER_VB;
        match self.0 % Self::SAT_PER_VB {
            0 => write!(f, "{whole} sat/vB"),
            mut thousandths => {
                let mut width = 3;
                while thousandths % 10 == 0 {
                    thousandths /= 10;
                    width -= 1;
                }
                write!(f, "{whole}.{thousandths:0width$} sat/vB")
            }
        }
    }
}

/// An exact quoted fee rate bound to a confirmation screen, carrying explicit consent when the
/// chosen rate is below the quoted medium estimate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuotedRate {
    pub below_estimate: bool,
    pub rate: SatPerKvb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeeTier {
    /// Next block (~10 minutes).
    Fast,
    /// Within 6 blocks (~1 hour).
    Normal,
    /// Within 144 blocks (~1 day).
    Slow,
}

impl FeeTier {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast ~10m",
            Self::Normal => "Normal ~1h",
            Self::Slow => "Slow ~1d",
        }
    }
}

/// Why an on-chain fee preflight returned no quote; every variant formats within 49 columns
/// (`SMALL_FONT` on 320 px).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoPreflight {
    BelowDust { limit: Sats },
    CloseUnresolved,
    DuplicateInFlight,
    NoSpendableCoin,
    NothingToSend,
    Offline,
    OverMaximum { max: Sats },
    SpliceUnlocked,
    Stale,
    Unavailable,
    Unusable,
    WrongNetwork,
}

impl NoPreflight {
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(
            self,
            Self::Offline | Self::SpliceUnlocked | Self::Unavailable | Self::Unusable
        )
    }

    fn short(self) -> String {
        match self {
            Self::BelowDust { limit } => format!("min {limit}"),
            Self::CloseUnresolved => "close still settling".to_owned(),
            Self::DuplicateInFlight => "duplicate in flight".to_owned(),
            Self::NoSpendableCoin => "no confirmed coins".to_owned(),
            Self::NothingToSend => "balance too low".to_owned(),
            Self::Offline => "LSP offline".to_owned(),
            Self::OverMaximum { max } if max.0 == 0 => "fee exceeds balance".to_owned(),
            Self::OverMaximum { max } => format!("max {max}"),
            Self::SpliceUnlocked => "prior change confirming".to_owned(),
            Self::Stale => "scan again".to_owned(),
            Self::Unavailable => "fee estimate failed".to_owned(),
            Self::Unusable => "channel not ready".to_owned(),
            Self::WrongNetwork => "wrong network".to_owned(),
        }
    }
}

fn custom_error_line(rate: SatPerKvb, err: NoPreflight) -> String {
    format!("{rate}: {}", err.short())
}

impl fmt::Display for NoPreflight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::BelowDust { limit } => write!(f, "Below dust limit ({limit})"),
            Self::CloseUnresolved => f.write_str("Channel close still settling"),
            Self::DuplicateInFlight => f.write_str("Already confirming; Send anyway pays twice."),
            Self::NoSpendableCoin => f.write_str("No confirmed coins to spend"),
            Self::NothingToSend => f.write_str("Balance too low for this fee"),
            Self::Offline => f.write_str("LSP offline; try again"),
            Self::OverMaximum { max } => write!(f, "Max {max} at this rate"),
            Self::SpliceUnlocked => f.write_str("Previous channel change confirming"),
            Self::Stale => f.write_str("Scan the address again"),
            Self::Unavailable => f.write_str("Could not estimate fee; try again"),
            Self::Unusable => f.write_str("Channel not ready; try again"),
            Self::WrongNetwork => f.write_str("Address is for another network"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TierOutcome {
    Available { amount: Sats, fee: Sats },
    Refused(NoPreflight),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TierQuote {
    pub below_estimate: bool,
    pub outcome: TierOutcome,
    pub over_limit: bool,
    pub rate: SatPerKvb,
}

/// Quotes for Slow, Normal, and Fast returned by Tender's `preflight_onchain_tiers`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TiersQuote {
    pub all_tiers_equal: bool,
    pub fast: TierQuote,
    pub limit: SatPerKvb,
    pub normal: TierQuote,
    pub slow: TierQuote,
}

impl TiersQuote {
    #[must_use]
    pub const fn quote(&self, tier: FeeTier) -> &TierQuote {
        match tier {
            FeeTier::Fast => &self.fast,
            FeeTier::Normal => &self.normal,
            FeeTier::Slow => &self.slow,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CustomQuote {
    pub amount: Sats,
    pub below_estimate: bool,
    pub estimate: SatPerKvb,
    pub fee: Sats,
    pub over_limit: bool,
    pub rate: SatPerKvb,
}

/// Bounded decimal sat/vB text typed on the custom fee-rate keypad (max `9999.999`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecimalRateEntry(String);

impl DecimalRateEntry {
    #[must_use]
    pub fn empty() -> Self {
        Self(String::new())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn press(&mut self, key: Key) {
        match key {
            Key::Backspace => {
                self.0.pop();
            }
            Key::Char('.') => {
                if !self.0.contains('.') {
                    if self.0.is_empty() {
                        self.0.push('0');
                    }
                    self.0.push('.');
                }
            }
            Key::Char(digit @ '0'..='9') => {
                if let Some((_, frac)) = self.0.split_once('.') {
                    if frac.len() < MAX_RATE_FRAC_DIGITS {
                        self.0.push(digit);
                    }
                } else if self.0 == "0" {
                    if digit != '0' {
                        self.0.clear();
                        self.0.push(digit);
                    }
                } else if self.0.len() < MAX_RATE_INT_DIGITS {
                    self.0.push(digit);
                }
            }
            Key::Char(_) | Key::Layer | Key::Shift | Key::Show | Key::Space => {}
        }
    }

    /// Parses the typed decimal into `SatPerKvb` when at least `0.1 sat/vB` (`100 sat/kvB`).
    #[must_use]
    pub fn sat_per_kvb(&self) -> Option<SatPerKvb> {
        let (whole_str, frac_str) = self.0.split_once('.').unwrap_or((&self.0, ""));
        if whole_str.is_empty() || frac_str.len() > MAX_RATE_FRAC_DIGITS {
            return None;
        }
        let whole: u64 = whole_str.parse().ok()?;
        let mut frac: u64 = if frac_str.is_empty() {
            0
        } else {
            frac_str.parse().ok()?
        };
        for _ in frac_str.len()..MAX_RATE_FRAC_DIGITS {
            frac = frac.checked_mul(10)?;
        }
        let total = whole
            .checked_mul(SatPerKvb::SAT_PER_VB)?
            .checked_add(frac)?;
        SatPerKvb::new(total)
    }
}

/// An on-chain destination, its address already checked against the wallet's network.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedOnchain {
    pub address: String,
    /// The amount the QR asks for.
    pub asked: Option<Sats>,
}

/// How much an on-chain send moves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainAmount {
    All,
    Exact(PositiveSats),
}

/// Whether a send may proceed beside an identical one that may still confirm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainDuplicate {
    Allow,
    Refuse,
}

/// Why an on-chain send's record reads as failed, with nothing able to confirm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainFailReason {
    CannotInitiateRbf,
    ChannelClosing,
    ContributionInvalid,
    CounterpartyAborted,
    FeeRateTooLow,
    Interrupted,
    LocallyCanceled,
    NegotiationError,
    PeerDisconnected,
    Refused,
    Unknown,
}

/// What one tap of `Pay` asks for, repeated or amended by a retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OnchainOrder {
    pub amount: OnchainAmount,
    pub duplicate: OnchainDuplicate,
    pub fee_rate: QuotedRate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfirmPreflight {
    Custom {
        prior_selected: FeeTier,
        prior_tiers: Box<TiersQuote>,
        quote: CustomQuote,
    },
    Loading {
        spinner: Spinner,
        started_at: Time,
        ticket: Ticket,
    },
    LoadingCustom {
        prior_selected: FeeTier,
        prior_tiers: Box<TiersQuote>,
        rate: SatPerKvb,
        spinner: Spinner,
        started_at: Time,
        ticket: Ticket,
    },
    Tiers {
        custom_error: Option<(SatPerKvb, NoPreflight)>,
        quotes: Box<TiersQuote>,
        selected: FeeTier,
    },
}

#[cfg(test)]
impl ConfirmPreflight {
    pub(crate) fn selected_rate(&self) -> Option<QuotedRate> {
        selected_rate(self)
    }
}

/// The on-chain send screens' state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Onchain {
    pub payee: ParsedOnchain,
    pub parse_ticket: Ticket,
    pub stage: OnchainStage,
}

/// The on-chain send screens (spec 01, On-chain send flow).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OnchainStage {
    Amount {
        typed: Option<Typed>,
    },
    Confirm {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        entered_at: Time,
        local: LocalRate,
        preflight: ConfirmPreflight,
        ready: bool,
    },
    CustomFee {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        entered: DecimalRateEntry,
        local: LocalRate,
        prior_selected: FeeTier,
        prior_tiers: Box<TiersQuote>,
    },
    Failed {
        entered_at: Time,
        failure: NoSend,
        local: LocalRate,
        order: OnchainOrder,
        ready: bool,
    },
    PreflightFailed {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        entered_at: Time,
        failure: NoPreflight,
        local: LocalRate,
        ready: bool,
    },
    Sending {
        entered_at: Time,
        local: LocalRate,
        order: OnchainOrder,
        ready: bool,
        spinner: Spinner,
        ticket: Ticket,
    },
    Sent {
        amount: Option<Sats>,
        fee: SendFee,
        txid: Txid,
    },
}

/// The screen a parsed on-chain destination opens: `Confirm` (with preflight) if it asks for an
/// amount, else `Amount`.
pub(crate) fn opened(
    payee: ParsedOnchain,
    parse_ticket: Ticket,
    local: LocalRate,
    now: Time,
    next_ticket: Ticket,
) -> Option<(PayScreen, Option<Request>)> {
    let (stage, request) = match payee.asked {
        None => (OnchainStage::Amount { typed: None }, None),
        Some(asked) => {
            let amount = OnchainAmount::Exact(PositiveSats::new(asked)?);
            let (stage, request) = start_preflight_tiers(
                amount,
                OnchainDuplicate::Refuse,
                local,
                parse_ticket,
                now,
                next_ticket,
            );
            (stage, Some(request))
        }
    };
    Some((
        PayScreen::Onchain(Box::new(Onchain {
            payee,
            parse_ticket,
            stage,
        })),
        request,
    ))
}

fn start_preflight_tiers(
    amount: OnchainAmount,
    duplicate: OnchainDuplicate,
    local: LocalRate,
    parse_ticket: Ticket,
    now: Time,
    ticket: Ticket,
) -> (OnchainStage, Request) {
    let stage = OnchainStage::Confirm {
        amount,
        duplicate,
        entered_at: now,
        local,
        preflight: ConfirmPreflight::Loading {
            spinner: Spinner::at(now),
            started_at: now,
            ticket,
        },
        ready: false,
    };
    let request = Request::PreflightOnchainTiers {
        amount,
        duplicate,
        epoch: PinEpoch::default(),
        parse_ticket,
        ticket,
    };
    (stage, request)
}

/// The button a failed send offers beside `Back`, if any.
const fn retry_button(failure: NoSend) -> Option<Button> {
    match failure {
        NoSend::DuplicateInFlight => Some(Button::SendAnyway),
        NoSend::RateBelowEstimate { .. } => Some(Button::RefreshFees),
        failure => {
            if failure.retryable() {
                Some(Button::TryAgain)
            } else {
                None
            }
        }
    }
}

/// The button a failed preflight offers beside `Back`, if any.
const fn preflight_retry_button(failure: NoPreflight) -> Option<Button> {
    match failure {
        NoPreflight::DuplicateInFlight => Some(Button::SendAnyway),
        other if other.retryable() => Some(Button::TryAgain),
        _ => None,
    }
}

/// The quoted rate ready to send from `preflight`, if selectable and available.
const fn selected_rate(preflight: &ConfirmPreflight) -> Option<QuotedRate> {
    match preflight {
        ConfirmPreflight::Custom { quote, .. } => Some(QuotedRate {
            below_estimate: quote.below_estimate,
            rate: quote.rate,
        }),
        ConfirmPreflight::Loading { .. } | ConfirmPreflight::LoadingCustom { .. } => None,
        ConfirmPreflight::Tiers {
            quotes, selected, ..
        } => {
            let tier = quotes.quote(*selected);
            match tier.outcome {
                TierOutcome::Available { .. } => Some(QuotedRate {
                    below_estimate: tier.below_estimate,
                    rate: tier.rate,
                }),
                TierOutcome::Refused(_) => None,
            }
        }
    }
}

const fn tier_rect(index: i32) -> Rectangle {
    Rectangle::new(
        Point::new(
            MARGIN,
            TIERS_TOP + index * (TIER_HEIGHT.cast_signed() + TIER_GAP),
        ),
        Size::new(LINE, TIER_HEIGHT),
    )
}

const fn full_secondary_rect(y: i32) -> Rectangle {
    Rectangle::new(Point::new(MARGIN, y), Size::new(LINE, CUSTOM_BTN_HEIGHT))
}

const fn split_secondary_rects(y: i32) -> (Rectangle, Rectangle) {
    let half = (LINE - MARGIN.unsigned_abs()) / 2;
    let left = Rectangle::new(Point::new(MARGIN, y), Size::new(half, CUSTOM_BTN_HEIGHT));
    let right = Rectangle::new(
        Point::new(MARGIN + LINE.cast_signed() - half.cast_signed(), y),
        Size::new(half, CUSTOM_BTN_HEIGHT),
    );
    (left, right)
}

const fn custom_key_rect(row: i32, col: i32) -> Rectangle {
    let gap = KEY_GAP;
    let width = (LINE - 2 * gap.unsigned_abs()) / 3;
    let x = MARGIN + col * (width.cast_signed() + gap);
    let w = if col == 2 {
        (MARGIN + LINE.cast_signed() - x).unsigned_abs()
    } else {
        width
    };
    let y = KEYPAD_TOP + row * (KEY_HEIGHT.cast_signed() + gap);
    Rectangle::new(Point::new(x, y), Size::new(w, KEY_HEIGHT))
}

fn custom_keys() -> [(Key, Rectangle); 12] {
    [
        (Key::Char('1'), custom_key_rect(0, 0)),
        (Key::Char('2'), custom_key_rect(0, 1)),
        (Key::Char('3'), custom_key_rect(0, 2)),
        (Key::Char('4'), custom_key_rect(1, 0)),
        (Key::Char('5'), custom_key_rect(1, 1)),
        (Key::Char('6'), custom_key_rect(1, 2)),
        (Key::Char('7'), custom_key_rect(2, 0)),
        (Key::Char('8'), custom_key_rect(2, 1)),
        (Key::Char('9'), custom_key_rect(2, 2)),
        (Key::Char('.'), custom_key_rect(3, 0)),
        (Key::Char('0'), custom_key_rect(3, 1)),
        (Key::Backspace, custom_key_rect(3, 2)),
    ]
}

fn custom_key_live(entered: &DecimalRateEntry, key: Key) -> bool {
    let mut trial = entered.clone();
    trial.press(key);
    trial != *entered
}

impl Onchain {
    pub(crate) fn bar(&self) -> Bar {
        match &self.stage {
            OnchainStage::Amount { typed } => Bar::Three(
                Shown::Live(Button::Back),
                Shown::Live(Button::SendAll),
                if typed.is_some() {
                    Shown::Live(Button::Next)
                } else {
                    Shown::Muted(Button::Next)
                },
            ),
            OnchainStage::Confirm {
                preflight, ready, ..
            } => Bar::Two(
                Shown::Live(Button::Cancel),
                if *ready && selected_rate(preflight).is_some() {
                    Shown::Live(Button::Pay)
                } else {
                    Shown::Muted(Button::Pay)
                },
            ),
            OnchainStage::CustomFee { entered, .. } => Bar::Two(
                Shown::Live(Button::Back),
                if entered.sat_per_kvb().is_some() {
                    Shown::Live(Button::Next)
                } else {
                    Shown::Muted(Button::Next)
                },
            ),
            OnchainStage::Failed { failure, ready, .. } => match retry_button(*failure) {
                None => Bar::one(Button::Back),
                Some(retry) => Bar::Two(
                    Shown::Live(Button::Back),
                    if *ready {
                        Shown::Live(retry)
                    } else {
                        Shown::Muted(retry)
                    },
                ),
            },
            OnchainStage::PreflightFailed { failure, ready, .. } => {
                match preflight_retry_button(*failure) {
                    None => Bar::one(Button::Back),
                    Some(retry) => Bar::Two(
                        Shown::Live(Button::Back),
                        if *ready {
                            Shown::Live(retry)
                        } else {
                            Shown::Muted(retry)
                        },
                    ),
                }
            }
            OnchainStage::Sending { ready, .. } => Bar::One(if *ready {
                Shown::Live(Button::Back)
            } else {
                Shown::Muted(Button::Back)
            }),
            OnchainStage::Sent { .. } => Bar::one(Button::Back),
        }
    }

    #[inline(never)]
    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match &self.stage {
            OnchainStage::Amount { typed } => amount_entry::at(*typed, point).map(Target::Key),
            OnchainStage::Confirm { preflight, .. } => match preflight {
                ConfirmPreflight::Custom { .. } => {
                    let (left, right) = split_secondary_rects(CUSTOM_BTN_SINGLE_Y);
                    if left.contains(point) {
                        Some(Target::Button(Button::Speeds))
                    } else if right.contains(point) {
                        Some(Target::Button(Button::CustomFee))
                    } else {
                        None
                    }
                }
                ConfirmPreflight::Loading { .. } | ConfirmPreflight::LoadingCustom { .. } => None,
                ConfirmPreflight::Tiers { quotes, .. } => {
                    if quotes.all_tiers_equal {
                        full_secondary_rect(CUSTOM_BTN_SINGLE_Y)
                            .contains(point)
                            .then_some(Target::Button(Button::CustomFee))
                    } else {
                        let tiers = [(0, FeeTier::Slow), (1, FeeTier::Normal), (2, FeeTier::Fast)];
                        tiers
                            .into_iter()
                            .find_map(|(i, tier)| {
                                tier_rect(i)
                                    .contains(point)
                                    .then_some(Target::FeeTier(tier))
                            })
                            .or_else(|| {
                                full_secondary_rect(CUSTOM_BTN_TIERS_Y)
                                    .contains(point)
                                    .then_some(Target::Button(Button::CustomFee))
                            })
                    }
                }
            },
            OnchainStage::CustomFee { entered, .. } => {
                custom_keys().into_iter().find_map(|(key, area)| {
                    (area.contains(point) && custom_key_live(entered, key))
                        .then_some(Target::Key(key))
                })
            }
            OnchainStage::Failed { .. }
            | OnchainStage::PreflightFailed { .. }
            | OnchainStage::Sending { .. }
            | OnchainStage::Sent { .. } => None,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match &mut self.stage {
            OnchainStage::Confirm {
                preflight:
                    ConfirmPreflight::Loading { spinner, .. }
                    | ConfirmPreflight::LoadingCustom { spinner, .. },
                ..
            } => Some((LOADING_SPINNER, spinner)),
            OnchainStage::Sending { spinner, .. } => Some((SEND_SPINNER, spinner)),
            OnchainStage::Amount { .. }
            | OnchainStage::Confirm { .. }
            | OnchainStage::CustomFee { .. }
            | OnchainStage::Failed { .. }
            | OnchainStage::PreflightFailed { .. }
            | OnchainStage::Sent { .. } => None,
        }
    }

    pub(crate) fn same_shown(&self, other: &Self) -> bool {
        match (&self.stage, &other.stage) {
            (OnchainStage::Amount { typed: left }, OnchainStage::Amount { typed: right }) => {
                left == right && self.payee == other.payee
            }
            (
                OnchainStage::Confirm {
                    amount: left_amount,
                    duplicate: left_dup,
                    local: left_local,
                    preflight: left_pre,
                    ready: left_ready,
                    ..
                },
                OnchainStage::Confirm {
                    amount: right_amount,
                    duplicate: right_dup,
                    local: right_local,
                    preflight: right_pre,
                    ready: right_ready,
                    ..
                },
            ) => {
                left_amount == right_amount
                    && left_dup == right_dup
                    && left_local == right_local
                    && left_pre == right_pre
                    && left_ready == right_ready
                    && self.payee == other.payee
            }
            (
                OnchainStage::CustomFee {
                    entered: left_entered,
                    prior_tiers: left_tiers,
                    ..
                },
                OnchainStage::CustomFee {
                    entered: right_entered,
                    prior_tiers: right_tiers,
                    ..
                },
            ) => left_entered == right_entered && left_tiers.normal.rate == right_tiers.normal.rate,
            (
                OnchainStage::Failed {
                    failure: left_failure,
                    ready: left_ready,
                    ..
                },
                OnchainStage::Failed {
                    failure: right_failure,
                    ready: right_ready,
                    ..
                },
            ) => left_failure == right_failure && left_ready == right_ready,
            (
                OnchainStage::PreflightFailed {
                    failure: left_failure,
                    ready: left_ready,
                    ..
                },
                OnchainStage::PreflightFailed {
                    failure: right_failure,
                    ready: right_ready,
                    ..
                },
            ) => left_failure == right_failure && left_ready == right_ready,
            (
                OnchainStage::Sending {
                    order: left_order,
                    ready: left_ready,
                    spinner: left_spinner,
                    ..
                },
                OnchainStage::Sending {
                    order: right_order,
                    ready: right_ready,
                    spinner: right_spinner,
                    ..
                },
            ) => {
                left_order.amount == right_order.amount
                    && left_ready == right_ready
                    && left_spinner == right_spinner
            }
            (left @ OnchainStage::Sent { .. }, right @ OnchainStage::Sent { .. }) => left == right,
            _ => false,
        }
    }

    /// Applies a tiered preflight answer matching the active loading ticket.
    #[inline(never)]
    pub(crate) fn preflight_tiers_answered(
        mut self: Box<Self>,
        outcome: Result<Box<TiersQuote>, NoPreflight>,
        ticket: Ticket,
        now: Time,
    ) -> PayScreen {
        if let OnchainStage::Confirm {
            amount,
            duplicate,
            local,
            preflight: ConfirmPreflight::Loading { ticket: asked, .. },
            ..
        } = &self.stage
            && ticket == *asked
        {
            let amount = *amount;
            let duplicate = *duplicate;
            let local = *local;
            self.stage = match outcome {
                Ok(quotes) => OnchainStage::Confirm {
                    amount,
                    duplicate,
                    entered_at: now,
                    local,
                    preflight: ConfirmPreflight::Tiers {
                        custom_error: None,
                        quotes,
                        selected: FeeTier::Normal,
                    },
                    ready: false,
                },
                Err(failure) => OnchainStage::PreflightFailed {
                    amount,
                    duplicate,
                    entered_at: now,
                    failure,
                    local,
                    ready: false,
                },
            };
        }
        PayScreen::Onchain(self)
    }

    /// Applies a custom preflight answer matching the active loading ticket.
    #[inline(never)]
    pub(crate) fn preflight_custom_answered(
        mut self: Box<Self>,
        outcome: Result<CustomQuote, NoPreflight>,
        ticket: Ticket,
        now: Time,
    ) -> PayScreen {
        let matches = matches!(
            self.stage,
            OnchainStage::Confirm {
                preflight: ConfirmPreflight::LoadingCustom { ticket: asked, .. },
                ..
            } if ticket == asked
        );
        if matches {
            let prev = core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
            if let OnchainStage::Confirm {
                amount,
                duplicate,
                local,
                preflight:
                    ConfirmPreflight::LoadingCustom {
                        prior_selected,
                        prior_tiers,
                        rate,
                        ..
                    },
                ..
            } = prev
            {
                self.stage = match outcome {
                    Ok(quote) => OnchainStage::Confirm {
                        amount,
                        duplicate,
                        entered_at: now,
                        local,
                        preflight: ConfirmPreflight::Custom {
                            prior_selected,
                            prior_tiers,
                            quote,
                        },
                        ready: false,
                    },
                    Err(failure @ NoPreflight::DuplicateInFlight) => {
                        OnchainStage::PreflightFailed {
                            amount,
                            duplicate,
                            entered_at: now,
                            failure,
                            local,
                            ready: false,
                        }
                    }
                    Err(failure) => OnchainStage::Confirm {
                        amount,
                        duplicate,
                        entered_at: now,
                        local,
                        preflight: ConfirmPreflight::Tiers {
                            custom_error: Some((rate, failure)),
                            quotes: prior_tiers,
                            selected: prior_selected,
                        },
                        ready: false,
                    },
                };
            }
        }
        PayScreen::Onchain(self)
    }

    /// The screen once the send carrying `ticket` ends in `outcome`; any other answer is stale.
    pub(crate) fn sent(
        mut self: Box<Self>,
        outcome: Result<SentPayment, NoSend>,
        ticket: Ticket,
        now: Time,
    ) -> PayScreen {
        if let OnchainStage::Sending {
            local,
            order,
            ticket: asked,
            ..
        } = self.stage
            && ticket == asked
        {
            let failed = |failure| OnchainStage::Failed {
                entered_at: now,
                failure,
                local,
                order,
                ready: false,
            };
            self.stage = match outcome {
                Err(failure) => failed(failure),
                Ok(SentPayment::Bolt11 { .. }) => failed(NoSend::Unknown),
                Ok(SentPayment::OnChain { amount, fee, txid }) => {
                    OnchainStage::Sent { amount, fee, txid }
                }
            };
        }
        PayScreen::Onchain(self)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles preflight timeout transitions and per-stage guard/spinner ticks"
    )]
    pub(crate) fn ticked(mut self: Box<Self>, now: Time) -> PayScreen {
        let timed_out_loading = matches!(
            self.stage,
            OnchainStage::Confirm {
                preflight: ConfirmPreflight::Loading { started_at, .. },
                ..
            } if !waiting(started_at, now)
        );
        if timed_out_loading {
            let prev = core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
            if let OnchainStage::Confirm {
                amount,
                duplicate,
                local,
                ..
            } = prev
            {
                self.stage = OnchainStage::PreflightFailed {
                    amount,
                    duplicate,
                    entered_at: now,
                    failure: NoPreflight::Unavailable,
                    local: local.aged(now),
                    ready: false,
                };
            }
            return PayScreen::Onchain(self);
        }
        let timed_out_custom = matches!(
            self.stage,
            OnchainStage::Confirm {
                preflight: ConfirmPreflight::LoadingCustom { started_at, .. },
                ..
            } if !waiting(started_at, now)
        );
        if timed_out_custom {
            let prev = core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
            if let OnchainStage::Confirm {
                amount,
                duplicate,
                local,
                preflight:
                    ConfirmPreflight::LoadingCustom {
                        prior_selected,
                        prior_tiers,
                        rate,
                        ..
                    },
                ..
            } = prev
            {
                self.stage = OnchainStage::Confirm {
                    amount,
                    duplicate,
                    entered_at: now,
                    local: local.aged(now),
                    preflight: ConfirmPreflight::Tiers {
                        custom_error: Some((rate, NoPreflight::Unavailable)),
                        quotes: prior_tiers,
                        selected: prior_selected,
                    },
                    ready: false,
                };
            }
            return PayScreen::Onchain(self);
        }
        match &mut self.stage {
            OnchainStage::Amount { .. } | OnchainStage::Sent { .. } => {}
            OnchainStage::Confirm {
                entered_at,
                local,
                preflight,
                ready,
                ..
            } => {
                *local = local.aged(now);
                *ready = guard_elapsed(*entered_at, now);
                if let ConfirmPreflight::Loading { spinner, .. }
                | ConfirmPreflight::LoadingCustom { spinner, .. } = preflight
                {
                    *spinner = Spinner::at(now);
                }
            }
            OnchainStage::CustomFee { local, .. } => {
                *local = local.aged(now);
            }
            OnchainStage::Failed {
                entered_at,
                local,
                ready,
                ..
            }
            | OnchainStage::PreflightFailed {
                entered_at,
                local,
                ready,
                ..
            } => {
                *local = local.aged(now);
                *ready = guard_elapsed(*entered_at, now);
            }
            OnchainStage::Sending {
                entered_at,
                local,
                ready,
                spinner,
                ..
            } => {
                *local = local.aged(now);
                *ready = guard_elapsed(*entered_at, now);
                *spinner = Spinner::at(now);
            }
        }
        PayScreen::Onchain(self)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "dispatches taps across Amount, Confirm, CustomFee, PreflightFailed, Failed, and Sending"
    )]
    #[inline(never)]
    pub(crate) fn tapped(
        mut self: Box<Self>,
        target: Target,
        local_now: LocalRate,
        now: Time,
        next_ticket: Ticket,
    ) -> PayTap {
        match (target, &self.stage) {
            (
                Target::Button(Button::Back),
                OnchainStage::Amount { .. }
                | OnchainStage::Failed { .. }
                | OnchainStage::PreflightFailed { .. }
                | OnchainStage::Sent { .. },
            )
            | (Target::Button(Button::Cancel), OnchainStage::Confirm { .. }) => {
                return PayTap::Back;
            }
            (
                Target::Button(Button::Back),
                OnchainStage::Sending {
                    entered_at, ready, ..
                },
            ) if *ready && guard_elapsed(*entered_at, now) => return PayTap::Back,
            (Target::Key(key), OnchainStage::Amount { typed }) => {
                self.stage = OnchainStage::Amount {
                    typed: amount_entry::pressed(*typed, key),
                };
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (Target::Button(Button::Next), OnchainStage::Amount { typed: Some(typed) }) => {
                let amount = OnchainAmount::Exact(PositiveSats::from(*typed));
                let (stage, request) = start_preflight_tiers(
                    amount,
                    OnchainDuplicate::Refuse,
                    local_now,
                    self.parse_ticket,
                    now,
                    next_ticket,
                );
                self.stage = stage;
                return PayTap::Stay(PayScreen::Onchain(self), Some(request));
            }
            (Target::Button(Button::SendAll), OnchainStage::Amount { .. }) => {
                let (stage, request) = start_preflight_tiers(
                    OnchainAmount::All,
                    OnchainDuplicate::Refuse,
                    local_now,
                    self.parse_ticket,
                    now,
                    next_ticket,
                );
                self.stage = stage;
                return PayTap::Stay(PayScreen::Onchain(self), Some(request));
            }
            (
                Target::FeeTier(tier),
                OnchainStage::Confirm {
                    preflight: ConfirmPreflight::Tiers { selected, .. },
                    ..
                },
            ) => {
                let changed = *selected != tier;
                if let OnchainStage::Confirm {
                    entered_at,
                    preflight:
                        ConfirmPreflight::Tiers {
                            custom_error,
                            quotes,
                            selected,
                        },
                    ready,
                    ..
                } = &mut self.stage
                {
                    *selected = tier;
                    *custom_error = None;
                    if changed || quotes.quote(tier).over_limit {
                        *entered_at = now;
                        *ready = false;
                    }
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (
                Target::Button(Button::CustomFee),
                OnchainStage::Confirm {
                    preflight: ConfirmPreflight::Tiers { .. } | ConfirmPreflight::Custom { .. },
                    ..
                },
            ) => {
                let prev =
                    core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
                if let OnchainStage::Confirm {
                    amount,
                    duplicate,
                    local,
                    preflight,
                    ..
                } = prev
                {
                    let (prior_selected, prior_tiers) = match preflight {
                        ConfirmPreflight::Tiers {
                            quotes, selected, ..
                        } => (selected, quotes),
                        ConfirmPreflight::Custom {
                            prior_selected,
                            prior_tiers,
                            ..
                        } => (prior_selected, prior_tiers),
                        ConfirmPreflight::Loading { .. }
                        | ConfirmPreflight::LoadingCustom { .. } => {
                            return PayTap::Stay(PayScreen::Onchain(self), None);
                        }
                    };
                    self.stage = OnchainStage::CustomFee {
                        amount,
                        duplicate,
                        entered: DecimalRateEntry::empty(),
                        local,
                        prior_selected,
                        prior_tiers,
                    };
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (
                Target::Button(Button::Speeds),
                OnchainStage::Confirm {
                    preflight: ConfirmPreflight::Custom { .. },
                    ..
                },
            ) => {
                let prev =
                    core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
                if let OnchainStage::Confirm {
                    amount,
                    duplicate,
                    local,
                    preflight:
                        ConfirmPreflight::Custom {
                            prior_selected,
                            prior_tiers,
                            ..
                        },
                    ..
                } = prev
                {
                    self.stage = OnchainStage::Confirm {
                        amount,
                        duplicate,
                        entered_at: now,
                        local,
                        preflight: ConfirmPreflight::Tiers {
                            custom_error: None,
                            quotes: prior_tiers,
                            selected: prior_selected,
                        },
                        ready: false,
                    };
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (Target::Key(key), OnchainStage::CustomFee { .. }) => {
                if let OnchainStage::CustomFee { entered, .. } = &mut self.stage {
                    entered.press(key);
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (Target::Button(Button::Back), OnchainStage::CustomFee { .. }) => {
                let prev =
                    core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
                if let OnchainStage::CustomFee {
                    amount,
                    duplicate,
                    local,
                    prior_selected,
                    prior_tiers,
                    ..
                } = prev
                {
                    self.stage = OnchainStage::Confirm {
                        amount,
                        duplicate,
                        entered_at: now,
                        local,
                        preflight: ConfirmPreflight::Tiers {
                            custom_error: None,
                            quotes: prior_tiers,
                            selected: prior_selected,
                        },
                        ready: false,
                    };
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (Target::Button(Button::Next), OnchainStage::CustomFee { entered, .. })
                if entered.sat_per_kvb().is_some() =>
            {
                let Some(rate) = entered.sat_per_kvb() else {
                    return PayTap::Stay(PayScreen::Onchain(self), None);
                };
                let prev =
                    core::mem::replace(&mut self.stage, OnchainStage::Amount { typed: None });
                if let OnchainStage::CustomFee {
                    amount,
                    duplicate,
                    local,
                    prior_selected,
                    prior_tiers,
                    ..
                } = prev
                {
                    self.stage = OnchainStage::Confirm {
                        amount,
                        duplicate,
                        entered_at: now,
                        local,
                        preflight: ConfirmPreflight::LoadingCustom {
                            prior_selected,
                            prior_tiers,
                            rate,
                            spinner: Spinner::at(now),
                            started_at: now,
                            ticket: next_ticket,
                        },
                        ready: false,
                    };
                    let request = Request::PreflightOnchainCustom {
                        amount,
                        duplicate,
                        epoch: PinEpoch::default(),
                        parse_ticket: self.parse_ticket,
                        rate,
                        ticket: next_ticket,
                    };
                    return PayTap::Stay(PayScreen::Onchain(self), Some(request));
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (
                Target::Button(Button::Pay),
                OnchainStage::Confirm {
                    amount,
                    duplicate,
                    entered_at,
                    local,
                    preflight,
                    ready,
                },
            ) if *ready && guard_elapsed(*entered_at, now) => {
                if let Some(fee_rate) = selected_rate(preflight) {
                    let order = OnchainOrder {
                        amount: *amount,
                        duplicate: *duplicate,
                        fee_rate,
                    };
                    let local = *local;
                    return self.begin_send(order, local, now, next_ticket);
                }
                return PayTap::Stay(PayScreen::Onchain(self), None);
            }
            (
                Target::Button(button),
                OnchainStage::PreflightFailed {
                    amount,
                    duplicate,
                    entered_at,
                    failure,
                    ready,
                    ..
                },
            ) if *ready
                && guard_elapsed(*entered_at, now)
                && preflight_retry_button(*failure) == Some(button) =>
            {
                let next_dup = if button == Button::SendAnyway {
                    OnchainDuplicate::Allow
                } else {
                    *duplicate
                };
                let (stage, request) = start_preflight_tiers(
                    *amount,
                    next_dup,
                    local_now,
                    self.parse_ticket,
                    now,
                    next_ticket,
                );
                self.stage = stage;
                return PayTap::Stay(PayScreen::Onchain(self), Some(request));
            }
            (
                Target::Button(button),
                OnchainStage::Failed {
                    entered_at,
                    failure,
                    order,
                    ready,
                    ..
                },
            ) if *ready
                && guard_elapsed(*entered_at, now)
                && retry_button(*failure) == Some(button) =>
            {
                if button == Button::RefreshFees {
                    let (stage, request) = start_preflight_tiers(
                        order.amount,
                        order.duplicate,
                        local_now,
                        self.parse_ticket,
                        now,
                        next_ticket,
                    );
                    self.stage = stage;
                    return PayTap::Stay(PayScreen::Onchain(self), Some(request));
                }
                let next_order = if button == Button::SendAnyway {
                    OnchainOrder {
                        duplicate: OnchainDuplicate::Allow,
                        ..*order
                    }
                } else {
                    *order
                };
                return self.begin_send(next_order, local_now, now, next_ticket);
            }
            _ => {}
        }
        PayTap::Stay(PayScreen::Onchain(self), None)
    }

    fn begin_send(
        mut self: Box<Self>,
        order: OnchainOrder,
        local: LocalRate,
        now: Time,
        ticket: Ticket,
    ) -> PayTap {
        self.stage = OnchainStage::Sending {
            entered_at: now,
            local,
            order,
            ready: false,
            spinner: Spinner::at(now),
            ticket,
        };
        let request = Request::SendOnchain {
            amount: order.amount,
            duplicate: order.duplicate,
            epoch: PinEpoch::default(),
            fee_rate: order.fee_rate,
            parse_ticket: self.parse_ticket,
            ticket,
        };
        PayTap::Stay(PayScreen::Onchain(self), Some(request))
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match &self.stage {
            OnchainStage::Amount { typed } => {
                amount_entry::draw_with_subtitle(*typed, Some(&self.payee.address), frame);
            }
            OnchainStage::Confirm {
                amount,
                duplicate,
                local,
                preflight,
                ..
            } => draw_confirm(
                &self.payee.address,
                *amount,
                *duplicate,
                *local,
                preflight,
                frame,
            ),
            OnchainStage::CustomFee {
                entered,
                prior_tiers,
                ..
            } => draw_custom_fee(entered, prior_tiers.normal.rate, frame),
            OnchainStage::Failed { failure, .. } => {
                let heading = match failure {
                    NoSend::DuplicateInFlight => "Duplicate send",
                    NoSend::RateBelowEstimate { .. } => "Fees went up",
                    _ => "Payment failed",
                };
                body.failure(heading, &failure.to_string(), frame);
            }
            OnchainStage::PreflightFailed { failure, .. } => {
                let heading = if *failure == NoPreflight::DuplicateInFlight {
                    "Duplicate send"
                } else {
                    "Could not estimate fee"
                };
                body.failure(heading, &failure.to_string(), frame);
            }
            OnchainStage::Sending { order, spinner, .. } => {
                title("Sending", WAIT, frame);
                let _ = draw_amount(order.amount, BODY + 40, frame);
                spinner.draw(SEND_SPINNER, frame);
            }
            OnchainStage::Sent { amount, fee, txid } => {
                title("Sent on chain", GOOD, frame);
                let headline =
                    amount.map_or_else(|| "Amount unknown".to_owned(), |a| a.to_string());
                let font = figure(&headline, TEXT, BODY + 40, frame);
                let mut y = BODY + 40 + font.character_size.height.cast_signed() + 16;
                for line in [
                    fee.to_string(),
                    short_txid(*txid),
                    "Confirming on chain".to_owned(),
                ] {
                    text(&line, BODY_FONT, MUTED, y, frame);
                    y += LINE_HEIGHT;
                }
                body.paragraph(
                    "New channel liquidity waits until confirmed.",
                    MUTED,
                    y + 8,
                    frame,
                );
            }
        }
    }
}

#[inline(never)]
fn draw_confirm(
    address: &str,
    amount: OnchainAmount,
    duplicate: OnchainDuplicate,
    local: LocalRate,
    preflight: &ConfirmPreflight,
    frame: &mut Frame,
) {
    if duplicate == OnchainDuplicate::Allow {
        title("Send again on chain", WAIT, frame);
    } else {
        title("Pay on chain", TEXT, frame);
    }
    let mut y = SUBTITLE;
    for line in wrap(address, columns(BODY_FONT, LINE), ADDRESS_ROWS) {
        text(&line, BODY_FONT, TEXT, y, frame);
        y += LINE_HEIGHT;
    }
    let arriving = match (amount, preflight) {
        (
            OnchainAmount::All,
            ConfirmPreflight::Tiers {
                quotes, selected, ..
            },
        ) => match quotes.quote(*selected).outcome {
            TierOutcome::Available { amount, .. } => Some(amount),
            TierOutcome::Refused(_) => None,
        },
        (OnchainAmount::All, ConfirmPreflight::Custom { quote, .. }) => Some(quote.amount),
        _ => None,
    };
    let headline = match (amount, arriving) {
        (OnchainAmount::All, Some(sats)) => format!("~{sats}"),
        (OnchainAmount::All, None) => "All available".to_owned(),
        (OnchainAmount::Exact(sats), _) => sats.to_string(),
    };
    let _ = figure(&headline, TEXT, y + 12, frame);
    match preflight {
        ConfirmPreflight::Custom {
            prior_tiers, quote, ..
        } => draw_custom_quote(*quote, prior_tiers.limit, local, frame),
        ConfirmPreflight::Loading { spinner, .. }
        | ConfirmPreflight::LoadingCustom { spinner, .. } => {
            spinner.draw(LOADING_SPINNER, frame);
            frame.draw_text(
                "Estimating fees...",
                BODY_FONT,
                MUTED,
                Point::new(WIDTH.cast_signed() / 2, 280),
                Alignment::Center,
                Baseline::Top,
            );
        }
        ConfirmPreflight::Tiers {
            custom_error,
            quotes,
            selected,
        } => {
            if quotes.all_tiers_equal {
                draw_collapsed_tier(quotes, local, *custom_error, frame);
            } else {
                draw_three_tiers(quotes, *selected, local, *custom_error, frame);
            }
        }
    }
}

pub(crate) fn fee_fiat_suffix(fee: Sats, local: LocalRate) -> Option<String> {
    let LocalRate::Offered(Offer {
        currency,
        freshness,
        quote,
    }) = local
    else {
        return None;
    };
    if freshness != RateFreshness::Fresh {
        return None;
    }
    sats_to_fiat(fee, quote, currency).map(|approx| approx.to_string())
}

fn draw_box(area: Rectangle, color: embedded_graphics::pixelcolor::Rgb565, frame: &mut Frame) {
    let outline = PrimitiveStyleBuilder::new()
        .stroke_color(color)
        .stroke_width(1)
        .stroke_alignment(StrokeAlignment::Inside)
        .build();
    let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(4))
        .into_styled(outline)
        .draw(frame);
}

fn draw_secondary_button(area: Rectangle, label: &str, frame: &mut Frame) {
    draw_box(area, MUTED, frame);
    frame.draw_text(
        label,
        BODY_FONT,
        TEXT,
        area.center(),
        Alignment::Center,
        Baseline::Middle,
    );
}

#[inline(never)]
fn draw_three_tiers(
    quotes: &TiersQuote,
    selected: FeeTier,
    local: LocalRate,
    custom_error: Option<(SatPerKvb, NoPreflight)>,
    frame: &mut Frame,
) {
    let rows = [
        (0, FeeTier::Slow, quotes.slow),
        (1, FeeTier::Normal, quotes.normal),
        (2, FeeTier::Fast, quotes.fast),
    ];
    for (index, tier, quote) in rows {
        let area = tier_rect(index);
        let active = tier == selected;
        draw_box(area, if active { ACCENT } else { MUTED }, frame);
        let left_x = area.top_left.x + 8;
        let right_x = area.top_left.x + area.size.width.cast_signed() - 8;
        let top_y = area.top_left.y + 6;
        let bot_y = area.top_left.y + 24;
        let label_color = if active { TEXT } else { MUTED };
        frame.draw_text(
            tier.label(),
            BODY_FONT,
            label_color,
            Point::new(left_x, top_y),
            Alignment::Left,
            Baseline::Top,
        );
        let right_top = match quote.outcome {
            TierOutcome::Available { fee, .. } => format!("~{fee}"),
            TierOutcome::Refused(_) => "Unavailable".to_owned(),
        };
        let right_color = match quote.outcome {
            TierOutcome::Available { .. } if quote.over_limit => WAIT,
            TierOutcome::Available { .. } => label_color,
            TierOutcome::Refused(_) => BAD,
        };
        frame.draw_text(
            &right_top,
            BODY_FONT,
            right_color,
            Point::new(right_x, top_y),
            Alignment::Right,
            Baseline::Top,
        );
        frame.draw_text(
            &quote.rate.to_string(),
            SMALL_FONT,
            MUTED,
            Point::new(left_x, bot_y),
            Alignment::Left,
            Baseline::Top,
        );
        if let TierOutcome::Available { fee, .. } = quote.outcome
            && let Some(fiat) = fee_fiat_suffix(fee, local)
        {
            frame.draw_text(
                &fiat,
                SMALL_FONT,
                MUTED,
                Point::new(right_x, bot_y),
                Alignment::Right,
                Baseline::Top,
            );
        }
    }
    draw_secondary_button(full_secondary_rect(CUSTOM_BTN_TIERS_Y), "Custom", frame);
    let chosen = quotes.quote(selected);
    let tier_warning = if let TierOutcome::Refused(err) = chosen.outcome {
        Some((err.to_string(), BAD))
    } else if chosen.over_limit && chosen.below_estimate {
        Some((
            format!("High fee (over {}); below est.", quotes.limit),
            WAIT,
        ))
    } else if chosen.over_limit {
        Some((format!("High fee (over {} cap)", quotes.limit), WAIT))
    } else if chosen.below_estimate {
        Some(("Below est.; incoming liquidity waits.".to_owned(), WAIT))
    } else if chosen.rate.is_sub_one() {
        Some((
            "Under 1 sat/vB; incoming liquidity waits.".to_owned(),
            MUTED,
        ))
    } else {
        None
    };
    let custom_line = custom_error.map(|(rate, err)| custom_error_line(rate, err));
    match (tier_warning, custom_line) {
        (Some((tier_line, color)), Some(err_line)) => {
            text(&tier_line, SMALL_FONT, color, WARNING_TIERS_Y - 4, frame);
            text(&err_line, SMALL_FONT, BAD, WARNING_TIERS_Y + 12, frame);
        }
        (Some((tier_line, color)), None) => {
            text(&tier_line, SMALL_FONT, color, WARNING_TIERS_Y, frame);
        }
        (None, Some(err_line)) => {
            text(&err_line, SMALL_FONT, BAD, WARNING_TIERS_Y, frame);
        }
        (None, None) => {}
    }
}

#[inline(never)]
fn draw_collapsed_tier(
    quotes: &TiersQuote,
    local: LocalRate,
    custom_error: Option<(SatPerKvb, NoPreflight)>,
    frame: &mut Frame,
) {
    let quote = quotes.normal;
    let area = Rectangle::new(
        Point::new(MARGIN, TIERS_TOP),
        Size::new(LINE, COLLAPSED_HEIGHT),
    );
    draw_box(area, ACCENT, frame);
    let left_x = area.top_left.x + 8;
    let right_x = area.top_left.x + area.size.width.cast_signed() - 8;
    let top_y = area.top_left.y + 8;
    let bot_y = area.top_left.y + 28;
    match quote.outcome {
        TierOutcome::Available { fee, .. } => {
            frame.draw_text(
                &format!("Est. fee: {fee}"),
                BODY_FONT,
                if quote.over_limit { WAIT } else { TEXT },
                Point::new(left_x, top_y),
                Alignment::Left,
                Baseline::Top,
            );
            if let Some(fiat) = fee_fiat_suffix(fee, local) {
                frame.draw_text(
                    &fiat,
                    SMALL_FONT,
                    MUTED,
                    Point::new(right_x, top_y + 2),
                    Alignment::Right,
                    Baseline::Top,
                );
            }
        }
        TierOutcome::Refused(_) => {
            frame.draw_text(
                "Fee unavailable",
                BODY_FONT,
                BAD,
                Point::new(left_x, top_y),
                Alignment::Left,
                Baseline::Top,
            );
        }
    }
    frame.draw_text(
        &quote.rate.to_string(),
        SMALL_FONT,
        MUTED,
        Point::new(left_x, bot_y),
        Alignment::Left,
        Baseline::Top,
    );
    draw_secondary_button(full_secondary_rect(CUSTOM_BTN_SINGLE_Y), "Custom", frame);
    let mut y = WARNING_SINGLE_Y;
    if let TierOutcome::Refused(err) = quote.outcome {
        text(&err.to_string(), SMALL_FONT, BAD, y, frame);
        y += 16;
    }
    if quote.over_limit {
        text(
            &format!("High fee (over {} cap)", quotes.limit),
            SMALL_FONT,
            WAIT,
            y,
            frame,
        );
        y += 16;
    }
    if quote.rate.is_sub_one() {
        text(
            "Under 1 sat/vB; incoming liquidity waits.",
            SMALL_FONT,
            MUTED,
            y,
            frame,
        );
        y += 16;
    }
    if let Some((rate, err)) = custom_error {
        text(&custom_error_line(rate, err), SMALL_FONT, BAD, y, frame);
    }
}

#[inline(never)]
fn draw_custom_quote(quote: CustomQuote, limit: SatPerKvb, local: LocalRate, frame: &mut Frame) {
    let area = Rectangle::new(
        Point::new(MARGIN, TIERS_TOP),
        Size::new(LINE, COLLAPSED_HEIGHT),
    );
    draw_box(area, ACCENT, frame);
    let left_x = area.top_left.x + 8;
    let right_x = area.top_left.x + area.size.width.cast_signed() - 8;
    let top_y = area.top_left.y + 8;
    let bot_y = area.top_left.y + 28;
    frame.draw_text(
        &format!("Est. fee: {}", quote.fee),
        BODY_FONT,
        if quote.over_limit { WAIT } else { TEXT },
        Point::new(left_x, top_y),
        Alignment::Left,
        Baseline::Top,
    );
    if let Some(fiat) = fee_fiat_suffix(quote.fee, local) {
        frame.draw_text(
            &fiat,
            SMALL_FONT,
            MUTED,
            Point::new(right_x, top_y + 2),
            Alignment::Right,
            Baseline::Top,
        );
    }
    frame.draw_text(
        &format!("Custom, {}", quote.rate),
        SMALL_FONT,
        MUTED,
        Point::new(left_x, bot_y),
        Alignment::Left,
        Baseline::Top,
    );
    let (left, right) = split_secondary_rects(CUSTOM_BTN_SINGLE_Y);
    draw_secondary_button(left, "Speeds", frame);
    draw_secondary_button(right, "Custom", frame);
    let mut y = WARNING_SINGLE_Y;
    if quote.over_limit {
        text(
            &format!("High fee (over {limit} cap)"),
            SMALL_FONT,
            WAIT,
            y,
            frame,
        );
        y += 16;
    }
    if quote.below_estimate {
        text(
            &format!("Below est. ({}); liquidity waits.", quote.estimate),
            SMALL_FONT,
            WAIT,
            y,
            frame,
        );
        y += 16;
    }
    if quote.rate.is_sub_one() {
        text(
            "Under 1 sat/vB; incoming liquidity waits.",
            SMALL_FONT,
            MUTED,
            y,
            frame,
        );
    }
}

pub(crate) fn rate_key_at(entered: &DecimalRateEntry, point: Point) -> Option<Target> {
    custom_keys().into_iter().find_map(|(key, area)| {
        (area.contains(point) && custom_key_live(entered, key)).then_some(Target::Key(key))
    })
}

pub(crate) fn draw_rate_keypad(entered: &DecimalRateEntry, frame: &mut Frame) {
    for (key, area) in custom_keys() {
        draw_box(area, MUTED, frame);
        let mut glyph = [0; 4];
        let (label, font) = match key {
            Key::Backspace | Key::Layer | Key::Shift | Key::Show | Key::Space => ("del", BODY_FONT),
            Key::Char(ch) => (&*ch.encode_utf8(&mut glyph), KEY_FONT),
        };
        let key_color = if custom_key_live(entered, key) {
            TEXT
        } else {
            MUTED
        };
        frame.draw_text(
            label,
            font,
            key_color,
            area.center(),
            Alignment::Center,
            Baseline::Middle,
        );
    }
}

#[inline(never)]
fn draw_custom_fee(entered: &DecimalRateEntry, normal_rate: SatPerKvb, frame: &mut Frame) {
    title("Custom fee rate", TEXT, frame);
    let (headline, color) = if entered.is_empty() {
        ("0.1+ sat/vB".to_owned(), MUTED)
    } else {
        (format!("{} sat/vB", entered.as_str()), TEXT)
    };
    let _ = figure(&headline, color, 92, frame);
    text(
        &format!("Normal: {normal_rate}  (min 0.1)"),
        SMALL_FONT,
        MUTED,
        148,
        frame,
    );
    draw_rate_keypad(entered, frame);
}

/// The amount's headline at `top`, returning the next free row beneath it.
fn draw_amount(amount: OnchainAmount, top: i32, frame: &mut Frame) -> i32 {
    let headline = match amount {
        OnchainAmount::All => "All available".to_owned(),
        OnchainAmount::Exact(sats) => sats.to_string(),
    };
    let font = figure(&headline, TEXT, top, frame);
    top + font.character_size.height.cast_signed() + 16
}

/// The first and last four hex digits of `txid`, in the reversed order explorers show.
fn short_txid(Txid(mut bytes): Txid) -> String {
    bytes.reverse();
    let [a, b, .., y, z] = bytes;
    format!("Txid {a:02x}{b:02x}...{y:02x}{z:02x}")
}

#[cfg(test)]
mod tests {
    use crate::pin::PinEpoch;
    use core::time::Duration;

    use super::*;
    use crate::amount::Msat;
    use crate::boundary::Answer;
    use crate::keyboard::Key;
    use crate::pay::{CONFIRM_GUARD, CameraFail, NoParse, ParsedDestination};

    const T0: Time = Time(Duration::from_secs(1_765_000_000));
    const LATER: Time = Time(Duration::from_secs(1_765_000_001));

    fn payee(asked: Option<u64>) -> ParsedOnchain {
        ParsedOnchain {
            address: "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg".to_owned(),
            asked: asked.map(Sats),
        }
    }

    fn parsed(asked: Option<u64>) -> (PayScreen, Option<Request>) {
        let parsing = PayScreen::Parsing {
            asked: T0,
            origin: crate::pay::ParseOrigin::Camera,
            spinner: Spinner::at(T0),
            ticket: Ticket(1),
        };
        parsing.answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::OnChain(payee(asked))),
                ticket: Ticket(1),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(2),
        )
    }

    fn screen(stage: OnchainStage) -> PayScreen {
        PayScreen::Onchain(Box::new(Onchain {
            payee: payee(None),
            parse_ticket: Ticket(1),
            stage,
        }))
    }

    fn tap(screen: PayScreen, button: Button, at: Time) -> (PayScreen, Option<Request>) {
        match screen.tapped(Target::Button(button), LocalRate::Unwanted, at, Ticket(5)) {
            PayTap::Back => panic!("{button:?} went back"),
            PayTap::Stay(screen, request) => (screen, request),
        }
    }

    fn stage(screen: &PayScreen) -> &OnchainStage {
        match screen {
            PayScreen::Onchain(onchain) => &onchain.stage,
            other => panic!("{other:?}"),
        }
    }

    fn kvb(raw: u64) -> SatPerKvb {
        SatPerKvb::new(raw).expect("valid sat/kvB")
    }

    fn sats(amount: u64) -> PositiveSats {
        PositiveSats::new(Sats(amount)).expect("positive amount")
    }

    fn sample_tiers() -> Box<TiersQuote> {
        let tier = |rate, fee, below_estimate| TierQuote {
            below_estimate,
            outcome: TierOutcome::Available {
                amount: Sats(49_640),
                fee: Sats(fee),
            },
            over_limit: false,
            rate: kvb(rate),
        };
        Box::new(TiersQuote {
            all_tiers_equal: false,
            fast: tier(5_000, 900, false),
            limit: kvb(25_000),
            normal: tier(2_000, 360, false),
            slow: tier(1_000, 180, true),
        })
    }

    fn confirm_quoted(amount: OnchainAmount, at: Time) -> OnchainStage {
        OnchainStage::Confirm {
            amount,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: at,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Tiers {
                custom_error: None,
                quotes: sample_tiers(),
                selected: FeeTier::Normal,
            },
            ready: false,
        }
    }

    fn request(order: OnchainOrder) -> Request {
        Request::SendOnchain {
            amount: order.amount,
            duplicate: order.duplicate,
            epoch: PinEpoch::default(),
            fee_rate: order.fee_rate,
            parse_ticket: Ticket(1),
            ticket: Ticket(5),
        }
    }

    fn plain_order() -> OnchainOrder {
        OnchainOrder {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            fee_rate: QuotedRate {
                below_estimate: false,
                rate: kvb(2_000),
            },
        }
    }

    #[test]
    fn a_bare_address_takes_a_typed_amount_or_everything_to_confirm() {
        let (amount, asked) = parsed(None);
        assert_eq!(asked, None);
        assert_eq!(stage(&amount), &OnchainStage::Amount { typed: None });
        assert_eq!(
            amount.bar(),
            Bar::Three(
                Shown::Live(Button::Back),
                Shown::Live(Button::SendAll),
                Shown::Muted(Button::Next)
            )
        );

        let (all, asked) = tap(amount.clone(), Button::SendAll, T0);
        assert_eq!(
            asked,
            Some(Request::PreflightOnchainTiers {
                amount: OnchainAmount::All,
                duplicate: OnchainDuplicate::Refuse,
                epoch: PinEpoch::default(),
                parse_ticket: Ticket(1),
                ticket: Ticket(5),
            })
        );
        assert!(matches!(
            stage(&all),
            OnchainStage::Confirm {
                amount: OnchainAmount::All,
                preflight: ConfirmPreflight::Loading {
                    ticket: Ticket(5),
                    ..
                },
                ..
            }
        ));

        let PayTap::Stay(typed, None) = amount.tapped(
            Target::Key(Key::Char('7')),
            LocalRate::Unwanted,
            T0,
            Ticket(5),
        ) else {
            panic!("a key stays and asks nothing");
        };
        let (exact, asked) = tap(typed, Button::Next, T0);
        assert_eq!(
            asked,
            Some(Request::PreflightOnchainTiers {
                amount: OnchainAmount::Exact(sats(7)),
                duplicate: OnchainDuplicate::Refuse,
                epoch: PinEpoch::default(),
                parse_ticket: Ticket(1),
                ticket: Ticket(5),
            })
        );
        assert!(matches!(
            stage(&exact),
            OnchainStage::Confirm {
                amount: OnchainAmount::Exact(_),
                preflight: ConfirmPreflight::Loading { .. },
                ..
            }
        ));
    }

    #[test]
    fn a_qr_amount_opens_confirm_and_a_zero_one_is_refused() {
        let (fixed, asked) = parsed(Some(2_000_000_000));
        assert_eq!(
            asked,
            Some(Request::PreflightOnchainTiers {
                amount: OnchainAmount::Exact(sats(2_000_000_000)),
                duplicate: OnchainDuplicate::Refuse,
                epoch: PinEpoch::default(),
                parse_ticket: Ticket(1),
                ticket: Ticket(2),
            })
        );
        assert!(matches!(
            stage(&fixed),
            OnchainStage::Confirm {
                amount: OnchainAmount::Exact(_),
                preflight: ConfirmPreflight::Loading {
                    ticket: Ticket(2),
                    ..
                },
                ..
            }
        ));
        assert_eq!(
            parsed(Some(0)).0,
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::ZeroAmount)
            }
        );
    }

    #[test]
    fn pay_waits_out_the_guard_and_sends_at_the_quoted_rate_refusing_duplicates() {
        let confirming = screen(confirm_quoted(OnchainAmount::All, T0));
        let (early, asked) = tap(confirming, Button::Pay, T0);
        assert_eq!(asked, None);

        let (sending, asked) = tap(early.ticked(LATER), Button::Pay, LATER);
        assert_eq!(asked, Some(request(plain_order())));
        assert!(matches!(
            stage(&sending),
            OnchainStage::Sending {
                ready: false,
                ticket: Ticket(5),
                ..
            }
        ));
        assert!(matches!(
            sending.clone().tapped(
                Target::Button(Button::Back),
                LocalRate::Unwanted,
                LATER,
                Ticket(6)
            ),
            PayTap::Stay(_, None)
        ));
        let later = Time(LATER.0 + CONFIRM_GUARD);
        assert_eq!(
            sending.ticked(later).tapped(
                Target::Button(Button::Back),
                LocalRate::Unwanted,
                later,
                Ticket(6)
            ),
            PayTap::Back
        );
    }

    #[test]
    fn only_the_sends_own_answer_ends_it() {
        let (sending, _) = tap(
            screen(confirm_quoted(OnchainAmount::All, T0)).ticked(LATER),
            Button::Pay,
            LATER,
        );
        let answer = |ticket, outcome| Answer::Sent { outcome, ticket };
        let paid = SentPayment::OnChain {
            amount: Some(Sats(9)),
            fee: SendFee::Unknown,
            txid: Txid([1; 32]),
        };
        let (stale, _) = sending.clone().answered(
            answer(Ticket(4), Ok(paid)),
            LocalRate::Unwanted,
            LATER,
            Ticket(6),
        );
        assert_eq!(stale, sending);

        let (sent, _) = sending.clone().answered(
            answer(Ticket(5), Ok(paid)),
            LocalRate::Unwanted,
            LATER,
            Ticket(6),
        );
        assert_eq!(
            stage(&sent),
            &OnchainStage::Sent {
                amount: Some(Sats(9)),
                fee: SendFee::Unknown,
                txid: Txid([1; 32]),
            }
        );
        assert!(!sent.same_shown(&sending));

        let lightning = SentPayment::Bolt11 {
            amount: Msat(1),
            fee: SendFee::Unknown,
        };
        let (mismatched, _) = sending.answered(
            answer(Ticket(5), Ok(lightning)),
            LocalRate::Unwanted,
            LATER,
            Ticket(6),
        );
        assert!(matches!(
            stage(&mismatched),
            OnchainStage::Failed {
                failure: NoSend::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn each_failure_offers_only_its_own_retry_which_keeps_the_rest_of_the_order() {
        let order = plain_order();
        let cases = [
            (
                NoSend::DuplicateInFlight,
                order,
                Button::SendAnyway,
                request(OnchainOrder {
                    duplicate: OnchainDuplicate::Allow,
                    ..order
                }),
            ),
            (
                NoSend::RateBelowEstimate {
                    estimate: kvb(50_000),
                },
                order,
                Button::RefreshFees,
                Request::PreflightOnchainTiers {
                    amount: order.amount,
                    duplicate: order.duplicate,
                    epoch: PinEpoch::default(),
                    parse_ticket: Ticket(1),
                    ticket: Ticket(5),
                },
            ),
            (NoSend::LspOffline, order, Button::TryAgain, request(order)),
        ];
        for (failure, order, button, expected_req) in cases {
            let failed = screen(OnchainStage::Failed {
                entered_at: T0,
                failure,
                local: LocalRate::Unwanted,
                order,
                ready: false,
            });
            assert_eq!(
                failed.bar(),
                Bar::Two(Shown::Live(Button::Back), Shown::Muted(button))
            );
            assert_eq!(tap(failed.clone(), button, T0).1, None, "{failure:?}");
            let ready = failed.ticked(LATER);
            assert_eq!(
                tap(ready.clone(), Button::Pay, LATER).1,
                None,
                "{failure:?}"
            );
            assert_eq!(
                tap(ready, button, LATER).1,
                Some(expected_req),
                "{failure:?}"
            );
        }
        let terminal = screen(OnchainStage::Failed {
            entered_at: T0,
            failure: NoSend::OnchainConflicted,
            local: LocalRate::Unwanted,
            order,
            ready: true,
        });
        assert_eq!(terminal.bar(), Bar::one(Button::Back));
    }

    #[test]
    fn preflight_duplicate_offers_send_anyway_which_re_preflights_not_sends() {
        let (loading, _) = parsed(Some(50_000));
        let (dup, _) = loading.answered(
            Answer::OnchainTiersPreflight {
                outcome: Err(NoPreflight::DuplicateInFlight),
                ticket: Ticket(2),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(3),
        );
        assert!(matches!(
            stage(&dup),
            OnchainStage::PreflightFailed {
                failure: NoPreflight::DuplicateInFlight,
                ready: false,
                ..
            }
        ));
        let (retried, asked) = tap(dup.ticked(LATER), Button::SendAnyway, LATER);
        assert_eq!(
            asked,
            Some(Request::PreflightOnchainTiers {
                amount: OnchainAmount::Exact(sats(50_000)),
                duplicate: OnchainDuplicate::Allow,
                epoch: PinEpoch::default(),
                parse_ticket: Ticket(1),
                ticket: Ticket(5),
            })
        );
        assert!(matches!(
            stage(&retried),
            OnchainStage::Confirm {
                duplicate: OnchainDuplicate::Allow,
                preflight: ConfirmPreflight::Loading { .. },
                ..
            }
        ));
    }

    #[test]
    fn custom_preflight_failure_restores_prior_tier_and_resets_guard() {
        let confirming =
            screen(confirm_quoted(OnchainAmount::Exact(sats(50_000)), T0)).ticked(LATER);
        let PayTap::Stay(slow_selected, None) = confirming.tapped(
            Target::FeeTier(FeeTier::Slow),
            LocalRate::Unwanted,
            LATER,
            Ticket(5),
        ) else {
            panic!("selecting Slow stays");
        };
        let (custom_screen, None) = tap(slow_selected, Button::CustomFee, LATER) else {
            panic!("CustomFee opens keypad");
        };
        let PayTap::Stay(typed, None) = custom_screen.tapped(
            Target::Key(Key::Char('9')),
            LocalRate::Unwanted,
            LATER,
            Ticket(5),
        ) else {
            panic!("typing stays");
        };
        let (loading_custom, asked) = tap(typed, Button::Next, LATER);
        assert!(matches!(
            asked,
            Some(Request::PreflightOnchainCustom { .. })
        ));
        let (restored, _) = loading_custom.answered(
            Answer::OnchainCustomPreflight {
                outcome: Err(NoPreflight::OverMaximum { max: Sats(40_000) }),
                ticket: Ticket(5),
            },
            LocalRate::Unwanted,
            LATER,
            Ticket(6),
        );
        assert!(matches!(
            stage(&restored),
            OnchainStage::Confirm {
                ready: false,
                preflight: ConfirmPreflight::Tiers {
                    custom_error: Some((rate, NoPreflight::OverMaximum { max: Sats(40_000) })),
                    selected: FeeTier::Slow,
                    ..
                },
                ..
            } if *rate == kvb(9_000)
        ));
    }

    #[test]
    fn a_txid_is_cut_from_its_reversed_bytes() {
        let mut bytes = [0; 32];
        bytes[0] = 0x12;
        bytes[1] = 0x34;
        bytes[31] = 0xab;
        bytes[30] = 0xcd;
        assert_eq!(short_txid(Txid(bytes)), "Txid abcd...3412");
    }

    #[test]
    fn sat_per_kvb_enforces_floor_and_formats_exact_without_trailing_zeros() {
        assert_eq!(SatPerKvb::new(0), None);
        assert_eq!(SatPerKvb::new(99), None);
        let min = SatPerKvb::new(100).unwrap();
        assert_eq!(min.get(), 100);
        assert!(min.is_sub_one());
        assert_eq!(min.to_string(), "0.1 sat/vB");
        assert_eq!(SatPerKvb::new(250).unwrap().to_string(), "0.25 sat/vB");
        assert_eq!(SatPerKvb::new(1_000).unwrap().to_string(), "1 sat/vB");
        assert!(!SatPerKvb::new(1_000).unwrap().is_sub_one());
        assert_eq!(SatPerKvb::new(1_012).unwrap().to_string(), "1.012 sat/vB");
        assert_eq!(SatPerKvb::new(25_000).unwrap().to_string(), "25 sat/vB");
    }

    #[test]
    fn decimal_rate_entry_bounds_and_parses_sub_one_to_max() {
        let type_str = |input: &str| {
            let mut entry = DecimalRateEntry::empty();
            for ch in input.chars() {
                entry.press(Key::Char(ch));
            }
            entry
        };
        assert_eq!(type_str("").sat_per_kvb(), None);
        assert_eq!(type_str("0").sat_per_kvb(), None);
        assert_eq!(type_str("00").as_str(), "0");
        assert_eq!(type_str("0.").as_str(), "0.");
        assert_eq!(type_str("0.").sat_per_kvb(), None);
        assert_eq!(type_str("0.09").sat_per_kvb(), None);
        assert_eq!(type_str("0.099").sat_per_kvb(), None);
        assert_eq!(type_str(".1").as_str(), "0.1");
        assert_eq!(type_str(".1").sat_per_kvb(), SatPerKvb::new(100));
        assert_eq!(type_str("0.25").sat_per_kvb(), SatPerKvb::new(250));
        assert_eq!(type_str("0.1259").as_str(), "0.125");
        assert_eq!(type_str("1.2.3").as_str(), "1.23");
        assert_eq!(type_str("12345").as_str(), "1234");
        assert_eq!(
            type_str("9999.999").sat_per_kvb(),
            SatPerKvb::new(9_999_999)
        );
        let mut entry = type_str("1.2");
        entry.press(Key::Backspace);
        assert_eq!(entry.as_str(), "1.");
        assert_eq!(entry.sat_per_kvb(), SatPerKvb::new(1_000));
        entry.press(Key::Backspace);
        assert_eq!(entry.as_str(), "1");
        entry.press(Key::Backspace);
        assert!(entry.is_empty());
    }

    #[test]
    fn tiers_quote_returns_matching_tier() {
        let make = |below_estimate, kvb| TierQuote {
            below_estimate,
            outcome: TierOutcome::Available {
                amount: Sats(10_000),
                fee: Sats(kvb),
            },
            over_limit: false,
            rate: SatPerKvb::new(kvb).unwrap(),
        };
        let quotes = TiersQuote {
            all_tiers_equal: false,
            fast: make(false, 4_000),
            limit: SatPerKvb::new(25_000).unwrap(),
            normal: make(false, 1_500),
            slow: make(true, 500),
        };
        assert_eq!(quotes.quote(FeeTier::Fast).rate.get(), 4_000);
        assert_eq!(quotes.quote(FeeTier::Normal).rate.get(), 1_500);
        assert_eq!(quotes.quote(FeeTier::Slow).rate.get(), 500);
        assert_eq!(
            SatPerKvb::MIN.get(),
            tender_core::fee_rate::SatPerKvb::MIN.get()
        );
    }

    #[test]
    fn every_no_preflight_copy_is_ascii_and_fits_small_font_line() {
        let max_cols = columns(crate::style::SMALL_FONT, LINE);
        let cases = [
            NoPreflight::BelowDust {
                limit: Sats(u64::MAX),
            },
            NoPreflight::CloseUnresolved,
            NoPreflight::DuplicateInFlight,
            NoPreflight::NoSpendableCoin,
            NoPreflight::NothingToSend,
            NoPreflight::Offline,
            NoPreflight::OverMaximum {
                max: Sats(u64::MAX),
            },
            NoPreflight::SpliceUnlocked,
            NoPreflight::Stale,
            NoPreflight::Unavailable,
            NoPreflight::Unusable,
            NoPreflight::WrongNetwork,
        ];
        for failure in cases {
            let text = failure.to_string();
            assert!(text.is_ascii(), "non-ASCII copy: {text}");
            assert!(
                text.len() <= max_cols,
                "{failure:?} copy {text:?} is {} chars, max {max_cols}",
                text.len()
            );
            let bounded = match failure {
                NoPreflight::BelowDust { .. } => NoPreflight::BelowDust {
                    limit: Sats(2_100_000_000_000_000),
                },
                NoPreflight::OverMaximum { .. } => NoPreflight::OverMaximum {
                    max: Sats(2_100_000_000_000_000),
                },
                other => other,
            };
            let custom = custom_error_line(kvb(9_999_999), bounded);
            assert!(custom.is_ascii(), "non-ASCII custom copy: {custom}");
            assert!(
                custom.len() <= max_cols,
                "{failure:?} custom copy {custom:?} is {} chars, max {max_cols}",
                custom.len()
            );
        }
        for warning in [
            format!("High fee (over {}); below est.", kvb(9_999_999)),
            format!("High fee (over {} cap)", kvb(9_999_999)),
            format!("Below est. ({}); liquidity waits.", kvb(9_999_999)),
            "Below est.; incoming liquidity waits.".to_owned(),
            "Under 1 sat/vB; incoming liquidity waits.".to_owned(),
        ] {
            assert!(warning.is_ascii(), "non-ASCII warning: {warning}");
            assert!(
                warning.len() <= max_cols,
                "warning {warning:?} is {} chars, max {max_cols}",
                warning.len()
            );
        }
        assert!(NoPreflight::Offline.retryable());
        assert!(NoPreflight::SpliceUnlocked.retryable());
        assert!(NoPreflight::Unavailable.retryable());
        assert!(NoPreflight::Unusable.retryable());
        assert!(!NoPreflight::DuplicateInFlight.retryable());
        assert!(!NoPreflight::BelowDust { limit: Sats(294) }.retryable());
    }

    #[test]
    fn tiers_preflight_times_out_to_preflight_failed() {
        let asking = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Loading {
                spinner: Spinner::at(T0),
                started_at: T0,
                ticket: Ticket(9),
            },
            ready: false,
        });
        let still = asking.ticked(Time(T0.0 + Duration::from_secs(14)));
        assert!(matches!(
            stage(&still),
            OnchainStage::Confirm {
                preflight: ConfirmPreflight::Loading { .. },
                ..
            }
        ));
        let timed_out = still.ticked(Time(T0.0 + Duration::from_secs(15)));
        assert!(matches!(
            stage(&timed_out),
            OnchainStage::PreflightFailed {
                failure: NoPreflight::Unavailable,
                ready: false,
                ..
            }
        ));
    }

    #[test]
    fn custom_preflight_times_out_to_inline_tiers_error() {
        let asking = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::LoadingCustom {
                prior_selected: FeeTier::Normal,
                prior_tiers: sample_tiers(),
                rate: kvb(500),
                spinner: Spinner::at(T0),
                started_at: T0,
                ticket: Ticket(9),
            },
            ready: false,
        });
        let timed_out = asking.ticked(Time(T0.0 + Duration::from_secs(15)));
        assert!(matches!(
            stage(&timed_out),
            OnchainStage::Confirm {
                preflight: ConfirmPreflight::Tiers {
                    custom_error: Some((rate, NoPreflight::Unavailable)),
                    ..
                },
                ready: false,
                ..
            } if *rate == kvb(500)
        ));
    }

    #[test]
    fn stale_preflight_answers_are_ignored() {
        let asking = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Loading {
                spinner: Spinner::at(T0),
                started_at: T0,
                ticket: Ticket(9),
            },
            ready: false,
        });
        let (ignored, asked) = asking.clone().answered(
            Answer::OnchainTiersPreflight {
                outcome: Err(NoPreflight::Offline),
                ticket: Ticket(8),
            },
            LocalRate::Unwanted,
            LATER,
            Ticket(10),
        );
        assert_eq!(ignored, asking);
        assert_eq!(asked, None);
    }

    #[test]
    fn slow_and_low_custom_submit_below_estimate_and_reset_guard() {
        let confirming = screen(confirm_quoted(OnchainAmount::All, T0)).ticked(LATER);
        let PayTap::Stay(slow, asked) = confirming.tapped(
            Target::FeeTier(FeeTier::Slow),
            LocalRate::Unwanted,
            LATER,
            Ticket(5),
        ) else {
            panic!("tier tap went back");
        };
        assert_eq!(asked, None);
        let (still_slow, asked) = tap(slow, Button::Pay, LATER);
        assert_eq!(asked, None);
        let after = Time(LATER.0 + CONFIRM_GUARD);
        let (_, asked) = tap(still_slow.ticked(after), Button::Pay, after);
        assert_eq!(
            asked,
            Some(request(OnchainOrder {
                amount: OnchainAmount::All,
                duplicate: OnchainDuplicate::Refuse,
                fee_rate: QuotedRate {
                    below_estimate: true,
                    rate: kvb(1_000),
                },
            }))
        );

        let mut over_tiers = sample_tiers();
        over_tiers.normal.over_limit = true;
        let over_cap = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Tiers {
                custom_error: None,
                quotes: over_tiers,
                selected: FeeTier::Normal,
            },
            ready: false,
        });
        let (early, asked) = tap(over_cap, Button::Pay, T0);
        assert_eq!(asked, None);
        let (_, asked) = tap(early.ticked(LATER), Button::Pay, LATER);
        assert!(matches!(asked, Some(Request::SendOnchain { .. })));

        let custom = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Custom {
                prior_selected: FeeTier::Normal,
                prior_tiers: sample_tiers(),
                quote: CustomQuote {
                    amount: Sats(49_964),
                    below_estimate: true,
                    estimate: kvb(2_000),
                    fee: Sats(36),
                    over_limit: false,
                    rate: kvb(200),
                },
            },
            ready: true,
        });
        let (_, asked) = tap(custom.clone(), Button::Pay, LATER);
        assert_eq!(
            asked,
            Some(request(OnchainOrder {
                amount: OnchainAmount::All,
                duplicate: OnchainDuplicate::Refuse,
                fee_rate: QuotedRate {
                    below_estimate: true,
                    rate: kvb(200),
                },
            }))
        );
        let (back_to_tiers, asked) = tap(custom, Button::Speeds, LATER);
        assert_eq!(asked, None);
        let (_, asked) = tap(back_to_tiers, Button::Pay, LATER);
        assert_eq!(asked, None);
    }

    #[test]
    fn pay_stays_muted_while_loading_or_on_refused_tier() {
        let loading = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Loading {
                spinner: Spinner::at(T0),
                started_at: T0,
                ticket: Ticket(9),
            },
            ready: true,
        })
        .ticked(LATER);
        assert_eq!(tap(loading, Button::Pay, LATER).1, None);

        let loading_custom = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::LoadingCustom {
                prior_selected: FeeTier::Normal,
                prior_tiers: sample_tiers(),
                rate: kvb(500),
                spinner: Spinner::at(T0),
                started_at: T0,
                ticket: Ticket(9),
            },
            ready: true,
        })
        .ticked(LATER);
        assert_eq!(tap(loading_custom, Button::Pay, LATER).1, None);

        let mut refused_tiers = sample_tiers();
        refused_tiers.normal.outcome =
            TierOutcome::Refused(NoPreflight::OverMaximum { max: Sats(10_000) });
        let refused = screen(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            duplicate: OnchainDuplicate::Refuse,
            entered_at: T0,
            local: LocalRate::Unwanted,
            preflight: ConfirmPreflight::Tiers {
                custom_error: None,
                quotes: refused_tiers,
                selected: FeeTier::Normal,
            },
            ready: true,
        })
        .ticked(LATER);
        assert_eq!(tap(refused, Button::Pay, LATER).1, None);
    }

    #[test]
    fn stale_exchange_rate_hides_fiat_fee_suffix() {
        let quote = crate::rate::CurrencyQuote {
            quoted_at: T0,
            rate: core::num::NonZeroU128::new(10_000_000).unwrap(),
        };
        let fresh = LocalRate::Offered(Offer {
            currency: crate::mode::Currency::Usd,
            freshness: RateFreshness::Fresh,
            quote,
        });
        let stale = LocalRate::Offered(Offer {
            currency: crate::mode::Currency::Usd,
            freshness: RateFreshness::Stale { age_mins: 20 },
            quote,
        });
        assert!(fee_fiat_suffix(Sats(500), fresh).is_some());
        assert!(fee_fiat_suffix(Sats(500), stale).is_none());
    }

    proptest::proptest! {
        #[test]
        fn sat_per_kvb_matches_tender_core(
            raw in proptest::prop_oneof![
                0_u64..200_u64,
                990_u64..=1_010_u64,
                200_u64..100_000_000_u64,
            ]
        ) {
            let ours = SatPerKvb::new(raw);
            let upstream = tender_core::fee_rate::SatPerKvb::new(raw).ok();
            proptest::prop_assert_eq!(ours.is_some(), upstream.is_some());
            if let (Some(ours), Some(upstream)) = (ours, upstream) {
                proptest::prop_assert_eq!(ours.is_sub_one(), upstream.is_sub_one());
                proptest::prop_assert_eq!(ours.to_string(), upstream.to_string());
            }
        }
    }
}
