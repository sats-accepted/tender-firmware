//! Spec 05, The host program: its pure core. The console's bytes, the script's steps and the time
//! go in; what to send, reset, read back and report comes out.

mod console;
mod qr;
mod report;
mod reset;
mod script;
mod session;

pub use qr::codes;
pub use report::report;
pub use reset::while_held;
pub use script::{BadStep, Script, Since, Step};
pub use session::{Done, Effect, Failure, Finished, Note, Session};
