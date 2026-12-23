//! Spec 05, Protocol and Order: the remote image's pure core. A script's command lines, read a
//! byte at a time, the lines that answer them, and its taps and shots on the UI's thread.

mod command;
mod press;
mod reply;
mod script;

pub use command::{Bad, Cause, Command, Id, LINE_MAX, Reader, Verb};
pub use press::{Pointer, Tap};
pub use reply::{NotReply, Reply, Status};
pub use script::{Answer, Ask, Script, Unread};
