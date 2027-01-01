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
use crate::keyboard::{self, Key, Typing};
use crate::layout::{BODY, Body, LINE, LINE_HEIGHT, SUBTITLE, centred, figure, text, title};
use crate::model::Time;
use crate::onchain::{self, Onchain, OnchainFailReason, ParsedOnchain, SatPerKvb};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::style::{ACCENT, BAD, BODY_FONT, GOOD, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, cut, wrap};

/// Mutes confirmations on entry against stray taps (spec 01, On-chain send flow).
pub const CONFIRM_GUARD: Duration = Duration::from_millis(400);
/// Maximum displayed length of a sanitized invoice description.
pub const DESCRIPTION_MAX: usize = 160;
/// Maximum wait for the node to answer `ParseInvoice`, outlasting Tender's 15 s LNURL deadline.
pub const PARSE_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum UTF-8 byte length of a Lightning Address or LNURL host label.
pub const PAY_TARGET_MAX: usize = 256;
/// Maximum wait for local BOLT 11 Send-All preparation.
pub const PREPARE_BOLT11_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum wait for LNURL-pay invoice preparation, outlasting Tender's 15 s LNURL deadline.
pub const PREPARE_LNURL_TIMEOUT: Duration = Duration::from_secs(20);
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
            Self::HumanReadableName => "BIP 353 names can't be paid yet",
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
    #[error("Recipient amount range is invalid")]
    InvalidRange,
    #[error("Lightning address check busy; try again")]
    LnurlBusy,
    #[error("Recipient service gave an invalid response")]
    LnurlRejected,
    #[error("Recipient service refused the request")]
    LnurlService,
    #[error("Lightning address check timed out")]
    LnurlTimedOut,
    #[error("Could not reach Lightning address")]
    LnurlUnavailable,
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
    #[error("Lightning address is too long")]
    TooLong,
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

impl NoParse {
    /// Address-specific wording shown inline on [`PayScreen::TypeAddress`].
    #[must_use]
    pub fn typed_message(&self) -> String {
        match self {
            Self::Busy => "Still checking the last address; try again".to_owned(),
            Self::Malformed => "Not a valid Lightning address".to_owned(),
            Self::Parser => "Could not read this address".to_owned(),
            Self::Unsent(_) => "Node did not take the address".to_owned(),
            _ => self.to_string(),
        }
    }

    /// Maps a fixed-amount LNURL preparation refusal back into the parse error domain.
    #[must_use]
    pub const fn from_prepare(error: NoPrepare) -> Self {
        match error {
            NoPrepare::BelowMinimum { .. }
            | NoPrepare::InsufficientForFee
            | NoPrepare::NothingToSend => Self::AmountOverLimit { limit: Msat(0) },
            NoPrepare::Busy => Self::LnurlBusy,
            NoPrepare::Clock => Self::Clock,
            NoPrepare::Expired => Self::Expired,
            NoPrepare::InvalidRange => Self::InvalidRange,
            NoPrepare::Locked => Self::Locked,
            NoPrepare::NoChannel => Self::NoChannel,
            NoPrepare::NotServing => Self::NotServing,
            NoPrepare::PinDamaged => Self::PinDamaged,
            NoPrepare::Refused | NoPrepare::Stale => Self::LnurlRejected,
            NoPrepare::Service => Self::LnurlService,
            NoPrepare::Stopping => Self::Stopping,
            NoPrepare::TimedOut => Self::LnurlTimedOut,
            NoPrepare::Unavailable => Self::LnurlUnavailable,
            NoPrepare::Unsent(unsent) => Self::Unsent(unsent),
            NoPrepare::Unsupported => Self::UnsupportedMethod(UnsupportedMethod::HumanReadableName),
            NoPrepare::WrongNetwork => Self::WrongNetwork,
        }
    }
}

/// Exhaustive, input-redacted preparation refusals for LNURL-pay and BOLT 11 Send-All.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoPrepare {
    #[error("Need at least {} to send", .needed.ceiled())]
    BelowMinimum { needed: Msat },
    #[error("Another address check is running; try again")]
    Busy,
    #[error("Board clock is not set")]
    Clock,
    #[error("This invoice has expired")]
    Expired,
    #[error("Not enough balance to cover routing fee")]
    InsufficientForFee,
    #[error("Recipient amount range is invalid")]
    InvalidRange,
    #[error("Locked: enter the PIN again")]
    Locked,
    #[error("No funds ready to send yet")]
    NoChannel,
    #[error("Node is not ready")]
    NotServing,
    #[error("No spendable Lightning balance")]
    NothingToSend,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("Could not prepare payment; try again")]
    Refused,
    #[error("Recipient service refused the request")]
    Service,
    #[error("Destination expired; scan again")]
    Stale,
    #[error("Node is stopping")]
    Stopping,
    #[error("Recipient took too long; try again")]
    TimedOut,
    #[error("Could not fetch invoice; try again")]
    Unavailable,
    #[error("Node did not take the request")]
    Unsent(#[source] Unsent),
    #[error("BIP 353 names can't be paid yet")]
    Unsupported,
    #[error("Recipient is on another network")]
    WrongNetwork,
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

/// Bounded display target (`user@domain` or LUD-06 host), redacted in `Debug`.
#[derive(Clone, Eq, PartialEq)]
pub struct PayTargetText(String);

impl PayTargetText {
    pub fn new(raw: &str) -> Result<Self, NoParse> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
            return Err(NoParse::Malformed);
        }
        if trimmed.len() > PAY_TARGET_MAX {
            return Err(NoParse::TooLong);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Fixed valid sample text for UI golden fixtures.
    pub(crate) fn sample(raw: &str) -> Self {
        Self(raw.to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Fits the target in `max_cols`, keeping the end of the host and always showing the domain
    /// so a long prefix or user part cannot spoof another domain.
    #[must_use]
    pub fn display_fit(&self, max_cols: usize) -> String {
        if self.0.chars().count() <= max_cols {
            return self.0.clone();
        }
        match self.0.rsplit_once('@') {
            Some((user, domain)) => {
                let domain_chars = domain.chars().count();
                if domain_chars.saturating_add(4) <= max_cols {
                    let keep_user = max_cols - domain_chars - 4;
                    let prefix: String = user.chars().take(keep_user).collect();
                    format!("{prefix}...@{domain}")
                } else if domain_chars.saturating_add(3) <= max_cols {
                    format!("...{domain}")
                } else {
                    cut_end(domain, max_cols)
                }
            }
            None => cut_end(&self.0, max_cols),
        }
    }
}

fn cut_end(text: &str, max_cols: usize) -> String {
    let total = text.chars().count();
    if total <= max_cols {
        return text.to_owned();
    }
    if max_cols <= 3 {
        return text.chars().skip(total - max_cols).collect();
    }
    let keep = max_cols - 3;
    let tail: String = text.chars().skip(total - keep).collect();
    format!("...{tail}")
}

impl fmt::Debug for PayTargetText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PayTargetText(<redacted>)")
    }
}

impl fmt::Display for PayTargetText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Sanitized resolved LNURL-pay / Lightning Address metadata displayed before sending.
#[derive(Clone, Eq, PartialEq)]
pub struct ParsedLnurl {
    description: Option<String>,
    pub max_sendable: Msat,
    pub min_sendable: Msat,
    pub target: PayTargetText,
}

impl ParsedLnurl {
    #[must_use]
    pub fn new(
        target: PayTargetText,
        min_sendable: Msat,
        max_sendable: Msat,
        description: Option<&str>,
    ) -> Self {
        Self {
            description: description.and_then(sanitize_description),
            max_sendable,
            min_sendable,
            target,
        }
    }

    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The exact whole-satoshi amount when `min_sendable == max_sendable`.
    #[must_use]
    pub const fn fixed_whole_sat(&self) -> Option<Msat> {
        if self.min_sendable.0 == self.max_sendable.0
            && self.min_sendable.0 > 0
            && self.min_sendable.0.is_multiple_of(1_000)
        {
            Some(self.min_sendable)
        } else {
            None
        }
    }

    /// Inclusive whole-satoshi bounds `[min, max]` that fit within `[min_sendable, max_sendable]`.
    #[must_use]
    pub const fn whole_sat_bounds(&self) -> Option<(Sats, Sats)> {
        if self.min_sendable.0 > self.max_sendable.0 {
            return None;
        }
        let min_ceil = self.min_sendable.0.div_ceil(1_000);
        let min_sat = if min_ceil == 0 { 1 } else { min_ceil };
        let max_sat = self.max_sendable.0 / 1_000;
        if min_sat <= max_sat {
            Some((Sats(min_sat), Sats(max_sat)))
        } else {
            None
        }
    }
}

impl fmt::Debug for ParsedLnurl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedLnurl")
            .field("description", &"<redacted>")
            .field("max_sendable", &self.max_sendable)
            .field("min_sendable", &self.min_sendable)
            .field("target", &self.target)
            .finish()
    }
}

