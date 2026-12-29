//! Spec 01, Boundaries & constraints and Failure modes: the touch controller, an FT6336 on I2C0.

use core::time::Duration;
use std::time::Instant;

use embedded_hal::i2c::I2c as _;
use emlit_ui::{HEIGHT, Point, WIDTH, chain};
use esp_idf_svc::hal::gpio::{Gpio7, Gpio8, Gpio29, Output, PinDriver};
use esp_idf_svc::sys::EspError;
use ft6x36::{Dimension, Ft6x36, TouchType};

use crate::i2c::{self, Bus, Device, I2C_TIMEOUT_MS};

/// The FT6336's address, then the GT911's two (spec 01, External evidence).
const ADDRESSES: [u8; 3] = [FT6336, 0x5D, 0x14];
const FT6336: u8 = 0x38;
const SCL_HZ: u32 = 400_000;
/// Reset pulse low time from Espressif's `esp_lcd_touch_ft5x06` (spec 01, External evidence).
const RESET: Duration = Duration::from_millis(10);
/// ft6x36 0.6.2 `init()` reads `ChipId..ReleaseCode` (src/lib.rs:438-454);
/// 10 ms returned zeros on the board, so wait 300 ms after releasing reset.
const STARTUP: Duration = Duration::from_millis(300);
#[expect(clippy::cast_possible_truncation, reason = "320 and 480")]
const SIZE: Dimension = Dimension(WIDTH as u16, HEIGHT as u16);

/// The touch controller's pins, as the board's schematic wires them (spec 01, External evidence).
pub struct Pins {
    pub reset: Gpio29<'static>,
    pub scl: Gpio8<'static>,
    pub sda: Gpio7<'static>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no FT6336 at {FT6336:#04x}; the addresses that answered, in hex: {answered:02x?}")]
    Absent { answered: Vec<u8> },
    #[error("attaching FT6336 at {FT6336:#04x} on I2C0")]
    Attach(#[source] EspError),
    #[error("driving the touch controller's reset line")]
    Drive(#[source] EspError),
    #[error("reading the FT6336's chip registers and keeping it in active mode")]
    Init(#[source] i2c::Error),
    #[error("reading where the finger is from the FT6336")]
    Read(#[source] i2c::Error),
    #[error("taking the touch controller's reset pin, GPIO 29")]
    Reset(#[source] EspError),
}

/// Touch reset line released; I2C0 probing must wait until [`STARTUP`] after `released_at`.
pub(crate) struct Resetting {
    pin: PinDriver<'static, Output>,
    released_at: Instant,
}

/// Out of reset while this lives: the board pulls the line low (spec 01, External evidence).
pub struct Controller {
    ft6336: Ft6x36<Device>,
    _reset: PinDriver<'static, Output>,
}

impl Controller {
    pub(crate) fn reset(reset_pin: Gpio29<'static>) -> Result<Resetting, Error> {
        let mut pin = PinDriver::output(reset_pin).map_err(Error::Reset)?;
        pin.set_low().map_err(Error::Drive)?;
        std::thread::sleep(RESET);
        pin.set_high().map_err(Error::Drive)?;
        Ok(Resetting {
            pin,
            released_at: Instant::now(),
        })
    }

    pub(crate) fn attach(bus: &Bus, resetting: Resetting) -> Result<Self, Error> {
        let remaining = STARTUP.saturating_sub(resetting.released_at.elapsed());
        if !remaining.is_zero() {
            std::thread::sleep(remaining);
        }
        // Probe with a 1-byte read rather than `i2c_master_probe`: ESP-IDF's probe leaves
        // stale read indices for the ISR (`i2c_master.c:768-770,1372-1387`).
        let answered: Vec<u8> = ADDRESSES
            .into_iter()
            .filter(
                |&address| match bus.add_device(address, SCL_HZ, I2C_TIMEOUT_MS) {
                    Err(error) => {
                        log::info!("{address:#04x} could not attach: {error}");
                        false
                    }
                    Ok(mut device) => device
                        .read(address, &mut [0])
                        .inspect(|()| log::info!("{address:#04x} answered"))
                        .inspect_err(|error| {
                            log::info!("{address:#04x} did not answer: {}", chain(error));
                        })
                        .is_ok(),
                },
            )
            .collect();
        if !answered.contains(&FT6336) {
            return Err(Error::Absent { answered });
        }
        let device = bus
            .add_device(FT6336, SCL_HZ, I2C_TIMEOUT_MS)
            .map_err(Error::Attach)?;
        let mut ft6336 = Ft6x36::new(device, SIZE);
        ft6336.init().map_err(Error::Init)?;
        if let Some(info) = ft6336.get_info() {
            log::info!("ft6336: {info:?}");
        }
        Ok(Self {
            ft6336,
            _reset: resetting.pin,
        })
    }

    /// `None` when no finger is down.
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
