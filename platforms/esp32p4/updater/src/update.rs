//! Spec 04, Images: the update on the card, and the checks it must pass.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::Instant;

use tender_fw_board::card;
use tender_fw_board::dma::{self, DmaBuf};
use tender_fw_update::{
    FileError, HEAD, HEADER, ImageBuffer, ImageError, ImageProfile, KeySet, KeySetError, PREFIX,
    Refused, SIGNATURE, Signed, Untrusted, Version, check_prefix, image_length, node,
};

use crate::sha256::{self, Sha256};

const NAME: &str = "TENDER/UPDATE.BIN";
/// Read from the card at a time.
pub const CHUNK: usize = 64 * 1024;
/// The card's sector, which FAT reads fast only from the start of.
const CARD_SECTOR: usize = 512;

/// Which node build profile this updater verifies and installs.
pub const PROFILE: ImageProfile = if cfg!(feature = "fused") {
    ImageProfile::Fused
} else {
    ImageProfile::Unfused
};

include!(concat!(env!("OUT_DIR"), "/update_keys.rs"));

const KEYS: Option<KeySet> = match KeySet::from_ders(KEY_DERS) {
    Ok(_) if cfg!(feature = "fused") && KEY_DERS.len() < 2 => {
        panic!("fused updater requires 2 to 3 distinct SLH-DSA-SHA2-128s public keys")
    }
    Ok(keys) => Some(keys),
    Err(KeySetError::Empty) if !cfg!(feature = "fused") => None,
    Err(KeySetError::Empty) => {
        panic!("fused updater requires 2 to 3 distinct SLH-DSA-SHA2-128s public keys")
    }
    Err(KeySetError::Duplicate) => panic!("update key set contains duplicate keys"),
    Err(KeySetError::InvalidDer { .. }) => {
        panic!("update key file is not an SLH-DSA-SHA2-128s public key in DER")
    }
    Err(KeySetError::TooMany { .. }) => {
        panic!("update key set exceeds the maximum of 3 keys")
    }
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
    #[error("allocating the card transfer buffer")]
    Buffer(#[source] dma::Error),
    #[error(transparent)]
    Chunk(#[from] CardRead),
    #[error("{NAME} on the card")]
    File(#[source] FileError),
    #[error("hashing {NAME} on the card")]
    Hash(#[source] sha256::Error),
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
    /// Verified image bytes kept in RAM from the card pass; `None` falls back to re-reading SD.
    pub buffered: Option<Vec<u8>>,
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
    let version = node(&head, PROFILE).map_err(Error::Image)?;
    may_install(version)?;

    let read_began = Instant::now();
    let mut hash = Sha256::with_prefix(&head).map_err(Error::Hash)?;
    let mut chunks = Chunks::new().map_err(Error::Buffer)?;
    let mut buffered = ImageBuffer::try_new(image, &head);
    if !buffered.is_buffered() {
        log::warn!("cannot buffer {image} B image in RAM; will re-read card during install");
    }
    chunks.read(&mut file, HEADER + HEAD, image - HEAD, |_, piece| {
        buffered.push(piece);
        hash.update(piece).map_err(Error::Hash)
    })?;
    drop(chunks);
    let buffered = buffered.finish();
    let sha256 = hash.finish().map_err(Error::Hash)?;
    log::info!(
        "hashed {image} B while reading from the card in {:?} (buffered: {})",
        read_began.elapsed(),
        buffered.is_some()
    );
    let began = Instant::now();
    let signed = KEYS.ok_or(Error::Keyless)?.check(sha256, &signature)?;
    log::info!("the signature checked in {:?}", began.elapsed());
    Ok(Update {
        buffered,
        image,
        signed,
        version,
    })
}

/// The update file on the mounted card.
pub fn open() -> Result<File, Error> {
    File::open(format!("{}/{NAME}", card::ROOT)).map_err(Error::Open)
}

/// A [`CHUNK`]-byte, 64-byte-aligned internal DMA buffer for card and flash transfers.
pub struct Chunks(DmaBuf);

impl Chunks {
    pub fn new() -> Result<Self, dma::Error> {
        // Internal DRAM avoids esp_flash's 32 B write / 16 KiB read bounce paths (v5.5.6
        // `esp_flash_api.c:955-973,:1125-1152`), and 64 B alignment keeps SDMMC multi-block reads.
        DmaBuf::zeroed(CHUNK).map(Self)
    }

    /// [`CHUNK`] bytes, aligned in internal DMA RAM.
    pub fn buffer(&mut self) -> &mut [u8] {
        &mut self.0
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
