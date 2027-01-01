//! Spec 04, Versions: the floor NVS keeps, the highest version that has run on the board.

use core::ffi::CStr;

use esp_idf_svc::nvs::{EspNvs, NvsPartitionId};
use esp_idf_svc::sys::EspError;
use tender_fw_update::{ParseVersionError, TEXT_MAX, Version};

use crate::nvs::{self, NAMESPACE};

pub const KEY: &CStr = c"ver_floor";

pub const NAME: &str = match KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("floor::KEY is not UTF-8"),
};

/// Why the floor could not be read; never its absence.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    #[error("the version in NVS key {NAMESPACE:?}/{NAME:?} is {len} bytes, longer than {TEXT_MAX}")]
    Long { len: usize },
    #[error("the version in NVS key {NAMESPACE:?}/{NAME:?} does not parse")]
    Parse(#[source] ParseVersionError),
    #[error("reading the version in NVS key {NAMESPACE:?}/{NAME:?}")]
    Read(#[source] EspError),
}

/// The floor, if any version has run on the board.
pub fn read<T: NvsPartitionId>(namespace: &EspNvs<T>) -> Result<Option<Version>, Unread> {
    let mut buffer = [0; TEXT_MAX];
    nvs::blob(namespace, NAME, &mut buffer)
        .map_err(Unread::Read)?
        .map(|bytes| {
            let text = String::from_utf8_lossy(bytes.map_err(|len| Unread::Long { len })?);
            text.parse().map_err(Unread::Parse)
        })
        .transpose()
}
