//! Spec 00: runtime auto-sweep LNURL preparation, send classification, and unresolved payment
//! reconciliation.

use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::task::Waker;
use core::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tender_fw_boot::asks::take_ended;
use tender_fw_boot::send::classify_send_all_error;
use tender_fw_boot::sweep::SweepTarget;
use tender_fw_boot::sweep_loop::{
    LnurlCooldownReason, MIN_SWEEP_FLOOR_MSAT, PreparedAdmission, RECONCILE_INTERVAL, SweepControl,
    SweepPrepareOutcome, SweepScheduler, SweepSendOutcome, SweepStatus, SweepStatusReason,
    SweepTick, SweepTriggerSnapshot, decide_prepared_admission,
};
use tender_fw_ui::{
    Answer, Msat, NoParse, NoPrepare, NoSweep, PinEpoch, Sats, SweepPreview, SweepTargetText,
    Ticket, UnsupportedMethod,
};
use tender_node::{
    LnurlError, LnurlPayParams, LnurlSendError, LnurlTarget, LnurlVerifyError, NameHint, PayError,
    Payment, PaymentHash, PreparedLightningSend, ScanError, SendAllError, SendState, Wallet,
    WalletEvent,
};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::node::{FailStopCell, FailStopReason, unfollow_or_fail_stop};

#[derive(Clone, Eq, PartialEq)]
struct ValidatedSweep {
    epoch: PinEpoch,
    policy_gen: u64,
    resolve_ticket: Ticket,
    target: SweepTarget,
}

#[derive(Default)]
struct PendingSweepState {
    cancel_requested: bool,
    validated: Option<ValidatedSweep>,
}

/// Shared validated auto-sweep target bound to `(resolve_ticket, epoch, policy_gen)`, plus
/// lock-free-queue-independent cancellation for an in-flight `ResolveSweep`.
#[derive(Default)]
pub struct PendingSweep(Mutex<PendingSweepState>);

impl fmt::Debug for PendingSweep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingSweep(<redacted>)")
    }
}

impl PendingSweep {
    pub fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .validated = None;
    }

    pub fn clear_and_cancel(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.validated = None;
        state.cancel_requested = true;
    }

    pub fn clear_for_new_resolve(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.validated = None;
        state.cancel_requested = false;
    }

    fn take_cancel_requested(&self) -> bool {
        core::mem::take(
            &mut self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .cancel_requested,
        )
    }

    /// Stores a validated target only if no cancellation raced while it resolved.
    #[must_use]
    pub fn store(
        &self,
        resolve_ticket: Ticket,
        epoch: PinEpoch,
        policy_gen: u64,
        target: SweepTarget,
    ) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.cancel_requested {
            return false;
        }
        state.validated = Some(ValidatedSweep {
            epoch,
            policy_gen,
            resolve_ticket,
            target,
        });
        true
    }

    /// Consumes the validated target iff ticket, PIN epoch, and policy generation all match.
    #[must_use]
    pub fn take_matching(
        &self,
        resolve_ticket: Ticket,
        epoch: PinEpoch,
        policy_gen: u64,
    ) -> Option<SweepTarget> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let matches = state.validated.as_ref().is_some_and(|v| {
            v.resolve_ticket == resolve_ticket && v.epoch == epoch && v.policy_gen == policy_gen
        });
        if matches {
            state.validated.take().map(|v| v.target)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
pub struct SweepInput {
    pub control: Arc<SweepControl>,
    pub holds_sweeps: Arc<AtomicBool>,
    pub pending: Arc<PendingSweep>,
}

/// Redacts BOLT 11 invoice and untrusted service text from `Debug` output.
pub(crate) struct RedactedPreparedSend(pub(crate) PreparedLightningSend);

impl fmt::Debug for RedactedPreparedSend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedPreparedSend(<redacted>)")
    }
}

/// Redacts LNURL callback URL and untrusted service metadata from `Debug` output.
pub(crate) struct RedactedLnurlParams(pub(crate) LnurlPayParams);

impl fmt::Debug for RedactedLnurlParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedLnurlParams(<redacted>)")
    }
}

pub(crate) enum ResolveFail {
    Lnurl(LnurlError),
    NoSweep(NoSweep),
}

