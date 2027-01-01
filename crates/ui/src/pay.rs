//! Spec 01, Send flow: the QR-scan Lightning send flow, its accidental-tap guards, and its
//! input-redacting error contract.

use core::fmt;
use core::time::Duration;

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Point, Primitive};
use embedded_graphics::primitives::{Line, PrimitiveStyle};

use crate::activity::Txid;
use crate::amount::{Msat, PositiveSats, Sats};
use crate::amount_entry::{self, LocalRate, Typed};
use crate::boundary::{Answer, Request, Ticket, Unsent};
use crate::button::{Bar, Button, Shown};
use crate::frame::{Frame, WIDTH};
use crate::layout::{BODY, Body, LINE, LINE_HEIGHT, centred, figure, text, title};
use crate::model::Time;
use crate::onchain::{self, Onchain, OnchainFailReason, ParsedOnchain, SatPerKvb};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::style::{ACCENT, BAD, BODY_FONT, GOOD, MUTED, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, wrap};

/// Mutes confirmations on entry against stray taps (spec 01, On-chain send flow).
pub const CONFIRM_GUARD: Duration = Duration::from_millis(400);
/// Maximum displayed length of a sanitized invoice description.
pub const DESCRIPTION_MAX: usize = 160;
/// Maximum wait for the node to answer `ParseInvoice`.
pub const PARSE_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum UTF-8 byte length of a scanned QR payload.
pub const SCAN_TEXT_MAX: usize = 2_048;
/// Maximum time the camera scan screen waits for a QR code.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(60);

const CAMERA_TITLE_Y: i32 = 44;
const CAMERA_HINT_Y: i32 = 184;
const ROI_LEFT: i32 = 58;
const ROI_TOP: i32 = 90;
const ROI_RIGHT: i32 = 262;
const ROI_BOTTOM: i32 = 294;
const ROI_ARM: i32 = 24;
const ROI_STROKE: u32 = 2;
pub(crate) const SEND_SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, 240);
const AMOUNT_TOP: i32 = BODY + 40;
const DESCRIPTION_ROWS: usize = 3;

/// Default routing-fee cap: 1% plus 50 sat, matching Tender's `MaxRoutingFee::resolve`.
#[must_use]
pub const fn default_routing_fee(amount: Msat) -> Msat {
    Msat(amount.0 / 100 + 50_000)
}

/// Bounded UTF-8 QR payload whose `Debug` output never reveals raw contents.
#[derive(Clone, Eq, PartialEq)]
pub struct ScanText(String);

/// Why text cannot form a [`ScanText`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ScanTextError {
    #[error("scanned QR payload is empty")]
    Empty,
    #[error("scanned QR payload is {len} B, above {SCAN_TEXT_MAX} B")]
    TooLong { len: usize },
}

impl ScanText {
    pub fn new(raw: impl Into<String>) -> Result<Self, ScanTextError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(ScanTextError::Empty);
        }
        if raw.len() > SCAN_TEXT_MAX {
            return Err(ScanTextError::TooLong { len: raw.len() });
        }
        Ok(Self(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ScanText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ScanText({} B)", self.0.len())
    }
}

/// Camera-layer failures reported to the UI (spec 06).
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CameraError {
    #[error("Camera unavailable until restart")]
    LatchedOff,
    #[error("QR code is not valid text")]
    NotUtf8,
    #[error("Camera not found")]
    SensorMissing,
    #[error("Could not start camera")]
    StartFailed,
    #[error("QR code is too large to scan")]
    TooLong,
}

/// Why the camera scan screen could not proceed to payment confirmation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CameraFail {
    Hardware(CameraError),
    Refused(NoParse),
    Timeout,
    Unanswered,
}

impl CameraFail {
    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::Hardware(_) | Self::Timeout => "Can't scan",
            Self::Refused(_) | Self::Unanswered => "Can't pay",
        }
    }

    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Hardware(error) => error.to_string(),
            Self::Refused(error) => error.to_string(),
            Self::Timeout => "No QR code found".to_owned(),
            Self::Unanswered => "Node did not answer the QR check".to_owned(),
        }
    }
}

/// Payment methods recognized by Tender's scanner that this wallet cannot pay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsupportedMethod {
    Bark,
    Cashu,
    HumanReadableName,
    Lnurl,
}

impl UnsupportedMethod {
    const fn copy(self) -> &'static str {
        match self {
            Self::Bark => "Bark can't be paid yet",
            Self::Cashu => "Cashu can't be paid yet",
            Self::HumanReadableName => "Lightning addresses can't be paid yet",
            Self::Lnurl => "LNURL can't be paid yet",
        }
    }
}

/// Exhaustive, input-redacted parse failures and refusals (spec 01, Send flow).
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoParse {
    #[error("This invoice was already paid")]
    AlreadyPaid,
    #[error("This invoice is already in flight")]
    AlreadyPending,
    #[error("Over the {} this wallet can send now, fees included", .limit.floored())]
    AmountOverLimit { limit: Msat },
    #[error("Still checking the last QR; try again")]
    Busy,
    #[error("Board clock is not set")]
    Clock,
    #[error("This invoice has expired")]
    Expired,
    #[error("Payment details in this QR disagree")]
    Inconsistent,
    #[error("Locked: enter the PIN again")]
    Locked,
    #[error("Not a Bitcoin or Lightning QR")]
    Malformed,
    #[error("No funds ready to send yet")]
    NoChannel,
    #[error("Node is not ready")]
    NotServing,
    #[error("Another invoice in this QR was already paid")]
    OtherAlreadyPaid,
    #[error("Another invoice in this QR is already in flight")]
    OtherAlreadyPending,
    #[error("Can't pay your own invoice")]
    OwnInvoice,
    #[error("Could not read this QR")]
    Parser,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("This QR requires an unsupported option")]
    RequiredParameter,
    #[error("Node is stopping")]
    Stopping,
    #[error("Could not check if this invoice was paid")]
    Unchecked,
    #[error("Node did not take the scan")]
    Unsent(#[source] Unsent),
    #[error("BOLT 12 offers can't be paid yet")]
    UnsupportedBolt12,
    #[error("{}", .0.copy())]
    UnsupportedMethod(UnsupportedMethod),
    #[error("On-chain addresses can't be paid yet")]
    UnsupportedOnChain,
    #[error("Invoice is for another network")]
    WrongNetwork,
    #[error("Invoice amount is 0 sat")]
    ZeroAmount,
}

/// LDK payment failure reasons translated without raw node strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendFailReason {
    BlindedPathCreationFailed,
    InvoiceRequestExpired,
    InvoiceRequestRejected,
    PaymentExpired,
    RecipientRejected,
    RetriesExhausted,
    RouteNotFound,
    UnexpectedError,
    UnknownRequiredFeatures,
    UserAbandoned,
}

