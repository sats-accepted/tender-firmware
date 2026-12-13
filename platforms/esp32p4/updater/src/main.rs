//! Spec 04: the updater's image.

mod slot;
mod update;

use core::convert::Infallible;
use core::time::Duration;

use emlit_board::card::{self, Card};
use emlit_board::display::{self, Panel};
use emlit_board::floor;
use emlit_board::nvs::NAMESPACE;
use emlit_ui::{Found, Frame, Update as Redraw, Updater, chain, draw_updater};
use emlit_update::{Version, may_install};
use esp_idf_svc::hal::ldo::{Adjustable, LDO4};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset;
use esp_idf_svc::hal::sd::mmc::SDMMC0;
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs};
use esp_idf_svc::sys::{ESP_ERR_NVS_NOT_FOUND, EspError};

use slot::Slot;

emlit_board::describe!("emlit-updater");

/// How long a person has to read what the card holds (spec 04, The update).
const SHOWN: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("starting the node")]
    Start(#[source] slot::Error),
    #[error(transparent)]
    Unfound(#[from] slot::Unfound),
}

/// Nothing to install, or nothing that can be.
#[derive(Debug, thiserror::Error)]
enum Uninstalled {
    #[error("reading the card")]
    Card(#[source] card::Error),
    #[error("reading the version floor")]
    Floor(#[source] floor::Unread),
    #[error("opening NVS namespace {NAMESPACE:?}, which holds the version floor")]
    Namespace(#[source] EspError),
    #[error("initialising NVS, which holds the version floor, without erasing it")]
    Nvs(#[source] EspError),
    #[error("reading which node is installed")]
    Slot(#[source] slot::Unread),
    #[error(transparent)]
    Update(#[from] update::Error),
}

fn main() -> Result<Infallible, Error> {
    // Without it, esp-idf-sys's Rust patches to ESP-IDF are not linked (esp-idf-sys 0.38.1
    // `src/lib.rs:63`).
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit updater {}", env!("CARGO_PKG_VERSION"));
    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let pins = emlit_board::Pins::from(peripherals.pins);
    let mut screen = Screen::new(emlit_board::devices(
        peripherals.spi2,
        peripherals.i2c0,
        pins.display,
        pins.touch,
    ));
    let mut refused = None;
    let Err(error) = run(
        &mut screen,
        peripherals.sdmmc0,
        peripherals.ldo4,
        pins.card,
        &mut refused,
    );
    let why = refused.map_or_else(
        || chain(&error),
        |refused| format!("{}; nothing to install: {refused}", chain(&error)),
    );
    log::error!("stopped: {why}");
    screen.show(&Updater::Stopped { why });
    loop {
        std::thread::park();
    }
}

/// Sets `refused` to why nothing is installed, for a stop after it.
fn run(
    screen: &mut Screen,
    sdmmc: SDMMC0<'static>,
    regulator: LDO4<'static, Adjustable>,
    pins: card::Pins,
    refused: &mut Option<String>,
) -> Result<Infallible, Error> {
    screen.show(&Updater::Checking);
    let mut slot = Slot::find()?;
    let shown = match offered(&mut slot, sdmmc, regulator, pins) {
        Ok(found) => Updater::Found(found),
        Err(error) => {
            let why = chain(&error);
            log::info!("nothing to install: {why}");
            *refused = Some(why.clone());
            Updater::Refused { why }
        }
    };
    screen.show(&shown);
    std::thread::sleep(SHOWN);
    screen.show(&Updater::Starting);
    slot.select().map_err(Error::Start)?;
    log::info!("starting the node");
    reset::restart()
}

/// The update on the card, if it may be installed.
fn offered(
    slot: &mut Slot,
    sdmmc: SDMMC0<'static>,
    regulator: LDO4<'static, Adjustable>,
    pins: card::Pins,
) -> Result<Found, Uninstalled> {
    let floor = floor()?;
    let installed = slot.node().map_err(Uninstalled::Slot)?;
    let _card = Card::mount(sdmmc, regulator, pins).map_err(Uninstalled::Card)?;
    let update = update::check(slot.size(), |offered| {
        may_install(offered, floor, installed)
    })?;
    log::info!("the card holds version {}", update.version);
    Ok(Found {
        installed,
        offered: update.version,
        sha256: update.signed.sha256(),
    })
}

/// The version floor, if any version has run on the board.
fn floor() -> Result<Option<Version>, Uninstalled> {
    let nvs = EspDefaultNvsPartition::take_with(false).map_err(Uninstalled::Nvs)?;
    match EspNvs::new(nvs, NAMESPACE, false) {
        Ok(namespace) => floor::read(&namespace).map_err(Uninstalled::Floor),
        Err(error) if error.code() == ESP_ERR_NVS_NOT_FOUND => Ok(None),
        Err(error) => Err(Uninstalled::Namespace(error)),
    }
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
        if let Err(error) = panel.show(Redraw::whole(&self.frame)) {
            log::warn!("the screen stopped: {}", chain(&error));
            self.panel = None;
        }
    }
}
