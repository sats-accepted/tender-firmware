//! Specs 01, 05 and 07, Activity detail fee bump: speeding up a confirming on-chain send.

use core::time::Duration;

use embedded_graphics::prelude::Point;

use crate::activity::{List, Txid, format_txid};
use crate::amount::{Msat, Sats};
use crate::amount_entry::LocalRate;
use crate::boundary::{Request, Ticket, Unsent};
use crate::button::{Bar, Button, Shown};
use crate::frame::Frame;
use crate::layout::{Body, LINE, LINE_HEIGHT, SUBTITLE, figure, text, title};
use crate::model::{Time, waiting, within};
use crate::onchain::{
    DecimalRateEntry, HIGH_FEE_WARN, OnchainFailReason, OnchainSendId, SatPerKvb, draw_rate_keypad,
    fee_fiat_suffix, rate_key_at,
};
use crate::pay::{SEND_SPINNER, guard_elapsed};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::style::{BAD, BODY_FONT, GOOD, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, wrap};

/// How long `Bumping` waits for a replacement transaction before showing `Outcome unknown`.
pub const BUMP_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// A confirming on-chain send selected from Activity Detail for fee bumping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BumpTarget {
    pub amount: Option<Msat>,
    pub fee: Option<Msat>,
    pub id: OnchainSendId,
    pub txid: Txid,
}

/// The Activity Detail position a fee-bump flow was entered from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BumpOrigin {
    pub list: List,
    pub row: usize,
    pub target: BumpTarget,
}

/// Live on-chain send metadata read from `Wallet::onchain_payment` before typing a bump rate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BumpInfo {
    pub amount: Option<Sats>,
    /// Current fee from `SignedSend.version.cost` (falling back to activity fee when `cost` is absent).
    pub current_fee: Option<Sats>,
    /// Current fee rate from `SignedSend.version.cost`, never `OnchainPayment.rate`.
    pub current_rate: Option<SatPerKvb>,
    pub id: OnchainSendId,
    pub txid: Txid,
}

/// A confirming or confirmed replacement transaction returned by a fee bump.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BumpedPayment {
    pub amount: Option<Sats>,
    pub fee: Option<Sats>,
    pub txid: Txid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BumpReadAnswer {
    Confirmed(BumpedPayment),
    Ready(BumpInfo),
    Refused(NoBump),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BumpAnswer {
    Bumped(BumpedPayment),
    Confirmed(BumpedPayment),
    Failed(NoBump),
}

/// Why a fee bump did not proceed, failed, or ended with an unknown outcome.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoBump {
    #[error("A speed-up is already in progress.")]
    BumpInProgress,
    #[error("Another send is in progress; try again.")]
    Busy,
    #[error("Channel not ready; try again.")]
    ChannelUnusable,
    #[error("Channel close still settling.")]
    CloseUnresolved,
    #[error("Balance too low for this fee rate.")]
    InsufficientFunds,
    #[error("Enter the owner PIN first.")]
    Locked,
    #[error("This send cannot be sped up.")]
    NotBumpable,
    #[error("No longer pending confirmation.")]
    NotConfirming,
    #[error("Wallet is not ready.")]
    NotServing,
    #[error("LSP offline; try again.")]
    Offline,
    #[error("Owner PIN storage unreadable.")]
    PinDamaged,
    #[error("Fee rate too low. Enter at least {min}.")]
    RateTooLow { min: SatPerKvb },
    #[error("Could not read the send; check Activity.")]
    ReadFailed,
    #[error("Could not read send in time; check Activity.")]
    ReadTimedOut,
    #[error("Could not speed up at this fee rate.")]
    Refused,
    #[error("{}", splice_fail_copy(*.0))]
    SpliceFailed(OnchainFailReason),
    #[error("Could not confirm whether the speed-up went through. Check Activity.")]
    TimedOut,
    #[error("Could not confirm whether the speed-up went through. Check Activity.")]
    Unknown,
    #[error("Could not reach the wallet.")]
    Unsent(#[source] Unsent),
}

impl NoBump {
    /// Whether the bump may have been broadcast or queued despite the error.
    #[must_use]
    pub const fn ambiguous(&self) -> bool {
        matches!(self, Self::TimedOut | Self::Unknown)
    }

    /// Whether the owner can safely retry with another rate.
    #[must_use]
    pub const fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Busy
                | Self::ChannelUnusable
                | Self::InsufficientFunds
                | Self::Offline
                | Self::RateTooLow { .. }
                | Self::Refused
                | Self::SpliceFailed(
                    OnchainFailReason::CounterpartyAborted
                        | OnchainFailReason::FeeRateTooLow
                        | OnchainFailReason::NegotiationError
                        | OnchainFailReason::PeerDisconnected,
                )
        )
    }

    #[must_use]
    pub const fn min_hint(&self) -> Option<SatPerKvb> {
        match *self {
            Self::RateTooLow { min } => Some(min),
            _ => None,
        }
    }
}

