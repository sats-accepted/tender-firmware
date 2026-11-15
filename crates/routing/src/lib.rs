//! Spec 00, "Does LDK's routing fit?": the workload the desktop benchmark and
//! the device both run. Loads a Rapid Gossip Sync snapshot into LDK's network
//! graph and routes a fixed sample of payments; measuring is the caller's.

use lightning::bitcoin::Network;
use lightning::bitcoin::hashes::{Hash, sha256};
use lightning::bitcoin::secp256k1::PublicKey;
use lightning::routing::gossip::NetworkGraph;
pub use lightning::routing::gossip::{ChannelInfo, NodeInfo};
use lightning::routing::router::{PaymentParameters, Route, RouteParameters, find_route};
use lightning::routing::scoring::{
    ProbabilisticScorer, ProbabilisticScoringDecayParameters, ProbabilisticScoringFeeParameters,
};
use lightning::util::logger::{Level, Logger, Record};
pub use lightning_rapid_gossip_sync::GraphSyncError;
use lightning_rapid_gossip_sync::RapidGossipSync;

/// Room for the public network (4,204 nodes, 24,403 channels on 2026-11-15) before regrowing.
const NODE_CAPACITY: usize = 5_000;
const CHANNEL_CAPACITY: usize = 25_000;

/// Payers need enough channels for a route to have somewhere to start.
const MIN_PAYER_CHANNELS: usize = 8;

/// Amounts cycled through the sample: 1k, 100k and 1M sats.
const AMOUNTS_MSAT: [u64; 3] = [1_000_000, 100_000_000, 1_000_000_000];

/// The payee's final CLTV delta, LDK's minimum.
const FINAL_CLTV_EXPIRY_DELTA: u32 = 18;

/// Passes LDK's warnings and errors on to `log`; its traces would swamp the timings.
pub struct LdkLog;

impl Logger for LdkLog {
    fn log(&self, record: Record) {
        match record.level {
            Level::Error => log::error!("{}", record.args),
            Level::Warn => log::warn!("{}", record.args),
            Level::Debug | Level::Gossip | Level::Info | Level::Trace => {}
        }
    }
}

static LDK_LOG: LdkLog = LdkLog;

pub type Graph = NetworkGraph<&'static LdkLog>;
pub type Scorer<'g> = ProbabilisticScorer<&'g Graph, &'static LdkLog>;

/// One payment to route.
pub struct Payment {
    pub amount_msat: u64,
    pub payee: PublicKey,
    pub payer: PublicKey,
}

/// The snapshot's sha256, which results cite: the server keeps only the current one.
pub fn snapshot_id(snapshot: &[u8]) -> impl core::fmt::Display {
    sha256::Hash::hash(snapshot)
}

/// An empty mainnet graph.
pub fn graph() -> Graph {
    NetworkGraph::with_capacity(Network::Bitcoin, &LDK_LOG, NODE_CAPACITY, CHANNEL_CAPACITY)
}

/// Applies a snapshot to `graph`, returning the snapshot's timestamp.
///
/// # Errors
/// LDK's error when the snapshot does not parse or does not apply.
pub fn sync(graph: &Graph, snapshot: &[u8]) -> Result<u32, GraphSyncError> {
    // No current time: the snapshot's age is not under test, and the device has no clock yet.
    RapidGossipSync::new(graph, &LDK_LOG).update_network_graph_no_std(snapshot, None)
}

/// LDK's default probabilistic scorer over `graph`.
pub fn scorer(graph: &Graph) -> Scorer<'_> {
    ProbabilisticScorer::new(
        ProbabilisticScoringDecayParameters::default(),
        graph,
        &LDK_LOG,
    )
}

