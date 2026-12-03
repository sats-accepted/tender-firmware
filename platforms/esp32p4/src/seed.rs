//! Spec 03: the seed NVS keeps, and the boot's side of seed setup, the seeds it creates and the
//! imports and acknowledgements it stores.

use core::ffi::CStr;

use emlit_esp32p4::ui::{Backer, Stopped};
use emlit_seed::words::Count;
use emlit_seed::{Backup, Entropy, STORED_MAX, Stored, Unreadable};
use emlit_ui::{Answer, NoAddress, NoCreate, NoJoin, NoScan, NoStore, Request, Unsent, chain};
use esp_idf_svc::hal::reset;
use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;

use crate::{entropy, nvs};

/// The NVS key of the seed in slot 0.
pub const KEY: &CStr = c"seed0";

const NAME: &str = match KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("seed::KEY is not UTF-8"),
};

/// Why the stored seed could not be read; never its absence.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    #[error("reading the seed from NVS key {:?}/{NAME:?}", crate::NAMESPACE)]
    Read(#[source] EspError),
    #[error("the seed in NVS key {:?}/{NAME:?} does not parse", crate::NAMESPACE)]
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

/// Answers the seed screens; an import or an acknowledgement restarts the board, so it returns
/// only why the UI stopped.
pub fn wait(
    backer: &Backer,
    namespace: &EspNvs<NvsDefault>,
    zero: impl Fn() -> Result<(), EspError>,
) -> Stopped {
    loop {
        let request = match backer.request(crate::POLL) {
            Err(stopped) => return stopped,
            Ok(None) => continue,
            Ok(Some(request)) => request,
        };
        let answer = match request {
            Request::Acknowledge(entropy) => {
                Answer::Acknowledge(store(namespace, entropy, Over::Shown, &zero))
            }
            Request::Address => Answer::Address(Err(NoAddress::Node {
                reason: "the node has not started: the boot waits on seed setup".to_owned(),
            })),
            Request::Create(count) => Answer::Create(create(namespace, count)),
            Request::Import(entropy) => {
                Answer::Import(store(namespace, entropy, Over::Empty, &zero))
            }
            Request::Join(_) => Answer::Join(NoJoin::Unsent(Unsent::Closed)),
            Request::Scan => Answer::Scan(Err(NoScan::Unsent(Unsent::Closed))),
            Request::Setup => Answer::Setup(NoJoin::Unsent(Unsent::Closed)),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// Draws a seed of `count` words once the RNG's entropy source reads on, stores it with its
/// backup shown, and answers with it; a slot already holding a shown seed answers with that one,
/// whatever `count`, as the next boot would show it.
fn create(namespace: &EspNvs<NvsDefault>, count: Count) -> Result<Entropy, NoCreate> {
    match read(namespace) {
        Err(error) => {
            return Err(NoCreate::Read {
                reason: chain(&error),
            });
        }
        Ok(Some(Stored {
            backup: Backup::Shown,
            entropy,
        })) => {
            log::info!("a seed is already stored with its backup shown; showing it");
            return Ok(entropy);
        }
        Ok(Some(_)) => {
            log::warn!("refusing to create a seed over another");
            return Err(NoCreate::Stored);
        }
        Ok(None) => {}
    }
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
    nvs::put(namespace, KEY, &Vec::from(&stored)).map_err(|error| NoCreate::Store {
        reason: format!("writing the seed to NVS: {error}"),
    })?;
    Ok(stored.entropy)
}

/// `N` bytes from the RNG alone, never another source (spec 03, Generating).
fn draw<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // SAFETY: `bytes` is valid for writes of `N` bytes, the length passed (ESP-IDF v5.5.2
    // `components/esp_hw_support/include/esp_random.h:43`).
    #[allow(unsafe_code)]
    unsafe {
        esp_idf_svc::sys::esp_fill_random(bytes.as_mut_ptr().cast(), N);
    }
    bytes
}

/// What the slot must hold for a store to write: nothing for an import, the same entropy with
/// its backup shown for an acknowledgement.
#[derive(Clone, Copy)]
enum Over {
    Empty,
    Shown,
}

/// Zeroes the restart count, stores `entropy` with its backup acknowledged, and restarts;
/// returns only why it could not. A slot already holding the acknowledged seed is not written
/// again; one holding anything but what `over` names refuses.
fn store(
    namespace: &EspNvs<NvsDefault>,
    entropy: Entropy,
    over: Over,
    zero: impl Fn() -> Result<(), EspError>,
) -> NoStore {
    let stored = Stored {
        backup: Backup::Acknowledged,
        entropy,
    };
    let held = match read(namespace) {
        Ok(held) => held,
        Err(error) => {
            return NoStore::Store {
                reason: chain(&error),
            };
        }
    };
    let write = match (held, over) {
        (Some(held), _) if held == stored => false,
        (None, Over::Empty) => true,
        (Some(held), Over::Shown)
            if held.backup == Backup::Shown && held.entropy == stored.entropy =>
        {
            true
        }
        (None, Over::Shown) => {
            log::warn!("refusing to acknowledge a backup: no seed is stored");
            return NoStore::Absent;
        }
        (Some(_), Over::Empty | Over::Shown) => {
            log::warn!("refusing to store a seed over another");
            return NoStore::Differs;
        }
    };
    let written = zero()
        .map_err(|error| format!("clearing the count of boot restarts: {error}"))
        .and_then(|()| {
            if !write {
                log::info!("the seed is already stored acknowledged; restarting");
                return Ok(());
            }
            log::info!(
                "storing a seed of {} words, backup acknowledged, then restarting",
                stored.entropy.words()
            );
            nvs::put(namespace, KEY, &Vec::from(&stored))
                .map_err(|error| format!("writing the seed to NVS: {error}"))
        });
    match written {
        Ok(()) => reset::restart(),
        Err(reason) => NoStore::Store { reason },
    }
}
