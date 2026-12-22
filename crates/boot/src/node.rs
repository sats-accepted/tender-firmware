//! Specs 00 and 01: exact millisatoshi balance conversion and the running node's background-reader
//! coordinator.

use emlit_ui::{Msat, Readings, Sats, Time};

const MSAT_PER_SAT: u64 = 1_000;

/// Spendable and pending balances in millisatoshis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BalanceMsat {
    pub pending: Msat,
    pub spendable: Msat,
}

impl BalanceMsat {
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
    Read(BalanceMsat),
}

/// Local status snapshot read without hitting VSS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusSample {
    pub lsp_connected: bool,
    pub synced_onchain: Option<Time>,
}

/// Why the coordinator asked the shell to stop the wallet and halt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StopReason<E, B, S> {
    EventsEnded(E),
    Halted,
    InitialBalanceFailed(B),
    StatusFailed(S),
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

    pub fn on_events_ended<E, B, S>(self, cause: E) -> StopReason<E, B, S> {
        StopReason::EventsEnded(cause)
    }

    pub fn on_halted<E, B, S>(self) -> StopReason<E, B, S> {
        StopReason::Halted
    }

    /// Accepts the first balance reading or halts with its error payload.
    pub fn on_initial_balance<E, B, S>(
        self,
        result: Result<BalanceMsat, B>,
    ) -> Result<AwaitingStart, StopReason<E, B, S>> {
        match result {
            Err(error) => Err(StopReason::InitialBalanceFailed(error)),
            Ok(initial_balance) => Ok(AwaitingStart { initial_balance }),
        }
    }
}

/// State after the first balance succeeded, waiting for the boot to accept the running node.
#[derive(Debug, Eq, PartialEq)]
pub struct AwaitingStart {
    initial_balance: BalanceMsat,
}

impl AwaitingStart {
    pub fn on_events_ended<E, B, S>(self, cause: E) -> StopReason<E, B, S> {
        StopReason::EventsEnded(cause)
    }

    /// Transitions to [`Running`] if `accepted`, returning the initial report; else halts.
    pub fn on_started<E, B, S>(
        self,
        accepted: bool,
        status: StatusSample,
    ) -> Result<(Running, Readings), StopReason<E, B, S>> {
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

    pub fn on_status_failed<E, B, S>(self, error: S) -> StopReason<E, B, S> {
        StopReason::StatusFailed(error)
    }
}

/// Active node state after the boot accepted the running node and initial report.
#[derive(Debug, Eq, PartialEq)]
pub struct Running {
    balance: BalanceMsat,
    onchain_sync: Option<Time>,
    reported: Readings,
}

impl Running {
    pub const fn last_balance(&self) -> BalanceMsat {
        self.balance
    }

    pub fn on_events_ended<E, B, S>(self, cause: E) -> StopReason<E, B, S> {
        StopReason::EventsEnded(cause)
    }

