//! Specs 00, 01, 02, 03, 04, 05 and 07: the node's image, which owns the board's peripherals.

mod config;
mod entropy;
mod esp_host;
mod floor;
mod freshness;
mod mode;
mod pin;
mod rate;
mod seed;
mod setup;
mod stacks;
mod sweep;
mod time_zone;

use core::convert::Infallible;
use core::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use esp_idf_svc::eventloop::{EspSubscription, EspSystemEventLoop, System};
use esp_idf_svc::hal::gpio::Pins;
use esp_idf_svc::hal::i2c::I2C0;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset::{self, ResetReason};
use esp_idf_svc::hal::spi::SPI2;
use esp_idf_svc::nvs::EspNvs;
use esp_idf_svc::sntp::{EspSntp, SyncStatus};
use esp_idf_svc::sys::{
    EspError, esp, esp_wifi_set_ps, wifi_ps_type_t_WIFI_PS_MIN_MODEM, wifi_ps_type_t_WIFI_PS_NONE,
};
use esp_idf_svc::wifi::{ClientConfiguration, Configuration, EspWifi, WifiEvent};
use tender_fw_boot::node::{LinkAction, LinkWatch};
use tender_fw_boot::opening::{self, Opening, Setup};
use tender_fw_boot::outbox::{Outbox, Sent};
use tender_fw_boot::power::{WifiPower, WifiPowerSync, wifi_power};
use tender_fw_boot::sweep::{SweepPersistence, SweepTarget, SweepWalletId};
use tender_fw_boot::sweep_loop::{SweepControl, SweepPolicy};
use tender_fw_boot::update::{AfterJoin, Incoming, Prepared, STOP_LIMIT, StopCap, UpdateStop};
use tender_fw_boot::{Deadline, HaltAction, HaltCause, Next, Phase, Reset, Station};
use tender_fw_pin::{PinGate, PinPolicy};
use tender_fw_runtime::asks::{self, Asker};
use tender_fw_runtime::config::LoadedConfig;
use tender_fw_runtime::node;
use tender_fw_runtime::sweep::{PendingSweep, SweepInput};
use tender_fw_seed::slot;
use tender_fw_ui::{
    Answer, DeviceMode, DiagnosticCode, Elsewhere, FeeEstimate, Filled, Halt, NoActivity,
    NoAddress, NoBackup, NoCreate, NoInvoice, NoJoin, NoParse, NoPin, NoRecovery, NoSave, NoScan,
    NoSend, NoStore, NoSweep, NoUpdate, OnchainOrder, PinOutcome, PinStatus, Preference,
    Preferences, Recovery, Report, Request, Step, SupportEmail, SweepChanged, SweepConfig, Ticket,
    chain,
};
use tender_fw_wifi::{Credentials, Proof, Stored, Unreadable};
use tender_node::PersistentDeviceId;

use tender_fw_board::nvs::{self, NAMESPACE, Nvs, NvsPartition};
use tender_fw_board::partition::Otadata;
use tender_fw_board::pmic::Pmic;
use tender_fw_board::psram;
use tender_fw_board::security::{self, SecurityError};
use tender_fw_boot::stacks::Thread;
#[cfg(feature = "remote")]
use tender_fw_esp32p4::remote;
use tender_fw_esp32p4::ui::{self, Backer, Reporter, Ui};
use tender_fw_esp32p4::{heap, trial};

use crate::config::LoadError;
use crate::esp_host::{EspHost, EspUi};
use crate::freshness::NvsFreshnessCell;

#[cfg(all(feature = "fused", not(feature = "remote"), not(feature = "regtest")))]
tender_fw_board::describe!("tender-fw-node-fused");
#[cfg(all(not(feature = "fused"), not(feature = "remote")))]
tender_fw_board::describe!("tender-fw-node");
#[cfg(all(not(feature = "fused"), feature = "remote", not(feature = "regtest")))]
tender_fw_board::describe!("tender-fw-remote");
#[cfg(all(not(feature = "fused"), feature = "regtest"))]
tender_fw_board::describe!("tender-fw-regtest-remote");

const NODE_STACK: usize = 160 * 1024;
const DEADLINE_STACK: usize = 8 * 1024;

/// Longer than a boot takes to halt on a VSS it cannot reach (spec 00, Failure modes).
const BOOT_DEADLINE: Duration = Duration::from_secs(480);

const START_TIMEOUT: Duration = Duration::from_secs(15);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

const LINK_CHECK: Duration = Duration::from_secs(10);

/// lwIP keeps sending discovers after this wait gives up (spec 00, External evidence).
const DHCP_TIMEOUT: Duration = Duration::from_secs(20);

const RESTARTS_KEY: &str = "boot_restarts";
const START_TIMEOUT_KEY: &str = "start_to";
const WIFI_KEY: &str = match setup::KEY.to_str() {
    Ok(key) => key,
    Err(_) => panic!("setup::KEY is not UTF-8"),
};

const CLOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// The UI polls reports every 20 ms; a frame takes about 40 ms (spec 01, External evidence).
const FIRST_FRAME: Duration = Duration::from_secs(5);

