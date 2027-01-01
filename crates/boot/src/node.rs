//! Specs 00, 01 and 02: exact millisatoshi balance conversion, the running node's background-reader
//! coordinator, and when an offline node's Wi-Fi link is probed and rejoined.

use core::task::Poll;
use core::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use tender_fw_ui::{Msat, PositiveSats, Readings, Sats, Time};

use crate::pending::PendingParts;

const MSAT_PER_SAT: u64 = 1_000;

const OFFLINE_AFTER: Duration = Duration::from_secs(300);

const PROBE_EVERY: Duration = Duration::from_secs(60);

const PROBES_BEFORE_RECONNECT: u8 = 2;

const RECONNECT_EVERY: Duration = Duration::from_secs(300);

/// Whether the LSP is disconnected and the last sync is at least 300 s old; a node that never
/// synced counts `running_for` as that age.
pub fn offline(
    lsp_connected: bool,
    synced: Option<Time>,
    now: Time,
    running_for: Duration,
) -> bool {
    !lsp_connected
        && synced.map_or(running_for, |synced| now.0.saturating_sub(synced.0)) >= OFFLINE_AFTER
}

/// What to do about a link that reports itself up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkAction {
    None,
    Probe,
    Reconnect,
}

/// Probes an offline node's link every 60 s, and rejoins it when a probe fails or from the second
/// probe on, at most once every 300 s. Times are read from a monotonic clock.
#[derive(Debug, Default)]
pub struct LinkWatch {
    probed: Option<Duration>,
    probes: u8,
    reconnected: Option<Duration>,
}

impl LinkWatch {
    /// [`LinkAction::Probe`] when a probe is due, which counts it as made. Going online starts the
    /// probes over, but not the wait between rejoins.
    pub fn check(&mut self, offline: bool, at: Duration) -> LinkAction {
        if !offline {
            self.probed = None;
            self.probes = 0;
            return LinkAction::None;
        }
        if within(self.probed, at, PROBE_EVERY) {
            return LinkAction::None;
        }
        self.probed = Some(at);
        self.probes = self.probes.saturating_add(1);
        LinkAction::Probe
    }

    /// Takes whether the C6 answered the probe [`Self::check`] asked for; a
    /// [`LinkAction::Reconnect`] counts as a rejoin made.
    pub fn probed(&mut self, answered: bool, at: Duration) -> LinkAction {
        let stalled = !answered || self.probes >= PROBES_BEFORE_RECONNECT;
        if !stalled || within(self.reconnected, at, RECONNECT_EVERY) {
            return LinkAction::None;
        }
        self.reconnected = Some(at);
        LinkAction::Reconnect
    }
}

fn within(last: Option<Duration>, at: Duration, wait: Duration) -> bool {
    last.is_some_and(|last| at.saturating_sub(last) < wait)
}