/// Exhaustive, input-redacted send refusals and failures (spec 01, Send flow).
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoSend {
    #[error("This invoice was already paid")]
    AlreadyPaid,
    #[error("Payment is already in flight")]
    AlreadyPending,
    #[error("Payment already recorded")]
    AlreadyRecorded,
    #[error("Invoice already has an amount")]
    AmountGiven,
    #[error("Invoice needs an amount")]
    AmountMissing,
    #[error("Over the {} this wallet can send now, fees included", .limit.floored())]
    AmountOverLimit { limit: Msat },
    #[error("Amount must be above 0 sat")]
    AmountZero,
    #[error("Amount is below the {limit} minimum for this address")]
    BelowDust { limit: Sats },
    #[error("Another payment is in flight; try again")]
    Busy,
    #[error("A closed channel is still settling; try again later")]
    CloseUnresolved,
    #[error("Too many send attempts; scan again")]
    DirectVersionExhausted,
    #[error("Same payment is already confirming. Send anyway pays twice.")]
    DuplicateInFlight,
    #[error("Payment was already made or is in flight")]
    DuplicateRaced,
    #[error("This invoice has expired")]
    Expired,
    #[error("{}", failed_reason_copy(*.reason))]
    Failed { reason: Option<SendFailReason> },
    #[error("Could not read wallet state; try again")]
    Kv,
    #[error("Locked: enter the PIN again")]
    Locked,
    #[error("Not connected to the Lightning provider; try again")]
    LspOffline,
    #[error("No funds ready to send yet")]
    NoChannel,
    #[error("No route found within the fee limit")]
    NoRoute,
    #[error("Network graph not ready yet; try again")]
    NoSnapshot,
    #[error("No confirmed funds can be spent yet")]
    NoSpendableCoin,
    #[error("Node is not running")]
    NotRunning,
    #[error("Node is not ready")]
    NotServing,
    #[error("Nothing is left to send once the fee is paid")]
    NothingToSend,
    #[error("Another transaction spent these funds; check your balance")]
    OnchainConflicted,
    #[error("The on-chain send did not go through; try again")]
    OnchainFailed { reason: OnchainFailReason },
    #[error("Another invoice in this QR was already paid")]
    OtherAlreadyPaid,
    #[error("Another invoice in this QR is already in flight")]
    OtherAlreadyPending,
    #[error("Invoice is for another network")]
    OtherNetwork,
    #[error("Over the {max} this wallet can send on chain now")]
    OverMaximum { max: Sats },
    #[error("Can't pay your own invoice")]
    OwnInvoice,
    #[error("Could not check payment state; try again")]
    PaymentRead,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("Nothing was sent. Fee rate is now {estimate}.")]
    RateBelowEstimate { estimate: SatPerKvb },
    #[error("Could not save payment state; try again")]
    RecordFailed,
    #[error("Payment could not be sent; try again")]
    SendFailed,
    #[error("No route found; at most {} can be sent now, fees included", .limit.floored())]
    SendOverLimit { limit: Msat },
    #[error("The last channel change is still confirming; try again")]
    SpliceUnlocked,
    #[error("Invoice is no longer active; scan again")]
    Stale,
    #[error("Node is stopping")]
    Stopping,
    #[error("Payment status unknown; check your balance")]
    Unknown,
    #[error("Node did not take the payment")]
    Unsent(#[source] Unsent),
    #[error("Wallet is still connecting; try again")]
    Unusable,
}

pub(crate) fn failed_reason_copy(reason: Option<SendFailReason>) -> &'static str {
    match reason {
        None => "Payment failed; try again",
        Some(SendFailReason::BlindedPathCreationFailed) => {
            "Could not create a payment path; try again"
        }
        Some(SendFailReason::InvoiceRequestExpired) => "Invoice request expired; try again",
        Some(SendFailReason::InvoiceRequestRejected) => "Recipient rejected the invoice request",
        Some(SendFailReason::PaymentExpired) => "Payment expired before settling; try again",
        Some(SendFailReason::RecipientRejected) => "Recipient rejected the payment",
        Some(SendFailReason::RetriesExhausted) => "Payment failed after retries; try again",
        Some(SendFailReason::RouteNotFound) => "No route found within the fee limit",
        Some(SendFailReason::UnexpectedError) => "Payment failed unexpectedly; try again",
        Some(SendFailReason::UnknownRequiredFeatures) => "Recipient requires unsupported features",
        Some(SendFailReason::UserAbandoned) => "Payment was cancelled; try again",
    }
}

impl NoSend {
    /// Whether the failure is definitive and safe to retry without risking a double payment.
    #[must_use]
    pub const fn retryable(&self) -> bool {
        match self {
            Self::AlreadyPaid
            | Self::AlreadyPending
            | Self::AlreadyRecorded
            | Self::AmountGiven
            | Self::AmountMissing
            | Self::AmountOverLimit { .. }
            | Self::AmountZero
            | Self::BelowDust { .. }
            | Self::DirectVersionExhausted
            | Self::DuplicateInFlight
            | Self::DuplicateRaced
            | Self::Expired
            | Self::Locked
            | Self::NoChannel
            | Self::NoSpendableCoin
            | Self::NotRunning
            | Self::NotServing
            | Self::NothingToSend
            | Self::OnchainConflicted
            | Self::OtherAlreadyPaid
            | Self::OtherAlreadyPending
            | Self::OtherNetwork
            | Self::OverMaximum { .. }
            | Self::OwnInvoice
            | Self::PinDamaged
            | Self::RateBelowEstimate { .. }
            | Self::Stale
            | Self::Stopping
            | Self::Unknown => false,
            Self::Busy
            | Self::CloseUnresolved
            | Self::Failed { .. }
            | Self::Kv
            | Self::LspOffline
            | Self::NoRoute
            | Self::NoSnapshot
            | Self::OnchainFailed { .. }
            | Self::PaymentRead
            | Self::RecordFailed
            | Self::SendFailed
            | Self::SendOverLimit { .. }
            | Self::SpliceUnlocked
            | Self::Unsent(_)
            | Self::Unusable => true,
        }
    }

    /// Whether the parsed destination stays held, for a retry or a confirmed override.
    #[must_use]
    pub const fn keeps_slot(&self) -> bool {
        self.retryable()
            || matches!(
                self,
                Self::DuplicateInFlight | Self::RateBelowEstimate { .. }
            )
    }
}

/// Fee paid on a settled send, rounded up from 1,000 msat consistent with `Confirm`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendFee {
    Sats(PositiveSats),
    UnderOneSat,
    Unknown,
    Zero,
}

impl fmt::Display for SendFee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sats(sats) => write!(f, "Fee {sats}"),
            Self::UnderOneSat => f.write_str("Fee under 1 sat"),
            Self::Unknown => f.write_str("Fee unknown"),
            Self::Zero => f.write_str("Fee 0 sat"),
        }
    }
}

impl From<Option<Msat>> for SendFee {
    fn from(fee: Option<Msat>) -> Self {
        match fee {
            None => Self::Unknown,
            Some(Msat(0)) => Self::Zero,
            Some(Msat(1..1_000)) => Self::UnderOneSat,
            Some(msat) => PositiveSats::new(msat.ceiled()).map_or(Self::Zero, Self::Sats),
        }
    }
}

/// Routing fee a send would pay, as shown on [`PayScreen::Confirm`]; it never gates `Pay`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeeEstimate {
    Checking,
    /// Rounded up.
    Sats(PositiveSats),
    Unavailable,
    UnderOneSat,
    Zero,
}

impl fmt::Display for FeeEstimate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checking => f.write_str("Est. fee checking..."),
            Self::Sats(sats) => write!(f, "Est. fee {sats}"),
            Self::Unavailable => f.write_str("Est. fee unavailable"),
            Self::UnderOneSat => f.write_str("Est. fee <1 sat"),
            Self::Zero => f.write_str("Est. fee 0 sat"),
        }
    }
}

impl From<Msat> for FeeEstimate {
    fn from(fee: Msat) -> Self {
        match fee {
            Msat(0) => Self::Zero,
            Msat(1..1_000) => Self::UnderOneSat,
            msat => PositiveSats::new(msat.ceiled()).map_or(Self::Zero, Self::Sats),
        }
    }
}