const fn splice_fail_copy(reason: OnchainFailReason) -> &'static str {
    match reason {
        OnchainFailReason::CannotInitiateRbf => "Channel cannot speed up this send.",
        OnchainFailReason::ChannelClosing => "Channel is closing.",
        OnchainFailReason::ContributionInvalid => "Speed-up rejected by channel.",
        OnchainFailReason::CounterpartyAborted => "LSP aborted the speed-up; try again.",
        OnchainFailReason::FeeRateTooLow => "Fee rate too low for the LSP; try a higher rate.",
        OnchainFailReason::Interrupted => "Speed-up was interrupted; check Activity.",
        OnchainFailReason::LocallyCanceled => "Speed-up was canceled.",
        OnchainFailReason::NegotiationError => "LSP negotiation failed; try again.",
        OnchainFailReason::PeerDisconnected => "LSP disconnected; try again.",
        OnchainFailReason::Refused => "LSP refused the speed-up.",
        OnchainFailReason::Unknown => "Speed-up failed; check Activity.",
    }
}

/// Estimates the new fee in sats by integer ratio (`ceil(current_fee * new_rate / current_rate)`).
#[must_use]
pub fn estimated_new_fee(current_fee: Sats, current_rate: SatPerKvb, new_rate: SatPerKvb) -> Sats {
    let numerator = u128::from(current_fee.0).saturating_mul(u128::from(new_rate.get()));
    let denom = u128::from(current_rate.get());
    let sats = numerator.div_ceil(denom);
    Sats(u64::try_from(sats).unwrap_or(u64::MAX))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BumpScreen {
    Bumped {
        amount: Option<Sats>,
        fee: Option<Sats>,
        rate: SatPerKvb,
        txid: Txid,
    },
    Bumping {
        entered_at: Time,
        info: BumpInfo,
        rate: SatPerKvb,
        ready: bool,
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
    Confirm {
        entered_at: Time,
        entry: DecimalRateEntry,
        info: BumpInfo,
        local: LocalRate,
        min_hint: Option<SatPerKvb>,
        origin: Option<Box<BumpOrigin>>,
        rate: SatPerKvb,
        ready: bool,
    },
    Confirmed {
        amount: Option<Sats>,
        fee: Option<Sats>,
        txid: Txid,
    },
    Failed {
        entered_at: Time,
        error: NoBump,
        info: Option<BumpInfo>,
        ready: bool,
    },
    Rate {
        entry: DecimalRateEntry,
        info: BumpInfo,
        min_hint: Option<SatPerKvb>,
        origin: Option<Box<BumpOrigin>>,
    },
    Reading {
        origin: Box<BumpOrigin>,
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
}

#[derive(Debug)]
pub(crate) enum BumpTap {
    BackToDetail { list: List, row: usize },
    DoneToStatus,
    RefreshActivity,
    Stay(Box<BumpScreen>, Option<Request>),
}

impl BumpScreen {
    pub(crate) fn reading(
        origin: Box<BumpOrigin>,
        now: Time,
        ticket: Ticket,
    ) -> (Box<Self>, Request) {
        let request = Request::ReadBump {
            id: origin.target.id,
            ticket,
        };
        let screen = Box::new(Self::Reading {
            origin,
            since: now,
            spinner: Spinner::at(now),
            ticket,
        });
        (screen, request)
    }

    pub(crate) const fn in_flight(&self) -> bool {
        matches!(self, Self::Bumping { .. } | Self::Reading { .. })
    }

    pub(crate) const fn allows_sleep(&self) -> bool {
        matches!(
            self,
            Self::Bumped { .. } | Self::Confirmed { .. } | Self::Failed { .. }
        )
    }

    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Bumped { .. } | Self::Confirmed { .. } | Self::Reading { .. } => {
                Bar::One(Shown::Live(Button::Back))
            }
            Self::Bumping { ready, .. } => Bar::One(if *ready {
                Shown::Live(Button::Back)
            } else {
                Shown::Muted(Button::Back)
            }),
            Self::Confirm { ready, .. } => Bar::Two(
                Shown::Live(Button::Back),
                if *ready {
                    Shown::Live(Button::SpeedUp)
                } else {
                    Shown::Muted(Button::SpeedUp)
                },
            ),
            Self::Failed {
                error, info, ready, ..
            } => {
                if error.retryable() && info.is_some() {
                    Bar::Two(
                        Shown::Live(Button::Back),
                        if *ready {
                            Shown::Live(Button::TryAgain)
                        } else {
                            Shown::Muted(Button::TryAgain)
                        },
                    )
                } else {
                    Bar::One(Shown::Live(Button::Back))
                }
            }
            Self::Rate { entry, info, .. } => Bar::Two(
                Shown::Live(Button::Back),
                if acceptable_rate(entry, info.current_rate).is_some() {
                    Shown::Live(Button::Next)
                } else {
                    Shown::Muted(Button::Next)
                },
            ),
        }
    }

    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match self {
            Self::Rate { entry, .. } => rate_key_at(entry, point),
            Self::Bumped { .. }
            | Self::Bumping { .. }
            | Self::Confirm { .. }
            | Self::Confirmed { .. }
            | Self::Failed { .. }
            | Self::Reading { .. } => None,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Bumping { spinner, .. } | Self::Reading { spinner, .. } => {
                Some((SEND_SPINNER, spinner))
            }
            Self::Bumped { .. }
            | Self::Confirm { .. }
            | Self::Confirmed { .. }
            | Self::Failed { .. }
            | Self::Rate { .. } => None,
        }
    }

    pub(crate) fn tapped(
        self,
        target: Target,
        now: Time,
        ticket: Ticket,
        local: LocalRate,
    ) -> BumpTap {
        match (target, self) {
            (Target::Button(Button::Back), Self::Reading { origin, .. }) => BumpTap::BackToDetail {
                list: origin.list,
                row: origin.row,
            },
            (
                target,
                Self::Rate {
                    entry,
                    info,
                    min_hint,
                    origin,
                },
            ) => tap_rate(target, entry, info, min_hint, origin, now, local),
            (
                Target::Button(Button::Back),
                Self::Confirm {
                    entry,
                    info,
                    min_hint,
                    origin,
                    ..
                },
            ) => BumpTap::Stay(
                Box::new(Self::Rate {
                    entry,
                    info,
                    min_hint,
                    origin,
                }),
                None,
            ),
            (
                Target::Button(Button::SpeedUp),
                Self::Confirm {
                    entered_at,
                    info,
                    rate,
                    ready: true,
                    ..
                },
            ) if guard_elapsed(entered_at, now) => {
                let request = Request::BumpOnchain {
                    epoch: PinEpoch::default(),
                    fee_rate: rate,
                    id: info.id,
                    ticket,
                };
                BumpTap::Stay(
                    Box::new(Self::Bumping {
                        entered_at: now,
                        info,
                        rate,
                        ready: false,
                        since: now,
                        spinner: Spinner::at(now),
                        ticket,
                    }),
                    Some(request),
                )
            }
            (
                Target::Button(Button::Back),
                Self::Bumping {
                    entered_at,
                    ready: true,
                    ..
                },
            ) if guard_elapsed(entered_at, now) => BumpTap::DoneToStatus,
            (Target::Button(Button::Back), Self::Bumped { .. } | Self::Confirmed { .. }) => {
                BumpTap::DoneToStatus
            }
            (Target::Button(Button::Back), Self::Failed { info, .. }) => {
                if info.is_some() {
                    BumpTap::DoneToStatus
                } else {
                    BumpTap::RefreshActivity
                }
            }
            (
                Target::Button(Button::TryAgain),
                Self::Failed {
                    entered_at,
                    error,
                    info: Some(info),
                    ready: true,
                },
            ) if error.retryable() && guard_elapsed(entered_at, now) => BumpTap::Stay(
                Box::new(Self::Rate {
                    entry: DecimalRateEntry::empty(),
                    info,
                    min_hint: error.min_hint(),
                    origin: None,
                }),
                None,
            ),
            (_, screen) => BumpTap::Stay(Box::new(screen), None),
        }
    }

    pub(crate) fn read_answered(
        self,
        outcome: BumpReadAnswer,
        answered: Ticket,
        now: Time,
    ) -> Self {
        match self {
            Self::Reading {
                origin,
                since,
                ticket,
                ..
            } if ticket == answered && waiting(since, now) => match outcome {
                BumpReadAnswer::Confirmed(payment) => Self::Confirmed {
                    amount: payment.amount,
                    fee: payment.fee,
                    txid: payment.txid,
                },
                BumpReadAnswer::Ready(mut info) => {
                    if info.current_fee.is_none() && info.txid == origin.target.txid {
                        info.current_fee = origin.target.fee.map(Msat::ceiled);
                    }
                    if info.amount.is_none() {
                        info.amount = origin.target.amount.map(Msat::ceiled);
                    }
                    Self::Rate {
                        entry: DecimalRateEntry::empty(),
                        info,
                        min_hint: None,
                        origin: Some(origin),
                    }
                }
                BumpReadAnswer::Refused(error) => Self::Failed {
                    entered_at: now,
                    error,
                    info: None,
                    ready: false,
                },
            },
            other => other,
        }
    }

    pub(crate) fn bump_answered(self, outcome: BumpAnswer, answered: Ticket, now: Time) -> Self {
        match self {
            Self::Bumping {
                info,
                rate,
                since,
                ticket,
                ..
            } if ticket == answered && within(BUMP_WAIT_TIMEOUT, since, now) => match outcome {
                BumpAnswer::Bumped(payment) => Self::Bumped {
                    amount: payment.amount.or(info.amount),
                    fee: payment.fee,
                    rate,
                    txid: payment.txid,
                },
                BumpAnswer::Confirmed(payment) => Self::Confirmed {
                    amount: payment.amount.or(info.amount),
                    fee: payment.fee,
                    txid: payment.txid,
                },
                BumpAnswer::Failed(error) => Self::Failed {
                    entered_at: now,
                    error,
                    info: Some(info),
                    ready: false,
                },
            },
            other => other,
        }
    }

    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            other @ (Self::Bumped { .. } | Self::Confirmed { .. } | Self::Rate { .. }) => other,
            Self::Bumping {
                entered_at,
                info,
                rate,
                since,
                ticket,
                ..
            } => {
                if within(BUMP_WAIT_TIMEOUT, since, now) {
                    Self::Bumping {
                        entered_at,
                        info,
                        rate,
                        ready: guard_elapsed(entered_at, now),
                        since,
                        spinner: Spinner::at(now),
                        ticket,
                    }
                } else {
                    Self::Failed {
                        entered_at: now,
                        error: NoBump::TimedOut,
                        info: Some(info),
                        ready: true,
                    }
                }
            }
            Self::Confirm {
                entered_at,
                entry,
                info,
                local,
                min_hint,
                origin,
                rate,
                ..
            } => Self::Confirm {
                entered_at,
                entry,
                info,
                local: local.aged(now),
                min_hint,
                origin,
                rate,
                ready: guard_elapsed(entered_at, now),
            },
            Self::Failed {
                entered_at,
                error,
                info,
                ..
            } => Self::Failed {
                entered_at,
                error,
                info,
                ready: guard_elapsed(entered_at, now),
            },
            Self::Reading {
                origin,
                since,
                ticket,
                ..
            } => {
                if waiting(since, now) {
                    Self::Reading {
                        origin,
                        since,
                        spinner: Spinner::at(now),
                        ticket,
                    }
                } else {
                    Self::Failed {
                        entered_at: now,
                        error: NoBump::ReadTimedOut,
                        info: None,
                        ready: false,
                    }
                }
            }
        }
    }

    pub(crate) fn same_shown(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Bumping {
                    ready: ra,
                    spinner: sa,
                    ..
                },
                Self::Bumping {
                    ready: rb,
                    spinner: sb,
                    ..
                },
            ) => ra == rb && sa == sb,
            (
                Self::Confirm {
                    info: ia,
                    local: la,
                    rate: rta,
                    ready: ra,
                    ..
                },
                Self::Confirm {
                    info: ib,
                    local: lb,
                    rate: rtb,
                    ready: rb,
                    ..
                },
            ) => ia == ib && la == lb && rta == rtb && ra == rb,
            (
                Self::Failed {
                    error: ea,
                    info: ia,
                    ready: ra,
                    ..
                },
                Self::Failed {
                    error: eb,
                    info: ib,
                    ready: rb,
                    ..
                },
            ) => ea == eb && ia.is_some() == ib.is_some() && ra == rb,
            (
                Self::Rate {
                    entry: ea,
                    info: ia,
                    min_hint: ma,
                    ..
                },
                Self::Rate {
                    entry: eb,
                    info: ib,
                    min_hint: mb,
                    ..
                },
            ) => ea == eb && ia == ib && ma == mb,
            (Self::Reading { spinner: a, .. }, Self::Reading { spinner: b, .. }) => a == b,
            (a, b) => a == b,
        }
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match self {
            Self::Bumped {
                amount,
                fee,
                rate,
                txid,
            } => draw_bumped(*amount, *fee, *rate, *txid, frame),
            Self::Bumping { rate, spinner, .. } => {
                title("Speeding up", WAIT, frame);
                text(
                    &format!("New rate {rate}"),
                    BODY_FONT,
                    MUTED,
                    SUBTITLE,
                    frame,
                );
                spinner.draw(SEND_SPINNER, frame);
            }
            Self::Confirm {
                info, local, rate, ..
            } => draw_confirm(*info, *local, *rate, frame),
            Self::Confirmed { amount, fee, txid } => draw_confirmed(*amount, *fee, *txid, frame),
            Self::Failed { error, .. } => draw_failed(error, body, frame),
            Self::Rate {
                entry,
                info,
                min_hint,
                ..
            } => draw_rate(entry, *info, *min_hint, frame),
            Self::Reading { spinner, .. } => {
                title("Speed up", TEXT, frame);
                text("Reading send", BODY_FONT, MUTED, SUBTITLE, frame);
                spinner.draw(SEND_SPINNER, frame);
            }
        }
    }
}

