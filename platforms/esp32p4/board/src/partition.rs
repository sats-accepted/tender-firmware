//! Specs 00 and 04, Config partition, The partition table and The update: the config partition,
//! the node's slot and `otadata`, each held by at most one value at a time.

use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};

use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::partition::{
    EspAppPartitionSubtype, EspDataPartitionSubtype, EspPartition, EspPartitionType,
};
use esp_idf_svc::sys::{esp, esp_partition_read_raw, esp_partition_t};

/// A partition could not be had.
#[derive(Debug, thiserror::Error)]
pub enum Unfound {
    #[error("ESP-IDF finds no {0} in the partition table")]
    Absent(&'static str),
    #[error("{0} is already held")]
    Held(&'static str),
}

/// Whether a `Partition` for the config partition is alive.
static CONFIG: AtomicBool = AtomicBool::new(false);
/// Whether a `Partition` for the node's slot is alive.
static SLOT: AtomicBool = AtomicBool::new(false);
/// Whether a `Partition` for `nvs_keys` is alive.
static NVS_KEYS: AtomicBool = AtomicBool::new(false);
/// Whether a `Partition` for `otadata` is alive.
static OTADATA: AtomicBool = AtomicBool::new(false);

/// A failed access to a partition's flash, `length` bytes at `at` within it.
#[derive(Debug, thiserror::Error)]
pub enum Flash {
    #[error("erasing {length} B of {partition} at {at:#x}")]
    Erase {
        partition: &'static str,
        at: usize,
        length: usize,
        #[source]
        source: esp_idf_svc::sys::EspError,
    },
    #[error("reading {length} B of {partition} at {at:#x}")]
    Read {
        partition: &'static str,
        at: usize,
        length: usize,
        #[source]
        source: esp_idf_svc::sys::EspError,
    },
    #[error("writing {length} B of {partition} at {at:#x}")]
    Write {
        partition: &'static str,
        at: usize,
        length: usize,
        #[source]
        source: esp_idf_svc::sys::EspError,
    },
}

/// A claim on a partition's flag, cleared on drop.
struct Hold(&'static AtomicBool);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A partition of the table, named for errors.
pub struct Partition {
    name: &'static str,
    flash: EspPartition,
    // Must stay after `flash`: fields drop in order, and the flag must outlive the handle.
    _hold: Hold,
}

impl Partition {
    /// The partition labelled `config`, of type data and subtype undefined.
    pub fn config() -> Result<Self, Unfound> {
        const NAME: &str = "the config partition";
        if CONFIG.swap(true, Ordering::Acquire) {
            return Err(Unfound::Held(NAME));
        }
        let claim = Hold(&CONFIG);
        #[expect(unsafe_code, reason = "esp-idf-svc's wrapper is itself unsafe")]
        // SAFETY: `CONFIG` admits one `Partition` for the label until it drops, and nothing else
        // here looks this partition up, so no two `EspPartition`s for it are alive at once.
        let found = unsafe { EspPartition::cnew(c"config") };
        // esp-idf-svc 0.53.0 never returns Err here (src/partition.rs:285-299).
        found
            .ok()
            .flatten()
            .filter(|flash| {
                flash.partition_type() == EspPartitionType::Data(EspDataPartitionSubtype::Undefined)
            })
            .map(|flash| Self {
                name: NAME,
                flash,
                _hold: claim,
            })
            .ok_or(Unfound::Absent(NAME))
    }

    /// The `nvs_keys` data partition that holds the encrypted NVS XTS keys on fused builds.
    pub fn nvs_keys() -> Result<Self, Unfound> {
        Self::find(
            "nvs_keys",
            EspPartitionType::Data(EspDataPartitionSubtype::NvsKeys),
            &NVS_KEYS,
        )
    }

    /// The node's slot, `ota_0`.
    pub fn slot() -> Result<Self, Unfound> {
        Self::find(
            "the node's slot",
            EspPartitionType::App(EspAppPartitionSubtype::Ota(0)),
            &SLOT,
        )
    }

    fn find(
        name: &'static str,
        kind: EspPartitionType,
        held: &'static AtomicBool,
    ) -> Result<Self, Unfound> {
        if held.swap(true, Ordering::Acquire) {
            return Err(Unfound::Held(name));
        }
        let claim = Hold(held);
        #[expect(unsafe_code, reason = "esp-idf-svc's wrapper is itself unsafe")]
        // SAFETY: `held` admits one `Partition` per kind until it drops, so no two
        // `EspPartition`s for one partition are alive at once, as the wrapper requires.
        let found = unsafe { EspPartition::find_first(kind) };
        // esp-idf-svc 0.53.0 never returns Err here (src/partition.rs:310-321).
        let partition = found.ok().flatten().map(|flash| Self {
            name,
            flash,
            _hold: claim,
        });
        partition.ok_or(Unfound::Absent(name))
    }

    /// Its offset in flash, in bytes.
    pub fn address(&self) -> usize {
        self.flash.address()
    }

    /// ESP-IDF's entry for it, in the partition table loaded while the app runs.
    pub fn handle(&self) -> *const esp_partition_t {
        self.flash.handle()
    }

    /// Whether the partition table flags this partition as hardware-encrypted.
    pub fn is_encrypted(&self) -> bool {
        #[expect(
            unsafe_code,
            reason = "reading a flag from ESP-IDF's static partition entry"
        )]
        // SAFETY: `self.handle()` points into ESP-IDF's static partition table for the app's lifetime.
        unsafe {
            (*self.handle()).encrypted
        }
    }

    /// In bytes.
    pub fn size(&self) -> usize {
        self.flash.size()
    }

    pub fn erase(&mut self, range: Range<usize>) -> Result<(), Flash> {
        let erased = self.flash.erase(range.start, range.len());
        erased.map_err(|source| Flash::Erase {
            partition: self.name,
            at: range.start,
            length: range.len(),
            source,
        })
    }

    pub fn read(&mut self, at: usize, into: &mut [u8]) -> Result<(), Flash> {
        let length = into.len();
        self.flash.read(at, into).map_err(|source| Flash::Read {
            partition: self.name,
            at,
            length,
            source,
        })
    }

    /// Reads physical flash bytes without decrypting, so erased `0xFF` bytes stay `0xFF` under
    /// hardware Flash Encryption (ESP-IDF v5.5.6 `components/esp_partition/partition_target.c:91`).
    pub fn read_raw(&mut self, at: usize, into: &mut [u8]) -> Result<(), Flash> {
        let length = into.len();
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        // SAFETY: `self.handle()` points into ESP-IDF's partition table, and `into` is valid for
        // `length` writable bytes for the duration of the call.
        let read =
            unsafe { esp_partition_read_raw(self.handle(), at, into.as_mut_ptr().cast(), length) };
        esp!(read).map_err(|source| Flash::Read {
            partition: self.name,
            at,
            length,
            source,
        })
    }

    pub fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Flash> {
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
            &OTADATA,
        )
        .map(Self)
    }

    /// Erases it, unless every physical byte of it reads erased.
    pub fn erase(&mut self) -> Result<(), Flash> {
        let size = self.0.size();
        let mut bytes = vec![0; size];
        self.0.read_raw(0, &mut bytes)?;
        if bytes.iter().all(|&byte| byte == 0xFF) {
            return Ok(());
        }
        self.0.erase(0..size)
    }
}
