//! Spec 00, Behaviour and Boundaries & constraints: each thread checks its stack, lock-free.

use core::num::NonZeroU32;
use std::sync::OnceLock;
use std::time::Instant;

use esp_idf_svc::sys::{ESP_TASK_MAIN_STACK, uxTaskGetStackHighWaterMark};
use tender_fw_boot::stacks::{LowWater, SampleGates, Thread};
use tender_fw_esp32p4::ui;
use tender_fw_runtime::host::RuntimeHost;

use crate::esp_host::EspHost;
use crate::{NODE_STACK, freshness};

/// Period for main, tokio, and UI stack walks (spec 00, Boundaries & constraints).
const SAMPLE_EVERY: NonZeroU32 = NonZeroU32::MIN.saturating_add(59);

static LOW_WATER: LowWater = LowWater::new();
static GATES: SampleGates = SampleGates::new(SAMPLE_EVERY);

/// Records the least the calling thread's stack has had free as `thread`'s, and returns it, in
/// bytes. It reads all of that free part.
pub fn measure(thread: Thread) -> u32 {
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: a null handle names the calling task, whose stack the call only reads.
    let free = unsafe { uxTaskGetStackHighWaterMark(core::ptr::null_mut()) };
    LOW_WATER.record(thread, free);
    free
}

/// [`measure`] for `thread`, lock-free and at most once in [`SAMPLE_EVERY`].
pub fn measure_periodic(thread: Thread) {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let elapsed = ORIGIN.get_or_init(Instant::now).elapsed().as_secs();
    let now_secs = u32::try_from(elapsed).unwrap_or(u32::MAX - 1);
    if GATES.claim(thread, now_secs) {
        measure(thread);
    }
}

pub fn log() {
    log::info!("{}", LOW_WATER.line(size));
}

fn size(thread: Thread) -> u32 {
    let bytes = match thread {
        Thread::Freshness => freshness::STACK,
        Thread::Main => return ESP_TASK_MAIN_STACK,
        Thread::Node => NODE_STACK,
        Thread::Tokio => EspHost::WORKER_STACK,
        Thread::Ui => ui::STACK,
    };
    u32::try_from(bytes).unwrap_or(u32::MAX)
}
