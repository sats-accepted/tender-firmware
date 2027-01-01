//! Spec 04, Images: the release key's signature over an update's image.

use fips205::slh_dsa_sha2_128s::PublicKey;
use fips205::traits::{SerDes, Verifier};

use crate::file::SIGNATURE;

/// What the DER of an SLH-DSA-SHA2-128s public key starts with, before its 32 bytes (spec 04,
/// External evidence).
const DER: [u8; 18] = [
    0x30, 0x30, 0x30, 0x0B, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x14, 0x03,
    0x21, 0x00,
];
const CONTEXT: &[u8] = b"tender update v1";

/// Maximum SLH-DSA-SHA2-128s public keys embedded in an updater (primary plus cold backups).
pub const MAX_KEYS: usize = 3;

/// An SLH-DSA-SHA2-128s public key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Key([u8; 32]);

/// Why a set of SLH-DSA-SHA2-128s public keys is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum KeySetError {
    #[error("the update key set contains duplicate keys")]
    Duplicate,
    #[error("the update key set is empty")]
    Empty,
    #[error("update key {index} is not an SLH-DSA-SHA2-128s public key in DER")]
    InvalidDer { index: usize },
    #[error("the update key set has {count} keys, more than {MAX_KEYS}")]
    TooMany { count: usize },
}

/// One to [`MAX_KEYS`] distinct SLH-DSA-SHA2-128s public keys; an update passes if any verifies it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeySet {
    keys: [Key; MAX_KEYS],
    len: usize,
}

/// The SHA-256 of an image that a [`Key`] signed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Signed([u8; 32]);

/// Why an update is not trusted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Untrusted {
    #[error("reading the key this updater trusts: {0}")]
    Key(&'static str),
    #[error("the update is not signed by the key this updater trusts")]
    Signature,
}

impl Key {
    /// The key `der` holds, as OpenSSL writes a public key; none if it is of another kind.
    #[must_use]
    #[expect(
        clippy::indexing_slicing,
        reason = "at < DER.len(), which is prefix's length"
    )]
    pub const fn from_der(der: &[u8]) -> Option<Self> {
        let Some((prefix, rest)) = der.split_first_chunk::<18>() else {
            return None;
        };
        let Some((key, [])) = rest.split_first_chunk() else {
            return None;
        };
        let mut at = 0;
        while at < DER.len() {
            if prefix[at] != DER[at] {
                return None;
            }
            at += 1;
        }
        Some(Self(*key))
    }

    /// Whether `signature` is this key's over an image whose SHA-256, its appended digest
    /// included, is `sha256`. Takes tens of KB of stack.
    pub fn check(
        &self,
        sha256: [u8; 32],
        signature: &[u8; SIGNATURE],
    ) -> Result<Signed, Untrusted> {
        let key = PublicKey::try_from_bytes(self.0).map_err(Untrusted::Key)?;
        key.verify(&[CONTEXT, &sha256].concat(), signature, &[])
            .then_some(Signed(sha256))
            .ok_or(Untrusted::Signature)
    }

    const fn same(&self, other: &Self) -> bool {
        let mut at = 0;
        while at < 32 {
            #[expect(clippy::indexing_slicing, reason = "at < 32, the key's length")]
            if self.0[at] != other.0[at] {
                return false;
            }
            at += 1;
        }
        true
    }
}

impl KeySet {
    /// Parses 1 to [`MAX_KEYS`] distinct OpenSSL SPKI DER keys, rejecting empty, duplicate, or
    /// oversized sets.
    #[expect(
        clippy::indexing_slicing,
        reason = "indices are bounded by ders.len() <= MAX_KEYS"
    )]
    pub const fn from_ders(ders: &[&[u8]]) -> Result<Self, KeySetError> {
        if ders.is_empty() {
            return Err(KeySetError::Empty);
        }
        if ders.len() > MAX_KEYS {
            return Err(KeySetError::TooMany { count: ders.len() });
        }
        let mut keys = [Key([0; 32]); MAX_KEYS];
        let mut i = 0;
        while i < ders.len() {
            let Some(key) = Key::from_der(ders[i]) else {
                return Err(KeySetError::InvalidDer { index: i });
            };
            let mut prev = 0;
            while prev < i {
                if keys[prev].same(&key) {
                    return Err(KeySetError::Duplicate);
                }
                prev += 1;
            }
            keys[i] = key;
            i += 1;
        }
        Ok(Self {
            keys,
            len: ders.len(),
        })
    }

    #[must_use]
    pub fn as_slice(&self) -> &[Key] {
        #[expect(clippy::indexing_slicing, reason = "len <= MAX_KEYS by construction")]
        &self.keys[..self.len]
    }

    /// Whether `signature` verifies under any embedded key.
    pub fn check(
        &self,
        sha256: [u8; 32],
        signature: &[u8; SIGNATURE],
    ) -> Result<Signed, Untrusted> {
        for key in self.as_slice() {
            match key.check(sha256, signature) {
                Ok(signed) => return Ok(signed),
                Err(Untrusted::Signature) => {}
                Err(error @ Untrusted::Key(_)) => return Err(error),
            }
        }
        Err(Untrusted::Signature)
    }
}