/// What a scanned QR payload or typed address asks to pay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParsedDestination {
    Bolt11(ParsedInvoice),
    Lnurl(ParsedLnurl),
    OnChain(ParsedOnchain),
}

/// Amount requested when preparing an LNURL-pay invoice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LightningSendAmount {
    All,
    Exact(Msat),
}

/// Exact payment consent carried by `Request::Send` so invalid send states are unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendConsent {
    AmountlessBolt11(Msat),
    FixedBolt11,
    PreparedLnurl {
        amount: Msat,
        prepare_ticket: Ticket,
    },
}

/// What destination a routing-fee estimate targets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EstimateTarget {
    Bolt11 { amount: Option<Msat> },
    Lnurl { prepare_ticket: Ticket },
}

/// Prepared Lightning send quote returned by `PrepareBolt11SendAll` or `PrepareLnurl`.
#[derive(Clone, Eq, PartialEq)]
pub struct PreparedLightningQuote {
    pub amount: Msat,
    pub clamped: bool,
    description: Option<String>,
    pub expires: Option<Time>,
    pub max_fee: Msat,
}

impl PreparedLightningQuote {
    #[must_use]
    pub fn new(
        amount: Msat,
        max_fee: Msat,
        clamped: bool,
        expires: Option<Time>,
        description: Option<&str>,
    ) -> Self {
        Self {
            amount,
            clamped,
            description: description.and_then(sanitize_description),
            expires,
            max_fee,
        }
    }

    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
}

impl fmt::Debug for PreparedLightningQuote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedLightningQuote")
            .field("amount", &self.amount)
            .field("clamped", &self.clamped)
            .field("description", &"<redacted>")
            .field("expires", &self.expires)
            .field("max_fee", &self.max_fee)
            .finish()
    }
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
    Some(cut(&collapsed, DESCRIPTION_MAX))
}

/// Where a `ParseInvoice` request originated, so refusals and timeouts return cleanly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParseOrigin {
    Camera,
    Typed(Box<Typing>),
}

/// Destination held by [`PayScreen::SendAmount`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SendAmountTarget {
    Bolt11(Box<ParsedInvoice>),
    Lnurl(Box<ParsedLnurl>),
}

/// What [`PayScreen::Preparing`] is waiting on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrepareKind {
    Bolt11SendAll { invoice: Box<ParsedInvoice> },
    Lnurl { info: Box<ParsedLnurl> },
}

impl PrepareKind {
    const fn timeout(&self) -> Duration {
        match self {
            Self::Bolt11SendAll { .. } => PREPARE_BOLT11_TIMEOUT,
            Self::Lnurl { .. } => PREPARE_LNURL_TIMEOUT,
        }
    }
}

/// Where [`PayScreen::Preparing`] returns on cancel, timeout, or refusal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrepareBack {
    FixedFromCamera,
    FixedFromTyped(Box<Typing>),
    SendAmount { amount: Option<Typed> },
}

/// LNURL destination details displayed on [`PayScreen::Confirm`], boxed to keep `PayScreen` small.
#[derive(Clone, Eq, PartialEq)]
pub struct ConfirmLnurl {
    pub description: Option<String>,
    pub expires: Time,
    pub target: PayTargetText,
}

impl fmt::Debug for ConfirmLnurl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmLnurl")
            .field("description", &"<redacted>")
            .field("expires", &self.expires)
            .field("target", &self.target)
            .finish()
    }
}

/// Destination displayed on [`PayScreen::Confirm`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfirmTarget {
    Bolt11(Box<ParsedInvoice>),
    Lnurl(Box<ConfirmLnurl>),
}

impl ConfirmTarget {
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        match self {
            Self::Bolt11(invoice) => invoice.description(),
            Self::Lnurl(lnurl) => lnurl.description.as_deref(),
        }
    }

    #[must_use]
    pub const fn is_expired(&self, now: Time) -> bool {
        match self {
            Self::Bolt11(invoice) => invoice.is_expired(now),
            Self::Lnurl(lnurl) => now.0.as_nanos() >= lnurl.expires.0.as_nanos(),
        }
    }

    #[must_use]
    pub const fn lnurl_target(&self) -> Option<&PayTargetText> {
        match self {
            Self::Bolt11(_) => None,
            Self::Lnurl(lnurl) => Some(&lnurl.target),
        }
    }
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
        clamped: bool,
        consent: SendConsent,
        entered_at: Time,
        expired: bool,
        fee_estimate: FeeEstimate,
        /// The ticket of the `EstimateFee` request this screen made.
        fee_ticket: Ticket,
        max_fee: Msat,
        parse_ticket: Ticket,
        ready: bool,
        target: ConfirmTarget,
    },
    /// The on-chain screens, boxed to keep the screen small on the stack.
    Onchain(Box<Onchain>),
    Parsing {
        asked: Time,
        origin: ParseOrigin,
        spinner: Spinner,
        ticket: Ticket,
    },
    Preparing {
        asked: Time,
        back: PrepareBack,
        kind: PrepareKind,
        parse_ticket: Ticket,
        spinner: Spinner,
        ticket: Ticket,
    },
    SendAmount {
        amount: Option<Typed>,
        notice: Option<NoPrepare>,
        parse_ticket: Ticket,
        target: SendAmountTarget,
    },
    SendFailed {
        amount: Msat,
        consent: SendConsent,
        entered_at: Time,
        failure: NoSend,
        max_fee: Msat,
        parse_ticket: Ticket,
        ready: bool,
        ticket: Ticket,
    },
    Sending {
        amount: Msat,
        consent: SendConsent,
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
    TypeAddress {
        notice: Option<NoParse>,
        typing: Box<Typing>,
    },
}

pub(crate) const fn guard_elapsed(entered_at: Time, now: Time) -> bool {
    now.0.saturating_sub(entered_at.0).as_nanos() >= CONFIRM_GUARD.as_nanos()
}

const fn timed_out(started: Time, now: Time, limit: Duration) -> bool {
    now.0.saturating_sub(started.0).as_nanos() >= limit.as_nanos()
}

fn send_amount_next_live(amount: Option<Typed>, target: &SendAmountTarget) -> bool {
    let Some(typed) = amount else {
        return false;
    };
    match target {
        SendAmountTarget::Bolt11(_) => true,
        SendAmountTarget::Lnurl(info) => info.whole_sat_bounds().is_some_and(|(min, max)| {
            let sats = Sats::from(typed).0;
            sats >= min.0 && sats <= max.0
        }),
    }
}

