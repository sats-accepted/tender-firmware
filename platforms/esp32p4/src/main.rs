//! The firmware: the shell that owns the board's peripherals.

mod entropy;
mod graph;
mod heap;
mod psram;
mod watchdog;

use core::time::Duration;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::http::Method;
use esp_idf_svc::http::client::{Configuration as HttpConfiguration, EspHttpConnection};
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::{EspSntp, SyncStatus};
use esp_idf_svc::sys::{EspError, esp_crt_bundle_attach};
use esp_idf_svc::wifi::{BlockingWifi, ClientConfiguration, Configuration, EspWifi, WifiEvent};

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;

/// The full Rapid Gossip Sync snapshot: every channel, from timestamp zero.
const SNAPSHOT_URL: &str = "https://rapidsync.lightningdevkit.org/snapshot/0";

/// The most a snapshot may be: today's is 1.5 MB, and a bigger body is refused, not buffered.
const SNAPSHOT_LIMIT: usize = 4 * 1024 * 1024;

/// The workload's thread stack, in internal RAM: about twice the 9 KiB a run uses.
const WORKLOAD_STACK: usize = 16 * 1024;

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
    #[error("the clock was not set within {waited:?}: LDK would drop every gossip update as stale")]
    ClockUnset { waited: Duration },
    #[error("taking the system event loop")]
    EventLoop(#[source] EspError),
    #[error("running the graph workload")]
    Graph(#[source] graph::Error),
    #[error("running the graph workload, and then {rewatch}: {}", rewatch.0)]
    GraphAndRewatch {
        rewatch: watchdog::Rewatch,
        #[source]
        workload: graph::Error,
    },
    #[error("opening an HTTPS connection")]
    HttpConnect(#[source] EspError),
    #[error("reading {url}'s body")]
    HttpRead {
        url: &'static str,
        #[source]
        source: EspError,
    },
    #[error("requesting {url}")]
    HttpRequest {
        url: &'static str,
        #[source]
        source: EspError,
    },
    #[error("{url} answered HTTP {status}")]
    HttpStatus { url: &'static str, status: u16 },
    #[error("reading the station's IP address")]
    IpInfo(#[source] EspError),
    #[error("EMLIT_WIFI_SSID and EMLIT_WIFI_PASSWORD were not both set, non-empty, at build time")]
    NoCredentials,
    #[error("taking the default NVS partition")]
    Nvs(#[source] EspError),
    #[error("the Wi-Fi password is longer than ESP-IDF's 64 bytes")]
    PasswordTooLong,
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("after the graph workload")]
    Rewatch(#[source] watchdog::Rewatch),
    #[error("{url} sent more than {limit} bytes")]
    SnapshotTooLarge { url: &'static str, limit: usize },
    #[error("starting SNTP")]
    Sntp(#[source] EspError),
    #[error("starting the workload's thread")]
    Spawn(#[source] std::io::Error),
    #[error("the SSID is {len} bytes, longer than ESP-IDF's 32")]
    SsidTooLong { len: usize },
    #[error("before the graph workload")]
    Unwatch(#[source] watchdog::Unwatch),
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

/// Downloads the snapshot at `SNAPSHOT_URL` into memory, refusing more than `SNAPSHOT_LIMIT`.
fn fetch_snapshot() -> Result<Vec<u8>, Error> {
    let url = SNAPSHOT_URL;
    let mut connection = EspHttpConnection::new(&HttpConfiguration {
        crt_bundle_attach: Some(esp_crt_bundle_attach),
        timeout: Some(Duration::from_secs(30)),
        ..HttpConfiguration::default()
    })
    .map_err(Error::HttpConnect)?;
    connection
        .initiate_request(Method::Get, url, &[])
        .and_then(|()| connection.initiate_response())
        .map_err(|source| Error::HttpRequest { url, source })?;
    match connection.status() {
        200 => {}
        status => return Err(Error::HttpStatus { url, status }),
    }
    let expected = connection
        .header("Content-Length")
        .and_then(|length| length.parse::<usize>().ok())
        .unwrap_or(0);
    if expected > SNAPSHOT_LIMIT {
        return Err(Error::SnapshotTooLarge {
            url,
            limit: SNAPSHOT_LIMIT,
        });
    }
    let mut body = Vec::with_capacity(expected);
    let mut chunk = [0; 4096];
    loop {
        let read = connection
            .read(&mut chunk)
            .map_err(|source| Error::HttpRead { url, source })?;
        if read == 0 {
            return Ok(body);
        }
        if body.len() + read > SNAPSHOT_LIMIT {
            return Err(Error::SnapshotTooLarge {
                url,
                limit: SNAPSHOT_LIMIT,
            });
        }
        body.extend_from_slice(&chunk[..read]);
    }
}

/// Waits for SNTP's first sync: with std, LDK judges gossip by the clock, which starts at 1970.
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

fn main() -> Result<(), Error> {
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    entropy::enable();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {}", env!("CARGO_PKG_VERSION"));
    heap::log();
    log::info!(
        "graph entries: ChannelInfo {} B, NodeInfo {} B",
        size_of::<emlit_routing::ChannelInfo>(),
        size_of::<emlit_routing::NodeInfo>()
    );

    let credentials = CREDENTIALS.as_ref().ok_or(Error::NoCredentials)?;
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

    let started = Instant::now();
    let snapshot = fetch_snapshot()?;
    match wifi.wifi().get_rssi() {
        Ok(rssi) => log::info!("link after download: {rssi} dBm"),
        Err(error) => log::warn!("reading the link's RSSI after the download: {error}"),
    }
    log::info!(
        "snapshot: {} B in {:?}, sha256 {}",
        snapshot.len(),
        started.elapsed(),
        emlit_routing::snapshot_id(&snapshot)
    );
    heap::log();

    let (workload, rewatched) = std::thread::Builder::new()
        .stack_size(WORKLOAD_STACK)
        .spawn(move || {
            let outcome = watchdog::idle_unwatched(|| graph::run(snapshot));
            log::info!("workload stack unused: {} B", heap::stack_unused());
            outcome
        })
        .map_err(Error::Spawn)?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .map_err(Error::Unwatch)?;
    match (workload, rewatched) {
        (Err(workload), Err(rewatch)) => Err(Error::GraphAndRewatch { rewatch, workload }),
        (Err(workload), Ok(())) => Err(Error::Graph(workload)),
        (Ok(()), Err(rewatch)) => Err(Error::Rewatch(rewatch)),
        (Ok(()), Ok(())) => Ok(()),
    }?;
    heap::log();

    // Keeps `wifi` alive, and the board on the network, until reset.
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
