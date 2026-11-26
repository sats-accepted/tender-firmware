//! Spec 01, Rendering: what passes between the UI and whatever backs it, the node or a fake.

use crate::address::{Address, ParseAddressError};
use crate::amount::Sats;
use crate::model::{Step, Time};

/// What the backer last reported: each report replaces the one before.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Report {
    /// The node returned this error and stopped.
    Halted {
        error: String,
    },
    Running(Readings),
    Starting(Step),
}

/// The running node's figures, as last read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Readings {
    pub peers: usize,
    pub spendable: Sats,
    /// When the on-chain wallet last synced, if it ever has.
    pub synced: Option<Time>,
    pub total: Sats,
}

/// What the UI asks the backer for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Request {
    /// A new address to receive to.
    Address,
}

/// The backer's answer to a [`Request`], or why it has none, as the screen shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Answer {
    Address(Result<Address, NoAddress>),
}

/// Why an address request got no address.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoAddress {
    #[error("an address the screen will not show")]
    Invalid(#[source] ParseAddressError),
    /// The node's own error, as text, as the core cannot name its type.
    #[error("asking the node for an address: {reason}")]
    Node { reason: String },
    #[error("asking for an address")]
    Unsent(#[source] Unsent),
}

/// Requests of one kind the queue to the backer holds at once, as the core waits for one at a
/// time; answers have as much room.
pub const ROOM: usize = 1;

/// Why something sent across the boundary, a request or an answer, did not cross it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unsent {
    #[error("the other end has stopped")]
    Closed,
    #[error("{ROOM} already waiting, the most there can be")]
    Full,
}
