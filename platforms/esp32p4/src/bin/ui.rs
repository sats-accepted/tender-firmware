//! Specs 01 and 04, UI-only image and frame dumps: the image with no secrets.

use core::time::Duration;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys::EspError;
use tender_fw_board::display::{self, Panel};
use tender_fw_esp32p4::ui::{self, Backer, Redraw};
use tender_fw_esp32p4::{heap, trial};
use tender_fw_ui::{
    Fake, Frame, Model, Network, PIXELS, Report, Scenario, Time, Update, draw, dump, same, samples,
};

tender_fw_board::describe!("tender-fw-ui");

#[derive(Clone, Copy)]
enum Image {
    Fake(Scenario),
    Samples,
}

const NAME: &str = match option_env!("TENDER_FW_UI_SCENARIO") {
    Some(name) => name,
    None => "boot",
};
/// Evaluated at build, so an unknown name fails the build.
const IMAGE: Image = match Scenario::named(NAME) {
    Some(scenario) => Image::Fake(scenario),
    None if same(NAME, "samples") => Image::Samples,
    None => {
        panic!(
            "TENDER_FW_UI_SCENARIO names no scenario: samples, boot, halted, address-fails, setup"
        )
    }
};
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
const FAKE_POLL: Duration = Duration::from_millis(50);
/// ESP-IDF's default 3 KiB pthread stack overflows in `fake_node` (spec 01).
const FAKE_NODE_STACK: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("bringing up the panel")]
    Panel(#[source] display::Error),
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("sending sample {name} to the panel")]
    Sample {
        name: &'static str,
        #[source]
        source: display::Error,
    },
    #[error("starting the {thread} thread")]
    Spawn {
        thread: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("sending the UI's frame to the panel")]
    Ui(#[source] display::Error),
}

fn main() -> Result<(), Error> {
    let started = Instant::now();
    // Without it, esp-idf-sys's Rust patches to ESP-IDF are not linked (esp-idf-sys 0.38.1
    // `src/lib.rs:63`).
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("tender-fw {} UI-only, {NAME}", env!("CARGO_PKG_VERSION"));

    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let pins = tender_fw_board::Pins::from(peripherals.pins);
    let (panel, controller) =
        tender_fw_board::devices(peripherals.spi2, peripherals.i2c0, pins.display, pins.touch)
            .map_err(Error::Panel)?;
    heap::log();

    let handle = match IMAGE {
        Image::Fake(scenario) => {
            let (ui, backer) = ui::boundary();
            let boot = Time(ui::now().0.saturating_sub(started.elapsed()));
            let fake = Fake::new(scenario, boot);
            std::thread::Builder::new()
                .name("fake-node".to_owned())
                .stack_size(FAKE_NODE_STACK)
                .spawn(move || fake_node(fake, &backer, started))
                .map_err(|source| Error::Spawn {
                    thread: "fake-node",
                    source,
                })?;
            std::thread::Builder::new()
                .name("ui".to_owned())
                .stack_size(ui::STACK)
                .spawn(move || {
                    let devices = ui::I2cDevices {
                        bus: None,
                        controller,
                        pmic: None,
                    };
                    let Err(error) = ui::run_observed(
                        panel,
                        devices,
                        &ui,
                        Some(Network::Mutinynet),
                        Arc::new(AtomicBool::new(false)),
                        trial::pass,
                        log_redraw,
                    );
                    Err(Error::Ui(error))
                })
                .map_err(|source| Error::Spawn {
                    thread: "ui",
                    source,
                })?
        }
        Image::Samples => std::thread::Builder::new()
            .name("ui".to_owned())
            .stack_size(ui::STACK)
            .spawn(move || show_samples(panel))
            .map_err(|source| Error::Spawn {
                thread: "ui",
                source,
            })?,
    };
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn show_samples(mut panel: Panel) -> Result<(), Error> {
    let mut frame = Frame::new();
    let mut previous = Frame::new();
    samples().iter().try_for_each(|sample| {
        show(
            &mut panel,
            &mut frame,
            &mut previous,
            &sample.model,
            sample.name,
        )?;
        trial::pass();
        std::thread::sleep(SAMPLE_PERIOD);
        Ok(())
    })?;
    loop {
        std::thread::park();
    }
}

fn fake_node(mut fake: Fake, backer: &Backer, started: Instant) {
    let reporter = backer.reporter();
    let mut last: Option<Report> = None;
    let mut pin = None;
    let mut rates = None;
    while let Ok(request) = backer.request(FAKE_POLL) {
        let elapsed = started.elapsed();
        if let Some(request) = request {
            fake = fake.asked(&request, elapsed);
        }
        let (next, report, answer) = fake.at(elapsed);
        fake = next;
        if pin != Some(fake.pin_status()) {
            reporter.pin_status(fake.pin_status());
            pin = Some(fake.pin_status());
        }
        let quoted = fake.rates(elapsed);
        if rates != Some(quoted) {
            reporter.rates(quoted);
            rates = Some(quoted);
        }
        if last.as_ref() != Some(&report) {
            reporter.report(report.clone());
            last = Some(report);
        }
        if let Some(answer) = answer
            && let Err(error) = backer.answer(answer)
        {
            log::warn!("answering the UI: {error}");
            return;
        }
    }
}

fn log_redraw(redraw: Redraw) {
    let active = redraw
        .rendered
        .saturating_add(redraw.sent.map_or(Duration::ZERO, |sent| sent.duration));
    match redraw.sent {
        None => {
            log::info!(
                "redraw: rendered in {:?} (unchanged), active {active:?}",
                redraw.rendered,
            );
        }
        Some(sent) => {
            let bytes = usize::from(sent.region.width()) * usize::from(sent.region.height()) * 2;
            log::info!(
                "redraw: rendered in {:?}, sent {}x{} ({bytes} B) in {:?}, active {active:?}",
                redraw.rendered,
                sent.region.width(),
                sent.region.height(),
                sent.duration,
            );
        }
    }
}

fn show(
    panel: &mut Panel,
    frame: &mut Frame,
    previous: &mut Frame,
    model: &Model,
    name: &'static str,
) -> Result<(), Error> {
    let draw_start = Instant::now();
    draw(model, frame);
    let drawn = draw_start.elapsed();
    let diff_start = Instant::now();
    let region = frame.changed(previous);
    let diffed = diff_start.elapsed();
    let send_start = Instant::now();
    panel
        .show(Update::whole(frame))
        .map_err(|source| Error::Sample { name, source })?;
    let sent = send_start.elapsed();
    let dump_start = Instant::now();
    let mut console = std::io::stdout().lock();
    if let Err(error) = dump::encode(name, frame).try_for_each(|line| writeln!(console, "{line}")) {
        log::warn!("dumping {name} to the console: {error}");
    }
    drop(console);
    let dumped = dump_start.elapsed();
    match region {
        None => {
            log::info!(
                "{name}: drawn in {drawn:?}, diffed in {diffed:?} (unchanged), sent in {sent:?} ({} B), dumped in {dumped:?}",
                PIXELS * 2,
            );
        }
        Some(region) => {
            let dirty_bytes = usize::from(region.width()) * usize::from(region.height()) * 2;
            log::info!(
                "{name}: drawn in {drawn:?}, diffed in {diffed:?} ({}x{}, {dirty_bytes} B), sent in {sent:?} ({} B), dumped in {dumped:?}",
                region.width(),
                region.height(),
                PIXELS * 2,
            );
        }
    }
    core::mem::swap(frame, previous);
    Ok(())
}
