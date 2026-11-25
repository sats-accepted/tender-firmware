//! Spec 01, Failure Modes: which touch controller answers on the board's I2C bus, FT6336 or
//! GT911.

use core::time::Duration;

use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::gpio::{Gpio7, Gpio8, Gpio29, PinDriver};
use esp_idf_svc::hal::i2c::{I2C0, I2cConfig, I2cDriver};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::sys::EspError;

/// The FT6336's address, then the GT911's two.
pub const ADDRESSES: [u8; 3] = [0x38, 0x5D, 0x14];
/// Reset held, then the wait before the first read, as Espressif's `esp_lcd_touch_ft5x06` times
/// them.
const RESET: Duration = Duration::from_millis(10);
const STARTUP: Duration = Duration::from_millis(10);
const TIMEOUT: Duration = Duration::from_millis(10);

/// An address, and whether it acknowledged a read.
pub type Reply = (u8, Result<(), EspError>);

/// The board's touch pins, as the schematic wires them.
pub struct Pins {
    pub reset: Gpio29<'static>,
    pub scl: Gpio8<'static>,
    pub sda: Gpio7<'static>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("driving the touch controller's reset line")]
    Drive(#[source] EspError),
    #[error("starting I2C0 on GPIO 7 and 8")]
    I2c(#[source] EspError),
    #[error("taking the touch controller's reset pin, GPIO 29")]
    Reset(#[source] EspError),
}

/// Resets the touch controller and reads one byte from each of [`ADDRESSES`]: `Ok` where the
/// address acknowledged, ESP-IDF's error where it did not. The controller goes back into reset
/// when the probe returns, as the board pulls its reset line low.
///
/// # Errors
/// When the bus or the reset pin cannot be taken or driven.
pub fn probe(i2c: I2C0<'static>, pins: Pins) -> Result<[Reply; 3], Error> {
    let mut reset = PinDriver::output(pins.reset).map_err(Error::Reset)?;
    reset.set_low().map_err(Error::Drive)?;
    std::thread::sleep(RESET);
    reset.set_high().map_err(Error::Drive)?;
    std::thread::sleep(STARTUP);
    let mut bus = I2cDriver::new(
        i2c,
        pins.sda,
        pins.scl,
        &I2cConfig::new().baudrate(400.kHz().into()),
    )
    .map_err(Error::I2c)?;
    let timeout = TickType::from(TIMEOUT).ticks();
    Ok(ADDRESSES.map(|address| (address, bus.read(address, &mut [0], timeout))))
}