pub(crate) enum LnurlTask {
    PayPrepare {
        handle: JoinHandle<Result<RedactedPreparedSend, LnurlSendError>>,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    PayResolve {
        handle: JoinHandle<Result<(LnurlTarget, RedactedLnurlParams), LnurlError>>,
        ticket: Ticket,
    },
    Resolve {
        cancelled: bool,
        epoch: PinEpoch,
        handle: JoinHandle<Result<SweepPreview, ResolveFail>>,
        policy_gen: u64,
        target: SweepTarget,
        ticket: Ticket,
    },
    SweepPrepare {
        generation: u64,
        handle: JoinHandle<Result<RedactedPreparedSend, LnurlSendError>>,
        snap: SweepTriggerSnapshot,
    },
}

/// Outcome of polling the single-flight `tasks.lnurl` slot.
pub(crate) enum LnurlPoll {
    Admit(AdmittedSweep),
    None,
    PayPrepared {
        parse_ticket: Ticket,
        result: Result<Result<RedactedPreparedSend, LnurlSendError>, tokio::task::JoinError>,
        ticket: Ticket,
    },
    PayResolved {
        result:
            Result<Result<(LnurlTarget, RedactedLnurlParams), LnurlError>, tokio::task::JoinError>,
        ticket: Ticket,
    },
    Resolved {
        answer: Answer,
        ticket: Ticket,
    },
}

/// Event signals from `BalanceReader::spawn` to the sweep loop, protected by a short mutex
/// (32-bit ESP32-P4 lacks `AtomicU64`).
#[derive(Debug)]
pub(crate) struct SweepSignals {
    funding_seq: u64,
    lagged_wake: bool,
    settlement_wake: bool,
}

impl Default for SweepSignals {
    fn default() -> Self {
        Self {
            // Start at 1 so a boot with spendable balance triggers one sweep check.
            funding_seq: 1,
            lagged_wake: false,
            settlement_wake: false,
        }
    }
}

impl SweepSignals {
    pub(crate) fn on_event(slot: &Mutex<Self>, event: &WalletEvent) -> bool {
        match event {
            WalletEvent::PaymentReceived { .. } | WalletEvent::SpliceInConfirmed { .. } => {
                let mut state = slot.lock().unwrap_or_else(PoisonError::into_inner);
                state.funding_seq = state.funding_seq.saturating_add(1);
                true
            }
            WalletEvent::PaymentFailed { .. } | WalletEvent::PaymentSucceeded { .. } => {
                let mut state = slot.lock().unwrap_or_else(PoisonError::into_inner);
                state.settlement_wake = true;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn on_lagged(slot: &Mutex<Self>) {
        let mut state = slot.lock().unwrap_or_else(PoisonError::into_inner);
        state.lagged_wake = true;
        state.settlement_wake = true;
    }

    fn take(slot: &Mutex<Self>) -> (u64, bool, bool) {
        let mut state = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let funding_seq = state.funding_seq;
        let lagged = core::mem::take(&mut state.lagged_wake);
        let settlement = core::mem::take(&mut state.settlement_wake);
        (funding_seq, lagged, settlement)
    }
}

/// An admitted sweep payment whose terminal state is not yet known; kept independently of
/// `tasks.follow_send` so interactive unfollow never permits a replacement sweep.
pub(crate) struct UnresolvedSweep {
    pub(crate) generation: u64,
    pub(crate) next_reconcile: Duration,
    pub(crate) payment_hash: PaymentHash,
}

pub(crate) type ReconcileHandle = JoinHandle<Result<Option<Payment>, PayError>>;

/// Boxed sweep coordinator owned by `serve_loop` so its state stays off `node::run`'s stack frame.
pub(crate) struct SweepRuntime {
    pub(crate) control: Arc<SweepControl>,
    pub(crate) holds_sweeps: Arc<AtomicBool>,
    pub(crate) lagged_pending: bool,
    pub(crate) pending: Arc<PendingSweep>,
    pub(crate) scheduler: SweepScheduler,
    pub(crate) signals: Arc<Mutex<SweepSignals>>,
    pub(crate) unresolved: Option<UnresolvedSweep>,
}

pub(crate) type AdmittedSweep = (u64, Box<RedactedPreparedSend>);

#[derive(Clone, Copy)]
pub(crate) struct SweepLoopSnapshot {
    pub(crate) blocked: bool,
    pub(crate) following_send: bool,
    pub(crate) lsp_connected: bool,
    pub(crate) spendable_msat: u64,
}

impl SweepRuntime {
    pub(crate) fn new(input: SweepInput, signals: Arc<Mutex<SweepSignals>>) -> Box<Self> {
        Box::new(Self {
            control: input.control,
            holds_sweeps: input.holds_sweeps,
            lagged_pending: false,
            pending: input.pending,
            scheduler: SweepScheduler::default(),
            signals,
            unresolved: None,
        })
    }

    pub(crate) fn holds_sweeps(&self) -> bool {
        self.holds_sweeps.load(Ordering::Acquire)
    }

    pub(crate) fn in_timeout_cooldown(&self, now: Duration) -> bool {
        self.scheduler.in_timeout_cooldown(now)
    }

    pub(crate) fn note_timeout_cooldown(&mut self, now: Duration) {
        self.scheduler
            .note_lnurl_cooldown(now, LnurlCooldownReason::TimedOut);
    }

    /// Leaves `lnurl` filled on fail-stop so `stop_wallet` still joins it before `Arc::try_unwrap`.
    #[inline(never)]
    pub(crate) fn abort_prepare(
        &mut self,
        runtime: &Runtime,
        now: Duration,
        lnurl: &mut Option<LnurlTask>,
        fail_stop: &FailStopCell,
    ) -> Result<(), FailStopReason> {
        let Some(&LnurlTask::SweepPrepare { snap, .. }) = lnurl.as_ref() else {
            return Ok(());
        };
        unfollow_or_fail_stop(
            runtime,
            lnurl,
            |task| match task {
                LnurlTask::PayPrepare { .. }
                | LnurlTask::PayResolve { .. }
                | LnurlTask::Resolve { .. } => unreachable!("checked SweepPrepare"),
                LnurlTask::SweepPrepare { handle, .. } => handle,
            },
            fail_stop,
        )?;
        self.scheduler.on_prepare_finished(
            now,
            snap,
            SweepPrepareOutcome::Aborted,
            Some(LnurlCooldownReason::Preempted),
        );
        log::info!("auto-sweep: aborted prepare");
        Ok(())
    }

    /// Starts interactive target validation in `tasks.lnurl`, preempting a background `SweepPrepare`
    /// if one is running. Returns an immediate error answer when busy, cooling down, or unparseable.
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "resolve dispatch needs runtime, wallet, task slot, fail-stop, and request fields"
    )]
    pub(crate) fn start_resolve(
        &mut self,
        runtime: &Runtime,
        wallet: &Arc<Wallet>,
        now: Duration,
        lnurl: &mut Option<LnurlTask>,
        fail_stop: &FailStopCell,
        epoch: PinEpoch,
        policy_gen: u64,
        target: SweepTarget,
        ticket: Ticket,
    ) -> Result<Option<Answer>, FailStopReason> {
        self.abort_prepare(runtime, now, lnurl, fail_stop)?;
        if lnurl.is_some() || self.scheduler.in_timeout_cooldown(now) {
            return Ok(Some(Answer::SweepResolved {
                outcome: Err(NoSweep::Busy),
                ticket,
            }));
        }
        let Ok(parsed) = wallet.parse_lnurl_target(target.as_str()) else {
            return Ok(Some(Answer::SweepResolved {
                outcome: Err(NoSweep::InvalidAddress),
                ticket,
            }));
        };
        let Ok(target_text) = SweepTargetText::new(target.as_str()) else {
            return Ok(Some(Answer::SweepResolved {
                outcome: Err(NoSweep::InvalidAddress),
                ticket,
            }));
        };
        let wallet = Arc::clone(wallet);
        let handle = runtime.spawn(async move {
            let resolve_work: Pin<
                Box<
                    dyn Future<Output = Result<tender_node::LnurlPayParams, LnurlError>>
                        + Send
                        + '_,
                >,
            > = Box::pin(wallet.resolve_lnurl(&parsed));
            let params = resolve_work.await.map_err(ResolveFail::Lnurl)?;
            let probe = sweep_probe_amount(&params).map_err(ResolveFail::NoSweep)?;
            let probe_work: Pin<
                Box<dyn Future<Output = Result<PreparedLightningSend, LnurlError>> + Send + '_>,
            > = Box::pin(wallet.prepare_lnurl_send(&params, probe, None));
            let _ = probe_work.await.map_err(ResolveFail::Lnurl)?;
            Ok(SweepPreview {
                max_sendable: Sats(params.max_sendable().0 / 1_000),
                min_sendable: Sats(params.min_sendable().0.div_ceil(1_000)),
                target: target_text,
            })
        });
        *lnurl = Some(LnurlTask::Resolve {
            cancelled: false,
            epoch,
            handle,
            policy_gen,
            target,
            ticket,
        });
        Ok(None)
    }

    pub(crate) fn on_unfollowed(&self, generation: u64) {
        self.control
            .record_status(generation, SweepStatus::Unfollowed);
    }

    pub(crate) fn on_handed_over(
        &mut self,
        now: Duration,
        generation: u64,
        payment_hash: PaymentHash,
    ) {
        self.unresolved = Some(UnresolvedSweep {
            generation,
            next_reconcile: now.saturating_add(RECONCILE_INTERVAL),
            payment_hash,
        });
        self.control.record_status(generation, SweepStatus::Sending);
    }

    #[inline(never)]
    pub(crate) fn on_terminal_send(
        &mut self,
        now: Duration,
        generation: u64,
        outcome: SweepSendOutcome,
        status: SweepStatus,
    ) {
        if self
            .unresolved
            .as_ref()
            .is_some_and(|u| u.generation == generation)
        {
            self.unresolved = None;
        }
        self.control.finish_admitted(generation);
        let current = self
            .control
            .active_policy()
            .is_some_and(|(active_gen, _)| active_gen == generation);
        if current {
            self.control.record_status(generation, status);
            self.scheduler.on_send_finished(now, outcome);
        }
    }

    /// Polls the single-flight `tasks.lnurl` slot for interactive send, auto-sweep validation, or
    /// background `SweepPrepare`.
    #[inline(never)]
    pub(crate) fn poll_lnurl(
        &mut self,
        runtime: &Runtime,
        now: Duration,
        lnurl: &mut Option<LnurlTask>,
        waker: &Waker,
        can_send: bool,
        fail_stop: &FailStopCell,
    ) -> Result<LnurlPoll, FailStopReason> {
        match lnurl.as_mut() {
            None => return Ok(LnurlPoll::None),
            Some(LnurlTask::PayPrepare { .. } | LnurlTask::PayResolve { .. }) => {
                return Ok(poll_pay_lnurl(lnurl, waker));
            }
            Some(LnurlTask::Resolve { cancelled, .. }) => {
                if self.pending.take_cancel_requested() {
                    *cancelled = true;
                }
                let Some((task, joined)) = take_ended(
                    lnurl,
                    |task| match task {
                        LnurlTask::Resolve { handle, .. } => handle,
                        LnurlTask::PayPrepare { .. }
                        | LnurlTask::PayResolve { .. }
                        | LnurlTask::SweepPrepare { .. } => unreachable!("checked Resolve"),
                    },
                    waker,
                ) else {
                    return Ok(LnurlPoll::None);
                };
                let LnurlTask::Resolve {
                    cancelled,
                    epoch,
                    policy_gen,
                    target,
                    ticket,
                    ..
                } = task
                else {
                    unreachable!("checked Resolve")
                };
                return Ok(self.finish_resolve(
                    now,
                    cancelled || self.pending.take_cancel_requested(),
                    epoch,
                    policy_gen,
                    target,
                    ticket,
                    joined,
                ));
            }
            Some(LnurlTask::SweepPrepare { generation, .. }) => {
                let active_matches = self
                    .control
                    .active_policy()
                    .is_some_and(|(active_gen, _)| active_gen == *generation);
                if !active_matches || self.holds_sweeps() {
                    self.abort_prepare(runtime, now, lnurl, fail_stop)?;
                    return Ok(LnurlPoll::None);
                }
            }
        }
        let Some((task, joined)) = take_ended(
            lnurl,
            |task| match task {
                LnurlTask::PayPrepare { .. }
                | LnurlTask::PayResolve { .. }
                | LnurlTask::Resolve { .. } => unreachable!("checked SweepPrepare"),
                LnurlTask::SweepPrepare { handle, .. } => handle,
            },
            waker,
        ) else {
            return Ok(LnurlPoll::None);
        };
        let LnurlTask::SweepPrepare {
            generation, snap, ..
        } = task
        else {
            unreachable!("checked SweepPrepare")
        };
        Ok(self
            .finish_prepare(now, generation, snap, joined, can_send)
            .map_or(LnurlPoll::None, LnurlPoll::Admit))
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "completes interactive resolve with cancellation, binding, and cooldown checks"
    )]
    fn finish_resolve(
        &mut self,
        now: Duration,
        cancelled: bool,
        epoch: PinEpoch,
        policy_gen: u64,
        target: SweepTarget,
        ticket: Ticket,
        joined: Result<Result<SweepPreview, ResolveFail>, tokio::task::JoinError>,
    ) -> LnurlPoll {
        let outcome = match joined {
            Err(_) => {
                self.note_timeout_cooldown(now);
                log::warn!("auto-sweep: resolve task ended without result");
                Err(NoSweep::ServerUnreachable)
            }
            Ok(Err(ResolveFail::NoSweep(error))) => Err(error),
            Ok(Err(ResolveFail::Lnurl(error))) => {
                let (mapped, tag, cooldown) = classify_resolve_error(&error);
                if cooldown {
                    self.note_timeout_cooldown(now);
                }
                log::info!("auto-sweep: resolve refused ({tag})");
                Err(mapped)
            }
            Ok(Ok(preview)) => {
                if cancelled {
                    log::info!("auto-sweep: discarded cancelled resolve");
                    return LnurlPoll::None;
                }
                if self.control.generation() == policy_gen
                    && self.pending.store(ticket, epoch, policy_gen, target)
                {
                    log::info!("auto-sweep: resolve ok");
                    Ok(preview)
                } else {
                    Err(NoSweep::Stale)
                }
            }
        };
        if cancelled {
            log::info!("auto-sweep: discarded cancelled resolve error");
            return LnurlPoll::None;
        }
        LnurlPoll::Resolved {
            answer: Answer::SweepResolved { outcome, ticket },
            ticket,
        }
    }

