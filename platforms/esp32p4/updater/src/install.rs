//! Spec 04, The update, steps 5 to 9: the node's slot rewritten, its first sector last.

use emlit_ui::{Installing, Stage};
use emlit_update::{HEADER, Miswritten, Refused, SECTOR, Signed, Version, erased, keep, rechecked};
use sha2::{Digest, Sha256};

use crate::slot::{self, Flash, Otadata, Slot};
use crate::update::{self, CHUNK, CardRead, Chunks, Update};

/// Erased at a time.
const BLOCK: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Flash(#[from] Flash),
    #[error("checking the slot as written, still without its first sector")]
    Miswritten(#[source] Miswritten),
    #[error(transparent)]
    Read(#[from] CardRead),
    #[error("opening the update on the card again")]
    Reopen(#[source] update::Error),
    #[error(transparent)]
    Unfound(#[from] slot::Unfound),
}

/// The image of `image` bytes, signed as `signed`, to put in `slot` from the mounted card.
pub struct Install {
    image: usize,
    signed: Signed,
    pub version: Version,
}

impl From<Update> for Install {
    fn from(update: Update) -> Self {
        Self {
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
        &self,
        slot: &mut Slot,
        may_install: impl FnOnce(Version) -> Result<(), Refused>,
        mut shown: impl FnMut(Installing),
    ) -> Result<(), Error> {
        let mut show = |stage, done: usize, of: usize| {
            shown(Installing::new(self.version, stage, done as u64, of as u64));
        };
        show(Stage::Clearing, 0, 1);
        Otadata::find()?.erase()?;
        show(Stage::Clearing, 1, 1);
        log::info!("otadata erased");

        let erasing = erased(self.image);
        show(Stage::Erasing, 0, erasing);
        (0..erasing).step_by(BLOCK).try_for_each(|at| {
            let end = erasing.min(at + BLOCK);
            slot.erase(at..end)?;
            show(Stage::Erasing, end, erasing);
            Ok::<_, Flash>(())
        })?;
        log::info!("{erasing} B of the slot erased");

        let mut kept = Box::new([0xFF; SECTOR]);
        let mut file = update::open().map_err(Error::Reopen)?;
        let mut chunks = Chunks::new();
        show(Stage::Writing, 0, self.image);
        chunks.read(&mut file, HEADER, self.image, |at, piece| {
            let (to, rest) = keep(&mut kept, at, piece);
            if !rest.is_empty() {
                slot.write(to, rest)?;
            }
            show(Stage::Writing, at + piece.len(), self.image);
            Ok::<_, Error>(())
        })?;
        log::info!(
            "{} B written after the first sector",
            self.image.saturating_sub(SECTOR)
        );

        #[expect(clippy::indexing_slicing, reason = "kept is SECTOR bytes")]
        let first = &kept[..self.image.min(SECTOR)];
        let mut hash = Sha256::new_with_prefix(first);
        let block = chunks.buffer();
        show(Stage::Checking, 0, self.image);
        (SECTOR..self.image)
            .step_by(block.len())
            .try_for_each(|at| {
                #[expect(clippy::indexing_slicing, reason = "block is CHUNK bytes")]
                let piece = &mut block[..(self.image - at).min(CHUNK)];
                slot.read(at, piece)?;
                hash.update(&*piece);
                show(Stage::Checking, at + piece.len(), self.image);
                Ok::<_, Flash>(())
            })?;
        rechecked(&kept, hash.finalize().into(), self.signed, may_install)
            .map_err(Error::Miswritten)?;
        log::info!("the slot holds the signed image but for its first sector");

        slot.write(0, first)?;
        log::info!("the first sector written");
        Ok(())
    }
}