/// Up to `count` payments, the same for the same graph and seed: payers with
/// at least `MIN_PAYER_CHANNELS` channels, payees with any, never one to itself.
pub fn payments(graph: &Graph, count: usize, seed: u64) -> Vec<Payment> {
    let view = graph.read_only();
    let mut nodes: Vec<(PublicKey, usize)> = view
        .nodes()
        .unordered_iter()
        .filter_map(|(id, info)| Some((id.as_pubkey().ok()?, info.channels.len())))
        .filter(|(_, channels)| *channels > 0)
        .collect();
    nodes.sort_unstable();
    let senders: Vec<PublicKey> = nodes
        .iter()
        .filter(|(_, channels)| *channels >= MIN_PAYER_CHANNELS)
        .map(|(key, _)| *key)
        .collect();
    let recipients: Vec<PublicKey> = nodes.iter().map(|(key, _)| *key).collect();
    pairs(senders.len(), recipients.len(), count, seed)
        .into_iter()
        .map(|(sender, recipient)| (senders[sender], recipients[recipient]))
        .zip(AMOUNTS_MSAT.iter().cycle())
        .filter(|((payer, payee), _)| payer != payee)
        .map(|((payer, payee), amount_msat)| Payment {
            amount_msat: *amount_msat,
            payee,
            payer,
        })
        .collect()
}

/// Routes `payment` over `graph` as its payer would, with no channels of its own beyond the graph's.
///
/// # Errors
/// LDK's reason when it finds no route.
pub fn route(graph: &Graph, scorer: &Scorer<'_>, payment: &Payment) -> Result<Route, &'static str> {
    let parameters = RouteParameters::from_payment_params_and_value(
        PaymentParameters::from_node_id(payment.payee, FINAL_CLTV_EXPIRY_DELTA),
        payment.amount_msat,
    );
    // Fixed, so the same sample takes the same paths on every run.
    let random_seed_bytes = [0; 32];
    find_route(
        &payment.payer,
        &parameters,
        graph,
        None,
        &LDK_LOG,
        scorer,
        &ProbabilisticScoringFeeParameters::default(),
        &random_seed_bytes,
    )
}

/// `count` (sender, recipient) index pairs drawn from splitmix64 seeded with `seed`.
fn pairs(senders: usize, recipients: usize, count: usize, seed: u64) -> Vec<(usize, usize)> {
    if senders == 0 || recipients == 0 {
        return Vec::new();
    }
    splitmix64(seed)
        .take(count.saturating_mul(2))
        .collect::<Vec<_>>()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[sender, recipient]| (index(*sender, senders), index(*recipient, recipients)))
        .collect()
}

/// `state` reduced to an index below `len`, which is not zero.
fn index(state: u64, len: usize) -> usize {
    u64::try_from(len)
        .ok()
        .and_then(|len| usize::try_from(state % len).ok())
        .unwrap_or(0)
}

/// The splitmix64 sequence: the `i`th output mixes `seed + i * GOLDEN_GAMMA`.
fn splitmix64(seed: u64) -> impl Iterator<Item = u64> {
    const GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
    (1..).map(move |i: u64| mix(seed.wrapping_add(GOLDEN_GAMMA.wrapping_mul(i))))
}

fn mix(z: u64) -> u64 {
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_matches_the_reference_sequence() {
        // Seed 1234567 and its first outputs, from Rosetta Code's "Pseudo-random numbers/Splitmix64".
        assert_eq!(
            splitmix64(1_234_567).take(3).collect::<Vec<_>>(),
            [
                6_457_827_717_110_365_317,
                3_203_168_211_198_807_973,
                9_817_491_932_198_370_423
            ]
        );
    }

    #[test]
    fn pairs_are_the_same_for_the_same_seed() {
        assert_eq!(pairs(50, 900, 100, 7), pairs(50, 900, 100, 7));
    }

    #[test]
    fn pairs_differ_for_another_seed() {
        assert_ne!(pairs(50, 900, 100, 7), pairs(50, 900, 100, 8));
    }

    #[test]
    fn pairs_stay_in_range() {
        assert!(
            pairs(3, 5, 1000, 1)
                .iter()
                .all(|(payer, payee)| *payer < 3 && *payee < 5)
        );
    }

    #[test]
    fn pairs_number_count() {
        assert_eq!(pairs(3, 5, 1000, 1).len(), 1000);
    }

    #[test]
    fn pairs_are_empty_without_nodes() {
        assert!(pairs(0, 5, 10, 1).is_empty() && pairs(3, 0, 10, 1).is_empty());
    }
}
