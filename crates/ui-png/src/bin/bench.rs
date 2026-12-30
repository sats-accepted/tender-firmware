//! Spec 01, Rendering and backer boundary: host benchmarks of drawing and frame diffing.

use core::fmt;
use core::hint::black_box;
use core::time::Duration;
use std::process::ExitCode;
use std::time::Instant;

use tender_fw_ui::{
    Frame, Frames, Installing, Model, PREVIEW_PIXELS, PREVIEW_TOP, Region, Stage, Time, Update,
    Updater, chain, draw, draw_roi_guide, draw_updater, render, samples, update_updater,
};
use tender_fw_update::Version;

const DEFAULT_RUNS: usize = 200;
const DEFAULT_WARMUP: usize = 20;
const SPINNER_STEP: Duration = Duration::from_millis(125);

const DRAW_SAMPLES: [&str; 6] = [
    "status-running",
    "status-starting",
    "status-halted",
    "receive",
    "setup-networks",
    "setup-password",
];

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("measuring produced no samples")]
    Empty,
    #[error("sample {name:?} is missing from tender_fw_ui::samples")]
    MissingSample { name: &'static str },
    #[error("spinner tick produced no changed region")]
    NoSpinnerDiff,
    #[error("identical frames reported a changed region: {region:?}")]
    UnexpectedDiff { region: Region },
    #[error("usage: tender-fw-bench-ui [runs [warmup]] (runs >= 1)")]
    Usage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Config {
    runs: usize,
    warmup: usize,
}

impl Config {
    fn parse(args: &[String]) -> Result<Self, Error> {
        let parse_usize = |text: &String| text.parse::<usize>().map_err(|_| Error::Usage);
        let (runs, warmup) = match args {
            [] => (DEFAULT_RUNS, DEFAULT_WARMUP),
            [runs] => (parse_usize(runs)?, DEFAULT_WARMUP),
            [runs, warmup] => (parse_usize(runs)?, parse_usize(warmup)?),
            _ => return Err(Error::Usage),
        };
        if runs == 0 {
            return Err(Error::Usage);
        }
        Ok(Self { runs, warmup })
    }
}

/// Nearest-rank latency summary of a benchmark's runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Summary {
    max: Duration,
    median: Duration,
    min: Duration,
    p95: Duration,
}

impl Summary {
    /// Sorts `samples` in place; `None` when empty.
    fn of(samples: &mut [Duration]) -> Option<Self> {
        samples.sort_unstable();
        let count = samples.len();
        let min = *samples.first()?;
        let max = *samples.last()?;
        let median = *samples.get(percentile_index(count, 50))?;
        let p95 = *samples.get(percentile_index(count, 95))?;
        Some(Self {
            max,
            median,
            min,
            p95,
        })
    }
}

/// Zero-based index of the nearest-rank `percent`th percentile in a sorted slice of `count`.
const fn percentile_index(count: usize, percent: usize) -> usize {
    count
        .saturating_mul(percent)
        .div_ceil(100)
        .saturating_sub(1)
}

/// A duration formatted in microseconds, truncated to one tenth.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Micros(Duration);

impl fmt::Display for Micros {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = self.0.as_nanos() / 100;
        write!(f, "{}.{} us", tenths / 10, tenths % 10)
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}", chain(&error));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = Config::parse(&args)?;
    let all = samples();
    let find = |name: &'static str| -> Result<&Model, Error> {
        all.iter()
            .find(|sample| sample.name == name)
            .map(|sample| &sample.model)
            .ok_or(Error::MissingSample { name })
    };

    println!(
        "ui host microbench (warmup={}, runs={})",
        config.warmup, config.runs
    );
    println!(
        "{:<28} {:>12} {:>12} {:>12} {:>12}  note",
        "benchmark", "median", "p95", "min", "max"
    );

    let mut frame = Frame::new();
    DRAW_SAMPLES.into_iter().try_for_each(|name| {
        let model = find(name)?;
        let summary = measure(config, || {
            draw(black_box(model), black_box(&mut frame));
            black_box(frame.raw_pixels().first());
        })?;
        print_row(&format!("draw/{name}"), summary, "");
        Ok::<_, Error>(())
    })?;

    let starting = find("status-starting")?;
    let step0 = starting.clone().ticked(Time(Duration::ZERO));
    let step1 = starting.clone().ticked(Time(SPINNER_STEP));
    let mut frame0 = Frame::new();
    let mut frame1 = Frame::new();
    draw(&step0, &mut frame0);
    draw(&step1, &mut frame1);

    let identical = frame0.clone();
    if let Some(region) = frame0.changed(&identical) {
        return Err(Error::UnexpectedDiff { region });
    }
    let unchanged = measure(config, || {
        let diff = black_box(&frame0).changed(black_box(&identical));
        black_box(diff);
    })?;
    print_row("changed/spinner-unchanged", unchanged, "0 px (unchanged)");

    let region = frame1.changed(&frame0).ok_or(Error::NoSpinnerDiff)?;
    let dirty = measure(config, || {
        let diff = black_box(&frame1).changed(black_box(&frame0));
        black_box(diff);
    })?;
    let bytes = usize::from(region.width()) * usize::from(region.height()) * 2;
    let note = format!("{}x{} px ({bytes} B)", region.width(), region.height());
    print_row("changed/spinner-tick", dirty, &note);

    pack(config, &frame0)?;
    spinner_tick(config, &step0, &step1)?;
    preview_tick(config, find("pay-camera")?)?;

    let offered = Version::new(0, 2, 0);
    let stages = [Stage::Erasing, Stage::Writing, Stage::Checking];
    let updater_full = measure(config, || {
        let mut buffers = Frames::default();
        let mut shown: Option<Updater> = None;
        for stage in stages {
            for percent in 0..=100 {
                let next = Updater::Installing(Installing::new(offered, stage, percent, 100));
                if shown.as_ref() != Some(&next) {
                    draw_updater(&next, buffers.drawn());
                    shown = Some(next);
                    black_box(buffers.update().map(|u| u.region()));
                }
            }
        }
    })?;
    print_row(
        "updater/300-ticks-full",
        updater_full,
        "full draw + 614 KB diff",
    );

    let updater_fast = measure(config, || {
        let mut buffers = Frames::default();
        let mut shown: Option<Updater> = None;
        for stage in stages {
            for percent in 0..=100 {
                let next = Updater::Installing(Installing::new(offered, stage, percent, 100));
                if let Some(update) = update_updater(shown.as_ref(), &next, &mut buffers) {
                    black_box(update.region());
                    shown = Some(next);
                }
            }
        }
    })?;
    print_row(
        "updater/300-ticks-fast",
        updater_fast,
        "partial patch in place",
    );

    Ok(())
}