/// Outcome of a send, shown on the sent screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SentPayment {
    Bolt11 {
        amount: Msat,
        fee: SendFee,
    },
    OnChain {
        /// What arrives at the address; `None` if the wallet did not record it.
        amount: Option<Sats>,
        fee: SendFee,
        txid: Txid,
    },
}

/// What a scanned QR payload asks to pay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParsedDestination {
    Bolt11(ParsedInvoice),
    OnChain(ParsedOnchain),
}

/// Sanitized parsed BOLT 11 invoice metadata displayed before sending.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedInvoice {
    pub amount: Option<Msat>,
    description: Option<String>,
    pub expires: Time,
}

impl ParsedInvoice {
    #[must_use]
    pub fn new(amount: Option<Msat>, description: Option<&str>, expires: Time) -> Self {
        Self {
            amount,
            description: description.and_then(sanitize_description),
            expires,
        }
    }

    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    #[must_use]
    pub const fn is_expired(&self, now: Time) -> bool {
        now.0.as_nanos() >= self.expires.0.as_nanos()
    }
}

fn sanitize_description(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(crate::text::cut(&collapsed, DESCRIPTION_MAX))
}

/// Result of tapping a button or key on a send screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PayTap {
    Back,
    Stay(PayScreen, Option<Request>),
}

/// The screens of the send flow (spec 01, Send flow).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PayScreen {
    Camera {
        started: Time,
    },
    CameraFailed {
        reason: CameraFail,
    },
    Confirm {
        amount: Msat,
        entered: Option<Typed>,
        entered_at: Time,
        expired: bool,
        fee_estimate: FeeEstimate,
        /// The ticket of the `EstimateFee` request this screen made.
        fee_ticket: Ticket,
        invoice: Box<ParsedInvoice>,
        max_fee: Msat,
        parse_ticket: Ticket,
        ready: bool,
    },
    /// The on-chain screens, boxed to keep the screen small on the stack.
    Onchain(Box<Onchain>),
    Parsing {
        asked: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
    SendAmount {
        amount: Option<Typed>,
        invoice: Box<ParsedInvoice>,
        parse_ticket: Ticket,
    },
    SendFailed {
        amount: Msat,
        entered: Option<Typed>,
        entered_at: Time,
        failure: NoSend,
        max_fee: Msat,
        parse_ticket: Ticket,
        ready: bool,
        ticket: Ticket,
    },
    Sending {
        amount: Msat,
        entered: Option<Typed>,
        entered_at: Time,
        max_fee: Msat,
        parse_ticket: Ticket,
        ready: bool,
        spinner: Spinner,
        ticket: Ticket,
    },
    Sent {
        amount: Msat,
        fee: SendFee,
    },
}

pub(crate) const fn guard_elapsed(entered_at: Time, now: Time) -> bool {
    now.0.saturating_sub(entered_at.0).as_nanos() >= CONFIRM_GUARD.as_nanos()
}

const fn timed_out(started: Time, now: Time, limit: Duration) -> bool {
    now.0.saturating_sub(started.0).as_nanos() >= limit.as_nanos()
}

impl PayScreen {
    #[must_use]
    pub const fn is_camera_open(&self) -> bool {
        matches!(self, Self::Camera { .. })
    }

