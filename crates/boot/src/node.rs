//! Specs 00 and 01: exact millisatoshi balance conversion and the running node's background-reader
//! coordinator.

use emlit_ui::{Msat, PositiveSats, Readings, Sats, Time};

const MSAT_PER_SAT: u64 = 1_000;

/// One balance read, with held locked coins and when its chain view last synced (Tender's `synced_at`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BalanceReading {
    pub held: Sats,
    pub pending: Msat,
    pub spendable: Msat,
    pub synced: Option<Time>,
    pub uncounted: bool,
}

impl BalanceReading {
    /// Held locked coins in satoshis, `None` when none are held.
    pub fn held_sats(self) -> Option<PositiveSats> {
        PositiveSats::new(self.held)
    }

    /// Spendable balance truncated to whole satoshis.
    pub const fn spendable_sats(self) -> Sats {
        Sats(self.spendable.0 / MSAT_PER_SAT)
    }

    /// Pending balance truncated to whole satoshis, `None` only at zero millisatoshis.
    pub const fn pending_sats(self) -> Option<Sats> {
        if self.pending.0 == 0 {
            None
        } else {
            Some(Sats(self.pending.0 / MSAT_PER_SAT))
        }
    }
}

/// Outcome of a background balance read while running; the shell logs any error before mapping it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BalanceRead {
    Failed,
    Read(BalanceReading),
}

/// Local status snapshot read without hitting VSS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusSample {
    pub lsp_connected: bool,
    pub synced_onchain: Option<Time>,
}

/// Why the coordinator asked the shell to stop the wallet and halt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StopReason<E, B, S, F> {
    EventsEnded(E),
    FailStopped(F),
    Halted,
    InitialBalanceFailed(B),
    StatusFailed(S),
}

impl<E, B, S, F> StopReason<E, B, S, F> {
    /// The reason to halt on, and the one it replaced: a fail-stop outranks every other reason,
    /// which may come of the node stopping itself (spec 00, Failure Modes).
    pub fn outranked_by(self, fail_stop: Option<F>) -> (Self, Option<Self>) {
        match (fail_stop, self) {
            (None, reason) | (Some(_), reason @ Self::FailStopped(_)) => (reason, None),
            (Some(cause), replaced) => (Self::FailStopped(cause), Some(replaced)),
        }
    }
}

/// Result of one running-loop poll tick.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tick {
    pub report: Option<Readings>,
    /// True when the on-chain sync timestamp is `Some` and differs from the last one that triggered
    /// (none at start-up).
    pub trigger_balance: bool,
}

/// Initial state awaiting the first balance reading, with the boot deadline armed.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct AwaitingInitial;

impl AwaitingInitial {
    pub const fn new() -> Self {
        Self
    }

    pub fn on_events_ended<E, B, S, F>(self, cause: E) -> StopReason<E, B, S, F> {
        StopReason::EventsEnded(cause)
    }

    pub fn on_fail_stopped<E, B, S, F>(self, cause: F) -> StopReason<E, B, S, F> {
        StopReason::FailStopped(cause)
    }

    pub fn on_halted<E, B, S, F>(self) -> StopReason<E, B, S, F> {
        StopReason::Halted
    }

    /// Accepts the first balance reading or halts with its error payload.
    pub fn on_initial_balance<E, B, S, F>(
        self,
        result: Result<BalanceReading, B>,
    ) -> Result<AwaitingStart, StopReason<E, B, S, F>> {
        match result {
            Err(error) => Err(StopReason::InitialBalanceFailed(error)),
            Ok(initial_balance) => Ok(AwaitingStart { initial_balance }),
        }
    }
}

/// State after the first balance succeeded, waiting for the boot to accept the running node.
#[derive(Debug, Eq, PartialEq)]
pub struct AwaitingStart {
    initial_balance: BalanceReading,
}

impl AwaitingStart {
    pub fn on_events_ended<E, B, S, F>(self, cause: E) -> StopReason<E, B, S, F> {
        StopReason::EventsEnded(cause)
    }

    pub fn on_fail_stopped<E, B, S, F>(self, cause: F) -> StopReason<E, B, S, F> {
        StopReason::FailStopped(cause)
    }

    /// Transitions to [`Running`] if `accepted`, returning the initial report; else halts.
    pub fn on_started<E, B, S, F>(
        self,
        accepted: bool,
        status: StatusSample,
    ) -> Result<(Running, Readings), StopReason<E, B, S, F>> {
        if !accepted {
            return Err(StopReason::Halted);
        }
        let readings = build_readings(self.initial_balance, status);
        // Starts at None so the first Some timestamp always triggers a refresh after start-up.
        let running = Running {
            balance: self.initial_balance,
            onchain_sync: None,
            reported: readings.clone(),
        };
        Ok((running, readings))
    }

