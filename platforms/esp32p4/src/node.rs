//! Specs 00 and 01: the node, Tender over ldk-node with its state in VSS and its graph from RGS.

use core::fmt;
use core::task::Waker;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use emlit_boot::asks::take_ended;
use emlit_boot::follow::{FollowStep, Followed, follow_step};
use emlit_boot::locks::lock_warning;
use emlit_boot::node::{
    AwaitingInitial, AwaitingStart, BalanceRead, BalanceReading, Running, StatusSample, StopReason,
    Stopped, until_fail_stop,
};
use emlit_boot::outbox::{Issued, Offered, Outbox, Sent};
use emlit_boot::pending::{PendingParts, PendingReason};
use emlit_boot::stacks::Thread;
use emlit_seed::Entropy;
use emlit_ui::{
    Answer, INVOICES_PER_BOOT, InvoiceText, Msat, NoAddress, NoInvoice, NoPayment, Paid, Report,
    Sats, Ticket, Time, Typed, chain,
};

use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::sys::{ESP_TASK_PRIO_MIN, EspError, vTaskPrioritySet};
use tender_node::bitcoin::secp256k1;
use tender_node::io::vss_store::{VssStore, VssStoreBuildError, VssStoreBuilder};
use tender_node::{
    BalanceError, DEFAULT_EXPIRY_SECS, EntropyError, EsploraLimits, EsploraSyncConcurrency,
    EventsEnded, FailStop, FailedBack, FollowError, InvoiceEnd, InvoiceError, LockReportError,
    LogSink, Lsp, MaxLiquidityFee, MaxOnchainFeeRate, MaxSpliceInFeeShare, Mnemonic, Network,
    NetworkGraphCapacity, Next, PaymentHash, PendingPart, Receivable, ReceiveError, Settings,
    SettingsError, SocketAddressParseError, StartError, StatusError, StopError, StuckSendAfter,
    Subscription, ToSelfDelay, TxPrevoutBudget, VssStoreId, VssStoreIdError, Wallet, WalletEvent,
    WalletStatus, ldk_network, receive_qr,
};
use tokio::runtime::Runtime;
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinHandle};

use emlit_board::psram;
use emlit_esp32p4::heap;
use emlit_esp32p4::ui::{Answerer, Reporter};

use crate::asks::Asks;
use crate::stacks;

const VSS_URL: Option<&str> = non_empty(option_env!("EMLIT_VSS_URL"));
const ESPLORA_URL: Option<&str> = non_empty(option_env!("EMLIT_ESPLORA_URL"));
/// ldk-node appends `/<timestamp>` (ldk-node 175cd67 `src/gossip.rs:130`).
const RGS_URL: Option<&str> = non_empty(option_env!("EMLIT_RGS_URL"));
const LSP_NODE_ID: Option<&str> = non_empty(option_env!("EMLIT_LSP_NODE_ID"));
const LSP_ADDRESS: Option<&str> = non_empty(option_env!("EMLIT_LSP_ADDRESS"));

/// Mutinynet shares signet's genesis block (spec 00, Evidence).
#[cfg(not(feature = "regtest"))]
const NETWORK: Network = Network::Signet;
#[cfg(not(feature = "regtest"))]
pub const SCREEN_NETWORK: emlit_ui::Network = emlit_ui::Network::Mutinynet;
#[cfg(feature = "regtest")]
const NETWORK: Network = Network::Regtest;
#[cfg(feature = "regtest")]
pub const SCREEN_NETWORK: emlit_ui::Network = emlit_ui::Network::Regtest;
const _: () = assert!(
    matches!(
        (NETWORK, SCREEN_NETWORK),
        (Network::Signet, emlit_ui::Network::Mutinynet)
            | (Network::Regtest, emlit_ui::Network::Regtest)
    ),
    "node and screen networks must match and stay on mutinynet or regtest (spec 05, Image)"
);
const GRAPH_NODES: usize = 1_000;
const GRAPH_CHANNELS: usize = 5_000;

/// Requests the on-chain wallet's sync keeps in flight; each walk holds its own page's prevouts
/// and the transactions it fetched (spec 00, Boundaries).
const WALLET_SYNC_REQUESTS: u32 = 1;
/// Bytes of any non-raw body read whole: JSON, hex or text (spec 00, Boundaries).
const MAX_RESPONSE: u32 = 1024 * 1024;
/// Bytes of prevouts one transaction may count; past it every on-chain sync fails (spec 00).
const MAX_TX_PREVOUTS: u32 = 1024 * 1024;
/// Bytes one history page's prevouts may hold; past it a transaction loses its fee (spec 00).
const MAX_PAGE_PREVOUTS: u32 = 4 * 1024 * 1024;

