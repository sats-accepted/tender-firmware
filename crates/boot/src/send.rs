//! Spec 01, Send flow: classifying parse, estimate, send and follow, and the pending invoice.

use core::fmt;

use tender_core::activity::SendFailure;
use tender_core::fee_rate::SatPerKvb as CoreSatPerKvb;
use tender_core::lnurl::LnurlTarget;
use tender_core::network::Network as CoreNetwork;
use tender_core::onchain_send::{RateRefused, Refused as OnchainRefused, SignedState};
use tender_core::scan::{Method, ScanError};
use tender_core::send::SendAllError;
use tender_fw_ui::{
    BumpInfo, BumpReadAnswer, BumpedPayment, FeeEstimate, Msat, NoBump, NoParse, NoPreflight,
    NoPrepare, NoSend, OnchainAmount, OnchainSendId, PayTargetText, QuotedRate, SatPerKvb, Sats,
    SendConsent, SendFailReason, SendFee, SentPayment, Ticket, Txid, UnsupportedMethod,
    default_routing_fee,
};

/// Projects Tender's validated `SatPerKvb` into the UI's zero-`bitcoin`-dep newtype.
#[must_use]
pub fn ui_sat_per_kvb(rate: CoreSatPerKvb) -> SatPerKvb {
    SatPerKvb::new(rate.get()).unwrap_or(SatPerKvb::MIN)
}

/// Maps Tender's `SendAllError` directly to the UI's `NoPrepare`, surfacing `required_balance`
/// (including routing fee) when present so the user sees the spendable balance needed.
#[must_use]
pub const fn classify_send_all_error(error: &SendAllError) -> NoPrepare {
    match error {
        SendAllError::BelowMinimum {
            min,
            required_balance,
            ..
        } => NoPrepare::BelowMinimum {
            needed: Msat(match required_balance {
                Some(required) => required.0,
                None => min.0,
            }),
        },
        SendAllError::InsufficientForFee { .. } => NoPrepare::InsufficientForFee,
        SendAllError::NoWholeSatInRange { .. } => NoPrepare::InvalidRange,
        SendAllError::NothingToSend => NoPrepare::NothingToSend,
    }
}

/// Redacted static label for `send prepare refused: <tag>`.
#[must_use]
pub const fn prepare_refusal_tag(error: NoPrepare) -> &'static str {
    match error {
        NoPrepare::BelowMinimum { .. } => "BelowMinimum",
        NoPrepare::Busy => "Busy",
        NoPrepare::Clock => "Clock",
        NoPrepare::Expired => "Expired",
        NoPrepare::InsufficientForFee => "InsufficientForFee",
        NoPrepare::InvalidRange => "InvalidRange",
        NoPrepare::Locked => "Locked",
        NoPrepare::NoChannel => "NoChannel",
        NoPrepare::NotServing => "NotServing",
        NoPrepare::NothingToSend => "NothingToSend",
        NoPrepare::PinDamaged => "PinDamaged",
        NoPrepare::Refused => "Refused",
        NoPrepare::Service => "Service",
        NoPrepare::Stale => "Stale",
        NoPrepare::Stopping => "Stopping",
        NoPrepare::TimedOut => "TimedOut",
        NoPrepare::Unavailable => "Unavailable",
        NoPrepare::Unsent(_) => "Unsent",
        NoPrepare::Unsupported => "Unsupported",
        NoPrepare::WrongNetwork => "WrongNetwork",
    }
}

/// Extracts the lowercase LUD-06 display label for an LNURL target: `user@domain` for an address,
/// or lowercase host (with non-default `:port`) for a bech32 LNURL.
pub fn lnurl_display_target(
    target: &LnurlTarget,
    network: CoreNetwork,
) -> Result<PayTargetText, NoParse> {
    match target {
        LnurlTarget::Address(address) => PayTargetText::new(&address.to_string()),
        LnurlTarget::Url(_) => {
            let url = target
                .request_url(network)
                .map_err(|_| NoParse::Malformed)?;
            let (scheme, rest) = url.split_once("://").ok_or(NoParse::Malformed)?;
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let host_port = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            let display = match (
                scheme,
                host_port.strip_suffix(":443"),
                host_port.strip_suffix(":80"),
            ) {
                ("https", Some(host), _) | ("http", _, Some(host)) => host,
                _ => host_port,
            };
            PayTargetText::new(&display.to_ascii_lowercase())
        }
    }
}

/// Projects Tender's unsupported payment `Method` into the UI's label enum.
#[must_use]
pub const fn unsupported_method(method: Method) -> UnsupportedMethod {
    match method {
        Method::Bark => UnsupportedMethod::Bark,
        Method::Bip353 | Method::HumanReadableName => UnsupportedMethod::HumanReadableName,
        Method::Cashu => UnsupportedMethod::Cashu,
        Method::Lnurl => UnsupportedMethod::Lnurl,
    }
}

/// 1:1 mirror of Tender's `SendState`, free of payloads and `Display` strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawSendState {
    Failed,
    Pending,
    Succeeded,
}

/// Subset of `ldk_node::NodeError` distinguished at `PayError::Send`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawSendNodeError {
    FailStopped,
    Other,
    RouteNotFound,
}

/// 1:1 mirror of all 22 Tender `PayError` variants, stripped of raw input and inner causes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawPayError {
    AmountGiven,
    AmountMissing,
    AmountOverLimit { limit: Msat },
    AmountZero,
    Duplicate { state: RawSendState },
    DuplicateRaced,
    Expired,
    FailStopped,
    Kv,
    NoChannel,
    NoSnapshot,
    NotRunning,
    OtherNetwork,
    OwnInvoice,
    Payment,
    ReadShutdown,
    RecordFailed,
    Send { source: RawSendNodeError },
    SendOverLimit { limit: Msat },
    SentToAnother { state: RawSendState },
    Shutdown,
    Unusable,
}

/// 1:1 mirror of all 6 Tender `ParseInvoiceError` variants, stripped of raw input, and the
/// refusals that follow a parse.
#[derive(Clone, Copy, Debug)]
pub enum RawParseError<'a> {
    Clock,
    Duplicate { state: RawSendState },
    Preflight { source: RawPayError },
    Scan(&'a ScanError),
    SentToAnother { state: RawSendState },
    Shutdown,
    Unchecked { source: RawPayError },
    ZeroAmount,
}

/// Refuses an invoice whose fixed amount is zero millisatoshis.
pub const fn reject_zero_amount(amount: Option<Msat>) -> Result<(), RawParseError<'static>> {
    match amount {
        None | Some(Msat(1..)) => Ok(()),
        Some(Msat(0)) => Err(RawParseError::ZeroAmount),
    }
}

/// 1:1 mirror of all 5 Tender `FollowError` variants, stripped of inner causes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawFollowError {
    Ended,
    Invoice,
    NoInvoice,
    NoSend,
    Payment(RawPayError),
}

/// 1:1 mirror of both Tender `SendEnd` variants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawSendEnd {
    Failed { reason: Option<SendFailReason> },
    Succeeded { fee: Option<Msat> },
}

/// Outcome of awaiting the node's `follow_send` task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawFollowOutcome {
    End(RawSendEnd),
    Error(RawFollowError),
    Joined,
}

/// Tender's `RoutingFeeEstimate`, keeping only the fee.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawFeeEstimate {
    Estimated { fee: Msat },
    NoSnapshot,
    NoUsableChannel,
    RouteNotFound,
}

/// 1:1 mirror of all 8 Tender `RoutingFeeError` variants, stripped of inner causes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawFeeError {
    AmountGiven,
    AmountMissing,
    AmountZero,
    FailStopped,
    NotRunning,
    OtherNetwork,
    Shutdown,
    Unexpected,
}

/// Whether a `NodeError` inside an on-chain send's error is the fail-stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawOnchainNodeError {
    FailStopped,
    Other,
}

/// 1:1 mirror of all 24 Tender `OnchainSendReason` variants, stripped of addresses and causes
/// but the fail-stop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RawOnchainSendReason<'a, Tx = ()> {
    BuiltUnrecorded,
    CannotSendDirect {
        source: RawOnchainNodeError,
    },
    CannotSplice {
        source: RawOnchainNodeError,
    },
    Decide,
    DirectRefused {
        source: RawOnchainNodeError,
    },
    DirectVersionExhausted,
    DuplicateInFlight,
    Entropy,
    FailStopped,
    Lost,
    Offline,
    OtherNetwork,
    OtherRequest,
    Rate(RateRefused),
    Refused(&'a OnchainRefused<Tx>),
    SignedUnrecorded,
    SlotTaken,
    SpliceRefused {
        source: RawOnchainNodeError,
    },
    StateUnknown,
    Underway,
    Unfinished,
    Unread {
        source: RawOnchainNodeError,
    },
    Unrecorded,
    Unsettled {
        why: Box<Self>,
        source: RawOnchainNodeError,
    },
}

/// An on-chain send's record as read: Tender's `OnchainSendState` and what the bump screen shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawOnchainPayment {
    Failed,
    Negotiating,
    Signed {
        state: SignedState,
        /// What arrives at the address.
        amount: Option<Sats>,
        fee: Option<Sats>,
        /// Signed version's fee rate from `SignedSend.version.cost`, never `OnchainPayment.rate`.
        rate: Option<SatPerKvb>,
        txid: Txid,
    },
}

/// Why an on-chain send's record could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawOnchainReadError {
    FailStopped,
    Other,
}

/// Disposition of a finished fee estimate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EstimateOutcome {
    Failed(RawFeeError),
    Halt,
    Shown(FeeEstimate),
}

/// Maps a fee estimate with fail-stop precedence over every result.
#[must_use]
pub fn classify_estimate(
    estimate: Result<RawFeeEstimate, RawFeeError>,
    fail_stopped: bool,
) -> EstimateOutcome {
    if fail_stopped {
        return EstimateOutcome::Halt;
    }
    match estimate {
        Err(RawFeeError::FailStopped) => EstimateOutcome::Halt,
        Err(error) => EstimateOutcome::Failed(error),
        Ok(RawFeeEstimate::Estimated { fee }) => EstimateOutcome::Shown(FeeEstimate::from(fee)),
        Ok(
            RawFeeEstimate::NoSnapshot
            | RawFeeEstimate::NoUsableChannel
            | RawFeeEstimate::RouteNotFound,
        ) => EstimateOutcome::Shown(FeeEstimate::Unavailable),
    }
}

/// Redacted static label for `fee estimate failed: <variant>`.
#[must_use]
pub const fn fee_error_tag(error: RawFeeError) -> &'static str {
    match error {
        RawFeeError::AmountGiven => "AmountGiven",
        RawFeeError::AmountMissing => "AmountMissing",
        RawFeeError::AmountZero => "AmountZero",
        RawFeeError::FailStopped => "FailStopped",
        RawFeeError::NotRunning => "NotRunning",
        RawFeeError::OtherNetwork => "OtherNetwork",
        RawFeeError::Shutdown => "Shutdown",
        RawFeeError::Unexpected => "Unexpected",
    }
}

/// Halt cause raised by the send path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendHalt {
    EventsEnded,
    FailStopped,
}

/// Disposition of a failed QR parse.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseOutcome {
    Halt,
    Refused(NoParse),
}

/// Disposition of a failed `Wallet::send` hand-over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PayOutcome {
    Halt,
    Refused(NoSend),
}

/// Disposition of a completed `follow_send` task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowOutcome {
    Halt(SendHalt),
    Refused(NoSend),
    Sent(SentPayment),
}

const fn is_pay_fail_stop(error: RawPayError) -> bool {
    matches!(
        error,
        RawPayError::FailStopped
            | RawPayError::Send {
                source: RawSendNodeError::FailStopped
            }
    )
}

const fn classify_scan(error: &ScanError) -> NoParse {
    match error {
        ScanError::Bolt12 { .. } => NoParse::UnsupportedBolt12,
        ScanError::Expired { .. } | ScanError::ExpiredByParser { .. } => NoParse::Expired,
        ScanError::Inconsistent { .. } => NoParse::Inconsistent,
        ScanError::Malformed { .. } => NoParse::Malformed,
        ScanError::OnChainOnly { .. } => NoParse::UnsupportedOnChain,
        ScanError::Parser { .. } => NoParse::Parser,
        ScanError::RequiredParameter { .. } => NoParse::RequiredParameter,
        ScanError::UnsupportedMethod { method, .. } => {
            NoParse::UnsupportedMethod(unsupported_method(*method))
        }
        ScanError::WrongNetwork { .. } => NoParse::WrongNetwork,
    }
}

const fn duplicate_refusal(state: RawSendState) -> NoParse {
    match state {
        RawSendState::Failed => NoParse::Expired,
        RawSendState::Pending => NoParse::AlreadyPending,
        RawSendState::Succeeded => NoParse::AlreadyPaid,
    }
}

const fn sent_to_another_refusal(state: RawSendState) -> NoParse {
    match state {
        RawSendState::Failed => NoParse::Expired,
        RawSendState::Pending => NoParse::OtherAlreadyPending,
        RawSendState::Succeeded => NoParse::OtherAlreadyPaid,
    }
}

const fn classify_preflight(error: RawPayError) -> NoParse {
    match error {
        RawPayError::AmountOverLimit { limit } => NoParse::AmountOverLimit { limit },
        RawPayError::AmountZero => NoParse::ZeroAmount,
        RawPayError::Duplicate { state } => duplicate_refusal(state),
        RawPayError::Expired => NoParse::Expired,
        RawPayError::NoChannel => NoParse::NoChannel,
        RawPayError::OtherNetwork => NoParse::WrongNetwork,
        RawPayError::OwnInvoice => NoParse::OwnInvoice,
        RawPayError::ReadShutdown | RawPayError::Shutdown => NoParse::Stopping,
        RawPayError::SentToAnother { state } => sent_to_another_refusal(state),
        RawPayError::AmountGiven
        | RawPayError::AmountMissing
        | RawPayError::DuplicateRaced
        | RawPayError::FailStopped
        | RawPayError::Kv
        | RawPayError::NoSnapshot
        | RawPayError::NotRunning
        | RawPayError::Payment
        | RawPayError::RecordFailed
        | RawPayError::Send { .. }
        | RawPayError::SendOverLimit { .. }
        | RawPayError::Unusable => NoParse::Unchecked,
    }
}

