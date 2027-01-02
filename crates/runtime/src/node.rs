//! Specs 00, 01, 02 and 04: the node, Tender over ldk-node with its state in VSS and its graph from
//! RGS.

use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::task::Waker;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tender_fw_boot::activity::{PageOutcome, RawPage, RawPageError, classify_page};
use tender_fw_boot::asks::take_ended;
use tender_fw_boot::follow::{FollowStep, Followed, follow_step};
use tender_fw_boot::locks::lock_warning;
use tender_fw_boot::node::{
    AwaitingInitial, AwaitingStart, BalanceRead, BalanceReading, FailStopLatch, Running,
    StatusSample, StopReason, Stopped, leak_runtime, offline, until_fail_stop,
};
use tender_fw_boot::outbox::{Offered, Outbox, Sent};
use tender_fw_boot::pending::PendingParts;
use tender_fw_boot::send::{
    BumpReadOutcome, EstimateOutcome, FollowOutcome, IntentId, ParseOutcome, PayOutcome,
    PreflightOutcome, RawFeeError, RawFeeEstimate, RawFollowError, RawFollowOutcome,
    RawOnchainNodeError, RawOnchainPayment, RawOnchainReadError, RawOnchainSendReason,
    RawParseError, RawPayError, RawSendEnd, RawSendNodeError, RawSendState, SendHalt, SendSlot,
    classify_bump_read, classify_estimate, classify_follow, classify_onchain_preflight,
    classify_onchain_send, classify_parse, classify_pay, classify_send_all_error, fail_reason_tag,
    fee_error_tag, lnurl_display_target, parse_refusal_tag, preflight_refusal, prepare_refusal_tag,
    reject_zero_amount, send_fail_reason, send_refusal_tag, ui_sat_per_kvb,
};
use tender_fw_boot::single_flight::{SingleFlight, Submit, collect_latest};
use tender_fw_seed::Entropy;
use tender_fw_ui::{
    Answer, BumpAnswer, BumpReadAnswer, BumpedPayment, CustomQuote, DiagnosticCode, FeeEstimate,
    Halt, InvoiceText, LightningSendAmount, Msat, NoActivity, NoAddress, NoBump, NoInvoice,
    NoParse, NoPayment, NoPreflight, NoPrepare, NoSend, OnchainAmount, OnchainDuplicate,
    OnchainFailReason, OnchainOrder, OnchainSendId as UiOnchainSendId, Paid, ParsedDestination,
    ParsedInvoice, ParsedLnurl, ParsedOnchain, PreparedLightningQuote, QuotedRate, Reason, Report,
    SatPerKvb as UiSatPerKvb, Sats, ScanText, SendFee, SentPayment, Ticket, TierOutcome, TierQuote,
    TiersQuote, Time, Txid as UiTxid, Typed, chain,
};

use tender_node::bitcoin::Address;
use tender_node::bitcoin::address::NetworkUnchecked;
use tender_node::bitcoin::hashes::Hash;
use tender_node::{
    ActivityCursor, ActivityPage, ActivityPageEntry, ActivityPageError, Attempt, BalanceError,
    Bolt11SendAllError, BumpEnd, BumpOnchainError, BumpOnchainReason, DEFAULT_EXPIRY_SECS,
    Destination, DuplicateSend, EntropyError, EsploraLimits, EsploraSyncConcurrency, EventsEnded,
    ExactAmount, FailStop, FailStopCause, FailedBack, FeeSelection, FollowBumpError, FollowError,
    FollowOnchainError, FreshnessCell, FreshnessStartMode, InvoiceEnd, InvoiceError, LeasePolicy,
    LnurlError, LnurlSendError, LnurlTarget, LockReportError, LogSink, MaxActivityEntries,
    MaxCloseFeeRate, MaxLiquidityFee, MaxOnchainSendFeeRate, MaxRoutingFee, MaxSpliceInFeeRate,
    MaxSpliceInFeeShare, MaxSweepFeeRate, MaxSweepFeeShare, Mnemonic, NamedRate, Network,
    NetworkGraphCapacity, Next, NodeError, OnchainAmount as SendAmount, OnchainPayment,
    OnchainPreflight, OnchainSendEnd, OnchainSendError, OnchainSendFailure, OnchainSendId,
    OnchainSendReason, OnchainSendState, OnchainTierPreflight, OnchainTierQuote, ParseInvoiceError,
    PayError, Payable, PaymentHash, PersistentDeviceId, Receivable, ReceiveError, RgsLimits,
    RgsSyncStatus, RoutingFeeError, RoutingFeeEstimate, SatPerKvb, SatPerVb, SendAllPlan, SendEnd,
    SendState, Settings, SettingsError, SettleError, SignedSend, SignedState, StartError,
    StatusError, StopError, StoreIdentity, StuckSendAfter, Subscription, TierQuoteOutcome,
    ToSelfDelay, TxPrevoutBudget, VssConfig, VssLeaseLost, VssStartMode, VssStoreBuildError,
    VssStoreId, VssStoreIdError, VssUrl, Wallet, WalletEvent, WalletStatus, receive_qr,
};
use tokio::runtime::Runtime;
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinHandle};

use crate::asks::Asks;
use crate::config::{LoadedConfig, node_network, screen_network};
use crate::host::{RuntimeHost, UiBridge};
use crate::sweep::{
    LnurlPoll, LnurlTask, ReconcileHandle, RedactedLnurlParams, RedactedPreparedSend, SweepInput,
    SweepLoopSnapshot, SweepRuntime, SweepSignals, classify_pay_prepare_send_error,
    classify_pay_resolve_lnurl_error, classify_sweep_pay_error,
};
use tender_fw_boot::sweep::SweepTarget;
use tender_fw_boot::sweep_loop::{
    SweepSendOutcome, SweepStatus, SweepStatusReason, balance_blocks_sweep,
};

/// Pre-reserved past hashbrown 0.13.2's half-capacity threshold so bounded churn rehashes in place (spec 00).
const GRAPH_NODES: usize = 8_000;
const GRAPH_CHANNELS: usize = 28_673;
const RGS_MAX_CHANNELS: u32 = 28_671;
const RGS_MAX_NODES: u32 = 7_167;
const RGS_MAX_SNAPSHOT_BYTES: u32 = 4 * 1024 * 1024;
// Live mainnet/mutinynet RGS v2 `default_node_features` reach 253 B (LND bit 2023); 512 B leaves >2x headroom.
const RGS_MAX_FEATURE_BYTES: u16 = 512;
const RGS_MAX_NODE_ADDRESSES: u8 = 4;

/// Requests the on-chain wallet's sync keeps in flight; each walk holds its own page's prevouts
/// and the transactions it fetched (spec 00, Boundaries & constraints).
const WALLET_SYNC_REQUESTS: u32 = 1;
/// Bytes of any non-raw body read whole: JSON, hex or text (spec 00, Boundaries & constraints).
const MAX_RESPONSE: u32 = 1024 * 1024;
/// Bytes of prevouts one transaction may count; past it every on-chain sync fails (spec 00).
const MAX_TX_PREVOUTS: u32 = 1024 * 1024;
/// Bytes one history page's prevouts may hold; past it a transaction loses its fee (spec 00).
const MAX_PAGE_PREVOUTS: u32 = 4 * 1024 * 1024;

/// The send screen states this limit (spec 01).
const MAX_SEND_FEE_RATE: MaxOnchainSendFeeRate = MaxOnchainSendFeeRate(match SatPerVb::new(25) {
    Ok(rate) => rate,
    Err(_) => panic!("25 sat/vB is a valid fee rate"),
});

/// Activity-feed pruning trigger for the hardware till; below Tender's 10,000 default (spec 00).
const MAX_ACTIVITY_ENTRIES: MaxActivityEntries = match MaxActivityEntries::new(1_000) {
    Ok(cap) => cap,
    Err(_) => panic!("1,000 is a valid MaxActivityEntries cap"),
};

const WORKERS: usize = 1;
/// Expected maximum of concurrent non-DNS blocking callers across the firmware and Tender (spec 00).
const NON_DNS_BLOCKING: usize = 12;
/// Spare threads so DNS lookups keep making progress when all non-DNS callers run at once.
const DNS_SPARE: usize = 2;
const BLOCKING_THREADS: usize = NON_DNS_BLOCKING + DNS_SPARE;
const _: () = assert!(WORKERS == 1 && BLOCKING_THREADS == 14);
/// ESP-IDF eventfd VFS descriptors, needed by tokio's I/O driver (spec 00, External evidence).
const EVENTFDS: usize = 8;
const STATUS_INTERVAL: Duration = Duration::from_secs(120);
const BALANCE_BACKSTOP: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(1);
/// How long dropping the runtime waits for its blocking work (spec 00, Failure modes).
const RUNTIME_DROP: Duration = Duration::from_secs(10);
/// How long Tender may take to start the node before the boot halts (spec 00, Failure modes).
pub const START_TIMEOUT: Duration = Duration::from_secs(60);

/// User-facing halt text for [`START_TIMEOUT`].
pub fn start_timeout_message() -> String {
    format!(
        "timed out starting the node after {} s; check the Wi-Fi network and its firewall",
        START_TIMEOUT.as_secs()
    )
}

/// Shared deadline a halt gives in-flight tasks that hold a blocking thread (spec 00, Failure modes).
const HALT_DRAIN: Duration = Duration::from_secs(60);
/// How often a follower re-reads a send still negotiating, so none waits on an event alone (spec
/// 01, On-chain send flow).
const ONCHAIN_REPOLL: Duration = Duration::from_secs(3);
/// Bytes of any one VSS response; a stored network graph past it fails every start (spec 00).
const MAX_VSS_RESPONSE: usize = 8 * 1024 * 1024;

