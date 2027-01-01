//! Spec 00: pure auto-sweep policy control, atomic send admission, and retry scheduler.

use core::time::Duration;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tender_fw_ui::Msat;

use crate::node::BalanceReading;
use crate::sweep::SweepTarget;

/// Minimum prepared sweep amount (1,000 sat).
pub const MIN_SWEEP_FLOOR_MSAT: u64 = 1_000_000;

/// Bounded retry delays for transient sweep failures (30 s, 2 min, 10 min).
pub const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

/// Single re-check delay when a freshly received payment hits holding-cell capacity lag.
pub const HOLDING_RECHECK_DELAY: Duration = Duration::from_secs(2);

/// Cooldown after an LNURL timeout or abort.
pub const LNURL_COOLDOWN: Duration = Duration::from_secs(45);

/// Poll interval for reconciling an unfollowed unresolved sweep via `Wallet::payment`.
pub const RECONCILE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SweepPolicy {
    Active {
        generation: u64,
        target: SweepTarget,
    },
    Damaged,
    Off,
    Paused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SweepStatusReason {
    AddressRejected,
    CouldNotRoute,
    Failed,
    RangeUnsupported,
    ServerUnreachable,
    ServiceRefused,
    WaitingForChannel,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SweepStatus {
    #[default]
    Idle,
    Refused(SweepStatusReason),
    Sending,
    Sent {
        amount: Msat,
    },
    Unfollowed,
}

#[derive(Debug)]
struct SweepControlState {
    admitted_gen: Option<u64>,
    generation: u64,
    last_status: SweepStatus,
    manual_gen: u64,
    policy: SweepPolicy,
}

/// Serializes policy revocation and send admission under one short mutex.
#[derive(Debug)]
pub struct SweepControl(Mutex<SweepControlState>);

impl SweepControl {
    /// Creates control state starting at generation 1, active iff `initial` is `Some`.
    #[must_use]
    pub fn new(initial: Option<SweepTarget>) -> Self {
        let generation = 1;
        let policy = match initial {
            None => SweepPolicy::Off,
            Some(target) => SweepPolicy::Active { generation, target },
        };
        Self(Mutex::new(SweepControlState {
            admitted_gen: None,
            generation,
            last_status: SweepStatus::Idle,
            manual_gen: 0,
            policy,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, SweepControlState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn active_policy(&self) -> Option<(u64, SweepTarget)> {
        match &self.lock().policy {
            SweepPolicy::Active { generation, target } => Some((*generation, target.clone())),
            SweepPolicy::Damaged | SweepPolicy::Off | SweepPolicy::Paused => None,
        }
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    #[must_use]
    pub fn manual_gen(&self) -> u64 {
        self.lock().manual_gen
    }

    #[must_use]
    pub fn has_admitted(&self) -> bool {
        self.lock().admitted_gen.is_some()
    }

    /// Requests an immediate sweep attempt when the current policy is active.
    #[must_use]
    pub fn request_manual_sweep(&self) -> bool {
        let mut state = self.lock();
        if matches!(state.policy, SweepPolicy::Active { .. }) {
            state.manual_gen = state.manual_gen.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Publishes a new policy generation, clearing stale status. Returns `(new_gen, in_flight)`
    /// where `in_flight` is true if an admitted sweep send is still unresolved.
    pub fn publish_policy(&self, policy: SweepPolicy) -> (u64, bool) {
        let mut state = self.lock();
        state.generation = state.generation.saturating_add(1);
        let generation = state.generation;
        state.policy = match policy {
            SweepPolicy::Active { target, .. } => SweepPolicy::Active { generation, target },
            SweepPolicy::Damaged => SweepPolicy::Damaged,
            SweepPolicy::Off => SweepPolicy::Off,
            SweepPolicy::Paused => SweepPolicy::Paused,
        };
        state.last_status = SweepStatus::Idle;
        (generation, state.admitted_gen.is_some())
    }

    /// Atomically admits a sweep send for `expected_gen` iff `expected_gen` is still the active
    /// generation and no sweep send is already admitted.
    #[must_use]
    pub fn try_admit(&self, expected_gen: u64) -> bool {
        let mut state = self.lock();
        let active_matches = matches!(
            state.policy,
            SweepPolicy::Active { generation, .. } if generation == expected_gen
        );
        if active_matches && state.admitted_gen.is_none() {
            state.admitted_gen = Some(expected_gen);
            true
        } else {
            false
        }
    }

    pub fn finish_admitted(&self, expected_gen: u64) {
        let mut state = self.lock();
        if state.admitted_gen == Some(expected_gen) {
            state.admitted_gen = None;
        }
    }

    /// Records `status` only if `event_gen` is still the current policy generation.
    pub fn record_status(&self, event_gen: u64, status: SweepStatus) {
        let mut state = self.lock();
        if state.generation == event_gen {
            state.last_status = status;
        }
    }

    #[must_use]
    pub fn status(&self) -> SweepStatus {
        self.lock().last_status
    }

    /// Returns the latest status only while a policy is actively armed in memory.
    #[must_use]
    pub fn live_status(&self) -> Option<SweepStatus> {
        let state = self.lock();
        matches!(state.policy, SweepPolicy::Active { .. }).then_some(state.last_status)
    }
}

/// True when Tender reports an outgoing payment in flight or any `uncounted` balance condition.
#[must_use]
pub fn balance_blocks_sweep(balance: &BalanceReading) -> bool {
    balance.uncounted || balance.pending.lines().sending.is_some()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreparedAdmission {
    Aborted,
    Admit,
    BelowFloor,
}

/// Checks the 1,000 sat floor before `try_admit` so sub-floor amounts never claim the send slot.
#[must_use]
pub fn decide_prepared_admission(
    control: &SweepControl,
    generation: u64,
    amount_msat: u64,
    current: bool,
    holds_sweeps: bool,
    can_send: bool,
) -> PreparedAdmission {
    if amount_msat < MIN_SWEEP_FLOOR_MSAT {
        return PreparedAdmission::BelowFloor;
    }
    if !current || holds_sweeps || !can_send || !control.try_admit(generation) {
        return PreparedAdmission::Aborted;
    }
    PreparedAdmission::Admit
}

/// Pending triggers captured when `SweepPrepare` starts; consumed only on non-aborted completion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SweepTriggerSnapshot {
    pub fresh_funding: bool,
    pub funding_seq: u64,
    pub lagged: bool,
    pub manual_gen: u64,
    pub policy_gen: u64,
    /// True when a fresh funding, manual `Sweep now`, or policy generation resets retries.
    pub resets_retries: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SweepTick {
    pub active_gen: Option<u64>,
    /// True while interactive hold, busy task slots, unresolved sweep, or outgoing/uncounted
    /// balance blocks preparing a sweep.
    pub blocked: bool,
    pub funding_seq: u64,
    pub lagged: bool,
    pub lsp_connected: bool,
    pub manual_gen: u64,
    pub spendable_msat: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SweepPrepareOutcome {
    Aborted,
    BelowFloor,
    FailedPermanent(SweepStatusReason),
    FailedTransient(SweepStatusReason),
    Ready,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SweepSendOutcome {
    BelowFloor,
    FailedPermanent(SweepStatusReason),
    FailedTransient(SweepStatusReason),
    Succeeded,
}

/// Why an LNURL cooldown started: preempted background prepares block only further background
/// prepares, whereas a timeout or panicked task blocks every LNURL call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LnurlCooldownReason {
    Preempted,
    TimedOut,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LnurlCooldown {
    reason: LnurlCooldownReason,
    until: Duration,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SweepScheduler {
    consumed_funding_seq: u64,
    consumed_manual_gen: u64,
    consumed_policy_gen: u64,
    holding_recheck_at: Option<Duration>,
    holding_recheck_used: bool,
    last_lsp_connected: bool,
    lnurl_cooldown: Option<LnurlCooldown>,
    retry_at: Option<Duration>,
    retry_index: u8,
}

impl SweepScheduler {
    /// True during any LNURL cooldown (`Preempted` or `TimedOut`), blocking background `SweepPrepare`.
    #[must_use]
    pub fn in_cooldown(&self, now: Duration) -> bool {
        self.lnurl_cooldown.is_some_and(|cd| now < cd.until)
    }

    /// True only during a `TimedOut` cooldown, blocking interactive LNURL resolution and prepare.
    #[must_use]
    pub fn in_timeout_cooldown(&self, now: Duration) -> bool {
        self.lnurl_cooldown
            .is_some_and(|cd| cd.reason == LnurlCooldownReason::TimedOut && now < cd.until)
    }

    /// Starts or refreshes the 45 s LNURL cooldown without downgrading an active `TimedOut` window.
    pub fn note_lnurl_cooldown(&mut self, now: Duration, reason: LnurlCooldownReason) {
        let until = now.saturating_add(LNURL_COOLDOWN);
        self.lnurl_cooldown = match self.lnurl_cooldown {
            Some(active)
                if now < active.until
                    && active.reason == LnurlCooldownReason::TimedOut
                    && reason == LnurlCooldownReason::Preempted =>
            {
                Some(LnurlCooldown {
                    reason: LnurlCooldownReason::TimedOut,
                    until: active.until.max(until),
                })
            }
            _ => Some(LnurlCooldown { reason, until }),
        };
    }

    pub fn should_prepare(
        &mut self,
        now: Duration,
        tick: SweepTick,
    ) -> Option<SweepTriggerSnapshot> {
        let lsp_reconnected = !self.last_lsp_connected && tick.lsp_connected;
        self.last_lsp_connected = tick.lsp_connected;
        if lsp_reconnected && self.retry_at.is_some() {
            self.retry_at = Some(now);
        }

        let policy_gen = tick.active_gen?;
        if !tick.lsp_connected
            || tick.blocked
            || tick.spendable_msat < MIN_SWEEP_FLOOR_MSAT
            || self.in_cooldown(now)
        {
            return None;
        }

        let fresh_funding = tick.funding_seq > self.consumed_funding_seq;
        let fresh_manual = tick.manual_gen > self.consumed_manual_gen;
        let fresh_policy = policy_gen > self.consumed_policy_gen;
        let recheck_due = self.holding_recheck_at.is_some_and(|at| now >= at);
        let retry_due = self.retry_at.is_some_and(|at| now >= at);

        if fresh_funding || fresh_manual || fresh_policy || tick.lagged || recheck_due || retry_due
        {
            Some(SweepTriggerSnapshot {
                fresh_funding,
                funding_seq: tick.funding_seq,
                lagged: tick.lagged,
                manual_gen: tick.manual_gen,
                policy_gen,
                resets_retries: fresh_funding || fresh_manual || fresh_policy,
            })
        } else {
            None
        }
    }

    /// Applies the outcome of `SweepPrepare`. Aborted attempts leave triggers unconsumed.
    pub fn on_prepare_finished(
        &mut self,
        now: Duration,
        snap: SweepTriggerSnapshot,
        outcome: SweepPrepareOutcome,
        cooldown: Option<LnurlCooldownReason>,
    ) {
        if let Some(reason) = cooldown {
            self.note_lnurl_cooldown(now, reason);
        }
        if outcome == SweepPrepareOutcome::Aborted {
            return;
        }

        self.consumed_funding_seq = self.consumed_funding_seq.max(snap.funding_seq);
        self.consumed_manual_gen = self.consumed_manual_gen.max(snap.manual_gen);
        self.consumed_policy_gen = self.consumed_policy_gen.max(snap.policy_gen);
        if snap.resets_retries {
            self.retry_index = 0;
            self.holding_recheck_used = false;
        }
        self.holding_recheck_at = None;
        self.retry_at = None;

        match outcome {
            SweepPrepareOutcome::Aborted
            | SweepPrepareOutcome::FailedPermanent(_)
            | SweepPrepareOutcome::Ready => {}
            SweepPrepareOutcome::BelowFloor => {
                if snap.fresh_funding && !self.holding_recheck_used {
                    self.holding_recheck_used = true;
                    self.holding_recheck_at = Some(now.saturating_add(HOLDING_RECHECK_DELAY));
                }
            }
            SweepPrepareOutcome::FailedTransient(_) => self.schedule_retry(now),
        }
    }

    /// Applies the terminal outcome of an admitted sweep send (only for the current generation).
    pub fn on_send_finished(&mut self, now: Duration, outcome: SweepSendOutcome) {
        self.holding_recheck_at = None;
        self.retry_at = None;
        match outcome {
            SweepSendOutcome::BelowFloor | SweepSendOutcome::FailedPermanent(_) => {}
            SweepSendOutcome::FailedTransient(_) => self.schedule_retry(now),
            SweepSendOutcome::Succeeded => {
                self.retry_index = 0;
            }
        }
    }

    fn schedule_retry(&mut self, now: Duration) {
        if let Some(&delay) = RETRY_DELAYS.get(usize::from(self.retry_index)) {
            self.retry_index = self.retry_index.saturating_add(1);
            self.retry_at = Some(now.saturating_add(delay));
        }
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_ui::Sats;

    use crate::pending::PendingReason;

    use super::*;

    fn target(raw: &str) -> SweepTarget {
        SweepTarget::new(raw.to_owned()).unwrap()
    }

    fn ready_tick(funding_seq: u64) -> SweepTick {
        SweepTick {
            active_gen: Some(1),
            blocked: false,
            funding_seq,
            lagged: false,
            lsp_connected: true,
            manual_gen: 0,
            spendable_msat: 5_000_000,
        }
    }

    fn clean_balance() -> BalanceReading {
        BalanceReading {
            held: Sats(0),
            pending: core::iter::empty().collect(),
            spendable: Msat(5_000_000),
            synced: None,
            uncounted: false,
        }
    }

    #[test]
    fn balance_blocks_sweep_on_uncounted_or_outgoing_only() {
        let mut reading = clean_balance();
        assert!(!balance_blocks_sweep(&reading));

        reading.pending = [(PendingReason::IncomingPayment, Msat(10_000))]
            .into_iter()
            .collect();
        assert!(!balance_blocks_sweep(&reading));

        reading.pending = [(PendingReason::Outgoing, Msat(10_000))]
            .into_iter()
            .collect();
        assert!(balance_blocks_sweep(&reading));

        let mut uncounted = clean_balance();
        uncounted.uncounted = true;
        assert!(balance_blocks_sweep(&uncounted));
    }

    #[test]
    fn prepared_amount_below_floor_never_admits() {
        let control = SweepControl::new(Some(target("till@example.com")));
        let (generation, _) = control.active_policy().unwrap();

        assert_eq!(
            decide_prepared_admission(
                &control,
                generation,
                MIN_SWEEP_FLOOR_MSAT - 1,
                true,
                false,
                true
            ),
            PreparedAdmission::BelowFloor
        );
        assert_eq!(
            decide_prepared_admission(&control, generation, MIN_SWEEP_FLOOR_MSAT, true, true, true),
            PreparedAdmission::Aborted
        );
        assert_eq!(
            decide_prepared_admission(
                &control,
                generation,
                MIN_SWEEP_FLOOR_MSAT,
                true,
                false,
                false
            ),
            PreparedAdmission::Aborted
        );
        assert_eq!(
            decide_prepared_admission(
                &control,
                generation,
                MIN_SWEEP_FLOOR_MSAT,
                true,
                false,
                true
            ),
            PreparedAdmission::Admit
        );
        assert_eq!(
            decide_prepared_admission(
                &control,
                generation,
                MIN_SWEEP_FLOOR_MSAT,
                true,
                false,
                true
            ),
            PreparedAdmission::Aborted
        );
    }

    #[test]
    fn pause_and_admission_race_prevents_old_gen_from_sending_or_overwriting_status() {
        let control = SweepControl::new(Some(target("old@example.com")));
        let (old_gen, _) = control.active_policy().unwrap();
        assert_eq!(old_gen, 1);

        let (paused_gen, in_flight) = control.publish_policy(SweepPolicy::Paused);
        assert_eq!(paused_gen, 2);
        assert!(!in_flight);
        assert!(!control.try_admit(old_gen));

        let (new_gen, _) = control.publish_policy(SweepPolicy::Active {
            generation: 0,
            target: target("new@example.com"),
        });
        assert_eq!(new_gen, 3);
        assert!(control.try_admit(new_gen));
        assert!(!control.try_admit(new_gen));

        let (_, in_flight_on_pause) = control.publish_policy(SweepPolicy::Paused);
        assert!(in_flight_on_pause);

        control.record_status(
            new_gen,
            SweepStatus::Sent {
                amount: Msat(10_000),
            },
        );
        assert_eq!(control.status(), SweepStatus::Idle);

        control.finish_admitted(new_gen);
        let (_, in_flight_after_finish) = control.publish_policy(SweepPolicy::Off);
        assert!(!in_flight_after_finish);
    }

    #[test]
    fn aborted_prepare_preserves_funding_trigger_and_sets_45s_cooldown() {
        let mut sched = SweepScheduler::default();
        let now = Duration::from_secs(10);
        let snap = sched.should_prepare(now, ready_tick(1)).unwrap();
        assert!(snap.fresh_funding);

        sched.on_prepare_finished(
            now,
            snap,
            SweepPrepareOutcome::Aborted,
            Some(LnurlCooldownReason::Preempted),
        );
        assert!(sched.in_cooldown(now + Duration::from_secs(44)));
        assert!(!sched.in_timeout_cooldown(now + Duration::from_secs(44)));
        assert!(
            sched
                .should_prepare(now + Duration::from_secs(44), ready_tick(1))
                .is_none()
        );

        let after_cooldown = sched
            .should_prepare(now + LNURL_COOLDOWN, ready_tick(1))
            .unwrap();
        assert!(after_cooldown.fresh_funding);
        assert_eq!(after_cooldown.funding_seq, 1);
    }

    #[test]
    fn timeout_cooldown_upgrades_preempted_and_never_downgrades() {
        let mut sched = SweepScheduler::default();
        let t0 = Duration::from_secs(10);

        sched.note_lnurl_cooldown(t0, LnurlCooldownReason::Preempted);
        assert!(sched.in_cooldown(t0 + Duration::from_secs(5)));
        assert!(!sched.in_timeout_cooldown(t0 + Duration::from_secs(5)));

        let t1 = t0 + Duration::from_secs(10);
        sched.note_lnurl_cooldown(t1, LnurlCooldownReason::TimedOut);
        assert!(sched.in_cooldown(t1 + Duration::from_secs(44)));
        assert!(sched.in_timeout_cooldown(t1 + Duration::from_secs(44)));

        let t2 = t1 + Duration::from_secs(5);
        sched.note_lnurl_cooldown(t2, LnurlCooldownReason::Preempted);
        assert!(sched.in_timeout_cooldown(t1 + Duration::from_secs(44)));
        assert!(sched.in_timeout_cooldown(t2 + Duration::from_secs(44)));

        let after = t2 + LNURL_COOLDOWN;
        assert!(!sched.in_cooldown(after));
        assert!(!sched.in_timeout_cooldown(after));
        sched.note_lnurl_cooldown(after, LnurlCooldownReason::Preempted);
        assert!(sched.in_cooldown(after + Duration::from_secs(1)));
        assert!(!sched.in_timeout_cooldown(after + Duration::from_secs(1)));
    }

    #[test]
    fn clamped_success_does_not_schedule_second_sweep() {
        let mut sched = SweepScheduler::default();
        let t0 = Duration::from_secs(10);
        let snap = sched.should_prepare(t0, ready_tick(1)).unwrap();
        sched.on_prepare_finished(t0, snap, SweepPrepareOutcome::Ready, None);
        sched.on_send_finished(t0 + Duration::from_secs(1), SweepSendOutcome::Succeeded);

        assert!(
            sched
                .should_prepare(t0 + Duration::from_secs(5), ready_tick(1))
                .is_none()
        );
        assert!(
            sched
                .should_prepare(t0 + Duration::from_secs(100), ready_tick(1))
                .is_none()
        );
    }

    #[test]
    fn fresh_funding_below_floor_schedules_one_2s_holding_recheck_only() {
        let mut sched = SweepScheduler::default();
        let t0 = Duration::from_secs(10);
        let snap = sched.should_prepare(t0, ready_tick(1)).unwrap();
        sched.on_prepare_finished(t0, snap, SweepPrepareOutcome::BelowFloor, None);

        assert!(
            sched
                .should_prepare(t0 + Duration::from_secs(1), ready_tick(1))
                .is_none()
        );
        let recheck = sched
            .should_prepare(t0 + HOLDING_RECHECK_DELAY, ready_tick(1))
            .unwrap();
        assert!(!recheck.fresh_funding);
        sched.on_prepare_finished(
            t0 + HOLDING_RECHECK_DELAY,
            recheck,
            SweepPrepareOutcome::BelowFloor,
            None,
        );
        assert!(
            sched
                .should_prepare(t0 + Duration::from_secs(60), ready_tick(1))
                .is_none()
        );
    }

    #[test]
    fn transient_retries_follow_30s_2m_10m_cap_and_lagged_does_not_reset_budget() {
        let mut sched = SweepScheduler::default();
        let mut now = Duration::from_secs(10);

        let snap = sched.should_prepare(now, ready_tick(1)).unwrap();
        sched.on_prepare_finished(
            now,
            snap,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            None,
        );

        assert!(
            sched
                .should_prepare(now + Duration::from_secs(29), ready_tick(1))
                .is_none()
        );
        now += Duration::from_secs(30);
        let s1 = sched.should_prepare(now, ready_tick(1)).unwrap();
        sched.on_prepare_finished(
            now,
            s1,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            None,
        );

        assert!(
            sched
                .should_prepare(now + Duration::from_secs(119), ready_tick(1))
                .is_none()
        );
        now += Duration::from_secs(120);
        let s2 = sched.should_prepare(now, ready_tick(1)).unwrap();
        sched.on_prepare_finished(
            now,
            s2,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            None,
        );

        assert!(
            sched
                .should_prepare(now + Duration::from_secs(599), ready_tick(1))
                .is_none()
        );
        now += Duration::from_secs(600);
        let s3 = sched.should_prepare(now, ready_tick(1)).unwrap();
        sched.on_prepare_finished(
            now,
            s3,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            None,
        );

        assert!(
            sched
                .should_prepare(now + Duration::from_secs(3_600), ready_tick(1))
                .is_none()
        );

        let mut lagged = ready_tick(1);
        lagged.lagged = true;
        let s_lag = sched
            .should_prepare(now + Duration::from_secs(5), lagged)
            .unwrap();
        assert!(!s_lag.fresh_funding);
        sched.on_prepare_finished(
            now + Duration::from_secs(5),
            s_lag,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            None,
        );
        assert!(
            sched
                .should_prepare(now + Duration::from_secs(3_600), ready_tick(1))
                .is_none()
        );

        assert!(
            sched
                .should_prepare(now + Duration::from_secs(1), ready_tick(2))
                .is_some()
        );
    }

    #[test]
    fn lsp_reconnect_wakes_pending_retry_early_without_resetting_index() {
        let mut sched = SweepScheduler::default();
        let t0 = Duration::from_secs(10);
        let snap = sched.should_prepare(t0, ready_tick(1)).unwrap();
        sched.on_prepare_finished(
            t0,
            snap,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::WaitingForChannel),
            None,
        );

        let mut offline = ready_tick(1);
        offline.lsp_connected = false;
        assert!(
            sched
                .should_prepare(t0 + Duration::from_secs(5), offline)
                .is_none()
        );

        let woke = sched.should_prepare(t0 + Duration::from_secs(6), ready_tick(1));
        assert!(woke.is_some());
        assert_eq!(sched.retry_index, 1);
    }

    #[test]
    fn blocked_tick_holds_sweeps_until_clear() {
        let mut sched = SweepScheduler::default();
        let mut tick = ready_tick(1);
        tick.blocked = true;
        assert!(sched.should_prepare(Duration::from_secs(1), tick).is_none());

        tick.blocked = false;
        assert!(sched.should_prepare(Duration::from_secs(2), tick).is_some());
    }

    #[test]
    fn receive_during_sweep_leaves_newer_funding_seq_for_follow_up() {
        let mut sched = SweepScheduler::default();
        let t0 = Duration::from_secs(10);
        let snap = sched.should_prepare(t0, ready_tick(1)).unwrap();
        sched.on_prepare_finished(t0, snap, SweepPrepareOutcome::Ready, None);
        sched.on_send_finished(t0 + Duration::from_secs(2), SweepSendOutcome::Succeeded);

        let follow_up = sched
            .should_prepare(t0 + Duration::from_secs(3), ready_tick(2))
            .unwrap();
        assert!(follow_up.fresh_funding);
        assert_eq!(follow_up.funding_seq, 2);
    }

    #[test]
    fn manual_sweep_triggers_immediately_and_resets_exhausted_retries() {
        let control = SweepControl::new(Some(target("till@example.com")));
        assert!(control.request_manual_sweep());
        assert_eq!(control.manual_gen(), 1);

        let mut sched = SweepScheduler::default();
        let mut now = Duration::from_secs(10);
        for delay in [0, 30, 120, 600] {
            now += Duration::from_secs(delay);
            let snap = sched.should_prepare(now, ready_tick(1)).unwrap();
            sched.on_prepare_finished(
                now,
                snap,
                SweepPrepareOutcome::FailedTransient(SweepStatusReason::CouldNotRoute),
                None,
            );
        }
        assert!(
            sched
                .should_prepare(now + Duration::from_secs(3_600), ready_tick(1))
                .is_none()
        );

        let mut manual = ready_tick(1);
        manual.manual_gen = control.manual_gen();
        let snap = sched
            .should_prepare(now + Duration::from_secs(1), manual)
            .unwrap();
        assert!(snap.resets_retries);
        assert_eq!(snap.manual_gen, 1);
        sched.on_prepare_finished(
            now + Duration::from_secs(1),
            snap,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::CouldNotRoute),
            None,
        );
        assert_eq!(sched.retry_index, 1);

        let _ = control.publish_policy(SweepPolicy::Paused);
        assert!(!control.request_manual_sweep());
    }
}
