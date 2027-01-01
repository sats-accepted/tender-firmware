//! Spec 04, Images: what the start of an ESP-IDF app image says it is.

use crate::version::{ParseVersionError, Version};

/// How much of an image's start describes it: the image's header, its first segment's, and the
/// app's description (spec 04, External evidence).
pub const HEAD: usize = DESCRIPTION + DESCRIPTION_LEN as usize;
const SEGMENT: usize = 24;
const DESCRIPTION: usize = SEGMENT + 8;
const DESCRIPTION_LEN: u16 = 256;

const MAGIC: u8 = 0xE9;
const ESP32_P4: u16 = 0x0012;
/// The board's chip revision, v1.3, as ESP-IDF counts them: major times 100, plus minor.
const REVISION: u16 = 103;
const SEGMENTS_MAX: u8 = 16;
const DESCRIPTION_MAGIC: u32 = 0xABCD_5432;
const NODE_FUSED: &str = "tender-fw-node-fused";
const NODE_UNFUSED: &str = "tender-fw-node";

/// Which firmware build profile the updater accepts and installs (spec 04, Images).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ImageProfile {
    Fused,
    #[default]
    Unfused,
}

impl ImageProfile {
    #[must_use]
    pub const fn project_name(self) -> &'static str {
        match self {
            Self::Fused => NODE_FUSED,
            Self::Unfused => NODE_UNFUSED,
        }
    }
}

/// Why an image is not a node this board runs.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ImageError {
    #[error("the image is for chip {found:#06x}, not the ESP32-P4, {ESP32_P4:#06x}")]
    Chip { found: u16 },
    #[error(
        "the image has no description: its magic is {found:#010x}, not {DESCRIPTION_MAGIC:#010x}"
    )]
    Description { found: u32 },
    #[error("not an app image: its magic is {found:#04x}, not {MAGIC:#04x}")]
    Magic { found: u8 },
    #[error("the image is {found:?}, not {expected:?}")]
    Project {
        expected: &'static str,
        found: String,
    },
    #[error("the image runs on chip revisions {min} to {max}, and the board is {REVISION}")]
    Revision { min: u16, max: u16 },
    #[error("the image's first segment is {found} B, too short for a description")]
    Segment { found: u32 },
    #[error("the image has {found} segments, not 1 to {SEGMENTS_MAX}")]
    Segments { found: u8 },
    #[error("the image's flag for an appended SHA-256 is {found}, not 1")]
    Unhashed { found: u8 },
    #[error("the image's version")]
    Version(#[source] ParseVersionError),
}

/// The version of the node whose image starts with `head`, matching `profile`'s project name.
pub fn node(head: &[u8; HEAD], profile: ImageProfile) -> Result<Version, ImageError> {
    #[expect(
        clippy::indexing_slicing,
        reason = "every caller passes a constant offset below HEAD - 1"
    )]
    let half = |at| u16::from_le_bytes([head[at], head[at + 1]]);
    let word = |at| u32::from(half(at)) | u32::from(half(at + 2)) << 16;
    if head[0] != MAGIC {
        return Err(ImageError::Magic { found: head[0] });
    }
    if !(1..=SEGMENTS_MAX).contains(&head[1]) {
        return Err(ImageError::Segments { found: head[1] });
    }
    let (chip, min, max) = (half(12), half(15), half(17));
    if chip != ESP32_P4 {
        return Err(ImageError::Chip { found: chip });
    }
    if !(min..=max).contains(&REVISION) {
        return Err(ImageError::Revision { min, max });
    }
    if head[23] != 1 {
        return Err(ImageError::Unhashed { found: head[23] });
    }
    let segment = word(SEGMENT + 4);
    if segment < u32::from(DESCRIPTION_LEN) {
        return Err(ImageError::Segment { found: segment });
    }
    let found = word(DESCRIPTION);
    if found != DESCRIPTION_MAGIC {
        return Err(ImageError::Description { found });
    }
    let expected = profile.project_name();
    let project = text(&head[DESCRIPTION + 48..DESCRIPTION + 80]);
    if project != expected {
        return Err(ImageError::Project {
            expected,
            found: project,
        });
    }
    text(&head[DESCRIPTION + 16..DESCRIPTION + 48])
        .parse()
        .map_err(ImageError::Version)
}

