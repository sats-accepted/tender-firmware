//! Spec 04, The partition table and Rollback: the node's slot, and the bootloader's choice of it.

use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::partition::{EspAppPartitionSubtype, EspPartition, EspPartitionType};
use esp_idf_svc::sys::{
    ESP_ERR_NOT_FOUND, EspError, esp, esp_ota_get_state_partition,
    esp_ota_img_states_t_ESP_OTA_IMG_ABORTED, esp_ota_img_states_t_ESP_OTA_IMG_INVALID,
    esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED, esp_ota_set_boot_partition,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("ESP-IDF finds no slot for the node in the partition table")]
    Absent,
    #[error("finding the node's slot in the partition table")]
    Find(#[source] EspError),
    #[error("the node did not start the last time, so it is not started again")]
    GivenUp,
    #[error("checking the image in the node's slot and selecting it")]
    Select(#[source] EspError),
    #[error("reading whether the bootloader gave up on the node")]
    State(#[source] EspError),
}

/// Has the bootloader boot the node's slot from now on, if the image in it verifies and the
/// bootloader has not given up on it.
pub fn select() -> Result<(), Error> {
    let node = node()?;
    if given_up_on(&node)? {
        return Err(Error::GivenUp);
    }
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: the handle points into ESP-IDF's partition table, which stays loaded while the app
    // runs.
    let selected = unsafe { esp_ota_set_boot_partition(node.handle()) };
    esp!(selected).map_err(Error::Select)
}

fn given_up_on(node: &EspPartition) -> Result<bool, Error> {
    let mut state = esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED;
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: the handle points into ESP-IDF's partition table, which stays loaded while the app
    // runs, and `state` outlives the call that writes it.
    let read = unsafe { esp_ota_get_state_partition(node.handle(), &raw mut state) };
    match esp!(read) {
        Ok(()) => Ok([
            esp_ota_img_states_t_ESP_OTA_IMG_ABORTED,
            esp_ota_img_states_t_ESP_OTA_IMG_INVALID,
        ]
        .contains(&state)),
        Err(error) if error.code() == ESP_ERR_NOT_FOUND => Ok(false),
        Err(error) => Err(Error::State(error)),
    }
}

fn node() -> Result<EspPartition, Error> {
    let slot = EspPartitionType::App(EspAppPartitionSubtype::Ota(0));
    #[expect(unsafe_code, reason = "esp-idf-svc's wrapper is itself unsafe")]
    // SAFETY: only `select` calls this, and it drops the slot before returning, so no two
    // `EspPartition`s for the slot are alive at once, as the wrapper requires.
    let node = unsafe { EspPartition::find_first(slot) };
    node.map_err(Error::Find)?.ok_or(Error::Absent)
}
