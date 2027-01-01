//! Specs 02 and 07: the boot's side of setup, the scans it answers and the credentials it stores.

use core::ffi::CStr;

use esp_idf_svc::hal::reset;
use esp_idf_svc::sys::{
    EspError, esp, esp_wifi_clear_ap_list, esp_wifi_scan_get_ap_num, esp_wifi_scan_get_ap_records,
    wifi_ap_record_t, wifi_auth_mode_t, wifi_auth_mode_t_WIFI_AUTH_ENTERPRISE,
    wifi_auth_mode_t_WIFI_AUTH_OPEN, wifi_auth_mode_t_WIFI_AUTH_WAPI_PSK,
    wifi_auth_mode_t_WIFI_AUTH_WEP, wifi_auth_mode_t_WIFI_AUTH_WPA_PSK,
    wifi_auth_mode_t_WIFI_AUTH_WPA_WPA2_PSK, wifi_auth_mode_t_WIFI_AUTH_WPA2_PSK,
    wifi_auth_mode_t_WIFI_AUTH_WPA2_WPA3_PSK, wifi_auth_mode_t_WIFI_AUTH_WPA3_EXT_PSK,
    wifi_auth_mode_t_WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE, wifi_auth_mode_t_WIFI_AUTH_WPA3_PSK,
};
use esp_idf_svc::wifi::EspWifi;
use esp_idf_svc::wifi::config::ScanConfig;
use tender_fw_boot::stacks::Thread;
use tender_fw_pin::PinGate;
use tender_fw_ui::{
    Answer, Elsewhere, FeeEstimate, Filled, NoActivity, NoAddress, NoBackup, NoCreate, NoInvoice,
    NoJoin, NoParse, NoPin, NoRecovery, NoSave, NoScan, NoSend, NoStore, NoUpdate, Request,
    Unlocked,
};
use tender_fw_wifi::{AccessPoint, Auth, Credentials, SCAN_MAX, Scan, Stored};

use tender_fw_board::nvs::{self, Nvs};

use crate::seed::Left;
use crate::{Outboxes, Waiting, pin, stacks};

/// The NVS key, in namespace `tender`, the credentials are stored under.
pub const KEY: &CStr = c"wifi";

/// Writes `stored` over the credentials in one write (spec 02, External evidence).
pub fn put(nvs: &Nvs, stored: &Stored) -> Result<(), EspError> {
    nvs::put(nvs, KEY, &Vec::from(stored))
}

/// The access points in range, from at most [`SCAN_MAX`] of the driver's records, read onto the
/// heap; the console learns how many there were, never their names, and the calling task's stack
/// margin.
pub fn scan(wifi: &mut EspWifi<'static>) -> Result<Scan, NoScan> {
    let scanned = sweep(wifi);
    let spare = stacks::measure(Thread::Main);
    log::info!("main task's stack: at least {spare} B free since boot");
    scanned
}

fn sweep(wifi: &mut EspWifi<'static>) -> Result<Scan, NoScan> {
    let driver = |error: EspError| NoScan::Driver {
        reason: error.to_string(),
    };
    wifi.start_scan(&ScanConfig::default(), true)
        .map_err(driver)?;
    let mut found: u16 = 0;
    let mut records = vec![wifi_ap_record_t::default(); SCAN_MAX];
    let mut kept = u16::try_from(records.len()).unwrap_or(u16::MAX);
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: `found` is a u16 the call may write for its duration.
    let counted = unsafe { esp_wifi_scan_get_ap_num(&raw mut found) };
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: `records` holds `kept` records for the call to write.
    let read = esp!(counted).and_then(|()| {
        esp!(unsafe { esp_wifi_scan_get_ap_records(&raw mut kept, records.as_mut_ptr()) })
    });
    if let Err(error) = read {
        // Reading the records frees the driver's list, and a failed read may not (ESP-IDF
        // v5.5.2 `esp_wifi.h`, `esp_wifi_scan_start`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: takes no arguments.
        let cleared = unsafe { esp_wifi_clear_ap_list() };
        if let Err(error) = esp!(cleared) {
            log::warn!("freeing the driver's scan records: {error}");
        }
        return Err(driver(error));
    }
    // Through ESP-Hosted the call leaves `kept` as passed (spec 02, External evidence).
    let kept = kept.min(found);
    records.truncate(usize::from(kept));
    log::info!("scan found {found} access points, kept {kept}");
    Ok(Scan::kept(
        records.iter().filter_map(access_point).collect(),
    ))
}

