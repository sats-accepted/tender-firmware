//! Spec 07: the board's side of the owner PIN, its two NVS keys, the gate's effects and
//! onboarding's PIN screen.

use core::ffi::CStr;
use core::time::Duration;
use std::time::Instant;

use esp_idf_svc::sys::EspError;
use tender_fw_esp32p4::ui::{Backer, Reporter, Stopped};
use tender_fw_pin::{
    FinishStep, GateCheck, GateRefusal, Iterations, MARKER, PinGate, PinPolicy, STORED_MAX_LEN,
    Salt, StoredPin, Unreadable, VerifyStep,
};
use tender_fw_ui::{
    Answer, FeeEstimate, NoBackup, NoJoin, NoParse, NoPin, NoRecovery, NoSave, NoScan, NoSend,
    NoSweep, NoUpdate, OnboardingStep, Pin, PinEpoch, PinOutcome, PinStatus, Report, Request,
    chain,
};

use tender_fw_board::nvs::{self, NAMESPACE, Nvs};
use tender_fw_boot::sweep::SweepPersistence;

use crate::mode::Step;
use crate::{Boot, entropy, seed, sweep};

/// Which PIN policy this firmware build enforces (spec 07).
pub const POLICY: PinPolicy = if cfg!(feature = "fused") {
    PinPolicy::MandatoryBound
} else {
    PinPolicy::Optional
};

/// A freshly chosen onboarding PIN kept strictly in RAM until seed creation or import binds it to
/// `seed0` in NVS (spec 07, Fused profile).
pub struct PendingPin {
    epoch: PinEpoch,
    stored: StoredPin,
}

const KEY: &CStr = c"pin";
const MARKER_KEY: &CStr = c"pin_on";

