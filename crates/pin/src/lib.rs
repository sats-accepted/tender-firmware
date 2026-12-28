//! Spec 07: the owner PIN's secrets, key derivation, stored form, lockout and gate.

#![forbid(unsafe_code)]

mod backoff;
mod gate;
mod kdf;
mod secret;
mod stored;

pub use backoff::{Backoff, cooldown};
pub use gate::{FinishStep, GateCheck, GateRefusal, PinEpoch, PinGate, PinStatus, VerifyStep};
pub use kdf::{DEFAULT_ITERATIONS, Iterations, MAX_ITERATIONS, MIN_ITERATIONS, derive};
pub use secret::{Hash, PIN_LEN, Pin, PinEntry, PushError, Salt};
pub use stored::{MARKER, STORED_LEN, StoredPin, Unreadable, VERSION};