/// None for a hidden network, whose SSID the scan leaves empty, and for one not in UTF-8.
fn access_point(record: &wifi_ap_record_t) -> Option<AccessPoint> {
    let ssid = CStr::from_bytes_until_nul(&record.ssid)
        .ok()?
        .to_str()
        .ok()?;
    Some(AccessPoint {
        auth: auth(record.authmode),
        rssi: record.rssi,
        ssid: ssid.parse().ok()?,
    })
}

/// The WPA3 EXT modes yield WPA3 (ESP-IDF v5.5.2 `esp_wifi_types_generic.h`, `wifi_auth_mode_t`).
#[expect(non_upper_case_globals, reason = "bindgen names ESP-IDF's constants")]
const fn auth(mode: wifi_auth_mode_t) -> Auth {
    match mode {
        wifi_auth_mode_t_WIFI_AUTH_ENTERPRISE => Auth::Wpa2Enterprise,
        wifi_auth_mode_t_WIFI_AUTH_OPEN => Auth::Open,
        wifi_auth_mode_t_WIFI_AUTH_WAPI_PSK => Auth::Wapi,
        wifi_auth_mode_t_WIFI_AUTH_WEP => Auth::Wep,
        wifi_auth_mode_t_WIFI_AUTH_WPA_PSK => Auth::Wpa,
        wifi_auth_mode_t_WIFI_AUTH_WPA_WPA2_PSK => Auth::WpaWpa2,
        wifi_auth_mode_t_WIFI_AUTH_WPA2_PSK => Auth::Wpa2,
        wifi_auth_mode_t_WIFI_AUTH_WPA2_WPA3_PSK => Auth::Wpa2Wpa3,
        wifi_auth_mode_t_WIFI_AUTH_WPA3_EXT_PSK
        | wifi_auth_mode_t_WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE
        | wifi_auth_mode_t_WIFI_AUTH_WPA3_PSK => Auth::Wpa3,
        _ => Auth::Unknown,
    }
}

/// Answers the UI until Join restarts the board, returning only if the UI stops or, where
/// `setup` has Back, it is tapped (spec 02). `filled` is what setup opens on once the PIN is
/// entered (spec 07).
#[inline(never)]
pub(crate) fn wait(
    wifi: &mut EspWifi<'static>,
    setup: &Waiting<'_>,
    stored: Option<&Stored>,
    filled: Option<&Filled>,
    gate: &mut PinGate,
) -> Left {
    let backer = setup.backer;
    let mut outboxes = Outboxes::default();
    loop {
        // No node runs during setup, so nothing can have fail-stopped.
        outboxes.flush(backer, false);
        let request = match backer.request(crate::POLL) {
            Err(stopped) => return Left::Stopped(stopped),
            Ok(None) => continue,
            Ok(Some(request)) => request,
        };
        pin::heard(gate, &request);
        if let Some(refused) = pin::refusal(gate, &request) {
            outboxes.answer(backer, false, refused);
            continue;
        }
        match handle_request(wifi, setup, stored, filled, gate, request) {
            Step::Answer(answer) => outboxes.answer(backer, false, answer),
            Step::Back => return Left::Back,
            Step::Ignore => {}
        }
    }
}

enum Step {
    Answer(Answer),
    Back,
    Ignore,
}