const POLL: Duration = Duration::from_millis(100);
// Sleeps under 1 ms busy-wait in `usleep` (ESP-IDF v5.5.6 `components/newlib/src/time.c:207`).
const WAIT_POLL: Duration = Duration::from_millis(10);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("not showing the seed's words: the owner PIN's storage is damaged")]
    BackupWithheld,
    #[error("the boot did not reach a running node within {waited:?}")]
    BootLate { waited: Duration },
    #[error(
        "the clock was not set within {waited:?}: the node needs a start time unique to this run"
    )]
    ClockUnset { waited: Duration },
    #[error("loading the configuration from the config partition")]
    Config(#[source] LoadError),
    #[error("starting the boot deadline's thread")]
    DeadlineSpawn(#[source] std::io::Error),
    #[error("getting this board's device ID")]
    DeviceId(#[source] freshness::DeviceIdError),
    #[error("taking the system event loop")]
    EventLoop(#[source] EspError),
    #[error("checking this image's version against those that have run here")]
    Floor(#[source] floor::Error),
    #[error("opening the freshness partition")]
    Freshness(#[source] freshness::OpenError),
    #[error("the boot halted while a step was stuck, so it stops here")]
    Halted,
    #[error("reading the station's IP address")]
    IpInfo(#[source] EspError),
    #[error(
        "opening NVS namespace {NAMESPACE:?}, which holds the seed, the count of boot restarts and \
         the Wi-Fi credentials"
    )]
    NamespaceOpen(#[source] EspError),
    #[error("running the node")]
    Node(#[source] node::Error<EspError>),
    #[error("initialising the default NVS partition, which holds the seed, without erasing it")]
    Nvs(#[source] nvs::OpenError),
    #[error("the Wi-Fi password is longer than ESP-IDF's 64 bytes")]
    PasswordTooLong,
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("onboarding cannot go on: the owner PIN's storage is damaged")]
    PinDamaged,
    #[error("provisioning the node from its seed and configuration")]
    Provision(#[source] node::ProvisionError),
    #[error("the modem was taken and Wi-Fi never came up on it")]
    RadioLost,
    #[cfg(feature = "remote")]
    #[error("starting the console's remote control")]
    Remote(#[source] remote::Error),
    #[error("the node halted the boot with its own error, before it stopped")]
    Reported(node::Reported),
    #[error("reading the count of boot restarts from NVS key {RESTARTS_KEY:?}")]
    RestartsRead(#[source] EspError),
    #[error("still failing after {} restarts in a row", tender_fw_boot::LIMIT)]
    RestartsSpent(#[source] Box<Error>),
    #[error(
        "recording restart {taken} of {} in NVS key {RESTARTS_KEY:?}, after {}",
        tender_fw_boot::LIMIT,
        chain(failure.as_ref())
    )]
    RestartsWrite {
        taken: u8,
        failure: Box<Error>,
        #[source]
        cause: EspError,
    },
    #[error("checking hardware security eFuses")]
    Security(#[source] SecurityError),
    #[error("reading the seed")]
    Seed(#[source] seed::Unread),
    #[error("the screen stopped while seed setup waited for a seed")]
    SeedStopped(#[source] ui::Stopped),
    #[error("no screen or touch controller to set up a seed on")]
    SeedUntappable,
    #[error("setup was left for the welcome screen")]
    SetupLeft,
    #[error("the screen stopped while setup waited for Wi-Fi credentials")]
    SetupStopped(#[source] ui::Stopped),
    #[error("no screen or touch controller to enter Wi-Fi credentials on")]
    SetupUntappable,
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
    #[error("reading how to take the VSS store's lease")]
    StartMode(#[source] freshness::StartModeError),
    #[error(
        "timed out starting the node after {} s; check the Wi-Fi network and its firewall",
        node::START_TIMEOUT.as_secs()
    )]
    StartTimeout,
    #[error(
        "recording the {}-s start timeout in NVS key {START_TIMEOUT_KEY:?}; check the Wi-Fi \
         network and its firewall",
        node::START_TIMEOUT.as_secs()
    )]
    StartTimeoutWrite(#[source] EspError),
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
    #[error("reading the Wi-Fi credentials from NVS key {NAMESPACE:?}/{WIFI_KEY:?}")]
    WifiRead(#[source] EspError),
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

fn wait_for_clock(sntp: &EspSntp) -> Result<(), Error> {
    poll(
        CLOCK_TIMEOUT,
        || Ok(matches!(sntp.get_sync_status(), SyncStatus::Completed)),
        |waited| Error::ClockUnset { waited },
    )
}

fn poll<E>(
    timeout: Duration,
    mut done: impl FnMut() -> Result<bool, E>,
    late: impl FnOnce(Duration) -> E,
) -> Result<(), E> {
    // esp-idf-svc's timed waits restart their timeout on every event (esp-idf-svc 0.53.0
    // `src/private/waitable.rs:87`).
    let begun = Instant::now();
    while !done()? {
        if begun.elapsed() >= timeout {
            return Err(late(timeout));
        }
        std::thread::sleep(WAIT_POLL);
    }
    Ok(())
}

fn station(credentials: &Credentials) -> Result<ClientConfiguration, Error> {
    let ssid = credentials.ssid.as_str();
    Ok(ClientConfiguration {
        ssid: ssid
            .try_into()
            .map_err(|_| Error::SsidTooLong { len: ssid.len() })?,
        password: credentials
            .password
            .reveal()
            .try_into()
            .map_err(|_| Error::PasswordTooLong)?,
        ..ClientConfiguration::default()
    })
}

/// None if NVS holds none, or none that reads, the console saying why for the latter; an error
/// if NVS cannot be read (spec 02).
fn stored(nvs: &Nvs) -> Result<Option<Stored>, Error> {
    let mut buffer = [0; tender_fw_wifi::STORED_MAX];
    let read = nvs::blob(nvs, WIFI_KEY, &mut buffer)
        .map_err(Error::WifiRead)?
        .map(|bytes| {
            bytes
                .map_err(|len| Unreadable::Long { len })
                .and_then(Stored::try_from)
        });
    Ok(read.and_then(|stored| {
        stored
            .inspect_err(|unreadable| {
                log::warn!(
                    "treating NVS key {NAMESPACE:?}/{WIFI_KEY:?} as absent: {}",
                    chain(unreadable)
                );
            })
            .ok()
    }))
}

/// What `main` loaded before the boot could halt on it.
enum Loaded {
    Ready {
        config: Result<Box<LoadedConfig>, LoadError>,
        freshness: Result<NvsPartition, freshness::OpenError>,
    },
    Refused(SecurityError),
}

/// Where the boot goes once it has read the seed, its node provisioned.
enum Start {
    Node(Box<node::Provision>, NvsFreshnessCell),
    Setup(Setup),
    Withheld,
}

/// Classifies what the already-read `seed`, its backup's marker and the PIN open (spec 03).
#[inline(never)]
fn found(
    namespace: &Nvs,
    config: &LoadedConfig,
    cell: NvsFreshnessCell,
    device_id: PersistentDeviceId,
    seed: Option<tender_fw_seed::Stored>,
    pin: PinStatus,
    reporter: &Reporter,
) -> Result<Start, Error> {
    reporter.backup_needed(slot::owed(seed.as_ref()).is_ok());
    if let Some(seed) = &seed {
        log::info!(
            "seed: {} words, backup {:?}",
            seed.entropy.words(),
            seed.backup
        );
    }
    Ok(match opening::opening(seed, seed::marker(namespace), pin) {
        Opening::Node {
            entropy,
            stale_marker,
        } => {
            if stale_marker {
                // The console has why; an acknowledged seed reads the same with it.
                seed::erase_marker(namespace).ok();
            }
            let lease = node::Lease {
                cell: Arc::new(cell.clone()),
                device_id,
            };
            let provision =
                node::Provision::new(&entropy, config, lease).map_err(Error::Provision)?;
            Start::Node(Box::new(provision), cell)
        }
        Opening::Setup(setup) => Start::Setup(setup),
        Opening::Withheld => Start::Withheld,
    })
}

/// Marks `kept` as joined in NVS, and in memory once stored, if it was not (spec 02).
fn prove(namespace: &Nvs, kept: &mut Option<Stored>) {
    if let Some(proven) = kept.as_ref().and_then(Stored::proven) {
        match setup::put(namespace, &proven) {
            Ok(()) => *kept = Some(proven),
            Err(error) => log::warn!("marking the credentials as joined in NVS: {error}"),
        }
    }
}

/// Takes a board whose seed's backup is owed, or that has no seed, to seed setup, as `opens`
/// says. With neither a seed nor a mode the welcome screen comes first, and a shop
/// till is onboarded before its seed. Each way out of seed setup restarts the board, so it returns
/// only why setup could not show or went on no longer (specs 02, 03 and 07).
#[inline(never)]
fn set_up_board(
    modem: Modem<'static>,
    boot: &Boot,
    backer: &Backer,
    held: &mut Held,
    link: &mut Option<Link>,
    taps: Taps,
    opens: Setup,
) -> Result<Infallible, Error> {
    let (mut backup, mut locked) = match opens {
        Setup::Backup(entropy) => {
            log::info!("seed: backup shown, opening the backup screen");
            (Some(entropy), None)
        }
        Setup::Locked(entropy) => {
            log::info!("seed: backup shown, asking for the owner PIN");
            (None, Some(entropy))
        }
        Setup::Onboard => {
            log::info!("seed: none in NVS, opening seed setup");
            (None, None)
        }
    };
    if taps == Taps::Unread {
        return Err(Error::SeedUntappable);
    }
    let mut modem = Some(modem);
    let mut pending_pin: Option<pin::PendingPin> = None;
    let fresh = backup.is_none() && locked.is_none();
    let mut welcoming = fresh && mode::read_stored(&held.namespace).is_none();
    loop {
        if welcoming {
            pending_pin = None;
            boot.wait()?;
            let pin_set = matches!(held.gate.status(boot.mono()), PinStatus::Set { .. });
            mode::welcome(
                backer,
                &boot.reporter,
                &held.namespace,
                &mut held.sweep,
                pin_set,
            )
            .map_err(Error::SeedStopped)?;
        }
        if fresh && mode::read_stored(&held.namespace) == Some(DeviceMode::Merchant) {
            merchant_onboarding(boot, backer, held, &mut modem, link, &mut pending_pin, taps)?;
            welcoming = true;
            continue;
        }
        if fresh && pin::POLICY == PinPolicy::MandatoryBound && pending_pin.is_none() {
            boot.wait()?;
            let offered = pin::offer(
                backer,
                &boot.reporter,
                &held.namespace,
                &mut held.gate,
                &mut held.sweep,
                &mut pending_pin,
                boot,
            )
            .map_err(Error::SeedStopped)?;
            if offered == mode::Step::Back {
                welcoming = true;
                continue;
            }
        }
        boot.wait()?;
        boot.reporter.report(if locked.is_some() {
            Report::SeedLocked
        } else {
            Report::Seed {
                backup: backup.take(),
            }
        });
        match seed::wait(
            backer,
            &held.namespace,
            &held.config,
            &mut held.gate,
            &mut pending_pin,
            locked.take(),
            boot,
        ) {
            seed::Left::Back => welcoming = true,
            seed::Left::Stopped(stopped) => return Err(Error::SeedStopped(stopped)),
        }
    }
}

/// A shop till's onboarding: Wi-Fi until the stored credentials have joined, the local currency
/// and the owner PIN, each skipped once NVS holds it, so that a reset resumes, then its wallet. A
/// Join restarts the board, and the next boot's join proves the credentials; the wallet step
/// restarts it too, so this returns only where Back leads to the welcome screen (specs 02, 03 and
/// 07).
#[inline(never)]
fn merchant_onboarding(
    boot: &Boot,
    backer: &Backer,
    held: &mut Held,
    modem: &mut Option<Modem<'static>>,
    link: &mut Option<Link>,
    pending_pin: &mut Option<pin::PendingPin>,
    taps: Taps,
) -> Result<(), Error> {
    let proven = matches!(
        Station::from(held.stored.as_ref()),
        Station::Join(stored) if stored.proof == Proof::Proven
    );
    if !proven {
        if let Some(modem) = modem.take() {
            *link = Some(Link::up(modem)?);
        }
        let Link {
            reason,
            wifi,
            power_save,
            ..
        } = link.as_mut().ok_or(Error::RadioLost)?;
        boot.step(Step::Wifi)?;
        let setup = Waiting {
            back: true,
            boot,
            backer,
            namespace: &held.namespace,
            taps,
        };
        match join(
            wifi,
            &setup,
            held.stored.as_ref(),
            &mut held.gate,
            reason,
            power_save,
        ) {
            Ok(()) => prove(&held.namespace, &mut held.stored),
            Err(Error::SetupLeft) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    let mut revisiting = false;
    loop {
        if revisiting || mode::read_stored_currency(&held.namespace).is_none() {
            boot.wait()?;
            let chosen = mode::choose_currency(backer, &boot.reporter, &held.namespace)
                .map_err(Error::SeedStopped)?;
            if chosen == mode::Step::Back {
                *pending_pin = None;
                return Ok(());
            }
        }
        let needs_pin = match pin::POLICY {
            PinPolicy::MandatoryBound => pending_pin.is_none(),
            PinPolicy::Optional => match held.gate.status(boot.mono()) {
                PinStatus::Damaged => return Err(Error::PinDamaged),
                PinStatus::Set { .. } => false,
                PinStatus::Unknown | PinStatus::Unset => true,
            },
        };
        if needs_pin {
            boot.wait()?;
            let offered = pin::offer(
                backer,
                &boot.reporter,
                &held.namespace,
                &mut held.gate,
                &mut held.sweep,
                pending_pin,
                boot,
            )
            .map_err(Error::SeedStopped)?;
            if offered == mode::Step::Back {
                revisiting = true;
                continue;
            }
        }
        boot.wait()?;
        seed::onboard(
            backer,
            &boot.reporter,
            &held.namespace,
            &held.config,
            &mut held.gate,
            pending_pin,
            boot,
            || boot.zero(),
        )
        .map_err(Error::SeedStopped)?;
        // Back from the wallet: re-offer the PIN on fused or when skipped, else revisit currency.
        if pin::POLICY == PinPolicy::MandatoryBound {
            *pending_pin = None;
            revisiting = false;
        } else {
            revisiting = matches!(held.gate.status(boot.mono()), PinStatus::Set { .. });
        }
    }
}

fn main() -> Result<Infallible, Error> {
    // Without it, esp-idf-sys's Rust patches to ESP-IDF are not linked (esp-idf-sys 0.38.1
    // `src/lib.rs:63`).
    esp_idf_svc::sys::link_patches();
    psram::size_unsized_threads().map_err(Error::StackDefault)?;
    entropy::enable();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("tender-fw {}", env!("CARGO_PKG_VERSION"));
    match entropy::check() {
        Ok(()) => log::info!("the RNG's SAR ADC entropy source is on"),
        Err(off) => log::warn!("{off}"),
    }
    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let fail_stopped = Arc::new(AtomicBool::new(false));
    let (ui, backer) = ui::boundary_with_fail_stop(Arc::clone(&fail_stopped));
    let boot = Arc::new(Boot::new(backer.reporter(), fail_stopped));
    let deadline = Arc::clone(&boot);
    // Before bring_up's spawn_threads_in_psram, or this stack lands in PSRAM and its NVS writes
    // can panic (spec 00, External evidence).
    std::thread::Builder::new()
        .name("deadline".to_owned())
        .stack_size(DEADLINE_STACK)
        .spawn(move || deadline.watch())
        .map_err(Error::DeadlineSpawn)?;
    let (first_shown, shown) = mpsc::sync_channel(1);
    #[cfg(feature = "remote")]
    let ui = ui.commanded(remote::start().map_err(Error::Remote)?);
    let loaded = match security::verify() {
        Ok(_) => Loaded::Ready {
            config: config::load(),
            freshness: freshness::partition(),
        },
        Err(error) => Loaded::Refused(error),
    };
    let screen_network = match &loaded {
        Loaded::Ready {
            config: Ok(config), ..
        } => Some(config.screen_network()),
        Loaded::Ready { config: Err(_), .. } | Loaded::Refused(_) => None,
    };
    let taps = start_ui(
        peripherals.spi2,
        peripherals.i2c0,
        peripherals.pins,
        ui,
        first_shown,
        boot.screen.clone(),
        screen_network,
        config::support_email(),
    );
    heap::log();
    let mut outboxes = Outboxes::default();
    let brought = bring_up(
        peripherals.modem,
        &boot,
        &backer,
        taps,
        &shown,
        loaded,
        &mut outboxes,
    );
    let mut held = match brought {
        HaltOutcome::Held { error, held, link } => {
            boot.halt(&error);
            drop(link);
            Some(held)
        }
        HaltOutcome::Unheld(error) => {
            boot.halt(&error);
            None
        }
    };
    halted(&backer, held.as_deref_mut(), &boot, &mut outboxes)
}

struct Boot {
    phase: Mutex<Phase>,
    /// Woken as the phase leaves [`Phase::Booting`] or when a fail-stop is recorded.
    left: Arc<Condvar>,
    reporter: Reporter,
    /// Unset until `bring_up` has read it, and for good if it could not.
    count: OnceLock<Count>,
    /// What the reported halt is on, which alone says which recovery a request may ask for.
    halted_on: OnceLock<Halt>,
    fail_stop: node::FailStopCell,
    /// The start of the monotonic clock the PIN's lockout runs on.
    began: Instant,
    screen: ui::ScreenFlags,
    /// Whether the stored settings take amounts in a local currency.
    active_fiat: Arc<AtomicBool>,
}

impl Boot {
    fn new(reporter: Reporter, fail_stopped: Arc<AtomicBool>) -> Self {
        let left = Arc::new(Condvar::new());
        let fail_stop = node::FailStopCell::new(Arc::clone(&left), fail_stopped);
        Self {
            phase: Mutex::new(Phase::Booting),
            left,
            reporter,
            count: OnceLock::new(),
            halted_on: OnceLock::new(),
            fail_stop,
            began: Instant::now(),
            screen: ui::ScreenFlags::default(),
            active_fiat: Arc::new(AtomicBool::new(false)),
        }
    }

    fn note_preferences(&self, preferences: Preferences) {
        self.active_fiat
            .store(preferences.takes_fiat(), Ordering::Release);
    }

    fn mono(&self) -> Duration {
        self.began.elapsed()
    }

    fn publish_pin(&self, gate: &PinGate) {
        self.reporter.pin_status(gate.status(self.mono()));
    }

    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn goes_on(&self) -> bool {
        self.phase().goes_on()
    }

    fn step(&self, step: Step) -> Result<(), Error> {
        let phase = self.phase();
        if !phase.goes_on() {
            return Err(Error::Halted);
        }
        self.reporter.report(Report::Starting(step));
        Ok(())
    }

    /// Sets the restart count to zero, if it was read.
    fn zero(&self) -> Result<(), EspError> {
        self.count.get().map_or(Ok(()), |count| count.set(0))
    }

    /// Enters setup's phase, in which the deadline does not run; an error if the boot halted.
    fn wait(&self) -> Result<(), Error> {
        let mut phase = self.phase();
        if !phase.goes_on() {
            return Err(Error::Halted);
        }
        *phase = phase.waits();
        self.left.notify_all();
        Ok(())
    }

    /// Restarts the board, once it has stored the count, while the count was read, the boot has
    /// not halted and [`tender_fw_boot::after`] allows.
    fn fail(&self, failure: Error) -> Error {
        self.fail_in(*self.phase(), failure)
    }

    fn fail_in(&self, phase: Phase, failure: Error) -> Error {
        match self.count.get() {
            Some(count) if phase.goes_on() => count.follow(failure),
            None | Some(_) => failure,
        }
    }

    /// Nothing for [`Error::Reported`], which [`Boot::halt_node`] halted on first.
    fn halt(&self, error: &Error) {
        if !matches!(error, Error::Reported(_)) {
            self.halt_in(&mut self.phase(), error);
        }
    }

    fn halt_node(&self, error: node::Error<EspError>) {
        self.halt(&Error::Node(error));
    }

    fn halt_in(&self, phase: &mut Phase, error: &Error) {
        let (next, action) = phase.halt(halt_cause(error));
        *phase = next;
        match action {
            HaltAction::AlreadyReported => return,
            HaltAction::LogAfter => log::error!("after the halt: {}", chain(error)),
            HaltAction::Report => {
                let on = halted_on(error);
                let code = diagnostic_code(error);
                self.halted_on.set(on).ok();
                let error = chain(error);
                log::error!("halted: {error}");
                self.reporter.report(Report::Halted { code, error, on });
            }
        }
        self.left.notify_all();
    }

    /// False if the boot had halted or fail-stopped first.
    fn ran(&self) -> bool {
        let mut phase = self.phase();
        *phase = phase.ran(self.fail_stop.is_set());
        self.left.notify_all();
        *phase == Phase::Running
    }

    /// Holds the phase lock across the check, NVS write, and reset so a racing fail-stop halt
    /// shown by the deadline thread cannot be wiped by the restart (spec 00, Failure modes).
    #[inline(never)]
    fn restart_after_start_timeout(&self, namespace: &Nvs) -> Error {
        let phase = self.phase();
        if self.fail_stop.is_set() {
            return Error::Node(
                self.fail_stop
                    .get()
                    .map_or(node::Error::FailStoppedUnrecorded, node::Error::FailStopped),
            );
        }
        if !phase.goes_on() {
            return Error::Halted;
        }
        match namespace.set_u8(START_TIMEOUT_KEY, 1) {
            Ok(()) => {
                log::warn!("node start timed out; restarting to halt cleanly");
                reset::restart()
            }
            // `fail_in`, not `fail`: `fail` takes the phase lock again and deadlocks.
            Err(cause) => self.fail_in(*phase, Error::StartTimeoutWrite(cause)),
        }
    }

    fn watch(&self) {
        let (mut phase, _) = self
            .left
            .wait_timeout_while(self.phase(), BOOT_DEADLINE, |phase| {
                phase.still_booting(self.fail_stop.is_set())
            })
            .unwrap_or_else(PoisonError::into_inner);
        match phase.deadline(
            self.count.get().map(|count| (count, count.stored)),
            self.fail_stop.is_set().then(|| self.fail_stop.get()),
        ) {
            // Here, not on the node's thread: a flash write from a stack in PSRAM can fail ESP-IDF's
            // assert (v5.5.6 `components/spi_flash/cache_utils.c:141`).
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
            Deadline::FailStopped(cause) => {
                let error = Error::Node(
                    cause.map_or(node::Error::FailStoppedUnrecorded, node::Error::FailStopped),
                );
                self.halt_in(&mut phase, &error);
            }
            Deadline::Nothing => {}
        }
    }
}

struct Link {
    /// The station's last `wifi_err_reason_t`, as its disconnect event gave it.
    reason: Arc<Mutex<Option<u16>>>,
    _reasons: EspSubscription<'static, System>,
    wifi: EspWifi<'static>,
    power_save: WifiPowerSync,
}

impl Link {
    // Kept out of `bring_up`, which is near its 3072 B frame limit (`just frames`).
    #[inline(never)]
    fn up(modem: Modem<'static>) -> Result<Self, Error> {
        let sys_loop = EspSystemEventLoop::take().map_err(Error::EventLoop)?;
        let wifi = EspWifi::new(modem, sys_loop.clone(), None).map_err(Error::WifiDriver)?;
        let reason = Arc::new(Mutex::new(None));
        let heard = Arc::clone(&reason);
        let reasons = sys_loop
            .subscribe::<WifiEvent, _>(move |event| {
                if let WifiEvent::StaDisconnected(disconnected) = event {
                    log::warn!("disconnected, wifi_err_reason_t {}", disconnected.reason());
                    *heard.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(disconnected.reason());
                }
            })
            .map_err(Error::WifiReasons)?;
        Ok(Self {
            reason,
            _reasons: reasons,
            wifi,
            power_save: WifiPowerSync::new(false),
        })
    }
}

/// Whether a person can tap the screen: it, its touch controller and the UI's thread all came up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Taps {
    Read,
    Unread,
}

/// `first_shown` hears of the first frame, or is dropped if there will be none.
#[expect(
    clippy::too_many_arguments,
    reason = "hands board peripherals and boot context to the UI thread"
)]
fn start_ui(
    spi: SPI2<'static>,
    i2c: I2C0<'static>,
    pins: Pins,
    ui: Ui,
    first_shown: SyncSender<()>,
    screen: ui::ScreenFlags,
    network: Option<tender_fw_ui::Network>,
    support_email: Option<SupportEmail>,
) -> Taps {
    let pins = tender_fw_board::Pins::from(pins);
    let (panel, controller, bus) =
        match tender_fw_board::devices_with_bus(spi, i2c, pins.display, pins.touch) {
            Ok(devices) => devices,
            Err(error) => {
                log::warn!("no screen: {}", chain(&error));
                return Taps::Unread;
            }
        };
    let taps = if controller.is_some() {
        Taps::Read
    } else {
        Taps::Unread
    };
    let devices = ui::I2cDevices {
        pmic: bus.as_ref().and_then(Pmic::attach),
        bus,
        controller,
    };
    let spawned = std::thread::Builder::new()
        .name("ui".to_owned())
        .stack_size(ui::STACK)
        .spawn(move || {
            let first_shown = || {
                first_shown.send(()).ok();
            };
            let measured = |_| {
                stacks::measure_periodic(Thread::Ui);
            };
            let Err(error) = ui::run_observed(
                panel,
                devices,
                &ui,
                network,
                support_email.as_ref(),
                screen,
                first_shown,
                measured,
            );
            log::warn!("the screen stopped: {}", chain(&error));
        });
    match spawned {
        Ok(_) => taps,
        Err(error) => {
            log::warn!("no screen: starting the UI's thread: {error}");
            Taps::Unread
        }
    }
}

const fn halt_cause(error: &Error) -> HaltCause {
    match error {
        Error::Node(node::Error::FailStopped(_) | node::Error::FailStoppedUnrecorded) => {
            HaltCause::FailStop
        }
        _ => HaltCause::Other,
    }
}

fn halted_on(error: &Error) -> Halt {
    match error {
        Error::Config(_) => Halt::Config,
        Error::DeviceId(_) | Error::Freshness(_) | Error::StartMode(_) => Halt::Freshness,
        Error::Floor(_) => Halt::Floor,
        Error::Node(error) => node::halted_on(error),
        Error::BackupWithheld
        | Error::Nvs(_)
        | Error::Provision(_)
        | Error::Seed(_)
        | Error::SeedStopped(_)
        | Error::SeedUntappable => Halt::Seed,
        _ => Halt::Other,
    }
}

fn diagnostic_code(error: &Error) -> DiagnosticCode {
    match error {
        Error::BackupWithheld | Error::PinDamaged => DiagnosticCode::HaltPinDamaged,
        Error::BootLate { .. } => DiagnosticCode::HaltBootTimeout,
        Error::ClockUnset { .. } | Error::Sntp(_) => DiagnosticCode::HaltClock,
        Error::Config(_) => DiagnosticCode::HaltConfig,
        Error::DeadlineSpawn(_)
        | Error::Halted
        | Error::NamespaceOpen(_)
        | Error::Peripherals(_)
        | Error::Reported(_)
        | Error::RestartsRead(_)
        | Error::Security(_)
        | Error::SetupLeft
        | Error::SetupStopped(_)
        | Error::SetupUntappable
        | Error::Spawn(_)
        | Error::StackConfig(_)
        | Error::StackDefault(_) => DiagnosticCode::HaltOther,
        Error::DeviceId(_) | Error::Freshness(_) | Error::StartMode(_) => {
            DiagnosticCode::HaltFreshness
        }
        Error::EventLoop(_)
        | Error::IpInfo(_)
        | Error::PasswordTooLong
        | Error::RadioLost
        | Error::SsidTooLong { .. }
        | Error::WifiAssociated(_)
        | Error::WifiConfigure(_)
        | Error::WifiConnect(_)
        | Error::WifiDriver(_)
        | Error::WifiNetif(_)
        | Error::WifiRead(_)
        | Error::WifiReasons(_)
        | Error::WifiStart(_)
        | Error::WifiStarted(_)
        | Error::WifiUnaddressed { .. }
        | Error::WifiUnassociated { .. }
        | Error::WifiUnstarted { .. } => DiagnosticCode::HaltWifi,
        Error::Floor(_) => DiagnosticCode::HaltFloor,
        Error::Node(error) => node::diagnostic_code(error),
        Error::Nvs(_)
        | Error::Provision(_)
        | Error::Seed(_)
        | Error::SeedStopped(_)
        | Error::SeedUntappable => DiagnosticCode::HaltSeed,
        #[cfg(feature = "remote")]
        Error::Remote(_) => DiagnosticCode::HaltOther,
        Error::RestartsSpent(inner) | Error::RestartsWrite { failure: inner, .. } => {
            diagnostic_code(inner)
        }
        Error::StartTimeout | Error::StartTimeoutWrite(_) => DiagnosticCode::HaltStartTimeout,
    }
}

const fn failure(error: &Error) -> tender_fw_boot::Failure {
    match error {
        Error::WifiConnect(_) | Error::WifiUnassociated { .. } => {
            tender_fw_boot::Failure::Associate
        }
        _ => tender_fw_boot::Failure::Other,
    }
}

struct Waiting<'a> {
    /// Whether Back leaves setup for the welcome screen, as during onboarding.
    back: bool,
    boot: &'a Boot,
    backer: &'a Backer,
    namespace: &'a Nvs,
    taps: Taps,
}

impl Waiting<'_> {
    /// Shows setup, on `filled` if any, on a started station; Join restarts the board, so it
    /// returns only why setup could not show, was left or went on no longer.
    fn open(
        &self,
        wifi: &mut EspWifi<'static>,
        filled: Option<&Filled>,
        stored: Option<&Stored>,
        gate: &mut PinGate,
    ) -> Error {
        if self.taps == Taps::Unread {
            return Error::SetupUntappable;
        }
        if let Err(error) = self.boot.wait() {
            return error;
        }
        match gate.status(self.boot.mono()) {
            PinStatus::Damaged | PinStatus::Set { .. } | PinStatus::Unknown => {
                self.boot.reporter.report(Report::SetupLocked);
            }
            PinStatus::Unset => {
                let scan = setup::scan(wifi);
                let filled = filled.cloned();
                let back = self.back;
                self.boot
                    .reporter
                    .report(Report::Setup { back, filled, scan });
            }
        }
        match setup::wait(wifi, self, stored, filled, gate) {
            seed::Left::Back => Error::SetupLeft,
            seed::Left::Stopped(stopped) => Error::SetupStopped(stopped),
        }
    }
}

/// Joins with what NVS holds, or opens setup, as spec 02's When setup opens says.
fn join(
    wifi: &mut EspWifi<'static>,
    setup: &Waiting<'_>,
    stored: Option<&Stored>,
    gate: &mut PinGate,
    reason: &Mutex<Option<u16>>,
    power_save: &mut WifiPowerSync,
) -> Result<(), Error> {
    let joining = match Station::from(stored) {
        Station::Join(joining) => joining,
        Station::Setup(asked) => {
            begin(wifi, setup.boot, ClientConfiguration::default(), power_save)?;
            let filled = asked.map(|credentials| Filled {
                credentials: credentials.clone(),
                reason: None,
            });
            return Err(setup.open(wifi, filled.as_ref(), stored, gate));
        }
    };
    begin(wifi, setup.boot, station(&joining.credentials)?, power_save)?;
    if cfg!(feature = "remote") {
        log::info!("joining the stored network");
    } else {
        log::info!("joining {:?}", joining.credentials.ssid.as_str());
    }
    let join = connect(wifi).and_then(|()| wait_for_address(wifi));
    // Must stay before the node starts, or a passing Wi-Fi fault would restart a running node.
    if let Err(error) = join {
        if !tender_fw_boot::opens_setup(joining.proof, failure(&error)) {
            return Err(setup.boot.fail(error));
        }
        log::warn!(
            "{}; credentials that never joined, so opening setup",
            chain(&error)
        );
        // Before the disconnect, whose own event would overwrite it.
        let reason = *reason.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = wifi.disconnect() {
            log::warn!("stopping the station's connect before the scan: {error}");
        }
        let filled = Filled {
            credentials: joining.credentials.clone(),
            reason,
        };
        return Err(setup.open(wifi, Some(&filled), stored, gate));
    }
    Ok(())
}

/// Configures the station and starts it, a start that fails going through [`Boot::fail`].
fn begin(
    wifi: &mut EspWifi<'static>,
    boot: &Boot,
    station: ClientConfiguration,
    power_save: &mut WifiPowerSync,
) -> Result<(), Error> {
    wifi.set_configuration(&Configuration::Client(station))
        .map_err(Error::WifiConfigure)?;
    let power_save_off = start(wifi).map_err(|error| boot.fail(error))?;
    power_save.reset_after_start(power_save_off);
    Ok(())
}

/// The namespace, the PIN's gate and the credentials read from it, then marked proven when that
/// was stored, kept past a halt for the halted screen's Wi-Fi button.
struct Held {
    config: Box<LoadedConfig>,
    gate: PinGate,
    namespace: Nvs,
    stored: Option<Stored>,
    sweep: SweepPersistence,
}

/// Must follow a report, as the screen shows nothing before one.
fn pass_trial(shown: &Receiver<()>) {
    match shown.recv_timeout(FIRST_FRAME) {
        Ok(()) => trial::pass(),
        Err(RecvTimeoutError::Disconnected) => {
            log::warn!("no screen, so not marking this image valid");
        }
        Err(RecvTimeoutError::Timeout) => {
            log::warn!("no frame shown in {FIRST_FRAME:?}, so not marking this image valid");
        }
    }
}

/// Why `bring_up` stopped, and what of the namespace and the station it had brought up.
enum HaltOutcome {
    /// After it read the credentials, with the station if it and its disconnect subscription came
    /// up.
    Held {
        error: Error,
        held: Box<Held>,
        link: Option<Link>,
    },
    /// Before it had read the credentials.
    Unheld(Error),
}

// Kept out of `main` so its frame stays under `bring_up`'s allowlist entry (`just frames`).
#[inline(never)]
fn bring_up(
    modem: Modem<'static>,
    boot: &Arc<Boot>,
    backer: &Backer,
    taps: Taps,
    shown: &Receiver<()>,
    loaded: Loaded,
    outboxes: &mut Outboxes,
) -> HaltOutcome {
    let (mut held, start) = match read(boot, shown, loaded) {
        Ok(read) => read,
        Err(error) => return HaltOutcome::Unheld(error),
    };
    if check_start_timeout(&held.namespace, matches!(start, Start::Node(..))) {
        return HaltOutcome::Held {
            error: Error::StartTimeout,
            held,
            link: None,
        };
    }
    let provision = match start {
        Start::Node(provision, cell) => (provision, cell),
        Start::Setup(opens) => {
            let mut link = None;
            let Err(error) = set_up_board(modem, boot, backer, &mut held, &mut link, taps, opens);
            return HaltOutcome::Held { error, held, link };
        }
        Start::Withheld => {
            return HaltOutcome::Held {
                error: Error::BackupWithheld,
                held,
                link: None,
            };
        }
    };
    let mut link = match Link::up(modem) {
        Ok(link) => link,
        Err(error) => {
            return HaltOutcome::Held {
                error,
                held,
                link: None,
            };
        }
    };
    let Err(error) = run(
        boot, backer, &mut held, &mut link, provision, taps, outboxes,
    );
    HaltOutcome::Held {
        error,
        held,
        link: Some(link),
    }
}

// Kept out of `bring_up`, which is near its 3072 B frame limit (`just frames`).
#[inline(never)]
fn read(boot: &Boot, shown: &Receiver<()>, loaded: Loaded) -> Result<(Box<Held>, Start), Error> {
    let (loaded_config, loaded_freshness) = match loaded {
        Loaded::Ready { config, freshness } => (config, freshness),
        Loaded::Refused(error) => return Err(Error::Security(error)),
    };
    let nvs = nvs::open_default().map_err(Error::Nvs)?;
    let namespace = EspNvs::new(nvs.clone(), NAMESPACE, true).map_err(Error::NamespaceOpen)?;
    floor::raise(&namespace).map_err(Error::Floor)?;
    let preferences = mode::read(&namespace);
    boot.note_preferences(preferences);
    boot.reporter.preferences(preferences);
    boot.step(Step::Wifi)?;
    pass_trial(shown);
    // After the trial mark, so a card-updated image is kept; before the seed and the restart count.
    let config = loaded_config.map_err(Error::Config)?;
    let partition = loaded_freshness.map_err(Error::Freshness)?;
    log::info!(
        "config: network={} esplora={} rgs={} vss={} lsp={}",
        config.network,
        config.esplora_url,
        config.rgs_url,
        config.vss_url,
        config.lsp,
    );
    boot.reporter.time_zone(time_zone::read(&namespace));
    let seed = seed::read(&namespace).map_err(Error::Seed)?;
    let gate = pin::read(
        &namespace,
        seed.as_ref().map(|stored| stored.entropy.reveal()),
        boot.mono(),
    );
    boot.reporter
        .pin_mandatory(pin::POLICY == PinPolicy::MandatoryBound);
    boot.publish_pin(&gate);
    // Its thread's stack, and this task's NVS writes, have to stay in internal RAM.
    let cell = NvsFreshnessCell::spawn(partition, nvs.clone()).map_err(Error::Freshness)?;
    let device_id = freshness::device_id(&namespace).map_err(Error::DeviceId)?;
    let start = found(
        &namespace,
        &config,
        cell,
        device_id,
        seed,
        gate.status(boot.mono()),
        &boot.reporter,
    )?;
    if let Start::Node(provision, cell) = &start {
        freshness::settle_new_store(&namespace, cell, &provision.identity())
            .map_err(Error::StartMode)?;
    }
    match Count::open(EspNvs::new(nvs, NAMESPACE, true).map_err(Error::NamespaceOpen)?) {
        Ok(count) => boot.count.set(count).ok(),
        Err(error) => {
            log::warn!("booting without restarts: {}", chain(&error));
            None
        }
    };
    let wallet_id = match &start {
        Start::Node(provision, _) => Some(SweepWalletId(provision.identity().to_bytes())),
        Start::Setup(_) | Start::Withheld => None,
    };
    let (sweep_state, sweep_err) = SweepPersistence::load_and_repair(
        &sweep::SweepNvs(&namespace),
        wallet_id,
        matches!(gate.status(boot.mono()), PinStatus::Set { .. }),
        preferences.mode == DeviceMode::Merchant,
    );
    if let Some(error) = sweep_err {
        sweep::log_load_error(&error);
    }
    boot.step(Step::Wifi)?;
    let stored = stored(&namespace)?;
    let held = Held {
        config,
        gate,
        namespace,
        stored,
        sweep: sweep_state,
    };
    Ok((Box::new(held), start))
}

/// Reads how the node takes its store's lease, using up a takeover request, so it comes once the
/// node is about to start. The caller's stack must be in internal RAM, as this writes NVS.
// Kept out of `bring_up`, which is near its 3072 B frame limit (`just frames`).
#[inline(never)]
fn ready(
    namespace: &Nvs,
    provision: Box<node::Provision>,
    cell: &NvsFreshnessCell,
) -> Result<Box<node::Ready>, Error> {
    let start_mode =
        freshness::start_mode(namespace, cell, &provision.identity()).map_err(Error::StartMode)?;
    Ok(Box::new(node::Ready {
        provision: *provision,
        start_mode,
    }))
}

#[expect(clippy::too_many_lines, reason = "linear boot sequence to node spawn")]
fn run(
    boot: &Arc<Boot>,
    backer: &Backer,
    held: &mut Held,
    link: &mut Link,
    (provision, cell): (Box<node::Provision>, NvsFreshnessCell),
    taps: Taps,
    outboxes: &mut Outboxes,
) -> Result<Infallible, Error> {
    let Link {
        reason,
        wifi,
        power_save,
        ..
    } = link;
    let setup = Waiting {
        back: false,
        boot,
        backer,
        namespace: &held.namespace,
        taps,
    };

    join(
        wifi,
        &setup,
        held.stored.as_ref(),
        &mut held.gate,
        reason,
        power_save,
    )?;
    prove(&held.namespace, &mut held.stored);
    let ip = wifi.sta_netif().get_ip_info().map_err(Error::IpInfo)?;
    log::info!("joined, address {}", ip.ip);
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
    let mut rates = Rates::new(provision.network());
    let ready = ready(&held.namespace, provision, &cell)?;
    drop(cell);
    psram::spawn_threads_in_psram(c"node").map_err(Error::StackConfig)?;
    let (done, ended) = mpsc::sync_channel::<Infallible>(0);
    let (forward, asks) = asks::line();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop_flag);
    let offline = Arc::new(AtomicBool::new(false));
    let noted = Arc::clone(&offline);
    let pin_set = matches!(held.gate.status(boot.mono()), PinStatus::Set { .. });
    let merchant_mode = mode::read(&held.namespace).mode == DeviceMode::Merchant;
    boot.reporter.sweep_configured(held.sweep.is_configured());
    let sweep_control = Arc::new(SweepControl::new(
        held.sweep.active_target(pin_set, merchant_mode).cloned(),
    ));
    let pending_sweep = Arc::new(PendingSweep::default());
    let sweep_input = SweepInput {
        control: Arc::clone(&sweep_control),
        holds_sweeps: Arc::clone(&boot.screen.holds_sweeps),
        pending: Arc::clone(&pending_sweep),
    };
    let fail_stop = boot.fail_stop.clone();
    let ran = Arc::clone(boot);
    let halted_boot = Arc::clone(boot);
    let halting = Arc::clone(boot);
    let ui = EspUi {
        answerer: backer.answerer(),
        reporter: boot.reporter.clone(),
    };
    let node = std::thread::Builder::new()
        .stack_size(NODE_STACK)
        .spawn(move || {
            // Not `let _ =`, which drops it now: its drop as the thread ends tells main.
            let _done = done;
            node::run(
                *ready,
                &EspHost,
                &ui,
                &asks,
                &stopping,
                &noted,
                node::Hooks {
                    fail_stop,
                    halted: || !halted_boot.goes_on(),
                    halting: |error| halting.halt_node(error),
                    started: || ran.ran(),
                    sweep: sweep_input,
                },
            )
        })
        .map_err(Error::Spawn)?;
    let begun = Instant::now();
    let mut checked = begun;
    let mut watch = LinkWatch::default();
    let mut update_stop = UpdateStop::Idle;
    while !matches!(ended.try_recv(), Err(TryRecvError::Disconnected)) {
        check_update_stop_cap(update_stop, begun);
        stacks::measure_periodic(Thread::Main);
        if checked.elapsed() >= LINK_CHECK {
            // A rejoin would cut the writes of a node stopping for an update.
            let lost = update_stop == UpdateStop::Idle && offline.load(Ordering::Relaxed);
            rates.link(keep_up(wifi, lost, &mut watch, begun.elapsed()));
            checked = Instant::now();
        }
        sync_power_save(power_save, update_stop, boot, &offline, begun);
        rates.follow(boot, update_stop);
        let mut update = UpdateControl {
            begun,
            flag: &stop_flag,
            state: &mut update_stop,
        };
        let sweep_handles = SweepHandles {
            control: &sweep_control,
            pending: &pending_sweep,
        };
        serve(
            wifi,
            backer,
            &forward,
            sweep_handles,
            outboxes,
            held,
            boot,
            &mut update,
        );
    }
    Err(finish_node(node, update_stop, boot, &held.namespace))
}

/// Reads and erases the one-shot `start_to` marker; returns whether this boot should halt now.
// Kept out of `bring_up`, which is near its 3072 B frame limit (`just frames`).
#[inline(never)]
fn check_start_timeout(namespace: &Nvs, is_node: bool) -> bool {
    let marked = match namespace.get_u8(START_TIMEOUT_KEY) {
        Ok(Some(_)) => {
            if let Err(error) = namespace.remove(START_TIMEOUT_KEY) {
                log::warn!("erasing NVS key {NAMESPACE:?}/{START_TIMEOUT_KEY:?}: {error}");
            }
            true
        }
        Ok(None) => false,
        Err(error) => {
            log::warn!("reading NVS key {NAMESPACE:?}/{START_TIMEOUT_KEY:?}: {error}");
            false
        }
    };
    is_node && tender_fw_boot::halt_after_start_timeout(marked, this_boot())
}

/// Main's side of the rate fetcher.
struct Rates {
    link_up: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    unstarted: bool,
}

impl Rates {
    /// For a station that has joined. On regtest nothing is fetched, as it reaches nothing outside
    /// its own network.
    fn new(network: tender_fw_config::Network) -> Self {
        Self {
            link_up: Arc::new(AtomicBool::new(true)),
            stopping: Arc::new(AtomicBool::new(false)),
            unstarted: network != tender_fw_config::Network::Regtest,
        }
    }

    fn link(&self, up: bool) {
        self.link_up.store(up, Ordering::Release);
    }

    /// Starts the fetcher once the node runs, and tells it once no new fetch may start.
    #[inline(never)]
    fn follow(&mut self, boot: &Boot, update_stop: UpdateStop) {
        if update_stop != UpdateStop::Idle || !boot.goes_on() {
            self.stop();
        }
        if !self.unstarted || *boot.phase() != Phase::Running {
            return;
        }
        self.unstarted = false;
        let gates = rate::Gates {
            active_fiat: Arc::clone(&boot.active_fiat),
            link_up: Arc::clone(&self.link_up),
            screen_awake: Arc::clone(&boot.screen.awake),
            stopping: Arc::clone(&self.stopping),
        };
        if let Err(error) = rate::start(gates, boot.reporter.clone()) {
            log::warn!("fetching no exchange rates: {}", chain(&error));
        }
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }
}

/// Main stops following the node only once it has ended.
impl Drop for Rates {
    fn drop(&mut self) {
        self.stop();
    }
}

struct UpdateControl<'a> {
    begun: Instant,
    flag: &'a AtomicBool,
    state: &'a mut UpdateStop,
}

#[inline(never)]
fn check_update_stop_cap(update_stop: UpdateStop, begun: Instant) {
    if update_stop.check_cap(begun.elapsed()) == StopCap::TimedOut {
        log::warn!("node did not stop within {STOP_LIMIT:?} for the updater; restarting anyway");
        restart_into_updater();
    }
}

#[inline(never)]
fn finish_node(
    node: std::thread::JoinHandle<node::RunEnd>,
    update_stop: UpdateStop,
    boot: &Boot,
    namespace: &Nvs,
) -> Error {
    let ended = node
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    match update_stop.after_join(ended) {
        AfterJoin::Halt(token) => Error::Reported(token),
        AfterJoin::Restart => {
            log::info!("node stopped");
            restart_into_updater()
        }
        AfterJoin::RestartAfterHalt => {
            log::warn!("node halted while stopping for the updater; restarting anyway");
            restart_into_updater()
        }
        AfterJoin::StartTimedOut => boot.restart_after_start_timeout(namespace),
    }
}

/// Latest send, PIN, and auto-sweep answers retained while the UI answer slot is full.
#[derive(Default)]
struct Outboxes {
    pin: Outbox<Answer>,
    send: Outbox<Answer>,
    sweep: Outbox<Answer>,
}

impl Outboxes {
    /// Sends the head of each, except that after a fail-stop the send's answers are dropped:
    /// the halt takes precedence, while the halted screen still needs its PIN answers.
    #[inline(never)]
    fn flush(&mut self, backer: &Backer, fail_stopped: bool) {
        for (outbox, dropped) in [
            (&mut self.pin, false),
            (&mut self.send, fail_stopped),
            (&mut self.sweep, fail_stopped),
        ] {
            // `Err` only says the answers were dropped.
            let _ = outbox.flush_unless_halted(
                || dropped.then_some(()),
                |answer| Sent::from(backer.answer(answer.clone())),
            );
        }
    }

    /// Sends `answer`, holding one to a send, PIN, or auto-sweep request until it crosses.
    #[inline(never)]
    fn answer(&mut self, backer: &Backer, fail_stopped: bool, answer: Answer) {
        let held = match &answer {
            Answer::Acknowledge(_)
            | Answer::Activity { .. }
            | Answer::Address(_)
            | Answer::BackupConfirmed(_)
            | Answer::Create(_)
            | Answer::EstimatedFee { .. }
            | Answer::Import(_)
            | Answer::Invoice { .. }
            | Answer::Invoiced { .. }
            | Answer::Join(_)
            | Answer::OnchainCustomPreflight { .. }
            | Answer::OnchainTiersPreflight { .. }
            | Answer::Parsed { .. }
            | Answer::Recovery(_)
            | Answer::Saved(_)
            | Answer::Scan(_)
            | Answer::SeedForBackup(_)
            | Answer::Setup(_)
            | Answer::Update(_) => None,
            Answer::PinRemoved { ticket, .. }
            | Answer::PinSet { ticket, .. }
            | Answer::PinVerified { ticket, .. }
            | Answer::SetupUnlocked { ticket, .. } => Some((&mut self.pin, *ticket)),
            Answer::BumpRead { ticket, .. }
            | Answer::Bumped { ticket, .. }
            | Answer::LightningPrepared { ticket, .. }
            | Answer::Sent { ticket, .. } => Some((&mut self.send, *ticket)),
            Answer::SweepChanged { ticket, .. }
            | Answer::SweepResolved { ticket, .. }
            | Answer::SweepState { ticket, .. }
            | Answer::SweepTriggered { ticket, .. } => Some((&mut self.sweep, *ticket)),
        };
        let Some((outbox, ticket)) = held else {
            if let Err(error) = backer.answer(answer) {
                log::warn!("answering the UI: {error}");
            }
            return;
        };
        outbox.supersede(ticket);
        if let Err(error) = outbox.offer(ticket, answer) {
            log::warn!("holding an answer: {error}");
        }
        self.flush(backer, fail_stopped);
    }
}

#[derive(Clone, Copy)]
struct SweepHandles<'a> {
    control: &'a SweepControl,
    pending: &'a PendingSweep,
}

/// Answers one of the UI's requests, if any comes within [`POLL`], while the node runs: an
/// activity page, address, invoice, parse, or send from the node, the rest from main, which owns
/// Wi-Fi, NVS and `otadata` (specs 02, 04 and 07). While stopping for an update, refuses requests
/// without forwarding; after a halt, answers as [`halted_answer`] does (serving PIN verify,
/// `SaveTimeZone`, Setup, halted recovery, and Update only).
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "serves running requests across Wi-Fi, node, sweep control, and NVS"
)]
#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn serve(
    wifi: &mut EspWifi<'static>,
    backer: &Backer,
    forward: &Asker<node::NodeAsk>,
    sweep_handles: SweepHandles<'_>,
    outboxes: &mut Outboxes,
    held: &mut Held,
    boot: &Boot,
    update: &mut UpdateControl<'_>,
) {
    outboxes.flush(backer, boot.fail_stop.is_set());
    let request = match backer.request(POLL) {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(ui::Stopped) => {
            std::thread::sleep(POLL);
            return;
        }
    };
    pin::heard(&mut held.gate, &request);
    match update.state.incoming(&request) {
        Incoming::Refuse(Some(answer)) => {
            outboxes.answer(backer, boot.fail_stop.is_set(), answer);
            return;
        }
        Incoming::Refuse(None) => return,
        Incoming::Serve => {}
    }
    if !boot.goes_on() {
        if let Some(answer) = halted_answer(&request, Some(held), boot) {
            outboxes.answer(backer, boot.fail_stop.is_set(), answer);
        }
        return;
    }
    if let Some(refused) = pin::refusal(&held.gate, &request) {
        outboxes.answer(backer, boot.fail_stop.is_set(), refused);
        return;
    }
    let namespace = &held.namespace;
    let stored = held.stored.as_ref();
    let answer = match request {
        Request::Acknowledge(_) | Request::ConfirmSeedBackup(_) | Request::FinishOnboarding => {
            Some(Answer::Acknowledge(NoStore::Elsewhere(Elsewhere::Running)))
        }
        Request::Activity { cursor, ticket } => forward
            .ask(node::NodeAsk::Activity { cursor, ticket })
            .err()
            .map(|error| Answer::Activity {
                page: Err(NoActivity::Unsent(error)),
                ticket,
            }),
        Request::Address => forward
            .ask(node::NodeAsk::Address)
            .err()
            .map(|error| Answer::Address(Err(NoAddress::Unsent(error)))),
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SkipPin => Some(Answer::Saved(Err(NoSave::Elsewhere(Elsewhere::Running)))),
        Request::BumpOnchain {
            fee_rate,
            id,
            ticket,
            ..
        } => {
            if let Err(error) = forward.ask(node::NodeAsk::BumpOnchain {
                fee_rate,
                id,
                ticket,
            }) {
                log::warn!("forwarding onchain fee bump to the node: {error}");
                Some(Answer::Bumped {
                    outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::Unsent(error)),
                    ticket,
                })
            } else {
                None
            }
        }
        Request::CancelSweepResolve => {
            sweep_handles.pending.clear_and_cancel();
            forward.wake();
            None
        }
        Request::ConfirmRunningBackup { entropy, .. } => {
            Some(Answer::BackupConfirmed(seed::confirm(namespace, &entropy)))
        }
        Request::Create(_) | Request::CreateMerchantSeed => {
            Some(Answer::Create(Err(NoCreate::Elsewhere(Elsewhere::Running))))
        }
        Request::EstimateFee {
            max_fee,
            parse_ticket,
            target,
            ticket,
            ..
        } => forward_estimate(
            forward,
            ticket,
            node::NodeAsk::EstimateFee {
                max_fee,
                parse_ticket,
                target,
                ticket,
            },
        ),
        Request::ForceTakeover { .. } | Request::StartFreshStore { .. } => {
            Some(Answer::Recovery(NoRecovery::Elsewhere(Elsewhere::Running)))
        }
        Request::Import(_) => Some(Answer::Import(NoStore::Elsewhere(Elsewhere::Running))),
        Request::Invoice { ticket, amount } => forward
            .ask(node::NodeAsk::Invoice { ticket, amount })
            .err()
            .map(|error| Answer::Invoice {
                ticket,
                invoice: Err(NoInvoice::Unsent(error)),
            }),
        Request::Join { credentials, .. } => {
            Some(setup::join(namespace, credentials, stored, || boot.zero()))
        }
        Request::ParseInvoice { raw, ticket, .. } => forward
            .ask(node::NodeAsk::ParseInvoice { raw, ticket })
            .err()
            .map(|error| Answer::Parsed {
                parsed: Err(NoParse::Unsent(error)),
                ticket,
            }),
        Request::PreflightOnchainCustom {
            amount,
            duplicate,
            parse_ticket,
            rate,
            ticket,
            ..
        } => {
            if let Err(error) = forward.ask(node::NodeAsk::PreflightOnchainCustom {
                amount,
                duplicate,
                parse_ticket,
                rate,
                ticket,
            }) {
                log::warn!("forwarding custom onchain preflight to the node: {error}");
                Some(Answer::OnchainCustomPreflight {
                    outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
                    ticket,
                })
            } else {
                None
            }
        }
        Request::PreflightOnchainTiers {
            amount,
            duplicate,
            parse_ticket,
            ticket,
            ..
        } => {
            if let Err(error) = forward.ask(node::NodeAsk::PreflightOnchainTiers {
                amount,
                duplicate,
                parse_ticket,
                ticket,
            }) {
                log::warn!("forwarding tiered onchain preflight to the node: {error}");
                Some(Answer::OnchainTiersPreflight {
                    outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
                    ticket,
                })
            } else {
                None
            }
        }
        Request::PrepareBolt11SendAll {
            parse_ticket,
            ticket,
            ..
        } => {
            if let Err(error) = forward.ask(node::NodeAsk::PrepareBolt11SendAll {
                parse_ticket,
                ticket,
            }) {
                log::warn!("forwarding bolt11 send-all prepare to the node: {error}");
                Some(Answer::LightningPrepared {
                    outcome: Err(tender_fw_ui::NoPrepare::Unsent(error)),
                    ticket,
                })
            } else {
                None
            }
        }
        Request::PrepareLnurl {
            amount,
            parse_ticket,
            ticket,
            ..
        } => {
            if let Err(error) = forward.ask(node::NodeAsk::PrepareLnurl {
                amount,
                parse_ticket,
                ticket,
            }) {
                log::warn!("forwarding lnurl prepare to the node: {error}");
                Some(Answer::LightningPrepared {
                    outcome: Err(tender_fw_ui::NoPrepare::Unsent(error)),
                    ticket,
                })
            } else {
                None
            }
        }
        Request::ReadBump { id, ticket } => {
            if let Err(error) = forward.ask(node::NodeAsk::ReadBump { id, ticket }) {
                log::warn!("forwarding bump read to the node: {error}");
                Some(Answer::BumpRead {
                    outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::Unsent(
                        error,
                    )),
                    ticket,
                })
            } else {
                None
            }
        }
        Request::ReadSeedForBackup { .. } => Some(Answer::SeedForBackup(seed::owed(
            namespace,
            &mut held.gate,
            boot,
        ))),
        Request::ReadSweep { ticket, .. } => {
            let pin_set = matches!(held.gate.status(boot.mono()), PinStatus::Set { .. });
            let merchant = mode::read(namespace).mode == DeviceMode::Merchant;
            let config =
                held.sweep
                    .ui_config(pin_set, merchant, sweep_handles.control.live_status());
            Some(Answer::SweepState {
                outcome: Ok(config),
                ticket,
            })
        }
        Request::RemovePin { epoch, ticket } => {
            let outcome = pin::remove(namespace, &mut held.gate, &mut held.sweep, epoch, || {
                sweep_handles.pending.clear_and_cancel();
                let _ = sweep_handles.control.publish_policy(SweepPolicy::Paused);
                forward.wake();
            });
            boot.publish_pin(&held.gate);
            Some(Answer::PinRemoved { outcome, ticket })
        }
        Request::RemoveSweep { ticket, .. } => Some(remove_sweep(
            boot,
            namespace,
            &mut held.sweep,
            sweep_handles,
            forward,
            ticket,
        )),
        Request::ResolveSweep {
            epoch,
            target,
            ticket,
        } => resolve_sweep(
            namespace,
            &held.sweep,
            sweep_handles,
            forward,
            epoch,
            target.as_str(),
            ticket,
        ),
        Request::SaveSweep {
            epoch,
            resolve_ticket,
            ticket,
        } => Some(save_sweep(
            boot,
            namespace,
            &mut held.sweep,
            sweep_handles,
            forward,
            epoch,
            resolve_ticket,
            ticket,
        )),
        Request::SaveTimeZone { offset } => {
            time_zone::save(namespace, offset);
            None
        }
        Request::Scan { .. } => {
            // ESP-IDF refuses a scan while the station connects (spec 02, External evidence).
            if !wifi.driver().is_sta_connected().unwrap_or(false)
                && let Err(error) = wifi.disconnect()
            {
                log::warn!("stopping the station's rejoin before the scan: {error}");
            }
            Some(Answer::Scan(setup::scan(wifi)))
        }
        Request::Send {
            consent,
            max_fee,
            parse_ticket,
            ticket,
            ..
        } => forward_send(
            forward,
            &mut outboxes.send,
            ticket,
            node::NodeAsk::Send {
                consent,
                max_fee,
                parse_ticket,
                ticket,
            },
        ),
        Request::SendOnchain {
            amount,
            duplicate,
            fee_rate,
            parse_ticket,
            ticket,
            ..
        } => forward_send(
            forward,
            &mut outboxes.send,
            ticket,
            node::NodeAsk::SendOnchain {
                order: OnchainOrder {
                    amount,
                    duplicate,
                    fee_rate,
                },
                parse_ticket,
                ticket,
            },
        ),
        Request::SetBalanceDisplay { balance, .. } => {
            Some(save_setting(boot, namespace, Preference::Balance(balance)))
        }
        Request::SetCurrency { currency, .. } => Some(save_setting(
            boot,
            namespace,
            Preference::Currency(currency),
        )),
        Request::SetMode { mode, .. } => {
            let pin_set = matches!(held.gate.status(boot.mono()), PinStatus::Set { .. });
            Some(save_mode(
                boot,
                namespace,
                &mut held.sweep,
                pin_set,
                mode,
                || {
                    sweep_handles.pending.clear_and_cancel();
                    let _ = sweep_handles.control.publish_policy(SweepPolicy::Paused);
                    forward.wake();
                },
            ))
        }
        Request::SetPin { epoch, pin, ticket } => {
            let merchant_mode = mode::read(namespace).mode == DeviceMode::Merchant;
            let outcome = pin::set(
                namespace,
                &mut held.gate,
                &mut held.sweep,
                merchant_mode,
                epoch,
                &pin,
            );
            boot.publish_pin(&held.gate);
            Some(Answer::PinSet { outcome, ticket })
        }
        Request::SetQrOrientation { orientation, .. } => Some(save_setting(
            boot,
            namespace,
            Preference::QrOrientation(orientation),
        )),
        Request::SetSweepEnabled {
            enabled, ticket, ..
        } => Some(set_sweep_enabled(
            boot,
            namespace,
            &held.gate,
            &mut held.sweep,
            sweep_handles,
            forward,
            enabled,
            ticket,
        )),
        Request::Setup { .. } => Some(setup::ask(namespace, stored, || boot.zero())),
        Request::SweepNow { ticket, .. } => Some(trigger_sweep_now(
            namespace,
            &held.sweep,
            sweep_handles,
            forward,
            ticket,
        )),
        Request::UnlockSetup { ticket, .. } => Some(Answer::SetupUnlocked {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Running)),
            ticket,
        }),
        Request::Update { .. } => start_update(boot, forward, update),
        Request::VerifyPin { epoch, pin, ticket } => {
            let outcome = pin::verify(namespace, &mut held.gate, epoch, &pin, boot.mono());
            boot.publish_pin(&held.gate);
            Some(Answer::PinVerified { outcome, ticket })
        }
    };
    if let Some(answer) = answer {
        outboxes.answer(backer, boot.fail_stop.is_set(), answer);
    }
}

