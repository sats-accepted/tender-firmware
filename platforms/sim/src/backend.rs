//! Specs 00, 01, 02, 03 and 07: the simulated board behind the UI, its boot and each screen's requests
//! served over the real boot, PIN, seed and Wi-Fi rules.

use std::num::NonZeroU128;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bitcoin_hashes::Hash as _;
use tender_fw_boot::Station;
use tender_fw_boot::opening::{self, Marker, Opening, Setup};
use tender_fw_boot::sweep::{
    RECORD_MAX_BYTES, SWEEP_KEY, SweepKv, SweepPersistence, SweepTarget, SweepWalletId,
};
#[cfg(feature = "live")]
use tender_fw_boot::sweep_loop::SweepPolicy;
use tender_fw_boot::sweep_loop::SweepStatus;
use tender_fw_pin::{
    FinishStep, GateCheck, GateRefusal, Iterations, MARKER, PinGate, PinPolicy, Salt, StoredPin,
    Unreadable as PinUnreadable, VerifyStep,
};
#[cfg(feature = "live")]
use tender_fw_runtime::node::{self, NodeAsk};
use tender_fw_seed::slot::{self, Create, Refusal, Store, Storing, Unowed};
use tender_fw_seed::words::Count;
use tender_fw_seed::{Backup, Entropy, Stored as Seed, Unreadable as SeedUnreadable};
use tender_fw_ui::{
    ActivityCursor, Answer, Currency, CurrencyQuote, DeviceMode, DiagnosticCode, Elsewhere,
    FeeEstimate, Filled, Halt, Msat, Network, NoActivity, NoAddress, NoBackup, NoCreate, NoInvoice,
    NoJoin, NoParse, NoPin, NoRecovery, NoSave, NoScan, NoSend, NoStore, NoSweep, NoUpdate,
    OnboardingStep, OnchainOrder, Pin, PinEpoch, PinOutcome, PinStatus, Preference, Preferences,
    RateTable, Report, Request, Sats, ScanText, SweepChanged, SweepConfig, SweepPreview,
    SweepTargetText, Ticket, Time, Typed, TzOffset, UnknownCode, Unlocked, chain,
};
#[cfg(feature = "live")]
use tender_fw_ui::{Recovery, Step};
use tender_fw_wifi::{AccessPoint, Auth, Credentials, Scan, Stored as Wifi};

#[cfg(feature = "live")]
use crate::live::LiveNode;
use crate::nvs::{NvsError, StateDir};
use crate::wallet::Wallet;

// The board's keys in its `tender` namespace.
const BALANCE_KEY: &str = "hide_bal";
const CURRENCY_KEY: &str = "currency";
const MARKER_KEY: &str = "seed_bak";
const MODE_KEY: &str = "mode";
const PIN_KEY: &str = "pin";
const PIN_MARKER_KEY: &str = "pin_on";
const QR_KEY: &str = "flip_qr";
const RESTARTS_KEY: &str = "boot_restarts";
const SEED_KEY: &str = "seed0";
#[cfg(feature = "live")]
const START_TIMEOUT_KEY: &str = "start_to";
const TZ_KEY: &str = "tz_min";
const WIFI_KEY: &str = "wifi";

/// The deferred backup's marker.
const PENDING: [u8; 1] = [1];
/// Between refreshes of the running screen's readings.
const REFRESH: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub fused: bool,
    pub network: Network,
    /// Of a PIN set from now on.
    pub iterations: Iterations,
    /// From an invoice or a send to its settlement.
    pub settle_after: Duration,
}

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    /// Since this boot.
    pub mono: Duration,
    pub wall: Time,
}

/// What the backend gives the UI.
#[derive(Debug)]
pub enum Output {
    Answer(Answer),
    BackupNeeded(bool),
    PinMandatory(bool),
    PinStatus(PinStatus),
    Preferences(Preferences),
    Rates(RateTable),
    /// Restart the board, once the reply due this pass is out.
    Reboot,
    Report(Report),
    SweepConfigured(bool),
    TimeZone(TzOffset),
}

#[derive(Debug, thiserror::Error)]
enum SeedUnread {
    #[error("reading the seed")]
    Read(#[source] NvsError),
    #[error("the stored seed does not parse")]
    Unreadable(#[source] SeedUnreadable),
}

/// Why one of the PIN's keys could not be read; never its absence.
#[derive(Debug, thiserror::Error)]
enum PinUnread {
    #[error("the PIN's marker is not the one written")]
    MarkerValue,
    #[error("reading the PIN's keys")]
    Read(#[source] NvsError),
    #[error("the stored PIN does not parse")]
    Unreadable(#[source] PinUnreadable),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MerchantStep {
    Currency,
    Pin,
    Wallet,
}

/// Which of the board's loops takes requests.
#[derive(Debug)]
enum Stage {
    Halted,
    Merchant(MerchantStep),
    Running {
        refreshed: Duration,
    },
    /// `locked` holds the seed whose words the owner PIN guards.
    SeedSetup {
        locked: Option<Entropy>,
    },
    Welcome,
    WifiSetup {
        back: bool,
        filled: Option<Filled>,
    },
}

/// The node's side of the board.
#[derive(Debug)]
pub enum Node {
    /// The real node, on its own thread.
    #[cfg(feature = "live")]
    Live(Box<LiveNode>),
    Simulated(Box<Wallet>),
}

#[cfg_attr(
    not(feature = "live"),
    expect(
        clippy::needless_pass_by_value,
        clippy::unnecessary_wraps,
        reason = "the live node takes its asks by value and answers some later"
    )
)]
impl Node {
    /// Drops what a restart loses of the node's work.
    pub(crate) fn clear_in_flight(&mut self) {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => {
                node.set_holds_sweeps(false);
                node.pending_sweep().clear_and_cancel();
                node.wake();
            }
            Self::Simulated(wallet) => wallet.clear_in_flight(),
        }
    }

    fn activity(&self, cursor: Option<ActivityCursor>, ticket: Ticket) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(NodeAsk::Activity { cursor, ticket }, |error| {
                Answer::Activity {
                    page: Err(NoActivity::Unsent(error)),
                    ticket,
                }
            }),
            Self::Simulated(wallet) => Some(Answer::Activity {
                page: wallet.activity(cursor.as_ref()),
                ticket,
            }),
        }
    }

    fn address(&self) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(NodeAsk::Address, |error| {
                Answer::Address(Err(NoAddress::Unsent(error)))
            }),
            Self::Simulated(wallet) => Some(Answer::Address(wallet.address())),
        }
    }

    fn read_bump(&self, id: tender_fw_ui::OnchainSendId, ticket: Ticket) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(NodeAsk::ReadBump { id, ticket }, |error| {
                log::warn!("forwarding bump read for ticket {}: {error}", ticket.0);
                Answer::BumpRead {
                    outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::Unsent(
                        error,
                    )),
                    ticket,
                }
            }),
            Self::Simulated(wallet) => Some(Answer::BumpRead {
                outcome: wallet.read_bump(id),
                ticket,
            }),
        }
    }

    fn bump_onchain(
        &mut self,
        id: tender_fw_ui::OnchainSendId,
        fee_rate: tender_fw_ui::SatPerKvb,
        ticket: Ticket,
        due: Duration,
    ) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::BumpOnchain {
                    fee_rate,
                    id,
                    ticket,
                },
                |error| {
                    log::warn!(
                        "forwarding onchain fee bump for ticket {}: {error}",
                        ticket.0
                    );
                    Answer::Bumped {
                        outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::Unsent(
                            error,
                        )),
                        ticket,
                    }
                },
            ),
            Self::Simulated(wallet) => {
                wallet
                    .bump_onchain(id, fee_rate, ticket, due)
                    .err()
                    .map(|error| Answer::Bumped {
                        outcome: tender_fw_ui::BumpAnswer::Failed(error),
                        ticket,
                    })
            }
        }
    }

    #[cfg_attr(
        not(feature = "live"),
        expect(
            unused_variables,
            reason = "the simulated tiered preflight ignores duplicate policy"
        )
    )]
    fn preflight_onchain_tiers(
        &self,
        amount: tender_fw_ui::OnchainAmount,
        duplicate: tender_fw_ui::OnchainDuplicate,
        parse_ticket: Ticket,
        ticket: Ticket,
    ) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::PreflightOnchainTiers {
                    amount,
                    duplicate,
                    parse_ticket,
                    ticket,
                },
                |error| {
                    log::warn!(
                        "forwarding tiered onchain preflight for ticket {}: {error}",
                        ticket.0
                    );
                    Answer::OnchainTiersPreflight {
                        outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
                        ticket,
                    }
                },
            ),
            Self::Simulated(wallet) => Some(Answer::OnchainTiersPreflight {
                outcome: wallet
                    .preflight_onchain_tiers(parse_ticket, amount)
                    .map(Box::new),
                ticket,
            }),
        }
    }

    #[cfg_attr(
        not(feature = "live"),
        expect(
            unused_variables,
            reason = "the simulated custom preflight ignores duplicate policy"
        )
    )]
    fn preflight_onchain_custom(
        &self,
        amount: tender_fw_ui::OnchainAmount,
        duplicate: tender_fw_ui::OnchainDuplicate,
        parse_ticket: Ticket,
        rate: tender_fw_ui::SatPerKvb,
        ticket: Ticket,
    ) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::PreflightOnchainCustom {
                    amount,
                    duplicate,
                    parse_ticket,
                    rate,
                    ticket,
                },
                |error| {
                    log::warn!(
                        "forwarding custom onchain preflight for ticket {}: {error}",
                        ticket.0
                    );
                    Answer::OnchainCustomPreflight {
                        outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
                        ticket,
                    }
                },
            ),
            Self::Simulated(wallet) => Some(Answer::OnchainCustomPreflight {
                outcome: wallet.preflight_onchain_custom(parse_ticket, amount, rate),
                ticket,
            }),
        }
    }

    #[cfg_attr(
        not(feature = "live"),
        expect(
            unused_variables,
            reason = "the simulated estimate takes only the parse"
        )
    )]
    fn estimate(
        &self,
        target: tender_fw_ui::EstimateTarget,
        max_fee: Msat,
        parse_ticket: Ticket,
        ticket: Ticket,
    ) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::EstimateFee {
                    max_fee,
                    parse_ticket,
                    target,
                    ticket,
                },
                |error| {
                    log::warn!(
                        "forwarding the fee estimate for ticket {}: {error}",
                        ticket.0
                    );
                    Answer::EstimatedFee {
                        estimate: FeeEstimate::Unavailable,
                        ticket,
                    }
                },
            ),
            Self::Simulated(wallet) => Some(Answer::EstimatedFee {
                estimate: wallet.estimate(parse_ticket),
                ticket,
            }),
        }
    }

    #[cfg_attr(
        not(feature = "live"),
        expect(
            unused_variables,
            reason = "the simulated wallet refuses BOLT 11 send-all preparation"
        )
    )]
    fn prepare_bolt11_send_all(&self, parse_ticket: Ticket, ticket: Ticket) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::PrepareBolt11SendAll {
                    parse_ticket,
                    ticket,
                },
                |error| {
                    log::warn!(
                        "forwarding bolt11 send-all prepare for ticket {}: {error}",
                        ticket.0
                    );
                    Answer::LightningPrepared {
                        outcome: Err(tender_fw_ui::NoPrepare::Unsent(error)),
                        ticket,
                    }
                },
            ),
            Self::Simulated(_) => Some(Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::NotServing),
                ticket,
            }),
        }
    }

    #[cfg_attr(
        not(feature = "live"),
        expect(
            unused_variables,
            reason = "the simulated wallet refuses LNURL send preparation"
        )
    )]
    fn prepare_lnurl(
        &self,
        amount: tender_fw_ui::LightningSendAmount,
        parse_ticket: Ticket,
        ticket: Ticket,
    ) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::PrepareLnurl {
                    amount,
                    parse_ticket,
                    ticket,
                },
                |error| {
                    log::warn!("forwarding lnurl prepare for ticket {}: {error}", ticket.0);
                    Answer::LightningPrepared {
                        outcome: Err(tender_fw_ui::NoPrepare::Unsent(error)),
                        ticket,
                    }
                },
            ),
            Self::Simulated(_) => Some(Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::NotServing),
                ticket,
            }),
        }
    }

    fn invoice(
        &mut self,
        ticket: Ticket,
        amount: Typed,
        due: Duration,
        now: Time,
    ) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(NodeAsk::Invoice { ticket, amount }, |error| {
                Answer::Invoice {
                    ticket,
                    invoice: Err(NoInvoice::Unsent(error)),
                }
            }),
            Self::Simulated(wallet) => Some(Answer::Invoice {
                ticket,
                invoice: wallet.invoice(ticket, amount, due, now),
            }),
        }
    }

    fn parse(&mut self, ticket: Ticket, raw: ScanText, now: Time) -> Option<Answer> {
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(NodeAsk::ParseInvoice { raw, ticket }, |error| {
                Answer::Parsed {
                    parsed: Err(NoParse::Unsent(error)),
                    ticket,
                }
            }),
            Self::Simulated(wallet) => Some(Answer::Parsed {
                parsed: wallet.parse(ticket, &raw, now),
                ticket,
            }),
        }
    }

    fn send(
        &mut self,
        consent: tender_fw_ui::SendConsent,
        max_fee: Msat,
        parse_ticket: Ticket,
        ticket: Ticket,
        due: Duration,
    ) -> Option<Answer> {
        let refused = |refused| Answer::Sent {
            outcome: Err(refused),
            ticket,
        };
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::Send {
                    consent,
                    max_fee,
                    parse_ticket,
                    ticket,
                },
                |error| refused(NoSend::Unsent(error)),
            ),
            Self::Simulated(wallet) => wallet
                .send(parse_ticket, ticket, consent, max_fee, due)
                .err()
                .map(refused),
        }
    }

    fn send_onchain(
        &mut self,
        order: OnchainOrder,
        parse_ticket: Ticket,
        ticket: Ticket,
        due: Duration,
    ) -> Option<Answer> {
        let refused = |refused| Answer::Sent {
            outcome: Err(refused),
            ticket,
        };
        match self {
            #[cfg(feature = "live")]
            Self::Live(node) => node.ask(
                NodeAsk::SendOnchain {
                    order,
                    parse_ticket,
                    ticket,
                },
                |error| refused(NoSend::Unsent(error)),
            ),
            Self::Simulated(wallet) => wallet
                .send_onchain(parse_ticket, ticket, order.amount, order.fee_rate.rate, due)
                .err()
                .map(refused),
        }
    }
}

