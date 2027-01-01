//! Spec 07, Stored PIN: PBKDF2-HMAC-SHA256 over SHA-256's compression function.

use sha2::digest::generic_array::GenericArray;
use sha2::{Digest, Sha256, compress256};
use zeroize::Zeroize;

use crate::{BindTag, Hash, Pin, Salt};

const PIN_BIND_DOMAIN: &[u8] = b"tender-pin-bind-v1";

pub const DEFAULT_ITERATIONS: u32 = 20_000;
pub const MIN_ITERATIONS: u32 = 1_000;
/// Bounds how long a verify takes, whatever a stored value asks for.
pub const MAX_ITERATIONS: u32 = 100_000;

/// A PBKDF2 iteration count within [`MIN_ITERATIONS`] and [`MAX_ITERATIONS`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Iterations(u32);

impl Default for Iterations {
    fn default() -> Self {
        Self(DEFAULT_ITERATIONS)
    }
}

impl TryFrom<u32> for Iterations {
    type Error = u32;

    fn try_from(count: u32) -> Result<Self, u32> {
        (MIN_ITERATIONS..=MAX_ITERATIONS)
            .contains(&count)
            .then_some(Self(count))
            .ok_or(count)
    }
}

impl From<Iterations> for u32 {
    fn from(count: Iterations) -> Self {
        count.0
    }
}

pub fn derive(pin: &Pin, salt: &Salt, iterations: Iterations) -> Hash {
    Hash::from(pbkdf2_hmac_sha256(
        pin.as_bytes(),
        salt.as_bytes(),
        iterations.0,
    ))
}

/// Standard HMAC-SHA256 (RFC 2104) over concatenated message parts, zeroizing key material.
pub(crate) fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0_u8; BLOCK];
    if key.len() > BLOCK {
        let mut hashed: [u8; 32] = Sha256::digest(key).into();
        for (to, from) in key_block.iter_mut().zip(&hashed) {
            *to = *from;
        }
        hashed.zeroize();
    } else {
        for (to, from) in key_block.iter_mut().zip(key) {
            *to = *from;
        }
    }
    let mut ipad = key_block.map(|byte| byte ^ 0x36);
    let mut opad = key_block.map(|byte| byte ^ 0x5c);
    key_block.zeroize();

    let mut inner = Sha256::new();
    inner.update(ipad.as_slice());
    ipad.zeroize();
    for part in parts {
        inner.update(part);
    }
    let mut inner_digest: [u8; 32] = inner.finalize().into();

    let mut outer = Sha256::new();
    outer.update(opad.as_slice());
    opad.zeroize();
    outer.update(inner_digest.as_slice());
    inner_digest.zeroize();
    outer.finalize().into()
}

/// Derives the 32-byte tag binding a v2 stored PIN to `seed_entropy`, excluding `failed_attempts`.
pub(crate) fn bind_tag(
    seed_entropy: &[u8],
    version: u8,
    iterations: Iterations,
    salt: &Salt,
    hash: &Hash,
) -> BindTag {
    let mut subkey = hmac_sha256(PIN_BIND_DOMAIN, &[seed_entropy]);
    let iter_be = u32::from(iterations).to_be_bytes();
    let tag = hmac_sha256(
        &subkey,
        &[&[version], &iter_be, salt.as_bytes(), hash.as_bytes()],
    );
    subkey.zeroize();
    BindTag::from(tag)
}

/// SHA-256's initial hash value (FIPS 180-4 §5.3.3), which `sha2` does not export.
const INITIAL: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const BLOCK: usize = 64;

fn compress(state: &mut [u32; 8], block: &[u8; BLOCK]) {
    compress256(state, std::slice::from_ref(GenericArray::from_slice(block)));
}

/// Writes `words` big-endian over the front of `bytes`.
fn put_words(bytes: &mut [u8], words: &[u32; 8]) {
    for (chunk, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        *chunk = word.to_be_bytes();
    }
}

/// Puts SHA-256's padding after the `used` bytes of a message's last block, for a message of
/// `total` bytes; `used` is at most 55.
fn pad(block: &mut [u8; BLOCK], used: usize, total: u64) {
    for (i, byte) in block.iter_mut().enumerate().skip(used) {
        *byte = if i == used { 0x80 } else { 0 };
    }
    put_length(block, total);
}

/// Ends a block with its message's length in bits (FIPS 180-4 §5.1.1).
fn put_length(block: &mut [u8; BLOCK], total: u64) {
    if let Some(length) = block.last_chunk_mut::<8>() {
        *length = (total * 8).to_be_bytes();
    }
}

/// The midstate after one block of the HMAC key, each byte `XOR`ed with `pad_byte` (RFC 2104 §2).
fn keyed_state(key: &[u8; BLOCK], pad_byte: u8) -> [u32; 8] {
    let mut block = key.map(|byte| byte ^ pad_byte);
    let mut state = INITIAL;
    compress(&mut state, &block);
    block.zeroize();
    state
}

