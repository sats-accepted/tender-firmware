//! Spec 01, the iteration loop: the UI-only image. Shows each sample screen in turn and dumps
//! each frame to the console, with no node, no Wi-Fi and nothing secret compiled in.

use core::time::Duration;
use std::io::Write;
use std::time::Instant;

use emlit_esp32p4::display::{self, Panel};
use emlit_esp32p4::{heap, touch};
use emlit_ui::{Frame, draw, dump, samples};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys::EspError;

/// How long each sample stays on screen.
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);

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
    match touch::probe(peripherals.i2c0, touch) {
        Ok(replies) => replies.iter().for_each(|(address, reply)| match reply {
            Ok(()) => log::info!("touch: {address:#04x} answered"),
            Err(error) => log::info!("touch: {address:#04x} did not answer: {error}"),
        }),
        Err(error) => log::warn!("probing for the touch controller: {error}"),
    }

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

    samples().iter().cycle().try_for_each(|sample| {
        let start = Instant::now();
        draw(&sample.model, &mut frame);
        let drawn = start.elapsed();
        panel.show(&frame).map_err(Error::Display)?;
        let shown = start.elapsed();
        let mut console = std::io::stdout().lock();
        if let Err(error) =
            dump::encode(sample.name, &frame).try_for_each(|line| writeln!(console, "{line}"))
        {
            log::warn!("dumping {} to the console: {error}", sample.name);
        }
        drop(console);
        log::info!(
            "{}: drawn in {drawn:?}, sent in {:?}, dumped in {:?}",
            sample.name,
            shown.saturating_sub(drawn),
            start.elapsed().saturating_sub(shown)
        );
        std::thread::sleep(SAMPLE_PERIOD);
        Ok(())
    })
}