impl PayScreen {
    #[must_use]
    pub const fn is_camera_open(&self) -> bool {
        matches!(self, Self::Camera { .. })
    }

    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match self {
            Self::Onchain(onchain) => onchain.at(point),
            Self::SendAmount { amount, .. } => amount_entry::at(*amount, point).map(Target::Key),
            Self::TypeAddress { typing, .. } => {
                keyboard::at(typing.layer, false, point).map(Target::Key)
            }
            Self::Camera { .. }
            | Self::CameraFailed { .. }
            | Self::Confirm { .. }
            | Self::Parsing { .. }
            | Self::Preparing { .. }
            | Self::SendFailed { .. }
            | Self::Sending { .. }
            | Self::Sent { .. } => None,
        }
    }

    pub(crate) fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Camera { .. }
            | Self::CameraFailed { .. }
            | Self::Confirm { .. }
            | Self::SendAmount { .. }
            | Self::SendFailed { .. }
            | Self::Sent { .. }
            | Self::TypeAddress { .. } => None,
            Self::Onchain(onchain) => onchain.spinner_mut(),
            Self::Parsing { spinner, .. }
            | Self::Preparing { spinner, .. }
            | Self::Sending { spinner, .. } => Some((SEND_SPINNER, spinner)),
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Camera { .. } => Bar::two(Button::Back, Button::TypeAddress),
            Self::CameraFailed { .. } => Bar::Three(
                Shown::Live(Button::Back),
                Shown::Live(Button::TypeAddress),
                Shown::Live(Button::ScanAgain),
            ),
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
            Self::Confirm { expired: true, .. } | Self::Parsing { .. } | Self::Sent { .. } => {
                Bar::one(Button::Back)
            }
            Self::Onchain(onchain) => onchain.bar(),
            Self::Preparing { .. } => Bar::one(Button::Cancel),
            Self::SendAmount { amount, target, .. } => Bar::Three(
                Shown::Live(Button::Back),
                Shown::Live(Button::SendAll),
                if send_amount_next_live(*amount, target) {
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
            Self::TypeAddress { typing, .. } => Bar::Two(
                Shown::Live(Button::Back),
                if typing.field.as_str().trim().is_empty() {
                    Shown::Muted(Button::Next)
                } else {
                    Shown::Live(Button::Next)
                },
            ),
        }
    }

    pub(crate) fn same_shown(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Camera { .. }, Self::Camera { .. }) => true,
            (Self::CameraFailed { reason: left }, Self::CameraFailed { reason: right }) => {
                left == right
            }
            (left @ Self::Confirm { .. }, right @ Self::Confirm { .. }) => {
                same_confirm(left, right)
            }
            (Self::Onchain(left), Self::Onchain(right)) => left.same_shown(right),
            (Self::Parsing { spinner: left, .. }, Self::Parsing { spinner: right, .. }) => {
                left == right
            }
            (
                Self::Preparing {
                    kind: left_kind,
                    spinner: left_spinner,
                    ..
                },
                Self::Preparing {
                    kind: right_kind,
                    spinner: right_spinner,
                    ..
                },
            ) => {
                core::mem::discriminant(left_kind) == core::mem::discriminant(right_kind)
                    && left_spinner == right_spinner
            }
            (left @ Self::SendAmount { .. }, right @ Self::SendAmount { .. }) => {
                same_send_amount(left, right)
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
            (
                Self::TypeAddress {
                    notice: left_notice,
                    typing: left_typing,
                },
                Self::TypeAddress {
                    notice: right_notice,
                    typing: right_typing,
                },
            ) => left_notice == right_notice && left_typing == right_typing,
            _ => false,
        }
    }

    /// The screen once answered, and any follow-up request (`EstimateFee`, `PrepareLnurl`, or
    /// on-chain preflight).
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
                    clamped,
                    consent,
                    entered_at,
                    expired,
                    fee_estimate,
                    fee_ticket,
                    max_fee,
                    parse_ticket,
                    ready,
                    target,
                },
            ) => {
                let screen = Self::Confirm {
                    amount,
                    clamped,
                    consent,
                    entered_at,
                    expired,
                    fee_estimate: if ticket == fee_ticket {
                        estimate
                    } else {
                        fee_estimate
                    },
                    fee_ticket,
                    max_fee,
                    parse_ticket,
                    ready,
                    target,
                };
                (screen, None)
            }
            (
                Answer::LightningPrepared { outcome, ticket },
                Self::Preparing {
                    asked: since,
                    back,
                    kind,
                    parse_ticket,
                    ticket: asked,
                    ..
                },
            ) if ticket == asked && !timed_out(since, now, kind.timeout()) => {
                prepared_answered(outcome, ticket, back, kind, parse_ticket, now, next_ticket)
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
                    asked: since,
                    origin,
                    ticket: asked,
                    ..
                },
            ) if ticket == asked && !timed_out(since, now, PARSE_TIMEOUT) => {
                opened(parsed, origin, ticket, local, now, next_ticket)
            }
            (
                Answer::Sent { ticket, outcome },
                Self::Sending {
                    amount,
                    consent,
                    max_fee,
                    parse_ticket,
                    ticket: asked,
                    ..
                },
            ) if ticket == asked => {
                let failed = |failure| Self::SendFailed {
                    amount,
                    consent,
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
            (Target::Button(Button::Back), screen) => tap_back(screen, now),
            (Target::Button(Button::Cancel), Self::Confirm { expired: false, .. }) => PayTap::Back,
            (
                Target::Button(Button::Cancel),
                Self::Preparing {
                    back,
                    kind,
                    parse_ticket,
                    ..
                },
            ) => PayTap::Stay(leave_preparing(back, kind, parse_ticket, None, now), None),
            (Target::Button(Button::ScanAgain), Self::CameraFailed { .. }) => {
                PayTap::Stay(Self::Camera { started: now }, None)
            }
            (
                Target::Button(Button::TypeAddress),
                Self::Camera { .. } | Self::CameraFailed { .. },
            ) => PayTap::Stay(
                Self::TypeAddress {
                    notice: None,
                    typing: Box::new(Typing::new(PAY_TARGET_MAX)),
                },
                None,
            ),
            (Target::Key(key), Self::TypeAddress { typing, .. }) => PayTap::Stay(
                Self::TypeAddress {
                    notice: None,
                    typing: Box::new(typing.pressed(key)),
                },
                None,
            ),
            (Target::Button(Button::Next), Self::TypeAddress { typing, .. }) => {
                tap_type_next(typing, now, next_ticket)
            }
            (
                Target::Key(key),
                Self::SendAmount {
                    amount,
                    parse_ticket,
                    target,
                    ..
                },
            ) => tap_amount_key(amount, key, target, parse_ticket, now),
            (
                Target::Button(Button::SendAll),
                Self::SendAmount {
                    amount,
                    parse_ticket,
                    target,
                    ..
                },
            ) => tap_amount_send_all(amount, target, parse_ticket, now, next_ticket),
            (
                Target::Button(Button::Next),
                Self::SendAmount {
                    amount: Some(typed),
                    parse_ticket,
                    target,
                    ..
                },
            ) => tap_amount_next(typed, target, parse_ticket, now, next_ticket),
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
                clamped,
                consent,
                entered_at,
                expired,
                fee_estimate,
                fee_ticket,
                max_fee,
                parse_ticket,
                target,
                ..
            } => Self::Confirm {
                amount,
                clamped,
                consent,
                entered_at,
                expired: expired || target.is_expired(now),
                fee_estimate,
                fee_ticket,
                max_fee,
                parse_ticket,
                ready: guard_elapsed(entered_at, now),
                target,
            },
            Self::Onchain(onchain) => onchain.ticked(now),
            Self::Parsing {
                asked,
                origin,
                ticket,
                ..
            } => ticked_parsing(asked, origin, ticket, now),
            Self::Preparing {
                asked,
                back,
                kind,
                parse_ticket,
                ticket,
                ..
            } => ticked_preparing(asked, back, kind, parse_ticket, ticket, now),
            Self::SendAmount {
                amount,
                notice,
                parse_ticket,
                target,
            } => ticked_send_amount(amount, notice, parse_ticket, target, now),
            Self::SendFailed {
                amount,
                consent,
                entered_at,
                failure,
                max_fee,
                parse_ticket,
                ticket,
                ..
            } => Self::SendFailed {
                amount,
                consent,
                entered_at,
                failure,
                max_fee,
                parse_ticket,
                ready: guard_elapsed(entered_at, now),
                ticket,
            },
            Self::Sending {
                amount,
                consent,
                entered_at,
                max_fee,
                parse_ticket,
                ticket,
                ..
            } => Self::Sending {
                amount,
                consent,
                entered_at,
                max_fee,
                parse_ticket,
                ready: guard_elapsed(entered_at, now),
                spinner: Spinner::at(now),
                ticket,
            },
            sent @ Self::Sent { .. } => sent,
            typed @ Self::TypeAddress { .. } => typed,
        }
    }
}

