//! Spec 05, Protocol: the remote image's pure core. A script's command lines, read a byte at a
//! time, and the lines that answer them.

mod command;
mod reply;

pub use command::{Bad, Cause, Command, Id, LINE_MAX, Reader, Verb};
pub use reply::{NotReply, Reply, Status};