/// Stores a mode change while the node runs, ensuring pending auto-sweep repair or durable
/// disablement before writing `mode`, and tells the rate fetcher of it.
#[inline(never)]
fn save_mode(
    boot: &Boot,
    namespace: &Nvs,
    sweep_state: &mut SweepPersistence,
    pin_set: bool,
    mode: DeviceMode,
    on_revoke: impl FnOnce(),
) -> Answer {
    let saved = mode::save_mode(namespace, sweep_state, pin_set, mode, on_revoke);
    if saved.is_ok() {
        boot.note_preferences(mode::read(namespace));
    }
    Answer::Saved(saved)
}

#[inline(never)]
fn resolve_sweep(
    namespace: &Nvs,
    sweep_state: &SweepPersistence,
    handles: SweepHandles<'_>,
    forward: &Asker<node::NodeAsk>,
    epoch: tender_fw_ui::PinEpoch,
    raw_target: &str,
    ticket: Ticket,
) -> Option<Answer> {
    if mode::read(namespace).mode != DeviceMode::Merchant {
        return Some(Answer::SweepResolved {
            outcome: Err(NoSweep::NotMerchant),
            ticket,
        });
    }
    if sweep_state.has_repair_failure() {
        return Some(Answer::SweepResolved {
            outcome: Err(NoSweep::Storage),
            ticket,
        });
    }
    let target = match SweepTarget::new(raw_target.to_owned()) {
        Ok(target) => target,
        Err(tender_fw_boot::sweep::TargetError::TooLong { .. }) => {
            return Some(Answer::SweepResolved {
                outcome: Err(NoSweep::TooLong),
                ticket,
            });
        }
        Err(_) => {
            return Some(Answer::SweepResolved {
                outcome: Err(NoSweep::InvalidAddress),
                ticket,
            });
        }
    };
    handles.pending.clear_for_new_resolve();
    let policy_gen = handles.control.generation();
    match forward.ask(node::NodeAsk::ResolveSweep {
        epoch,
        policy_gen,
        target,
        ticket,
    }) {
        Ok(()) => None,
        Err(error) => Some(Answer::SweepResolved {
            outcome: Err(NoSweep::Unsent(error)),
            ticket,
        }),
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "persists validated sweep target and activates live policy"
)]
fn save_sweep(
    boot: &Boot,
    namespace: &Nvs,
    sweep_state: &mut SweepPersistence,
    handles: SweepHandles<'_>,
    forward: &Asker<node::NodeAsk>,
    epoch: tender_fw_ui::PinEpoch,
    resolve_ticket: Ticket,
    ticket: Ticket,
) -> Answer {
    if mode::read(namespace).mode != DeviceMode::Merchant {
        return Answer::SweepChanged {
            outcome: Err(NoSweep::NotMerchant),
            ticket,
        };
    }
    if sweep_state.has_repair_failure() {
        return Answer::SweepChanged {
            outcome: Err(NoSweep::Storage),
            ticket,
        };
    }
    let policy_gen = handles.control.generation();
    let Some(target) = handles
        .pending
        .take_matching(resolve_ticket, epoch, policy_gen)
    else {
        return Answer::SweepChanged {
            outcome: Err(NoSweep::Stale),
            ticket,
        };
    };
    let nvs = sweep::SweepNvs(namespace);
    let saved = match sweep_state.save_target(&nvs, target.clone(), true) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(error) => {
            let _ = sweep::io_reason(&error);
            return Answer::SweepChanged {
                outcome: Err(NoSweep::Storage),
                ticket,
            };
        }
    };
    if !saved {
        return Answer::SweepChanged {
            outcome: Err(NoSweep::Storage),
            ticket,
        };
    }
    let (_, in_flight) = handles.control.publish_policy(SweepPolicy::Active {
        generation: 0,
        target,
    });
    forward.wake();
    boot.reporter.sweep_configured(sweep_state.is_configured());
    let config = sweep_state.ui_config(true, true, handles.control.live_status());
    Answer::SweepChanged {
        outcome: Ok(SweepChanged { config, in_flight }),
        ticket,
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "pauses or resumes auto-sweep across NVS and live policy control"
)]
fn set_sweep_enabled(
    boot: &Boot,
    namespace: &Nvs,
    gate: &PinGate,
    sweep_state: &mut SweepPersistence,
    handles: SweepHandles<'_>,
    forward: &Asker<node::NodeAsk>,
    enabled: bool,
    ticket: Ticket,
) -> Answer {
    let merchant = mode::read(namespace).mode == DeviceMode::Merchant;
    let pin_set = matches!(gate.status(boot.mono()), PinStatus::Set { .. });
    if enabled {
        if !merchant {
            return Answer::SweepChanged {
                outcome: Err(NoSweep::NotMerchant),
                ticket,
            };
        }
        if sweep_state.has_repair_failure() {
            return Answer::SweepChanged {
                outcome: Err(NoSweep::Storage),
                ticket,
            };
        }
        let nvs = sweep::SweepNvs(namespace);
        let record = match sweep_state.set_enabled(&nvs, true) {
            Ok(Some(record)) => record,
            Ok(None) => {
                return Answer::SweepChanged {
                    outcome: Err(NoSweep::NotSet),
                    ticket,
                };
            }
            Err(error) => {
                let _ = sweep::io_reason(&error);
                return Answer::SweepChanged {
                    outcome: Err(NoSweep::Storage),
                    ticket,
                };
            }
        };
        let (_, in_flight) = handles.control.publish_policy(SweepPolicy::Active {
            generation: 0,
            target: record.target,
        });
        forward.wake();
        let config = sweep_state.ui_config(pin_set, merchant, handles.control.live_status());
        Answer::SweepChanged {
            outcome: Ok(SweepChanged { config, in_flight }),
            ticket,
        }
    } else {
        handles.pending.clear_and_cancel();
        let (_, in_flight) = handles.control.publish_policy(SweepPolicy::Paused);
        forward.wake();
        let nvs = sweep::SweepNvs(namespace);
        match sweep_state.set_enabled(&nvs, false) {
            Ok(Some(_)) => {
                let config =
                    sweep_state.ui_config(pin_set, merchant, handles.control.live_status());
                Answer::SweepChanged {
                    outcome: Ok(SweepChanged { config, in_flight }),
                    ticket,
                }
            }
            Ok(None) => Answer::SweepChanged {
                outcome: Err(NoSweep::NotSet),
                ticket,
            },
            Err(error) => {
                let _ = sweep::io_reason(&error);
                Answer::SweepChanged {
                    outcome: Err(NoSweep::Storage),
                    ticket,
                }
            }
        }
    }
}