/// One balance read, with held locked coins and when its chain view last synced (Tender's `synced_at`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BalanceReading {
    pub held: Sats,
    pub pending: PendingParts,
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
    pub routing_paused: bool,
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
    /// which may come of the node stopping itself (spec 00, Failure modes).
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
        let lsp_seen = status.lsp_connected;
        let readings = build_readings(
            self.initial_balance,
            status,
            is_disconnected(status, lsp_seen, Duration::ZERO),
        );
        // Starts at None so the first Some timestamp always triggers a refresh after start-up.
        let running = Running {
            balance: self.initial_balance,
            lsp_seen,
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
    lsp_seen: bool,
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

    /// Advances the running loop with a status sample, taken `running_for` after the node
    /// started, and any newly completed balance read.
    pub fn on_tick(
        &mut self,
        status: StatusSample,
        running_for: Duration,
        balance_update: Option<BalanceRead>,
    ) -> Tick {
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

        self.lsp_seen |= status.lsp_connected;
        let offline = is_disconnected(status, self.lsp_seen, running_for);
        let readings = build_readings(self.balance, status, offline);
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

    /// Whether the last reported status warned that RGS rejected a snapshot against its bounds.
    #[must_use]
    pub const fn routing_paused(&self) -> bool {
        self.reported.routing_paused
    }
}

/// Single-publication fail-stop latch; readers check the shared Acquire flag before reading cause.
pub struct FailStopLatch<T> {
    cause: OnceLock<T>,
    claimed: AtomicBool,
    published: Arc<AtomicBool>,
}

impl<T> FailStopLatch<T> {
    pub fn new(published: Arc<AtomicBool>) -> Self {
        Self {
            cause: OnceLock::new(),
            claimed: AtomicBool::new(false),
            published,
        }
    }

    /// Records the first writer's `cause` without waiting on a concurrent writer, then publishes.
    pub fn set(&self, cause: T) {
        if !self.claimed.swap(true, Ordering::AcqRel) {
            let _ = self.cause.set(cause);
        }
        self.published.store(true, Ordering::Release);
    }

    /// Publishes the shared flag when fail-stop was observed without a carried cause.
    pub fn mark_unrecorded(&self) {
        self.published.store(true, Ordering::Release);
    }

    pub fn is_set(&self) -> bool {
        self.published.load(Ordering::Acquire)
    }

    pub fn get(&self) -> Option<&T> {
        self.is_set().then(|| self.cause.get()).flatten()
    }
}

/// Whether the node runtime must stay leaked instead of shutting down (spec 00, Failure modes).
pub const fn leak_runtime(fail_stopped: bool, stopped_for_update: bool, abandoned: bool) -> bool {
    fail_stopped || stopped_for_update || abandoned
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stopped<C, O> {
    pub cause: C,
    /// `Some(output)` if `work` completed on the same poll that observed the fail-stop.
    pub finished: Option<O>,
}

/// Polls `work`, returning `Err(Stopped)` once `cause()` is `Some`; `wake` must be fused and
/// resolve on any notify after its creation, with `cause` stored (Release) before that notify.
pub async fn until_fail_stop<F, W, C>(
    work: F,
    wake: W,
    cause: impl Fn() -> Option<C>,
) -> Result<F::Output, Stopped<C, F::Output>>
where
    F: Future,
    W: Future<Output = ()>,
{
    let mut work = core::pin::pin!(work);
    let mut wake = core::pin::pin!(wake);
    core::future::poll_fn(|cx| {
        if let Some(stop) = cause() {
            return Poll::Ready(Err(Stopped {
                cause: stop,
                finished: None,
            }));
        }
        if wake.as_mut().poll(cx).is_ready()
            && let Some(stop) = cause()
        {
            return Poll::Ready(Err(Stopped {
                cause: stop,
                finished: None,
            }));
        }
        match work.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(output) => match cause() {
                None => Poll::Ready(Ok(output)),
                Some(stop) => Poll::Ready(Err(Stopped {
                    cause: stop,
                    finished: Some(output),
                })),
            },
        }
    })
    .await
}

/// Unlike [`offline`], never ages a sync time: the node keeps that across restarts, and it
/// reports before the LSP connects.
fn is_disconnected(status: StatusSample, lsp_seen: bool, running_for: Duration) -> bool {
    !status.lsp_connected && (lsp_seen || running_for >= OFFLINE_AFTER)
}

fn build_readings(balance: BalanceReading, status: StatusSample, offline: bool) -> Readings {
    Readings {
        held: balance.held_sats(),
        offline,
        peers: usize::from(status.lsp_connected),
        pending: balance.pending.lines(),
        routing_paused: status.routing_paused,
        spendable: balance.spendable_sats(),
        synced: balance.synced,
        uncounted: balance.uncounted,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::pending::PendingReason;
    use tender_fw_ui::Pending;

    fn incoming(msat: u64) -> PendingParts {
        [(PendingReason::NoChannel, Msat(msat))]
            .into_iter()
            .collect()
    }

    fn zero_balance() -> BalanceReading {
        BalanceReading {
            held: Sats(0),
            pending: incoming(0),
            spendable: Msat(0),
            synced: None,
            uncounted: false,
        }
    }

    fn pending_40k() -> BalanceReading {
        BalanceReading {
            pending: incoming(40_000_000),
            ..zero_balance()
        }
    }

    fn shown(incoming: Option<u64>) -> Pending {
        Pending {
            closing: None,
            incoming: incoming.map(Sats),
            sending: None,
        }
    }

    const fn at(secs: u64) -> Time {
        Time(Duration::from_secs(secs))
    }

    fn status(lsp_connected: bool, secs: Option<u64>) -> StatusSample {
        StatusSample {
            lsp_connected,
            routing_paused: false,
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
    fn the_figure_is_spendable_and_never_adds_pending() {
        let figures = |balance| {
            let (_, readings) = running(balance, status(true, None));
            (readings.spendable, readings.pending)
        };
        assert_eq!(figures(pending_40k()), (Sats(0), shown(Some(40_000))));
        let fractions = BalanceReading {
            held: Sats(0),
            pending: incoming(1),
            spendable: Msat(999),
            synced: None,
            uncounted: false,
        };
        assert_eq!(figures(fractions), (Sats(0), shown(Some(0))));
    }

    #[test]
    fn the_readings_carry_the_reads_uncounted_flag() {
        let uncounted = |uncounted| {
            let balance = BalanceReading {
                uncounted,
                ..pending_40k()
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
                ..pending_40k()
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
        let state = awaiting_start(pending_40k());
        assert_eq!(
            state.on_started::<&str, &str, &str, &str>(false, status(true, Some(10))),
            Err(StopReason::Halted)
        );
    }

    #[test]
    fn a_failed_read_keeps_the_last_balance_and_its_sync_age() {
        let first = synced_at(pending_40k(), 60);
        let (mut state, initial) = running(first, status(false, None));
        assert_eq!(
            initial,
            Readings {
                held: None,
                offline: false,
                peers: 0,
                pending: shown(Some(40_000)),
                routing_paused: false,
                spendable: Sats(0),
                synced: Some(at(60)),
                uncounted: false,
            }
        );

        let tick = state.on_tick(
            status(true, Some(100)),
            Duration::ZERO,
            Some(BalanceRead::Failed),
        );
        assert_eq!(state.last_balance(), first);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    held: None,
                    offline: false,
                    peers: 1,
                    pending: shown(Some(40_000)),
                    routing_paused: false,
                    spendable: Sats(0),
                    synced: Some(at(60)),
                    uncounted: false,
                }),
                trigger_balance: true,
            }
        );

        let updated = BalanceReading {
            held: Sats(0),
            pending: incoming(0),
            spendable: Msat(50_000_000),
            synced: Some(at(100)),
            uncounted: false,
        };
        let tick = state.on_tick(
            status(true, Some(100)),
            Duration::ZERO,
            Some(BalanceRead::Read(updated)),
        );
        assert_eq!(state.last_balance(), updated);
        assert_eq!(
            tick,
            Tick {
                report: Some(Readings {
                    held: None,
                    offline: false,
                    peers: 1,
                    pending: shown(None),
                    routing_paused: false,
                    spendable: Sats(50_000),
                    synced: Some(at(100)),
                    uncounted: false,
                }),
                trigger_balance: false,
            }
        );
    }

    #[test]
    fn routing_paused_changes_emit_a_fresh_report() {
        let (mut state, initial) = running(pending_40k(), status(true, None));
        assert!(!initial.routing_paused);
        assert!(!state.routing_paused());

        let paused = StatusSample {
            routing_paused: true,
            ..status(true, None)
        };
        let tick = state.on_tick(paused, Duration::ZERO, None);
        assert!(tick.report.is_some_and(|r| r.routing_paused));
        assert!(state.routing_paused());

        let steady = state.on_tick(paused, Duration::ZERO, None);
        assert_eq!(steady.report, None);

        let resumed = state.on_tick(status(true, None), Duration::ZERO, None);
        assert!(resumed.report.is_some_and(|r| !r.routing_paused));
        assert!(!state.routing_paused());
    }

    #[test]
    fn the_sync_age_comes_from_the_balance_read_not_the_status() {
        assert!([None, Some(at(40))].into_iter().all(|synced| {
            let balance = BalanceReading {
                synced,
                ..pending_40k()
            };
            let (mut state, initial) = running(balance, status(true, Some(90)));
            initial.synced == synced
                && state
                    .on_tick(status(true, None), Duration::ZERO, None)
                    .report
                    .is_none()
                && state
                    .on_tick(status(true, Some(90)), Duration::ZERO, None)
                    .report
                    .is_none()
        }));
    }

    #[test]
    fn a_status_sync_change_triggers_a_read_and_leaves_the_age_until_it_lands() {
        let (mut state, _) = running(synced_at(pending_40k(), 40), status(true, Some(40)));
        let _ = state.on_tick(status(true, Some(40)), Duration::ZERO, None);
        assert_eq!(
            state.on_tick(status(true, Some(120)), Duration::ZERO, None),
            Tick {
                report: None,
                trigger_balance: true,
            }
        );
        let landed = synced_at(pending_40k(), 120);
        let tick = state.on_tick(
            status(true, Some(120)),
            Duration::ZERO,
            Some(BalanceRead::Read(landed)),
        );
        assert!(!tick.trigger_balance);
        assert_eq!(
            tick.report.map(|readings| readings.synced),
            Some(Some(at(120)))
        );
    }

    #[test]
    fn a_reboot_with_a_persisted_sync_time_is_not_offline_while_the_lsp_connects() {
        let (mut state, initial) = running(synced_at(pending_40k(), 40), status(false, Some(40)));
        assert!(!initial.offline);
        let tick = state.on_tick(status(false, Some(40)), Duration::from_secs(299), None);
        assert_eq!(tick.report, None);
    }

    #[test]
    fn a_node_that_never_connects_is_offline_from_300_s_and_reports_it() {
        let (mut state, _) = running(pending_40k(), status(false, None));
        let tick = state.on_tick(status(false, None), OFFLINE_AFTER, None);
        assert_eq!(tick.report.map(|readings| readings.offline), Some(true));
    }

    #[test]
    fn a_dropped_connection_is_offline_at_once() {
        for at_start in [true, false] {
            let (mut state, _) = running(pending_40k(), status(at_start, None));
            let _ = state.on_tick(status(true, None), Duration::from_secs(1), None);
            let tick = state.on_tick(status(false, None), Duration::from_secs(2), None);
            assert_eq!(
                tick.report
                    .map(|readings| (readings.peers, readings.offline)),
                Some((0, true)),
                "connected at start: {at_start}"
            );
        }
    }

    #[test]
    fn events_ended_stops_from_every_active_state() {
        assert_eq!(
            AwaitingInitial::new().on_events_ended::<&str, &str, &str, &str>("ended-initial"),
            StopReason::EventsEnded("ended-initial")
        );

        assert_eq!(
            awaiting_start(zero_balance()).on_events_ended::<&str, &str, &str, &str>("ended-start"),
            StopReason::EventsEnded("ended-start")
        );

        let (mut run, _) = running(pending_40k(), status(true, Some(50)));
        let _ = run.on_tick(
            status(true, Some(50)),
            Duration::ZERO,
            Some(BalanceRead::Failed),
        );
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
            awaiting_start(zero_balance()).on_fail_stopped::<&str, &str, &str, &str>("fs-start"),
            StopReason::FailStopped("fs-start")
        );
        let (run, _) = running(pending_40k(), status(true, Some(50)));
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
            awaiting_start(pending_40k())
                .on_status_failed::<&str, &str, &str, &str>("status-start"),
            StopReason::StatusFailed("status-start")
        );

        let (run, _) = running(pending_40k(), status(true, Some(50)));
        assert_eq!(
            run.on_status_failed::<&str, &str, &str, &str>("status-running"),
            StopReason::StatusFailed("status-running")
        );
    }

    #[test]
    fn on_started_leaves_sync_baseline_none_and_clock_step_backward_triggers() {
        let (mut state, _) = running(pending_40k(), status(true, Some(100)));

        let first = state.on_tick(status(true, Some(100)), Duration::ZERO, None);
        assert_eq!(
            first,
            Tick {
                report: None,
                trigger_balance: true,
            }
        );

        let same = state.on_tick(status(true, Some(100)), Duration::ZERO, None);
        assert_eq!(
            same,
            Tick {
                report: None,
                trigger_balance: false,
            }
        );

        let none_sample = state.on_tick(status(true, None), Duration::ZERO, None);
        assert!(!none_sample.trigger_balance);

        let restored = state.on_tick(status(true, Some(100)), Duration::ZERO, None);
        assert!(!restored.trigger_balance);

        let forward = state.on_tick(status(true, Some(200)), Duration::ZERO, None);
        assert!(forward.trigger_balance);

        let backward = state.on_tick(status(true, Some(150)), Duration::ZERO, None);
        assert!(backward.trigger_balance);

        let repeat_backward = state.on_tick(status(true, Some(150)), Duration::ZERO, None);
        assert!(!repeat_backward.trigger_balance);
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising until_fail_stop with Notify"
    )]
    #[test]
    fn stalled_work_is_cancelled_immediately_on_fail_stop() {
        use std::sync::{Arc, OnceLock, mpsc};
        use std::time::Duration;
        use tokio::sync::Notify;

        let cause = Arc::new(OnceLock::new());
        let notify = Arc::new(Notify::new());
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let setter = {
            let cause = Arc::clone(&cause);
            let notify = Arc::clone(&notify);
            std::thread::spawn(move || {
                started_rx.recv().expect("consumer started");
                let _ = cause.set("fs");
                notify.notify_waiters();
            })
        };

        let consumer = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime");
            let wake = notify.notified();
            let mut signaled = false;
            let work = core::future::poll_fn(|_| {
                if !signaled {
                    signaled = true;
                    started_tx.send(()).expect("setter waiting");
                }
                Poll::Pending::<()>
            });
            let result = runtime.block_on(until_fail_stop(work, wake, || cause.get().copied()));
            let _ = done_tx.send(result);
        });

        let result = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("until_fail_stop must return immediately on fail-stop");
        assert_eq!(
            result,
            Err(Stopped {
                cause: "fs",
                finished: None,
            })
        );
        setter.join().expect("setter panicked");
        consumer.join().expect("consumer panicked");
    }

    #[test]
    fn fail_stop_set_before_notified_wins_over_ready_work() {
        use std::sync::OnceLock;
        use tokio::sync::Notify;

        let cause = OnceLock::new();
        let notify = Notify::new();
        let _ = cause.set("fs");
        notify.notify_waiters();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let wake = notify.notified();
        let result = runtime.block_on(until_fail_stop(core::future::ready(42), wake, || {
            cause.get().copied()
        }));
        assert_eq!(
            result,
            Err(Stopped {
                cause: "fs",
                finished: None,
            })
        );
    }

    #[test]
    fn fail_stop_between_notified_and_first_poll_wakes_without_hanging() {
        use core::cell::Cell;
        use std::sync::OnceLock;
        use tokio::sync::Notify;

        let cause = OnceLock::new();
        let notify = Notify::new();
        let wake = notify.notified();
        let calls = Cell::new(0_usize);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let result = runtime.block_on(until_fail_stop(core::future::pending::<()>(), wake, || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                let _ = cause.set("fs");
                notify.notify_waiters();
                return None;
            }
            cause.get().copied()
        }));
        assert_eq!(calls.get(), 2);
        assert_eq!(
            result,
            Err(Stopped {
                cause: "fs",
                finished: None,
            })
        );
    }

    #[test]
    fn fail_stop_during_ready_work_poll_preserves_finished_error() {
        use std::sync::OnceLock;
        use tokio::sync::Notify;

        let cause = OnceLock::new();
        let notify = Notify::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let wake = notify.notified();
        let work = core::future::poll_fn(|_| {
            let _ = cause.set("fs");
            notify.notify_waiters();
            Poll::Ready(Err::<(), &str>("status failed"))
        });
        let result = runtime.block_on(until_fail_stop(work, wake, || cause.get().copied()));
        assert_eq!(
            result,
            Err(Stopped {
                cause: "fs",
                finished: Some(Err("status failed")),
            })
        );
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising until_fail_stop with Notify"
    )]
    #[test]
    fn detached_spawn_blocking_lets_wallet_unwrap_immediately() {
        use std::sync::{Arc, OnceLock, mpsc};
        use std::time::Duration;
        use tokio::sync::Notify;

        struct FakeWallet {
            node: Arc<()>,
        }

        async fn blocking_call(
            wallet: &FakeWallet,
            handle: &tokio::runtime::Handle,
            entered_tx: mpsc::Sender<()>,
            release_rx: mpsc::Receiver<()>,
        ) {
            let node = Arc::clone(&wallet.node);
            let _ = handle
                .spawn_blocking(move || {
                    entered_tx.send(()).expect("setter waiting");
                    release_rx.recv().expect("test releases task");
                    drop(node);
                })
                .await;
        }

        let cause = Arc::new(OnceLock::new());
        let notify = Arc::new(Notify::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let setter = {
            let cause = Arc::clone(&cause);
            let notify = Arc::clone(&notify);
            std::thread::spawn(move || {
                entered_rx.recv().expect("blocking task entered");
                let _ = cause.set("fs");
                notify.notify_waiters();
            })
        };

        let consumer = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime");
            let wallet = Arc::new(FakeWallet { node: Arc::new(()) });
            let wake = notify.notified();
            let result = runtime.block_on(until_fail_stop(
                blocking_call(&wallet, runtime.handle(), entered_tx, release_rx),
                wake,
                || cause.get().copied(),
            ));
            let unwrapped = Arc::try_unwrap(wallet).is_ok();
            let _ = done_tx.send((result, unwrapped));
            runtime.shutdown_timeout(Duration::from_secs(2));
        });

        let (result, unwrapped) = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("until_fail_stop must return immediately on fail-stop");
        assert_eq!(
            result,
            Err(Stopped {
                cause: "fs",
                finished: None,
            })
        );
        assert!(unwrapped);
        release_tx.send(()).expect("blocking task still parked");
        setter.join().expect("setter panicked");
        consumer.join().expect("consumer panicked");
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising until_fail_stop with Notify"
    )]
    #[test]
    fn concurrent_fail_stop_and_until_fail_stop_never_loses_a_wakeup() {
        use std::sync::{Arc, Barrier, OnceLock, mpsc};
        use std::time::Duration;
        use tokio::sync::Notify;

        const ITERATIONS: usize = 500;
        const JOIN_WAIT: Duration = Duration::from_secs(2);

        for iter in 0..ITERATIONS {
            let cause = Arc::new(OnceLock::new());
            let notify = Arc::new(Notify::new());
            let barrier = Arc::new(Barrier::new(2));
            let (done_tx, done_rx) = mpsc::channel();

            let setter = {
                let cause = Arc::clone(&cause);
                let notify = Arc::clone(&notify);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    if iter % 2 == 0 {
                        std::thread::yield_now();
                    }
                    let _ = cause.set("fs");
                    notify.notify_waiters();
                })
            };

            let consumer = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("runtime");
                let wake = notify.notified();
                barrier.wait();
                let result =
                    runtime.block_on(until_fail_stop(core::future::pending::<()>(), wake, || {
                        cause.get().copied()
                    }));
                let _ = done_tx.send(result);
            });

            let result = done_rx
                .recv_timeout(JOIN_WAIT)
                .expect("lost wakeup in until_fail_stop");
            assert_eq!(
                result,
                Err(Stopped {
                    cause: "fs",
                    finished: None,
                })
            );
            setter.join().expect("setter panicked");
            consumer.join().expect("consumer panicked");
        }
    }

    proptest! {
        #[test]
        fn balance_reading_floors_spendable_to_sats_for_all_inputs(spendable in any::<u64>()) {
            let balance = BalanceReading {
                spendable: Msat(spendable),
                ..zero_balance()
            };
            prop_assert_eq!(balance.spendable_sats(), Sats(spendable / 1_000));
        }
    }

    #[test]
    fn a_node_is_offline_only_without_the_lsp_and_with_a_sync_300_s_old() {
        let synced = Some(at(1_000));
        let running = Duration::from_secs(10_000);
        assert!(!offline(false, synced, at(1_299), running));
        assert!(offline(false, synced, at(1_300), running));
        assert!(!offline(true, synced, at(1_300), running));
        assert!(!offline(false, synced, at(0), running));
    }

    #[test]
    fn a_node_that_never_synced_is_offline_after_running_300_s() {
        let now = at(1_000_000);
        assert!(!offline(false, None, now, Duration::from_secs(299)));
        assert!(offline(false, None, now, Duration::from_secs(300)));
        assert!(!offline(true, None, now, Duration::from_secs(300)));
    }

    fn checks(watch: &mut LinkWatch, seen: &[(bool, u64)]) -> Vec<LinkAction> {
        seen.iter()
            .map(|&(offline, secs)| watch.check(offline, Duration::from_secs(secs)))
            .collect()
    }

    /// Each probe due at `secs` while offline, answered or not, and what followed it.
    fn probes(watch: &mut LinkWatch, seen: &[(bool, u64)]) -> Vec<LinkAction> {
        seen.iter()
            .map(|&(answered, secs)| {
                let at = Duration::from_secs(secs);
                assert_eq!(watch.check(true, at), LinkAction::Probe, "at {secs} s");
                watch.probed(answered, at)
            })
            .collect()
    }

    #[test]
    fn an_offline_node_is_probed_at_once_then_every_60_s() {
        use LinkAction::{None, Probe};
        let seen = [
            (true, 7),
            (true, 17),
            (true, 66),
            (true, 67),
            (true, 77),
            (true, 127),
        ];
        assert_eq!(
            checks(&mut LinkWatch::default(), &seen),
            [Probe, None, None, Probe, None, Probe]
        );
    }

    #[test]
    fn an_online_node_is_never_probed() {
        assert_eq!(
            checks(&mut LinkWatch::default(), &[(false, 0), (false, 600)]),
            [LinkAction::None; 2]
        );
    }

    #[test]
    fn a_failed_probe_rejoins_at_once() {
        assert_eq!(
            probes(&mut LinkWatch::default(), &[(false, 0)]),
            [LinkAction::Reconnect]
        );
    }

    #[test]
    fn a_node_offline_60_s_past_the_first_probe_rejoins_although_the_c6_answers() {
        assert_eq!(
            probes(&mut LinkWatch::default(), &[(true, 0), (true, 60)]),
            [LinkAction::None, LinkAction::Reconnect]
        );
    }

    #[test]
    fn rejoins_are_at_least_300_s_apart() {
        use LinkAction::{None, Reconnect};
        let seen = [
            (false, 0),
            (false, 60),
            (true, 120),
            (false, 299),
            (true, 359),
        ];
        assert_eq!(
            probes(&mut LinkWatch::default(), &seen),
            [Reconnect, None, None, None, Reconnect]
        );
    }

    #[test]
    fn going_back_online_starts_the_probes_over() {
        let mut watch = LinkWatch::default();
        assert_eq!(probes(&mut watch, &[(true, 0)]), [LinkAction::None]);
        assert_eq!(checks(&mut watch, &[(false, 10)]), [LinkAction::None]);
        assert_eq!(
            probes(&mut watch, &[(true, 20), (true, 80)]),
            [LinkAction::None, LinkAction::Reconnect]
        );
    }

    #[test]
    fn going_back_online_keeps_the_wait_between_rejoins() {
        let mut watch = LinkWatch::default();
        assert_eq!(probes(&mut watch, &[(false, 0)]), [LinkAction::Reconnect]);
        assert_eq!(checks(&mut watch, &[(false, 10)]), [LinkAction::None]);
        assert_eq!(probes(&mut watch, &[(false, 20)]), [LinkAction::None]);
    }

    #[test]
    fn fail_stop_latch_hides_cause_until_the_shared_flag_is_published() {
        let flag = Arc::new(AtomicBool::new(false));
        let latch = FailStopLatch::new(Arc::clone(&flag));
        assert!(!latch.is_set());
        assert_eq!(latch.get(), None);

        let _ = latch.cause.set("vss write");
        assert!(!latch.is_set());
        assert_eq!(latch.get(), None);
        assert!(!flag.load(Ordering::Acquire));

        flag.store(true, Ordering::Release);
        assert!(latch.is_set());
        assert_eq!(latch.get(), Some(&"vss write"));
    }

    #[test]
    fn fail_stop_latch_publishes_carried_cause_before_handler_runs() {
        let flag = Arc::new(AtomicBool::new(false));
        let latch = FailStopLatch::new(Arc::clone(&flag));
        latch.set("carried");
        assert!(flag.load(Ordering::Acquire));
        assert_eq!(latch.get(), Some(&"carried"));
        latch.set("handler");
        assert!(flag.load(Ordering::Acquire));
        assert_eq!(latch.get(), Some(&"carried"));

        let flag2 = Arc::new(AtomicBool::new(false));
        let latch2 = FailStopLatch::new(Arc::clone(&flag2));
        latch2.claimed.store(true, Ordering::Release);
        let _ = latch2.cause.set("handler");
        assert_eq!(latch2.get(), None);
        latch2.set("carried");
        assert!(flag2.load(Ordering::Acquire));
        assert_eq!(latch2.get(), Some(&"handler"));

        let flag3 = Arc::new(AtomicBool::new(false));
        let latch3 = FailStopLatch::new(Arc::clone(&flag3));
        latch3.claimed.store(true, Ordering::Release);
        latch3.set("handler");
        assert!(latch3.is_set());
        assert!(flag3.load(Ordering::Acquire));
        assert_eq!(latch3.get(), None);
        assert!(leak_runtime(latch3.is_set(), false, false));
        let _ = latch3.cause.set("first");
        assert_eq!(latch3.get(), Some(&"first"));

        let flag4 = Arc::new(AtomicBool::new(false));
        let latch4 = FailStopLatch::new(Arc::clone(&flag4));
        assert!(!leak_runtime(latch4.is_set(), false, false));
        latch4.mark_unrecorded();
        assert!(latch4.is_set());
        assert!(flag4.load(Ordering::Acquire));
        assert_eq!(latch4.get(), None);
        assert!(leak_runtime(latch4.is_set(), false, false));
        latch4.set("handler");
        assert_eq!(latch4.get(), Some(&"handler"));
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising FailStopLatch publication across threads"
    )]
    #[test]
    fn fail_stop_latch_publishes_cause_and_flag_together_across_threads() {
        for _ in 0..200 {
            let flag = Arc::new(AtomicBool::new(false));
            let latch = Arc::new(FailStopLatch::new(Arc::clone(&flag)));
            let writer_latch = Arc::clone(&latch);
            let writer = std::thread::spawn(move || {
                writer_latch.set("vss write");
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(cause) = latch.get() {
                    assert_eq!(*cause, "vss write");
                    assert!(flag.load(Ordering::Acquire));
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for FailStopLatch publication"
                );
                std::hint::spin_loop();
            }
            writer.join().expect("writer thread");
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded test exercising until_fail_stop with real Tokio Notify"
    )]
    #[test]
    fn until_fail_stop_cancels_on_first_notify_while_winning_writer_is_suspended() {
        use std::sync::mpsc;
        use tokio::sync::Notify;

        let flag = Arc::new(AtomicBool::new(false));
        let latch = Arc::new(FailStopLatch::<&'static str>::new(Arc::clone(&flag)));
        let notify = Arc::new(Notify::new());
        let (polled_tx, polled_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let setter = {
            let latch = Arc::clone(&latch);
            let notify = Arc::clone(&notify);
            std::thread::spawn(move || {
                polled_rx.recv().expect("work polled once");
                // Keeps the cause unset: a winning writer suspended before storing it.
                latch.claimed.store(true, Ordering::Release);
                latch.set("carried");
                notify.notify_waiters();
            })
        };

        let consumer = {
            let latch = Arc::clone(&latch);
            let notify = Arc::clone(&notify);
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("runtime");
                let mut sent = Some(polled_tx);
                let work = core::future::poll_fn(move |_| {
                    if let Some(tx) = sent.take() {
                        let _ = tx.send(());
                    }
                    Poll::<()>::Pending
                });
                let wake = notify.notified();
                let result = runtime.block_on(until_fail_stop(work, wake, || {
                    latch.is_set().then(|| latch.get().copied())
                }));
                let _ = done_tx.send(result);
            })
        };

        let result = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("until_fail_stop must wake on Notify even when cause is still unset");
        setter.join().expect("setter thread");
        consumer.join().expect("consumer thread");
        assert_eq!(
            result,
            Err(Stopped {
                cause: None,
                finished: None,
            })
        );
    }
}