    pub fn on_status_failed<E, B, S, F>(self, error: S) -> StopReason<E, B, S, F> {
        StopReason::StatusFailed(error)
    }
}

/// Active node state after the boot accepted the running node and initial report.
#[derive(Debug, Eq, PartialEq)]
pub struct Running {
    balance: BalanceReading,
    onchain_sync: Option<Time>,
    reported: Readings,
}

impl Running {
    pub const fn last_balance(&self) -> BalanceReading {
        self.balance
    }

    pub fn on_events_ended<E, B, S, F>(self, cause: E) -> StopReason<E, B, S, F> {
        StopReason::EventsEnded(cause)
    }

    pub fn on_fail_stopped<E, B, S, F>(self, cause: F) -> StopReason<E, B, S, F> {
        StopReason::FailStopped(cause)
    }

    pub fn on_status_failed<E, B, S, F>(self, error: S) -> StopReason<E, B, S, F> {
        StopReason::StatusFailed(error)
    }

    /// Advances the running loop with a status sample and any newly completed balance read.
    pub fn on_tick(&mut self, status: StatusSample, balance_update: Option<BalanceRead>) -> Tick {
        match balance_update {
            None | Some(BalanceRead::Failed) => {}
            Some(BalanceRead::Read(balance)) => self.balance = balance,
        }

        // Compare by inequality so a backward SNTP clock step also triggers a refresh.
        let trigger_balance =
            status.synced_onchain.is_some() && status.synced_onchain != self.onchain_sync;
        if trigger_balance {
            self.onchain_sync = status.synced_onchain;
        }

        let readings = build_readings(self.balance, status);
        let report = if readings == self.reported {
            None
        } else {
            self.reported = readings.clone();
            Some(readings)
        };

        Tick {
            report,
            trigger_balance,
        }
    }
}

