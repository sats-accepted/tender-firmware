//! Spec 01, Rendering: the view model, a pure value the shell builds from the node's readings.

use core::fmt;

use bech32::{Hrp, hrp};

use crate::address::Address;
use crate::amount::Sats;

/// What the screens show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Model {
    pub network: Network,
    pub phase: Phase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Network {
    Mutinynet,
}

impl Network {
    /// Its segwit addresses' human-readable part: mutinynet is a signet.
    pub const fn hrp(self) -> Hrp {
        match self {
            Self::Mutinynet => hrp::TB,
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mutinynet => "mutinynet",
        })
    }
}

/// Where the node is in its life.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    /// The node returned this error and stopped.
    Halted {
        error: String,
    },
    Running {
        readings: Readings,
        screen: Screen,
    },
    Starting(Step),
}

/// The running node's screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Screen {
    Receive(Receive),
    Status,
}

/// The address the node handed out for the receive screen, or why it did not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Receive {
    Address(Address),
    Failed { error: String },
}

/// The boot step under way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Clock,
    Node,
    Wifi,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Clock => "setting the clock",
            Self::Node => "building the node",
            Self::Wifi => "joining Wi-Fi",
        })
    }
}

/// The running node's figures, as last read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Readings {
    pub peers: usize,
    pub spendable: Sats,
    pub synced: Synced,
    pub total: Sats,
}

/// How long ago the on-chain wallet last synced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Synced {
    Ago { minutes: u64 },
    Never,
}

impl fmt::Display for Synced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ago { minutes } => write!(f, "wallet synced {minutes} min ago"),
            Self::Never => f.write_str("wallet never synced"),
        }
    }
}
