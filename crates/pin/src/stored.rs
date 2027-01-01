//! Spec 07, Stored PIN: the value NVS holds and the marker beside it.

use core::ops::Deref;

use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::kdf::bind_tag;
use crate::{BindTag, Hash, Iterations, Pin, Salt, derive};

pub const STORED_LEN: usize = 54;
pub const VERSION: u8 = 1;
/// Version 2 carries a 32-byte HMAC-SHA256 seed-binding tag after the PBKDF2 hash.
pub const VERSION_BOUND: u8 = 2;
pub const STORED_BOUND_LEN: usize = STORED_LEN + 32;
pub const STORED_MAX_LEN: usize = STORED_BOUND_LEN;
/// The value of the key that says a PIN was set.
pub const MARKER: [u8; 1] = [1];

/// Stack-allocated encoded PIN bytes (54 B for v1, 86 B for v2), zeroized on drop.
#[derive(Clone, Eq, PartialEq, Zeroize, ZeroizeOnDrop)]
pub struct EncodedPin {
    bytes: [u8; STORED_MAX_LEN],
    len: usize,
}

impl EncodedPin {
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        #[expect(
            clippy::indexing_slicing,
            reason = "len is STORED_LEN or STORED_BOUND_LEN, both <= STORED_MAX_LEN"
        )]
        &self.bytes[..self.len]
    }
}

impl Deref for EncodedPin {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// Why a stored value is not a PIN; it names lengths and numbers, never contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unreadable {
    #[error("the stored PIN is empty")]
    Empty,
    #[error("the stored PIN asks for {iterations} iterations")]
    Iterations { iterations: u32 },
    #[error("the stored PIN is {len} bytes")]
    Length { len: usize },
    #[error("the stored PIN has format version {version}")]
    Version { version: u8 },
}

/// A set PIN: what verifies it, its optional v2 seed-binding tag, and how many attempts have
/// failed in a row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredPin {
    binding: Option<BindTag>,
    failed_attempts: u8,
    hash: Hash,
    iterations: Iterations,
    salt: Salt,
}

impl StoredPin {
    /// Creates an unbound v1 stored PIN (unfused profile).
    #[must_use]
    pub fn new(pin: &Pin, salt: Salt, iterations: Iterations) -> Self {
        Self {
            binding: None,
            failed_attempts: 0,
            hash: derive(pin, &salt, iterations),
            iterations,
            salt,
        }
    }

    /// Creates a v2 stored PIN cryptographically bound to `seed_entropy` (fused profile).
    #[must_use]
    pub fn new_bound(pin: &Pin, salt: Salt, iterations: Iterations, seed_entropy: &[u8]) -> Self {
        let hash = derive(pin, &salt, iterations);
        let binding = bind_tag(seed_entropy, VERSION_BOUND, iterations, &salt, &hash);
        Self {
            binding: Some(binding),
            failed_attempts: 0,
            hash,
            iterations,
            salt,
        }
    }

    /// Returns a v2 copy bound to `seed_entropy` with zero failed attempts.
    #[must_use]
    pub fn bind(&self, seed_entropy: &[u8]) -> Self {
        let binding = bind_tag(
            seed_entropy,
            VERSION_BOUND,
            self.iterations,
            &self.salt,
            &self.hash,
        );
        Self {
            binding: Some(binding),
            failed_attempts: 0,
            hash: self.hash.clone(),
            iterations: self.iterations,
            salt: self.salt.clone(),
        }
    }

    /// Whether this record carries a v2 seed-binding tag.
    #[must_use]
    pub const fn is_bound(&self) -> bool {
        self.binding.is_some()
    }

    /// Whether this v2 record's tag matches `seed_entropy` in constant time. Always false for v1.
    #[must_use]
    pub fn matches_seed(&self, seed_entropy: &[u8]) -> bool {
        self.binding.as_ref().is_some_and(|tag| {
            *tag == bind_tag(
                seed_entropy,
                VERSION_BOUND,
                self.iterations,
                &self.salt,
                &self.hash,
            )
        })
    }

    /// Whether `pin` is the one set, compared in constant time.
    #[must_use]
    pub fn matches(&self, pin: &Pin) -> bool {
        derive(pin, &self.salt, self.iterations) == self.hash
    }

    #[must_use]
    pub const fn failed_attempts(&self) -> u8 {
        self.failed_attempts
    }

    pub(crate) fn with_failed_attempts(&self, failed_attempts: u8) -> Self {
        Self {
            failed_attempts,
            ..self.clone()
        }
    }

