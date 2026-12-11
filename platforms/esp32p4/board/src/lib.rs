//! Specs 00, 01 and 04: the board's screen and memory, linked by every image, so nothing here may
//! read the build's secrets.

pub mod description;
pub mod display;
pub mod floor;
pub mod nvs;
pub mod psram;
pub mod touch;

use emlit_ui::chain;
use esp_idf_svc::hal::gpio::Pins;
use esp_idf_svc::hal::i2c::I2C0;
use esp_idf_svc::hal::spi::SPI2;

use display::Panel;
use touch::Controller;

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;

pub fn devices(
    spi: SPI2<'static>,
    i2c: I2C0<'static>,
    pins: Pins,
) -> Result<(Panel, Option<Controller>), display::Error> {
    let touch = touch::Pins {
        reset: pins.gpio29,
        scl: pins.gpio8,
        sda: pins.gpio7,
    };
    let controller = Controller::new(i2c, touch)
        .inspect_err(|error| log::warn!("no taps: {}", chain(error)))
        .ok();
    let panel = Panel::new(
        spi,
        display::Pins {
            backlight: pins.gpio28,
            cs: pins.gpio23,
            dc: pins.gpio26,
            mosi: pins.gpio20,
            reset: pins.gpio27,
            sclk: pins.gpio21,
        },
    )?;
    Ok((panel, controller))
}