    pub(crate) fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Camera { .. }
            | Self::CameraFailed { .. }
            | Self::Confirm { .. }
            | Self::SendAmount { .. }
            | Self::SendFailed { .. }
            | Self::Sent { .. } => None,
            Self::Onchain(onchain) => onchain.spinner_mut(),
            Self::Parsing { spinner, .. } | Self::Sending { spinner, .. } => {
                Some((SEND_SPINNER, spinner))
            }
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Camera { .. } | Self::Parsing { .. } | Self::Sent { .. } => {
                Bar::one(Button::Back)
            }
            Self::CameraFailed { .. } => Bar::two(Button::Back, Button::ScanAgain),
            Self::Confirm { expired: true, .. } => Bar::one(Button::Back),
            Self::Confirm {
                expired: false,
                ready,
                ..
            } => Bar::Two(
                Shown::Live(Button::Cancel),
                if *ready {
                    Shown::Live(Button::Pay)
                } else {
                    Shown::Muted(Button::Pay)
                },
            ),
            Self::Onchain(onchain) => onchain.bar(),
            Self::SendAmount { amount, .. } => Bar::Two(
                Shown::Live(Button::Back),
                if amount.is_some() {
                    Shown::Live(Button::Next)
                } else {
                    Shown::Muted(Button::Next)
                },
            ),
            Self::SendFailed { failure, ready, .. } => {
                if failure.retryable() {
                    Bar::Two(
                        Shown::Live(Button::Back),
                        if *ready {
                            Shown::Live(Button::TryAgain)
                        } else {
                            Shown::Muted(Button::TryAgain)
                        },
                    )
                } else {
                    Bar::one(Button::Back)
                }
            }
            Self::Sending { ready, .. } => Bar::One(if *ready {
                Shown::Live(Button::Back)
            } else {
                Shown::Muted(Button::Back)
            }),
        }
    }

    pub(crate) fn same_shown(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Camera { .. }, Self::Camera { .. }) => true,
            (Self::CameraFailed { reason: left }, Self::CameraFailed { reason: right }) => {
                left == right
            }
            (
                Self::Confirm {
                    amount: left_amount,
                    expired: left_expired,
                    fee_estimate: left_estimate,
                    invoice: left_invoice,
                    max_fee: left_fee,
                    ready: left_ready,
                    ..
                },
                Self::Confirm {
                    amount: right_amount,
                    expired: right_expired,
                    fee_estimate: right_estimate,
                    invoice: right_invoice,
                    max_fee: right_fee,
                    ready: right_ready,
                    ..
                },
            ) => {
                left_amount == right_amount
                    && left_expired == right_expired
                    && left_estimate == right_estimate
                    && left_invoice.description == right_invoice.description
                    && left_fee == right_fee
                    && left_ready == right_ready
            }
            (Self::Onchain(left), Self::Onchain(right)) => left.same_shown(right),
            (Self::Parsing { spinner: left, .. }, Self::Parsing { spinner: right, .. }) => {
                left == right
            }
            (
                Self::SendAmount {
                    amount: left_amount,
                    invoice: left_invoice,
                    ..
                },
                Self::SendAmount {
                    amount: right_amount,
                    invoice: right_invoice,
                    ..
                },
            ) => {
                left_amount == right_amount && left_invoice.description == right_invoice.description
            }
            (
                Self::SendFailed {
                    failure: left_failure,
                    ready: left_ready,
                    ..
                },
                Self::SendFailed {
                    failure: right_failure,
                    ready: right_ready,
                    ..
                },
            ) => left_failure == right_failure && left_ready == right_ready,
            (
                Self::Sending {
                    amount: left_amount,
                    ready: left_ready,
                    spinner: left_spinner,
                    ..
                },
                Self::Sending {
                    amount: right_amount,
                    ready: right_ready,
                    spinner: right_spinner,
                    ..
                },
            ) => {
                left_amount == right_amount
                    && left_ready == right_ready
                    && left_spinner == right_spinner
            }
            (
                Self::Sent {
                    amount: left_amount,
                    fee: left_fee,
                },
                Self::Sent {
                    amount: right_amount,
                    fee: right_fee,
                },
            ) => left_amount == right_amount && left_fee == right_fee,
            _ => false,
        }
    }

    /// The screen once answered, and the fee estimate or preflight it asks for if that opens `Confirm`.
    pub(crate) fn answered(
        self,
        answer: Answer,
        local: LocalRate,
        now: Time,
        next_ticket: Ticket,
    ) -> (Self, Option<Request>) {
        match (answer, self) {
            (
                Answer::EstimatedFee { estimate, ticket },
                Self::Confirm {
                    amount,
                    entered,
                    entered_at,
                    expired,
                    fee_estimate,
                    fee_ticket,
                    invoice,
                    max_fee,
                    parse_ticket,
                    ready,
                },
            ) => {
                let screen = Self::Confirm {
                    amount,
                    entered,
                    entered_at,
                    expired,
                    fee_estimate: if ticket == fee_ticket {
                        estimate
                    } else {
                        fee_estimate
                    },
                    fee_ticket,
                    invoice,
                    max_fee,
                    parse_ticket,
                    ready,
                };
                (screen, None)
            }
            (Answer::OnchainCustomPreflight { outcome, ticket }, Self::Onchain(onchain)) => (
                onchain.preflight_custom_answered(outcome, ticket, now),
                None,
            ),
            (Answer::OnchainTiersPreflight { outcome, ticket }, Self::Onchain(onchain)) => {
                (onchain.preflight_tiers_answered(outcome, ticket, now), None)
            }
            (
                Answer::Parsed { ticket, parsed },
                Self::Parsing {
                    ticket: asked,
                    asked: since,
                    ..
                },
            ) if ticket == asked && !timed_out(since, now, PARSE_TIMEOUT) => {
                opened(parsed, ticket, local, now, next_ticket)
            }
            (
                Answer::Sent { ticket, outcome },
                Self::Sending {
                    amount,
                    entered,
                    max_fee,
                    parse_ticket,
                    ticket: asked,
                    ..
                },
            ) if ticket == asked => {
                let failed = |failure| Self::SendFailed {
                    amount,
                    entered,
                    entered_at: now,
                    failure,
                    max_fee,
                    parse_ticket,
                    ready: false,
                    ticket,
                };
                let screen = match outcome {
                    Ok(SentPayment::Bolt11 { amount, fee }) => Self::Sent { amount, fee },
                    Ok(SentPayment::OnChain { .. }) => failed(NoSend::Unknown),
                    Err(failure) => failed(failure),
                };
                (screen, None)
            }
            (Answer::Sent { ticket, outcome }, Self::Onchain(onchain)) => {
                (onchain.sent(outcome, ticket, now), None)
            }
            (_, screen) => (screen, None),
        }
    }

    #[inline(never)]
    pub(crate) fn tapped(
        self,
        target: Target,
        local: LocalRate,
        now: Time,
        next_ticket: Ticket,
    ) -> PayTap {
        match (target, self) {
            (target, Self::Onchain(onchain)) => onchain.tapped(target, local, now, next_ticket),
            (
                Target::Button(Button::Back),
                Self::Camera { .. }
                | Self::CameraFailed { .. }
                | Self::Confirm { expired: true, .. }
                | Self::Parsing { .. }
                | Self::SendAmount { .. }
                | Self::SendFailed { .. }
                | Self::Sent { .. },
            )
            | (Target::Button(Button::Cancel), Self::Confirm { expired: false, .. }) => {
                PayTap::Back
            }
            (
                Target::Button(Button::Back),
                sending @ Self::Sending {
                    entered_at, ready, ..
                },
            ) => {
                if ready && guard_elapsed(entered_at, now) {
                    PayTap::Back
                } else {
                    PayTap::Stay(sending, None)
                }
            }
            (Target::Button(Button::ScanAgain), Self::CameraFailed { .. }) => {
                PayTap::Stay(Self::Camera { started: now }, None)
            }
            (
                Target::Key(key),
                Self::SendAmount {
                    amount,
                    invoice,
                    parse_ticket,
                },
            ) => tap_amount_key(amount, key, invoice, parse_ticket, now),
            (
                Target::Button(Button::Next),
                Self::SendAmount {
                    amount: Some(typed),
                    invoice,
                    parse_ticket,
                },
            ) => tap_amount_next(typed, invoice, parse_ticket, now, next_ticket),
            (Target::Button(Button::Pay), screen @ Self::Confirm { .. }) => {
                tap_confirm_pay(screen, now, next_ticket)
            }
            (Target::Button(Button::TryAgain), screen @ Self::SendFailed { .. }) => {
                tap_try_again(screen, now, next_ticket)
            }
            (_, screen) => PayTap::Stay(screen, None),
        }
    }

    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Camera { started } if timed_out(started, now, SCAN_TIMEOUT) => {
                Self::CameraFailed {
                    reason: CameraFail::Timeout,
                }
            }
            camera @ Self::Camera { .. } => camera,
            failed @ Self::CameraFailed { .. } => failed,
            Self::Confirm {
                amount,
                entered,
                entered_at,
                expired,
                fee_estimate,
                fee_ticket,
                invoice,
                max_fee,
                parse_ticket,
                ..
            } => Self::Confirm {
                amount,
                entered,
                entered_at,
                expired: expired || invoice.is_expired(now),
                fee_estimate,
                fee_ticket,
                invoice,
                max_fee,
                parse_ticket,
                ready: guard_elapsed(entered_at, now),
            },
            Self::Onchain(onchain) => onchain.ticked(now),
            Self::Parsing { asked, ticket, .. } => ticked_parsing(asked, ticket, now),
            Self::SendAmount {
                amount,
                invoice,
                parse_ticket,
            } => {
                if invoice.is_expired(now) {
                    Self::CameraFailed {
                        reason: CameraFail::Refused(NoParse::Expired),
                    }
                } else {
                    Self::SendAmount {
                        amount,
                        invoice,
                        parse_ticket,
                    }
                }
            }
            Self::SendFailed {
                amount,
                entered,
                entered_at,
                failure,
                max_fee,
                parse_ticket,
                ticket,
                ..
            } => Self::SendFailed {
                amount,
                entered,
                entered_at,
                failure,
                max_fee,
                parse_ticket,
                ready: guard_elapsed(entered_at, now),
                ticket,
            },
            Self::Sending {
                amount,
                entered,
                entered_at,
                max_fee,
                parse_ticket,
                ticket,
                ..
            } => Self::Sending {
                amount,
                entered,
                entered_at,
                max_fee,
                parse_ticket,
                ready: guard_elapsed(entered_at, now),
                spinner: Spinner::at(now),
                ticket,
            },
            sent @ Self::Sent { .. } => sent,
        }
    }
}

fn ticked_parsing(asked: Time, ticket: Ticket, now: Time) -> PayScreen {
    if timed_out(asked, now, PARSE_TIMEOUT) {
        PayScreen::CameraFailed {
            reason: CameraFail::Unanswered,
        }
    } else {
        PayScreen::Parsing {
            asked,
            spinner: Spinner::at(now),
            ticket,
        }
    }
}

fn tap_amount_key(
    amount: Option<Typed>,
    key: crate::keyboard::Key,
    invoice: Box<ParsedInvoice>,
    parse_ticket: Ticket,
    now: Time,
) -> PayTap {
    if invoice.is_expired(now) {
        PayTap::Stay(
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::Expired),
            },
            None,
        )
    } else {
        PayTap::Stay(
            PayScreen::SendAmount {
                amount: amount_entry::pressed(amount, key),
                invoice,
                parse_ticket,
            },
            None,
        )
    }
}

