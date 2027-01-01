//! Spec 07: the owner PIN's secrets, key derivation, stored form, lockout and gate.

#![forbid(unsafe_code)]

mod backoff;
mod gate;
mod kdf;
mod secret;
mod stored;

pub use backoff::{Backoff, cooldown};
pub use gate::{
    FinishStep, GateCheck, GateRefusal, PinEpoch, PinGate, PinPolicy, PinStatus, VerifyStep,
};
pub use kdf::{DEFAULT_ITERATIONS, Iterations, MAX_ITERATIONS, MIN_ITERATIONS, derive};
pub use secret::{BindTag, Hash, PIN_LEN, Pin, PinEntry, PushError, Salt};
pub use stored::{
    EncodedPin, MARKER, STORED_BOUND_LEN, STORED_LEN, STORED_MAX_LEN, StoredPin, Unreadable,
    VERSION, VERSION_BOUND,
};