fn acceptable_rate(entry: &DecimalRateEntry, current: Option<SatPerKvb>) -> Option<SatPerKvb> {
    entry
        .sat_per_kvb()
        .filter(|rate| current.is_none_or(|cur| *rate > cur))
}

fn tap_rate(
    target: Target,
    mut entry: DecimalRateEntry,
    info: BumpInfo,
    min_hint: Option<SatPerKvb>,
    origin: Option<Box<BumpOrigin>>,
    now: Time,
    local: LocalRate,
) -> BumpTap {
    match target {
        Target::Button(Button::Back) => match origin {
            Some(origin) if info.txid == origin.target.txid => BumpTap::BackToDetail {
                list: origin.list,
                row: origin.row,
            },
            Some(_) | None => BumpTap::RefreshActivity,
        },
        Target::Button(Button::Next) => {
            if let Some(rate) = acceptable_rate(&entry, info.current_rate) {
                BumpTap::Stay(
                    Box::new(BumpScreen::Confirm {
                        entered_at: now,
                        entry,
                        info,
                        local,
                        min_hint,
                        origin,
                        rate,
                        ready: false,
                    }),
                    None,
                )
            } else {
                BumpTap::Stay(
                    Box::new(BumpScreen::Rate {
                        entry,
                        info,
                        min_hint,
                        origin,
                    }),
                    None,
                )
            }
        }
        Target::Key(key) => {
            entry.press(key);
            BumpTap::Stay(
                Box::new(BumpScreen::Rate {
                    entry,
                    info,
                    min_hint,
                    origin,
                }),
                None,
            )
        }
        _ => BumpTap::Stay(
            Box::new(BumpScreen::Rate {
                entry,
                info,
                min_hint,
                origin,
            }),
            None,
        ),
    }
}