/// The screen a parse answer for `ticket` opens.
fn opened(
    parsed: Result<ParsedDestination, NoParse>,
    ticket: Ticket,
    local: LocalRate,
    now: Time,
    next_ticket: Ticket,
) -> (PayScreen, Option<Request>) {
    let refused = |error| {
        let reason = CameraFail::Refused(error);
        (PayScreen::CameraFailed { reason }, None)
    };
    match parsed {
        Err(error) => refused(error),
        Ok(ParsedDestination::OnChain(payee)) => {
            onchain::opened(payee, ticket, local, now, next_ticket)
                .unwrap_or_else(|| refused(NoParse::ZeroAmount))
        }
        Ok(ParsedDestination::Bolt11(invoice)) => match invoice.amount {
            Some(Msat(0)) => refused(NoParse::ZeroAmount),
            Some(amount) => {
                let invoice = Box::new(invoice);
                let (screen, request) =
                    open_confirm(amount, None, invoice, ticket, now, next_ticket);
                (screen, Some(request))
            }
            None => (
                PayScreen::SendAmount {
                    amount: None,
                    invoice: Box::new(invoice),
                    parse_ticket: ticket,
                },
                None,
            ),
        },
    }
}

/// `Confirm` as first shown, and the request for the fee estimate it waits on.
fn open_confirm(
    amount: Msat,
    entered: Option<Typed>,
    invoice: Box<ParsedInvoice>,
    parse_ticket: Ticket,
    now: Time,
    fee_ticket: Ticket,
) -> (PayScreen, Request) {
    let max_fee = default_routing_fee(amount);
    let screen = PayScreen::Confirm {
        amount,
        entered,
        entered_at: now,
        expired: invoice.is_expired(now),
        fee_estimate: FeeEstimate::Checking,
        fee_ticket,
        invoice,
        max_fee,
        parse_ticket,
        ready: false,
    };
    let request = Request::EstimateFee {
        amount: entered,
        epoch: PinEpoch::default(),
        max_fee,
        parse_ticket,
        ticket: fee_ticket,
    };
    (screen, request)
}

fn tap_amount_next(
    typed: Typed,
    invoice: Box<ParsedInvoice>,
    parse_ticket: Ticket,
    now: Time,
    next_ticket: Ticket,
) -> PayTap {
    if invoice.is_expired(now) {
        PayTap::Stay(
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::Expired),
            },
            None,
        )
    } else {
        let (screen, request) = open_confirm(
            Msat::from(typed),
            Some(typed),
            invoice,
            parse_ticket,
            now,
            next_ticket,
        );
        PayTap::Stay(screen, Some(request))
    }
}

fn tap_confirm_pay(screen: PayScreen, now: Time, next_ticket: Ticket) -> PayTap {
    let PayScreen::Confirm {
        amount,
        entered,
        entered_at,
        expired,
        fee_estimate,
        fee_ticket,
        invoice,
        max_fee,
        parse_ticket,
        ready,
    } = screen
    else {
        return PayTap::Stay(screen, None);
    };
    if invoice.is_expired(now) {
        PayTap::Stay(
            PayScreen::Confirm {
                amount,
                entered,
                entered_at,
                expired: true,
                fee_estimate,
                fee_ticket,
                invoice,
                max_fee,
                parse_ticket,
                ready,
            },
            None,
        )
    } else if !expired && ready && guard_elapsed(entered_at, now) {
        let request = Request::Send {
            amount: entered,
            epoch: PinEpoch::default(),
            max_fee,
            parse_ticket,
            ticket: next_ticket,
        };
        PayTap::Stay(
            PayScreen::Sending {
                amount,
                entered,
                entered_at: now,
                max_fee,
                parse_ticket,
                ready: false,
                spinner: Spinner::at(now),
                ticket: next_ticket,
            },
            Some(request),
        )
    } else {
        PayTap::Stay(
            PayScreen::Confirm {
                amount,
                entered,
                entered_at,
                expired,
                fee_estimate,
                fee_ticket,
                invoice,
                max_fee,
                parse_ticket,
                ready,
            },
            None,
        )
    }
}

fn tap_try_again(screen: PayScreen, now: Time, next_ticket: Ticket) -> PayTap {
    let PayScreen::SendFailed {
        amount,
        entered,
        entered_at,
        failure,
        max_fee,
        parse_ticket,
        ready,
        ticket,
    } = screen
    else {
        return PayTap::Stay(screen, None);
    };
    if failure.retryable() && ready && guard_elapsed(entered_at, now) {
        let request = Request::Send {
            amount: entered,
            epoch: PinEpoch::default(),
            max_fee,
            parse_ticket,
            ticket: next_ticket,
        };
        PayTap::Stay(
            PayScreen::Sending {
                amount,
                entered,
                entered_at: now,
                max_fee,
                parse_ticket,
                ready: false,
                spinner: Spinner::at(now),
                ticket: next_ticket,
            },
            Some(request),
        )
    } else {
        PayTap::Stay(
            PayScreen::SendFailed {
                amount,
                entered,
                entered_at,
                failure,
                max_fee,
                parse_ticket,
                ready,
                ticket,
            },
            None,
        )
    }
}

/// Draws the central 512x512 ROI corner guide over the 320x256 camera viewfinder (`y = 64..320`).
pub fn draw_roi_guide(frame: &mut Frame) {
    let style = PrimitiveStyle::with_stroke(ACCENT, ROI_STROKE);
    let segments = [
        (
            Point::new(ROI_LEFT, ROI_TOP),
            Point::new(ROI_LEFT + ROI_ARM, ROI_TOP),
        ),
        (
            Point::new(ROI_LEFT, ROI_TOP),
            Point::new(ROI_LEFT, ROI_TOP + ROI_ARM),
        ),
        (
            Point::new(ROI_RIGHT, ROI_TOP),
            Point::new(ROI_RIGHT - ROI_ARM, ROI_TOP),
        ),
        (
            Point::new(ROI_RIGHT, ROI_TOP),
            Point::new(ROI_RIGHT, ROI_TOP + ROI_ARM),
        ),
        (
            Point::new(ROI_LEFT, ROI_BOTTOM),
            Point::new(ROI_LEFT + ROI_ARM, ROI_BOTTOM),
        ),
        (
            Point::new(ROI_LEFT, ROI_BOTTOM),
            Point::new(ROI_LEFT, ROI_BOTTOM - ROI_ARM),
        ),
        (
            Point::new(ROI_RIGHT, ROI_BOTTOM),
            Point::new(ROI_RIGHT - ROI_ARM, ROI_BOTTOM),
        ),
        (
            Point::new(ROI_RIGHT, ROI_BOTTOM),
            Point::new(ROI_RIGHT, ROI_BOTTOM - ROI_ARM),
        ),
    ];
    for (start, end) in segments {
        let Ok(()) = Line::new(start, end).into_styled(style).draw(frame);
    }
}

/// A camera screen before its first preview: `title`, the hint and the corner guide.
pub(crate) fn draw_viewfinder(title: &str, frame: &mut Frame) {
    text(title, BODY_FONT, TEXT, CAMERA_TITLE_Y, frame);
    centred("Point at a QR code", BODY_FONT, MUTED, CAMERA_HINT_Y, frame);
    draw_roi_guide(frame);
}

/// Draws an amount headline rounded up when fractional, returning the next free row beneath it.
fn draw_amount(amount: Msat, frame: &mut Frame) -> i32 {
    let fractional = amount.0 % 1_000 != 0;
    let headline = if fractional {
        amount.ceiled()
    } else {
        amount.floored()
    };
    let font = figure(&headline.to_string(), TEXT, AMOUNT_TOP, frame);
    let mut y = AMOUNT_TOP + font.character_size.height.cast_signed() + 10;
    if fractional {
        text(&format!("exact {amount}"), BODY_FONT, MUTED, y, frame);
        y += LINE_HEIGHT;
    }
    y
}

