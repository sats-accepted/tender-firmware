//! Spec 03: the seed NVS keeps, and the boot's side of seed setup, the seeds it creates and the
//! imports and acknowledgements it stores.

use core::ffi::CStr;

use esp_idf_svc::hal::reset;
use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use tender_fw_esp32p4::ui::{Backer, Stopped};
use tender_fw_seed::slot::{self, Create, Refusal, Store, Storing};
use tender_fw_seed::words::Count;
use tender_fw_seed::{Backup, Entropy, STORED_MAX, Stored, Unreadable};
use tender_fw_ui::{
    Answer, Elsewhere, FeeEstimate, NoActivity, NoAddress, NoCreate, NoInvoice, NoJoin, NoParse,
    NoPin, NoSave, NoScan, NoSend, NoStore, NoUpdate, PinOutcome, Request, chain,
};

use tender_fw_board::nvs::{self, NAMESPACE};

use crate::entropy;

/// The NVS key of the seed in slot 0.
pub const KEY: &CStr = c"seed0";

const NAME: &str = match KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("seed::KEY is not UTF-8"),
};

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

/// Why seed setup ended without a restart.
pub enum Left {
    /// Back to the welcome screen, with no seed stored.
    Back,
    Stopped(Stopped),
}

/// Answers the seed screens until one goes back to the welcome screen; an import or an
/// acknowledgement restarts the board.
pub fn wait(
    backer: &Backer,
    namespace: &EspNvs<NvsDefault>,
    zero: impl Fn() -> Result<(), EspError>,
) -> Left {
    loop {
        let request = match backer.request(crate::POLL) {
            Err(stopped) => return Left::Stopped(stopped),
            Ok(None) => continue,
            Ok(Some(request)) => request,
        };
        let answer = match request {
            Request::Acknowledge(entropy) => {
                Answer::Acknowledge(store(namespace, &Store::Acknowledge(entropy), &zero))
            }
            // A Create given up on may have stored a seed, which only its backup screen may leave.
            Request::BackToWelcome => match read(namespace) {
                Ok(None) => return Left::Back,
                Ok(Some(_)) => {
                    log::warn!("refusing to leave seed setup: a seed is stored");
                    continue;
                }
                Err(error) => {
                    log::warn!("refusing to leave seed setup: {}", chain(&error));
                    continue;
                }
            },
            Request::Create(count) => Answer::Create(create(namespace, count)),
            Request::Import(entropy) => {
                Answer::Import(store(namespace, &Store::Import(entropy), &zero))
            }
            // Only the running node's screens ask for it.
            Request::SaveTimeZone { .. } => continue,
            other => elsewhere(&other),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// The refusal of a request while the boot waits on seed setup, the welcome screen or
/// onboarding.
pub fn elsewhere(request: &Request) -> Answer {
    let here = Elsewhere::SeedSetup;
    match request {
        Request::Acknowledge(_) => Answer::Acknowledge(NoStore::Elsewhere(here)),
        Request::Activity { ticket, .. } => Answer::Activity {
            page: Err(NoActivity::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::Address => Answer::Address(Err(NoAddress::Elsewhere(here))),
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SkipPin => Answer::Saved(Err(NoSave::Elsewhere(here))),
        Request::Create(_) => Answer::Create(Err(NoCreate::Elsewhere(here))),
        Request::EstimateFee { ticket, .. } => Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket: *ticket,
        },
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
        Request::RemovePin { ticket, .. } => Answer::PinRemoved {
            outcome: Err(NoPin::Elsewhere(here)),
            ticket: *ticket,
        },
        Request::SaveTimeZone { .. } => Answer::Saved(Err(NoSave::Elsewhere(here))),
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
/// whatever `count`, as the next boot would show it.
fn create(namespace: &EspNvs<NvsDefault>, count: Count) -> Result<Entropy, NoCreate> {
    let held = read(namespace).map_err(|error| NoCreate::Read {
        reason: chain(&error),
    })?;
    match slot::create(held.as_ref()) {
        Create::Draw => generate(namespace, count),
        Create::Refused => {
            log::warn!("refusing to create a seed over another");
            Err(NoCreate::Stored)
        }
        Create::Show(entropy) => {
            log::info!("a seed is already stored with its backup shown; showing it");
            Ok(entropy)
        }
    }
}

/// Draws and stores a seed of `count` words, its backup shown, once the RNG's source reads on.
fn generate(namespace: &EspNvs<NvsDefault>, count: Count) -> Result<Entropy, NoCreate> {
    entropy::check().map_err(|off| NoCreate::Off {
        reason: off.to_string(),
    })?;
    let entropy = match count {
        Count::Twelve => Entropy::Twelve(draw()),
        Count::TwentyFour => Entropy::TwentyFour(draw()),
    };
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

/// Zeroes the restart count, writes what `store` asks of the slot and restarts, or says why not.
fn store(
    namespace: &EspNvs<NvsDefault>,
    store: &Store,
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
    let written = zero()
        .map_err(|error| NoStore::Count {
            reason: error.to_string(),
        })
        .and_then(|()| {
            let Some(stored) = write else {
                log::info!("the seed is already stored acknowledged; restarting");
                return Ok(());
            };
            log::info!(
                "storing a seed of {} words, backup acknowledged, then restarting",
                stored.entropy.words()
            );
            nvs::put(namespace, KEY, &Vec::from(&stored)).map_err(|error| NoStore::Write {
                reason: error.to_string(),
            })
        });
    match written {
        Ok(()) => reset::restart(),
        Err(refused) => refused,
    }
}
