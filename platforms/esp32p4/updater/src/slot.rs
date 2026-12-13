//! Spec 04, The partition table, The update and Rollback: the node's slot, `otadata`, and the
//! bootloader's choice of the slot.

use core::ops::Range;

use emlit_ui::chain;
use emlit_update::{HEAD, Version, node};
use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::partition::{
    EspAppPartitionSubtype, EspDataPartitionSubtype, EspPartition, EspPartitionType,
};
use esp_idf_svc::sys::{
    ESP_ERR_IMAGE_INVALID, ESP_ERR_NOT_FOUND, EspError, esp,
    esp_image_load_mode_t_ESP_IMAGE_VERIFY, esp_image_metadata_t, esp_image_verify,
    esp_ota_get_state_partition, esp_ota_img_states_t_ESP_OTA_IMG_ABORTED,
    esp_ota_img_states_t_ESP_OTA_IMG_INVALID, esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED,
    esp_ota_set_boot_partition, esp_partition_pos_t,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the node did not start the last time, so it is not started again")]
    GivenUp,
    #[error("checking the image in the node's slot and selecting it")]
    Select(#[source] EspError),
    #[error("reading whether the bootloader gave up on the node")]
    State(#[source] EspError),
}

/// A partition was not found.
#[derive(Debug, thiserror::Error)]
pub enum Unfound {
    #[error("ESP-IDF finds no {0} in the partition table")]
    Absent(&'static str),
    #[error("finding {partition} in the partition table")]
    Find {
        partition: &'static str,
        #[source]
        source: EspError,
    },
}

/// A failed access to a partition's flash, `length` bytes at `at` within it.
#[derive(Debug, thiserror::Error)]
pub enum Flash {
    #[error("erasing {length} B of {partition} at {at:#x}")]
    Erase {
        partition: &'static str,
        at: usize,
        length: usize,
        #[source]
        source: EspError,
    },
    #[error("reading {length} B of {partition} at {at:#x}")]
    Read {
        partition: &'static str,
        at: usize,
        length: usize,
        #[source]
        source: EspError,
    },
    #[error("writing {length} B of {partition} at {at:#x}")]
    Write {
        partition: &'static str,
        at: usize,
        length: usize,
        #[source]
        source: EspError,
    },
}

/// A partition of the table, named for errors.
struct Partition {
    name: &'static str,
    flash: EspPartition,
}

impl Partition {
    fn find(name: &'static str, kind: EspPartitionType) -> Result<Self, Unfound> {
        #[expect(unsafe_code, reason = "esp-idf-svc's wrapper is itself unsafe")]
        // SAFETY: the updater's `run` makes the only `Slot`, and `Install::run` the only
        // `Otadata`, dropped in its statement, so no two `EspPartition`s for one partition are
        // alive at once, as the wrapper requires.
        let found = unsafe { EspPartition::find_first(kind) };
        found
            .map_err(|source| Unfound::Find {
                partition: name,
                source,
            })?
            .map(|flash| Self { name, flash })
            .ok_or(Unfound::Absent(name))
    }

    /// In bytes.
    fn size(&self) -> usize {
        self.flash.size()
    }

    fn erase(&mut self, range: Range<usize>) -> Result<(), Flash> {
        let erased = self.flash.erase(range.start, range.len());
        erased.map_err(|source| Flash::Erase {
            partition: self.name,
            at: range.start,
            length: range.len(),
            source,
        })
    }

    fn read(&mut self, at: usize, into: &mut [u8]) -> Result<(), Flash> {
        let length = into.len();
        self.flash.read(at, into).map_err(|source| Flash::Read {
            partition: self.name,
            at,
            length,
            source,
        })
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Flash> {
        self.flash.write(at, bytes).map_err(|source| Flash::Write {
            partition: self.name,
            at,
            length: bytes.len(),
            source,
        })
    }
}

/// The bootloader's selection, whose erasure has it boot the updater.
pub struct Otadata(Partition);

impl Otadata {
    pub fn find() -> Result<Self, Unfound> {
        Partition::find(
            "otadata",
            EspPartitionType::Data(EspDataPartitionSubtype::Ota),
        )
        .map(Self)
    }

    /// Erases it, unless every byte of it reads erased.
    pub fn erase(&mut self) -> Result<(), Flash> {
        let size = self.0.size();
        let mut bytes = vec![0; size];
        self.0.read(0, &mut bytes)?;
        if bytes.iter().all(|&byte| byte == 0xFF) {
            return Ok(());
        }
        self.0.erase(0..size)
    }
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
        Partition::find(
            "the node's slot",
            EspPartitionType::App(EspAppPartitionSubtype::Ota(0)),
        )
        .map(Self)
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
            offset: self.0.flash.address() as u32,
            size: self.0.flash.size() as u32,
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
        Ok(node(&head)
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
        let selected = unsafe { esp_ota_set_boot_partition(self.0.flash.handle()) };
        esp!(selected).map_err(Error::Select)
    }

    /// Whether the bootloader gave up on the slot's image (spec 04, Rollback).
    pub fn given_up_on(&self) -> Result<bool, Error> {
        let mut state = esp_ota_img_states_t_ESP_OTA_IMG_UNDEFINED;
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: the handle points into ESP-IDF's partition table, which stays loaded while the app
        // runs, and `state` outlives the call.
        let read = unsafe { esp_ota_get_state_partition(self.0.flash.handle(), &raw mut state) };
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