/// What main forwards from the UI to the node.
pub enum NodeAsk {
    Activity {
        cursor: Option<tender_fw_ui::ActivityCursor>,
        ticket: Ticket,
    },
    Address,
    BumpOnchain {
        fee_rate: UiSatPerKvb,
        id: UiOnchainSendId,
        ticket: Ticket,
    },
    EstimateFee {
        max_fee: Msat,
        parse_ticket: Ticket,
        target: tender_fw_ui::EstimateTarget,
        ticket: Ticket,
    },
    Invoice {
        amount: Typed,
        ticket: Ticket,
    },
    ParseInvoice {
        raw: ScanText,
        ticket: Ticket,
    },
    PreflightOnchainCustom {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        parse_ticket: Ticket,
        rate: UiSatPerKvb,
        ticket: Ticket,
    },
    PreflightOnchainTiers {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    PrepareBolt11SendAll {
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    PrepareLnurl {
        amount: LightningSendAmount,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    ReadBump {
        id: UiOnchainSendId,
        ticket: Ticket,
    },
    ResolveSweep {
        epoch: tender_fw_ui::PinEpoch,
        policy_gen: u64,
        target: SweepTarget,
        ticket: Ticket,
    },
    Send {
        consent: tender_fw_ui::SendConsent,
        max_fee: Msat,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    SendOnchain {
        order: OnchainOrder,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
}

impl NodeAsk {
    const fn name(&self) -> &'static str {
        match self {
            Self::Activity { .. } => "activity",
            Self::Address => "address",
            Self::BumpOnchain { .. } => "bump-onchain",
            Self::EstimateFee { .. } => "estimate",
            Self::Invoice { .. } => "invoice",
            Self::ParseInvoice { .. } => "parse",
            Self::PreflightOnchainCustom { .. } => "preflight-onchain-custom",
            Self::PreflightOnchainTiers { .. } => "preflight-onchain-tiers",
            Self::PrepareBolt11SendAll { .. } => "prepare-bolt11-send-all",
            Self::PrepareLnurl { .. } => "prepare-lnurl",
            Self::ReadBump { .. } => "read-bump",
            Self::ResolveSweep { .. } => "resolve-sweep",
            Self::Send { .. } => "send",
            Self::SendOnchain { .. } => "send-onchain",
        }
    }
}

enum LoopEnd {
    Halt(Stop),
    Update,
}

pub type RunEnd = tender_fw_boot::update::RunEnd<Reported>;

/// Why a receive gave no invoice.
#[derive(Debug, thiserror::Error)]
enum ReceiveFailed {
    #[error("the receive's task ended without its result")]
    Joined(#[source] JoinError),
    #[error(transparent)]
    Receive(ReceiveError),
}

/// Why a background balance read failed.
#[derive(Debug, thiserror::Error)]
pub enum ReadBalanceError {
    #[error("reading the balance")]
    Balance(#[source] BalanceError),
    #[error("reading the held locked coins")]
    Locks(#[source] LockReportError),
}

#[derive(Debug, thiserror::Error)]
pub enum Error<E: std::error::Error + 'static> {
    #[error("registering ESP-IDF's eventfd VFS with {EVENTFDS} descriptors")]
    Eventfd(#[source] E),
    #[error("Tender's event loop ended")]
    EventsEnded(#[source] EventsEnded),
    #[error("fail-stop")]
    FailStopped(#[source] BoundedFailStop),
    #[error("fail-stop")]
    FailStoppedUnrecorded,
    #[error("the node started after the boot had halted, so it is stopped again")]
    Halted,
    #[error("reading the initial balance from VSS store {store_id} at {vss_url}")]
    InitialBalance {
        #[source]
        source: ReadBalanceError,
        store_id: VssStoreId,
        vss_url: VssUrl,
    },
    #[error("building the tokio runtime, {WORKERS} worker and {BLOCKING_THREADS} blocking threads")]
    Runtime(#[source] std::io::Error),
    #[error("putting tokio's thread stacks in PSRAM")]
    StackConfig(#[source] E),
    #[error("starting the node on VSS store {store_id} at {vss_url}")]
    Start {
        #[source]
        source: StartError,
        store_id: VssStoreId,
        vss_url: VssUrl,
    },
    #[error(
        "timed out starting the node after {} s; check the Wi-Fi network and its firewall",
        after.as_secs()
    )]
    StartTimeout {
        after: Duration,
        store_id: VssStoreId,
        vss_url: VssUrl,
    },
    #[error("reading the node's status")]
    Status(#[source] StatusError),
}

/// What the halted screen shows for `error`: a way past only where the store's refusal has one.
pub fn halted_on<E: std::error::Error>(error: &Error<E>) -> Halt {
    let Error::Start {
        source: StartError::OpenVssStore { source, .. },
        ..
    } = error
    else {
        return Halt::Other;
    };
    match source.as_ref() {
        VssStoreBuildError::FreshnessCellFailed { .. }
        | VssStoreBuildError::FreshnessMismatch { .. } => Halt::Freshness,
        VssStoreBuildError::KVStoreAlreadyInUse { lease_epoch, .. } => {
            Halt::lease_refused(*lease_epoch)
        }
        VssStoreBuildError::RemoteStoreNotFound { .. } => Halt::StoreNotFound,
        _ => Halt::Other,
    }
}

/// The closed diagnostic code for `error` (spec 01, Diagnostic Support QR).
pub fn diagnostic_code<E: std::error::Error>(error: &Error<E>) -> DiagnosticCode {
    match error {
        Error::Eventfd(_) | Error::Halted | Error::Runtime(_) | Error::StackConfig(_) => {
            DiagnosticCode::HaltOther
        }
        Error::EventsEnded(_) => DiagnosticCode::HaltEventsEnded,
        Error::FailStopped(_) | Error::FailStoppedUnrecorded => DiagnosticCode::HaltFailStop,
        Error::InitialBalance { .. } => DiagnosticCode::HaltInitialBalance,
        Error::Start {
            source: StartError::OpenVssStore { source, .. },
            ..
        } => match source.as_ref() {
            VssStoreBuildError::FreshnessCellFailed { .. }
            | VssStoreBuildError::FreshnessMismatch { .. } => DiagnosticCode::HaltFreshness,
            VssStoreBuildError::KVStoreAlreadyInUse { lease_epoch, .. } => {
                Halt::lease_refused(*lease_epoch).into()
            }
            VssStoreBuildError::RemoteStoreNotFound { .. } => DiagnosticCode::HaltStoreNotFound,
            _ => DiagnosticCode::HaltNodeStart,
        },
        Error::Start { .. } => DiagnosticCode::HaltNodeStart,
        Error::StartTimeout { .. } => DiagnosticCode::HaltStartTimeout,
        Error::Status(_) => DiagnosticCode::HaltStatus,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProvisionError {
    #[error("building a BIP 39 mnemonic from the stored seed's {words} words of entropy")]
    Entropy {
        #[source]
        source: EntropyError,
        words: usize,
    },
    #[error("setting the Esplora response limits")]
    EsploraLimits(#[source] SettingsError),
    #[error("deriving the VSS store id from the seed")]
    StoreId(#[source] VssStoreIdError),
}

/// What this board takes the store's lease with.
pub struct Lease {
    pub cell: Arc<dyn FreshnessCell>,
    pub device_id: PersistentDeviceId,
}

/// A provisioned node and how it takes its store's lease.
pub struct Ready {
    pub provision: Provision,
    pub start_mode: VssStartMode,
}

/// The lease and the way this start takes it.
struct Claim {
    lease: Lease,
    start_mode: VssStartMode,
}

pub struct Provision {
    lease: Lease,
    mnemonic: Mnemonic,
    network: tender_fw_config::Network,
    settings: Settings,
    store_id: VssStoreId,
    vss_url: VssUrl,
}

impl Provision {
    pub const fn network(&self) -> tender_fw_config::Network {
        self.network
    }

    /// From the seed's entropy, the flashed configuration and the board's lease.
    pub fn new(
        entropy: &Entropy,
        config: &LoadedConfig,
        lease: Lease,
    ) -> Result<Self, ProvisionError> {
        let network = node_network(config.network);
        let mnemonic = mnemonic(entropy)?;
        let store_id = store_id(&mnemonic, network)?;
        let settings = Settings {
            network,
            esplora_url: config.esplora_url.clone(),
            esplora_limits: esplora_limits().map_err(ProvisionError::EsploraLimits)?,
            lightning_sync_interval: None,
            onchain_sync_interval: None,
            // Default is a file logger with no path, which start_with_vss refuses.
            log: LogSink::Facade,
            lsp: config.lsp.clone(),
            rgs_url: config.rgs_url.clone(),
            rgs_timeout: None,
            rgs_limits: RgsLimits {
                max_channels: Some(RGS_MAX_CHANNELS),
                max_nodes: Some(RGS_MAX_NODES),
                max_snapshot_bytes: Some(RGS_MAX_SNAPSHOT_BYTES),
                max_feature_bytes: Some(RGS_MAX_FEATURE_BYTES),
                max_node_addresses: Some(RGS_MAX_NODE_ADDRESSES),
            },
            persist_network_graph: false,
            network_graph_capacity: Some(NetworkGraphCapacity {
                nodes: GRAPH_NODES,
                channels: GRAPH_CHANNELS,
            }),
            our_to_self_delay: ToSelfDelay::default(),
            max_liquidity_fee: MaxLiquidityFee::default(),
            max_routing_fee: None,
            max_splice_in_fee_rate: MaxSpliceInFeeRate::default(),
            max_onchain_send_fee_rate: MAX_SEND_FEE_RATE,
            max_splice_in_fee_share: MaxSpliceInFeeShare::default(),
            max_sweep_fee_rate: MaxSweepFeeRate::default(),
            max_sweep_fee_share: MaxSweepFeeShare::default(),
            max_close_fee_rate: MaxCloseFeeRate::default(),
            // Tender's default: a force-close and its claims still confirm in a fee spike.
            allow_close_fee_above_limit: true,
            stuck_send_after: StuckSendAfter::default(),
            max_activity_entries: MAX_ACTIVITY_ENTRIES,
        };
        Ok(Self {
            lease,
            mnemonic,
            network: config.network,
            settings,
            store_id,
            vss_url: config.vss_url.clone(),
        })
    }

    /// The identity the store's records are kept under.
    pub fn identity(&self) -> StoreIdentity {
        StoreIdentity::derive(self.vss_url.as_str(), self.store_id.as_str())
    }
}

/// The identity of the store the node would open for the seed of `entropy`.
#[inline(never)]
pub fn store_identity(
    entropy: &Entropy,
    config: &LoadedConfig,
) -> Result<StoreIdentity, ProvisionError> {
    let store_id = store_id(&mnemonic(entropy)?, node_network(config.network))?;
    Ok(StoreIdentity::derive(
        config.vss_url.as_str(),
        store_id.as_str(),
    ))
}

// Kept out of line, as `store_id` is.
#[inline(never)]
fn mnemonic(entropy: &Entropy) -> Result<Mnemonic, ProvisionError> {
    Mnemonic::from_entropy(entropy.reveal()).map_err(|source| ProvisionError::Entropy {
        source,
        words: entropy.words(),
    })
}

// Kept out of line: inlined, it takes `bring_up` past its frame allowance (`just frames`).
#[inline(never)]
fn store_id(mnemonic: &Mnemonic, network: Network) -> Result<VssStoreId, ProvisionError> {
    mnemonic
        .vss_store_id(network)
        .map_err(ProvisionError::StoreId)
}

fn esplora_limits() -> Result<EsploraLimits, SettingsError> {
    EsploraLimits::new(
        EsploraSyncConcurrency::new(WALLET_SYNC_REQUESTS)?,
        TxPrevoutBudget::new(MAX_TX_PREVOUTS)?,
        MAX_PAGE_PREVOUTS,
    )?
    .with_max_response_bytes(MAX_RESPONSE)
}

fn log_status<R: RuntimeHost>(host: &R, wallet: &Wallet, status: &WalletStatus, running: &Running) {
    let balance = running.last_balance();
    log::info!(
        "node {}: running {}, lsp_connected {}, graph {} nodes and {} channels, \
         RGS snapshot of {:?}, lightning synced at {:?}, onchain synced at {:?}, \
         spendable {} pending {} held {} uncounted {}, balance synced at {:?}",
        wallet.node_id(),
        status.running,
        status.lsp_connected,
        status.graph.nodes,
        status.graph.channels,
        status.synced.rgs_snapshot,
        status.synced.lightning,
        status.synced.onchain,
        balance.spendable,
        balance.pending.total(),
        balance.held,
        balance.uncounted,
        balance.synced.map(|synced| synced.0),
    );
    match status.rgs_sync {
        RgsSyncStatus::Rejected(err) => {
            log::warn!("RGS snapshot rejected (routing paused): {err}");
        }
        other if running.routing_paused() => {
            log::warn!(
                "RGS routing warning still active (last attempt {other:?}; awaiting next synced snapshot)"
            );
        }
        _ => {}
    }
    host.log_telemetry();
}

const fn next_routing_paused(was_paused: bool, rgs_sync: RgsSyncStatus) -> bool {
    match rgs_sync {
        RgsSyncStatus::Failed | RgsSyncStatus::NotSynced => was_paused,
        RgsSyncStatus::Rejected(_) => true,
        RgsSyncStatus::Synced { .. } => false,
    }
}

fn status_sample(status: &WalletStatus, was_routing_paused: bool) -> StatusSample {
    StatusSample {
        lsp_connected: status.lsp_connected,
        routing_paused: next_routing_paused(was_routing_paused, status.rgs_sync),
        synced_onchain: status.synced.onchain.map(Time),
    }
}

/// A wallet event that changes the balance: its variant's name, and its payment hash if any.
struct Wake {
    event: &'static str,
    payment_hash: Option<PaymentHash>,
}

impl fmt::Display for Wake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.payment_hash {
            None => f.write_str(self.event),
            Some(payment_hash) => write!(f, "{} {payment_hash}", self.event),
        }
    }
}

/// `None` for an event that changes no balance (`FailedBack`, `InvoiceExpired`) or that the
/// sync trigger already covers (`OnchainReceived`) (spec 01, Rendering and backer boundary).
const fn wake(event: &WalletEvent) -> Option<Wake> {
    let (event, payment_hash) = match *event {
        WalletEvent::ChannelClosed { .. } => ("ChannelClosed", None),
        WalletEvent::FailedBack { .. }
        | WalletEvent::InvoiceExpired { .. }
        | WalletEvent::OnchainReceived { .. } => return None,
        WalletEvent::OnchainPaymentBumpFailed { .. } => ("OnchainPaymentBumpFailed", None),
        WalletEvent::OnchainPaymentConfirmed { .. } => ("OnchainPaymentConfirmed", None),
        WalletEvent::OnchainPaymentConfirming { .. } => ("OnchainPaymentConfirming", None),
        WalletEvent::OnchainPaymentConflicted { .. } => ("OnchainPaymentConflicted", None),
        WalletEvent::OnchainPaymentFailed { .. } => ("OnchainPaymentFailed", None),
        WalletEvent::PaymentFailed { payment_hash, .. } => ("PaymentFailed", Some(payment_hash)),
        WalletEvent::PaymentReceived { payment_hash } => ("PaymentReceived", Some(payment_hash)),
        WalletEvent::PaymentSucceeded { payment_hash } => ("PaymentSucceeded", Some(payment_hash)),
        WalletEvent::SpliceInConfirmed { .. } => ("SpliceInConfirmed", None),
        WalletEvent::SpliceInFailed { .. } => ("SpliceInFailed", None),
        WalletEvent::SpliceInHeld { .. } => ("SpliceInHeld", None),
        WalletEvent::SpliceInStarted { .. } => ("SpliceInStarted", None),
    };
    Some(Wake {
        event,
        payment_hash,
    })
}

#[derive(Clone, Debug)]
pub(crate) enum FailStopReason {
    Recorded(BoundedFailStop),
    Unrecorded,
}

impl FailStopReason {
    fn into_error<E: std::error::Error>(self) -> Error<E> {
        match self {
            Self::Recorded(cause) => Error::FailStopped(cause),
            Self::Unrecorded => Error::FailStoppedUnrecorded,
        }
    }

    fn into_recorded(self) -> Option<BoundedFailStop> {
        match self {
            Self::Recorded(cause) => Some(cause),
            Self::Unrecorded => None,
        }
    }
}

type Stop = StopReason<EventsEnded, ReadBalanceError, StatusError, FailStopReason>;

struct FailStopInner {
    /// `Boot`'s condvar, woken without acquiring `Boot`'s phase lock.
    boot_left: Arc<Condvar>,
    /// Single publication point shared with the UI's fail-stop flag.
    latch: FailStopLatch<BoundedFailStop>,
    /// `Asks::waker()`, set once before starting the node.
    loop_wake: OnceLock<Waker>,
    notify: Notify,
}

/// A fail-stop whose I/O message is cut to a [`Reason`], as a VSS error carries the server's
/// message at any length (vss-client-ng 0.6.0 `src/error.rs`).
#[derive(Clone, Debug, thiserror::Error)]
#[error(transparent)]
pub struct BoundedFailStop(FailStop);

impl BoundedFailStop {
    pub fn from_stop(stop: &FailStop) -> Self {
        Self(FailStop {
            operation: stop.operation,
            record: stop.record,
            cause: match &stop.cause {
                FailStopCause::Cancelled => FailStopCause::Cancelled,
                FailStopCause::Io { kind, message } => FailStopCause::Io {
                    kind: *kind,
                    message: Reason::from(message.as_str()).to_string(),
                },
            },
        })
    }
}

/// The node's fail-stop, kept by its handler for the node's thread and boot deadline to halt on.
#[derive(Clone)]
pub struct FailStopCell(Arc<FailStopInner>);

impl FailStopCell {
    pub fn new(boot_left: Arc<Condvar>, fail_stopped: Arc<AtomicBool>) -> Self {
        Self(Arc::new(FailStopInner {
            boot_left,
            latch: FailStopLatch::new(fail_stopped),
            loop_wake: OnceLock::new(),
            notify: Notify::new(),
        }))
    }

    fn notify_all(&self) {
        self.0.notify.notify_waiters();
        self.0.boot_left.notify_all();
        if let Some(waker) = self.0.loop_wake.get() {
            waker.wake_by_ref();
        }
    }

    fn publish(&self, stop: BoundedFailStop) -> BoundedFailStop {
        self.0.latch.set(stop.clone());
        self.notify_all();
        self.0.latch.get().cloned().unwrap_or(stop)
    }

    fn check(&self) -> Option<FailStopReason> {
        self.get()
            .map(FailStopReason::Recorded)
            .or_else(|| self.is_set().then_some(FailStopReason::Unrecorded))
    }

    fn observe(&self, carried: Option<BoundedFailStop>) -> FailStopReason {
        if let Some(cause) = self.get() {
            return FailStopReason::Recorded(cause);
        }
        if let Some(stop) = carried {
            FailStopReason::Recorded(self.publish(stop))
        } else {
            self.0.latch.mark_unrecorded();
            self.notify_all();
            FailStopReason::Unrecorded
        }
    }

    /// Tender calls it once, maybe in a `Drop` or under an ldk-node lock, so it only stores and
    /// signals leaf primitives without taking `Boot`'s lock or logging (`Wallet::start_with_vss`).
    fn handler(&self) -> impl Fn(&FailStop) + Send + Sync + 'static {
        let cell = self.clone();
        move |stop| {
            let _ = cell.publish(BoundedFailStop::from_stop(stop));
        }
    }

    pub fn get(&self) -> Option<BoundedFailStop> {
        self.0.latch.get().cloned()
    }

    pub fn is_set(&self) -> bool {
        self.0.latch.is_set()
    }

    fn notified(&self) -> impl Future<Output = ()> + '_ {
        self.0.notify.notified()
    }

    fn set_loop_wake(&self, waker: Waker) {
        let _ = self.0.loop_wake.set(waker);
    }
}

// Kept out of callers so the polling state machine does not inflate their frames (`just frames`).
#[inline(never)]
fn block_on_or_fail_stop<F: Future>(
    runtime: &Runtime,
    fail_stop: &FailStopCell,
    work: F,
) -> Result<F::Output, Stopped<FailStopReason, F::Output>> {
    // Construct `Notified` before the first `fail_stop.check()` inside `until_fail_stop`.
    let wake = fail_stop.notified();
    runtime.block_on(until_fail_stop(work, wake, || fail_stop.check()))
}

pub struct Hooks<S, H, E> {
    pub fail_stop: FailStopCell,
    pub halted: H,
    pub halting: E,
    pub started: S,
    pub sweep: SweepInput,
}

#[derive(Default)]
struct BalanceSlot {
    ready: Condvar,
    value: Mutex<Option<Result<BalanceReading, ReadBalanceError>>>,
}

impl BalanceSlot {
    fn take(&self) -> Option<Result<BalanceReading, ReadBalanceError>> {
        self.value
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

struct BalanceReader {
    refresh: Arc<Notify>,
    slot: Arc<BalanceSlot>,
}

/// Every task on the runtime that holds the wallet or wakes one that does.
struct WalletTasks {
    activity: Option<Listing>,
    estimate: Option<Estimating>,
    follow: Option<Following>,
    follow_send: Option<FollowingSend>,
    lnurl: Option<LnurlTask>,
    parse: Option<Parsing>,
    reader: JoinHandle<()>,
    receive: Option<Receiving>,
    send: Option<Sending>,
    slot: Arc<BalanceSlot>,
    sweep_reconcile: Option<ReconcileHandle>,
    waker: JoinHandle<()>,
}

type PageResult = Result<ActivityPage<ActivityPageEntry>, ActivityPageError>;

/// The one activity page read under way, for the request that took `ticket`.
struct Listing {
    handle: JoinHandle<PageResult>,
    ticket: Ticket,
}

/// Output of the shared quote lane: BOLT 11 Send-All, fee-bump read, Lightning estimate, or
/// on-chain preflight.
enum QuoteOutput {
    Bolt11SendAll {
        parse_ticket: Ticket,
        result: Result<SendAllPlan, Bolt11SendAllError>,
    },
    BumpRead {
        id: UiOnchainSendId,
        read: OnchainRead,
    },
    Lightning(Result<RoutingFeeEstimate, RoutingFeeError>),
    OnchainCustom {
        rate: SatPerKvb,
        result: Result<OnchainPreflight, OnchainSendReason>,
    },
    OnchainTiers(Result<OnchainTierPreflight, OnchainSendReason>),
}

#[derive(Clone, Copy)]
enum QuoteKind {
    Bolt11SendAll,
    BumpRead,
    Lightning,
    OnchainCustom,
    OnchainTiers,
}

/// The one fee estimate, on-chain preflight, or bump read under way, for `ticket`.
struct Estimating {
    handle: JoinHandle<QuoteOutput>,
    kind: QuoteKind,
    ticket: Ticket,
}

/// The one invoice followed, made for the request that took `ticket`.
struct Following {
    handle: JoinHandle<Result<Paid, NoPayment>>,
    payment_hash: PaymentHash,
    ticket: Ticket,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SendOwner {
    Bump {
        ticket: Ticket,
    },
    Pay {
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    Sweep {
        generation: u64,
        payment_hash: PaymentHash,
    },
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum FollowOwner {
    Bump,
    Pay { parse_ticket: Ticket },
    Sweep { generation: u64 },
}

/// The one send or fee bump followed; `ui_ticket` is `None` once superseded.
struct FollowingSend {
    handle: JoinHandle<FollowOutput>,
    owner: FollowOwner,
    ui_ticket: Option<Ticket>,
}

/// What a send's or fee bump's follower ends with.
enum FollowOutput {
    Bolt11 {
        amount: Msat,
        ended: Result<SendEnd, FollowError>,
    },
    Bump(BumpFollowEnd),
    OnChain(OnchainFollowEnd),
}

/// Where following a fee bump ended, with fail-stop precedence already applied.
enum BumpFollowEnd {
    Answer {
        outcome: BumpAnswer,
        raw: Option<&'static str>,
    },
    EventsEnded(EventsEnded),
    FailStopped(Option<BoundedFailStop>),
}

/// Where following an on-chain send ended, with fail-stop precedence already applied.
enum OnchainFollowEnd {
    EventsEnded(EventsEnded),
    FailStopped(Option<BoundedFailStop>),
    Refused(NoSend),
    Sent(SentPayment),
}

/// Where an on-chain send hand-over (`Wallet::send_onchain`) leaves the send.
enum OnchainHandOver {
    FailStopped(Option<BoundedFailStop>),
    Negotiating,
    Refused(NoSend),
    Sent(SentPayment),
}

/// The single-slot QR parse under way, for the request that took `ticket`.
struct Parsing {
    handle: JoinHandle<Result<Destination, ParseFailure>>,
    ticket: Ticket,
}

/// The one receive under way, for the request that took `ticket`.
struct Receiving {
    amount: Typed,
    handle: JoinHandle<Result<Receivable, ReceiveError>>,
    ticket: Ticket,
}

/// The one send, fee bump, or auto-sweep hand-over under way.
struct Sending {
    handle: JoinHandle<Box<SendOutput>>,
    owner: SendOwner,
}

type HandOver = Result<(Attempt, OnchainPayment), OnchainSendError>;
type BumpCall = Result<OnchainPayment, BumpOnchainError>;

struct BumpSendOutput {
    events: Subscription,
    hand_over: BumpHandOver,
}

enum BumpHandOver {
    AlreadyConfirmed(BumpedPayment),
    BaselineFailStop(Option<BoundedFailStop>),
    BaselineRefused {
        error: NoBump,
        raw: &'static str,
    },
    Called {
        baseline_txid: UiTxid,
        result: Box<Result<BumpCall, Stopped<FailStopReason, BumpCall>>>,
    },
    Stopped(FailStopReason),
}

/// What a send's or fee bump's hand-over ends with.
enum SendOutput {
    Bolt11 {
        amount: Msat,
        payment_hash: PaymentHash,
        result: Result<Attempt, PayError>,
    },
    Bump(Box<BumpSendOutput>),
    OnChain {
        id: OnchainSendId,
        result: Box<Result<HandOver, Stopped<FailStopReason, HandOver>>>,
    },
}

struct PreparedLnurlSlot {
    prepare_ticket: Ticket,
    send: Box<RedactedPreparedSend>,
}

/// What the send slot holds for the parsed QR or typed address.
enum PendingDestination {
    Bolt11(Box<Payable>),
    Lnurl {
        params: Box<RedactedLnurlParams>,
        prepared: Option<PreparedLnurlSlot>,
        target: LnurlTarget,
    },
    OnChain {
        address: Address<NetworkUnchecked>,
        id: IntentId<OnchainSendId>,
    },
}

/// One `Wallet::send_onchain`, as checked and ready to make.
struct OnchainAttempt {
    address: Address<NetworkUnchecked>,
    amount: SendAmount,
    duplicate: DuplicateSend,
    fee_rate: FeeSelection,
    id: OnchainSendId,
}

/// Why a scanned QR yields no payable: the parse, or the send preflight after it.
enum ParseFailure {
    Destination(ParseInvoiceError),
    Preflight(Box<PayError>),
    ZeroAmount,
}

impl ParseFailure {
    fn raw(&self) -> RawParseError<'_> {
        match self {
            Self::Destination(error) => raw_parse_error(error),
            Self::Preflight(error) => RawParseError::Preflight {
                source: raw_pay_error(error),
            },
            Self::ZeroAmount => RawParseError::ZeroAmount,
        }
    }

    fn pay_source(&self) -> Option<&PayError> {
        match self {
            Self::Destination(ParseInvoiceError::Unchecked { source, .. }) => Some(source.as_ref()),
            Self::Destination(_) | Self::ZeroAmount => None,
            Self::Preflight(source) => Some(source),
        }
    }
}

enum FollowHalt {
    EventsEnded(EventsEnded),
    FailStopped(FailStopReason),
}

/// A page read asked for, its cursor already checked.
struct PendingActivity {
    cursor: Option<ActivityCursor>,
    ticket: Ticket,
}

#[derive(Default)]
struct ActivityLoop {
    flight: SingleFlight<PendingActivity>,
    pages: Outbox<Answer>,
}

#[derive(Clone, Copy)]
enum PendingEstimate {
    Bolt11SendAll {
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    BumpRead {
        id: OnchainSendId,
        ticket: Ticket,
    },
    Lightning {
        max_fee: Msat,
        parse_ticket: Ticket,
        target: tender_fw_ui::EstimateTarget,
        ticket: Ticket,
    },
    OnchainCustom {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        parse_ticket: Ticket,
        rate: UiSatPerKvb,
        ticket: Ticket,
    },
    OnchainTiers {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
}

impl PendingEstimate {
    const fn ticket(&self) -> Ticket {
        match *self {
            Self::Bolt11SendAll { ticket, .. }
            | Self::BumpRead { ticket, .. }
            | Self::Lightning { ticket, .. }
            | Self::OnchainCustom { ticket, .. }
            | Self::OnchainTiers { ticket, .. } => ticket,
        }
    }
}

#[derive(Default)]
struct SendLoop {
    estimate_flight: SingleFlight<PendingEstimate>,
    estimates: Outbox<Answer>,
    latest: Option<Ticket>,
    latest_parse_ticket: Option<Ticket>,
    latest_prepare_ticket: Option<Ticket>,
    outbox: Outbox<Answer>,
    slot: SendSlot<PendingDestination>,
}

/// Whether a halt left work running on the runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Drained {
    Abandoned,
    Clear,
}

impl BalanceReader {
    /// `subscription` must be taken before this call, so no balance event between it and the
    /// first read is missed (Tender spec 01, The API).
    fn spawn(
        runtime: &Runtime,
        wallet: Arc<Wallet>,
        mut subscription: Subscription,
        loop_wake: Waker,
        sweep_signals: Arc<Mutex<SweepSignals>>,
    ) -> (Self, WalletTasks) {
        let refresh = Arc::new(Notify::new());
        let slot = Arc::new(BalanceSlot::default());
        let waker_refresh = Arc::clone(&refresh);
        let event_loop_wake = loop_wake.clone();
        let waker = runtime.spawn(async move {
            loop {
                match subscription.next().await {
                    Next::Ended => return,
                    Next::Event(event) => {
                        if SweepSignals::on_event(&sweep_signals, &event) {
                            event_loop_wake.wake_by_ref();
                        }
                        if let Some(wake) = wake(&event) {
                            log::info!("balance read woken by {wake}");
                            waker_refresh.notify_one();
                        }
                    }
                    Next::Lagged(missed) => {
                        log::info!("balance read woken by lagged {missed}");
                        SweepSignals::on_lagged(&sweep_signals);
                        event_loop_wake.wake_by_ref();
                        waker_refresh.notify_one();
                    }
                }
            }
        });
        let task_refresh = Arc::clone(&refresh);
        let task_slot = Arc::clone(&slot);
        let reader = runtime.spawn(async move {
            loop {
                let read = match wallet.balance().await {
                    Err(error) => Err(ReadBalanceError::Balance(error)),
                    Ok(report) => match wallet.lock_report().await {
                        Err(error) => Err(ReadBalanceError::Locks(error)),
                        Ok(locks) => {
                            let parts = PendingParts::from_parts(&report.pending);
                            log::info!(
                                "balance read: pending {} in {} parts: {parts}",
                                Msat(report.balance.pending.0),
                                report.pending.len(),
                            );
                            Ok(BalanceReading {
                                held: Sats(locks.held_total().0),
                                pending: parts,
                                spendable: Msat(report.balance.spendable.0),
                                synced: report.synced.synced_at().map(Time),
                                uncounted: report.uncounted,
                            })
                        }
                    },
                };
                *task_slot
                    .value
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(read);
                task_slot.ready.notify_one();
                loop_wake.wake_by_ref();
                let _ = tokio::time::timeout(BALANCE_BACKSTOP, task_refresh.notified()).await;
            }
        });
        let tasks = WalletTasks {
            activity: None,
            estimate: None,
            follow: None,
            follow_send: None,
            lnurl: None,
            parse: None,
            reader,
            receive: None,
            send: None,
            slot: Arc::clone(&slot),
            sweep_reconcile: None,
            waker,
        };
        (Self { refresh, slot }, tasks)
    }

    fn take(&self) -> Option<Result<BalanceReading, ReadBalanceError>> {
        self.slot.take()
    }

    fn trigger(&self) {
        // notify_one stores a permit if a read is already in flight, unlike notify_waiters.
        self.refresh.notify_one();
    }

    fn wait_initial(&self, timeout: Duration) -> Option<Result<BalanceReading, ReadBalanceError>> {
        let (mut guard, _) = self
            .slot
            .ready
            .wait_timeout_while(
                self.slot
                    .value
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
                timeout,
                |slot| slot.is_none(),
            )
            .unwrap_or_else(PoisonError::into_inner);
        guard.take()
    }
}

/// The task's result if it ends `within`, else what its abort leaves: a result still, if it ended
/// first.
fn waited<T>(
    runtime: &Runtime,
    mut handle: JoinHandle<T>,
    within: Duration,
) -> (Result<T, JoinError>, Drained) {
    // In an `async` block, as a timer built outside the runtime panics (tokio 1.54.1
    // `src/time/timeout.rs:73-79`).
    if let Ok(joined) = runtime.block_on(async { tokio::time::timeout(within, &mut handle).await })
    {
        return (joined, Drained::Clear);
    }
    handle.abort();
    (runtime.block_on(handle), Drained::Abandoned)
}

/// Waits at most `within` for the receive under way and logs its result, abandoning it past that.
// Kept out of `stop_wallet` so `stop_wallet` stays under its 2048 B frame limit (`just frames`).
#[inline(never)]
fn drain_receive(runtime: &Runtime, receive: Option<Receiving>, within: Duration) -> Drained {
    let Some(Receiving {
        amount,
        handle,
        ticket,
    }) = receive
    else {
        return Drained::Clear;
    };
    let (joined, drained) = waited(runtime, handle, within);
    match (flattened(joined), drained) {
        (Err(error @ ReceiveFailed::Joined(_)), Drained::Abandoned) => log::warn!(
            "abandoned the receive of {} for ticket {} after {HALT_DRAIN:?}, which Tender may \
             still record: {}",
            tender_fw_ui::Sats::from(amount),
            ticket.0,
            chain(&error)
        ),
        (Err(error), Drained::Abandoned | Drained::Clear) => log::warn!(
            "receive for ticket {} as the node stops: {}",
            ticket.0,
            chain(&error)
        ),
        (Ok(made), Drained::Abandoned | Drained::Clear) => log_recorded(&made, amount),
    }
    drained
}

/// Waits at most `within` for the send under way, logging only redacted tags.
#[inline(never)]
fn drain_send(
    runtime: &Runtime,
    send: Option<Sending>,
    within: Duration,
    fail_stop: &FailStopCell,
) -> Drained {
    let Some(Sending { handle, owner }) = send else {
        return Drained::Clear;
    };
    let label = match owner {
        SendOwner::Bump { ticket } => format!("bump for ticket {}", ticket.0),
        SendOwner::Pay { ticket, .. } => format!("send for ticket {}", ticket.0),
        SendOwner::Sweep { .. } => "auto-sweep".to_owned(),
    };
    let (joined, drained) = waited(runtime, handle, within);
    match joined.map(|output| *output) {
        Err(_) if drained == Drained::Abandoned => {
            log::warn!("abandoned {label} after {HALT_DRAIN:?}");
        }
        Err(_) => {
            log::warn!("{label} ended without result while stopping");
        }
        Ok(SendOutput::Bolt11 {
            result: Err(error), ..
        }) => match classify_pay(raw_pay_error(&error), fail_stop.is_set()) {
            PayOutcome::Halt => {
                let _ = fail_stop_cause(fail_stop, Some(&error));
                log::warn!("{label} hit fail-stop while stopping");
            }
            PayOutcome::Refused(refusal) => log_refusal(refusal),
        },
        Ok(SendOutput::Bolt11 { result: Ok(_), .. }) => {
            log::info!("{label} handed over while stopping");
        }
        Ok(SendOutput::Bump(output)) => {
            match classify_bump_hand_over(output.hand_over, fail_stop) {
                BumpHandOverAction::Answer { outcome, raw } => log_bump_end(&outcome, raw),
                BumpHandOverAction::Follow {
                    payment,
                    prior_txid,
                } => {
                    if payment.bump_id.is_some() {
                        log::info!("{label} negotiating while stopping");
                    } else {
                        log_direct_bump_on_drain(&payment, prior_txid);
                    }
                }
                BumpHandOverAction::Halt(_) => {
                    log::warn!("{label} hit fail-stop while stopping");
                }
            }
        }
        Ok(SendOutput::OnChain { result, .. }) => {
            match hand_over_end(&result, fail_stop.is_set()) {
                OnchainHandOver::FailStopped(stop) => {
                    let _ = onchain_stop_cause(fail_stop, stop);
                    log::warn!("{label} hit fail-stop while stopping");
                }
                OnchainHandOver::Negotiating => log::info!("onchain send negotiating"),
                OnchainHandOver::Refused(refusal) => log_onchain_end(&Err(refusal)),
                OnchainHandOver::Sent(payment) => log_onchain_end(&Ok(payment)),
            }
        }
    }
    drained
}

/// Waits at most `within` for the QR parse under way, logging only redacted tags.
#[inline(never)]
fn drain_parse(
    runtime: &Runtime,
    parse: Option<Parsing>,
    within: Duration,
    fail_stop: &FailStopCell,
) -> Drained {
    let Some(Parsing { handle, ticket }) = parse else {
        return Drained::Clear;
    };
    let (joined, drained) = waited(runtime, handle, within);
    match (joined, drained) {
        (Err(_), Drained::Abandoned) => {
            log::warn!(
                "abandoned parse for ticket {} after {HALT_DRAIN:?}",
                ticket.0
            );
        }
        (Err(_), Drained::Clear) => {
            log::warn!(
                "parse for ticket {} ended without result while stopping",
                ticket.0
            );
        }
        (Ok(Err(error)), _) => match classify_parse(error.raw(), fail_stop.is_set()) {
            ParseOutcome::Halt => {
                let _ = fail_stop_cause(fail_stop, error.pay_source());
                log::warn!("parse for ticket {} hit fail-stop while stopping", ticket.0);
            }
            ParseOutcome::Refused(refusal) => {
                log::warn!("send parse refused: {}", parse_refusal_tag(refusal));
            }
        },
        (Ok(Ok(_)), _) => log::info!("parse for ticket {} finished while stopping", ticket.0),
    }
    drained
}

/// Waits up to `within` before aborting the activity page read under way.
// Kept out of `stop_wallet` so `stop_wallet` stays under its 2048 B frame limit (`just frames`).
#[inline(never)]
fn drain_activity(runtime: &Runtime, activity: Option<Listing>, within: Duration) -> Drained {
    let Some(Listing { handle, ticket }) = activity else {
        return Drained::Clear;
    };
    let (joined, drained) = waited(runtime, handle, within);
    match (joined, drained) {
        (Err(_), Drained::Abandoned) => log::warn!(
            "abandoned activity read for ticket {} after {HALT_DRAIN:?}",
            ticket.0
        ),
        (Err(error), Drained::Clear) => log::warn!(
            "activity read for ticket {} ended without result while stopping: {}",
            ticket.0,
            chain(&error)
        ),
        (Ok(Err(error)), _) => log::warn!(
            "activity read for ticket {} failed while stopping: {}",
            ticket.0,
            chain(&error)
        ),
        (Ok(Ok(_)), _) => log::info!(
            "activity read for ticket {} finished while stopping",
            ticket.0
        ),
    }
    drained
}

#[inline(never)]
fn note_drain_preflight_err(
    reason: &OnchainSendReason,
    ticket: Ticket,
    fail_stop: &FailStopCell,
) -> bool {
    if let Some(stop) = carried_stop(reason) {
        let _ = fail_stop.publish(stop);
        log::warn!(
            "onchain preflight for ticket {} hit fail-stop while stopping",
            ticket.0
        );
        return true;
    }
    let raw = raw_onchain_reason(reason);
    match classify_onchain_preflight(&raw, fail_stop.is_set()) {
        PreflightOutcome::Halt => {
            let _ = fail_stop_cause(fail_stop, None);
            log::warn!(
                "onchain preflight for ticket {} hit fail-stop while stopping",
                ticket.0
            );
            true
        }
        PreflightOutcome::Refused(_) => {
            log::warn!(
                "onchain preflight for ticket {} failed while stopping: {}",
                ticket.0,
                onchain_reason_tag(&raw)
            );
            false
        }
    }
}

/// Waits up to `within` before aborting the quote under way.
// Kept out of `stop_wallet` so `stop_wallet` stays under its 2048 B frame limit (`just frames`).
#[inline(never)]
fn drain_estimate(
    runtime: &Runtime,
    estimate: Option<Estimating>,
    within: Duration,
    fail_stop: &FailStopCell,
) -> Drained {
    let Some(Estimating { handle, ticket, .. }) = estimate else {
        return Drained::Clear;
    };
    let (joined, drained) = waited(runtime, handle, within);
    match (joined, drained) {
        (Err(_), Drained::Abandoned) => log::warn!(
            "abandoned quote for ticket {} after {HALT_DRAIN:?}",
            ticket.0
        ),
        (Err(_), Drained::Clear) => log::warn!(
            "quote for ticket {} ended without result while stopping",
            ticket.0
        ),
        (
            Ok(QuoteOutput::Bolt11SendAll {
                result: Err(Bolt11SendAllError::Refused(PayError::FailStopped { stop, .. })),
                ..
            }),
            _,
        ) => {
            let _ = fail_stop.publish(BoundedFailStop::from_stop(&stop));
            log::warn!(
                "bolt11 send-all for ticket {} hit fail-stop while stopping",
                ticket.0
            );
        }
        (
            Ok(QuoteOutput::BumpRead {
                read: (read, stop), ..
            }),
            _,
        ) => {
            if matches!(read, Err(RawOnchainReadError::FailStopped)) || stop.is_some() {
                let _ = onchain_stop_cause(fail_stop, stop);
                log::warn!(
                    "bump read for ticket {} hit fail-stop while stopping",
                    ticket.0
                );
            } else if read.is_err() {
                log::warn!("bump read for ticket {} failed while stopping", ticket.0);
            } else {
                log::info!("bump read for ticket {} finished while stopping", ticket.0);
            }
        }
        (Ok(QuoteOutput::Lightning(Err(RoutingFeeError::FailStopped { stop, .. }))), _) => {
            let _ = fail_stop.publish(BoundedFailStop::from_stop(&stop));
            log::warn!("quote for ticket {} hit fail-stop while stopping", ticket.0);
        }
        (
            Ok(
                QuoteOutput::OnchainCustom {
                    result: Err(reason),
                    ..
                }
                | QuoteOutput::OnchainTiers(Err(reason)),
            ),
            _,
        ) => {
            let _ = note_drain_preflight_err(&reason, ticket, fail_stop);
        }
        (Ok(_), _) => log::info!("quote for ticket {} finished while stopping", ticket.0),
    }
    drained
}

/// Returns only once the follower has dropped its wallet, which `Wallet::stop` needs unshared.
fn unfollow<T, R>(runtime: &Runtime, follow: Option<T>, handle: impl FnOnce(T) -> JoinHandle<R>) {
    if let Some(follow) = follow {
        let handle = handle(follow);
        handle.abort();
        let _ = runtime.block_on(handle);
    }
}

/// Leaves `slot` filled when cancelled mid-flight so `stop_wallet` still joins it before unwrap.
pub(crate) fn unfollow_or_fail_stop<T, R>(
    runtime: &Runtime,
    slot: &mut Option<T>,
    handle: impl FnOnce(&mut T) -> &mut JoinHandle<R>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    let Some(following) = slot.as_mut() else {
        return Ok(());
    };
    let handle = handle(following);
    handle.abort();
    if let Err(Stopped { cause, finished }) = block_on_or_fail_stop(runtime, fail_stop, handle) {
        if finished.is_some() {
            *slot = None;
        }
        Err(cause)
    } else {
        *slot = None;
        Ok(())
    }
}

fn status_or_fail_stop(
    runtime: &Runtime,
    wallet: &Wallet,
    fail_stop: &FailStopCell,
) -> Result<Result<WalletStatus, StatusError>, FailStopReason> {
    block_on_or_fail_stop(runtime, fail_stop, wallet.status()).map_err(
        |Stopped { cause, finished }| {
            if let Some(Err(error)) = finished {
                log::warn!("halting on the fail-stop, not on: {}", chain(&error));
            }
            cause
        },
    )
}

fn stop_outcome(error: &StopError) -> Drained {
    if error.is_quiescent() {
        Drained::Clear
    } else {
        Drained::Abandoned
    }
}

// Kept out of `stop_wallet`, which would hold the stop's future on its frame (`just frames`).
#[inline(never)]
fn stop_unshared(runtime: &Runtime, wallet: Arc<Wallet>, fail_stop: &FailStopCell) -> Drained {
    match Arc::try_unwrap(wallet) {
        Ok(wallet) => match runtime.block_on(wallet.stop()) {
            Ok(()) => Drained::Clear,
            Err(error) => {
                // `Wallet::shut_down` maps a fail-stop to `NotRunning` after awaiting
                // `wait_fail_stop_done` (`tender-node` `src/lib.rs`).
                if matches!(
                    error,
                    StopError::Node {
                        source: NodeError::FailStopped | NodeError::NotRunning,
                        ..
                    }
                ) {
                    let _ = fail_stop.observe(None);
                }
                log_stop_error(&error);
                stop_outcome(&error)
            }
        },
        Err(wallet) => {
            log::warn!(
                "dropping Tender wallet with {} references remaining; shutdown runs in background",
                Arc::strong_count(&wallet)
            );
            drop(wallet);
            Drained::Abandoned
        }
    }
}

/// Stops `lnurl` and `sweep_reconcile`, drains receive, send, parse, the page read and the fee
/// estimate within one shared deadline, then stops the rest (spec 00).
fn stop_wallet(
    runtime: &Runtime,
    WalletTasks {
        activity,
        estimate,
        follow,
        follow_send,
        lnurl,
        parse,
        reader,
        receive,
        send,
        slot,
        sweep_reconcile,
        waker,
    }: WalletTasks,
    wallet: Arc<Wallet>,
    fail_stop: &FailStopCell,
) -> Drained {
    match lnurl {
        Some(LnurlTask::PayPrepare { handle, .. }) => {
            unfollow(runtime, Some(handle), |handle| handle);
        }
        Some(LnurlTask::PayResolve { handle, .. }) => {
            unfollow(runtime, Some(handle), |handle| handle);
        }
        Some(LnurlTask::Resolve { handle, .. }) => {
            unfollow(runtime, Some(handle), |handle| handle);
        }
        Some(LnurlTask::SweepPrepare { handle, .. }) => {
            unfollow(runtime, Some(handle), |handle| handle);
        }
        None => {}
    }
    unfollow(runtime, sweep_reconcile, |handle| handle);
    let deadline = Instant::now() + HALT_DRAIN;
    let receive_drained = drain_receive(
        runtime,
        receive,
        deadline.saturating_duration_since(Instant::now()),
    );
    let send_drained = drain_send(
        runtime,
        send,
        deadline.saturating_duration_since(Instant::now()),
        fail_stop,
    );
    let parse_drained = drain_parse(
        runtime,
        parse,
        deadline.saturating_duration_since(Instant::now()),
        fail_stop,
    );
    let activity_drained = drain_activity(
        runtime,
        activity,
        deadline.saturating_duration_since(Instant::now()),
    );
    let estimate_drained = drain_estimate(
        runtime,
        estimate,
        deadline.saturating_duration_since(Instant::now()),
        fail_stop,
    );
    let abandoned = [
        receive_drained,
        send_drained,
        parse_drained,
        activity_drained,
        estimate_drained,
    ]
    .contains(&Drained::Abandoned);
    let drained = if abandoned {
        Drained::Abandoned
    } else {
        Drained::Clear
    };
    unfollow(runtime, follow, |following| following.handle);
    unfollow(runtime, follow_send, |following| following.handle);
    reader.abort();
    waker.abort();
    let _ = runtime.block_on(reader);
    let _ = runtime.block_on(waker);
    if let Some(Err(error)) = slot.take() {
        log::warn!(
            "reading the balance from VSS as the node stops: {}",
            chain(&error)
        );
    }
    let stopped = stop_unshared(runtime, wallet, fail_stop);
    if drained == Drained::Abandoned || stopped == Drained::Abandoned {
        Drained::Abandoned
    } else {
        Drained::Clear
    }
}

/// Logs each part of `StopError` through `chain`, bypassing Tender's unbounded `Display`
/// formatter (`loop_ended_on`).
#[inline(never)]
fn log_stop_error(error: &StopError) {
    match error {
        StopError::DetachedTasksTimedOut {
            remaining,
            unhandled,
            waited,
        } => {
            log::warn!(
                "Tender wallet stopped, but {remaining} of its write tasks still ran after \
                 {waited:?}"
            );
            if let Some(unhandled) = unhandled {
                log::warn!("its event loop had failed: {}", chain(&**unhandled));
            }
        }
        StopError::Events(unhandled) => log::warn!(
            "Tender wallet stopped, but its event loop had failed: {}",
            chain(&**unhandled)
        ),
        StopError::Node {
            quiescent,
            source,
            unhandled,
        } => {
            let suffix = if *quiescent { "" } else { " (not quiescent)" };
            match unhandled {
                None => log::warn!("stopping Tender wallet{suffix}: {}", chain(source)),
                Some(unhandled) => log::warn!(
                    "stopping Tender wallet{suffix}: {} (event loop ended on: {})",
                    chain(source),
                    chain(&**unhandled)
                ),
            }
        }
        StopError::NotQuiescent { unhandled } => match unhandled {
            None => log::warn!(
                "Tender wallet stopped, but its background tasks did not all finish cleanly"
            ),
            Some(unhandled) => log::warn!(
                "Tender wallet stopped, but its background tasks did not all finish cleanly \
                 (event loop ended on: {})",
                chain(&**unhandled)
            ),
        },
        StopError::Shutdown { source, unhandled } => match unhandled {
            None => log::warn!(
                "stopping Tender wallet (runtime shut down): {}",
                chain(source)
            ),
            Some(unhandled) => log::warn!(
                "stopping Tender wallet (runtime shut down): {} (event loop ended on: {})",
                chain(source),
                chain(&**unhandled)
            ),
        },
    }
}

/// Halts on `error` before the stop, so the halt shows while the wallet stops (spec 00, Failure
/// Modes).
fn stop<E: std::error::Error>(
    runtime: &Runtime,
    tasks: WalletTasks,
    wallet: Arc<Wallet>,
    error: Error<E>,
    fail_stop: &FailStopCell,
    halting: impl FnOnce(Error<E>),
) -> (Reported, Drained) {
    let stopped = reported(halting, error);
    let drained = stop_wallet(runtime, tasks, wallet, fail_stop);
    (stopped, drained)
}

const fn is_fail_stop_error<E: std::error::Error>(error: &Error<E>) -> bool {
    matches!(error, Error::FailStopped(_) | Error::FailStoppedUnrecorded)
}

/// The error to halt on for `reason`, a fail-stop first, logging the reason it replaced.
fn halt_error<E: std::error::Error>(
    reason: Stop,
    fail_stop: &FailStopCell,
    store_id: &VssStoreId,
    vss_url: &VssUrl,
) -> Error<E> {
    let error = |reason| match reason {
        StopReason::EventsEnded(source) => Error::EventsEnded(source),
        StopReason::FailStopped(FailStopReason::Recorded(source)) => Error::FailStopped(source),
        StopReason::FailStopped(FailStopReason::Unrecorded) => fail_stop
            .get()
            .map_or(Error::FailStoppedUnrecorded, Error::FailStopped),
        StopReason::Halted => Error::Halted,
        StopReason::InitialBalanceFailed(source) => Error::InitialBalance {
            source,
            store_id: store_id.clone(),
            vss_url: vss_url.clone(),
        },
        StopReason::StatusFailed(source) => Error::Status(source),
    };
    let (reason, replaced) = reason.outranked_by(fail_stop.check());
    if let Some(replaced) = replaced {
        log::warn!(
            "halting on the fail-stop, not on: {}",
            chain(&error(replaced))
        );
    }
    error(reason)
}

/// Proof that the node's error went to `halting`: only [`reported`] makes one.
#[derive(Debug)]
pub struct Reported(());

fn reported<E: std::error::Error>(halting: impl FnOnce(Error<E>), error: Error<E>) -> Reported {
    halting(error);
    Reported(())
}

/// Leaves what outlasts [`RUNTIME_DROP`] running, so no halt waits on it (spec 00, Failure modes).
fn drop_runtime(runtime: Runtime) {
    let dropping = Instant::now();
    runtime.shutdown_timeout(RUNTIME_DROP);
    if dropping.elapsed() >= RUNTIME_DROP {
        log::warn!("work still ran on the node's runtime after {RUNTIME_DROP:?}, left running");
    }
}

fn wait_for_initial_balance(
    wallet: &Wallet,
    reader: &BalanceReader,
    halted: &impl Fn() -> bool,
    fail_stop: &FailStopCell,
) -> Result<AwaitingStart, Stop> {
    let state = AwaitingInitial::new();
    loop {
        if let Some(cause) = fail_stop.check() {
            return Err(state.on_fail_stopped(cause));
        }
        if let Some(ended) = wallet.events_ended() {
            return Err(state.on_events_ended(ended));
        }
        if halted() {
            if let Some(cause) = fail_stop.check() {
                return Err(state.on_fail_stopped(cause));
            }
            return Err(state.on_halted());
        }
        if let Some(read) = reader.wait_initial(POLL) {
            return state.on_initial_balance(read);
        }
    }
}

fn finish_start(
    runtime: &Runtime,
    wallet: &Wallet,
    starting: AwaitingStart,
    started: impl FnOnce() -> bool,
    fail_stop: &FailStopCell,
) -> Result<(Running, tender_fw_ui::Readings, WalletStatus), Stop> {
    if let Some(cause) = fail_stop.check() {
        return Err(starting.on_fail_stopped(cause));
    }
    let status = match status_or_fail_stop(runtime, wallet, fail_stop) {
        Err(cause) => return Err(starting.on_fail_stopped(cause)),
        Ok(Err(error)) => return Err(starting.on_status_failed(error)),
        Ok(Ok(status)) => status,
    };
    if let Some(ended) = wallet.events_ended() {
        return Err(starting.on_events_ended(ended));
    }
    let accepted = started();
    if !accepted && let Some(cause) = fail_stop.check() {
        return Err(starting.on_fail_stopped(cause));
    }
    starting
        .on_started(accepted, status_sample(&status, false))
        .map(|(running, initial)| (running, initial, status))
}

#[inline(never)]
fn stop_for_update(
    runtime: &Runtime,
    tasks: WalletTasks,
    wallet: Arc<Wallet>,
    fail_stop: &FailStopCell,
) -> Drained {
    log::info!("stopping the node for the updater");
    let drained = stop_wallet(runtime, tasks, wallet, fail_stop);
    if let Some(cause) = fail_stop.get() {
        log::warn!(
            "fail-stop recorded before or during update stop: {}",
            chain(&cause)
        );
    }
    drained
}

#[inline(never)]
fn log_raced_halt<E: std::error::Error>(error: &Error<E>) {
    log::warn!(
        "node halted while stopping for the updater: {}",
        chain(error)
    );
}

/// Stops the wallet cleanly if `halted` becomes true while waiting for the first balance,
/// `started` returns false once it arrives, or `update_stop` is set while running. Halts hand
/// their error to `halting` first; an update stop and a start timeout skip `halting`.
// Kept out of `run::{closure#0}` so its frame stays under `node::run`'s allowlist entry (`just frames`).
#[inline(never)]
pub fn run<R, U, S, H, E>(
    ready: Ready,
    host: &R,
    ui: &U,
    asks: &Asks<NodeAsk>,
    update_stop: &AtomicBool,
    offline_flag: &AtomicBool,
    Hooks {
        fail_stop,
        halted,
        halting,
        started,
        sweep,
    }: Hooks<S, H, E>,
) -> RunEnd
where
    R: RuntimeHost,
    U: UiBridge,
    S: FnOnce() -> bool,
    H: Fn() -> bool,
    E: FnOnce(Error<R::Error>),
{
    let (node_started, runtime) = match prepare(host) {
        Ok(prepared) => prepared,
        Err(error) => return RunEnd::Halted(reported(halting, error)),
    };
    fail_stop.set_loop_wake(asks.waker());
    let network = ready.provision.network;
    let (ended, drained, fail_stopped) = 'run: {
        let (wallet, store_id, vss_url) = match start(host, &runtime, ready, &fail_stop) {
            Ok(begun) => begun,
            Err(error) => {
                // A timed-out start keeps running on a blocking thread, which needs the runtime's timers.
                let drained = match error {
                    Error::StartTimeout { .. } => Drained::Abandoned,
                    _ => Drained::Clear,
                };
                let error = start_error(error, &fail_stop);
                let fail_stopped = is_fail_stop_error(&error);
                if matches!(error, Error::StartTimeout { .. }) {
                    break 'run (RunEnd::StartTimedOut, drained, fail_stopped);
                }
                break 'run (
                    RunEnd::Halted(reported(halting, error)),
                    drained,
                    fail_stopped,
                );
            }
        };
        let wallet = Arc::new(wallet);
        // Kept out of `start`, which is near its frame limit (`just frames`).
        warn_of_locks(&runtime, &wallet, &fail_stop);
        let subscription = wallet.subscribe();
        let sweep_signals = Arc::new(Mutex::new(SweepSignals::default()));
        let (reader, mut tasks) = BalanceReader::spawn(
            &runtime,
            Arc::clone(&wallet),
            subscription,
            asks.waker(),
            Arc::clone(&sweep_signals),
        );
        let starting = match wait_for_initial_balance(&wallet, &reader, &halted, &fail_stop) {
            Ok(starting) => starting,
            Err(reason) => {
                let error = halt_error(reason, &fail_stop, &store_id, &vss_url);
                let fail_stopped = is_fail_stop_error(&error);
                let (stopped, drained) = stop(&runtime, tasks, wallet, error, &fail_stop, halting);
                break 'run (RunEnd::Halted(stopped), drained, fail_stopped);
            }
        };
        let (running, initial, initial_status) =
            match finish_start(&runtime, &wallet, starting, started, &fail_stop) {
                Ok(started) => started,
                Err(reason) => {
                    let error = halt_error(reason, &fail_stop, &store_id, &vss_url);
                    let fail_stopped = is_fail_stop_error(&error);
                    let (stopped, drained) =
                        stop(&runtime, tasks, wallet, error, &fail_stop, halting);
                    break 'run (RunEnd::Halted(stopped), drained, fail_stopped);
                }
            };

        node_started.set();
        host.share_core_with_idle();
        ui.report(Report::Running(initial));
        log_status(host, &wallet, &initial_status, &running);
        let loop_end = serve_loop(
            host,
            &runtime,
            &wallet,
            &reader,
            &mut tasks,
            running,
            Some(initial_status),
            ui,
            asks,
            &fail_stop,
            update_stop,
            offline_flag,
            network,
            sweep,
            sweep_signals,
        );
        finish_run(
            loop_end,
            &runtime,
            tasks,
            wallet,
            &fail_stop,
            update_stop,
            &store_id,
            &vss_url,
            halting,
        )
    };
    // Detached shutdown or drained work may still poll timers (tokio 1.54.1
    // `src/runtime/time/entry.rs:534-538`).
    if leak_runtime(
        fail_stop.is_set() || fail_stopped,
        matches!(ended, RunEnd::Stopped),
        drained == Drained::Abandoned,
    ) {
        core::mem::forget(runtime);
    } else {
        drop_runtime(runtime);
    }
    ended
}

fn prepare<R: RuntimeHost>(host: &R) -> Result<(NodeStarted, Runtime), Error<R::Error>> {
    // Never unregistered: leftover work on a leaked runtime may use it (spec 00, External evidence).
    core::mem::forget(host.mount_eventfs(EVENTFDS).map_err(Error::Eventfd)?);
    host.spawn_threads_in_psram(c"tokio")
        .map_err(Error::StackConfig)?;
    let node_started = NodeStarted::default();
    let lower = node_started.on_unpark(host.clone());
    let unparked = host.clone();
    let stopped = host.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKERS)
        .max_blocking_threads(BLOCKING_THREADS)
        .thread_stack_size(R::WORKER_STACK)
        .on_thread_start(node_started.on_start(host.clone()))
        .on_thread_unpark(move || {
            lower();
            unparked.on_worker_unpark();
        })
        // Runs on the exiting thread, so its figure outlives it.
        .on_thread_stop(move || stopped.on_worker_stop())
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    host.spawn_threads_in_psram(c"node")
        .map_err(Error::StackConfig)?;
    Ok((node_started, runtime))
}

/// A start that fails after the node fail-stopped halts on the fail-stop, logging the start's error.
fn start_error<E: std::error::Error>(error: Error<E>, fail_stop: &FailStopCell) -> Error<E> {
    match (fail_stop.check(), error) {
        (None, error)
        | (Some(_), error @ Error::FailStopped(_))
        | (Some(FailStopReason::Unrecorded), error @ Error::FailStoppedUnrecorded) => error,
        (Some(FailStopReason::Recorded(cause)), Error::FailStoppedUnrecorded) => {
            Error::FailStopped(cause)
        }
        (Some(cause), replaced) => {
            log::warn!("halting on the fail-stop, not on: {}", chain(&replaced));
            cause.into_error()
        }
    }
}

type Launch<'a, E> = Pin<Box<dyn Future<Output = Result<Box<Wallet>, Box<Error<E>>>> + 'a>>;

// Kept out of `launch`, which would hold the config and the start's future on its frame
// (`just frames`).
#[inline(never)]
fn start_on_vss<'a, R: RuntimeHost>(
    host: R,
    runtime: &Runtime,
    settings: &'a Settings,
    mnemonic: Mnemonic,
    vss_url: &VssUrl,
    Claim {
        lease: Lease { cell, device_id },
        start_mode,
    }: Claim,
    fail_stop: impl Fn(&FailStop) + Send + Sync + 'static,
) -> Pin<Box<dyn Future<Output = Result<Wallet, StartError>> + 'a>> {
    let vss = VssConfig {
        url: vss_url.clone(),
        headers: HashMap::new(),
        lease_policy: LeasePolicy::DeviceId(device_id),
        start_mode,
        freshness: Some((cell, FreshnessStartMode::Normal)),
        max_response_body_size: Some(MAX_VSS_RESPONSE),
    };
    Box::pin(Wallet::start_with_vss(
        settings,
        mnemonic,
        vss,
        runtime.handle().clone(),
        fail_stop,
        Arc::new(move |lost: VssLeaseLost| host.on_lease_lost(lost)),
    ))
}

/// Starts the node on the VSS store.
// Boxed as `dyn`, output included, to keep its poll and size out of callers' frames (`just frames`).
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "the start's inputs, the platform and the fail-stop cell"
)]
fn launch<'a, R: RuntimeHost>(
    host: R,
    runtime: &'a Runtime,
    settings: &'a Settings,
    mnemonic: Mnemonic,
    claim: Claim,
    store_id: &'a VssStoreId,
    vss_url: &'a VssUrl,
    fail_stop: &FailStopCell,
) -> Launch<'a, R::Error> {
    let start = start_on_vss(
        host,
        runtime,
        settings,
        mnemonic,
        vss_url,
        claim,
        fail_stop.handler(),
    );
    Box::pin(async move {
        start.await.map(Box::new).map_err(|source| {
            Box::new(Error::Start {
                source,
                store_id: store_id.clone(),
                vss_url: vss_url.clone(),
            })
        })
    })
}

// Kept out of `start` so `start` stays under its 2048 B frame limit (`just frames`).
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "the start's inputs, the platform and the fail-stop cell"
)]
fn start_wallet<R: RuntimeHost>(
    host: &R,
    runtime: &Runtime,
    settings: &Settings,
    mnemonic: Mnemonic,
    claim: Claim,
    store_id: &VssStoreId,
    vss_url: &VssUrl,
    fail_stop: &FailStopCell,
) -> Result<Wallet, Error<R::Error>> {
    let launched = launch(
        host.clone(),
        runtime,
        settings,
        mnemonic,
        claim,
        store_id,
        vss_url,
        fail_stop,
    );
    let started = Box::pin(async { tokio::time::timeout(START_TIMEOUT, launched).await });
    match block_on_or_fail_stop(runtime, fail_stop, started) {
        Err(Stopped { cause, finished }) => {
            match finished {
                None => log::warn!(
                    "abandoned starting the node on VSS store {store_id} at {vss_url} after a \
                     fail-stop"
                ),
                Some(Err(elapsed)) => log::warn!(
                    "starting the node on VSS store {store_id} at {vss_url} timed out ({elapsed}) \
                     alongside a fail-stop"
                ),
                Some(Ok(Err(replaced))) => {
                    log::warn!(
                        "halting on the fail-stop, not on: {}",
                        chain(replaced.as_ref())
                    );
                }
                Some(Ok(Ok(_))) => log::warn!(
                    "the node finished starting on VSS store {store_id} at {vss_url} alongside a \
                     fail-stop; dropping the wallet"
                ),
            }
            Err(cause.into_error())
        }
        Ok(Err(elapsed)) => {
            log::warn!(
                "abandoned starting the node on VSS store {store_id} at {vss_url}: {elapsed}"
            );
            Err(Error::StartTimeout {
                after: START_TIMEOUT,
                store_id: store_id.clone(),
                vss_url: vss_url.clone(),
            })
        }
        Ok(Ok(Err(error))) => {
            if matches!(
                *error,
                Error::Start {
                    source: StartError::Start {
                        source: NodeError::FailStopped,
                        ..
                    },
                    ..
                }
            ) {
                return Err(fail_stop.observe(None).into_error());
            }
            Err(*error)
        }
        Ok(Ok(Ok(wallet))) => Ok(*wallet),
    }
}

// Kept out of `run` so `run` stays under its frame limit (`just frames`).
#[inline(never)]
fn start<R: RuntimeHost>(
    host: &R,
    runtime: &Runtime,
    Ready {
        provision:
            Provision {
                lease,
                mnemonic,
                network: _,
                settings,
                store_id,
                vss_url,
            },
        start_mode,
    }: Ready,
    fail_stop: &FailStopCell,
) -> Result<(Wallet, VssStoreId, VssUrl), Error<R::Error>> {
    let claim = Claim { lease, start_mode };
    let wallet = start_wallet(
        host, runtime, &settings, mnemonic, claim, &store_id, &vss_url, fail_stop,
    )?;
    log::info!(
        "node {} started through Tender, store {store_id} in VSS at {vss_url}, \
         chain from Esplora at {}, graph from RGS at {}, LSP {}",
        wallet.node_id(),
        settings.esplora_url,
        settings.rgs_url,
        settings.lsp,
    );
    Ok((wallet, store_id, vss_url))
}

/// Warns of a lock record rebuilt at this start, and of coins held since this or an earlier one
/// (spec 00, Failure modes).
fn warn_of_locks(runtime: &Runtime, wallet: &Wallet, fail_stop: &FailStopCell) {
    let report = match block_on_or_fail_stop(runtime, fail_stop, wallet.lock_report()) {
        Err(Stopped { finished: None, .. }) => return,
        Err(Stopped {
            finished: Some(report),
            ..
        })
        | Ok(report) => report,
    };
    let warning = match report {
        Err(error) => Some(chain(&error)),
        Ok(report) => lock_warning(
            report.rebuilt.as_ref(),
            report.held.len(),
            tender_fw_ui::Sats(report.held_total().0),
        ),
    };
    if let Some(warning) = warning {
        log::warn!("{warning}");
    }
}

fn next_status(
    runtime: &Runtime,
    wallet: &Wallet,
    initial: &mut Option<WalletStatus>,
    fail_stop: &FailStopCell,
) -> Result<Result<WalletStatus, StatusError>, FailStopReason> {
    match initial.take() {
        Some(status) => Ok(Ok(status)),
        None => status_or_fail_stop(runtime, wallet, fail_stop),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps serve_loop termination to node shutdown and halt reporting"
)]
#[inline(never)]
fn finish_run<E, F>(
    loop_end: LoopEnd,
    runtime: &Runtime,
    tasks: WalletTasks,
    wallet: Arc<Wallet>,
    fail_stop: &FailStopCell,
    update_stop: &AtomicBool,
    store_id: &VssStoreId,
    vss_url: &VssUrl,
    halting: F,
) -> (RunEnd, Drained, bool)
where
    E: std::error::Error + 'static,
    F: FnOnce(Error<E>),
{
    match loop_end {
        LoopEnd::Halt(reason) => {
            let error = halt_error(reason, fail_stop, store_id, vss_url);
            if update_stop.load(Ordering::Acquire) {
                log_raced_halt(&error);
                let drained = stop_for_update(runtime, tasks, wallet, fail_stop);
                (RunEnd::Stopped, drained, false)
            } else {
                let fail_stopped = is_fail_stop_error(&error);
                let (stopped, drained) = stop(runtime, tasks, wallet, error, fail_stop, halting);
                (RunEnd::Halted(stopped), drained, fail_stopped)
            }
        }
        LoopEnd::Update => {
            let drained = stop_for_update(runtime, tasks, wallet, fail_stop);
            (RunEnd::Stopped, drained, false)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the loop's state and inputs from `run`, each one it polls, checks, answers or notes through"
)]
#[expect(
    clippy::too_many_lines,
    reason = "single-threaded node event loop polling tasks, balance, sweeper, and UI asks in strict order"
)]
fn serve_loop<R: RuntimeHost, U: UiBridge>(
    host: &R,
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    reader: &BalanceReader,
    tasks: &mut WalletTasks,
    mut running: Running,
    mut initial_status: Option<WalletStatus>,
    ui: &U,
    asks: &Asks<NodeAsk>,
    fail_stop: &FailStopCell,
    update_stop: &AtomicBool,
    offline_flag: &AtomicBool,
    network: tender_fw_config::Network,
    sweep: SweepInput,
    sweep_signals: Arc<Mutex<SweepSignals>>,
) -> LoopEnd {
    let running_since = Instant::now();
    let mut clock = RunningClock::since(running_since);
    let mut outbox = Outbox::default();
    let mut activity = ActivityLoop::default();
    let mut send_loop = Box::new(SendLoop::default());
    let mut sweep_rt = SweepRuntime::new(sweep, sweep_signals);
    let waker = asks.waker();
    loop {
        if update_stop.load(Ordering::Acquire) {
            return LoopEnd::Update;
        }
        if let Some(cause) = fail_stop.check() {
            return LoopEnd::Halt(running.on_fail_stopped(cause));
        }
        // Before the follower, so one started here is looked at, and its end wakes, this round.
        if let Err(cause) = finish_receive(
            runtime,
            wallet,
            tasks,
            &mut outbox,
            &waker,
            fail_stop,
            network,
        ) {
            return LoopEnd::Halt(running.on_fail_stopped(cause));
        }
        if let Some((following, joined)) =
            take_ended(&mut tasks.follow, |following| &mut following.handle, &waker)
        {
            let answer = end(following.ticket, following.payment_hash, joined);
            offer(&mut outbox, following.ticket, answer);
        }
        if let Err(halt) = poll_send_tasks(
            host,
            runtime,
            wallet,
            tasks,
            &mut send_loop,
            &mut sweep_rt,
            running_since.elapsed(),
            ui,
            &waker,
            fail_stop,
            network,
        ) {
            return LoopEnd::Halt(match halt {
                FollowHalt::EventsEnded(ended) => running.on_events_ended(ended),
                FollowHalt::FailStopped(cause) => running.on_fail_stopped(cause),
            });
        }
        if let Err(cause) = flush_unless_fail_stopped(&mut outbox, ui, fail_stop) {
            return LoopEnd::Halt(running.on_fail_stopped(cause));
        }
        // After the send's outbox, so `Sent` crosses before an advisory page.
        if let Err(cause) =
            finish_activity(runtime, wallet, tasks, &mut activity, ui, &waker, fail_stop)
        {
            return LoopEnd::Halt(running.on_fail_stopped(cause));
        }
        if let Some(ended) = wallet.events_ended() {
            return LoopEnd::Halt(running.on_events_ended(ended));
        }
        let status = match next_status(runtime, wallet, &mut initial_status, fail_stop) {
            Err(cause) => {
                return LoopEnd::Halt(running.on_fail_stopped(cause));
            }
            Ok(Err(error)) => return LoopEnd::Halt(running.on_status_failed(error)),
            Ok(Ok(status)) => status,
        };
        tick_balance(host, wallet, reader, &mut running, ui, &status, &mut clock);
        note_offline(offline_flag, &status, &running, running_since);
        let balance = running.last_balance();
        let blocked = balance_blocks_sweep(&balance)
            || tasks.lnurl.is_some()
            || tasks.send.is_some()
            || tasks.parse.is_some()
            || tasks.follow_send.is_some();
        if let Err(error) = sweep_rt.tick(
            running_since.elapsed(),
            runtime,
            wallet,
            &mut tasks.lnurl,
            &mut tasks.sweep_reconcile,
            &waker,
            SweepLoopSnapshot {
                blocked,
                following_send: tasks.follow_send.is_some(),
                lsp_connected: status.lsp_connected,
                spendable_msat: balance.spendable.0,
            },
        ) {
            let cause = fail_stop_cause(fail_stop, Some(&error));
            return LoopEnd::Halt(running.on_fail_stopped(cause));
        }
        let ask = asks.next(POLL);
        if update_stop.load(Ordering::Acquire) {
            if let Some(ask) = ask {
                log::info!(
                    "dropping {} ask; node is stopping for the updater",
                    ask.name()
                );
            }
            return LoopEnd::Update;
        }
        if let Some(ask) = ask
            && let Err(cause) = handle_ask(
                host,
                runtime,
                wallet,
                tasks,
                &mut outbox,
                &mut activity,
                &mut send_loop,
                &mut sweep_rt,
                running_since.elapsed(),
                ui,
                fail_stop,
                ask,
                network,
            )
        {
            return LoopEnd::Halt(running.on_fail_stopped(cause));
        }
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "polls and dispatches all single-flight LNURL task completions"
)]
fn poll_and_handle_lnurl<U: UiBridge>(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    ui: &U,
    waker: &Waker,
    fail_stop: &FailStopCell,
    network: tender_fw_config::Network,
) -> Result<(), FailStopReason> {
    let can_send = tasks.parse.is_none() && tasks.send.is_none();
    match sweep_rt.poll_lnurl(runtime, now, &mut tasks.lnurl, waker, can_send, fail_stop)? {
        LnurlPoll::Admit((generation, prepared)) => {
            tasks.send = Some(spawn_sweep_send(runtime, wallet, generation, *prepared));
        }
        LnurlPoll::None => {}
        LnurlPoll::PayPrepared {
            parse_ticket,
            result,
            ticket,
        } => {
            finish_pay_prepare(
                send_loop,
                sweep_rt,
                now,
                parse_ticket,
                ticket,
                result,
                fail_stop,
            )?;
        }
        LnurlPoll::PayResolved { result, ticket } => {
            finish_pay_resolve(
                send_loop, sweep_rt, now, ui, ticket, result, fail_stop, network,
            )?;
        }
        LnurlPoll::Resolved { answer, ticket } => {
            offer_send(&mut send_loop.estimates, ticket, answer);
        }
    }
    Ok(())
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "the platform, the loop's task slots, send and sweep state, UI and fail-stop cell"
)]
fn poll_send_tasks<R: RuntimeHost, U: UiBridge>(
    host: &R,
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    ui: &U,
    waker: &Waker,
    fail_stop: &FailStopCell,
    network: tender_fw_config::Network,
) -> Result<(), FollowHalt> {
    poll_and_handle_lnurl(
        runtime, wallet, tasks, send_loop, sweep_rt, now, ui, waker, fail_stop, network,
    )
    .map_err(FollowHalt::FailStopped)?;
    let spawned_lnurl = finish_parse(
        host, runtime, wallet, tasks, send_loop, sweep_rt, now, ui, waker, fail_stop, network,
    )
    .map_err(FollowHalt::FailStopped)?;
    // Register the waker on a newly spawned `PayResolve` immediately instead of stalling 1 s.
    if spawned_lnurl {
        poll_and_handle_lnurl(
            runtime, wallet, tasks, send_loop, sweep_rt, now, ui, waker, fail_stop, network,
        )
        .map_err(FollowHalt::FailStopped)?;
    }
    finish_estimate(runtime, wallet, tasks, send_loop, waker, fail_stop)
        .map_err(FollowHalt::FailStopped)?;
    // Before `follow_send`, so a follower spawned here registers its waker on this round.
    finish_send(
        runtime, wallet, tasks, send_loop, sweep_rt, now, waker, fail_stop,
    )
    .map_err(FollowHalt::FailStopped)?;
    finish_follow_send(wallet, tasks, send_loop, sweep_rt, now, waker, fail_stop)?;
    for outbox in [&mut send_loop.outbox, &mut send_loop.estimates] {
        flush_unless_fail_stopped(outbox, ui, fail_stop).map_err(FollowHalt::FailStopped)?;
    }
    Ok(())
}

/// Sends the outbox's head, or drops all it holds once the node has fail-stopped.
fn flush_unless_fail_stopped<U: UiBridge>(
    outbox: &mut Outbox<Answer>,
    ui: &U,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    outbox.flush_unless_halted(
        || fail_stop.check(),
        |answer| Sent::from(ui.answer(answer.clone())),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "dispatches one UI ask across the loop's task slots, outboxes, and fail-stop cell"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one arm per NodeAsk forwarded from main"
)]
#[inline(never)]
fn handle_ask<R: RuntimeHost, U: UiBridge>(
    host: &R,
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    outbox: &mut Outbox<Answer>,
    activity: &mut ActivityLoop,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    ui: &U,
    fail_stop: &FailStopCell,
    ask: NodeAsk,
    network: tender_fw_config::Network,
) -> Result<(), FailStopReason> {
    match ask {
        NodeAsk::Activity { cursor, ticket } => {
            ask_activity(runtime, wallet, tasks, activity, fail_stop, cursor, ticket)?;
        }
        NodeAsk::Address => {
            if let Some(cause) = fail_stop.check() {
                return Err(cause);
            }
            let address = address(runtime, wallet, fail_stop, network)?;
            if let Some(cause) = fail_stop.check() {
                if let Err(error) = address {
                    log::warn!("halting on the fail-stop, not on: {}", chain(&error));
                }
                return Err(cause);
            }
            if let Err(error) = ui.answer(Answer::Address(address)) {
                log::warn!("answering the UI: {error}");
            }
        }
        NodeAsk::BumpOnchain {
            fee_rate,
            id,
            ticket,
        } => {
            sweep_rt.abort_prepare(runtime, now, &mut tasks.lnurl, fail_stop)?;
            ask_bump_onchain(
                runtime, wallet, tasks, send_loop, sweep_rt, fail_stop, fee_rate, id, ticket,
            )?;
        }
        NodeAsk::EstimateFee {
            max_fee,
            parse_ticket,
            target,
            ticket,
        } => {
            let request = PendingEstimate::Lightning {
                max_fee,
                parse_ticket,
                target,
                ticket,
            };
            ask_estimate(runtime, wallet, tasks, send_loop, fail_stop, request)?;
        }
        NodeAsk::Invoice { ticket, amount } => {
            if let Some(cause) = fail_stop.check() {
                return Err(cause);
            }
            outbox.supersede(ticket);
            if tasks.receive.is_some() {
                let answer = Answer::Invoice {
                    ticket,
                    invoice: Err(NoInvoice::Busy),
                };
                if let Err(error) = ui.answer(answer) {
                    log::warn!("answering the UI: {error}");
                }
            } else {
                tasks.receive = Some(receive(runtime, wallet, ticket, amount));
            }
        }
        NodeAsk::ParseInvoice { raw, ticket } => {
            sweep_rt.abort_prepare(runtime, now, &mut tasks.lnurl, fail_stop)?;
            ask_parse(
                runtime, wallet, tasks, send_loop, sweep_rt, ui, fail_stop, ticket, &raw,
            )?;
        }
        NodeAsk::PreflightOnchainCustom {
            amount,
            duplicate,
            parse_ticket,
            rate,
            ticket,
        } => {
            let request = PendingEstimate::OnchainCustom {
                amount,
                duplicate,
                parse_ticket,
                rate,
                ticket,
            };
            ask_estimate(runtime, wallet, tasks, send_loop, fail_stop, request)?;
        }
        NodeAsk::PreflightOnchainTiers {
            amount,
            duplicate,
            parse_ticket,
            ticket,
        } => {
            let request = PendingEstimate::OnchainTiers {
                amount,
                duplicate,
                parse_ticket,
                ticket,
            };
            ask_estimate(runtime, wallet, tasks, send_loop, fail_stop, request)?;
        }
        NodeAsk::PrepareBolt11SendAll {
            parse_ticket,
            ticket,
        } => {
            send_loop.latest_prepare_ticket = Some(ticket);
            let request = PendingEstimate::Bolt11SendAll {
                parse_ticket,
                ticket,
            };
            ask_estimate(runtime, wallet, tasks, send_loop, fail_stop, request)?;
        }
        NodeAsk::PrepareLnurl {
            amount,
            parse_ticket,
            ticket,
        } => {
            ask_prepare_lnurl(
                runtime,
                wallet,
                tasks,
                send_loop,
                sweep_rt,
                now,
                fail_stop,
                parse_ticket,
                ticket,
                amount,
            )?;
        }
        NodeAsk::ReadBump { id, ticket } => {
            let request = PendingEstimate::BumpRead {
                id: OnchainSendId(id.0),
                ticket,
            };
            ask_estimate(runtime, wallet, tasks, send_loop, fail_stop, request)?;
        }
        NodeAsk::ResolveSweep {
            epoch,
            policy_gen,
            target,
            ticket,
        } => {
            send_loop.estimates.supersede(ticket);
            if let Some(answer) = sweep_rt.start_resolve(
                runtime,
                wallet,
                now,
                &mut tasks.lnurl,
                fail_stop,
                epoch,
                policy_gen,
                target,
                ticket,
            )? {
                offer_send(&mut send_loop.estimates, ticket, answer);
            }
        }
        NodeAsk::Send {
            consent,
            max_fee,
            parse_ticket,
            ticket,
        } => {
            sweep_rt.abort_prepare(runtime, now, &mut tasks.lnurl, fail_stop)?;
            ask_send(
                runtime,
                wallet,
                tasks,
                send_loop,
                sweep_rt,
                fail_stop,
                parse_ticket,
                ticket,
                consent,
                max_fee,
            )?;
        }
        NodeAsk::SendOnchain {
            order,
            parse_ticket,
            ticket,
        } => {
            sweep_rt.abort_prepare(runtime, now, &mut tasks.lnurl, fail_stop)?;
            ask_send_onchain(
                host,
                runtime,
                wallet,
                tasks,
                send_loop,
                sweep_rt,
                fail_stop,
                parse_ticket,
                ticket,
                order,
            )?;
        }
    }
    Ok(())
}

#[inline(never)]
fn ask_activity(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    activity: &mut ActivityLoop,
    fail_stop: &FailStopCell,
    cursor: Option<tender_fw_ui::ActivityCursor>,
    ticket: Ticket,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    activity.pages.supersede(ticket);
    match cursor
        .map(|cursor| ActivityCursor::new(cursor.as_bytes().to_vec()))
        .transpose()
    {
        Err(error) => {
            log::warn!("activity cursor for ticket {}: {error}", ticket.0);
            activity.flight.clear_pending();
            offer_page(&mut activity.pages, ticket, Err(NoActivity::InvalidCursor));
        }
        Ok(cursor) => {
            let request = PendingActivity { cursor, ticket };
            match activity.flight.submit(tasks.activity.is_some(), request) {
                Submit::Queued => {}
                Submit::Start(request) => {
                    tasks.activity = Some(spawn_activity(runtime, wallet, request));
                }
            }
        }
    }
    Ok(())
}

#[inline(never)]
fn finish_activity<U: UiBridge>(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    activity: &mut ActivityLoop,
    ui: &U,
    waker: &Waker,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    let ActivityLoop { flight, pages } = activity;
    collect_latest(
        flight,
        &mut (&mut tasks.activity, &mut *pages),
        |(task, _)| take_ended(task, |listing| &mut listing.handle, waker),
        |(Listing { ticket, .. }, joined)| {
            let halt = fail_stop.check()?;
            let cause = match joined {
                Err(error) => Some(chain(error)),
                Ok(Err(error)) => Some(chain(error)),
                Ok(Ok(_)) => None,
            };
            if let Some(cause) = cause {
                log::warn!(
                    "activity for ticket {}: halting on the fail-stop, not on: {cause}",
                    ticket.0
                );
            }
            Some(halt)
        },
        |(task, _), next| **task = Some(spawn_activity(runtime, wallet, next)),
        |(_, pages), (Listing { ticket, .. }, joined)| {
            let (raw, cause) = match &joined {
                Err(error) => (Err(RawPageError::Shutdown), Some(chain(error))),
                Ok(Err(error)) => (Err(raw_page_error(error)), Some(chain(error))),
                Ok(Ok(page)) => (Ok(raw_page(page)), None),
            };
            match classify_page(raw, fail_stop.is_set()) {
                PageOutcome::Halt => {
                    if let Some(cause) = cause {
                        log::warn!(
                            "activity for ticket {}: halting on the fail-stop, not on: {cause}",
                            ticket.0
                        );
                    }
                    return Err(fail_stop_cause(fail_stop, None));
                }
                PageOutcome::Shown(page) => {
                    match &page {
                        Err(error) => match cause {
                            Some(cause) => {
                                log::warn!("activity for ticket {}: {error}: {cause}", ticket.0);
                            }
                            None => log::warn!("activity for ticket {}: {error}", ticket.0),
                        },
                        Ok(page) => log::info!(
                            "activity page of {} entries for ticket {}",
                            page.items().len(),
                            ticket.0
                        ),
                    }
                    offer_page(pages, ticket, page);
                }
            }
            Ok(())
        },
    )?;
    flush_unless_fail_stopped(pages, ui, fail_stop)
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "one ask's task slots, sweep coordinator, fail-stop cell and request"
)]
fn ask_parse<U: UiBridge>(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &SweepRuntime,
    ui: &U,
    fail_stop: &FailStopCell,
    ticket: Ticket,
    raw: &ScanText,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    unfollow_send(runtime, tasks, sweep_rt, fail_stop)?;
    if tasks.parse.is_some() {
        let refusal = NoParse::Busy;
        log::warn!("send parse refused: {}", parse_refusal_tag(refusal));
        if let Err(error) = ui.answer(Answer::Parsed {
            parsed: Err(refusal),
            ticket,
        }) {
            log::warn!("answering the UI: {error}");
        }
    } else {
        send_loop.latest_parse_ticket = Some(ticket);
        send_loop.latest_prepare_ticket = None;
        tasks.parse = Some(spawn_parse(runtime, wallet, ticket, raw));
    }
    Ok(())
}

/// Admits an interactive `PayResolve` onto the single-flight LNURL lane after preempting any
/// background `SweepPrepare`.
fn admit_pay_resolve(
    runtime: &Runtime,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    lnurl: &mut Option<LnurlTask>,
    fail_stop: &FailStopCell,
    ticket: Ticket,
    spawn: impl FnOnce() -> JoinHandle<Result<(LnurlTarget, RedactedLnurlParams), LnurlError>>,
) -> Result<Result<(), NoParse>, FailStopReason> {
    sweep_rt.abort_prepare(runtime, now, lnurl, fail_stop)?;
    if lnurl.is_some() || sweep_rt.in_timeout_cooldown(now) {
        return Ok(Err(NoParse::LnurlBusy));
    }
    *lnurl = Some(LnurlTask::PayResolve {
        handle: spawn(),
        ticket,
    });
    Ok(Ok(()))
}

/// Admits an interactive `PayPrepare` onto the single-flight LNURL lane after preempting any
/// background `SweepPrepare`, checking the active LNURL slot and timeout cooldown.
#[expect(
    clippy::too_many_arguments,
    reason = "checks fail-stop, active LNURL slot, cooldown, and lane occupancy before spawning"
)]
fn admit_pay_prepare(
    runtime: &Runtime,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    lnurl: &mut Option<LnurlTask>,
    fail_stop: &FailStopCell,
    parse_ticket: Ticket,
    ticket: Ticket,
    spawn: impl FnOnce(
        tender_node::LnurlPayParams,
        LnurlTarget,
    ) -> JoinHandle<Result<RedactedPreparedSend, LnurlSendError>>,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    send_loop.latest_prepare_ticket = Some(ticket);
    send_loop.estimates.supersede(ticket);
    sweep_rt.abort_prepare(runtime, now, lnurl, fail_stop)?;
    let Some(PendingDestination::Lnurl { params, target, .. }) =
        send_loop.slot.payable(parse_ticket)
    else {
        log::warn!(
            "send prepare refused: {} for ticket {}",
            prepare_refusal_tag(NoPrepare::Stale),
            ticket.0
        );
        offer_send(
            &mut send_loop.estimates,
            ticket,
            Answer::LightningPrepared {
                outcome: Err(NoPrepare::Stale),
                ticket,
            },
        );
        return Ok(());
    };
    if lnurl.is_some() || sweep_rt.in_timeout_cooldown(now) {
        log::warn!(
            "send prepare refused: {} for ticket {}",
            prepare_refusal_tag(NoPrepare::Busy),
            ticket.0
        );
        offer_send(
            &mut send_loop.estimates,
            ticket,
            Answer::LightningPrepared {
                outcome: Err(NoPrepare::Busy),
                ticket,
            },
        );
        return Ok(());
    }
    let handle = spawn(params.0.clone(), target.clone());
    *lnurl = Some(LnurlTask::PayPrepare {
        handle,
        parse_ticket,
        ticket,
    });
    Ok(())
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "dispatches LNURL invoice preparation across runtime, tasks, send loop, and sweep"
)]
fn ask_prepare_lnurl(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    fail_stop: &FailStopCell,
    parse_ticket: Ticket,
    ticket: Ticket,
    amount: LightningSendAmount,
) -> Result<(), FailStopReason> {
    admit_pay_prepare(
        runtime,
        send_loop,
        sweep_rt,
        now,
        &mut tasks.lnurl,
        fail_stop,
        parse_ticket,
        ticket,
        |params, target| {
            let wallet = Arc::clone(wallet);
            runtime.spawn(async move {
                match amount {
                    LightningSendAmount::All => {
                        let work: Pin<
                            Box<
                                dyn Future<
                                        Output = Result<
                                            tender_node::PreparedLightningSend,
                                            LnurlSendError,
                                        >,
                                    > + Send
                                    + '_,
                            >,
                        > = Box::pin(wallet.prepare_lnurl_send_all(&target, None));
                        work.await.map(RedactedPreparedSend)
                    }
                    LightningSendAmount::Exact(msat) => {
                        let work: Pin<
                            Box<
                                dyn Future<
                                        Output = Result<
                                            tender_node::PreparedLightningSend,
                                            LnurlError,
                                        >,
                                    > + Send
                                    + '_,
                            >,
                        > = Box::pin(wallet.prepare_lnurl_send(
                            &params,
                            tender_node::Msat(msat.0),
                            None,
                        ));
                        work.await
                            .map(RedactedPreparedSend)
                            .map_err(LnurlSendError::Lnurl)
                    }
                }
            })
        },
    )
}