struct SimSweepKv<'a>(&'a StateDir);

impl SweepKv for SimSweepKv<'_> {
    type Error = NvsError;

    fn read_sweep(
        &self,
        buf: &mut [u8; RECORD_MAX_BYTES],
    ) -> Result<Option<Result<usize, usize>>, Self::Error> {
        let Some(bytes) = self.0.read(SWEEP_KEY)? else {
            return Ok(None);
        };
        let Some(dst) = buf.get_mut(..bytes.len()) else {
            return Ok(Some(Err(bytes.len())));
        };
        dst.copy_from_slice(&bytes);
        Ok(Some(Ok(bytes.len())))
    }

    fn write_sweep(&self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.0.write(SWEEP_KEY, bytes)
    }

    fn erase_sweep(&self) -> Result<(), Self::Error> {
        self.0.remove(SWEEP_KEY)
    }
}

struct SimPendingSweep {
    epoch: PinEpoch,
    policy_gen: u64,
    resolve_ticket: Ticket,
    target: SweepTarget,
}

impl std::fmt::Debug for SimPendingSweep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimPendingSweep")
            .field("resolve_ticket", &self.resolve_ticket)
            .field("policy_gen", &self.policy_gen)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct Backend {
    state: Arc<StateDir>,
    options: Options,
    node: Node,
    gate: PinGate,
    pending_pin: Option<(StoredPin, PinEpoch)>,
    stage: Stage,
    sweep: SweepPersistence,
    sim_pending_sweep: Option<SimPendingSweep>,
    sim_sweep_gen: u64,
}

fn warned<T, E: std::error::Error + 'static>(read: Result<T, E>) -> Option<T> {
    read.inspect_err(|error| log::warn!("{}", chain(error)))
        .ok()
}

fn read_pin(state: &StateDir) -> Result<Option<StoredPin>, PinUnread> {
    state
        .read(PIN_KEY)
        .map_err(PinUnread::Read)?
        .map(|bytes| StoredPin::try_from(bytes.as_slice()))
        .transpose()
        .map_err(PinUnread::Unreadable)
}

fn read_pin_marker(state: &StateDir) -> Result<bool, PinUnread> {
    match state.read(PIN_MARKER_KEY).map_err(PinUnread::Read)? {
        None => Ok(false),
        Some(value) if value == MARKER => Ok(true),
        Some(_) => Err(PinUnread::MarkerValue),
    }
}

fn read_gate(
    state: &StateDir,
    seed_entropy: Option<&[u8]>,
    now: Duration,
    policy: PinPolicy,
) -> PinGate {
    let pin = read_pin(state);
    let marker = read_pin_marker(state);
    [pin.as_ref().err(), marker.as_ref().err()]
        .into_iter()
        .flatten()
        .for_each(|error| log::warn!("{}", chain(error)));
    let gate = PinGate::from_nvs_with_policy(policy, &pin, &marker, seed_entropy, now);
    let state = match gate.status(now) {
        PinStatus::Damaged => "damaged",
        PinStatus::Set { .. } => "set",
        PinStatus::Unknown => "unknown",
        PinStatus::Unset => "unset",
    };
    log::info!("owner PIN: {state}");
    gate
}

/// The unlock `request` was made under, if it carries one.
const fn epoch(request: &Request) -> Option<PinEpoch> {
    match request {
        Request::Acknowledge(_)
        | Request::Activity { .. }
        | Request::Address
        | Request::BackToCurrency
        | Request::BackToWelcome
        | Request::CancelSweepResolve
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::ConfirmSeedBackup(_)
        | Request::Create(_)
        | Request::CreateMerchantSeed
        | Request::FinishOnboarding
        | Request::Import(_)
        | Request::Invoice { .. }
        | Request::ReadBump { .. }
        | Request::SaveTimeZone { .. }
        | Request::SkipPin => None,
        Request::BumpOnchain { epoch, .. }
        | Request::ConfirmRunningBackup { epoch, .. }
        | Request::EstimateFee { epoch, .. }
        | Request::ForceTakeover { epoch, .. }
        | Request::Join { epoch, .. }
        | Request::ParseInvoice { epoch, .. }
        | Request::PreflightOnchainCustom { epoch, .. }
        | Request::PreflightOnchainTiers { epoch, .. }
        | Request::PrepareBolt11SendAll { epoch, .. }
        | Request::PrepareLnurl { epoch, .. }
        | Request::ReadSeedForBackup { epoch }
        | Request::ReadSweep { epoch, .. }
        | Request::RemovePin { epoch, .. }
        | Request::RemoveSweep { epoch, .. }
        | Request::ResolveSweep { epoch, .. }
        | Request::SaveSweep { epoch, .. }
        | Request::Scan { epoch }
        | Request::Send { epoch, .. }
        | Request::SendOnchain { epoch, .. }
        | Request::SetBalanceDisplay { epoch, .. }
        | Request::SetCurrency { epoch, .. }
        | Request::SetMode { epoch, .. }
        | Request::SetPin { epoch, .. }
        | Request::SetQrOrientation { epoch, .. }
        | Request::SetSweepEnabled { epoch, .. }
        | Request::Setup { epoch }
        | Request::StartFreshStore { epoch }
        | Request::SweepNow { epoch, .. }
        | Request::UnlockSetup { epoch, .. }
        | Request::Update { epoch }
        | Request::VerifyPin { epoch, .. } => Some(*epoch),
    }
}

const fn no_join(refusal: GateRefusal) -> NoJoin {
    match refusal {
        GateRefusal::Damaged => NoJoin::PinDamaged,
        GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoJoin::Locked,
    }
}

const fn no_pin(refusal: GateRefusal) -> NoPin {
    match refusal {
        GateRefusal::Damaged => NoPin::Damaged,
        GateRefusal::Locked | GateRefusal::Unset => NoPin::Locked,
        GateRefusal::Mandatory => NoPin::Mandatory,
    }
}

const fn no_backup(refusal: GateRefusal) -> NoBackup {
    match refusal {
        GateRefusal::Damaged => NoBackup::PinDamaged,
        GateRefusal::Locked | GateRefusal::Mandatory => NoBackup::Locked,
        GateRefusal::Unset => NoBackup::PinUnset,
    }
}

const fn no_sweep(refusal: GateRefusal) -> NoSweep {
    match refusal {
        GateRefusal::Damaged => NoSweep::PinDamaged,
        GateRefusal::Locked | GateRefusal::Mandatory => NoSweep::Locked,
        GateRefusal::Unset => NoSweep::PinUnset,
    }
}

