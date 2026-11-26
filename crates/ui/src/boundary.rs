//! Spec 01, Rendering: what passes between the UI and whatever backs it, the node or a fake.

use crate::address::Address;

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
