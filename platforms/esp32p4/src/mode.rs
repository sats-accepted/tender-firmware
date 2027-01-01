//! Specs 00, 01 and 03: the NVS keys that keep the device's mode, currency and balance display,
//! and the boot's side of the welcome screen and of onboarding's currency screen.

use core::ffi::CStr;

use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use tender_fw_esp32p4::ui::{Backer, Reporter, Stopped};
use tender_fw_ui::{
    Answer, Currency, DeviceMode, NoSave, OnboardingStep, Preference, Preferences, Report, Request,
    UnknownCode, chain,
};

use tender_fw_board::nvs::{self, NAMESPACE};
use tender_fw_boot::sweep::SweepPersistence;

use crate::{seed, sweep};

const BALANCE_KEY: &CStr = c"hide_bal";
const CURRENCY_KEY: &CStr = c"currency";
const MODE_KEY: &CStr = c"mode";
const QR_KEY: &CStr = c"flip_qr";

/// How a step of onboarding ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Back,
    Done,
}

/// Why a setting's key could not be read; never its absence.
#[derive(Debug, thiserror::Error)]
enum Unread {
    #[error("NVS key {NAMESPACE:?}/{key:?} holds no known choice")]
    Code {
        key: &'static CStr,
        #[source]
        source: UnknownCode,
    },
    #[error("NVS key {NAMESPACE:?}/{key:?} holds {len} bytes, not 1")]
    Length { key: &'static CStr, len: usize },
    #[error("reading NVS key {NAMESPACE:?}/{key:?}")]
    Read {
        key: &'static CStr,
        #[source]
        source: EspError,
    },
}

/// The choice under `key`, `None` if it holds none.
fn choice<T: TryFrom<u8, Error = UnknownCode>>(
    namespace: &EspNvs<NvsDefault>,
    key: &'static CStr,
) -> Result<Option<T>, Unread> {
    let mut buffer = [0; 1];
    let name = key.to_str().unwrap_or_default();
    nvs::blob(namespace, name, &mut buffer)
        .map_err(|source| Unread::Read { key, source })?
        .map(|bytes| match bytes {
            Ok(&[code]) => T::try_from(code).map_err(|source| Unread::Code { key, source }),
            Ok(other) => Err(Unread::Length {
                key,
                len: other.len(),
            }),
            Err(len) => Err(Unread::Length { key, len }),
        })
        .transpose()
}

/// The choice under `key`, `None` if it holds none or none that reads, the console saying why for
/// the latter.
fn stored<T: TryFrom<u8, Error = UnknownCode>>(
    namespace: &EspNvs<NvsDefault>,
    key: &'static CStr,
) -> Option<T> {
    choice(namespace, key)
        .inspect_err(|error| log::warn!("treating the setting as unset: {}", chain(error)))
        .ok()
        .flatten()
}

/// The mode NVS holds, if it holds one that reads.
pub fn read_stored(namespace: &EspNvs<NvsDefault>) -> Option<DeviceMode> {
    stored(namespace, MODE_KEY)
}

/// The currency NVS holds, if it holds one that reads.
pub fn read_stored_currency(namespace: &EspNvs<NvsDefault>) -> Option<Currency> {
    stored(namespace, CURRENCY_KEY)
}

/// The settings NVS holds, the default for each it does not, so that no damaged setting halts a
/// board.
#[inline(never)]
pub fn read(namespace: &EspNvs<NvsDefault>) -> Preferences {
    Preferences {
        balance: stored(namespace, BALANCE_KEY).unwrap_or_default(),
        currency: stored(namespace, CURRENCY_KEY).unwrap_or_default(),
        mode: read_stored(namespace).unwrap_or_default(),
        qr: stored(namespace, QR_KEY).unwrap_or_default(),
    }
}

/// Stores `preference`, returning it once it is on flash.
#[inline(never)]
pub fn save(namespace: &EspNvs<NvsDefault>, preference: Preference) -> Result<Preference, NoSave> {
    let (key, code) = match preference {
        Preference::Balance(balance) => (BALANCE_KEY, u8::from(balance)),
        Preference::Currency(currency) => (CURRENCY_KEY, u8::from(currency)),
        Preference::Mode(mode) => (MODE_KEY, u8::from(mode)),
        Preference::QrOrientation(qr) => (QR_KEY, u8::from(qr)),
    };
    nvs::put(namespace, key, &[code]).map_err(|error| {
        let reason = format!("writing {code} to NVS key {NAMESPACE:?}/{key:?}: {error}");
        log::warn!("{reason}");
        NoSave::Write { reason }
    })?;
    Ok(preference)
}

/// Stores `mode`, first ensuring pending sweep repair (for Shop Till) or revoking and durably
/// disabling any active auto-sweep record (for Personal Wallet).
#[inline(never)]
pub fn save_mode(
    namespace: &EspNvs<NvsDefault>,
    sweep_state: &mut SweepPersistence,
    pin_set: bool,
    mode: DeviceMode,
    on_revoke: impl FnOnce(),
) -> Result<Preference, NoSave> {
    let kv = sweep::SweepNvs(namespace);
    let step = match mode {
        DeviceMode::Merchant => sweep_state.ensure_repaired(&kv, pin_set, false),
        DeviceMode::Personal => {
            on_revoke();
            sweep_state.disable_before_transition(&kv)
        }
    };
    match step {
        Ok(decode_err) => sweep::log_decode_error(decode_err),
        Err(error) => {
            return Err(NoSave::Write {
                reason: sweep::io_reason(&error),
            });
        }
    }
    save(namespace, Preference::Mode(mode))
}

/// Shows the welcome screen until the mode picked on it is stored, which `reporter` then gives
/// the UI.
#[inline(never)]
pub fn welcome(
    backer: &Backer,
    reporter: &Reporter,
    namespace: &EspNvs<NvsDefault>,
    sweep_state: &mut SweepPersistence,
    pin_set: bool,
) -> Result<(), Stopped> {
    reporter.report(Report::Welcome);
    loop {
        let answer = match backer.request(crate::POLL)? {
            // `BackToWelcome` is a second tap of Back, already here.
            None | Some(Request::BackToWelcome) => continue,
            Some(Request::ChooseMode(mode)) => {
                match save_mode(namespace, sweep_state, pin_set, mode, || {}) {
                    Ok(_) => {
                        reporter.preferences(read(namespace));
                        return Ok(());
                    }
                    Err(error) => Answer::Saved(Err(error)),
                }
            }
            Some(other) => seed::elsewhere(&other),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// Shows onboarding's currency screen until a choice is stored, which `reporter` then gives the
/// UI, or Back is tapped.
#[inline(never)]
pub fn choose_currency(
    backer: &Backer,
    reporter: &Reporter,
    namespace: &EspNvs<NvsDefault>,
) -> Result<Step, Stopped> {
    reporter.report(Report::Onboarding(OnboardingStep::Currency));
    loop {
        let answer = match backer.request(crate::POLL)? {
            // The others are second taps on the screens before and after this one.
            None | Some(Request::BackToCurrency | Request::ChooseMode(_) | Request::SkipPin) => {
                continue;
            }
            Some(Request::BackToWelcome) => return Ok(Step::Back),
            Some(Request::ChooseCurrency(currency)) => {
                match save(namespace, Preference::Currency(currency)) {
                    Ok(_) => {
                        reporter.preferences(read(namespace));
                        return Ok(Step::Done);
                    }
                    Err(error) => Answer::Saved(Err(error)),
                }
            }
            Some(other) => seed::elsewhere(&other),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}