fn pack(config: Config, frame: &Frame) -> Result<(), Error> {
    let mut chunk = vec![0_u8; 16 * 1024];
    let summary = measure(config, || {
        let mut packer = Update::whole(black_box(frame)).be_packer();
        while packer.fill(black_box(&mut chunk)) != 0 {}
    })?;
    print_row(
        "pack_be/whole-320x480",
        summary,
        "307200 B in 16 KiB chunks",
    );
    Ok(())
}

fn spinner_tick(config: Config, step0: &Model, step1: &Model) -> Result<(), Error> {
    let mut frames = Frames::default();
    let _ = render(&mut frames, None, step0, false, |_| false);
    let mut pair = (step0, step1);
    let summary = measure(config, || {
        let (shown, next) = pair;
        let rendered = render(&mut frames, Some(shown), black_box(next), false, |_| false);
        black_box(rendered);
        pair = (next, shown);
    })?;
    print_row("spinner-tick/fast", summary, "patched in place");
    Ok(())
}

fn preview_tick(config: Config, camera: &Model) -> Result<(), Error> {
    let luma: Vec<u8> = (0..PREVIEW_PIXELS)
        .map(|at| u8::try_from(at % 251).unwrap_or(0))
        .collect();
    let blit = |frame: &mut Frame| {
        frame.blit_luma_rows(PREVIEW_TOP, black_box(&luma));
        true
    };
    let mut frames = Frames::default();
    let full = measure(config, || {
        draw(black_box(camera), frames.drawn());
        blit(frames.drawn());
        draw_roi_guide(frames.drawn());
        black_box(frames.update().map(|update| update.region()));
    })?;
    print_row("preview-tick/full", full, "draw + blit + diff");
    let fast = measure(config, || {
        black_box(render(&mut frames, Some(camera), camera, true, blit));
    })?;
    print_row("preview-tick/fast", fast, "blit patched in place");
    Ok(())
}

fn measure(config: Config, mut work: impl FnMut()) -> Result<Summary, Error> {
    (0..config.warmup).for_each(|_| work());
    let mut times: Vec<Duration> = (0..config.runs)
        .map(|_| {
            let start = Instant::now();
            work();
            start.elapsed()
        })
        .collect();
    Summary::of(&mut times).ok_or(Error::Empty)
}

fn print_row(name: &str, summary: Summary, note: &str) {
    println!(
        "{name:<28} {:>12} {:>12} {:>12} {:>12}  {note}",
        Micros(summary.median).to_string(),
        Micros(summary.p95).to_string(),
        Micros(summary.min).to_string(),
        Micros(summary.max).to_string(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_uses_defaults_and_rejects_zero_runs() {
        assert_eq!(
            Config::parse(&[]).ok(),
            Some(Config {
                runs: DEFAULT_RUNS,
                warmup: DEFAULT_WARMUP,
            })
        );
        assert_eq!(
            Config::parse(&["50".to_owned(), "5".to_owned()]).ok(),
            Some(Config {
                runs: 50,
                warmup: 5,
            })
        );
        assert!(matches!(
            Config::parse(&["0".to_owned()]),
            Err(Error::Usage)
        ));
        assert!(matches!(
            Config::parse(&["10".to_owned(), "1".to_owned(), "extra".to_owned()]),
            Err(Error::Usage)
        ));
    }

    #[test]
    fn summary_computes_nearest_rank_percentiles() {
        let mut samples: Vec<Duration> = (1..=100).rev().map(Duration::from_micros).collect();
        assert_eq!(
            Summary::of(&mut samples),
            Some(Summary {
                min: Duration::from_micros(1),
                median: Duration::from_micros(50),
                p95: Duration::from_micros(95),
                max: Duration::from_micros(100),
            })
        );
        assert_eq!(Summary::of(&mut []), None);
    }

    #[test]
    fn micros_formats_to_one_tenth_without_floats() {
        assert_eq!(Micros(Duration::from_nanos(0)).to_string(), "0.0 us");
        assert_eq!(Micros(Duration::from_nanos(12_345)).to_string(), "12.3 us");
        assert_eq!(
            Micros(Duration::from_micros(1_500)).to_string(),
            "1500.0 us"
        );
    }
}