#[inline(never)]
fn draw_rate(
    entry: &DecimalRateEntry,
    info: BumpInfo,
    min_hint: Option<SatPerKvb>,
    frame: &mut Frame,
) {
    title("Speed up", TEXT, frame);
    let (headline, color) = if entry.is_empty() {
        let placeholder =
            min_hint.map_or_else(|| "0.1+ sat/vB".to_owned(), |min| format!(">={min}"));
        (placeholder, MUTED)
    } else {
        (format!("{} sat/vB", entry.as_str()), TEXT)
    };
    let _ = figure(&headline, color, 92, frame);
    if let Some(min) = min_hint {
        text(&format!("Minimum: {min}"), SMALL_FONT, WAIT, 144, frame);
    } else {
        let now_line = match (info.current_rate, info.current_fee) {
            (Some(rate), Some(fee)) => format!("Now: {rate} ({fee})"),
            (Some(rate), None) => format!("Now: {rate}"),
            (None, Some(fee)) => format!("Current fee: {fee}"),
            (None, None) => "Enter a higher fee rate".to_owned(),
        };
        text(&now_line, SMALL_FONT, MUTED, 144, frame);
        if info.current_rate.is_none() {
            text("Min 0.1 sat/vB", SMALL_FONT, MUTED, 166, frame);
        }
    }
    draw_rate_keypad(entry, frame);
}

