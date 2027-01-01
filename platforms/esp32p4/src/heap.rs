//! Spec 00, Behaviour: ESP-IDF's heap counters for internal RAM and PSRAM.

use core::fmt;

use esp_idf_svc::sys::{
    MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM, heap_caps_get_free_size,
    heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size, heap_caps_get_total_size,
};

#[derive(Clone, Copy, Debug)]
enum Region {
    Internal,
    Psram,
}

impl Region {
    const ALL: [Self; 2] = [Self::Internal, Self::Psram];

    fn caps(self) -> u32 {
        match self {
            Self::Internal => MALLOC_CAP_INTERNAL,
            Self::Psram => MALLOC_CAP_SPIRAM,
        }
    }

    fn free(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_free_size(self.caps())
        }
    }

    fn largest_block(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_largest_free_block(self.caps())
        }
    }

    /// The lowest free size since boot.
    fn lowest_free(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_minimum_free_size(self.caps())
        }
    }

    fn total(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_total_size(self.caps())
        }
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Internal => "internal",
            Self::Psram => "psram",
        })
    }
}

pub fn log() {
    for region in Region::ALL {
        log::info!(
            "{region} heap: {} B total, {} B free, lowest {} B, largest block {} B",
            region.total(),
            region.free(),
            region.lowest_free(),
            region.largest_block()
        );
    }
}

/// Live PSRAM free and largest contiguous block in KiB for the diagnostic Support QR.
pub fn snapshot() -> tender_fw_ui::HeapStats {
    tender_fw_ui::HeapStats {
        psram_free_kib: u32::try_from(Region::Psram.free() / 1024).unwrap_or(u32::MAX),
        psram_largest_kib: u32::try_from(Region::Psram.largest_block() / 1024).unwrap_or(u32::MAX),
    }
}