#[inline(never)]
fn ask_estimate(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    fail_stop: &FailStopCell,
    request: PendingEstimate,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    send_loop.estimates.supersede(request.ticket());
    match send_loop
        .estimate_flight
        .submit(tasks.estimate.is_some(), request)
    {
        Submit::Queued => {}
        Submit::Start(request) => {
            tasks.estimate = start_estimate(
                runtime,
                wallet,
                &send_loop.slot,
                &mut send_loop.estimates,
                request,
            );
        }
    }
    Ok(())
}

/// Starts the quote dry run for `request`, or answers immediately if the held destination is gone.
#[expect(
    clippy::too_many_lines,
    reason = "starts Lightning estimate, tiered on-chain preflight, or custom on-chain preflight"
)]
#[inline(never)]
fn start_estimate(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    slot: &SendSlot<PendingDestination>,
    estimates: &mut Outbox<Answer>,
    request: PendingEstimate,
) -> Option<Estimating> {
    match request {
        PendingEstimate::Bolt11SendAll {
            parse_ticket,
            ticket,
        } => {
            let held = slot.payable(parse_ticket).and_then(|held| match held {
                PendingDestination::Bolt11(payable)
                    if payable.invoice().amount_milli_satoshis().is_none() =>
                {
                    Some(Payable::clone(payable))
                }
                PendingDestination::Bolt11(_)
                | PendingDestination::Lnurl { .. }
                | PendingDestination::OnChain { .. } => None,
            });
            let Some(payable) = held else {
                log::warn!(
                    "bolt11 send-all refused: {} for ticket {}",
                    prepare_refusal_tag(NoPrepare::Stale),
                    ticket.0
                );
                offer_send(
                    estimates,
                    ticket,
                    Answer::LightningPrepared {
                        outcome: Err(NoPrepare::Stale),
                        ticket,
                    },
                );
                return None;
            };
            Some(spawn_bolt11_send_all(
                runtime,
                wallet,
                payable,
                parse_ticket,
                ticket,
            ))
        }
        PendingEstimate::BumpRead { id, ticket } => {
            Some(spawn_read_bump(runtime, wallet, id, ticket))
        }
        PendingEstimate::Lightning {
            max_fee,
            parse_ticket,
            target,
            ticket,
        } => {
            let held = match (slot.payable(parse_ticket), target) {
                (
                    Some(PendingDestination::Bolt11(payable)),
                    tender_fw_ui::EstimateTarget::Bolt11 { amount },
                ) => Some((Payable::clone(payable), amount)),
                (
                    Some(PendingDestination::Lnurl {
                        prepared: Some(prepared),
                        ..
                    }),
                    tender_fw_ui::EstimateTarget::Lnurl { prepare_ticket },
                ) if prepared.prepare_ticket == prepare_ticket => {
                    Some((Payable::clone(&prepared.send.0.payable), None))
                }
                _ => None,
            };
            let Some((payable, amount)) = held else {
                log::warn!(
                    "fee estimate for ticket {}: invoice no longer held",
                    ticket.0
                );
                offer_estimate(estimates, ticket, FeeEstimate::Unavailable);
                return None;
            };
            Some(spawn_estimate(
                runtime, wallet, payable, amount, max_fee, ticket,
            ))
        }
        PendingEstimate::OnchainCustom {
            amount,
            duplicate,
            parse_ticket,
            rate,
            ticket,
        } => {
            let Some(address) = slot.payable(parse_ticket).and_then(|held| match held {
                PendingDestination::Bolt11(_) | PendingDestination::Lnurl { .. } => None,
                PendingDestination::OnChain { address, .. } => Some(address.clone()),
            }) else {
                log::warn!("onchain preflight refused: Stale for ticket {}", ticket.0);
                offer(
                    estimates,
                    ticket,
                    Answer::OnchainCustomPreflight {
                        outcome: Err(NoPreflight::Stale),
                        ticket,
                    },
                );
                return None;
            };
            let Ok(send_amount) = to_send_amount(amount) else {
                log::warn!(
                    "onchain preflight refused: InvalidAmount for ticket {}",
                    ticket.0
                );
                offer(
                    estimates,
                    ticket,
                    Answer::OnchainCustomPreflight {
                        outcome: Err(NoPreflight::Unavailable),
                        ticket,
                    },
                );
                return None;
            };
            let Ok(node_rate) = SatPerKvb::new(rate.get()) else {
                log::warn!(
                    "onchain preflight refused: InvalidRate for ticket {}",
                    ticket.0
                );
                offer(
                    estimates,
                    ticket,
                    Answer::OnchainCustomPreflight {
                        outcome: Err(NoPreflight::Unavailable),
                        ticket,
                    },
                );
                return None;
            };
            Some(spawn_preflight_custom(
                runtime,
                wallet,
                address,
                send_amount,
                node_rate,
                to_duplicate(duplicate),
                ticket,
            ))
        }
        PendingEstimate::OnchainTiers {
            amount,
            duplicate,
            parse_ticket,
            ticket,
        } => {
            let Some(address) = slot.payable(parse_ticket).and_then(|held| match held {
                PendingDestination::Bolt11(_) | PendingDestination::Lnurl { .. } => None,
                PendingDestination::OnChain { address, .. } => Some(address.clone()),
            }) else {
                log::warn!("onchain preflight refused: Stale for ticket {}", ticket.0);
                offer(
                    estimates,
                    ticket,
                    Answer::OnchainTiersPreflight {
                        outcome: Err(NoPreflight::Stale),
                        ticket,
                    },
                );
                return None;
            };
            let Ok(send_amount) = to_send_amount(amount) else {
                log::warn!(
                    "onchain preflight refused: InvalidAmount for ticket {}",
                    ticket.0
                );
                offer(
                    estimates,
                    ticket,
                    Answer::OnchainTiersPreflight {
                        outcome: Err(NoPreflight::Unavailable),
                        ticket,
                    },
                );
                return None;
            };
            Some(spawn_preflight_tiers(
                runtime,
                wallet,
                address,
                send_amount,
                to_duplicate(duplicate),
                ticket,
            ))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "send ask handler takes the loop's task slots, send state, fail-stop cell, and ask fields"
)]
#[inline(never)]
fn ask_send(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &SweepRuntime,
    fail_stop: &FailStopCell,
    parse_ticket: Ticket,
    ticket: Ticket,
    consent: tender_fw_ui::SendConsent,
    max_fee: Msat,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    send_loop.latest = Some(ticket);
    send_loop.outbox.supersede(ticket);
    unfollow_other_send(runtime, tasks, sweep_rt, fail_stop, parse_ticket)?;
    let prepared = send_loop
        .slot
        .prepare(tasks.send.is_some(), parse_ticket, consent, max_fee)
        .and_then(|prepared| match prepared.payable {
            PendingDestination::Bolt11(payable) => Ok((Payable::clone(payable), prepared)),
            PendingDestination::Lnurl {
                prepared: Some(slot),
                ..
            } => Ok((Payable::clone(&slot.send.0.payable), prepared)),
            PendingDestination::Lnurl { prepared: None, .. }
            | PendingDestination::OnChain { .. } => Err(NoSend::Stale),
        });
    match prepared {
        Err(refusal) => {
            log_refusal(refusal);
            refuse_send(&mut send_loop.outbox, ticket, refusal);
        }
        Ok((payable, prepared)) => {
            log::info!(
                "send attempt: amount={} msat max_fee={} msat",
                prepared.amount.0,
                prepared.max_fee.0
            );
            let payment_hash = payable.invoice().payment_hash();
            tasks.send = Some(spawn_send(
                runtime,
                wallet,
                payable,
                payment_hash,
                prepared.amount,
                prepared.override_amount,
                prepared.max_fee,
                parse_ticket,
                ticket,
            ));
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "send ask handler takes the loop's task slots, send state, fail-stop cell, and ask fields"
)]
#[inline(never)]
fn ask_send_onchain<R: RuntimeHost>(
    host: &R,
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &SweepRuntime,
    fail_stop: &FailStopCell,
    parse_ticket: Ticket,
    ticket: Ticket,
    order: OnchainOrder,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    send_loop.latest = Some(ticket);
    send_loop.outbox.supersede(ticket);
    unfollow_other_send(runtime, tasks, sweep_rt, fail_stop, parse_ticket)?;
    let busy = tasks.send.is_some();
    match onchain_attempt(host, &mut send_loop.slot, busy, parse_ticket, order) {
        Err(refusal) => {
            log_onchain_end(&Err(refusal));
            refuse_send(&mut send_loop.outbox, ticket, refusal);
        }
        Ok(attempt) => {
            log_onchain_attempt(order);
            tasks.send = Some(spawn_send_onchain(
                runtime,
                wallet,
                fail_stop,
                attempt,
                parse_ticket,
                ticket,
            ));
        }
    }
    Ok(())
}

/// Stops the active send follower, notifying `sweep_rt` if it was observing an auto-sweep so
/// `unresolved` remains owned until `Wallet::payment` confirms settlement.
fn unfollow_send(
    runtime: &Runtime,
    tasks: &mut WalletTasks,
    sweep_rt: &SweepRuntime,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    if let Some(FollowingSend {
        owner: FollowOwner::Sweep { generation },
        ..
    }) = tasks.follow_send.as_ref()
    {
        sweep_rt.on_unfollowed(*generation);
    }
    unfollow_or_fail_stop(
        runtime,
        &mut tasks.follow_send,
        |following| &mut following.handle,
        fail_stop,
    )
}

/// Stops the follower of a send to anything but what `parse_ticket` parsed.
fn unfollow_other_send(
    runtime: &Runtime,
    tasks: &mut WalletTasks,
    sweep_rt: &SweepRuntime,
    fail_stop: &FailStopCell,
    parse_ticket: Ticket,
) -> Result<(), FailStopReason> {
    if tasks.follow_send.as_ref().is_some_and(|following| {
        !matches!(
            following.owner,
            FollowOwner::Pay {
                parse_ticket: owner_parse,
            } if owner_parse == parse_ticket
        )
    }) {
        unfollow_send(runtime, tasks, sweep_rt, fail_stop)?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "bump ask handler takes the loop's task slots, send and sweep state, fail-stop cell, and ask fields"
)]
#[inline(never)]
fn ask_bump_onchain(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &SweepRuntime,
    fail_stop: &FailStopCell,
    fee_rate: UiSatPerKvb,
    id: UiOnchainSendId,
    ticket: Ticket,
) -> Result<(), FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    send_loop.latest = Some(ticket);
    send_loop.outbox.supersede(ticket);
    unfollow_send(runtime, tasks, sweep_rt, fail_stop)?;
    if tasks.send.is_some() {
        let outcome = BumpAnswer::Failed(NoBump::Busy);
        log_bump_end(&outcome, None);
        offer_send(
            &mut send_loop.outbox,
            ticket,
            Answer::Bumped { outcome, ticket },
        );
        return Ok(());
    }
    let Ok(node_rate) = SatPerKvb::new(fee_rate.get()) else {
        let outcome = BumpAnswer::Failed(NoBump::Refused);
        log_bump_end(&outcome, Some("InvalidRate"));
        offer_send(
            &mut send_loop.outbox,
            ticket,
            Answer::Bumped { outcome, ticket },
        );
        return Ok(());
    };
    log::info!("bump-onchain rate={fee_rate}");
    tasks.send = Some(spawn_bump_onchain(
        runtime,
        wallet,
        fail_stop,
        OnchainSendId(id.0),
        node_rate,
        ticket,
    ));
    Ok(())
}

fn refuse_send(outbox: &mut Outbox<Answer>, ticket: Ticket, refusal: NoSend) {
    offer_send(
        outbox,
        ticket,
        Answer::Sent {
            outcome: Err(refusal),
            ticket,
        },
    );
}

fn log_refusal(refusal: NoSend) {
    log::warn!(
        "send refused: {} retryable={}",
        send_refusal_tag(refusal),
        refusal.retryable()
    );
}

fn to_send_amount(amount: OnchainAmount) -> Result<SendAmount, NoSend> {
    match amount {
        OnchainAmount::All => Ok(SendAmount::All),
        OnchainAmount::Exact(sats) => Sats::from(sats)
            .0
            .checked_mul(1_000)
            .and_then(|msat| ExactAmount::try_from(tender_node::Msat(msat)).ok())
            .map(SendAmount::Exact)
            // Only an amount past every coin there is: its millisatoshis overflow.
            .ok_or(NoSend::AmountOverLimit {
                limit: Msat(u64::MAX),
            }),
    }
}

const fn to_duplicate(duplicate: OnchainDuplicate) -> DuplicateSend {
    match duplicate {
        OnchainDuplicate::Allow => DuplicateSend::Allow,
        OnchainDuplicate::Refuse => DuplicateSend::Refuse,
    }
}

/// What to ask of `Wallet::send_onchain` for `order`, under the held intent's id.
fn onchain_attempt<R: RuntimeHost>(
    host: &R,
    slot: &mut SendSlot<PendingDestination>,
    busy: bool,
    parse_ticket: Ticket,
    order: OnchainOrder,
) -> Result<OnchainAttempt, NoSend> {
    let amount = to_send_amount(order.amount)?;
    let QuotedRate {
        below_estimate,
        rate,
    } = order.fee_rate;
    let fee_rate = FeeSelection::Custom(NamedRate {
        rate: SatPerKvb::new(rate.get()).map_err(|_| NoSend::SendFailed)?,
        below_estimate,
    });
    let PendingDestination::OnChain { address, id } = slot.held_mut(busy, parse_ticket)? else {
        return Err(NoSend::Stale);
    };
    Ok(OnchainAttempt {
        address: address.clone(),
        amount,
        duplicate: to_duplicate(order.duplicate),
        fee_rate,
        id: id.attempt(order.amount, order.fee_rate, || mint_onchain_send_id(host)),
    })
}

/// Logs the order without the address (spec 05, Console observability and faucet safety).
fn log_onchain_attempt(order: OnchainOrder) {
    let amount = match order.amount {
        OnchainAmount::All => "all".to_owned(),
        OnchainAmount::Exact(sats) => format!("{} sat", Sats::from(sats).0),
    };
    let rate = order.fee_rate.rate;
    let below = order.fee_rate.below_estimate;
    let duplicate = match order.duplicate {
        OnchainDuplicate::Allow => "allow",
        OnchainDuplicate::Refuse => "refuse",
    };
    log::info!(
        "onchain send attempt: amount={amount} rate={rate} below_estimate={below} dup={duplicate}"
    );
}

/// Logs an on-chain send's end, no address (spec 05, Console observability and faucet safety).
fn log_onchain_end(end: &Result<SentPayment, NoSend>) {
    match *end {
        Err(NoSend::OnchainFailed { reason }) => {
            log::warn!("onchain send failed: reason={reason:?}");
        }
        Err(refusal) => log::warn!(
            "onchain send refused: {} retryable={}",
            send_refusal_tag(refusal),
            refusal.retryable()
        ),
        Ok(SentPayment::Bolt11 { .. }) => {}
        Ok(SentPayment::OnChain { amount, fee, txid }) => {
            let known = |sats: Option<u64>| sats.map_or("unknown".to_owned(), |n| n.to_string());
            let fee = match fee {
                SendFee::Sats(sats) => Some(Sats::from(sats).0),
                SendFee::UnderOneSat | SendFee::Zero => Some(0),
                SendFee::Unknown => None,
            };
            let txid = tender_node::bitcoin::Txid::from_byte_array(txid.0);
            log::info!(
                "onchain send confirming: amount={} sat fee={} sat txid={txid}",
                known(amount.map(|amount| amount.0)),
                known(fee),
            );
        }
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "completes QR/text parse and hands LNURL targets to the single-flight LNURL lane"
)]
fn finish_parse<R: RuntimeHost, U: UiBridge>(
    host: &R,
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    ui: &U,
    waker: &Waker,
    fail_stop: &FailStopCell,
    network: tender_fw_config::Network,
) -> Result<bool, FailStopReason> {
    let Some((Parsing { ticket, .. }, joined)) =
        take_ended(&mut tasks.parse, |parsing| &mut parsing.handle, waker)
    else {
        return Ok(false);
    };
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    if send_loop.latest_parse_ticket != Some(ticket) {
        log::info!("send parse for superseded ticket {} discarded", ticket.0);
        return Ok(false);
    }
    let parsed = match joined {
        Err(_) => match classify_parse(RawParseError::Shutdown, fail_stop.is_set()) {
            ParseOutcome::Halt => return Err(fail_stop_cause(fail_stop, None)),
            ParseOutcome::Refused(refusal) => Err(refusal),
        },
        Ok(Err(error)) => match classify_parse(error.raw(), fail_stop.is_set()) {
            ParseOutcome::Halt => {
                return Err(fail_stop_cause(fail_stop, error.pay_source()));
            }
            ParseOutcome::Refused(refusal) => Err(refusal),
        },
        Ok(Ok(Destination::Lnurl(target))) => {
            if let Err(refusal) = lnurl_display_target(&target, node_network(network)) {
                Err(refusal)
            } else {
                match admit_pay_resolve(
                    runtime,
                    sweep_rt,
                    now,
                    &mut tasks.lnurl,
                    fail_stop,
                    ticket,
                    || {
                        let wallet = Arc::clone(wallet);
                        runtime.spawn(async move {
                            let work: Pin<
                                Box<
                                    dyn Future<
                                            Output = Result<
                                                tender_node::LnurlPayParams,
                                                LnurlError,
                                            >,
                                        > + Send
                                        + '_,
                                >,
                            > = Box::pin(wallet.resolve_lnurl(&target));
                            work.await
                                .map(|params| (target, RedactedLnurlParams(params)))
                        })
                    },
                )? {
                    Ok(()) => return Ok(true),
                    Err(refusal) => Err(refusal),
                }
            }
        }
        Ok(Ok(found)) => hold(host, &mut send_loop.slot, ticket, found),
    };
    log_parsed(&parsed);
    if let Err(error) = ui.answer(Answer::Parsed { parsed, ticket }) {
        log::warn!("answering the UI: {error}");
    }
    Ok(false)
}

fn log_parsed(parsed: &Result<ParsedDestination, NoParse>) {
    match parsed {
        Ok(ParsedDestination::Bolt11(invoice)) => match invoice.amount {
            Some(amount) => log::info!("send parse ok: amount={} msat", amount.0),
            None => log::info!("send parse ok: amount=none msat"),
        },
        Ok(ParsedDestination::Lnurl(info)) => log::info!(
            "send parse ok: lnurl min={} max={} msat",
            info.min_sendable.0,
            info.max_sendable.0
        ),
        Ok(ParsedDestination::OnChain(payee)) => match payee.asked {
            Some(asked) => log::info!("onchain parse ok: asked={} sat", asked.0),
            None => log::info!("onchain parse ok: asked=none sat"),
        },
        Err(refusal) => log::warn!("send parse refused: {}", parse_refusal_tag(*refusal)),
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "completes interactive LNURL resolution with cooldown, superseding, and slot binding"
)]
fn finish_pay_resolve<U: UiBridge>(
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    ui: &U,
    ticket: Ticket,
    joined: Result<Result<(LnurlTarget, RedactedLnurlParams), LnurlError>, JoinError>,
    fail_stop: &FailStopCell,
    network: tender_fw_config::Network,
) -> Result<(), FailStopReason> {
    let resolved = match joined {
        Err(_) => {
            sweep_rt.note_timeout_cooldown(now);
            log::warn!("send lnurl resolve task ended without result");
            Err(NoParse::LnurlUnavailable)
        }
        Ok(Err(error)) => {
            let (refusal, tag, timed_out) = classify_pay_resolve_lnurl_error(&error);
            if timed_out {
                sweep_rt.note_timeout_cooldown(now);
            }
            log::warn!("send lnurl resolve refused ({tag}) for ticket {}", ticket.0);
            Err(refusal)
        }
        Ok(Ok(pair)) => Ok(pair),
    };
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    if send_loop.latest_parse_ticket != Some(ticket) {
        log::info!(
            "send lnurl resolve for superseded ticket {} discarded",
            ticket.0
        );
        return Ok(());
    }
    let parsed = match resolved {
        Err(refusal) => Err(refusal),
        Ok((target, params)) => {
            if params.0.probe_amount().is_none() {
                Err(NoParse::InvalidRange)
            } else {
                lnurl_display_target(&target, node_network(network)).map(|display_target| {
                    let info = ParsedLnurl::new(
                        display_target,
                        Msat(params.0.min_sendable().0),
                        Msat(params.0.max_sendable().0),
                        Some(params.0.description()),
                    );
                    send_loop.slot.store_lnurl(
                        ticket,
                        PendingDestination::Lnurl {
                            params: Box::new(params),
                            prepared: None,
                            target,
                        },
                    );
                    ParsedDestination::Lnurl(info)
                })
            }
        }
    };
    log_parsed(&parsed);
    if let Err(error) = ui.answer(Answer::Parsed { parsed, ticket }) {
        log::warn!("answering the UI: {error}");
    }
    Ok(())
}

#[inline(never)]
fn finish_pay_prepare(
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    parse_ticket: Ticket,
    ticket: Ticket,
    joined: Result<Result<RedactedPreparedSend, LnurlSendError>, JoinError>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    let prepared = match joined {
        Err(_) => {
            sweep_rt.note_timeout_cooldown(now);
            log::warn!("send lnurl prepare task ended without result");
            Err(NoPrepare::Unavailable)
        }
        Ok(Err(error)) => {
            let (refusal, tag, timed_out) = classify_pay_prepare_send_error(&error);
            if timed_out {
                sweep_rt.note_timeout_cooldown(now);
            }
            log::warn!("send lnurl prepare refused ({tag}) for ticket {}", ticket.0);
            Err(refusal)
        }
        Ok(Ok(prepared)) => Ok(prepared),
    };
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    if send_loop.latest_parse_ticket != Some(parse_ticket)
        || send_loop.latest_prepare_ticket != Some(ticket)
    {
        log::info!(
            "send lnurl prepare for superseded ticket {} discarded",
            ticket.0
        );
        return Ok(());
    }
    let outcome = match prepared {
        Err(refusal) => Err(refusal),
        Ok(prepared) => {
            let amount = Msat(prepared.0.amount.0);
            let max_fee = Msat(prepared.0.max_fee.0.0);
            let clamped = prepared.0.clamped;
            let expires = Time(
                prepared
                    .0
                    .payable
                    .invoice()
                    .expires_at()
                    .unwrap_or(Duration::MAX),
            );
            let description =
                (!prepared.0.description.is_empty()).then_some(prepared.0.description.as_str());
            let quote =
                PreparedLightningQuote::new(amount, max_fee, clamped, Some(expires), description);
            let stored = send_loop.slot.record_prepared_lnurl(
                parse_ticket,
                ticket,
                amount,
                max_fee,
                |dest| {
                    if let PendingDestination::Lnurl { prepared: slot, .. } = dest {
                        *slot = Some(PreparedLnurlSlot {
                            prepare_ticket: ticket,
                            send: Box::new(prepared),
                        });
                    }
                },
            );
            if stored {
                log::info!(
                    "send lnurl prepare ok: amount={} msat max_fee={} msat clamped={}",
                    amount.0,
                    max_fee.0,
                    clamped
                );
                Ok(quote)
            } else {
                log::warn!(
                    "send prepare refused: {} for ticket {}",
                    prepare_refusal_tag(NoPrepare::Stale),
                    ticket.0
                );
                Err(NoPrepare::Stale)
            }
        }
    };
    offer_send(
        &mut send_loop.estimates,
        ticket,
        Answer::LightningPrepared { outcome, ticket },
    );
    Ok(())
}

/// Holds what a QR parsed to for the send the screen may ask for.
#[inline(never)]
fn hold<R: RuntimeHost>(
    host: &R,
    slot: &mut SendSlot<PendingDestination>,
    ticket: Ticket,
    found: Destination,
) -> Result<ParsedDestination, NoParse> {
    match found {
        Destination::Bolt11(payable) => {
            let invoice = parsed_invoice(&payable);
            let held = PendingDestination::Bolt11(Box::new(payable));
            slot.store(ticket, invoice.amount, held)?;
            Ok(ParsedDestination::Bolt11(invoice))
        }
        Destination::Lnurl(_) => Err(NoParse::Malformed),
        Destination::OnChain(payee) => {
            let asked = payee.asked().map(|sat| Sats(sat.0));
            let held = PendingDestination::OnChain {
                address: payee.address().as_unchecked().clone(),
                id: IntentId::new(mint_onchain_send_id(host)),
            };
            slot.store_onchain(ticket, asked, held)?;
            Ok(ParsedDestination::OnChain(ParsedOnchain {
                address: payee.address().to_string(),
                asked,
            }))
        }
    }
}

fn mint_onchain_send_id<R: RuntimeHost>(host: &R) -> OnchainSendId {
    let mut bytes = [0; 32];
    host.fill_random(&mut bytes);
    OnchainSendId(bytes)
}

fn quote_output_fail_stop(
    joined: &Result<QuoteOutput, JoinError>,
    fail_stop: &FailStopCell,
) -> Option<FailStopReason> {
    if let Some(cause) = fail_stop.get() {
        return Some(FailStopReason::Recorded(cause));
    }
    match joined {
        Ok(QuoteOutput::Bolt11SendAll {
            result: Err(Bolt11SendAllError::Refused(error)),
            ..
        }) => match error {
            PayError::FailStopped { stop, .. } => {
                return Some(FailStopReason::Recorded(
                    fail_stop.publish(BoundedFailStop::from_stop(stop)),
                ));
            }
            PayError::Send {
                source: NodeError::FailStopped,
                ..
            } => {
                return Some(fail_stop_cause(fail_stop, Some(error)));
            }
            _ => {}
        },
        Ok(QuoteOutput::BumpRead {
            read: (read, stop), ..
        }) => {
            if let Some(stop) = stop {
                return Some(FailStopReason::Recorded(fail_stop.publish(stop.clone())));
            }
            if matches!(read, Err(RawOnchainReadError::FailStopped)) {
                return Some(fail_stop_cause(fail_stop, None));
            }
        }
        Ok(QuoteOutput::Lightning(Err(RoutingFeeError::FailStopped { stop, .. }))) => {
            return Some(FailStopReason::Recorded(
                fail_stop.publish(BoundedFailStop::from_stop(stop)),
            ));
        }
        Ok(
            QuoteOutput::OnchainCustom {
                result: Err(reason),
                ..
            }
            | QuoteOutput::OnchainTiers(Err(reason)),
        ) => {
            if let Some(stop) = carried_stop(reason) {
                return Some(FailStopReason::Recorded(fail_stop.publish(stop)));
            }
            if classify_onchain_preflight(&raw_onchain_reason(reason), fail_stop.is_set())
                == PreflightOutcome::Halt
            {
                return Some(fail_stop_cause(fail_stop, None));
            }
        }
        _ => {}
    }
    fail_stop.check()
}

#[inline(never)]
fn finish_estimate(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    waker: &Waker,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    let SendLoop {
        estimate_flight,
        estimates,
        latest_parse_ticket,
        latest_prepare_ticket,
        slot,
        ..
    } = send_loop;
    let latest_parse = *latest_parse_ticket;
    let latest_prepare = *latest_prepare_ticket;
    collect_latest(
        estimate_flight,
        &mut (&mut tasks.estimate, estimates),
        |(task, _)| take_ended(task, |estimating| &mut estimating.handle, waker),
        // A superseded run's own fail-stop halts too, before anything newer starts.
        |(_, joined)| quote_output_fail_stop(joined, fail_stop),
        |(task, estimates), next| {
            **task = start_estimate(runtime, wallet, slot, estimates, next);
        },
        |(_, estimates), (Estimating { kind, ticket, .. }, joined)| {
            finish_quote_output(
                estimates,
                slot,
                latest_parse,
                latest_prepare,
                kind,
                ticket,
                joined,
                fail_stop,
            )
        },
    )
}

fn offer_aborted_quote(estimates: &mut Outbox<Answer>, kind: QuoteKind, ticket: Ticket) {
    match kind {
        QuoteKind::Bolt11SendAll => {
            offer_send(
                estimates,
                ticket,
                Answer::LightningPrepared {
                    outcome: Err(NoPrepare::Unavailable),
                    ticket,
                },
            );
        }
        QuoteKind::BumpRead => {
            offer(
                estimates,
                ticket,
                Answer::BumpRead {
                    outcome: BumpReadAnswer::Refused(NoBump::ReadFailed),
                    ticket,
                },
            );
        }
        QuoteKind::Lightning => offer_estimate(estimates, ticket, FeeEstimate::Unavailable),
        QuoteKind::OnchainCustom => {
            offer(
                estimates,
                ticket,
                Answer::OnchainCustomPreflight {
                    outcome: Err(NoPreflight::Unavailable),
                    ticket,
                },
            );
        }
        QuoteKind::OnchainTiers => {
            offer(
                estimates,
                ticket,
                Answer::OnchainTiersPreflight {
                    outcome: Err(NoPreflight::Unavailable),
                    ticket,
                },
            );
        }
    }
}

const fn no_preflight_tag(err: NoPreflight) -> &'static str {
    match err {
        NoPreflight::BelowDust { .. } => "BelowDust",
        NoPreflight::CloseUnresolved => "CloseUnresolved",
        NoPreflight::DuplicateInFlight => "DuplicateInFlight",
        NoPreflight::NoSpendableCoin => "NoSpendableCoin",
        NoPreflight::NothingToSend => "NothingToSend",
        NoPreflight::Offline => "Offline",
        NoPreflight::OverMaximum { .. } => "OverMaximum",
        NoPreflight::SpliceUnlocked => "SpliceUnlocked",
        NoPreflight::Stale => "Stale",
        NoPreflight::Unavailable => "Unavailable",
        NoPreflight::Unusable => "Unusable",
        NoPreflight::WrongNetwork => "WrongNetwork",
    }
}

