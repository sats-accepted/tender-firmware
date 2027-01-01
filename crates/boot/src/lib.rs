//! Specs 00, 01, 02 and 04: boot restarts, the running node's background-reader coordinator, what
//! its loop waits on, its single-flight reads, its invoice outbox and how it follows an invoice,
//! its send classification and slot, what a start logs of coins held locked, how little stack its
//! threads have had free, when Wi-Fi setup opens, the station's power save, the exchange rates'
//! response and schedule, and main's update-stop state.

use tender_fw_wifi::{Credentials, Proof, Setup, Stored};

pub mod activity;
pub mod asks;
pub mod follow;
pub mod freshness;
pub mod locks;
pub mod node;
pub mod opening;
pub mod outbox;
pub mod pending;
pub mod power;
pub mod rate;
pub mod send;
pub mod single_flight;
pub mod stacks;
pub mod sweep;
pub mod sweep_loop;
pub mod update;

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

/// Whether a boot that found the one-shot `start_to` marker should halt immediately.
/// Only a software reset honours the marker; power, manual, panic, or watchdog resets boot
/// normally.
pub const fn halt_after_start_timeout(marked: bool, reset: Reset) -> bool {
    marked && matches!(reset, Reset::Software)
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

/// Whether the halt that stopped the boot was the node's session-wide fail-stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HaltCause {
    FailStop,
    Other,
}

/// What a halt report does in the current phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HaltAction {
    /// The same session-wide fail-stop was already shown and logged.
    AlreadyReported,
    /// Another halt already stands on screen; log this error as after the halt.
    LogAfter,
    /// First halt of the boot; log it and show it on screen.
    Report,
}

/// How far a boot has got.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Booting,
    Halted(HaltCause),
    Running,
    /// Waiting for a person on the setup screen, which ends in a restart or a halt.
    Setup,
}

/// What the deadline does once it has passed, or once the boot has left [`Phase::Booting`].
#[derive(Debug, Eq, PartialEq)]
pub enum Deadline<C, F> {
    /// Stores a count of zero over `C`.
    Clear(C),
    /// Fails the boot as late, through [`after`].
    Fail,
    /// Halts the boot on the recorded fail-stop instead of failing it as late.
    FailStopped(F),
    Nothing,
}

impl Phase {
    /// Whether the boot takes another step, restarts, or shows a halt: not once it has halted.
    pub fn goes_on(self) -> bool {
        !matches!(self, Self::Halted(_))
    }

    /// Whether the deadline thread keeps waiting for the boot to leave [`Phase::Booting`].
    pub const fn still_booting(self, fail_stopped: bool) -> bool {
        matches!(self, Self::Booting) && !fail_stopped
    }

    /// Transitions into [`Phase::Halted`] on the first halt, or keeps the first halt standing.
    #[must_use]
    pub const fn halt(self, cause: HaltCause) -> (Self, HaltAction) {
        match (self, cause) {
            (Self::Booting | Self::Running | Self::Setup, cause) => {
                (Self::Halted(cause), HaltAction::Report)
            }
            (Self::Halted(HaltCause::FailStop), HaltCause::FailStop) => (
                Self::Halted(HaltCause::FailStop),
                HaltAction::AlreadyReported,
            ),
            (Self::Halted(first), HaltCause::FailStop | HaltCause::Other) => {
                (Self::Halted(first), HaltAction::LogAfter)
            }
        }
    }

    /// The phase once the node starts: a halted or fail-stopped boot stays put, and one waiting on
    /// setup starts no node.
    #[must_use]
    pub const fn ran(self, fail_stopped: bool) -> Self {
        match (self, fail_stopped) {
            (Self::Booting, false) | (Self::Running, _) => Self::Running,
            (Self::Booting, true) => Self::Booting,
            (Self::Halted(cause), _) => Self::Halted(cause),
            (Self::Setup, _) => Self::Setup,
        }
    }

    /// The phase once the boot waits on setup: none but a booting one does.
    #[must_use]
    pub fn waits(self) -> Self {
        match self {
            Self::Booting | Self::Setup => Self::Setup,
            Self::Halted(cause) => Self::Halted(cause),
            Self::Running => Self::Running,
        }
    }