    pub fn on_status_failed<E, B, S>(self, error: S) -> StopReason<E, B, S> {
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

fn build_readings(balance: BalanceMsat, status: StatusSample) -> Readings {
    Readings {
        peers: usize::from(status.lsp_connected),
        pending: balance.pending_sats(),
        spendable: balance.spendable_sats(),
        synced: status.synced_onchain,
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use proptest::prelude::*;

    use super::*;

    const ZERO_BALANCE: BalanceMsat = BalanceMsat {
        pending: Msat(0),
        spendable: Msat(0),
    };
    const PENDING_40K: BalanceMsat = BalanceMsat {
        pending: Msat(40_000_000),
        spendable: Msat(0),
    };

    fn status(lsp_connected: bool, secs: Option<u64>) -> StatusSample {
        StatusSample {
            lsp_connected,
            synced_onchain: secs.map(|s| Time(Duration::from_secs(s))),
        }
    }

    fn awaiting_start(balance: BalanceMsat) -> AwaitingStart {
        AwaitingInitial::new()
            .on_initial_balance::<&str, &str, &str>(Ok(balance))
            .expect("initial balance should succeed")
    }

    fn running(balance: BalanceMsat, initial_status: StatusSample) -> (Running, Readings) {
        awaiting_start(balance)
            .on_started::<&str, &str, &str>(true, initial_status)
            .expect("start should be accepted")
    }

    #[test]
    fn pending_sats_is_none_only_at_zero_msat() {
        let pending = |msat| {
            BalanceMsat {
                pending: Msat(msat),
                spendable: Msat(0),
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
        let fractions = BalanceMsat {
            pending: Msat(1),
            spendable: Msat(999),
        };
        assert_eq!(figures(fractions), (Sats(0), Some(Sats(0))));
    }

    #[test]
    fn initial_balance_failure_stops_with_payload() {
        assert_eq!(
            AwaitingInitial::new().on_initial_balance::<&str, &str, &str>(Err("vss timeout")),
            Err(StopReason::InitialBalanceFailed("vss timeout"))
        );
    }

    #[test]
    fn late_start_halt_stops_without_reporting() {
        let state = awaiting_start(PENDING_40K);
        assert_eq!(
            state.on_started::<&str, &str, &str>(false, status(true, Some(10))),
            Err(StopReason::Halted)
        );
    }

    #[test]
    fn running_balance_failure_keeps_last_balance_and_reports_status_changes() {
        let (mut state, initial) = running(PENDING_40K, status(false, None));
        assert_eq!(
            initial,
            Readings {
                peers: 0,
                pending: Some(Sats(40_000)),
                spendable: Sats(0),
                synced: None,
            }
        );

        let tick = state.on_tick(status(true, Some(100)), Some(BalanceRead::Failed));
        assert_eq!(state.last_balance(), PENDING_40K);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    peers: 1,
                    pending: Some(Sats(40_000)),
                    spendable: Sats(0),
                    synced: Some(Time(Duration::from_secs(100))),
                }),
                trigger_balance: true,
            }
        );

        let updated = BalanceMsat {
            pending: Msat(0),
            spendable: Msat(50_000_000),
        };
        let tick = state.on_tick(status(true, Some(100)), Some(BalanceRead::Read(updated)));
        assert_eq!(state.last_balance(), updated);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    peers: 1,
                    pending: None,
                    spendable: Sats(50_000),
                    synced: Some(Time(Duration::from_secs(100))),
                }),
                trigger_balance: false,
            }
        );
    }

    #[test]
    fn events_ended_stops_from_every_active_state() {
        assert_eq!(
            AwaitingInitial::new().on_events_ended::<&str, &str, &str>("ended-initial"),
            StopReason::EventsEnded("ended-initial")
        );

        assert_eq!(
            awaiting_start(ZERO_BALANCE).on_events_ended::<&str, &str, &str>("ended-start"),
            StopReason::EventsEnded("ended-start")
        );

        let (mut run, _) = running(PENDING_40K, status(true, Some(50)));
        let _ = run.on_tick(status(true, Some(50)), Some(BalanceRead::Failed));
        assert_eq!(
            run.on_events_ended::<&str, &str, &str>("ended-running"),
            StopReason::EventsEnded("ended-running")
        );
    }

    #[test]
    fn awaiting_initial_halted_stops() {
        assert_eq!(
            AwaitingInitial::new().on_halted::<&str, &str, &str>(),
            StopReason::Halted
        );
    }

    #[test]
    fn status_failure_stops_with_payload_from_awaiting_start_and_running() {
        assert_eq!(
            awaiting_start(PENDING_40K).on_status_failed::<&str, &str, &str>("status-start"),
            StopReason::StatusFailed("status-start")
        );

        let (run, _) = running(PENDING_40K, status(true, Some(50)));
        assert_eq!(
            run.on_status_failed::<&str, &str, &str>("status-running"),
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
        assert_eq!(
            none_sample.report,
            Some(Readings {
                peers: 1,
                pending: Some(Sats(40_000)),
                spendable: Sats(0),
                synced: None,
            })
        );

        let restored = state.on_tick(status(true, Some(100)), None);
        assert!(!restored.trigger_balance);
        assert_eq!(
            restored.report,
            Some(Readings {
                peers: 1,
                pending: Some(Sats(40_000)),
                spendable: Sats(0),
                synced: Some(Time(Duration::from_secs(100))),
            })
        );

        let forward = state.on_tick(status(true, Some(200)), None);
        assert!(forward.trigger_balance);

        let backward = state.on_tick(status(true, Some(150)), None);
        assert!(backward.trigger_balance);

        let repeat_backward = state.on_tick(status(true, Some(150)), None);
        assert!(!repeat_backward.trigger_balance);
    }

    proptest! {
        #[test]
        fn balance_msat_floors_to_sats_for_all_inputs(
            spendable in any::<u64>(),
            pending in any::<u64>(),
        ) {
            let balance = BalanceMsat {
                pending: Msat(pending),
                spendable: Msat(spendable),
            };
            prop_assert_eq!(balance.spendable_sats(), Sats(spendable / 1_000));
            prop_assert_eq!(
                balance.pending_sats(),
                (pending != 0).then_some(Sats(pending / 1_000))
            );
        }
    }
}