#[inline(never)]
fn draw_confirm(info: BumpInfo, local: LocalRate, rate: SatPerKvb, frame: &mut Frame) {
    title("Speed up", TEXT, frame);
    let font = figure(&rate.to_string(), TEXT, SUBTITLE, frame);
    let mut y = SUBTITLE + font.character_size.height.cast_signed() + 16;
    if let (Some(cur_fee), Some(cur_rate)) = (info.current_fee, info.current_rate) {
        let est = estimated_new_fee(cur_fee, cur_rate, rate);
        let color = if rate > HIGH_FEE_WARN { WAIT } else { TEXT };
        text(&format!("Est. fee ~{est}"), BODY_FONT, color, y, frame);
        y += LINE_HEIGHT + 4;
        if let Some(fiat) = fee_fiat_suffix(est, local) {
            text(&fiat, SMALL_FONT, MUTED, y, frame);
            y += LINE_HEIGHT + 4;
        }
    }
    if let Some(cur_fee) = info.current_fee {
        text(
            &format!("Current fee {cur_fee}"),
            BODY_FONT,
            MUTED,
            y,
            frame,
        );
        y += LINE_HEIGHT + 6;
    }
    if let Some(amount) = info.amount {
        text(&format!("Amount {amount}"), BODY_FONT, MUTED, y, frame);
        y += LINE_HEIGHT + 12;
    }
    if rate > HIGH_FEE_WARN {
        text("High fee rate (over 25 sat/vB)", SMALL_FONT, WAIT, y, frame);
        y += LINE_HEIGHT;
    } else if rate.is_sub_one() {
        text(
            "Under 1 sat/vB -- bump later if needed.",
            SMALL_FONT,
            MUTED,
            y,
            frame,
        );
        y += LINE_HEIGHT;
    }
    for line in wrap("Replaces the pending send.", columns(SMALL_FONT, LINE), 2) {
        text(&line, SMALL_FONT, MUTED, y, frame);
        y += LINE_HEIGHT;
    }
}

