//! Spec 01, the iteration loop: the UI-only image. Shows each sample screen once, then the running
//! status screen, acting on taps; dumps each frame it shows to the console. No node, no Wi-Fi and
//! nothing secret compiled in.

use core::time::Duration;
use std::io::Write;
use std::time::Instant;

use emlit_esp32p4::display::{self, Panel};
use emlit_esp32p4::heap;
use emlit_esp32p4::touch::{self, Controller};
use emlit_ui::{Answer, Frame, Model, Request, Touch, draw, dump, sample_address, samples};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys::EspError;

/// How long each sample stays on screen.
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
/// Between reads of where the finger is.
const POLL: Duration = Duration::from_millis(20);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("bringing up the panel")]
    Display(#[source] display::Error),
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
}

fn main() -> Result<(), Error> {
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {} UI-only", env!("CARGO_PKG_VERSION"));

    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let pins = peripherals.pins;
    let touch = touch::Pins {
        reset: pins.gpio29,
        scl: pins.gpio8,
        sda: pins.gpio7,
    };
    let controller = Controller::new(peripherals.i2c0, touch)
        .inspect_err(|error| log::warn!("no taps: {}", chain(error)))
        .ok();

    let mut panel = Panel::new(
        peripherals.spi2,
        display::Pins {
            backlight: pins.gpio28,
            cs: pins.gpio23,
            dc: pins.gpio26,
            mosi: pins.gpio20,
            reset: pins.gpio27,
            sclk: pins.gpio21,
        },
    )
    .map_err(Error::Display)?;
    let mut frame = Frame::new();
    heap::log();

    samples().iter().try_for_each(|sample| {
        show(&mut panel, &mut frame, &sample.model)?;
        std::thread::sleep(SAMPLE_PERIOD);
        Ok(())
    })?;
    let [_, running, ..] = samples();
    let mut model = running.model;
    show(&mut panel, &mut frame, &model)?;

    let Some(mut controller) = controller else {
        loop {
            std::thread::park();
        }
    };
    let mut finger = Touch::Up;
    let mut failed = false;
    loop {
        std::thread::sleep(POLL);
        match controller.finger() {
            // A failed read is skipped, the finger taken to be where it was.
            Err(error) => {
                if !failed {
                    log::warn!(
                        "skipping touch reads that fail, the first: {}",
                        chain(&error)
                    );
                    failed = true;
                }
            }
            Ok(sample) => {
                let (next, tapped) = finger.sampled(&model, sample);
                finger = next;
                if let Some(button) = tapped {
                    model = match model.tapped(button) {
                        (model, None) => model,
                        (model, Some(Request::Address)) => {
                            model.answered(Answer::Address(sample_address()))
                        }
                    };
                    show(&mut panel, &mut frame, &model)?;
                }
            }
        }
    }
}

/// Draws `model`, sends it to the panel and dumps it under the name of the sample it equals.
fn show(panel: &mut Panel, frame: &mut Frame, model: &Model) -> Result<(), Error> {
    let name = samples()
        .into_iter()
        .find(|sample| sample.model == *model)
        .map_or("unnamed", |sample| sample.name);
    let start = Instant::now();
    draw(model, frame);
    let drawn = start.elapsed();
    panel.show(frame).map_err(Error::Display)?;
    let shown = start.elapsed();
    let mut console = std::io::stdout().lock();
    if let Err(error) = dump::encode(name, frame).try_for_each(|line| writeln!(console, "{line}")) {
        log::warn!("dumping {name} to the console: {error}");
    }
    drop(console);
    log::info!(
        "{name}: drawn in {drawn:?}, sent in {:?}, dumped in {:?}",
        shown.saturating_sub(drawn),
        start.elapsed().saturating_sub(shown)
    );
    Ok(())
}

/// The error and its causes, outermost first.
fn chain(error: &touch::Error) -> String {
    core::iter::successors(Some(error as &dyn std::error::Error), |error| {
        error.source()
    })
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join(": ")
}
