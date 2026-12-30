//! Spec 04, Versions: this image's version against the floor.

use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;
use tender_fw_board::floor::{self, KEY, NAME, Unread};
use tender_fw_board::nvs::{self, NAMESPACE};
use tender_fw_update::{Floor, ParseVersionError, Version};

/// Why this version may not run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "this is version {running}, and {floor} has run on this board: install {floor} or newer"
    )]
    Below { floor: Version, running: Version },
    #[error("this image's own version does not parse")]
    Running(#[source] ParseVersionError),
    #[error(transparent)]
    Unread(#[from] Unread),
    #[error("storing version {running} in NVS key {NAMESPACE:?}/{NAME:?}")]
    Write {
        running: Version,
        #[source]
        source: EspError,
    },
}

/// Raises the floor to this image's version, or says why this image may not run. Must come before
/// anything else writes NVS.
pub fn raise(namespace: &EspNvs<NvsDefault>) -> Result<(), Error> {
    let running: Version = env!("CARGO_PKG_VERSION").parse().map_err(Error::Running)?;
    match Floor::of(running, floor::read(namespace)?) {
        Floor::Below { floor } => Err(Error::Below { floor, running }),
        Floor::Met => Ok(()),
        Floor::Rises => nvs::put(namespace, KEY, running.to_string().as_bytes())
            .inspect(|()| log::info!("the version floor is now {running}"))
            .map_err(|source| Error::Write { running, source }),
    }
}