#[inline(never)]
fn draw_bumped(
    amount: Option<Sats>,
    fee: Option<Sats>,
    rate: SatPerKvb,
    txid: Txid,
    frame: &mut Frame,
) {
    title("Sped up", GOOD, frame);
    let mut y = match amount {
        Some(amount) => {
            let font = figure(&amount.to_string(), TEXT, SUBTITLE, frame);
            SUBTITLE + font.character_size.height.cast_signed() + 16
        }
        None => SUBTITLE,
    };
    let fee_line = fee.map_or_else(|| format!("Rate {rate}"), |fee| format!("Fee {fee}"));
    text(&fee_line, BODY_FONT, TEXT, y, frame);
    y += LINE_HEIGHT + 6;
    text(&format_txid(txid), SMALL_FONT, MUTED, y, frame);
    y += LINE_HEIGHT + 12;
    text("Confirming on chain.", BODY_FONT, MUTED, y, frame);
    y += LINE_HEIGHT + 4;
    text(
        "Lightning payments still work.",
        SMALL_FONT,
        MUTED,
        y,
        frame,
    );
}

#[inline(never)]
fn draw_confirmed(amount: Option<Sats>, fee: Option<Sats>, txid: Txid, frame: &mut Frame) {
    title("Confirmed", GOOD, frame);
    let mut y = match amount {
        Some(amount) => {
            let font = figure(&amount.to_string(), TEXT, SUBTITLE, frame);
            SUBTITLE + font.character_size.height.cast_signed() + 16
        }
        None => SUBTITLE,
    };
    if let Some(fee) = fee {
        text(&format!("Fee {fee}"), BODY_FONT, TEXT, y, frame);
        y += LINE_HEIGHT + 6;
    }
    text(&format_txid(txid), SMALL_FONT, MUTED, y, frame);
    y += LINE_HEIGHT + 12;
    text("Already confirmed on chain.", BODY_FONT, MUTED, y, frame);
}