/// Maps a raw parse error with fail-stop precedence.
#[must_use]
pub const fn classify_parse(error: RawParseError<'_>, fail_stopped: bool) -> ParseOutcome {
    if fail_stopped {
        return ParseOutcome::Halt;
    }
    match error {
        RawParseError::Clock => ParseOutcome::Refused(NoParse::Clock),
        RawParseError::Duplicate { state } => ParseOutcome::Refused(duplicate_refusal(state)),
        RawParseError::Preflight { source } => {
            if is_pay_fail_stop(source) {
                ParseOutcome::Halt
            } else {
                ParseOutcome::Refused(classify_preflight(source))
            }
        }
        RawParseError::Scan(scan) => ParseOutcome::Refused(classify_scan(scan)),
        RawParseError::SentToAnother { state } => {
            ParseOutcome::Refused(sent_to_another_refusal(state))
        }
        RawParseError::Shutdown => ParseOutcome::Refused(NoParse::Stopping),
        RawParseError::Unchecked { source } => {
            if is_pay_fail_stop(source) {
                ParseOutcome::Halt
            } else {
                ParseOutcome::Refused(NoParse::Unchecked)
            }
        }
        RawParseError::ZeroAmount => ParseOutcome::Refused(NoParse::ZeroAmount),
    }
}

/// Maps a raw pay error with fail-stop precedence over every variant.
#[must_use]
pub const fn classify_pay(error: RawPayError, fail_stopped: bool) -> PayOutcome {
    if fail_stopped {
        return PayOutcome::Halt;
    }
    match error {
        RawPayError::AmountGiven => PayOutcome::Refused(NoSend::AmountGiven),
        RawPayError::AmountMissing => PayOutcome::Refused(NoSend::AmountMissing),
        RawPayError::AmountOverLimit { limit } => {
            PayOutcome::Refused(NoSend::AmountOverLimit { limit })
        }
        RawPayError::AmountZero => PayOutcome::Refused(NoSend::AmountZero),
        RawPayError::Duplicate { state } => PayOutcome::Refused(match state {
            RawSendState::Failed => NoSend::AlreadyRecorded,
            RawSendState::Pending => NoSend::AlreadyPending,
            RawSendState::Succeeded => NoSend::AlreadyPaid,
        }),
        RawPayError::DuplicateRaced => PayOutcome::Refused(NoSend::DuplicateRaced),
        RawPayError::Expired => PayOutcome::Refused(NoSend::Expired),
        RawPayError::FailStopped => PayOutcome::Halt,
        RawPayError::Kv => PayOutcome::Refused(NoSend::Kv),
        RawPayError::NoChannel => PayOutcome::Refused(NoSend::NoChannel),
        RawPayError::NoSnapshot => PayOutcome::Refused(NoSend::NoSnapshot),
        RawPayError::NotRunning => PayOutcome::Refused(NoSend::NotRunning),
        RawPayError::OtherNetwork => PayOutcome::Refused(NoSend::OtherNetwork),
        RawPayError::OwnInvoice => PayOutcome::Refused(NoSend::OwnInvoice),
        RawPayError::Payment => PayOutcome::Refused(NoSend::PaymentRead),
        RawPayError::ReadShutdown | RawPayError::Shutdown => PayOutcome::Refused(NoSend::Stopping),
        RawPayError::RecordFailed => PayOutcome::Refused(NoSend::RecordFailed),
        RawPayError::Send { source } => match source {
            RawSendNodeError::FailStopped => PayOutcome::Halt,
            RawSendNodeError::Other => PayOutcome::Refused(NoSend::SendFailed),
            RawSendNodeError::RouteNotFound => PayOutcome::Refused(NoSend::NoRoute),
        },
        RawPayError::SendOverLimit { limit } => {
            PayOutcome::Refused(NoSend::SendOverLimit { limit })
        }
        RawPayError::SentToAnother { state } => PayOutcome::Refused(match state {
            RawSendState::Failed => NoSend::AlreadyRecorded,
            RawSendState::Pending => NoSend::OtherAlreadyPending,
            RawSendState::Succeeded => NoSend::OtherAlreadyPaid,
        }),
        RawPayError::Unusable => PayOutcome::Refused(NoSend::Unusable),
    }
}

/// Maps a failed `Wallet::send_onchain` with fail-stop precedence over every variant.
#[must_use]
pub fn classify_onchain_send<Tx>(
    reason: &RawOnchainSendReason<'_, Tx>,
    fail_stopped: bool,
) -> PayOutcome {
    if fail_stopped {
        return PayOutcome::Halt;
    }
    match reason {
        RawOnchainSendReason::BuiltUnrecorded
        | RawOnchainSendReason::SignedUnrecorded
        | RawOnchainSendReason::StateUnknown
        | RawOnchainSendReason::Unfinished => PayOutcome::Refused(NoSend::Unknown),
        RawOnchainSendReason::CannotSendDirect { source }
        | RawOnchainSendReason::CannotSplice { source }
        | RawOnchainSendReason::DirectRefused { source }
        | RawOnchainSendReason::SpliceRefused { source } => {
            unless_fail_stopped(*source, NoSend::SendFailed)
        }
        RawOnchainSendReason::Decide
        | RawOnchainSendReason::Entropy
        | RawOnchainSendReason::Lost => PayOutcome::Refused(NoSend::SendFailed),
        RawOnchainSendReason::DirectVersionExhausted => {
            PayOutcome::Refused(NoSend::DirectVersionExhausted)
        }
        RawOnchainSendReason::DuplicateInFlight => PayOutcome::Refused(NoSend::DuplicateInFlight),
        RawOnchainSendReason::FailStopped => PayOutcome::Halt,
        RawOnchainSendReason::Offline => PayOutcome::Refused(NoSend::LspOffline),
        RawOnchainSendReason::OtherNetwork => PayOutcome::Refused(NoSend::OtherNetwork),
        RawOnchainSendReason::OtherRequest => PayOutcome::Refused(NoSend::Stale),
        RawOnchainSendReason::Rate(refused) => PayOutcome::Refused(rate_refusal(*refused)),
        RawOnchainSendReason::Refused(refused) => PayOutcome::Refused(onchain_refusal(refused)),
        RawOnchainSendReason::SlotTaken => PayOutcome::Refused(NoSend::Busy),
        RawOnchainSendReason::Underway => PayOutcome::Refused(NoSend::AlreadyPending),
        RawOnchainSendReason::Unread { source } => unless_fail_stopped(*source, NoSend::Unknown),
        RawOnchainSendReason::Unrecorded => PayOutcome::Refused(NoSend::RecordFailed),
        // The record still reads as negotiating, so `why` decides nothing but a halt.
        RawOnchainSendReason::Unsettled { why, source } => {
            match classify_onchain_send(why, fail_stopped) {
                PayOutcome::Halt => PayOutcome::Halt,
                PayOutcome::Refused(_) => unless_fail_stopped(*source, NoSend::Unknown),
            }
        }
    }
}

const fn unless_fail_stopped(source: RawOnchainNodeError, refusal: NoSend) -> PayOutcome {
    match source {
        RawOnchainNodeError::FailStopped => PayOutcome::Halt,
        RawOnchainNodeError::Other => PayOutcome::Refused(refusal),
    }
}

/// Classification of an on-chain fee preflight error, with fail-stop precedence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreflightOutcome {
    Halt,
    Refused(NoPreflight),
}

/// Maps a failed `Wallet::preflight_onchain*` with fail-stop precedence over every variant.
#[must_use]
pub fn classify_onchain_preflight<Tx>(
    reason: &RawOnchainSendReason<'_, Tx>,
    fail_stopped: bool,
) -> PreflightOutcome {
    if fail_stopped {
        return PreflightOutcome::Halt;
    }
    match reason {
        RawOnchainSendReason::BuiltUnrecorded
        | RawOnchainSendReason::Decide
        | RawOnchainSendReason::DirectVersionExhausted
        | RawOnchainSendReason::Entropy
        | RawOnchainSendReason::Lost
        | RawOnchainSendReason::Rate(_)
        | RawOnchainSendReason::SignedUnrecorded
        | RawOnchainSendReason::SlotTaken
        | RawOnchainSendReason::StateUnknown
        | RawOnchainSendReason::Underway
        | RawOnchainSendReason::Unfinished
        | RawOnchainSendReason::Unrecorded => PreflightOutcome::Refused(NoPreflight::Unavailable),
        RawOnchainSendReason::CannotSendDirect { source }
        | RawOnchainSendReason::CannotSplice { source }
        | RawOnchainSendReason::DirectRefused { source }
        | RawOnchainSendReason::SpliceRefused { source }
        | RawOnchainSendReason::Unread { source } => match source {
            RawOnchainNodeError::FailStopped => PreflightOutcome::Halt,
            RawOnchainNodeError::Other => PreflightOutcome::Refused(NoPreflight::Unavailable),
        },
        RawOnchainSendReason::DuplicateInFlight => {
            PreflightOutcome::Refused(NoPreflight::DuplicateInFlight)
        }
        RawOnchainSendReason::FailStopped => PreflightOutcome::Halt,
        RawOnchainSendReason::Offline => PreflightOutcome::Refused(NoPreflight::Offline),
        RawOnchainSendReason::OtherNetwork => PreflightOutcome::Refused(NoPreflight::WrongNetwork),
        RawOnchainSendReason::OtherRequest => PreflightOutcome::Refused(NoPreflight::Stale),
        RawOnchainSendReason::Refused(refused) => {
            PreflightOutcome::Refused(preflight_refusal(refused))
        }
        RawOnchainSendReason::Unsettled { why, source } => {
            match classify_onchain_preflight(why, fail_stopped) {
                PreflightOutcome::Halt => PreflightOutcome::Halt,
                PreflightOutcome::Refused(_) => match source {
                    RawOnchainNodeError::FailStopped => PreflightOutcome::Halt,
                    RawOnchainNodeError::Other => {
                        PreflightOutcome::Refused(NoPreflight::Unavailable)
                    }
                },
            }
        }
    }
}

#[must_use]
pub const fn preflight_refusal<Tx>(refused: &OnchainRefused<Tx>) -> NoPreflight {
    match refused {
        OnchainRefused::BelowDust { limit, .. } => NoPreflight::BelowDust {
            limit: Sats(limit.0),
        },
        OnchainRefused::ChannelUnusable => NoPreflight::Unusable,
        OnchainRefused::CloseUnresolved => NoPreflight::CloseUnresolved,
        OnchainRefused::NoSpendableCoin { .. } => NoPreflight::NoSpendableCoin,
        OnchainRefused::NothingToSend { .. } => NoPreflight::NothingToSend,
        OnchainRefused::OverMaximum { max, .. } => NoPreflight::OverMaximum { max: Sats(max.0) },
        OnchainRefused::SpliceUnlocked(_) => NoPreflight::SpliceUnlocked,
    }
}

fn rate_refusal(refused: RateRefused) -> NoSend {
    match refused {
        RateRefused::BelowEstimate { estimate, .. } => NoSend::RateBelowEstimate {
            estimate: ui_sat_per_kvb(estimate.sat_per_kvb()),
        },
        // `tender-core` `onchain_send.rs` `rate()` skips the limit check for `FeeSelection::Custom`.
        RateRefused::OverLimit { .. } => NoSend::SendFailed,
    }
}

const fn onchain_refusal<Tx>(refused: &OnchainRefused<Tx>) -> NoSend {
    match refused {
        OnchainRefused::BelowDust { limit, .. } => NoSend::BelowDust {
            limit: Sats(limit.0),
        },
        OnchainRefused::ChannelUnusable => NoSend::Unusable,
        OnchainRefused::CloseUnresolved => NoSend::CloseUnresolved,
        OnchainRefused::NoSpendableCoin { .. } => NoSend::NoSpendableCoin,
        OnchainRefused::NothingToSend { .. } => NoSend::NothingToSend,
        OnchainRefused::OverMaximum { max, .. } => NoSend::OverMaximum { max: Sats(max.0) },
        OnchainRefused::SpliceUnlocked(_) => NoSend::SpliceUnlocked,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BumpReadOutcome {
    Answer(BumpReadAnswer),
    Halt(SendHalt),
}

/// Classifies `Wallet::onchain_payment` for `Request::ReadBump`, with fail-stop precedence.
#[must_use]
pub fn classify_bump_read(
    id: OnchainSendId,
    payment: Result<Option<RawOnchainPayment>, RawOnchainReadError>,
    fail_stopped: bool,
) -> BumpReadOutcome {
    if fail_stopped {
        return BumpReadOutcome::Halt(SendHalt::FailStopped);
    }
    match payment {
        Err(RawOnchainReadError::FailStopped) => BumpReadOutcome::Halt(SendHalt::FailStopped),
        Err(RawOnchainReadError::Other) => {
            BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::ReadFailed))
        }
        Ok(None | Some(RawOnchainPayment::Failed | RawOnchainPayment::Negotiating)) => {
            BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::NotConfirming))
        }
        Ok(Some(RawOnchainPayment::Signed {
            state,
            amount,
            fee,
            rate,
            txid,
        })) => match state {
            SignedState::Confirmed { .. } => {
                BumpReadOutcome::Answer(BumpReadAnswer::Confirmed(BumpedPayment {
                    amount,
                    fee,
                    txid,
                }))
            }
            SignedState::Confirming => BumpReadOutcome::Answer(BumpReadAnswer::Ready(BumpInfo {
                amount,
                current_fee: fee,
                current_rate: rate,
                id,
                txid,
            })),
            SignedState::Conflicted => {
                BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::NotConfirming))
            }
        },
    }
}

/// Maps a raw follow outcome with fail-stop precedence over every variant.
#[must_use]
pub fn classify_follow(
    outcome: RawFollowOutcome,
    amount: Msat,
    fail_stopped: bool,
) -> FollowOutcome {
    if fail_stopped {
        return FollowOutcome::Halt(SendHalt::FailStopped);
    }
    match outcome {
        RawFollowOutcome::End(RawSendEnd::Failed { reason }) => {
            FollowOutcome::Refused(NoSend::Failed { reason })
        }
        RawFollowOutcome::End(RawSendEnd::Succeeded { fee }) => {
            FollowOutcome::Sent(SentPayment::Bolt11 {
                amount,
                fee: SendFee::from(fee),
            })
        }
        RawFollowOutcome::Error(RawFollowError::Ended) => {
            FollowOutcome::Halt(SendHalt::EventsEnded)
        }
        RawFollowOutcome::Error(
            RawFollowError::Invoice | RawFollowError::NoInvoice | RawFollowError::NoSend,
        )
        | RawFollowOutcome::Joined => FollowOutcome::Refused(NoSend::Unknown),
        RawFollowOutcome::Error(RawFollowError::Payment(pay)) => {
            if is_pay_fail_stop(pay) {
                FollowOutcome::Halt(SendHalt::FailStopped)
            } else {
                FollowOutcome::Refused(NoSend::Unknown)
            }
        }
    }
}