#[inline(never)]
fn remove_sweep(
    boot: &Boot,
    namespace: &Nvs,
    sweep_state: &mut SweepPersistence,
    handles: SweepHandles<'_>,
    forward: &Asker<node::NodeAsk>,
    ticket: Ticket,
) -> Answer {
    handles.pending.clear_and_cancel();
    let (_, in_flight) = handles.control.publish_policy(SweepPolicy::Off);
    forward.wake();
    let nvs = sweep::SweepNvs(namespace);
    if let Err(error) = sweep_state.remove(&nvs) {
        let _ = sweep::io_reason(&error);
        return Answer::SweepChanged {
            outcome: Err(NoSweep::Storage),
            ticket,
        };
    }
    boot.reporter.sweep_configured(sweep_state.is_configured());
    Answer::SweepChanged {
        outcome: Ok(SweepChanged {
            config: SweepConfig::Off,
            in_flight,
        }),
        ticket,
    }
}

#[inline(never)]
fn trigger_sweep_now(
    namespace: &Nvs,
    sweep_state: &SweepPersistence,
    handles: SweepHandles<'_>,
    forward: &Asker<node::NodeAsk>,
    ticket: Ticket,
) -> Answer {
    if mode::read(namespace).mode != DeviceMode::Merchant {
        return Answer::SweepTriggered {
            outcome: Err(NoSweep::NotMerchant),
            ticket,
        };
    }
    if sweep_state.has_repair_failure() {
        return Answer::SweepTriggered {
            outcome: Err(NoSweep::Storage),
            ticket,
        };
    }
    let outcome = if handles.control.request_manual_sweep() {
        forward.wake();
        Ok(())
    } else {
        Err(NoSweep::NotSet)
    };
    Answer::SweepTriggered { outcome, ticket }
}

