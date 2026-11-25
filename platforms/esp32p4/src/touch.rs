//! Spec 01, Boundaries and Failure Modes: the touch controller, an FT6336 on I2C0, polled for
//! where the finger is. Logs which of the FT6336's and GT911's addresses answer.

use core::time::Duration;

use emlit_ui::{HEIGHT, Point, WIDTH};
use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::gpio::{Gpio7, Gpio8, Gpio29, Output, PinDriver};
use esp_idf_svc::hal::i2c::{I2C0, I2cConfig, I2cDriver, I2cError};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::sys::EspError;
use ft6x36::{Dimension, Ft6x36, TouchType};

/// The FT6336's address, then the GT911's two.
const ADDRESSES: [u8; 3] = [FT6336, 0x5D, 0x14];
const FT6336: u8 = 0x38;
/// Reset held, then the wait before the first read, as Espressif's `esp_lcd_touch_ft5x06` times
/// them.
const RESET: Duration = Duration::from_millis(10);
const STARTUP: Duration = Duration::from_millis(10);
const TIMEOUT: Duration = Duration::from_millis(10);
#[expect(clippy::cast_possible_truncation, reason = "320 and 480")]
const SIZE: Dimension = Dimension(WIDTH as u16, HEIGHT as u16);

/// The board's touch pins, as the schematic wires them.
pub struct Pins {
    pub reset: Gpio29<'static>,
    pub scl: Gpio8<'static>,
    pub sda: Gpio7<'static>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no FT6336 at {FT6336:#04x}; the addresses that answered, in hex: {answered:02x?}")]
    Absent { answered: Vec<u8> },
    #[error("driving the touch controller's reset line")]
    Drive(#[source] EspError),
    #[error("starting I2C0 on GPIO 7 and 8")]
    I2c(#[source] EspError),
    #[error("reading the FT6336's chip registers and keeping it in active mode")]
    Init(#[source] I2cError),
    #[error("reading where the finger is from the FT6336")]
    Read(#[source] I2cError),
    #[error("taking the touch controller's reset pin, GPIO 29")]
    Reset(#[source] EspError),
}

/// The FT6336, out of reset for as long as this lives, as the board pulls its reset line low.
pub struct Controller {
    ft6336: Ft6x36<I2cDriver<'static>>,
    _reset: PinDriver<'static, Output>,
}

impl Controller {
    /// Resets the touch controller, reads one byte from each of [`ADDRESSES`] and logs which
    /// answered, then sets up the FT6336, in the panel's coordinates.
    ///
    /// # Errors
    /// When the bus or the reset pin cannot be taken or driven, or the FT6336 does not answer.
    pub fn new(i2c: I2C0<'static>, pins: Pins) -> Result<Self, Error> {
        let mut reset = PinDriver::output(pins.reset).map_err(Error::Reset)?;
        reset.set_low().map_err(Error::Drive)?;
        std::thread::sleep(RESET);
        reset.set_high().map_err(Error::Drive)?;
        std::thread::sleep(STARTUP);
        let mut bus = I2cDriver::new(
            i2c,
            pins.sda,
            pins.scl,
            &I2cConfig::new()
                .baudrate(400.kHz().into())
                .timeout(TIMEOUT.into()),
        )
        .map_err(Error::I2c)?;
        let timeout = TickType::from(TIMEOUT).ticks();
        let answered: Vec<u8> = ADDRESSES
            .into_iter()
            .filter(|&address| {
                bus.read(address, &mut [0], timeout)
                    .inspect(|()| log::info!("{address:#04x} answered"))
                    .inspect_err(|error| log::info!("{address:#04x} did not answer: {error}"))
                    .is_ok()
            })
            .collect();
        if !answered.contains(&FT6336) {
            return Err(Error::Absent { answered });
        }
        let mut ft6336 = Ft6x36::new(bus, SIZE);
        ft6336.init().map_err(Error::Init)?;
        Ok(Self {
            ft6336,
            _reset: reset,
        })
    }

    /// Where the finger is, or `None` when the controller reports none down.
    ///
    /// # Errors
    /// When the read fails.
    pub fn finger(&mut self) -> Result<Option<Point>, Error> {
        let event = self.ft6336.get_touch_event().map_err(Error::Read)?;
        Ok(event.p1.and_then(|point| match point.touch_type {
            TouchType::Contact | TouchType::Press => {
                Some(Point::new(point.x.into(), point.y.into()))
            }
            TouchType::Invalid | TouchType::Release => None,
        }))
    }
}
