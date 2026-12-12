//! Spec 00, Failure Modes: the restart count and the halt, over arbitrary counts, resets and
//! sequences of boots.

use emlit_boot::{Deadline, LIMIT, Next, Phase, Reset, after};
use proptest::prelude::*;

/// A count, near the limit as often as not.
fn count() -> impl Strategy<Value = u8> {
    prop_oneof![0..=LIMIT + 1, any::<u8>()]
}

fn reset() -> impl Strategy<Value = Reset> {
    prop_oneof![Just(Reset::Other), Just(Reset::Software)]
}

fn phase() -> impl Strategy<Value = Phase> {
    prop_oneof![
        Just(Phase::Booting),
        Just(Phase::Halted),
        Just(Phase::Running),
        Just(Phase::Setup),
    ]
}

/// How a boot ends: its node runs, or it fails to join or to reach a running node in time.
#[derive(Clone, Copy, Debug)]
enum Ends {
    Fails,
    Runs,
}

/// A boot: how the reset before it went, if the board did not restart itself, and how it ends.
#[derive(Clone, Copy, Debug)]
struct Boot {
    /// A power cut, the reset line or a panic during a restart the firmware took.
    interrupted: bool,
    /// The reset before a boot the firmware did not restart into: a library's software restart,
    /// power, the reset line, a panic or a watchdog.
    reset: Reset,
    ends: Ends,
}

fn boot() -> impl Strategy<Value = Boot> {
    (
        any::<bool>(),
        reset(),
        prop_oneof![Just(Ends::Fails), Just(Ends::Runs)],
    )
        .prop_map(|(interrupted, reset, ends)| Boot {
            interrupted,
            reset,
            ends,
        })
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Ran,
    Waits,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    prop::collection::vec(prop_oneof![Just(Step::Ran), Just(Step::Waits)], 0..16)
}

fn stepped(phase: Phase, step: Step) -> Phase {
    match step {
        Step::Ran => phase.ran(),
        Step::Waits => phase.waits(),
    }
}

/// The board between boots: the count in NVS, whether the firmware restarted it, and the
/// restarts in a row since a reset or a run that started the count over, if one has.
#[derive(Clone, Copy, Debug)]
struct Board {
    stored: u8,
    restarted: bool,
    row: Option<u8>,
}

/// The board after `boot`, checking spec 00's count and halt on the way.
fn booted(board: Board, boot: Boot) -> Result<Board, TestCaseError> {
    let reset = match (board.restarted, boot.interrupted) {
        (true, false) => Reset::Software,
        (true, true) => Reset::Other,
        (false, _) => boot.reset,
    };
    let row = if reset == Reset::Other {
        Some(0)
    } else {
        board.row
    };
    match boot.ends {
        Ends::Fails => match after(board.stored, reset, ()) {
            Next::Halt(()) => {
                prop_assert_eq!(reset, Reset::Software);
                prop_assert!(board.stored >= LIMIT);
                if let Some(row) = row {
                    prop_assert_eq!(row, LIMIT);
                }
                Ok(Board {
                    restarted: false,
                    row,
                    ..board
                })
            }
            Next::Restart { taken, error: () } => {
                prop_assert!(taken <= LIMIT);
                let row = row.map(|row| row + 1);
                if let Some(row) = row {
                    prop_assert_eq!(taken, row);
                }
                Ok(Board {
                    stored: taken,
                    restarted: true,
                    row,
                })
            }
        },
        Ends::Runs => {
            let stored = match Phase::Running.deadline(Some(((), board.stored))) {
                Deadline::Clear(()) => 0,
                Deadline::Fail | Deadline::Nothing => board.stored,
            };
            prop_assert_eq!(stored, 0);
            Ok(Board {
                stored,
                restarted: false,
                row: Some(0),
            })
        }
    }
}

proptest! {
    #[test]
    fn a_failure_restarts_on_the_carried_count_or_halts_at_the_limit(
        stored in count(),
        reset in reset(),
    ) {
        let carried = match reset {
            Reset::Other => 0,
            Reset::Software => stored,
        };
        match after(stored, reset, ()) {
            Next::Halt(()) => prop_assert!(carried >= LIMIT),
            Next::Restart { taken, error: () } => {
                prop_assert!(carried < LIMIT);
                prop_assert_eq!(taken, carried + 1);
            }
        }
    }

    #[test]
    fn a_failing_board_restarts_at_most_limit_times_in_a_row_then_halts(
        left in count(),
        boots in prop::collection::vec(boot(), 1..64),
    ) {
        let board = Board { stored: left, restarted: false, row: None };
        boots.into_iter().try_fold(board, booted)?;
    }

    #[test]
    fn a_boot_leaves_booting_at_most_once(steps in steps()) {
        let phases = steps
            .iter()
            .scan(Phase::Booting, |phase, &step| {
                *phase = stepped(*phase, step);
                Some(*phase)
            })
            .collect::<Vec<_>>();
        prop_assert!(phases.windows(2).all(|pair| pair[0] == pair[1]));
        prop_assert!(!phases.contains(&Phase::Halted));
    }

    #[test]
    fn a_halted_boot_stays_halted_and_goes_no_further(steps in steps()) {
        let halted = steps.iter().fold(Phase::Halted, |phase, &step| stepped(phase, step));
        prop_assert_eq!(halted, Phase::Halted);
        prop_assert!(!halted.goes_on());
    }

    #[test]
    fn the_deadline_fails_only_a_booting_boot_and_clears_only_a_running_ones_count(
        phase in phase(),
        count in prop::option::of(count()),
    ) {
        let deadline = phase.deadline(count.map(|stored| ((), stored)));
        prop_assert_eq!(deadline == Deadline::Fail, phase == Phase::Booting);
        prop_assert_eq!(
            deadline == Deadline::Clear(()),
            phase == Phase::Running && count.is_some_and(|stored| stored != 0)
        );
    }
}
