//! Spec 05, Protocol and Order: the protocol, which the host program shares, and the remote
//! image's pure core. A script's command lines, written and read, the lines that answer them, and
//! its taps, shots and scans on the UI's thread.

mod command;
mod inbox;
mod press;
mod reply;
mod script;

pub use command::{
    Bad, Cause, Command, Id, LINE_MAX, RESYNC, Reader, SCAN_CHUNK_MAX, ScanChunk, Verb,
};
pub use inbox::{Inbox, Order};
pub use press::{PanelState, Pointer, Tap};
pub use reply::{NotReply, Reply, Status};
pub use script::{Act, Answer, Ask, Sampled, Script, Unread};
