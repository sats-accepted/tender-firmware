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

    /// Combined spendable and pending balance truncated to whole satoshis without overflowing `u64`.
    pub const fn total_sats(self) -> Sats {
        let carry =
            ((self.spendable.0 % MSAT_PER_SAT) + (self.pending.0 % MSAT_PER_SAT)) / MSAT_PER_SAT;
        Sats(self.spendable.0 / MSAT_PER_SAT + self.pending.0 / MSAT_PER_SAT + carry)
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
    pub const fn last_balance(&self) -> BalanceMsat {
        self.initial_balance
    }

    pub fn on_events_ended<E, B, S>(self, cause: E) -> StopReason<E, B, S> {
        StopReason::EventsEnded(cause)
    }

    pub fn on_halted<E, B, S>(self) -> StopReason<E, B, S> {
        StopReason::Halted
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

    pub fn on_halted<E, B, S>(self) -> StopReason<E, B, S> {
        StopReason::Halted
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
        spendable: balance.spendable_sats(),
        synced: status.synced_onchain,
        total: balance.total_sats(),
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
    fn balance_conversion_carries_fractional_msat_without_overflow() {
        let carry = BalanceMsat {
            pending: Msat(1),
            spendable: Msat(999),
        };
        assert_eq!(carry.spendable_sats(), Sats(0));
        assert_eq!(carry.total_sats(), Sats(1));

        assert_eq!(PENDING_40K.spendable_sats(), Sats(0));
        assert_eq!(PENDING_40K.total_sats(), Sats(40_000));

        let max = BalanceMsat {
            pending: Msat(u64::MAX),
            spendable: Msat(u64::MAX),
        };
        assert_eq!(max.spendable_sats(), Sats(18_446_744_073_709_551));
        assert_eq!(max.total_sats(), Sats(36_893_488_147_419_103));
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
        assert_eq!(state.last_balance(), PENDING_40K);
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
                spendable: Sats(0),
                synced: None,
                total: Sats(40_000),
            }
        );

        let tick = state.on_tick(status(true, Some(100)), Some(BalanceRead::Failed));
        assert_eq!(state.last_balance(), PENDING_40K);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    peers: 1,
                    spendable: Sats(0),
                    synced: Some(Time(Duration::from_secs(100))),
                    total: Sats(40_000),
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
                    spendable: Sats(50_000),
                    synced: Some(Time(Duration::from_secs(100))),
                    total: Sats(50_000),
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
    fn halted_stops_from_every_active_state() {
        assert_eq!(
            AwaitingInitial::new().on_halted::<&str, &str, &str>(),
            StopReason::Halted
        );

        assert_eq!(
            awaiting_start(ZERO_BALANCE).on_halted::<&str, &str, &str>(),
            StopReason::Halted
        );

        let (run, _) = running(PENDING_40K, status(true, Some(50)));
        assert_eq!(run.on_halted::<&str, &str, &str>(), StopReason::Halted);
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
                spendable: Sats(0),
                synced: None,
                total: Sats(40_000),
            })
        );

        let restored = state.on_tick(status(true, Some(100)), None);
        assert!(!restored.trigger_balance);
        assert_eq!(
            restored.report,
            Some(Readings {
                peers: 1,
                spendable: Sats(0),
                synced: Some(Time(Duration::from_secs(100))),
                total: Sats(40_000),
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
        fn balance_msat_matches_u128_division_for_all_inputs(
            spendable in any::<u64>(),
            pending in any::<u64>(),
        ) {
            let balance = BalanceMsat {
                pending: Msat(pending),
                spendable: Msat(spendable),
            };
            let expected_spendable = spendable / 1_000;
            let expected_total = u64::try_from((u128::from(spendable) + u128::from(pending)) / 1_000);
            prop_assert_eq!(balance.spendable_sats(), Sats(expected_spendable));
            prop_assert_eq!(Ok(balance.total_sats().0), expected_total);
        }
    }
}
