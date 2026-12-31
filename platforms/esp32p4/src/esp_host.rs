//! Specs 00 and 01: the node's platform on ESP-IDF, and its way to the UI.

use core::ffi::CStr;

use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::sys::{ESP_TASK_PRIO_MIN, EspError, vTaskPrioritySet};
use tender_fw_board::psram;
use tender_fw_boot::stacks::Thread;
use tender_fw_esp32p4::heap;
use tender_fw_esp32p4::ui::{Answerer, Reporter};
use tender_fw_runtime::host::{RuntimeHost, UiBridge};
use tender_fw_ui::{Answer, Report, Unsent};
use tender_node::VssLeaseLost;

use crate::stacks;

#[derive(Clone, Copy, Debug)]
pub struct EspHost;

impl RuntimeHost for EspHost {
    type Error = EspError;
    type Eventfs = MountedEventfs;
    /// One frame of LDK's peer handler takes 166,176 B (spec 00, External evidence).
    const WORKER_STACK: usize = 384 * 1024;

    fn current_task(&self) -> Option<usize> {
        Some(esp_idf_svc::hal::task::current()?.addr())
    }

    fn fill_random(&self, bytes: &mut [u8]) {
        // SAFETY: `bytes` is valid for writes of its length, the length passed (ESP-IDF v5.5.2
        // `components/esp_hw_support/include/esp_random.h:43`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            esp_idf_svc::sys::esp_fill_random(bytes.as_mut_ptr().cast(), bytes.len());
        }
    }

    fn log_telemetry(&self) {
        heap::log();
        stacks::measure(Thread::Node);
        stacks::log();
    }

    fn mount_eventfs(&self, descriptors: usize) -> Result<MountedEventfs, EspError> {
        MountedEventfs::mount(descriptors)
    }

    // The store panics on return, which resets the board (spec 00, Failure modes).
    fn on_lease_lost(&self, lost: VssLeaseLost) {
        log::error!("VSS lease lost at epoch {}: resetting", lost.lease_epoch);
    }

    fn on_worker_stop(&self) {
        stacks::measure(Thread::Tokio);
    }

    fn on_worker_unpark(&self) {
        stacks::measure_periodic(Thread::Tokio);
    }

    fn share_core_with_idle(&self) {
        // Moving priority 0 into ThreadSpawnConfiguration panics, and ESP-IDF would read it as unset
        // (esp-idf-hal 0.47.0 `src/task.rs:451`, ESP-IDF v5.5.2 `components/pthread/pthread.c:336`).
        // SAFETY: a null handle names the calling task, and the minimum is a valid priority.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            vTaskPrioritySet(core::ptr::null_mut(), ESP_TASK_PRIO_MIN);
        }
    }

    fn spawn_threads_in_psram(&self, name: &'static CStr) -> Result<(), EspError> {
        psram::spawn_threads_in_psram(name)
    }
}

pub struct EspUi {
    pub answerer: Answerer,
    pub reporter: Reporter,
}

impl UiBridge for EspUi {
    fn answer(&self, answer: Answer) -> Result<(), Unsent> {
        self.answerer.answer(answer)
    }

    fn report(&self, report: Report) {
        self.reporter.report(report);
    }
}
