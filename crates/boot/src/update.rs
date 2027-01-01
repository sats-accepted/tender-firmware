//! Specs 00 and 04, Failure modes and The update: main's update-stop state, request gate, stop
//! cap and join outcome.

use core::time::Duration;

use tender_fw_ui::{
    Answer, BumpAnswer, BumpReadAnswer, Elsewhere, FeeEstimate, NoActivity, NoAddress, NoBackup,
    NoBump, NoCreate, NoInvoice, NoJoin, NoParse, NoPin, NoPreflight, NoRecovery, NoSave, NoScan,
    NoSend, NoStore, PinOutcome, Request,
};

use crate::Phase;

/// How long main waits for a running node to stop for the updater before restarting directly.
pub const STOP_LIMIT: Duration = Duration::from_secs(100);

/// Main's state for a pending restart into the updater.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateStop {
    Idle,
    /// `started` is a monotonic offset taken when the node was signalled to stop.
    Stopping {
        started: Duration,
    },
}

/// What main does with a UI request arriving while the node runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Incoming {
    /// Answer with `Some(answer)` without forwarding, or drop silently on `None`.
    Refuse(Option<Answer>),
    Serve,
}

/// What main does once `boot.zero()` and `Otadata::erase()` have succeeded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Prepared {
    RestartNow,
    StopNode,
}

/// Whether the stop cap in [`STOP_LIMIT`] has elapsed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopCap {
    KeepWaiting,
    TimedOut,
}

/// How the node thread ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunEnd<H> {
    Halted(H),
    StartTimedOut,
    Stopped,
}

/// What main does after joining the node thread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AfterJoin<H> {
    Halt(H),
    Restart,
    RestartAfterHalt,
    StartTimedOut,
}

impl UpdateStop {
    /// Decides whether `request` may be served or must be refused while stopping.
    pub fn incoming(self, request: &Request) -> Incoming {
        match self {
            Self::Idle => Incoming::Serve,
            Self::Stopping { .. } => Incoming::Refuse(refuse(request)),
        }
    }

    /// Transitions to [`Self::Stopping`] only when the boot is still in [`Phase::Running`].
    pub fn on_prepared(&mut self, phase: Phase, now: Duration) -> Prepared {
        match (&mut *self, phase) {
            (state @ Self::Idle, Phase::Running) => {
                *state = Self::Stopping { started: now };
                Prepared::StopNode
            }
            (Self::Stopping { .. }, Phase::Running) => Prepared::StopNode,
            (_, Phase::Booting | Phase::Halted(_) | Phase::Setup) => Prepared::RestartNow,
        }
    }

    /// Whether [`STOP_LIMIT`] has passed since [`Self::Stopping`] began.
    pub fn check_cap(self, now: Duration) -> StopCap {
        match self {
            Self::Idle => StopCap::KeepWaiting,
            Self::Stopping { started } => {
                if now.saturating_sub(started) >= STOP_LIMIT {
                    StopCap::TimedOut
                } else {
                    StopCap::KeepWaiting
                }
            }
        }
    }

    /// Chooses whether to propagate a halt or restart after joining the node thread.
    pub fn after_join<H>(self, end: RunEnd<H>) -> AfterJoin<H> {
        match (self, end) {
            (Self::Idle, RunEnd::Halted(halt)) => AfterJoin::Halt(halt),
            (Self::Idle, RunEnd::StartTimedOut) => AfterJoin::StartTimedOut,
            (Self::Idle | Self::Stopping { .. }, RunEnd::Stopped) => AfterJoin::Restart,
            (Self::Stopping { .. }, RunEnd::Halted(_) | RunEnd::StartTimedOut) => {
                AfterJoin::RestartAfterHalt
            }
        }
    }
}

