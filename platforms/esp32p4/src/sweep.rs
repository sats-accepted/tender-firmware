//! Specs 00 and 07: the board's NVS storage adapter for the shop till's auto-sweep record.

use core::ffi::CStr;

use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use tender_fw_board::nvs::{self, NAMESPACE};
use tender_fw_boot::sweep::{
    RECORD_MAX_BYTES, RecordError, SWEEP_KEY, SweepIoError, SweepKv, SweepLoadError,
};
use tender_fw_ui::chain;

const KEY: &CStr = c"sweep";

/// `EspNvs` adapter for [`SweepKv`] using [`nvs::put`] so writes replace in place without erasing
/// first. Must run only on `main` (internal RAM stack).
pub struct SweepNvs<'a>(pub &'a EspNvs<NvsDefault>);

impl SweepKv for SweepNvs<'_> {
    type Error = EspError;

    fn read_sweep(
        &self,
        buf: &mut [u8; RECORD_MAX_BYTES],
    ) -> Result<Option<Result<usize, usize>>, Self::Error> {
        Ok(nvs::blob(self.0, SWEEP_KEY, buf)?.map(|res| res.map(<[u8]>::len)))
    }

    fn write_sweep(&self, bytes: &[u8]) -> Result<(), Self::Error> {
        nvs::put(self.0, KEY, bytes)
    }

    fn erase_sweep(&self) -> Result<(), Self::Error> {
        self.0.remove(SWEEP_KEY).map(|_| ())
    }
}

/// Logs and formats an NVS I/O error on `"sweep"` without naming any target text.
pub fn io_reason(error: &SweepIoError<EspError>) -> String {
    let reason = format!("{} in {NAMESPACE:?}: {}", error, chain(error));
    log::warn!("auto-sweep: {reason}");
    reason
}

/// Logs a boot load or repair failure without leaking target text.
pub fn log_load_error(error: &SweepLoadError<EspError>) {
    log::warn!("auto-sweep: {}", chain(error));
}

/// Logs a decode error found when reloading `"sweep"` after an earlier read failure.
pub fn log_decode_error(error: Option<RecordError>) {
    if let Some(error) = error {
        log::warn!("auto-sweep: {}", chain(&error));
    }
}