fn same_confirm(left: &PayScreen, right: &PayScreen) -> bool {
    let (
        PayScreen::Confirm {
            amount: left_amount,
            clamped: left_clamped,
            expired: left_expired,
            fee_estimate: left_estimate,
            max_fee: left_fee,
            ready: left_ready,
            target: left_target,
            ..
        },
        PayScreen::Confirm {
            amount: right_amount,
            clamped: right_clamped,
            expired: right_expired,
            fee_estimate: right_estimate,
            max_fee: right_fee,
            ready: right_ready,
            target: right_target,
            ..
        },
    ) = (left, right)
    else {
        return false;
    };
    left_amount == right_amount
        && left_clamped == right_clamped
        && left_expired == right_expired
        && left_estimate == right_estimate
        && left_target.description() == right_target.description()
        && left_target.lnurl_target() == right_target.lnurl_target()
        && left_fee == right_fee
        && left_ready == right_ready
}

fn same_send_amount(left: &PayScreen, right: &PayScreen) -> bool {
    let (
        PayScreen::SendAmount {
            amount: left_amount,
            notice: left_notice,
            target: left_target,
            ..
        },
        PayScreen::SendAmount {
            amount: right_amount,
            notice: right_notice,
            target: right_target,
            ..
        },
    ) = (left, right)
    else {
        return false;
    };
    left_amount == right_amount
        && left_notice == right_notice
        && match (left_target, right_target) {
            (SendAmountTarget::Bolt11(left), SendAmountTarget::Bolt11(right)) => {
                left.description == right.description
            }
            (SendAmountTarget::Lnurl(left), SendAmountTarget::Lnurl(right)) => left == right,
            _ => false,
        }
}

fn tap_back(screen: PayScreen, now: Time) -> PayTap {
    match screen {
        PayScreen::Camera { .. }
        | PayScreen::CameraFailed { .. }
        | PayScreen::Confirm { expired: true, .. }
        | PayScreen::Parsing {
            origin: ParseOrigin::Camera,
            ..
        }
        | PayScreen::SendAmount { .. }
        | PayScreen::SendFailed { .. }
        | PayScreen::Sent { .. } => PayTap::Back,
        PayScreen::Parsing {
            origin: ParseOrigin::Typed(typing),
            ..
        } => PayTap::Stay(
            PayScreen::TypeAddress {
                notice: None,
                typing,
            },
            None,
        ),
        PayScreen::TypeAddress { .. } => PayTap::Stay(PayScreen::Camera { started: now }, None),
        sending @ PayScreen::Sending {
            entered_at, ready, ..
        } => {
            if ready && guard_elapsed(entered_at, now) {
                PayTap::Back
            } else {
                PayTap::Stay(sending, None)
            }
        }
        other => PayTap::Stay(other, None),
    }
}

fn ticked_send_amount(
    amount: Option<Typed>,
    notice: Option<NoPrepare>,
    parse_ticket: Ticket,
    target: SendAmountTarget,
    now: Time,
) -> PayScreen {
    match target {
        SendAmountTarget::Bolt11(invoice) if invoice.is_expired(now) => PayScreen::CameraFailed {
            reason: CameraFail::Refused(NoParse::Expired),
        },
        target => PayScreen::SendAmount {
            amount,
            notice,
            parse_ticket,
            target,
        },
    }
}

fn ticked_parsing(asked: Time, origin: ParseOrigin, ticket: Ticket, now: Time) -> PayScreen {
    if timed_out(asked, now, PARSE_TIMEOUT) {
        match origin {
            ParseOrigin::Camera => PayScreen::CameraFailed {
                reason: CameraFail::Unanswered,
            },
            ParseOrigin::Typed(typing) => PayScreen::TypeAddress {
                notice: Some(NoParse::LnurlTimedOut),
                typing,
            },
        }
    } else {
        PayScreen::Parsing {
            asked,
            origin,
            spinner: Spinner::at(now),
            ticket,
        }
    }
}

fn ticked_preparing(
    asked: Time,
    back: PrepareBack,
    kind: PrepareKind,
    parse_ticket: Ticket,
    ticket: Ticket,
    now: Time,
) -> PayScreen {
    if let PrepareKind::Bolt11SendAll { ref invoice } = kind
        && invoice.is_expired(now)
    {
        return PayScreen::CameraFailed {
            reason: CameraFail::Refused(NoParse::Expired),
        };
    }
    if timed_out(asked, now, kind.timeout()) {
        leave_preparing(back, kind, parse_ticket, Some(NoPrepare::TimedOut), now)
    } else {
        PayScreen::Preparing {
            asked,
            back,
            kind,
            parse_ticket,
            spinner: Spinner::at(now),
            ticket,
        }
    }
}

fn leave_preparing(
    back: PrepareBack,
    kind: PrepareKind,
    parse_ticket: Ticket,
    error: Option<NoPrepare>,
    now: Time,
) -> PayScreen {
    match back {
        PrepareBack::FixedFromCamera => match error {
            None => PayScreen::Camera { started: now },
            Some(err) => PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::from_prepare(err)),
            },
        },
        PrepareBack::FixedFromTyped(typing) => PayScreen::TypeAddress {
            notice: error.map(NoParse::from_prepare),
            typing,
        },
        PrepareBack::SendAmount { amount } => {
            if let PrepareKind::Bolt11SendAll { ref invoice } = kind
                && invoice.is_expired(now)
            {
                return PayScreen::CameraFailed {
                    reason: CameraFail::Refused(NoParse::Expired),
                };
            }
            let target = match kind {
                PrepareKind::Bolt11SendAll { invoice } => SendAmountTarget::Bolt11(invoice),
                PrepareKind::Lnurl { info } => SendAmountTarget::Lnurl(info),
            };
            PayScreen::SendAmount {
                amount,
                notice: error,
                parse_ticket,
                target,
            }
        }
    }
}

fn prepared_answered(
    outcome: Result<PreparedLightningQuote, NoPrepare>,
    prepare_ticket: Ticket,
    back: PrepareBack,
    kind: PrepareKind,
    parse_ticket: Ticket,
    now: Time,
    fee_ticket: Ticket,
) -> (PayScreen, Option<Request>) {
    let quote = match outcome {
        Ok(quote) if quote.amount.0 > 0 && quote.max_fee == default_routing_fee(quote.amount) => {
            quote
        }
        Ok(_) => {
            return (
                leave_preparing(back, kind, parse_ticket, Some(NoPrepare::Refused), now),
                None,
            );
        }
        Err(error) => {
            return (
                leave_preparing(back, kind, parse_ticket, Some(error), now),
                None,
            );
        }
    };
    match kind {
        PrepareKind::Bolt11SendAll { invoice } => {
            if invoice.is_expired(now) {
                return (
                    PayScreen::CameraFailed {
                        reason: CameraFail::Refused(NoParse::Expired),
                    },
                    None,
                );
            }
            let (screen, request) = open_confirm(
                quote.amount,
                false,
                SendConsent::AmountlessBolt11(quote.amount),
                ConfirmTarget::Bolt11(invoice),
                EstimateTarget::Bolt11 {
                    amount: Some(quote.amount),
                },
                parse_ticket,
                now,
                fee_ticket,
            );
            (screen, Some(request))
        }
        PrepareKind::Lnurl { info } => {
            let expires = quote.expires.unwrap_or(Time(Duration::MAX));
            let target = ConfirmTarget::Lnurl(Box::new(ConfirmLnurl {
                description: quote.description,
                expires,
                target: info.target,
            }));
            let (screen, request) = open_confirm(
                quote.amount,
                quote.clamped,
                SendConsent::PreparedLnurl {
                    amount: quote.amount,
                    prepare_ticket,
                },
                target,
                EstimateTarget::Lnurl { prepare_ticket },
                parse_ticket,
                now,
                fee_ticket,
            );
            (screen, Some(request))
        }
    }
}

