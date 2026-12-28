//! Spec 07, The stored PIN: the value NVS holds and the marker beside it.

use crate::{Hash, Iterations, Pin, Salt, derive};

pub const STORED_LEN: usize = 54;
pub const VERSION: u8 = 1;
/// The value of the key that says a PIN was set.
pub const MARKER: [u8; 1] = [1];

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

/// A set PIN: what verifies it, and how many attempts have failed in a row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredPin {
    failed_attempts: u8,
    hash: Hash,
    iterations: Iterations,
    salt: Salt,
}

impl StoredPin {
    pub fn new(pin: &Pin, salt: Salt, iterations: Iterations) -> Self {
        Self {
            failed_attempts: 0,
            hash: derive(pin, &salt, iterations),
            iterations,
            salt,
        }
    }

    /// Whether `pin` is the one set, compared in constant time.
    pub fn matches(&self, pin: &Pin) -> bool {
        derive(pin, &self.salt, self.iterations) == self.hash
    }

    pub const fn failed_attempts(&self) -> u8 {
        self.failed_attempts
    }

    pub(crate) fn with_failed_attempts(&self, failed_attempts: u8) -> Self {
        Self {
            failed_attempts,
            ..self.clone()
        }
    }
}

impl TryFrom<&[u8]> for StoredPin {
    type Error = Unreadable;

    fn try_from(bytes: &[u8]) -> Result<Self, Unreadable> {
        let len = bytes.len();
        let &version = bytes.first().ok_or(Unreadable::Empty)?;
        if version != VERSION {
            return Err(Unreadable::Version { version });
        }
        let wrong_length = Unreadable::Length { len };
        let (&[_, failed_attempts], rest) = bytes.split_first_chunk().ok_or(wrong_length)?;
        let (&iterations, rest) = rest.split_first_chunk().ok_or(wrong_length)?;
        let (&salt, rest) = rest.split_first_chunk::<16>().ok_or(wrong_length)?;
        let hash = <[u8; 32]>::try_from(rest).map_err(|_| wrong_length)?;
        let iterations = Iterations::try_from(u32::from_be_bytes(iterations))
            .map_err(|iterations| Unreadable::Iterations { iterations })?;
        Ok(Self {
            failed_attempts,
            hash: Hash::from(hash),
            iterations,
            salt: Salt::from(salt),
        })
    }
}

impl From<&StoredPin> for [u8; STORED_LEN] {
    fn from(stored: &StoredPin) -> Self {
        let iterations = u32::from(stored.iterations).to_be_bytes();
        let fields = [VERSION, stored.failed_attempts]
            .into_iter()
            .chain(iterations)
            .chain(*stored.salt.as_bytes())
            .chain(*stored.hash.as_bytes());
        let mut bytes = [0; STORED_LEN];
        for (to, from) in bytes.iter_mut().zip(fields) {
            *to = from;
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{MAX_ITERATIONS, MIN_ITERATIONS};

    fn blob(version: u8, attempts: u8, iterations: u32) -> Vec<u8> {
        [
            &[version, attempts][..],
            &iterations.to_be_bytes(),
            &[0xaa; 16],
            &[0xbb; 32],
        ]
        .concat()
    }

    #[test]
    fn the_layout_is_fixed() {
        let bytes = blob(VERSION, 3, 20_000);
        let stored = StoredPin::try_from(bytes.as_slice()).unwrap();
        assert_eq!(stored.failed_attempts(), 3);
        assert_eq!(<[u8; STORED_LEN]>::from(&stored).as_slice(), bytes);
    }

    #[test]
    fn a_new_pin_matches_itself_only() {
        let pin = Pin::try_from(*b"123456").unwrap();
        let other = Pin::try_from(*b"123457").unwrap();
        let iterations = Iterations::try_from(MIN_ITERATIONS).unwrap();
        let stored = StoredPin::new(&pin, Salt::from([9; 16]), iterations);
        assert_eq!(stored.failed_attempts(), 0);
        assert!(stored.matches(&pin));
        assert!(!stored.matches(&other));
    }

    #[test]
    fn each_unreadable_value_has_its_own_error() {
        let read = |bytes: &[u8]| StoredPin::try_from(bytes);
        let good = blob(VERSION, 0, 20_000);
        assert_eq!(read(&[]), Err(Unreadable::Empty));
        assert_eq!(
            read(&blob(2, 0, 20_000)),
            Err(Unreadable::Version { version: 2 })
        );
        for len in [1, 2, 6, 22, 53] {
            assert_eq!(read(&good[..len]), Err(Unreadable::Length { len }));
        }
        let long = [good.as_slice(), &[0]].concat();
        assert_eq!(read(&long), Err(Unreadable::Length { len: 55 }));
        for iterations in [0, MIN_ITERATIONS - 1, MAX_ITERATIONS + 1, u32::MAX] {
            assert_eq!(
                read(&blob(VERSION, 0, iterations)),
                Err(Unreadable::Iterations { iterations })
            );
        }
    }

    #[test]
    fn debug_shows_no_salt_or_hash() {
        let stored = StoredPin::try_from(blob(VERSION, 0, 20_000).as_slice()).unwrap();
        let text = format!("{stored:?}");
        assert!(text.contains("Salt([redacted])") && text.contains("Hash([redacted])"));
        assert!(!text.contains("170") && !text.contains("187"));
    }

    proptest! {
        #[test]
        fn a_value_read_encodes_back(
            attempts: u8,
            iterations in MIN_ITERATIONS..=MAX_ITERATIONS,
            rest in proptest::collection::vec(any::<u8>(), 48),
        ) {
            let bytes = [&[VERSION, attempts][..], &iterations.to_be_bytes(), &rest].concat();
            let stored = StoredPin::try_from(bytes.as_slice()).unwrap();
            let encoded = <[u8; STORED_LEN]>::from(&stored);
            prop_assert_eq!(encoded.as_slice(), bytes.as_slice());
        }

        #[test]
        fn only_54_bytes_are_ever_read(bytes in proptest::collection::vec(any::<u8>(), 0..80)) {
            if StoredPin::try_from(bytes.as_slice()).is_ok() {
                prop_assert_eq!(bytes.len(), STORED_LEN);
            }
        }
    }
}
