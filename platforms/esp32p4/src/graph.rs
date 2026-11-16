//! Spec 00, "Does LDK's routing fit?", on the board: crates/routing's workload, measured with
//! ESP-IDF's heap counters and summarised as the desktop benchmark summarises it.

use core::fmt;

use emlit_routing::{Directions, Failures, GraphSyncError, Latencies};
use esp_idf_svc::sys::EspError;

use crate::heap::{self, Cost, Region};

/// A measured step of the workload.
#[derive(Clone, Copy, Debug)]
pub enum Step {
    EmptyGraph,
    Route { index: usize },
    Scorer,
    Sync,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyGraph => f.write_str("empty graph"),
            Self::Route { index } => write!(f, "route {index}"),
            Self::Scorer => f.write_str("scorer"),
            Self::Sync => f.write_str("sync"),
        }
    }
}

/// A step of the workload that failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("watching the heap's low point for step {step}")]
    Heap {
        step: Step,
        #[source]
        source: EspError,
    },
    #[error("applying the snapshot to the graph: {0:?}")]
    Sync(GraphSyncError),
}

/// Loads `snapshot` into a graph, freeing it once synced, and routes the fixed sample of payments,
/// logging each step's cost.
///
/// # Errors
/// When the heap monitor will not stop, or LDK refuses the snapshot.
pub fn run(snapshot: Vec<u8>) -> Result<(), Error> {
    let (graph, empty) =
        heap::measure(emlit_routing::graph).map_err(heap_error(Step::EmptyGraph))?;
    report(Step::EmptyGraph, &empty);

    let (timestamp, sync) =
        heap::measure(|| emlit_routing::sync(&graph, &snapshot)).map_err(heap_error(Step::Sync))?;
    drop(snapshot);
    let timestamp = timestamp.map_err(Error::Sync)?;
    let view = graph.read_only();
    let directions = Directions::from(&view);
    log::info!(
        "graph: snapshot timestamp {timestamp}, {} nodes, {} channels ({} both directions, {} one, {} none)",
        view.nodes().len(),
        view.channels().len(),
        directions.both,
        directions.one,
        directions.none
    );
    drop(view);
    report(Step::Sync, &sync);

    let (scorer, scoring) =
        heap::measure(|| emlit_routing::scorer(&graph)).map_err(heap_error(Step::Scorer))?;
    report(Step::Scorer, &scoring);

    let payments = emlit_routing::payments(&graph);
    let routed = payments
        .iter()
        .enumerate()
        .map(|(index, payment)| {
            heap::measure(|| emlit_routing::route(&graph, &scorer, payment).map(drop))
                .map_err(heap_error(Step::Route { index }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let found = routed.iter().filter(|(result, _)| result.is_ok()).count();
    log::info!("routes: {found} found of {}", routed.len());
    let failures: Failures = routed
        .iter()
        .filter_map(|(result, _)| result.err())
        .collect();
    for (reason, count) in &failures {
        log::info!("route failure: {count} x {reason}");
    }
    for (kind, ok) in [("found", true), ("failed", false)] {
        let latencies: Latencies = routed
            .iter()
            .filter(|(result, _)| result.is_ok() == ok)
            .map(|(_, cost)| cost.elapsed)
            .collect();
        log::info!(
            "route latency {kind}: p50 {:?}, p95 {:?}, max {:?}",
            latencies.p50,
            latencies.p95,
            latencies.max
        );
    }
    let peaks = routed
        .iter()
        .fold([0; Region::ALL.len()], |peaks, (_, cost)| {
            core::array::from_fn(|i| peaks[i].max(cost.usage[i].peak))
        });
    for (region, peak) in Region::ALL.into_iter().zip(peaks) {
        log::info!("route {region} peak max: {peak} B");
    }
    Ok(())
}

fn heap_error(step: Step) -> impl FnOnce(EspError) -> Error {
    move |source| Error::Heap { step, source }
}

fn report(step: Step, cost: &Cost) {
    log::info!("{step} time: {:?}", cost.elapsed);
    for (region, usage) in Region::ALL.into_iter().zip(cost.usage) {
        log::info!(
            "{step} {region}: {} B retained, peak {} B above start",
            usage.retained,
            usage.peak
        );
    }
}
