//! Spec 00: the node, ldk-node on mutinynet with its state in VSS and its graph from RGS.

use core::convert::Infallible;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use emlit_seed::Entropy;
use emlit_ui::{Answer, NoAddress, Readings, Report, Sats, Time};

use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::sys::{ESP_TASK_PRIO_MIN, EspError, vTaskPrioritySet};
use ldk_node::bip39::{self, Mnemonic};
use ldk_node::bitcoin::Network;
use ldk_node::entropy::NodeEntropy;
use ldk_node::{BuildError, Builder, Node, NodeError};

use emlit_esp32p4::ui::{Answerer, Reporter};
use emlit_esp32p4::{heap, psram};

const SEED_PHRASE: Option<&str> = non_empty(option_env!("EMLIT_SEED_PHRASE"));
const VSS_URL: Option<&str> = non_empty(option_env!("EMLIT_VSS_URL"));
const ELECTRUM_URL: Option<&str> = non_empty(option_env!("EMLIT_ELECTRUM_URL"));
/// ldk-node appends `/<timestamp>` (ldk-node 6c0cd1a `src/gossip.rs:93`).
const RGS_URL: Option<&str> = non_empty(option_env!("EMLIT_RGS_URL"));
const STORE_ID: &str = "emlit";

/// Mutinynet shares signet's genesis block (spec 00, Evidence).
const NETWORK: Network = Network::Signet;
pub const SCREEN_NETWORK: emlit_ui::Network = emlit_ui::Network::Mutinynet;
const GRAPH_NODES: usize = 1_000;
const GRAPH_CHANNELS: usize = 5_000;

