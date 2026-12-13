//! Spec 04, Images: the update on the card, and the checks it must pass.

use std::fs::File;
use std::io::{self, Read};
use std::time::Instant;

use emlit_board::card;
use emlit_update::{
    FileError, HEAD, HEADER, ImageError, Key, PREFIX, Refused, SIGNATURE, Signed, Untrusted,
    Version, check_prefix, image_length, node,
};
use sha2::{Digest, Sha256};

const NAME: &str = "EMLIT/UPDATE.BIN";
/// Read from the card at a time.
const CHUNK: usize = 64 * 1024;
const SECTOR: usize = 512;
const CACHE_LINE: usize = 64;

const DER: &[u8] = include_bytes!(env!("EMLIT_UPDATE_KEY_FILE"));
const KEY: Option<Key> = match (DER, Key::from_der(DER)) {
    ([], _) => None,
    (_, None) => panic!("EMLIT_UPDATE_KEY names no SLH-DSA-SHA2-128s public key in DER"),
    (_, key) => key,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{NAME} on the card")]
    File(#[source] FileError),
    #[error("{NAME} on the card")]
    Image(#[source] ImageError),
    #[error("this updater was built without a key, so it trusts no update")]
    Keyless,
    #[error("opening {NAME} on the card")]
    Open(#[source] io::Error),
    #[error("reading {NAME} on the card")]
    Read(#[source] io::Error),
    #[error(transparent)]
    Refused(#[from] Refused),
    #[error(transparent)]
    Untrusted(#[from] Untrusted),
}

pub struct Update {
    pub signed: Signed,
    pub version: Version,
}

/// Checks the update on a mounted card for a slot of `slot` bytes. Writes nothing.
pub fn check(
    slot: usize,
    may_install: impl FnOnce(Version) -> Result<(), Refused>,
) -> Result<Update, Error> {
    let mut file = File::open(format!("{}/{NAME}", card::ROOT)).map_err(Error::Open)?;
    let length = file.metadata().map_err(Error::Read)?.len();
    let image = image_length(length, slot).map_err(Error::File)?;

    let mut prefix = [0; PREFIX];
    file.read_exact(&mut prefix).map_err(Error::Read)?;
    check_prefix(prefix).map_err(Error::File)?;
    let mut signature = Box::new([0; SIGNATURE]);
    file.read_exact(&mut *signature).map_err(Error::Read)?;

    let mut head = [0; HEAD];
    file.read_exact(&mut head).map_err(Error::Read)?;
    let version = node(&head).map_err(Error::Image)?;
    may_install(version)?;

    let sha256 = hash(&head, &mut file, image - HEAD).map_err(Error::Read)?;
    let began = Instant::now();
    let signed = KEY.ok_or(Error::Keyless)?.check(sha256, &signature)?;
    log::info!("the signature checked in {:?}", began.elapsed());
    Ok(Update { signed, version })
}

/// The SHA-256 of `head` and the `left` bytes of `file` after it.
fn hash(head: &[u8; HEAD], file: &mut File, mut left: usize) -> io::Result<[u8; 32]> {
    // ESP-IDF's driver reads many sectors at once only into a buffer aligned to a cache line, and
    // FAT only from a sector's start (v5.5.2 `components/sdmmc/sdmmc_cmd.c:593`).
    let mut room = vec![0; CHUNK + CACHE_LINE];
    let aligned = (CACHE_LINE - room.as_ptr().addr() % CACHE_LINE) % CACHE_LINE;
    #[expect(
        clippy::indexing_slicing,
        reason = "aligned < CACHE_LINE, so CHUNK bytes from it fit in room"
    )]
    let chunk = &mut room[aligned..aligned + CHUNK];
    let mut most = SECTOR - (HEADER + HEAD) % SECTOR;
    let mut hash = Sha256::new_with_prefix(head);
    while left > 0 {
        #[expect(
            clippy::indexing_slicing,
            reason = "most is at most SECTOR, then CHUNK, within chunk's CHUNK bytes"
        )]
        let piece = &mut chunk[..most.min(left)];
        file.read_exact(piece)?;
        hash.update(&*piece);
        left -= piece.len();
        most = CHUNK;
    }
    Ok(hash.finalize().into())
}
