//! Spec 03, The stored seed: a seed's entropy and the one value NVS keeps it in.

pub mod slot;
pub mod words;

use core::fmt;

use zeroize::ZeroizeOnDrop;

pub const VERSION: u8 = 1;
/// In bytes, the entropy of 12 words: 128 bits (spec 03, External evidence).
pub const TWELVE: usize = 16;
/// In bytes, the entropy of 24 words: 256 bits (spec 03, External evidence).
pub const TWENTY_FOUR: usize = 32;
/// In bytes, the longest stored value: version, backup, the entropy of 24 words.
pub const STORED_MAX: usize = 2 + TWENTY_FOUR;

const SHOWN: u8 = 0;
const ACKNOWLEDGED: u8 = 1;

/// A seed's BIP 39 entropy. `Debug` shows its word count only, and it has no `Display`.
#[derive(Clone, Eq, PartialEq, ZeroizeOnDrop)]
pub enum Entropy {
    Twelve([u8; TWELVE]),
    TwentyFour([u8; TWENTY_FOUR]),
}

impl Entropy {
    pub const fn words(&self) -> usize {
        match self {
            Self::Twelve(_) => 12,
            Self::TwentyFour(_) => 24,
        }
    }

    pub fn reveal(&self) -> &[u8] {
        match self {
            Self::Twelve(bytes) => bytes,
            Self::TwentyFour(bytes) => bytes,
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        <[u8; TWELVE]>::try_from(bytes)
            .map(Self::Twelve)
            .or_else(|_| <[u8; TWENTY_FOUR]>::try_from(bytes).map(Self::TwentyFour))
            .ok()
    }
}

impl fmt::Debug for Entropy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Entropy({} words)", self.words())
    }
}

/// Whether a person has tapped "I wrote them down" for the seed's words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backup {
    Acknowledged,
    Shown,
}

/// The value NVS keeps under `tender`/`seed0`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stored {
    pub backup: Backup,
    pub entropy: Entropy,
}

/// Why a stored value does not parse. Its text never carries the entropy.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unreadable {
    #[error(
        "the stored seed is format version {VERSION}, {len} bytes, with backup byte {found:#04x}, \
         neither shown nor acknowledged"
    )]
    Backup { found: u8, len: usize },
    #[error("the stored seed is empty, 0 bytes, with no format version")]
    Empty,
    #[error(
        "the stored seed is format version {VERSION}, {len} bytes, not {} or {}",
        2 + TWELVE,
        2 + TWENTY_FOUR
    )]
    Length { len: usize },
    /// Its version is not named, as a value this long is not read.
    #[error("the stored seed is {len} bytes, longer than any of version {VERSION}")]
    Long { len: usize },
    #[error("the stored seed is format version {found}, {len} bytes, not version {VERSION}")]
    Version { found: u8, len: usize },
}

impl From<&Stored> for Vec<u8> {
    fn from(stored: &Stored) -> Self {
        let backup = match stored.backup {
            Backup::Acknowledged => ACKNOWLEDGED,
            Backup::Shown => SHOWN,
        };
        [&[VERSION, backup][..], stored.entropy.reveal()].concat()
    }
}

impl TryFrom<&[u8]> for Stored {
    type Error = Unreadable;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        let len = bytes.len();
        if len > STORED_MAX {
            return Err(Unreadable::Long { len });
        }
        let [version, rest @ ..] = bytes else {
            return Err(Unreadable::Empty);
        };
        if *version != VERSION {
            return Err(Unreadable::Version {
                found: *version,
                len,
            });
        }
        let [backup, entropy @ ..] = rest else {
            return Err(Unreadable::Length { len });
        };
        let entropy = Entropy::parse(entropy).ok_or(Unreadable::Length { len })?;
        let backup = match *backup {
            ACKNOWLEDGED => Backup::Acknowledged,
            SHOWN => Backup::Shown,
            found => return Err(Unreadable::Backup { found, len }),
        };
        Ok(Self { backup, entropy })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entropy of BIP 39's published English test vectors, never a real seed (spec 03, Secrets).
    const ZEROS: [u8; TWELVE] = [0; TWELVE];
    const SEVENS: [u8; TWENTY_FOUR] = [0x7f; TWENTY_FOUR];

