//! Spec 04, Rollback: the one boot an image the updater selected has to mark itself valid.

use esp_idf_svc::ota::{EspOta, SlotState};
use esp_idf_svc::sys::EspError;

/// Marks the running image valid if the bootloader has it on trial, else writes nothing. Must run
/// with its stack in internal RAM, as every flash write (spec 00, Boundaries & constraints).
pub fn pass() {
    match try_pass() {
        Ok(true) => log::info!("marked this image valid"),
        Ok(false) => {}
        Err(error) => log::error!(
            "marking this image valid, so the next reset boots the updater if it is on trial: {error}"
        ),
    }
}

fn try_pass() -> Result<bool, EspError> {
    let mut ota = EspOta::new()?;
    if ota.get_running_slot()?.state != SlotState::Unverified {
        return Ok(false);
    }
    ota.mark_running_slot_valid()?;
    Ok(true)
}
