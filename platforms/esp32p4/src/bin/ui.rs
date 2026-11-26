//! Spec 01, the iteration loop: the UI-only image. Shows and dumps each sample screen once, then
//! runs the UI loop on sample reports, answering an address request with the sample address. No
//! node, no Wi-Fi and nothing secret compiled in.

use core::time::Duration;
use std::io::Write;
use std::time::Instant;

use emlit_esp32p4::display::{self, Panel};
use emlit_esp32p4::heap;
use emlit_esp32p4::touch::{self, Controller};
use emlit_esp32p4::ui::{self, Backer};
use emlit_ui::{
    Answer, Frame, Model, Network, Report, Request, Step, draw, dump, sample_address,
    sample_readings, samples,
};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys::EspError;

/// How long each sample stays on screen.
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
/// How long the sample node reports its first boot step before it runs.
const STARTING: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("bringing up the panel")]
    Display(#[source] display::Error),
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("starting the sample node's thread")]
    Spawn(#[source] std::io::Error),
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
        .inspect_err(|error| log::warn!("no taps: {}", ui::chain(error)))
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
        show(&mut panel, &mut frame, &sample.model, sample.name)?;
        std::thread::sleep(SAMPLE_PERIOD);
        Ok(())
    })?;

    let (ui, backer) = ui::boundary();
    std::thread::Builder::new()
        .name("sample-node".to_owned())
        .spawn(move || sample_node(&backer))
        .map_err(Error::Spawn)?;
    let Err(error) = ui::run(panel, controller, &ui, Network::Mutinynet);
    Err(Error::Display(error))
}

/// Reports a boot step, then running on the sample readings, answering each address request
/// with the sample address until the UI stops.
fn sample_node(backer: &Backer) {
    backer.report(Report::Starting(Step::Wifi));
    std::thread::sleep(STARTING);
    backer.report(Report::Running(sample_readings()));
    while let Ok(request) = backer.request(Duration::MAX) {
        let Some(Request::Address) = request else {
            continue;
        };
        if let Err(error) = backer.answer(Answer::Address(sample_address())) {
            log::warn!("answering the UI: {error}");
            return;
        }
    }
}

/// Draws `model`, sends it to the panel and dumps it under `name`.
fn show(panel: &mut Panel, frame: &mut Frame, model: &Model, name: &str) -> Result<(), Error> {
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
