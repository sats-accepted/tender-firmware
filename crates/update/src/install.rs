//! Spec 04, The update: the slot's write, its first sector last, and the check of what it holds.

use crate::image::{HEAD, ImageError, ImageProfile, node};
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

/// Optional RAM copy of the update image while reading from the card, bounded to the image's exact
/// byte length.
#[derive(Debug)]
pub struct ImageBuffer {
    bytes: Option<Vec<u8>>,
    expected: usize,
}

impl ImageBuffer {
    /// Reserves `image` bytes and appends `head`, returning an unbuffered fallback on OOM.
    #[must_use]
    pub fn try_new(image: usize, head: &[u8]) -> Self {
        if head.len() > image {
            return Self {
                bytes: None,
                expected: image,
            };
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(image).is_err() {
            return Self {
                bytes: None,
                expected: image,
            };
        }
        bytes.extend_from_slice(head);
        Self {
            bytes: Some(bytes),
            expected: image,
        }
    }

    /// Appends `piece` while within the reserved length; drops the buffer on overflow.
    pub fn push(&mut self, piece: &[u8]) {
        let Some(bytes) = &mut self.bytes else {
            return;
        };
        if bytes.len().saturating_add(piece.len()) > self.expected {
            self.bytes = None;
            return;
        }
        bytes.extend_from_slice(piece);
    }

    /// Returns the buffered image if it holds the exact expected byte length.
    #[must_use]
    pub fn finish(mut self) -> Option<Vec<u8>> {
        self.bytes
            .take()
            .filter(|bytes| bytes.len() == self.expected)
    }

    #[must_use]
    pub const fn is_buffered(&self) -> bool {
        self.bytes.is_some()
    }
}

/// Stages `bytes` through `scratch`, keeping sector 0 in `kept` and writing the rest via `write`.
/// Precondition: `!scratch.is_empty()`.
pub fn stage_buffered<E>(
    bytes: &[u8],
    scratch: &mut [u8],
    kept: &mut [u8; SECTOR],
    mut write: impl FnMut(usize, &[u8]) -> Result<(), E>,
    mut shown: impl FnMut(usize),
) -> Result<(), E> {
    let step = scratch.len();
    bytes.chunks(step).enumerate().try_for_each(|(i, piece)| {
        let at = i * step;
        #[expect(
            clippy::indexing_slicing,
            reason = "piece came from chunks(scratch.len()), so piece.len() <= scratch.len()"
        )]
        let into = &mut scratch[..piece.len()];
        into.copy_from_slice(piece);
        let (to, rest) = keep(kept, at, into);
        if !rest.is_empty() {
            write(to, rest)?;
        }
        shown(at + piece.len());
        Ok(())
    })
}

