//! Spec 00, Failure Modes: what a boot does when it fails to join Wi-Fi or to reach a running node
//! in time, restarting the board a bounded number of times in a row.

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

/// How far a boot has got, as the boot, the node and the deadline see it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Booting,
    Halted,
    Running,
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

    /// The phase once the node starts: a halted boot stays halted.
    #[must_use]
    pub fn ran(self) -> Self {
        match self {
            Self::Booting | Self::Running => Self::Running,
            Self::Halted => Self::Halted,
        }
    }

    /// What the deadline does in this phase, given the count, if one was read, and its value
    /// stored when the boot began.
    pub fn deadline<C>(self, count: Option<(C, u8)>) -> Deadline<C> {
        match (self, count) {
            (Self::Booting, _) => Deadline::Fail,
            (Self::Halted, _) | (Self::Running, None | Some((_, 0))) => Deadline::Nothing,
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

    #[test]
    fn a_halted_boot_stays_halted_when_its_node_starts() {
        assert_eq!(
            [Phase::Booting, Phase::Halted, Phase::Running].map(Phase::ran),
            [Phase::Running, Phase::Halted, Phase::Running]
        );
    }

    #[test]
    fn a_halted_boot_goes_no_further() {
        assert_eq!(
            [Phase::Booting, Phase::Halted, Phase::Running].map(Phase::goes_on),
            [true, false, true]
        );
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
