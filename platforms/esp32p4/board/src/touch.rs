//! Spec 01, Boundaries & constraints and Failure modes: the touch controller, an FT6336 on I2C0.

use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::time::Instant;

use embedded_hal::i2c::I2c as _;
use esp_idf_svc::hal::gpio::{
    Gpio7, Gpio8, Gpio29, Gpio50, Input, InterruptType, Output, PinDriver, Pull,
};
use esp_idf_svc::sys::EspError;
use ft6x36::{Dimension, Ft6x36, TouchType};
use tender_fw_ui::{HEIGHT, Point, WIDTH, chain};

use crate::i2c::{self, Bus, Device, I2C_TIMEOUT_MS};

/// The FT6336's address, then the GT911's two (spec 01, External evidence).
const ADDRESSES: [u8; 3] = [FT6336, 0x5D, 0x14];
const FT6336: u8 = 0x38;
/// FT6336 `G_MODE` register (`0xA4`, spec 01, External evidence).
const G_MODE: u8 = 0xA4;
/// Active-low interrupt trigger pulse mode for [`G_MODE`].
const G_MODE_TRIGGER: u8 = 0x01;
const SCL_HZ: u32 = 400_000;
/// Reset pulse low time from Espressif's `esp_lcd_touch_ft5x06` (spec 01, External evidence).
const RESET: Duration = Duration::from_millis(10);
/// ft6x36 0.6.2 `init()` reads `ChipId..ReleaseCode` (src/lib.rs:438-454);
/// 10 ms returned zeros on the board, so wait 300 ms after releasing reset.
const STARTUP: Duration = Duration::from_millis(300);
#[expect(clippy::cast_possible_truncation, reason = "320 and 480")]
const SIZE: Dimension = Dimension(WIDTH as u16, HEIGHT as u16);

static TOUCH_IRQ: AtomicBool = AtomicBool::new(false);

/// The touch controller's pins, as the board's schematic wires them (spec 01, External evidence).
pub struct Pins {
    pub int: Gpio50<'static>,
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

/// Falling-edge wake interrupt on FT6336's GPIO 50 `INT` line (external 4.7 kΩ pull-up).
struct TouchIrq {
    pin: PinDriver<'static, Input>,
}

impl TouchIrq {
    fn new(int_pin: Gpio50<'static>) -> Result<Self, EspError> {
        let mut pin = PinDriver::input(int_pin, Pull::Floating)?;
        pin.set_interrupt_type(InterruptType::NegEdge)?;
        // SAFETY: closure captures nothing and only stores to a static lock-free AtomicBool;
        // `esp-idf-hal` disables the GPIO interrupt on fire and removes the handler on Drop.
        #[expect(
            unsafe_code,
            reason = "PinDriver::subscribe requires unsafe for ISR context"
        )]
        unsafe {
            pin.subscribe(|| {
                TOUCH_IRQ.store(true, Ordering::Release);
            })?;
        }
        Ok(Self { pin })
    }
}

/// Out of reset while this lives: the board pulls the line low (spec 01, External evidence).
pub struct Controller {
    ft6336: Ft6x36<Device>,
    irq: Option<TouchIrq>,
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

    pub(crate) fn attach(
        bus: &Bus,
        resetting: Resetting,
        int_pin: Gpio50<'static>,
    ) -> Result<Self, Error> {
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
        let mut device = bus
            .add_device(FT6336, SCL_HZ, I2C_TIMEOUT_MS)
            .map_err(Error::Attach)?;
        configure_g_mode(&mut device);
        let mut ft6336 = Ft6x36::new(device, SIZE);
        ft6336.init().map_err(Error::Init)?;
        if let Some(info) = ft6336.get_info() {
            log::info!("ft6336: {info:?}");
        }
        let irq = match TouchIrq::new(int_pin) {
            Ok(irq) => Some(irq),
            Err(error) => {
                log::warn!("touch GPIO 50 interrupt unavailable, falling back to polling: {error}");
                None
            }
        };
        Ok(Self {
            ft6336,
            irq,
            _reset: resetting.pin,
        })
    }

    /// Returns `false` if GPIO 50 interrupt setup or arming failed.
    pub fn arm_sleep_irq(&mut self) -> bool {
        let Some(irq) = &mut self.irq else {
            return false;
        };
        TOUCH_IRQ.store(false, Ordering::Release);
        match irq.pin.enable_interrupt() {
            Ok(()) => true,
            Err(error) => {
                log::warn!("arming touch GPIO 50 interrupt failed: {error}");
                false
            }
        }
    }

    pub fn disarm_sleep_irq(&mut self) {
        if let Some(irq) = &mut self.irq
            && let Err(error) = irq.pin.disable_interrupt()
        {
            log::warn!("disarming touch GPIO 50 interrupt failed: {error}");
        }
        TOUCH_IRQ.store(false, Ordering::Release);
    }

    #[must_use]
    pub fn take_sleep_irq(&self) -> bool {
        TOUCH_IRQ.swap(false, Ordering::AcqRel)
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

fn configure_g_mode(device: &mut Device) {
    if let Err(error) = device.write(FT6336, &[G_MODE, G_MODE_TRIGGER]) {
        log::warn!("writing FT6336 G_MODE failed: {}", chain(&error));
        return;
    }
    let mut readback = [0u8; 1];
    match device.write_read(FT6336, &[G_MODE], &mut readback) {
        Ok(()) if readback[0] == G_MODE_TRIGGER => {
            log::info!("ft6336: G_MODE={:#04x}", readback[0]);
        }
        Ok(()) => {
            log::warn!(
                "ft6336: G_MODE readback {:#04x}, expected {G_MODE_TRIGGER:#04x}",
                readback[0]
            );
        }
        Err(error) => log::warn!("reading back FT6336 G_MODE failed: {}", chain(&error)),
    }
}