fn tap_type_next(typing: Box<Typing>, now: Time, next_ticket: Ticket) -> PayTap {
    let trimmed = typing.field.as_str().trim();
    let Ok(raw) = ScanText::new(trimmed) else {
        return PayTap::Stay(
            PayScreen::TypeAddress {
                notice: None,
                typing,
            },
            None,
        );
    };
    let request = Request::ParseInvoice {
        epoch: PinEpoch::default(),
        raw,
        ticket: next_ticket,
    };
    PayTap::Stay(
        PayScreen::Parsing {
            asked: now,
            origin: ParseOrigin::Typed(typing),
            spinner: Spinner::at(now),
            ticket: next_ticket,
        },
        Some(request),
    )
}

fn tap_amount_key(
    amount: Option<Typed>,
    key: Key,
    target: SendAmountTarget,
    parse_ticket: Ticket,
    now: Time,
) -> PayTap {
    if let SendAmountTarget::Bolt11(ref invoice) = target
        && invoice.is_expired(now)
    {
        return PayTap::Stay(
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::Expired),
            },
            None,
        );
    }
    PayTap::Stay(
        PayScreen::SendAmount {
            amount: amount_entry::pressed(amount, key),
            notice: None,
            parse_ticket,
            target,
        },
        None,
    )
}

fn tap_amount_send_all(
    amount: Option<Typed>,
    target: SendAmountTarget,
    parse_ticket: Ticket,
    now: Time,
    next_ticket: Ticket,
) -> PayTap {
    match target {
        SendAmountTarget::Bolt11(invoice) => {
            if invoice.is_expired(now) {
                return PayTap::Stay(
                    PayScreen::CameraFailed {
                        reason: CameraFail::Refused(NoParse::Expired),
                    },
                    None,
                );
            }
            let request = Request::PrepareBolt11SendAll {
                epoch: PinEpoch::default(),
                parse_ticket,
                ticket: next_ticket,
            };
            PayTap::Stay(
                PayScreen::Preparing {
                    asked: now,
                    back: PrepareBack::SendAmount { amount },
                    kind: PrepareKind::Bolt11SendAll { invoice },
                    parse_ticket,
                    spinner: Spinner::at(now),
                    ticket: next_ticket,
                },
                Some(request),
            )
        }
        SendAmountTarget::Lnurl(info) => {
            let request = Request::PrepareLnurl {
                amount: LightningSendAmount::All,
                epoch: PinEpoch::default(),
                parse_ticket,
                ticket: next_ticket,
            };
            PayTap::Stay(
                PayScreen::Preparing {
                    asked: now,
                    back: PrepareBack::SendAmount { amount },
                    kind: PrepareKind::Lnurl { info },
                    parse_ticket,
                    spinner: Spinner::at(now),
                    ticket: next_ticket,
                },
                Some(request),
            )
        }
    }
}

/// The screen a parse answer for `ticket` opens.
fn opened(
    parsed: Result<ParsedDestination, NoParse>,
    origin: ParseOrigin,
    ticket: Ticket,
    local: LocalRate,
    now: Time,
    next_ticket: Ticket,
) -> (PayScreen, Option<Request>) {
    let refused = |error, origin| match origin {
        ParseOrigin::Camera => (
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(error),
            },
            None,
        ),
        ParseOrigin::Typed(typing) => (
            PayScreen::TypeAddress {
                notice: Some(error),
                typing,
            },
            None,
        ),
    };
    match parsed {
        Err(error) => refused(error, origin),
        Ok(ParsedDestination::OnChain(payee)) => {
            onchain::opened(payee, ticket, local, now, next_ticket)
                .unwrap_or_else(|| refused(NoParse::ZeroAmount, origin))
        }
        Ok(ParsedDestination::Bolt11(invoice)) => match invoice.amount {
            Some(Msat(0)) => refused(NoParse::ZeroAmount, origin),
            Some(amount) => {
                let (screen, request) = open_confirm(
                    amount,
                    false,
                    SendConsent::FixedBolt11,
                    ConfirmTarget::Bolt11(Box::new(invoice)),
                    EstimateTarget::Bolt11 { amount: None },
                    ticket,
                    now,
                    next_ticket,
                );
                (screen, Some(request))
            }
            None => (
                PayScreen::SendAmount {
                    amount: None,
                    notice: None,
                    parse_ticket: ticket,
                    target: SendAmountTarget::Bolt11(Box::new(invoice)),
                },
                None,
            ),
        },
        Ok(ParsedDestination::Lnurl(info)) => {
            if info.whole_sat_bounds().is_none() {
                return refused(NoParse::InvalidRange, origin);
            }
            if let Some(amount) = info.fixed_whole_sat() {
                let back = match origin {
                    ParseOrigin::Camera => PrepareBack::FixedFromCamera,
                    ParseOrigin::Typed(typing) => PrepareBack::FixedFromTyped(typing),
                };
                let request = Request::PrepareLnurl {
                    amount: LightningSendAmount::Exact(amount),
                    epoch: PinEpoch::default(),
                    parse_ticket: ticket,
                    ticket: next_ticket,
                };
                (
                    PayScreen::Preparing {
                        asked: now,
                        back,
                        kind: PrepareKind::Lnurl {
                            info: Box::new(info),
                        },
                        parse_ticket: ticket,
                        spinner: Spinner::at(now),
                        ticket: next_ticket,
                    },
                    Some(request),
                )
            } else {
                (
                    PayScreen::SendAmount {
                        amount: None,
                        notice: None,
                        parse_ticket: ticket,
                        target: SendAmountTarget::Lnurl(Box::new(info)),
                    },
                    None,
                )
            }
        }
    }
}

/// `Confirm` as first shown, and the request for the fee estimate it waits on.
#[expect(
    clippy::too_many_arguments,
    reason = "confirm state binds amount, clamping, consent, target, estimate target, and tickets"
)]
fn open_confirm(
    amount: Msat,
    clamped: bool,
    consent: SendConsent,
    target: ConfirmTarget,
    estimate_target: EstimateTarget,
    parse_ticket: Ticket,
    now: Time,
    fee_ticket: Ticket,
) -> (PayScreen, Request) {
    let max_fee = default_routing_fee(amount);
    let screen = PayScreen::Confirm {
        amount,
        clamped,
        consent,
        entered_at: now,
        expired: target.is_expired(now),
        fee_estimate: FeeEstimate::Checking,
        fee_ticket,
        max_fee,
        parse_ticket,
        ready: false,
        target,
    };
    let request = Request::EstimateFee {
        epoch: PinEpoch::default(),
        max_fee,
        parse_ticket,
        target: estimate_target,
        ticket: fee_ticket,
    };
    (screen, request)
}

