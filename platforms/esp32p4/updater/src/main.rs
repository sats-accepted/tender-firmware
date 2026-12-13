//! Spec 04: the updater's image.

mod slot;

use core::convert::Infallible;

use emlit_board::display::{self, Panel};
use emlit_ui::{Frame, Update, Updater, chain, draw_updater};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset;
use esp_idf_svc::sys::EspError;

emlit_board::describe!("emlit-updater");

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("starting the node")]
    Select(#[source] slot::Error),
}

fn main() -> Result<Infallible, Error> {
    // Without it, esp-idf-sys's Rust patches to ESP-IDF are not linked (esp-idf-sys 0.38.1
    // `src/lib.rs:63`).
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit updater {}", env!("CARGO_PKG_VERSION"));
    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let mut screen = Screen::new(emlit_board::devices(
        peripherals.spi2,
        peripherals.i2c0,
        peripherals.pins,
    ));
    screen.show(&Updater::Starting);
    let Err(error) = start_node();
    let why = chain(&error);
    log::error!("stopped: {why}");
    screen.show(&Updater::Stopped { why });
    loop {
        std::thread::park();
    }
}

fn start_node() -> Result<Infallible, Error> {
    slot::select().map_err(Error::Select)?;
    log::info!("starting the node");
    reset::restart()
}

/// The panel, if it came up: without one the updater goes on, saying so on the console.
struct Screen {
    frame: Frame,
    panel: Option<Panel>,
}

impl Screen {
    fn new<C>(devices: Result<(Panel, C), display::Error>) -> Self {
        let panel = devices
            .inspect_err(|error| log::warn!("no screen: {}", chain(error)))
            .ok()
            .map(|(panel, _)| panel);
        Self {
            frame: Frame::new(),
            panel,
        }
    }

    fn show(&mut self, updater: &Updater) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        draw_updater(updater, &mut self.frame);
        if let Err(error) = panel.show(Update::whole(&self.frame)) {
            log::warn!("the screen stopped: {}", chain(&error));
            self.panel = None;
        }
    }
}