    #[inline(never)]
    fn finish_prepare(
        &mut self,
        now: Duration,
        generation: u64,
        snap: SweepTriggerSnapshot,
        joined: Result<Result<RedactedPreparedSend, LnurlSendError>, tokio::task::JoinError>,
        can_send: bool,
    ) -> Option<AdmittedSweep> {
        let current = self
            .control
            .active_policy()
            .is_some_and(|(active_gen, _)| active_gen == generation);
        match joined {
            Err(_) => {
                log::warn!("auto-sweep: prepare task ended without result");
                self.scheduler.on_prepare_finished(
                    now,
                    snap,
                    SweepPrepareOutcome::Aborted,
                    Some(LnurlCooldownReason::TimedOut),
                );
                None
            }
            Ok(Err(error)) => {
                let (outcome, tag, cooldown) = classify_lnurl_send_error(&error);
                let cooldown_reason = cooldown.then_some(LnurlCooldownReason::TimedOut);
                log::info!("auto-sweep: prepare refused ({tag})");
                if snap.lagged {
                    self.lagged_pending = false;
                }
                if current {
                    self.scheduler
                        .on_prepare_finished(now, snap, outcome, cooldown_reason);
                    if let SweepPrepareOutcome::FailedPermanent(reason)
                    | SweepPrepareOutcome::FailedTransient(reason) = outcome
                    {
                        self.control
                            .record_status(generation, SweepStatus::Refused(reason));
                    }
                } else if cooldown {
                    self.note_timeout_cooldown(now);
                }
                None
            }
            Ok(Ok(prepared)) => match decide_prepared_admission(
                &self.control,
                generation,
                prepared.0.amount.0,
                current,
                self.holds_sweeps(),
                can_send,
            ) {
                PreparedAdmission::Aborted => {
                    self.scheduler.on_prepare_finished(
                        now,
                        snap,
                        SweepPrepareOutcome::Aborted,
                        None,
                    );
                    None
                }
                PreparedAdmission::Admit => {
                    if snap.lagged {
                        self.lagged_pending = false;
                    }
                    self.scheduler
                        .on_prepare_finished(now, snap, SweepPrepareOutcome::Ready, None);
                    Some((generation, Box::new(prepared)))
                }
                PreparedAdmission::BelowFloor => {
                    log::info!(
                        "auto-sweep: prepared {} msat below floor",
                        prepared.0.amount.0
                    );
                    if snap.lagged {
                        self.lagged_pending = false;
                    }
                    if current {
                        self.scheduler.on_prepare_finished(
                            now,
                            snap,
                            SweepPrepareOutcome::BelowFloor,
                            None,
                        );
                    }
                    None
                }
            },
        }
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "serve-loop tick inputs for reconciliation and prepare admission"
    )]
    pub(crate) fn tick(
        &mut self,
        now: Duration,
        runtime: &Runtime,
        wallet: &Arc<Wallet>,
        lnurl: &mut Option<LnurlTask>,
        reconcile: &mut Option<ReconcileHandle>,
        waker: &Waker,
        loop_state: SweepLoopSnapshot,
    ) -> Result<(), PayError> {
        let (funding_seq, lagged, settlement) = SweepSignals::take(&self.signals);
        if lagged {
            self.lagged_pending = true;
        }

        self.poll_reconcile(
            now,
            runtime,
            wallet,
            reconcile,
            waker,
            loop_state.following_send,
            settlement,
        )?;

        let active = self.control.active_policy();
        let tick = SweepTick {
            active_gen: active.as_ref().map(|(generation, _)| *generation),
            blocked: loop_state.blocked || self.unresolved.is_some() || self.holds_sweeps(),
            funding_seq,
            lagged: self.lagged_pending,
            lsp_connected: loop_state.lsp_connected,
            manual_gen: self.control.manual_gen(),
            spendable_msat: loop_state.spendable_msat,
        };
        if let Some(snap) = self.scheduler.should_prepare(now, tick)
            && let Some((generation, target)) = active
        {
            if let Ok(parsed) = wallet.parse_lnurl_target(target.as_str()) {
                *lnurl = Some(spawn_prepare(runtime, wallet, generation, parsed, snap));
            } else {
                log::warn!("auto-sweep: stored target failed LNURL parse");
                self.lagged_pending = false;
                self.scheduler.on_prepare_finished(
                    now,
                    snap,
                    SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
                    None,
                );
                self.control.record_status(
                    generation,
                    SweepStatus::Refused(SweepStatusReason::AddressRejected),
                );
            }
        }
        Ok(())
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "reconcile polling needs runtime, wallet, task slot, waker, and settlement flag"
    )]
    fn poll_reconcile(
        &mut self,
        now: Duration,
        runtime: &Runtime,
        wallet: &Arc<Wallet>,
        reconcile: &mut Option<ReconcileHandle>,
        waker: &Waker,
        following_send: bool,
        settlement_wake: bool,
    ) -> Result<(), PayError> {
        if let Some((_, joined)) = take_ended(reconcile, |handle| handle, waker) {
            self.apply_reconcile_result(now, joined.ok())?;
        }
        if !following_send
            && reconcile.is_none()
            && let Some(unresolved) = &self.unresolved
            && (settlement_wake || now >= unresolved.next_reconcile)
        {
            let wallet = Arc::clone(wallet);
            let hash = unresolved.payment_hash;
            *reconcile = Some(runtime.spawn(async move {
                let work: Pin<
                    Box<dyn Future<Output = Result<Option<Payment>, PayError>> + Send + '_>,
                > = Box::pin(wallet.payment(hash));
                work.await
            }));
        }
        Ok(())
    }

    fn apply_reconcile_result(
        &mut self,
        now: Duration,
        result: Option<Result<Option<Payment>, PayError>>,
    ) -> Result<(), PayError> {
        let Some(unresolved) = &mut self.unresolved else {
            return Ok(());
        };
        let generation = unresolved.generation;
        match result {
            None => {
                log::warn!("auto-sweep: reconcile task ended without result");
                unresolved.next_reconcile = now.saturating_add(RECONCILE_INTERVAL);
            }
            Some(Err(error @ PayError::FailStopped { .. })) => return Err(error),
            Some(Err(_) | Ok(None)) => {
                unresolved.next_reconcile = now.saturating_add(RECONCILE_INTERVAL);
            }
            Some(Ok(Some(payment))) => match payment.state {
                SendState::Failed { .. } => {
                    log::info!("auto-sweep: reconciled failed");
                    self.on_terminal_send(
                        now,
                        generation,
                        SweepSendOutcome::FailedTransient(SweepStatusReason::CouldNotRoute),
                        SweepStatus::Refused(SweepStatusReason::CouldNotRoute),
                    );
                }
                SendState::Pending => {
                    unresolved.next_reconcile = now.saturating_add(RECONCILE_INTERVAL);
                }
                SendState::Succeeded { .. } => {
                    let amount = payment.amount.map_or(Msat(0), |m| Msat(m.0));
                    log::info!("auto-sweep: reconciled succeeded ({} msat)", amount.0);
                    self.on_terminal_send(
                        now,
                        generation,
                        SweepSendOutcome::Succeeded,
                        SweepStatus::Sent { amount },
                    );
                }
            },
        }
        Ok(())
    }
}

