//! Spec 00: the node, ldk-node on mutinynet with its state in memory and its graph from gossip.

use core::convert::Infallible;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::sys::EspError;
use ldk_node::bip39::{self, Mnemonic};
use ldk_node::bitcoin::Network;
use ldk_node::bitcoin::secp256k1::{self, PublicKey};
use ldk_node::entropy::NodeEntropy;
use ldk_node::lightning::io;
use ldk_node::lightning::ln::msgs::{SocketAddress, SocketAddressParseError};
use ldk_node::lightning::util::persist::{
    KVStoreSync, PageToken, PaginatedKVStoreSync, PaginatedKVStoreSyncWrapper,
    PaginatedListResponse,
};
use ldk_node::{BuildError, Builder, Node, NodeError};

use crate::{heap, psram};

/// The node's BIP 39 seed phrase, compiled in from the build environment.
const SEED_PHRASE: Option<&str> = match option_env!("EMLIT_SEED_PHRASE") {
    // An empty value in .env.local is unset.
    Some(phrase) if !phrase.is_empty() => Some(phrase),
    _ => None,
};

/// Mutinynet is a signet, sharing signet's genesis block.
const NETWORK: Network = Network::Signet;
const ESPLORA: &str = "https://mutinynet.com/api";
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

/// A step of running the node that failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("building the node")]
    Build(#[source] BuildError),
    #[error("registering ESP-IDF's eventfd VFS with {EVENTFDS} descriptors")]
    Eventfd(#[source] EspError),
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
    #[error("starting the node")]
    Start(#[source] NodeError),
}

/// Why the build's seed phrase gives no keys.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    #[error("no EMLIT_SEED_PHRASE in the build environment")]
    Missing,
    #[error("parsing EMLIT_SEED_PHRASE as a BIP 39 mnemonic, counting words from 0")]
    Parse(#[source] bip39::Error),
}

type Key = (String, String, String);

/// Values, each with the order in which its key was created.
#[derive(Default)]
struct Entries {
    created: u64,
    values: BTreeMap<Key, (u64, Vec<u8>)>,
}

/// Every key and value in PSRAM, lost on reset.
#[derive(Default)]
struct MemoryStore(Mutex<Entries>);

impl MemoryStore {
    fn entries(&self) -> Result<MutexGuard<'_, Entries>, io::Error> {
        self.0.lock().map_err(|_| {
            io::Error::new(io::ErrorKind::Other, "a thread panicked holding the store")
        })
    }

    /// The keys in a namespace with their creation order.
    fn keys(&self, primary: &str, secondary: &str) -> Result<Vec<(u64, String)>, io::Error> {
        Ok(self
            .entries()?
            .values
            .range(key(primary, secondary, "")..)
            .take_while(|((p, s, _), _)| p == primary && s == secondary)
            .map(|((_, _, k), (created, _))| (*created, k.clone()))
            .collect())
    }
}

fn key(primary: &str, secondary: &str, key: &str) -> Key {
    (primary.to_owned(), secondary.to_owned(), key.to_owned())
}

impl KVStoreSync for MemoryStore {
    fn read(&self, primary: &str, secondary: &str, k: &str) -> Result<Vec<u8>, io::Error> {
        self.entries()?
            .values
            .get(&key(primary, secondary, k))
            .map(|(_, value)| value.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such key"))
    }

    fn write(
        &self,
        primary: &str,
        secondary: &str,
        k: &str,
        buf: Vec<u8>,
    ) -> Result<(), io::Error> {
        let mut entries = self.entries()?;
        let Entries { created, values } = &mut *entries;
        match values.entry(key(primary, secondary, k)) {
            Entry::Occupied(mut occupied) => occupied.get_mut().1 = buf,
            Entry::Vacant(vacant) => {
                vacant.insert((*created, buf));
                *created += 1;
            }
        }
        Ok(())
    }

    fn remove(
        &self,
        primary: &str,
        secondary: &str,
        k: &str,
        _lazy: bool,
    ) -> Result<(), io::Error> {
        self.entries()?.values.remove(&key(primary, secondary, k));
        Ok(())
    }

    fn list(&self, primary: &str, secondary: &str) -> Result<Vec<String>, io::Error> {
        Ok(self
            .keys(primary, secondary)?
            .into_iter()
            .map(|(_, k)| k)
            .collect())
    }
}

impl PaginatedKVStoreSync for MemoryStore {
    /// One page holding every key, newest first, as the trait asks.
    fn list_paginated(
        &self,
        primary: &str,
        secondary: &str,
        _page_token: Option<PageToken>,
    ) -> Result<PaginatedListResponse, io::Error> {
        let mut keys = self.keys(primary, secondary)?;
        keys.sort_unstable_by_key(|&(created, _)| core::cmp::Reverse(created));
        Ok(PaginatedListResponse {
            keys: keys.into_iter().map(|(_, k)| k).collect(),
            next_page_token: None,
        })
    }
}

/// The node's keys, the same on every boot; bip39's errors name a word's position, never the word.
///
/// # Errors
/// When the build had no seed phrase or one that does not parse.
pub fn entropy() -> Result<NodeEntropy, SeedError> {
    let mnemonic = SEED_PHRASE
        .ok_or(SeedError::Missing)?
        .parse::<Mnemonic>()
        .map_err(SeedError::Parse)?;
    Ok(NodeEntropy::from_bip39_mnemonic(mnemonic, None))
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
    log::info!(
        "node {}: running {}, {} peers, graph {} nodes and {} channels, wallet synced at {:?}",
        node.node_id(),
        status.is_running,
        node.list_peers().len(),
        graph.list_nodes().len(),
        graph.list_channels().len(),
        status.latest_onchain_wallet_sync_timestamp,
    );
    heap::log();
}

/// Starts the node and keeps it running; returns only if it cannot start.
///
/// # Errors
/// When the eventfd VFS, the runtime or the node cannot be set up or started.
pub fn run(entropy: NodeEntropy) -> Result<Infallible, Error> {
    let peers = gossip_peers()?;
    let _eventfs = MountedEventfs::mount(EVENTFDS).map_err(Error::Eventfd)?;
    // tokio's threads, started from here, take this config; the node thread's own comes back after.
    psram::spawn_threads_in_psram(c"tokio", WORKER_STACK).map_err(Error::StackConfig)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKERS)
        .max_blocking_threads(BLOCKING_THREADS)
        .thread_stack_size(WORKER_STACK)
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    psram::spawn_threads_in_psram(c"node", WORKER_STACK).map_err(Error::StackConfig)?;

    let mut builder = Builder::new();
    builder
        .set_network(NETWORK)
        .set_chain_source_esplora(ESPLORA.to_owned(), None)
        .set_gossip_source_p2p()
        .set_network_graph_capacity(GRAPH_NODES, GRAPH_CHANNELS)
        .set_log_facade_logger();
    builder
        .set_runtime(runtime.handle().clone())
        .map_err(Error::RuntimeHandle)?;
    let store = PaginatedKVStoreSyncWrapper(Arc::new(MemoryStore::default()));
    let node = builder
        .build_with_store(entropy, store)
        .map_err(Error::Build)?;
    node.start().map_err(Error::Start)?;
    log::info!("node {} started on mutinynet", node.node_id());

    connect_gossip_peers(&node, &peers);
    if let Err(error) = node.sync_wallets() {
        log::warn!("syncing the wallets: {error}");
    }
    loop {
        connect_gossip_peers(&node, &peers);
        log_status(&node);
        std::thread::sleep(STATUS_INTERVAL);
    }
}
