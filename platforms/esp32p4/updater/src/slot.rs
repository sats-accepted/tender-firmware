//! Spec 04, The partition table, The update and Rollback: the node's slot, and the bootloader's
//! choice of it.

use core::ops::Range;

use esp_idf_svc::sys::{
    ESP_ERR_IMAGE_INVALID, ESP_ERR_NOT_FOUND, EspError, esp,
    esp_image_load_mode_t_ESP_IMAGE_VERIFY, esp_image_metadata_t, esp_image_verify,
    esp_ota_get_state_partition, esp_ota_img_states_t_ESP_OTA_IMG_ABORTED,
    esp_ota_img_states_t_ESP_OTA_IMG_INVALID, esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED,
    esp_ota_set_boot_partition, esp_partition_pos_t,
};
use tender_fw_board::partition::{Flash, Partition, Unfound};
use tender_fw_ui::chain;
use tender_fw_update::{HEAD, Version, node};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the node did not start the last time, so it is not started again")]
    GivenUp,
    #[error("checking the image in the node's slot and selecting it")]
    Select(#[source] EspError),
    #[error("reading whether the bootloader gave up on the node")]
    State(#[source] EspError),
}

/// The slot could not be read, whatever it holds.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    #[error(transparent)]
    Read(Flash),
    #[error("verifying the image in the node's slot")]
    Verify(#[source] EspError),
}

pub struct Slot(Partition);

impl Slot {
    pub fn find() -> Result<Self, Unfound> {
        Partition::slot().map(Self)
    }

    /// In bytes.
    pub fn size(&self) -> usize {
        self.0.size()
    }

    pub fn erase(&mut self, range: Range<usize>) -> Result<(), Flash> {
        self.0.erase(range)
    }

    pub fn read(&mut self, at: usize, into: &mut [u8]) -> Result<(), Flash> {
        self.0.read(at, into)
    }

    pub fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Flash> {
        self.0.write(at, bytes)
    }

    /// The version of the node in the slot, none if no image in it verifies as a node.
    pub fn node(&mut self) -> Result<Option<Version>, Unread> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "EspPartition returns the table's u32 address and size as usize"
        )]
        let place = esp_partition_pos_t {
            offset: self.0.address() as u32,
            size: self.0.size() as u32,
        };
        let mut metadata = esp_image_metadata_t::default();
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: both pointers outlive the call, which reads one and writes the other.
        let verified = unsafe {
            esp_image_verify(
                esp_image_load_mode_t_ESP_IMAGE_VERIFY,
                &raw const place,
                &raw mut metadata,
            )
        };
        match esp!(verified) {
            Ok(()) => {}
            Err(error) if error.code() == ESP_ERR_IMAGE_INVALID => return Ok(None),
            Err(error) => return Err(Unread::Verify(error)),
        }
        let mut head = [0; HEAD];
        self.0.read(0, &mut head).map_err(Unread::Read)?;
        Ok(node(&head, crate::update::PROFILE)
            .inspect_err(|error| log::info!("not a node in its slot: {}", chain(error)))
            .ok())
    }

    /// Has the bootloader boot the slot from now on, if the image in it verifies and the
    /// bootloader has not given up on it.
    pub fn select(&self) -> Result<(), Error> {
        if self.given_up_on()? {
            return Err(Error::GivenUp);
        }
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: the handle points into ESP-IDF's partition table, which stays loaded while the app
        // runs.
        let selected = unsafe { esp_ota_set_boot_partition(self.0.handle()) };
        esp!(selected).map_err(Error::Select)
    }

    /// Whether the bootloader gave up on the slot's image (spec 04, Rollback).
    pub fn given_up_on(&self) -> Result<bool, Error> {
        let mut state = esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED;
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: the handle points into ESP-IDF's partition table, which stays loaded while the app
        // runs, and `state` outlives the call.
        let read = unsafe { esp_ota_get_state_partition(self.0.handle(), &raw mut state) };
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
}
