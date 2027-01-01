//! Spec 03: the seed NVS keeps, and the boot's side of seed setup, the seeds it creates and the
//! imports and acknowledgements it stores.

use core::ffi::CStr;

use esp_idf_svc::hal::reset;
use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use tender_fw_boot::opening::Marker;
use tender_fw_esp32p4::ui::{Backer, Reporter, Stopped};
use tender_fw_pin::{PinGate, PinPolicy};
use tender_fw_runtime::config::LoadedConfig;
use tender_fw_runtime::node;
use tender_fw_seed::slot::{self, Create, Refusal, Store, Storing, Unowed};
use tender_fw_seed::words::Count;
use tender_fw_seed::{Backup, Entropy, STORED_MAX, Stored, Unreadable};
use tender_fw_ui::{
    Answer, Elsewhere, FeeEstimate, NoActivity, NoAddress, NoBackup, NoCreate, NoInvoice, NoJoin,
    NoParse, NoPin, NoRecovery, NoSave, NoScan, NoSend, NoStore, NoUpdate, OnboardingStep,
    PinOutcome, Report, Request, chain,
};

use tender_fw_board::nvs::{self, NAMESPACE};

use crate::{Boot, entropy, freshness, pin};

/// The NVS key of the seed in slot 0.
pub const KEY: &CStr = c"seed0";

const NAME: &str = match KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("seed::KEY is not UTF-8"),
};

/// The NVS key that says a shop till put off backing up the seed in slot 0.
const MARKER_KEY: &CStr = c"seed_bak";
const MARKER_NAME: &str = match MARKER_KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("seed::MARKER_KEY is not UTF-8"),
};
const PENDING: [u8; 1] = [1];