fn finish_preflight_err(
    reason: &OnchainSendReason,
    ticket: Ticket,
    fail_stop: &FailStopCell,
) -> Result<NoPreflight, FailStopReason> {
    let raw = raw_onchain_reason(reason);
    match classify_onchain_preflight(&raw, fail_stop.is_set()) {
        PreflightOutcome::Halt => Err(fail_stop_cause(fail_stop, None)),
        PreflightOutcome::Refused(err) => {
            log::warn!(
                "onchain preflight refused: {} ({}) for ticket {}",
                no_preflight_tag(err),
                onchain_reason_tag(&raw),
                ticket.0
            );
            Ok(err)
        }
    }
}

fn classify_bolt11_send_all_error(
    error: &Bolt11SendAllError,
    fail_stop: &FailStopCell,
) -> Result<NoPrepare, FailStopReason> {
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    let refusal = match error {
        Bolt11SendAllError::AmountGiven { .. } => NoPrepare::Stale,
        Bolt11SendAllError::NoUsableChannel { .. } => NoPrepare::NoChannel,
        Bolt11SendAllError::Refused(pay_err) => match pay_err {
            PayError::FailStopped { .. }
            | PayError::Send {
                source: NodeError::FailStopped,
                ..
            } => return Err(fail_stop_cause(fail_stop, Some(pay_err))),
            PayError::Expired { .. } => NoPrepare::Expired,
            PayError::NoChannel { .. } | PayError::Unusable { .. } => NoPrepare::NoChannel,
            PayError::NotRunning { .. } => NoPrepare::NotServing,
            PayError::OtherNetwork { .. } => NoPrepare::WrongNetwork,
            PayError::ReadShutdown { .. } | PayError::Shutdown { .. } => NoPrepare::Stopping,
            PayError::AmountGiven { .. }
            | PayError::AmountMissing { .. }
            | PayError::AmountOverLimit { .. }
            | PayError::AmountZero { .. }
            | PayError::Duplicate { .. }
            | PayError::DuplicateRaced { .. }
            | PayError::OwnInvoice { .. }
            | PayError::SendOverLimit { .. }
            | PayError::SentToAnother { .. } => NoPrepare::Refused,
            PayError::Kv(_)
            | PayError::NoSnapshot { .. }
            | PayError::Payment { .. }
            | PayError::RecordFailed { .. }
            | PayError::Send { .. } => NoPrepare::Unavailable,
        },
        Bolt11SendAllError::SendAll { source, .. } => classify_send_all_error(source),
    };
    Ok(refusal)
}

#[expect(
    clippy::too_many_arguments,
    reason = "completes BOLT 11 Send-All quote with superseding, slot, and fail-stop checks"
)]
fn finish_bolt11_send_all(
    estimates: &mut Outbox<Answer>,
    slot: &SendSlot<PendingDestination>,
    latest_parse_ticket: Option<Ticket>,
    latest_prepare_ticket: Option<Ticket>,
    parse_ticket: Ticket,
    ticket: Ticket,
    result: Result<SendAllPlan, Bolt11SendAllError>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    if latest_parse_ticket != Some(parse_ticket) || latest_prepare_ticket != Some(ticket) {
        log::info!(
            "bolt11 send-all for superseded ticket {} discarded",
            ticket.0
        );
        return Ok(());
    }
    let outcome = match result {
        Err(error) => {
            let refusal = classify_bolt11_send_all_error(&error, fail_stop)?;
            log::warn!(
                "bolt11 send-all refused: {} for ticket {}",
                prepare_refusal_tag(refusal),
                ticket.0
            );
            Err(refusal)
        }
        Ok(plan) => {
            let still_bolt11 = matches!(
                slot.payable(parse_ticket),
                Some(PendingDestination::Bolt11(_))
            );
            if still_bolt11 {
                let amount = Msat(plan.amount.0);
                let max_fee = Msat(plan.max_fee.0.0);
                log::info!(
                    "bolt11 send-all ok: amount={} msat max_fee={} msat for ticket {}",
                    amount.0,
                    max_fee.0,
                    ticket.0
                );
                Ok(PreparedLightningQuote::new(
                    amount,
                    max_fee,
                    plan.clamped,
                    None,
                    None,
                ))
            } else {
                Err(NoPrepare::Stale)
            }
        }
    };
    offer_send(
        estimates,
        ticket,
        Answer::LightningPrepared { outcome, ticket },
    );
    Ok(())
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "quote completion checks fail-stop, latest tickets, and active send slot"
)]
fn finish_quote_output(
    estimates: &mut Outbox<Answer>,
    slot: &SendSlot<PendingDestination>,
    latest_parse_ticket: Option<Ticket>,
    latest_prepare_ticket: Option<Ticket>,
    kind: QuoteKind,
    ticket: Ticket,
    joined: Result<QuoteOutput, JoinError>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    match joined {
        Err(_) => {
            if fail_stop.is_set() {
                return Err(fail_stop_cause(fail_stop, None));
            }
            log::warn!("quote task for ticket {} aborted", ticket.0);
            offer_aborted_quote(estimates, kind, ticket);
            Ok(())
        }
        Ok(QuoteOutput::Bolt11SendAll {
            parse_ticket,
            result,
        }) => finish_bolt11_send_all(
            estimates,
            slot,
            latest_parse_ticket,
            latest_prepare_ticket,
            parse_ticket,
            ticket,
            result,
            fail_stop,
        ),
        Ok(QuoteOutput::BumpRead {
            id,
            read: (read, stop),
        }) => match classify_bump_read(id, read, fail_stop.is_set()) {
            BumpReadOutcome::Answer(outcome) => {
                offer(estimates, ticket, Answer::BumpRead { outcome, ticket });
                Ok(())
            }
            BumpReadOutcome::Halt(_) => Err(onchain_stop_cause(fail_stop, stop)),
        },
        Ok(QuoteOutput::Lightning(result)) => {
            let raw = match &result {
                Err(error) => Err(raw_fee_error(error)),
                Ok(estimate) => Ok(raw_fee_estimate(*estimate)),
            };
            let estimate = match classify_estimate(raw, fail_stop.is_set()) {
                EstimateOutcome::Failed(error) => {
                    log::warn!("fee estimate failed: {}", fee_error_tag(error));
                    FeeEstimate::Unavailable
                }
                EstimateOutcome::Halt => return Err(fail_stop_cause(fail_stop, None)),
                EstimateOutcome::Shown(estimate) => estimate,
            };
            log::info!("{estimate} for ticket {}", ticket.0);
            offer_estimate(estimates, ticket, estimate);
            Ok(())
        }
        Ok(QuoteOutput::OnchainCustom { rate, result }) => {
            let outcome = match result {
                Ok(preflight) => {
                    let mapped = map_custom_quote(rate, preflight);
                    log::info!(
                        "onchain preflight ok: custom={} for ticket {}",
                        mapped.rate,
                        ticket.0
                    );
                    Ok(mapped)
                }
                Err(reason) => Err(finish_preflight_err(&reason, ticket, fail_stop)?),
            };
            offer(
                estimates,
                ticket,
                Answer::OnchainCustomPreflight { outcome, ticket },
            );
            Ok(())
        }
        Ok(QuoteOutput::OnchainTiers(result)) => {
            let outcome = match result {
                Ok(tiers) => {
                    let mapped = map_tiers_quote(&tiers);
                    log::info!(
                        "onchain preflight ok: normal={} for ticket {}",
                        mapped.normal.rate,
                        ticket.0
                    );
                    Ok(Box::new(mapped))
                }
                Err(reason) => Err(finish_preflight_err(&reason, ticket, fail_stop)?),
            };
            offer(
                estimates,
                ticket,
                Answer::OnchainTiersPreflight { outcome, ticket },
            );
            Ok(())
        }
    }
}

