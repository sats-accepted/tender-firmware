//! Spec 00, Behavior and Constraints: each thread measures its own stack, with no lock held.

use core::time::Duration;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use emlit_boot::stacks::{LowWater, Thread};
use emlit_esp32p4::ui;
use esp_idf_svc::sys::{ESP_TASK_MAIN_STACK, uxTaskGetStackHighWaterMark};

use crate::{NODE_STACK, node};

/// A walk of a tokio thread's 384 KiB stack holds it for milliseconds (spec 00, Constraints).
const WORKER_EVERY: Duration = Duration::from_secs(60);

static LOW_WATER: LowWater = LowWater::new();

/// Records the least the calling thread's stack has had free as `thread`'s, and returns it, in
/// bytes. It reads all of that free part.
pub fn measure(thread: Thread) -> u32 {
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: a null handle names the calling task, whose stack the call only reads.
    let free = unsafe { uxTaskGetStackHighWaterMark(core::ptr::null_mut()) };
    LOW_WATER.record(thread, free);
    free
}

/// [`measure`] for tokio's worker, at most once in [`WORKER_EVERY`] whichever thread it is.
pub fn measure_worker() {
    static MEASURED: Mutex<Option<Instant>> = Mutex::new(None);
    let mut measured = MEASURED.lock().unwrap_or_else(PoisonError::into_inner);
    if measured.is_none_or(|at| at.elapsed() >= WORKER_EVERY) {
        measure(Thread::Tokio);
        *measured = Some(Instant::now());
    }
}

pub fn log() {
    log::info!("{}", LOW_WATER.line(size));
}

fn size(thread: Thread) -> u32 {
    let bytes = match thread {
        Thread::Main => return ESP_TASK_MAIN_STACK,
        Thread::Node => NODE_STACK,
        Thread::Tokio => node::WORKER_STACK,
        Thread::Ui => ui::STACK,
    };
    u32::try_from(bytes).unwrap_or(u32::MAX)
}
