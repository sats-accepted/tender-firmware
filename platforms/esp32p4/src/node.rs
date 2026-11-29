//! Spec 00: the node, ldk-node on mutinynet with its state in VSS and its graph from gossip.

use core::convert::Infallible;
use core::str::FromStr;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use emlit_ui::{Answer, NoAddress, Readings, Report, Request, Sats, Time, chain};

use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::sys::{ESP_TASK_PRIO_MIN, EspError, vTaskPrioritySet};
use ldk_node::bip39::{self, Mnemonic};
use ldk_node::bitcoin::Network;
use ldk_node::bitcoin::secp256k1::{self, PublicKey};
use ldk_node::entropy::NodeEntropy;
use ldk_node::lightning::ln::msgs::{SocketAddress, SocketAddressParseError};
use ldk_node::{BuildError, Builder, Node, NodeError};

use emlit_esp32p4::ui::{Backer, Stopped};
use emlit_esp32p4::{heap, psram};

/// The node's BIP 39 seed phrase, compiled in from the build environment.
const SEED_PHRASE: Option<&str> = non_empty(option_env!("EMLIT_SEED_PHRASE"));
/// The VSS server holding the node's state, compiled in from the build environment.
const VSS_URL: Option<&str> = non_empty(option_env!("EMLIT_VSS_URL"));
/// The Electrum server for the node's chain data, compiled in from the build environment.
const ELECTRUM_URL: Option<&str> = non_empty(option_env!("EMLIT_ELECTRUM_URL"));
/// Separates the node's state from anything else stored under the same seed.
const STORE_ID: &str = "emlit";

/// Mutinynet is a signet, sharing signet's genesis block.
const NETWORK: Network = Network::Signet;
/// [`NETWORK`] as the screen names it.
pub const SCREEN_NETWORK: emlit_ui::Network = emlit_ui::Network::Mutinynet;
/// mutinynet's best-connected clearnet nodes, whose gossip fills the graph.
const GOSSIP_PEERS: [(&str, &str); 2] = [
    (
        "02465ed5be53d04fde66c9418ff14a5f2267723810176c9212b722e542dc1afb1b",
        "45.79.52.207:9735",
    ),
    (
        "032ae843e4d7d177f151d021ac8044b0636ec72b1ce3ffcde5c04748db2517ab03",
        "45.79.201.241:9735",
    ),
];
const GRAPH_NODES: usize = 1_000;
const GRAPH_CHANNELS: usize = 5_000;

const WORKERS: usize = 1;
const BLOCKING_THREADS: usize = 4;
/// Stack for tokio's worker and blocking threads alike, in PSRAM with the caller's: LDK's peer
/// handler overflowed 96 KiB handling gossip, with one frame over 40 KB.
const WORKER_STACK: usize = 256 * 1024;
/// File descriptors for ESP-IDF's eventfd VFS, which tokio's I/O driver wakes through.
const EVENTFDS: usize = 8;
/// How often the running node logs its state and dials gossip peers it does not yet keep.
const STATUS_INTERVAL: Duration = Duration::from_secs(120);
/// How long the node waits for the UI's next request before reading its figures again.
const POLL: Duration = Duration::from_secs(1);
/// The stack of the thread that dials gossip peers, which calls into ldk-node as the node's does.
const GOSSIP_STACK: usize = 160 * 1024;

/// A step of running the node that failed.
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
    #[error("parsing gossip peer address {address}")]
    PeerAddress {
        address: &'static str,
        #[source]
        source: SocketAddressParseError,
    },
    #[error("parsing gossip peer node id {node_id}")]
    PeerKey {
        node_id: &'static str,
        #[source]
        source: secp256k1::Error,
    },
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

