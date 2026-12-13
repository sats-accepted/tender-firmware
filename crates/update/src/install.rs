//! Spec 04, The update: the slot's write, its first sector last, and the check of what it holds.

use crate::image::{HEAD, ImageError, node};
use crate::signature::Signed;
use crate::version::{Refused, Version};

/// A flash sector, the least the slot erases, and the image's first one, written last.
pub const SECTOR: usize = 4_096;

/// Why the slot as written is not the image the signature covers.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Miswritten {
    #[error("the slot holds an image whose SHA-256 is {read:02x?}, not the signed {signed:02x?}")]
    Changed { read: [u8; 32], signed: [u8; 32] },
    #[error("the image as written")]
    Image(#[source] ImageError),
    #[error("the image as written")]
    Refused(#[source] Refused),
}

/// How much of the slot to erase for an image of `image` bytes: whole sectors.
#[must_use]
pub const fn erased(image: usize) -> usize {
    image.next_multiple_of(SECTOR)
}

/// Copies what of `piece`, read at `at` in the image, falls in its first sector into `kept`, and
/// returns the rest with where it goes in the slot.
pub fn keep<'a>(kept: &mut [u8; SECTOR], at: usize, piece: &'a [u8]) -> (usize, &'a [u8]) {
    let (first, rest) = piece.split_at(SECTOR.saturating_sub(at).min(piece.len()));
    if let Some(into) = kept.get_mut(at..at + first.len()) {
        into.copy_from_slice(first);
    }
    (at + first.len(), rest)
}

const _: () = assert!(HEAD <= SECTOR, "the first sector holds the image's head");

/// Checks the slot before its first sector goes in: `sha256` of that sector, held in RAM as
/// `kept`, followed by the rest of the image read back from flash.
pub fn rechecked(
    kept: &[u8; SECTOR],
    sha256: [u8; 32],
    signed: Signed,
    may_install: impl FnOnce(Version) -> Result<(), Refused>,
) -> Result<Version, Miswritten> {
    if sha256 != signed.sha256() {
        return Err(Miswritten::Changed {
            read: sha256,
            signed: signed.sha256(),
        });
    }
    #[expect(
        clippy::indexing_slicing,
        reason = "at < HEAD <= SECTOR, by the assert above"
    )]
    let head: [u8; HEAD] = core::array::from_fn(|at| kept[at]);
    let version = node(&head).map_err(Miswritten::Image)?;
    may_install(version).map_err(Miswritten::Refused)?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::head;
    use crate::signature::tests::signed;
    use crate::version::may_install;

    const SHA256: [u8; 32] = [7; 32];

    /// A first sector that starts with `head`.
    fn sector(head: &[u8; HEAD]) -> [u8; SECTOR] {
        let mut sector = [0xFF; SECTOR];
        sector[..HEAD].copy_from_slice(head);
        sector
    }

    /// Onto a board where nothing has run.
    fn installs(offered: Version) -> Result<(), Refused> {
        may_install(offered, None, None)
    }

    #[test]
    fn the_slot_is_erased_in_whole_sectors() {
        assert_eq!(erased(HEAD), SECTOR);
        assert_eq!(erased(SECTOR), SECTOR);
        assert_eq!(erased(SECTOR + 1), 2 * SECTOR);
    }

    /// The bytes of an image, each its offset's low byte.
    fn image(range: core::ops::Range<usize>) -> Vec<u8> {
        range.map(|at| at.to_le_bytes()[0]).collect()
    }

    #[test]
    fn the_first_sector_is_kept_and_the_rest_written_where_it_goes() {
        let mut kept = [0xFF; SECTOR];
        let first = image(0..320);
        assert_eq!(keep(&mut kept, 0, &first), (320, &[][..]));
        let straddling = image(320..SECTOR + 100);
        let (to, rest) = keep(&mut kept, 320, &straddling);
        assert_eq!((to, rest), (SECTOR, &image(SECTOR..SECTOR + 100)[..]));
        assert_eq!(kept.to_vec(), image(0..SECTOR));
        let after = image(SECTOR + 100..SECTOR + 200);
        assert_eq!(
            keep(&mut kept, SECTOR + 100, &after),
            (SECTOR + 100, &after[..])
        );
        assert_eq!(kept.to_vec(), image(0..SECTOR));
    }

    #[test]
    fn a_slot_that_holds_the_signed_image_passes() {
        let version = rechecked(&sector(&head()), SHA256, signed(SHA256), installs);
        assert_eq!(
            version.map(|version| version.to_string()),
            Ok("1.2.3".to_owned())
        );
    }

    #[test]
    fn a_slot_whose_hash_is_not_the_signed_one_fails() {
        let mut read = SHA256;
        read[0] ^= 1;
        assert_eq!(
            rechecked(&sector(&head()), read, signed(SHA256), installs),
            Err(Miswritten::Changed {
                read,
                signed: SHA256
            })
        );
    }

    #[test]
    fn the_image_as_written_is_checked_again() {
        let mut other = head();
        other[0] = 0xFF;
        assert_eq!(
            rechecked(&sector(&other), SHA256, signed(SHA256), installs),
            Err(Miswritten::Image(ImageError::Magic { found: 0xFF }))
        );
        let refused = Refused::NotNewer {
            installed: Version::new(1, 2, 3),
            offered: Version::new(1, 2, 3),
        };
        assert_eq!(
            rechecked(&sector(&head()), SHA256, signed(SHA256), |_| Err(refused)),
            Err(Miswritten::Refused(refused))
        );
    }
}
