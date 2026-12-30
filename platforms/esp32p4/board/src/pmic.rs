//! Spec 01, Boundaries & constraints and Failure modes: the AXP2101 power chip on I2C0, only read.

use embedded_hal::i2c::I2c as _;
use tender_fw_ui::{Axp2101Regs, PowerReading, chain};

use crate::i2c::{self, Bus, Device, I2C_TIMEOUT_MS};

const ADDRESS: u8 = 0x34;
const SCL_HZ: u32 = 100_000;

const STATUS1: u8 = 0x00;
const STATUS2: u8 = 0x01;
const IC_TYPE: u8 = 0x03;
const GAUGE_CTRL: u8 = 0x18;
const BAT_DETECT: u8 = 0x68;
const BAT_PERCENT: u8 = 0xA4;
/// Bits of [`IC_TYPE`] that name the chip, and their value for an AXP2101 (spec 01, External
/// evidence).
const ID_MASK: u8 = 0xCF;
const ID: u8 = 0x4A;

/// Only ever reads: this chip supplies the board's 3.3 V rail, so a wrong write can cut its power.
pub struct Pmic {
    device: Device,
}

impl Pmic {
    /// `None`, after a warning, if no AXP2101 answers.
    #[must_use]
    #[inline(never)]
    pub fn attach(bus: &Bus) -> Option<Self> {
        let device = bus
            .add_device(ADDRESS, SCL_HZ, I2C_TIMEOUT_MS)
            .inspect_err(|error| {
                log::warn!("no battery reading: attaching {ADDRESS:#04x} on I2C0: {error}");
            })
            .ok()?;
        let mut pmic = Self { device };
        let id = pmic.logged(IC_TYPE)?;
        if id & ID_MASK != ID {
            log::warn!("no battery reading: {ADDRESS:#04x} has chip id {id:#04x}, not an AXP2101");
            return None;
        }
        for register in [STATUS1, STATUS2, GAUGE_CTRL, BAT_DETECT, BAT_PERCENT] {
            pmic.logged(register)?;
        }
        Some(pmic)
    }

    /// Stops at the first read that fails, so a dead bus costs one timeout.
    pub fn read(&mut self) -> Result<PowerReading, i2c::Error> {
        Ok(PowerReading::from_axp2101(Axp2101Regs {
            status1: self.register(STATUS1)?,
            status2: self.register(STATUS2)?,
            gauge_ctrl: self.register(GAUGE_CTRL)?,
            percent_raw: self.register(BAT_PERCENT)?,
        }))
    }

    fn register(&mut self, register: u8) -> Result<u8, i2c::Error> {
        let mut value = [0];
        self.device.write_read(ADDRESS, &[register], &mut value)?;
        Ok(value[0])
    }

    fn logged(&mut self, register: u8) -> Option<u8> {
        self.register(register)
            .inspect(|value| log::info!("axp2101: {register:#04x}={value:#04x}"))
            .inspect_err(|error| {
                log::warn!(
                    "no battery reading: AXP2101 register {register:#04x}: {}",
                    chain(error)
                );
            })
            .ok()
    }
}
