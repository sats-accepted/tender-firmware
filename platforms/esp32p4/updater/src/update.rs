//! Spec 04, Images: the update on the card, and the checks it must pass.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::Instant;

use emlit_board::card;
use emlit_update::{
    FileError, HEAD, HEADER, ImageError, Key, PREFIX, Refused, SIGNATURE, Signed, Untrusted,
    Version, check_prefix, image_length, node,
};
use sha2::{Digest, Sha256};

const NAME: &str = "EMLIT/UPDATE.BIN";
/// Read from the card at a time.
pub const CHUNK: usize = 64 * 1024;
/// The card's sector, which FAT reads fast only from the start of.
const CARD_SECTOR: usize = 512;
const CACHE_LINE: usize = 64;

const DER: &[u8] = include_bytes!(env!("EMLIT_UPDATE_KEY_FILE"));
const KEY: Option<Key> = match (DER, Key::from_der(DER)) {
    ([], _) => None,
    (_, None) => panic!("EMLIT_UPDATE_KEY names no SLH-DSA-SHA2-128s public key in DER"),
    (_, key) => key,
};

/// A failed read of `length` bytes of the update at `at` in the file.
#[derive(Debug, thiserror::Error)]
#[error("reading {length} B of {NAME} on the card at {at:#x}")]
pub struct CardRead {
    at: usize,
    length: usize,
    #[source]
    source: io::Error,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Chunk(#[from] CardRead),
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
    /// The image's length in bytes, at most the slot's.
    pub image: usize,
    pub signed: Signed,
    pub version: Version,
}

/// Checks the update on a mounted card for a slot of `slot` bytes. Writes nothing.
pub fn check(
    slot: usize,
    may_install: impl FnOnce(Version) -> Result<(), Refused>,
) -> Result<Update, Error> {
    let mut file = open()?;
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

    let read_began = Instant::now();
    let mut hash = Sha256::new_with_prefix(head);
    Chunks::new().read(&mut file, HEADER + HEAD, image - HEAD, |_, piece| {
        hash.update(piece);
        Ok::<_, Error>(())
    })?;
    let sha256 = hash.finalize().into();
    log::info!(
        "hashed {image} B while reading from the card in {:?}",
        read_began.elapsed()
    );
    let began = Instant::now();
    let signed = KEY.ok_or(Error::Keyless)?.check(sha256, &signature)?;
    log::info!("the signature checked in {:?}", began.elapsed());
    Ok(Update {
        image,
        signed,
        version,
    })
}

/// The update file on the mounted card.
pub fn open() -> Result<File, Error> {
    File::open(format!("{}/{NAME}", card::ROOT)).map_err(Error::Open)
}

/// A buffer the card reads into fast, [`CHUNK`] bytes at a time.
pub struct Chunks(Vec<u8>);

impl Chunks {
    pub fn new() -> Self {
        Self(vec![0; CHUNK + CACHE_LINE])
    }

    /// [`CHUNK`] bytes, aligned for the card.
    #[expect(
        clippy::indexing_slicing,
        reason = "aligned < CACHE_LINE, so CHUNK bytes from it fit in the buffer"
    )]
    pub fn buffer(&mut self) -> &mut [u8] {
        // ESP-IDF's driver reads many sectors at once only into a buffer aligned to a cache line,
        // and FAT only from a sector's start (v5.5.2 `components/sdmmc/sdmmc_cmd.c:593`).
        let aligned = (CACHE_LINE - self.0.as_ptr().addr() % CACHE_LINE) % CACHE_LINE;
        &mut self.0[aligned..aligned + CHUNK]
    }

    /// Hands `each` the `length` bytes of `file` from `start`, a piece at a time, with how many
    /// bytes came before the piece. Moves the file's position.
    pub fn read<E: From<CardRead>>(
        &mut self,
        file: &mut File,
        start: usize,
        length: usize,
        mut each: impl FnMut(usize, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let chunk = self.buffer();
        file.seek(SeekFrom::Start(start as u64))
            .map_err(|source| CardRead {
                at: start,
                length,
                source,
            })?;
        let first = CARD_SECTOR - start % CARD_SECTOR;
        core::iter::once(first)
            .chain(core::iter::repeat(CHUNK))
            .scan(0, |done, most| {
                let at = *done;
                *done += most.min(length - at);
                (at < length).then_some(at..*done)
            })
            .try_for_each(|piece| {
                #[expect(
                    clippy::indexing_slicing,
                    reason = "a piece is at most CARD_SECTOR or CHUNK bytes, within chunk's CHUNK"
                )]
                let into = &mut chunk[..piece.len()];
                file.read_exact(into).map_err(|source| CardRead {
                    at: start + piece.start,
                    length: piece.len(),
                    source,
                })?;
                each(piece.start, into)
            })
    }
}
