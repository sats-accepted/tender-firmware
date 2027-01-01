//! Spec 07, Secrets: the PIN, the digits typed towards it, its salt and its hash.

use std::fmt;

use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const PIN_LEN: usize = 6;

/// A byte offered as a digit was not ASCII `0` to `9`; the byte is left out, as it was typed
/// towards a PIN.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a PIN digit must be 0 to 9")]
pub struct PushError;

/// Six ASCII digits.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Pin([u8; PIN_LEN]);

impl Pin {
    pub(crate) const fn as_bytes(&self) -> &[u8; PIN_LEN] {
        &self.0
    }
}

impl TryFrom<[u8; PIN_LEN]> for Pin {
    type Error = PushError;

    fn try_from(mut digits: [u8; PIN_LEN]) -> Result<Self, PushError> {
        let pin = digits
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| Self(digits))
            .ok_or(PushError);
        digits.zeroize();
        pin
    }
}

impl PartialEq for Pin {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for Pin {}

impl fmt::Debug for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pin([redacted])")
    }
}

/// The digits typed so far, always fewer than [`PIN_LEN`].
#[derive(Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct PinEntry {
    digits: [u8; PIN_LEN],
    len: u8,
}

impl PinEntry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes an ASCII digit. The sixth returns the PIN and empties the entry.
    pub fn push(&mut self, digit: u8) -> Result<Option<Pin>, PushError> {
        if !digit.is_ascii_digit() {
            return Err(PushError);
        }
        let next = self.len();
        if let Some(slot) = self.digits.get_mut(next) {
            *slot = digit;
            self.len += 1;
        }
        if self.len() < PIN_LEN {
            return Ok(None);
        }
        let pin = Pin(self.digits);
        self.clear();
        Ok(Some(pin))
    }

    /// Takes off the last digit, or returns `false` with none to take.
    pub fn pop(&mut self) -> bool {
        let Some(len) = self.len.checked_sub(1) else {
            return false;
        };
        self.len = len;
        if let Some(slot) = self.digits.get_mut(usize::from(len)) {
            slot.zeroize();
        }
        true
    }

    pub fn clear(&mut self) {
        self.zeroize();
    }

    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl PartialEq for PinEntry {
    fn eq(&self, other: &Self) -> bool {
        (self.digits.ct_eq(&other.digits) & self.len.ct_eq(&other.len)).into()
    }
}

impl Eq for PinEntry {}

impl fmt::Debug for PinEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PinEntry({})", self.len)
    }
}

#[derive(Clone, Eq, PartialEq, Zeroize, ZeroizeOnDrop)]
pub struct Salt([u8; 16]);

impl Salt {
    pub(crate) const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl From<[u8; 16]> for Salt {
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for Salt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Salt([redacted])")
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Hash([u8; 32]);

impl Hash {
    pub(crate) const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for Hash {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl PartialEq for Hash {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for Hash {}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hash([redacted])")
    }
}

/// 32-byte HMAC-SHA256 tag binding a v2 stored PIN to the wallet's seed entropy (spec 07).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct BindTag([u8; 32]);

impl BindTag {
    pub(crate) const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for BindTag {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl PartialEq for BindTag {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for BindTag {}

impl fmt::Debug for BindTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BindTag([redacted])")
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn entry(digits: &[u8]) -> PinEntry {
        let mut entry = PinEntry::new();
        for &digit in digits {
            assert!(matches!(entry.push(digit), Ok(None)));
        }
        entry
    }

    #[test]
    fn the_sixth_digit_gives_the_pin_and_empties_the_entry() {
        let mut typed = entry(b"12345");
        assert_eq!(typed.push(b'6'), Ok(Some(Pin(*b"123456"))));
        assert_eq!((typed.len, typed.digits), (0, [0; PIN_LEN]));
    }

    #[test]
    fn pop_and_clear_wipe_the_digits() {
        let mut typed = entry(b"12");
        assert!(typed.pop());
        assert_eq!(typed.digits, [b'1', 0, 0, 0, 0, 0]);
        typed.clear();
        assert_eq!((typed.len, typed.digits), (0, [0; PIN_LEN]));
        assert!(!typed.pop());
    }

    #[test]
    fn debug_shows_no_secret() {
        assert_eq!(format!("{:?}", Pin(*b"123456")), "Pin([redacted])");
        assert_eq!(format!("{:?}", entry(b"123")), "PinEntry(3)");
        assert_eq!(format!("{:?}", Salt([7; 16])), "Salt([redacted])");
        assert_eq!(format!("{:?}", Hash([7; 32])), "Hash([redacted])");
        assert_eq!(format!("{:?}", BindTag([7; 32])), "BindTag([redacted])");
        assert_eq!(PushError.to_string(), "a PIN digit must be 0 to 9");
    }

    proptest! {
        #[test]
        fn a_pin_holds_digits_only(bytes: [u8; PIN_LEN]) {
            let digits = bytes.iter().all(u8::is_ascii_digit);
            prop_assert_eq!(Pin::try_from(bytes).is_ok(), digits);
        }

        #[test]
        fn a_non_digit_changes_nothing(byte in any::<u8>().prop_filter("non-digit", |b| !b.is_ascii_digit())) {
            let mut typed = entry(b"12");
            prop_assert_eq!(typed.push(byte), Err(PushError));
            prop_assert_eq!((typed.len, typed.digits), (2, [b'1', b'2', 0, 0, 0, 0]));
        }

        #[test]
        fn equality_is_byte_equality(a in "[0-9]{6}", b in "[0-9]{6}", x: [u8; 32], y: [u8; 32]) {
            let pin = |text: &str| Pin::try_from(<[u8; PIN_LEN]>::try_from(text.as_bytes()).unwrap());
            prop_assert_eq!(pin(&a).unwrap() == pin(&b).unwrap(), a == b);
            prop_assert_eq!(Hash(x) == Hash(y), x == y);
            prop_assert!(Hash(x) == Hash(x));
        }
    }
}