fn poll_pay_lnurl(lnurl: &mut Option<LnurlTask>, waker: &Waker) -> LnurlPoll {
    match lnurl.as_ref() {
        Some(LnurlTask::PayPrepare { .. }) => {
            let Some((task, joined)) = take_ended(
                lnurl,
                |task| match task {
                    LnurlTask::PayPrepare { handle, .. } => handle,
                    LnurlTask::PayResolve { .. }
                    | LnurlTask::Resolve { .. }
                    | LnurlTask::SweepPrepare { .. } => unreachable!("checked PayPrepare"),
                },
                waker,
            ) else {
                return LnurlPoll::None;
            };
            let LnurlTask::PayPrepare {
                parse_ticket,
                ticket,
                ..
            } = task
            else {
                unreachable!("checked PayPrepare")
            };
            LnurlPoll::PayPrepared {
                parse_ticket,
                result: joined,
                ticket,
            }
        }
        Some(LnurlTask::PayResolve { .. }) => {
            let Some((task, joined)) = take_ended(
                lnurl,
                |task| match task {
                    LnurlTask::PayResolve { handle, .. } => handle,
                    LnurlTask::PayPrepare { .. }
                    | LnurlTask::Resolve { .. }
                    | LnurlTask::SweepPrepare { .. } => unreachable!("checked PayResolve"),
                },
                waker,
            ) else {
                return LnurlPoll::None;
            };
            let LnurlTask::PayResolve { ticket, .. } = task else {
                unreachable!("checked PayResolve")
            };
            LnurlPoll::PayResolved {
                result: joined,
                ticket,
            }
        }
        _ => LnurlPoll::None,
    }
}

#[inline(never)]
fn spawn_prepare(
    runtime: &Runtime,
    wallet: &Arc<Wallet>,
    generation: u64,
    target: LnurlTarget,
    snap: SweepTriggerSnapshot,
) -> LnurlTask {
    let wallet = Arc::clone(wallet);
    let handle = runtime.spawn(async move {
        let work: Pin<
            Box<dyn Future<Output = Result<PreparedLightningSend, LnurlSendError>> + Send + '_>,
        > = Box::pin(wallet.prepare_lnurl_send_all(&target, None));
        work.await.map(RedactedPreparedSend)
    });
    LnurlTask::SweepPrepare {
        generation,
        handle,
        snap,
    }
}

/// Enforces the 1,000 sat sweep floor on `max_sendable` and delegates the probe amount to
/// Tender's [`tender_node::LnurlPayParams::probe_amount`].
pub(crate) fn sweep_probe_amount(
    params: &tender_node::LnurlPayParams,
) -> Result<tender_node::Msat, NoSweep> {
    if params.max_sendable().0 < MIN_SWEEP_FLOOR_MSAT {
        return Err(NoSweep::MaxTooLow);
    }
    params.probe_amount().ok_or(NoSweep::InvalidRange)
}

/// Maps `LnurlError` during interactive Send LNURL resolution to a redacted `NoParse`, log tag,
/// and whether to start the 45 s timeout cooldown.
pub(crate) fn classify_pay_resolve_lnurl_error(
    error: &LnurlError,
) -> (NoParse, &'static str, bool) {
    match error {
        LnurlError::Amount(_) => (NoParse::InvalidRange, "Amount", false),
        LnurlError::BodyTooLarge { .. } => (NoParse::LnurlRejected, "BodyTooLarge", false),
        LnurlError::Clock { .. } => (NoParse::Clock, "Clock", false),
        LnurlError::Http { .. } => (NoParse::LnurlUnavailable, "Http", false),
        LnurlError::HttpStatus {
            status: 404,
            hint: NameHint::Bip353,
            ..
        } => (
            NoParse::UnsupportedMethod(UnsupportedMethod::HumanReadableName),
            "HttpStatus404Bip353",
            false,
        ),
        LnurlError::HttpStatus { .. } => (NoParse::LnurlService, "HttpStatus", false),
        LnurlError::InvalidResponse { .. } => (NoParse::LnurlRejected, "InvalidResponse", false),
        LnurlError::Invoice { source, .. } => match &**source {
            LnurlVerifyError::Network { .. }
            | LnurlVerifyError::Unpayable(ScanError::WrongNetwork { .. }) => {
                (NoParse::WrongNetwork, "InvoiceWrongNetwork", false)
            }
            _ => (NoParse::LnurlRejected, "Invoice", false),
        },
        LnurlError::Params { .. } => (NoParse::LnurlRejected, "Params", false),
        LnurlError::RedirectRefused { .. } => (NoParse::LnurlRejected, "RedirectRefused", false),
        LnurlError::ServiceRefused { .. } => (NoParse::LnurlService, "ServiceRefused", false),
        LnurlError::Shutdown(_) => (NoParse::Stopping, "Shutdown", false),
        LnurlError::TimedOut { .. } => (NoParse::LnurlTimedOut, "TimedOut", true),
        LnurlError::Url { .. } => (NoParse::Malformed, "Url", false),
    }
}

