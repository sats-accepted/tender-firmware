//! Spec 00, Failure Modes: what a boot does after joining Wi-Fi, restarting the board on a failed
//! join a bounded number of times in a row.

/// Restarts in a row that a boot failing to join may take before it halts instead.
pub const LIMIT: u8 = 3;

/// How the boot began.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reset {
    /// Any reset but a software one: power, the reset line, a panic, a watchdog.
    Other,
    /// A software restart, the firmware's own or a library's.
    Software,
}

/// What the boot does once its join has returned.
#[derive(Debug, Eq, PartialEq)]
pub enum Next<E> {
    /// Halts on the join's error, leaving the count as stored.
    Halt(E),
    /// Carries on, first storing a count of zero if `clear`.
    Joined { clear: bool },
    /// Stores `taken` as the count, then restarts the board.
    Restart { taken: u8, error: E },
}

/// What follows `join`, given the count `stored` before it, zero if none, and how the boot began.
/// Only a software restart carries the count over; any other reset starts it at zero.
pub fn next<E>(stored: u8, reset: Reset, join: Result<(), E>) -> Next<E> {
    let carried = match reset {
        Reset::Other => 0,
        Reset::Software => stored,
    };
    match join {
        Err(error) if carried < LIMIT => Next::Restart {
            taken: carried + 1,
            error,
        },
        Err(error) => Next::Halt(error),
        // `stored`, not `carried`: a count left before a reset other than a software one goes too.
        Ok(()) => Next::Joined { clear: stored != 0 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_join_restarts_until_the_limit_then_halts() {
        let after = |stored| next(stored, Reset::Software, Err(()));
        assert_eq!(
            (0..=LIMIT).map(after).collect::<Vec<_>>(),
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
            next(LIMIT, Reset::Other, Err(())),
            Next::Restart {
                taken: 1,
                error: ()
            }
        );
    }

    #[test]
    fn a_join_clears_a_stored_count_whatever_the_reset() {
        assert_eq!(
            [Reset::Other, Reset::Software].map(|reset| next::<()>(LIMIT, reset, Ok(()))),
            [Next::Joined { clear: true }, Next::Joined { clear: true }]
        );
    }

    #[test]
    fn a_join_with_no_count_stores_nothing() {
        assert_eq!(
            next::<()>(0, Reset::Software, Ok(())),
            Next::Joined { clear: false }
        );
    }
}
