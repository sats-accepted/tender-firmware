//! Spec 03: the seed NVS keeps, and the boot's side of seed setup, the imports it stores.

use core::ffi::CStr;

use emlit_esp32p4::ui::{Backer, Stopped};
use emlit_seed::{Backup, Entropy, STORED_MAX, Stored, Unreadable};
use emlit_ui::{Answer, NoAddress, NoJoin, NoScan, NoStore, Request, Unsent, chain};
use esp_idf_svc::hal::reset;
use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;

use crate::nvs;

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

/// Answers the seed screens; an import restarts the board, so it returns only why the UI
/// stopped.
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
            Request::Address => Answer::Address(Err(NoAddress::Node {
                reason: "the node has not started: the boot waits on seed setup".to_owned(),
            })),
            Request::Import(entropy) => import(namespace, &entropy, &zero),
            Request::Join(_) => Answer::Join(NoJoin::Unsent(Unsent::Closed)),
            Request::Scan => Answer::Scan(Err(NoScan::Unsent(Unsent::Closed))),
            Request::Setup => Answer::Setup(NoJoin::Unsent(Unsent::Closed)),
        };
        if let Err(error) = backer.answer(answer) {
            log::warn!("answering the UI: {error}");
        }
    }
}

/// Zeroes the restart count, stores `entropy` with its backup acknowledged unless the slot
/// already holds it, and restarts; the answer is why it could not. A slot holding another seed
/// refuses.
fn import(
    namespace: &EspNvs<NvsDefault>,
    entropy: &Entropy,
    zero: impl Fn() -> Result<(), EspError>,
) -> Answer {
    let stored = Stored {
        backup: Backup::Acknowledged,
        entropy: entropy.clone(),
    };
    let held = match read(namespace) {
        Ok(Some(held)) if held != stored => {
            log::warn!("refusing to store a seed over another");
            return Answer::Import(NoStore::Differs);
        }
        Ok(held) => held,
        Err(error) => {
            return Answer::Import(NoStore::Store {
                reason: chain(&error),
            });
        }
    };
    let written = zero()
        .map_err(|error| format!("clearing the count of boot restarts: {error}"))
        .and_then(|()| {
            if held.is_some() {
                log::info!("the seed is already stored; restarting");
                return Ok(());
            }
            log::info!(
                "storing a seed of {} words, then restarting",
                entropy.words()
            );
            nvs::put(namespace, KEY, &Vec::from(&stored))
                .map_err(|error| format!("writing the seed to NVS: {error}"))
        });
    match written {
        Ok(()) => reset::restart(),
        Err(reason) => Answer::Import(NoStore::Store { reason }),
    }
}