/// Stores a setting changed while the node runs, and tells the rate fetcher of it.
#[inline(never)]
fn save_setting(boot: &Boot, namespace: &Nvs, preference: Preference) -> Answer {
    let saved = mode::save(namespace, preference);
    if saved.is_ok() {
        boot.note_preferences(mode::read(namespace));
    }
    Answer::Saved(saved)
}

/// Forwards `ask`, the estimate for `ticket`, answering unavailable if the node cannot take it.
fn forward_estimate(
    forward: &Asker<node::NodeAsk>,
    ticket: Ticket,
    ask: node::NodeAsk,
) -> Option<Answer> {
    forward.ask(ask).err().map(|error| {
        log::warn!(
            "forwarding the fee estimate for ticket {}: {error}",
            ticket.0
        );
        Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket,
        }
    })
}

/// Forwards `ask`, the send for `ticket`, answering refused if the node cannot take it.
fn forward_send(
    forward: &Asker<node::NodeAsk>,
    send_outbox: &mut Outbox<Answer>,
    ticket: Ticket,
    ask: node::NodeAsk,
) -> Option<Answer> {
    send_outbox.supersede(ticket);
    forward.ask(ask).err().map(|error| Answer::Sent {
        outcome: Err(NoSend::Unsent(error)),
        ticket,
    })
}

