//! Spec 04, Versions: the floor NVS keeps, the highest version that has run on the board.

use core::ffi::CStr;

use emlit_update::{Floor, ParseVersionError, TEXT_MAX, Version};
use esp_idf_svc::nvs::{EspNvs, NvsDefault};
use esp_idf_svc::sys::EspError;

use crate::nvs;

const KEY: &CStr = c"ver_floor";

const NAME: &str = match KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("floor::KEY is not UTF-8"),
};

/// Why this version may not run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "this is version {running}, and {floor} has run on this board: install {floor} or newer"
    )]
    Below { floor: Version, running: Version },
    #[error(
        "the version in NVS key {:?}/{NAME:?} is {len} bytes, longer than {TEXT_MAX}",
        crate::NAMESPACE
    )]
    Long { len: usize },
    #[error(
        "the version in NVS key {:?}/{NAME:?} does not parse",
        crate::NAMESPACE
    )]
    Parse(#[source] ParseVersionError),
    #[error("reading the version in NVS key {:?}/{NAME:?}", crate::NAMESPACE)]
    Read(#[source] EspError),
    #[error("this image's own version does not parse")]
    Running(#[source] ParseVersionError),
    #[error("storing version {running} in NVS key {:?}/{NAME:?}", crate::NAMESPACE)]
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
    match Floor::of(running, read(namespace)?) {
        Floor::Below { floor } => Err(Error::Below { floor, running }),
        Floor::Met => Ok(()),
        Floor::Rises => nvs::put(namespace, KEY, running.to_string().as_bytes())
            .inspect(|()| log::info!("the version floor is now {running}"))
            .map_err(|source| Error::Write { running, source }),
    }
}

fn read(namespace: &EspNvs<NvsDefault>) -> Result<Option<Version>, Error> {
    let mut buffer = [0; TEXT_MAX];
    nvs::blob(namespace, NAME, &mut buffer)
        .map_err(Error::Read)?
        .map(|bytes| {
            let text = String::from_utf8_lossy(bytes.map_err(|len| Error::Long { len })?);
            text.parse().map_err(Error::Parse)
        })
        .transpose()
}