#[inline(never)]
pub(crate) fn draw(pay: &PayScreen, body: Body, frame: &mut Frame) {
    match pay {
        PayScreen::Camera { .. } => draw_viewfinder("Scan", frame),
        PayScreen::CameraFailed { reason } => {
            body.failure(reason.title(), &reason.message(), frame);
        }
        PayScreen::Confirm {
            amount,
            expired,
            fee_estimate,
            invoice,
            max_fee,
            ..
        } => {
            title("Pay", TEXT, frame);
            let mut y = draw_amount(*amount, frame) + 6;
            if let Some(description) = invoice.description() {
                for line in wrap(description, columns(BODY_FONT, LINE), DESCRIPTION_ROWS) {
                    text(&line, BODY_FONT, TEXT, y, frame);
                    y += LINE_HEIGHT;
                }
                y += 6;
            }
            text(&fee_estimate.to_string(), BODY_FONT, MUTED, y, frame);
            y += LINE_HEIGHT;
            text(
                &format!("Max fee {}", max_fee.ceiled()),
                BODY_FONT,
                MUTED,
                y,
                frame,
            );
            if *expired {
                y += LINE_HEIGHT + 8;
                text("Invoice expired", BODY_FONT, BAD, y, frame);
            }
        }
        PayScreen::Onchain(onchain) => onchain.draw(body, frame),
        PayScreen::Parsing { spinner, .. } => {
            title("Checking", WAIT, frame);
            spinner.draw(SEND_SPINNER, frame);
        }
        PayScreen::SendAmount {
            amount, invoice, ..
        } => {
            amount_entry::draw_with_subtitle(*amount, invoice.description(), frame);
        }
        PayScreen::SendFailed { failure, .. } => {
            body.failure("Payment failed", &failure.to_string(), frame);
        }
        PayScreen::Sending {
            amount, spinner, ..
        } => {
            title("Sending", WAIT, frame);
            let _ = draw_amount(*amount, frame);
            spinner.draw(SEND_SPINNER, frame);
            centred(
                "Payment continues if you go back",
                BODY_FONT,
                MUTED,
                320,
                frame,
            );
        }
        PayScreen::Sent { amount, fee } => {
            title("Sent", GOOD, frame);
            let y = draw_amount(*amount, frame) + 6;
            text(&fee.to_string(), BODY_FONT, MUTED, y, frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::pin::PinEpoch;
    use proptest::prelude::*;

    use super::*;
    use crate::model::{Model, Network, Phase, Screen};
    use crate::touch::Touch;
    use crate::{Kept, Sats};

    const T0: Time = Time(Duration::from_secs(1_765_000_000));
    const EXPIRES: Time = Time(Duration::from_secs(1_765_003_600));

    fn running_pay(pay: PayScreen) -> Model {
        Model {
            backup_needed: false,
            battery: None,
            fused: false,
            fw: crate::model::workspace_version(),
            last_peers: None,
            last_synced_at: None,
            preferences: crate::mode::Preferences::default(),
            rates: std::sync::Arc::default(),
            network: Some(Network::Mutinynet),
            support_email: None,
            time_zone: crate::time_zone::TzOffset::default(),
            phase: Phase::Running {
                age: crate::model::Synced::at(None, T0),
                readings: crate::sample::running(),
                screen: Screen::Pay {
                    pay,
                    kept: Kept::Nothing,
                },
            },
            tickets: Ticket::default(),
            session: Box::default(),
            sweep_configured: false,
        }
    }

    fn fixed_confirm(amount: Msat, entered_at: Time, expires: Time, ready: bool) -> PayScreen {
        let invoice = ParsedInvoice::new(Some(amount), Some("Coffee\t\nfor  Alice"), expires);
        PayScreen::Confirm {
            amount,
            entered: None,
            entered_at,
            expired: invoice.is_expired(entered_at),
            fee_estimate: FeeEstimate::Checking,
            fee_ticket: Ticket(0),
            invoice: Box::new(invoice),
            max_fee: default_routing_fee(amount),
            parse_ticket: Ticket(1),
            ready,
        }
    }

    proptest! {
        #[test]
        fn default_routing_fee_matches_tender_core(amount in 0_u64..=100_000_000_000_u64) {
            let tender_amount = tender_core::amount::Msat(amount);
            let resolved = tender_core::fee_limit::MaxRoutingFee::resolve(None, None, tender_amount);
            prop_assert_eq!(default_routing_fee(Msat(amount)), Msat(resolved.0.0));
        }
    }

    #[test]
    fn scan_text_bounds_and_redacts_debug() {
        assert_eq!(ScanText::new(""), Err(ScanTextError::Empty));
        let too_long = "a".repeat(SCAN_TEXT_MAX + 1);
        assert_eq!(
            ScanText::new(too_long),
            Err(ScanTextError::TooLong {
                len: SCAN_TEXT_MAX + 1
            })
        );
        let secret = "lntbs500n1secretpayload";
        let text = ScanText::new(secret).unwrap();
        assert_eq!(text.as_str().len(), secret.len());
        assert_eq!(format!("{text:?}"), format!("ScanText({} B)", secret.len()));
        assert!(!format!("{text:?}").contains(secret));
    }

    #[test]
    fn confirm_guard_ignores_press_started_before_400ms_and_requires_fresh_press() {
        let model = running_pay(fixed_confirm(Msat(500_000), T0, EXPIRES, false));
        let pay_point = crate::button::RIGHT.center();
        let (touch, tapped) = Touch::Up.sampled(&model, Some(pay_point));
        assert_eq!(tapped, None);

        let after_guard = Time(T0.0 + CONFIRM_GUARD);
        let ready = model.ticked(after_guard);
        let (_, tapped) = touch.sampled(&ready, None);
        assert_eq!(tapped, None);

        let (touch, _) = Touch::Up.sampled(&ready, Some(pay_point));
        let (_, tapped) = touch.sampled(&ready, None);
        assert_eq!(tapped, Some(Target::Button(Button::Pay)));

        let (sent, req) = ready.tapped(Target::Button(Button::Pay), after_guard);
        assert_eq!(
            req,
            Some(Request::Send {
                epoch: PinEpoch::default(),
                amount: None,
                max_fee: default_routing_fee(Msat(500_000)),
                parse_ticket: Ticket(1),
                ticket: Ticket(0),
            })
        );
        assert!(matches!(
            sent.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Sending { ready: false, .. },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn sending_back_guard_requires_fresh_press_after_400ms() {
        let model = running_pay(PayScreen::Sending {
            amount: Msat(500_000),
            entered: None,
            entered_at: T0,
            max_fee: default_routing_fee(Msat(500_000)),
            parse_ticket: Ticket(1),
            ready: false,
            spinner: Spinner::at(T0),
            ticket: Ticket(2),
        });
        let back_point = crate::button::AREA.center();
        let (touch, tapped) = Touch::Up.sampled(&model, Some(back_point));
        assert_eq!(tapped, None);
        let (stayed, req) = model.clone().tapped(Target::Button(Button::Back), T0);
        assert_eq!(req, None);
        assert!(matches!(
            stayed.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Sending { ready: false, .. },
                    ..
                },
                ..
            }
        ));

        let after_guard = Time(T0.0 + CONFIRM_GUARD);
        let ready = model.ticked(after_guard);
        let (_, tapped) = touch.sampled(&ready, None);
        assert_eq!(tapped, None);

        let (touch, _) = Touch::Up.sampled(&ready, Some(back_point));
        let (_, tapped) = touch.sampled(&ready, None);
        assert_eq!(tapped, Some(Target::Button(Button::Back)));
        let (returned, req) = ready.tapped(Target::Button(Button::Back), after_guard);
        assert_eq!(req, None);
        assert!(matches!(
            returned.phase,
            Phase::Running {
                screen: Screen::Status(Kept::Nothing),
                ..
            }
        ));
    }

    #[test]
    fn send_failed_try_again_guard_resends_exact_amount_and_fee_under_fresh_ticket() {
        let entered = Typed::try_from(Sats(300)).ok();
        let max_fee = default_routing_fee(Msat(300_000));
        let mut model = running_pay(PayScreen::SendFailed {
            amount: Msat(300_000),
            entered,
            entered_at: T0,
            failure: NoSend::NoRoute,
            max_fee,
            parse_ticket: Ticket(1),
            ready: false,
            ticket: Ticket(2),
        });
        model.tickets = Ticket(3);

        let retry_point = crate::button::RIGHT.center();
        let (touch, tapped) = Touch::Up.sampled(&model, Some(retry_point));
        assert_eq!(tapped, None);
        let (_, early_req) = model.clone().tapped(Target::Button(Button::TryAgain), T0);
        assert_eq!(early_req, None);

        let after_guard = Time(T0.0 + CONFIRM_GUARD);
        let ready = model.ticked(after_guard);
        let (_, tapped) = touch.sampled(&ready, None);
        assert_eq!(tapped, None);

        let (touch, _) = Touch::Up.sampled(&ready, Some(retry_point));
        let (_, tapped) = touch.sampled(&ready, None);
        assert_eq!(tapped, Some(Target::Button(Button::TryAgain)));
        let (resent, req) = ready.tapped(Target::Button(Button::TryAgain), after_guard);
        assert_eq!(
            req,
            Some(Request::Send {
                epoch: PinEpoch::default(),
                amount: entered,
                max_fee,
                parse_ticket: Ticket(1),
                ticket: Ticket(3),
            })
        );
        assert_eq!(resent.tickets, Ticket(4));
        assert!(matches!(
            resent.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Sending {
                        ready: false,
                        ticket: Ticket(3),
                        ..
                    },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn fee_estimate_rounds_up_from_one_sat() {
        let sats = |sats| PositiveSats::new(Sats(sats)).map(FeeEstimate::Sats);
        assert_eq!(
            [0, 1, 999, 1_000, 1_001].map(|msat| Some(FeeEstimate::from(Msat(msat)))),
            [
                Some(FeeEstimate::Zero),
                Some(FeeEstimate::UnderOneSat),
                Some(FeeEstimate::UnderOneSat),
                sats(1),
                sats(2),
            ]
        );
    }

    #[test]
    fn amount_entry_next_opens_confirm_and_asks_for_the_estimate_of_the_typed_amount() {
        let mut model = running_pay(PayScreen::SendAmount {
            amount: Typed::try_from(Sats(300)).ok(),
            invoice: Box::new(ParsedInvoice::new(None, None, EXPIRES)),
            parse_ticket: Ticket(1),
        });
        model.tickets = Ticket(3);
        let (model, request) = model.tapped(Target::Button(Button::Next), T0);
        assert_eq!(
            request,
            Some(Request::EstimateFee {
                epoch: PinEpoch::default(),
                amount: Typed::try_from(Sats(300)).ok(),
                max_fee: default_routing_fee(Msat(300_000)),
                parse_ticket: Ticket(1),
                ticket: Ticket(3),
            })
        );
        assert_eq!(model.tickets, Ticket(4));
        assert!(matches!(
            model.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Confirm {
                        fee_estimate: FeeEstimate::Checking,
                        fee_ticket: Ticket(3),
                        ..
                    },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn only_the_confirm_screens_own_estimate_is_shown_and_redraws() {
        let checking = running_pay(fixed_confirm(Msat(500_000), T0, EXPIRES, true));
        let estimated = |ticket| Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket,
        };
        let (stale, request) = checking.clone().answered(estimated(Ticket(9)), T0);
        assert_eq!((&stale, request), (&checking, None));

        let (current, request) = checking.clone().answered(estimated(Ticket(0)), T0);
        assert_eq!(request, None);
        assert!(!current.same_shown(&checking));
        assert!(matches!(
            current.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Confirm {
                        fee_estimate: FeeEstimate::Unavailable,
                        ..
                    },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn pay_never_waits_on_the_fee_estimate() {
        let after_guard = Time(T0.0 + CONFIRM_GUARD);
        let estimates = [
            FeeEstimate::Checking,
            FeeEstimate::from(Msat(2_000)),
            FeeEstimate::Unavailable,
            FeeEstimate::UnderOneSat,
            FeeEstimate::Zero,
        ];
        for estimate in estimates {
            let model = running_pay(fixed_confirm(Msat(500_000), T0, EXPIRES, false));
            let (model, _) = model.answered(
                Answer::EstimatedFee {
                    estimate,
                    ticket: Ticket(0),
                },
                T0,
            );
            let (_, request) = model
                .ticked(after_guard)
                .tapped(Target::Button(Button::Pay), after_guard);
            assert!(
                matches!(request, Some(Request::Send { .. })),
                "{estimate:?}: {request:?}"
            );
        }
    }

    #[test]
    fn parsed_answer_routes_zero_fixed_and_amountless() {
        let parsing = PayScreen::Parsing {
            asked: T0,
            spinner: Spinner::at(T0),
            ticket: Ticket(1),
        };
        let zero = parsing.clone().answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::Bolt11(ParsedInvoice::new(
                    Some(Msat(0)),
                    None,
                    EXPIRES,
                ))),
                ticket: Ticket(1),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(2),
        );
        assert_eq!(
            zero,
            (
                PayScreen::CameraFailed {
                    reason: CameraFail::Refused(NoParse::ZeroAmount),
                },
                None
            )
        );

        let fixed = parsing.clone().answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::Bolt11(ParsedInvoice::new(
                    Some(Msat(500_500)),
                    None,
                    EXPIRES,
                ))),
                ticket: Ticket(1),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(2),
        );
        assert_eq!(
            fixed.1,
            Some(Request::EstimateFee {
                epoch: PinEpoch::default(),
                amount: None,
                max_fee: default_routing_fee(Msat(500_500)),
                parse_ticket: Ticket(1),
                ticket: Ticket(2),
            })
        );
        assert_eq!(
            fixed.0,
            PayScreen::Confirm {
                amount: Msat(500_500),
                entered: None,
                entered_at: T0,
                expired: false,
                fee_estimate: FeeEstimate::Checking,
                fee_ticket: Ticket(2),
                invoice: Box::new(ParsedInvoice::new(Some(Msat(500_500)), None, EXPIRES)),
                max_fee: default_routing_fee(Msat(500_500)),
                parse_ticket: Ticket(1),
                ready: false,
            }
        );

        let amountless = parsing.answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::Bolt11(ParsedInvoice::new(
                    None, None, EXPIRES,
                ))),
                ticket: Ticket(1),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(2),
        );
        assert_eq!(
            amountless,
            (
                PayScreen::SendAmount {
                    amount: None,
                    invoice: Box::new(ParsedInvoice::new(None, None, EXPIRES)),
                    parse_ticket: Ticket(1),
                },
                None
            )
        );
    }

    #[test]
    fn scan_and_parse_timeouts_move_to_camera_failed() {
        let ms = Duration::from_millis(1);
        let camera = PayScreen::Camera { started: T0 };
        assert_eq!(
            camera
                .clone()
                .ticked(Time(T0.0 + SCAN_TIMEOUT.saturating_sub(ms))),
            camera
        );
        assert_eq!(
            camera.ticked(Time(T0.0 + SCAN_TIMEOUT)),
            PayScreen::CameraFailed {
                reason: CameraFail::Timeout,
            }
        );

        let parsing = PayScreen::Parsing {
            asked: T0,
            spinner: Spinner::at(T0),
            ticket: Ticket(1),
        };
        let just_before = Time(T0.0 + PARSE_TIMEOUT.saturating_sub(ms));
        assert!(matches!(
            parsing.clone().ticked(just_before),
            PayScreen::Parsing {
                ticket: Ticket(1),
                ..
            }
        ));
        assert_eq!(
            parsing.ticked(Time(T0.0 + PARSE_TIMEOUT)),
            PayScreen::CameraFailed {
                reason: CameraFail::Unanswered,
            }
        );
    }

    #[test]
    fn confirm_guard_stays_muted_when_clock_steps_backward() {
        let earlier = Time(T0.0.saturating_sub(Duration::from_secs(5)));
        let screen = fixed_confirm(Msat(500_000), T0, EXPIRES, false).ticked(earlier);
        assert_eq!(
            screen.bar(),
            Bar::Two(Shown::Live(Button::Cancel), Shown::Muted(Button::Pay))
        );
        let PayTap::Stay(_, req) = screen.tapped(
            Target::Button(Button::Pay),
            LocalRate::Unwanted,
            earlier,
            Ticket(2),
        ) else {
            panic!("expected stay");
        };
        assert_eq!(req, None);
    }

    #[test]
    fn send_amount_and_confirm_check_live_expiry_on_tick_and_tap() {
        let amountless = PayScreen::SendAmount {
            amount: Typed::try_from(Sats(300)).ok(),
            invoice: Box::new(ParsedInvoice::new(None, None, EXPIRES)),
            parse_ticket: Ticket(1),
        };
        let PayTap::Stay(expired, req) = amountless.clone().tapped(
            Target::Button(Button::Next),
            LocalRate::Unwanted,
            EXPIRES,
            Ticket(2),
        ) else {
            panic!("expected stay");
        };
        assert_eq!(req, None);
        assert_eq!(
            expired,
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::Expired)
            }
        );
        assert_eq!(
            amountless.ticked(EXPIRES),
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::Expired)
            }
        );

        let confirm = fixed_confirm(Msat(500_000), T0, EXPIRES, true);
        let PayTap::Stay(expired_confirm, req) = confirm.tapped(
            Target::Button(Button::Pay),
            LocalRate::Unwanted,
            EXPIRES,
            Ticket(2),
        ) else {
            panic!("expected stay");
        };
        assert_eq!(req, None);
        assert_eq!(expired_confirm.bar(), Bar::one(Button::Back));
    }

    #[test]
    fn send_fee_and_limit_copy_round_in_safe_direction() {
        assert_eq!(SendFee::from(None), SendFee::Unknown);
        assert_eq!(SendFee::from(Some(Msat(0))), SendFee::Zero);
        assert_eq!(SendFee::from(Some(Msat(1))), SendFee::UnderOneSat);
        assert_eq!(SendFee::from(Some(Msat(999))), SendFee::UnderOneSat);
        assert_eq!(
            SendFee::from(Some(Msat(1_001))),
            SendFee::Sats(PositiveSats::new(Sats(2)).unwrap())
        );
        for (fee, copy) in [
            (None, "Fee unknown"),
            (Some(Msat(0)), "Fee 0 sat"),
            (Some(Msat(999)), "Fee under 1 sat"),
            (Some(Msat(1_001)), "Fee 2 sat"),
        ] {
            assert_eq!(SendFee::from(fee).to_string(), copy);
        }
        assert_eq!(
            NoSend::AmountOverLimit { limit: Msat(1_999) }.to_string(),
            "Over the 1 sat this wallet can send now, fees included"
        );
        assert_eq!(
            NoSend::SendOverLimit { limit: Msat(2_999) }.to_string(),
            "No route found; at most 2 sat can be sent now, fees included"
        );
        assert_eq!(
            NoSend::RecordFailed.to_string(),
            "Could not save payment state; try again"
        );
        assert_eq!(
            NoSend::SendFailed.to_string(),
            "Payment could not be sent; try again"
        );
    }

    #[test]
    fn retryable_classification_matches_contract() {
        let terminal = [
            NoSend::AlreadyPaid,
            NoSend::AlreadyPending,
            NoSend::AlreadyRecorded,
            NoSend::AmountGiven,
            NoSend::AmountMissing,
            NoSend::AmountOverLimit { limit: Msat(0) },
            NoSend::AmountZero,
            NoSend::DuplicateRaced,
            NoSend::Expired,
            NoSend::NoChannel,
            NoSend::NotRunning,
            NoSend::NotServing,
            NoSend::OtherAlreadyPaid,
            NoSend::OtherAlreadyPending,
            NoSend::OtherNetwork,
            NoSend::OwnInvoice,
            NoSend::Stale,
            NoSend::Stopping,
            NoSend::Unknown,
        ];
        let retryable = [
            NoSend::Busy,
            NoSend::Failed { reason: None },
            NoSend::Kv,
            NoSend::NoRoute,
            NoSend::NoSnapshot,
            NoSend::PaymentRead,
            NoSend::RecordFailed,
            NoSend::SendFailed,
            NoSend::SendOverLimit { limit: Msat(0) },
            NoSend::Unsent(Unsent::Full),
            NoSend::Unusable,
        ];
        assert!(terminal.iter().all(|err| !err.retryable()));
        assert!(retryable.iter().all(NoSend::retryable));
    }

    #[test]
    fn overrides_keep_the_destination_without_counting_as_retries() {
        let rate = SatPerKvb::MIN;
        for failure in [
            NoSend::DuplicateInFlight,
            NoSend::RateBelowEstimate { estimate: rate },
        ] {
            assert!(!failure.retryable(), "{failure:?}");
            assert!(failure.keeps_slot(), "{failure:?}");
        }
        for failure in [
            NoSend::BelowDust { limit: Sats(1) },
            NoSend::DirectVersionExhausted,
            NoSend::NoSpendableCoin,
            NoSend::NothingToSend,
            NoSend::OnchainConflicted,
            NoSend::OverMaximum { max: Sats(1) },
        ] {
            assert!(!failure.retryable(), "{failure:?}");
            assert!(!failure.keeps_slot(), "{failure:?}");
        }
        for failure in [
            NoSend::CloseUnresolved,
            NoSend::LspOffline,
            NoSend::OnchainFailed {
                reason: OnchainFailReason::Unknown,
            },
            NoSend::SpliceUnlocked,
        ] {
            assert!(failure.retryable(), "{failure:?}");
            assert!(failure.keeps_slot(), "{failure:?}");
        }
    }

    #[test]
    fn description_is_sanitized_and_bounded() {
        let invoice = ParsedInvoice::new(Some(Msat(1_000)), Some("  \t\n  "), EXPIRES);
        assert_eq!(invoice.description(), None);
        let long = format!("hi\n\t{}", "x".repeat(DESCRIPTION_MAX + 20));
        let parsed = ParsedInvoice::new(Some(Msat(1_000)), Some(&long), EXPIRES);
        let desc = parsed.description().unwrap();
        assert!(desc.chars().count() <= DESCRIPTION_MAX);
        assert!(desc.ends_with("..."));
        assert!(!desc.chars().any(char::is_control));
    }
}