/// The answer to `request` if the gate keeps it from a node or from Wi-Fi setup.
#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn refusal(gate: &PinGate, request: &Request) -> Option<Answer> {
    let check = match request {
        Request::ConfirmRunningBackup { .. }
        | Request::ReadSeedForBackup { .. }
        | Request::ResolveSweep { .. }
        | Request::SaveSweep { .. }
        | Request::SetSweepEnabled { enabled: true, .. }
        | Request::SweepNow { .. } => GateCheck::RequirePin,
        _ => GateCheck::RunningAction,
    };
    let refused = gate.check_gated(check, epoch(request)?).err()?;
    match request {
        Request::Acknowledge(_)
        | Request::Activity { .. }
        | Request::Address
        | Request::BackToCurrency
        | Request::BackToWelcome
        | Request::CancelSweepResolve
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::ConfirmSeedBackup(_)
        | Request::Create(_)
        | Request::CreateMerchantSeed
        | Request::FinishOnboarding
        | Request::ForceTakeover { .. }
        | Request::Import(_)
        | Request::Invoice { .. }
        | Request::ReadBump { .. }
        | Request::RemovePin { .. }
        | Request::SaveTimeZone { .. }
        | Request::SetPin { .. }
        | Request::SkipPin
        | Request::StartFreshStore { .. }
        | Request::VerifyPin { .. } => None,
        Request::BumpOnchain { ticket, .. } => Some(Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Failed(match refused {
                GateRefusal::Damaged => tender_fw_ui::NoBump::PinDamaged,
                GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => {
                    tender_fw_ui::NoBump::Locked
                }
            }),
            ticket: *ticket,
        }),
        Request::ConfirmRunningBackup { .. } => {
            Some(Answer::BackupConfirmed(Err(no_backup(refused))))
        }
        Request::EstimateFee { ticket, .. } => Some(Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket: *ticket,
        }),
        Request::Join { .. } => Some(Answer::Join(no_join(refused))),
        Request::ParseInvoice { ticket, .. } => Some(Answer::Parsed {
            parsed: Err(match refused {
                GateRefusal::Damaged => NoParse::PinDamaged,
                GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => {
                    NoParse::Locked
                }
            }),
            ticket: *ticket,
        }),
        Request::PreflightOnchainCustom { ticket, .. } => Some(Answer::OnchainCustomPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        }),
        Request::PreflightOnchainTiers { ticket, .. } => Some(Answer::OnchainTiersPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        }),
        Request::PrepareBolt11SendAll { ticket, .. } | Request::PrepareLnurl { ticket, .. } => {
            Some(Answer::LightningPrepared {
                outcome: Err(match refused {
                    GateRefusal::Damaged => tender_fw_ui::NoPrepare::PinDamaged,
                    GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => {
                        tender_fw_ui::NoPrepare::Locked
                    }
                }),
                ticket: *ticket,
            })
        }
        Request::ReadSeedForBackup { .. } => Some(Answer::SeedForBackup(Err(no_backup(refused)))),
        Request::ReadSweep { ticket, .. } => Some(Answer::SweepState {
            outcome: Err(no_sweep(refused)),
            ticket: *ticket,
        }),
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Some(Answer::SweepChanged {
            outcome: Err(no_sweep(refused)),
            ticket: *ticket,
        }),
        Request::ResolveSweep { ticket, .. } => Some(Answer::SweepResolved {
            outcome: Err(no_sweep(refused)),
            ticket: *ticket,
        }),
        Request::Scan { .. } => Some(Answer::Scan(Err(match refused {
            GateRefusal::Damaged => NoScan::PinDamaged,
            GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoScan::Locked,
        }))),
        Request::Send { ticket, .. } | Request::SendOnchain { ticket, .. } => Some(Answer::Sent {
            outcome: Err(match refused {
                GateRefusal::Damaged => NoSend::PinDamaged,
                GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoSend::Locked,
            }),
            ticket: *ticket,
        }),
        Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. } => Some(Answer::Saved(Err(match refused {
            GateRefusal::Damaged => NoSave::PinDamaged,
            GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoSave::Locked,
        }))),
        Request::Setup { .. } => Some(Answer::Setup(no_join(refused))),
        Request::SweepNow { ticket, .. } => Some(Answer::SweepTriggered {
            outcome: Err(no_sweep(refused)),
            ticket: *ticket,
        }),
        Request::UnlockSetup { ticket, .. } => Some(Answer::SetupUnlocked {
            outcome: Err(no_pin(refused)),
            ticket: *ticket,
        }),
        Request::Update { .. } => Some(Answer::Update(match refused {
            GateRefusal::Damaged => NoUpdate::PinDamaged,
            GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoUpdate::Locked,
        })),
    }
}

