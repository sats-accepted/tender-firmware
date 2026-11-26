//! Spec 01, Rendering: what passes between the UI and whatever backs it, the node or a fake.

use crate::address::Address;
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
    Address(Result<Address, String>),
}