/// Maps `LnurlError` during interactive Send LNURL invoice preparation to a redacted `NoPrepare`,
/// log tag, and whether to start the 45 s timeout cooldown.
pub(crate) fn classify_pay_prepare_lnurl_error(
    error: &LnurlError,
) -> (NoPrepare, &'static str, bool) {
    match error {
        LnurlError::Amount(_) => (NoPrepare::InvalidRange, "Amount", false),
        LnurlError::BodyTooLarge { .. } => (NoPrepare::Refused, "BodyTooLarge", false),
        LnurlError::Clock { .. } => (NoPrepare::Clock, "Clock", false),
        LnurlError::Http { .. } => (NoPrepare::Unavailable, "Http", false),
        LnurlError::HttpStatus {
            status: 404,
            hint: NameHint::Bip353,
            ..
        } => (NoPrepare::Unsupported, "HttpStatus404Bip353", false),
        LnurlError::HttpStatus { .. } => (NoPrepare::Service, "HttpStatus", false),
        LnurlError::InvalidResponse { .. } => (NoPrepare::Refused, "InvalidResponse", false),
        LnurlError::Invoice { source, .. } => match &**source {
            LnurlVerifyError::Network { .. }
            | LnurlVerifyError::Unpayable(ScanError::WrongNetwork { .. }) => {
                (NoPrepare::WrongNetwork, "InvoiceWrongNetwork", false)
            }
            _ => (NoPrepare::Refused, "Invoice", false),
        },
        LnurlError::Params { .. } => (NoPrepare::Refused, "Params", false),
        LnurlError::RedirectRefused { .. } => (NoPrepare::Refused, "RedirectRefused", false),
        LnurlError::ServiceRefused { .. } => (NoPrepare::Service, "ServiceRefused", false),
        LnurlError::Shutdown(_) => (NoPrepare::Stopping, "Shutdown", false),
        LnurlError::TimedOut { .. } => (NoPrepare::TimedOut, "TimedOut", true),
        LnurlError::Url { .. } => (NoPrepare::Refused, "Url", false),
    }
}

/// Maps `LnurlSendError` during interactive Send LNURL preparation to a redacted `NoPrepare`,
/// log tag, and whether to start the 45 s timeout cooldown.
pub(crate) fn classify_pay_prepare_send_error(
    error: &LnurlSendError,
) -> (NoPrepare, &'static str, bool) {
    match error {
        LnurlSendError::Lnurl(lnurl) => classify_pay_prepare_lnurl_error(lnurl),
        LnurlSendError::NoUsableChannel => (NoPrepare::NoChannel, "NoUsableChannel", false),
        LnurlSendError::SendAll(send_all) => {
            let tag = match send_all {
                SendAllError::BelowMinimum { .. } => "BelowMinimum",
                SendAllError::InsufficientForFee { .. } => "InsufficientForFee",
                SendAllError::NoWholeSatInRange { .. } => "NoWholeSatInRange",
                SendAllError::NothingToSend => "NothingToSend",
            };
            (classify_send_all_error(send_all), tag, false)
        }
    }
}

/// Maps `LnurlError` during interactive setup validation to a redacted `NoSweep`, log tag, and
/// whether to start the 45 s DNS cooldown.
pub(crate) fn classify_resolve_error(error: &LnurlError) -> (NoSweep, &'static str, bool) {
    match error {
        LnurlError::Amount(_) => (NoSweep::InvalidRange, "Amount", false),
        LnurlError::BodyTooLarge { .. } => (NoSweep::AddressRejected, "BodyTooLarge", false),
        LnurlError::Clock { .. } => (NoSweep::AddressRejected, "Clock", false),
        LnurlError::Http { .. } => (NoSweep::ServerUnreachable, "Http", false),
        LnurlError::HttpStatus {
            status: 404,
            hint: NameHint::Bip353,
            ..
        } => (NoSweep::Unsupported, "HttpStatus404Bip353", false),
        LnurlError::HttpStatus { .. } => (NoSweep::ServiceRefused, "HttpStatus", false),
        LnurlError::InvalidResponse { .. } => (NoSweep::AddressRejected, "InvalidResponse", false),
        LnurlError::Invoice { source, .. } => match &**source {
            LnurlVerifyError::Network { .. }
            | LnurlVerifyError::Unpayable(ScanError::WrongNetwork { .. }) => {
                (NoSweep::WrongNetwork, "InvoiceWrongNetwork", false)
            }
            _ => (NoSweep::AddressRejected, "Invoice", false),
        },
        LnurlError::Params { .. } => (NoSweep::AddressRejected, "Params", false),
        LnurlError::RedirectRefused { .. } => (NoSweep::AddressRejected, "RedirectRefused", false),
        LnurlError::ServiceRefused { .. } => (NoSweep::ServiceRefused, "ServiceRefused", false),
        LnurlError::Shutdown(_) => (NoSweep::Busy, "Shutdown", false),
        LnurlError::TimedOut { .. } => (NoSweep::ServerUnreachable, "TimedOut", true),
        LnurlError::Url { .. } => (NoSweep::InvalidAddress, "Url", false),
    }
}

/// Maps `LnurlSendError` to scheduler outcome, redacted variant tag, and whether to trigger the
/// 45 s DNS cooldown. Never emits raw URLs or service-controlled text.
pub(crate) fn classify_lnurl_send_error(
    error: &LnurlSendError,
) -> (SweepPrepareOutcome, &'static str, bool) {
    match error {
        LnurlSendError::Lnurl(lnurl) => classify_lnurl_error(lnurl),
        LnurlSendError::NoUsableChannel => (
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::WaitingForChannel),
            "NoUsableChannel",
            false,
        ),
        LnurlSendError::SendAll(SendAllError::BelowMinimum { .. }) => {
            (SweepPrepareOutcome::BelowFloor, "BelowMinimum", false)
        }
        LnurlSendError::SendAll(SendAllError::InsufficientForFee { .. }) => {
            (SweepPrepareOutcome::BelowFloor, "InsufficientForFee", false)
        }
        LnurlSendError::SendAll(SendAllError::NoWholeSatInRange { .. }) => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::RangeUnsupported),
            "NoWholeSatInRange",
            false,
        ),
        LnurlSendError::SendAll(SendAllError::NothingToSend) => {
            (SweepPrepareOutcome::BelowFloor, "NothingToSend", false)
        }
    }
}

fn classify_lnurl_error(error: &LnurlError) -> (SweepPrepareOutcome, &'static str, bool) {
    match error {
        LnurlError::Amount(_) => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "Amount",
            false,
        ),
        LnurlError::BodyTooLarge { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "BodyTooLarge",
            false,
        ),
        LnurlError::Clock { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "Clock",
            false,
        ),
        LnurlError::Http { .. } => (
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            "Http",
            false,
        ),
        LnurlError::HttpStatus { .. } => (
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServiceRefused),
            "HttpStatus",
            false,
        ),
        LnurlError::InvalidResponse { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "InvalidResponse",
            false,
        ),
        LnurlError::Invoice { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "Invoice",
            false,
        ),
        LnurlError::Params { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "Params",
            false,
        ),
        LnurlError::RedirectRefused { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "RedirectRefused",
            false,
        ),
        LnurlError::ServiceRefused { .. } => (
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServiceRefused),
            "ServiceRefused",
            false,
        ),
        LnurlError::Shutdown(_) => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::Failed),
            "Shutdown",
            false,
        ),
        LnurlError::TimedOut { .. } => (
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable),
            "TimedOut",
            true,
        ),
        LnurlError::Url { .. } => (
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
            "Url",
            false,
        ),
    }
}