/// Why one of the PIN's keys could not be read; never its absence.
#[derive(Debug, thiserror::Error)]
enum Unread {
    #[error("reading the marker from NVS key {NAMESPACE:?}/{MARKER_KEY:?}")]
    Marker(#[source] EspError),
    #[error("the marker in NVS key {NAMESPACE:?}/{MARKER_KEY:?} is not the one written")]
    MarkerValue,
    #[error("reading the PIN from NVS key {NAMESPACE:?}/{KEY:?}")]
    Pin(#[source] EspError),
    #[error("the PIN in NVS key {NAMESPACE:?}/{KEY:?} does not parse")]
    Unreadable(#[source] Unreadable),
}

const KEY_NAME: &str = match KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("pin::KEY is not UTF-8"),
};
const MARKER_NAME: &str = match MARKER_KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("pin::MARKER_KEY is not UTF-8"),
};

fn stored(namespace: &Nvs) -> Result<Option<StoredPin>, Unread> {
    let mut buffer = [0; STORED_MAX_LEN];
    nvs::blob(namespace, KEY_NAME, &mut buffer)
        .map_err(Unread::Pin)?
        .map(|bytes| {
            bytes
                .map_err(|len| Unreadable::Length { len })
                .and_then(StoredPin::try_from)
        })
        .transpose()
        .map_err(Unread::Unreadable)
}

fn marker(namespace: &Nvs) -> Result<bool, Unread> {
    let mut buffer = [0; MARKER.len()];
    match nvs::blob(namespace, MARKER_NAME, &mut buffer).map_err(Unread::Marker)? {
        None => Ok(false),
        Some(Ok(value)) if value == MARKER => Ok(true),
        Some(_) => Err(Unread::MarkerValue),
    }
}

/// The gate as NVS has it at `now`, classified against `seed_entropy` on fused builds, the
/// console saying which of the three states it is in.
#[inline(never)]
pub fn read(namespace: &Nvs, seed_entropy: Option<&[u8]>, now: Duration) -> PinGate {
    let pin = stored(namespace);
    let marker = marker(namespace);
    [pin.as_ref().err(), marker.as_ref().err()]
        .into_iter()
        .flatten()
        .for_each(|error| log::warn!("{}", chain(error)));
    let gate = PinGate::from_nvs_with_policy(POLICY, &pin, &marker, seed_entropy, now);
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

/// Tells the gate of any lock `request` shows the UI to have made.
pub fn heard(gate: &mut PinGate, request: &Request) {
    if let Some(epoch) = epoch(request) {
        gate.lock(epoch);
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

const fn no_recovery(refusal: GateRefusal) -> NoRecovery {
    match refusal {
        GateRefusal::Damaged => NoRecovery::PinDamaged,
        GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoRecovery::Locked,
    }
}

const fn no_update(refusal: GateRefusal) -> NoUpdate {
    match refusal {
        GateRefusal::Damaged => NoUpdate::PinDamaged,
        GateRefusal::Locked | GateRefusal::Mandatory | GateRefusal::Unset => NoUpdate::Locked,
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

/// The answer to `request` if the gate keeps it from a node or from boot setup; `None` if it
/// goes through. [`set`] and [`remove`] check their own.
#[inline(never)]
#[expect(clippy::too_many_lines, reason = "one arm per request")]
pub fn refusal(gate: &PinGate, request: &Request) -> Option<Answer> {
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
        Request::SweepNow { ticket, .. } => Some(Answer::SweepTriggered {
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
        Request::UnlockSetup { ticket, .. } => Some(Answer::SetupUnlocked {
            outcome: Err(no_pin(refused)),
            ticket: *ticket,
        }),
        Request::Update { .. } => Some(Answer::Update(no_update(refused))),
    }
}

/// As [`refusal`], for the halted screen's buttons.
pub fn halted_refusal(gate: &PinGate, request: &Request) -> Option<Answer> {
    match request {
        Request::ForceTakeover { epoch, .. } | Request::StartFreshStore { epoch } => gate
            .check_gated(GateCheck::HaltedRecovery, *epoch)
            .err()
            .map(|refused| Answer::Recovery(no_recovery(refused))),
        Request::Setup { epoch } => gate
            .check_gated(GateCheck::HaltedWifi, *epoch)
            .err()
            .map(|refused| Answer::Setup(no_join(refused))),
        Request::Update { epoch } => gate
            .check_gated(GateCheck::HaltedUpdate, *epoch)
            .err()
            .map(|refused| Answer::Update(no_update(refused))),
        _ => None,
    }
}

fn write(namespace: &Nvs, key: &CStr, value: &[u8]) -> Result<(), NoPin> {
    nvs::put(namespace, key, value).map_err(|error| unwritten("writing", key, error))
}

fn erase(namespace: &Nvs, key: &str) -> Result<(), NoPin> {
    namespace
        .remove(key)
        .map(|_| ())
        .map_err(|error| unwritten("erasing", key, error))
}

fn unwritten(operation: &str, key: impl std::fmt::Debug, error: EspError) -> NoPin {
    let reason = format!("{operation} NVS key {NAMESPACE:?}/{key:?}: {error}");
    log::warn!("owner PIN: {reason}");
    NoPin::Write { reason }
}

/// Checks `pin`, its attempt counted on flash before anything is compared.
#[inline(never)]
pub fn verify(
    namespace: &Nvs,
    gate: &mut PinGate,
    epoch: PinEpoch,
    pin: &Pin,
    now: Duration,
) -> PinOutcome {
    match gate.begin_verify(now) {
        VerifyStep::Damaged => PinOutcome::Refused(NoPin::Damaged),
        VerifyStep::Locked { retry_after, .. } => PinOutcome::Locked { retry_after },
        VerifyStep::Verified => PinOutcome::Verified,
        VerifyStep::WriteAttempt {
            next_stored,
            write_marker,
        } => compare(namespace, gate, epoch, pin, now, &next_stored, write_marker)
            .unwrap_or_else(PinOutcome::Refused),
    }
}

fn compare(
    namespace: &Nvs,
    gate: &mut PinGate,
    epoch: PinEpoch,
    pin: &Pin,
    now: Duration,
    next_stored: &StoredPin,
    write_marker: bool,
) -> Result<PinOutcome, NoPin> {
    write(namespace, KEY, &next_stored.to_bytes())?;
    // Before the marker's write, so a failure there leaves the count in RAM as flash has it.
    gate.record_attempt_written(next_stored.clone());
    if write_marker {
        write(namespace, MARKER_KEY, &MARKER)?;
        gate.apply_marker_written();
    }
    let begun = Instant::now();
    let matched = next_stored.matches(pin);
    let ms = begun.elapsed().as_millis();
    match gate.finish_verify(matched, now) {
        None => Err(NoPin::Damaged),
        Some(FinishStep::ResetAttempts { zeroed_stored }) => {
            write(namespace, KEY, &zeroed_stored.to_bytes())?;
            gate.complete_unlock(epoch);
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

/// Binds `pending` to `seed_entropy` and writes `(a) pin -> (b) pin_on` before the caller writes
/// `seed0`, keeping RAM in lockstep with flash (spec 07, Fused profile).
pub fn write_bound_for_new_seed(
    namespace: &Nvs,
    gate: &mut PinGate,
    pending: &PendingPin,
    seed_entropy: &[u8],
) -> Result<(), String> {
    let bound = pending.stored.bind(seed_entropy);
    nvs::put(namespace, KEY, &bound.to_bytes())
        .map_err(|error| format!("writing NVS key {NAMESPACE:?}/{KEY:?}: {error}"))?;
    gate.apply_pin_written(bound, pending.epoch);
    nvs::put(namespace, MARKER_KEY, &MARKER)
        .map_err(|error| format!("writing NVS key {NAMESPACE:?}/{MARKER_KEY:?}: {error}"))?;
    gate.apply_marker_written();
    Ok(())
}

/// Verifies `seed_entropy` against the active bound PIN in RAM under [`PinPolicy::MandatoryBound`],
/// marking `gate` damaged on any mismatch to defeat live mid-session flash swaps.
pub fn verify_seed_binding(gate: &mut PinGate, seed_entropy: &[u8]) -> Result<(), NoPin> {
    if gate.verify_seed_binding(seed_entropy).is_err() {
        log::warn!("owner PIN: stored seed does not match active PIN binding tag");
        gate.mark_damaged();
        return Err(NoPin::Damaged);
    }
    Ok(())
}

/// Stores `pin` under a new salt, if the gate lets `epoch` set one and any pending auto-sweep
/// boot repair has persisted. Under [`PinPolicy::MandatoryBound`], verifies `seed0` against the
/// active RAM binding first and writes the new v2 bound PIN in one NVS commit.
#[inline(never)]
pub fn set(
    namespace: &Nvs,
    gate: &mut PinGate,
    sweep_state: &mut SweepPersistence,
    merchant_mode: bool,
    epoch: PinEpoch,
    pin: &Pin,
) -> Result<(), NoPin> {
    gate.check_gated(GateCheck::SetPin, epoch).map_err(no_pin)?;
    let pin_set = matches!(gate.status(Duration::ZERO), PinStatus::Set { .. });
    let decode_err = sweep_state
        .ensure_repaired(&sweep::SweepNvs(namespace), pin_set, merchant_mode)
        .map_err(|error| NoPin::Write {
            reason: sweep::io_reason(&error),
        })?;
    sweep::log_decode_error(decode_err);
    entropy::check().map_err(|off| NoPin::Entropy {
        reason: off.to_string(),
    })?;
    let salt = Salt::from(seed::draw::<16>());
    let begun = Instant::now();
    match POLICY {
        PinPolicy::MandatoryBound => {
            let stored_seed = match seed::read(namespace) {
                Ok(Some(found)) => found,
                Ok(None) => {
                    log::warn!("owner PIN: refusing ChangePin with no seed in NVS");
                    gate.mark_damaged();
                    return Err(NoPin::Damaged);
                }
                Err(error) => {
                    log::warn!("owner PIN: reading seed for ChangePin: {}", chain(&error));
                    gate.mark_damaged();
                    return Err(NoPin::Damaged);
                }
            };
            verify_seed_binding(gate, stored_seed.entropy.reveal())?;
            let stored = StoredPin::new_bound(
                pin,
                salt,
                Iterations::default(),
                stored_seed.entropy.reveal(),
            );
            let ms = begun.elapsed().as_millis();
            write(namespace, KEY, &stored.to_bytes())?;
            gate.apply_pin_written(stored, epoch);
            gate.apply_marker_written();
            log::info!("bound pin stored ({ms} ms)");
        }
        PinPolicy::Optional => {
            let stored = StoredPin::new(pin, salt, Iterations::default());
            let ms = begun.elapsed().as_millis();
            write(namespace, KEY, &stored.to_bytes())?;
            gate.apply_pin_written(stored, epoch);
            write(namespace, MARKER_KEY, &MARKER)?;
            gate.apply_marker_written();
            log::info!("pin stored ({ms} ms)");
        }
    }
    Ok(())
}

/// Disables any active auto-sweep record first, then erases the PIN, marker first, so a reset in
/// between leaves the PIN set and never leaves auto-sweep enabled without a PIN. Refused under
/// [`PinPolicy::MandatoryBound`].
#[inline(never)]
pub fn remove(
    namespace: &Nvs,
    gate: &mut PinGate,
    sweep_state: &mut SweepPersistence,
    epoch: PinEpoch,
    on_revoke: impl FnOnce(),
) -> Result<(), NoPin> {
    gate.check_gated(GateCheck::RemovePin, epoch)
        .map_err(no_pin)?;
    on_revoke();
    let decode_err = sweep_state
        .disable_before_transition(&sweep::SweepNvs(namespace))
        .map_err(|error| NoPin::Write {
            reason: sweep::io_reason(&error),
        })?;
    sweep::log_decode_error(decode_err);
    erase(namespace, MARKER_NAME)?;
    gate.apply_marker_erased();
    erase(namespace, KEY_NAME)?;
    gate.apply_pin_erased();
    log::info!("pin removed");
    Ok(())
}

/// Shows onboarding's PIN screen until a PIN is stored (or staged in RAM on fused builds) or
/// skipped (unfused only), or Back is tapped.
#[inline(never)]
pub(crate) fn offer(
    backer: &Backer,
    reporter: &Reporter,
    namespace: &Nvs,
    gate: &mut PinGate,
    sweep_state: &mut SweepPersistence,
    pending: &mut Option<PendingPin>,
    boot: &Boot,
) -> Result<Step, Stopped> {
    reporter.report(Report::Onboarding(OnboardingStep::Pin));
    loop {
        let Some(request) = backer.request(crate::POLL)? else {
            continue;
        };
        heard(gate, &request);
        let (answer, ended) = match request {
            Request::BackToCurrency => return Ok(Step::Back),
            // Second taps on the screens before this one.
            Request::ChooseCurrency(_) | Request::ChooseMode(_) => continue,
            Request::SetPin { epoch, pin, ticket } => {
                let outcome = match POLICY {
                    PinPolicy::MandatoryBound => entropy::check()
                        .map_err(|off| NoPin::Entropy {
                            reason: off.to_string(),
                        })
                        .map(|()| {
                            let salt = Salt::from(seed::draw::<16>());
                            let begun = Instant::now();
                            let stored = StoredPin::new(&pin, salt, Iterations::default());
                            let ms = begun.elapsed().as_millis();
                            *pending = Some(PendingPin { epoch, stored });
                            log::info!("onboarding pin staged in RAM ({ms} ms)");
                        }),
                    PinPolicy::Optional => {
                        let outcome = set(namespace, gate, sweep_state, true, epoch, &pin);
                        boot.publish_pin(gate);
                        outcome
                    }
                };
                let ended = outcome.is_ok();
                (Answer::PinSet { outcome, ticket }, ended)
            }
            Request::SkipPin if POLICY == PinPolicy::Optional => return Ok(Step::Done),
            Request::SkipPin => (Answer::Saved(Err(NoSave::Locked)), false),
            other => (seed::elsewhere(&other), false),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
        if ended {
            return Ok(Step::Done);
        }
    }
}
