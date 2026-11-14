//! Spec 00, "Does LDK's routing fit?", on the desktop: loads a Rapid Gossip
//! Sync snapshot, routes a fixed sample of payments, and reports the time and
//! heap each step takes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emlit_routing::GraphSyncError;
use lightning::bitcoin::hashes::{Hash, sha256};
use lightning::routing::gossip::{ChannelInfo, NodeInfo};

const PAYMENTS: usize = 1000;
const SEED: u64 = 1;

/// The system allocator, counting live bytes and their peak.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to `System` unchanged; the counters only observe sizes.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract, passed on as is.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as above, for `GlobalAlloc::dealloc`.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as above, for `GlobalAlloc::realloc`.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            // A moved block held the old and the new copy at once.
            if new != ptr {
                PEAK.fetch_max(LIVE.load(Ordering::Relaxed) + new_size, Ordering::Relaxed);
            }
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            let live = LIVE.fetch_add(new_size, Ordering::Relaxed) + new_size;
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What a step cost: its time, what it left allocated, and its peak above where it started.
struct Cost {
    elapsed: Duration,
    peak: usize,
    retained: isize,
}

/// Runs `step`, measuring its `Cost`.
fn measure<T>(step: impl FnOnce() -> T) -> (T, Cost) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let start = Instant::now();
    let value = step();
    let elapsed = start.elapsed();
    let after = LIVE.load(Ordering::Relaxed);
    let cost = Cost {
        elapsed,
        peak: PEAK.load(Ordering::Relaxed).saturating_sub(before),
        retained: isize::try_from(after).unwrap_or(isize::MAX)
            - isize::try_from(before).unwrap_or(isize::MAX),
    };
    (value, cost)
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("applying the snapshot to the graph: {0:?}")]
    Sync(GraphSyncError),
    #[error("reading the snapshot at {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("usage: emlit-bench-graph <snapshot>")]
    Usage,
}

fn main() -> Result<(), Error> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or(Error::Usage)?;
    let snapshot = std::fs::read(&path).map_err(|source| Error::Read {
        path: path.clone(),
        source,
    })?;
    println!("snapshot: {}", path.display());
    println!("snapshot sha256: {}", sha256::Hash::hash(&snapshot));
    println!("snapshot bytes: {}", snapshot.len());

    println!("size_of ChannelInfo: {} B", size_of::<ChannelInfo>());
    println!("size_of NodeInfo: {} B", size_of::<NodeInfo>());

    let (graph, empty) = measure(emlit_routing::graph);
    report("empty graph", &empty);

    let (timestamp, sync) = measure(|| emlit_routing::sync(&graph, &snapshot));
    let timestamp = timestamp.map_err(Error::Sync)?;
    let view = graph.read_only();
    println!("snapshot timestamp: {timestamp}");
    println!("graph nodes: {}", view.nodes().len());
    println!("graph channels: {}", view.channels().len());
    // std LDK drops updates two weeks old by the clock, and RGS dates them a week back: a
    // snapshot loses them all after about a week, silently, and shows it here.
    let directions =
        view.channels()
            .unordered_iter()
            .fold([0usize; 3], |mut counts, (_, channel)| {
                counts[usize::from(channel.one_to_two.is_some())
                    + usize::from(channel.two_to_one.is_some())] += 1;
                counts
            });
    println!("channels with both directions: {}", directions[2]);
    println!("channels with one direction: {}", directions[1]);
    println!("channels with no direction: {}", directions[0]);
    drop(view);
    report("sync", &sync);

    let (scorer, scoring) = measure(|| emlit_routing::scorer(&graph));
    report("scorer", &scoring);

    let payments = emlit_routing::payments(&graph, PAYMENTS, SEED);
    let routed: Vec<_> = payments
        .iter()
        .map(|payment| measure(|| emlit_routing::route(&graph, &scorer, payment)))
        .collect();
    let failures = routed
        .iter()
        .filter_map(|(result, _)| result.as_ref().err())
        .fold(BTreeMap::<&str, usize>::new(), |mut counts, reason| {
            *counts.entry(reason).or_default() += 1;
            counts
        });
    println!("routes attempted: {}", routed.len());
    println!(
        "routes found: {}",
        routed.len() - failures.values().sum::<usize>()
    );
    for (reason, count) in &failures {
        println!("route failure: {count} x {reason}");
    }
    latencies("found", routed.iter().filter(|(result, _)| result.is_ok()));
    latencies(
        "failed",
        routed.iter().filter(|(result, _)| result.is_err()),
    );
    println!(
        "route peak heap max: {} B",
        routed.iter().map(|(_, cost)| cost.peak).max().unwrap_or(0)
    );
    println!("heap live at end: {} B", LIVE.load(Ordering::Relaxed));
    Ok(())
}

fn report(step: &str, cost: &Cost) {
    println!("{step} time: {:?}", cost.elapsed);
    println!("{step} heap retained: {} B", cost.retained);
    println!("{step} heap peak above start: {} B", cost.peak);
}

/// Reports p50, p95 and max over `routes`' times.
fn latencies<'a, T: 'a>(kind: &str, routes: impl Iterator<Item = &'a (T, Cost)>) {
    let mut times: Vec<Duration> = routes.map(|(_, cost)| cost.elapsed).collect();
    times.sort_unstable();
    println!("route latency {kind} p50: {:?}", percentile(&times, 50));
    println!("route latency {kind} p95: {:?}", percentile(&times, 95));
    println!(
        "route latency {kind} max: {:?}",
        times.last().copied().unwrap_or_default()
    );
}

/// The `p`th percentile of `sorted`, or zero when it is empty.
fn percentile(sorted: &[Duration], p: usize) -> Duration {
    sorted
        .get((sorted.len().saturating_sub(1)) * p / 100)
        .copied()
        .unwrap_or_default()
}