const WORKERS: usize = 1;
/// Fewer lets lookups stopped followers leave, one an invoice, fill the pool and stall the node.
const BLOCKING_THREADS: usize = 4 + INVOICES_PER_BOOT as usize;
/// One frame of LDK's peer handler takes 166,176 B (spec 00, Evidence).
pub const WORKER_STACK: usize = 384 * 1024;
/// File descriptors for ESP-IDF's eventfd VFS, which tokio's I/O driver needs (spec 00, Evidence).
const EVENTFDS: usize = 8;
const STATUS_INTERVAL: Duration = Duration::from_secs(120);
const BALANCE_BACKSTOP: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(1);
/// How long dropping the runtime waits for its blocking work (spec 00, Failure Modes).
const RUNTIME_DROP: Duration = Duration::from_secs(10);
/// How long a halt waits for an invoice being made (spec 00, Failure Modes).
const HALT_DRAIN: Duration = Duration::from_secs(60);

/// What main forwards from the UI to the node.
pub enum NodeAsk {
    Address,
    Invoice { ticket: Ticket, amount: Typed },
}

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
pub enum Error {
    #[error("registering ESP-IDF's eventfd VFS with {EVENTFDS} descriptors")]
    Eventfd(#[source] EspError),
    #[error("Tender's event loop ended")]
    EventsEnded(#[source] EventsEnded),
    #[error("fail-stop")]
    FailStopped(#[source] FailStop),
    #[error("the node started after the boot had halted, so it is stopped again")]
    Halted,
    #[error("reading the initial balance from VSS store {store_id} at {vss_url}")]
    InitialBalance {
        #[source]
        source: ReadBalanceError,
        store_id: VssStoreId,
        vss_url: &'static str,
    },
    #[error("building the tokio runtime, {WORKERS} worker and {BLOCKING_THREADS} blocking threads")]
    Runtime(#[source] std::io::Error),
    #[error("putting tokio's thread stacks in PSRAM")]
    StackConfig(#[source] EspError),
    #[error("starting the node on VSS store {store_id} at {vss_url}")]
    Start {
        #[source]
        source: StartError,
        store_id: VssStoreId,
        vss_url: &'static str,
    },
    #[error("reading the node's status")]
    Status(#[source] StatusError),
    #[error("building VSS store {store_id} at {vss_url}")]
    VssBuild {
        #[source]
        source: VssStoreBuildError,
        store_id: VssStoreId,
        vss_url: &'static str,
    },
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
    #[error("parsing EMLIT_ESPLORA_URL: not a valid http:// or https:// base URL")]
    EsploraUrl,
    #[error("parsing EMLIT_LSP_ADDRESS")]
    LspAddress(#[source] SocketAddressParseError),
    #[error("parsing EMLIT_LSP_NODE_ID")]
    LspNodeId(#[source] secp256k1::Error),
    #[error("no EMLIT_ESPLORA_URL in the build environment")]
    NoEsploraUrl,
    #[error("no EMLIT_LSP_ADDRESS in the build environment")]
    NoLspAddress,
    #[error("no EMLIT_LSP_NODE_ID in the build environment")]
    NoLspNodeId,
    #[error("no EMLIT_RGS_URL in the build environment")]
    NoRgsUrl,
    #[error("no EMLIT_VSS_URL in the build environment")]
    NoVssUrl,
    #[error("parsing EMLIT_RGS_URL: not a valid http:// or https:// base URL")]
    RgsUrl,
    #[error("deriving the VSS store id from the seed")]
    StoreId(#[source] VssStoreIdError),
}

pub struct Provision {
    mnemonic: Mnemonic,
    settings: Settings,
    store_id: VssStoreId,
    vss_url: &'static str,
}

impl Provision {
    /// From the seed's entropy and the build's configuration.
    pub fn new(entropy: &Entropy) -> Result<Self, ProvisionError> {
        let mnemonic =
            Mnemonic::from_entropy(entropy.reveal()).map_err(|source| ProvisionError::Entropy {
                source,
                words: entropy.words(),
            })?;
        let store_id = mnemonic
            .vss_store_id(NETWORK)
            .map_err(ProvisionError::StoreId)?;
        let esplora_url = ESPLORA_URL
            .ok_or(ProvisionError::NoEsploraUrl)?
            .parse()
            .map_err(|_| ProvisionError::EsploraUrl)?;
        let rgs_url = RGS_URL
            .ok_or(ProvisionError::NoRgsUrl)?
            .parse()
            .map_err(|_| ProvisionError::RgsUrl)?;
        let lsp = Lsp {
            node_id: LSP_NODE_ID
                .ok_or(ProvisionError::NoLspNodeId)?
                .parse()
                .map_err(ProvisionError::LspNodeId)?,
            address: LSP_ADDRESS
                .ok_or(ProvisionError::NoLspAddress)?
                .parse()
                .map_err(ProvisionError::LspAddress)?,
        };
        let settings = Settings {
            network: NETWORK,
            esplora_url,
            esplora_limits: esplora_limits().map_err(ProvisionError::EsploraLimits)?,
            onchain_sync_interval: None,
            // Default is a file logger with no path, which start_with_store refuses.
            log: LogSink::Facade,
            lsp,
            rgs_url,
            rgs_timeout: None,
            network_graph_capacity: Some(NetworkGraphCapacity {
                nodes: GRAPH_NODES,
                channels: GRAPH_CHANNELS,
            }),
            our_to_self_delay: ToSelfDelay::default(),
            max_liquidity_fee: MaxLiquidityFee::default(),
            max_routing_fee: None,
            max_onchain_fee_rate: MaxOnchainFeeRate::default(),
            max_splice_in_fee_share: MaxSpliceInFeeShare::default(),
            stuck_send_after: StuckSendAfter::default(),
        };
        Ok(Self {
            mnemonic,
            settings,
            store_id,
            vss_url: VSS_URL.ok_or(ProvisionError::NoVssUrl)?,
        })
    }
}

fn esplora_limits() -> Result<EsploraLimits, SettingsError> {
    EsploraLimits::new(
        EsploraSyncConcurrency::new(WALLET_SYNC_REQUESTS)?,
        TxPrevoutBudget::new(MAX_TX_PREVOUTS)?,
        MAX_PAGE_PREVOUTS,
    )?
    .with_max_response_bytes(MAX_RESPONSE)
}

/// An empty value in .env.local is unset.
const fn non_empty(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

fn log_status(wallet: &Wallet, status: &WalletStatus, balance: BalanceReading) {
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
        balance.pending,
        balance.held,
        balance.uncounted,
        balance.synced.map(|synced| synced.0),
    );
    heap::log();
    stacks::measure(Thread::Node);
    stacks::log();
}

const fn pending_reason<Tx, Ch, Ph>(part: &PendingPart<Tx, Ch, Ph>) -> PendingReason {
    match part {
        PendingPart::BelowDust { .. } => PendingReason::BelowDust,
        PendingPart::BelowFee { .. } => PendingReason::BelowFee,
        PendingPart::Closing { .. } => PendingReason::Closing,
        PendingPart::FeeOverLimit { .. } => PendingReason::FeeOverLimit,
        PendingPart::FeeOverShare { .. } => PendingReason::FeeOverShare,
        PendingPart::IncomingPayment { .. } => PendingReason::IncomingPayment,
        PendingPart::NoChannel { .. } => PendingReason::NoChannel,
        PendingPart::Outgoing { .. } => PendingReason::Outgoing,
        PendingPart::Splicing { .. } => PendingReason::Splicing,
        PendingPart::Unconfirmed { .. } => PendingReason::Unconfirmed,
        PendingPart::Waiting { .. } => PendingReason::Waiting,
    }
}

fn status_sample(status: &WalletStatus) -> StatusSample {
    StatusSample {
        lsp_connected: status.lsp_connected,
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
/// on-chain sync trigger already covers (`OnchainReceived`) (spec 01, Rendering).
const fn wake(event: &WalletEvent) -> Option<Wake> {
    let (event, payment_hash) = match *event {
        WalletEvent::FailedBack { .. }
        | WalletEvent::InvoiceExpired { .. }
        | WalletEvent::OnchainReceived { .. } => return None,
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

type Stop = StopReason<EventsEnded, ReadBalanceError, StatusError, FailStop>;

struct FailStopInner {
    /// `Boot`'s condvar, woken without acquiring `Boot`'s phase lock.
    boot_left: Arc<Condvar>,
    cause: OnceLock<FailStop>,
    /// `Asks::waker()`, set once before starting the node.
    loop_wake: OnceLock<Waker>,
    notify: Notify,
}

/// The node's fail-stop, kept by its handler for the node's thread and boot deadline to halt on.
#[derive(Clone)]
pub struct FailStopCell(Arc<FailStopInner>);

impl FailStopCell {
    pub fn new(boot_left: Arc<Condvar>) -> Self {
        Self(Arc::new(FailStopInner {
            boot_left,
            cause: OnceLock::new(),
            loop_wake: OnceLock::new(),
            notify: Notify::new(),
        }))
    }

    /// Tender calls it once, maybe in a `Drop` or under an ldk-node lock, so it only stores and
    /// signals leaf primitives without taking `Boot`'s lock or logging (`Wallet::start_with_store`).
    fn handler(&self) -> impl Fn(&FailStop) + Send + Sync + 'static {
        let inner = Arc::clone(&self.0);
        move |stop| {
            let _ = inner.cause.set(stop.clone());
            inner.notify.notify_waiters();
            inner.boot_left.notify_all();
            if let Some(waker) = inner.loop_wake.get() {
                waker.wake_by_ref();
            }
        }
    }

    pub fn get(&self) -> Option<FailStop> {
        self.0.cause.get().cloned()
    }

    pub fn is_set(&self) -> bool {
        self.0.cause.get().is_some()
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
) -> Result<F::Output, Stopped<FailStop, F::Output>> {
    // Construct `Notified` before the first `fail_stop.get()` inside `until_fail_stop`.
    let wake = fail_stop.notified();
    runtime.block_on(until_fail_stop(work, wake, || fail_stop.get()))
}

pub struct Hooks<S, H, E> {
    pub fail_stop: FailStopCell,
    pub halted: H,
    pub halting: E,
    pub started: S,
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
    follow: Option<Following>,
    reader: JoinHandle<()>,
    receive: Option<Receiving>,
    slot: Arc<BalanceSlot>,
    waker: JoinHandle<()>,
}

/// The one invoice followed, made for the request that took `ticket`.
struct Following {
    handle: JoinHandle<Result<Paid, NoPayment>>,
    payment_hash: PaymentHash,
    ticket: Ticket,
}

/// The one receive under way, for the request that took `ticket`.
struct Receiving {
    amount: Typed,
    handle: JoinHandle<Result<Receivable, ReceiveError>>,
    ticket: Ticket,
}

/// Whether a halt's wait for the receive under way ran out.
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
    ) -> (Self, WalletTasks) {
        let refresh = Arc::new(Notify::new());
        let slot = Arc::new(BalanceSlot::default());
        let waker_refresh = Arc::clone(&refresh);
        let waker = runtime.spawn(async move {
            loop {
                match subscription.next().await {
                    Next::Ended => return,
                    Next::Event(event) => {
                        if let Some(wake) = wake(&event) {
                            log::info!("balance read woken by {wake}");
                            waker_refresh.notify_one();
                        }
                    }
                    Next::Lagged(missed) => {
                        log::info!("balance read woken by lagged {missed}");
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
                            let parts: PendingParts = report
                                .pending
                                .iter()
                                .map(|part| (pending_reason(part), Msat(part.amount().0)))
                                .collect();
                            log::info!(
                                "balance read: pending {} in {} parts: {parts}",
                                Msat(report.balance.pending.0),
                                report.pending.len(),
                            );
                            Ok(BalanceReading {
                                held: Sats(locks.held_total().0),
                                pending: Msat(report.balance.pending.0),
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
                let _ = tokio::time::timeout(BALANCE_BACKSTOP, task_refresh.notified()).await;
            }
        });
        let tasks = WalletTasks {
            follow: None,
            reader,
            receive: None,
            slot: Arc::clone(&slot),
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

/// Waits at most [`HALT_DRAIN`] for the receive under way and logs its result, abandoning it past
/// that.
// Kept out of `stop_wallet` so `stop_wallet` stays under its 2048 B frame limit (`just frames`).
#[inline(never)]
fn drain(runtime: &Runtime, receive: Option<Receiving>) -> Drained {
    let Some(Receiving {
        amount,
        handle,
        ticket,
    }) = receive
    else {
        return Drained::Clear;
    };
    let (joined, drained) = waited(runtime, handle, HALT_DRAIN);
    match (flattened(joined), drained) {
        (Err(error @ ReceiveFailed::Joined(_)), Drained::Abandoned) => log::warn!(
            "abandoned the receive of {} for ticket {} after {HALT_DRAIN:?}, which Tender may \
             still record: {}",
            emlit_ui::Sats::from(amount),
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

/// Returns only once the follower has dropped its wallet, which `Wallet::stop` needs unshared.
fn unfollow(runtime: &Runtime, follow: Option<Following>) {
    if let Some(Following { handle, .. }) = follow {
        handle.abort();
        let _ = runtime.block_on(handle);
    }
}

/// Leaves `slot` filled when cancelled mid-flight so `stop_wallet` still joins it before unwrap.
fn unfollow_or_fail_stop(
    runtime: &Runtime,
    slot: &mut Option<Following>,
    fail_stop: &FailStopCell,
) -> Result<(), FailStop> {
    let Some(following) = slot.as_mut() else {
        return Ok(());
    };
    following.handle.abort();
    if let Err(Stopped { cause, finished }) =
        block_on_or_fail_stop(runtime, fail_stop, &mut following.handle)
    {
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
) -> Result<Result<WalletStatus, StatusError>, FailStop> {
    block_on_or_fail_stop(runtime, fail_stop, wallet.status()).map_err(
        |Stopped { cause, finished }| {
            if let Some(Err(error)) = finished {
                log::warn!("halting on the fail-stop, not on: {}", chain(&error));
            }
            cause
        },
    )
}

/// Drains the receive, then stops the other tasks and the wallet, in that order (spec 00, Failure
/// Modes).
fn stop_wallet(
    runtime: &Runtime,
    WalletTasks {
        follow,
        reader,
        receive,
        slot,
        waker,
    }: WalletTasks,
    wallet: Arc<Wallet>,
) -> Drained {
    let drained = drain(runtime, receive);
    unfollow(runtime, follow);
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
    match Arc::try_unwrap(wallet) {
        Ok(wallet) => match runtime.block_on(wallet.stop()) {
            Err(StopError::Events(unhandled)) => log::warn!(
                "Tender wallet stopped, but its event loop had failed: {}",
                chain(&*unhandled)
            ),
            Err(error @ (StopError::Node { .. } | StopError::Shutdown { .. })) => {
                log::warn!("stopping Tender wallet: {}", chain(&error));
            }
            Ok(()) => {}
        },
        Err(wallet) => {
            log::warn!(
                "dropping Tender wallet with {} references remaining; shutdown runs in background",
                Arc::strong_count(&wallet)
            );
            drop(wallet);
        }
    }
    drained
}

/// Halts on `error` before the stop, so the halt shows while the wallet stops (spec 00, Failure
/// Modes).
fn stop(
    runtime: &Runtime,
    tasks: WalletTasks,
    wallet: Arc<Wallet>,
    error: Error,
    halting: impl FnOnce(Error),
) -> (Reported, Drained) {
    let stopped = reported(halting, error);
    let drained = stop_wallet(runtime, tasks, wallet);
    (stopped, drained)
}

/// The error to halt on for `reason`, a fail-stop first, logging the reason it replaced.
fn halt_error(
    reason: Stop,
    fail_stop: &FailStopCell,
    store_id: &VssStoreId,
    vss_url: &'static str,
) -> Error {
    let error = |reason| match reason {
        StopReason::EventsEnded(source) => Error::EventsEnded(source),
        StopReason::FailStopped(source) => Error::FailStopped(source),
        StopReason::Halted => Error::Halted,
        StopReason::InitialBalanceFailed(source) => Error::InitialBalance {
            source,
            store_id: store_id.clone(),
            vss_url,
        },
        StopReason::StatusFailed(source) => Error::Status(source),
    };
    let (reason, replaced) = reason.outranked_by(fail_stop.get());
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

fn reported(halting: impl FnOnce(Error), error: Error) -> Reported {
    halting(error);
    Reported(())
}

/// Leaves what outlasts [`RUNTIME_DROP`] running, so no halt waits on it (spec 00, Failure Modes).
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
        if let Some(cause) = fail_stop.get() {
            return Err(state.on_fail_stopped(cause));
        }
        if let Some(ended) = wallet.events_ended() {
            return Err(state.on_events_ended(ended));
        }
        if halted() {
            if let Some(cause) = fail_stop.get() {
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
) -> Result<(Running, emlit_ui::Readings, WalletStatus), Stop> {
    if let Some(cause) = fail_stop.get() {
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
    if !accepted && let Some(cause) = fail_stop.get() {
        return Err(starting.on_fail_stopped(cause));
    }
    starting
        .on_started(accepted, status_sample(&status))
        .map(|(running, initial)| (running, initial, status))
}

/// Stops the wallet cleanly if `halted` becomes true while waiting for the first balance or
/// `started` returns false once it arrives. Every stop hands its error to `halting` first.
pub fn run<S, H, E>(
    provision: Provision,
    reporter: &Reporter,
    asks: &Asks<NodeAsk>,
    answerer: &Answerer,
    Hooks {
        fail_stop,
        halted,
        halting,
        started,
    }: Hooks<S, H, E>,
) -> Reported
where
    S: FnOnce() -> bool,
    H: Fn() -> bool,
    E: FnOnce(Error),
{
    let (node_started, runtime) = match prepare() {
        Ok(prepared) => prepared,
        Err(error) => return reported(halting, error),
    };
    fail_stop.set_loop_wake(asks.waker());
    let (stopped, drained) = 'run: {
        let (wallet, store_id, vss_url) = match start(&runtime, provision, &fail_stop) {
            Ok(begun) => begun,
            Err(error) => {
                let error = start_error(error, &fail_stop);
                break 'run (reported(halting, error), Drained::Clear);
            }
        };
        let wallet = Arc::new(wallet);
        // Kept out of `start`, which is near its frame limit (`just frames`).
        warn_of_locks(&runtime, &wallet, &fail_stop);
        let subscription = wallet.subscribe();
        let (reader, mut tasks) = BalanceReader::spawn(&runtime, Arc::clone(&wallet), subscription);
        let starting = match wait_for_initial_balance(&wallet, &reader, &halted, &fail_stop) {
            Ok(starting) => starting,
            Err(reason) => {
                let error = halt_error(reason, &fail_stop, &store_id, vss_url);
                break 'run stop(&runtime, tasks, wallet, error, halting);
            }
        };
        let (running, initial, initial_status) =
            match finish_start(&runtime, &wallet, starting, started, &fail_stop) {
                Ok(started) => started,
                Err(reason) => {
                    let error = halt_error(reason, &fail_stop, &store_id, vss_url);
                    break 'run stop(&runtime, tasks, wallet, error, halting);
                }
            };

        node_started.set();
        share_core_with_idle();
        reporter.report(Report::Running(initial));
        log_status(&wallet, &initial_status, running.last_balance());
        let reason = serve_loop(
            &runtime, &wallet, &reader, &mut tasks, running, reporter, asks, answerer, &fail_stop,
        );
        let error = halt_error(reason, &fail_stop, &store_id, vss_url);
        stop(&runtime, tasks, wallet, error, halting)
    };
    // ldk-node's own stop still runs on it: a shutdown cancels its background processor, and that
    // stop panics on the cancelled join (ldk-node 45974b5 `src/runtime.rs:258-270`).
    let stopping = fail_stop.get().is_some();
    // The receive's ldk-node half still runs on it: a shutdown stops the time driver, and the
    // half's next timer panics (tokio 1.54.1 `src/runtime/time/entry.rs:534-538`).
    let receiving = drained == Drained::Abandoned;
    if stopping || receiving {
        core::mem::forget(runtime);
    } else {
        drop_runtime(runtime);
    }
    stopped
}

fn prepare() -> Result<(NodeStarted, Runtime), Error> {
    // Never unregistered: VSS's runtime and work left running may still use it (spec 00, Evidence).
    core::mem::forget(MountedEventfs::mount(EVENTFDS).map_err(Error::Eventfd)?);
    psram::spawn_threads_in_psram(c"tokio").map_err(Error::StackConfig)?;
    let node_started = NodeStarted::default();
    let lower = node_started.hook();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKERS)
        .max_blocking_threads(BLOCKING_THREADS)
        .thread_stack_size(WORKER_STACK)
        .on_thread_start(node_started.hook())
        .on_thread_unpark(move || {
            lower();
            stacks::measure_worker();
        })
        // Runs on the exiting thread, so its figure outlives it.
        .on_thread_stop(|| {
            stacks::measure(Thread::Tokio);
        })
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    psram::spawn_threads_in_psram(c"node").map_err(Error::StackConfig)?;
    Ok((node_started, runtime))
}

/// A start that fails after the node fail-stopped halts on the fail-stop, logging the start's error.
fn start_error(error: Error, fail_stop: &FailStopCell) -> Error {
    match (fail_stop.get(), error) {
        (None, error) | (Some(_), error @ Error::FailStopped(_)) => error,
        (Some(cause), replaced) => {
            log::warn!("halting on the fail-stop, not on: {}", chain(&replaced));
            Error::FailStopped(cause)
        }
    }
}

// Kept out of `start`, or `build_with_sigs_auth` stacks on `start_with_store` (`just frames`).
#[inline(never)]
fn build_vss_store(
    mnemonic: &Mnemonic,
    store_id: &VssStoreId,
    vss_url: &'static str,
) -> Result<VssStore, Error> {
    VssStoreBuilder::new(
        mnemonic.entropy(),
        vss_url.to_owned(),
        store_id.as_str().to_owned(),
        ldk_network(NETWORK),
    )
    .build_with_sigs_auth(HashMap::new())
    .map_err(|source| Error::VssBuild {
        source,
        store_id: store_id.clone(),
        vss_url,
    })
}

// Kept out of `start` so `start` stays under its 2048 B frame limit (`just frames`).
#[inline(never)]
fn start_wallet(
    runtime: &Runtime,
    settings: &Settings,
    mnemonic: Mnemonic,
    vss_store: VssStore,
    store_id: &VssStoreId,
    vss_url: &'static str,
    fail_stop: &FailStopCell,
) -> Result<Wallet, Error> {
    // Boxed so the startup future sits in PSRAM instead of inflating this frame (`just frames`).
    let started = Box::pin(Wallet::start_with_store(
        settings,
        mnemonic,
        vss_store,
        runtime.handle().clone(),
        fail_stop.handler(),
    ));
    match block_on_or_fail_stop(runtime, fail_stop, started) {
        Err(Stopped { cause, finished }) => {
            match finished {
                None => log::warn!(
                    "abandoned starting the node on VSS store {store_id} at {vss_url} after a \
                     fail-stop"
                ),
                Some(Err(source)) => {
                    let replaced = Error::Start {
                        source,
                        store_id: store_id.clone(),
                        vss_url,
                    };
                    log::warn!("halting on the fail-stop, not on: {}", chain(&replaced));
                }
                Some(Ok(_)) => log::warn!(
                    "the node finished starting on VSS store {store_id} at {vss_url} alongside a \
                     fail-stop; dropping the wallet"
                ),
            }
            Err(Error::FailStopped(cause))
        }
        Ok(Err(source)) => Err(Error::Start {
            source,
            store_id: store_id.clone(),
            vss_url,
        }),
        Ok(Ok(wallet)) => Ok(wallet),
    }
}

// Kept out of `run` so `run` stays under its frame limit (`just frames`).
#[inline(never)]
fn start(
    runtime: &Runtime,
    Provision {
        mnemonic,
        settings,
        store_id,
        vss_url,
    }: Provision,
    fail_stop: &FailStopCell,
) -> Result<(Wallet, VssStoreId, &'static str), Error> {
    let vss_store = build_vss_store(&mnemonic, &store_id, vss_url)?;
    let wallet = start_wallet(
        runtime, &settings, mnemonic, vss_store, &store_id, vss_url, fail_stop,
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
/// (spec 00, Failure Modes).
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
            emlit_ui::Sats(report.held_total().0),
        ),
    };
    if let Some(warning) = warning {
        log::warn!("{warning}");
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the loop's state and eight inputs from `run`, each one it polls or answers through"
)]
fn serve_loop(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    reader: &BalanceReader,
    tasks: &mut WalletTasks,
    mut running: Running,
    reporter: &Reporter,
    asks: &Asks<NodeAsk>,
    answerer: &Answerer,
    fail_stop: &FailStopCell,
) -> Stop {
    let mut logged = Instant::now();
    let mut outbox = Outbox::default();
    let mut issued = Issued::default();
    let waker = asks.waker();
    loop {
        if let Some(cause) = fail_stop.get() {
            return running.on_fail_stopped(cause);
        }
        // Before the follower, so one started here is looked at, and its end wakes, this round.
        if let Err(cause) = finish_receive(
            runtime,
            wallet,
            tasks,
            &mut outbox,
            &mut issued,
            &waker,
            fail_stop,
        ) {
            return running.on_fail_stopped(cause);
        }
        if let Some((following, joined)) =
            take_ended(&mut tasks.follow, |following| &mut following.handle, &waker)
        {
            let answer = end(following.ticket, following.payment_hash, joined);
            offer(&mut outbox, following.ticket, answer);
        }
        if let Some(answer) = outbox.head() {
            outbox.sent(Sent::from(answerer.answer(answer.clone())));
        }
        if let Some(ended) = wallet.events_ended() {
            return running.on_events_ended(ended);
        }
        let status = match status_or_fail_stop(runtime, wallet, fail_stop) {
            Err(cause) => return running.on_fail_stopped(cause),
            Ok(Err(error)) => return running.on_status_failed(error),
            Ok(Ok(status)) => status,
        };
        let balance_update = reader.take().map(|read| match read {
            Ok(balance) => BalanceRead::Read(balance),
            Err(error) => {
                log::warn!("reading the balance from VSS: {}", chain(&error));
                BalanceRead::Failed
            }
        });
        let tick = running.on_tick(status_sample(&status), balance_update);
        if tick.trigger_balance {
            reader.trigger();
        }
        if let Some(readings) = tick.report {
            reporter.report(Report::Running(readings));
        }
        if logged.elapsed() >= STATUS_INTERVAL {
            log_status(wallet, &status, running.last_balance());
            logged = Instant::now();
        }
        match asks.next(POLL) {
            None => {}
            Some(NodeAsk::Address) => {
                if let Some(cause) = fail_stop.get() {
                    return running.on_fail_stopped(cause);
                }
                let address = match address(runtime, wallet, fail_stop) {
                    Err(cause) => return running.on_fail_stopped(cause),
                    Ok(address) => address,
                };
                if let Some(cause) = fail_stop.get() {
                    if let Err(error) = address {
                        log::warn!("halting on the fail-stop, not on: {}", chain(&error));
                    }
                    return running.on_fail_stopped(cause);
                }
                if let Err(error) = answerer.answer(Answer::Address(address)) {
                    log::warn!("answering the UI: {error}");
                }
            }
            Some(NodeAsk::Invoice { ticket, amount }) => {
                if let Some(cause) = fail_stop.get() {
                    return running.on_fail_stopped(cause);
                }
                outbox.supersede(ticket);
                let refusal = if tasks.receive.is_some() {
                    Some(NoInvoice::Busy)
                } else {
                    issued.refusal()
                };
                match refusal {
                    Some(refusal) => {
                        let answer = Answer::Invoice {
                            ticket,
                            invoice: Err(refusal),
                        };
                        if let Err(error) = answerer.answer(answer) {
                            log::warn!("answering the UI: {error}");
                        }
                    }
                    None => tasks.receive = Some(receive(runtime, wallet, ticket, amount)),
                }
            }
        }
    }
}

fn finish_receive(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    tasks: &mut WalletTasks,
    outbox: &mut Outbox<Answer>,
    issued: &mut Issued,
    waker: &Waker,
    fail_stop: &FailStopCell,
) -> Result<(), FailStop> {
    let Some((Receiving { amount, ticket, .. }, joined)) =
        take_ended(&mut tasks.receive, |receiving| &mut receiving.handle, waker)
    else {
        return Ok(());
    };
    let made = flattened(joined);
    *issued = issued.after(&made);
    let payment_hash = made.as_ref().ok().map(|made| made.invoice.payment_hash());
    let invoice = invoice(made, amount, ticket);
    let shows = payment_hash.filter(|_| invoice.is_ok());
    let offered = offer(outbox, ticket, Answer::Invoice { ticket, invoice });
    if let (Some(payment_hash), Some(Offered::Held)) = (shows, offered) {
        unfollow_or_fail_stop(runtime, &mut tasks.follow, fail_stop)?;
        tasks.follow = Some(follow(runtime, wallet, ticket, payment_hash));
    }
    Ok(())
}

/// Offers `answer` to the outbox, logging one it does not hold; `None` if it had no room.
fn offer(outbox: &mut Outbox<Answer>, ticket: Ticket, answer: Answer) -> Option<Offered> {
    match outbox.offer(ticket, answer) {
        Err(error) => {
            log::warn!("holding an invoice's answer: {error}");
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

    /// Lowers the calling thread on every call that reads the flag set; repeats change nothing.
    fn hook(&self) -> impl Fn() + Send + Sync + 'static {
        let started = Arc::clone(&self.0);
        move || {
            if started.load(Ordering::Relaxed) {
                share_core_with_idle();
            }
        }
    }
}

/// Moves the calling thread to `ESP_TASK_PRIO_MIN`, the idle tasks' (spec 00, Constraints).
fn share_core_with_idle() {
    // Moving priority 0 into ThreadSpawnConfiguration panics, and ESP-IDF would read it as unset
    // (esp-idf-hal 0.47.0 `src/task.rs:451`, ESP-IDF v5.5.2 `components/pthread/pthread.c:336`).
    // SAFETY: a null handle names the calling task, and the minimum is a valid priority.
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    unsafe {
        vTaskPrioritySet(core::ptr::null_mut(), ESP_TASK_PRIO_MIN);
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
        payment_hash: emlit_ui::PaymentHash(payment_hash.0),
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
        emlit_ui::Sats::from(amount),
        Msat(lsp_fee.0),
        invoice.to_string().len()
    );
}

/// The screen's invoice from what the receive for `ticket` returned, logged once recorded.
fn invoice(
    made: Result<Receivable, ReceiveFailed>,
    amount: Typed,
    ticket: Ticket,
) -> Result<emlit_ui::Invoice, NoInvoice> {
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
    emlit_ui::Invoice::new(
        InvoiceText {
            bolt11: &bolt11,
            qr: &receive_qr(&bolt11),
        },
        invoice.amount_milli_satoshis().map(Msat),
        amount,
        Msat(lsp_fee.0),
        Time(expires),
        emlit_ui::PaymentHash(invoice.payment_hash().0),
        SCREEN_NETWORK,
    )
}

fn address(
    runtime: &Runtime,
    wallet: &Wallet,
    fail_stop: &FailStopCell,
) -> Result<Result<emlit_ui::Address, NoAddress>, FailStop> {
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
            emlit_ui::Address::new(&address.to_string(), SCREEN_NETWORK).map_err(NoAddress::Invalid)
        });
    Ok(result)
}
