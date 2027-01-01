//! Spec 00, Config partition: Ed25519 authentication keys for version 2 fused configs.

use ring::signature::{ED25519, UnparsedPublicKey};

/// Maximum Ed25519 public keys embedded in a fused node for config verification.
pub const CONFIG_KEY_MAX: usize = 3;
/// Length of an Ed25519 signature in bytes.
pub const SIGNATURE_LEN: usize = 64;
/// Domain separation prefix signed ahead of the v2 header prefix and payload.
pub const SIGNING_CONTEXT: &[u8] = b"tender config v2";

/// OpenSSL / RFC 8410 `SubjectPublicKeyInfo` DER prefix for an Ed25519 public key (12 bytes before
/// the 32-byte key).
const SPKI_DER_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// An Ed25519 public key that authenticates version 2 config partitions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConfigKey([u8; 32]);

/// Why a set of config signing public keys is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigKeySetError {
    #[error("the config key set contains duplicate keys")]
    Duplicate,
    #[error("the config key set is empty")]
    Empty,
    #[error("config key {index} is not an Ed25519 public key in SPKI DER")]
    InvalidDer { index: usize },
    #[error("the config key set has {count} keys, more than {CONFIG_KEY_MAX}")]
    TooMany { count: usize },
}

/// One to [`CONFIG_KEY_MAX`] distinct Ed25519 public keys; a signed config passes if any verifies
/// its signature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConfigKeySet {
    keys: [ConfigKey; CONFIG_KEY_MAX],
    len: usize,
}

impl ConfigKey {
    /// Parses an OpenSSL / RFC 8410 SPKI DER Ed25519 public key (44 bytes).
    #[must_use]
    #[expect(
        clippy::indexing_slicing,
        reason = "at < SPKI_DER_PREFIX.len(), which is prefix's length"
    )]
    pub const fn from_der(der: &[u8]) -> Option<Self> {
        let Some((prefix, rest)) = der.split_first_chunk::<12>() else {
            return None;
        };
        let Some((key, [])) = rest.split_first_chunk::<32>() else {
            return None;
        };
        let mut at = 0;
        while at < SPKI_DER_PREFIX.len() {
            if prefix[at] != SPKI_DER_PREFIX[at] {
                return None;
            }
            at += 1;
        }
        Some(Self(*key))
    }

    /// Verifies `signature` over `message`.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8; SIGNATURE_LEN]) -> bool {
        UnparsedPublicKey::new(&ED25519, self.0)
            .verify(message, signature)
            .is_ok()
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

impl ConfigKeySet {
    /// Parses 1 to [`CONFIG_KEY_MAX`] distinct SPKI DER Ed25519 public keys, rejecting empty,
    /// duplicate, invalid, or oversized sets.
    #[expect(
        clippy::indexing_slicing,
        reason = "indices are bounded by ders.len() <= CONFIG_KEY_MAX"
    )]
    pub const fn from_ders(ders: &[&[u8]]) -> Result<Self, ConfigKeySetError> {
        if ders.is_empty() {
            return Err(ConfigKeySetError::Empty);
        }
        if ders.len() > CONFIG_KEY_MAX {
            return Err(ConfigKeySetError::TooMany { count: ders.len() });
        }
        let mut keys = [ConfigKey([0; 32]); CONFIG_KEY_MAX];
        let mut i = 0;
        while i < ders.len() {
            let Some(key) = ConfigKey::from_der(ders[i]) else {
                return Err(ConfigKeySetError::InvalidDer { index: i });
            };
            let mut prev = 0;
            while prev < i {
                if keys[prev].same(&key) {
                    return Err(ConfigKeySetError::Duplicate);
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
    pub fn as_slice(&self) -> &[ConfigKey] {
        #[expect(
            clippy::indexing_slicing,
            reason = "len <= CONFIG_KEY_MAX by construction"
        )]
        &self.keys[..self.len]
    }

    /// Whether `signature` verifies under any embedded key.
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8; SIGNATURE_LEN]) -> bool {
        self.as_slice()
            .iter()
            .any(|key| key.verify(message, signature))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spki(raw: [u8; 32]) -> [u8; 44] {
        let mut out = [0; 44];
        out[..12].copy_from_slice(&SPKI_DER_PREFIX);
        out[12..].copy_from_slice(&raw);
        out
    }

    #[test]
    fn key_set_accepts_distinct_spki_ders_and_rejects_bad_sets() {
        let k1 = spki([1; 32]);
        let k2 = spki([2; 32]);
        let k3 = spki([3; 32]);
        let k4 = spki([4; 32]);
        assert_eq!(ConfigKeySet::from_ders(&[]), Err(ConfigKeySetError::Empty));
        assert_eq!(
            ConfigKeySet::from_ders(&[&k1, &k1]),
            Err(ConfigKeySetError::Duplicate)
        );
        assert_eq!(
            ConfigKeySet::from_ders(&[&k1, &k2, &k3, &k4]),
            Err(ConfigKeySetError::TooMany { count: 4 })
        );
        assert_eq!(
            ConfigKeySet::from_ders(&[&k1, &k1[..43]]),
            Err(ConfigKeySetError::InvalidDer { index: 1 })
        );
        let mut wrong_oid = k1;
        wrong_oid[8] ^= 1;
        assert_eq!(ConfigKey::from_der(&wrong_oid), None);

        let set = ConfigKeySet::from_ders(&[&k1, &k2, &k3]).unwrap();
        assert_eq!(set.as_slice().len(), 3);
        assert_eq!(set.as_slice()[0], ConfigKey([1; 32]));
    }
}