/// The answer to a request the current loop does not take; `None` for one that takes no answer.
#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn elsewhere(request: &Request, here: Elsewhere) -> Option<Answer> {
    Some(match request {
        Request::Acknowledge(_) | Request::ConfirmSeedBackup(_) | Request::FinishOnboarding => {
            Answer::Acknowledge(NoStore::Elsewhere(here))
        }
        Request::Activity { ticket, .. } => Answer::Activity {
            page: Err(NoActivity::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::Address => Answer::Address(Err(NoAddress::Elsewhere(here))),
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. }
        | Request::SkipPin => Answer::Saved(Err(NoSave::Elsewhere(here))),
        Request::BumpOnchain { ticket, .. } => Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::NotServing),
            ticket: *ticket,
        },
        Request::CancelSweepResolve | Request::SaveTimeZone { .. } => return None,
        Request::ConfirmRunningBackup { .. } => {
            Answer::BackupConfirmed(Err(NoBackup::Elsewhere(here)))
        }
        Request::Create(_) | Request::CreateMerchantSeed => {
            Answer::Create(Err(NoCreate::Elsewhere(here)))
        }
        Request::EstimateFee { ticket, .. } => Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket: *ticket,
        },
        Request::ForceTakeover { .. } | Request::StartFreshStore { .. } => {
            Answer::Recovery(NoRecovery::Elsewhere(here))
        }
        Request::Import(_) => Answer::Import(NoStore::Elsewhere(here)),
        Request::Invoice { ticket, .. } => Answer::Invoice {
            ticket: *ticket,
            invoice: Err(NoInvoice::Elsewhere(here)),
        },
        Request::Join { .. } => Answer::Join(NoJoin::Elsewhere(here)),
        Request::ParseInvoice { ticket, .. } => Answer::Parsed {
            parsed: Err(NoParse::NotServing),
            ticket: *ticket,
        },
        Request::PreflightOnchainCustom { ticket, .. } => Answer::OnchainCustomPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        },
        Request::PreflightOnchainTiers { ticket, .. } => Answer::OnchainTiersPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        },
        Request::PrepareBolt11SendAll { ticket, .. } | Request::PrepareLnurl { ticket, .. } => {
            Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::NotServing),
                ticket: *ticket,
            }
        }
        Request::ReadBump { ticket, .. } => Answer::BumpRead {
            outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotServing),
            ticket: *ticket,
        },
        Request::ReadSeedForBackup { .. } => Answer::SeedForBackup(Err(NoBackup::Elsewhere(here))),
        Request::ReadSweep { ticket, .. } => Answer::SweepState {
            outcome: Err(NoSweep::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::RemovePin { ticket, .. } => Answer::PinRemoved {
            outcome: Err(NoPin::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Answer::SweepChanged {
            outcome: Err(NoSweep::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::ResolveSweep { ticket, .. } => Answer::SweepResolved {
            outcome: Err(NoSweep::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::Scan { .. } => Answer::Scan(Err(NoScan::Elsewhere(here))),
        Request::Send { ticket, .. } | Request::SendOnchain { ticket, .. } => Answer::Sent {
            outcome: Err(NoSend::NotServing),
            ticket: *ticket,
        },
        Request::SetPin { ticket, .. } => Answer::PinSet {
            outcome: Err(NoPin::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::Setup { .. } => Answer::Setup(NoJoin::Elsewhere(here)),
        Request::SweepNow { ticket, .. } => Answer::SweepTriggered {
            outcome: Err(NoSweep::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::UnlockSetup { ticket, .. } => Answer::SetupUnlocked {
            outcome: Err(NoPin::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::Update { .. } => Answer::Update(NoUpdate::Elsewhere(here)),
        Request::VerifyPin { ticket, .. } => Answer::PinVerified {
            outcome: PinOutcome::Refused(NoPin::Elsewhere(here)),
            ticket: *ticket,
        },
    })
}

fn no_updater() -> Answer {
    Answer::Update(NoUpdate::Erase {
        reason: "the simulator has no updater".to_owned(),
    })
}

/// The access points every simulated scan finds.
fn access_points() -> Scan {
    let found: Vec<_> = [
        ("Cafe Guest", Auth::Wpa2, -48),
        ("Back Office", Auth::Wpa2Wpa3, -61),
        ("Open Hotspot", Auth::Open, -70),
    ]
    .into_iter()
    .filter_map(|(ssid, auth, rssi)| {
        Some(AccessPoint {
            auth,
            rssi,
            ssid: ssid.parse().ok()?,
        })
    })
    .collect();
    let count = found.len();
    log::info!("scan found {count} access points, kept {count}");
    Scan::kept(found)
}

/// Made-up prices of a bitcoin, in each currency's minor unit.
fn rates(quoted_at: Time) -> RateTable {
    [
        (Currency::Aud, 7_455_527),
        (Currency::Cad, 6_600_000),
        (Currency::Eur, 4_150_000),
        (Currency::Gbp, 3_600_000),
        (Currency::Jpy, 7_200_000),
        (Currency::Krw, 67_500_000),
        (Currency::Usd, 4_824_647),
    ]
    .into_iter()
    .filter_map(|(currency, rate)| Some((currency, NonZeroU128::new(rate)?)))
    .fold(RateTable::default(), |table, (currency, rate)| {
        table.with(currency, CurrencyQuote { rate, quoted_at })
    })
}

fn random<const N: usize>() -> Result<[u8; N], getrandom::Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)?;
    Ok(bytes)
}

fn unsaved(error: &NvsError) -> NoSave {
    NoSave::Write {
        reason: chain(error),
    }
}

fn unstored(error: &NvsError) -> NoStore {
    NoStore::Write {
        reason: chain(error),
    }
}

fn uncreated(error: &NvsError) -> NoCreate {
    NoCreate::Write {
        reason: chain(error),
    }
}

impl Backend {
    /// Boots as the board does, from what the state directory holds, the `node` carried over from
    /// the boot before, or a new simulated one.
    pub fn boot(
        state: Arc<StateDir>,
        options: Options,
        node: Option<Node>,
        clock: Clock,
    ) -> (Self, Vec<Output>) {
        let seed_entropy = state
            .read(SEED_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| Seed::try_from(bytes.as_slice()).ok());
        let policy = if options.fused {
            PinPolicy::MandatoryBound
        } else {
            PinPolicy::Optional
        };
        let gate = read_gate(
            &state,
            seed_entropy.as_ref().map(|seed| seed.entropy.reveal()),
            clock.mono,
            policy,
        );
        let (sweep, sweep_err) = SweepPersistence::load_and_repair(
            &SimSweepKv(&state),
            None,
            matches!(gate.status(clock.mono), PinStatus::Set { .. }),
            warned(state.read(MODE_KEY))
                .flatten()
                .and_then(|bytes| match bytes.as_slice() {
                    [code] => DeviceMode::try_from(*code).ok(),
                    _ => None,
                })
                == Some(DeviceMode::Merchant),
        );
        if let Some(error) = sweep_err {
            log::warn!("auto-sweep: {}", chain(&error));
        }
        let mut backend = Self {
            node: node.unwrap_or_else(|| {
                Node::Simulated(Box::new(Wallet::new(options.network, clock.wall)))
            }),
            state,
            options,
            gate,
            pending_pin: None,
            stage: Stage::Halted,
            sweep,
            sim_pending_sweep: None,
            sim_sweep_gen: 0,
        };
        let mut out = vec![
            Output::Preferences(backend.preferences()),
            Output::TimeZone(backend.time_zone()),
            Output::PinMandatory(options.fused),
            Output::PinStatus(backend.gate.status(clock.mono)),
            Output::SweepConfigured(backend.sweep.is_configured()),
        ];
        // A live node is shown no made-up price.
        if matches!(backend.node, Node::Simulated(_)) {
            out.push(Output::Rates(rates(clock.wall)));
        }
        backend.open(clock, &mut out);
        (backend, out)
    }

    /// Whether the node behind the screens is the real one.
    pub(crate) const fn is_live(&self) -> bool {
        !matches!(self.node, Node::Simulated(_))
    }

    pub(crate) fn set_holds_sweeps(&self, held: bool) {
        #[cfg(feature = "live")]
        if let Node::Live(node) = &self.node {
            node.set_holds_sweeps(held);
        }
        #[cfg(not(feature = "live"))]
        let _ = held;
    }

    /// The node's side of the board, which outlives a restart.
    pub fn into_node(self) -> Node {
        self.node
    }

    pub fn request(&mut self, request: Request, clock: Clock) -> Vec<Output> {
        if let Some(epoch) = epoch(&request) {
            self.gate.lock(epoch);
        }
        let mut out = Vec::new();
        match &self.stage {
            Stage::Halted => self.halted(request, clock, &mut out),
            Stage::Merchant(MerchantStep::Currency) => {
                self.currency_step(&request, clock, &mut out);
            }
            Stage::Merchant(MerchantStep::Pin) => self.pin_step(request, clock, &mut out),
            Stage::Merchant(MerchantStep::Wallet) => self.wallet_step(request, clock, &mut out),
            Stage::Running { .. } => self.running(request, clock, &mut out),
            Stage::SeedSetup { .. } => self.seed_step(request, clock, &mut out),
            Stage::Welcome => self.welcome_step(&request, clock, &mut out),
            Stage::WifiSetup { .. } => self.wifi_step(request, clock, &mut out),
        }
        out
    }

    /// What has happened by `clock` with no request.
    #[cfg_attr(
        not(feature = "live"),
        expect(
            clippy::infallible_destructuring_match,
            reason = "the live node is the other arm"
        )
    )]
    pub fn poll(&mut self, clock: Clock) -> Vec<Output> {
        let wallet = match &mut self.node {
            #[cfg(feature = "live")]
            Node::Live(_) => return self.heard(),
            Node::Simulated(wallet) => wallet,
        };
        let Stage::Running { refreshed } = &mut self.stage else {
            return Vec::new();
        };
        let mut out: Vec<Output> = wallet
            .settle(clock.mono, clock.wall)
            .into_iter()
            .map(Output::Answer)
            .collect();
        if !out.is_empty() || clock.mono.saturating_sub(*refreshed) >= REFRESH {
            *refreshed = clock.mono;
            out.push(Output::Report(Report::Running(wallet.readings(clock.wall))));
        }
        out
    }

    /// What the live node has published, its halt ending the running screens.
    #[cfg(feature = "live")]
    fn heard(&mut self) -> Vec<Output> {
        let Node::Live(node) = &mut self.node else {
            return Vec::new();
        };
        let (report, answers) = node.published();
        if let Some(Report::Halted { on, .. }) = &report {
            node.halted_on = Some(*on);
            self.stage = Stage::Halted;
        }
        let timed_out = node.take_timed_out();
        if timed_out && !matches!(self.stage, Stage::Halted) {
            if node.is_fail_stopped() {
                let mut out = Vec::new();
                self.halt(
                    DiagnosticCode::HaltFailStop,
                    "the node fail-stopped after a start timeout".to_owned(),
                    Halt::Other,
                    &mut out,
                );
                return out;
            }
            if let Err(error) = self.state.write(START_TIMEOUT_KEY, &PENDING) {
                log::warn!("recording {START_TIMEOUT_KEY:?}: {}", chain(&error));
                let mut out = Vec::new();
                self.halt(
                    DiagnosticCode::HaltStartTimeout,
                    node::start_timeout_message(),
                    Halt::Other,
                    &mut out,
                );
                return out;
            }
            log::warn!("node start timed out; restarting to halt cleanly");
            return vec![Output::Reboot];
        }
        report
            .map(Output::Report)
            .into_iter()
            .chain(answers.into_iter().map(Output::Answer))
            .collect()
    }

    #[cfg(feature = "live")]
    fn take_start_timeout(&self) -> bool {
        match self.state.read(START_TIMEOUT_KEY) {
            Ok(Some(_)) => {
                warned(self.state.remove(START_TIMEOUT_KEY));
                true
            }
            Ok(None) => false,
            Err(error) => {
                log::warn!("reading {START_TIMEOUT_KEY:?}: {}", chain(&error));
                false
            }
        }
    }

    fn halt(&mut self, code: DiagnosticCode, error: String, on: Halt, out: &mut Vec<Output>) {
        log::error!("halted: {error}");
        self.stage = Stage::Halted;
        #[cfg(feature = "live")]
        if let Node::Live(node) = &mut self.node {
            node.halted_on = Some(on);
        }
        out.push(Output::Report(Report::Halted { code, error, on }));
    }

    fn open(&mut self, clock: Clock, out: &mut Vec<Output>) {
        let seed = match self.seed() {
            Ok(seed) => seed,
            Err(error) => {
                return self.halt(DiagnosticCode::HaltSeed, chain(&error), Halt::Seed, out);
            }
        };
        out.push(Output::BackupNeeded(slot::owed(seed.as_ref()).is_ok()));
        #[cfg(feature = "live")]
        let start_timed_out = self.take_start_timeout();
        match opening::opening(seed, self.marker(), self.gate.status(clock.mono)) {
            Opening::Node {
                entropy,
                stale_marker,
            } => {
                if stale_marker {
                    warned(self.state.remove(MARKER_KEY));
                }
                #[cfg(feature = "live")]
                if start_timed_out && matches!(self.node, Node::Live(_)) {
                    return self.halt(
                        DiagnosticCode::HaltStartTimeout,
                        node::start_timeout_message(),
                        Halt::Other,
                        out,
                    );
                }
                let wallet_id = match &self.node {
                    #[cfg(feature = "live")]
                    Node::Live(node) => match node.wallet_id(&entropy) {
                        Ok(id) => id,
                        Err(error) => {
                            return self.halt(
                                DiagnosticCode::HaltSeed,
                                chain(&error),
                                Halt::Seed,
                                out,
                            );
                        }
                    },
                    Node::Simulated(_) => SweepWalletId(
                        bitcoin_hashes::sha256::Hash::hash(entropy.reveal()).to_byte_array(),
                    ),
                };
                let pin_set = matches!(self.gate.status(clock.mono), PinStatus::Set { .. });
                let merchant_mode = self.preferences().mode == DeviceMode::Merchant;
                if let Some(error) = self.sweep.bind_wallet(
                    &SimSweepKv(&self.state),
                    wallet_id,
                    pin_set,
                    merchant_mode,
                ) {
                    log::warn!("auto-sweep: {}", chain(&error));
                }
                out.push(Output::SweepConfigured(self.sweep.is_configured()));
                self.join(&entropy, clock, out);
            }
            Opening::Setup(Setup::Backup(entropy)) => {
                self.seed_setup(out, Some(entropy));
            }
            Opening::Setup(Setup::Locked(entropy)) => {
                self.stage = Stage::SeedSetup {
                    locked: Some(entropy),
                };
                out.push(Output::Report(Report::SeedLocked));
            }
            Opening::Setup(Setup::Onboard) => {
                log::info!("seed: none in NVS, opening seed setup");
                match self.choice(MODE_KEY) {
                    None => self.welcome(out),
                    Some(mode) => self.chosen(mode, clock, out),
                }
            }
            Opening::Withheld => self.halt(
                DiagnosticCode::HaltPinDamaged,
                "not showing the seed's words: the owner PIN's storage is damaged".to_owned(),
                Halt::Seed,
                out,
            ),
        }
    }

    fn welcome(&mut self, out: &mut Vec<Output>) {
        self.stage = Stage::Welcome;
        out.push(Output::Report(Report::Welcome));
    }

    fn chosen(&mut self, mode: DeviceMode, clock: Clock, out: &mut Vec<Output>) {
        match mode {
            DeviceMode::Merchant => self.onboard(clock, out),
            DeviceMode::Personal if self.options.fused && self.pending_pin.is_none() => {
                self.merchant_screen(MerchantStep::Pin, out);
            }
            DeviceMode::Personal => self.seed_setup(out, None),
        }
    }

    fn seed_setup(&mut self, out: &mut Vec<Output>, backup: Option<Entropy>) {
        self.stage = Stage::SeedSetup { locked: None };
        out.push(Output::Report(Report::Seed { backup }));
    }

    /// Joins with the stored credentials, which every simulated network takes, or opens setup.
    fn join(&mut self, entropy: &Entropy, clock: Clock, out: &mut Vec<Output>) {
        let stored = match self.wifi() {
            Ok(stored) => stored,
            Err(error) => {
                return self.halt(DiagnosticCode::HaltWifi, chain(&error), Halt::Other, out);
            }
        };
        match Station::from(stored.as_ref()) {
            Station::Join(joining) => {
                self.join_stored(joining);
                self.start(entropy, clock, out);
            }
            Station::Setup(asked) => self.wifi_setup(false, asked, clock, out),
        }
    }

    #[cfg_attr(
        not(feature = "live"),
        expect(unused_variables, reason = "the simulated node takes no seed")
    )]
    fn start(&mut self, entropy: &Entropy, clock: Clock, out: &mut Vec<Output>) {
        let pin_set = matches!(self.gate.status(clock.mono), PinStatus::Set { .. });
        let merchant_mode = self.preferences().mode == DeviceMode::Merchant;
        let initial_sweep = self.sweep.active_target(pin_set, merchant_mode).cloned();
        self.stage = Stage::Running {
            refreshed: clock.mono,
        };
        match &mut self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => {
                out.push(Output::Report(Report::Starting(Step::Node)));
                if let Err(error) = node.start(&self.state, entropy, initial_sweep) {
                    let on = error.halted_on();
                    self.halt(error.diagnostic_code(), chain(&error), on, out);
                }
            }
            Node::Simulated(wallet) => {
                let _ = initial_sweep;
                out.push(Output::Report(Report::Running(wallet.readings(clock.wall))));
            }
        }
    }

    fn onboard(&mut self, clock: Clock, out: &mut Vec<Output>) {
        let stored = match self.wifi() {
            Ok(stored) => stored,
            Err(error) => {
                return self.halt(DiagnosticCode::HaltWifi, chain(&error), Halt::Other, out);
            }
        };
        match Station::from(stored.as_ref()) {
            Station::Join(joining) => {
                self.join_stored(joining);
                self.merchant(false, clock, out);
            }
            Station::Setup(asked) => self.wifi_setup(true, asked, clock, out),
        }
    }

    /// The first of onboarding's screens NVS does not answer, or the currency's when `revisiting`.
    fn merchant(&mut self, revisiting: bool, clock: Clock, out: &mut Vec<Output>) {
        if revisiting || self.choice::<Currency>(CURRENCY_KEY).is_none() {
            self.merchant_screen(MerchantStep::Currency, out);
        } else {
            self.after_currency(clock, out);
        }
    }

    fn after_currency(&mut self, clock: Clock, out: &mut Vec<Output>) {
        match self.gate.status(clock.mono) {
            PinStatus::Damaged => self.halt(
                DiagnosticCode::HaltPinDamaged,
                "onboarding cannot go on: the owner PIN's storage is damaged".to_owned(),
                Halt::Other,
                out,
            ),
            PinStatus::Set { .. } => self.merchant_screen(MerchantStep::Wallet, out),
            PinStatus::Unknown | PinStatus::Unset => {
                self.merchant_screen(MerchantStep::Pin, out);
            }
        }
    }

    fn merchant_screen(&mut self, step: MerchantStep, out: &mut Vec<Output>) {
        self.stage = Stage::Merchant(step);
        out.push(Output::Report(Report::Onboarding(match step {
            MerchantStep::Currency => OnboardingStep::Currency,
            MerchantStep::Pin => OnboardingStep::Pin,
            MerchantStep::Wallet => OnboardingStep::Wallet,
        })));
    }

    fn wifi_setup(
        &mut self,
        back: bool,
        asked: Option<&Credentials>,
        clock: Clock,
        out: &mut Vec<Output>,
    ) {
        let filled = asked.map(|credentials| Filled {
            credentials: credentials.clone(),
            reason: None,
        });
        out.push(Output::Report(match self.gate.status(clock.mono) {
            PinStatus::Damaged | PinStatus::Set { .. } | PinStatus::Unknown => Report::SetupLocked,
            PinStatus::Unset => Report::Setup {
                back,
                filled: filled.clone(),
                scan: Ok(access_points()),
            },
        }));
        self.stage = Stage::WifiSetup { back, filled };
    }

    fn halted(&mut self, request: Request, clock: Clock, out: &mut Vec<Output>) {
        match request {
            #[cfg(feature = "live")]
            Request::ForceTakeover { epoch, lease_epoch } if matches!(self.node, Node::Live(_)) => {
                self.recover(Recovery::ForceTakeover { lease_epoch }, epoch, out);
            }
            Request::SaveTimeZone { offset } => self.save_time_zone(offset),
            Request::Setup { epoch } => match self.gate.check_gated(GateCheck::HaltedWifi, epoch) {
                Err(refused) => out.push(Output::Answer(Answer::Setup(no_join(refused)))),
                Ok(()) => self.ask_setup(out),
            },
            #[cfg(feature = "live")]
            Request::StartFreshStore { epoch } if matches!(self.node, Node::Live(_)) => {
                self.recover(Recovery::StartFresh, epoch, out);
            }
            Request::Update { .. } => out.push(Output::Answer(no_updater())),
            Request::VerifyPin { epoch, pin, ticket } => {
                let outcome = self.verify(epoch, &pin, clock, out);
                out.push(Output::Answer(Answer::PinVerified { outcome, ticket }));
            }
            other => out.extend(elsewhere(&other, Elsewhere::Halted).map(Output::Answer)),
        }
    }

    /// Stores what `recovery` asks of the next start and restarts, or says why not.
    #[cfg(feature = "live")]
    fn recover(&self, recovery: Recovery, epoch: PinEpoch, out: &mut Vec<Output>) {
        match self.store_recovery(recovery, epoch) {
            Ok(()) => {
                log::info!("stored the confirmed recovery, restarting");
                out.push(Output::Reboot);
            }
            Err(error) => {
                log::warn!("storing a confirmed recovery: {}", chain(&error));
                out.push(Output::Answer(Answer::Recovery(error)));
            }
        }
    }

    /// The restart count is cleared first, so no kill leaves the request beside a count that keeps
    /// the next boot from retrying.
    #[cfg(feature = "live")]
    fn store_recovery(&self, recovery: Recovery, epoch: PinEpoch) -> Result<(), NoRecovery> {
        self.gate
            .check_gated(GateCheck::HaltedRecovery, epoch)
            .map_err(|refused| match refused {
                GateRefusal::Damaged => NoRecovery::PinDamaged,
                GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => {
                    NoRecovery::Locked
                }
            })?;
        let node = match &self.node {
            Node::Live(node) if node.halted_on.and_then(Halt::recovery) == Some(recovery) => node,
            Node::Live(_) | Node::Simulated(_) => return Err(NoRecovery::NotOffered),
        };
        let entropy = self
            .seed()
            .map_err(|error| NoRecovery::Read {
                reason: chain(&error),
            })?
            .ok_or(NoRecovery::Absent)?
            .entropy;
        self.zero_restarts().map_err(|error| NoRecovery::Count {
            reason: chain(&error),
        })?;
        node.recover(&self.state, &entropy, recovery)
    }

    fn welcome_step(&mut self, request: &Request, clock: Clock, out: &mut Vec<Output>) {
        match request {
            // A second tap of Back, already here.
            Request::BackToWelcome => {}
            Request::ChooseMode(mode) => match self.save(Preference::Mode(*mode)) {
                Ok(_) => {
                    out.push(Output::Preferences(self.preferences()));
                    self.chosen(*mode, clock, out);
                }
                Err(error) => out.push(Output::Answer(Answer::Saved(Err(error)))),
            },
            other => out.extend(elsewhere(other, Elsewhere::SeedSetup).map(Output::Answer)),
        }
    }

    fn currency_step(&mut self, request: &Request, clock: Clock, out: &mut Vec<Output>) {
        match request {
            // Second taps on the screens before and after this one.
            Request::BackToCurrency | Request::ChooseMode(_) | Request::SkipPin => {}
            Request::BackToWelcome => self.welcome(out),
            Request::ChooseCurrency(currency) => match self.save(Preference::Currency(*currency)) {
                Ok(_) => {
                    out.push(Output::Preferences(self.preferences()));
                    self.after_currency(clock, out);
                }
                Err(error) => out.push(Output::Answer(Answer::Saved(Err(error)))),
            },
            other => out.extend(elsewhere(other, Elsewhere::SeedSetup).map(Output::Answer)),
        }
    }

    fn pin_step(&mut self, request: Request, clock: Clock, out: &mut Vec<Output>) {
        match request {
            Request::BackToCurrency => {
                self.pending_pin = None;
                if self.preferences().mode == DeviceMode::Personal {
                    self.welcome(out);
                } else {
                    self.merchant(true, clock, out);
                }
            }
            // Second taps on the screens before this one.
            Request::ChooseCurrency(_) | Request::ChooseMode(_) => {}
            Request::SetPin { epoch, pin, ticket } => {
                let outcome = if self.options.fused {
                    self.stage_pending_pin(epoch, &pin)
                } else {
                    self.set_pin(epoch, &pin, clock, out)
                };
                let stored = outcome.is_ok();
                out.push(Output::Answer(Answer::PinSet { outcome, ticket }));
                if stored {
                    if self.preferences().mode == DeviceMode::Personal {
                        self.seed_setup(out, None);
                    } else {
                        self.merchant_screen(MerchantStep::Wallet, out);
                    }
                }
            }
            Request::SkipPin => {
                if !self.options.fused {
                    self.merchant_screen(MerchantStep::Wallet, out);
                }
            }
            other => out.extend(elsewhere(&other, Elsewhere::SeedSetup).map(Output::Answer)),
        }
    }

    fn wallet_step(&mut self, request: Request, clock: Clock, out: &mut Vec<Output>) {
        let answer = match request {
            Request::BackToCurrency => {
                match self.seed() {
                    Ok(None) => {
                        if self.options.fused {
                            self.pending_pin = None;
                            self.merchant_screen(MerchantStep::Pin, out);
                        } else {
                            // Back to the PIN's offer where it was skipped, else to the currency.
                            let set = matches!(self.gate.status(clock.mono), PinStatus::Set { .. });
                            self.merchant(set, clock, out);
                        }
                    }
                    Ok(Some(_)) => {
                        log::warn!("refusing to step back from the wallet: a seed is stored");
                    }
                    Err(error) => log::warn!("{}", chain(&error)),
                }
                None
            }
            // Second taps on the screens before this one.
            Request::ChooseCurrency(_) | Request::ChooseMode(_) | Request::SkipPin => None,
            Request::ConfirmSeedBackup(entropy) => self
                .store(&Store::Acknowledge(entropy), clock, out)
                .map(Answer::Acknowledge),
            Request::CreateMerchantSeed => Some(Answer::Create(self.create_merchant(clock, out))),
            Request::FinishOnboarding => self.finish(out).map(Answer::Acknowledge),
            Request::Import(entropy) => self
                .store(&Store::Import(entropy), clock, out)
                .map(Answer::Import),
            other => elsewhere(&other, Elsewhere::SeedSetup),
        };
        out.extend(answer.map(Output::Answer));
    }

    fn seed_step(&mut self, request: Request, clock: Clock, out: &mut Vec<Output>) {
        let locked = matches!(self.stage, Stage::SeedSetup { locked: Some(_) });
        let answer = match request {
            Request::VerifyPin { epoch, pin, ticket } if locked => {
                let outcome = self.verify(epoch, &pin, clock, out);
                let verified = outcome == PinOutcome::Verified;
                out.push(Output::Answer(Answer::PinVerified { outcome, ticket }));
                if verified && let Stage::SeedSetup { locked } = &mut self.stage {
                    let backup = locked.take();
                    out.push(Output::Report(Report::Seed { backup }));
                }
                None
            }
            other if locked => elsewhere(&other, Elsewhere::SeedSetup),
            Request::Acknowledge(entropy) => self
                .store(&Store::Acknowledge(entropy), clock, out)
                .map(Answer::Acknowledge),
            // A seed, once stored, is left only by its backup screen.
            Request::BackToWelcome => {
                match self.seed() {
                    Ok(None) => {
                        self.pending_pin = None;
                        self.welcome(out);
                    }
                    Ok(Some(_)) => log::warn!("refusing to leave seed setup: a seed is stored"),
                    Err(error) => log::warn!("{}", chain(&error)),
                }
                None
            }
            Request::Create(count) => Some(Answer::Create(self.create(count, clock, out))),
            Request::Import(entropy) => self
                .store(&Store::Import(entropy), clock, out)
                .map(Answer::Import),
            // Only the running node's screens ask for it.
            Request::SaveTimeZone { .. } => None,
            other => elsewhere(&other, Elsewhere::SeedSetup),
        };
        out.extend(answer.map(Output::Answer));
    }

    fn wifi_step(&mut self, request: Request, clock: Clock, out: &mut Vec<Output>) {
        if let Some(refused) = refusal(&self.gate, &request) {
            out.push(Output::Answer(refused));
            return;
        }
        let Stage::WifiSetup { back, filled } = &self.stage else {
            return;
        };
        let (back, filled) = (*back, filled.clone());
        let answer = match request {
            Request::BackToWelcome if back => {
                self.welcome(out);
                None
            }
            Request::Join { credentials, .. } => self.join_with(credentials, out).map(Answer::Join),
            // Only the running node's screens ask for it.
            Request::SaveTimeZone { .. } => None,
            Request::Scan { .. } => Some(Answer::Scan(Ok(access_points()))),
            Request::Setup { .. } => Some(Answer::Setup(NoJoin::Showing)),
            Request::UnlockSetup { ticket, .. } => Some(Answer::SetupUnlocked {
                outcome: Ok(Box::new(Unlocked {
                    filled,
                    scan: Ok(access_points()),
                })),
                ticket,
            }),
            Request::VerifyPin { epoch, pin, ticket } => Some(Answer::PinVerified {
                outcome: self.verify(epoch, &pin, clock, out),
                ticket,
            }),
            other => elsewhere(&other, Elsewhere::WifiSetup),
        };
        out.extend(answer.map(Output::Answer));
    }

    #[expect(clippy::too_many_lines, reason = "one arm per running request")]
    fn running(&mut self, request: Request, clock: Clock, out: &mut Vec<Output>) {
        if let Some(refused) = refusal(&self.gate, &request) {
            out.push(Output::Answer(refused));
            return;
        }
        if let Some(preference) = preference_of(&request) {
            out.push(Output::Answer(Answer::Saved(self.save(preference))));
            return;
        }
        let due = clock.mono.saturating_add(self.options.settle_after);
        let answer = match request {
            Request::Activity { cursor, ticket } => self.node.activity(cursor, ticket),
            Request::Address => self.node.address(),
            Request::BumpOnchain {
                fee_rate,
                id,
                ticket,
                ..
            } => self.node.bump_onchain(id, fee_rate, ticket, due),
            Request::CancelSweepResolve => {
                self.cancel_sweep_resolve();
                None
            }
            Request::ConfirmRunningBackup { entropy, .. } => {
                Some(Answer::BackupConfirmed(self.confirm(&entropy)))
            }
            Request::EstimateFee {
                max_fee,
                parse_ticket,
                target,
                ticket,
                ..
            } => self.node.estimate(target, max_fee, parse_ticket, ticket),
            Request::Invoice { ticket, amount } => {
                self.node.invoice(ticket, amount, due, clock.wall)
            }
            Request::Join { credentials, .. } => self.join_with(credentials, out).map(Answer::Join),
            Request::ParseInvoice { raw, ticket, .. } => self.node.parse(ticket, raw, clock.wall),
            Request::PreflightOnchainCustom {
                amount,
                duplicate,
                parse_ticket,
                rate,
                ticket,
                ..
            } => self
                .node
                .preflight_onchain_custom(amount, duplicate, parse_ticket, rate, ticket),
            Request::PreflightOnchainTiers {
                amount,
                duplicate,
                parse_ticket,
                ticket,
                ..
            } => self
                .node
                .preflight_onchain_tiers(amount, duplicate, parse_ticket, ticket),
            Request::PrepareBolt11SendAll {
                parse_ticket,
                ticket,
                ..
            } => self.node.prepare_bolt11_send_all(parse_ticket, ticket),
            Request::PrepareLnurl {
                amount,
                parse_ticket,
                ticket,
                ..
            } => self.node.prepare_lnurl(amount, parse_ticket, ticket),
            Request::ReadBump { id, ticket } => self.node.read_bump(id, ticket),
            Request::ReadSeedForBackup { .. } => Some(Answer::SeedForBackup(self.owed(clock, out))),
            Request::ReadSweep { ticket, .. } => {
                let pin_set = matches!(self.gate.status(clock.mono), PinStatus::Set { .. });
                let merchant = self.preferences().mode == DeviceMode::Merchant;
                let config = self
                    .sweep
                    .ui_config(pin_set, merchant, self.sweep_live_status());
                Some(Answer::SweepState {
                    outcome: Ok(config),
                    ticket,
                })
            }
            Request::RemovePin { epoch, ticket } => Some(Answer::PinRemoved {
                outcome: self.remove_pin(epoch, clock, out),
                ticket,
            }),
            Request::RemoveSweep { ticket, .. } => Some(self.remove_sweep(ticket, out)),
            Request::ResolveSweep {
                epoch,
                target,
                ticket,
            } => self.resolve_sweep(epoch, target.as_str(), ticket),
            Request::SaveSweep {
                epoch,
                resolve_ticket,
                ticket,
            } => Some(self.save_sweep(epoch, resolve_ticket, ticket, out)),
            Request::SaveTimeZone { offset } => {
                self.save_time_zone(offset);
                None
            }
            Request::Scan { .. } => Some(Answer::Scan(Ok(access_points()))),
            Request::Send {
                consent,
                max_fee,
                parse_ticket,
                ticket,
                ..
            } => self.node.send(consent, max_fee, parse_ticket, ticket, due),
            Request::SendOnchain {
                amount,
                duplicate,
                fee_rate,
                parse_ticket,
                ticket,
                ..
            } => self.node.send_onchain(
                OnchainOrder {
                    amount,
                    duplicate,
                    fee_rate,
                },
                parse_ticket,
                ticket,
                due,
            ),
            Request::SetPin { epoch, pin, ticket } => Some(Answer::PinSet {
                outcome: self.set_pin(epoch, &pin, clock, out),
                ticket,
            }),
            Request::SetSweepEnabled {
                enabled, ticket, ..
            } => Some(self.set_sweep_enabled(enabled, clock, ticket)),
            Request::Setup { .. } => {
                self.ask_setup(out);
                None
            }
            Request::SweepNow { ticket, .. } => Some(self.sweep_now(ticket)),
            Request::Update { .. } => Some(no_updater()),
            Request::VerifyPin { epoch, pin, ticket } => Some(Answer::PinVerified {
                outcome: self.verify(epoch, &pin, clock, out),
                ticket,
            }),
            other => elsewhere(&other, Elsewhere::Running),
        };
        out.extend(answer.map(Output::Answer));
    }

    fn choice<T: TryFrom<u8, Error = UnknownCode>>(&self, key: &str) -> Option<T> {
        let value = warned(self.state.read(key))??;
        if let &[code] = value.as_slice() {
            warned(T::try_from(code))
        } else {
            log::warn!("NVS key {key:?} holds {} bytes, not 1", value.len());
            None
        }
    }

    fn preferences(&self) -> Preferences {
        Preferences {
            balance: self.choice(BALANCE_KEY).unwrap_or_default(),
            currency: self.choice(CURRENCY_KEY).unwrap_or_default(),
            mode: self.choice(MODE_KEY).unwrap_or_default(),
            qr: self.choice(QR_KEY).unwrap_or_default(),
        }
    }

    fn save(&mut self, preference: Preference) -> Result<Preference, NoSave> {
        if let Preference::Mode(mode) = preference {
            let pin_set = matches!(self.gate.status(Duration::ZERO), PinStatus::Set { .. });
            let kv = SimSweepKv(&self.state);
            let step = match mode {
                DeviceMode::Merchant => self.sweep.ensure_repaired(&kv, pin_set, false),
                DeviceMode::Personal => {
                    self.sim_pending_sweep = None;
                    self.sim_sweep_gen = self.sim_sweep_gen.wrapping_add(1);
                    #[cfg(feature = "live")]
                    if let Node::Live(node) = &self.node {
                        node.pending_sweep().clear_and_cancel();
                        let _ = node.publish_sweep_policy(SweepPolicy::Paused);
                    }
                    self.sweep.disable_before_transition(&kv)
                }
            };
            match step {
                Ok(Some(err)) => log::warn!("auto-sweep: {}", chain(&err)),
                Ok(None) => {}
                Err(error) => {
                    return Err(NoSave::Write {
                        reason: chain(&error),
                    });
                }
            }
        }
        let (key, code) = match preference {
            Preference::Balance(balance) => (BALANCE_KEY, u8::from(balance)),
            Preference::Currency(currency) => (CURRENCY_KEY, u8::from(currency)),
            Preference::Mode(mode) => (MODE_KEY, u8::from(mode)),
            Preference::QrOrientation(qr) => (QR_KEY, u8::from(qr)),
        };
        self.state
            .write(key, &[code])
            .map_err(|error| unsaved(&error))?;
        Ok(preference)
    }

    fn time_zone(&self) -> TzOffset {
        warned(self.state.read(TZ_KEY))
            .flatten()
            .and_then(|value| warned(TzOffset::try_from(value.as_slice())))
            .unwrap_or(TzOffset::UTC)
    }

    fn save_time_zone(&self, offset: TzOffset) {
        warned(self.state.write(TZ_KEY, &offset.stored()));
    }

    fn wifi(&self) -> Result<Option<Wifi>, NvsError> {
        Ok(self
            .state
            .read(WIFI_KEY)?
            .and_then(|bytes| warned(Wifi::try_from(bytes.as_slice()))))
    }

    /// Marks the credentials proven, as every simulated join succeeds.
    fn join_stored(&self, joined: &Wifi) {
        log::info!("joining the stored network");
        if let Some(proven) = joined.proven() {
            warned(self.state.write(WIFI_KEY, &Vec::from(&proven)));
        }
    }

    fn zero_restarts(&self) -> Result<(), NvsError> {
        self.state.write(RESTARTS_KEY, &[0])
    }

    /// Stores `credentials` and restarts, or says why not.
    fn join_with(&self, credentials: Credentials, out: &mut Vec<Output>) -> Option<NoJoin> {
        log::info!("storing the credentials entered, then restarting");
        let written = self.wifi().and_then(|previous| {
            let stored = Wifi::joined(previous.as_ref(), credentials);
            self.zero_restarts()?;
            self.state.write(WIFI_KEY, &Vec::from(&stored))
        });
        match written {
            Ok(()) => {
                out.push(Output::Reboot);
                None
            }
            Err(error) => Some(NoJoin::Store {
                reason: chain(&error),
            }),
        }
    }

    /// Marks the credentials as asking for setup and restarts, or says why not.
    fn ask_setup(&self, out: &mut Vec<Output>) {
        let asked = self.wifi().and_then(|stored| {
            self.zero_restarts()?;
            stored.as_ref().map(Wifi::asked).map_or(Ok(()), |asked| {
                self.state.write(WIFI_KEY, &Vec::from(&asked))
            })
        });
        out.push(match asked {
            Ok(()) => Output::Reboot,
            Err(error) => Output::Answer(Answer::Setup(NoJoin::Store {
                reason: chain(&error),
            })),
        });
    }

    fn seed(&self) -> Result<Option<Seed>, SeedUnread> {
        self.state
            .read(SEED_KEY)
            .map_err(SeedUnread::Read)?
            .map(|bytes| Seed::try_from(bytes.as_slice()))
            .transpose()
            .map_err(SeedUnread::Unreadable)
    }

    fn marker(&self) -> Marker {
        match warned(self.state.read(MARKER_KEY)) {
            Some(None) => Marker::Absent,
            Some(Some(value)) if value == PENDING => Marker::Pending,
            Some(Some(_)) | None => Marker::Unreadable,
        }
    }

    fn fresh(count: Count) -> Result<Entropy, NoCreate> {
        let drawn = match count {
            Count::Twelve => random().map(Entropy::Twelve),
            Count::TwentyFour => random().map(Entropy::TwentyFour),
        };
        drawn.map_err(|error| NoCreate::Off {
            reason: chain(&error),
        })
    }

    fn stage_pending_pin(&mut self, epoch: PinEpoch, pin: &Pin) -> Result<(), NoPin> {
        self.gate
            .check_gated(GateCheck::SetPin, epoch)
            .map_err(no_pin)?;
        let salt = random::<16>().map_err(|error| NoPin::Entropy {
            reason: chain(&error),
        })?;
        let stored = StoredPin::new(pin, Salt::from(salt), self.options.iterations);
        self.pending_pin = Some((stored, epoch));
        Ok(())
    }

    fn verify_seed_binding(
        &mut self,
        seed_entropy: &[u8],
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<(), NoPin> {
        if let Err(refusal) = self.gate.verify_seed_binding(seed_entropy) {
            self.gate.mark_damaged();
            out.push(Output::PinStatus(self.gate.status(clock.mono)));
            return Err(no_pin(refusal));
        }
        Ok(())
    }

    fn commit_pending_pin(
        &mut self,
        seed_entropy: &[u8],
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<(), NoPin> {
        let Some((pending, epoch)) = self.pending_pin.take() else {
            return Err(NoPin::Mandatory);
        };
        let bound = pending.bind(seed_entropy);
        self.write_pin(PIN_KEY, &bound.to_bytes())?;
        self.gate.apply_pin_written(bound, epoch);
        self.write_pin(PIN_MARKER_KEY, &MARKER)?;
        self.gate.apply_marker_written();
        out.push(Output::PinStatus(self.gate.status(clock.mono)));
        Ok(())
    }

    fn keep(
        &mut self,
        entropy: Entropy,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<Entropy, NoCreate> {
        if self.options.fused {
            self.commit_pending_pin(entropy.reveal(), clock, out)
                .map_err(|error| match error {
                    NoPin::Mandatory => NoCreate::PinRequired,
                    other => NoCreate::Write {
                        reason: other.to_string(),
                    },
                })?;
        }
        // Before the seed, so that no kill leaves a new seed whose store may not be initialised.
        #[cfg(feature = "live")]
        if let Node::Live(node) = &self.node {
            node.new_store(&self.state, &entropy)
                .map_err(|reason| NoCreate::NewStore { reason })?;
        }
        log::info!(
            "storing a new seed of {} words, backup shown",
            entropy.words()
        );
        let stored = Seed {
            backup: Backup::Shown,
            entropy,
        };
        self.state
            .write(SEED_KEY, &Vec::from(&stored))
            .map_err(|error| uncreated(&error))?;
        Ok(stored.entropy)
    }

    fn held(&self) -> Result<Option<Seed>, NoCreate> {
        self.seed().map_err(|error| NoCreate::Read {
            reason: chain(&error),
        })
    }

    fn create(
        &mut self,
        count: Count,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<Entropy, NoCreate> {
        match slot::create(self.held()?.as_ref()) {
            Create::Draw => {
                if self.options.fused && self.pending_pin.is_none() {
                    return Err(NoCreate::PinRequired);
                }
                self.state
                    .remove(MARKER_KEY)
                    .map_err(|error| uncreated(&error))?;
                let entropy = Self::fresh(count)?;
                self.keep(entropy, clock, out)
            }
            Create::Refused => Err(NoCreate::Stored),
            Create::Show(entropy) => {
                if let Err(error) = self.verify_seed_binding(entropy.reveal(), clock, out) {
                    return Err(NoCreate::Read {
                        reason: error.to_string(),
                    });
                }
                self.state
                    .remove(MARKER_KEY)
                    .map_err(|error| uncreated(&error))?;
                Ok(entropy)
            }
        }
    }

    /// A shop till's seed: 12 words, the marker written before it, so that no kill leaves the seed
    /// without it.
    fn create_merchant(
        &mut self,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<Entropy, NoCreate> {
        self.zero_restarts().map_err(|error| NoCreate::Count {
            reason: chain(&error),
        })?;
        match slot::create(self.held()?.as_ref()) {
            Create::Draw => {
                if self.options.fused && self.pending_pin.is_none() {
                    return Err(NoCreate::PinRequired);
                }
                let entropy = Self::fresh(Count::Twelve)?;
                self.state
                    .write(MARKER_KEY, &PENDING)
                    .map_err(|error| uncreated(&error))?;
                self.keep(entropy, clock, out)
            }
            Create::Refused => Err(NoCreate::Stored),
            Create::Show(entropy) => {
                if let Err(error) = self.verify_seed_binding(entropy.reveal(), clock, out) {
                    return Err(NoCreate::Read {
                        reason: error.to_string(),
                    });
                }
                Ok(entropy)
            }
        }
    }

    /// Writes what `store` asks of the slot and restarts, or says why not.
    fn store(&mut self, store: &Store, clock: Clock, out: &mut Vec<Output>) -> Option<NoStore> {
        let held = match self.seed() {
            Ok(held) => held,
            Err(error) => {
                return Some(NoStore::Read {
                    reason: chain(&error),
                });
            }
        };
        let write = match slot::store(held.as_ref(), store) {
            Storing::Held => None,
            Storing::Refused(Refusal::Absent) => return Some(NoStore::Absent),
            Storing::Refused(Refusal::Differs) => return Some(NoStore::Differs),
            Storing::Write(stored) => Some(stored),
        };
        if let Err(error) = self.zero_restarts() {
            return Some(NoStore::Count {
                reason: chain(&error),
            });
        }
        if let Some(stored) = write {
            if self.options.fused {
                if matches!(store, Store::Import(_)) && held.is_none() {
                    if let Err(error) = self.commit_pending_pin(stored.entropy.reveal(), clock, out)
                    {
                        return Some(match error {
                            NoPin::Mandatory => NoStore::PinRequired,
                            other => NoStore::Write {
                                reason: other.to_string(),
                            },
                        });
                    }
                } else if let Err(error) =
                    self.verify_seed_binding(stored.entropy.reveal(), clock, out)
                {
                    return Some(NoStore::Write {
                        reason: error.to_string(),
                    });
                }
            }
            if let Err(error) = self.state.write(SEED_KEY, &Vec::from(&stored)) {
                return Some(unstored(&error));
            }
        }
        warned(self.state.remove(MARKER_KEY));
        out.push(Output::Reboot);
        None
    }

    /// Restarts into the node with the backup put off, or says why the seed is not so recorded.
    fn finish(&self, out: &mut Vec<Output>) -> Option<NoStore> {
        match self.seed() {
            Err(error) => Some(NoStore::Read {
                reason: chain(&error),
            }),
            Ok(None) => Some(NoStore::Absent),
            Ok(Some(Seed {
                backup: Backup::Shown,
                ..
            })) if self.marker() == Marker::Pending => match self.zero_restarts() {
                Ok(()) => {
                    log::info!("seed backup put off; restarting");
                    out.push(Output::Reboot);
                    None
                }
                Err(error) => Some(NoStore::Count {
                    reason: chain(&error),
                }),
            },
            Ok(Some(_)) => Some(NoStore::NotDeferred),
        }
    }

    fn backup_slot(&self) -> Result<Option<Seed>, NoBackup> {
        self.seed().map_err(|error| NoBackup::Read {
            reason: chain(&error),
        })
    }

    fn owed(&mut self, clock: Clock, out: &mut Vec<Output>) -> Result<Entropy, NoBackup> {
        let entropy = slot::owed(self.backup_slot()?.as_ref())
            .cloned()
            .map_err(unowed)?;
        if self.options.fused
            && let Err(error) = self.verify_seed_binding(entropy.reveal(), clock, out)
        {
            return Err(NoBackup::Read {
                reason: error.to_string(),
            });
        }
        Ok(entropy)
    }

    fn confirm(&self, entropy: &Entropy) -> Result<(), NoBackup> {
        let stored = slot::confirm(self.backup_slot()?.as_ref(), entropy).map_err(unowed)?;
        log::info!("storing the seed's backup as acknowledged");
        self.state
            .write(SEED_KEY, &Vec::from(&stored))
            .map_err(|error| NoBackup::Write {
                reason: chain(&error),
            })?;
        warned(self.state.remove(MARKER_KEY));
        Ok(())
    }

    fn write_pin(&self, key: &str, value: &[u8]) -> Result<(), NoPin> {
        self.state.write(key, value).map_err(|error| NoPin::Write {
            reason: chain(&error),
        })
    }

    fn erase_pin(&self, key: &str) -> Result<(), NoPin> {
        self.state.remove(key).map_err(|error| NoPin::Write {
            reason: chain(&error),
        })
    }

    /// Checks `pin`, its attempt counted in NVS before anything is compared.
    fn verify(
        &mut self,
        epoch: PinEpoch,
        pin: &Pin,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> PinOutcome {
        let outcome = match self.gate.begin_verify(clock.mono) {
            VerifyStep::Damaged => PinOutcome::Refused(NoPin::Damaged),
            VerifyStep::Locked { retry_after, .. } => PinOutcome::Locked { retry_after },
            VerifyStep::Verified => PinOutcome::Verified,
            VerifyStep::WriteAttempt {
                next_stored,
                write_marker,
            } => self
                .compare(epoch, pin, clock, &next_stored, write_marker)
                .unwrap_or_else(PinOutcome::Refused),
        };
        out.push(Output::PinStatus(self.gate.status(clock.mono)));
        outcome
    }

    fn compare(
        &mut self,
        epoch: PinEpoch,
        pin: &Pin,
        clock: Clock,
        next_stored: &StoredPin,
        write_marker: bool,
    ) -> Result<PinOutcome, NoPin> {
        self.write_pin(PIN_KEY, &next_stored.to_bytes())?;
        // Before the marker's write, so a failure there leaves the count in RAM as NVS has it.
        self.gate.record_attempt_written(next_stored.clone());
        if write_marker {
            self.write_pin(PIN_MARKER_KEY, &MARKER)?;
            self.gate.apply_marker_written();
        }
        let begun = Instant::now();
        let matched = next_stored.matches(pin);
        let ms = begun.elapsed().as_millis();
        match self.gate.finish_verify(matched, clock.mono) {
            None => Err(NoPin::Damaged),
            Some(FinishStep::ResetAttempts { zeroed_stored }) => {
                self.write_pin(PIN_KEY, &zeroed_stored.to_bytes())?;
                self.gate.complete_unlock(epoch);
                log::info!("pin verified ({ms} ms)");
                Ok(PinOutcome::Verified)
            }
            Some(FinishStep::Wrong {
                attempts,
                retry_after,
            }) => {
                let cooldown_s = retry_after.as_secs();
                log::info!("pin wrong: attempts={attempts}, cooldown={cooldown_s}s ({ms} ms)");
                Ok(PinOutcome::Wrong { retry_after })
            }
        }
    }

    fn set_pin(
        &mut self,
        epoch: PinEpoch,
        pin: &Pin,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<(), NoPin> {
        let outcome = self.store_pin(epoch, pin, clock, out);
        out.push(Output::PinStatus(self.gate.status(clock.mono)));
        outcome
    }

    fn store_pin(
        &mut self,
        epoch: PinEpoch,
        pin: &Pin,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<(), NoPin> {
        self.gate
            .check_gated(GateCheck::SetPin, epoch)
            .map_err(no_pin)?;
        let pin_set = matches!(self.gate.status(Duration::ZERO), PinStatus::Set { .. });
        let merchant_mode = self.preferences().mode == DeviceMode::Merchant;
        let decode_err = self
            .sweep
            .ensure_repaired(&SimSweepKv(&self.state), pin_set, merchant_mode)
            .map_err(|error| NoPin::Write {
                reason: chain(&error),
            })?;
        if let Some(error) = decode_err {
            log::warn!("auto-sweep: {}", chain(&error));
        }
        let salt = random::<16>().map_err(|error| NoPin::Entropy {
            reason: chain(&error),
        })?;
        let begun = Instant::now();
        let stored = if self.options.fused {
            let seed = self
                .seed()
                .map_err(|error| NoPin::Write {
                    reason: chain(&error),
                })?
                .ok_or(NoPin::Damaged)?;
            self.verify_seed_binding(seed.entropy.reveal(), clock, out)?;
            StoredPin::new_bound(
                pin,
                Salt::from(salt),
                self.options.iterations,
                seed.entropy.reveal(),
            )
        } else {
            StoredPin::new(pin, Salt::from(salt), self.options.iterations)
        };
        let ms = begun.elapsed().as_millis();
        self.write_pin(PIN_KEY, &stored.to_bytes())?;
        self.gate.apply_pin_written(stored, epoch);
        self.write_pin(PIN_MARKER_KEY, &MARKER)?;
        self.gate.apply_marker_written();
        log::info!("pin stored ({ms} ms)");
        Ok(())
    }

    /// Disables any active auto-sweep record first, then erases the PIN, marker first, so a kill
    /// in between leaves the PIN set and never leaves auto-sweep enabled without a PIN.
    fn remove_pin(
        &mut self,
        epoch: PinEpoch,
        clock: Clock,
        out: &mut Vec<Output>,
    ) -> Result<(), NoPin> {
        let outcome = self.erase_stored_pin(epoch);
        out.push(Output::PinStatus(self.gate.status(clock.mono)));
        outcome
    }

    fn erase_stored_pin(&mut self, epoch: PinEpoch) -> Result<(), NoPin> {
        self.gate
            .check_gated(GateCheck::RemovePin, epoch)
            .map_err(no_pin)?;
        self.sim_pending_sweep = None;
        self.sim_sweep_gen = self.sim_sweep_gen.wrapping_add(1);
        #[cfg(feature = "live")]
        if let Node::Live(node) = &self.node {
            node.pending_sweep().clear_and_cancel();
            let _ = node.publish_sweep_policy(SweepPolicy::Paused);
        }
        let decode_err = self
            .sweep
            .disable_before_transition(&SimSweepKv(&self.state))
            .map_err(|error| NoPin::Write {
                reason: chain(&error),
            })?;
        if let Some(error) = decode_err {
            log::warn!("auto-sweep: {}", chain(&error));
        }
        self.erase_pin(PIN_MARKER_KEY)?;
        self.gate.apply_marker_erased();
        self.erase_pin(PIN_KEY)?;
        self.gate.apply_pin_erased();
        log::info!("pin removed");
        Ok(())
    }

    fn sweep_live_status(&self) -> Option<SweepStatus> {
        match &self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => node.sweep_control().live_status(),
            Node::Simulated(_) => Some(SweepStatus::Idle),
        }
    }

    fn cancel_sweep_resolve(&mut self) {
        self.sim_pending_sweep = None;
        #[cfg(feature = "live")]
        if let Node::Live(node) = &self.node {
            node.pending_sweep().clear_and_cancel();
            node.wake();
        }
    }

    fn resolve_sweep(
        &mut self,
        epoch: PinEpoch,
        raw_target: &str,
        ticket: Ticket,
    ) -> Option<Answer> {
        if self.preferences().mode != DeviceMode::Merchant {
            return Some(Answer::SweepResolved {
                outcome: Err(NoSweep::NotMerchant),
                ticket,
            });
        }
        if self.sweep.has_repair_failure() {
            return Some(Answer::SweepResolved {
                outcome: Err(NoSweep::Storage),
                ticket,
            });
        }
        let target = match SweepTarget::new(raw_target.to_owned()) {
            Ok(target) => target,
            Err(tender_fw_boot::sweep::TargetError::TooLong { .. }) => {
                return Some(Answer::SweepResolved {
                    outcome: Err(NoSweep::TooLong),
                    ticket,
                });
            }
            Err(_) => {
                return Some(Answer::SweepResolved {
                    outcome: Err(NoSweep::InvalidAddress),
                    ticket,
                });
            }
        };
        match &self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => {
                node.pending_sweep().clear_for_new_resolve();
                let policy_gen = node.sweep_control().generation();
                node.ask(
                    NodeAsk::ResolveSweep {
                        epoch,
                        policy_gen,
                        target,
                        ticket,
                    },
                    |error| Answer::SweepResolved {
                        outcome: Err(NoSweep::Unsent(error)),
                        ticket,
                    },
                )
            }
            Node::Simulated(_) => {
                let outcome = Self::simulate_resolve(&target);
                if outcome.is_ok() {
                    self.sim_pending_sweep = Some(SimPendingSweep {
                        epoch,
                        policy_gen: self.sim_sweep_gen,
                        resolve_ticket: ticket,
                        target,
                    });
                } else {
                    self.sim_pending_sweep = None;
                }
                Some(Answer::SweepResolved { outcome, ticket })
            }
        }
    }

    fn simulate_resolve(target: &SweepTarget) -> Result<SweepPreview, NoSweep> {
        let text = target.as_str();
        let lower = text.to_ascii_lowercase();
        if lower.contains("wrongnet") {
            return Err(NoSweep::WrongNetwork);
        }
        if lower.contains("bip353") {
            return Err(NoSweep::Unsupported);
        }
        if lower.contains("unreachable") {
            return Err(NoSweep::ServerUnreachable);
        }
        if let Some((local, host)) = text.split_once('@') {
            if local.is_empty() || host.is_empty() || !host.contains('.') || host.contains('@') {
                return Err(NoSweep::InvalidAddress);
            }
        } else if !(lower.starts_with("lnurl1") && text.len() >= 16) {
            return Err(NoSweep::InvalidAddress);
        }
        let target_text = SweepTargetText::new(text)?;
        Ok(SweepPreview {
            max_sendable: Sats(10_000_000),
            min_sendable: Sats(1),
            target: target_text,
        })
    }

    fn save_sweep(
        &mut self,
        epoch: PinEpoch,
        resolve_ticket: Ticket,
        ticket: Ticket,
        out: &mut Vec<Output>,
    ) -> Answer {
        if self.preferences().mode != DeviceMode::Merchant {
            return Answer::SweepChanged {
                outcome: Err(NoSweep::NotMerchant),
                ticket,
            };
        }
        if self.sweep.has_repair_failure() {
            return Answer::SweepChanged {
                outcome: Err(NoSweep::Storage),
                ticket,
            };
        }
        let target = match &self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => {
                let policy_gen = node.sweep_control().generation();
                node.pending_sweep()
                    .take_matching(resolve_ticket, epoch, policy_gen)
            }
            Node::Simulated(_) => self.sim_pending_sweep.take().and_then(|pending| {
                (pending.resolve_ticket == resolve_ticket
                    && pending.epoch == epoch
                    && pending.policy_gen == self.sim_sweep_gen)
                    .then_some(pending.target)
            }),
        };
        let Some(target) = target else {
            return Answer::SweepChanged {
                outcome: Err(NoSweep::Stale),
                ticket,
            };
        };
        let saved = match self
            .sweep
            .save_target(&SimSweepKv(&self.state), target.clone(), true)
        {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(error) => {
                log::warn!("auto-sweep: {}", chain(&error));
                return Answer::SweepChanged {
                    outcome: Err(NoSweep::Storage),
                    ticket,
                };
            }
        };
        if !saved {
            return Answer::SweepChanged {
                outcome: Err(NoSweep::Storage),
                ticket,
            };
        }
        let in_flight = match &self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => {
                node.publish_sweep_policy(SweepPolicy::Active {
                    generation: 0,
                    target,
                })
                .1
            }
            Node::Simulated(_) => {
                self.sim_sweep_gen = self.sim_sweep_gen.wrapping_add(1);
                false
            }
        };
        out.push(Output::SweepConfigured(self.sweep.is_configured()));
        let config = self.sweep.ui_config(true, true, self.sweep_live_status());
        Answer::SweepChanged {
            outcome: Ok(SweepChanged { config, in_flight }),
            ticket,
        }
    }

    fn set_sweep_enabled(&mut self, enabled: bool, clock: Clock, ticket: Ticket) -> Answer {
        let merchant = self.preferences().mode == DeviceMode::Merchant;
        let pin_set = matches!(self.gate.status(clock.mono), PinStatus::Set { .. });
        if enabled {
            if !merchant {
                return Answer::SweepChanged {
                    outcome: Err(NoSweep::NotMerchant),
                    ticket,
                };
            }
            if self.sweep.has_repair_failure() {
                return Answer::SweepChanged {
                    outcome: Err(NoSweep::Storage),
                    ticket,
                };
            }
            let record = match self.sweep.set_enabled(&SimSweepKv(&self.state), true) {
                Ok(Some(record)) => record,
                Ok(None) => {
                    return Answer::SweepChanged {
                        outcome: Err(NoSweep::NotSet),
                        ticket,
                    };
                }
                Err(error) => {
                    log::warn!("auto-sweep: {}", chain(&error));
                    return Answer::SweepChanged {
                        outcome: Err(NoSweep::Storage),
                        ticket,
                    };
                }
            };
            let in_flight = match &self.node {
                #[cfg(feature = "live")]
                Node::Live(node) => {
                    node.publish_sweep_policy(SweepPolicy::Active {
                        generation: 0,
                        target: record.target,
                    })
                    .1
                }
                Node::Simulated(_) => {
                    let _ = record;
                    self.sim_sweep_gen = self.sim_sweep_gen.wrapping_add(1);
                    false
                }
            };
            let config = self
                .sweep
                .ui_config(pin_set, merchant, self.sweep_live_status());
            Answer::SweepChanged {
                outcome: Ok(SweepChanged { config, in_flight }),
                ticket,
            }
        } else {
            self.cancel_sweep_resolve();
            let in_flight = match &self.node {
                #[cfg(feature = "live")]
                Node::Live(node) => node.publish_sweep_policy(SweepPolicy::Paused).1,
                Node::Simulated(_) => {
                    self.sim_sweep_gen = self.sim_sweep_gen.wrapping_add(1);
                    false
                }
            };
            match self.sweep.set_enabled(&SimSweepKv(&self.state), false) {
                Ok(Some(_)) => {
                    let config = self
                        .sweep
                        .ui_config(pin_set, merchant, self.sweep_live_status());
                    Answer::SweepChanged {
                        outcome: Ok(SweepChanged { config, in_flight }),
                        ticket,
                    }
                }
                Ok(None) => Answer::SweepChanged {
                    outcome: Err(NoSweep::NotSet),
                    ticket,
                },
                Err(error) => {
                    log::warn!("auto-sweep: {}", chain(&error));
                    Answer::SweepChanged {
                        outcome: Err(NoSweep::Storage),
                        ticket,
                    }
                }
            }
        }
    }

    fn remove_sweep(&mut self, ticket: Ticket, out: &mut Vec<Output>) -> Answer {
        self.cancel_sweep_resolve();
        let in_flight = match &self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => node.publish_sweep_policy(SweepPolicy::Off).1,
            Node::Simulated(_) => {
                self.sim_sweep_gen = self.sim_sweep_gen.wrapping_add(1);
                false
            }
        };
        if let Err(error) = self.sweep.remove(&SimSweepKv(&self.state)) {
            log::warn!("auto-sweep: {}", chain(&error));
            return Answer::SweepChanged {
                outcome: Err(NoSweep::Storage),
                ticket,
            };
        }
        out.push(Output::SweepConfigured(self.sweep.is_configured()));
        Answer::SweepChanged {
            outcome: Ok(SweepChanged {
                config: SweepConfig::Off,
                in_flight,
            }),
            ticket,
        }
    }

    fn sweep_now(&self, ticket: Ticket) -> Answer {
        if self.preferences().mode != DeviceMode::Merchant {
            return Answer::SweepTriggered {
                outcome: Err(NoSweep::NotMerchant),
                ticket,
            };
        }
        let outcome = match &self.node {
            #[cfg(feature = "live")]
            Node::Live(node) => {
                if node.request_manual_sweep() {
                    Ok(())
                } else {
                    Err(NoSweep::NotSet)
                }
            }
            Node::Simulated(_) => {
                let pin_set = matches!(self.gate.status(Duration::ZERO), PinStatus::Set { .. });
                if self.sweep.active_target(pin_set, true).is_some() {
                    Ok(())
                } else {
                    Err(NoSweep::NotSet)
                }
            }
        };
        Answer::SweepTriggered { outcome, ticket }
    }
}

const fn preference_of(request: &Request) -> Option<Preference> {
    match request {
        Request::SetBalanceDisplay { balance, .. } => Some(Preference::Balance(*balance)),
        Request::SetCurrency { currency, .. } => Some(Preference::Currency(*currency)),
        Request::SetMode { mode, .. } => Some(Preference::Mode(*mode)),
        Request::SetQrOrientation { orientation, .. } => {
            Some(Preference::QrOrientation(*orientation))
        }
        _ => None,
    }
}

const fn unowed(unowed: Unowed) -> NoBackup {
    match unowed {
        Unowed::Absent => NoBackup::Absent,
        Unowed::Acknowledged => NoBackup::Acknowledged,
        Unowed::Differs => NoBackup::Differs,
    }
}

#[cfg(test)]
mod tests;
