//! Spec 01, Screens: the time zone offset NVS keeps.

use core::ffi::CStr;

use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use tender_fw_board::nvs::{self, NAMESPACE};
use tender_fw_ui::{TzOffset, chain};

const KEY: &CStr = c"tz_min";

/// UTC if NVS holds no offset, or none that reads, the console saying why for the latter.
pub fn read(namespace: &EspNvs<NvsDefault>) -> TzOffset {
    let mut buffer = [0; 2];
    let key = KEY.to_string_lossy();
    let read = match nvs::blob(namespace, &key, &mut buffer) {
        Ok(None) => return TzOffset::UTC,
        Ok(Some(Ok(bytes))) => TzOffset::try_from(bytes),
        Ok(Some(Err(length))) => Err(tender_fw_ui::TzRefused::Length { length }),
        Err(error) => {
            log::warn!("showing UTC: reading NVS key {NAMESPACE:?}/{key:?}: {error}");
            return TzOffset::UTC;
        }
    };
    read.unwrap_or_else(|refused| {
        log::warn!(
            "showing UTC: NVS key {NAMESPACE:?}/{key:?}: {}",
            chain(&refused)
        );
        TzOffset::UTC
    })
}

/// A write that fails is logged and the offset holds until the next boot.
pub fn save(namespace: &EspNvs<NvsDefault>, offset: TzOffset) {
    if let Err(error) = nvs::put(namespace, KEY, &offset.stored()) {
        log::warn!("keeping {offset} in NVS key {NAMESPACE:?}/{KEY:?}: {error}");
    }
}