const fn onchain_reason_tag<Tx>(raw: &RawOnchainSendReason<'_, Tx>) -> &'static str {
    match raw {
        RawOnchainSendReason::BuiltUnrecorded => "BuiltUnrecorded",
        RawOnchainSendReason::CannotSendDirect { .. } => "CannotSendDirect",
        RawOnchainSendReason::CannotSplice { .. } => "CannotSplice",
        RawOnchainSendReason::Decide => "Decide",
        RawOnchainSendReason::DirectRefused { .. } => "DirectRefused",
        RawOnchainSendReason::DirectVersionExhausted => "DirectVersionExhausted",
        RawOnchainSendReason::DuplicateInFlight => "DuplicateInFlight",
        RawOnchainSendReason::Entropy => "Entropy",
        RawOnchainSendReason::FailStopped => "FailStopped",
        RawOnchainSendReason::Lost => "Lost",
        RawOnchainSendReason::Offline => "Offline",
        RawOnchainSendReason::OtherNetwork => "OtherNetwork",
        RawOnchainSendReason::OtherRequest => "OtherRequest",
        RawOnchainSendReason::Rate(_) => "Rate",
        RawOnchainSendReason::Refused(_) => "Refused",
        RawOnchainSendReason::SignedUnrecorded => "SignedUnrecorded",
        RawOnchainSendReason::SlotTaken => "SlotTaken",
        RawOnchainSendReason::SpliceRefused { .. } => "SpliceRefused",
        RawOnchainSendReason::StateUnknown => "StateUnknown",
        RawOnchainSendReason::Underway => "Underway",
        RawOnchainSendReason::Unfinished => "Unfinished",
        RawOnchainSendReason::Unread { .. } => "Unread",
        RawOnchainSendReason::Unrecorded => "Unrecorded",
        RawOnchainSendReason::Unsettled { .. } => "Unsettled",
    }
}

fn map_tier_quote(quote: &OnchainTierQuote) -> TierQuote {
    let outcome = match &quote.outcome {
        TierQuoteOutcome::Available { amount, fee } => TierOutcome::Available {
            amount: Sats(amount.0),
            fee: Sats(fee.0),
        },
        TierQuoteOutcome::Refused(refused) => TierOutcome::Refused(preflight_refusal(refused)),
    };
    TierQuote {
        below_estimate: quote.below_estimate,
        outcome,
        over_limit: quote.over_limit,
        rate: ui_sat_per_kvb(quote.rate),
    }
}

fn map_tiers_quote(preflight: &OnchainTierPreflight) -> TiersQuote {
    let [slow, normal, fast] = &preflight.tiers;
    TiersQuote {
        all_tiers_equal: preflight.all_tiers_equal,
        fast: map_tier_quote(fast),
        limit: ui_sat_per_kvb(SatPerKvb::from_sat_per_vb(preflight.limit.0)),
        normal: map_tier_quote(normal),
        slow: map_tier_quote(slow),
    }
}

fn map_custom_quote(rate: SatPerKvb, preflight: OnchainPreflight) -> CustomQuote {
    CustomQuote {
        amount: Sats(preflight.amount.0),
        below_estimate: preflight.below_estimate(),
        estimate: ui_sat_per_kvb(preflight.estimate.sat_per_kvb()),
        fee: Sats(preflight.fee.0),
        over_limit: preflight.over_limit,
        rate: ui_sat_per_kvb(rate),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "completes interactive send, fee bump, or background auto-sweep hand-over"
)]
#[inline(never)]
fn finish_send(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    waker: &Waker,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    let Some((sending, joined)) = take_ended(&mut tasks.send, |task| &mut task.handle, waker)
    else {
        return Ok(());
    };
    if let Some(cause) = fail_stop.check() {
        return Err(cause);
    }
    let (parse_ticket, ui_ticket) = match sending.owner {
        SendOwner::Bump { ticket } => {
            let ui_ticket = (send_loop.latest == Some(ticket)).then_some(ticket);
            return finish_bump(
                runtime, wallet, tasks, send_loop, sweep_rt, joined, ui_ticket, fail_stop,
            );
        }
        SendOwner::Pay {
            parse_ticket,
            ticket,
        } => {
            let ui_ticket = (send_loop.latest == Some(ticket)).then_some(ticket);
            (parse_ticket, ui_ticket)
        }
        SendOwner::Sweep {
            generation,
            payment_hash,
        } => {
            return finish_sweep_send(
                runtime,
                wallet,
                tasks,
                sweep_rt,
                now,
                generation,
                payment_hash,
                joined,
                fail_stop,
            );
        }
    };
    let outcome = match joined.map(|output| *output) {
        Err(_) | Ok(SendOutput::Bump(_)) => {
            log_refusal(NoSend::Unknown);
            Err(NoSend::Unknown)
        }
        Ok(SendOutput::Bolt11 {
            amount,
            payment_hash,
            result,
        }) => {
            let Some(outcome) = finish_bolt11_hand_over(
                runtime,
                wallet,
                tasks,
                sweep_rt,
                fail_stop,
                amount,
                payment_hash,
                result,
                parse_ticket,
                ui_ticket,
            )?
            else {
                return Ok(());
            };
            outcome
        }
        Ok(SendOutput::OnChain { id, result }) => {
            let Some(outcome) = finish_onchain_hand_over(
                runtime,
                wallet,
                tasks,
                sweep_rt,
                fail_stop,
                id,
                &result,
                parse_ticket,
                ui_ticket,
            )?
            else {
                return Ok(());
            };
            outcome
        }
    };
    send_loop.slot.finish(parse_ticket, &outcome);
    if let Some(ticket) = ui_ticket {
        offer_send(
            &mut send_loop.outbox,
            ticket,
            Answer::Sent { outcome, ticket },
        );
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "completes BOLT 11 hand-over or spawns its settlement follower"
)]
#[inline(never)]
fn finish_bolt11_hand_over(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    sweep_rt: &mut SweepRuntime,
    fail_stop: &FailStopCell,
    amount: Msat,
    payment_hash: PaymentHash,
    result: Result<Attempt, PayError>,
    parse_ticket: Ticket,
    ui_ticket: Option<Ticket>,
) -> Result<Option<Result<SentPayment, NoSend>>, FailStopReason> {
    match result {
        Err(error) => match classify_pay(raw_pay_error(&error), fail_stop.is_set()) {
            PayOutcome::Halt => Err(fail_stop_cause(fail_stop, Some(&error))),
            PayOutcome::Refused(refusal) => {
                log_refusal(refusal);
                Ok(Some(Err(refusal)))
            }
        },
        Ok(_attempt) => {
            if make_way(runtime, tasks, sweep_rt, fail_stop, ui_ticket)? {
                tasks.follow_send = Some(spawn_follow_send(
                    runtime,
                    wallet,
                    amount,
                    FollowOwner::Pay { parse_ticket },
                    payment_hash,
                    ui_ticket,
                    fail_stop.clone(),
                ));
            }
            Ok(None)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "completes on-chain hand-over or spawns its settlement follower"
)]
#[inline(never)]
fn finish_onchain_hand_over(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    sweep_rt: &mut SweepRuntime,
    fail_stop: &FailStopCell,
    id: OnchainSendId,
    result: &Result<HandOver, Stopped<FailStopReason, HandOver>>,
    parse_ticket: Ticket,
    ui_ticket: Option<Ticket>,
) -> Result<Option<Result<SentPayment, NoSend>>, FailStopReason> {
    match hand_over_end(result, fail_stop.is_set()) {
        OnchainHandOver::FailStopped(stop) => Err(onchain_stop_cause(fail_stop, stop)),
        OnchainHandOver::Negotiating => {
            log::info!("onchain send negotiating");
            if make_way(runtime, tasks, sweep_rt, fail_stop, ui_ticket)? {
                tasks.follow_send = Some(spawn_follow_onchain(
                    runtime,
                    wallet,
                    fail_stop,
                    id,
                    parse_ticket,
                    ui_ticket,
                ));
            }
            Ok(None)
        }
        OnchainHandOver::Refused(refusal) => {
            log_onchain_end(&Err(refusal));
            Ok(Some(Err(refusal)))
        }
        OnchainHandOver::Sent(sent) => {
            log_onchain_end(&Ok(sent));
            Ok(Some(Ok(sent)))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "bump hand-over completion shares runtime, wallet, tasks, send/sweep state, and fail-stop"
)]
#[inline(never)]
fn finish_bump(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &SweepRuntime,
    joined: Result<Box<SendOutput>, JoinError>,
    ui_ticket: Option<Ticket>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    let outcome = match joined.map(|output| *output) {
        Err(_) | Ok(SendOutput::Bolt11 { .. } | SendOutput::OnChain { .. }) => {
            let outcome = BumpAnswer::Failed(NoBump::Unknown);
            log_bump_end(&outcome, Some("JoinError"));
            outcome
        }
        Ok(SendOutput::Bump(output)) => {
            let BumpSendOutput { events, hand_over } = *output;
            match classify_bump_hand_over(hand_over, fail_stop) {
                BumpHandOverAction::Answer { outcome, raw } => {
                    log_bump_end(&outcome, raw);
                    outcome
                }
                BumpHandOverAction::Follow {
                    payment,
                    prior_txid,
                } => {
                    if payment.bump_id.is_some() {
                        log::info!("onchain bump negotiating");
                    }
                    if make_way(runtime, tasks, sweep_rt, fail_stop, ui_ticket)? {
                        tasks.follow_send = Some(spawn_follow_bump(
                            runtime, wallet, fail_stop, events, payment, prior_txid, ui_ticket,
                        ));
                    }
                    return Ok(());
                }
                BumpHandOverAction::Halt(cause) => return Err(cause),
            }
        }
    };
    if let Some(ticket) = ui_ticket {
        offer_send(
            &mut send_loop.outbox,
            ticket,
            Answer::Bumped { outcome, ticket },
        );
    }
    Ok(())
}

/// Whether a new follower may take the slot: the latest send's replaces the one there, an older
/// send's takes it only if free.
fn make_way(
    runtime: &Runtime,
    tasks: &mut WalletTasks,
    sweep_rt: &SweepRuntime,
    fail_stop: &FailStopCell,
    ui_ticket: Option<Ticket>,
) -> Result<bool, FailStopReason> {
    if ui_ticket.is_some() {
        unfollow_send(runtime, tasks, sweep_rt, fail_stop)?;
    }
    Ok(tasks.follow_send.is_none())
}

#[expect(
    clippy::too_many_arguments,
    reason = "sweep send hand-over completion needs runtime, wallet, tasks, sweep state, clock, and fail-stop"
)]
#[inline(never)]
fn finish_sweep_send(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    generation: u64,
    payment_hash: PaymentHash,
    joined: Result<Box<SendOutput>, JoinError>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStopReason> {
    match joined.map(|output| *output) {
        Err(_) | Ok(SendOutput::Bump(_) | SendOutput::OnChain { .. }) => {
            log::warn!("auto-sweep: hand-over task ended without result");
            sweep_rt.on_handed_over(now, generation, payment_hash);
        }
        Ok(SendOutput::Bolt11 {
            amount,
            payment_hash,
            result,
        }) => match result {
            Err(error) => match classify_pay(raw_pay_error(&error), fail_stop.is_set()) {
                PayOutcome::Halt => return Err(fail_stop_cause(fail_stop, Some(&error))),
                PayOutcome::Refused(_) => {
                    let (outcome, status, tag) = classify_sweep_pay_error(&error);
                    log::info!("auto-sweep: send refused ({tag})");
                    sweep_rt.on_terminal_send(now, generation, outcome, status);
                }
            },
            Ok(_attempt) => {
                log::info!("auto-sweep: handed over ({} msat)", amount.0);
                sweep_rt.on_handed_over(now, generation, payment_hash);
                if tasks.follow_send.is_none() {
                    tasks.follow_send = Some(spawn_follow_send(
                        runtime,
                        wallet,
                        amount,
                        FollowOwner::Sweep { generation },
                        payment_hash,
                        None,
                        fail_stop.clone(),
                    ));
                }
            }
        },
    }
    Ok(())
}

#[inline(never)]
fn finish_follow_send(
    wallet: &Wallet,
    tasks: &mut WalletTasks,
    send_loop: &mut SendLoop,
    sweep_rt: &mut SweepRuntime,
    now: Duration,
    waker: &Waker,
    fail_stop: &FailStopCell,
) -> Result<(), FollowHalt> {
    let Some((following, joined)) =
        take_ended(&mut tasks.follow_send, |task| &mut task.handle, waker)
    else {
        return Ok(());
    };
    let parse_ticket = match following.owner {
        FollowOwner::Bump => {
            let outcome = match joined {
                Err(_) => {
                    let outcome = BumpAnswer::Failed(NoBump::Unknown);
                    log_bump_end(&outcome, Some("FollowJoinError"));
                    outcome
                }
                Ok(FollowOutput::Bolt11 { .. } | FollowOutput::OnChain(_)) => {
                    BumpAnswer::Failed(NoBump::Unknown)
                }
                Ok(FollowOutput::Bump(end)) => followed_bump(end, fail_stop)?,
            };
            if let Some(ticket) = following.ui_ticket {
                offer_send(
                    &mut send_loop.outbox,
                    ticket,
                    Answer::Bumped { outcome, ticket },
                );
            }
            return Ok(());
        }
        FollowOwner::Pay { parse_ticket } => parse_ticket,
        FollowOwner::Sweep { generation } => {
            let outcome = match joined {
                Err(_) => {
                    followed_bolt11(wallet, Msat(0), RawFollowOutcome::Joined, None, fail_stop)?
                }
                Ok(FollowOutput::Bolt11 { amount, ended }) => {
                    let raw = match &ended {
                        Err(error) => RawFollowOutcome::Error(raw_follow_error(error)),
                        Ok(end) => RawFollowOutcome::End(raw_send_end(*end)),
                    };
                    followed_bolt11(wallet, amount, raw, ended.err(), fail_stop)?
                }
                Ok(FollowOutput::Bump(_) | FollowOutput::OnChain(_)) => Err(NoSend::Unknown),
            };
            match outcome {
                Ok(SentPayment::Bolt11 { amount, .. }) => {
                    log::info!("auto-sweep: succeeded ({} msat)", amount.0);
                    sweep_rt.on_terminal_send(
                        now,
                        generation,
                        SweepSendOutcome::Succeeded,
                        SweepStatus::Sent { amount },
                    );
                }
                Err(NoSend::Failed { .. }) => {
                    log::info!("auto-sweep: payment failed while following");
                    sweep_rt.on_terminal_send(
                        now,
                        generation,
                        SweepSendOutcome::FailedTransient(SweepStatusReason::CouldNotRoute),
                        SweepStatus::Refused(SweepStatusReason::CouldNotRoute),
                    );
                }
                Ok(SentPayment::OnChain { .. }) | Err(_) => {
                    log::warn!("auto-sweep: follow ended ambiguously; holding unresolved");
                    sweep_rt.on_unfollowed(generation);
                }
            }
            return Ok(());
        }
    };
    let outcome = match joined {
        Err(_) => followed_bolt11(wallet, Msat(0), RawFollowOutcome::Joined, None, fail_stop)?,
        Ok(FollowOutput::Bolt11 { amount, ended }) => {
            let raw = match &ended {
                Err(error) => RawFollowOutcome::Error(raw_follow_error(error)),
                Ok(end) => RawFollowOutcome::End(raw_send_end(*end)),
            };
            followed_bolt11(wallet, amount, raw, ended.err(), fail_stop)?
        }
        Ok(FollowOutput::Bump(_)) => Err(NoSend::Unknown),
        Ok(FollowOutput::OnChain(end)) => followed_onchain(end, fail_stop)?,
    };
    send_loop.slot.finish(parse_ticket, &outcome);
    if let Some(ticket) = following.ui_ticket {
        offer_send(
            &mut send_loop.outbox,
            ticket,
            Answer::Sent { outcome, ticket },
        );
    }
    Ok(())
}

fn followed_bolt11(
    wallet: &Wallet,
    amount: Msat,
    raw: RawFollowOutcome,
    error: Option<FollowError>,
    fail_stop: &FailStopCell,
) -> Result<Result<SentPayment, NoSend>, FollowHalt> {
    Ok(match classify_follow(raw, amount, fail_stop.is_set()) {
        FollowOutcome::Halt(SendHalt::EventsEnded) => {
            if let Some(FollowError::Ended { source, .. }) = error {
                return Err(FollowHalt::EventsEnded(source));
            }
            if let Some(ended) = wallet.events_ended() {
                return Err(FollowHalt::EventsEnded(ended));
            }
            Err(NoSend::Unknown)
        }
        FollowOutcome::Halt(SendHalt::FailStopped) => {
            let pay_source = match &error {
                Some(FollowError::Payment(pay)) => Some(pay),
                _ => None,
            };
            return Err(FollowHalt::FailStopped(fail_stop_cause(
                fail_stop, pay_source,
            )));
        }
        FollowOutcome::Refused(refusal) => {
            if !matches!(refusal, NoSend::Failed { .. }) {
                log_refusal(refusal);
            }
            Err(refusal)
        }
        FollowOutcome::Sent(sent) => Ok(sent),
    })
}

/// The follower has logged its own end, as an abort can drop the result before the node reads it.
fn followed_onchain(
    end: OnchainFollowEnd,
    fail_stop: &FailStopCell,
) -> Result<Result<SentPayment, NoSend>, FollowHalt> {
    if fail_stop.is_set() {
        let carried = match end {
            OnchainFollowEnd::FailStopped(stop) => stop,
            _ => None,
        };
        return Err(FollowHalt::FailStopped(onchain_stop_cause(
            fail_stop, carried,
        )));
    }
    match end {
        OnchainFollowEnd::EventsEnded(ended) => Err(FollowHalt::EventsEnded(ended)),
        OnchainFollowEnd::FailStopped(stop) => {
            Err(FollowHalt::FailStopped(onchain_stop_cause(fail_stop, stop)))
        }
        OnchainFollowEnd::Refused(refusal) => Ok(Err(refusal)),
        OnchainFollowEnd::Sent(sent) => Ok(Ok(sent)),
    }
}

fn onchain_stop_cause(
    fail_stop: &FailStopCell,
    carried: Option<BoundedFailStop>,
) -> FailStopReason {
    fail_stop.observe(carried)
}

fn signed_send_outcome(
    payment: &OnchainPayment,
    signed: SignedSend<tender_node::bitcoin::Txid>,
) -> Result<SentPayment, NoSend> {
    match signed.state {
        SignedState::Confirmed { .. } | SignedState::Confirming => Ok(SentPayment::OnChain {
            amount: payment.effective_amount().map(|sat| Sats(sat.0)),
            fee: SendFee::from(
                signed
                    .version
                    .cost
                    .map(|cost| Msat(cost.fee.0.saturating_mul(1_000))),
            ),
            txid: UiTxid(signed.version.txid.to_byte_array()),
        }),
        SignedState::Conflicted => Err(NoSend::OnchainConflicted),
    }
}

fn bumped_payment(payment: &OnchainPayment) -> Option<BumpedPayment> {
    let OnchainSendState::Signed(SignedSend { version, .. }) = payment.state else {
        return None;
    };
    Some(BumpedPayment {
        amount: payment.effective_amount().map(|sat| Sats(sat.0)),
        fee: version.cost.map(|cost| Sats(cost.fee.0)),
        txid: UiTxid(version.txid.to_byte_array()),
    })
}

fn log_direct_bump_on_drain(payment: &OnchainPayment, prior_txid: tender_node::bitcoin::Txid) {
    match payment.state {
        OnchainSendState::Signed(SignedSend {
            state: SignedState::Confirmed { .. },
            ..
        }) => {
            if let Some(confirmed) = bumped_payment(payment) {
                log_bump_end(&BumpAnswer::Confirmed(confirmed), None);
            }
        }
        OnchainSendState::Signed(SignedSend {
            state: SignedState::Confirming,
            version,
        }) => {
            if version.txid != prior_txid
                && let Some(bumped) = bumped_payment(payment)
            {
                log_bump_end(&BumpAnswer::Bumped(bumped), None);
            } else {
                log_bump_end(
                    &BumpAnswer::Failed(NoBump::Unknown),
                    Some("UnchangedDirectTxid"),
                );
            }
        }
        OnchainSendState::Signed(SignedSend {
            state: SignedState::Conflicted,
            ..
        })
        | OnchainSendState::Failed(_)
        | OnchainSendState::Negotiating => {
            log_bump_end(&BumpAnswer::Failed(NoBump::NotConfirming), None);
        }
    }
}

fn classify_onchain_read_fail_stop(reason: &OnchainSendReason) -> Option<FailStopReason> {
    (raw_onchain_read_error(reason) == RawOnchainReadError::FailStopped)
        .then(|| carried_stop(reason).map_or(FailStopReason::Unrecorded, FailStopReason::Recorded))
}

/// Where a finished hand-over leaves its send.
fn hand_over_end(
    result: &Result<HandOver, Stopped<FailStopReason, HandOver>>,
    fail_stopped: bool,
) -> OnchainHandOver {
    match result {
        Err(Stopped { cause, .. }) => OnchainHandOver::FailStopped(cause.clone().into_recorded()),
        Ok(Err(error)) => {
            match classify_onchain_send(&raw_onchain_reason(error.reason()), fail_stopped) {
                PayOutcome::Halt => OnchainHandOver::FailStopped(carried_stop(error.reason())),
                PayOutcome::Refused(refusal) => OnchainHandOver::Refused(refusal),
            }
        }
        Ok(Ok((_, payment))) => {
            if fail_stopped {
                return OnchainHandOver::FailStopped(None);
            }
            match payment.state {
                OnchainSendState::Failed(reason) => {
                    OnchainHandOver::Refused(NoSend::OnchainFailed {
                        reason: onchain_fail_reason(reason),
                    })
                }
                OnchainSendState::Negotiating => OnchainHandOver::Negotiating,
                OnchainSendState::Signed(signed) => match signed_send_outcome(payment, signed) {
                    Ok(sent) => OnchainHandOver::Sent(sent),
                    Err(refusal) => OnchainHandOver::Refused(refusal),
                },
            }
        }
    }
}

fn finish_receive(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    outbox: &mut Outbox<Answer>,
    waker: &Waker,
    fail_stop: &FailStopCell,
    network: tender_fw_config::Network,
) -> Result<(), FailStopReason> {
    let Some((Receiving { amount, ticket, .. }, joined)) =
        take_ended(&mut tasks.receive, |receiving| &mut receiving.handle, waker)
    else {
        return Ok(());
    };
    let made = flattened(joined);
    let payment_hash = made.as_ref().ok().map(|made| made.invoice.payment_hash());
    let invoice = invoice(made, amount, ticket, network);
    let shows = payment_hash.filter(|_| invoice.is_ok());
    let offered = offer(outbox, ticket, Answer::Invoice { ticket, invoice });
    if let (Some(payment_hash), Some(Offered::Held)) = (shows, offered) {
        unfollow_or_fail_stop(
            runtime,
            &mut tasks.follow,
            |following| &mut following.handle,
            fail_stop,
        )?;
        tasks.follow = Some(follow(runtime, wallet, ticket, payment_hash));
    }
    Ok(())
}

fn offer_page(
    outbox: &mut Outbox<Answer>,
    ticket: Ticket,
    page: Result<tender_fw_ui::ActivityPage, NoActivity>,
) {
    match outbox.offer(ticket, Answer::Activity { page, ticket }) {
        Err(error) => log::warn!("holding an activity page: {error}"),
        Ok(Offered::Held) => {}
        Ok(Offered::Superseded) => log::info!("activity page for ticket {} superseded", ticket.0),
    }
}

fn offer_estimate(outbox: &mut Outbox<Answer>, ticket: Ticket, estimate: FeeEstimate) {
    match outbox.offer(ticket, Answer::EstimatedFee { estimate, ticket }) {
        Ok(Offered::Held) => {}
        Ok(Offered::Superseded) => log::info!("fee estimate for ticket {} superseded", ticket.0),
        Err(error) => log::warn!("holding a fee estimate: {error}"),
    }
}

fn offer_send(outbox: &mut Outbox<Answer>, ticket: Ticket, answer: Answer) {
    match outbox.offer(ticket, answer) {
        Ok(Offered::Held) => {}
        Ok(Offered::Superseded) => log::info!("send answer for ticket {} superseded", ticket.0),
        Err(error) => log::warn!("holding a send's answer: {error}"),
    }
}

struct RunningClock {
    since: Instant,
    logged: Instant,
}

impl RunningClock {
    const fn since(since: Instant) -> Self {
        Self {
            since,
            logged: since,
        }
    }
}

fn tick_balance<R: RuntimeHost, U: UiBridge>(
    host: &R,
    wallet: &Wallet,
    reader: &BalanceReader,
    running: &mut Running,
    ui: &U,
    status: &WalletStatus,
    clock: &mut RunningClock,
) {
    let balance_update = reader.take().map(|read| match read {
        Ok(balance) => BalanceRead::Read(balance),
        Err(error) => {
            log::warn!("reading the balance from VSS: {}", chain(&error));
            BalanceRead::Failed
        }
    });
    let was_routing_paused = running.routing_paused();
    let tick = running.on_tick(
        status_sample(status, was_routing_paused),
        clock.since.elapsed(),
        balance_update,
    );
    match (was_routing_paused, status.rgs_sync) {
        (false, RgsSyncStatus::Rejected(err)) => {
            log::warn!("RGS snapshot rejected (routing paused): {err}");
        }
        (true, RgsSyncStatus::Synced { timestamp }) => {
            log::info!("RGS snapshot accepted (timestamp {timestamp}); routing resumed");
        }
        _ => {}
    }
    if tick.trigger_balance {
        reader.trigger();
    }
    if let Some(readings) = tick.report {
        ui.report(Report::Running(readings));
    }
    if clock.logged.elapsed() >= STATUS_INTERVAL {
        log_status(host, wallet, status, running);
        clock.logged = Instant::now();
    }
}

/// Tells main, which owns Wi-Fi, whether to probe the link (spec 02).
fn note_offline(flag: &AtomicBool, status: &WalletStatus, running: &Running, since: Instant) {
    let now = Time(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    );
    let synced = running.last_balance().synced;
    let lost = offline(status.lsp_connected, synced, now, since.elapsed());
    // Relaxed: the flag publishes no other memory.
    flag.store(lost, Ordering::Relaxed);
}

#[inline(never)]
fn spawn_activity(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    PendingActivity { cursor, ticket }: PendingActivity,
) -> Listing {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        // Type-erased so the read's state inflates no frame and avoids `Send` solver overflow.
        let work: core::pin::Pin<Box<dyn core::future::Future<Output = PageResult> + Send + '_>> =
            Box::pin(wallet.activity(cursor));
        work.await
    });
    Listing { handle, ticket }
}

fn spawn_parse(runtime: &Runtime, wallet: &Arc<Wallet>, ticket: Ticket, raw: &ScanText) -> Parsing {
    let wallet = Arc::clone(wallet);
    let raw = raw.as_str().to_owned();
    let handle = runtime.spawn(async move {
        let found = wallet
            .parse_destination(raw)
            .await
            .map_err(ParseFailure::Destination)?;
        let payable = match found {
            Destination::Bolt11(payable) => payable,
            found @ (Destination::Lnurl(_) | Destination::OnChain(_)) => return Ok(found),
        };
        // Before preflight, which refuses a channelless node first.
        if reject_zero_amount(payable.invoice().amount_milli_satoshis().map(Msat)).is_err() {
            return Err(ParseFailure::ZeroAmount);
        }
        // Refuses at scan time what `Wallet::send` would refuse; it still checks at `Pay`.
        wallet
            .preflight_send(&payable, None, None)
            .await
            .map_err(|error| ParseFailure::Preflight(Box::new(error)))?;
        Ok(Destination::Bolt11(payable))
    });
    Parsing { handle, ticket }
}

#[inline(never)]
fn spawn_bolt11_send_all(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    payable: Payable,
    parse_ticket: Ticket,
    ticket: Ticket,
) -> Estimating {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        let work: Pin<
            Box<dyn Future<Output = Result<SendAllPlan, Bolt11SendAllError>> + Send + '_>,
        > = Box::pin(wallet.prepare_bolt11_send_all(&payable, None));
        QuoteOutput::Bolt11SendAll {
            parse_ticket,
            result: work.await,
        }
    });
    Estimating {
        handle,
        kind: QuoteKind::Bolt11SendAll,
        ticket,
    }
}

fn spawn_estimate(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    payable: Payable,
    amount: Option<Msat>,
    max_fee: Msat,
    ticket: Ticket,
) -> Estimating {
    let wallet = Arc::clone(wallet);
    let amount_arg = amount.map(|msat| tender_node::Msat(msat.0));
    let fee_arg = Some(MaxRoutingFee(tender_node::Msat(max_fee.0)));
    let handle = runtime.spawn(async move {
        QuoteOutput::Lightning(
            wallet
                .estimate_routing_fee(&payable, amount_arg, fee_arg)
                .await,
        )
    });
    Estimating {
        handle,
        kind: QuoteKind::Lightning,
        ticket,
    }
}

#[inline(never)]
fn spawn_preflight_tiers(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    address: Address<NetworkUnchecked>,
    amount: SendAmount,
    duplicate: DuplicateSend,
    ticket: Ticket,
) -> Estimating {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        QuoteOutput::OnchainTiers(
            wallet
                .preflight_onchain_tiers(address, amount, duplicate)
                .await,
        )
    });
    Estimating {
        handle,
        kind: QuoteKind::OnchainTiers,
        ticket,
    }
}

#[inline(never)]
fn spawn_preflight_custom(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    address: Address<NetworkUnchecked>,
    amount: SendAmount,
    rate: SatPerKvb,
    duplicate: DuplicateSend,
    ticket: Ticket,
) -> Estimating {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        let selection = FeeSelection::Custom(NamedRate {
            rate,
            below_estimate: true,
        });
        QuoteOutput::OnchainCustom {
            rate,
            result: wallet
                .preflight_onchain(address, amount, selection, duplicate)
                .await,
        }
    });
    Estimating {
        handle,
        kind: QuoteKind::OnchainCustom,
        ticket,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "spawning Wallet::send needs runtime, wallet, validated send fields, and tickets"
)]
fn spawn_send(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    payable: Payable,
    payment_hash: PaymentHash,
    amount: Msat,
    override_amount: Option<Msat>,
    max_fee: Msat,
    parse_ticket: Ticket,
    ticket: Ticket,
) -> Sending {
    let wallet = Arc::clone(wallet);
    let amount_arg = override_amount.map(|msat| tender_node::Msat(msat.0));
    let fee_arg = Some(MaxRoutingFee(tender_node::Msat(max_fee.0)));
    let handle = runtime.spawn(async move {
        let result = wallet.send(payable, amount_arg, fee_arg).await;
        Box::new(SendOutput::Bolt11 {
            amount,
            payment_hash,
            result,
        })
    });
    Sending {
        handle,
        owner: SendOwner::Pay {
            parse_ticket,
            ticket,
        },
    }
}

#[inline(never)]
fn spawn_sweep_send(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    generation: u64,
    prepared: crate::sweep::RedactedPreparedSend,
) -> Sending {
    let wallet = Arc::clone(wallet);
    let prepared = prepared.0;
    let amount = Msat(prepared.amount.0);
    let payment_hash = prepared.payable.invoice().payment_hash();
    let max_fee = Some(prepared.max_fee);
    let payable = prepared.payable;
    let handle = runtime.spawn(async move {
        let result = wallet.send(payable, None, max_fee).await;
        Box::new(SendOutput::Bolt11 {
            amount,
            payment_hash,
            result,
        })
    });
    Sending {
        handle,
        owner: SendOwner::Sweep {
            generation,
            payment_hash,
        },
    }
}

#[inline(never)]
fn spawn_send_onchain(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    fail_stop: &FailStopCell,
    OnchainAttempt {
        address,
        amount,
        duplicate,
        fee_rate,
        id,
    }: OnchainAttempt,
    parse_ticket: Ticket,
    ticket: Ticket,
) -> Sending {
    let wallet = Arc::clone(wallet);
    let fail_stop = fail_stop.clone();
    let handle = runtime.spawn(async move {
        let wake = fail_stop.notified();
        // Boxed and type-erased, as `spawn_activity`'s read is.
        let work: Pin<Box<dyn Future<Output = HandOver> + Send + '_>> =
            Box::pin(wallet.send_onchain(id, address, amount, fee_rate, duplicate));
        let result = Box::new(until_fail_stop(work, wake, || fail_stop.check()).await);
        Box::new(SendOutput::OnChain { id, result })
    });
    Sending {
        handle,
        owner: SendOwner::Pay {
            parse_ticket,
            ticket,
        },
    }
}

#[inline(never)]
fn spawn_follow_onchain(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    fail_stop: &FailStopCell,
    id: OnchainSendId,
    parse_ticket: Ticket,
    ui_ticket: Option<Ticket>,
) -> FollowingSend {
    let wallet = Arc::clone(wallet);
    let fail_stop = fail_stop.clone();
    let handle = runtime.spawn(async move {
        let wake = fail_stop.notified();
        let work = wallet.follow_onchain(id, Some(ONCHAIN_REPOLL));
        let end = classify_follow_onchain(
            until_fail_stop(work, wake, || fail_stop.check()).await,
            fail_stop.is_set(),
        );
        match &end {
            OnchainFollowEnd::EventsEnded(_) | OnchainFollowEnd::FailStopped(_) => {}
            OnchainFollowEnd::Refused(refusal) => log_onchain_end(&Err(*refusal)),
            OnchainFollowEnd::Sent(sent) => log_onchain_end(&Ok(*sent)),
        }
        FollowOutput::OnChain(end)
    });
    FollowingSend {
        handle,
        owner: FollowOwner::Pay { parse_ticket },
        ui_ticket,
    }
}