/// Why the stored seed could not be read; never its absence.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    #[error("reading the seed from NVS key {NAMESPACE:?}/{NAME:?}")]
    Read(#[source] EspError),
    #[error("the seed in NVS key {NAMESPACE:?}/{NAME:?} does not parse")]
    Unreadable(#[source] Unreadable),
}

/// The seed NVS holds, if any.
pub fn read(namespace: &EspNvs<NvsDefault>) -> Result<Option<Stored>, Unread> {
    let mut buffer = [0; STORED_MAX];
    nvs::blob(namespace, NAME, &mut buffer)
        .map_err(Unread::Read)?
        .map(|bytes| {
            bytes
                .map_err(|len| Unreadable::Long { len })
                .and_then(Stored::try_from)
        })
        .transpose()
        .map_err(Unread::Unreadable)
}

/// The deferred backup's marker, the console saying why where it does not read.
pub fn marker(namespace: &EspNvs<NvsDefault>) -> Marker {
    let mut buffer = [0; PENDING.len()];
    match nvs::blob(namespace, MARKER_NAME, &mut buffer) {
        Ok(None) => Marker::Absent,
        Ok(Some(Ok(value))) if value == PENDING => Marker::Pending,
        Ok(Some(_)) => {
            log::warn!("NVS key {NAMESPACE:?}/{MARKER_NAME:?} is not the value written");
            Marker::Unreadable
        }
        Err(error) => {
            log::warn!("reading NVS key {NAMESPACE:?}/{MARKER_NAME:?}: {error}");
            Marker::Unreadable
        }
    }
}

/// Erases the deferred backup's marker, saying why it could not.
pub fn erase_marker(namespace: &EspNvs<NvsDefault>) -> Result<(), String> {
    namespace.remove(MARKER_NAME).map(|_| ()).map_err(|error| {
        let reason = format!("erasing NVS key {NAMESPACE:?}/{MARKER_NAME:?}: {error}");
        log::warn!("{reason}");
        reason
    })
}

/// Why seed setup ended without a restart.
pub enum Left {
    /// Back to the welcome screen, with no seed stored.
    Back,
    Stopped(Stopped),
}

/// Answers the seed screens until one goes back to the welcome screen; an import or an
/// acknowledgement restarts the board. While `locked` holds the seed whose words the owner PIN
/// guards, only a PIN check is served, and a match reports the words.
pub(crate) fn wait(
    backer: &Backer,
    namespace: &EspNvs<NvsDefault>,
    config: &LoadedConfig,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    mut locked: Option<Entropy>,
    boot: &Boot,
) -> Left {
    let zero = || boot.zero();
    loop {
        let request = match backer.request(crate::POLL) {
            Err(stopped) => return Left::Stopped(stopped),
            Ok(None) => continue,
            Ok(Some(request)) => request,
        };
        pin::heard(gate, &request);
        let mut unlocked = None;
        let answer = match request {
            Request::VerifyPin { epoch, pin, ticket } if locked.is_some() => {
                let outcome = pin::verify(namespace, gate, epoch, &pin, boot.mono());
                boot.publish_pin(gate);
                if outcome == PinOutcome::Verified {
                    unlocked = locked.take();
                }
                Answer::PinVerified { outcome, ticket }
            }
            other if locked.is_some() => elsewhere(&other),
            Request::Acknowledge(entropy) => Answer::Acknowledge(store(
                namespace,
                &Store::Acknowledge(entropy),
                gate,
                pending_pin,
                boot,
                zero,
            )),
            // A Create given up on may have stored a seed, which only its backup screen may leave.
            Request::BackToWelcome => match read(namespace) {
                Ok(None) => {
                    *pending_pin = None;
                    return Left::Back;
                }
                Ok(Some(_)) => {
                    log::warn!("refusing to leave seed setup: a seed is stored");
                    continue;
                }
                Err(error) => {
                    log::warn!("refusing to leave seed setup: {}", chain(&error));
                    continue;
                }
            },
            Request::Create(count) => {
                Answer::Create(create(namespace, config, count, gate, pending_pin, boot))
            }
            Request::Import(entropy) => Answer::Import(store(
                namespace,
                &Store::Import(entropy),
                gate,
                pending_pin,
                boot,
                zero,
            )),
            // Only the running node's screens ask for it.
            Request::SaveTimeZone { .. } => continue,
            other => elsewhere(&other),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
        if let Some(entropy) = unlocked {
            boot.reporter.report(Report::Seed {
                backup: Some(entropy),
            });
        }
    }
}

/// Shows onboarding's wallet screens until Back is tapped with no seed stored; a confirmed
/// backup, a put off one and an import restart the board.
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "onboarding wallet loop coordinates UI, NVS, config, PIN gate, and pending PIN"
)]
pub(crate) fn onboard(
    backer: &Backer,
    reporter: &Reporter,
    namespace: &EspNvs<NvsDefault>,
    config: &LoadedConfig,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    boot: &Boot,
    zero: impl Fn() -> Result<(), EspError> + Copy,
) -> Result<(), Stopped> {
    reporter.report(Report::Onboarding(OnboardingStep::Wallet));
    loop {
        let answer = match backer.request(crate::POLL)? {
            // The others are second taps on the screens before this one.
            None | Some(Request::ChooseCurrency(_) | Request::ChooseMode(_) | Request::SkipPin) => {
                continue;
            }
            Some(Request::BackToCurrency) => match read(namespace) {
                Ok(None) => return Ok(()),
                Ok(Some(_)) => {
                    log::warn!("refusing to step back from the wallet: a seed is stored");
                    continue;
                }
                Err(error) => {
                    log::warn!("refusing to step back from the wallet: {}", chain(&error));
                    continue;
                }
            },
            Some(Request::ConfirmSeedBackup(entropy)) => Answer::Acknowledge(store(
                namespace,
                &Store::Acknowledge(entropy),
                gate,
                pending_pin,
                boot,
                zero,
            )),
            Some(Request::CreateMerchantSeed) => Answer::Create(create_merchant(
                namespace,
                config,
                gate,
                pending_pin,
                boot,
                zero,
            )),
            Some(Request::FinishOnboarding) => Answer::Acknowledge(finish(namespace, zero)),
            Some(Request::Import(entropy)) => Answer::Import(store(
                namespace,
                &Store::Import(entropy),
                gate,
                pending_pin,
                boot,
                zero,
            )),
            Some(other) => elsewhere(&other),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// The seed whose backup is owed, for the running board's Back up seed. On fused builds, verifies
/// the seed against the active RAM PIN binding tag first to defeat live flash swaps.
#[inline(never)]
pub(crate) fn owed(
    namespace: &EspNvs<NvsDefault>,
    gate: &mut PinGate,
    boot: &Boot,
) -> Result<Entropy, NoBackup> {
    let held = backup_slot(namespace)?;
    let entropy = slot::owed(held.as_ref())
        .cloned()
        .map_err(|unowed| refused("show the seed's words", unowed))?;
    if pin::verify_seed_binding(gate, entropy.reveal()).is_err() {
        boot.publish_pin(gate);
        return Err(NoBackup::PinDamaged);
    }
    Ok(entropy)
}

/// Stores the backup of `entropy` as acknowledged, the node running on, then erases the marker,
/// a failure of which is left to the next boot.
#[inline(never)]
pub fn confirm(namespace: &EspNvs<NvsDefault>, entropy: &Entropy) -> Result<(), NoBackup> {
    let held = backup_slot(namespace)?;
    let stored = slot::confirm(held.as_ref(), entropy)
        .map_err(|unowed| refused("confirm the seed's backup", unowed))?;
    log::info!("storing the seed's backup as acknowledged");
    nvs::put(namespace, KEY, &Vec::from(&stored)).map_err(|error| {
        let reason = error.to_string();
        log::warn!("writing the acknowledged seed to NVS key {NAMESPACE:?}/{NAME:?}: {reason}");
        NoBackup::Write { reason }
    })?;
    erase_marker(namespace).ok();
    Ok(())
}

fn backup_slot(namespace: &EspNvs<NvsDefault>) -> Result<Option<Stored>, NoBackup> {
    read(namespace).map_err(|error| {
        let reason = chain(&error);
        log::warn!("{reason}");
        NoBackup::Read { reason }
    })
}

fn refused(operation: &str, unowed: Unowed) -> NoBackup {
    let refusal = match unowed {
        Unowed::Absent => NoBackup::Absent,
        Unowed::Acknowledged => NoBackup::Acknowledged,
        Unowed::Differs => NoBackup::Differs,
    };
    log::warn!("refusing to {operation}: {refusal}");
    refusal
}

/// Restarts into the node with the backup put off, or says why the seed is not so recorded.
fn finish(namespace: &EspNvs<NvsDefault>, zero: impl Fn() -> Result<(), EspError>) -> NoStore {
    let held = match read(namespace) {
        Ok(held) => held,
        Err(error) => {
            return NoStore::Read {
                reason: chain(&error),
            };
        }
    };
    match held {
        None => return NoStore::Absent,
        Some(Stored {
            backup: Backup::Shown,
            ..
        }) if marker(namespace) == Marker::Pending => {}
        Some(_) => return NoStore::NotDeferred,
    }
    match zero() {
        Ok(()) => {
            log::info!("seed backup put off; restarting");
            reset::restart()
        }
        Err(error) => NoStore::Count {
            reason: error.to_string(),
        },
    }
}

/// The refusal of a request while the boot waits on seed setup, the welcome screen or
/// onboarding.
#[expect(clippy::too_many_lines, reason = "one arm per request")]
pub fn elsewhere(request: &Request) -> Answer {
    let here = Elsewhere::SeedSetup;
    match request {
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
        | Request::CancelSweepResolve
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SaveTimeZone { .. }
        | Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. }
        | Request::SkipPin => Answer::Saved(Err(NoSave::Elsewhere(here))),
        Request::BumpOnchain { ticket, .. } => Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::NotServing),
            ticket: *ticket,
        },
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
        Request::ReadBump { ticket, .. } => Answer::BumpRead {
            outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotServing),
            ticket: *ticket,
        },
        Request::ReadSeedForBackup { .. } => Answer::SeedForBackup(Err(NoBackup::Elsewhere(here))),
        Request::ReadSweep { ticket, .. } => Answer::SweepState {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::RemovePin { ticket, .. } => Answer::PinRemoved {
            outcome: Err(NoPin::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Answer::SweepChanged {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::ResolveSweep { ticket, .. } => Answer::SweepResolved {
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(here)),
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
            outcome: Err(tender_fw_ui::NoSweep::Elsewhere(here)),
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
    }
}

/// Draws a seed of `count` words once the RNG's entropy source reads on, stores it with its
/// backup shown, and answers with it; a slot already holding a shown seed answers with that one,
/// whatever `count`, as the next boot would show it. A marker a shop till left is erased first,
/// or the next boot would start the node on a seed whose words this wallet still owes.
fn create(
    namespace: &EspNvs<NvsDefault>,
    config: &LoadedConfig,
    count: Count,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    boot: &Boot,
) -> Result<Entropy, NoCreate> {
    let held = held(namespace)?;
    match slot::create(held.as_ref()) {
        Create::Draw => {
            erase_marker(namespace).map_err(|reason| NoCreate::Write { reason })?;
            generate(namespace, config, count, gate, pending_pin, boot)
        }
        Create::Refused => {
            log::warn!("refusing to create a seed over another");
            Err(NoCreate::Stored)
        }
        Create::Show(entropy) => {
            if let Err(error) = pin::verify_seed_binding(gate, entropy.reveal()) {
                boot.publish_pin(gate);
                log::warn!("refusing to show stored seed: {error}");
                return Err(NoCreate::Read {
                    reason: error.to_string(),
                });
            }
            erase_marker(namespace).map_err(|reason| NoCreate::Write { reason })?;
            log::info!("a seed is already stored with its backup shown; showing it");
            Ok(entropy)
        }
    }
}

/// As [`create`] for a shop till: 12 words, the restart count zeroed first, and the marker
/// written before the seed, so that no reset leaves the seed without it.
fn create_merchant(
    namespace: &EspNvs<NvsDefault>,
    config: &LoadedConfig,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    boot: &Boot,
    zero: impl Fn() -> Result<(), EspError>,
) -> Result<Entropy, NoCreate> {
    zero().map_err(|error| NoCreate::Count {
        reason: error.to_string(),
    })?;
    let held = held(namespace)?;
    match slot::create(held.as_ref()) {
        Create::Draw => {
            if pin::POLICY == PinPolicy::MandatoryBound && pending_pin.is_none() {
                return Err(NoCreate::PinRequired);
            }
            let entropy = fresh(Count::Twelve)?;
            nvs::put(namespace, MARKER_KEY, &PENDING).map_err(|error| NoCreate::Write {
                reason: error.to_string(),
            })?;
            keep(namespace, config, entropy, gate, pending_pin, boot)
        }
        Create::Refused => {
            log::warn!("refusing to create a seed over another");
            Err(NoCreate::Stored)
        }
        Create::Show(entropy) => {
            if let Err(error) = pin::verify_seed_binding(gate, entropy.reveal()) {
                boot.publish_pin(gate);
                log::warn!("refusing to show stored seed: {error}");
                return Err(NoCreate::Read {
                    reason: error.to_string(),
                });
            }
            log::info!("a seed is already stored with its backup shown; answering with it");
            Ok(entropy)
        }
    }
}

fn held(namespace: &EspNvs<NvsDefault>) -> Result<Option<Stored>, NoCreate> {
    read(namespace).map_err(|error| NoCreate::Read {
        reason: chain(&error),
    })
}

/// Draws and stores a seed of `count` words, its backup shown, once the RNG's source reads on.
fn generate(
    namespace: &EspNvs<NvsDefault>,
    config: &LoadedConfig,
    count: Count,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    boot: &Boot,
) -> Result<Entropy, NoCreate> {
    if pin::POLICY == PinPolicy::MandatoryBound && pending_pin.is_none() {
        return Err(NoCreate::PinRequired);
    }
    keep(namespace, config, fresh(count)?, gate, pending_pin, boot)
}

/// A seed of `count` words from the RNG, once its source reads on.
fn fresh(count: Count) -> Result<Entropy, NoCreate> {
    entropy::check().map_err(|off| NoCreate::Off {
        reason: off.to_string(),
    })?;
    Ok(match count {
        Count::Twelve => Entropy::Twelve(draw()),
        Count::TwentyFour => Entropy::TwentyFour(draw()),
    })
}

/// Stores `entropy` in the slot, its backup shown. The new-store request and (on fused builds)
/// bound v2 `pin` -> `pin_on` go before `seed0`, so no reset leaves a new seed without them.
fn keep(
    namespace: &EspNvs<NvsDefault>,
    config: &LoadedConfig,
    entropy: Entropy,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    boot: &Boot,
) -> Result<Entropy, NoCreate> {
    let identity = node::store_identity(&entropy, config).map_err(|error| NoCreate::NewStore {
        reason: chain(&error),
    })?;
    freshness::request_new_store(namespace, &identity).map_err(|error| NoCreate::NewStore {
        reason: error.to_string(),
    })?;
    if pin::POLICY == PinPolicy::MandatoryBound {
        let pending = pending_pin.as_ref().ok_or(NoCreate::PinRequired)?;
        pin::write_bound_for_new_seed(namespace, gate, pending, entropy.reveal())
            .map_err(|reason| NoCreate::Write { reason })?;
    }
    log::info!(
        "storing a new seed of {} words, backup shown",
        entropy.words()
    );
    let stored = Stored {
        backup: Backup::Shown,
        entropy,
    };
    nvs::put(namespace, KEY, &Vec::from(&stored)).map_err(|error| NoCreate::Write {
        reason: error.to_string(),
    })?;
    if pin::POLICY == PinPolicy::MandatoryBound {
        *pending_pin = None;
        boot.publish_pin(gate);
    }
    Ok(stored.entropy)
}

/// `N` bytes from the RNG alone, never another source (spec 03, Generating).
pub(crate) fn draw<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // SAFETY: `bytes` is valid for writes of `N` bytes, the length passed (ESP-IDF v5.5.2
    // `components/esp_hw_support/include/esp_random.h:43`).
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    unsafe {
        esp_idf_svc::sys::esp_fill_random(bytes.as_mut_ptr().cast(), N);
    }
    bytes
}

/// Zeroes the restart count, writes what `store` asks of the slot, and restarts.
fn store(
    namespace: &EspNvs<NvsDefault>,
    store: &Store,
    gate: &mut PinGate,
    pending_pin: &mut Option<pin::PendingPin>,
    boot: &Boot,
    zero: impl Fn() -> Result<(), EspError>,
) -> NoStore {
    let held = match read(namespace) {
        Ok(held) => held,
        Err(error) => {
            return NoStore::Read {
                reason: chain(&error),
            };
        }
    };
    let write = match slot::store(held.as_ref(), store) {
        Storing::Held => None,
        Storing::Refused(Refusal::Absent) => {
            log::warn!("refusing to acknowledge a backup: no seed is stored");
            return NoStore::Absent;
        }
        Storing::Refused(Refusal::Differs) => {
            log::warn!("refusing to store a seed over another");
            return NoStore::Differs;
        }
        Storing::Write(stored) => Some(stored),
    };
    let is_empty_import = held.is_none() && matches!(store, Store::Import(_));
    if pin::POLICY == PinPolicy::MandatoryBound {
        if is_empty_import {
            if pending_pin.is_none() {
                return NoStore::PinRequired;
            }
        } else if let Some(existing) = held.as_ref()
            && pin::verify_seed_binding(gate, existing.entropy.reveal()).is_err()
        {
            boot.publish_pin(gate);
            return NoStore::PinDamaged;
        }
    }
    let written = zero()
        .map_err(|error| NoStore::Count {
            reason: error.to_string(),
        })
        .and_then(|()| {
            let Some(stored) = write else {
                log::info!("the seed is already stored acknowledged; restarting");
                return Ok(());
            };
            if pin::POLICY == PinPolicy::MandatoryBound && is_empty_import {
                let pending = pending_pin.as_ref().ok_or(NoStore::PinRequired)?;
                pin::write_bound_for_new_seed(namespace, gate, pending, stored.entropy.reveal())
                    .map_err(|reason| NoStore::Write { reason })?;
            }
            log::info!(
                "storing a seed of {} words, backup acknowledged, then restarting",
                stored.entropy.words()
            );
            nvs::put(namespace, KEY, &Vec::from(&stored)).map_err(|error| NoStore::Write {
                reason: error.to_string(),
            })?;
            if pin::POLICY == PinPolicy::MandatoryBound && is_empty_import {
                *pending_pin = None;
                boot.publish_pin(gate);
            }
            Ok(())
        });
    match written {
        Ok(()) => {
            erase_marker(namespace).ok();
            reset::restart()
        }
        Err(refused) => refused,
    }
}