#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn handle_request(
    wifi: &mut EspWifi<'static>,
    setup: &Waiting<'_>,
    stored: Option<&Stored>,
    filled: Option<&Filled>,
    gate: &mut PinGate,
    request: Request,
) -> Step {
    let &Waiting {
        back,
        boot,
        namespace: nvs,
        ..
    } = setup;
    let zero = || boot.zero();
    let answer = match request {
        Request::Acknowledge(_) | Request::ConfirmSeedBackup(_) | Request::FinishOnboarding => {
            Answer::Acknowledge(NoStore::Elsewhere(Elsewhere::WifiSetup))
        }
        Request::Activity { ticket, .. } => Answer::Activity {
            page: Err(NoActivity::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::Address => Answer::Address(Err(NoAddress::Elsewhere(Elsewhere::WifiSetup))),
        Request::BackToWelcome if back => return Step::Back,
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. }
        | Request::SkipPin => Answer::Saved(Err(NoSave::Elsewhere(Elsewhere::WifiSetup))),
        Request::BumpOnchain { ticket, .. } => Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::NotServing),
            ticket,
        },
        Request::CancelSweepResolve | Request::SaveTimeZone { .. } => return Step::Ignore,
        Request::ConfirmRunningBackup { .. } => {
            Answer::BackupConfirmed(Err(NoBackup::Elsewhere(Elsewhere::WifiSetup)))
        }
        Request::Create(_) | Request::CreateMerchantSeed => {
            Answer::Create(Err(NoCreate::Elsewhere(Elsewhere::WifiSetup)))
        }
        Request::EstimateFee { ticket, .. } => Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket,
        },
        Request::ForceTakeover { .. } | Request::StartFreshStore { .. } => {
            Answer::Recovery(NoRecovery::Elsewhere(Elsewhere::WifiSetup))
        }
        Request::Import(_) => Answer::Import(NoStore::Elsewhere(Elsewhere::WifiSetup)),
        Request::Invoice { ticket, .. } => Answer::Invoice {
            ticket,
            invoice: Err(NoInvoice::Elsewhere(Elsewhere::WifiSetup)),
        },
        Request::Join { credentials, .. } => join(nvs, credentials, stored, zero),
        Request::ParseInvoice { ticket, .. } => Answer::Parsed {
            parsed: Err(NoParse::NotServing),
            ticket,
        },
        Request::PreflightOnchainCustom { ticket, .. } => Answer::OnchainCustomPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket,
        },
        Request::PreflightOnchainTiers { ticket, .. } => Answer::OnchainTiersPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket,
        },
        Request::PrepareBolt11SendAll { ticket, .. } | Request::PrepareLnurl { ticket, .. } => {
            Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::NotServing),
                ticket,
            }
        }
        Request::ReadBump { ticket, .. } => Answer::BumpRead {
            outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotServing),
            ticket,
        },
        Request::ReadSeedForBackup { .. } => {
            Answer::SeedForBackup(Err(NoBackup::Elsewhere(Elsewhere::WifiSetup)))
        }
        Request::ReadSweep { ticket, .. } => Answer::SweepState {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::RemovePin { ticket, .. } => Answer::PinRemoved {
            outcome: Err(NoPin::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Answer::SweepChanged {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::ResolveSweep { ticket, .. } => Answer::SweepResolved {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::Scan { .. } => Answer::Scan(scan(wifi)),
        Request::Send { ticket, .. } | Request::SendOnchain { ticket, .. } => Answer::Sent {
            outcome: Err(NoSend::NotServing),
            ticket,
        },
        Request::SetPin { ticket, .. } => Answer::PinSet {
            outcome: Err(NoPin::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::Setup { .. } => Answer::Setup(NoJoin::Showing),
        Request::SweepNow { ticket, .. } => Answer::SweepTriggered {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::WifiSetup)),
            ticket,
        },
        Request::UnlockSetup { ticket, .. } => Answer::SetupUnlocked {
            outcome: Ok(Box::new(Unlocked {
                filled: filled.cloned(),
                scan: scan(wifi),
            })),
            ticket,
        },
        Request::Update { .. } => Answer::Update(NoUpdate::Elsewhere(Elsewhere::WifiSetup)),
        Request::VerifyPin { epoch, pin, ticket } => {
            let outcome = pin::verify(nvs, gate, epoch, &pin, boot.mono());
            boot.publish_pin(gate);
            Answer::PinVerified { outcome, ticket }
        }
    };
    Step::Answer(answer)
}

/// Zeroes the restart count, stores `credentials` over `stored` as Join does, and restarts; the
/// answer is why it could not.
pub fn join(
    nvs: &Nvs,
    credentials: Credentials,
    stored: Option<&Stored>,
    zero: impl Fn() -> Result<(), EspError>,
) -> Answer {
    if cfg!(feature = "remote") {
        log::info!("storing the credentials entered, then restarting");
    } else {
        log::info!(
            "storing the credentials for {:?}, then restarting",
            credentials.ssid.as_str()
        );
    }
    let stored = Stored::joined(stored, credentials);
    let written = zero()
        .map_err(|error| format!("clearing the count of boot restarts: {error}"))
        .and_then(|()| {
            put(nvs, &stored).map_err(|error| format!("writing the credentials to NVS: {error}"))
        });
    match written {
        Ok(()) => reset::restart(),
        Err(reason) => Answer::Join(NoJoin::Store { reason }),
    }
}

/// Zeroes the restart count, marks `stored`, if any, as asking for setup, and restarts, into
/// setup either way; the answer is why it could not.
pub fn ask(nvs: &Nvs, stored: Option<&Stored>, zero: impl Fn() -> Result<(), EspError>) -> Answer {
    log::info!("asking for setup at the next boot, then restarting");
    let asked = zero()
        .map_err(|error| format!("clearing the count of boot restarts: {error}"))
        .and_then(|()| {
            stored.map(Stored::asked).map_or(Ok(()), |asked| {
                put(nvs, &asked)
                    .map_err(|error| format!("writing the request for setup to NVS: {error}"))
            })
        });
    match asked {
        Ok(()) => reset::restart(),
        Err(reason) => Answer::Setup(NoJoin::Store { reason }),
    }
}
