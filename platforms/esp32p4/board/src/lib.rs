//! Specs 00, 01 and 04: the board's screen, card and memory, linked by every image, so nothing
//! here may read the build's secrets.

pub mod card;
pub mod description;
pub mod display;
pub mod dma;
pub mod floor;
pub mod i2c;
pub mod nvs;
pub mod partition;
pub mod pmic;
pub mod psram;
pub mod security;
pub mod touch;

use esp_idf_svc::hal::gpio;
use esp_idf_svc::hal::i2c::I2C0;
use esp_idf_svc::hal::spi::SPI2;
use tender_fw_ui::chain;

use display::Panel;
use touch::Controller;

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;

/// The pins of what is wired to the board.
pub struct Pins {
    pub card: card::Pins,
    pub display: display::Pins,
    pub touch: touch::Pins,
}

impl From<gpio::Pins> for Pins {
    fn from(pins: gpio::Pins) -> Self {
        Self {
            card: card::Pins {
                clk: pins.gpio43,
                cmd: pins.gpio44,
                d0: pins.gpio39,
                d1: pins.gpio40,
                d2: pins.gpio41,
                d3: pins.gpio42,
            },
            display: display::Pins {
                backlight: pins.gpio28,
                cs: pins.gpio23,
                dc: pins.gpio26,
                mosi: pins.gpio20,
                reset: pins.gpio27,
                sclk: pins.gpio21,
            },
            touch: touch::Pins {
                int: pins.gpio50,
                reset: pins.gpio29,
                scl: pins.gpio8,
                sda: pins.gpio7,
            },
        }
    }
}

pub fn devices(
    spi: SPI2<'static>,
    i2c: I2C0<'static>,
    display: display::Pins,
    touch: touch::Pins,
) -> Result<(Panel, Option<Controller>), display::Error> {
    let (panel, controller, _bus) = devices_with_bus(spi, i2c, display, touch)?;
    Ok((panel, controller))
}

pub fn devices_with_bus(
    spi: SPI2<'static>,
    i2c: I2C0<'static>,
    display: display::Pins,
    touch: touch::Pins,
) -> Result<(Panel, Option<Controller>, Option<i2c::Bus>), display::Error> {
    let bus = i2c::Bus::new(i2c, touch.sda, touch.scl)
        .inspect_err(|error| log::warn!("no I2C0 bus: {error}"))
        .ok();
    // Moving this reset below Panel::new adds 300 ms to boot (spec 01, Boundaries & constraints).
    let resetting = bus.as_ref().and_then(|_| {
        Controller::reset(touch.reset)
            .inspect_err(|error| log::warn!("no taps: {}", chain(error)))
            .ok()
    });
    let panel = Panel::new(spi, display)?;
    let controller = bus.as_ref().zip(resetting).and_then(|(bus, resetting)| {
        Controller::attach(bus, resetting, touch.int)
            .inspect_err(|error| log::warn!("no taps: {}", chain(error)))
            .ok()
    });
    Ok((panel, controller, bus))
}
