//! Specs 00, 01 and 02: boot restarts, the running node's background-reader coordinator, what its
//! loop waits on, its invoice outbox and how it follows an invoice, what a start logs of coins held
//! locked, how little stack its threads have had free, and when Wi-Fi setup opens.

use emlit_wifi::{Credentials, Proof, Setup, Stored};

pub mod asks;
pub mod follow;
pub mod locks;
pub mod node;
pub mod outbox;
pub mod pending;
pub mod stacks;

/// Restarts in a row that a failing boot may take before it halts instead.
pub const LIMIT: u8 = 3;

/// How the boot began.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reset {
    /// Any reset but a software one: power, the reset line, a panic, a watchdog.
    Other,
    /// A software restart, the firmware's own or a library's.
    Software,
}

/// What a boot does once it has failed.
#[derive(Debug, Eq, PartialEq)]
pub enum Next<E> {
    /// Halts on the error, leaving the count as stored.
    Halt(E),
    /// Stores `taken` as the count, then restarts the board.
    Restart { taken: u8, error: E },
}

/// What follows `error`, given the count `stored` before it, zero if none, and how the boot began.
/// Only a software restart carries the count over; any other reset starts it at zero.
pub fn after<E>(stored: u8, reset: Reset, error: E) -> Next<E> {
    let carried = match reset {
        Reset::Other => 0,
        Reset::Software => stored,
    };
    if carried < LIMIT {
        Next::Restart {
            taken: carried + 1,
            error,
        }
    } else {
        Next::Halt(error)
    }
}

