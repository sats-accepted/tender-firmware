//! Spec 01, Rendering: what passes between the UI and whatever backs it, the node or a fake.

use emlit_seed::Entropy;
use emlit_seed::words::Count;
use emlit_wifi::{Credentials, Scan};

use crate::address::{Address, ParseAddressError};
use crate::amount::Sats;
use crate::model::{Step, Time};

/// What the backer last reported: each report replaces the one before.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Report {
    /// The node returned this error and stopped.
    Halted {
        error: String,
        on: Halt,
    },
    Running(Readings),
    /// The boot waits on seed setup, as NVS holds no seed, or holds one whose backup is shown
    /// (spec 03).
    Seed {
        /// Some only for a seed stored with its backup shown.
        backup: Option<Entropy>,
    },
    /// The boot waits on setup (spec 02), with the scan it made first, and the stored
    /// credentials it opens on, if any.
    Setup {
        filled: Option<Filled>,
        scan: Result<Scan, NoScan>,
    },
    Starting(Step),
}

/// What the boot halted on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Halt {
    /// Checking the image's version, before Wi-Fi (spec 04).
    Floor,
    Other,
    /// Reading or setting up the seed, before Wi-Fi (spec 03).
    Seed,
}

/// Stored credentials setup opens on: those a person asked to change, or those that never
/// joined and just failed to associate, with the station's `wifi_err_reason_t` then.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Filled {
    pub credentials: Credentials,
    pub reason: Option<u16>,
}

/// The running node's figures, as last read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Readings {
    pub peers: usize,
    /// On its way and never added to `spendable`, `None` only at zero millisatoshis.
    pub pending: Option<Sats>,
    pub spendable: Sats,
    /// When the chain view behind the balance last synced, if both of the node's wallets have.
    pub synced: Option<Time>,
    /// Tender found funds in neither `spendable` nor `pending` (spec 01, Screens).
    pub uncounted: bool,
}

/// What the UI asks the backer for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Store this seed's backup as acknowledged and restart the board (spec 03); answered only
    /// if it cannot.
    Acknowledge(Entropy),
    /// A new address to receive to.
    Address,
    /// Draw a seed of this many words, store it with its backup shown, and answer with it
    /// (spec 03).
    Create(Count),
    /// Store this seed, its backup acknowledged, and restart the board (spec 03); answered only
    /// if it cannot.
    Import(Entropy),
    /// Store these credentials and restart the board (spec 02); answered only if it cannot.
    Join(Credentials),
    /// The access points in range (spec 02).
    Scan,
    /// Mark the stored credentials as asking for setup and restart (spec 02); answered only if
    /// it cannot.
    Setup,
}

/// The backer's answer to a [`Request`], or why it has none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Answer {
    Acknowledge(NoStore),
    Address(Result<Address, NoAddress>),
    Create(Result<Entropy, NoCreate>),
    Import(NoStore),
    Join(NoJoin),
    Scan(Result<Scan, NoScan>),
    Setup(NoJoin),
}

/// Where the boot is when a request comes that it answers only in another phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Elsewhere {
    #[error("the boot halted")]
    Halted,
    #[error("the boot runs the node")]
    Running,
    #[error("the boot waits on seed setup")]
    SeedSetup,
    #[error("the boot waits on Wi-Fi setup")]
    WifiSetup,
}

/// Why an address request got no address.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoAddress {
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("an address the screen will not show")]
    Invalid(#[source] ParseAddressError),
    #[error("asking the node for an address: {reason}")]
    Node { reason: String },
    #[error("asking for an address")]
    Unsent(#[source] Unsent),
}

/// Why Create drew or stored no seed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoCreate {
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    /// The firmware's reading of the RNG's entropy source, as its text (spec 03, Constraints).
    #[error("refusing to draw a seed: {reason}")]
    Off { reason: String },
    /// The firmware's reason, as its text.
    #[error("reading the seed's slot: {reason}")]
    Read { reason: String },
    #[error("a seed is already stored, and a seed is never replaced")]
    Stored,
    #[error("asking to create a seed")]
    Unsent(#[source] Unsent),
    /// ESP-IDF's error, as its text (spec 02, Boundaries).
    #[error("writing the seed to NVS: {reason}")]
    Write { reason: String },
}

/// Why a join's credentials, or a request for setup, were not stored, so the board did not
/// restart.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoJoin {
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("setup already shows")]
    Showing,
    /// ESP-IDF's error, as its text (spec 02, Boundaries).
    #[error("storing the credentials: {reason}")]
    Store { reason: String },
    #[error("asking to join")]
    Unsent(#[source] Unsent),
}

/// Why an imported seed, or a backup's acknowledgement, was not stored, so the board did not
/// restart.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoStore {
    #[error("no seed is stored whose backup to acknowledge")]
    Absent,
    /// ESP-IDF's error, as its text (spec 02, Boundaries).
    #[error("clearing the count of boot restarts: {reason}")]
    Count { reason: String },
    #[error("another seed is already stored, and a seed is never replaced")]
    Differs,
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    /// The firmware's reason, as its text.
    #[error("reading the seed's slot: {reason}")]
    Read { reason: String },
    #[error("asking to store the seed")]
    Unsent(#[source] Unsent),
    /// ESP-IDF's error, as its text (spec 02, Boundaries).
    #[error("writing the seed to NVS: {reason}")]
    Write { reason: String },
}

/// Why a scan has no result.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoScan {
    /// ESP-IDF's error, as its text (spec 02, Boundaries).
    #[error("scanning: {reason}")]
    Driver { reason: String },
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("asking for a scan")]
    Unsent(#[source] Unsent),
}

/// The room a shell gives its queue of requests to the backer, of any kind, and of answers back.
pub const ROOM: usize = 1;

/// Why something sent across the boundary, a request or an answer, did not cross it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unsent {
    #[error("the other end has stopped")]
    Closed,
    #[error("{ROOM} already waiting, the most there can be")]
    Full,
}