impl Signed {
    #[must_use]
    pub const fn sha256(&self) -> [u8; 32] {
        self.0
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A [`Signed`] for `sha256`, whatever signed it.
    pub(crate) const fn signed(sha256: [u8; 32]) -> Signed {
        Signed(sha256)
    }

    /// A throwaway key's, and its signature over "tender update v1" and the digest below, both by
    /// OpenSSL 3.6.5.
    const KEY: &[u8] = include_bytes!("../tests/openssl/key.der");
    const SIGNED: &[u8; SIGNATURE] = include_bytes!("../tests/openssl/signature.bin");
    /// The SHA-256 of "an image".
    const SHA256: [u8; 32] = [
        0xA5, 0xDF, 0x3F, 0xDE, 0x7B, 0x20, 0x0C, 0x3F, 0xA2, 0x79, 0x11, 0x44, 0xC7, 0xE0, 0x5C,
        0x5C, 0x2B, 0xCE, 0xD4, 0xC6, 0xAD, 0x86, 0x3D, 0x3A, 0x4C, 0xF7, 0x6C, 0x97, 0x2C, 0x17,
        0x12, 0xF9,
    ];

    fn check(sha256: [u8; 32], signature: &[u8; SIGNATURE]) -> Option<Result<Signed, Untrusted>> {
        Key::from_der(KEY).map(|key| key.check(sha256, signature))
    }

    #[test]
    fn openssl_s_signature_of_an_image_is_trusted() {
        assert_eq!(check(SHA256, SIGNED), Some(Ok(Signed(SHA256))));
    }

    #[test]
    fn another_image_is_not_trusted() {
        let mut sha256 = SHA256;
        sha256[31] ^= 1;
        assert_eq!(check(sha256, SIGNED), Some(Err(Untrusted::Signature)));
    }

    #[test]
    fn a_signature_altered_anywhere_is_not_trusted() {
        for at in (0..SIGNATURE).step_by(97).chain([SIGNATURE - 1]) {
            let mut signature = *SIGNED;
            signature[at] ^= 1;
            assert_eq!(
                check(SHA256, &signature),
                Some(Err(Untrusted::Signature)),
                "{at}"
            );
        }
    }

    #[test]
    fn another_key_does_not_trust_it() {
        let mut der = KEY.to_vec();
        der[49] ^= 1;
        let other = Key::from_der(&der).map(|key| key.check(SHA256, SIGNED));
        assert_eq!(other, Some(Err(Untrusted::Signature)));
    }

    #[test]
    fn a_file_that_is_not_such_a_key_is_refused() {
        assert!(Key::from_der(KEY).is_some());
        assert_eq!(Key::from_der(&[]), None);
        assert_eq!(Key::from_der(&KEY[..49]), None);
        assert_eq!(Key::from_der(&[KEY, &[0]].concat()), None);
        // SLH-DSA-SHA2-128f's, one past 128s in NIST's list of algorithms.
        let mut fast = KEY.to_vec();
        fast[14] = 0x15;
        assert_eq!(Key::from_der(&fast), None);
    }

    fn distinct_der(delta: u8) -> Vec<u8> {
        let mut der = KEY.to_vec();
        der[49] ^= delta;
        der
    }

    #[test]
    fn key_set_accepts_one_to_three_distinct_keys_and_matches_any() {
        let other1 = distinct_der(1);
        let other2 = distinct_der(2);
        let single = KeySet::from_ders(&[KEY]).unwrap();
        assert_eq!(single.as_slice().len(), 1);
        assert_eq!(single.check(SHA256, SIGNED), Ok(Signed(SHA256)));

        let second_matches = KeySet::from_ders(&[other1.as_slice(), KEY]).unwrap();
        assert_eq!(second_matches.as_slice().len(), 2);
        assert_eq!(second_matches.check(SHA256, SIGNED), Ok(Signed(SHA256)));

        let third_matches =
            KeySet::from_ders(&[other1.as_slice(), other2.as_slice(), KEY]).unwrap();
        assert_eq!(third_matches.as_slice().len(), 3);
        assert_eq!(third_matches.check(SHA256, SIGNED), Ok(Signed(SHA256)));

        let none_match = KeySet::from_ders(&[other1.as_slice(), other2.as_slice()]).unwrap();
        assert_eq!(none_match.check(SHA256, SIGNED), Err(Untrusted::Signature));
    }

    #[test]
    fn key_set_rejects_empty_duplicate_oversized_and_invalid_ders() {
        let other1 = distinct_der(1);
        let other2 = distinct_der(2);
        let other3 = distinct_der(3);
        assert_eq!(KeySet::from_ders(&[]), Err(KeySetError::Empty));
        assert_eq!(KeySet::from_ders(&[KEY, KEY]), Err(KeySetError::Duplicate));
        assert_eq!(
            KeySet::from_ders(&[other1.as_slice(), KEY, other1.as_slice()]),
            Err(KeySetError::Duplicate)
        );
        assert_eq!(
            KeySet::from_ders(&[KEY, &other1, &other2, &other3]),
            Err(KeySetError::TooMany { count: 4 })
        );
        assert_eq!(
            KeySet::from_ders(&[KEY, &[]]),
            Err(KeySetError::InvalidDer { index: 1 })
        );
    }
}
