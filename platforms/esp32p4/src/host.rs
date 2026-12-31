//! Specs 00 and 01: what the node needs of the platform it runs on and of the UI it answers.

use core::ffi::CStr;

use tender_fw_ui::{Answer, Report, Unsent};
use tender_node::VssLeaseLost;

/// The platform's side of the node.
pub trait RuntimeHost: Clone + Send + Sync + 'static {
    type Error: std::error::Error + Send + Sync + 'static;
    /// Held for as long as tokio's I/O driver may run.
    type Eventfs;
    /// Bytes of each tokio thread's stack.
    const WORKER_STACK: usize;

    /// An id of the calling task, if the platform has one.
    fn current_task(&self) -> Option<usize>;
    fn fill_random(&self, bytes: &mut [u8]);
    fn log_telemetry(&self);
    fn mount_eventfs(&self, descriptors: usize) -> Result<Self::Eventfs, Self::Error>;
    fn on_lease_lost(&self, lost: VssLeaseLost);
    /// Called on the exiting worker thread.
    fn on_worker_stop(&self);
    fn on_worker_unpark(&self);
    /// Lowers the calling thread to the idle priority.
    fn share_core_with_idle(&self);
    /// Has the threads the calling thread starts from now on keep their stacks in PSRAM.
    fn spawn_threads_in_psram(&self, name: &'static CStr) -> Result<(), Self::Error>;
}

/// The node's way to the UI.
pub trait UiBridge {
    fn answer(&self, answer: Answer) -> Result<(), Unsent>;
    fn report(&self, report: Report);
}