/// What the build environment left out or got wrong.
#[derive(Debug, thiserror::Error)]
pub enum ProvisionError {
    #[error("no EMLIT_ELECTRUM_URL in the build environment")]
    NoElectrumUrl,
    #[error("no EMLIT_SEED_PHRASE in the build environment")]
    NoSeedPhrase,
    #[error("no EMLIT_VSS_URL in the build environment")]
    NoVssUrl,
    #[error("parsing EMLIT_SEED_PHRASE as a BIP 39 mnemonic, counting words from 0")]
    SeedPhrase(#[source] bip39::Error),
}

/// What the build compiled in for the node: its keys, where its state lives and where its chain
/// data comes from.
pub struct Provision {
    electrum_url: &'static str,
    keys: NodeEntropy,
    vss_url: &'static str,
}

impl Provision {
    /// Reads the seed phrase and the VSS and Electrum URLs the build compiled in; bip39's errors
    /// name a word's position, never the word.
    ///
    /// # Errors
    /// When the build had no seed phrase, VSS URL or Electrum URL, or a phrase that does not parse.
    pub fn from_build() -> Result<Self, ProvisionError> {
        let mnemonic = SEED_PHRASE
            .ok_or(ProvisionError::NoSeedPhrase)?
            .parse::<Mnemonic>()
            .map_err(ProvisionError::SeedPhrase)?;
        Ok(Self {
            electrum_url: ELECTRUM_URL.ok_or(ProvisionError::NoElectrumUrl)?,
            keys: NodeEntropy::from_bip39_mnemonic(mnemonic, None),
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

type Peer = (PublicKey, SocketAddress);

fn gossip_peers() -> Result<Vec<Peer>, Error> {
    GOSSIP_PEERS
        .iter()
        .map(|&(node_id, address)| {
            let key = PublicKey::from_str(node_id)
                .map_err(|source| Error::PeerKey { node_id, source })?;
            let socket = SocketAddress::from_str(address)
                .map_err(|source| Error::PeerAddress { address, source })?;
            Ok((key, socket))
        })
        .collect()
}

/// Connects to each gossip peer ldk-node does not yet keep: it stores a peer only once a
/// connection succeeds, and then reconnects it itself.
fn connect_gossip_peers(node: &Node, peers: &[Peer]) {
    let kept = node.list_peers();
    for (key, socket) in peers {
        if kept
            .iter()
            .any(|peer| peer.node_id == *key && peer.is_persisted)
        {
            continue;
        }
        if let Err(error) = node.connect(*key, socket.clone(), true) {
            log::warn!("connecting to gossip peer {key}@{socket}: {error}");
        }
    }
}

fn log_status(node: &Node) {
    let status = node.status();
    let graph = node.network_graph();
    let balances = node.list_balances();
    log::info!(
        "node {}: running {}, {} peers connected, graph {} nodes and {} channels, wallet synced at \
         {:?}, on-chain {} sat of which {} spendable",
        node.node_id(),
        status.is_running,
        connected(node),
        graph.list_nodes().len(),
        graph.list_channels().len(),
        status.latest_onchain_wallet_sync_timestamp,
        balances.total_onchain_balance_sats,
        balances.spendable_onchain_balance_sats,
    );
    heap::log();
}

/// Starts the node and keeps it running behind `backer`, reporting its readings whenever they
/// change and answering the UI's requests; once it has started, stops it again if `started`
/// returns false. Returns only if it cannot start or is stopped.
///
/// # Errors
/// When the eventfd VFS, the runtime or the node cannot be set up or started, or when `started`
/// returns false.
pub fn run(
    Provision {
        electrum_url,
        keys,
        vss_url,
    }: Provision,
    backer: &Backer,
    started: impl FnOnce() -> bool,
) -> Result<Infallible, Error> {
    let peers = gossip_peers()?;
    let _eventfs = MountedEventfs::mount(EVENTFDS).map_err(Error::Eventfd)?;
    // tokio's threads, started from here, take this config; the node thread's own comes back after.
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
    // The node's threads, VssStore's runtime among them, take this config.
    psram::spawn_threads_in_psram(c"node").map_err(Error::StackConfig)?;

    let mut builder = Builder::new();
    builder
        .set_network(NETWORK)
        .set_chain_source_electrum(electrum_url.to_owned(), None)
        .set_gossip_source_p2p()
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
         {electrum_url}",
        node.node_id()
    );
    if !started() {
        return Err(Error::Halted);
    }
    node_started.set();
    share_core_with_idle();

    let node = Arc::new(node);
    if let Err(error) = start_gossip(Arc::clone(&node), peers) {
        log::warn!("no gossip dial or status log: {}", chain(&error));
    }
    if let Err(error) = psram::spawn_threads_in_psram(c"node") {
        log::warn!("naming the node's next threads node again: {error}");
    }

    let reporter = backer.reporter();
    let mut last = None;
    loop {
        let now = readings(&node);
        if last.as_ref() != Some(&now) {
            reporter.report(Report::Running(now.clone()));
            last = Some(now);
        }
        // With the UI stopped, nothing will ask, and the wait is a sleep.
        let request = backer.request(POLL).unwrap_or_else(|Stopped| {
            std::thread::sleep(POLL);
            None
        });
        if let Some(Request::Address) = request
            && let Err(error) = backer.answer(Answer::Address(address(&node)))
        {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// The running node's figures for the status screen.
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

/// Why the thread that dials gossip peers and logs the node's status did not start.
#[derive(Debug, thiserror::Error)]
enum NoGossip {
    #[error("naming its task gossip, with its stack in PSRAM")]
    Config(#[source] EspError),
    #[error("starting its thread")]
    Spawn(#[source] std::io::Error),
}

/// Dials the gossip peers ldk-node does not keep and logs the node's status, every
/// [`STATUS_INTERVAL`], on a thread of its own, as a dial can block for seconds.
fn start_gossip(node: Arc<Node>, peers: Vec<Peer>) -> Result<(), NoGossip> {
    psram::spawn_threads_in_psram(c"gossip").map_err(NoGossip::Config)?;
    std::thread::Builder::new()
        .stack_size(GOSSIP_STACK)
        .spawn(move || {
            share_core_with_idle();
            loop {
                connect_gossip_peers(&node, &peers);
                log_status(&node);
                std::thread::sleep(STATUS_INTERVAL);
            }
        })
        .map_err(NoGossip::Spawn)?;
    Ok(())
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

/// A new on-chain address from the node, logged as handed out, as the receive screen shows it.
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
