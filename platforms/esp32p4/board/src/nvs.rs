//! Specs 00, 02, 03, 04 and 07: fail-closed NVS partition opening and single-write blob helpers.

use core::ffi::CStr;

use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::nvs::{EspNvs, EspNvsPartition, NvsCustom, NvsPartitionId};
#[cfg(not(feature = "fused"))]
use esp_idf_svc::sys::nvs_flash_init_partition;
#[cfg(feature = "fused")]
use esp_idf_svc::sys::{
    ESP_ERR_NVS_KEYS_NOT_INITIALIZED, nvs_flash_generate_keys, nvs_flash_read_security_cfg,
    nvs_flash_secure_init_partition, nvs_sec_cfg_t,
};
use esp_idf_svc::sys::{EspError, esp, nvs_commit, nvs_handle_t, nvs_set_blob};
#[cfg(feature = "fused")]
use zeroize::Zeroize as _;

#[cfg(feature = "fused")]
use crate::partition::{self, Partition};

/// Where every value the firmware keeps in NVS is.
pub const NAMESPACE: &str = "tender";

/// Handle to an NVS partition opened through [`open_default`] or [`open_partition`].
pub type NvsPartition = EspNvsPartition<NvsCustom>;

/// Handle to an NVS namespace inside a partition opened through this module.
pub type Nvs = EspNvs<NvsCustom>;

/// Why an NVS partition could not be opened without erasing it.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[cfg(feature = "fused")]
    #[error("nvs_keys is neither valid nor erased; refusing to erase it")]
    CorruptKeyPartition,
    #[error("initialising NVS partition {partition:?} without erasing it")]
    Init {
        partition: &'static str,
        #[source]
        source: EspError,
    },
    #[cfg(feature = "fused")]
    #[error("generating NVS encryption keys into blank nvs_keys")]
    KeyGenerate(#[source] EspError),
    #[cfg(feature = "fused")]
    #[error("finding the nvs_keys partition")]
    KeyPartition(#[source] partition::Unfound),
    #[cfg(feature = "fused")]
    #[error("verifying that nvs_keys is erased before generating keys")]
    KeyPartitionRead(#[source] partition::Flash),
    #[cfg(feature = "fused")]
    #[error("reading NVS encryption keys from nvs_keys without erasing it")]
    KeyRead(#[source] EspError),
    #[error("taking NVS partition {partition:?}")]
    Take {
        partition: &'static str,
        #[source]
        source: EspError,
    },
    #[cfg(feature = "fused")]
    #[error("nvs_keys is not marked encrypted in the partition table")]
    UnencryptedKeyPartition,
}

#[cfg(feature = "fused")]
struct SecCfg(nvs_sec_cfg_t);

#[cfg(feature = "fused")]
impl Drop for SecCfg {
    fn drop(&mut self) {
        self.0.eky.zeroize();
        self.0.tky.zeroize();
    }
}

/// Opens the default `"nvs"` partition without ever auto-erasing it or `nvs_keys`.
pub fn open_default() -> Result<NvsPartition, OpenError> {
    open_partition(c"nvs", "nvs")
}

/// Opens an NVS partition by label without ever auto-erasing it or `nvs_keys`.
pub fn open_partition(label: &CStr, partition: &'static str) -> Result<NvsPartition, OpenError> {
    #[cfg(feature = "fused")]
    {
        let mut key_part = Partition::nvs_keys().map_err(OpenError::KeyPartition)?;
        if !key_part.is_encrypted() {
            return Err(OpenError::UnencryptedKeyPartition);
        }
        let mut cfg = SecCfg(nvs_sec_cfg_t {
            eky: [0; 32],
            tky: [0; 32],
        });
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: `key_part.handle()` points into ESP-IDF's static partition table and `cfg.0` is
        // valid writable storage for `nvs_sec_cfg_t`.
        let read_rc = unsafe { nvs_flash_read_security_cfg(key_part.handle(), &raw mut cfg.0) };
        if read_rc == ESP_ERR_NVS_KEYS_NOT_INITIALIZED {
            let mut raw = vec![0_u8; key_part.size()];
            key_part
                .read_raw(0, &mut raw)
                .map_err(OpenError::KeyPartitionRead)?;
            if !raw.iter().all(|&byte| byte == 0xFF) {
                return Err(OpenError::CorruptKeyPartition);
            }
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            // SAFETY: `key_part.handle()` points into ESP-IDF's static partition table, `nvs_keys`
            // was verified encrypted and physically blank, and `cfg.0` is valid writable storage.
            let gen_rc = unsafe { nvs_flash_generate_keys(key_part.handle(), &raw mut cfg.0) };
            esp!(gen_rc).map_err(OpenError::KeyGenerate)?;
        } else {
            esp!(read_rc).map_err(OpenError::KeyRead)?;
        }
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: `label` is NUL-terminated and `cfg.0` holds valid NVS XTS keys for the call.
        let init_rc = unsafe { nvs_flash_secure_init_partition(label.as_ptr(), &raw mut cfg.0) };
        esp!(init_rc).map_err(|source| OpenError::Init { partition, source })?;
        drop(cfg);
        drop(key_part);
    }
    #[cfg(not(feature = "fused"))]
    {
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: `label` is a NUL-terminated partition name, which the call only reads.
        let init_rc = unsafe { nvs_flash_init_partition(label.as_ptr()) };
        esp!(init_rc).map_err(|source| OpenError::Init { partition, source })?;
    }
    // `take` hits the already-registered partition in `NVSPartitionManager` without erasing
    // (ESP-IDF v5.5.6 `components/nvs_flash/src/nvs_partition_manager.cpp:41-44`).
    EspNvsPartition::<NvsCustom>::take(partition)
        .map_err(|source| OpenError::Take { partition, source })
}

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
