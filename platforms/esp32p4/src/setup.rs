//! Spec 02: the boot's side of setup, the scans it answers and the credentials it stores.

use core::ffi::CStr;
use core::time::Duration;

use emlit_esp32p4::ui::{Backer, Stopped};
use emlit_ui::{Answer, NoAddress, NoJoin, NoScan, NoStore, Request, Unsent};
use emlit_wifi::{AccessPoint, Auth, Credentials, Proof, SCAN_MAX, Scan, Setup, Stored};
use esp_idf_svc::hal::reset;
use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::{
    EspError, esp, esp_wifi_clear_ap_list, esp_wifi_scan_get_ap_num, esp_wifi_scan_get_ap_records,
    nvs_commit, nvs_set_blob, wifi_ap_record_t, wifi_auth_mode_t,
    wifi_auth_mode_t_WIFI_AUTH_ENTERPRISE, wifi_auth_mode_t_WIFI_AUTH_OPEN,
    wifi_auth_mode_t_WIFI_AUTH_WAPI_PSK, wifi_auth_mode_t_WIFI_AUTH_WEP,
    wifi_auth_mode_t_WIFI_AUTH_WPA_PSK, wifi_auth_mode_t_WIFI_AUTH_WPA_WPA2_PSK,
    wifi_auth_mode_t_WIFI_AUTH_WPA2_PSK, wifi_auth_mode_t_WIFI_AUTH_WPA2_WPA3_PSK,
    wifi_auth_mode_t_WIFI_AUTH_WPA3_EXT_PSK, wifi_auth_mode_t_WIFI_AUTH_WPA3_EXT_PSK_MIXED_MODE,
    wifi_auth_mode_t_WIFI_AUTH_WPA3_PSK,
};
use esp_idf_svc::wifi::EspWifi;
use esp_idf_svc::wifi::config::ScanConfig;

/// The NVS key, in namespace `emlit`, the credentials are stored under.
pub const KEY: &CStr = c"wifi";

const POLL: Duration = Duration::from_millis(100);

/// Writes `stored` over the value under [`KEY`] in one write, so a reset during it leaves the
/// old value or the new one (spec 02, Evidence).
pub fn put(nvs: &EspNvs<NvsDefault>, stored: &Stored) -> Result<(), EspError> {
    let value = Vec::from(stored);
    #[allow(unsafe_code)]
    // SAFETY: `nvs` holds its handle open while it lives, `KEY` ends in NUL, and `value` is valid
    // for `value.len()` bytes through the call.
    let set = unsafe {
        nvs_set_blob(
            nvs.handle(),
            KEY.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
        )
    };
    esp!(set)?;
    #[allow(unsafe_code)]
    // SAFETY: `nvs` holds its handle open while it lives.
    let commit = unsafe { nvs_commit(nvs.handle()) };
    esp!(commit)
}

/// The access points in range, from at most [`SCAN_MAX`] of the driver's records, read onto the
/// heap; the console learns how many there were, never their names.
pub fn scan(wifi: &mut EspWifi<'static>) -> Result<Scan, NoScan> {
    let driver = |error: EspError| NoScan::Driver {
        reason: error.to_string(),
    };
    wifi.start_scan(&ScanConfig::default(), true)
        .map_err(driver)?;
    let mut found: u16 = 0;
    let mut records = vec![wifi_ap_record_t::default(); SCAN_MAX];
    let mut kept = u16::try_from(records.len()).unwrap_or(u16::MAX);
    #[allow(unsafe_code)]
    // SAFETY: `found` is a u16 the call may write for its duration.
    let counted = unsafe { esp_wifi_scan_get_ap_num(&raw mut found) };
    #[allow(unsafe_code)]
    // SAFETY: `records` holds `kept` records for the call to write.
    let read = esp!(counted).and_then(|()| {
        esp!(unsafe { esp_wifi_scan_get_ap_records(&raw mut kept, records.as_mut_ptr()) })
    });
    if let Err(error) = read {
        // Reading the records frees the driver's list, and a failed read may not (ESP-IDF
        // v5.5.2 `esp_wifi.h`, `esp_wifi_scan_start`).
        #[allow(unsafe_code)]
        // SAFETY: takes no arguments.
        let cleared = unsafe { esp_wifi_clear_ap_list() };
        if let Err(error) = esp!(cleared) {
            log::warn!("freeing the driver's scan records: {error}");
        }
        return Err(driver(error));
    }
    // Through ESP-Hosted the call leaves `kept` as passed (spec 02, Evidence).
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

/// Answers the UI until Join restarts the board, returning only if the UI stops (spec 02).
pub fn wait(
    wifi: &mut EspWifi<'static>,
    backer: &Backer,
    nvs: &EspNvs<NvsDefault>,
    proven: Option<&Credentials>,
    zero: impl Fn() -> Result<(), EspError>,
) -> Stopped {
    loop {
        let request = match backer.request(POLL) {
            Err(stopped) => return stopped,
            Ok(None) => continue,
            Ok(Some(request)) => request,
        };
        let answer = match request {
            Request::Address => Answer::Address(Err(NoAddress::Node {
                reason: "the node has not started: the boot waits on setup".to_owned(),
            })),
            Request::Import(_) => Answer::Import(NoStore::Unsent(Unsent::Closed)),
            Request::Join(credentials) => join(nvs, credentials, proven, &zero),
            Request::Scan => Answer::Scan(scan(wifi)),
            Request::Setup => Answer::Setup(NoJoin::Showing),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// Zeroes the restart count, stores `credentials`, proven only if they are `proven`, and
/// restarts; the answer is why it could not.
pub fn join(
    nvs: &EspNvs<NvsDefault>,
    credentials: Credentials,
    proven: Option<&Credentials>,
    zero: impl Fn() -> Result<(), EspError>,
) -> Answer {
    log::info!(
        "storing the credentials for {:?}, then restarting",
        credentials.ssid.as_str()
    );
    let proof = if proven == Some(&credentials) {
        Proof::Proven
    } else {
        Proof::Unproven
    };
    let stored = Stored {
        credentials,
        proof,
        setup: Setup::Unasked,
    };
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
pub fn ask(
    nvs: &EspNvs<NvsDefault>,
    stored: Option<&Stored>,
    zero: impl Fn() -> Result<(), EspError>,
) -> Answer {
    log::info!("asking for setup at the next boot, then restarting");
    let asked = zero()
        .map_err(|error| format!("clearing the count of boot restarts: {error}"))
        .and_then(|()| {
            stored.map_or(Ok(()), |stored| {
                let asked = Stored {
                    setup: Setup::Asked,
                    ..stored.clone()
                };
                put(nvs, &asked)
                    .map_err(|error| format!("writing the request for setup to NVS: {error}"))
            })
        });
    match asked {
        Ok(()) => reset::restart(),
        Err(reason) => Answer::Setup(NoJoin::Store { reason }),
    }
}