/// A description's field up to its NUL, or whole if it has none.
fn text(field: &[u8]) -> String {
    let before = field.split(|&byte| byte == 0).next().unwrap_or_default();
    String::from_utf8_lossy(before).into_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A node's image for `profile`, at version 1.2.3.
    pub(crate) fn head_for(profile: ImageProfile) -> [u8; HEAD] {
        let mut head = [0; HEAD];
        head[0] = 0xE9;
        head[1] = 7;
        head[12] = 0x12;
        head[15] = 1;
        head[17] = 199;
        head[23] = 1;
        head[29] = 1;
        head[32..36].copy_from_slice(&[0x32, 0x54, 0xCD, 0xAB]);
        head[48..53].copy_from_slice(b"1.2.3");
        let name = profile.project_name().as_bytes();
        head[80..80 + name.len()].copy_from_slice(name);
        head
    }

    /// A node's image as `espflash` heads it, at version 1.2.3.
    pub(crate) fn head() -> [u8; HEAD] {
        head_for(ImageProfile::Unfused)
    }

    fn altered(at: usize, bytes: &[u8]) -> Result<Version, ImageError> {
        let mut head = head();
        head[at..at + bytes.len()].copy_from_slice(bytes);
        node(&head, ImageProfile::Unfused)
    }

    #[test]
    fn a_node_gives_its_version() {
        assert_eq!(
            node(&head(), ImageProfile::Unfused).map(|v| v.to_string()),
            Ok("1.2.3".to_owned())
        );
        assert_eq!(
            node(&head_for(ImageProfile::Fused), ImageProfile::Fused).map(|v| v.to_string()),
            Ok("1.2.3".to_owned())
        );
    }

    #[test]
    fn cross_profile_images_are_refused() {
        assert_eq!(
            node(&head_for(ImageProfile::Fused), ImageProfile::Unfused),
            Err(ImageError::Project {
                expected: NODE_UNFUSED,
                found: NODE_FUSED.to_owned(),
            })
        );
        assert_eq!(
            node(&head_for(ImageProfile::Unfused), ImageProfile::Fused),
            Err(ImageError::Project {
                expected: NODE_FUSED,
                found: NODE_UNFUSED.to_owned(),
            })
        );
    }

    #[test]
    fn a_blank_slot_is_no_image() {
        assert_eq!(
            node(&[0xFF; HEAD], ImageProfile::Unfused),
            Err(ImageError::Magic { found: 0xFF })
        );
    }

    #[test]
    fn anything_but_1_to_16_segments_is_refused() {
        assert!(altered(1, &[1]).is_ok());
        assert!(altered(1, &[16]).is_ok());
        assert_eq!(altered(1, &[0]), Err(ImageError::Segments { found: 0 }));
        assert_eq!(altered(1, &[17]), Err(ImageError::Segments { found: 17 }));
    }

    #[test]
    fn a_first_segment_with_no_room_for_a_description_is_refused() {
        assert_eq!(
            altered(28, &[255, 0, 0, 0]),
            Err(ImageError::Segment { found: 255 })
        );
    }

    #[test]
    fn another_chip_s_image_is_refused() {
        assert_eq!(altered(12, &[9, 0]), Err(ImageError::Chip { found: 9 }));
    }

    #[test]
    fn an_image_for_other_revisions_is_refused() {
        assert!(altered(15, &[103, 0, 103, 0]).is_ok());
        assert_eq!(
            altered(15, &[0x2C, 1, 0x8F, 1]),
            Err(ImageError::Revision { min: 300, max: 399 })
        );
        assert_eq!(
            altered(17, &[102, 0]),
            Err(ImageError::Revision { min: 1, max: 102 })
        );
    }

    #[test]
    fn an_image_the_bootloader_would_not_hash_is_refused() {
        assert_eq!(altered(23, &[0]), Err(ImageError::Unhashed { found: 0 }));
    }

    #[test]
    fn an_image_without_a_description_is_refused() {
        assert_eq!(
            altered(32, &[0; 4]),
            Err(ImageError::Description { found: 0 })
        );
    }

    #[test]
    fn an_image_of_another_project_is_refused() {
        for project in ["tender-fw-ui\0\0", "libespidf\0\0\0\0\0", "tender-fw-nodf"] {
            let found = project.trim_end_matches('\0').to_owned();
            assert_eq!(
                altered(80, project.as_bytes()),
                Err(ImageError::Project {
                    expected: NODE_UNFUSED,
                    found,
                })
            );
        }
    }

    #[test]
    fn a_project_that_fills_its_field_is_refused_whole() {
        assert_eq!(
            altered(80, &[b'x'; 32]),
            Err(ImageError::Project {
                expected: NODE_UNFUSED,
                found: "x".repeat(32)
            })
        );
    }

    #[test]
    fn a_version_that_does_not_parse_is_refused() {
        assert!(matches!(
            altered(48, b"dca92c4-dirty"),
            Err(ImageError::Version(_))
        ));
    }

    #[test]
    fn a_byte_no_check_reads_changes_nothing() {
        let read = |at| matches!(at, 0 | 1 | 12 | 13 | 15..=18 | 23 | 28..=35 | 48..=111);
        for (at, byte) in (0..HEAD).zip(head()).filter(|&(at, _)| !read(at)) {
            assert_eq!(
                altered(at, &[!byte]),
                node(&head(), ImageProfile::Unfused),
                "byte {at}"
            );
        }
    }
}
