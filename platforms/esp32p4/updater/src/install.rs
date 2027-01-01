//! Spec 04, The update, steps 5 to 9: the node's slot rewritten, its first sector last.

use std::time::Instant;

use esp_idf_svc::hal::delay::FreeRtos;
use tender_fw_board::dma;
use tender_fw_board::partition::{self, Flash, Otadata};
use tender_fw_ui::{Installing, Stage};
use tender_fw_update::{
    HEADER, Miswritten, Refused, SECTOR, Signed, Version, erased, keep, rechecked, stage_buffered,
};

use crate::sha256::{self, Sha256};
use crate::slot::Slot;
use crate::update::{self, CHUNK, CardRead, Chunks, Update};

/// Erased at a time.
const BLOCK: usize = 64 * 1024;
/// Written per flash call, yielding between sub-writes so encrypted flash writes do not starve the
/// task watchdog (ESP-IDF v5.5.6 `components/spi_flash/esp_flash_api.c:1425-1500`).
const WRITE_CHUNK: usize = 8 * 1024;

fn write_chunked(slot: &mut Slot, at: usize, bytes: &[u8]) -> Result<(), Flash> {
    for (index, piece) in bytes.chunks(WRITE_CHUNK).enumerate() {
        slot.write(at + index * WRITE_CHUNK, piece)?;
        FreeRtos::delay_ms(1);
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("allocating the flash transfer buffer")]
    Buffer(#[source] dma::Error),
    #[error(transparent)]
    Flash(#[from] Flash),
    #[error("hashing the image read back from the slot")]
    Hash(#[source] sha256::Error),
    #[error("checking the slot as written, still without its first sector")]
    Miswritten(#[source] Miswritten),
    #[error(transparent)]
    Read(#[from] CardRead),
    #[error("opening the update on the card again")]
    Reopen(#[source] update::Error),
    #[error(transparent)]
    Unfound(#[from] partition::Unfound),
}

/// The image of `image` bytes, signed as `signed`, to put in `slot` from RAM or the mounted card.
pub struct Install {
    buffered: Option<Vec<u8>>,
    image: usize,
    signed: Signed,
    pub version: Version,
}

impl From<Update> for Install {
    fn from(update: Update) -> Self {
        Self {
            buffered: update.buffered,
            image: update.image,
            signed: update.signed,
            version: update.version,
        }
    }
}

impl Install {
    /// Rewrites the slot, showing how far it has gone, and leaves it holding the image only if
    /// it is the signed one and passes `may_install` again. Selects nothing.
    pub fn run(
        mut self,
        slot: &mut Slot,
        may_install: impl FnOnce(Version) -> Result<(), Refused>,
        mut shown: impl FnMut(Installing),
    ) -> Result<(), Error> {
        let mut chunks = Chunks::new().map_err(Error::Buffer)?;
        let install_began = Instant::now();
        let mut show = |stage, done: usize, of: usize| {
            shown(Installing::new(self.version, stage, done as u64, of as u64));
        };
        let otadata_began = Instant::now();
        show(Stage::Clearing, 0, 1);
        Otadata::find()?.erase()?;
        show(Stage::Clearing, 1, 1);
        log::info!("otadata erased in {:?}", otadata_began.elapsed());

        let erase_began = Instant::now();
        let erasing = erased(self.image);
        show(Stage::Erasing, 0, erasing);
        (0..erasing).step_by(BLOCK).try_for_each(|at| {
            let end = erasing.min(at + BLOCK);
            slot.erase(at..end)?;
            show(Stage::Erasing, end, erasing);
            Ok::<_, Flash>(())
        })?;
        log::info!(
            "{erasing} B of the slot erased in {:?}",
            erase_began.elapsed()
        );

        let write_began = Instant::now();
        let mut kept = Box::new([0xFF; SECTOR]);
        show(Stage::Writing, 0, self.image);
        let source = if let Some(bytes) = self.buffered.take() {
            stage_buffered(
                &bytes,
                chunks.buffer(),
                &mut kept,
                |to, rest| write_chunked(slot, to, rest).map_err(Error::Flash),
                |done| show(Stage::Writing, done, self.image),
            )?;
            "RAM"
        } else {
            let mut file = update::open().map_err(Error::Reopen)?;
            chunks.read(&mut file, HEADER, self.image, |at, piece| {
                let (to, rest) = keep(&mut kept, at, piece);
                if !rest.is_empty() {
                    write_chunked(slot, to, rest)?;
                }
                show(Stage::Writing, at + piece.len(), self.image);
                Ok::<_, Error>(())
            })?;
            "the card"
        };
        log::info!(
            "{} B written from {source} after the first sector in {:?}",
            self.image.saturating_sub(SECTOR),
            write_began.elapsed()
        );

        let check_began = Instant::now();
        #[expect(clippy::indexing_slicing, reason = "kept is SECTOR bytes")]
        let first = &kept[..self.image.min(SECTOR)];
        let mut hash = Sha256::with_prefix(first).map_err(Error::Hash)?;
        let block = chunks.buffer();
        show(Stage::Checking, 0, self.image);
        (SECTOR..self.image)
            .step_by(block.len())
            .try_for_each(|at| {
                #[expect(clippy::indexing_slicing, reason = "block is CHUNK bytes")]
                let piece = &mut block[..(self.image - at).min(CHUNK)];
                slot.read(at, piece)?;
                hash.update(piece).map_err(Error::Hash)?;
                show(Stage::Checking, at + piece.len(), self.image);
                Ok::<_, Error>(())
            })?;
        let digest = hash.finish().map_err(Error::Hash)?;
        rechecked(&kept, digest, self.signed, update::PROFILE, may_install)
            .map_err(Error::Miswritten)?;
        log::info!(
            "read back and hashed {} B in {:?}; the slot holds the signed image but for its first sector",
            self.image,
            check_began.elapsed()
        );

        let first_began = Instant::now();
        write_chunked(slot, 0, first)?;
        log::info!(
            "the first sector written in {:?}; install took {:?}",
            first_began.elapsed(),
            install_began.elapsed()
        );
        Ok(())
    }
}
