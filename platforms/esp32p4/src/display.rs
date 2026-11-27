//! Spec 01, Boundaries: the panel, an ST7796 on SPI2, and its backlight.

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

/// The bytes the SPI driver moves per transfer, and mipidsi gathers pixels into.
const TRANSFER: usize = 4092;

type Spi = SpiDeviceDriver<'static, SpiDriver<'static>>;
type Pin = PinDriver<'static, Output>;
type PanelError = SpiError<esp_idf_svc::hal::spi::SpiError, GpioError>;

/// The board's panel pins, as the schematic wires them.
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
    #[error("taking the data/command pin, GPIO 26")]
    Dc(#[source] EspError),
    #[error("initialising the ST7796: {0:?}")]
    Init(InitError<PanelError, GpioError>),
    #[error("taking the panel's reset pin, GPIO 27")]
    Reset(#[source] EspError),
    #[error("sending a frame to the panel: {0:?}")]
    Send(PanelError),
    #[error("starting SPI2 for the panel")]
    Spi(#[source] EspError),
    #[error("turning the backlight on")]
    TurnOn(#[source] EspError),
}

/// The panel, dark until the first frame has been sent.
pub struct Panel {
    display: Display<SpiInterface<'static, Spi, Pin>, ST7796, Pin>,
    backlight: Pin,
    lit: bool,
}

impl Panel {
    /// Resets and initialises the panel in the orientation, colour order and inversion
    /// Waveshare's BSP sets, leaving the backlight off.
    ///
    /// # Errors
    /// When a pin or SPI2 cannot be taken, or the panel's initialisation fails.
    pub fn new(spi: SPI2<'static>, pins: Pins) -> Result<Self, Error> {
        let backlight = PinDriver::output(pins.backlight).map_err(Error::Backlight)?;
        let spi = SpiDeviceDriver::new_single(
            spi,
            pins.sclk,
            pins.mosi,
            Option::<esp_idf_svc::hal::gpio::AnyIOPin>::None,
            Some(pins.cs),
            &DriverConfig::new().dma(Dma::Auto(TRANSFER)),
            &Config::new().baudrate(80.MHz().into()).data_mode(MODE_3),
        )
        .map_err(Error::Spi)?;
        let dc = PinDriver::output(pins.dc).map_err(Error::Dc)?;
        let reset = PinDriver::output(pins.reset).map_err(Error::Reset)?;
        // Lives as long as the panel, which lives as long as the firmware.
        let buffer = Box::leak(vec![0; TRANSFER].into_boxed_slice());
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

    /// Sends `update`, then turns the backlight on if it is not yet. The first update must be
    /// whole, as the panel's power-on contents are not known.
    ///
    /// # Errors
    /// When the transfer or the backlight's pin fails.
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
}