/// Projects Tender's typed [`SendFailure`] into the UI's failure reason.
#[must_use]
pub const fn send_fail_reason(failure: SendFailure) -> Option<SendFailReason> {
    match failure {
        SendFailure::BlindedPathCreationFailed => Some(SendFailReason::BlindedPathCreationFailed),
        SendFailure::InvoiceRequestExpired => Some(SendFailReason::InvoiceRequestExpired),
        SendFailure::InvoiceRequestRejected => Some(SendFailReason::InvoiceRequestRejected),
        SendFailure::PaymentExpired => Some(SendFailReason::PaymentExpired),
        SendFailure::RecipientRejected => Some(SendFailReason::RecipientRejected),
        SendFailure::RetriesExhausted => Some(SendFailReason::RetriesExhausted),
        SendFailure::RouteNotFound => Some(SendFailReason::RouteNotFound),
        SendFailure::UnexpectedError => Some(SendFailReason::UnexpectedError),
        SendFailure::Unknown => None,
        SendFailure::UnknownRequiredFeatures => Some(SendFailReason::UnknownRequiredFeatures),
        SendFailure::UserAbandoned => Some(SendFailReason::UserAbandoned),
    }
}

/// Redacted static label for `send parse refused: <variant>`.
#[must_use]
pub const fn parse_refusal_tag(error: NoParse) -> &'static str {
    match error {
        NoParse::AlreadyPaid => "AlreadyPaid",
        NoParse::AlreadyPending => "AlreadyPending",
        NoParse::AmountOverLimit { .. } => "AmountOverLimit",
        NoParse::Busy => "Busy",
        NoParse::Clock => "Clock",
        NoParse::Expired => "Expired",
        NoParse::Inconsistent => "Inconsistent",
        NoParse::InvalidRange => "InvalidRange",
        NoParse::LnurlBusy => "LnurlBusy",
        NoParse::LnurlRejected => "LnurlRejected",
        NoParse::LnurlService => "LnurlService",
        NoParse::LnurlTimedOut => "LnurlTimedOut",
        NoParse::LnurlUnavailable => "LnurlUnavailable",
        NoParse::Locked => "Locked",
        NoParse::Malformed => "Malformed",
        NoParse::NoChannel => "NoChannel",
        NoParse::NotServing => "NotServing",
        NoParse::OtherAlreadyPaid => "OtherAlreadyPaid",
        NoParse::OtherAlreadyPending => "OtherAlreadyPending",
        NoParse::OwnInvoice => "OwnInvoice",
        NoParse::Parser => "Parser",
        NoParse::PinDamaged => "PinDamaged",
        NoParse::RequiredParameter => "RequiredParameter",
        NoParse::Stopping => "Stopping",
        NoParse::TooLong => "TooLong",
        NoParse::Unchecked => "Unchecked",
        NoParse::Unsent(_) => "Unsent",
        NoParse::UnsupportedBolt12 => "UnsupportedBolt12",
        NoParse::UnsupportedMethod(method) => match method {
            UnsupportedMethod::Bark => "UnsupportedBark",
            UnsupportedMethod::Cashu => "UnsupportedCashu",
            UnsupportedMethod::HumanReadableName => "UnsupportedHumanReadableName",
            UnsupportedMethod::Lnurl => "UnsupportedLnurl",
        },
        NoParse::UnsupportedOnChain => "UnsupportedOnChain",
        NoParse::WrongNetwork => "WrongNetwork",
        NoParse::ZeroAmount => "ZeroAmount",
    }
}

/// Redacted static label for `send refused: <variant> retryable=<bool>`.
#[must_use]
pub const fn send_refusal_tag(error: NoSend) -> &'static str {
    match error {
        NoSend::AlreadyPaid => "AlreadyPaid",
        NoSend::AlreadyPending => "AlreadyPending",
        NoSend::AlreadyRecorded => "AlreadyRecorded",
        NoSend::AmountGiven => "AmountGiven",
        NoSend::AmountMissing => "AmountMissing",
        NoSend::AmountOverLimit { .. } => "AmountOverLimit",
        NoSend::AmountZero => "AmountZero",
        NoSend::BelowDust { .. } => "BelowDust",
        NoSend::Busy => "Busy",
        NoSend::CloseUnresolved => "CloseUnresolved",
        NoSend::DirectVersionExhausted => "DirectVersionExhausted",
        NoSend::DuplicateInFlight => "DuplicateInFlight",
        NoSend::DuplicateRaced => "DuplicateRaced",
        NoSend::Expired => "Expired",
        NoSend::Failed { .. } => "Failed",
        NoSend::Kv => "Kv",
        NoSend::Locked => "Locked",
        NoSend::LspOffline => "LspOffline",
        NoSend::NoChannel => "NoChannel",
        NoSend::NoRoute => "NoRoute",
        NoSend::NoSnapshot => "NoSnapshot",
        NoSend::NoSpendableCoin => "NoSpendableCoin",
        NoSend::NotRunning => "NotRunning",
        NoSend::NotServing => "NotServing",
        NoSend::NothingToSend => "NothingToSend",
        NoSend::OnchainConflicted => "OnchainConflicted",
        NoSend::OnchainFailed { .. } => "OnchainFailed",
        NoSend::OtherAlreadyPaid => "OtherAlreadyPaid",
        NoSend::OtherAlreadyPending => "OtherAlreadyPending",
        NoSend::OtherNetwork => "OtherNetwork",
        NoSend::OverMaximum { .. } => "OverMaximum",
        NoSend::OwnInvoice => "OwnInvoice",
        NoSend::PaymentRead => "PaymentRead",
        NoSend::PinDamaged => "PinDamaged",
        NoSend::RateBelowEstimate { .. } => "RateBelowEstimate",
        NoSend::RecordFailed => "RecordFailed",
        NoSend::SendFailed => "SendFailed",
        NoSend::SendOverLimit { .. } => "SendOverLimit",
        NoSend::SpliceUnlocked => "SpliceUnlocked",
        NoSend::Stale => "Stale",
        NoSend::Stopping => "Stopping",
        NoSend::Unknown => "Unknown",
        NoSend::Unsent(_) => "Unsent",
        NoSend::Unusable => "Unusable",
    }
}

/// Redacted static label for `send failed: reason=<variant|none>`.
#[must_use]
pub const fn fail_reason_tag(reason: Option<SendFailReason>) -> &'static str {
    match reason {
        None => "none",
        Some(SendFailReason::BlindedPathCreationFailed) => "BlindedPathCreationFailed",
        Some(SendFailReason::InvoiceRequestExpired) => "InvoiceRequestExpired",
        Some(SendFailReason::InvoiceRequestRejected) => "InvoiceRequestRejected",
        Some(SendFailReason::PaymentExpired) => "PaymentExpired",
        Some(SendFailReason::RecipientRejected) => "RecipientRejected",
        Some(SendFailReason::RetriesExhausted) => "RetriesExhausted",
        Some(SendFailReason::RouteNotFound) => "RouteNotFound",
        Some(SendFailReason::UnexpectedError) => "UnexpectedError",
        Some(SendFailReason::UnknownRequiredFeatures) => "UnknownRequiredFeatures",
        Some(SendFailReason::UserAbandoned) => "UserAbandoned",
    }
}

/// The id the attempts of one held on-chain send go under.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntentId<I> {
    id: I,
    last_request: Option<(OnchainAmount, QuotedRate)>,
}

impl<I: Copy> IntentId<I> {
    #[must_use]
    pub const fn new(id: I) -> Self {
        Self {
            id,
            last_request: None,
        }
    }

    /// The id of an attempt for `(amount, fee_rate)`: a fresh one if the attempt before named
    /// another amount or rate, as Tender refuses an id of another request.
    pub fn attempt(
        &mut self,
        amount: OnchainAmount,
        fee_rate: QuotedRate,
        mint: impl FnOnce() -> I,
    ) -> I {
        let key = (amount, fee_rate);
        if self.last_request.is_some_and(|last| last != key) {
            self.id = mint();
        }
        self.last_request = Some(key);
        self.id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PreparedLnurlConsent {
    amount: Msat,
    max_fee: Msat,
    prepare_ticket: Ticket,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingKind {
    Bolt11 {
        invoice_amount: Option<Msat>,
    },
    Lnurl {
        prepared: Option<PreparedLnurlConsent>,
    },
    OnChain,
}

/// Parsed destination held while the user confirms or retries a send.
struct PendingPayable<P> {
    kind: PendingKind,
    parse_ticket: Ticket,
    payable: P,
}

impl<P> fmt::Debug for PendingPayable<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingPayable")
            .field("kind", &self.kind)
            .field("parse_ticket", &self.parse_ticket)
            .field("payable", &"<redacted>")
            .finish()
    }
}

/// Validated parameters ready to pass to `Wallet::send`.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct PreparedSend<P> {
    pub amount: Msat,
    pub max_fee: Msat,
    pub override_amount: Option<Msat>,
    pub payable: P,
}

impl<P> fmt::Debug for PreparedSend<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedSend")
            .field("amount", &self.amount)
            .field("max_fee", &self.max_fee)
            .field("override_amount", &self.override_amount)
            .field("payable", &"<redacted>")
            .finish()
    }
}

/// Single-slot guard binding a send request to the active parsed invoice, amount, and fee cap.
pub struct SendSlot<P> {
    pending: Option<PendingPayable<P>>,
}

impl<P> fmt::Debug for SendSlot<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendSlot")
            .field("pending", &self.pending)
            .finish()
    }
}

impl<P> Default for SendSlot<P> {
    fn default() -> Self {
        Self { pending: None }
    }
}

impl<P> SendSlot<P> {
    /// Stores a parsed BOLT 11 invoice unless its fixed amount is zero millisatoshis.
    pub fn store(
        &mut self,
        parse_ticket: Ticket,
        invoice_amount: Option<Msat>,
        payable: P,
    ) -> Result<(), NoParse> {
        if invoice_amount == Some(Msat(0)) {
            return Err(NoParse::ZeroAmount);
        }
        self.pending = Some(PendingPayable {
            kind: PendingKind::Bolt11 { invoice_amount },
            parse_ticket,
            payable,
        });
        Ok(())
    }

    /// Stores a parsed on-chain address unless its asked amount is zero satoshis.
    pub fn store_onchain(
        &mut self,
        parse_ticket: Ticket,
        asked: Option<Sats>,
        payable: P,
    ) -> Result<(), NoParse> {
        if asked == Some(Sats(0)) {
            return Err(NoParse::ZeroAmount);
        }
        self.pending = Some(PendingPayable {
            kind: PendingKind::OnChain,
            parse_ticket,
            payable,
        });
        Ok(())
    }

    /// Stores a resolved LNURL-pay destination with no prepared invoice yet.
    pub fn store_lnurl(&mut self, parse_ticket: Ticket, payable: P) {
        self.pending = Some(PendingPayable {
            kind: PendingKind::Lnurl { prepared: None },
            parse_ticket,
            payable,
        });
    }

    /// Records prepared LNURL quote consent iff `parse_ticket` matches an active LNURL slot.
    pub fn record_prepared_lnurl(
        &mut self,
        parse_ticket: Ticket,
        prepare_ticket: Ticket,
        amount: Msat,
        max_fee: Msat,
        update: impl FnOnce(&mut P),
    ) -> bool {
        if amount.0 == 0 || max_fee != default_routing_fee(amount) {
            return false;
        }
        let Some(pending) = self
            .pending
            .as_mut()
            .filter(|pending| pending.parse_ticket == parse_ticket)
        else {
            return false;
        };
        let PendingKind::Lnurl { prepared } = &mut pending.kind else {
            return false;
        };
        *prepared = Some(PreparedLnurlConsent {
            amount,
            max_fee,
            prepare_ticket,
        });
        update(&mut pending.payable);
        true
    }

    /// The parsed destination still bound to `parse_ticket`, if any.
    #[must_use]
    pub fn payable(&self, parse_ticket: Ticket) -> Option<&P> {
        self.pending
            .as_ref()
            .filter(|pending| pending.parse_ticket == parse_ticket)
            .map(|pending| &pending.payable)
    }

    /// What is still bound to `parse_ticket`, to amend for an attempt, unless a send is under way.
    pub fn held_mut(&mut self, busy: bool, parse_ticket: Ticket) -> Result<&mut P, NoSend> {
        if busy {
            return Err(NoSend::Busy);
        }
        self.pending
            .as_mut()
            .filter(|pending| pending.parse_ticket == parse_ticket)
            .map(|pending| &mut pending.payable)
            .ok_or(NoSend::Stale)
    }

    /// Validates busy state, ticket binding, destination consent, and exact default fee cap.
    pub fn prepare(
        &self,
        busy: bool,
        parse_ticket: Ticket,
        consent: SendConsent,
        max_fee: Msat,
    ) -> Result<PreparedSend<&P>, NoSend> {
        if busy {
            return Err(NoSend::Busy);
        }
        let Some(pending) = &self.pending else {
            return Err(NoSend::Stale);
        };
        if pending.parse_ticket != parse_ticket {
            return Err(NoSend::Stale);
        }
        let (resolved, override_amount) = match (pending.kind, consent) {
            (
                PendingKind::Bolt11 {
                    invoice_amount: Some(invoice_msat),
                },
                SendConsent::FixedBolt11,
            ) if invoice_msat.0 > 0 => (invoice_msat, None),
            (
                PendingKind::Bolt11 {
                    invoice_amount: None,
                },
                SendConsent::AmountlessBolt11(msat),
            ) if msat.0 > 0 => (msat, Some(msat)),
            (
                PendingKind::Lnurl {
                    prepared: Some(slot),
                },
                SendConsent::PreparedLnurl {
                    amount,
                    prepare_ticket,
                },
            ) if slot.prepare_ticket == prepare_ticket
                && slot.amount == amount
                && slot.max_fee == max_fee
                && amount.0 > 0 =>
            {
                (amount, None)
            }
            _ => return Err(NoSend::Stale),
        };
        if max_fee != default_routing_fee(resolved) {
            return Err(NoSend::Stale);
        }
        Ok(PreparedSend {
            amount: resolved,
            max_fee,
            override_amount,
            payable: &pending.payable,
        })
    }

