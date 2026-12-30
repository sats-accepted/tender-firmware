//! Specs 00 and 01: the NVS keys that keep the device's mode and currency.

use core::ffi::CStr;

use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use tender_fw_ui::{NoSave, Preference, Preferences, UnknownCode, chain};

use tender_fw_board::nvs::{self, NAMESPACE};

const CURRENCY_KEY: &CStr = c"currency";
const MODE_KEY: &CStr = c"mode";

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

/// The choice under `key`, or the default, the console saying why if it did not read.
fn chosen<T: Default + TryFrom<u8, Error = UnknownCode>>(
    namespace: &EspNvs<NvsDefault>,
    key: &'static CStr,
) -> T {
    choice(namespace, key)
        .inspect_err(|error| log::warn!("using the default: {}", chain(error)))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// The settings NVS holds, the default for each it does not, so that no damaged setting halts a
/// board.
#[inline(never)]
pub fn read(namespace: &EspNvs<NvsDefault>) -> Preferences {
    Preferences {
        currency: chosen(namespace, CURRENCY_KEY),
        mode: chosen(namespace, MODE_KEY),
    }
}

/// Stores `preference`, returning it once it is on flash.
#[inline(never)]
pub fn save(namespace: &EspNvs<NvsDefault>, preference: Preference) -> Result<Preference, NoSave> {
    let (key, code) = match preference {
        Preference::Currency(currency) => (CURRENCY_KEY, u8::from(currency)),
        Preference::Mode(mode) => (MODE_KEY, u8::from(mode)),
    };
    nvs::put(namespace, key, &[code]).map_err(|error| {
        let reason = format!("writing {code} to NVS key {NAMESPACE:?}/{key:?}: {error}");
        log::warn!("{reason}");
        NoSave::Write { reason }
    })?;
    Ok(preference)
}
