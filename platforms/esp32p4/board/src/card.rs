//! Spec 04, Boundaries & constraints: the microSD card, on SDMMC slot 0.

use esp_idf_svc::fs::fatfs::Fatfs;
use esp_idf_svc::hal::gpio::{AnyIOPin, Gpio39, Gpio40, Gpio41, Gpio42, Gpio43, Gpio44};
use esp_idf_svc::hal::ldo::{Adjustable, LDO4, LdoChannel, LdoChannelConfig};
use esp_idf_svc::hal::sd::mmc::{self, SDMMC0, SdMmcHostDriver};
use esp_idf_svc::hal::sd::{SdCardConfiguration, SdCardDriver};
use esp_idf_svc::io::vfs::MountedFatfs;
use esp_idf_svc::sys::EspError;

/// Where the card's files are.
pub const ROOT: &str = "/card";

/// LDO channel 4's voltage for the card's lines, in mV (spec 04, External evidence).
const VOLTAGE: i32 = 3_300;
/// High speed, as the board's factory firmware runs the card (spec 04, External evidence).
const SPEED_KHZ: u32 = 40_000;
const OPEN_FILES: usize = 1;

/// The card's pins, as the board's schematic wires them (spec 04, External evidence).
pub struct Pins {
    pub clk: Gpio43<'static>,
    pub cmd: Gpio44<'static>,
    pub d0: Gpio39<'static>,
    pub d1: Gpio40<'static>,
    pub d2: Gpio41<'static>,
    pub d3: Gpio42<'static>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("starting the card, if there is one")]
    Card(#[source] EspError),
    #[error("mounting the card's volume")]
    Mount(#[source] EspError),
    #[error("powering the card's lines from LDO channel 4")]
    Power(#[source] EspError),
    #[error("starting SDMMC slot 0 for the card")]
    Slot(#[source] EspError),
}

type Driver = SdCardDriver<SdMmcHostDriver<'static>>;

/// The card's volume, mounted at [`ROOT`] for as long as this lives. Dropping it stops the whole
/// SDMMC host, ESP-Hosted's slot too (spec 04, External evidence), and unpowers the card's lines.
pub struct Card {
    _volume: MountedFatfs<Fatfs<Driver>>,
    /// Dropped after the volume, so the card has power until it is unmounted.
    _power: LdoChannel<'static, Adjustable>,
}

impl Card {
    /// A card with no volume FAT can read mounts, and fails as its first file is opened.
    pub fn mount(
        slot: SDMMC0<'static>,
        regulator: LDO4<'static, Adjustable>,
        pins: Pins,
    ) -> Result<Self, Error> {
        let power =
            LdoChannel::new(regulator, &LdoChannelConfig::new(VOLTAGE)).map_err(Error::Power)?;
        let host = SdMmcHostDriver::new_4bits(
            slot,
            pins.cmd,
            pins.clk,
            pins.d0,
            pins.d1,
            pins.d2,
            pins.d3,
            Option::<AnyIOPin>::None,
            Option::<AnyIOPin>::None,
            &mmc::config::Configuration::new(),
        )
        .map_err(Error::Slot)?;
        let mut configuration = SdCardConfiguration::new();
        configuration.speed_khz = SPEED_KHZ;
        let driver = SdCardDriver::new_mmc(host, &configuration).map_err(Error::Card)?;
        let volume = Fatfs::new_sdcard(0, driver).map_err(Error::Mount)?;
        let volume = MountedFatfs::mount(volume, ROOT, OPEN_FILES).map_err(Error::Mount)?;
        Ok(Self {
            _volume: volume,
            _power: power,
        })
    }
}