fn tap_amount_next(
    typed: Typed,
    target: SendAmountTarget,
    parse_ticket: Ticket,
    now: Time,
    next_ticket: Ticket,
) -> PayTap {
    match target {
        SendAmountTarget::Bolt11(invoice) => {
            if invoice.is_expired(now) {
                PayTap::Stay(
                    PayScreen::CameraFailed {
                        reason: CameraFail::Refused(NoParse::Expired),
                    },
                    None,
                )
            } else {
                let amount = Msat::from(typed);
                let (screen, request) = open_confirm(
                    amount,
                    false,
                    SendConsent::AmountlessBolt11(amount),
                    ConfirmTarget::Bolt11(invoice),
                    EstimateTarget::Bolt11 {
                        amount: Some(amount),
                    },
                    parse_ticket,
                    now,
                    next_ticket,
                );
                PayTap::Stay(screen, Some(request))
            }
        }
        SendAmountTarget::Lnurl(info) => {
            let sats = Sats::from(typed).0;
            let in_range = info
                .whole_sat_bounds()
                .is_some_and(|(min, max)| sats >= min.0 && sats <= max.0);
            if !in_range {
                return PayTap::Stay(
                    PayScreen::SendAmount {
                        amount: Some(typed),
                        notice: None,
                        parse_ticket,
                        target: SendAmountTarget::Lnurl(info),
                    },
                    None,
                );
            }
            let request = Request::PrepareLnurl {
                amount: LightningSendAmount::Exact(Msat::from(typed)),
                epoch: PinEpoch::default(),
                parse_ticket,
                ticket: next_ticket,
            };
            PayTap::Stay(
                PayScreen::Preparing {
                    asked: now,
                    back: PrepareBack::SendAmount {
                        amount: Some(typed),
                    },
                    kind: PrepareKind::Lnurl { info },
                    parse_ticket,
                    spinner: Spinner::at(now),
                    ticket: next_ticket,
                },
                Some(request),
            )
        }
    }
}

fn tap_confirm_pay(screen: PayScreen, now: Time, next_ticket: Ticket) -> PayTap {
    let PayScreen::Confirm {
        amount,
        clamped,
        consent,
        entered_at,
        expired,
        fee_estimate,
        fee_ticket,
        max_fee,
        parse_ticket,
        ready,
        target,
    } = screen
    else {
        return PayTap::Stay(screen, None);
    };
    if target.is_expired(now) {
        PayTap::Stay(
            PayScreen::Confirm {
                amount,
                clamped,
                consent,
                entered_at,
                expired: true,
                fee_estimate,
                fee_ticket,
                max_fee,
                parse_ticket,
                ready,
                target,
            },
            None,
        )
    } else if !expired && ready && guard_elapsed(entered_at, now) {
        let request = Request::Send {
            consent,
            epoch: PinEpoch::default(),
            max_fee,
            parse_ticket,
            ticket: next_ticket,
        };
        PayTap::Stay(
            PayScreen::Sending {
                amount,
                consent,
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
                clamped,
                consent,
                entered_at,
                expired,
                fee_estimate,
                fee_ticket,
                max_fee,
                parse_ticket,
                ready,
                target,
            },
            None,
        )
    }
}