const WORKERS: usize = 1;
const BLOCKING_THREADS: usize = 4;
/// LDK's peer handler overflowed 96 KiB handling gossip (spec 00, Evidence).
const WORKER_STACK: usize = 256 * 1024;
/// File descriptors for ESP-IDF's eventfd VFS, which tokio's I/O driver needs (spec 00, Evidence).
const EVENTFDS: usize = 8;
const STATUS_INTERVAL: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("building the node on VSS at {vss_url}")]
    Build {
        vss_url: &'static str,
        #[source]
        source: BuildError,
    },
    #[error("registering ESP-IDF's eventfd VFS with {EVENTFDS} descriptors")]
    Eventfd(#[source] EspError),
    #[error("the node started after the boot had halted, so it is stopped again")]
    Halted,
    #[error("building the tokio runtime, {WORKERS} worker and {BLOCKING_THREADS} blocking threads")]
    Runtime(#[source] std::io::Error),
    #[error("handing ldk-node the tokio runtime")]
    RuntimeHandle(#[source] BuildError),
    #[error("putting tokio's thread stacks in PSRAM")]
    StackConfig(#[source] EspError),
    #[error("starting the node, chain from Electrum at {electrum_url}, state in VSS at {vss_url}")]
    Start {
        electrum_url: &'static str,
        #[source]
        source: NodeError,
        vss_url: &'static str,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ProvisionError {
    #[error("building a BIP 39 mnemonic from the stored seed's {words} words of entropy")]
    Entropy {
        words: usize,
        #[source]
        source: bip39::Error,
    },
    #[error("no EMLIT_ELECTRUM_URL in the build environment")]
    NoElectrumUrl,
    #[error("no EMLIT_RGS_URL in the build environment")]
    NoRgsUrl,
    #[error("no seed in NVS, and no EMLIT_SEED_PHRASE in the build environment to stand in")]
    NoSeedPhrase,
    #[error("no EMLIT_VSS_URL in the build environment")]
    NoVssUrl,
    #[error("parsing EMLIT_SEED_PHRASE as a BIP 39 mnemonic, counting words from 0")]
    SeedPhrase(#[source] bip39::Error),
}

pub struct Provision {
    electrum_url: &'static str,
    keys: NodeEntropy,
    rgs_url: &'static str,
    vss_url: &'static str,
}

impl Provision {
    /// From the given seed, or with none the build's phrase. bip39's errors name a word's
    /// position, never the word (bip39 3.0.0 `src/lib.rs:115`).
    pub fn new(seed: Option<&Entropy>) -> Result<Self, ProvisionError> {
        let mnemonic = match seed {
            Some(entropy) => {
                Mnemonic::from_entropy(entropy.reveal()).map_err(|source| ProvisionError::Entropy {
                    words: entropy.words(),
                    source,
                })
            }
            None => SEED_PHRASE
                .ok_or(ProvisionError::NoSeedPhrase)?
                .parse::<Mnemonic>()
                .map_err(ProvisionError::SeedPhrase),
        }?;
        Ok(Self {
            electrum_url: ELECTRUM_URL.ok_or(ProvisionError::NoElectrumUrl)?,
            keys: NodeEntropy::from_bip39_mnemonic(mnemonic, None),
            rgs_url: RGS_URL.ok_or(ProvisionError::NoRgsUrl)?,
            vss_url: VSS_URL.ok_or(ProvisionError::NoVssUrl)?,
        })
    }
}

/// An empty value in .env.local is unset.
const fn non_empty(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

fn log_status(node: &Node) {
    let status = node.status();
    let graph = node.network_graph();
    let balances = node.list_balances();
    log::info!(
        "node {}: running {}, {} peers connected, graph {} nodes and {} channels, RGS snapshot of {:?}, \
         wallet synced at {:?}, on-chain {} sat of which {} spendable",
        node.node_id(),
        status.is_running,
        connected(node),
        graph.list_nodes().len(),
        graph.list_channels().len(),
        status.latest_rgs_snapshot_timestamp,
        status.latest_onchain_wallet_sync_timestamp,
        balances.total_onchain_balance_sats,
        balances.spendable_onchain_balance_sats,
    );
    heap::log();
}

/// Stops the node again, by dropping it (ldk-node 6c0cd1a `src/lib.rs:2819`), if `started` returns
/// false once it has started.
pub fn run(
    Provision {
        electrum_url,
        keys,
        rgs_url,
        vss_url,
    }: Provision,
    reporter: &Reporter,
    addresses: &Receiver<()>,
    answerer: &Answerer,
    started: impl FnOnce() -> bool,
) -> Result<Infallible, Error> {
    let _eventfs = MountedEventfs::mount(EVENTFDS).map_err(Error::Eventfd)?;
    psram::spawn_threads_in_psram(c"tokio").map_err(Error::StackConfig)?;
    let node_started = NodeStarted::default();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKERS)
        .max_blocking_threads(BLOCKING_THREADS)
        .thread_stack_size(WORKER_STACK)
        .on_thread_start(node_started.hook())
        .on_thread_unpark(node_started.hook())
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    psram::spawn_threads_in_psram(c"node").map_err(Error::StackConfig)?;

    let mut builder = Builder::new();
    builder
        .set_network(NETWORK)
        .set_chain_source_electrum(electrum_url.to_owned(), None)
        .set_gossip_source_rgs(rgs_url.to_owned())
        .set_network_graph_capacity(GRAPH_NODES, GRAPH_CHANNELS)
        .set_log_facade_logger();
    builder
        .set_runtime(runtime.handle().clone())
        .map_err(Error::RuntimeHandle)?;
    let node = builder
        .build_with_vss_store(
            keys,
            vss_url.to_owned(),
            STORE_ID.to_owned(),
            HashMap::new(),
        )
        .map_err(|source| Error::Build { vss_url, source })?;
    node.start().map_err(|source| Error::Start {
        electrum_url,
        source,
        vss_url,
    })?;
    log::info!(
        "node {} started on mutinynet, state in VSS at {vss_url}, chain from Electrum at \
         {electrum_url}, graph from RGS at {rgs_url}",
        node.node_id()
    );
    if !started() {
        return Err(Error::Halted);
    }
    node_started.set();
    share_core_with_idle();

    let mut last = None;
    let mut logged: Option<Instant> = None;
    loop {
        if logged.is_none_or(|at| at.elapsed() >= STATUS_INTERVAL) {
            log_status(&node);
            logged = Some(Instant::now());
        }
        let now = readings(&node);
        if last.as_ref() != Some(&now) {
            reporter.report(Report::Running(now.clone()));
            last = Some(now);
        }
        match addresses.recv_timeout(POLL) {
            Ok(()) => {
                if let Err(error) = answerer.answer(Answer::Address(address(&node))) {
                    log::warn!("answering the UI: {error}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // Only once main has unwound; that returns at once, so without the sleep this spins.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
        }
    }
}

fn readings(node: &Node) -> Readings {
    let balances = node.list_balances();
    Readings {
        peers: connected(node),
        spendable: Sats(balances.spendable_onchain_balance_sats),
        synced: node
            .status()
            .latest_onchain_wallet_sync_timestamp
            .map(|seconds| Time(Duration::from_secs(seconds))),
        total: Sats(balances.total_onchain_balance_sats),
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
    #[allow(unsafe_code)]
    unsafe {
        vTaskPrioritySet(core::ptr::null_mut(), ESP_TASK_PRIO_MIN);
    }
}

fn connected(node: &Node) -> usize {
    node.list_peers()
        .iter()
        .filter(|peer| peer.is_connected)
        .count()
}

fn address(node: &Node) -> Result<emlit_ui::Address, NoAddress> {
    let address = node
        .onchain_payment()
        .new_address()
        .map_err(|error| NoAddress::Node {
            reason: error.to_string(),
        })?;
    log::info!("handed out on-chain address {address}");
    emlit_ui::Address::new(&address.to_string(), SCREEN_NETWORK).map_err(NoAddress::Invalid)
}
