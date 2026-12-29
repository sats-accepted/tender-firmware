//! Spec 01, Boundaries & constraints: the panel, an ST7796 on SPI2, and its backlight.

use emlit_ui::Update;
use esp_idf_svc::hal::delay::Delay;
use esp_idf_svc::hal::gpio::{
    Gpio20, Gpio21, Gpio23, Gpio26, Gpio27, Gpio28, GpioError, Output, PinDriver,
};
use esp_idf_svc::hal::spi::config::{Config, DriverConfig, MODE_3};
use esp_idf_svc::hal::spi::{Dma, SPI2, SpiDeviceDriver, SpiDriver};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::sys::EspError;
use mipidsi::interface::{SpiError, SpiInterface};
use mipidsi::models::ST7796;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation, Rotation};
use mipidsi::{Builder, Display, InitError};

use crate::dma::{self, DmaBuf};

/// The bytes the SPI driver moves per transfer, and mipidsi gathers pixels into: 64-byte-aligned
/// and within the P4's 32,767 B DMA limit (`spi_reg.h:495`).
const TRANSFER: usize = 16 * 1024;

type Spi = SpiDeviceDriver<'static, SpiDriver<'static>>;
type Pin = PinDriver<'static, Output>;
type PanelError = SpiError<esp_idf_svc::hal::spi::SpiError, GpioError>;

/// The panel's pins, as the board's schematic wires them (spec 01, External evidence).
pub struct Pins {
    pub backlight: Gpio28<'static>,
    pub cs: Gpio23<'static>,
    pub dc: Gpio26<'static>,
    pub mosi: Gpio20<'static>,
    pub reset: Gpio27<'static>,
    pub sclk: Gpio21<'static>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("taking the backlight's pin, GPIO 28")]
    Backlight(#[source] EspError),
    #[error("allocating the panel's SPI DMA buffer")]
    Buffer(#[source] dma::Error),
    #[error("taking the data/command pin, GPIO 26")]
    Dc(#[source] EspError),
    #[error("initialising the ST7796: {0:?}")]
    Init(InitError<PanelError, GpioError>),
    #[error("taking the panel's reset pin, GPIO 27")]
    Reset(#[source] EspError),
    #[error("sending a frame to the panel: {0:?}")]
    Send(PanelError),
    #[error("putting the panel to sleep: {0:?}")]
    Sleep(PanelError),
    #[error("starting SPI2 for the panel")]
    Spi(#[source] EspError),
    #[error("turning the backlight off")]
    TurnOff(#[source] EspError),
    #[error("turning the backlight on")]
    TurnOn(#[source] EspError),
    #[error("waking the panel: {0:?}")]
    Wake(PanelError),
}

/// Dark until its first frame is sent.
pub struct Panel {
    display: Display<SpiInterface<'static, Spi, Pin>, ST7796, Pin>,
    backlight: Pin,
    lit: bool,
}

impl Panel {
    /// Initialises the panel as Waveshare's BSP does (spec 01, External evidence), unlit.
    pub(crate) fn new(spi: SPI2<'static>, pins: Pins) -> Result<Self, Error> {
        let backlight = PinDriver::output(pins.backlight).map_err(Error::Backlight)?;
        let spi = SpiDeviceDriver::new_single(
            spi,
            pins.sclk,
            pins.mosi,
            Option::<esp_idf_svc::hal::gpio::AnyIOPin>::None,
            Some(pins.cs),
            &DriverConfig::new().dma(Dma::Auto(TRANSFER)),
            &Config::new()
                .baudrate(80.MHz().into())
                .data_mode(MODE_3)
                .polling(false)
                .write_only(true),
        )
        .map_err(Error::Spi)?;
        let dc = PinDriver::output(pins.dc).map_err(Error::Dc)?;
        let reset = PinDriver::output(pins.reset).map_err(Error::Reset)?;
        let buffer = DmaBuf::zeroed(TRANSFER).map_err(Error::Buffer)?.leak();
        let display = Builder::new(ST7796, SpiInterface::new(spi, dc, buffer))
            .reset_pin(reset)
            .color_order(ColorOrder::Bgr)
            .invert_colors(ColorInversion::Inverted)
            .orientation(Orientation {
                rotation: Rotation::Deg0,
                mirrored: true,
            })
            .init(&mut Delay::new_default())
            .map_err(Error::Init)?;
        Ok(Self {
            display,
            backlight,
            lit: false,
        })
    }

    /// Lights the backlight after the first update, which must be whole.
    pub fn show(&mut self, update: Update<'_>) -> Result<(), Error> {
        let region = update.region();
        self.display
            .set_pixels(
                region.left(),
                region.top(),
                region.right(),
                region.bottom(),
                update.pixels(),
            )
            .map_err(Error::Send)?;
        if !self.lit {
            self.backlight.set_high().map_err(Error::TurnOn)?;
            self.lit = true;
        }
        Ok(())
    }

    /// Turns the backlight off, then puts the panel to sleep.
    pub fn sleep(&mut self) -> Result<(), Error> {
        if !self.display.is_sleeping() {
            self.backlight.set_low().map_err(Error::TurnOff)?;
            self.lit = false;
            self.display
                .sleep(&mut Delay::new_default())
                .map_err(Error::Sleep)?;
        }
        Ok(())
    }

    /// Wakes the panel, still dark: the next [`Self::show`], which must be whole, lights it.
    pub fn wake(&mut self) -> Result<(), Error> {
        if self.display.is_sleeping() {
            self.display
                .wake(&mut Delay::new_default())
                .map_err(Error::Wake)?;
        }
        Ok(())
    }
}
