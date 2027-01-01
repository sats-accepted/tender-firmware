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
use tender_fw_boot::sweep_loop::{
    PreparedAdmission, RECONCILE_INTERVAL, SweepControl, SweepPrepareOutcome, SweepScheduler,
    SweepSendOutcome, SweepStatus, SweepStatusReason, SweepTick, SweepTriggerSnapshot,
    decide_prepared_admission,
};
use tender_fw_ui::Msat;
use tender_node::{
    LnurlError, LnurlSendError, LnurlTarget, PayError, Payment, PaymentHash, PreparedLightningSend,
    SendAllError, SendState, Wallet, WalletEvent,
};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::node::{FailStopCell, FailStopReason, unfollow_or_fail_stop};

#[derive(Clone, Debug)]
pub struct SweepInput {
    pub control: Arc<SweepControl>,
    pub holds_sweeps: Arc<AtomicBool>,
}

/// Redacts BOLT 11 invoice and untrusted service text from `Debug` output.
pub(crate) struct RedactedPreparedSend(pub(crate) PreparedLightningSend);

impl fmt::Debug for RedactedPreparedSend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedPreparedSend(<redacted>)")
    }
}

pub(crate) enum LnurlTask {
    SweepPrepare {
        generation: u64,
        handle: JoinHandle<Result<RedactedPreparedSend, LnurlSendError>>,
        snap: SweepTriggerSnapshot,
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
            scheduler: SweepScheduler::default(),
            signals,
            unresolved: None,
        })
    }

    pub(crate) fn holds_sweeps(&self) -> bool {
        self.holds_sweeps.load(Ordering::Acquire)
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
                LnurlTask::SweepPrepare { handle, .. } => handle,
            },
            fail_stop,
        )?;
        self.scheduler
            .on_prepare_finished(now, snap, SweepPrepareOutcome::Aborted, true);
        log::info!("auto-sweep: aborted prepare");
        Ok(())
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

    /// Polls `tasks.lnurl` if holding a `SweepPrepare`, returning `Ok(Some(...))` only when policy,
    /// hold, 1,000 sat floor, and atomic admission all succeed.
    #[inline(never)]
    pub(crate) fn poll_prepare(
        &mut self,
        runtime: &Runtime,
        now: Duration,
        lnurl: &mut Option<LnurlTask>,
        waker: &Waker,
        can_send: bool,
        fail_stop: &FailStopCell,
    ) -> Result<Option<AdmittedSweep>, FailStopReason> {
        if let Some(LnurlTask::SweepPrepare { generation, .. }) = lnurl.as_ref() {
            let active_matches = self
                .control
                .active_policy()
                .is_some_and(|(active_gen, _)| active_gen == *generation);
            if !active_matches || self.holds_sweeps() {
                self.abort_prepare(runtime, now, lnurl, fail_stop)?;
                return Ok(None);
            }
        }
        let Some((task, joined)) = take_ended(
            lnurl,
            |task| match task {
                LnurlTask::SweepPrepare { handle, .. } => handle,
            },
            waker,
        ) else {
            return Ok(None);
        };
        let LnurlTask::SweepPrepare {
            generation, snap, ..
        } = task;
        Ok(self.finish_prepare(now, generation, snap, joined, can_send))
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
                self.scheduler
                    .on_prepare_finished(now, snap, SweepPrepareOutcome::Aborted, true);
                None
            }
            Ok(Err(error)) => {
                let (outcome, tag, cooldown) = classify_lnurl_send_error(&error);
                log::info!("auto-sweep: prepare refused ({tag})");
                if snap.lagged {
                    self.lagged_pending = false;
                }
                if current {
                    self.scheduler
                        .on_prepare_finished(now, snap, outcome, cooldown);
                    if let SweepPrepareOutcome::FailedPermanent(reason)
                    | SweepPrepareOutcome::FailedTransient(reason) = outcome
                    {
                        self.control
                            .record_status(generation, SweepStatus::Refused(reason));
                    }
                } else if cooldown {
                    self.scheduler.note_lnurl_cooldown(now);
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
                        false,
                    );
                    None
                }
                PreparedAdmission::Admit => {
                    if snap.lagged {
                        self.lagged_pending = false;
                    }
                    self.scheduler.on_prepare_finished(
                        now,
                        snap,
                        SweepPrepareOutcome::Ready,
                        false,
                    );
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
                            false,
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
            spendable_msat: loop_state.spendable_msat,
        };
        if let Some(snap) = self.scheduler.should_prepare(now, tick)
            && let Some((generation, target)) = active
        {
            if let Ok(parsed) = target.as_str().parse::<LnurlTarget>() {
                *lnurl = Some(spawn_prepare(runtime, wallet, generation, parsed, snap));
            } else {
                log::warn!("auto-sweep: stored target failed LNURL parse");
                self.lagged_pending = false;
                self.scheduler.on_prepare_finished(
                    now,
                    snap,
                    SweepPrepareOutcome::FailedPermanent(SweepStatusReason::AddressRejected),
                    false,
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
}