type FollowOnchainResult = Result<OnchainSendEnd, FollowOnchainError>;

fn classify_follow_onchain(
    result: Result<FollowOnchainResult, Stopped<FailStopReason, FollowOnchainResult>>,
    fail_stopped: bool,
) -> OnchainFollowEnd {
    let outcome = match result {
        Err(Stopped { cause, .. }) => return OnchainFollowEnd::FailStopped(cause.into_recorded()),
        Ok(outcome) => outcome,
    };
    if fail_stopped {
        let carried = match outcome {
            Err(FollowOnchainError::Send(error)) => carried_stop(error.reason()),
            _ => None,
        };
        return OnchainFollowEnd::FailStopped(carried);
    }
    match outcome {
        Ok(OnchainSendEnd::Failed { reason, .. }) => {
            OnchainFollowEnd::Refused(NoSend::OnchainFailed {
                reason: onchain_fail_reason(reason),
            })
        }
        Ok(OnchainSendEnd::Signed { payment, signed }) => {
            match signed_send_outcome(&payment, signed) {
                Ok(sent) => OnchainFollowEnd::Sent(sent),
                Err(refusal) => OnchainFollowEnd::Refused(refusal),
            }
        }
        Err(FollowOnchainError::Ended { source, .. }) => OnchainFollowEnd::EventsEnded(source),
        Err(FollowOnchainError::NoSend { .. }) => OnchainFollowEnd::Refused(NoSend::Unknown),
        Err(FollowOnchainError::Send(error)) => {
            if let Some(stop) = classify_onchain_read_fail_stop(error.reason()) {
                OnchainFollowEnd::FailStopped(stop.into_recorded())
            } else {
                OnchainFollowEnd::Refused(NoSend::Unknown)
            }
        }
    }
}

type OnchainRead = (
    Result<Option<RawOnchainPayment>, RawOnchainReadError>,
    Option<BoundedFailStop>,
);

// Out of line and boxed, so Tender's read and record stay off the caller's frame.
#[inline(never)]
fn read_onchain(
    wallet: &Wallet,
    id: OnchainSendId,
) -> Pin<Box<dyn Future<Output = OnchainRead> + Send + '_>> {
    // Type-erased, so the read's poll is not inlined here.
    let work: Pin<
        Box<dyn Future<Output = Result<Option<OnchainPayment>, OnchainSendError>> + Send + '_>,
    > = Box::pin(wallet.onchain_payment(id));
    Box::pin(async move {
        match work.await {
            Ok(payment) => (Ok(payment.as_ref().map(raw_onchain_payment)), None),
            Err(error) => (
                Err(raw_onchain_read_error(error.reason())),
                carried_stop(error.reason()),
            ),
        }
    })
}

#[inline(never)]
fn spawn_read_bump(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    id: OnchainSendId,
    ticket: Ticket,
) -> Estimating {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        let read = read_onchain(&wallet, id).await;
        QuoteOutput::BumpRead {
            id: UiOnchainSendId(id.0),
            read,
        }
    });
    Estimating {
        handle,
        kind: QuoteKind::BumpRead,
        ticket,
    }
}

#[inline(never)]
fn spawn_bump_onchain(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    fail_stop: &FailStopCell,
    id: OnchainSendId,
    fee_rate: SatPerKvb,
    ticket: Ticket,
) -> Sending {
    // Subscribe before reading baseline or calling bump_onchain so no event is missed.
    let events = wallet.subscribe();
    let wallet = Arc::clone(wallet);
    let fail_stop = fail_stop.clone();
    let handle = runtime.spawn(async move {
        let hand_over = run_bump_hand_over(&wallet, &fail_stop, id, fee_rate).await;
        Box::new(SendOutput::Bump(Box::new(BumpSendOutput {
            events,
            hand_over,
        })))
    });
    Sending {
        handle,
        owner: SendOwner::Bump { ticket },
    }
}

fn baseline_decision(baseline: OnchainRead) -> Result<UiTxid, BumpHandOver> {
    match baseline {
        (Err(RawOnchainReadError::FailStopped), stop) => Err(BumpHandOver::BaselineFailStop(stop)),
        (Err(RawOnchainReadError::Other), _) => Err(BumpHandOver::BaselineRefused {
            error: NoBump::Refused,
            raw: "BaselineReadError",
        }),
        (Ok(None), _) => Err(BumpHandOver::BaselineRefused {
            error: NoBump::NotConfirming,
            raw: "BaselineMissing",
        }),
        (Ok(Some(RawOnchainPayment::Failed)), _) => Err(BumpHandOver::BaselineRefused {
            error: NoBump::NotConfirming,
            raw: "BaselineFailed",
        }),
        (Ok(Some(RawOnchainPayment::Negotiating)), _) => Err(BumpHandOver::BaselineRefused {
            error: NoBump::NotConfirming,
            raw: "BaselineNegotiating",
        }),
        (
            Ok(Some(RawOnchainPayment::Signed {
                state: SignedState::Confirmed { .. },
                amount,
                fee,
                txid,
                ..
            })),
            _,
        ) => Err(BumpHandOver::AlreadyConfirmed(BumpedPayment {
            amount,
            fee,
            txid,
        })),
        (
            Ok(Some(RawOnchainPayment::Signed {
                state: SignedState::Confirming,
                txid,
                ..
            })),
            _,
        ) => Ok(txid),
        (
            Ok(Some(RawOnchainPayment::Signed {
                state: SignedState::Conflicted,
                ..
            })),
            _,
        ) => Err(BumpHandOver::BaselineRefused {
            error: NoBump::NotConfirming,
            raw: "BaselineConflicted",
        }),
    }
}

async fn run_bump_hand_over(
    wallet: &Wallet,
    fail_stop: &FailStopCell,
    id: OnchainSendId,
    fee_rate: SatPerKvb,
) -> BumpHandOver {
    let wake = fail_stop.notified();
    let baseline = match until_fail_stop(read_onchain(wallet, id), wake, || fail_stop.check()).await
    {
        Err(Stopped { cause, .. }) => return BumpHandOver::Stopped(cause),
        Ok(read) => read,
    };
    let baseline_txid = match baseline_decision(baseline) {
        Err(early) => return early,
        Ok(txid) => txid,
    };
    let wake = fail_stop.notified();
    let work: Pin<Box<dyn Future<Output = BumpCall> + Send + '_>> =
        Box::pin(wallet.bump_onchain(id, fee_rate));
    let result = Box::new(until_fail_stop(work, wake, || fail_stop.check()).await);
    BumpHandOver::Called {
        baseline_txid,
        result,
    }
}

enum BumpHandOverAction {
    Answer {
        outcome: BumpAnswer,
        raw: Option<&'static str>,
    },
    Follow {
        payment: Box<OnchainPayment>,
        prior_txid: tender_node::bitcoin::Txid,
    },
    Halt(FailStopReason),
}

fn classify_bump_hand_over(
    hand_over: BumpHandOver,
    fail_stop: &FailStopCell,
) -> BumpHandOverAction {
    if let Some(cause) = fail_stop.check() {
        return BumpHandOverAction::Halt(cause);
    }
    match hand_over {
        BumpHandOver::AlreadyConfirmed(payment) => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Confirmed(payment),
            raw: None,
        },
        BumpHandOver::BaselineFailStop(stop) => {
            BumpHandOverAction::Halt(onchain_stop_cause(fail_stop, stop))
        }
        BumpHandOver::BaselineRefused { error, raw } => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(error),
            raw: Some(raw),
        },
        BumpHandOver::Called {
            baseline_txid,
            result,
        } => match *result {
            Err(Stopped { cause, .. }) => BumpHandOverAction::Halt(cause),
            Ok(Err(error)) => classify_bump_reason(error.reason(), fail_stop),
            Ok(Ok(payment)) => BumpHandOverAction::Follow {
                payment: Box::new(payment),
                prior_txid: tender_node::bitcoin::Txid::from_byte_array(baseline_txid.0),
            },
        },
        BumpHandOver::Stopped(cause) => BumpHandOverAction::Halt(cause),
    }
}

enum RawBumpReason {
    BumpInProgress,
    CannotBumpDirect(RawOnchainNodeError),
    CannotBumpSplice(RawOnchainNodeError),
    ChannelUnusable,
    CloseUnresolved,
    DirectVersionExhausted,
    Entropy,
    FailStopped,
    FeeRateBelowMinimum {
        min: UiSatPerKvb,
    },
    InsufficientFunds,
    Lost,
    NotBumpable,
    NotConfirming(RawOnchainPayment),
    NotFound,
    Offline,
    SignedUnrecorded,
    SlotTaken,
    StateUnknown,
    Unfinished,
    Unread(RawOnchainNodeError),
    Unrecorded,
    Unsettled {
        source: RawOnchainNodeError,
        why: Box<Self>,
    },
}

fn raw_bump_reason(reason: &BumpOnchainReason) -> RawBumpReason {
    match reason {
        BumpOnchainReason::BumpInProgress { .. } => RawBumpReason::BumpInProgress,
        BumpOnchainReason::CannotBumpDirect { source, .. } => {
            RawBumpReason::CannotBumpDirect(raw_onchain_node_error(*source))
        }
        BumpOnchainReason::CannotBumpSplice { source, .. } => {
            RawBumpReason::CannotBumpSplice(raw_onchain_node_error(*source))
        }
        BumpOnchainReason::ChannelUnusable => RawBumpReason::ChannelUnusable,
        BumpOnchainReason::CloseUnresolved => RawBumpReason::CloseUnresolved,
        BumpOnchainReason::DirectVersionExhausted => RawBumpReason::DirectVersionExhausted,
        BumpOnchainReason::Entropy(_) => RawBumpReason::Entropy,
        BumpOnchainReason::FailStopped(_) => RawBumpReason::FailStopped,
        BumpOnchainReason::FeeRateBelowMinimum { min, .. } => RawBumpReason::FeeRateBelowMinimum {
            min: ui_sat_per_kvb(min.sat_per_kvb()),
        },
        BumpOnchainReason::InsufficientFunds { .. } => RawBumpReason::InsufficientFunds,
        BumpOnchainReason::Lost(_) => RawBumpReason::Lost,
        BumpOnchainReason::NotBumpable { .. } => RawBumpReason::NotBumpable,
        BumpOnchainReason::NotConfirming { existing } => {
            RawBumpReason::NotConfirming(raw_onchain_payment(existing))
        }
        BumpOnchainReason::NotFound => RawBumpReason::NotFound,
        BumpOnchainReason::Offline => RawBumpReason::Offline,
        BumpOnchainReason::SignedUnrecorded(_) => RawBumpReason::SignedUnrecorded,
        BumpOnchainReason::SlotTaken { .. } => RawBumpReason::SlotTaken,
        BumpOnchainReason::StateUnknown { .. } => RawBumpReason::StateUnknown,
        BumpOnchainReason::Unfinished(_) => RawBumpReason::Unfinished,
        BumpOnchainReason::Unread(source) => RawBumpReason::Unread(raw_settle_error(source)),
        BumpOnchainReason::Unrecorded(_) => RawBumpReason::Unrecorded,
        BumpOnchainReason::Unsettled { source, why } => RawBumpReason::Unsettled {
            source: raw_settle_error(source),
            why: Box::new(raw_bump_reason(why)),
        },
    }
}

const fn raw_bump_reason_tag(reason: &RawBumpReason) -> &'static str {
    match reason {
        RawBumpReason::BumpInProgress => "BumpInProgress",
        RawBumpReason::CannotBumpDirect(_) => "CannotBumpDirect",
        RawBumpReason::CannotBumpSplice(_) => "CannotBumpSplice",
        RawBumpReason::ChannelUnusable => "ChannelUnusable",
        RawBumpReason::CloseUnresolved => "CloseUnresolved",
        RawBumpReason::DirectVersionExhausted => "DirectVersionExhausted",
        RawBumpReason::Entropy => "Entropy",
        RawBumpReason::FailStopped => "FailStopped",
        RawBumpReason::FeeRateBelowMinimum { .. } => "FeeRateBelowMinimum",
        RawBumpReason::InsufficientFunds => "InsufficientFunds",
        RawBumpReason::Lost => "Lost",
        RawBumpReason::NotBumpable => "NotBumpable",
        RawBumpReason::NotConfirming(_) => "NotConfirming",
        RawBumpReason::NotFound => "NotFound",
        RawBumpReason::Offline => "Offline",
        RawBumpReason::SignedUnrecorded => "SignedUnrecorded",
        RawBumpReason::SlotTaken => "SlotTaken",
        RawBumpReason::StateUnknown => "StateUnknown",
        RawBumpReason::Unfinished => "Unfinished",
        RawBumpReason::Unread(_) => "Unread",
        RawBumpReason::Unrecorded => "Unrecorded",
        RawBumpReason::Unsettled { .. } => "Unsettled",
    }
}

fn raw_bump_is_fail_stop(reason: &RawBumpReason) -> bool {
    match reason {
        RawBumpReason::CannotBumpDirect(node)
        | RawBumpReason::CannotBumpSplice(node)
        | RawBumpReason::Unread(node) => *node == RawOnchainNodeError::FailStopped,
        RawBumpReason::FailStopped => true,
        RawBumpReason::Unsettled { source, why } => {
            *source == RawOnchainNodeError::FailStopped || raw_bump_is_fail_stop(why)
        }
        RawBumpReason::BumpInProgress
        | RawBumpReason::ChannelUnusable
        | RawBumpReason::CloseUnresolved
        | RawBumpReason::DirectVersionExhausted
        | RawBumpReason::Entropy
        | RawBumpReason::FeeRateBelowMinimum { .. }
        | RawBumpReason::InsufficientFunds
        | RawBumpReason::Lost
        | RawBumpReason::NotBumpable
        | RawBumpReason::NotConfirming(_)
        | RawBumpReason::NotFound
        | RawBumpReason::Offline
        | RawBumpReason::SignedUnrecorded
        | RawBumpReason::SlotTaken
        | RawBumpReason::StateUnknown
        | RawBumpReason::Unfinished
        | RawBumpReason::Unrecorded => false,
    }
}

fn classify_raw_bump_reason(
    reason: &RawBumpReason,
    carried_stop: Option<BoundedFailStop>,
    fail_stop: &FailStopCell,
) -> BumpHandOverAction {
    if raw_bump_is_fail_stop(reason) {
        return BumpHandOverAction::Halt(onchain_stop_cause(fail_stop, carried_stop));
    }
    let raw = Some(raw_bump_reason_tag(reason));
    match reason {
        RawBumpReason::BumpInProgress => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::BumpInProgress),
            raw,
        },
        RawBumpReason::CannotBumpDirect(_)
        | RawBumpReason::CannotBumpSplice(_)
        | RawBumpReason::Entropy
        | RawBumpReason::Unrecorded => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::Refused),
            raw,
        },
        RawBumpReason::ChannelUnusable => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::ChannelUnusable),
            raw,
        },
        RawBumpReason::CloseUnresolved => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::CloseUnresolved),
            raw,
        },
        RawBumpReason::DirectVersionExhausted | RawBumpReason::NotBumpable => {
            BumpHandOverAction::Answer {
                outcome: BumpAnswer::Failed(NoBump::NotBumpable),
                raw,
            }
        }
        RawBumpReason::FailStopped => {
            BumpHandOverAction::Halt(onchain_stop_cause(fail_stop, carried_stop))
        }
        RawBumpReason::FeeRateBelowMinimum { min } => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::RateTooLow { min: *min }),
            raw,
        },
        RawBumpReason::InsufficientFunds => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::InsufficientFunds),
            raw,
        },
        RawBumpReason::Lost
        | RawBumpReason::SignedUnrecorded
        | RawBumpReason::Unfinished
        | RawBumpReason::Unread(_)
        | RawBumpReason::Unsettled { .. } => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::Unknown),
            raw,
        },
        RawBumpReason::NotConfirming(existing) => match existing {
            RawOnchainPayment::Signed {
                state: SignedState::Confirmed { .. },
                amount,
                fee,
                txid,
                ..
            } => BumpHandOverAction::Answer {
                outcome: BumpAnswer::Confirmed(BumpedPayment {
                    amount: *amount,
                    fee: *fee,
                    txid: *txid,
                }),
                raw: None,
            },
            RawOnchainPayment::Failed
            | RawOnchainPayment::Negotiating
            | RawOnchainPayment::Signed { .. } => BumpHandOverAction::Answer {
                outcome: BumpAnswer::Failed(NoBump::NotConfirming),
                raw,
            },
        },
        RawBumpReason::NotFound => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::NotConfirming),
            raw,
        },
        RawBumpReason::Offline => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::Offline),
            raw,
        },
        RawBumpReason::SlotTaken | RawBumpReason::StateUnknown => BumpHandOverAction::Answer {
            outcome: BumpAnswer::Failed(NoBump::Busy),
            raw,
        },
    }
}

fn carried_bump_stop(reason: &BumpOnchainReason) -> Option<BoundedFailStop> {
    match reason {
        BumpOnchainReason::FailStopped(stop) => Some(BoundedFailStop::from_stop(stop)),
        BumpOnchainReason::Unsettled { why, .. } => carried_bump_stop(why),
        _ => None,
    }
}

fn classify_bump_reason(
    reason: &BumpOnchainReason,
    fail_stop: &FailStopCell,
) -> BumpHandOverAction {
    classify_raw_bump_reason(
        &raw_bump_reason(reason),
        carried_bump_stop(reason),
        fail_stop,
    )
}

#[inline(never)]
fn spawn_follow_bump(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    fail_stop: &FailStopCell,
    events: Subscription,
    payment: Box<OnchainPayment>,
    prior_txid: tender_node::bitcoin::Txid,
    ui_ticket: Option<Ticket>,
) -> FollowingSend {
    let wallet = Arc::clone(wallet);
    let fail_stop = fail_stop.clone();
    let handle = runtime.spawn(async move {
        let wake = fail_stop.notified();
        let work = wallet.follow_bump(events, payment, prior_txid, Some(ONCHAIN_REPOLL));
        let end = classify_follow_bump(
            until_fail_stop(work, wake, || fail_stop.check()).await,
            fail_stop.is_set(),
        );
        if let BumpFollowEnd::Answer { outcome, raw } = &end {
            log_bump_end(outcome, *raw);
        }
        FollowOutput::Bump(end)
    });
    FollowingSend {
        handle,
        owner: FollowOwner::Bump,
        ui_ticket,
    }
}

type FollowBumpResult = Result<BumpEnd, FollowBumpError>;

fn classify_follow_bump(
    result: Result<FollowBumpResult, Stopped<FailStopReason, FollowBumpResult>>,
    fail_stopped: bool,
) -> BumpFollowEnd {
    let outcome = match result {
        Err(Stopped { cause, .. }) => return BumpFollowEnd::FailStopped(cause.into_recorded()),
        Ok(outcome) => outcome,
    };
    if fail_stopped {
        let carried = match outcome {
            Err(
                FollowBumpError::ReadAfterBumpFailed { source, .. } | FollowBumpError::Send(source),
            ) => carried_stop(source.reason()),
            _ => None,
        };
        return BumpFollowEnd::FailStopped(carried);
    }
    match outcome {
        Ok(BumpEnd::Bumped(payment)) => match bumped_payment(&payment) {
            Some(bumped) => BumpFollowEnd::Answer {
                outcome: BumpAnswer::Bumped(bumped),
                raw: None,
            },
            None => BumpFollowEnd::Answer {
                outcome: BumpAnswer::Failed(NoBump::Unknown),
                raw: Some("UnsignedBumpEnd"),
            },
        },
        Ok(BumpEnd::BumpFailed { reason, .. }) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::SpliceFailed(onchain_fail_reason(reason))),
            raw: None,
        },
        Ok(BumpEnd::Confirmed(payment)) => match bumped_payment(&payment) {
            Some(confirmed) => BumpFollowEnd::Answer {
                outcome: BumpAnswer::Confirmed(confirmed),
                raw: None,
            },
            None => BumpFollowEnd::Answer {
                outcome: BumpAnswer::Failed(NoBump::Unknown),
                raw: Some("UnsignedBumpEnd"),
            },
        },
        Ok(BumpEnd::Conflicted(_)) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::NotConfirming),
            raw: Some("Conflicted"),
        },
        Ok(BumpEnd::Failed(_)) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::NotConfirming),
            raw: Some("Failed"),
        },
        Ok(BumpEnd::Negotiating(_)) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::NotConfirming),
            raw: Some("Negotiating"),
        },
        Err(FollowBumpError::Ended { source, .. }) => BumpFollowEnd::EventsEnded(source),
        Err(FollowBumpError::Lagged { .. }) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::Unknown),
            raw: Some("Lagged"),
        },
        Err(FollowBumpError::MissingAfterBumpFailed { .. }) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::Unknown),
            raw: Some("MissingAfterBumpFailed"),
        },
        Err(FollowBumpError::NoBumpInProgress { .. }) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::Unknown),
            raw: Some("UnchangedDirectTxid"),
        },
        Err(FollowBumpError::NoSend { .. }) => BumpFollowEnd::Answer {
            outcome: BumpAnswer::Failed(NoBump::Unknown),
            raw: Some("NoSend"),
        },
        Err(FollowBumpError::ReadAfterBumpFailed { source, .. }) => {
            if let Some(stop) = classify_onchain_read_fail_stop(source.reason()) {
                BumpFollowEnd::FailStopped(stop.into_recorded())
            } else {
                BumpFollowEnd::Answer {
                    outcome: BumpAnswer::Failed(NoBump::Unknown),
                    raw: Some("ReadAfterBumpFailed"),
                }
            }
        }
        Err(FollowBumpError::Send(source)) => {
            if let Some(stop) = classify_onchain_read_fail_stop(source.reason()) {
                BumpFollowEnd::FailStopped(stop.into_recorded())
            } else {
                BumpFollowEnd::Answer {
                    outcome: BumpAnswer::Failed(NoBump::Unknown),
                    raw: Some("ReadError"),
                }
            }
        }
    }
}

fn followed_bump(end: BumpFollowEnd, fail_stop: &FailStopCell) -> Result<BumpAnswer, FollowHalt> {
    if fail_stop.is_set() {
        let carried = match end {
            BumpFollowEnd::FailStopped(stop) => stop,
            _ => None,
        };
        return Err(FollowHalt::FailStopped(onchain_stop_cause(
            fail_stop, carried,
        )));
    }
    match end {
        BumpFollowEnd::Answer { outcome, .. } => Ok(outcome),
        BumpFollowEnd::EventsEnded(ended) => Err(FollowHalt::EventsEnded(ended)),
        BumpFollowEnd::FailStopped(stop) => {
            Err(FollowHalt::FailStopped(onchain_stop_cause(fail_stop, stop)))
        }
    }
}

const fn onchain_fail_reason(reason: OnchainSendFailure) -> OnchainFailReason {
    match reason {
        OnchainSendFailure::CannotInitiateRbf => OnchainFailReason::CannotInitiateRbf,
        OnchainSendFailure::ChannelClosing => OnchainFailReason::ChannelClosing,
        OnchainSendFailure::ContributionInvalid => OnchainFailReason::ContributionInvalid,
        OnchainSendFailure::CounterpartyAborted => OnchainFailReason::CounterpartyAborted,
        OnchainSendFailure::FeeRateTooLow => OnchainFailReason::FeeRateTooLow,
        OnchainSendFailure::Interrupted => OnchainFailReason::Interrupted,
        OnchainSendFailure::LocallyCanceled => OnchainFailReason::LocallyCanceled,
        OnchainSendFailure::NegotiationError => OnchainFailReason::NegotiationError,
        OnchainSendFailure::PeerDisconnected => OnchainFailReason::PeerDisconnected,
        OnchainSendFailure::Refused => OnchainFailReason::Refused,
        OnchainSendFailure::Unknown => OnchainFailReason::Unknown,
    }
}

fn log_bump_end(outcome: &BumpAnswer, raw: Option<&'static str>) {
    match outcome {
        BumpAnswer::Bumped(payment) => {
            let fee = payment.fee.map_or_else(
                || "unknown".to_owned(),
                |fee| fee.0.saturating_mul(1_000).to_string(),
            );
            let txid = tender_node::bitcoin::Txid::from_byte_array(payment.txid.0);
            log::info!("onchain-bumped txid={txid} fee_msat={fee}");
        }
        BumpAnswer::Confirmed(payment) => {
            let txid = tender_node::bitcoin::Txid::from_byte_array(payment.txid.0);
            log::info!("onchain-bump-confirmed txid={txid}");
        }
        BumpAnswer::Failed(NoBump::SpliceFailed(reason)) => {
            log::warn!(
                "bump refused: SpliceFailed reason={reason:?} retryable={}",
                NoBump::SpliceFailed(*reason).retryable()
            );
        }
        BumpAnswer::Failed(error) => {
            if let Some(raw) = raw {
                log::warn!(
                    "bump refused: {} ({raw}) retryable={}",
                    bump_refusal_tag(error),
                    error.retryable()
                );
            } else {
                log::warn!(
                    "bump refused: {} retryable={}",
                    bump_refusal_tag(error),
                    error.retryable()
                );
            }
        }
    }
}

const fn bump_refusal_tag(error: &NoBump) -> &'static str {
    match error {
        NoBump::BumpInProgress => "BumpInProgress",
        NoBump::Busy => "Busy",
        NoBump::ChannelUnusable => "ChannelUnusable",
        NoBump::CloseUnresolved => "CloseUnresolved",
        NoBump::InsufficientFunds => "InsufficientFunds",
        NoBump::Locked => "Locked",
        NoBump::NotBumpable => "NotBumpable",
        NoBump::NotConfirming => "NotConfirming",
        NoBump::NotServing => "NotServing",
        NoBump::Offline => "Offline",
        NoBump::PinDamaged => "PinDamaged",
        NoBump::RateTooLow { .. } => "RateTooLow",
        NoBump::ReadFailed => "ReadFailed",
        NoBump::ReadTimedOut => "ReadTimedOut",
        NoBump::Refused => "Refused",
        NoBump::SpliceFailed(_) => "SpliceFailed",
        NoBump::TimedOut => "TimedOut",
        NoBump::Unknown => "Unknown",
        NoBump::Unsent(_) => "Unsent",
    }
}

fn spawn_follow_send(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    amount: Msat,
    owner: FollowOwner,
    payment_hash: PaymentHash,
    ui_ticket: Option<Ticket>,
    fail_stop: FailStopCell,
) -> FollowingSend {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        let ended = wallet.follow_send(payment_hash).await;
        let logged = (!fail_stop.is_set()).then_some(&ended);
        match logged {
            None | Some(Err(_)) => {}
            Some(Ok(SendEnd::Failed { reason })) => {
                let mapped = reason.and_then(|r| send_fail_reason(r.as_send_failure()));
                log::warn!("send failed: reason={}", fail_reason_tag(mapped));
            }
            Some(Ok(SendEnd::Succeeded { fee: None })) => {
                log::info!("send succeeded: amount={} msat fee=unknown msat", amount.0);
            }
            Some(Ok(SendEnd::Succeeded { fee: Some(fee) })) => {
                log::info!(
                    "send succeeded: amount={} msat fee={} msat",
                    amount.0,
                    fee.0
                );
            }
        }
        FollowOutput::Bolt11 { amount, ended }
    });
    FollowingSend {
        handle,
        owner,
        ui_ticket,
    }
}

fn fail_stop_cause(fail_stop: &FailStopCell, pay_error: Option<&PayError>) -> FailStopReason {
    let carried = match pay_error {
        Some(PayError::FailStopped { stop, .. }) => Some(BoundedFailStop::from_stop(stop)),
        _ => None,
    };
    fail_stop.observe(carried)
}

fn parsed_invoice(payable: &Payable) -> ParsedInvoice {
    let invoice = payable.invoice();
    let amount = invoice.amount_milli_satoshis().map(Msat);
    let description = tender_node::core::scan::description_of(invoice);
    let expires = Time(invoice.expires_at().unwrap_or(Duration::MAX));
    ParsedInvoice::new(amount, Some(&description), expires)
}

const fn raw_page_error(error: &ActivityPageError) -> RawPageError {
    match error {
        ActivityPageError::CorruptMeta { .. } => RawPageError::CorruptMeta,
        ActivityPageError::InvalidCursor { .. } => RawPageError::InvalidCursor,
        ActivityPageError::Kv { .. } => RawPageError::Kv,
        ActivityPageError::List { .. } => RawPageError::List,
        ActivityPageError::Shutdown { .. } => RawPageError::Shutdown,
        ActivityPageError::Task { .. } => RawPageError::Task,
    }
}

fn raw_page(page: &ActivityPage<ActivityPageEntry>) -> RawPage<'_> {
    RawPage {
        entries: page
            .entries
            .iter()
            .map(|entry| match entry {
                ActivityPageEntry::Entry(entry) => Some(entry),
                ActivityPageEntry::Problem { .. } => None,
            })
            .collect(),
        next: page.next.as_ref().map(ActivityCursor::as_bytes),
    }
}

const fn raw_fee_estimate(estimate: RoutingFeeEstimate) -> RawFeeEstimate {
    match estimate {
        RoutingFeeEstimate::Estimated { fee, .. } => RawFeeEstimate::Estimated { fee: Msat(fee.0) },
        RoutingFeeEstimate::NoSnapshot { .. } => RawFeeEstimate::NoSnapshot,
        RoutingFeeEstimate::NoUsableChannel { .. } => RawFeeEstimate::NoUsableChannel,
        RoutingFeeEstimate::RouteNotFound { .. } => RawFeeEstimate::RouteNotFound,
    }
}

const fn raw_fee_error(error: &RoutingFeeError) -> RawFeeError {
    match error {
        RoutingFeeError::AmountGiven { .. } => RawFeeError::AmountGiven,
        RoutingFeeError::AmountMissing { .. } => RawFeeError::AmountMissing,
        RoutingFeeError::AmountZero { .. } => RawFeeError::AmountZero,
        RoutingFeeError::FailStopped { .. } => RawFeeError::FailStopped,
        RoutingFeeError::NotRunning { .. } => RawFeeError::NotRunning,
        RoutingFeeError::OtherNetwork { .. } => RawFeeError::OtherNetwork,
        RoutingFeeError::Shutdown { .. } => RawFeeError::Shutdown,
        RoutingFeeError::Unexpected { .. } => RawFeeError::Unexpected,
    }
}

const fn raw_send_state(state: SendState) -> RawSendState {
    match state {
        SendState::Failed { .. } => RawSendState::Failed,
        SendState::Pending => RawSendState::Pending,
        SendState::Succeeded { .. } => RawSendState::Succeeded,
    }
}

const fn raw_onchain_node_error(error: NodeError) -> RawOnchainNodeError {
    match error {
        NodeError::FailStopped => RawOnchainNodeError::FailStopped,
        _ => RawOnchainNodeError::Other,
    }
}

const fn raw_settle_error(error: &SettleError) -> RawOnchainNodeError {
    match error {
        SettleError::Broadcast { source, .. } | SettleError::Prepared { source, .. } => {
            raw_onchain_node_error(*source)
        }
        SettleError::Activity { .. }
        | SettleError::Ask { .. }
        | SettleError::CorruptPrepared { .. }
        | SettleError::Kv(_) => RawOnchainNodeError::Other,
    }
}

/// The fail-stop inside an on-chain send's error, if it carries one.
fn carried_stop(reason: &OnchainSendReason) -> Option<BoundedFailStop> {
    match reason {
        OnchainSendReason::FailStopped(stop) => Some(BoundedFailStop::from_stop(stop)),
        OnchainSendReason::Unsettled { why, .. } => carried_stop(why),
        _ => None,
    }
}

fn raw_onchain_reason(
    reason: &OnchainSendReason,
) -> RawOnchainSendReason<'_, tender_node::bitcoin::Txid> {
    match reason {
        OnchainSendReason::BuiltUnrecorded(_) => RawOnchainSendReason::BuiltUnrecorded,
        OnchainSendReason::CannotSendDirect { source, .. } => {
            RawOnchainSendReason::CannotSendDirect {
                source: raw_onchain_node_error(*source),
            }
        }
        OnchainSendReason::CannotSplice { source, .. } => RawOnchainSendReason::CannotSplice {
            source: raw_onchain_node_error(*source),
        },
        OnchainSendReason::Decide(_) => RawOnchainSendReason::Decide,
        OnchainSendReason::DirectRefused { source, .. } => RawOnchainSendReason::DirectRefused {
            source: raw_onchain_node_error(*source),
        },
        OnchainSendReason::DirectVersionExhausted => RawOnchainSendReason::DirectVersionExhausted,
        OnchainSendReason::DuplicateInFlight { .. } => RawOnchainSendReason::DuplicateInFlight,
        OnchainSendReason::Entropy(_) => RawOnchainSendReason::Entropy,
        OnchainSendReason::FailStopped(_) => RawOnchainSendReason::FailStopped,
        OnchainSendReason::Lost(_) => RawOnchainSendReason::Lost,
        OnchainSendReason::Offline => RawOnchainSendReason::Offline,
        OnchainSendReason::OtherNetwork { .. } => RawOnchainSendReason::OtherNetwork,
        OnchainSendReason::OtherRequest { .. } => RawOnchainSendReason::OtherRequest,
        OnchainSendReason::Rate(refused) => RawOnchainSendReason::Rate(*refused),
        OnchainSendReason::Refused(refused) => RawOnchainSendReason::Refused(refused),
        OnchainSendReason::SignedUnrecorded(_) => RawOnchainSendReason::SignedUnrecorded,
        OnchainSendReason::SlotTaken { .. } => RawOnchainSendReason::SlotTaken,
        OnchainSendReason::SpliceRefused { source, .. } => RawOnchainSendReason::SpliceRefused {
            source: raw_onchain_node_error(*source),
        },
        OnchainSendReason::StateUnknown { .. } => RawOnchainSendReason::StateUnknown,
        OnchainSendReason::Underway { .. } => RawOnchainSendReason::Underway,
        OnchainSendReason::Unfinished(_) => RawOnchainSendReason::Unfinished,
        OnchainSendReason::Unread(source) => RawOnchainSendReason::Unread {
            source: raw_settle_error(source),
        },
        OnchainSendReason::Unrecorded(_) => RawOnchainSendReason::Unrecorded,
        OnchainSendReason::Unsettled { why, source } => RawOnchainSendReason::Unsettled {
            why: Box::new(raw_onchain_reason(why)),
            source: raw_settle_error(source),
        },
    }
}