#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn refuse(request: &Request) -> Option<Answer> {
    match request {
        Request::Acknowledge(_) | Request::ConfirmSeedBackup(_) | Request::FinishOnboarding => {
            Some(Answer::Acknowledge(NoStore::Elsewhere(Elsewhere::Halted)))
        }
        Request::Activity { ticket, .. } => Some(Answer::Activity {
            page: Err(NoActivity::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::Address => Some(Answer::Address(Err(NoAddress::Elsewhere(
            Elsewhere::Halted,
        )))),
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. }
        | Request::SkipPin => Some(Answer::Saved(Err(NoSave::Elsewhere(Elsewhere::Halted)))),
        Request::BumpOnchain { ticket, .. } => Some(Answer::Bumped {
            outcome: BumpAnswer::Failed(NoBump::NotServing),
            ticket: *ticket,
        }),
        Request::CancelSweepResolve | Request::SaveTimeZone { .. } | Request::Update { .. } => None,
        Request::ConfirmRunningBackup { .. } => Some(Answer::BackupConfirmed(Err(
            NoBackup::Elsewhere(Elsewhere::Halted),
        ))),
        Request::Create(_) | Request::CreateMerchantSeed => {
            Some(Answer::Create(Err(NoCreate::Elsewhere(Elsewhere::Halted))))
        }
        Request::EstimateFee { ticket, .. } => Some(Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket: *ticket,
        }),
        Request::ForceTakeover { .. } | Request::StartFreshStore { .. } => {
            Some(Answer::Recovery(NoRecovery::Elsewhere(Elsewhere::Halted)))
        }
        Request::Import(_) => Some(Answer::Import(NoStore::Elsewhere(Elsewhere::Halted))),
        Request::Invoice { ticket, .. } => Some(Answer::Invoice {
            ticket: *ticket,
            invoice: Err(NoInvoice::Elsewhere(Elsewhere::Halted)),
        }),
        Request::Join { .. } => Some(Answer::Join(NoJoin::Elsewhere(Elsewhere::Halted))),
        Request::ParseInvoice { ticket, .. } => Some(Answer::Parsed {
            parsed: Err(NoParse::NotServing),
            ticket: *ticket,
        }),
        Request::PreflightOnchainCustom { ticket, .. } => Some(Answer::OnchainCustomPreflight {
            outcome: Err(NoPreflight::Unavailable),
            ticket: *ticket,
        }),
        Request::PreflightOnchainTiers { ticket, .. } => Some(Answer::OnchainTiersPreflight {
            outcome: Err(NoPreflight::Unavailable),
            ticket: *ticket,
        }),
        Request::PrepareBolt11SendAll { ticket, .. } | Request::PrepareLnurl { ticket, .. } => {
            Some(Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::NotServing),
                ticket: *ticket,
            })
        }
        Request::ReadBump { ticket, .. } => Some(Answer::BumpRead {
            outcome: BumpReadAnswer::Refused(NoBump::NotServing),
            ticket: *ticket,
        }),
        Request::ReadSeedForBackup { .. } => Some(Answer::SeedForBackup(Err(NoBackup::Elsewhere(
            Elsewhere::Halted,
        )))),
        Request::ReadSweep { ticket, .. } => Some(Answer::SweepState {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::RemovePin { ticket, .. } => Some(Answer::PinRemoved {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Some(Answer::SweepChanged {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::ResolveSweep { ticket, .. } => Some(Answer::SweepResolved {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::Scan { .. } => Some(Answer::Scan(Err(NoScan::Elsewhere(Elsewhere::Halted)))),
        Request::Send { ticket, .. } | Request::SendOnchain { ticket, .. } => Some(Answer::Sent {
            outcome: Err(NoSend::NotServing),
            ticket: *ticket,
        }),
        Request::SetPin { ticket, .. } => Some(Answer::PinSet {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::Setup { .. } => Some(Answer::Setup(NoJoin::Elsewhere(Elsewhere::Halted))),
        Request::SweepNow { ticket, .. } => Some(Answer::SweepTriggered {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::UnlockSetup { ticket, .. } => Some(Answer::SetupUnlocked {
            outcome: Err(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
        Request::VerifyPin { ticket, .. } => Some(Answer::PinVerified {
            outcome: PinOutcome::Refused(NoPin::Elsewhere(Elsewhere::Halted)),
            ticket: *ticket,
        }),
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU64;
    use tender_fw_seed::Entropy;

    use tender_fw_seed::words::Count;
    use tender_fw_ui::{Currency, DeviceMode, PinEpoch};
    use tender_fw_ui::{
        Msat, OnchainAmount, OnchainDuplicate, QuotedRate, SatPerKvb, Sats, ScanText, Ticket,
        Typed, TzOffset,
    };
    use tender_fw_wifi::Credentials;

    use super::*;
    use crate::HaltCause;

    fn credentials() -> Credentials {
        Credentials {
            ssid: "Larkspur".parse().expect("valid ssid"),
            password: "correct horse".parse().expect("valid password"),
        }
    }

    fn all_requests() -> Vec<Request> {
        let entropy = Entropy::Twelve([7; 16]);
        let amount = Typed::try_from(Sats(1)).expect("valid amount");
        let raw = ScanText::new("lnbcrt1test").expect("valid scan text");
        vec![
            Request::Acknowledge(entropy.clone()),
            Request::Address,
            Request::CancelSweepResolve,
            Request::ConfirmSeedBackup(entropy.clone()),
            Request::Create(Count::Twelve),
            Request::CreateMerchantSeed,
            Request::ConfirmRunningBackup {
                entropy: entropy.clone(),
                epoch: PinEpoch::default(),
            },
            Request::ReadSeedForBackup {
                epoch: PinEpoch::default(),
            },
            Request::FinishOnboarding,
            Request::ForceTakeover {
                epoch: PinEpoch::default(),
                lease_epoch: NonZeroU64::MIN,
            },
            Request::Import(entropy),
            Request::Invoice {
                ticket: Ticket(3),
                amount,
            },
            Request::Join {
                credentials: credentials(),
                epoch: PinEpoch::default(),
            },
            Request::ParseInvoice {
                epoch: PinEpoch::default(),
                raw,
                ticket: Ticket(5),
            },
            Request::ReadSweep {
                epoch: PinEpoch::default(),
                ticket: Ticket(10),
            },
            Request::RemoveSweep {
                epoch: PinEpoch::default(),
                ticket: Ticket(11),
            },
            Request::ResolveSweep {
                epoch: PinEpoch::default(),
                target: tender_fw_ui::SweepTargetText::new("shop@example.com")
                    .expect("valid target"),
                ticket: Ticket(12),
            },
            Request::SaveSweep {
                epoch: PinEpoch::default(),
                resolve_ticket: Ticket(12),
                ticket: Ticket(13),
            },
            Request::SaveTimeZone {
                offset: TzOffset::UTC,
            },
            Request::SetSweepEnabled {
                enabled: false,
                epoch: PinEpoch::default(),
                ticket: Ticket(14),
            },
            Request::SweepNow {
                epoch: PinEpoch::default(),
                ticket: Ticket(15),
            },
            Request::Scan {
                epoch: PinEpoch::default(),
            },
            Request::Send {
                consent: tender_fw_ui::SendConsent::AmountlessBolt11(Msat::from(amount)),
                epoch: PinEpoch::default(),
                max_fee: Msat(1_000),
                parse_ticket: Ticket(5),
                ticket: Ticket(9),
            },
            Request::SendOnchain {
                epoch: PinEpoch::default(),
                amount: OnchainAmount::All,
                duplicate: OnchainDuplicate::Refuse,
                fee_rate: QuotedRate {
                    below_estimate: false,
                    rate: SatPerKvb::MIN,
                },
                parse_ticket: Ticket(5),
                ticket: Ticket(9),
            },
            Request::Setup {
                epoch: PinEpoch::default(),
            },
            Request::StartFreshStore {
                epoch: PinEpoch::default(),
            },
            Request::Update {
                epoch: PinEpoch::default(),
            },
        ]
    }

    #[test]
    fn idle_serves_all_requests_and_never_times_out() {
        let state = UpdateStop::Idle;
        for request in all_requests() {
            assert_eq!(state.incoming(&request), Incoming::Serve);
        }
        assert_eq!(state.check_cap(Duration::ZERO), StopCap::KeepWaiting);
        assert_eq!(state.check_cap(STOP_LIMIT), StopCap::KeepWaiting);
        assert_eq!(
            state.check_cap(STOP_LIMIT + Duration::from_hours(1)),
            StopCap::KeepWaiting
        );
    }

    #[test]
    fn on_prepared_stops_only_when_running_and_keeps_original_start() {
        let mut state = UpdateStop::Idle;
        assert_eq!(
            state.on_prepared(Phase::Running, Duration::from_secs(12)),
            Prepared::StopNode
        );
        assert_eq!(
            state,
            UpdateStop::Stopping {
                started: Duration::from_secs(12)
            }
        );
        assert_eq!(
            state.on_prepared(Phase::Running, Duration::from_secs(50)),
            Prepared::StopNode
        );
        assert_eq!(
            state,
            UpdateStop::Stopping {
                started: Duration::from_secs(12)
            }
        );

        for phase in [
            Phase::Booting,
            Phase::Halted(HaltCause::FailStop),
            Phase::Halted(HaltCause::Other),
            Phase::Setup,
        ] {
            let mut idle = UpdateStop::Idle;
            assert_eq!(
                idle.on_prepared(phase, Duration::from_secs(12)),
                Prepared::RestartNow
            );
            assert_eq!(idle, UpdateStop::Idle);

            let mut stopping = UpdateStop::Stopping {
                started: Duration::from_secs(12),
            };
            assert_eq!(
                stopping.on_prepared(phase, Duration::from_secs(50)),
                Prepared::RestartNow
            );
        }
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one assertion per request")]
    fn stopping_refuses_every_non_update_request_and_ignores_duplicate_update() {
        let entropy = Entropy::Twelve([7; 16]);
        let amount = Typed::try_from(Sats(1)).expect("valid amount");
        let raw = ScanText::new("lnbcrt1test").expect("valid scan text");
        let state = UpdateStop::Stopping {
            started: Duration::from_secs(5),
        };
        let cases = [
            (
                Request::Acknowledge(entropy.clone()),
                Incoming::Refuse(Some(Answer::Acknowledge(NoStore::Elsewhere(
                    Elsewhere::Halted,
                )))),
            ),
            (
                Request::Address,
                Incoming::Refuse(Some(Answer::Address(Err(NoAddress::Elsewhere(
                    Elsewhere::Halted,
                ))))),
            ),
            (
                Request::Create(Count::Twelve),
                Incoming::Refuse(Some(Answer::Create(Err(NoCreate::Elsewhere(
                    Elsewhere::Halted,
                ))))),
            ),
            (
                Request::ForceTakeover {
                    epoch: PinEpoch::default(),
                    lease_epoch: NonZeroU64::MIN,
                },
                Incoming::Refuse(Some(Answer::Recovery(NoRecovery::Elsewhere(
                    Elsewhere::Halted,
                )))),
            ),
            (
                Request::Import(entropy),
                Incoming::Refuse(Some(Answer::Import(NoStore::Elsewhere(Elsewhere::Halted)))),
            ),
            (
                Request::Invoice {
                    ticket: Ticket(3),
                    amount,
                },
                Incoming::Refuse(Some(Answer::Invoice {
                    ticket: Ticket(3),
                    invoice: Err(NoInvoice::Elsewhere(Elsewhere::Halted)),
                })),
            ),
            (
                Request::Join {
                    credentials: credentials(),
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(Some(Answer::Join(NoJoin::Elsewhere(Elsewhere::Halted)))),
            ),
            (
                Request::ParseInvoice {
                    epoch: PinEpoch::default(),
                    raw,
                    ticket: Ticket(5),
                },
                Incoming::Refuse(Some(Answer::Parsed {
                    parsed: Err(NoParse::NotServing),
                    ticket: Ticket(5),
                })),
            ),
            (
                Request::SaveTimeZone {
                    offset: TzOffset::UTC,
                },
                Incoming::Refuse(None),
            ),
            (
                Request::Scan {
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(Some(Answer::Scan(Err(NoScan::Elsewhere(
                    Elsewhere::Halted,
                ))))),
            ),
            (
                Request::Send {
                    consent: tender_fw_ui::SendConsent::AmountlessBolt11(Msat::from(amount)),
                    epoch: PinEpoch::default(),
                    max_fee: Msat(1_000),
                    parse_ticket: Ticket(5),
                    ticket: Ticket(9),
                },
                Incoming::Refuse(Some(Answer::Sent {
                    outcome: Err(NoSend::NotServing),
                    ticket: Ticket(9),
                })),
            ),
            (
                Request::SendOnchain {
                    epoch: PinEpoch::default(),
                    amount: OnchainAmount::All,
                    duplicate: OnchainDuplicate::Refuse,
                    fee_rate: QuotedRate {
                        below_estimate: false,
                        rate: SatPerKvb::MIN,
                    },
                    parse_ticket: Ticket(5),
                    ticket: Ticket(9),
                },
                Incoming::Refuse(Some(Answer::Sent {
                    outcome: Err(NoSend::NotServing),
                    ticket: Ticket(9),
                })),
            ),
            (
                Request::SetCurrency {
                    currency: Currency::Eur,
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(Some(Answer::Saved(Err(NoSave::Elsewhere(
                    Elsewhere::Halted,
                ))))),
            ),
            (
                Request::SetMode {
                    mode: DeviceMode::Merchant,
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(Some(Answer::Saved(Err(NoSave::Elsewhere(
                    Elsewhere::Halted,
                ))))),
            ),
            (
                Request::Setup {
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(Some(Answer::Setup(NoJoin::Elsewhere(Elsewhere::Halted)))),
            ),
            (
                Request::StartFreshStore {
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(Some(Answer::Recovery(NoRecovery::Elsewhere(
                    Elsewhere::Halted,
                )))),
            ),
            (
                Request::Update {
                    epoch: PinEpoch::default(),
                },
                Incoming::Refuse(None),
            ),
        ];
        for (request, expected) in cases {
            assert_eq!(state.incoming(&request), expected);
        }
    }

    #[test]
    fn cap_triggers_at_stop_limit_and_saturates_backward_clocks() {
        let started = Duration::from_secs(20);
        let state = UpdateStop::Stopping { started };
        let ms = Duration::from_millis(1);
        assert_eq!(
            state.check_cap(started.saturating_sub(ms)),
            StopCap::KeepWaiting
        );
        assert_eq!(state.check_cap(Duration::ZERO), StopCap::KeepWaiting);
        assert_eq!(state.check_cap(started), StopCap::KeepWaiting);
        assert_eq!(
            state.check_cap(started + STOP_LIMIT.saturating_sub(ms)),
            StopCap::KeepWaiting
        );
        assert_eq!(state.check_cap(started + STOP_LIMIT), StopCap::TimedOut);
        assert_eq!(
            state.check_cap(started + STOP_LIMIT + ms),
            StopCap::TimedOut
        );
    }

    #[test]
    fn after_join_handles_halt_and_update_races() {
        let stopping = UpdateStop::Stopping {
            started: Duration::from_secs(1),
        };
        assert_eq!(
            UpdateStop::Idle.after_join(RunEnd::Halted("boom")),
            AfterJoin::Halt("boom")
        );
        assert_eq!(
            stopping.after_join(RunEnd::Halted("raced")),
            AfterJoin::RestartAfterHalt
        );
        assert_eq!(
            stopping.after_join(RunEnd::Stopped),
            AfterJoin::<&str>::Restart
        );
        assert_eq!(
            UpdateStop::Idle.after_join(RunEnd::Stopped),
            AfterJoin::<&str>::Restart
        );
        assert_eq!(
            UpdateStop::Idle.after_join(RunEnd::StartTimedOut),
            AfterJoin::<&str>::StartTimedOut
        );
        assert_eq!(
            stopping.after_join(RunEnd::StartTimedOut),
            AfterJoin::<&str>::RestartAfterHalt
        );
    }
}