fn tap_try_again(screen: PayScreen, now: Time, next_ticket: Ticket) -> PayTap {
    let PayScreen::SendFailed {
        amount,
        consent,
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
            consent,
            epoch: PinEpoch::default(),
            max_fee,
            parse_ticket,
            ticket: next_ticket,
        };
        PayTap::Stay(
            PayScreen::Sending {
                amount,
                consent,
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
                consent,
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

fn draw_send_amount(
    amount: Option<Typed>,
    notice: Option<NoPrepare>,
    target: &SendAmountTarget,
    frame: &mut Frame,
) {
    let body_cols = columns(BODY_FONT, LINE);
    let small_cols = columns(SMALL_FONT, LINE);
    let mut notes = Vec::with_capacity(2);
    if let Some(error) = notice {
        notes.push((cut(&error.to_string(), small_cols), BAD));
    }
    match target {
        SendAmountTarget::Bolt11(invoice) => {
            amount_entry::draw_send_sats(amount, invoice.description(), &notes, frame);
        }
        SendAmountTarget::Lnurl(info) => {
            let subtitle = info.target.display_fit(body_cols);
            if notes.is_empty()
                && let Some(typed) = amount
                && let Some((min, max)) = info.whole_sat_bounds()
            {
                let sats = Sats::from(typed).0;
                if sats < min.0 {
                    notes.push((format!("Min {min}"), BAD));
                } else if sats > max.0 {
                    notes.push((format!("Max {max}"), BAD));
                }
            }
            if notes.len() < 2 {
                if let Some(desc) = info.description() {
                    notes.push((cut(desc, body_cols), MUTED));
                } else if let Some((min, max)) = info.whole_sat_bounds() {
                    notes.push((cut(&format!("{min} to {max}"), small_cols), MUTED));
                }
            }
            amount_entry::draw_send_sats(amount, Some(&subtitle), &notes, frame);
        }
    }
}

fn draw_confirm(
    amount: Msat,
    clamped: bool,
    expired: bool,
    fee_estimate: FeeEstimate,
    max_fee: Msat,
    target: &ConfirmTarget,
    frame: &mut Frame,
) {
    title("Pay", TEXT, frame);
    let mut y = draw_amount(amount, frame) + 6;
    if let Some(lnurl_target) = target.lnurl_target() {
        let shown = lnurl_target.display_fit(columns(BODY_FONT, LINE));
        text(&shown, BODY_FONT, TEXT, y, frame);
        y += LINE_HEIGHT + 4;
    }
    if let Some(description) = target.description() {
        for line in wrap(description, columns(BODY_FONT, LINE), DESCRIPTION_ROWS) {
            text(&line, BODY_FONT, TEXT, y, frame);
            y += LINE_HEIGHT;
        }
        y += 6;
    }
    if clamped {
        text("Capped at recipient max", BODY_FONT, WAIT, y, frame);
        y += LINE_HEIGHT;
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
    if expired {
        y += LINE_HEIGHT + 8;
        text("Invoice expired", BODY_FONT, BAD, y, frame);
    }
}

fn draw_type_address(notice: Option<NoParse>, typing: &Typing, body: Body, frame: &mut Frame) {
    title("Lightning address", TEXT, frame);
    let shown = typing.field.as_str();
    let max_cols = columns(BODY_FONT, LINE);
    let tail = if shown.len() > max_cols {
        let start = shown.len().saturating_sub(max_cols);
        let boundary = shown.ceil_char_boundary(start);
        shown.get(boundary..).unwrap_or(shown)
    } else {
        shown
    };
    let line = if tail.is_empty() {
        "name@wallet.com"
    } else {
        tail
    };
    let color = if tail.is_empty() { MUTED } else { TEXT };
    text(line, BODY_FONT, color, SUBTITLE, frame);
    if let Some(notice) = notice {
        let _ = body.paragraph(
            &notice.typed_message(),
            BAD,
            SUBTITLE + LINE_HEIGHT + 6,
            frame,
        );
    }
    keyboard::draw(typing.layer, None, frame);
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
            clamped,
            expired,
            fee_estimate,
            max_fee,
            target,
            ..
        } => draw_confirm(
            *amount,
            *clamped,
            *expired,
            *fee_estimate,
            *max_fee,
            target,
            frame,
        ),
        PayScreen::Onchain(onchain) => onchain.draw(body, frame),
        PayScreen::Parsing { spinner, .. } => {
            title("Checking", WAIT, frame);
            spinner.draw(SEND_SPINNER, frame);
        }
        PayScreen::Preparing { spinner, .. } => {
            title("Preparing", WAIT, frame);
            spinner.draw(SEND_SPINNER, frame);
        }
        PayScreen::SendAmount {
            amount,
            notice,
            target,
            ..
        } => {
            draw_send_amount(*amount, *notice, target, frame);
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
        PayScreen::TypeAddress { notice, typing } => {
            draw_type_address(*notice, typing, body, frame);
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
            clamped: false,
            consent: SendConsent::FixedBolt11,
            entered_at,
            expired: invoice.is_expired(entered_at),
            fee_estimate: FeeEstimate::Checking,
            fee_ticket: Ticket(0),
            max_fee: default_routing_fee(amount),
            parse_ticket: Ticket(1),
            ready,
            target: ConfirmTarget::Bolt11(Box::new(invoice)),
        }
    }

    fn typed_box(text: &str) -> Box<Typing> {
        Box::new(
            text.chars()
                .map(Key::Char)
                .fold(Typing::new(PAY_TARGET_MAX), Typing::pressed),
        )
    }

    proptest! {
        #[test]
        fn default_routing_fee_matches_tender_core(amount in 0_u64..=100_000_000_000_u64) {
            let tender_amount = tender_core::amount::Msat(amount);
            let resolved = tender_core::fee_limit::MaxRoutingFee::resolve(None, None, tender_amount);
            prop_assert_eq!(default_routing_fee(Msat(amount)), Msat(resolved.0.0));
        }

        #[test]
        fn whole_sat_bounds_matches_tender_core_probe_amount(
            min_msat in prop_oneof![
                1_u64..=2_000_u64,
                Just(u64::MAX - 1_500),
                Just(u64::MAX - 500),
                Just(u64::MAX),
                1_u64..=1_000_000_000_u64,
            ],
            span in prop_oneof![
                0_u64..=2_000_u64,
                0_u64..=10_000_000_u64,
            ],
        ) {
            let max_msat = min_msat.saturating_add(span);
            let params = tender_core::lnurl::LnurlPayParams::new(
                tender_core::lnurl::PayRequest {
                    callback: "https://example.com/cb",
                    description: Some("Pay".to_owned()),
                    mandatory_payer_data: false,
                    max_sendable: tender_core::amount::Msat(max_msat),
                    metadata: r#"[["text/plain","Pay"]]"#,
                    min_sendable: tender_core::amount::Msat(min_msat),
                    tag: "payRequest",
                },
                tender_core::network::Network::Signet,
            )
            .expect("valid payRequest");
            let parsed = ParsedLnurl::new(
                PayTargetText::new("example.com").expect("target"),
                Msat(min_msat),
                Msat(max_msat),
                Some("Pay"),
            );
            match (params.probe_amount(), parsed.whole_sat_bounds()) {
                (None, None) => {}
                (Some(probe), Some((min_sat, max_sat))) => {
                    prop_assert_eq!(min_sat.0.checked_mul(1_000), Some(probe.0));
                    prop_assert!(min_sat.0 <= max_sat.0);
                    prop_assert!(max_sat.0 * 1_000 <= max_msat);
                    prop_assert!(max_msat.saturating_sub(max_sat.0 * 1_000) < 1_000);
                }
                (probe, bounds) => {
                    prop_assert!(false, "probe={probe:?} bounds={bounds:?} min={min_msat} max={max_msat}");
                }
            }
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
    fn pay_target_and_lnurl_types_redact_debug_and_enforce_bounds() {
        assert_eq!(PayTargetText::new("   "), Err(NoParse::Malformed));
        assert_eq!(PayTargetText::new("a\x00@b.com"), Err(NoParse::Malformed));
        assert_eq!(
            PayTargetText::new(&"a".repeat(PAY_TARGET_MAX + 1)),
            Err(NoParse::TooLong)
        );

        let secret_target = "secret-user@private.example";
        let secret_desc = "Top secret merchant memo";
        let target = PayTargetText::new(secret_target).unwrap();
        assert_eq!(format!("{target:?}"), "PayTargetText(<redacted>)");
        assert!(!format!("{target:?}").contains(secret_target));

        let parsed = ParsedLnurl::new(
            target.clone(),
            Msat(1_000),
            Msat(500_000),
            Some(secret_desc),
        );
        let parsed_dbg = format!("{parsed:?}");
        assert!(!parsed_dbg.contains(secret_target));
        assert!(!parsed_dbg.contains(secret_desc));

        let quote = PreparedLightningQuote::new(
            Msat(50_000),
            default_routing_fee(Msat(50_000)),
            true,
            Some(EXPIRES),
            Some(secret_desc),
        );
        assert!(!format!("{quote:?}").contains(secret_desc));

        let confirm_target = ConfirmTarget::Lnurl(Box::new(ConfirmLnurl {
            description: Some(secret_desc.to_owned()),
            expires: EXPIRES,
            target,
        }));
        let confirm_dbg = format!("{confirm_target:?}");
        assert!(!confirm_dbg.contains(secret_target));
        assert!(!confirm_dbg.contains(secret_desc));
    }

    #[test]
    fn pay_target_display_fit_preserves_host_end_and_address_domain() {
        let spoof_host = format!("wallet.com.{}.evil.io", "a".repeat(40));
        let host = PayTargetText::new(&spoof_host).unwrap();
        let shown_host = host.display_fit(32);
        assert_eq!(shown_host.chars().count(), 32);
        assert!(shown_host.starts_with("..."), "{shown_host}");
        assert!(shown_host.ends_with(".evil.io"), "{shown_host}");
        assert!(!shown_host.contains("wallet.com"), "{shown_host}");

        let long_user = format!("{}@wallet.example", "u".repeat(40));
        let addr = PayTargetText::new(&long_user).unwrap();
        let shown_addr = addr.display_fit(28);
        assert_eq!(shown_addr.chars().count(), 28);
        assert!(shown_addr.ends_with("...@wallet.example"), "{shown_addr}");

        let spoof_addr = format!("alice@wallet.com.{}.evil.io", "b".repeat(40));
        let addr2 = PayTargetText::new(&spoof_addr).unwrap();
        let shown_addr2 = addr2.display_fit(32);
        assert_eq!(shown_addr2.chars().count(), 32);
        assert!(shown_addr2.starts_with("..."), "{shown_addr2}");
        assert!(shown_addr2.ends_with(".evil.io"), "{shown_addr2}");
        assert!(!shown_addr2.contains("wallet.com"), "{shown_addr2}");

        let exact_domain = format!("alice@{}.io", "d".repeat(26));
        let addr3 = PayTargetText::new(&exact_domain).unwrap();
        let shown_addr3 = addr3.display_fit(32);
        assert_eq!(shown_addr3, format!("...{}.io", "d".repeat(26)));
    }

    #[test]
    fn type_address_refusal_and_timeout_preserve_typed_text_with_address_copy() {
        let model = running_pay(PayScreen::TypeAddress {
            notice: None,
            typing: typed_box("alice@bad"),
        });
        let (parsing, req) = model.tapped(Target::Button(Button::Next), T0);
        assert!(matches!(req, Some(Request::ParseInvoice { .. })));

        let (refused, _) = parsing.clone().answered(
            Answer::Parsed {
                parsed: Err(NoParse::Malformed),
                ticket: Ticket(0),
            },
            T0,
        );
        let Phase::Running {
            screen:
                Screen::Pay {
                    pay: PayScreen::TypeAddress { notice, typing },
                    ..
                },
            ..
        } = refused.phase
        else {
            panic!("expected TypeAddress after refusal");
        };
        assert_eq!(notice, Some(NoParse::Malformed));
        assert_eq!(
            notice.unwrap().typed_message(),
            "Not a valid Lightning address"
        );
        assert_eq!(typing.field.as_str(), "alice@bad");

        let timed_out = parsing.ticked(Time(T0.0 + PARSE_TIMEOUT));
        let Phase::Running {
            screen:
                Screen::Pay {
                    pay: PayScreen::TypeAddress { notice, typing },
                    ..
                },
            ..
        } = timed_out.phase
        else {
            panic!("expected TypeAddress after parse timeout");
        };
        assert_eq!(notice, Some(NoParse::LnurlTimedOut));
        assert_eq!(typing.field.as_str(), "alice@bad");
    }

    #[test]
    fn fixed_lnurl_prepare_failure_and_timeout_return_cleanly() {
        let fixed_info = ParsedLnurl::new(
            PayTargetText::new("shop@example.com").unwrap(),
            Msat(5_000),
            Msat(5_000),
            Some("Fixed item"),
        );
        let parsing_typed = PayScreen::Parsing {
            asked: T0,
            origin: ParseOrigin::Typed(typed_box("shop@example.com")),
            spinner: Spinner::at(T0),
            ticket: Ticket(1),
        };
        let (preparing, req) = parsing_typed.answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::Lnurl(fixed_info.clone())),
                ticket: Ticket(1),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(2),
        );
        assert_eq!(
            req,
            Some(Request::PrepareLnurl {
                amount: LightningSendAmount::Exact(Msat(5_000)),
                epoch: PinEpoch::default(),
                parse_ticket: Ticket(1),
                ticket: Ticket(2),
            })
        );
        let (back_typed, _) = preparing.answered(
            Answer::LightningPrepared {
                outcome: Err(NoPrepare::Service),
                ticket: Ticket(2),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(3),
        );
        let PayScreen::TypeAddress { notice, typing } = back_typed else {
            panic!("expected TypeAddress");
        };
        assert_eq!(notice, Some(NoParse::LnurlService));
        assert_eq!(typing.field.as_str(), "shop@example.com");

        let parsing_cam = PayScreen::Parsing {
            asked: T0,
            origin: ParseOrigin::Camera,
            spinner: Spinner::at(T0),
            ticket: Ticket(4),
        };
        let (preparing_cam, _) = parsing_cam.answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::Lnurl(fixed_info)),
                ticket: Ticket(4),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(5),
        );
        assert_eq!(
            preparing_cam.ticked(Time(T0.0 + PREPARE_LNURL_TIMEOUT)),
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::LnurlTimedOut),
            }
        );
    }

    #[test]
    fn lnurl_send_amount_enforces_bounds() {
        let info = ParsedLnurl::new(
            PayTargetText::new("bob@example.com").unwrap(),
            Msat(10_000),
            Msat(50_000),
            Some("Tip"),
        );
        for sats in [5, 60] {
            let out_of_range = PayScreen::SendAmount {
                amount: Typed::try_from(Sats(sats)).ok(),
                notice: None,
                parse_ticket: Ticket(1),
                target: SendAmountTarget::Lnurl(Box::new(info.clone())),
            };
            assert_eq!(
                out_of_range.bar(),
                Bar::Three(
                    Shown::Live(Button::Back),
                    Shown::Live(Button::SendAll),
                    Shown::Muted(Button::Next),
                )
            );
        }
        let in_range = PayScreen::SendAmount {
            amount: Typed::try_from(Sats(25)).ok(),
            notice: None,
            parse_ticket: Ticket(1),
            target: SendAmountTarget::Lnurl(Box::new(info)),
        };
        assert_eq!(
            in_range.bar(),
            Bar::three(Button::Back, Button::SendAll, Button::Next)
        );
    }

    #[test]
    fn lnurl_send_all_prepares_clamped_confirm_and_cancel_returns_to_status() {
        let info = ParsedLnurl::new(
            PayTargetText::new("bob@example.com").unwrap(),
            Msat(10_000),
            Msat(50_000),
            Some("Tip"),
        );
        let screen = PayScreen::SendAmount {
            amount: Typed::try_from(Sats(25)).ok(),
            notice: None,
            parse_ticket: Ticket(1),
            target: SendAmountTarget::Lnurl(Box::new(info)),
        };
        let PayTap::Stay(preparing, req) = screen.tapped(
            Target::Button(Button::SendAll),
            LocalRate::Unwanted,
            T0,
            Ticket(2),
        ) else {
            panic!("expected stay on Preparing");
        };
        assert_eq!(
            req,
            Some(Request::PrepareLnurl {
                amount: LightningSendAmount::All,
                epoch: PinEpoch::default(),
                parse_ticket: Ticket(1),
                ticket: Ticket(2),
            })
        );
        let (confirm, est_req) = preparing.answered(
            Answer::LightningPrepared {
                outcome: Ok(PreparedLightningQuote::new(
                    Msat(50_000),
                    default_routing_fee(Msat(50_000)),
                    true,
                    Some(EXPIRES),
                    Some("Fresh server description"),
                )),
                ticket: Ticket(2),
            },
            LocalRate::Unwanted,
            T0,
            Ticket(3),
        );
        assert_eq!(
            est_req,
            Some(Request::EstimateFee {
                epoch: PinEpoch::default(),
                max_fee: default_routing_fee(Msat(50_000)),
                parse_ticket: Ticket(1),
                target: EstimateTarget::Lnurl {
                    prepare_ticket: Ticket(2),
                },
                ticket: Ticket(3),
            })
        );
        let PayScreen::Confirm {
            clamped,
            consent,
            ref target,
            ..
        } = confirm
        else {
            panic!("expected Confirm");
        };
        assert!(clamped);
        assert_eq!(
            consent,
            SendConsent::PreparedLnurl {
                amount: Msat(50_000),
                prepare_ticket: Ticket(2),
            }
        );
        assert_eq!(target.description(), Some("Fresh server description"));

        let (returned, req) = running_pay(confirm).tapped(Target::Button(Button::Cancel), T0);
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
                consent: SendConsent::FixedBolt11,
                epoch: PinEpoch::default(),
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
            consent: SendConsent::FixedBolt11,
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
        let amount = Msat(300_000);
        let max_fee = default_routing_fee(amount);
        let mut model = running_pay(PayScreen::SendFailed {
            amount,
            consent: SendConsent::AmountlessBolt11(amount),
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
                consent: SendConsent::AmountlessBolt11(amount),
                epoch: PinEpoch::default(),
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
            notice: None,
            parse_ticket: Ticket(1),
            target: SendAmountTarget::Bolt11(Box::new(ParsedInvoice::new(None, None, EXPIRES))),
        });
        model.tickets = Ticket(3);
        let (model, request) = model.tapped(Target::Button(Button::Next), T0);
        assert_eq!(
            request,
            Some(Request::EstimateFee {
                epoch: PinEpoch::default(),
                max_fee: default_routing_fee(Msat(300_000)),
                parse_ticket: Ticket(1),
                target: EstimateTarget::Bolt11 {
                    amount: Some(Msat(300_000)),
                },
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
            origin: ParseOrigin::Camera,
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
                max_fee: default_routing_fee(Msat(500_500)),
                parse_ticket: Ticket(1),
                target: EstimateTarget::Bolt11 { amount: None },
                ticket: Ticket(2),
            })
        );
        assert_eq!(
            fixed.0,
            PayScreen::Confirm {
                amount: Msat(500_500),
                clamped: false,
                consent: SendConsent::FixedBolt11,
                entered_at: T0,
                expired: false,
                fee_estimate: FeeEstimate::Checking,
                fee_ticket: Ticket(2),
                max_fee: default_routing_fee(Msat(500_500)),
                parse_ticket: Ticket(1),
                ready: false,
                target: ConfirmTarget::Bolt11(Box::new(ParsedInvoice::new(
                    Some(Msat(500_500)),
                    None,
                    EXPIRES,
                ))),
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
                    notice: None,
                    parse_ticket: Ticket(1),
                    target: SendAmountTarget::Bolt11(Box::new(ParsedInvoice::new(
                        None, None, EXPIRES,
                    ))),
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
            origin: ParseOrigin::Camera,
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
            notice: None,
            parse_ticket: Ticket(1),
            target: SendAmountTarget::Bolt11(Box::new(ParsedInvoice::new(None, None, EXPIRES))),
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