fn raw_onchain_read_error(reason: &OnchainSendReason) -> RawOnchainReadError {
    match raw_onchain_reason(reason) {
        RawOnchainSendReason::FailStopped
        | RawOnchainSendReason::Unread {
            source: RawOnchainNodeError::FailStopped,
        } => RawOnchainReadError::FailStopped,
        _ => RawOnchainReadError::Other,
    }
}

fn raw_onchain_payment(payment: &OnchainPayment) -> RawOnchainPayment {
    match payment.state {
        OnchainSendState::Failed(_) => RawOnchainPayment::Failed,
        OnchainSendState::Negotiating => RawOnchainPayment::Negotiating,
        OnchainSendState::Signed(SignedSend { state, version }) => RawOnchainPayment::Signed {
            state,
            amount: payment.effective_amount().map(|sat| Sats(sat.0)),
            fee: version.cost.map(|cost| Sats(cost.fee.0)),
            rate: version
                .cost
                .and_then(|cost| tender_fw_ui::SatPerKvb::new(cost.rate.sat_per_kvb().get())),
            txid: tender_fw_ui::Txid(version.txid.to_byte_array()),
        },
    }
}

const fn raw_send_node_error(error: NodeError) -> RawSendNodeError {
    match error {
        NodeError::FailStopped => RawSendNodeError::FailStopped,
        NodeError::RouteNotFound => RawSendNodeError::RouteNotFound,
        _ => RawSendNodeError::Other,
    }
}

const fn raw_pay_error(error: &PayError) -> RawPayError {
    match error {
        PayError::AmountGiven { .. } => RawPayError::AmountGiven,
        PayError::AmountMissing { .. } => RawPayError::AmountMissing,
        PayError::AmountOverLimit { limit, .. } => RawPayError::AmountOverLimit {
            limit: Msat(limit.0),
        },
        PayError::AmountZero { .. } => RawPayError::AmountZero,
        PayError::Duplicate { state, .. } => RawPayError::Duplicate {
            state: raw_send_state(*state),
        },
        PayError::DuplicateRaced { .. } => RawPayError::DuplicateRaced,
        PayError::Expired { .. } => RawPayError::Expired,
        PayError::FailStopped { .. } => RawPayError::FailStopped,
        PayError::Kv(_) => RawPayError::Kv,
        PayError::NoChannel { .. } => RawPayError::NoChannel,
        PayError::NoSnapshot { .. } => RawPayError::NoSnapshot,
        PayError::NotRunning { .. } => RawPayError::NotRunning,
        PayError::OtherNetwork { .. } => RawPayError::OtherNetwork,
        PayError::OwnInvoice { .. } => RawPayError::OwnInvoice,
        PayError::Payment { .. } => RawPayError::Payment,
        PayError::ReadShutdown { .. } => RawPayError::ReadShutdown,
        PayError::RecordFailed { .. } => RawPayError::RecordFailed,
        PayError::Send { source, .. } => RawPayError::Send {
            source: raw_send_node_error(*source),
        },
        PayError::SendOverLimit { limit, .. } => RawPayError::SendOverLimit {
            limit: Msat(limit.0),
        },
        PayError::SentToAnother { state, .. } => RawPayError::SentToAnother {
            state: raw_send_state(*state),
        },
        PayError::Shutdown { .. } => RawPayError::Shutdown,
        PayError::Unusable { .. } => RawPayError::Unusable,
    }
}

fn raw_parse_error(error: &ParseInvoiceError) -> RawParseError<'_> {
    match error {
        ParseInvoiceError::Clock(_) => RawParseError::Clock,
        ParseInvoiceError::Duplicate { state, .. } => RawParseError::Duplicate {
            state: raw_send_state(*state),
        },
        ParseInvoiceError::Scan(scan) => RawParseError::Scan(scan),
        ParseInvoiceError::SentToAnother { state, .. } => RawParseError::SentToAnother {
            state: raw_send_state(*state),
        },
        ParseInvoiceError::Shutdown(_) => RawParseError::Shutdown,
        ParseInvoiceError::Unchecked { source, .. } => RawParseError::Unchecked {
            source: raw_pay_error(source.as_ref()),
        },
    }
}

const fn raw_follow_error(error: &FollowError) -> RawFollowError {
    match error {
        FollowError::Ended { .. } => RawFollowError::Ended,
        FollowError::Invoice(_) => RawFollowError::Invoice,
        FollowError::NoInvoice { .. } => RawFollowError::NoInvoice,
        FollowError::NoSend { .. } => RawFollowError::NoSend,
        FollowError::Payment(pay) => RawFollowError::Payment(raw_pay_error(pay)),
    }
}

const fn raw_send_end(end: SendEnd) -> RawSendEnd {
    match end {
        SendEnd::Failed { reason } => RawSendEnd::Failed {
            reason: match reason {
                Some(r) => send_fail_reason(r.as_send_failure()),
                None => None,
            },
        },
        SendEnd::Succeeded { fee } => RawSendEnd::Succeeded {
            fee: match fee {
                Some(msat) => Some(Msat(msat.0)),
                None => None,
            },
        },
    }
}

/// Offers `answer` to the outbox, logging one it does not hold; `None` if it had no room.
fn offer(outbox: &mut Outbox<Answer>, ticket: Ticket, answer: Answer) -> Option<Offered> {
    match outbox.offer(ticket, answer) {
        Err(error) => {
            log::warn!("holding an answer: {error}");
            None
        }
        Ok(offered) => {
            if offered == Offered::Superseded {
                log::info!("answer for ticket {} superseded", ticket.0);
            }
            Some(offered)
        }
    }
}

#[derive(Default)]
struct NodeStarted(Arc<AtomicBool>);

impl NodeStarted {
    fn set(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Lowers a starting thread if the node has started.
    fn on_start<R: RuntimeHost>(&self, host: R) -> impl Fn() + Send + Sync + 'static {
        let started = Arc::clone(&self.0);
        move || {
            if started.load(Ordering::Relaxed) {
                host.share_core_with_idle();
            }
        }
    }

    /// Lowers the worker on unpark after start while skipping repeats on the same task handle.
    fn on_unpark<R: RuntimeHost>(&self, host: R) -> impl Fn() + Send + Sync + 'static {
        const _: () = assert!(WORKERS == 1, "single-slot cache assumes one tokio worker");
        let started = Arc::clone(&self.0);
        let lowered = AtomicUsize::new(0);
        move || {
            if started.load(Ordering::Relaxed) {
                match host.current_task() {
                    Some(current) => {
                        if lowered.load(Ordering::Relaxed) != current {
                            host.share_core_with_idle();
                            lowered.store(current, Ordering::Relaxed);
                        }
                    }
                    None => host.share_core_with_idle(),
                }
            }
        }
    }
}

/// Starts making an invoice for `amount`, with no description and Tender's expiry.
fn receive(runtime: &Runtime, wallet: &Arc<Wallet>, ticket: Ticket, amount: Typed) -> Receiving {
    let wallet = Arc::clone(wallet);
    let msat = tender_node::Msat(Msat::from(amount).0);
    let handle = runtime.spawn(async move { wallet.receive(msat, "", DEFAULT_EXPIRY_SECS).await });
    Receiving {
        amount,
        handle,
        ticket,
    }
}

fn follow(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    ticket: Ticket,
    payment_hash: PaymentHash,
) -> Following {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        let mut retries = 0_u32;
        loop {
            match follow_step(followed(&wallet, payment_hash).await, retries) {
                FollowStep::Answer(end) => return end,
                FollowStep::Retry(after) => {
                    log::info!("claim to invoice {payment_hash} in progress, asking in {after:?}");
                    retries = retries.saturating_add(1);
                    tokio::time::sleep(after).await;
                }
            }
        }
    });
    Following {
        handle,
        payment_hash,
        ticket,
    }
}

fn end(
    ticket: Ticket,
    payment_hash: PaymentHash,
    joined: Result<Result<Paid, NoPayment>, JoinError>,
) -> Answer {
    let end = joined.unwrap_or_else(|error| {
        let reason = chain(&error);
        log::warn!("following invoice {payment_hash}: {reason}");
        Err(NoPayment::Node {
            reason: reason.into(),
        })
    });
    Answer::Invoiced {
        ticket,
        payment_hash: tender_fw_ui::PaymentHash(payment_hash.0),
        end,
    }
}

/// Logs the end here, as an abort can drop the result before the node reads it.
async fn followed(wallet: &Wallet, payment_hash: PaymentHash) -> Followed {
    let aside = |reason: FailedBack| {
        log::warn!("payment to invoice {payment_hash} failed back: {reason}");
    };
    match wallet.follow_invoice(payment_hash, aside).await {
        Err(FollowError::Invoice(InvoiceError::ClaimInProgress { .. })) => Followed::Claiming,
        Err(error) => {
            let reason = chain(&error);
            log::warn!("following invoice {payment_hash}: {reason}");
            Followed::Failed(reason.into())
        }
        Ok(InvoiceEnd::Expired) => {
            log::info!("invoice {payment_hash} expired unpaid");
            Followed::Expired
        }
        Ok(InvoiceEnd::Paid(paid)) => {
            let (received, withheld) = (Msat(paid.received.0), Msat(paid.withheld.0));
            log::info!("invoice {payment_hash} paid: {received} received, {withheld} withheld");
            Followed::Paid(Paid::new(received, withheld))
        }
    }
}

fn flattened(
    joined: Result<Result<Receivable, ReceiveError>, JoinError>,
) -> Result<Receivable, ReceiveFailed> {
    joined
        .map_err(ReceiveFailed::Joined)
        .and_then(|made| made.map_err(ReceiveFailed::Receive))
}

/// Logs what Tender recorded, without the invoice itself (spec 01, Screens).
fn log_recorded(Receivable { invoice, lsp_fee }: &Receivable, amount: Typed) {
    log::info!(
        "invoice {} recorded: {}, LSP fee {}, {} characters",
        invoice.payment_hash(),
        tender_fw_ui::Sats::from(amount),
        Msat(lsp_fee.0),
        invoice.to_string().len()
    );
}

/// The screen's invoice from what the receive for `ticket` returned, logged once recorded.
fn invoice(
    made: Result<Receivable, ReceiveFailed>,
    amount: Typed,
    ticket: Ticket,
    network: tender_fw_config::Network,
) -> Result<tender_fw_ui::Invoice, NoInvoice> {
    let made = made.map_err(|error| {
        let reason = chain(&error);
        log::warn!("receive for ticket {}: {reason}", ticket.0);
        match error {
            ReceiveFailed::Receive(
                ReceiveError::SpliceStarting { .. } | ReceiveError::SpliceUnlocked { .. },
            ) => NoInvoice::DepositJoining,
            ReceiveFailed::Joined(_) | ReceiveFailed::Receive(_) => NoInvoice::Node {
                reason: reason.into(),
            },
        }
    })?;
    log_recorded(&made, amount);
    let Receivable { invoice, lsp_fee } = made;
    let expires = invoice.expires_at().unwrap_or(Duration::MAX);
    let bolt11 = invoice.to_string();
    tender_fw_ui::Invoice::new(
        InvoiceText {
            bolt11: &bolt11,
            qr: &receive_qr(&bolt11),
        },
        invoice.amount_milli_satoshis().map(Msat),
        amount,
        Msat(lsp_fee.0),
        Time(expires),
        tender_fw_ui::PaymentHash(invoice.payment_hash().0),
        screen_network(network),
    )
}

