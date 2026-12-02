//! Spec 01, Rendering: what passes between the UI and whatever backs it, the node or a fake.

use emlit_wifi::Scan;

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
    /// The boot waits on setup (spec 02), with the scan it made first.
    Setup {
        scan: Result<Scan, NoScan>,
    },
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
    /// The access points in range (spec 02).
    Scan,
}

/// The backer's answer to a [`Request`], or why it has none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Answer {
    Address(Result<Address, NoAddress>),
    Scan(Result<Scan, NoScan>),
}

/// Why an address request got no address.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoAddress {
    #[error("an address the screen will not show")]
    Invalid(#[source] ParseAddressError),
    #[error("asking the node for an address: {reason}")]
    Node { reason: String },
    #[error("asking for an address")]
    Unsent(#[source] Unsent),
}

/// Why a scan has no result.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoScan {
    /// ESP-IDF's error, as its text (spec 02, Boundaries).
    #[error("scanning: {reason}")]
    Driver { reason: String },
    #[error("asking for a scan")]
    Unsent(#[source] Unsent),
}

/// Requests of one kind the queue to the backer holds at once; answers have as much room.
pub const ROOM: usize = 1;

/// Why something sent across the boundary, a request or an answer, did not cross it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unsent {
    #[error("the other end has stopped")]
    Closed,
    #[error("{ROOM} already waiting, the most there can be")]
    Full,
}
