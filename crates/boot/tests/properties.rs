//! Spec 00, Failure modes: the restart count and the halt, over arbitrary counts, resets and
//! sequences of boots; and spec 02, When setup opens: what the boot's station does with the
//! credentials NVS holds, over any stored value.

use proptest::prelude::*;
use tender_fw_boot::{Deadline, HaltAction, HaltCause, LIMIT, Next, Phase, Reset, Station, after};
use tender_fw_wifi::{Credentials, Proof, Setup, Stored};

/// A count, near the limit as often as not.
fn count() -> impl Strategy<Value = u8> {
    prop_oneof![0..=LIMIT + 1, any::<u8>()]
}

fn reset() -> impl Strategy<Value = Reset> {
    prop_oneof![Just(Reset::Other), Just(Reset::Software)]
}

fn credentials() -> impl Strategy<Value = Credentials> {
    let ssid = prop_oneof!["[ -~]{1,32}", "\\PC{1,8}"]
        .prop_filter_map("an SSID of at most 32 bytes", |text| text.parse().ok());
    let password = prop_oneof!["[ -~]{8,63}", "[0-9A-Fa-f]{64}"]
        .prop_filter_map("a password within the bounds", |text| text.parse().ok());
    (ssid, password).prop_map(|(ssid, password)| Credentials { ssid, password })
}

fn stored() -> impl Strategy<Value = Stored> {
    (
        credentials(),
        prop_oneof![Just(Proof::Proven), Just(Proof::Unproven)],
        prop_oneof![Just(Setup::Asked), Just(Setup::Unasked)],
    )
        .prop_map(|(credentials, proof, setup)| Stored {
            credentials,
            proof,
            setup,
        })
}

fn halt_cause() -> impl Strategy<Value = HaltCause> {
    prop_oneof![Just(HaltCause::FailStop), Just(HaltCause::Other)]
}

fn phase() -> impl Strategy<Value = Phase> {
    prop_oneof![
        Just(Phase::Booting),
        Just(Phase::Halted(HaltCause::FailStop)),
        Just(Phase::Halted(HaltCause::Other)),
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
        Step::Ran => phase.ran(false),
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
            let stored = match Phase::Running.deadline(Some(((), board.stored)), None::<()>) {
                Deadline::Clear(()) => 0,
                Deadline::Fail | Deadline::FailStopped(()) | Deadline::Nothing => board.stored,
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
    fn a_boot_leaves_booting_at_its_first_step_for_good(steps in steps()) {
        let phases = steps
            .iter()
            .scan(Phase::Booting, |phase, &step| {
                *phase = stepped(*phase, step);
                Some(*phase)
            })
            .collect::<Vec<_>>();
        let left = steps.first().map(|step| match step {
            Step::Ran => Phase::Running,
            Step::Waits => Phase::Setup,
        });
        prop_assert_eq!(phases.first().copied(), left);
        prop_assert!(phases.windows(2).all(|pair| pair[0] == pair[1]));
        prop_assert!(!phases.iter().any(|phase| matches!(phase, Phase::Halted(_))));
    }

    #[test]
    fn a_halted_boot_stays_halted_and_goes_no_further(
        cause in halt_cause(),
        steps in steps(),
    ) {
        let initial = Phase::Halted(cause);
        let halted = steps.iter().fold(initial, |phase, &step| stepped(phase, step));
        prop_assert_eq!(halted, initial);
        prop_assert!(!halted.goes_on());
    }

    #[test]
    fn a_fail_stopped_booting_boot_never_transitions_to_running(
        phase in phase(),
        fail_stopped in any::<bool>(),
    ) {
        let next = phase.ran(fail_stopped);
        if phase == Phase::Booting && fail_stopped {
            prop_assert_eq!(next, Phase::Booting);
        }
        if matches!(phase, Phase::Halted(_)) {
            prop_assert_eq!(next, phase);
        }
    }

    #[test]
    fn halt_reports_once_and_suppresses_only_duplicate_fail_stops(
        phase in phase(),
        cause in halt_cause(),
    ) {
        let (next, action) = phase.halt(cause);
        match (phase, cause) {
            (Phase::Halted(first), incoming) => {
                prop_assert_eq!(next, Phase::Halted(first));
                let expected = if first == HaltCause::FailStop && incoming == HaltCause::FailStop {
                    HaltAction::AlreadyReported
                } else {
                    HaltAction::LogAfter
                };
                prop_assert_eq!(action, expected);
            }
            (_, incoming) => {
                prop_assert_eq!(next, Phase::Halted(incoming));
                prop_assert_eq!(action, HaltAction::Report);
            }
        }
    }

    #[test]
    fn the_deadline_arbitrates_fail_stop_boot_late_and_clearing(
        phase in phase(),
        count in prop::option::of(count()),
        fail_stop in prop::option::of(Just(())),
    ) {
        let deadline = phase.deadline(count.map(|stored| ((), stored)), fail_stop);
        prop_assert_eq!(
            phase.still_booting(fail_stop.is_some()),
            phase == Phase::Booting && fail_stop.is_none()
        );
        prop_assert_eq!(
            deadline == Deadline::Fail,
            phase == Phase::Booting && fail_stop.is_none()
        );
        prop_assert_eq!(
            deadline == Deadline::FailStopped(()),
            phase == Phase::Booting && fail_stop.is_some()
        );
        prop_assert_eq!(
            deadline == Deadline::Clear(()),
            phase == Phase::Running && count.is_some_and(|stored| stored != 0)
        );
    }

    /// Spec 02, When setup opens: a boot with no stored credentials, or whose stored value asks
    /// for setup, shows setup, on the stored network for the latter; any other joins with them.
    #[test]
    fn a_boot_joins_unless_nothing_is_stored_or_the_stored_value_asks_for_setup(
        stored in prop::option::of(stored()),
    ) {
        match (Station::from(stored.as_ref()), &stored) {
            (Station::Setup(None), None) => {}
            (Station::Setup(Some(credentials)), Some(stored)) => {
                prop_assert_eq!(stored.setup, Setup::Asked);
                prop_assert_eq!(credentials, &stored.credentials);
            }
            (Station::Join(joining), Some(stored)) => {
                prop_assert_eq!(stored.setup, Setup::Unasked);
                prop_assert_eq!(joining, stored);
            }
            (station, stored) => prop_assert!(false, "{station:?} from {stored:?}"),
        }
    }
}