fn build_readings(balance: BalanceReading, status: StatusSample) -> Readings {
    Readings {
        held: balance.held_sats(),
        peers: usize::from(status.lsp_connected),
        pending: balance.pending_sats(),
        spendable: balance.spendable_sats(),
        synced: balance.synced,
        uncounted: balance.uncounted,
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use proptest::prelude::*;

    use super::*;

    const ZERO_BALANCE: BalanceReading = BalanceReading {
        held: Sats(0),
        pending: Msat(0),
        spendable: Msat(0),
        synced: None,
        uncounted: false,
    };
    const PENDING_40K: BalanceReading = BalanceReading {
        held: Sats(0),
        pending: Msat(40_000_000),
        spendable: Msat(0),
        synced: None,
        uncounted: false,
    };

    const fn at(secs: u64) -> Time {
        Time(Duration::from_secs(secs))
    }

    fn status(lsp_connected: bool, secs: Option<u64>) -> StatusSample {
        StatusSample {
            lsp_connected,
            synced_onchain: secs.map(at),
        }
    }

    fn synced_at(balance: BalanceReading, secs: u64) -> BalanceReading {
        BalanceReading {
            synced: Some(at(secs)),
            ..balance
        }
    }

    fn awaiting_start(balance: BalanceReading) -> AwaitingStart {
        AwaitingInitial::new()
            .on_initial_balance::<&str, &str, &str, &str>(Ok(balance))
            .expect("initial balance should succeed")
    }

    fn running(balance: BalanceReading, initial_status: StatusSample) -> (Running, Readings) {
        awaiting_start(balance)
            .on_started::<&str, &str, &str, &str>(true, initial_status)
            .expect("start should be accepted")
    }

    #[test]
    fn pending_sats_is_none_only_at_zero_msat() {
        let pending = |msat| {
            BalanceReading {
                pending: Msat(msat),
                ..ZERO_BALANCE
            }
            .pending_sats()
        };
        assert_eq!(
            [0, 1, 999, 1_000, u64::MAX].map(pending),
            [
                None,
                Some(Sats(0)),
                Some(Sats(0)),
                Some(Sats(1)),
                Some(Sats(18_446_744_073_709_551)),
            ]
        );
    }

    #[test]
    fn the_figure_is_spendable_and_never_adds_pending() {
        let figures = |balance| {
            let (_, readings) = running(balance, status(true, None));
            (readings.spendable, readings.pending)
        };
        assert_eq!(figures(PENDING_40K), (Sats(0), Some(Sats(40_000))));
        let fractions = BalanceReading {
            held: Sats(0),
            pending: Msat(1),
            spendable: Msat(999),
            synced: None,
            uncounted: false,
        };
        assert_eq!(figures(fractions), (Sats(0), Some(Sats(0))));
    }

    #[test]
    fn the_readings_carry_the_reads_uncounted_flag() {
        let uncounted = |uncounted| {
            let balance = BalanceReading {
                uncounted,
                ..PENDING_40K
            };
            running(balance, status(true, None)).1.uncounted
        };
        assert_eq!([false, true].map(uncounted), [false, true]);
    }

    #[test]
    fn the_readings_carry_positive_held_sats_only() {
        let held = |sats| {
            let balance = BalanceReading {
                held: Sats(sats),
                ..PENDING_40K
            };
            running(balance, status(true, None)).1.held
        };
        assert_eq!(
            [0, 1, 12_000].map(held),
            [
                None,
                PositiveSats::new(Sats(1)),
                PositiveSats::new(Sats(12_000))
            ]
        );
    }

    #[test]
    fn initial_balance_failure_stops_with_payload() {
        assert_eq!(
            AwaitingInitial::new().on_initial_balance::<&str, &str, &str, &str>(Err("vss timeout")),
            Err(StopReason::InitialBalanceFailed("vss timeout"))
        );
    }

    #[test]
    fn late_start_halt_stops_without_reporting() {
        let state = awaiting_start(PENDING_40K);
        assert_eq!(
            state.on_started::<&str, &str, &str, &str>(false, status(true, Some(10))),
            Err(StopReason::Halted)
        );
    }

    #[test]
    fn a_failed_read_keeps_the_last_balance_and_its_sync_age() {
        let first = synced_at(PENDING_40K, 60);
        let (mut state, initial) = running(first, status(false, None));
        assert_eq!(
            initial,
            Readings {
                held: None,
                peers: 0,
                pending: Some(Sats(40_000)),
                spendable: Sats(0),
                synced: Some(at(60)),
                uncounted: false,
            }
        );

        let tick = state.on_tick(status(true, Some(100)), Some(BalanceRead::Failed));
        assert_eq!(state.last_balance(), first);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    held: None,
                    peers: 1,
                    pending: Some(Sats(40_000)),
                    spendable: Sats(0),
                    synced: Some(at(60)),
                    uncounted: false,
                }),
                trigger_balance: true,
            }
        );

        let updated = BalanceReading {
            held: Sats(0),
            pending: Msat(0),
            spendable: Msat(50_000_000),
            synced: Some(at(100)),
            uncounted: false,
        };
        let tick = state.on_tick(status(true, Some(100)), Some(BalanceRead::Read(updated)));
        assert_eq!(state.last_balance(), updated);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    held: None,
                    peers: 1,
                    pending: None,
                    spendable: Sats(50_000),
                    synced: Some(at(100)),
                    uncounted: false,
                }),
                trigger_balance: false,
            }
        );
    }

    #[test]
    fn the_sync_age_comes_from_the_balance_read_not_the_status() {
        assert!([None, Some(at(40))].into_iter().all(|synced| {
            let balance = BalanceReading {
                synced,
                ..PENDING_40K
            };
            let (mut state, initial) = running(balance, status(true, Some(90)));
            initial.synced == synced
                && state.on_tick(status(true, None), None).report.is_none()
                && state.on_tick(status(true, Some(90)), None).report.is_none()
        }));
    }

    #[test]
    fn a_status_sync_change_triggers_a_read_and_leaves_the_age_until_it_lands() {
        let (mut state, _) = running(synced_at(PENDING_40K, 40), status(true, Some(40)));
        let _ = state.on_tick(status(true, Some(40)), None);
        assert_eq!(
            state.on_tick(status(true, Some(120)), None),
            Tick {
                report: None,
                trigger_balance: true,
            }
        );
        let landed = synced_at(PENDING_40K, 120);
        let tick = state.on_tick(status(true, Some(120)), Some(BalanceRead::Read(landed)));
        assert!(!tick.trigger_balance);
        assert_eq!(
            tick.report.map(|readings| readings.synced),
            Some(Some(at(120)))
        );
    }

    #[test]
    fn events_ended_stops_from_every_active_state() {
        assert_eq!(
            AwaitingInitial::new().on_events_ended::<&str, &str, &str, &str>("ended-initial"),
            StopReason::EventsEnded("ended-initial")
        );

        assert_eq!(
            awaiting_start(ZERO_BALANCE).on_events_ended::<&str, &str, &str, &str>("ended-start"),
            StopReason::EventsEnded("ended-start")
        );

        let (mut run, _) = running(PENDING_40K, status(true, Some(50)));
        let _ = run.on_tick(status(true, Some(50)), Some(BalanceRead::Failed));
        assert_eq!(
            run.on_events_ended::<&str, &str, &str, &str>("ended-running"),
            StopReason::EventsEnded("ended-running")
        );
    }

    #[test]
    fn fail_stop_stops_from_every_active_state() {
        assert_eq!(
            AwaitingInitial::new().on_fail_stopped::<&str, &str, &str, &str>("fs-initial"),
            StopReason::FailStopped("fs-initial")
        );
        assert_eq!(
            awaiting_start(ZERO_BALANCE).on_fail_stopped::<&str, &str, &str, &str>("fs-start"),
            StopReason::FailStopped("fs-start")
        );
        let (run, _) = running(PENDING_40K, status(true, Some(50)));
        assert_eq!(
            run.on_fail_stopped::<&str, &str, &str, &str>("fs-running"),
            StopReason::FailStopped("fs-running")
        );
    }

    #[test]
    fn a_fail_stop_outranks_every_other_reason_and_names_the_one_it_replaced() {
        let reasons: [StopReason<&str, &str, &str, &str>; 4] = [
            StopReason::EventsEnded("ended"),
            StopReason::Halted,
            StopReason::InitialBalanceFailed("balance"),
            StopReason::StatusFailed("status"),
        ];
        assert!(reasons.iter().cloned().all(|reason| {
            reason.clone().outranked_by(Some("fs")) == (StopReason::FailStopped("fs"), Some(reason))
        }));
        assert_eq!(
            StopReason::<&str, &str, &str, &str>::FailStopped("first").outranked_by(Some("cell")),
            (StopReason::FailStopped("first"), None)
        );
    }

    #[test]
    fn without_a_fail_stop_the_reason_stands() {
        let reasons: [StopReason<&str, &str, &str, &str>; 5] = [
            StopReason::EventsEnded("ended"),
            StopReason::FailStopped("fs"),
            StopReason::Halted,
            StopReason::InitialBalanceFailed("balance"),
            StopReason::StatusFailed("status"),
        ];
        assert!(
            reasons
                .iter()
                .cloned()
                .all(|reason| { reason.clone().outranked_by(None) == (reason, None) })
        );
    }

    #[test]
    fn awaiting_initial_halted_stops() {
        assert_eq!(
            AwaitingInitial::new().on_halted::<&str, &str, &str, &str>(),
            StopReason::Halted
        );
    }

    #[test]
    fn status_failure_stops_with_payload_from_awaiting_start_and_running() {
        assert_eq!(
            awaiting_start(PENDING_40K).on_status_failed::<&str, &str, &str, &str>("status-start"),
            StopReason::StatusFailed("status-start")
        );

        let (run, _) = running(PENDING_40K, status(true, Some(50)));
        assert_eq!(
            run.on_status_failed::<&str, &str, &str, &str>("status-running"),
            StopReason::StatusFailed("status-running")
        );
    }

    #[test]
    fn on_started_leaves_sync_baseline_none_and_clock_step_backward_triggers() {
        let (mut state, _) = running(PENDING_40K, status(true, Some(100)));

        let first = state.on_tick(status(true, Some(100)), None);
        assert_eq!(
            first,
            Tick {
                report: None,
                trigger_balance: true,
            }
        );

        let same = state.on_tick(status(true, Some(100)), None);
        assert_eq!(
            same,
            Tick {
                report: None,
                trigger_balance: false,
            }
        );

        let none_sample = state.on_tick(status(true, None), None);
        assert!(!none_sample.trigger_balance);

        let restored = state.on_tick(status(true, Some(100)), None);
        assert!(!restored.trigger_balance);

        let forward = state.on_tick(status(true, Some(200)), None);
        assert!(forward.trigger_balance);

        let backward = state.on_tick(status(true, Some(150)), None);
        assert!(backward.trigger_balance);

        let repeat_backward = state.on_tick(status(true, Some(150)), None);
        assert!(!repeat_backward.trigger_balance);
    }

    proptest! {
        #[test]
        fn balance_reading_floors_to_sats_for_all_inputs(
            spendable in any::<u64>(),
            pending in any::<u64>(),
        ) {
            let balance = BalanceReading {
                held: Sats(0),
                pending: Msat(pending),
                spendable: Msat(spendable),
                synced: None,
                uncounted: false,
            };
            prop_assert_eq!(balance.spendable_sats(), Sats(spendable / 1_000));
            prop_assert_eq!(
                balance.pending_sats(),
                (pending != 0).then_some(Sats(pending / 1_000))
            );
        }
    }
}