    /// Clears the slot on an outcome that keeps nothing to resend, only if it still holds
    /// `finished_parse_ticket`.
    pub fn finish(&mut self, finished_parse_ticket: Ticket, outcome: &Result<SentPayment, NoSend>) {
        let terminal = match outcome {
            Ok(_) => true,
            Err(error) => !error.keeps_slot(),
        };
        if terminal
            && self
                .pending
                .as_ref()
                .is_some_and(|slot| slot.parse_ticket == finished_parse_ticket)
        {
            self.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;
    use std::time::Duration;

    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    use lightning::types::payment::{PaymentHash as LdkPaymentHash, PaymentSecret};
    use lightning_invoice::{Currency, InvoiceBuilder};
    use proptest::prelude::*;
    use tender_core::amount::Sat;
    use tender_core::fee_rate::{FeeRate, MaxOnchainSendFeeRate, ResolvedRate};
    use tender_core::network::Network;
    use tender_core::onchain_send::LeftOut;
    use tender_core::receive::UnlockedSplice;
    use tender_core::scan::{Found, InvoiceCurrency, Malformed, ParserContract, scan};
    use tender_fw_ui::{OnchainFailReason, PositiveSats, Sats, Unsent};

    use super::*;

    // A variant that fails to compile here is also missing from the tables and strategies below.
    const _: fn(NoParse) = |value| match value {
        NoParse::AlreadyPaid
        | NoParse::AlreadyPending
        | NoParse::AmountOverLimit { .. }
        | NoParse::Busy
        | NoParse::Clock
        | NoParse::Expired
        | NoParse::Inconsistent
        | NoParse::InvalidRange
        | NoParse::LnurlBusy
        | NoParse::LnurlRejected
        | NoParse::LnurlService
        | NoParse::LnurlTimedOut
        | NoParse::LnurlUnavailable
        | NoParse::Locked
        | NoParse::Malformed
        | NoParse::NoChannel
        | NoParse::NotServing
        | NoParse::OtherAlreadyPaid
        | NoParse::OtherAlreadyPending
        | NoParse::OwnInvoice
        | NoParse::Parser
        | NoParse::PinDamaged
        | NoParse::RequiredParameter
        | NoParse::Stopping
        | NoParse::TooLong
        | NoParse::Unchecked
        | NoParse::Unsent(Unsent::Closed | Unsent::Full)
        | NoParse::UnsupportedBolt12
        | NoParse::UnsupportedMethod(_)
        | NoParse::UnsupportedOnChain
        | NoParse::WrongNetwork
        | NoParse::ZeroAmount => {}
    };
    const _: fn(NoSend) = |value| match value {
        NoSend::AlreadyPaid
        | NoSend::AlreadyPending
        | NoSend::AlreadyRecorded
        | NoSend::AmountGiven
        | NoSend::AmountMissing
        | NoSend::AmountOverLimit { .. }
        | NoSend::AmountZero
        | NoSend::BelowDust { .. }
        | NoSend::Busy
        | NoSend::CloseUnresolved
        | NoSend::DirectVersionExhausted
        | NoSend::DuplicateInFlight
        | NoSend::DuplicateRaced
        | NoSend::Expired
        | NoSend::Failed { .. }
        | NoSend::Kv
        | NoSend::Locked
        | NoSend::LspOffline
        | NoSend::NoChannel
        | NoSend::NoRoute
        | NoSend::NoSnapshot
        | NoSend::NoSpendableCoin
        | NoSend::NotRunning
        | NoSend::NotServing
        | NoSend::NothingToSend
        | NoSend::OnchainConflicted
        | NoSend::OnchainFailed { .. }
        | NoSend::OtherAlreadyPaid
        | NoSend::OtherAlreadyPending
        | NoSend::OtherNetwork
        | NoSend::OverMaximum { .. }
        | NoSend::OwnInvoice
        | NoSend::PaymentRead
        | NoSend::PinDamaged
        | NoSend::RateBelowEstimate { .. }
        | NoSend::RecordFailed
        | NoSend::SendFailed
        | NoSend::SendOverLimit { .. }
        | NoSend::SpliceUnlocked
        | NoSend::Stale
        | NoSend::Stopping
        | NoSend::Unknown
        | NoSend::Unsent(Unsent::Closed | Unsent::Full)
        | NoSend::Unusable => {}
    };
    const _: fn(RawFollowError) = |value| match value {
        RawFollowError::Ended
        | RawFollowError::Invoice
        | RawFollowError::NoInvoice
        | RawFollowError::NoSend
        | RawFollowError::Payment(_) => {}
    };
    const _: fn(RawFollowOutcome) = |value| match value {
        RawFollowOutcome::End(RawSendEnd::Failed { .. } | RawSendEnd::Succeeded { .. })
        | RawFollowOutcome::Error(_)
        | RawFollowOutcome::Joined => {}
    };
    const _: fn(RawParseError<'_>) = |value| match value {
        RawParseError::Clock
        | RawParseError::Duplicate { .. }
        | RawParseError::Preflight { .. }
        | RawParseError::Scan(_)
        | RawParseError::SentToAnother { .. }
        | RawParseError::Shutdown
        | RawParseError::Unchecked { .. }
        | RawParseError::ZeroAmount => {}
    };
    const _: fn(RawPayError) = |value| match value {
        RawPayError::AmountGiven
        | RawPayError::AmountMissing
        | RawPayError::AmountOverLimit { .. }
        | RawPayError::AmountZero
        | RawPayError::Duplicate { .. }
        | RawPayError::DuplicateRaced
        | RawPayError::Expired
        | RawPayError::FailStopped
        | RawPayError::Kv
        | RawPayError::NoChannel
        | RawPayError::NoSnapshot
        | RawPayError::NotRunning
        | RawPayError::OtherNetwork
        | RawPayError::OwnInvoice
        | RawPayError::Payment
        | RawPayError::ReadShutdown
        | RawPayError::RecordFailed
        | RawPayError::Send { .. }
        | RawPayError::SendOverLimit { .. }
        | RawPayError::SentToAnother { .. }
        | RawPayError::Shutdown
        | RawPayError::Unusable => {}
    };
    const _: fn(&ScanError) = |value| match value {
        ScanError::Bolt12 { .. }
        | ScanError::Expired { .. }
        | ScanError::ExpiredByParser { .. }
        | ScanError::Inconsistent { .. }
        | ScanError::Malformed { .. }
        | ScanError::OnChainOnly { .. }
        | ScanError::Parser { .. }
        | ScanError::RequiredParameter { .. }
        | ScanError::UnsupportedMethod { .. }
        | ScanError::WrongNetwork { .. } => {}
    };
    const _: fn(RawSendNodeError) = |value| match value {
        RawSendNodeError::FailStopped
        | RawSendNodeError::Other
        | RawSendNodeError::RouteNotFound => {}
    };
    const _: fn(RawSendState) = |value| match value {
        RawSendState::Failed | RawSendState::Pending | RawSendState::Succeeded => {}
    };
    const _: fn(FeeEstimate) = |value| match value {
        FeeEstimate::Checking
        | FeeEstimate::Sats(_)
        | FeeEstimate::Unavailable
        | FeeEstimate::UnderOneSat
        | FeeEstimate::Zero => {}
    };
    const _: fn(RawFeeError) = |value| match value {
        RawFeeError::AmountGiven
        | RawFeeError::AmountMissing
        | RawFeeError::AmountZero
        | RawFeeError::FailStopped
        | RawFeeError::NotRunning
        | RawFeeError::OtherNetwork
        | RawFeeError::Shutdown
        | RawFeeError::Unexpected => {}
    };
    const _: fn(RawFeeEstimate) = |value| match value {
        RawFeeEstimate::Estimated { .. }
        | RawFeeEstimate::NoSnapshot
        | RawFeeEstimate::NoUsableChannel
        | RawFeeEstimate::RouteNotFound => {}
    };
    const _: fn(SendFailReason) = |value| match value {
        SendFailReason::BlindedPathCreationFailed
        | SendFailReason::InvoiceRequestExpired
        | SendFailReason::InvoiceRequestRejected
        | SendFailReason::PaymentExpired
        | SendFailReason::RecipientRejected
        | SendFailReason::RetriesExhausted
        | SendFailReason::RouteNotFound
        | SendFailReason::UnexpectedError
        | SendFailReason::UnknownRequiredFeatures
        | SendFailReason::UserAbandoned => {}
    };
    const _: fn(UnsupportedMethod) = |value| match value {
        UnsupportedMethod::Bark
        | UnsupportedMethod::Cashu
        | UnsupportedMethod::HumanReadableName
        | UnsupportedMethod::Lnurl => {}
    };

    const ALL_STATES: [RawSendState; 3] = [
        RawSendState::Failed,
        RawSendState::Pending,
        RawSendState::Succeeded,
    ];

    const ALL_FAIL_REASONS: [SendFailReason; 10] = [
        SendFailReason::BlindedPathCreationFailed,
        SendFailReason::InvoiceRequestExpired,
        SendFailReason::InvoiceRequestRejected,
        SendFailReason::PaymentExpired,
        SendFailReason::RecipientRejected,
        SendFailReason::RetriesExhausted,
        SendFailReason::RouteNotFound,
        SendFailReason::UnexpectedError,
        SendFailReason::UnknownRequiredFeatures,
        SendFailReason::UserAbandoned,
    ];

    fn expired_scan_error() -> ScanError {
        let secp = Secp256k1::new();
        let key = SecretKey::from_slice(&[0x42; 32]).expect("test key");
        let invoice = InvoiceBuilder::new(Currency::Regtest)
            .description(String::new())
            .payment_hash(LdkPaymentHash([1; 32]))
            .payment_secret(PaymentSecret([2; 32]))
            .duration_since_epoch(Duration::from_secs(1_000))
            .expiry_time(Duration::from_secs(60))
            .min_final_cltv_expiry_delta(144)
            .build_signed(|hash| secp.sign_ecdsa_recoverable(hash, &key))
            .expect("signed invoice");
        scan(
            &invoice.to_string(),
            Network::Regtest,
            Duration::from_secs(2_000),
        )
        .expect_err("expired invoice")
    }

    fn all_scan_errors() -> Vec<(ScanError, NoParse)> {
        let input = || "x".to_owned();
        let mut cases = vec![
            (
                ScanError::Bolt12 { input: input() },
                NoParse::UnsupportedBolt12,
            ),
            (expired_scan_error(), NoParse::Expired),
            (
                ScanError::ExpiredByParser { input: input() },
                NoParse::Expired,
            ),
            (
                ScanError::Inconsistent {
                    input: input(),
                    why: "mismatch",
                },
                NoParse::Inconsistent,
            ),
            (
                ScanError::Malformed {
                    input: input(),
                    cause: Malformed::Unrecognized,
                },
                NoParse::Malformed,
            ),
            (
                ScanError::OnChainOnly { input: input() },
                NoParse::UnsupportedOnChain,
            ),
            (
                ScanError::Parser {
                    input: input(),
                    broke: ParserContract::NoMethod,
                },
                NoParse::Parser,
            ),
            (
                ScanError::RequiredParameter { input: input() },
                NoParse::RequiredParameter,
            ),
            (
                ScanError::WrongNetwork {
                    input: input(),
                    network: Network::Regtest,
                    found: Found::Bolt11(InvoiceCurrency::Bitcoin),
                },
                NoParse::WrongNetwork,
            ),
        ];
        for (method, expected) in [
            (Method::Bark, UnsupportedMethod::Bark),
            (Method::Bip353, UnsupportedMethod::HumanReadableName),
            (Method::Cashu, UnsupportedMethod::Cashu),
            (
                Method::HumanReadableName,
                UnsupportedMethod::HumanReadableName,
            ),
            (Method::Lnurl, UnsupportedMethod::Lnurl),
        ] {
            cases.push((
                ScanError::UnsupportedMethod {
                    input: input(),
                    method,
                },
                NoParse::UnsupportedMethod(expected),
            ));
        }
        cases
    }

    fn pay_state_cases() -> Vec<(RawPayError, PayOutcome, Option<bool>)> {
        vec![
            (
                RawPayError::Duplicate {
                    state: RawSendState::Failed,
                },
                PayOutcome::Refused(NoSend::AlreadyRecorded),
                Some(false),
            ),
            (
                RawPayError::Duplicate {
                    state: RawSendState::Pending,
                },
                PayOutcome::Refused(NoSend::AlreadyPending),
                Some(false),
            ),
            (
                RawPayError::Duplicate {
                    state: RawSendState::Succeeded,
                },
                PayOutcome::Refused(NoSend::AlreadyPaid),
                Some(false),
            ),
            (
                RawPayError::Send {
                    source: RawSendNodeError::FailStopped,
                },
                PayOutcome::Halt,
                None,
            ),
            (
                RawPayError::Send {
                    source: RawSendNodeError::Other,
                },
                PayOutcome::Refused(NoSend::SendFailed),
                Some(true),
            ),
            (
                RawPayError::Send {
                    source: RawSendNodeError::RouteNotFound,
                },
                PayOutcome::Refused(NoSend::NoRoute),
                Some(true),
            ),
            (
                RawPayError::SentToAnother {
                    state: RawSendState::Failed,
                },
                PayOutcome::Refused(NoSend::AlreadyRecorded),
                Some(false),
            ),
            (
                RawPayError::SentToAnother {
                    state: RawSendState::Pending,
                },
                PayOutcome::Refused(NoSend::OtherAlreadyPending),
                Some(false),
            ),
            (
                RawPayError::SentToAnother {
                    state: RawSendState::Succeeded,
                },
                PayOutcome::Refused(NoSend::OtherAlreadyPaid),
                Some(false),
            ),
        ]
    }

    fn all_pay_cases() -> Vec<(RawPayError, PayOutcome, Option<bool>)> {
        let limit = Msat(12_999);
        let mut cases = vec![
            (
                RawPayError::AmountGiven,
                PayOutcome::Refused(NoSend::AmountGiven),
                Some(false),
            ),
            (
                RawPayError::AmountMissing,
                PayOutcome::Refused(NoSend::AmountMissing),
                Some(false),
            ),
            (
                RawPayError::AmountOverLimit { limit },
                PayOutcome::Refused(NoSend::AmountOverLimit { limit }),
                Some(false),
            ),
            (
                RawPayError::AmountZero,
                PayOutcome::Refused(NoSend::AmountZero),
                Some(false),
            ),
            (
                RawPayError::DuplicateRaced,
                PayOutcome::Refused(NoSend::DuplicateRaced),
                Some(false),
            ),
            (
                RawPayError::Expired,
                PayOutcome::Refused(NoSend::Expired),
                Some(false),
            ),
            (RawPayError::FailStopped, PayOutcome::Halt, None),
            (RawPayError::Kv, PayOutcome::Refused(NoSend::Kv), Some(true)),
            (
                RawPayError::NoChannel,
                PayOutcome::Refused(NoSend::NoChannel),
                Some(false),
            ),
            (
                RawPayError::NoSnapshot,
                PayOutcome::Refused(NoSend::NoSnapshot),
                Some(true),
            ),
            (
                RawPayError::NotRunning,
                PayOutcome::Refused(NoSend::NotRunning),
                Some(false),
            ),
            (
                RawPayError::OtherNetwork,
                PayOutcome::Refused(NoSend::OtherNetwork),
                Some(false),
            ),
            (
                RawPayError::OwnInvoice,
                PayOutcome::Refused(NoSend::OwnInvoice),
                Some(false),
            ),
            (
                RawPayError::Payment,
                PayOutcome::Refused(NoSend::PaymentRead),
                Some(true),
            ),
            (
                RawPayError::ReadShutdown,
                PayOutcome::Refused(NoSend::Stopping),
                Some(false),
            ),
            (
                RawPayError::RecordFailed,
                PayOutcome::Refused(NoSend::RecordFailed),
                Some(true),
            ),
            (
                RawPayError::SendOverLimit { limit },
                PayOutcome::Refused(NoSend::SendOverLimit { limit }),
                Some(true),
            ),
            (
                RawPayError::Shutdown,
                PayOutcome::Refused(NoSend::Stopping),
                Some(false),
            ),
            (
                RawPayError::Unusable,
                PayOutcome::Refused(NoSend::Unusable),
                Some(true),
            ),
        ];
        cases.extend(pay_state_cases());
        cases
    }

    #[test]
    fn every_parse_and_scan_variant_maps_exhaustively() {
        for (scan, expected) in all_scan_errors() {
            assert_eq!(
                classify_parse(RawParseError::Scan(&scan), false),
                ParseOutcome::Refused(expected)
            );
            assert_eq!(
                classify_parse(RawParseError::Scan(&scan), true),
                ParseOutcome::Halt
            );
        }
        let non_scan = [
            (RawParseError::Clock, ParseOutcome::Refused(NoParse::Clock)),
            (
                RawParseError::ZeroAmount,
                ParseOutcome::Refused(NoParse::ZeroAmount),
            ),
            (
                RawParseError::Duplicate {
                    state: RawSendState::Failed,
                },
                ParseOutcome::Refused(NoParse::Expired),
            ),
            (
                RawParseError::Duplicate {
                    state: RawSendState::Pending,
                },
                ParseOutcome::Refused(NoParse::AlreadyPending),
            ),
            (
                RawParseError::Duplicate {
                    state: RawSendState::Succeeded,
                },
                ParseOutcome::Refused(NoParse::AlreadyPaid),
            ),
            (
                RawParseError::SentToAnother {
                    state: RawSendState::Failed,
                },
                ParseOutcome::Refused(NoParse::Expired),
            ),
            (
                RawParseError::SentToAnother {
                    state: RawSendState::Pending,
                },
                ParseOutcome::Refused(NoParse::OtherAlreadyPending),
            ),
            (
                RawParseError::SentToAnother {
                    state: RawSendState::Succeeded,
                },
                ParseOutcome::Refused(NoParse::OtherAlreadyPaid),
            ),
            (
                RawParseError::Shutdown,
                ParseOutcome::Refused(NoParse::Stopping),
            ),
            (
                RawParseError::Unchecked {
                    source: RawPayError::Payment,
                },
                ParseOutcome::Refused(NoParse::Unchecked),
            ),
            (
                RawParseError::Unchecked {
                    source: RawPayError::FailStopped,
                },
                ParseOutcome::Halt,
            ),
            (
                RawParseError::Unchecked {
                    source: RawPayError::Send {
                        source: RawSendNodeError::FailStopped,
                    },
                },
                ParseOutcome::Halt,
            ),
        ];
        for (raw, expected) in non_scan {
            assert_eq!(classify_parse(raw, false), expected);
            assert_eq!(classify_parse(raw, true), ParseOutcome::Halt);
        }
    }

    #[test]
    fn only_a_fixed_zero_amount_is_refused() {
        assert!(reject_zero_amount(None).is_ok());
        assert!(matches!(
            reject_zero_amount(Some(Msat(0))),
            Err(RawParseError::ZeroAmount)
        ));
        assert!(reject_zero_amount(Some(Msat(1))).is_ok());
    }

    #[test]
    fn every_preflight_refusal_maps_to_its_parse_refusal_and_halts_only_on_fail_stop() {
        let refused = ParseOutcome::Refused;
        let cases = all_pay_cases().into_iter().map(|(source, ..)| {
            let expected = match source {
                RawPayError::AmountOverLimit { limit } => {
                    refused(NoParse::AmountOverLimit { limit })
                }
                RawPayError::AmountZero => refused(NoParse::ZeroAmount),
                RawPayError::Duplicate { state } => refused(match state {
                    RawSendState::Failed => NoParse::Expired,
                    RawSendState::Pending => NoParse::AlreadyPending,
                    RawSendState::Succeeded => NoParse::AlreadyPaid,
                }),
                RawPayError::Expired => refused(NoParse::Expired),
                RawPayError::FailStopped
                | RawPayError::Send {
                    source: RawSendNodeError::FailStopped,
                } => ParseOutcome::Halt,
                RawPayError::NoChannel => refused(NoParse::NoChannel),
                RawPayError::OtherNetwork => refused(NoParse::WrongNetwork),
                RawPayError::OwnInvoice => refused(NoParse::OwnInvoice),
                RawPayError::ReadShutdown | RawPayError::Shutdown => refused(NoParse::Stopping),
                RawPayError::SentToAnother { state } => refused(match state {
                    RawSendState::Failed => NoParse::Expired,
                    RawSendState::Pending => NoParse::OtherAlreadyPending,
                    RawSendState::Succeeded => NoParse::OtherAlreadyPaid,
                }),
                _ => refused(NoParse::Unchecked),
            };
            (source, expected)
        });
        for (source, expected) in cases {
            let error = RawParseError::Preflight { source };
            assert_eq!(classify_parse(error, false), expected, "{source:?}");
            assert_eq!(classify_parse(error, true), ParseOutcome::Halt);
        }
    }

    #[test]
    fn every_estimate_result_shows_fails_or_halts_and_fail_stop_takes_precedence() {
        let shown = EstimateOutcome::Shown;
        let mut cases = vec![
            (
                Ok(RawFeeEstimate::Estimated { fee: Msat(0) }),
                shown(FeeEstimate::Zero),
            ),
            (
                Ok(RawFeeEstimate::Estimated { fee: Msat(999) }),
                shown(FeeEstimate::UnderOneSat),
            ),
            (
                Ok(RawFeeEstimate::Estimated { fee: Msat(1_001) }),
                shown(FeeEstimate::from(Msat(2_000))),
            ),
            (
                Ok(RawFeeEstimate::NoSnapshot),
                shown(FeeEstimate::Unavailable),
            ),
            (
                Ok(RawFeeEstimate::NoUsableChannel),
                shown(FeeEstimate::Unavailable),
            ),
            (
                Ok(RawFeeEstimate::RouteNotFound),
                shown(FeeEstimate::Unavailable),
            ),
            (Err(RawFeeError::FailStopped), EstimateOutcome::Halt),
        ];
        cases.extend(
            [
                RawFeeError::AmountGiven,
                RawFeeError::AmountMissing,
                RawFeeError::AmountZero,
                RawFeeError::NotRunning,
                RawFeeError::OtherNetwork,
                RawFeeError::Shutdown,
                RawFeeError::Unexpected,
            ]
            .map(|error| (Err(error), EstimateOutcome::Failed(error))),
        );
        for (estimate, expected) in cases {
            assert_eq!(classify_estimate(estimate, false), expected, "{estimate:?}");
            assert_eq!(classify_estimate(estimate, true), EstimateOutcome::Halt);
        }
    }

    #[test]
    fn fee_error_tags_match_exact_names() {
        for (error, tag) in [
            (RawFeeError::AmountGiven, "AmountGiven"),
            (RawFeeError::AmountMissing, "AmountMissing"),
            (RawFeeError::AmountZero, "AmountZero"),
            (RawFeeError::FailStopped, "FailStopped"),
            (RawFeeError::NotRunning, "NotRunning"),
            (RawFeeError::OtherNetwork, "OtherNetwork"),
            (RawFeeError::Shutdown, "Shutdown"),
            (RawFeeError::Unexpected, "Unexpected"),
        ] {
            assert_eq!(fee_error_tag(error), tag);
        }
    }

    #[test]
    fn every_pay_variant_maps_with_exact_retryability_and_fail_stop_precedence() {
        for (raw, expected, expected_retryable) in all_pay_cases() {
            let actual = classify_pay(raw, false);
            assert_eq!(actual, expected);
            match (actual, expected_retryable) {
                (PayOutcome::Refused(error), Some(retryable)) => {
                    assert_eq!(error.retryable(), retryable, "{error:?}");
                }
                (PayOutcome::Halt, None) => {}
                (other, want) => panic!("unexpected ({other:?}, {want:?})"),
            }
            assert_eq!(classify_pay(raw, true), PayOutcome::Halt);
        }
    }

    #[test]
    fn every_follow_outcome_maps_exhaustively() {
        let amount = Msat(500_000);
        let one_sat = PositiveSats::new(Sats(1)).expect("non-zero");
        for (fee, expected_fee) in [
            (None, SendFee::Unknown),
            (Some(Msat(0)), SendFee::Zero),
            (Some(Msat(500)), SendFee::UnderOneSat),
            (Some(Msat(1_000)), SendFee::Sats(one_sat)),
        ] {
            let outcome = RawFollowOutcome::End(RawSendEnd::Succeeded { fee });
            assert_eq!(
                classify_follow(outcome, amount, false),
                FollowOutcome::Sent(SentPayment::Bolt11 {
                    amount,
                    fee: expected_fee,
                })
            );
            assert_eq!(
                classify_follow(outcome, amount, true),
                FollowOutcome::Halt(SendHalt::FailStopped)
            );
        }
        for reason in std::iter::once(None).chain(ALL_FAIL_REASONS.into_iter().map(Some)) {
            let outcome = RawFollowOutcome::End(RawSendEnd::Failed { reason });
            let mapped = classify_follow(outcome, amount, false);
            assert_eq!(mapped, FollowOutcome::Refused(NoSend::Failed { reason }));
            assert!(matches!(mapped, FollowOutcome::Refused(err) if err.retryable()));
            assert_eq!(
                classify_follow(outcome, amount, true),
                FollowOutcome::Halt(SendHalt::FailStopped)
            );
        }
        assert_eq!(
            classify_follow(
                RawFollowOutcome::Error(RawFollowError::Ended),
                amount,
                false
            ),
            FollowOutcome::Halt(SendHalt::EventsEnded)
        );
        assert_eq!(
            classify_follow(RawFollowOutcome::Error(RawFollowError::Ended), amount, true),
            FollowOutcome::Halt(SendHalt::FailStopped)
        );
        for error in [
            RawFollowError::Invoice,
            RawFollowError::NoInvoice,
            RawFollowError::NoSend,
            RawFollowError::Payment(RawPayError::Payment),
            RawFollowError::Payment(RawPayError::Kv),
        ] {
            let mapped = classify_follow(RawFollowOutcome::Error(error), amount, false);
            assert_eq!(mapped, FollowOutcome::Refused(NoSend::Unknown));
            assert!(matches!(mapped, FollowOutcome::Refused(err) if !err.retryable()));
            assert_eq!(
                classify_follow(RawFollowOutcome::Error(error), amount, true),
                FollowOutcome::Halt(SendHalt::FailStopped)
            );
        }
        for fail_stop_pay in [
            RawPayError::FailStopped,
            RawPayError::Send {
                source: RawSendNodeError::FailStopped,
            },
        ] {
            assert_eq!(
                classify_follow(
                    RawFollowOutcome::Error(RawFollowError::Payment(fail_stop_pay)),
                    amount,
                    false
                ),
                FollowOutcome::Halt(SendHalt::FailStopped)
            );
        }
        let joined = classify_follow(RawFollowOutcome::Joined, amount, false);
        assert_eq!(joined, FollowOutcome::Refused(NoSend::Unknown));
        assert!(matches!(joined, FollowOutcome::Refused(err) if !err.retryable()));
        assert_eq!(
            classify_follow(RawFollowOutcome::Joined, amount, true),
            FollowOutcome::Halt(SendHalt::FailStopped)
        );
    }

    #[test]
    fn send_failures_and_fail_reason_tags_match_all_variants() {
        let cases = [
            (
                SendFailure::BlindedPathCreationFailed,
                Some(SendFailReason::BlindedPathCreationFailed),
                "BlindedPathCreationFailed",
            ),
            (
                SendFailure::InvoiceRequestExpired,
                Some(SendFailReason::InvoiceRequestExpired),
                "InvoiceRequestExpired",
            ),
            (
                SendFailure::InvoiceRequestRejected,
                Some(SendFailReason::InvoiceRequestRejected),
                "InvoiceRequestRejected",
            ),
            (
                SendFailure::PaymentExpired,
                Some(SendFailReason::PaymentExpired),
                "PaymentExpired",
            ),
            (
                SendFailure::RecipientRejected,
                Some(SendFailReason::RecipientRejected),
                "RecipientRejected",
            ),
            (
                SendFailure::RetriesExhausted,
                Some(SendFailReason::RetriesExhausted),
                "RetriesExhausted",
            ),
            (
                SendFailure::RouteNotFound,
                Some(SendFailReason::RouteNotFound),
                "RouteNotFound",
            ),
            (
                SendFailure::UnexpectedError,
                Some(SendFailReason::UnexpectedError),
                "UnexpectedError",
            ),
            (SendFailure::Unknown, None, "none"),
            (
                SendFailure::UnknownRequiredFeatures,
                Some(SendFailReason::UnknownRequiredFeatures),
                "UnknownRequiredFeatures",
            ),
            (
                SendFailure::UserAbandoned,
                Some(SendFailReason::UserAbandoned),
                "UserAbandoned",
            ),
        ];
        for (failure, expected, tag) in cases {
            assert_eq!(send_fail_reason(failure), expected);
            assert_eq!(fail_reason_tag(expected), tag);
        }
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one entry per refusal")]
    fn parse_and_send_refusal_tags_match_exact_names() {
        let parse_tags = [
            (NoParse::AlreadyPaid, "AlreadyPaid"),
            (NoParse::AlreadyPending, "AlreadyPending"),
            (
                NoParse::AmountOverLimit {
                    limit: Msat(12_999),
                },
                "AmountOverLimit",
            ),
            (NoParse::Busy, "Busy"),
            (NoParse::Clock, "Clock"),
            (NoParse::Expired, "Expired"),
            (NoParse::Inconsistent, "Inconsistent"),
            (NoParse::Locked, "Locked"),
            (NoParse::PinDamaged, "PinDamaged"),
            (NoParse::Malformed, "Malformed"),
            (NoParse::NoChannel, "NoChannel"),
            (NoParse::NotServing, "NotServing"),
            (NoParse::OtherAlreadyPaid, "OtherAlreadyPaid"),
            (NoParse::OtherAlreadyPending, "OtherAlreadyPending"),
            (NoParse::OwnInvoice, "OwnInvoice"),
            (NoParse::Parser, "Parser"),
            (NoParse::RequiredParameter, "RequiredParameter"),
            (NoParse::Stopping, "Stopping"),
            (NoParse::Unchecked, "Unchecked"),
            (NoParse::Unsent(Unsent::Closed), "Unsent"),
            (NoParse::Unsent(Unsent::Full), "Unsent"),
            (NoParse::UnsupportedBolt12, "UnsupportedBolt12"),
            (
                NoParse::UnsupportedMethod(UnsupportedMethod::Bark),
                "UnsupportedBark",
            ),
            (
                NoParse::UnsupportedMethod(UnsupportedMethod::Cashu),
                "UnsupportedCashu",
            ),
            (
                NoParse::UnsupportedMethod(UnsupportedMethod::HumanReadableName),
                "UnsupportedHumanReadableName",
            ),
            (
                NoParse::UnsupportedMethod(UnsupportedMethod::Lnurl),
                "UnsupportedLnurl",
            ),
            (NoParse::UnsupportedOnChain, "UnsupportedOnChain"),
            (NoParse::WrongNetwork, "WrongNetwork"),
            (NoParse::ZeroAmount, "ZeroAmount"),
        ];
        for (error, tag) in parse_tags {
            assert_eq!(parse_refusal_tag(error), tag);
        }
        let limit = Msat(12_999);
        let send_tags = [
            (NoSend::AlreadyPaid, "AlreadyPaid"),
            (NoSend::AlreadyPending, "AlreadyPending"),
            (NoSend::AlreadyRecorded, "AlreadyRecorded"),
            (NoSend::AmountGiven, "AmountGiven"),
            (NoSend::AmountMissing, "AmountMissing"),
            (NoSend::AmountOverLimit { limit }, "AmountOverLimit"),
            (NoSend::AmountZero, "AmountZero"),
            (NoSend::Busy, "Busy"),
            (NoSend::DuplicateRaced, "DuplicateRaced"),
            (NoSend::Expired, "Expired"),
            (NoSend::Failed { reason: None }, "Failed"),
            (
                NoSend::Failed {
                    reason: Some(SendFailReason::RouteNotFound),
                },
                "Failed",
            ),
            (NoSend::Locked, "Locked"),
            (NoSend::PinDamaged, "PinDamaged"),
            (NoSend::Kv, "Kv"),
            (NoSend::NoChannel, "NoChannel"),
            (NoSend::NoRoute, "NoRoute"),
            (NoSend::NoSnapshot, "NoSnapshot"),
            (NoSend::NotRunning, "NotRunning"),
            (NoSend::NotServing, "NotServing"),
            (NoSend::OtherAlreadyPaid, "OtherAlreadyPaid"),
            (NoSend::OtherAlreadyPending, "OtherAlreadyPending"),
            (NoSend::OtherNetwork, "OtherNetwork"),
            (NoSend::OwnInvoice, "OwnInvoice"),
            (NoSend::PaymentRead, "PaymentRead"),
            (NoSend::RecordFailed, "RecordFailed"),
            (NoSend::SendFailed, "SendFailed"),
            (NoSend::SendOverLimit { limit }, "SendOverLimit"),
            (NoSend::Stale, "Stale"),
            (NoSend::Stopping, "Stopping"),
            (NoSend::Unknown, "Unknown"),
            (NoSend::Unsent(Unsent::Closed), "Unsent"),
            (NoSend::Unsent(Unsent::Full), "Unsent"),
            (NoSend::Unusable, "Unusable"),
            (NoSend::BelowDust { limit: Sats(1) }, "BelowDust"),
            (NoSend::CloseUnresolved, "CloseUnresolved"),
            (NoSend::DirectVersionExhausted, "DirectVersionExhausted"),
            (NoSend::DuplicateInFlight, "DuplicateInFlight"),
            (NoSend::LspOffline, "LspOffline"),
            (NoSend::NoSpendableCoin, "NoSpendableCoin"),
            (NoSend::NothingToSend, "NothingToSend"),
            (NoSend::OnchainConflicted, "OnchainConflicted"),
            (
                NoSend::OnchainFailed {
                    reason: OnchainFailReason::Unknown,
                },
                "OnchainFailed",
            ),
            (NoSend::OverMaximum { max: Sats(1) }, "OverMaximum"),
            (
                NoSend::RateBelowEstimate {
                    estimate: SatPerKvb::MIN,
                },
                "RateBelowEstimate",
            ),
            (NoSend::SpliceUnlocked, "SpliceUnlocked"),
        ];
        for (error, tag) in send_tags {
            assert_eq!(send_refusal_tag(error), tag);
        }
    }

    const _: fn(RawOnchainSendReason) = |value| match value {
        RawOnchainSendReason::BuiltUnrecorded
        | RawOnchainSendReason::CannotSendDirect { .. }
        | RawOnchainSendReason::CannotSplice { .. }
        | RawOnchainSendReason::Decide
        | RawOnchainSendReason::DirectRefused { .. }
        | RawOnchainSendReason::DirectVersionExhausted
        | RawOnchainSendReason::DuplicateInFlight
        | RawOnchainSendReason::Entropy
        | RawOnchainSendReason::FailStopped
        | RawOnchainSendReason::Lost
        | RawOnchainSendReason::Offline
        | RawOnchainSendReason::OtherNetwork
        | RawOnchainSendReason::OtherRequest
        | RawOnchainSendReason::Rate(
            RateRefused::BelowEstimate { .. } | RateRefused::OverLimit { .. },
        )
        | RawOnchainSendReason::Refused(
            OnchainRefused::BelowDust { .. }
            | OnchainRefused::ChannelUnusable
            | OnchainRefused::CloseUnresolved
            | OnchainRefused::NoSpendableCoin { .. }
            | OnchainRefused::NothingToSend { .. }
            | OnchainRefused::OverMaximum { .. }
            | OnchainRefused::SpliceUnlocked(_),
        )
        | RawOnchainSendReason::SignedUnrecorded
        | RawOnchainSendReason::SlotTaken
        | RawOnchainSendReason::SpliceRefused { .. }
        | RawOnchainSendReason::StateUnknown
        | RawOnchainSendReason::Underway
        | RawOnchainSendReason::Unfinished
        | RawOnchainSendReason::Unread { .. }
        | RawOnchainSendReason::Unrecorded
        | RawOnchainSendReason::Unsettled { .. } => {}
    };

    const NO_LEFT_OUT: LeftOut = LeftOut {
        locked: Sat(0),
        unconfirmed: Sat(0),
    };
    const ONE_CONF: NonZeroU32 = NonZeroU32::MIN;
    const DUST_REFUSED: OnchainRefused<()> = OnchainRefused::BelowDust {
        amount: Sat(100),
        limit: Sat(330),
    };
    const CHANNEL_UNUSABLE: OnchainRefused<()> = OnchainRefused::ChannelUnusable;
    const CLOSE_UNRESOLVED: OnchainRefused<()> = OnchainRefused::CloseUnresolved;
    const NO_SPENDABLE: OnchainRefused<()> = OnchainRefused::NoSpendableCoin {
        left_out: NO_LEFT_OUT,
    };
    const NOTHING_TO_SEND: OnchainRefused<()> = OnchainRefused::NothingToSend {
        left_out: NO_LEFT_OUT,
        rate: ResolvedRate::Named(CoreSatPerKvb::MIN),
    };
    const OVER_MAX: OnchainRefused<()> = OnchainRefused::OverMaximum {
        amount: Sat(10),
        left_out: NO_LEFT_OUT,
        max: Sat(7),
        rate: ResolvedRate::Named(CoreSatPerKvb::MIN),
    };
    const SPLICE_UNLOCKED: OnchainRefused<()> =
        OnchainRefused::SpliceUnlocked(UnlockedSplice::Negotiating);

    fn all_onchain_send_cases() -> Vec<(RawOnchainSendReason<'static>, PayOutcome)> {
        use RawOnchainSendReason as Reason;
        let refused = PayOutcome::Refused;
        let other = RawOnchainNodeError::Other;
        let rate = |kvb| SatPerKvb::new(kvb).expect("valid sat/kvB");
        let core_rate = |kvb| CoreSatPerKvb::new(kvb).expect("valid core sat/kvB");
        let refusal =
            |raw: &'static OnchainRefused<()>, expected| (Reason::Refused(raw), refused(expected));
        vec![
            (Reason::BuiltUnrecorded, refused(NoSend::Unknown)),
            (
                Reason::CannotSendDirect { source: other },
                refused(NoSend::SendFailed),
            ),
            (
                Reason::CannotSplice { source: other },
                refused(NoSend::SendFailed),
            ),
            (Reason::Decide, refused(NoSend::SendFailed)),
            (
                Reason::DirectRefused { source: other },
                refused(NoSend::SendFailed),
            ),
            (
                Reason::DirectVersionExhausted,
                refused(NoSend::DirectVersionExhausted),
            ),
            (
                Reason::DuplicateInFlight,
                refused(NoSend::DuplicateInFlight),
            ),
            (Reason::Entropy, refused(NoSend::SendFailed)),
            (Reason::FailStopped, PayOutcome::Halt),
            (Reason::Lost, refused(NoSend::SendFailed)),
            (Reason::Offline, refused(NoSend::LspOffline)),
            (Reason::OtherNetwork, refused(NoSend::OtherNetwork)),
            (Reason::OtherRequest, refused(NoSend::Stale)),
            (
                Reason::Rate(RateRefused::BelowEstimate {
                    named: core_rate(1_000),
                    estimate: FeeRate::from(core_rate(30_000)),
                }),
                refused(NoSend::RateBelowEstimate {
                    estimate: rate(30_000),
                }),
            ),
            (
                Reason::Rate(RateRefused::OverLimit {
                    estimate: FeeRate::from(core_rate(50_000)),
                    limit: MaxOnchainSendFeeRate::DEFAULT,
                }),
                refused(NoSend::SendFailed),
            ),
            refusal(&DUST_REFUSED, NoSend::BelowDust { limit: Sats(330) }),
            refusal(&CHANNEL_UNUSABLE, NoSend::Unusable),
            refusal(&CLOSE_UNRESOLVED, NoSend::CloseUnresolved),
            refusal(&NO_SPENDABLE, NoSend::NoSpendableCoin),
            refusal(&NOTHING_TO_SEND, NoSend::NothingToSend),
            refusal(&OVER_MAX, NoSend::OverMaximum { max: Sats(7) }),
            refusal(&SPLICE_UNLOCKED, NoSend::SpliceUnlocked),
            (Reason::SignedUnrecorded, refused(NoSend::Unknown)),
            (Reason::SlotTaken, refused(NoSend::Busy)),
            (
                Reason::SpliceRefused { source: other },
                refused(NoSend::SendFailed),
            ),
            (Reason::StateUnknown, refused(NoSend::Unknown)),
            (Reason::Underway, refused(NoSend::AlreadyPending)),
            (Reason::Unfinished, refused(NoSend::Unknown)),
            (Reason::Unread { source: other }, refused(NoSend::Unknown)),
            (Reason::Unrecorded, refused(NoSend::RecordFailed)),
            (
                Reason::Unsettled {
                    why: Box::new(Reason::Offline),
                    source: other,
                },
                refused(NoSend::Unknown),
            ),
        ]
    }

    #[test]
    fn every_onchain_send_error_maps_and_a_fail_stop_takes_precedence() {
        for (reason, expected) in all_onchain_send_cases() {
            assert_eq!(
                classify_onchain_send(&reason, false),
                expected,
                "{reason:?}"
            );
            assert_eq!(classify_onchain_send(&reason, true), PayOutcome::Halt);
        }
    }

    #[test]
    fn a_fail_stop_inside_an_onchain_error_halts_however_deep() {
        use RawOnchainSendReason as Reason;
        let source = RawOnchainNodeError::FailStopped;
        let unsettled = |why: Reason<'static>, source| Reason::Unsettled {
            why: Box::new(why),
            source,
        };
        let halting = [
            Reason::CannotSendDirect { source },
            Reason::CannotSplice { source },
            Reason::DirectRefused { source },
            Reason::SpliceRefused { source },
            Reason::Unread { source },
            unsettled(Reason::Offline, source),
            unsettled(Reason::FailStopped, RawOnchainNodeError::Other),
            unsettled(
                unsettled(Reason::DirectRefused { source }, RawOnchainNodeError::Other),
                RawOnchainNodeError::Other,
            ),
        ];
        for reason in halting {
            assert_eq!(
                classify_onchain_send(&reason, false),
                PayOutcome::Halt,
                "{reason:?}"
            );
        }
    }

    #[test]
    fn bump_read_classifier_maps_live_state_and_enforces_fail_stop() {
        let baseline = Txid([0xBB; 32]);
        let original = Txid([0xAA; 32]);
        let id = OnchainSendId([0x11; 32]);
        let rate_v1 = SatPerKvb::new(1_500);
        let unchanged = RawOnchainPayment::Signed {
            state: SignedState::Confirming,
            amount: Some(Sats(50_000)),
            fee: Some(Sats(200)),
            rate: rate_v1,
            txid: baseline,
        };
        let t0_confirmed = RawOnchainPayment::Signed {
            state: SignedState::Confirmed {
                confirmations: ONE_CONF,
            },
            amount: Some(Sats(50_000)),
            fee: Some(Sats(141)),
            rate: SatPerKvb::new(1_000),
            txid: original,
        };

        assert_eq!(
            classify_bump_read(id, Ok(Some(unchanged)), false),
            BumpReadOutcome::Answer(BumpReadAnswer::Ready(BumpInfo {
                amount: Some(Sats(50_000)),
                current_fee: Some(Sats(200)),
                current_rate: rate_v1,
                id,
                txid: baseline,
            }))
        );
        assert_eq!(
            classify_bump_read(id, Ok(Some(t0_confirmed)), false),
            BumpReadOutcome::Answer(BumpReadAnswer::Confirmed(BumpedPayment {
                amount: Some(Sats(50_000)),
                fee: Some(Sats(141)),
                txid: original,
            }))
        );
        assert_eq!(
            classify_bump_read(id, Ok(None), false),
            BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::NotConfirming))
        );
        assert_eq!(
            classify_bump_read(id, Ok(Some(RawOnchainPayment::Failed)), false),
            BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::NotConfirming))
        );
        assert_eq!(
            classify_bump_read(id, Ok(Some(RawOnchainPayment::Negotiating)), false),
            BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::NotConfirming))
        );
        assert_eq!(
            classify_bump_read(id, Err(RawOnchainReadError::Other), false),
            BumpReadOutcome::Answer(BumpReadAnswer::Refused(NoBump::ReadFailed))
        );
        assert_eq!(
            classify_bump_read(id, Err(RawOnchainReadError::FailStopped), false),
            BumpReadOutcome::Halt(SendHalt::FailStopped)
        );
        assert_eq!(
            classify_bump_read(id, Ok(Some(unchanged)), true),
            BumpReadOutcome::Halt(SendHalt::FailStopped)
        );
    }

    #[test]
    fn the_slot_outlives_every_refusal_that_offers_another_send() {
        let rate = SatPerKvb::MIN;
        let outcomes = [
            (NoSend::DuplicateInFlight, true),
            (NoSend::RateBelowEstimate { estimate: rate }, true),
            (NoSend::LspOffline, true),
            (NoSend::OnchainConflicted, false),
            (NoSend::NothingToSend, false),
        ];
        for (failure, kept) in outcomes {
            let mut slot = SendSlot::default();
            assert_eq!(slot.store(Ticket(3), Some(Msat(500_000)), ()), Ok(()));
            slot.finish(Ticket(3), &Err(failure));
            assert_eq!(slot.payable(Ticket(3)).is_some(), kept, "{failure:?}");
        }
    }

    #[test]
    fn an_onchain_id_is_reused_until_an_attempt_changes_amount_or_rate() {
        let quoted = |kvb, below_estimate| QuotedRate {
            below_estimate,
            rate: SatPerKvb::new(kvb).unwrap(),
        };
        let exact = |s| OnchainAmount::Exact(tender_fw_ui::PositiveSats::new(Sats(s)).unwrap());
        let mut intent = IntentId::new(1);
        let attempts = [
            (OnchainAmount::All, quoted(2_000, false), 2, 1),
            (OnchainAmount::All, quoted(2_000, false), 3, 1),
            (OnchainAmount::All, quoted(2_000, true), 4, 4),
            (OnchainAmount::All, quoted(2_000, true), 5, 4),
            (OnchainAmount::All, quoted(5_000, false), 6, 6),
            (exact(50_000), quoted(5_000, false), 7, 7),
        ];
        for (amount, fee_rate, fresh, id) in attempts {
            assert_eq!(
                intent.attempt(amount, fee_rate, || fresh),
                id,
                "{amount:?} {fee_rate:?}"
            );
        }
    }

    #[test]
    fn classify_onchain_preflight_gives_fail_stop_precedence_and_maps_refusals() {
        type Reason<'a> = RawOnchainSendReason<'a, ()>;
        let stopped = RawOnchainNodeError::FailStopped;
        let other = RawOnchainNodeError::Other;
        assert_eq!(
            classify_onchain_preflight(&Reason::Offline, true),
            PreflightOutcome::Halt
        );
        assert_eq!(
            classify_onchain_preflight(&Reason::FailStopped, false),
            PreflightOutcome::Halt
        );
        assert_eq!(
            classify_onchain_preflight(&Reason::Unread { source: stopped }, false),
            PreflightOutcome::Halt
        );
        assert_eq!(
            classify_onchain_preflight(
                &Reason::Unsettled {
                    why: Box::new(Reason::FailStopped),
                    source: other,
                },
                false,
            ),
            PreflightOutcome::Halt
        );
        assert_eq!(
            classify_onchain_preflight(&Reason::Unread { source: other }, false),
            PreflightOutcome::Refused(NoPreflight::Unavailable)
        );
        assert_eq!(
            classify_onchain_preflight(&Reason::DuplicateInFlight, false),
            PreflightOutcome::Refused(NoPreflight::DuplicateInFlight)
        );
        let over_max_preflight = OnchainRefused::<()>::OverMaximum {
            amount: Sat(15_000),
            left_out: NO_LEFT_OUT,
            max: Sat(10_000),
            rate: ResolvedRate::Named(CoreSatPerKvb::MIN),
        };
        assert_eq!(
            classify_onchain_preflight(&Reason::Refused(&over_max_preflight), false),
            PreflightOutcome::Refused(NoPreflight::OverMaximum { max: Sats(10_000) })
        );
    }

    #[test]
    fn a_held_intent_is_amended_only_under_its_ticket_with_no_send_under_way() {
        let mut slot = SendSlot::default();
        assert_eq!(slot.held_mut(false, Ticket(1)), Err(NoSend::Stale));
        slot.store(Ticket(1), None, 7_u8).unwrap();
        assert_eq!(slot.held_mut(true, Ticket(1)), Err(NoSend::Busy));
        assert_eq!(slot.held_mut(false, Ticket(2)), Err(NoSend::Stale));
        assert_eq!(slot.held_mut(false, Ticket(1)), Ok(&mut 7));
    }

    #[test]
    fn slot_debug_redacts_payable_payload() {
        let secret = "lnbc1secretpayload";
        let pending = PendingPayable {
            kind: PendingKind::Bolt11 {
                invoice_amount: Some(Msat(500_000)),
            },
            parse_ticket: Ticket(3),
            payable: secret,
        };
        let prepared = PreparedSend {
            amount: Msat(500_000),
            max_fee: default_routing_fee(Msat(500_000)),
            override_amount: None,
            payable: secret,
        };
        let mut slot = SendSlot::default();
        assert_eq!(slot.store(Ticket(3), Some(Msat(500_000)), secret), Ok(()));
        for rendered in [
            format!("{pending:?}"),
            format!("{prepared:?}"),
            format!("{slot:?}"),
        ] {
            assert!(!rendered.contains(secret));
            assert!(rendered.contains("<redacted>"));
        }
    }

    #[test]
    fn limit_copy_floors_msat_and_never_overstates_capacity() {
        for (msat, expected) in [
            (0, Sats(0)),
            (1, Sats(0)),
            (999, Sats(0)),
            (1_000, Sats(1)),
            (1_001, Sats(1)),
            (1_999, Sats(1)),
            (12_999, Sats(12)),
            (u64::MAX, Sats(u64::MAX / 1_000)),
        ] {
            let limit = Msat(msat);
            assert_eq!(limit.floored(), expected);
            assert_eq!(
                NoSend::AmountOverLimit { limit }.to_string(),
                format!("Over the {expected} this wallet can send now, fees included")
            );
            assert_eq!(
                NoSend::SendOverLimit { limit }.to_string(),
                format!("No route found; at most {expected} can be sent now, fees included")
            );
        }
    }

    #[test]
    fn send_slot_guards_zero_msat_ticket_amount_fee_and_busy() {
        let mut slot = SendSlot::default();
        let t1 = Ticket(1);
        let t2 = Ticket(2);
        let fixed = Msat(500_000);
        let fixed_fee = default_routing_fee(fixed);

        assert_eq!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, fixed_fee),
            Err(NoSend::Stale)
        );
        assert_eq!(
            slot.store(t1, Some(Msat(0)), "zero"),
            Err(NoParse::ZeroAmount)
        );
        assert_eq!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, fixed_fee),
            Err(NoSend::Stale)
        );

        assert_eq!(slot.store(t1, Some(fixed), "fixed"), Ok(()));
        assert_eq!(
            slot.store(t2, Some(Msat(0)), "zero"),
            Err(NoParse::ZeroAmount)
        );
        assert_eq!(
            slot.prepare(true, t2, SendConsent::FixedBolt11, Msat(1)),
            Err(NoSend::Busy)
        );
        assert_eq!(
            slot.prepare(false, t2, SendConsent::FixedBolt11, fixed_fee),
            Err(NoSend::Stale)
        );
        assert_eq!(
            slot.prepare(
                false,
                t1,
                SendConsent::AmountlessBolt11(Msat(500_000)),
                fixed_fee
            ),
            Err(NoSend::Stale)
        );
        assert_eq!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, Msat(fixed_fee.0 + 1)),
            Err(NoSend::Stale)
        );
        assert_eq!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, fixed_fee),
            Ok(PreparedSend {
                amount: fixed,
                max_fee: fixed_fee,
                override_amount: None,
                payable: &"fixed",
            })
        );

        slot.finish(t1, &Err(NoSend::NoRoute));
        assert!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, fixed_fee)
                .is_ok()
        );
        slot.finish(t2, &Err(NoSend::Unknown));
        assert!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, fixed_fee)
                .is_ok()
        );

        slot.finish(t1, &Err(NoSend::AlreadyPaid));
        assert_eq!(
            slot.prepare(false, t1, SendConsent::FixedBolt11, fixed_fee),
            Err(NoSend::Stale)
        );
    }

    #[test]
    fn send_slot_guards_amountless_consent_and_clears_on_sent() {
        let mut slot = SendSlot::default();
        let t2 = Ticket(2);
        let msat_amt = Msat(300_000);
        let amountless_fee = default_routing_fee(msat_amt);
        assert_eq!(slot.store(t2, None, "open"), Ok(()));
        assert_eq!(
            slot.prepare(false, t2, SendConsent::FixedBolt11, amountless_fee),
            Err(NoSend::Stale)
        );
        assert_eq!(
            slot.prepare(
                false,
                t2,
                SendConsent::AmountlessBolt11(msat_amt),
                Msat(amountless_fee.0 - 1)
            ),
            Err(NoSend::Stale)
        );
        assert_eq!(
            slot.prepare(
                false,
                t2,
                SendConsent::AmountlessBolt11(msat_amt),
                amountless_fee
            ),
            Ok(PreparedSend {
                amount: msat_amt,
                max_fee: amountless_fee,
                override_amount: Some(msat_amt),
                payable: &"open",
            })
        );
        slot.finish(
            t2,
            &Ok(SentPayment::Bolt11 {
                amount: msat_amt,
                fee: SendFee::Zero,
            }),
        );
        assert_eq!(
            slot.prepare(
                false,
                t2,
                SendConsent::AmountlessBolt11(msat_amt),
                amountless_fee
            ),
            Err(NoSend::Stale)
        );
    }

    fn arb_state() -> impl Strategy<Value = RawSendState> {
        prop_oneof![
            Just(ALL_STATES[0]),
            Just(ALL_STATES[1]),
            Just(ALL_STATES[2]),
        ]
    }

    fn arb_send_node_error() -> impl Strategy<Value = RawSendNodeError> {
        prop_oneof![
            Just(RawSendNodeError::FailStopped),
            Just(RawSendNodeError::Other),
            Just(RawSendNodeError::RouteNotFound),
        ]
    }

    fn arb_pay_error() -> impl Strategy<Value = RawPayError> {
        prop_oneof![
            Just(RawPayError::AmountGiven),
            Just(RawPayError::AmountMissing),
            any::<u64>().prop_map(|v| RawPayError::AmountOverLimit { limit: Msat(v) }),
            Just(RawPayError::AmountZero),
            arb_state().prop_map(|state| RawPayError::Duplicate { state }),
            Just(RawPayError::DuplicateRaced),
            Just(RawPayError::Expired),
            Just(RawPayError::FailStopped),
            Just(RawPayError::Kv),
            Just(RawPayError::NoChannel),
            Just(RawPayError::NoSnapshot),
            Just(RawPayError::NotRunning),
            Just(RawPayError::OtherNetwork),
            Just(RawPayError::OwnInvoice),
            Just(RawPayError::Payment),
            Just(RawPayError::ReadShutdown),
            Just(RawPayError::RecordFailed),
            arb_send_node_error().prop_map(|source| RawPayError::Send { source }),
            any::<u64>().prop_map(|v| RawPayError::SendOverLimit { limit: Msat(v) }),
            arb_state().prop_map(|state| RawPayError::SentToAnother { state }),
            Just(RawPayError::Shutdown),
            Just(RawPayError::Unusable),
        ]
    }

    #[derive(Clone, Debug)]
    enum OwnedParseError {
        Clock,
        Duplicate { state: RawSendState },
        Preflight { source: RawPayError },
        Scan(usize),
        SentToAnother { state: RawSendState },
        Shutdown,
        Unchecked { source: RawPayError },
        ZeroAmount,
    }

    fn arb_parse_error() -> impl Strategy<Value = OwnedParseError> {
        let scan_count = all_scan_errors().len();
        prop_oneof![
            Just(OwnedParseError::Clock),
            arb_state().prop_map(|state| OwnedParseError::Duplicate { state }),
            arb_pay_error().prop_map(|source| OwnedParseError::Preflight { source }),
            (0..scan_count).prop_map(OwnedParseError::Scan),
            arb_state().prop_map(|state| OwnedParseError::SentToAnother { state }),
            Just(OwnedParseError::Shutdown),
            arb_pay_error().prop_map(|source| OwnedParseError::Unchecked { source }),
            Just(OwnedParseError::ZeroAmount),
        ]
    }

    fn arb_fail_reason() -> impl Strategy<Value = Option<SendFailReason>> {
        prop_oneof![
            Just(None),
            Just(Some(ALL_FAIL_REASONS[0])),
            Just(Some(ALL_FAIL_REASONS[1])),
            Just(Some(ALL_FAIL_REASONS[2])),
            Just(Some(ALL_FAIL_REASONS[3])),
            Just(Some(ALL_FAIL_REASONS[4])),
            Just(Some(ALL_FAIL_REASONS[5])),
            Just(Some(ALL_FAIL_REASONS[6])),
            Just(Some(ALL_FAIL_REASONS[7])),
            Just(Some(ALL_FAIL_REASONS[8])),
            Just(Some(ALL_FAIL_REASONS[9])),
        ]
    }

    fn arb_follow_outcome() -> impl Strategy<Value = RawFollowOutcome> {
        prop_oneof![
            arb_fail_reason()
                .prop_map(|reason| RawFollowOutcome::End(RawSendEnd::Failed { reason })),
            any::<Option<u64>>().prop_map(|fee| RawFollowOutcome::End(RawSendEnd::Succeeded {
                fee: fee.map(Msat),
            })),
            Just(RawFollowOutcome::Error(RawFollowError::Ended)),
            Just(RawFollowOutcome::Error(RawFollowError::Invoice)),
            Just(RawFollowOutcome::Error(RawFollowError::NoInvoice)),
            Just(RawFollowOutcome::Error(RawFollowError::NoSend)),
            arb_pay_error().prop_map(|pay| RawFollowOutcome::Error(RawFollowError::Payment(pay))),
            Just(RawFollowOutcome::Joined),
        ]
    }

    proptest! {
        #[test]
        fn fail_stopped_always_halts_parse(error in arb_parse_error()) {
            let scans = all_scan_errors();
            let raw = match error {
                OwnedParseError::Clock => RawParseError::Clock,
                OwnedParseError::Duplicate { state } => RawParseError::Duplicate { state },
                OwnedParseError::Preflight { source } => RawParseError::Preflight { source },
                OwnedParseError::Scan(idx) => RawParseError::Scan(&scans[idx].0),
                OwnedParseError::SentToAnother { state } => RawParseError::SentToAnother { state },
                OwnedParseError::Shutdown => RawParseError::Shutdown,
                OwnedParseError::Unchecked { source } => RawParseError::Unchecked { source },
                OwnedParseError::ZeroAmount => RawParseError::ZeroAmount,
            };
            prop_assert_eq!(classify_parse(raw, true), ParseOutcome::Halt);
        }

        #[test]
        fn fail_stopped_always_halts_pay(error in arb_pay_error(), flag: bool) {
            prop_assert_eq!(classify_pay(error, true), PayOutcome::Halt);
            if is_pay_fail_stop(error) {
                prop_assert_eq!(classify_pay(error, flag), PayOutcome::Halt);
            }
        }

        #[test]
        fn fail_stopped_halts_follow_and_non_halt_errors_are_terminal_unknown(
            outcome in arb_follow_outcome(),
            amount: u64,
        ) {
            let amount = Msat(amount);
            prop_assert_eq!(
                classify_follow(outcome, amount, true),
                FollowOutcome::Halt(SendHalt::FailStopped)
            );
            match (outcome, classify_follow(outcome, amount, false)) {
                (RawFollowOutcome::Error(RawFollowError::Ended), actual) => {
                    prop_assert_eq!(actual, FollowOutcome::Halt(SendHalt::EventsEnded));
                }
                (RawFollowOutcome::Error(RawFollowError::Payment(pay)), actual)
                    if is_pay_fail_stop(pay) =>
                {
                    prop_assert_eq!(actual, FollowOutcome::Halt(SendHalt::FailStopped));
                }
                (RawFollowOutcome::Error(_) | RawFollowOutcome::Joined, actual) => {
                    prop_assert_eq!(actual, FollowOutcome::Refused(NoSend::Unknown));
                    prop_assert!(!NoSend::Unknown.retryable());
                }
                (RawFollowOutcome::End(_), _) => {}
            }
        }

        #[test]
        fn floored_limit_sats_satisfies_floor_bounds(msat: u64) {
            let limit = Msat(msat);
            let sats = limit.floored();
            let lower = u128::from(sats.0) * 1_000;
            let upper = u128::from(sats.0 + 1) * 1_000;
            prop_assert!(lower <= u128::from(msat));
            prop_assert!(u128::from(msat) < upper);
            let expected = Sats(msat / 1_000);
            let amount_over = NoSend::AmountOverLimit { limit }.to_string();
            let send_over = NoSend::SendOverLimit { limit }.to_string();
            prop_assert_eq!(
                amount_over,
                format!("Over the {expected} this wallet can send now, fees included")
            );
            prop_assert_eq!(
                send_over,
                format!("No route found; at most {expected} can be sent now, fees included")
            );
        }

        #[test]
        fn send_slot_rejects_mismatched_ticket_amount_or_fee(
            stored_ticket: u32,
            asked_ticket: u32,
            invoice_sats in 0..=999_999_999_u64,
            override_sats in prop::option::of(1..=999_999_999_u64),
            fee_delta in -2_i64..=2_i64,
            busy: bool,
            finish_ticket: u32,
            terminal in any::<bool>(),
        ) {
            let stored_ticket = Ticket(stored_ticket);
            let asked_ticket = Ticket(asked_ticket);
            let finish_ticket = Ticket(finish_ticket);
            let invoice_amount = (invoice_sats > 0).then(|| Msat(invoice_sats * 1_000));
            let mut slot = SendSlot::default();
            prop_assert_eq!(slot.store(stored_ticket, invoice_amount, 7_u8), Ok(()));

            let consent = match override_sats {
                Some(sats) => SendConsent::AmountlessBolt11(Msat(sats * 1_000)),
                None => SendConsent::FixedBolt11,
            };
            let resolved = match (invoice_amount, consent) {
                (Some(amt), SendConsent::FixedBolt11)
                | (None, SendConsent::AmountlessBolt11(amt)) => Some(amt),
                _ => None,
            };
            let base_fee = resolved.map_or(Msat(50_000), default_routing_fee);
            let fee = Msat(base_fee.0.saturating_add_signed(fee_delta));
            let prepared = slot.prepare(busy, asked_ticket, consent, fee);
            if busy {
                prop_assert_eq!(prepared, Err(NoSend::Busy));
            } else if asked_ticket != stored_ticket || resolved.is_none() || fee != base_fee {
                prop_assert_eq!(prepared, Err(NoSend::Stale));
            } else {
                let amt = resolved.expect("checked Some");
                prop_assert_eq!(
                    prepared,
                    Ok(PreparedSend {
                        amount: amt,
                        max_fee: base_fee,
                        override_amount: override_sats.map(|sats| Msat(sats * 1_000)),
                        payable: &7_u8,
                    })
                );
            }

            let outcome = if terminal {
                Err(NoSend::AlreadyPaid)
            } else {
                Err(NoSend::NoRoute)
            };
            slot.finish(finish_ticket, &outcome);
            let check_amt = invoice_amount.unwrap_or(Msat(1_000));
            let check_consent = if invoice_amount.is_none() {
                SendConsent::AmountlessBolt11(Msat(1_000))
            } else {
                SendConsent::FixedBolt11
            };
            let check = slot.prepare(false, stored_ticket, check_consent, default_routing_fee(check_amt));
            if terminal && finish_ticket == stored_ticket {
                prop_assert_eq!(check, Err(NoSend::Stale));
            } else {
                prop_assert!(check.is_ok());
            }
        }
    }

    #[test]
    fn send_slot_enforces_lnurl_prepared_consent() {
        let mut slot: SendSlot<&str> = SendSlot::default();
        let parse_ticket = Ticket(10);
        let prep_ticket = Ticket(11);
        let amount = Msat(50_000);
        let fee = default_routing_fee(amount);
        let valid = SendConsent::PreparedLnurl {
            amount,
            prepare_ticket: prep_ticket,
        };

        slot.store_lnurl(parse_ticket, "lnurl-initial");
        assert_eq!(
            slot.prepare(false, parse_ticket, valid, fee),
            Err(NoSend::Stale)
        );

        assert!(
            !slot.record_prepared_lnurl(Ticket(99), prep_ticket, amount, fee, |p| *p = "wrong")
        );
        assert!(!slot.record_prepared_lnurl(
            parse_ticket,
            prep_ticket,
            Msat(0),
            default_routing_fee(Msat(0)),
            |p| *p = "zero"
        ));
        assert!(!slot.record_prepared_lnurl(
            parse_ticket,
            prep_ticket,
            amount,
            Msat(fee.0 + 1),
            |p| *p = "bad-fee"
        ));
        assert!(
            slot.record_prepared_lnurl(parse_ticket, prep_ticket, amount, fee, |p| *p =
                "lnurl-prepared")
        );

        for (consent, check_fee) in [
            (
                SendConsent::PreparedLnurl {
                    amount,
                    prepare_ticket: Ticket(12),
                },
                fee,
            ),
            (
                SendConsent::PreparedLnurl {
                    amount: Msat(60_000),
                    prepare_ticket: prep_ticket,
                },
                default_routing_fee(Msat(60_000)),
            ),
            (valid, Msat(fee.0 + 1)),
        ] {
            assert_eq!(
                slot.prepare(false, parse_ticket, consent, check_fee),
                Err(NoSend::Stale)
            );
        }

        assert_eq!(
            slot.prepare(false, parse_ticket, valid, fee),
            Ok(PreparedSend {
                amount,
                max_fee: fee,
                override_amount: None,
                payable: &"lnurl-prepared",
            })
        );
        slot.finish(parse_ticket, &Err(NoSend::NoRoute));
        assert!(slot.prepare(false, parse_ticket, valid, fee).is_ok());
        slot.finish(parse_ticket, &Err(NoSend::AlreadyPaid));
        assert_eq!(
            slot.prepare(false, parse_ticket, valid, fee),
            Err(NoSend::Stale)
        );
    }

    #[test]
    fn send_slot_rejects_cross_kind_consent_and_zero_onchain() {
        let mut slot: SendSlot<&str> = SendSlot::default();
        let amount = Msat(50_000);
        let fee = default_routing_fee(amount);

        slot.store_lnurl(Ticket(10), "lnurl-initial");
        for consent in [
            SendConsent::AmountlessBolt11(amount),
            SendConsent::FixedBolt11,
        ] {
            assert_eq!(
                slot.prepare(false, Ticket(10), consent, fee),
                Err(NoSend::Stale)
            );
        }
        assert!(
            slot.record_prepared_lnurl(Ticket(10), Ticket(11), amount, fee, |p| *p =
                "lnurl-prepared")
        );
        assert_eq!(
            slot.prepare(
                false,
                Ticket(10),
                SendConsent::AmountlessBolt11(amount),
                fee
            ),
            Err(NoSend::Stale)
        );

        assert_eq!(
            slot.store_onchain(Ticket(20), Some(Sats(0)), "zero"),
            Err(NoParse::ZeroAmount)
        );
        assert_eq!(slot.store_onchain(Ticket(20), None, "onchain"), Ok(()));
        assert_eq!(
            slot.prepare(
                false,
                Ticket(20),
                SendConsent::AmountlessBolt11(amount),
                fee
            ),
            Err(NoSend::Stale)
        );
    }

    #[test]
    fn send_all_error_surfaces_required_balance_or_falls_back_to_min() {
        use tender_core::amount::Msat as CoreMsat;
        use tender_core::fee_limit::MaxRoutingFee;

        assert_eq!(
            classify_send_all_error(&SendAllError::BelowMinimum {
                available: CoreMsat(500_000),
                min: CoreMsat(1_000_000),
                required_balance: Some(CoreMsat(1_060_000)),
            }),
            NoPrepare::BelowMinimum {
                needed: Msat(1_060_000),
            }
        );
        assert_eq!(
            classify_send_all_error(&SendAllError::BelowMinimum {
                available: CoreMsat(500_000),
                min: CoreMsat(1_000_000),
                required_balance: None,
            }),
            NoPrepare::BelowMinimum {
                needed: Msat(1_000_000),
            }
        );
        assert_eq!(
            classify_send_all_error(&SendAllError::InsufficientForFee {
                limit: CoreMsat(10_000),
                required_fee: MaxRoutingFee(CoreMsat(50_000)),
            }),
            NoPrepare::InsufficientForFee
        );
        assert_eq!(
            classify_send_all_error(&SendAllError::NoWholeSatInRange {
                min: CoreMsat(500),
                max: CoreMsat(900),
            }),
            NoPrepare::InvalidRange
        );
        assert_eq!(
            classify_send_all_error(&SendAllError::NothingToSend),
            NoPrepare::NothingToSend
        );
    }

    #[test]
    fn lnurl_display_target_formats_lowercases_hosts_and_enforces_length() {
        use bitcoin::bech32::{self, Bech32, Checksum, Hrp};

        enum TestLud01 {}
        impl Checksum for TestLud01 {
            type MidstateRepr = <Bech32 as Checksum>::MidstateRepr;
            const CODE_LENGTH: usize = 2_000;
            const CHECKSUM_LENGTH: usize = Bech32::CHECKSUM_LENGTH;
            const GENERATOR_SH: [Self::MidstateRepr; 5] = Bech32::GENERATOR_SH;
            const TARGET_RESIDUE: Self::MidstateRepr = Bech32::TARGET_RESIDUE;
        }
        let lnurl_of = |url: &str| -> LnurlTarget {
            let encoded =
                bech32::encode::<TestLud01>(Hrp::parse_unchecked("lnurl"), url.as_bytes()).unwrap();
            encoded.parse().unwrap()
        };

        let addr: LnurlTarget = "Alice@Wallet.Example".parse().unwrap();
        assert_eq!(
            lnurl_display_target(&addr, CoreNetwork::Signet)
                .unwrap()
                .as_str(),
            "alice@wallet.example"
        );

        let mixed_url = lnurl_of("https://waIlet.COM:443/.well-known/lnurlp/alice?secret=1");
        assert_eq!(
            lnurl_display_target(&mixed_url, CoreNetwork::Signet)
                .unwrap()
                .as_str(),
            "wailet.com"
        );

        let mixed_port = lnurl_of("https://Pay.Example.COM:8443/pay?x=1");
        assert_eq!(
            lnurl_display_target(&mixed_port, CoreNetwork::Signet)
                .unwrap()
                .as_str(),
            "pay.example.com:8443"
        );

        let regtest_url = lnurl_of("http://127.0.0.1:18080/lnurlp/alice?foo=bar");
        assert_eq!(
            lnurl_display_target(&regtest_url, CoreNetwork::Regtest)
                .unwrap()
                .as_str(),
            "127.0.0.1:18080"
        );
        assert_eq!(
            lnurl_display_target(&regtest_url, CoreNetwork::Signet),
            Err(NoParse::Malformed)
        );

        let long_user = format!("{}@example.com", "a".repeat(250));
        let long_addr: LnurlTarget = long_user.parse().unwrap();
        assert_eq!(
            lnurl_display_target(&long_addr, CoreNetwork::Signet),
            Err(NoParse::TooLong)
        );
    }
}