/// Answers the UI after a halt: the halted screen's Wi-Fi, Update and recovery buttons, the PIN
/// that guards them, `SaveTimeZone`, and nothing else (specs 00, 02, 04 and 07).
fn halted(backer: &Backer, mut held: Option<&mut Held>, boot: &Boot, outboxes: &mut Outboxes) -> ! {
    loop {
        outboxes.flush(backer, boot.fail_stop.is_set());
        let request = match backer.request(POLL) {
            Ok(Some(request)) => request,
            Ok(None) => continue,
            Err(ui::Stopped) => loop {
                std::thread::park();
            },
        };
        if let Some(held) = held.as_deref_mut() {
            pin::heard(&mut held.gate, &request);
        }
        if let Some(answer) = halted_answer(&request, held.as_deref_mut(), boot) {
            outboxes.answer(backer, boot.fail_stop.is_set(), answer);
        }
    }
}

/// The halted screen's Wi-Fi button gets the stored credentials, if `held`, a confirmed recovery
/// is stored and the board restarted, Update restarts into the updater, a PIN is checked, a time
/// zone saved before the halt is kept without an answer, and every other request gets the halt
/// (specs 00, 01, 02, 04 and 07).
#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn halted_answer(request: &Request, held: Option<&mut Held>, boot: &Boot) -> Option<Answer> {
    if let Some(refused) = held
        .as_ref()
        .and_then(|held| pin::halted_refusal(&held.gate, request))
    {
        return Some(refused);
    }
    Some(match request {
        Request::Acknowledge(_) | Request::ConfirmSeedBackup(_) | Request::FinishOnboarding => {
            Answer::Acknowledge(NoStore::Elsewhere(Elsewhere::Halted))
        }
        Request::Activity { ticket, .. } => Answer::Activity {
            page: Err(NoActivity::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::Address => Answer::Address(Err(NoAddress::Elsewhere(Elsewhere::Halted))),
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. }
        | Request::SkipPin => Answer::Saved(Err(NoSave::Elsewhere(Elsewhere::Halted))),
        Request::BumpOnchain { ticket, .. } => Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::NotServing),
            ticket: *ticket,
        },
        Request::CancelSweepResolve => return None,
        Request::ConfirmRunningBackup { .. } => {
            Answer::BackupConfirmed(Err(NoBackup::Elsewhere(Elsewhere::Halted)))
        }
        Request::Create(_) | Request::CreateMerchantSeed => {
            Answer::Create(Err(NoCreate::Elsewhere(Elsewhere::Halted)))
        }
        Request::EstimateFee { ticket, .. } => Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket: *ticket,
        },
        Request::ForceTakeover { lease_epoch, .. } => {
            let takeover = Recovery::ForceTakeover {
                lease_epoch: *lease_epoch,
            };
            recover(takeover, held.as_deref(), boot)
        }
        Request::Import(_) => Answer::Import(NoStore::Elsewhere(Elsewhere::Halted)),
        Request::Invoice { ticket, .. } => Answer::Invoice {
            ticket: *ticket,
            invoice: Err(NoInvoice::Elsewhere(Elsewhere::Halted)),
        },
        Request::Join { .. } => Answer::Join(NoJoin::Elsewhere(Elsewhere::Halted)),
        Request::ParseInvoice { ticket, .. } => Answer::Parsed {
            parsed: Err(NoParse::NotServing),
            ticket: *ticket,
        },
        Request::PreflightOnchainCustom { ticket, .. } => Answer::OnchainCustomPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        },
        Request::PreflightOnchainTiers { ticket, .. } => Answer::OnchainTiersPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        },
        Request::PrepareBolt11SendAll { ticket, .. } | Request::PrepareLnurl { ticket, .. } => {
            Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::NotServing),
                ticket: *ticket,
            }
        }
        Request::ReadBump { ticket, .. } => Answer::BumpRead {
            outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotServing),
            ticket: *ticket,
        },
        Request::ReadSeedForBackup { .. } => {
            Answer::SeedForBackup(Err(NoBackup::Elsewhere(Elsewhere::Halted)))
        }
        Request::ReadSweep { ticket, .. } => Answer::SweepState {
            outcome: Err(NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::RemovePin { ticket, .. } => Answer::PinRemoved {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Answer::SweepChanged {
            outcome: Err(NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::ResolveSweep { ticket, .. } => Answer::SweepResolved {
            outcome: Err(NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::SaveTimeZone { offset } => {
            if let Some(held) = held {
                time_zone::save(&held.namespace, *offset);
            }
            return None;
        }
        Request::Scan { .. } => Answer::Scan(Err(NoScan::Elsewhere(Elsewhere::Halted))),
        Request::Send { ticket, .. } | Request::SendOnchain { ticket, .. } => Answer::Sent {
            outcome: Err(NoSend::NotServing),
            ticket: *ticket,
        },
        Request::SetPin { ticket, .. } => Answer::PinSet {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::Setup { .. } => held.map_or_else(
            || {
                Answer::Setup(NoJoin::Store {
                    reason: "the boot halted before it read the stored credentials".to_owned(),
                })
            },
            |held| setup::ask(&held.namespace, held.stored.as_ref(), || boot.zero()),
        ),
        Request::StartFreshStore { .. } => recover(Recovery::StartFresh, held.as_deref(), boot),
        Request::SweepNow { ticket, .. } => Answer::SweepTriggered {
            outcome: Err(NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::UnlockSetup { ticket, .. } => Answer::SetupUnlocked {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        },
        Request::Update { .. } => match prepare_update(boot) {
            Ok(()) => restart_into_updater(),
            Err(error) => Answer::Update(error),
        },
        Request::VerifyPin { epoch, pin, ticket } => {
            let outcome = held.map_or_else(
                || PinOutcome::Refused(NoPin::Elsewhere(Elsewhere::Halted)),
                |held| {
                    let now = boot.mono();
                    let outcome = pin::verify(&held.namespace, &mut held.gate, *epoch, pin, now);
                    boot.publish_pin(&held.gate);
                    outcome
                },
            );
            Answer::PinVerified {
                outcome,
                ticket: *ticket,
            }
        }
    })
}

/// Stores what `recovery` asks of the next start and restarts into it; the answer is why it could
/// not.
#[inline(never)]
fn recover(recovery: Recovery, held: Option<&Held>, boot: &Boot) -> Answer {
    match store_recovery(recovery, held, boot) {
        Ok(()) => {
            log::info!("stored the confirmed recovery, restarting");
            reset::restart()
        }
        Err(error) => {
            log::warn!("storing a confirmed recovery: {}", chain(&error));
            Answer::Recovery(error)
        }
    }
}

/// Only for the recovery the halt offers. The restart count is cleared first, so no reset leaves
/// the request stored beside a count that keeps the next boot from retrying.
fn store_recovery(recovery: Recovery, held: Option<&Held>, boot: &Boot) -> Result<(), NoRecovery> {
    let offered = boot.halted_on.get().copied().and_then(Halt::recovery);
    let held = held
        .filter(|_| offered == Some(recovery))
        .ok_or(NoRecovery::NotOffered)?;
    let entropy = seed::read(&held.namespace)
        .map_err(|error| NoRecovery::Read {
            reason: chain(&error),
        })?
        .ok_or(NoRecovery::Absent)?
        .entropy;
    let identity =
        node::store_identity(&entropy, &held.config).map_err(|error| NoRecovery::Identity {
            reason: chain(&error),
        })?;
    boot.zero().map_err(|error| NoRecovery::Count {
        reason: error.to_string(),
    })?;
    match recovery {
        Recovery::ForceTakeover { lease_epoch } => {
            freshness::request_takeover(&held.namespace, &identity, lease_epoch)
        }
        Recovery::StartFresh => freshness::request_new_store(&held.namespace, &identity),
    }
    .map_err(|error| NoRecovery::Write {
        reason: error.to_string(),
    })
}

fn start_update(
    boot: &Boot,
    forward: &Asker<node::NodeAsk>,
    update: &mut UpdateControl<'_>,
) -> Option<Answer> {
    match prepare_update(boot) {
        Ok(()) => match update
            .state
            .on_prepared(*boot.phase(), update.begun.elapsed())
        {
            Prepared::RestartNow => restart_into_updater(),
            Prepared::StopNode => {
                update.flag.store(true, Ordering::Release);
                forward.wake();
                None
            }
        },
        Err(error) => Some(Answer::Update(error)),
    }
}

/// Clears the count of boot restarts, then erases `otadata`, so the next boot starts the updater
/// (spec 04, The update).
#[inline(never)]
fn prepare_update(boot: &Boot) -> Result<(), NoUpdate> {
    log::info!("clearing the count of boot restarts and erasing otadata, for the updater");
    boot.zero().map_err(|error| {
        let reason = error.to_string();
        log::warn!("clearing the count of boot restarts for the updater: {reason}");
        NoUpdate::Count { reason }
    })?;
    let mut otadata = Otadata::find().map_err(|error| {
        let reason = chain(&error);
        log::warn!("finding otadata for the updater: {reason}");
        NoUpdate::Erase { reason }
    })?;
    otadata.erase().map_err(|error| {
        let reason = chain(&error);
        log::warn!("erasing otadata for the updater: {reason}");
        NoUpdate::Erase { reason }
    })
}

fn restart_into_updater() -> ! {
    log::info!("restarting into the updater");
    reset::restart()
}

struct Count {
    nvs: Mutex<Nvs>,
    /// As this boot began.
    stored: u8,
}

impl Count {
    /// Zero if none is stored.
    fn open(nvs: Nvs) -> Result<Self, Error> {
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

    /// Restarts the board, once it has stored the count, while [`tender_fw_boot::after`] allows.
    fn follow(&self, failure: Error) -> Error {
        match tender_fw_boot::after(self.stored, this_boot(), failure) {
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
                    tender_fw_boot::LIMIT
                );
                reset::restart()
            }
        }
    }

    fn clear(&self) {
        if let Err(error) = self.set(0) {
            log::warn!(
                "clearing NVS key {NAMESPACE:?}/{RESTARTS_KEY:?}, the count of boot \
                 restarts: {error}"
            );
        }
    }
}

fn this_boot() -> Reset {
    match ResetReason::get() {
        ResetReason::Software => Reset::Software,
        _ => Reset::Other,
    }
}

/// Asks to rejoin a dropped link and returns, as main answers the UI between checks; on a link
/// that looks up while the node is `offline`, probes the C6 and rejoins as `watch` says. Returns
/// whether the link looks up.
fn keep_up(
    wifi: &mut EspWifi<'static>,
    offline: bool,
    watch: &mut LinkWatch,
    at: Duration,
) -> bool {
    match (wifi.driver().is_sta_connected(), wifi.sta_netif().is_up()) {
        (Ok(true), Ok(true)) => {
            let action = match watch.check(offline, at) {
                action @ (LinkAction::None | LinkAction::Reconnect) => action,
                LinkAction::Probe => watch.probed(probe_c6(wifi), at),
            };
            if action == LinkAction::Reconnect {
                reconnect(wifi);
            }
            return true;
        }
        (Ok(true), Ok(false)) => {
            log::warn!("Wi-Fi associated without an address yet");
        }
        (Ok(false), _) => {
            log::warn!("Wi-Fi link down, rejoining");
            if let Err(error) = wifi.connect() {
                log::warn!("rejoining the network: {error}");
            }
        }
        (Err(error), _) | (_, Err(error)) => {
            log::warn!("reading the Wi-Fi link's state: {error}");
        }
    }
    false
}

/// Asks the C6 for the access point, a call that crosses the SDIO link, and logs whether it
/// answered; the SSID stays out of the line (specs 02 and 05).
#[inline(never)]
fn probe_c6(wifi: &EspWifi<'static>) -> bool {
    match wifi.driver().get_ap_info() {
        Ok(ap) => {
            log::warn!(
                "Wi-Fi link looks up while node is offline; C6 RPC answered (channel {}, rssi {})",
                ap.channel,
                ap.signal_strength
            );
            true
        }
        Err(error) => {
            log::warn!("Wi-Fi link looks up while node is offline; C6 RPC failed: {error}");
            false
        }
    }
}

/// Leaves the network and joins it again, for a link that looks up but carries nothing.
#[inline(never)]
fn reconnect(wifi: &mut EspWifi<'static>) {
    log::warn!("rejoining the network, as the node stays offline");
    if let Err(error) = wifi.disconnect() {
        log::warn!("leaving the network to rejoin it: {error}");
    }
    if let Err(error) = wifi.connect() {
        log::warn!("rejoining the network: {error}");
    }
}

/// Asks the C6 for the power save the node should have, if it is due.
#[inline(never)]
fn sync_power_save(
    power_save: &mut WifiPowerSync,
    update_stop: UpdateStop,
    boot: &Boot,
    offline: &AtomicBool,
    begun: Instant,
) {
    // A change can hold main 5 s, which the update stop's budget has no room for.
    if update_stop != UpdateStop::Idle {
        return;
    }
    let desired = wifi_power(
        boot.screen.asleep_on_battery.load(Ordering::Acquire),
        offline.load(Ordering::Relaxed),
    );
    if let Some(target) = power_save.due(desired, begun.elapsed()) {
        let ok = set_power_save(target);
        // Read again, as a call that fails can take 5 s.
        power_save.record(target, ok, begun.elapsed());
    }
}

/// Whether the C6 accepted `mode`.
#[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
fn set_power_save(mode: WifiPower) -> bool {
    let (kind, name) = match mode {
        WifiPower::Active => (wifi_ps_type_t_WIFI_PS_NONE, "WIFI_PS_NONE"),
        WifiPower::ModemSleep => (wifi_ps_type_t_WIFI_PS_MIN_MODEM, "WIFI_PS_MIN_MODEM"),
    };
    // SAFETY: takes a plain enum value and no pointers; the driver has been started.
    match esp!(unsafe { esp_wifi_set_ps(kind) }) {
        Ok(()) => {
            log::info!("Wi-Fi power save set to {name}");
            true
        }
        Err(error) => {
            log::warn!("setting Wi-Fi power save to {name}: {error}");
            false
        }
    }
}

fn disable_power_save() -> bool {
    set_power_save(WifiPower::Active)
}

/// Whether the C6 accepted power save off.
fn start(wifi: &mut EspWifi<'static>) -> Result<bool, Error> {
    wifi.start().map_err(Error::WifiStart)?;
    let power_save_off = disable_power_save();
    let driver = wifi.driver();
    poll(
        START_TIMEOUT,
        || driver.is_sta_started().map_err(Error::WifiStarted),
        |waited| Error::WifiUnstarted { waited },
    )?;
    Ok(power_save_off)
}

fn connect(wifi: &mut EspWifi<'static>) -> Result<(), Error> {
    wifi.connect().map_err(Error::WifiConnect)?;
    let driver = wifi.driver();
    poll(
        CONNECT_TIMEOUT,
        || driver.is_sta_connected().map_err(Error::WifiAssociated),
        |waited| Error::WifiUnassociated { waited },
    )
}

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
