//! Specs 02, 03 and 04: one value in NVS, read within a bound and written whole.

use core::ffi::CStr;

use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::nvs::{EspNvs, NvsPartitionId};
use esp_idf_svc::sys::{EspError, esp, nvs_commit, nvs_handle_t, nvs_set_blob};

/// Where every value the firmware keeps in NVS is.
pub const NAMESPACE: &str = "tender";

/// The value NVS holds under `key`, or its length if `buffer` is too short for it.
pub fn blob<'b, T: NvsPartitionId>(
    nvs: &EspNvs<T>,
    key: &str,
    buffer: &'b mut [u8],
) -> Result<Option<Result<&'b [u8], usize>>, EspError> {
    match nvs.blob_len(key)? {
        Some(len) if len > buffer.len() => Ok(Some(Err(len))),
        Some(_) => nvs.get_blob(key, buffer).map(|bytes| bytes.map(Ok)),
        None => Ok(None),
    }
}

/// Writes `value` over the value under `key` in one write, so a reset during it leaves the old
/// value or the new one (spec 02, External evidence).
pub fn put<T: NvsPartitionId>(nvs: &EspNvs<T>, key: &CStr, value: &[u8]) -> Result<(), EspError>
where
    EspNvs<T>: RawHandle<Handle = nvs_handle_t>,
{
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: `nvs` holds its handle open while it lives, `key` ends in NUL, and `value` is valid
    // for `value.len()` bytes through the call.
    let set = unsafe {
        nvs_set_blob(
            nvs.handle(),
            key.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
        )
    };
    esp!(set)?;
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: `nvs` holds its handle open while it lives.
    let commit = unsafe { nvs_commit(nvs.handle()) };
    esp!(commit)
}
