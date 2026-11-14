//! The firmware: the shell that owns the board's peripherals.

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::EspError;
use esp_idf_svc::wifi::{BlockingWifi, ClientConfiguration, Configuration, EspWifi};

/// A step of bringing the board up that ESP-IDF refused.
#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("taking the system event loop")]
    EventLoop(#[source] EspError),
    #[error("taking the default NVS partition")]
    Nvs(#[source] EspError),
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("configuring Wi-Fi as a station")]
    WifiConfigure(#[source] EspError),
    #[error("creating the Wi-Fi driver")]
    WifiDriver(#[source] EspError),
    #[error("subscribing to Wi-Fi events")]
    WifiEvents(#[source] EspError),
    #[error("scanning for access points")]
    WifiScan(#[source] EspError),
    #[error("starting Wi-Fi")]
    WifiStart(#[source] EspError),
}

fn main() -> Result<(), Error> {
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {}", env!("CARGO_PKG_VERSION"));

    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let sys_loop = EspSystemEventLoop::take().map_err(Error::EventLoop)?;
    let nvs = EspDefaultNvsPartition::take().map_err(Error::Nvs)?;
    let driver =
        EspWifi::new(peripherals.modem, sys_loop.clone(), Some(nvs)).map_err(Error::WifiDriver)?;
    let mut wifi = BlockingWifi::wrap(driver, sys_loop).map_err(Error::WifiEvents)?;

    wifi.set_configuration(&Configuration::Client(ClientConfiguration::default()))
        .map_err(Error::WifiConfigure)?;
    wifi.start().map_err(Error::WifiStart)?;
    wifi.scan().map_err(Error::WifiScan)?.iter().for_each(|ap| {
        log::info!(
            "{} {} dBm, channel {}",
            ap.ssid,
            ap.signal_strength,
            ap.channel
        );
    });
    Ok(())
}