/// Maps non-halt `PayError` to sweep outcome and redacted tag; `Send` and `Expired` retry transiently.
pub(crate) fn classify_sweep_pay_error(
    error: &PayError,
) -> (SweepSendOutcome, SweepStatus, &'static str) {
    let permanent = |reason, tag| {
        (
            SweepSendOutcome::FailedPermanent(reason),
            SweepStatus::Refused(reason),
            tag,
        )
    };
    let transient = |reason, tag| {
        (
            SweepSendOutcome::FailedTransient(reason),
            SweepStatus::Refused(reason),
            tag,
        )
    };
    match error {
        PayError::AmountGiven { .. } => permanent(SweepStatusReason::Failed, "AmountGiven"),
        PayError::AmountMissing { .. } => permanent(SweepStatusReason::Failed, "AmountMissing"),
        PayError::AmountOverLimit { .. } => (
            SweepSendOutcome::BelowFloor,
            SweepStatus::Idle,
            "AmountOverLimit",
        ),
        PayError::AmountZero { .. } => permanent(SweepStatusReason::Failed, "AmountZero"),
        PayError::Duplicate { .. } => permanent(SweepStatusReason::Failed, "Duplicate"),
        PayError::DuplicateRaced { .. } => permanent(SweepStatusReason::Failed, "DuplicateRaced"),
        PayError::Expired { .. } => transient(SweepStatusReason::CouldNotRoute, "Expired"),
        PayError::FailStopped { .. } => permanent(SweepStatusReason::Failed, "FailStopped"),
        PayError::Kv(_) => permanent(SweepStatusReason::Failed, "Kv"),
        PayError::NoChannel { .. } => transient(SweepStatusReason::WaitingForChannel, "NoChannel"),
        PayError::NoSnapshot { .. } => transient(SweepStatusReason::CouldNotRoute, "NoSnapshot"),
        PayError::NotRunning { .. } => permanent(SweepStatusReason::Failed, "NotRunning"),
        PayError::OtherNetwork { .. } => {
            permanent(SweepStatusReason::AddressRejected, "OtherNetwork")
        }
        PayError::OwnInvoice { .. } => permanent(SweepStatusReason::AddressRejected, "OwnInvoice"),
        PayError::Payment { .. } => permanent(SweepStatusReason::Failed, "Payment"),
        PayError::ReadShutdown { .. } => permanent(SweepStatusReason::Failed, "ReadShutdown"),
        PayError::RecordFailed { .. } => permanent(SweepStatusReason::Failed, "RecordFailed"),
        PayError::Send { .. } => transient(SweepStatusReason::CouldNotRoute, "Send"),
        PayError::SendOverLimit { .. } => (
            SweepSendOutcome::BelowFloor,
            SweepStatus::Idle,
            "SendOverLimit",
        ),
        PayError::SentToAnother { .. } => permanent(SweepStatusReason::Failed, "SentToAnother"),
        PayError::Shutdown { .. } => permanent(SweepStatusReason::Failed, "Shutdown"),
        PayError::Unusable { .. } => transient(SweepStatusReason::WaitingForChannel, "Unusable"),
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_boot::sweep::SweepTarget;
    use tender_node::{NameHint, PaymentHash, Reason};

    use super::*;

    #[test]
    fn lnurl_send_error_sets_cooldown_on_timeout_and_splits_transient_vs_permanent() {
        let (outcome, tag, cooldown) =
            classify_lnurl_send_error(&LnurlSendError::Lnurl(LnurlError::TimedOut {
                waited: Duration::from_secs(15),
            }));
        assert_eq!(
            outcome,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServerUnreachable)
        );
        assert_eq!(tag, "TimedOut");
        assert!(cooldown);

        let (outcome, tag, cooldown) =
            classify_lnurl_send_error(&LnurlSendError::Lnurl(LnurlError::HttpStatus {
                hint: NameHint::None,
                host: "example.com".to_owned(),
                status: 503,
            }));
        assert_eq!(
            outcome,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::ServiceRefused)
        );
        assert_eq!(tag, "HttpStatus");
        assert!(!cooldown);

        let (outcome, tag, cooldown) =
            classify_lnurl_send_error(&LnurlSendError::Lnurl(LnurlError::RedirectRefused {
                host: "example.com".to_owned(),
            }));
        assert_eq!(
            outcome,
            SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected)
        );
        assert_eq!(tag, "RedirectRefused");
        assert!(!cooldown);

        let (outcome, tag, cooldown) = classify_lnurl_send_error(&LnurlSendError::NoUsableChannel);
        assert_eq!(
            outcome,
            SweepPrepareOutcome::FailedTransient(SweepStatusReason::WaitingForChannel)
        );
        assert_eq!(tag, "NoUsableChannel");
        assert!(!cooldown);
    }

    #[test]
    fn pay_error_keeps_permanent_and_retries_transient() {
        let hash = PaymentHash([0x33; 32]);
        let (outcome, status, tag) =
            classify_sweep_pay_error(&PayError::AmountZero { payment_hash: hash });
        assert_eq!(
            outcome,
            SweepSendOutcome::FailedPermanent(SweepStatusReason::Failed)
        );
        assert_eq!(status, SweepStatus::Refused(SweepStatusReason::Failed));
        assert_eq!(tag, "AmountZero");

        let (outcome, status, tag) =
            classify_sweep_pay_error(&PayError::OwnInvoice { payment_hash: hash });
        assert_eq!(
            outcome,
            SweepSendOutcome::FailedPermanent(SweepStatusReason::AddressRejected)
        );
        assert_eq!(
            status,
            SweepStatus::Refused(SweepStatusReason::AddressRejected)
        );
        assert_eq!(tag, "OwnInvoice");

        let (outcome, status, tag) =
            classify_sweep_pay_error(&PayError::NoChannel { payment_hash: hash });
        assert_eq!(
            outcome,
            SweepSendOutcome::FailedTransient(SweepStatusReason::WaitingForChannel)
        );
        assert_eq!(
            status,
            SweepStatus::Refused(SweepStatusReason::WaitingForChannel)
        );
        assert_eq!(tag, "NoChannel");

        let (outcome, status, tag) =
            classify_sweep_pay_error(&PayError::Expired { payment_hash: hash });
        assert_eq!(
            outcome,
            SweepSendOutcome::FailedTransient(SweepStatusReason::CouldNotRoute)
        );
        assert_eq!(
            status,
            SweepStatus::Refused(SweepStatusReason::CouldNotRoute)
        );
        assert_eq!(tag, "Expired");
    }

    #[test]
    fn unfollowed_sweep_preserves_unresolved_and_admitted_gen_until_terminal() {
        let target = SweepTarget::new("till@example.com".to_owned()).unwrap();
        let control = Arc::new(SweepControl::new(Some(target)));
        let (generation, _) = control.active_policy().unwrap();
        assert!(control.try_admit(generation));

        let signals = Arc::new(Mutex::new(SweepSignals::default()));
        let mut rt = SweepRuntime::new(
            SweepInput {
                control: Arc::clone(&control),
                holds_sweeps: Arc::new(AtomicBool::new(false)),
                pending: Arc::default(),
            },
            signals,
        );
        let hash = PaymentHash([0x22; 32]);
        rt.on_handed_over(Duration::from_secs(10), generation, hash);
        assert!(rt.unresolved.is_some());
        assert!(!control.try_admit(generation));

        rt.on_unfollowed(generation);
        assert!(rt.unresolved.is_some());
        assert_eq!(control.status(), SweepStatus::Unfollowed);
        assert!(!control.try_admit(generation));

        rt.on_terminal_send(
            Duration::from_secs(20),
            generation,
            SweepSendOutcome::Succeeded,
            SweepStatus::Sent {
                amount: Msat(50_000_000),
            },
        );
        assert!(rt.unresolved.is_none());
        assert_eq!(
            control.status(),
            SweepStatus::Sent {
                amount: Msat(50_000_000)
            }
        );
        assert!(control.try_admit(generation));
    }

    #[test]
    fn reconcile_keeps_ownership_on_none_or_pending_and_halts_on_fail_stop() {
        let target = SweepTarget::new("till@example.com".to_owned()).unwrap();
        let control = Arc::new(SweepControl::new(Some(target)));
        let (generation, _) = control.active_policy().unwrap();
        assert!(control.try_admit(generation));

        let mut rt = SweepRuntime::new(
            SweepInput {
                control: Arc::clone(&control),
                holds_sweeps: Arc::new(AtomicBool::new(false)),
                pending: Arc::default(),
            },
            Arc::new(Mutex::new(SweepSignals::default())),
        );
        let hash = PaymentHash([0x44; 32]);
        rt.on_handed_over(Duration::from_secs(10), generation, hash);

        rt.apply_reconcile_result(Duration::from_secs(15), None)
            .unwrap();
        assert!(rt.unresolved.is_some());
        assert!(!control.try_admit(generation));

        rt.apply_reconcile_result(Duration::from_secs(20), Some(Ok(None)))
            .unwrap();
        assert!(rt.unresolved.is_some());
        assert!(!control.try_admit(generation));

        let pending = Payment {
            amount: Some(tender_node::Msat(2_000_000)),
            payment_hash: hash,
            state: SendState::Pending,
        };
        rt.apply_reconcile_result(Duration::from_secs(25), Some(Ok(Some(pending))))
            .unwrap();
        assert!(rt.unresolved.is_some());
        assert!(!control.try_admit(generation));

        let err = rt
            .apply_reconcile_result(
                Duration::from_secs(30),
                Some(Err(PayError::FailStopped {
                    payment_hash: hash,
                    stop: Box::new(tender_node::FailStop {
                        cause: tender_node::FailStopCause::Cancelled,
                        operation: tender_node::FailStopOperation::ReserveWrite,
                        record: tender_node::FailStopRecord::Wallet,
                    }),
                })),
            )
            .unwrap_err();
        assert!(matches!(err, PayError::FailStopped { .. }));

        let succeeded = Payment {
            amount: Some(tender_node::Msat(2_000_000)),
            payment_hash: hash,
            state: SendState::Succeeded {
                fee: Some(tender_node::Msat(1_000)),
            },
        };
        rt.apply_reconcile_result(Duration::from_secs(35), Some(Ok(Some(succeeded))))
            .unwrap();
        assert!(rt.unresolved.is_none());
        assert_eq!(
            control.status(),
            SweepStatus::Sent {
                amount: Msat(2_000_000)
            }
        );
        assert!(control.try_admit(generation));
    }

    #[test]
    fn revocation_succeeds_and_wakes_loop_even_when_node_ask_slot_is_full() {
        let (asker, asks) = crate::asks::line::<crate::node::NodeAsk>();
        assert!(asker.ask(crate::node::NodeAsk::Address).is_ok());
        assert!(asker.ask(crate::node::NodeAsk::Address).is_err());

        let target = SweepTarget::new("till@example.com".to_owned()).unwrap();
        let control = SweepControl::new(Some(target));
        let (old_gen, _) = control.active_policy().unwrap();

        let _ = control.publish_policy(tender_fw_boot::sweep_loop::SweepPolicy::Paused);
        asker.wake();

        assert!(control.active_policy().is_none());
        assert!(!control.try_admit(old_gen));
        assert!(asks.next(Duration::ZERO).is_some());

        asker.wake();
        let started = std::time::Instant::now();
        assert!(asks.next(Duration::from_secs(5)).is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn sweep_probe_enforces_floor_and_delegates_to_tender_probe_amount() {
        let params = |min, max| {
            tender_node::LnurlPayParams::new(
                tender_node::core::lnurl::PayRequest {
                    callback: "https://example.com/cb",
                    description: Some("till".to_owned()),
                    mandatory_payer_data: false,
                    max_sendable: tender_node::Msat(max),
                    metadata: "[[\"text/plain\",\"till\"]]",
                    min_sendable: tender_node::Msat(min),
                    tag: "payRequest",
                },
                tender_node::Network::Signet,
            )
            .unwrap()
        };
        assert_eq!(
            sweep_probe_amount(&params(1_000, MIN_SWEEP_FLOOR_MSAT - 1)),
            Err(NoSweep::MaxTooLow)
        );
        assert_eq!(
            sweep_probe_amount(&params(u64::MAX, u64::MAX)),
            Err(NoSweep::InvalidRange)
        );
        assert_eq!(
            sweep_probe_amount(&params(1_500_000, 1_500_000)),
            Ok(tender_node::Msat(1_500_000))
        );
        assert_eq!(
            sweep_probe_amount(&params(1_000_001, 1_000_500)),
            Err(NoSweep::InvalidRange)
        );
        assert_eq!(
            sweep_probe_amount(&params(1, 5_000_000)),
            Ok(tender_node::Msat(1_000))
        );
    }

    #[test]
    fn resolve_error_maps_bip353_only_on_404_and_sets_cooldown_on_timeout() {
        let (err, tag, cd) = classify_resolve_error(&LnurlError::HttpStatus {
            hint: NameHint::Bip353,
            host: "example.com".to_owned(),
            status: 404,
        });
        assert_eq!(err, NoSweep::Unsupported);
        assert_eq!(tag, "HttpStatus404Bip353");
        assert!(!cd);

        let (err, _, cd) = classify_resolve_error(&LnurlError::HttpStatus {
            hint: NameHint::Bip353,
            host: "example.com".to_owned(),
            status: 500,
        });
        assert_eq!(err, NoSweep::ServiceRefused);
        assert!(!cd);

        let (err, _, cd) = classify_resolve_error(&LnurlError::TimedOut {
            waited: Duration::from_secs(15),
        });
        assert_eq!(err, NoSweep::ServerUnreachable);
        assert!(cd);
    }

    #[test]
    fn pending_sweep_binds_ticket_epoch_policy_gen_and_honors_cancel() {
        let pending = PendingSweep::default();
        let target = SweepTarget::new("till@example.com".to_owned()).unwrap();
        assert!(!format!("{pending:?}").contains("till@example.com"));

        assert!(pending.store(Ticket(3), PinEpoch(1), 2, target.clone()));
        assert!(pending.take_matching(Ticket(4), PinEpoch(1), 2).is_none());
        assert!(pending.take_matching(Ticket(3), PinEpoch(2), 2).is_none());
        assert!(pending.take_matching(Ticket(3), PinEpoch(1), 3).is_none());
        assert_eq!(
            pending.take_matching(Ticket(3), PinEpoch(1), 2),
            Some(target.clone())
        );
        assert!(pending.take_matching(Ticket(3), PinEpoch(1), 2).is_none());

        pending.clear_and_cancel();
        assert!(!pending.store(Ticket(5), PinEpoch(1), 2, target.clone()));
        pending.clear_for_new_resolve();
        assert!(pending.store(Ticket(5), PinEpoch(1), 2, target));
    }

    #[test]
    fn signals_separate_funding_from_settlement_and_preserve_lagged() {
        let slot = Mutex::new(SweepSignals::default());
        let hash = PaymentHash([0x11; 32]);

        assert!(SweepSignals::on_event(
            &slot,
            &WalletEvent::PaymentFailed {
                payment_hash: hash,
                reason: "unknown".parse::<Reason>().unwrap(),
            }
        ));
        let (seq, lagged, settlement) = SweepSignals::take(&slot);
        assert_eq!(seq, 1);
        assert!(!lagged);
        assert!(settlement);

        assert!(SweepSignals::on_event(
            &slot,
            &WalletEvent::PaymentReceived { payment_hash: hash }
        ));
        let (seq, lagged, settlement) = SweepSignals::take(&slot);
        assert_eq!(seq, 2);
        assert!(!lagged);
        assert!(!settlement);

        SweepSignals::on_lagged(&slot);
        let (seq, lagged, settlement) = SweepSignals::take(&slot);
        assert_eq!(seq, 2);
        assert!(lagged);
        assert!(settlement);
    }

    fn pay_lnurl_invoice_cases(host: &str) -> Vec<(LnurlError, NoParse, NoPrepare, bool)> {
        use tender_node::Network;
        use tender_node::core::scan::{Found, InvoiceCurrency};

        vec![
            (
                LnurlError::Invoice {
                    host: host.to_owned(),
                    source: Box::new(LnurlVerifyError::Network {
                        expected: InvoiceCurrency::Regtest,
                        got: InvoiceCurrency::Bitcoin,
                    }),
                },
                NoParse::WrongNetwork,
                NoPrepare::WrongNetwork,
                false,
            ),
            (
                LnurlError::Invoice {
                    host: host.to_owned(),
                    source: Box::new(LnurlVerifyError::Unpayable(ScanError::WrongNetwork {
                        found: Found::Bolt11(InvoiceCurrency::Bitcoin),
                        input: "lnbc1secret".to_owned(),
                        network: Network::Regtest,
                    })),
                },
                NoParse::WrongNetwork,
                NoPrepare::WrongNetwork,
                false,
            ),
            (
                LnurlError::Invoice {
                    host: host.to_owned(),
                    source: Box::new(LnurlVerifyError::Amount {
                        expected: tender_node::Msat(5_000),
                        got: None,
                    }),
                },
                NoParse::LnurlRejected,
                NoPrepare::Refused,
                false,
            ),
        ]
    }

    fn pay_lnurl_transient_cases(host: &str) -> Vec<(LnurlError, NoParse, NoPrepare, bool)> {
        use std::time::SystemTime;

        let clock_err = SystemTime::UNIX_EPOCH
            .duration_since(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap_err();
        let json_err = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let join_err = rt
            .block_on(async { tokio::spawn(async { panic!("shutdown") }).await })
            .unwrap_err();
        vec![
            (
                LnurlError::Clock {
                    host: host.to_owned(),
                    source: clock_err,
                },
                NoParse::Clock,
                NoPrepare::Clock,
                false,
            ),
            (
                LnurlError::InvalidResponse {
                    host: host.to_owned(),
                    source: json_err,
                },
                NoParse::LnurlRejected,
                NoPrepare::Refused,
                false,
            ),
            (
                LnurlError::Shutdown(join_err),
                NoParse::Stopping,
                NoPrepare::Stopping,
                false,
            ),
            (
                LnurlError::TimedOut {
                    waited: Duration::from_secs(15),
                },
                NoParse::LnurlTimedOut,
                NoPrepare::TimedOut,
                true,
            ),
        ]
    }

    fn pay_lnurl_error_cases() -> Vec<(LnurlError, NoParse, NoPrepare, bool)> {
        use tender_node::core::lnurl::{LnurlParamsError, OutsideSendable, UrlError};

        let host = "secret-host.example".to_owned();
        let mut cases = pay_lnurl_invoice_cases(&host);
        cases.extend(pay_lnurl_transient_cases(&host));
        cases.extend([
            (
                LnurlError::Amount(OutsideSendable {
                    amount: tender_node::Msat(500),
                    max: tender_node::Msat(10_000),
                    min: tender_node::Msat(1_000),
                }),
                NoParse::InvalidRange,
                NoPrepare::InvalidRange,
                false,
            ),
            (
                LnurlError::BodyTooLarge { host: host.clone() },
                NoParse::LnurlRejected,
                NoPrepare::Refused,
                false,
            ),
            (
                LnurlError::HttpStatus {
                    hint: NameHint::Bip353,
                    host: host.clone(),
                    status: 404,
                },
                NoParse::UnsupportedMethod(UnsupportedMethod::HumanReadableName),
                NoPrepare::Unsupported,
                false,
            ),
            (
                LnurlError::HttpStatus {
                    hint: NameHint::None,
                    host: host.clone(),
                    status: 502,
                },
                NoParse::LnurlService,
                NoPrepare::Service,
                false,
            ),
            (
                LnurlError::Params {
                    host: host.clone(),
                    source: LnurlParamsError::NoDescription,
                },
                NoParse::LnurlRejected,
                NoPrepare::Refused,
                false,
            ),
            (
                LnurlError::RedirectRefused { host: host.clone() },
                NoParse::LnurlRejected,
                NoPrepare::Refused,
                false,
            ),
            (
                LnurlError::ServiceRefused {
                    host: host.clone(),
                    reason: "secret service reason".to_owned(),
                },
                NoParse::LnurlService,
                NoPrepare::Service,
                false,
            ),
            (
                LnurlError::Url {
                    host,
                    source: UrlError::Cleartext,
                },
                NoParse::Malformed,
                NoPrepare::Refused,
                false,
            ),
        ]);
        cases
    }

    #[test]
    fn pay_resolve_and_prepare_lnurl_errors_cover_variants_and_timeout_cooldown() {
        for (error, expected_parse, expected_prepare, expected_cooldown) in pay_lnurl_error_cases()
        {
            let (parse_err, parse_tag, parse_cd) = classify_pay_resolve_lnurl_error(&error);
            assert_eq!(parse_err, expected_parse, "{parse_tag}");
            assert_eq!(parse_cd, expected_cooldown, "{parse_tag}");
            assert!(!parse_tag.contains("secret"));

            let (prep_err, prep_tag, prep_cd) = classify_pay_prepare_lnurl_error(&error);
            assert_eq!(prep_err, expected_prepare, "{prep_tag}");
            assert_eq!(prep_cd, expected_cooldown, "{prep_tag}");
            assert!(!prep_tag.contains("secret"));
        }

        let (no_chan, tag, cd) = classify_pay_prepare_send_error(&LnurlSendError::NoUsableChannel);
        assert_eq!(no_chan, NoPrepare::NoChannel);
        assert_eq!(tag, "NoUsableChannel");
        assert!(!cd);

        let (below, tag, cd) =
            classify_pay_prepare_send_error(&LnurlSendError::SendAll(SendAllError::BelowMinimum {
                available: tender_node::Msat(1_000),
                min: tender_node::Msat(5_000),
                required_balance: Some(tender_node::Msat(55_050)),
            }));
        assert_eq!(
            below,
            NoPrepare::BelowMinimum {
                needed: Msat(55_050),
            }
        );
        assert_eq!(tag, "BelowMinimum");
        assert!(!cd);
    }

    #[test]
    fn sweep_preemption_allows_interactive_lnurl_while_timeout_blocks_it() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let target = SweepTarget::new("till@example.com".to_owned()).unwrap();
        let control = Arc::new(SweepControl::new(Some(target)));
        let mut sweep_rt = SweepRuntime::new(
            SweepInput {
                control,
                holds_sweeps: Arc::new(AtomicBool::new(false)),
                pending: Arc::default(),
            },
            Arc::new(Mutex::new(SweepSignals::default())),
        );
        let fail_stop = FailStopCell::new(Arc::default(), Arc::default());
        let handle = rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Err(LnurlSendError::NoUsableChannel)
        });
        let snap = SweepTriggerSnapshot {
            fresh_funding: true,
            funding_seq: 1,
            lagged: false,
            manual_gen: 0,
            policy_gen: 1,
            resets_retries: true,
        };
        let mut lnurl = Some(LnurlTask::SweepPrepare {
            generation: 1,
            handle,
            snap,
        });

        let t0 = Duration::from_secs(10);
        sweep_rt
            .abort_prepare(&rt, t0, &mut lnurl, &fail_stop)
            .unwrap();
        assert!(lnurl.is_none());
        assert!(sweep_rt.scheduler.in_cooldown(t0 + Duration::from_secs(1)));
        assert!(!sweep_rt.in_timeout_cooldown(t0 + Duration::from_secs(1)));

        sweep_rt.note_timeout_cooldown(t0 + Duration::from_secs(5));
        assert!(sweep_rt.in_timeout_cooldown(t0 + Duration::from_secs(10)));
    }
}
