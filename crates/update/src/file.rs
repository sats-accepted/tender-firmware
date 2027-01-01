//! Spec 04, Images: an update file, a signed header and then the image.

use crate::image::HEAD;

/// Encrypted flash writes require 16-byte aligned lengths and offsets (ESP-IDF v5.5.6
/// `components/spi_flash/esp_flash_api.c:1361-1374`).
pub const IMAGE_ALIGN: usize = 16;
/// The header is the prefix and then the signature.
pub const PREFIX: usize = 16;
pub const SIGNATURE: usize = 7_856;
pub const HEADER: usize = PREFIX + SIGNATURE;
const MAGIC: [u8; 8] = *b"TENDERUP";
const FORMAT: u8 = 1;

/// Why a file is not an update that fits the node's slot.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FileError {
    #[error("the update's format is {found}, and this updater reads only {FORMAT}")]
    Format { found: u8 },
    #[error("the update's image is {image} B, more than the {slot} B of the node's slot")]
    Long { image: u64, slot: usize },
    #[error("not an update: it starts with {found:02x?}, not {MAGIC:02x?}")]
    Magic { found: [u8; 8] },
    #[error("the update's reserved bytes are {found:02x?}, not zeros")]
    Reserved { found: [u8; 7] },
    #[error("the file is {file} B, too short for an update")]
    Short { file: u64 },
    #[error("the update's image is {image} B, not a multiple of {IMAGE_ALIGN} B")]
    Unaligned { image: usize },
}

/// The length of the image in an update file of `file` bytes, for a slot of `slot`.
pub fn image_length(file: u64, slot: usize) -> Result<usize, FileError> {
    let image = file
        .checked_sub(HEADER as u64)
        .filter(|&image| image >= HEAD as u64)
        .ok_or(FileError::Short { file })?;
    let image = usize::try_from(image)
        .ok()
        .filter(|&image| image <= slot)
        .ok_or(FileError::Long { image, slot })?;
    if !image.is_multiple_of(IMAGE_ALIGN) {
        return Err(FileError::Unaligned { image });
    }
    Ok(image)
}

/// Checks the start of the header, which the signature follows.
pub fn check_prefix(prefix: [u8; PREFIX]) -> Result<(), FileError> {
    let [m0, m1, m2, m3, m4, m5, m6, m7, format, reserved @ ..] = prefix;
    let magic = [m0, m1, m2, m3, m4, m5, m6, m7];
    if magic != MAGIC {
        return Err(FileError::Magic { found: magic });
    }
    if format != FORMAT {
        return Err(FileError::Format { found: format });
    }
    if reserved != [0; 7] {
        return Err(FileError::Reserved { found: reserved });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_is_7872_bytes() {
        assert_eq!(HEADER, 7_872);
    }

    #[test]
    fn an_update_s_prefix_passes() {
        assert_eq!(check_prefix(*b"TENDERUP\x01\0\0\0\0\0\0\0"), Ok(()));
    }

    #[test]
    fn another_magic_is_refused() {
        assert_eq!(
            check_prefix(*b"TENDERUQ\x01\0\0\0\0\0\0\0"),
            Err(FileError::Magic {
                found: *b"TENDERUQ"
            })
        );
    }

    #[test]
    fn another_format_is_refused() {
        assert_eq!(
            check_prefix(*b"TENDERUP\x02\0\0\0\0\0\0\0"),
            Err(FileError::Format { found: 2 })
        );
    }

    #[test]
    fn reserved_bytes_that_are_not_zero_are_refused() {
        assert_eq!(
            check_prefix(*b"TENDERUP\x01\0\0\0\0\0\0\x09"),
            Err(FileError::Reserved {
                found: [0, 0, 0, 0, 0, 0, 9]
            })
        );
    }

    #[test]
    fn a_length_is_checked_against_the_slot() {
        let shortest = (HEADER + HEAD) as u64;
        let slot = 0xE0_0000;
        let file = |image: usize| (HEADER + image) as u64;
        assert_eq!(image_length(shortest, slot), Ok(HEAD));
        assert_eq!(image_length(file(slot), slot), Ok(slot));
        assert_eq!(
            image_length(file(slot + 1), slot),
            Err(FileError::Long {
                image: 0xE0_0001,
                slot
            })
        );
        assert_eq!(
            image_length(u64::MAX, slot),
            Err(FileError::Long {
                image: u64::MAX - HEADER as u64,
                slot
            })
        );
        assert!(
            [0, 1, HEADER as u64, shortest - 1]
                .into_iter()
                .all(|file| { image_length(file, slot) == Err(FileError::Short { file }) })
        );
        for bad in 1..IMAGE_ALIGN {
            let image = HEAD + bad;
            assert_eq!(
                image_length(file(image), slot),
                Err(FileError::Unaligned { image })
            );
        }
        assert_eq!(
            image_length(file(HEAD + IMAGE_ALIGN), slot),
            Ok(HEAD + IMAGE_ALIGN)
        );
    }
}