    fn stored(backup: u8, entropy: &[u8]) -> Vec<u8> {
        [&[VERSION, backup][..], entropy].concat()
    }

    #[test]
    fn a_stored_seed_reads_its_backup_and_its_entropy_of_12_or_24_words() {
        assert_eq!(
            Stored::try_from(stored(ACKNOWLEDGED, &ZEROS).as_slice()),
            Ok(Stored {
                backup: Backup::Acknowledged,
                entropy: Entropy::Twelve(ZEROS),
            })
        );
        assert_eq!(
            Stored::try_from(stored(SHOWN, &SEVENS).as_slice()),
            Ok(Stored {
                backup: Backup::Shown,
                entropy: Entropy::TwentyFour(SEVENS),
            })
        );
    }

    #[test]
    fn a_stored_seed_refuses_what_it_cannot_parse() {
        let cases: [(&[u8], Unreadable); 7] = [
            (&[], Unreadable::Empty),
            (&[VERSION], Unreadable::Length { len: 1 }),
            (&[2, ACKNOWLEDGED], Unreadable::Version { found: 2, len: 2 }),
            (
                &stored(ACKNOWLEDGED, &[0; 15]),
                Unreadable::Length { len: 17 },
            ),
            (
                &stored(ACKNOWLEDGED, &[0; 31]),
                Unreadable::Length { len: 33 },
            ),
            (
                &stored(ACKNOWLEDGED, &[0; 33]),
                Unreadable::Long { len: 35 },
            ),
            (&stored(2, &ZEROS), Unreadable::Backup { found: 2, len: 18 }),
        ];
        for (bytes, unreadable) in cases {
            assert_eq!(Stored::try_from(bytes), Err(unreadable), "{bytes:02x?}");
        }
    }

    #[test]
    fn a_stored_seed_of_a_wrong_length_is_refused_whatever_its_backup_byte() {
        assert_eq!(
            Stored::try_from(stored(2, &[0; 20]).as_slice()),
            Err(Unreadable::Length { len: 22 })
        );
    }

    #[test]
    fn a_stored_seed_reads_back_as_written() {
        let written = [
            Stored {
                backup: Backup::Acknowledged,
                entropy: Entropy::Twelve(ZEROS),
            },
            Stored {
                backup: Backup::Shown,
                entropy: Entropy::TwentyFour(SEVENS),
            },
        ];
        assert!(written.iter().all(|stored| {
            Stored::try_from(Vec::from(stored).as_slice()).as_ref() == Ok(stored)
        }));
    }

    #[test]
    fn stored_max_holds_the_longest_value() {
        assert_eq!(stored(ACKNOWLEDGED, &SEVENS).len(), STORED_MAX);
    }

    #[test]
    fn entropy_debug_shows_its_word_count_only() {
        let stored = Stored {
            backup: Backup::Acknowledged,
            entropy: Entropy::TwentyFour(SEVENS),
        };
        assert_eq!(
            format!("{stored:?}"),
            "Stored { backup: Acknowledged, entropy: Entropy(24 words) }"
        );
    }

    #[test]
    fn unreadable_names_the_length_and_any_version_read() {
        let texts = [
            (
                Unreadable::Backup { found: 9, len: 18 },
                "version 1, 18 bytes",
            ),
            (Unreadable::Empty, "0 bytes"),
            (Unreadable::Length { len: 20 }, "version 1, 20 bytes"),
            (Unreadable::Long { len: 35 }, "35 bytes"),
            (
                Unreadable::Version { found: 7, len: 34 },
                "version 7, 34 bytes",
            ),
        ];
        for (unreadable, named) in texts {
            assert!(unreadable.to_string().contains(named), "{unreadable}");
        }
    }
}
