//! Spec 04: the updater's image.

mod install;
mod sha256;
mod slot;
mod update;

use core::convert::Infallible;
use core::ops::ControlFlow;
use core::time::Duration;
use std::time::Instant;

use esp_idf_svc::hal::ldo::{Adjustable, LDO4};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset;
use esp_idf_svc::hal::sd::mmc::SDMMC0;
use esp_idf_svc::nvs::EspNvs;
use esp_idf_svc::sys::{ESP_ERR_NVS_NOT_FOUND, EspError};
use tender_fw_board::card::{self, Card};
use tender_fw_board::display::{self, Panel};
use tender_fw_board::floor;
use tender_fw_board::nvs::{self, NAMESPACE};
use tender_fw_board::partition;
use tender_fw_board::security::{self, SecurityError};
use tender_fw_board::touch::{self, Controller};
use tender_fw_ui::{
    CONFIRM_WITHIN, Choice, Confirm, Found, Frames, Read, Touch, Updater, chain, update_updater,
};
use tender_fw_update::{Version, may_install};

use install::Install;
use slot::Slot;

#[cfg(feature = "fused")]
tender_fw_board::describe!("tender-fw-updater-fused");
#[cfg(not(feature = "fused"))]
tender_fw_board::describe!("tender-fw-updater");

