//! The firmware: the shell that owns the board's peripherals.

mod entropy;
mod node;

use core::convert::Infallible;
use core::time::Duration;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use emlit_boot::{Deadline, Next, Phase, Reset};
use emlit_ui::{Report, Step, chain};
use esp_idf_svc::eventloop::{EspSubscription, EspSystemEventLoop, System};
use esp_idf_svc::hal::gpio::Pins;
use esp_idf_svc::hal::i2c::I2C0;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset::{self, ResetReason};
use esp_idf_svc::hal::spi::SPI2;
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use esp_idf_svc::sntp::{EspSntp, SyncStatus};
use esp_idf_svc::sys::EspError;
use esp_idf_svc::wifi::{ClientConfiguration, Configuration, EspWifi, WifiEvent};

use emlit_esp32p4::ui::{self, Backer, Reporter, Ui};
use emlit_esp32p4::{heap, psram};

/// The stack of the thread that calls into ldk-node, which needs about 100 KB of it.
const NODE_STACK: usize = 160 * 1024;
/// The UI thread's stack, in internal RAM.
const UI_STACK: usize = 16 * 1024;
/// The boot deadline's thread's stack, in internal RAM.
const DEADLINE_STACK: usize = 8 * 1024;

/// How long a boot may take to reach a running node: longer than one that halts on a VSS it cannot
/// reach (spec 00, Failure Modes).
const BOOT_DEADLINE: Duration = Duration::from_secs(480);

/// How long the station may take to report started once the start call returns.
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// How long the station may take to associate once the connect call returns.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How often the link is checked, and rejoined if down.
const LINK_CHECK: Duration = Duration::from_secs(10);

/// How long to wait for DHCP's address; lwIP keeps sending discovers after the wait gives up
/// (spec 00, Evidence).
const DHCP_TIMEOUT: Duration = Duration::from_secs(20);

const RESTARTS_NAMESPACE: &str = "emlit";
const RESTARTS_KEY: &str = "boot_restarts";