    /// What the deadline does in this phase, given the count, if one was read, its value stored
    /// when the boot began, and any fail-stop recorded so far.
    pub fn deadline<C, F>(self, count: Option<(C, u8)>, fail_stop: Option<F>) -> Deadline<C, F> {
        match (self, fail_stop, count) {
            (Self::Booting, None, _) => Deadline::Fail,
            (Self::Booting, Some(cause), _) => Deadline::FailStopped(cause),
            (Self::Halted(_) | Self::Setup, _, _) | (Self::Running, _, None | Some((_, 0))) => {
                Deadline::Nothing
            }
            // The stored count, not the one `after` carries: one left before any other reset goes.
            (Self::Running, _, Some((count, _))) => Deadline::Clear(count),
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

    // A variant that fails to compile here is also missing from `PHASES`.
    const _: fn(Phase) = |value| match value {
        Phase::Booting
        | Phase::Halted(HaltCause::FailStop | HaltCause::Other)
        | Phase::Running
        | Phase::Setup => {}
    };

    const PHASES: [Phase; 5] = [
        Phase::Booting,
        Phase::Halted(HaltCause::FailStop),
        Phase::Halted(HaltCause::Other),
        Phase::Running,
        Phase::Setup,
    ];

    #[test]
    fn a_halted_or_fail_stopped_boot_does_not_transition_to_running() {
        assert_eq!(
            PHASES.map(|phase| phase.ran(false)),
            [
                Phase::Running,
                Phase::Halted(HaltCause::FailStop),
                Phase::Halted(HaltCause::Other),
                Phase::Running,
                Phase::Setup,
            ]
        );
        assert_eq!(
            PHASES.map(|phase| phase.ran(true)),
            [
                Phase::Booting,
                Phase::Halted(HaltCause::FailStop),
                Phase::Halted(HaltCause::Other),
                Phase::Running,
                Phase::Setup,
            ]
        );
    }

    #[test]
    fn a_halted_boot_goes_no_further() {
        assert_eq!(PHASES.map(Phase::goes_on), [true, false, false, true, true]);
    }

    #[test]
    fn only_a_booting_boot_comes_to_wait_on_setup() {
        assert_eq!(
            PHASES.map(Phase::waits),
            [
                Phase::Setup,
                Phase::Halted(HaltCause::FailStop),
                Phase::Halted(HaltCause::Other),
                Phase::Running,
                Phase::Setup,
            ]
        );
    }

    #[test]
    fn only_a_booting_boot_without_a_fail_stop_keeps_the_deadline_waiting() {
        assert_eq!(
            PHASES.map(|phase| phase.still_booting(false)),
            [true, false, false, false, false]
        );
        assert_eq!(
            PHASES.map(|phase| phase.still_booting(true)),
            [false, false, false, false, false]
        );
    }

    #[test]
    fn the_deadline_does_not_run_while_setup_waits() {
        assert_eq!(
            Phase::Setup.deadline(Some(((), LIMIT)), None::<&str>),
            Deadline::Nothing
        );
        assert_eq!(
            Phase::Setup.deadline(Some(((), LIMIT)), Some("fs")),
            Deadline::Nothing
        );
    }

    #[test]
    fn halt_keeps_the_first_cause_and_suppresses_only_a_duplicate_fail_stop() {
        assert_eq!(
            [Phase::Booting, Phase::Running, Phase::Setup]
                .map(|phase| phase.halt(HaltCause::FailStop)),
            [(Phase::Halted(HaltCause::FailStop), HaltAction::Report); 3]
        );
        assert_eq!(
            [Phase::Booting, Phase::Running, Phase::Setup]
                .map(|phase| phase.halt(HaltCause::Other)),
            [(Phase::Halted(HaltCause::Other), HaltAction::Report); 3]
        );
        assert_eq!(
            Phase::Halted(HaltCause::FailStop).halt(HaltCause::FailStop),
            (
                Phase::Halted(HaltCause::FailStop),
                HaltAction::AlreadyReported
            )
        );
        assert_eq!(
            Phase::Halted(HaltCause::FailStop).halt(HaltCause::Other),
            (Phase::Halted(HaltCause::FailStop), HaltAction::LogAfter)
        );
        assert_eq!(
            Phase::Halted(HaltCause::Other).halt(HaltCause::FailStop),
            (Phase::Halted(HaltCause::Other), HaltAction::LogAfter)
        );
        assert_eq!(
            Phase::Halted(HaltCause::Other).halt(HaltCause::Other),
            (Phase::Halted(HaltCause::Other), HaltAction::LogAfter)
        );
    }

    fn stored(setup: Setup) -> Option<Stored> {
        let credentials = "Larkspur".parse().ok().zip("correct horse".parse().ok());
        credentials.map(|(ssid, password)| Stored {
            credentials: tender_fw_wifi::Credentials { ssid, password },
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
                Phase::Booting.deadline(Some(((), LIMIT)), None::<&str>),
                Phase::Halted(HaltCause::FailStop).deadline(Some(((), LIMIT)), None),
                Phase::Halted(HaltCause::Other).deadline(Some(((), LIMIT)), Some("fs")),
            ],
            [Deadline::Fail, Deadline::Nothing, Deadline::Nothing]
        );
    }

    #[test]
    fn a_fail_stop_recorded_before_the_deadline_beats_boot_late() {
        for count in [None, Some(((), 0)), Some(((), LIMIT))] {
            assert_eq!(
                Phase::Booting.deadline(count, Some("fs")),
                Deadline::FailStopped("fs")
            );
            assert_eq!(
                Phase::Booting.deadline(count, Some(None::<&str>)),
                Deadline::FailStopped(None)
            );
        }
        let (phase, action) = Phase::Booting.halt(HaltCause::FailStop);
        assert_eq!(action, HaltAction::Report);
        assert_eq!(
            phase.halt(HaltCause::FailStop).1,
            HaltAction::AlreadyReported
        );
        assert_eq!(
            phase.deadline(Some(((), LIMIT)), Some("fs")),
            Deadline::Nothing
        );
    }

    #[test]
    fn a_fail_stop_after_boot_late_logs_after_the_halt() {
        assert_eq!(
            Phase::Booting.deadline(Some(((), LIMIT)), None::<&str>),
            Deadline::Fail
        );
        let (phase, action) = Phase::Booting.halt(HaltCause::Other);
        assert_eq!(action, HaltAction::Report);
        assert_eq!(
            phase.halt(HaltCause::FailStop),
            (Phase::Halted(HaltCause::Other), HaltAction::LogAfter)
        );
    }

    #[test]
    fn a_running_node_clears_a_stored_count_and_stores_nothing_without_one() {
        assert_eq!(
            [
                Phase::Running.deadline(Some(((), LIMIT)), None::<&str>),
                Phase::Running.deadline(Some(((), LIMIT)), Some("fs")),
                Phase::Running.deadline(Some(((), 0)), None),
                Phase::Running.deadline(Some(((), 0)), Some("fs")),
                Phase::Running.deadline(None::<((), u8)>, None),
                Phase::Running.deadline(None::<((), u8)>, Some("fs")),
            ],
            [
                Deadline::Clear(()),
                Deadline::Clear(()),
                Deadline::Nothing,
                Deadline::Nothing,
                Deadline::Nothing,
                Deadline::Nothing,
            ]
        );
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising Phase::still_booting with Condvar wake"
    )]
    #[test]
    fn lockless_notify_all_wakes_watch_before_the_deadline() {
        use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
        use std::time::Duration;

        const LONG_DEADLINE: Duration = Duration::from_secs(5);

        let phase = Arc::new(Mutex::new(Phase::Booting));
        let left = Arc::new(Condvar::new());
        let fail_stop = Arc::new(OnceLock::new());
        let (holding_tx, holding_rx) = std::sync::mpsc::channel();

        let setter = {
            let phase = Arc::clone(&phase);
            let left = Arc::clone(&left);
            let fail_stop = Arc::clone(&fail_stop);
            std::thread::spawn(move || {
                holding_rx.recv().expect("watch signaled");
                std::thread::sleep(Duration::from_millis(5));
                drop(phase.lock().unwrap_or_else(PoisonError::into_inner));
                let _ = fail_stop.set("fs");
                left.notify_all();
            })
        };

        let guard = phase.lock().unwrap_or_else(PoisonError::into_inner);
        holding_tx.send(()).expect("setter waiting");
        let (mut guard, wait_result) = left
            .wait_timeout_while(guard, LONG_DEADLINE, |phase| {
                phase.still_booting(fail_stop.get().is_some())
            })
            .unwrap_or_else(PoisonError::into_inner);
        setter.join().expect("setter thread panicked");
        assert!(!wait_result.timed_out());
        assert_eq!(
            guard.deadline(Some(((), LIMIT)), fail_stop.get().copied()),
            Deadline::FailStopped("fs")
        );
        let (next, action) = guard.halt(HaltCause::FailStop);
        *guard = next;
        assert_eq!(action, HaltAction::Report);
        assert_eq!(
            guard.halt(HaltCause::FailStop),
            (
                Phase::Halted(HaltCause::FailStop),
                HaltAction::AlreadyReported
            )
        );
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising Phase::still_booting with Condvar wake"
    )]
    #[test]
    fn watch_condvar_never_fails_late_after_fail_stop_is_observed() {
        use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
        use std::time::Duration;

        const ITERATIONS: usize = 200;
        const SHORT_DEADLINE: Duration = Duration::from_millis(1);
        const JOIN_WAIT: Duration = Duration::from_secs(2);

        {
            let phase = Mutex::new(Phase::Booting);
            let left = Condvar::new();
            let fail_stop = OnceLock::new();
            let _ = fail_stop.set("fs");
            let guard = phase.lock().unwrap_or_else(PoisonError::into_inner);
            let (mut guard, _) = left
                .wait_timeout_while(guard, SHORT_DEADLINE, |phase| {
                    phase.still_booting(fail_stop.get().is_some())
                })
                .unwrap_or_else(PoisonError::into_inner);
            let outcome = guard.deadline(Some(((), LIMIT)), fail_stop.get().copied());
            assert_eq!(outcome, Deadline::FailStopped("fs"));
            let (next, action) = guard.halt(HaltCause::FailStop);
            *guard = next;
            assert_eq!(action, HaltAction::Report);
            assert_eq!(
                guard.halt(HaltCause::FailStop),
                (
                    Phase::Halted(HaltCause::FailStop),
                    HaltAction::AlreadyReported
                )
            );
        }

        for iter in 0..ITERATIONS {
            let phase = Arc::new(Mutex::new(Phase::Booting));
            let left = Arc::new(Condvar::new());
            let fail_stop = Arc::new(OnceLock::new());
            let set_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (done_tx, done_rx) = std::sync::mpsc::channel();

            let fs_thread = {
                let fail_stop = Arc::clone(&fail_stop);
                let left = Arc::clone(&left);
                let set_done = Arc::clone(&set_done);
                std::thread::spawn(move || {
                    if iter % 3 == 0 {
                        std::thread::yield_now();
                    } else if iter % 3 == 1 {
                        std::thread::sleep(Duration::from_micros(200 * (iter % 5) as u64));
                    }
                    let _ = fail_stop.set("fs");
                    set_done.store(true, std::sync::atomic::Ordering::Release);
                    left.notify_all();
                })
            };

            let watch_phase = Arc::clone(&phase);
            let watch_left = Arc::clone(&left);
            let watch_fs = Arc::clone(&fail_stop);
            let watch_done = Arc::clone(&set_done);
            let watch = std::thread::spawn(move || {
                let (mut guard, _) = watch_left
                    .wait_timeout_while(
                        watch_phase.lock().unwrap_or_else(PoisonError::into_inner),
                        SHORT_DEADLINE,
                        |phase| phase.still_booting(watch_fs.get().is_some()),
                    )
                    .unwrap_or_else(PoisonError::into_inner);
                let saw_set_before_eval = watch_done.load(std::sync::atomic::Ordering::Acquire);
                let decision = guard.deadline(Some(((), LIMIT)), watch_fs.get().copied());
                let cause = match decision {
                    Deadline::Fail => {
                        assert!(
                            !saw_set_before_eval,
                            "iteration {iter}: Deadline::Fail after fail_stop was already set"
                        );
                        HaltCause::Other
                    }
                    Deadline::FailStopped("fs") => HaltCause::FailStop,
                    other => panic!("iteration {iter}: unexpected deadline {other:?}"),
                };
                let (next, action) = guard.halt(cause);
                *guard = next;
                assert_eq!(action, HaltAction::Report);
                if cause == HaltCause::FailStop {
                    assert_eq!(
                        guard.halt(HaltCause::FailStop).1,
                        HaltAction::AlreadyReported
                    );
                } else {
                    assert_eq!(guard.halt(HaltCause::FailStop).1, HaltAction::LogAfter);
                }
                let _ = done_tx.send(());
            });

            done_rx
                .recv_timeout(JOIN_WAIT)
                .expect("watch thread must not hang");
            watch.join().expect("watch thread panicked");
            fs_thread.join().expect("fail-stop thread panicked");
        }
    }

    #[test]
    fn start_timeout_marker_halts_only_after_a_software_reset() {
        assert!(halt_after_start_timeout(true, Reset::Software));
        assert!(!halt_after_start_timeout(true, Reset::Other));
        assert!(!halt_after_start_timeout(false, Reset::Software));
        assert!(!halt_after_start_timeout(false, Reset::Other));
    }
}