#[inline(never)]
fn draw_failed(error: &NoBump, body: Body, frame: &mut Frame) {
    let (heading, color) = if error.ambiguous() {
        ("Outcome unknown", WAIT)
    } else if matches!(error, NoBump::BumpInProgress) {
        ("Already speeding up", WAIT)
    } else {
        ("Not sped up", BAD)
    };
    title(heading, color, frame);
    body.paragraph(&error.to_string(), TEXT, SUBTITLE, frame);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{ActivityItem, ActivityPage, ActivityStatus};
    use crate::amount_entry::Offer;
    use crate::mode::Currency;
    use crate::model::ANSWER_WITHIN;
    use crate::pay::CONFIRM_GUARD;
    use crate::rate::{CurrencyQuote, RateFreshness};

    const T0: Time = Time(Duration::from_secs(100));

    fn sample_id() -> OnchainSendId {
        OnchainSendId([0x11; 32])
    }

    fn sample_txid(byte: u8) -> Txid {
        Txid([byte; 32])
    }

    fn sample_origin() -> Box<BumpOrigin> {
        let item = ActivityItem::OnchainSend {
            amount: Some(Msat(50_000_000)),
            at: 10,
            confirmations: 0,
            fee: Some(Msat(200_000)),
            id: sample_id(),
            status: ActivityStatus::Pending,
            txid: Some(sample_txid(0xAA)),
        };
        let page = ActivityPage::new(vec![item], None).unwrap();
        let list = List::from_page(page, T0);
        Box::new(BumpOrigin {
            list,
            row: 0,
            target: BumpTarget {
                amount: Some(Msat(50_000_000)),
                fee: Some(Msat(200_000)),
                id: sample_id(),
                txid: sample_txid(0xAA),
            },
        })
    }

    fn sample_info() -> BumpInfo {
        BumpInfo {
            amount: Some(Sats(50_000)),
            current_fee: Some(Sats(200)),
            current_rate: SatPerKvb::new(1_000),
            id: sample_id(),
            txid: sample_txid(0xAA),
        }
    }

    #[test]
    fn estimated_new_fee_rounds_up_with_integers() {
        let cur = Sats(141);
        let r1 = SatPerKvb::new(1_000).unwrap();
        let r2 = SatPerKvb::new(2_500).unwrap();
        assert_eq!(estimated_new_fee(cur, r1, r2), Sats(353));
    }

    proptest::proptest! {
        #[test]
        fn estimated_new_fee_matches_tender_core(
            fee in proptest::prop_oneof![
                0_u64..=10_000_u64,
                10_000_u64..=100_000_000_u64,
                (u64::MAX - 10_000)..=u64::MAX,
            ],
            cur_raw in proptest::prop_oneof![100_u64..=2_000_u64, 2_000_u64..=10_000_000_u64],
            new_raw in proptest::prop_oneof![100_u64..=2_000_u64, 2_000_u64..=10_000_000_u64],
        ) {
            let ours = estimated_new_fee(
                Sats(fee),
                SatPerKvb::new(cur_raw).unwrap(),
                SatPerKvb::new(new_raw).unwrap(),
            );
            let upstream = tender_core::onchain_send::estimated_replacement_fee(
                tender_core::amount::Sat(fee),
                tender_core::fee_rate::SatPerKvb::new(cur_raw).unwrap(),
                tender_core::fee_rate::SatPerKvb::new(new_raw).unwrap(),
            );
            proptest::prop_assert_eq!(ours.0, upstream.0);
        }
    }

    #[test]
    fn reading_timeout_is_not_ambiguous_and_clears_in_flight() {
        let (screen, _) = BumpScreen::reading(sample_origin(), T0, Ticket(1));
        assert!(screen.in_flight());
        let timed = (*screen).ticked(Time(T0.0 + ANSWER_WITHIN));
        assert!(!timed.in_flight());
        assert!(matches!(
            timed,
            BumpScreen::Failed {
                error: NoBump::ReadTimedOut,
                info: None,
                ..
            }
        ));
        assert!(!NoBump::ReadTimedOut.ambiguous());
    }

    #[test]
    fn bumping_timeout_is_ambiguous_and_offers_back() {
        let screen = BumpScreen::Bumping {
            entered_at: T0,
            info: sample_info(),
            rate: SatPerKvb::new(2_500).unwrap(),
            ready: false,
            since: T0,
            spinner: Spinner::at(T0),
            ticket: Ticket(2),
        };
        assert!(screen.in_flight());
        let timed = screen.ticked(Time(T0.0 + BUMP_WAIT_TIMEOUT));
        assert!(!timed.in_flight());
        assert_eq!(timed.bar(), Bar::One(Shown::Live(Button::Back)));
        assert!(matches!(
            timed,
            BumpScreen::Failed {
                error: NoBump::TimedOut,
                ..
            }
        ));
        assert!(NoBump::TimedOut.ambiguous());
    }

    #[test]
    fn try_again_after_failed_splice_bump_reuses_same_id_and_back_refreshes_activity() {
        let screen = BumpScreen::Bumping {
            entered_at: T0,
            info: sample_info(),
            rate: SatPerKvb::new(2_000).unwrap(),
            ready: true,
            since: T0,
            spinner: Spinner::at(T0),
            ticket: Ticket(3),
        };
        let failed = screen.bump_answered(
            BumpAnswer::Failed(NoBump::SpliceFailed(OnchainFailReason::FeeRateTooLow)),
            Ticket(3),
            Time(T0.0 + Duration::from_secs(1)),
        );
        let ready = failed.ticked(Time(T0.0 + Duration::from_secs(1) + CONFIRM_GUARD));
        let BumpTap::Stay(rate_screen, None) = ready.tapped(
            Target::Button(Button::TryAgain),
            Time(T0.0 + Duration::from_secs(2)),
            Ticket(4),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Rate screen");
        };
        assert!(matches!(
            *rate_screen,
            BumpScreen::Rate {
                info,
                origin: None,
                ..
            } if info.id == sample_id()
        ));
        let back = (*rate_screen.clone()).tapped(
            Target::Button(Button::Back),
            Time(T0.0 + Duration::from_secs(3)),
            Ticket(5),
            LocalRate::Unwanted,
        );
        assert!(matches!(back, BumpTap::RefreshActivity));

        let BumpTap::Stay(typed, None) = (*rate_screen).tapped(
            Target::Key(crate::keyboard::Key::Char('3')),
            Time(T0.0 + Duration::from_secs(3)),
            Ticket(5),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Rate after digit");
        };
        let BumpTap::Stay(confirm, None) = (*typed).tapped(
            Target::Button(Button::Next),
            Time(T0.0 + Duration::from_secs(4)),
            Ticket(5),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Confirm");
        };
        let confirm = (*confirm).ticked(Time(T0.0 + Duration::from_secs(4) + CONFIRM_GUARD));
        let BumpTap::Stay(
            _,
            Some(Request::BumpOnchain {
                id,
                fee_rate,
                ticket,
                ..
            }),
        ) = confirm.tapped(
            Target::Button(Button::SpeedUp),
            Time(T0.0 + Duration::from_secs(5)),
            Ticket(6),
            LocalRate::Unwanted,
        )
        else {
            panic!("expected second BumpOnchain request");
        };
        assert_eq!(id, sample_id());
        assert_eq!(fee_rate, SatPerKvb::new(3_000).unwrap());
        assert_eq!(ticket, Ticket(6));
    }

    #[test]
    fn confirm_back_preserves_min_hint_and_rate_rejects_at_or_below_current() {
        let min_hint = SatPerKvb::new(1_500);
        let rate = BumpScreen::Rate {
            entry: DecimalRateEntry::empty(),
            info: sample_info(),
            min_hint,
            origin: None,
        };
        let BumpTap::Stay(low, None) = rate.tapped(
            Target::Key(crate::keyboard::Key::Char('1')),
            T0,
            Ticket(1),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Rate");
        };
        assert_eq!(
            low.bar(),
            Bar::Two(Shown::Live(Button::Back), Shown::Muted(Button::Next))
        );
        let BumpTap::Stay(high, None) = (*low).tapped(
            Target::Key(crate::keyboard::Key::Char('0')),
            T0,
            Ticket(1),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Rate");
        };
        assert_eq!(
            high.bar(),
            Bar::Two(Shown::Live(Button::Back), Shown::Live(Button::Next))
        );
        let BumpTap::Stay(confirm, None) = (*high).tapped(
            Target::Button(Button::Next),
            T0,
            Ticket(1),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Confirm");
        };
        let BumpTap::Stay(back_rate, None) = (*confirm).tapped(
            Target::Button(Button::Back),
            T0,
            Ticket(1),
            LocalRate::Unwanted,
        ) else {
            panic!("expected Rate on Back");
        };
        assert!(matches!(
            *back_rate,
            BumpScreen::Rate {
                min_hint: Some(m),
                ..
            } if Some(m) == min_hint
        ));
    }

    #[test]
    fn confirm_ages_fiat_quote_past_fifteen_minutes() {
        let quote = CurrencyQuote {
            quoted_at: T0,
            rate: core::num::NonZeroU128::new(10_000_000).unwrap(),
        };
        let screen = BumpScreen::Confirm {
            entered_at: T0,
            entry: DecimalRateEntry::default(),
            info: sample_info(),
            local: LocalRate::Offered(Offer {
                currency: Currency::Usd,
                freshness: RateFreshness::Fresh,
                quote,
            }),
            min_hint: None,
            origin: None,
            rate: SatPerKvb::new(2_500).unwrap(),
            ready: false,
        };
        let aged = screen.ticked(Time(T0.0 + Duration::from_secs(901)));
        assert!(matches!(
            aged,
            BumpScreen::Confirm {
                local: LocalRate::Offered(Offer {
                    freshness: RateFreshness::Stale { age_mins: 15 },
                    ..
                }),
                ready: true,
                ..
            }
        ));
    }

    #[test]
    fn confirm_guard_gates_speed_up_bumping_back_and_try_again() {
        let before = Time((T0.0 + CONFIRM_GUARD).saturating_sub(Duration::from_millis(1)));
        let at = Time(T0.0 + CONFIRM_GUARD);

        let confirm = BumpScreen::Confirm {
            entered_at: T0,
            entry: DecimalRateEntry::default(),
            info: sample_info(),
            local: LocalRate::Unwanted,
            min_hint: None,
            origin: None,
            rate: SatPerKvb::new(2_500).unwrap(),
            ready: true,
        };
        let ignored = confirm.clone().tapped(
            Target::Button(Button::SpeedUp),
            before,
            Ticket(10),
            LocalRate::Unwanted,
        );
        assert!(
            matches!(ignored, BumpTap::Stay(ref s, None) if matches!(**s, BumpScreen::Confirm { .. }))
        );
        let submitted = confirm.tapped(
            Target::Button(Button::SpeedUp),
            at,
            Ticket(10),
            LocalRate::Unwanted,
        );
        assert!(matches!(
            submitted,
            BumpTap::Stay(ref s, Some(Request::BumpOnchain { .. }))
                if matches!(**s, BumpScreen::Bumping { .. })
        ));

        let bumping = BumpScreen::Bumping {
            entered_at: T0,
            info: sample_info(),
            rate: SatPerKvb::new(2_500).unwrap(),
            ready: true,
            since: T0,
            spinner: Spinner::at(T0),
            ticket: Ticket(11),
        };
        let still_bumping = bumping.clone().tapped(
            Target::Button(Button::Back),
            before,
            Ticket(12),
            LocalRate::Unwanted,
        );
        assert!(
            matches!(still_bumping, BumpTap::Stay(ref s, None) if matches!(**s, BumpScreen::Bumping { .. }))
        );
        let left = bumping.tapped(
            Target::Button(Button::Back),
            at,
            Ticket(12),
            LocalRate::Unwanted,
        );
        assert!(matches!(left, BumpTap::DoneToStatus));

        let failed = BumpScreen::Failed {
            entered_at: T0,
            error: NoBump::Offline,
            info: Some(sample_info()),
            ready: true,
        };
        let still_failed = failed.clone().tapped(
            Target::Button(Button::TryAgain),
            before,
            Ticket(13),
            LocalRate::Unwanted,
        );
        assert!(
            matches!(still_failed, BumpTap::Stay(ref s, None) if matches!(**s, BumpScreen::Failed { .. }))
        );
        let retried = failed.tapped(
            Target::Button(Button::TryAgain),
            at,
            Ticket(13),
            LocalRate::Unwanted,
        );
        assert!(
            matches!(retried, BumpTap::Stay(ref s, None) if matches!(**s, BumpScreen::Rate { .. }))
        );
    }
}