/// How long SNTP's first sync may take before startup gives up.
const CLOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a wait checks whether what it waits for has happened.
const POLL: Duration = Duration::from_millis(100);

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
    #[error("the boot did not reach a running node within {waited:?}")]
    BootLate { waited: Duration },
    #[error(
        "the clock was not set within {waited:?}: the node needs a start time unique to this run"
    )]
    ClockUnset { waited: Duration },
    #[error("starting the boot deadline's thread")]
    DeadlineSpawn(#[source] std::io::Error),
    #[error("taking the system event loop")]
    EventLoop(#[source] EspError),
    #[error("the boot halted while a step was stuck, so it stops here")]
    Halted,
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
    #[error("opening NVS namespace {RESTARTS_NAMESPACE:?} for the count of boot restarts")]
    RestartsOpen(#[source] EspError),
    #[error("reading the count of boot restarts from NVS key {RESTARTS_KEY:?}")]
    RestartsRead(#[source] EspError),
    #[error("still failing after {} restarts in a row", emlit_boot::LIMIT)]
    RestartsSpent(#[source] Box<Error>),
    #[error(
        "recording restart {taken} of {} in NVS key {RESTARTS_KEY:?}, after {}",
        emlit_boot::LIMIT,
        chain(failure.as_ref())
    )]
    RestartsWrite {
        taken: u8,
        failure: Box<Error>,
        #[source]
        cause: EspError,
    },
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
    #[error("reading whether the station is associated")]
    WifiAssociated(#[source] EspError),
    #[error("configuring Wi-Fi as a station")]
    WifiConfigure(#[source] EspError),
    #[error("joining the network")]
    WifiConnect(#[source] EspError),
    #[error("creating the Wi-Fi driver")]
    WifiDriver(#[source] EspError),
    #[error("reading whether the station has an address")]
    WifiNetif(#[source] EspError),
    #[error("subscribing to Wi-Fi disconnect reasons")]
    WifiReasons(#[source] EspError),
    #[error("starting Wi-Fi")]
    WifiStart(#[source] EspError),
    #[error("reading whether the station has started")]
    WifiStarted(#[source] EspError),
    #[error("no address from DHCP within {waited:?}")]
    WifiUnaddressed { waited: Duration },
    #[error("the station did not associate within {waited:?}")]
    WifiUnassociated { waited: Duration },
    #[error("the station did not report started within {waited:?}")]
    WifiUnstarted { waited: Duration },
}

/// Waits for SNTP's first sync: the clock starts at 1970, and the node keys its randomness with it.
fn wait_for_clock(sntp: &EspSntp) -> Result<(), Error> {
    poll(
        CLOCK_TIMEOUT,
        || Ok(matches!(sntp.get_sync_status(), SyncStatus::Completed)),
        |waited| Error::ClockUnset { waited },
    )
}

/// Checks `done` every [`POLL`] until it holds, or fails with `late` once `timeout` has passed.
fn poll<E>(
    timeout: Duration,
    mut done: impl FnMut() -> Result<bool, E>,
    late: impl FnOnce(Duration) -> E,
) -> Result<(), E> {
    // Not esp-idf-svc's timed waits: they restart their timeout on every event (esp-idf-svc
    // 0.53.0 `src/private/waitable.rs:87`).
    let begun = Instant::now();
    while !done()? {
        if begun.elapsed() >= timeout {
            return Err(late(timeout));
        }
        std::thread::sleep(POLL);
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

/// Brings the board up behind the UI. A failure once the UI is started shows as the halt, then
/// Wi-Fi is dropped, until the board is reset; a failed join, or no running node within
/// [`BOOT_DEADLINE`] of the deadline's start here, restarts the board instead while
/// [`emlit_boot::after`] allows. A failure before is only returned, and a panic reboots the board.
fn main() -> Result<Infallible, Error> {
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    psram::size_unsized_threads().map_err(Error::StackDefault)?;
    entropy::enable();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {}", env!("CARGO_PKG_VERSION"));
    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let (ui, backer) = ui::boundary();
    let boot = Arc::new(Boot::new(backer.reporter()));
    let deadline = Arc::clone(&boot);
    // Before bring_up's spawn_threads_in_psram, or this stack lands in PSRAM and its NVS writes
    // panic (spec 00, Evidence).
    std::thread::Builder::new()
        .name("deadline".to_owned())
        .stack_size(DEADLINE_STACK)
        .spawn(move || deadline.watch())
        .map_err(Error::DeadlineSpawn)?;
    start_ui(peripherals.spi2, peripherals.i2c0, peripherals.pins, ui);
    heap::log();
    let mut link = None;
    let Err(error) = bring_up(peripherals.modem, &boot, backer, &mut link);
    boot.halt(&error);
    drop(link);
    loop {
        std::thread::park();
    }
}

/// The boot's phase and count of restarts, shared by main, the node's thread and the deadline's.
struct Boot {
    phase: Mutex<Phase>,
    /// Woken as the phase leaves [`Phase::Booting`].
    left: Condvar,
    reporter: Reporter,
    /// Unset until `bring_up` has read it, and for good if it could not.
    count: OnceLock<Count>,
}

impl Boot {
    fn new(reporter: Reporter) -> Self {
        Self {
            phase: Mutex::new(Phase::Booting),
            left: Condvar::new(),
            reporter,
            count: OnceLock::new(),
        }
    }

    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shows `step`, or fails if the boot has halted.
    fn step(&self, step: Step) -> Result<(), Error> {
        let phase = self.phase();
        if !phase.goes_on() {
            return Err(Error::Halted);
        }
        self.reporter.report(Report::Starting(step));
        Ok(())
    }

    /// Restarts the board after `failure` while [`emlit_boot::after`] allows, the count was read
    /// and the boot has not halted; otherwise returns the error to halt on.
    fn fail(&self, failure: Error) -> Error {
        self.fail_in(*self.phase(), failure)
    }

    fn fail_in(&self, phase: Phase, failure: Error) -> Error {
        match self.count.get() {
            Some(count) if phase.goes_on() => count.follow(failure),
            None | Some(_) => failure,
        }
    }

    /// Logs `error`, and shows it as the halt unless the boot has halted already.
    fn halt(&self, error: &Error) {
        self.halt_in(&mut self.phase(), error);
    }

    fn halt_in(&self, phase: &mut Phase, error: &Error) {
        let error = chain(error);
        if phase.goes_on() {
            log::error!("halted: {error}");
            self.reporter.report(Report::Halted { error });
        } else {
            log::error!("after the halt: {error}");
        }
        *phase = Phase::Halted;
        self.left.notify_all();
    }

    /// Records that the node has started; false if the boot had halted first.
    fn ran(&self) -> bool {
        let mut phase = self.phase();
        *phase = phase.ran();
        self.left.notify_all();
        *phase == Phase::Running
    }

    /// Waits up to [`BOOT_DEADLINE`] for the boot to leave [`Phase::Booting`], then does what
    /// [`Phase::deadline`] says: clears the count, restarts the board under it, or halts.
    fn watch(&self) {
        let (mut phase, _) = self
            .left
            .wait_timeout_while(self.phase(), BOOT_DEADLINE, |phase| {
                *phase == Phase::Booting
            })
            .unwrap_or_else(PoisonError::into_inner);
        match phase.deadline(self.count.get().map(|count| (count, count.stored))) {
            // Here, not on the node's thread: a flash write from a stack in PSRAM fails ESP-IDF's
            // assert (v5.5.2 `components/spi_flash/cache_utils.c:127`).
            Deadline::Clear(count) => count.clear(),
            Deadline::Fail => {
                let error = self.fail_in(
                    *phase,
                    Error::BootLate {
                        waited: BOOT_DEADLINE,
                    },
                );
                self.halt_in(&mut phase, &error);
            }
            Deadline::Nothing => {}
        }
    }
}

/// Wi-Fi, which main drops only after reporting a halt.
struct Link {
    /// Logs why the station drops, for as long as it runs.
    _reasons: EspSubscription<'static, System>,
    wifi: EspWifi<'static>,
}

/// Runs the UI on its own thread if the panel comes up; the node runs either way.
fn start_ui(spi: SPI2<'static>, i2c: I2C0<'static>, pins: Pins, ui: Ui) {
    let (panel, controller) = match ui::devices(spi, i2c, pins) {
        Ok(devices) => devices,
        Err(error) => {
            log::warn!("no screen: {}", chain(&error));
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("ui".to_owned())
        .stack_size(UI_STACK)
        .spawn(move || {
            let Err(error) = ui::run(panel, controller, &ui, node::SCREEN_NETWORK);
            log::warn!("the screen stopped: {}", chain(&error));
        });
    if let Err(error) = spawned {
        log::warn!("no screen: starting the UI's thread: {error}");
    }
}

/// Joins Wi-Fi into `link`, sets the clock and runs the node behind `backer`, reporting each
/// step through `boot`, and keeps the link up while the node runs; returns only on a failure,
/// including at the next step once `boot` has halted, or restarts the board on a failed join
/// while [`emlit_boot::after`] allows.
fn bring_up(
    modem: Modem<'static>,
    boot: &Arc<Boot>,
    backer: Backer,
    link: &mut Option<Link>,
) -> Result<Infallible, Error> {
    boot.step(Step::Wifi)?;
    let credentials = CREDENTIALS.as_ref().ok_or(Error::NoCredentials)?;
    let provision = node::Provision::from_build().map_err(Error::Provision)?;
    // Debug form shows what .env.local parsing left of the SSID; the password stays out.
    log::info!("joining {:?}", credentials.ssid);
    let station = ClientConfiguration::try_from(credentials)?;
    let sys_loop = EspSystemEventLoop::take().map_err(Error::EventLoop)?;
    let nvs = EspDefaultNvsPartition::take().map_err(Error::Nvs)?;
    match Count::open(nvs.clone()) {
        Ok(count) => boot.count.set(count).ok(),
        Err(error) => {
            log::warn!("booting without restarts: {}", chain(&error));
            None
        }
    };

    let wifi = EspWifi::new(modem, sys_loop.clone(), Some(nvs)).map_err(Error::WifiDriver)?;
    // Only this event carries ESP-IDF's reason for a failed association.
    let reasons = sys_loop
        .subscribe::<WifiEvent, _>(|event| {
            if let WifiEvent::StaDisconnected(disconnected) = event {
                log::warn!("disconnected, wifi_err_reason_t {}", disconnected.reason());
            }
        })
        .map_err(Error::WifiReasons)?;
    let Link { wifi, .. } = link.insert(Link {
        _reasons: reasons,
        wifi,
    });

    wifi.set_configuration(&Configuration::Client(station))
        .map_err(Error::WifiConfigure)?;
    let join = start(wifi)
        .and_then(|()| connect(wifi))
        .and_then(|()| wait_for_address(wifi));
    // Must stay before the node starts, or a passing Wi-Fi fault would restart a running node.
    if let Err(error) = join {
        return Err(boot.fail(error));
    }
    let ip = wifi.sta_netif().get_ip_info().map_err(Error::IpInfo)?;
    log::info!("joined, address {}", ip.ip);
    // Diagnostics: a failed read is logged, never fatal.
    match wifi.get_ap_info() {
        Ok(ap) => log::info!(
            "link: channel {}, {} dBm, {:?}, {:?}",
            ap.channel,
            ap.signal_strength,
            ap.protocols,
            ap.auth_method
        ),
        Err(error) => log::warn!("reading the access point's details: {error}"),
    }

    boot.step(Step::Clock)?;
    let sntp = EspSntp::new_default().map_err(Error::Sntp)?;
    wait_for_clock(&sntp)?;
    log::info!(
        "clock set, unix time {}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    );

    boot.step(Step::Node)?;
    psram::spawn_threads_in_psram(c"node").map_err(Error::StackConfig)?;
    // Nothing is sent: the sender drops as the node's thread ends, waking the loop, or once a
    // rejoin it is in returns.
    let (done, ended) = mpsc::sync_channel::<Infallible>(0);
    let ran = Arc::clone(boot);
    let node = std::thread::Builder::new()
        .stack_size(NODE_STACK)
        .spawn(move || {
            let _done = done;
            node::run(provision, &backer, || ran.ran())
        })
        .map_err(Error::Spawn)?;
    // Rejoins the network whenever the link drops, for as long as the node runs.
    loop {
        match ended.recv_timeout(LINK_CHECK) {
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => keep_up(wifi),
            Ok(never) => match never {},
        }
    }
    node.join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .map_err(Error::Node)
}

/// The count of boot restarts, kept in NVS across them, with the value stored when the boot began.
struct Count {
    nvs: Mutex<EspNvs<NvsDefault>>,
    stored: u8,
}

impl Count {
    /// Opens the count, reading its stored value, zero if none.
    fn open(partition: EspDefaultNvsPartition) -> Result<Self, Error> {
        let nvs = EspNvs::new(partition, RESTARTS_NAMESPACE, true).map_err(Error::RestartsOpen)?;
        let stored = nvs
            .get_u8(RESTARTS_KEY)
            .map_err(Error::RestartsRead)?
            .unwrap_or(0);
        Ok(Self {
            nvs: Mutex::new(nvs),
            stored,
        })
    }

    fn set(&self, count: u8) -> Result<(), EspError> {
        self.nvs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_u8(RESTARTS_KEY, count)
    }

    /// Restarts the board after `failure` while [`emlit_boot::after`] allows, storing the count it
    /// gives; otherwise returns the error to halt on.
    fn follow(&self, failure: Error) -> Error {
        match emlit_boot::after(self.stored, this_boot(), failure) {
            Next::Halt(error) => Error::RestartsSpent(Box::new(error)),
            Next::Restart { taken, error } => {
                if let Err(cause) = self.set(taken) {
                    return Error::RestartsWrite {
                        taken,
                        failure: Box::new(error),
                        cause,
                    };
                }
                log::error!(
                    "{}; restarting, {taken} of {}",
                    chain(&error),
                    emlit_boot::LIMIT
                );
                reset::restart()
            }
        }
    }

    /// Stores a count of zero.
    fn clear(&self) {
        if let Err(error) = self.set(0) {
            log::warn!(
                "clearing NVS key {RESTARTS_NAMESPACE:?}/{RESTARTS_KEY:?}, the count of boot \
                 restarts: {error}"
            );
        }
    }
}

/// How this boot began, as the count of boot restarts reads it.
fn this_boot() -> Reset {
    match ResetReason::get() {
        ResetReason::Software => Reset::Software,
        _ => Reset::Other,
    }
}

/// Rejoins the network if the link is down, and waits for DHCP if it has no address.
fn keep_up(wifi: &mut EspWifi<'static>) {
    match (wifi.driver().is_sta_connected(), wifi.sta_netif().is_up()) {
        (Ok(true), Ok(true)) => {}
        (Ok(true), Ok(false)) => {
            log::warn!("Wi-Fi associated without an address, waiting for DHCP");
            if let Err(error) = wait_for_address(wifi) {
                log::warn!("waiting for an address: {}", chain(&error));
            }
        }
        (Ok(false), _) => {
            log::warn!("Wi-Fi link down, rejoining");
            if let Err(error) = connect(wifi).and_then(|()| wait_for_address(wifi)) {
                log::warn!("rejoining the network: {}", chain(&error));
            }
        }
        (Err(error), _) | (_, Err(error)) => {
            log::warn!("reading the Wi-Fi link's state: {error}");
        }
    }
}

/// Starts the station, then waits up to [`START_TIMEOUT`] for it to report started.
fn start(wifi: &mut EspWifi<'static>) -> Result<(), Error> {
    wifi.start().map_err(Error::WifiStart)?;
    let driver = wifi.driver();
    poll(
        START_TIMEOUT,
        || driver.is_sta_started().map_err(Error::WifiStarted),
        |waited| Error::WifiUnstarted { waited },
    )
}

/// Asks the station to associate, then waits up to [`CONNECT_TIMEOUT`] for it to.
fn connect(wifi: &mut EspWifi<'static>) -> Result<(), Error> {
    wifi.connect().map_err(Error::WifiConnect)?;
    let driver = wifi.driver();
    poll(
        CONNECT_TIMEOUT,
        || driver.is_sta_connected().map_err(Error::WifiAssociated),
        |waited| Error::WifiUnassociated { waited },
    )
}

/// Waits up to [`DHCP_TIMEOUT`] for the station's address.
fn wait_for_address(wifi: &EspWifi<'static>) -> Result<(), Error> {
    let driver = wifi.driver();
    let netif = wifi.sta_netif();
    poll(
        DHCP_TIMEOUT,
        || {
            let associated = driver.is_sta_connected().map_err(Error::WifiAssociated)?;
            Ok(associated && netif.is_up().map_err(Error::WifiNetif)?)
        },
        |waited| Error::WifiUnaddressed { waited },
    )
}