/// Checks the slot before its first sector goes in: `sha256` of that sector, held in RAM as
/// `kept`, followed by the rest of the image read back from flash.
pub fn rechecked(
    kept: &[u8; SECTOR],
    sha256: [u8; 32],
    signed: Signed,
    profile: ImageProfile,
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
    let version = node(&head, profile).map_err(Miswritten::Image)?;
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
        let version = rechecked(
            &sector(&head()),
            SHA256,
            signed(SHA256),
            ImageProfile::Unfused,
            installs,
        );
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
            rechecked(
                &sector(&head()),
                read,
                signed(SHA256),
                ImageProfile::Unfused,
                installs
            ),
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
            rechecked(
                &sector(&other),
                SHA256,
                signed(SHA256),
                ImageProfile::Unfused,
                installs
            ),
            Err(Miswritten::Image(ImageError::Magic { found: 0xFF }))
        );
        let refused = Refused::NotNewer {
            installed: Version::new(1, 2, 3),
            offered: Version::new(1, 2, 3),
        };
        assert_eq!(
            rechecked(
                &sector(&head()),
                SHA256,
                signed(SHA256),
                ImageProfile::Unfused,
                |_| Err(refused)
            ),
            Err(Miswritten::Refused(refused))
        );
    }

    #[test]
    fn image_buffer_falls_back_cleanly_on_oom_short_or_overflow() {
        let head = [0xA5; HEAD];
        let oom = ImageBuffer::try_new(usize::MAX, &head);
        assert!(!oom.is_buffered());
        assert_eq!(oom.finish(), None);

        let mut short = ImageBuffer::try_new(HEAD + 16, &head);
        assert!(short.is_buffered());
        short.push(&[1; 8]);
        assert_eq!(short.finish(), None);

        let mut overflow = ImageBuffer::try_new(HEAD + 4, &head);
        overflow.push(&[2; 5]);
        assert!(!overflow.is_buffered());
        assert_eq!(overflow.finish(), None);

        let mut ok = ImageBuffer::try_new(HEAD + 6, &head);
        ok.push(&[1, 2, 3]);
        ok.push(&[4, 5, 6]);
        let finished = ok.finish().expect("exact image buffered");
        assert_eq!(finished.len(), HEAD + 6);
        assert_eq!(&finished[..HEAD], &head);
        assert_eq!(&finished[HEAD..], &[1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn stage_buffered_keeps_first_sector_and_writes_rest_across_sizes() {
        for size in [HEAD, SECTOR - 1, SECTOR, SECTOR + 1, 8_192, 3 * 8_192 + 777] {
            let mut full = image(0..size);
            full[..HEAD].copy_from_slice(&head());

            let mut kept = [0xFF; SECTOR];
            let mut slot = vec![0xFF; erased(size)];
            let mut ticks = Vec::new();
            let mut scratch = vec![0_u8; 8_192];
            stage_buffered::<()>(
                &full,
                &mut scratch,
                &mut kept,
                |to, rest| {
                    assert!(rest.len() <= 8_192);
                    slot[to..to + rest.len()].copy_from_slice(rest);
                    Ok(())
                },
                |done| ticks.push(done),
            )
            .expect("buffered stage succeeds");

            let head_len = size.min(SECTOR);
            assert_eq!(
                &kept[..head_len],
                &full[..head_len],
                "kept bytes for {size}"
            );
            assert!(kept[head_len..].iter().all(|&b| b == 0xFF));
            assert!(slot[..SECTOR].iter().all(|&b| b == 0xFF));
            if size > SECTOR {
                assert_eq!(
                    &slot[SECTOR..size],
                    &full[SECTOR..size],
                    "slot bytes for {size}"
                );
            }
            assert!(slot[size.max(SECTOR)..].iter().all(|&b| b == 0xFF));
            let expected_ticks: Vec<usize> = (1..=size.div_ceil(8_192))
                .map(|i| (i * 8_192).min(size))
                .collect();
            assert_eq!(ticks, expected_ticks);
            assert!(
                rechecked(
                    &kept,
                    SHA256,
                    signed(SHA256),
                    ImageProfile::Unfused,
                    installs
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn aligned_images_keep_every_buffered_and_streamed_write_16_byte_aligned() {
        use crate::file::{HEADER, IMAGE_ALIGN};
        const CARD_SECTOR: usize = 512;
        const CHUNK: usize = 64 * 1024;
        const SUB_WRITE: usize = 8 * 1024;

        let first_card_piece = CARD_SECTOR - HEADER % CARD_SECTOR;
        for size in [
            HEAD,
            SECTOR,
            SECTOR + IMAGE_ALIGN,
            CHUNK,
            CHUNK + 4_096 + 3 * IMAGE_ALIGN,
            2 * CHUNK + 11 * IMAGE_ALIGN,
        ] {
            let full = image(0..size);

            let mut kept = [0xFF; SECTOR];
            let mut scratch = vec![0_u8; CHUNK];
            stage_buffered::<()>(
                &full,
                &mut scratch,
                &mut kept,
                |to, rest| {
                    assert_eq!(to % IMAGE_ALIGN, 0, "buffered offset {to} for {size}");
                    assert_eq!(
                        rest.len() % IMAGE_ALIGN,
                        0,
                        "buffered len {} for {size}",
                        rest.len()
                    );
                    for (idx, sub) in rest.chunks(SUB_WRITE).enumerate() {
                        assert_eq!((to + idx * SUB_WRITE) % IMAGE_ALIGN, 0);
                        assert_eq!(sub.len() % IMAGE_ALIGN, 0);
                    }
                    Ok(())
                },
                |_| {},
            )
            .unwrap();
            assert_eq!(size.min(SECTOR) % IMAGE_ALIGN, 0);

            let mut kept = [0xFF; SECTOR];
            let mut at = 0;
            let mut next_step = first_card_piece;
            while at < size {
                let len = next_step.min(size - at);
                next_step = CHUNK;
                let (to, rest) = keep(&mut kept, at, &full[at..at + len]);
                if !rest.is_empty() {
                    assert_eq!(to % IMAGE_ALIGN, 0, "streamed offset {to} for {size}");
                    assert_eq!(
                        rest.len() % IMAGE_ALIGN,
                        0,
                        "streamed len {} for {size}",
                        rest.len()
                    );
                    for (idx, sub) in rest.chunks(SUB_WRITE).enumerate() {
                        assert_eq!((to + idx * SUB_WRITE) % IMAGE_ALIGN, 0);
                        assert_eq!(sub.len() % IMAGE_ALIGN, 0);
                    }
                }
                at += len;
            }
        }
    }
}
