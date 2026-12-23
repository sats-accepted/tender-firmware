//! Spec 05, Protocol and Order: the remote image's pure core. A script's command lines, read a
//! byte at a time, the lines that answer them, and its tap beside the finger's.

mod command;
mod press;
mod reply;

pub use command::{Bad, Cause, Command, Id, LINE_MAX, Reader, Verb};
pub use press::{Pointer, Tap};
pub use reply::{NotReply, Reply, Status};
