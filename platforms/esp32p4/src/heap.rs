//! Spec 00, Constraints: ESP-IDF's heap counters for internal RAM and PSRAM.

use core::fmt;

use esp_idf_svc::sys::{
    MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM, heap_caps_get_free_size,
    heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size, heap_caps_get_total_size,
};

#[derive(Clone, Copy, Debug)]
pub enum Region {
    Internal,
    Psram,
}

impl Region {
    pub const ALL: [Self; 2] = [Self::Internal, Self::Psram];

    fn caps(self) -> u32 {
        match self {
            Self::Internal => MALLOC_CAP_INTERNAL,
            Self::Psram => MALLOC_CAP_SPIRAM,
        }
    }

    pub fn free(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_free_size(self.caps())
        }
    }

    pub fn largest_block(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_largest_free_block(self.caps())
        }
    }

    /// The lowest free size since boot.
    pub fn lowest_free(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_get_minimum_free_size(self.caps())
        }
    }

    pub fn total(self) -> usize {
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