    /// Encodes v1 (54 B) or v2 (86 B) without losing a v2 binding tag.
    #[must_use]
    pub fn to_bytes(&self) -> EncodedPin {
        let version = if self.binding.is_some() {
            VERSION_BOUND
        } else {
            VERSION
        };
        let iterations = u32::from(self.iterations).to_be_bytes();
        let mut bytes = [0; STORED_MAX_LEN];
        let base = [version, self.failed_attempts]
            .into_iter()
            .chain(iterations)
            .chain(*self.salt.as_bytes())
            .chain(*self.hash.as_bytes());
        let len = if let Some(tag) = &self.binding {
            for (to, from) in bytes.iter_mut().zip(base.chain(*tag.as_bytes())) {
                *to = from;
            }
            STORED_BOUND_LEN
        } else {
            for (to, from) in bytes.iter_mut().zip(base) {
                *to = from;
            }
            STORED_LEN
        };
        EncodedPin { bytes, len }
    }
}

impl TryFrom<&[u8]> for StoredPin {
    type Error = Unreadable;

    fn try_from(bytes: &[u8]) -> Result<Self, Unreadable> {
        let len = bytes.len();
        let &version = bytes.first().ok_or(Unreadable::Empty)?;
        if version != VERSION && version != VERSION_BOUND {
            return Err(Unreadable::Version { version });
        }
        let wrong_length = Unreadable::Length { len };
        let (&[_, failed_attempts], rest) = bytes.split_first_chunk().ok_or(wrong_length)?;
        let (&iterations, rest) = rest.split_first_chunk().ok_or(wrong_length)?;
        let (&salt, rest) = rest.split_first_chunk::<16>().ok_or(wrong_length)?;
        let (&hash, rest) = rest.split_first_chunk::<32>().ok_or(wrong_length)?;
        let binding = match version {
            VERSION => {
                if !rest.is_empty() {
                    return Err(wrong_length);
                }
                None
            }
            VERSION_BOUND => {
                let tag = <[u8; 32]>::try_from(rest).map_err(|_| wrong_length)?;
                Some(BindTag::from(tag))
            }
            _ => unreachable!("version validated above"),
        };
        let iterations = Iterations::try_from(u32::from_be_bytes(iterations))
            .map_err(|iterations| Unreadable::Iterations { iterations })?;
        Ok(Self {
            binding,
            failed_attempts,
            hash: Hash::from(hash),
            iterations,
            salt: Salt::from(salt),
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{MAX_ITERATIONS, MIN_ITERATIONS};

    fn blob(version: u8, attempts: u8, iterations: u32) -> Vec<u8> {
        let mut out = [
            &[version, attempts][..],
            &iterations.to_be_bytes(),
            &[0xaa; 16],
            &[0xbb; 32],
        ]
        .concat();
        if version == VERSION_BOUND {
            out.extend_from_slice(&[0xcc; 32]);
        }
        out
    }

    #[test]
    fn the_layout_is_fixed_for_v1_and_v2() {
        let v1 = blob(VERSION, 3, 20_000);
        let stored_v1 = StoredPin::try_from(v1.as_slice()).unwrap();
        assert_eq!(stored_v1.failed_attempts(), 3);
        assert!(!stored_v1.is_bound());
        assert_eq!(stored_v1.to_bytes().as_slice(), v1.as_slice());

        let v2 = blob(VERSION_BOUND, 4, 20_000);
        let stored_v2 = StoredPin::try_from(v2.as_slice()).unwrap();
        assert_eq!(stored_v2.failed_attempts(), 4);
        assert!(stored_v2.is_bound());
        assert_eq!(stored_v2.to_bytes().as_slice(), v2.as_slice());
    }

    #[test]
    fn a_new_pin_matches_itself_only() {
        let pin = Pin::try_from(*b"123456").unwrap();
        let other = Pin::try_from(*b"123457").unwrap();
        let iterations = Iterations::try_from(MIN_ITERATIONS).unwrap();
        let stored = StoredPin::new(&pin, Salt::from([9; 16]), iterations);
        assert_eq!(stored.failed_attempts(), 0);
        assert!(!stored.is_bound());
        assert!(!stored.matches_seed(&[0; 16]));
        assert!(stored.matches(&pin));
        assert!(!stored.matches(&other));
    }

    #[test]
    fn a_bound_pin_matches_only_its_seed_and_survives_attempt_updates() {
        let pin = Pin::try_from(*b"123456").unwrap();
        let seed_a = [0x11_u8; 16];
        let seed_b = [0x22_u8; 16];
        let iterations = Iterations::try_from(MIN_ITERATIONS).unwrap();
        let bound = StoredPin::new_bound(&pin, Salt::from([9; 16]), iterations, &seed_a);
        assert!(bound.is_bound());
        assert!(bound.matches(&pin));
        assert!(bound.matches_seed(&seed_a));
        assert!(!bound.matches_seed(&seed_b));

        // Failed attempt updates exclude `failed_attempts` from the tag.
        let attempted = bound.with_failed_attempts(5);
        let round_trip = StoredPin::try_from(attempted.to_bytes().as_slice()).unwrap();
        assert_eq!(round_trip.failed_attempts(), 5);
        assert!(round_trip.matches(&pin));
        assert!(round_trip.matches_seed(&seed_a));
        assert!(!round_trip.matches_seed(&seed_b));

        // Binding an existing v1 verifier produces the exact same tag as `new_bound`.
        let pending = StoredPin::new(&pin, Salt::from([9; 16]), iterations);
        assert_eq!(pending.bind(&seed_a), bound);
    }

    #[test]
    fn tampering_with_any_bound_field_invalidates_seed_match() {
        let pin = Pin::try_from(*b"654321").unwrap();
        let seed = [0x33_u8; 32];
        let iterations = Iterations::try_from(MIN_ITERATIONS).unwrap();
        let bound = StoredPin::new_bound(&pin, Salt::from([4; 16]), iterations, &seed);
        let bytes = bound.to_bytes();
        for offset in 2..STORED_BOUND_LEN {
            let mut mutated = bytes.as_slice().to_vec();
            mutated[offset] ^= 1;
            if let Ok(parsed) = StoredPin::try_from(mutated.as_slice()) {
                assert!(!parsed.matches_seed(&seed), "tampered byte {offset}");
            }
        }
    }

    #[test]
    fn each_unreadable_value_has_its_own_error() {
        let read = |bytes: &[u8]| StoredPin::try_from(bytes);
        let good_v1 = blob(VERSION, 0, 20_000);
        let good_v2 = blob(VERSION_BOUND, 0, 20_000);
        assert_eq!(read(&[]), Err(Unreadable::Empty));
        assert_eq!(
            read(&blob(3, 0, 20_000)),
            Err(Unreadable::Version { version: 3 })
        );
        for len in [1, 2, 6, 22, 53] {
            assert_eq!(read(&good_v1[..len]), Err(Unreadable::Length { len }));
        }
        let long_v1 = [good_v1.as_slice(), &[0]].concat();
        assert_eq!(read(&long_v1), Err(Unreadable::Length { len: 55 }));
        for len in [54, 55, 85] {
            assert_eq!(read(&good_v2[..len]), Err(Unreadable::Length { len }));
        }
        let long_v2 = [good_v2.as_slice(), &[0]].concat();
        assert_eq!(read(&long_v2), Err(Unreadable::Length { len: 87 }));
        for iterations in [0, MIN_ITERATIONS - 1, MAX_ITERATIONS + 1, u32::MAX] {
            assert_eq!(
                read(&blob(VERSION, 0, iterations)),
                Err(Unreadable::Iterations { iterations })
            );
            assert_eq!(
                read(&blob(VERSION_BOUND, 0, iterations)),
                Err(Unreadable::Iterations { iterations })
            );
        }
    }

    #[test]
    fn debug_shows_no_salt_hash_or_binding_tag() {
        let stored = StoredPin::try_from(blob(VERSION_BOUND, 0, 20_000).as_slice()).unwrap();
        let text = format!("{stored:?}");
        assert!(
            text.contains("Salt([redacted])")
                && text.contains("Hash([redacted])")
                && text.contains("BindTag([redacted])")
        );
        assert!(!text.contains("170") && !text.contains("187") && !text.contains("204"));
    }

    proptest! {
        #[test]
        fn a_v1_or_v2_value_read_encodes_back(
            bound: bool,
            attempts: u8,
            iterations in MIN_ITERATIONS..=MAX_ITERATIONS,
            rest in proptest::collection::vec(any::<u8>(), 80),
        ) {
            let (version, tail) = if bound {
                (VERSION_BOUND, &rest[..80])
            } else {
                (VERSION, &rest[..48])
            };
            let bytes = [&[version, attempts][..], &iterations.to_be_bytes(), tail].concat();
            let stored = StoredPin::try_from(bytes.as_slice()).unwrap();
            let encoded = stored.to_bytes();
            prop_assert_eq!(encoded.as_slice(), bytes.as_slice());
        }

        #[test]
        fn only_54_or_86_bytes_are_ever_read(bytes in proptest::collection::vec(any::<u8>(), 0..100)) {
            if let Ok(stored) = StoredPin::try_from(bytes.as_slice()) {
                let expected = if stored.is_bound() { STORED_BOUND_LEN } else { STORED_LEN };
                prop_assert_eq!(bytes.len(), expected);
            }
        }
    }
}