/// What the boot's station does with the credentials NVS holds, once it starts (spec 02).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Station<'a> {
    /// Join with them.
    Join(&'a Stored),
    /// Show setup, on the stored credentials if a person asked for setup on them.
    Setup(Option<&'a Credentials>),
}

impl<'a> From<Option<&'a Stored>> for Station<'a> {
    fn from(stored: Option<&'a Stored>) -> Self {
        match stored {
            None => Self::Setup(None),
            Some(Stored {
                credentials,
                setup: Setup::Asked,
                ..
            }) => Self::Setup(Some(credentials)),
            Some(
                stored @ Stored {
                    setup: Setup::Unasked,
                    ..
                },
            ) => Self::Join(stored),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// The connect call failed, or the station did not associate in time.
    Associate,
    /// The station did not start, or associated without an address.
    Other,
}

/// Whether a join that failed this way opens setup instead of restarting (spec 02).
pub const fn opens_setup(proof: Proof, failure: Failure) -> bool {
    matches!((proof, failure), (Proof::Unproven, Failure::Associate))
}

/// How far a boot has got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Booting,
    Halted,
    Running,
    /// Waiting for a person on the setup screen, which ends in a restart or a halt.
    Setup,
}

/// What the deadline does once it has passed, or once the boot has left [`Phase::Booting`].
#[derive(Debug, Eq, PartialEq)]
pub enum Deadline<C> {
    /// Stores a count of zero over `C`.
    Clear(C),
    /// Fails the boot as late, through [`after`].
    Fail,
    Nothing,
}

impl Phase {
    /// Whether the boot takes another step, restarts, or shows a halt: not once it has halted.
    pub fn goes_on(self) -> bool {
        self != Self::Halted
    }

    /// The phase once the node starts: a halted boot stays halted, and one waiting on setup
    /// starts no node.
    #[must_use]
    pub fn ran(self) -> Self {
        match self {
            Self::Booting | Self::Running => Self::Running,
            Self::Halted => Self::Halted,
            Self::Setup => Self::Setup,
        }
    }

    /// The phase once the boot waits on setup: none but a booting one does.
    #[must_use]
    pub fn waits(self) -> Self {
        match self {
            Self::Booting | Self::Setup => Self::Setup,
            Self::Halted => Self::Halted,
            Self::Running => Self::Running,
        }
    }

    /// What the deadline does in this phase, given the count, if one was read, and its value
    /// stored when the boot began.
    pub fn deadline<C>(self, count: Option<(C, u8)>) -> Deadline<C> {
        match (self, count) {
            (Self::Booting, _) => Deadline::Fail,
            (Self::Halted | Self::Setup, _) | (Self::Running, None | Some((_, 0))) => {
                Deadline::Nothing
            }
            // The stored count, not the one `after` carries: one left before any other reset goes.
            (Self::Running, Some((count, _))) => Deadline::Clear(count),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_boot_restarts_until_the_limit_then_halts() {
        let failed = |stored| after(stored, Reset::Software, ());
        assert_eq!(
            (0..=LIMIT).map(failed).collect::<Vec<_>>(),
            [
                Next::Restart {
                    taken: 1,
                    error: ()
                },
                Next::Restart {
                    taken: 2,
                    error: ()
                },
                Next::Restart {
                    taken: 3,
                    error: ()
                },
                Next::Halt(()),
            ]
        );
    }

    #[test]
    fn any_reset_but_a_software_one_starts_the_count_over() {
        assert_eq!(
            after(LIMIT, Reset::Other, ()),
            Next::Restart {
                taken: 1,
                error: ()
            }
        );
    }

    const PHASES: [Phase; 4] = [Phase::Booting, Phase::Halted, Phase::Running, Phase::Setup];

    #[test]
    fn a_halted_boot_stays_halted_when_its_node_starts() {
        assert_eq!(
            PHASES.map(Phase::ran),
            [Phase::Running, Phase::Halted, Phase::Running, Phase::Setup]
        );
    }

    #[test]
    fn a_halted_boot_goes_no_further() {
        assert_eq!(PHASES.map(Phase::goes_on), [true, false, true, true]);
    }

    #[test]
    fn only_a_booting_boot_comes_to_wait_on_setup() {
        assert_eq!(
            PHASES.map(Phase::waits),
            [Phase::Setup, Phase::Halted, Phase::Running, Phase::Setup]
        );
    }

    #[test]
    fn the_deadline_does_not_run_while_setup_waits() {
        assert_eq!(Phase::Setup.deadline(Some(((), LIMIT))), Deadline::Nothing);
    }

    fn stored(setup: Setup) -> Option<Stored> {
        let credentials = "Larkspur".parse().ok().zip("correct horse".parse().ok());
        credentials.map(|(ssid, password)| Stored {
            credentials: emlit_wifi::Credentials { ssid, password },
            proof: Proof::Proven,
            setup,
        })
    }

    #[test]
    fn a_boot_with_no_stored_credentials_opens_setup() {
        assert_eq!(Station::from(None), Station::Setup(None));
    }

    #[test]
    fn a_boot_whose_stored_value_asks_for_setup_opens_it_on_the_stored_credentials() {
        let asked = stored(Setup::Asked);
        assert!(asked.as_ref().is_some_and(|asked| {
            Station::from(Some(asked)) == Station::Setup(Some(&asked.credentials))
        }));
    }

    #[test]
    fn a_boot_joins_with_stored_credentials_that_ask_for_no_setup() {
        let unasked = stored(Setup::Unasked);
        assert!(
            unasked
                .as_ref()
                .is_some_and(|unasked| Station::from(Some(unasked)) == Station::Join(unasked))
        );
    }

    #[test]
    fn only_credentials_that_never_joined_and_failed_to_associate_open_setup() {
        let opens = [Proof::Proven, Proof::Unproven].map(|proof| {
            [Failure::Associate, Failure::Other].map(|failure| opens_setup(proof, failure))
        });
        assert_eq!(opens, [[false, false], [true, false]]);
    }

    #[test]
    fn the_deadline_fails_a_boot_still_booting_and_leaves_a_halted_one() {
        assert_eq!(
            [
                Phase::Booting.deadline(Some(((), LIMIT))),
                Phase::Halted.deadline(Some(((), LIMIT)))
            ],
            [Deadline::Fail, Deadline::Nothing]
        );
    }

    #[test]
    fn a_running_node_clears_a_stored_count_and_stores_nothing_without_one() {
        assert_eq!(
            [
                Phase::Running.deadline(Some(((), LIMIT))),
                Phase::Running.deadline(Some(((), 0))),
                Phase::Running.deadline(None::<((), u8)>)
            ],
            [Deadline::Clear(()), Deadline::Nothing, Deadline::Nothing]
        );
    }
}