fn address(
    runtime: &Runtime,
    wallet: &Wallet,
    fail_stop: &FailStopCell,
    network: tender_fw_config::Network,
) -> Result<Result<tender_fw_ui::Address, NoAddress>, FailStopReason> {
    let address = match block_on_or_fail_stop(runtime, fail_stop, wallet.new_address()) {
        Err(Stopped { cause, finished }) => {
            if let Some(Err(error)) = finished {
                log::warn!("halting on the fail-stop, not on: {}", chain(&error));
            }
            return Err(cause);
        }
        Ok(result) => result,
    };
    let result = address
        .map_err(|error| NoAddress::Node {
            reason: chain(&error).into(),
        })
        .and_then(|address| {
            log::info!("new on-chain address {address}");
            tender_fw_ui::Address::new(&address.to_string(), screen_network(network))
                .map_err(NoAddress::Invalid)
        });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, SyncSender, TrySendError};

    use tender_fw_ui::{Unsent, UnsupportedMethod};
    use tender_node::{FeeRate, destination};

    use super::*;

    struct OneSlot(SyncSender<Answer>);

    impl UiBridge for OneSlot {
        fn answer(&self, answer: Answer) -> Result<(), Unsent> {
            self.0.try_send(answer).map_err(|error| match error {
                TrySendError::Disconnected(_) => Unsent::Closed,
                TrySendError::Full(_) => Unsent::Full,
            })
        }

        fn report(&self, _: Report) {}
    }

    #[test]
    fn a_full_ui_keeps_the_answer_and_a_closed_one_drops_it() {
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let (sender, answers) = mpsc::sync_channel(1);
        let ui = OneSlot(sender);
        let ticket = Ticket(1);
        let mut outbox = Outbox::default();
        outbox.supersede(ticket);
        offer(
            &mut outbox,
            ticket,
            Answer::Address(Err(NoAddress::Unsent(Unsent::Full))),
        );
        ui.answer(Answer::Address(Err(NoAddress::Unsent(Unsent::Full))))
            .unwrap();

        flush_unless_fail_stopped(&mut outbox, &ui, &fail_stop).unwrap();
        assert!(outbox.head().is_some());

        answers.recv().unwrap();
        flush_unless_fail_stopped(&mut outbox, &ui, &fail_stop).unwrap();
        assert!(outbox.head().is_none());
        assert!(answers.try_recv().is_ok());

        offer(
            &mut outbox,
            ticket,
            Answer::Address(Err(NoAddress::Unsent(Unsent::Full))),
        );
        drop(answers);
        flush_unless_fail_stopped(&mut outbox, &ui, &fail_stop).unwrap();
        assert!(outbox.head().is_none());
    }

    #[test]
    fn bip353_refuses_while_lightning_address_and_lnurl_parse_as_targets() {
        assert_eq!(
            tender_fw_boot::send::unsupported_method(tender_node::Method::Bip353),
            UnsupportedMethod::HumanReadableName
        );
        let address = destination("alice@example.com", Network::Regtest, Duration::ZERO).unwrap();
        let Destination::Lnurl(target) = address else {
            panic!("expected lightning address to parse as LnurlTarget::Address");
        };
        assert_eq!(
            lnurl_display_target(&target, Network::Regtest)
                .unwrap()
                .as_str(),
            "alice@example.com"
        );
        let lnurl = "LNURL1DP68GURN8GHJ7UM9WFMXJCM99E3K7MF0V9CXJ0M385EKVCENXC6R2C35XVUKXEFCV5MKVV34X5EKZD3EV56NYD3HXQURZEPEXEJXXEPNXSCRVWFNV9NXZCN9XQ6XYEFHVGCXXCMYXYMNSERXFQ5FNS";
        let url = destination(lnurl, Network::Regtest, Duration::ZERO).unwrap();
        let Destination::Lnurl(url_target) = url else {
            panic!("expected LUD-01 string to parse as LnurlTarget::Url");
        };
        assert_eq!(
            lnurl_display_target(&url_target, Network::Regtest)
                .unwrap()
                .as_str(),
            "service.com"
        );
    }

    #[test]
    fn map_tiers_quote_preserves_order_and_below_estimate_flags() {
        let tier = |priority, rate_kvb, below_estimate, over_limit, fee| OnchainTierQuote {
            below_estimate,
            outcome: TierQuoteOutcome::Available {
                amount: tender_node::Sat(50_000),
                fee: tender_node::Sat(fee),
            },
            over_limit,
            priority,
            rate: SatPerKvb::new(rate_kvb).unwrap(),
        };
        let preflight = OnchainTierPreflight {
            all_tiers_equal: false,
            at_minimum: false,
            limit: MAX_SEND_FEE_RATE,
            source: tender_node::OnchainSendSource::SpliceOut,
            tiers: [
                tier(tender_node::FeePriority::Low, 1_000, true, false, 180),
                tier(tender_node::FeePriority::Medium, 2_000, false, false, 360),
                tier(tender_node::FeePriority::High, 5_000, false, false, 900),
            ],
        };
        let mapped = map_tiers_quote(&preflight);
        assert_eq!(mapped.slow.rate.get(), 1_000);
        assert!(mapped.slow.below_estimate);
        assert!(!mapped.slow.over_limit);
        assert_eq!(mapped.normal.rate.get(), 2_000);
        assert!(!mapped.normal.below_estimate);
        assert_eq!(mapped.fast.rate.get(), 5_000);
        assert!(!mapped.fast.below_estimate);

        let equal_slow = OnchainTierPreflight {
            all_tiers_equal: true,
            at_minimum: false,
            limit: MAX_SEND_FEE_RATE,
            source: tender_node::OnchainSendSource::SpliceOut,
            tiers: [
                tier(tender_node::FeePriority::Low, 2_000, false, false, 360),
                tier(tender_node::FeePriority::Medium, 2_000, false, false, 360),
                tier(tender_node::FeePriority::High, 2_000, false, false, 360),
            ],
        };
        assert!(!map_tiers_quote(&equal_slow).slow.below_estimate);

        let over_cap_slow = OnchainTierPreflight {
            all_tiers_equal: false,
            at_minimum: false,
            limit: MAX_SEND_FEE_RATE,
            source: tender_node::OnchainSendSource::SpliceOut,
            tiers: [
                tier(tender_node::FeePriority::Low, 30_000, true, true, 5_400),
                tier(tender_node::FeePriority::Medium, 40_000, false, true, 7_200),
                tier(tender_node::FeePriority::High, 50_000, false, true, 9_000),
            ],
        };
        let mapped_over = map_tiers_quote(&over_cap_slow);
        assert!(mapped_over.slow.over_limit);
        assert!(mapped_over.slow.below_estimate);
    }

    #[test]
    fn map_custom_quote_sets_below_estimate_and_over_limit_boundaries() {
        let estimate = tender_node::FeeRate::from(SatPerKvb::new(2_000).unwrap());
        let preflight = |rate, fee, over_limit| OnchainPreflight {
            amount: tender_node::Sat(50_000),
            estimate,
            fee: tender_node::Sat(fee),
            over_limit,
            rate: tender_node::ResolvedRate::Named(rate),
            source: tender_node::OnchainSendSource::SpliceOut,
        };

        let r_below = SatPerKvb::new(1_000).unwrap();
        let below = map_custom_quote(r_below, preflight(r_below, 180, false));
        assert!(below.below_estimate);
        assert!(!below.over_limit);

        let r_at_est = SatPerKvb::new(2_000).unwrap();
        let at_est = map_custom_quote(r_at_est, preflight(r_at_est, 360, false));
        assert!(!at_est.below_estimate);
        assert!(!at_est.over_limit);

        let r_at_cap = SatPerKvb::new(25_000).unwrap();
        let at_cap = map_custom_quote(r_at_cap, preflight(r_at_cap, 4_500, false));
        assert!(!at_cap.below_estimate);
        assert!(!at_cap.over_limit);

        let r_over_cap = SatPerKvb::new(25_001).unwrap();
        let over_cap = map_custom_quote(r_over_cap, preflight(r_over_cap, 4_501, true));
        assert!(!over_cap.below_estimate);
        assert!(over_cap.over_limit);
    }

    #[test]
    fn offer_aborted_quote_answers_unavailable_for_every_kind() {
        let ticket = Ticket(7);
        let mut outbox = Outbox::default();
        outbox.supersede(ticket);
        offer_aborted_quote(&mut outbox, QuoteKind::Lightning, ticket);
        assert_eq!(
            outbox.head(),
            Some(&Answer::EstimatedFee {
                estimate: FeeEstimate::Unavailable,
                ticket,
            })
        );

        let mut outbox = Outbox::default();
        outbox.supersede(ticket);
        offer_aborted_quote(&mut outbox, QuoteKind::OnchainTiers, ticket);
        assert_eq!(
            outbox.head(),
            Some(&Answer::OnchainTiersPreflight {
                outcome: Err(NoPreflight::Unavailable),
                ticket,
            })
        );

        let mut outbox = Outbox::default();
        outbox.supersede(ticket);
        offer_aborted_quote(&mut outbox, QuoteKind::Bolt11SendAll, ticket);
        assert_eq!(
            outbox.head(),
            Some(&Answer::LightningPrepared {
                outcome: Err(NoPrepare::Unavailable),
                ticket,
            })
        );

        let mut outbox = Outbox::default();
        outbox.supersede(ticket);
        offer_aborted_quote(&mut outbox, QuoteKind::OnchainCustom, ticket);
        assert_eq!(
            outbox.head(),
            Some(&Answer::OnchainCustomPreflight {
                outcome: Err(NoPreflight::Unavailable),
                ticket,
            })
        );
    }

    #[test]
    fn drain_preflight_err_classifies_nested_fail_stopped_as_halt() {
        let fail_stop =
            FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));
        let ordinary = OnchainSendReason::Offline;
        assert!(!note_drain_preflight_err(&ordinary, Ticket(10), &fail_stop));

        let nested = OnchainSendReason::CannotSplice {
            rate: tender_node::ResolvedRate::Named(SatPerKvb::MIN),
            source: NodeError::FailStopped,
        };
        assert!(note_drain_preflight_err(&nested, Ticket(9), &fail_stop));

        let superseded_fail_stop =
            FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));
        let superseded = Ok(QuoteOutput::OnchainTiers(Err(
            OnchainSendReason::CannotSplice {
                rate: tender_node::ResolvedRate::Named(SatPerKvb::MIN),
                source: NodeError::FailStopped,
            },
        )));
        assert!(quote_output_fail_stop(&superseded, &superseded_fail_stop).is_some());

        let bump_read_stop =
            FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));
        let bump_read = Ok(QuoteOutput::BumpRead {
            id: UiOnchainSendId([0x11; 32]),
            read: (Err(RawOnchainReadError::FailStopped), None),
        });
        assert!(quote_output_fail_stop(&bump_read, &bump_read_stop).is_some());

        let bolt11_all_stop =
            FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));
        let bolt11_all = Ok(QuoteOutput::Bolt11SendAll {
            parse_ticket: Ticket(1),
            result: Err(Bolt11SendAllError::Refused(PayError::FailStopped {
                payment_hash: PaymentHash([0x55; 32]),
                stop: Box::new(FailStop {
                    cause: FailStopCause::Cancelled,
                    operation: tender_node::FailStopOperation::ReserveWrite,
                    record: tender_node::FailStopRecord::Wallet,
                }),
            })),
        });
        assert!(quote_output_fail_stop(&bolt11_all, &bolt11_all_stop).is_some());

        let mut estimates = Outbox::default();
        estimates.supersede(Ticket(2));
        let slot = SendSlot::default();
        assert!(
            finish_quote_output(
                &mut estimates,
                &slot,
                Some(Ticket(1)),
                Some(Ticket(2)),
                QuoteKind::Bolt11SendAll,
                Ticket(2),
                bolt11_all,
                &bolt11_all_stop,
            )
            .is_err()
        );
        assert!(estimates.head().is_none());
    }

    #[test]
    fn bump_reason_classifier_maps_refusals_and_nested_fail_stops() {
        let cell = || FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));

        let cases = [
            (BumpOnchainReason::ChannelUnusable, NoBump::ChannelUnusable),
            (BumpOnchainReason::CloseUnresolved, NoBump::CloseUnresolved),
            (
                BumpOnchainReason::DirectVersionExhausted,
                NoBump::NotBumpable,
            ),
            (
                BumpOnchainReason::FeeRateBelowMinimum {
                    min: FeeRate::from(SatPerKvb::new(2_500).unwrap()),
                    rate: SatPerKvb::new(1_000).unwrap(),
                },
                NoBump::RateTooLow {
                    min: UiSatPerKvb::new(2_500).unwrap(),
                },
            ),
            (
                BumpOnchainReason::InsufficientFunds {
                    rate: SatPerKvb::new(5_000).unwrap(),
                },
                NoBump::InsufficientFunds,
            ),
            (BumpOnchainReason::NotFound, NoBump::NotConfirming),
            (BumpOnchainReason::Offline, NoBump::Offline),
            (
                BumpOnchainReason::SlotTaken {
                    waited: Duration::from_secs(10),
                },
                NoBump::Busy,
            ),
            (
                BumpOnchainReason::StateUnknown {
                    waited: Duration::from_secs(10),
                },
                NoBump::Busy,
            ),
            (
                BumpOnchainReason::CannotBumpDirect {
                    fee_rate: SatPerKvb::MIN,
                    source: NodeError::InsufficientFunds,
                },
                NoBump::Refused,
            ),
            (
                BumpOnchainReason::CannotBumpSplice {
                    fee_rate: SatPerKvb::MIN,
                    source: NodeError::InsufficientFunds,
                },
                NoBump::Refused,
            ),
        ];
        for (reason, expected) in cases {
            assert!(matches!(
                classify_bump_reason(&reason, &cell()),
                BumpHandOverAction::Answer {
                    outcome: BumpAnswer::Failed(got),
                    ..
                } if got == expected
            ));
        }

        let direct_stop = BumpOnchainReason::CannotBumpDirect {
            fee_rate: SatPerKvb::MIN,
            source: NodeError::FailStopped,
        };
        assert!(matches!(
            classify_bump_reason(&direct_stop, &cell()),
            BumpHandOverAction::Halt(_)
        ));
        let splice_stop = BumpOnchainReason::CannotBumpSplice {
            fee_rate: SatPerKvb::MIN,
            source: NodeError::FailStopped,
        };
        assert!(matches!(
            classify_bump_reason(&splice_stop, &cell()),
            BumpHandOverAction::Halt(_)
        ));

        let baseline_refused = BumpHandOver::BaselineRefused {
            error: NoBump::Refused,
            raw: "BaselineReadError",
        };
        assert!(matches!(
            classify_bump_hand_over(baseline_refused, &cell()),
            BumpHandOverAction::Answer {
                outcome: BumpAnswer::Failed(NoBump::Refused),
                raw: Some("BaselineReadError"),
            }
        ));
        let baseline_stop = BumpHandOver::BaselineFailStop(None);
        assert!(matches!(
            classify_bump_hand_over(baseline_stop, &cell()),
            BumpHandOverAction::Halt(_)
        ));
    }

    #[test]
    fn baseline_decision_stops_before_bump_on_non_confirming_or_error() {
        let txid = UiTxid([0xAA; 32]);
        let confirming = RawOnchainPayment::Signed {
            amount: Some(Sats(50_000)),
            fee: Some(Sats(200)),
            rate: UiSatPerKvb::new(1_000),
            state: SignedState::Confirming,
            txid,
        };
        assert!(matches!(baseline_decision((Ok(Some(confirming)), None)), Ok(got) if got == txid));
        let confirmed = RawOnchainPayment::Signed {
            amount: Some(Sats(50_000)),
            fee: Some(Sats(200)),
            rate: UiSatPerKvb::new(1_000),
            state: SignedState::Confirmed {
                confirmations: core::num::NonZeroU32::MIN,
            },
            txid,
        };
        assert!(matches!(
            baseline_decision((Ok(Some(confirmed)), None)),
            Err(BumpHandOver::AlreadyConfirmed(BumpedPayment { txid: got, .. })) if got == txid
        ));
        let conflicted = RawOnchainPayment::Signed {
            amount: Some(Sats(50_000)),
            fee: Some(Sats(200)),
            rate: UiSatPerKvb::new(1_000),
            state: SignedState::Conflicted,
            txid,
        };
        assert!(matches!(
            baseline_decision((Ok(Some(conflicted)), None)),
            Err(BumpHandOver::BaselineRefused {
                error: NoBump::NotConfirming,
                raw: "BaselineConflicted",
            })
        ));
        assert!(matches!(
            baseline_decision((Ok(None), None)),
            Err(BumpHandOver::BaselineRefused {
                error: NoBump::NotConfirming,
                raw: "BaselineMissing",
            })
        ));
        assert!(matches!(
            baseline_decision((Err(RawOnchainReadError::Other), None)),
            Err(BumpHandOver::BaselineRefused {
                error: NoBump::Refused,
                raw: "BaselineReadError",
            })
        ));
        assert!(matches!(
            baseline_decision((Err(RawOnchainReadError::FailStopped), None)),
            Err(BumpHandOver::BaselineFailStop(None))
        ));
    }

    fn sample_onchain_payment(id: OnchainSendId, state: OnchainSendState) -> Box<OnchainPayment> {
        let address = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080"
            .parse::<Address<NetworkUnchecked>>()
            .unwrap()
            .assume_checked();
        Box::new(OnchainPayment {
            address,
            amount: SendAmount::All,
            built_amount: Some(tender_node::Sat(50_000)),
            bump_id: None,
            estimate: FeeRate::from(SatPerKvb::new(2_000).unwrap()),
            id,
            rate: tender_node::ResolvedRate::Named(SatPerKvb::new(2_000).unwrap()),
            state,
        })
    }

    #[test]
    fn follow_onchain_classifier_maps_ends_and_enforces_fail_stop() {
        let id = OnchainSendId([0x11; 32]);
        let txid = tender_node::bitcoin::Txid::from_byte_array([0xBB; 32]);
        let version = tender_node::Version {
            cost: Some(tender_node::Cost {
                fee: tender_node::Sat(350),
                rate: FeeRate::from(SatPerKvb::new(2_500).unwrap()),
            }),
            txid,
        };
        let confirming = SignedSend {
            state: SignedState::Confirming,
            version,
        };
        let conflicted = SignedSend {
            state: SignedState::Conflicted,
            version,
        };

        assert!(matches!(
            classify_follow_onchain(
                Ok(Ok(OnchainSendEnd::Signed {
                    payment: sample_onchain_payment(id, OnchainSendState::Signed(confirming)),
                    signed: confirming,
                })),
                false,
            ),
            OnchainFollowEnd::Sent(SentPayment::OnChain {
                amount: Some(Sats(50_000)),
                txid: UiTxid(bytes),
                ..
            }) if bytes == [0xBB; 32]
        ));
        assert!(matches!(
            classify_follow_onchain(
                Ok(Ok(OnchainSendEnd::Signed {
                    payment: sample_onchain_payment(id, OnchainSendState::Signed(conflicted)),
                    signed: conflicted,
                })),
                false,
            ),
            OnchainFollowEnd::Refused(NoSend::OnchainConflicted)
        ));
        assert!(matches!(
            classify_follow_onchain(
                Ok(Ok(OnchainSendEnd::Failed {
                    payment: sample_onchain_payment(
                        id,
                        OnchainSendState::Failed(OnchainSendFailure::PeerDisconnected),
                    ),
                    reason: OnchainSendFailure::PeerDisconnected,
                })),
                false,
            ),
            OnchainFollowEnd::Refused(NoSend::OnchainFailed {
                reason: OnchainFailReason::PeerDisconnected
            })
        ));
        assert!(matches!(
            classify_follow_onchain(Ok(Err(FollowOnchainError::NoSend { id })), false),
            OnchainFollowEnd::Refused(NoSend::Unknown)
        ));
        assert!(matches!(
            classify_follow_onchain(Ok(Err(FollowOnchainError::NoSend { id })), true),
            OnchainFollowEnd::FailStopped(None)
        ));
    }

    #[test]
    fn follow_bump_classifier_maps_ends_and_enforces_fail_stop() {
        let id = OnchainSendId([0x11; 32]);
        let txid = tender_node::bitcoin::Txid::from_byte_array([0xBB; 32]);
        let version = tender_node::Version {
            cost: Some(tender_node::Cost {
                fee: tender_node::Sat(350),
                rate: FeeRate::from(SatPerKvb::new(2_500).unwrap()),
            }),
            txid,
        };
        let confirming = SignedSend {
            state: SignedState::Confirming,
            version,
        };
        let confirmed = SignedSend {
            state: SignedState::Confirmed {
                confirmations: core::num::NonZeroU32::MIN,
            },
            version,
        };

        assert!(matches!(
            classify_follow_bump(
                Ok(Ok(BumpEnd::Bumped(sample_onchain_payment(id, OnchainSendState::Signed(confirming))))),
                false,
            ),
            BumpFollowEnd::Answer {
                outcome: BumpAnswer::Bumped(BumpedPayment {
                    amount: Some(Sats(50_000)),
                    fee: Some(Sats(350)),
                    txid: UiTxid(bytes),
                }),
                raw: None,
            } if bytes == [0xBB; 32]
        ));
        assert!(matches!(
            classify_follow_bump(
                Ok(Ok(BumpEnd::Confirmed(sample_onchain_payment(id, OnchainSendState::Signed(confirmed))))),
                false,
            ),
            BumpFollowEnd::Answer {
                outcome: BumpAnswer::Confirmed(BumpedPayment { txid: UiTxid(bytes), .. }),
                raw: None,
            } if bytes == [0xBB; 32]
        ));
        assert!(matches!(
            classify_follow_bump(
                Ok(Ok(BumpEnd::BumpFailed {
                    payment: sample_onchain_payment(id, OnchainSendState::Signed(confirming)),
                    reason: OnchainSendFailure::FeeRateTooLow,
                })),
                false,
            ),
            BumpFollowEnd::Answer {
                outcome: BumpAnswer::Failed(NoBump::SpliceFailed(OnchainFailReason::FeeRateTooLow)),
                raw: None,
            }
        ));
        let unknown_cases = [
            (
                FollowBumpError::Lagged {
                    id,
                    baseline_txid: txid,
                },
                "Lagged",
            ),
            (
                FollowBumpError::NoBumpInProgress { id, txid },
                "UnchangedDirectTxid",
            ),
            (
                FollowBumpError::MissingAfterBumpFailed {
                    id,
                    reason: OnchainSendFailure::PeerDisconnected,
                },
                "MissingAfterBumpFailed",
            ),
        ];
        for (error, tag) in unknown_cases {
            assert!(matches!(
                classify_follow_bump(Ok(Err(error)), false),
                BumpFollowEnd::Answer {
                    outcome: BumpAnswer::Failed(NoBump::Unknown),
                    raw: Some(got),
                } if got == tag
            ));
        }
        assert!(matches!(
            classify_follow_bump(Ok(Err(FollowBumpError::NoSend { id })), true),
            BumpFollowEnd::FailStopped(None)
        ));
    }

    #[test]
    fn follow_classifiers_cover_non_confirming_stopped_and_read_fail_stops() {
        let id = OnchainSendId([0x11; 32]);
        let txid = tender_node::bitcoin::Txid::from_byte_array([0xBB; 32]);
        let conflicted = SignedSend {
            state: SignedState::Conflicted,
            version: tender_node::Version { cost: None, txid },
        };
        for (end, tag) in [
            (
                BumpEnd::Conflicted(sample_onchain_payment(
                    id,
                    OnchainSendState::Signed(conflicted),
                )),
                "Conflicted",
            ),
            (
                BumpEnd::Failed(sample_onchain_payment(
                    id,
                    OnchainSendState::Failed(OnchainSendFailure::Unknown),
                )),
                "Failed",
            ),
            (
                BumpEnd::Negotiating(sample_onchain_payment(id, OnchainSendState::Negotiating)),
                "Negotiating",
            ),
        ] {
            assert!(matches!(
                classify_follow_bump(Ok(Ok(end)), false),
                BumpFollowEnd::Answer {
                    outcome: BumpAnswer::Failed(NoBump::NotConfirming),
                    raw: Some(got),
                } if got == tag
            ));
        }
        assert!(matches!(
            classify_follow_bump(
                Ok(Ok(BumpEnd::Bumped(sample_onchain_payment(
                    id,
                    OnchainSendState::Negotiating,
                )))),
                false,
            ),
            BumpFollowEnd::Answer {
                outcome: BumpAnswer::Failed(NoBump::Unknown),
                raw: Some("UnsignedBumpEnd"),
            }
        ));
        assert!(matches!(
            classify_follow_onchain(
                Err(Stopped {
                    cause: FailStopReason::Unrecorded,
                    finished: None,
                }),
                false,
            ),
            OnchainFollowEnd::FailStopped(None)
        ));
        assert!(matches!(
            classify_follow_bump(
                Err(Stopped {
                    cause: FailStopReason::Unrecorded,
                    finished: None,
                }),
                false,
            ),
            BumpFollowEnd::FailStopped(None)
        ));

        let stop = FailStop {
            cause: FailStopCause::Cancelled,
            operation: tender_node::FailStopOperation::ReserveWrite,
            record: tender_node::FailStopRecord::Wallet,
        };
        assert!(classify_onchain_read_fail_stop(&OnchainSendReason::Offline).is_none());
        assert!(matches!(
            classify_onchain_read_fail_stop(&OnchainSendReason::FailStopped(Box::new(stop))),
            Some(FailStopReason::Recorded(_))
        ));
        assert!(matches!(
            classify_onchain_read_fail_stop(&OnchainSendReason::Unread(SettleError::Broadcast {
                id,
                source: NodeError::FailStopped,
                version: 1,
            })),
            Some(FailStopReason::Unrecorded)
        ));
    }

    #[test]
    fn every_onchain_failure_reason_is_retryable_under_its_own_name() {
        let all_reasons = [
            (
                OnchainSendFailure::CannotInitiateRbf,
                OnchainFailReason::CannotInitiateRbf,
            ),
            (
                OnchainSendFailure::ChannelClosing,
                OnchainFailReason::ChannelClosing,
            ),
            (
                OnchainSendFailure::ContributionInvalid,
                OnchainFailReason::ContributionInvalid,
            ),
            (
                OnchainSendFailure::CounterpartyAborted,
                OnchainFailReason::CounterpartyAborted,
            ),
            (
                OnchainSendFailure::FeeRateTooLow,
                OnchainFailReason::FeeRateTooLow,
            ),
            (
                OnchainSendFailure::Interrupted,
                OnchainFailReason::Interrupted,
            ),
            (
                OnchainSendFailure::LocallyCanceled,
                OnchainFailReason::LocallyCanceled,
            ),
            (
                OnchainSendFailure::NegotiationError,
                OnchainFailReason::NegotiationError,
            ),
            (
                OnchainSendFailure::PeerDisconnected,
                OnchainFailReason::PeerDisconnected,
            ),
            (OnchainSendFailure::Refused, OnchainFailReason::Refused),
            (OnchainSendFailure::Unknown, OnchainFailReason::Unknown),
        ];
        for (raw, expected) in all_reasons {
            assert_eq!(onchain_fail_reason(raw), expected);
            assert!(NoSend::OnchainFailed { reason: expected }.retryable());
        }
    }

    #[test]
    fn raw_bump_reason_covers_all_remaining_ambiguous_terminal_and_nested_fail_stop_variants() {
        let baseline = UiTxid([0xAA; 32]);
        let cell = || FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));

        let confirmed_existing = RawOnchainPayment::Signed {
            amount: Some(Sats(50_000)),
            fee: Some(Sats(141)),
            rate: UiSatPerKvb::new(1_000),
            state: SignedState::Confirmed {
                confirmations: core::num::NonZeroU32::MIN,
            },
            txid: baseline,
        };
        assert!(matches!(
            classify_raw_bump_reason(
                &RawBumpReason::NotConfirming(confirmed_existing),
                None,
                &cell()
            ),
            BumpHandOverAction::Answer {
                outcome: BumpAnswer::Confirmed(BumpedPayment { txid, .. }),
                raw: None,
            } if txid == baseline
        ));

        let conflicted_existing = RawOnchainPayment::Signed {
            amount: Some(Sats(50_000)),
            fee: Some(Sats(141)),
            rate: UiSatPerKvb::new(1_000),
            state: SignedState::Conflicted,
            txid: baseline,
        };
        let remaining = [
            (
                RawBumpReason::BumpInProgress,
                NoBump::BumpInProgress,
                "BumpInProgress",
            ),
            (RawBumpReason::Entropy, NoBump::Refused, "Entropy"),
            (RawBumpReason::Lost, NoBump::Unknown, "Lost"),
            (
                RawBumpReason::NotBumpable,
                NoBump::NotBumpable,
                "NotBumpable",
            ),
            (
                RawBumpReason::NotConfirming(conflicted_existing),
                NoBump::NotConfirming,
                "NotConfirming",
            ),
            (
                RawBumpReason::SignedUnrecorded,
                NoBump::Unknown,
                "SignedUnrecorded",
            ),
            (RawBumpReason::Unfinished, NoBump::Unknown, "Unfinished"),
            (
                RawBumpReason::Unread(RawOnchainNodeError::Other),
                NoBump::Unknown,
                "Unread",
            ),
            (RawBumpReason::Unrecorded, NoBump::Refused, "Unrecorded"),
            (
                RawBumpReason::Unsettled {
                    source: RawOnchainNodeError::Other,
                    why: Box::new(RawBumpReason::Offline),
                },
                NoBump::Unknown,
                "Unsettled",
            ),
        ];
        for (reason, expected, tag) in remaining {
            assert!(matches!(
                classify_raw_bump_reason(&reason, None, &cell()),
                BumpHandOverAction::Answer {
                    outcome: BumpAnswer::Failed(got),
                    raw: Some(got_tag),
                } if got == expected && got_tag == tag
            ));
        }

        let fail_stops = [
            RawBumpReason::FailStopped,
            RawBumpReason::Unread(RawOnchainNodeError::FailStopped),
            RawBumpReason::Unsettled {
                source: RawOnchainNodeError::FailStopped,
                why: Box::new(RawBumpReason::Offline),
            },
            RawBumpReason::Unsettled {
                source: RawOnchainNodeError::Other,
                why: Box::new(RawBumpReason::CannotBumpSplice(
                    RawOnchainNodeError::FailStopped,
                )),
            },
        ];
        for reason in fail_stops {
            assert!(matches!(
                classify_raw_bump_reason(&reason, None, &cell()),
                BumpHandOverAction::Halt(_)
            ));
        }
    }

    #[test]
    fn start_error_prefers_a_racing_fail_stop_over_start_timeout() {
        let cell = FailStopCell::new(Arc::default(), Arc::default());
        let mnemonic = Mnemonic::from_entropy(&[0x11; 16]).unwrap();
        let store_id = mnemonic.vss_store_id(Network::Regtest).unwrap();
        let vss_url: VssUrl = "http://127.0.0.1:8080/vss".parse().unwrap();
        let timeout = || Error::<std::io::Error>::StartTimeout {
            after: START_TIMEOUT,
            store_id: store_id.clone(),
            vss_url: vss_url.clone(),
        };
        assert!(matches!(
            start_error(timeout(), &cell),
            Error::StartTimeout { .. }
        ));
        let _ = cell.observe(None);
        assert!(matches!(
            start_error(timeout(), &cell),
            Error::FailStoppedUnrecorded
        ));
    }

    #[test]
    fn sweep_resolved_requires_supersede_before_offering_to_estimates_outbox() {
        let mut send_loop = SendLoop::default();
        let ticket = Ticket(42);
        let answer = Answer::SweepResolved {
            outcome: Err(tender_fw_ui::NoSweep::Busy),
            ticket,
        };
        send_loop.estimates.supersede(ticket);
        offer_send(&mut send_loop.estimates, ticket, answer.clone());
        assert_eq!(send_loop.estimates.head(), Some(&answer));
    }

    #[test]
    fn provision_configures_ram_only_tombstone_proof_graph_bounds() {
        struct NullCell;
        impl FreshnessCell for NullCell {
            fn read<'a>(
                &'a self,
                _store: &'a StoreIdentity,
            ) -> Pin<
                Box<
                    dyn Future<
                            Output = Result<
                                Option<tender_node::FreshnessCellState>,
                                tender_node::FreshnessCellError,
                            >,
                        > + Send
                        + 'a,
                >,
            > {
                Box::pin(async { Ok(None) })
            }
            fn write<'a>(
                &'a self,
                _store: &'a StoreIdentity,
                _state: &'a tender_node::FreshnessCellState,
            ) -> Pin<
                Box<dyn Future<Output = Result<(), tender_node::FreshnessCellError>> + Send + 'a>,
            > {
                Box::pin(async { Ok(()) })
            }
        }

        let entropy = Entropy::Twelve([0x22; 16]);
        let config = LoadedConfig {
            network: tender_fw_config::Network::Regtest,
            vss_url: "http://127.0.0.1:8080/vss".parse().unwrap(),
            esplora_url: "http://127.0.0.1:3002".parse().unwrap(),
            rgs_url: "http://127.0.0.1:8011/snapshot".parse().unwrap(),
            lsp: tender_node::Lsp {
                node_id: "020000000000000000000000000000000000000000000000000000000000000001"
                    .parse()
                    .unwrap(),
                address: "127.0.0.1:9735".parse().unwrap(),
            },
        };
        let lease = Lease {
            cell: Arc::new(NullCell),
            device_id: PersistentDeviceId([0x33; 32]),
        };
        let provision = Provision::new(&entropy, &config, lease).unwrap();
        assert!(!provision.settings.persist_network_graph);
        assert_eq!(
            provision.settings.network_graph_capacity,
            Some(NetworkGraphCapacity {
                nodes: 8_000,
                channels: 28_673,
            })
        );
        assert_eq!(
            provision.settings.rgs_limits,
            RgsLimits {
                max_channels: Some(28_671),
                max_nodes: Some(7_167),
                max_snapshot_bytes: Some(4 * 1024 * 1024),
                max_feature_bytes: Some(512),
                max_node_addresses: Some(4),
            }
        );

        // hashbrown 0.13.2 allocates 65,536 / 16,384 buckets (>28,672 / >7,168 items) and rehashes
        // in place forever while items + 1 <= capacity / 2.
        const {
            assert!(GRAPH_CHANNELS > 32_768 * 7 / 8);
            assert!((RGS_MAX_CHANNELS as usize + 1) * 2 <= 65_536 * 7 / 8);
            assert!(GRAPH_NODES > 8_192 * 7 / 8);
            assert!((RGS_MAX_NODES as usize + 1) * 2 <= 16_384 * 7 / 8);
        }
    }

    #[test]
    fn provision_sets_till_activity_cap_to_1000() {
        struct NullCell;
        impl FreshnessCell for NullCell {
            fn read<'a>(
                &'a self,
                _store: &'a StoreIdentity,
            ) -> Pin<
                Box<
                    dyn Future<
                            Output = Result<
                                Option<tender_node::FreshnessCellState>,
                                tender_node::FreshnessCellError,
                            >,
                        > + Send
                        + 'a,
                >,
            > {
                Box::pin(async { Ok(None) })
            }
            fn write<'a>(
                &'a self,
                _store: &'a StoreIdentity,
                _state: &'a tender_node::FreshnessCellState,
            ) -> Pin<
                Box<dyn Future<Output = Result<(), tender_node::FreshnessCellError>> + Send + 'a>,
            > {
                Box::pin(async { Ok(()) })
            }
        }

        let entropy = Entropy::Twelve([0x22; 16]);
        let config = LoadedConfig {
            network: tender_fw_config::Network::Regtest,
            vss_url: "http://127.0.0.1:8080/vss".parse().unwrap(),
            esplora_url: "http://127.0.0.1:3002".parse().unwrap(),
            rgs_url: "http://127.0.0.1:8011/snapshot".parse().unwrap(),
            lsp: tender_node::Lsp {
                node_id: "020000000000000000000000000000000000000000000000000000000000000001"
                    .parse()
                    .unwrap(),
                address: "127.0.0.1:9735".parse().unwrap(),
            },
        };
        let lease = Lease {
            cell: Arc::new(NullCell),
            device_id: PersistentDeviceId([0x33; 32]),
        };
        let provision = Provision::new(&entropy, &config, lease).unwrap();
        assert_eq!(
            provision.settings.max_activity_entries,
            MAX_ACTIVITY_ENTRIES
        );
        assert_eq!(provision.settings.max_activity_entries.get(), 1_000);
        assert_eq!(MaxActivityEntries::default().get(), 10_000);
    }

    #[test]
    fn routing_paused_latches_until_rgs_syncs() {
        let rejected = RgsSyncStatus::Rejected(tender_node::GraphSyncBoundError::TooManyChannels {
            count: 28_672,
            max: 28_671,
        });
        assert!(!next_routing_paused(false, RgsSyncStatus::NotSynced));
        assert!(!next_routing_paused(false, RgsSyncStatus::Failed));
        assert!(!next_routing_paused(
            false,
            RgsSyncStatus::Synced { timestamp: 1 }
        ));

        let paused = next_routing_paused(false, rejected);
        assert!(paused);
        assert!(next_routing_paused(paused, RgsSyncStatus::Failed));
        assert!(next_routing_paused(paused, RgsSyncStatus::NotSynced));
        assert!(next_routing_paused(paused, rejected));
        assert!(!next_routing_paused(
            paused,
            RgsSyncStatus::Synced { timestamp: 2 }
        ));
    }

    #[test]
    fn diagnostic_code_maps_node_faults_to_closed_codes() {
        let mnemonic = Mnemonic::from_entropy(&[0x11; 16]).unwrap();
        let store_id = mnemonic.vss_store_id(Network::Regtest).unwrap();
        let vss_url: VssUrl = "http://127.0.0.1:8080/vss".parse().unwrap();
        let open_vss = |source: VssStoreBuildError| Error::<std::io::Error>::Start {
            source: StartError::OpenVssStore {
                url: vss_url.clone(),
                source: Box::new(source),
            },
            store_id: store_id.clone(),
            vss_url: vss_url.clone(),
        };
        assert_eq!(
            diagnostic_code(&Error::<std::io::Error>::FailStoppedUnrecorded),
            DiagnosticCode::HaltFailStop
        );
        assert_eq!(
            diagnostic_code(&Error::<std::io::Error>::Halted),
            DiagnosticCode::HaltOther
        );
        assert_eq!(
            diagnostic_code(&Error::<std::io::Error>::StartTimeout {
                after: START_TIMEOUT,
                store_id: store_id.clone(),
                vss_url: vss_url.clone(),
            }),
            DiagnosticCode::HaltStartTimeout
        );
        assert_eq!(
            diagnostic_code(&Error::<std::io::Error>::Runtime(std::io::Error::other(
                "boom"
            ))),
            DiagnosticCode::HaltOther
        );
        assert_eq!(
            diagnostic_code(&open_vss(VssStoreBuildError::FreshnessCellFailed {
                operation: "read",
                error: tender_node::FreshnessCellError::InvalidLength { found: 3 },
            })),
            DiagnosticCode::HaltFreshness
        );
        assert_eq!(
            diagnostic_code(&open_vss(VssStoreBuildError::FreshnessMismatch {
                cell: None,
                mismatch: tender_node::FreshnessMismatch::HandedOff,
            })),
            DiagnosticCode::HaltFreshness
        );
        assert_eq!(
            diagnostic_code(&open_vss(VssStoreBuildError::KVStoreAlreadyInUse {
                lease_epoch: Some(7),
                last_heartbeat_secs: None,
            })),
            DiagnosticCode::HaltLeaseHeld { epoch: 7 }
        );
        assert_eq!(
            diagnostic_code(&open_vss(VssStoreBuildError::KVStoreAlreadyInUse {
                lease_epoch: None,
                last_heartbeat_secs: None,
            })),
            DiagnosticCode::HaltOther
        );
        assert_eq!(
            diagnostic_code(&open_vss(VssStoreBuildError::RemoteStoreNotFound {
                endpoint: vss_url.to_string(),
                store_id: store_id.to_string(),
            })),
            DiagnosticCode::HaltStoreNotFound
        );
        assert_eq!(
            diagnostic_code(&open_vss(VssStoreBuildError::StoreSetupFailed)),
            DiagnosticCode::HaltNodeStart
        );
    }

    fn test_sweep_rt() -> Box<SweepRuntime> {
        SweepRuntime::new(
            SweepInput {
                control: Arc::new(tender_fw_boot::sweep_loop::SweepControl::new(None)),
                holds_sweeps: Arc::new(AtomicBool::new(false)),
                pending: Arc::default(),
            },
            Arc::new(Mutex::new(SweepSignals::default())),
        )
    }

    fn test_lnurl_params() -> tender_node::LnurlPayParams {
        tender_node::LnurlPayParams::new(
            tender_node::core::lnurl::PayRequest {
                callback: "https://example.com/cb",
                description: Some("Coffee".to_owned()),
                mandatory_payer_data: false,
                max_sendable: tender_node::Msat(100_000),
                metadata: "[[\"text/plain\",\"Coffee\"]]",
                min_sendable: tender_node::Msat(1_000),
                tag: "payRequest",
            },
            Network::Signet,
        )
        .unwrap()
    }

    #[test]
    fn superseded_lnurl_resolve_discards_without_overwriting_slot_and_keeps_timeout_cooldown() {
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let (sender, answers) = mpsc::sync_channel(4);
        let ui = OneSlot(sender);
        let mut send_loop = SendLoop {
            latest_parse_ticket: Some(Ticket(2)),
            ..SendLoop::default()
        };
        let mut sweep_rt = test_sweep_rt();
        let params = test_lnurl_params();
        let target: LnurlTarget = "alice@example.com".parse().unwrap();

        let t0 = Duration::from_secs(10);
        finish_pay_resolve(
            &mut send_loop,
            &mut sweep_rt,
            t0,
            &ui,
            Ticket(1),
            Ok(Ok((target.clone(), RedactedLnurlParams(params.clone())))),
            &fail_stop,
            tender_fw_config::Network::Mutinynet,
        )
        .unwrap();
        assert!(answers.try_recv().is_err());
        assert!(send_loop.slot.payable(Ticket(1)).is_none());

        finish_pay_resolve(
            &mut send_loop,
            &mut sweep_rt,
            t0,
            &ui,
            Ticket(1),
            Ok(Err(LnurlError::TimedOut {
                waited: Duration::from_secs(15),
            })),
            &fail_stop,
            tender_fw_config::Network::Mutinynet,
        )
        .unwrap();
        assert!(answers.try_recv().is_err());
        assert!(sweep_rt.in_timeout_cooldown(t0 + Duration::from_secs(1)));

        finish_pay_resolve(
            &mut send_loop,
            &mut sweep_rt,
            Duration::from_secs(100),
            &ui,
            Ticket(2),
            Ok(Ok((target, RedactedLnurlParams(params)))),
            &fail_stop,
            tender_fw_config::Network::Mutinynet,
        )
        .unwrap();
        assert!(send_loop.slot.payable(Ticket(2)).is_some());
        assert!(matches!(
            answers.try_recv(),
            Ok(Answer::Parsed {
                parsed: Ok(ParsedDestination::Lnurl(_)),
                ticket: Ticket(2),
            })
        ));
    }

    #[test]
    fn pay_prepare_panic_records_timeout_cooldown_and_offers_via_estimates_outbox() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let mut send_loop = SendLoop {
            latest_parse_ticket: Some(Ticket(2)),
            latest_prepare_ticket: Some(Ticket(4)),
            ..SendLoop::default()
        };
        let mut sweep_rt = test_sweep_rt();
        let join_err = rt
            .block_on(async { tokio::spawn(async move { panic!("simulated panic") }).await })
            .unwrap_err();
        let t1 = Duration::from_secs(100);
        send_loop.estimates.supersede(Ticket(4));
        finish_pay_prepare(
            &mut send_loop,
            &mut sweep_rt,
            t1,
            Ticket(2),
            Ticket(4),
            Err(join_err),
            &fail_stop,
        )
        .unwrap();
        assert!(sweep_rt.in_timeout_cooldown(t1 + Duration::from_secs(1)));
        assert_eq!(
            send_loop.estimates.head(),
            Some(&Answer::LightningPrepared {
                outcome: Err(NoPrepare::Unavailable),
                ticket: Ticket(4),
            })
        );
    }

    fn test_bolt11_payable() -> Payable {
        use bitcoin::secp256k1::{Secp256k1, SecretKey};
        use lightning::types::payment::{PaymentHash as LdkPaymentHash, PaymentSecret};
        use lightning_invoice::{Currency, InvoiceBuilder};

        let secp = Secp256k1::new();
        let key = SecretKey::from_slice(&[0x42; 32]).unwrap();
        let invoice = InvoiceBuilder::new(Currency::Regtest)
            .description("Stale".to_owned())
            .payment_hash(LdkPaymentHash([0x22; 32]))
            .payment_secret(PaymentSecret([0x33; 32]))
            .duration_since_epoch(Duration::from_secs(1_000))
            .expiry_time(Duration::from_secs(3_600))
            .min_final_cltv_expiry_delta(144)
            .amount_milli_satoshis(25_000)
            .build_signed(|hash| secp.sign_ecdsa_recoverable(hash, &key))
            .unwrap();
        let Destination::Bolt11(payable) = tender_node::core::scan::destination(
            &invoice.to_string(),
            Network::Regtest,
            Duration::from_secs(1_000),
        )
        .unwrap() else {
            panic!("expected regtest BOLT 11 invoice");
        };
        payable
    }

    fn test_sweep_prepare_task(rt: &Runtime) -> LnurlTask {
        let handle = rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Err(LnurlSendError::NoUsableChannel)
        });
        LnurlTask::SweepPrepare {
            generation: 1,
            handle,
            snap: tender_fw_boot::sweep_loop::SweepTriggerSnapshot {
                fresh_funding: true,
                funding_seq: 1,
                lagged: false,
                manual_gen: 0,
                policy_gen: 1,
                resets_retries: true,
            },
        }
    }

    fn assert_lnurl_lane_refuses_both(
        rt: &Runtime,
        send_loop: &mut SendLoop,
        sweep_rt: &mut SweepRuntime,
        lnurl: &mut Option<LnurlTask>,
        fail_stop: &FailStopCell,
        now: Duration,
        (resolve_ticket, prepare_ticket): (Ticket, Ticket),
    ) {
        assert_eq!(
            admit_pay_resolve(rt, sweep_rt, now, lnurl, fail_stop, resolve_ticket, || {
                unreachable!("must refuse before spawning")
            })
            .unwrap(),
            Err(NoParse::LnurlBusy)
        );
        admit_pay_prepare(
            rt,
            send_loop,
            sweep_rt,
            now,
            lnurl,
            fail_stop,
            Ticket(10),
            prepare_ticket,
            |_, _| unreachable!("must refuse before spawning"),
        )
        .unwrap();
        assert_eq!(
            send_loop.estimates.head(),
            Some(&Answer::LightningPrepared {
                outcome: Err(NoPrepare::Busy),
                ticket: prepare_ticket,
            })
        );
    }

    #[test]
    fn preempting_sweep_prepare_admits_pay_resolve_and_pay_prepare_while_timeout_blocks_both() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let mut sweep_rt = test_sweep_rt();
        let mut send_loop = SendLoop::default();
        send_loop.slot.store_lnurl(
            Ticket(10),
            PendingDestination::Lnurl {
                params: Box::new(RedactedLnurlParams(test_lnurl_params())),
                prepared: None,
                target: "alice@example.com".parse().unwrap(),
            },
        );
        let mut lnurl = Some(test_sweep_prepare_task(&rt));

        let t0 = Duration::from_secs(10);
        let admitted = admit_pay_resolve(
            &rt,
            &mut sweep_rt,
            t0,
            &mut lnurl,
            &fail_stop,
            Ticket(10),
            || {
                rt.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    Err(LnurlError::TimedOut {
                        waited: Duration::from_secs(15),
                    })
                })
            },
        )
        .unwrap();
        assert_eq!(admitted, Ok(()));
        assert!(matches!(
            lnurl,
            Some(LnurlTask::PayResolve {
                ticket: Ticket(10),
                ..
            })
        ));
        assert_lnurl_lane_refuses_both(
            &rt,
            &mut send_loop,
            &mut sweep_rt,
            &mut lnurl,
            &fail_stop,
            t0 + Duration::from_secs(1),
            (Ticket(11), Ticket(12)),
        );

        if let Some(LnurlTask::PayResolve { handle, .. }) = lnurl.take() {
            handle.abort();
        }
        admit_pay_prepare(
            &rt,
            &mut send_loop,
            &mut sweep_rt,
            t0 + Duration::from_secs(2),
            &mut lnurl,
            &fail_stop,
            Ticket(10),
            Ticket(13),
            |_, _| {
                rt.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    Err(LnurlSendError::NoUsableChannel)
                })
            },
        )
        .unwrap();
        assert!(matches!(
            lnurl,
            Some(LnurlTask::PayPrepare {
                parse_ticket: Ticket(10),
                ticket: Ticket(13),
                ..
            })
        ));
        if let Some(LnurlTask::PayPrepare { handle, .. }) = lnurl.take() {
            handle.abort();
        }

        sweep_rt.note_timeout_cooldown(t0 + Duration::from_secs(5));
        assert_lnurl_lane_refuses_both(
            &rt,
            &mut send_loop,
            &mut sweep_rt,
            &mut lnurl,
            &fail_stop,
            t0 + Duration::from_secs(10),
            (Ticket(14), Ticket(15)),
        );
    }

    #[test]
    fn superseded_pay_prepare_and_bolt11_send_all_discard_silently_and_keep_timeout_cooldown() {
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let mut sweep_rt = test_sweep_rt();
        let target: LnurlTarget = "alice@example.com".parse().unwrap();
        let params = test_lnurl_params();
        let mut send_loop = SendLoop {
            latest_parse_ticket: Some(Ticket(2)),
            latest_prepare_ticket: Some(Ticket(5)),
            ..SendLoop::default()
        };
        send_loop.slot.store_lnurl(
            Ticket(2),
            PendingDestination::Lnurl {
                params: Box::new(RedactedLnurlParams(params)),
                prepared: None,
                target,
            },
        );
        send_loop.estimates.supersede(Ticket(5));

        let amount = Msat(10_000);
        let max_fee = tender_fw_ui::default_routing_fee(amount);
        let prepared = RedactedPreparedSend(tender_node::PreparedLightningSend {
            payable: test_bolt11_payable(),
            amount: tender_node::Msat(amount.0),
            max_fee: MaxRoutingFee(tender_node::Msat(max_fee.0)),
            clamped: false,
            description: "Stale invoice".to_owned(),
        });

        let t0 = Duration::from_secs(20);
        finish_pay_prepare(
            &mut send_loop,
            &mut sweep_rt,
            t0,
            Ticket(2),
            Ticket(4),
            Ok(Ok(prepared)),
            &fail_stop,
        )
        .unwrap();
        assert!(send_loop.estimates.head().is_none());
        assert!(matches!(
            send_loop.slot.payable(Ticket(2)),
            Some(PendingDestination::Lnurl { prepared: None, .. })
        ));

        finish_pay_prepare(
            &mut send_loop,
            &mut sweep_rt,
            t0,
            Ticket(2),
            Ticket(4),
            Ok(Err(LnurlSendError::Lnurl(LnurlError::TimedOut {
                waited: Duration::from_secs(15),
            }))),
            &fail_stop,
        )
        .unwrap();
        assert!(send_loop.estimates.head().is_none());
        assert!(sweep_rt.in_timeout_cooldown(t0 + Duration::from_secs(1)));

        finish_quote_output(
            &mut send_loop.estimates,
            &send_loop.slot,
            send_loop.latest_parse_ticket,
            send_loop.latest_prepare_ticket,
            QuoteKind::Bolt11SendAll,
            Ticket(4),
            Ok(QuoteOutput::Bolt11SendAll {
                parse_ticket: Ticket(2),
                result: Ok(SendAllPlan {
                    amount: tender_node::Msat(50_000),
                    max_fee: MaxRoutingFee(tender_node::Msat(50_500)),
                    clamped: false,
                }),
            }),
            &fail_stop,
        )
        .unwrap();
        assert!(send_loop.estimates.head().is_none());
    }

    #[test]
    fn finish_pay_prepare_populates_slot_and_returns_fresh_description() {
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let mut sweep_rt = test_sweep_rt();
        let target: LnurlTarget = "alice@example.com".parse().unwrap();
        let params = test_lnurl_params();
        let mut send_loop = SendLoop {
            latest_parse_ticket: Some(Ticket(2)),
            latest_prepare_ticket: Some(Ticket(6)),
            ..SendLoop::default()
        };
        send_loop.slot.store_lnurl(
            Ticket(2),
            PendingDestination::Lnurl {
                params: Box::new(RedactedLnurlParams(params)),
                prepared: None,
                target,
            },
        );
        send_loop.estimates.supersede(Ticket(6));

        let amount = Msat(25_000);
        let max_fee = tender_fw_ui::default_routing_fee(amount);
        let prepared = RedactedPreparedSend(tender_node::PreparedLightningSend {
            payable: test_bolt11_payable(),
            amount: tender_node::Msat(amount.0),
            max_fee: MaxRoutingFee(tender_node::Msat(max_fee.0)),
            clamped: true,
            description: "Fresh invoice memo".to_owned(),
        });

        finish_pay_prepare(
            &mut send_loop,
            &mut sweep_rt,
            Duration::from_secs(50),
            Ticket(2),
            Ticket(6),
            Ok(Ok(prepared)),
            &fail_stop,
        )
        .unwrap();

        let Some(Answer::LightningPrepared {
            outcome: Ok(quote),
            ticket: Ticket(6),
        }) = send_loop.estimates.head()
        else {
            panic!("expected Ok(quote) in estimates outbox");
        };
        assert_eq!(quote.amount, amount);
        assert_eq!(quote.max_fee, max_fee);
        assert!(quote.clamped);
        assert!(quote.expires.is_some());
        assert_eq!(quote.description(), Some("Fresh invoice memo"));
        assert!(matches!(
            send_loop.slot.payable(Ticket(2)),
            Some(PendingDestination::Lnurl {
                prepared: Some(slot),
                ..
            }) if slot.prepare_ticket == Ticket(6)
        ));
        assert!(
            send_loop
                .slot
                .prepare(
                    false,
                    Ticket(2),
                    tender_fw_ui::SendConsent::PreparedLnurl {
                        amount,
                        prepare_ticket: Ticket(6),
                    },
                    max_fee,
                )
                .is_ok()
        );
        assert_eq!(
            send_loop
                .slot
                .prepare(
                    false,
                    Ticket(2),
                    tender_fw_ui::SendConsent::PreparedLnurl {
                        amount,
                        prepare_ticket: Ticket(999),
                    },
                    max_fee,
                )
                .err(),
            Some(NoSend::Stale)
        );
    }

    #[test]
    fn non_quiescent_stop_errors_abandon_and_leak_the_runtime() {
        let not_quiescent = StopError::NotQuiescent { unhandled: None };
        let node_not_quiescent = StopError::Node {
            quiescent: false,
            source: NodeError::NotRunning,
            unhandled: None,
        };
        let node_quiescent = StopError::Node {
            quiescent: true,
            source: NodeError::NotRunning,
            unhandled: None,
        };
        let detached = StopError::DetachedTasksTimedOut {
            remaining: 1,
            unhandled: None,
            waited: Duration::from_secs(5),
        };

        log_stop_error(&not_quiescent);
        log_stop_error(&node_not_quiescent);
        log_stop_error(&node_quiescent);
        log_stop_error(&detached);

        assert_eq!(stop_outcome(&not_quiescent), Drained::Abandoned);
        assert_eq!(stop_outcome(&node_not_quiescent), Drained::Abandoned);
        assert_eq!(stop_outcome(&detached), Drained::Abandoned);
        assert_eq!(stop_outcome(&node_quiescent), Drained::Clear);

        assert!(leak_runtime(
            false,
            false,
            stop_outcome(&not_quiescent) == Drained::Abandoned
        ));
        assert!(leak_runtime(
            false,
            false,
            stop_outcome(&node_not_quiescent) == Drained::Abandoned
        ));
        assert!(!leak_runtime(
            false,
            false,
            stop_outcome(&node_quiescent) == Drained::Abandoned
        ));
    }

    #[test]
    fn replacing_more_than_16_active_followers_cancels_each_cleanly() {
        struct DropCount(Arc<AtomicUsize>);
        impl Drop for DropCount {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::AcqRel);
            }
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let fail_stop =
            FailStopCell::new(Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut slot: Option<JoinHandle<()>> = None;

        for replaced in 0..20 {
            unfollow_or_fail_stop(&runtime, &mut slot, |handle| handle, &fail_stop).unwrap();
            assert!(slot.is_none());
            assert_eq!(dropped.load(Ordering::Acquire), replaced);
            let guard = DropCount(Arc::clone(&dropped));
            slot = Some(runtime.spawn(async move {
                let _guard = guard;
                core::future::pending::<()>().await;
            }));
        }
        unfollow_or_fail_stop(&runtime, &mut slot, |handle| handle, &fail_stop).unwrap();
        assert!(slot.is_none());
        assert_eq!(dropped.load(Ordering::Acquire), 20);
    }
}