/// How long a person has to read why nothing is installed (spec 04, The update).
const SHOWN: Duration = Duration::from_secs(30);
/// Between reads of the finger and the clock.
const POLL: Duration = Duration::from_millis(20);
/// Touch reads that fail in a row before the controller counts as gone: 1 s of [`POLL`]s.
const FAILED_READS: u32 = 50;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("installing the update")]
    Install(#[source] install::Error),
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("checking hardware security eFuses")]
    Security(#[source] SecurityError),
    #[error("starting the node")]
    Start(#[source] slot::Error),
    #[error(transparent)]
    Unfound(#[from] partition::Unfound),
}

/// Nothing to install, or nothing that can be.
#[derive(Debug, thiserror::Error)]
enum Uninstalled {
    #[error("Cancel was tapped")]
    Cancelled,
    #[error("reading the card")]
    Card(#[source] card::Error),
    #[error("reading the version floor")]
    Floor(#[source] floor::Unread),
    #[error("opening NVS namespace {NAMESPACE:?}, which holds the version floor")]
    Namespace(#[source] EspError),
    #[error("initialising NVS, which holds the version floor, without erasing it")]
    Nvs(#[source] nvs::OpenError),
    #[error("reading which node is installed")]
    Slot(#[source] slot::Unread),
    #[error("no tap in {} s", CONFIRM_WITHIN.as_secs())]
    Timeout,
    #[error("reading the touch controller, which failed {FAILED_READS} times in a row")]
    Touch(#[source] touch::Error),
    #[error("no screen to confirm the update on")]
    Unseen,
    #[error("no touch controller to confirm the update with")]
    Untouchable,
    #[error(transparent)]
    Update(#[from] update::Error),
}

fn main() -> Result<Infallible, Error> {
    // Without it, esp-idf-sys's Rust patches to ESP-IDF are not linked (esp-idf-sys 0.38.1
    // `src/lib.rs:63`).
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("tender-fw updater {}", env!("CARGO_PKG_VERSION"));
    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let pins = tender_fw_board::Pins::from(peripherals.pins);
    let mut screen = Screen::new(tender_fw_board::devices(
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
        |refused| format!("{}; not installed: {refused}", chain(&error)),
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
    security::verify().map_err(Error::Security)?;
    screen.show(&Updater::Checking);
    let mut slot = Slot::find()?;
    let uninstalled = match offered(&mut slot, sdmmc, regulator, pins) {
        Ok(offer) => match screen.confirm(offer.found, || has_node(&slot, offer.found)) {
            Ok(Choice::Cancel) => Some(Uninstalled::Cancelled),
            Ok(Choice::Install) => {
                log::info!("installing {}", offer.install.version);
                let may_install =
                    |version| may_install(version, offer.floor, offer.found.installed);
                offer
                    .install
                    .run(&mut slot, may_install, |installing| {
                        screen.show(&Updater::Installing(installing));
                    })
                    .map_err(Error::Install)?;
                None
            }
            Ok(Choice::Timeout) => Some(Uninstalled::Timeout),
            Err(unconfirmed) => Some(unconfirmed),
        },
        Err(uninstalled) => Some(uninstalled),
    };
    if let Some(uninstalled) = uninstalled {
        let why = chain(&uninstalled);
        log::info!("not installed: {why}");
        *refused = Some(why.clone());
        if !matches!(uninstalled, Uninstalled::Cancelled | Uninstalled::Timeout) {
            screen.linger(&Updater::Refused { why });
        }
    }
    screen.show(&Updater::Starting);
    slot.select().map_err(Error::Start)?;
    log::info!("starting the node");
    reset::restart()
}

/// Whether the slot holds a node to go back to: one that verifies and was not given up on.
fn has_node(slot: &Slot, found: Found) -> bool {
    found.installed.is_some()
        && !slot
            .given_up_on()
            .inspect_err(|error| log::warn!("taking the node as not given up on: {}", chain(error)))
            .is_ok_and(|given_up| given_up)
}

/// An update the card holds that may be installed, with the card it is on.
struct Offer {
    _card: Card,
    floor: Option<Version>,
    found: Found,
    install: Install,
}

/// The update on the card, if it may be installed.
fn offered(
    slot: &mut Slot,
    sdmmc: SDMMC0<'static>,
    regulator: LDO4<'static, Adjustable>,
    pins: card::Pins,
) -> Result<Offer, Uninstalled> {
    let floor = floor()?;
    let installed = slot.node().map_err(Uninstalled::Slot)?;
    let card = Card::mount(sdmmc, regulator, pins).map_err(Uninstalled::Card)?;
    let update = update::check(slot.size(), |offered| {
        may_install(offered, floor, installed)
    })?;
    log::info!("the card holds version {}", update.version);
    Ok(Offer {
        _card: card,
        floor,
        found: Found {
            installed,
            offered: update.version,
            sha256: update.signed.sha256(),
        },
        install: Install::from(update),
    })
}

/// The version floor, if any version has run on the board.
fn floor() -> Result<Option<Version>, Uninstalled> {
    let nvs = nvs::open_default().map_err(Uninstalled::Nvs)?;
    match EspNvs::new(nvs, NAMESPACE, false) {
        Ok(namespace) => floor::read(&namespace).map_err(Uninstalled::Floor),
        Err(error) if error.code() == ESP_ERR_NVS_NOT_FOUND => Ok(None),
        Err(error) => Err(Uninstalled::Namespace(error)),
    }
}

/// The panel and the touch controller, each if it came up: without them the updater goes on,
/// saying so on the console.
struct Screen {
    finger: Option<Finger>,
    frames: Frames,
    panel: Option<Panel>,
    shown: Option<Updater>,
    started: Instant,
}

struct Finger {
    controller: Controller,
    /// Reads failed since the last that did not.
    failed: u32,
}

impl Finger {
    /// The finger's read, or the last error once [`FAILED_READS`] reads in a row have failed.
    fn read(&mut self) -> Result<Read, touch::Error> {
        match self.controller.finger() {
            Err(error) => {
                self.failed += 1;
                if self.failed >= FAILED_READS {
                    return Err(error);
                }
                if self.failed == 1 {
                    log::warn!("a touch read failed: {}", chain(&error));
                }
                Ok(Read::Failed)
            }
            Ok(sample) => {
                if self.failed > 0 {
                    log::info!("touch reads work again after {} failed", self.failed);
                }
                self.failed = 0;
                Ok(Read::Sample(sample))
            }
        }
    }
}

impl Screen {
    fn new(devices: Result<(Panel, Option<Controller>), display::Error>) -> Self {
        let (panel, controller) = devices
            .inspect_err(|error| log::warn!("no screen: {}", chain(error)))
            .map_or((None, None), |(panel, controller)| {
                (Some(panel), controller)
            });
        Self {
            finger: controller.map(|controller| Finger {
                controller,
                failed: 0,
            }),
            frames: Frames::default(),
            panel,
            shown: None,
            started: Instant::now(),
        }
    }

    fn show(&mut self, updater: &Updater) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        let Some(update) = update_updater(self.shown.as_ref(), updater, &mut self.frames) else {
            return;
        };
        self.shown = Some(updater.clone());
        if let Err(error) = panel.show(update) {
            log::warn!("the screen stopped: {}", chain(&error));
            self.panel = None;
        }
    }

    /// Shows `updater` for [`SHOWN`], if there is a screen to show it on.
    fn linger(&mut self, updater: &Updater) {
        self.show(updater);
        if self.panel.is_some() {
            std::thread::sleep(SHOWN);
        }
    }

    /// Waits for Install or Cancel, for at most [`CONFIRM_WITHIN`] if there is a node to go back
    /// to (spec 04, The update, step 4). Takes the touch controller, as nothing after it is tapped.
    fn confirm(
        &mut self,
        found: Found,
        has_node: impl FnOnce() -> bool,
    ) -> Result<Choice, Uninstalled> {
        if self.panel.is_none() {
            return Err(Uninstalled::Unseen);
        }
        let Some(mut finger) = self.finger.take() else {
            return Err(Uninstalled::Untouchable);
        };
        let mut confirm = if has_node() {
            Confirm::limited(found, self.started.elapsed())
        } else {
            Confirm::unlimited(found)
        };
        let mut touch = Touch::Up;
        loop {
            self.show(&Updater::Confirm(confirm));
            if self.panel.is_none() {
                return Err(Uninstalled::Unseen);
            }
            std::thread::sleep(POLL);
            let read = finger.read().map_err(Uninstalled::Touch)?;
            (confirm, touch) = match confirm.read(touch, read, self.started.elapsed()) {
                ControlFlow::Break(choice) => return Ok(choice),
                ControlFlow::Continue(next) => next,
            };
        }
    }
}
