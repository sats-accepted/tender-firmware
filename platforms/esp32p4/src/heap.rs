//! Spec 00, "Does LDK's routing fit?": ESP-IDF's heap and stack counters, the board's measure of
//! memory, with their unsafe calls in one place.

use core::fmt;
use std::time::{Duration, Instant};

use esp_idf_svc::sys::{
    EspError, MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM, esp, heap_caps_get_free_size,
    heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size, heap_caps_get_total_size,
    heap_caps_monitor_local_minimum_free_size_start,
    heap_caps_monitor_local_minimum_free_size_stop, uxTaskGetStackHighWaterMark,
};

/// The two heaps the board draws on.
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
        #[allow(unsafe_code)]
        unsafe {
            heap_caps_get_free_size(self.caps())
        }
    }

    pub fn largest_block(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[allow(unsafe_code)]
        unsafe {
            heap_caps_get_largest_free_block(self.caps())
        }
    }

    pub fn total(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[allow(unsafe_code)]
        unsafe {
            heap_caps_get_total_size(self.caps())
        }
    }

    /// The lowest free size since boot, or since the monitor started.
    fn minimum_free(self) -> usize {
        // SAFETY: reads allocator state; any caps mask is accepted.
        #[allow(unsafe_code)]
        unsafe {
            heap_caps_get_minimum_free_size(self.caps())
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

/// What a step cost one region: bytes left allocated, and its low point below the start; an upper
/// bound where the region spans several heaps, as ESP-IDF sums each heap's own minimum.
#[derive(Clone, Copy, Debug)]
pub struct Usage {
    pub peak: usize,
    pub retained: isize,
}

/// What a step cost: its time, and its usage of each region in `Region::ALL` order.
#[derive(Clone, Copy, Debug)]
pub struct Cost {
    pub elapsed: Duration,
    pub usage: [Usage; Region::ALL.len()],
}

/// Runs `step`, measuring its `Cost`. Steps must not nest: ESP-IDF has one monitor and does not
/// refuse a second start.
///
/// # Errors
/// ESP-IDF's error when the monitor will not stop.
pub fn measure<T>(step: impl FnOnce() -> T) -> Result<(T, Cost), EspError> {
    // SAFETY: starts ESP-IDF's local-minimum tracking; no arguments.
    #[allow(unsafe_code)]
    esp!(unsafe { heap_caps_monitor_local_minimum_free_size_start() })?;
    // Between start and stop, so the monitor's own array is in both readings.
    let before = Region::ALL.map(Region::free);
    let start = Instant::now();
    let value = step();
    let elapsed = start.elapsed();
    let lowest = Region::ALL.map(Region::minimum_free);
    let after = Region::ALL.map(Region::free);
    // SAFETY: stops the tracking started above.
    #[allow(unsafe_code)]
    esp!(unsafe { heap_caps_monitor_local_minimum_free_size_stop() })?;
    let usage = core::array::from_fn(|i| Usage {
        peak: before[i].saturating_sub(lowest[i]),
        retained: before[i].wrapping_sub(after[i]).cast_signed(),
    });
    Ok((value, Cost { elapsed, usage }))
}

/// Bytes of the calling task's stack never used so far (ESP-IDF counts stacks in bytes).
pub fn stack_unused() -> u32 {
    // SAFETY: a null handle means the calling task.
    #[allow(unsafe_code)]
    unsafe {
        uxTaskGetStackHighWaterMark(core::ptr::null_mut())
    }
}

/// Logs each region's total, free and largest free block.
pub fn log() {
    for region in Region::ALL {
        log::info!(
            "{region} heap: {} B total, {} B free, largest block {} B",
            region.total(),
            region.free(),
            region.largest_block()
        );
    }
}
