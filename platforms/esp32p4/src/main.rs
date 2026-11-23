//! The firmware: the shell that owns the board's peripherals.

mod entropy;
mod heap;
mod node;
mod psram;

use core::time::Duration;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::{EspSntp, SyncStatus};
use esp_idf_svc::sys::EspError;
use esp_idf_svc::wifi::{BlockingWifi, ClientConfiguration, Configuration, EspWifi, WifiEvent};

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;

/// The stack of the thread that calls into ldk-node, which needs about 100 KB of it.
const NODE_STACK: usize = 160 * 1024;

/// How often the link is checked, and rejoined if down.
const LINK_CHECK: Duration = Duration::from_secs(10);

/// How long SNTP's first sync may take before startup gives up.
const CLOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// The network to join, compiled in from the build environment.
struct Credentials {
    ssid: &'static str,
    password: &'static str,
}

const CREDENTIALS: Option<Credentials> = match (
    option_env!("EMLIT_WIFI_SSID"),
    option_env!("EMLIT_WIFI_PASSWORD"),
) {
    // An empty value in .env.local is unset, not an open network.
    (Some(ssid), Some(password)) if !ssid.is_empty() && !password.is_empty() => {
        Some(Credentials { ssid, password })
    }
    _ => None,
};

/// A step of bringing the board up that failed.
#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(
        "the clock was not set within {waited:?}: the node needs a start time unique to this run"
    )]
    ClockUnset { waited: Duration },
    #[error("taking the system event loop")]
    EventLoop(#[source] EspError),
    #[error("reading the station's IP address")]
    IpInfo(#[source] EspError),
    #[error("EMLIT_WIFI_SSID and EMLIT_WIFI_PASSWORD were not both set, non-empty, at build time")]
    NoCredentials,
    #[error("running the node")]
    Node(#[source] node::Error),
    #[error("taking the default NVS partition")]
    Nvs(#[source] EspError),
    #[error("the Wi-Fi password is longer than ESP-IDF's 64 bytes")]
    PasswordTooLong,
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("reading the node's provisioning from the build")]
    Provision(#[source] node::ProvisionError),
    #[error("starting SNTP")]
    Sntp(#[source] EspError),
    #[error("starting the node's thread")]
    Spawn(#[source] std::io::Error),
    #[error("the SSID is {len} bytes, longer than ESP-IDF's 32")]
    SsidTooLong { len: usize },
    #[error("putting new threads' stacks in PSRAM")]
    StackConfig(#[source] EspError),
    #[error("setting RUST_MIN_STACK, the size of threads spawned without one")]
    StackDefault(#[source] std::io::Error),
    #[error("configuring Wi-Fi as a station")]
    WifiConfigure(#[source] EspError),
    #[error("joining the network")]
    WifiConnect(#[source] EspError),
    #[error("creating the Wi-Fi driver")]
    WifiDriver(#[source] EspError),
    #[error("subscribing to Wi-Fi events")]
    WifiEvents(#[source] EspError),
    #[error("waiting for an address from DHCP")]
    WifiNetif(#[source] EspError),
    #[error("subscribing to Wi-Fi disconnect reasons")]
    WifiReasons(#[source] EspError),
    #[error("starting Wi-Fi")]
    WifiStart(#[source] EspError),
}

/// Waits for SNTP's first sync: the clock starts at 1970, and the node keys its randomness with it.
fn wait_for_clock(sntp: &EspSntp) -> Result<(), Error> {
    let start = Instant::now();
    while !matches!(sntp.get_sync_status(), SyncStatus::Completed) {
        if start.elapsed() >= CLOCK_TIMEOUT {
            return Err(Error::ClockUnset {
                waited: CLOCK_TIMEOUT,
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

impl TryFrom<&Credentials> for ClientConfiguration {
    type Error = Error;

    fn try_from(credentials: &Credentials) -> Result<Self, Self::Error> {
        Ok(ClientConfiguration {
            ssid: credentials
                .ssid
                .try_into()
                .map_err(|_| Error::SsidTooLong {
                    len: credentials.ssid.len(),
                })?,
            password: credentials
                .password
                .try_into()
                .map_err(|_| Error::PasswordTooLong)?,
            ..ClientConfiguration::default()
        })
    }
}

fn main() -> Result<core::convert::Infallible, Error> {
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    psram::size_unsized_threads().map_err(Error::StackDefault)?;
    entropy::enable();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {}", env!("CARGO_PKG_VERSION"));
    heap::log();

    let credentials = CREDENTIALS.as_ref().ok_or(Error::NoCredentials)?;
    let provision = node::Provision::from_build().map_err(Error::Provision)?;
    // Debug form shows what .env.local parsing left of the SSID; the password stays out.
    log::info!("joining {:?}", credentials.ssid);
    let station = ClientConfiguration::try_from(credentials)?;
    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let sys_loop = EspSystemEventLoop::take().map_err(Error::EventLoop)?;
    let nvs = EspDefaultNvsPartition::take().map_err(Error::Nvs)?;
    let driver =
        EspWifi::new(peripherals.modem, sys_loop.clone(), Some(nvs)).map_err(Error::WifiDriver)?;
    // A failed join surfaces as a bare timeout; only this event carries ESP-IDF's reason.
    let _reasons = sys_loop
        .subscribe::<WifiEvent, _>(|event| {
            if let WifiEvent::StaDisconnected(disconnected) = event {
                log::warn!("disconnected, wifi_err_reason_t {}", disconnected.reason());
            }
        })
        .map_err(Error::WifiReasons)?;
    let mut wifi = BlockingWifi::wrap(driver, sys_loop).map_err(Error::WifiEvents)?;

    wifi.set_configuration(&Configuration::Client(station))
        .map_err(Error::WifiConfigure)?;
    wifi.start().map_err(Error::WifiStart)?;
    wifi.connect().map_err(Error::WifiConnect)?;
    wifi.wait_netif_up().map_err(Error::WifiNetif)?;
    let ip = wifi
        .wifi()
        .sta_netif()
        .get_ip_info()
        .map_err(Error::IpInfo)?;
    log::info!("joined, address {}", ip.ip);
    // Diagnostics: a failed read is logged, never fatal.
    match wifi.wifi().get_ap_info() {
        Ok(ap) => log::info!(
            "link: channel {}, {} dBm, {:?}, {:?}",
            ap.channel,
            ap.signal_strength,
            ap.protocols,
            ap.auth_method
        ),
        Err(error) => log::warn!("reading the access point's details: {error}"),
    }

    let sntp = EspSntp::new_default().map_err(Error::Sntp)?;
    wait_for_clock(&sntp)?;
    log::info!(
        "clock set, unix time {}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    );

    psram::spawn_threads_in_psram(c"node").map_err(Error::StackConfig)?;
    let node = std::thread::Builder::new()
        .stack_size(NODE_STACK)
        .spawn(move || node::run(provision))
        .map_err(Error::Spawn)?;
    // Rejoins the network whenever the link drops, for as long as the node runs.
    while !node.is_finished() {
        std::thread::sleep(LINK_CHECK);
        match (wifi.is_connected(), wifi.is_up()) {
            (Ok(true), Ok(true)) => {}
            (Ok(true), Ok(false)) => {
                log::warn!("Wi-Fi associated without an address, waiting for DHCP");
                if let Err(error) = wifi.wait_netif_up() {
                    log::warn!("waiting for an address: {error}");
                }
            }
            (Ok(false), _) => {
                log::warn!("Wi-Fi link down, rejoining");
                if let Err(error) = wifi.connect().and_then(|()| wifi.wait_netif_up()) {
                    log::warn!("rejoining the network: {error}");
                }
            }
            (Err(error), _) | (_, Err(error)) => {
                log::warn!("reading the Wi-Fi link's state: {error}");
            }
        }
    }
    node.join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .map_err(Error::Node)
}