/// The first 32-byte block of PBKDF2 (RFC 2898 §5.2); `iterations` of 0 is taken as 1.
fn pbkdf2_hmac_sha256(key: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut key_block = [0; BLOCK];
    if key.len() > BLOCK {
        let mut digest: [u8; 32] = Sha256::digest(key).into();
        for (to, from) in key_block.iter_mut().zip(&digest) {
            *to = *from;
        }
        digest.zeroize();
    } else {
        for (to, from) in key_block.iter_mut().zip(key) {
            *to = *from;
        }
    }
    let mut ipad_state = keyed_state(&key_block, 0x36);
    let mut opad_state = keyed_state(&key_block, 0x5c);
    key_block.zeroize();

    let mut state = ipad_state;
    let mut block = [0; BLOCK];
    let mut used = 0;
    let mut total = BLOCK as u64;
    for &byte in salt.iter().chain(&1_u32.to_be_bytes()) {
        if let Some(slot) = block.get_mut(used) {
            *slot = byte;
        }
        used += 1;
        total += 1;
        if used == BLOCK {
            compress(&mut state, &block);
            used = 0;
        }
    }
    // The padding's 0x80 and 8-byte length need 9 bytes; without them it takes a block more.
    if used > BLOCK - 9 {
        for (i, byte) in block.iter_mut().enumerate().skip(used) {
            *byte = if i == used { 0x80 } else { 0 };
        }
        compress(&mut state, &block);
        block = [0; BLOCK];
        put_length(&mut block, total);
    } else {
        pad(&mut block, used, total);
    }
    compress(&mut state, &block);

    // Every later message is the key block and 32 bytes, so one padded block serves them all.
    pad(&mut block, 32, BLOCK as u64 + 32);
    let mut u = opad_state;
    put_words(&mut block, &state);
    compress(&mut u, &block);
    let mut sum = u;
    for _ in 1..iterations {
        put_words(&mut block, &u);
        state = ipad_state;
        compress(&mut state, &block);
        put_words(&mut block, &state);
        u = opad_state;
        compress(&mut u, &block);
        for (total, word) in sum.iter_mut().zip(&u) {
            *total ^= word;
        }
    }

    let mut out = [0; 32];
    put_words(&mut out, &sum);
    ipad_state.zeroize();
    opad_state.zeroize();
    state.zeroize();
    u.zeroize();
    sum.zeroize();
    block.zeroize();
    out
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use proptest::prelude::*;

    use super::*;

    fn hex(bytes: [u8; 32]) -> String {
        bytes.iter().fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        })
    }

    /// RFC 4231 §4.2–4.7 official HMAC-SHA256 test vectors.
    #[test]
    fn rfc_4231_hmac_sha256_vectors() {
        assert_eq!(
            hex(hmac_sha256(&[0x0b; 20], &[b"Hi There"])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(hmac_sha256(b"Jefe", &[b"what do ya want for nothing?"])),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(hmac_sha256(&[0xaa; 20], &[&[0xdd; 50]])),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        let key4: [u8; 25] = core::array::from_fn(|i| u8::try_from(i + 1).unwrap());
        assert_eq!(
            hex(hmac_sha256(&key4, &[&[0xcd; 50]])),
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
        );
        assert_eq!(
            hex(hmac_sha256(
                &[0xaa; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        assert_eq!(
            hex(hmac_sha256(
                &[0xaa; 131],
                &[
                    b"This is a test using a larger than block-size key and a larger than ",
                    b"block-size data. The key needs to be hashed before being used by the ",
                    b"HMAC algorithm."
                ]
            )),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
        );
    }

    /// RFC 7914 §11, the first 32 bytes of each 64-byte output.
    #[test]
    fn rfc_7914_vectors() {
        assert_eq!(
            hex(pbkdf2_hmac_sha256(b"passwd", b"salt", 1)),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
        assert_eq!(
            hex(pbkdf2_hmac_sha256(b"Password", b"NaCl", 80_000)),
            "4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56"
        );
    }

    /// Computed with OpenSSL through Python's `hashlib.pbkdf2_hmac`; no RFC lists them.
    #[test]
    fn openssl_vectors() {
        assert_eq!(
            hex(pbkdf2_hmac_sha256(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            hex(pbkdf2_hmac_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
        assert_eq!(
            hex(pbkdf2_hmac_sha256(&[b'a'; 80], b"salt", 2)),
            "dc650ed6f1a02656b1b83fca8adbbde748bbbd9099868c2d55173a32f5d7b9f4"
        );
        assert_eq!(
            hex(pbkdf2_hmac_sha256(&[b'a'; 64], &[b's'; 100], 3)),
            "43d6d2fd35410e0302f28c226742a4d7d4c472e0a36df493cc001d8637de5fc8"
        );
        let salt = Salt::from([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        let pin = Pin::try_from(*b"123456").unwrap();
        let hash = derive(&pin, &salt, Iterations::try_from(1_000).unwrap());
        assert_eq!(
            hex(*hash.as_bytes()),
            "6e3849111be8d3070634220666e93c55dbfd75e923f34d35716805464c0a7eaf"
        );
    }

    fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
        let mut block = [0; BLOCK];
        if key.len() > BLOCK {
            block[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let inner = Sha256::new()
            .chain_update(block.map(|b| b ^ 0x36))
            .chain_update(message)
            .finalize();
        Sha256::new()
            .chain_update(block.map(|b| b ^ 0x5c))
            .chain_update(inner)
            .finalize()
            .into()
    }

    proptest! {
        /// Against RFC 2898 written over `sha2`'s own hasher, across every padding length.
        #[test]
        fn matches_the_definition(
            key in proptest::collection::vec(any::<u8>(), 0..150),
            salt in proptest::collection::vec(any::<u8>(), 0..150),
            iterations in 1_u32..5,
        ) {
            let mut u = hmac(&key, &[salt.as_slice(), &1_u32.to_be_bytes()].concat());
            let mut sum = u;
            for _ in 1..iterations {
                u = hmac(&key, &u);
                sum.iter_mut().zip(u).for_each(|(a, b)| *a ^= b);
            }
            prop_assert_eq!(pbkdf2_hmac_sha256(&key, &salt, iterations), sum);
        }

        #[test]
        fn iterations_are_bounded(count: u32) {
            let within = (MIN_ITERATIONS..=MAX_ITERATIONS).contains(&count);
            prop_assert_eq!(Iterations::try_from(count).map(u32::from), if within { Ok(count) } else { Err(count) });
        }
    }
}
