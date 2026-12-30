//! Spec 01, Screens: integer amounts in millisatoshis and satoshis (satoshis grouped in threes).

use core::fmt::{self, Write};
use core::num::NonZeroU64;

/// An amount in millisatoshis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Msat(pub u64);

impl fmt::Display for Msat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} msat", self.0)
    }
}

/// An amount in satoshis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sats(pub u64);

/// A number with its digits grouped in threes.
pub(crate) struct Grouped(pub u64);

impl fmt::Display for Grouped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.0.to_string();
        let len = digits.len();
        digits.chars().enumerate().try_for_each(|(i, digit)| {
            if i > 0 && (len - i) % 3 == 0 {
                f.write_char(',')?;
            }
            f.write_char(digit)
        })
    }
}

impl fmt::Display for Sats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} sat", Grouped(self.0))
    }
}

impl Msat {
    /// The whole satoshis in it, rounded up.
    #[must_use]
    pub const fn ceiled(self) -> Sats {
        Sats(self.0.div_ceil(1_000))
    }

    /// The whole satoshis in it, rounded down.
    #[must_use]
    pub const fn floored(self) -> Sats {
        Sats(self.0 / 1_000)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PositiveSats(NonZeroU64);

impl PositiveSats {
    #[must_use]
    pub fn new(sats: Sats) -> Option<Self> {
        NonZeroU64::new(sats.0).map(Self)
    }
}

impl From<NonZeroU64> for PositiveSats {
    fn from(sats: NonZeroU64) -> Self {
        Self(sats)
    }
}

impl From<PositiveSats> for Sats {
    fn from(PositiveSats(sats): PositiveSats) -> Self {
        Self(sats.get())
    }
}

impl fmt::Display for PositiveSats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Sats::from(*self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_group_digits_in_threes() {
        assert_eq!(
            [0, 999, 1_000, 1_234_567, u64::MAX].map(|sats| Sats(sats).to_string()),
            [
                "0 sat",
                "999 sat",
                "1,000 sat",
                "1,234,567 sat",
                "18,446,744,073,709,551,615 sat"
            ]
        );
        assert_eq!(
            PositiveSats::new(Sats(12_000)).map(|sats| sats.to_string()),
            Some("12,000 sat".to_owned())
        );
    }

    #[test]
    fn msat_displays_integer_millisatoshis() {
        assert_eq!(
            [0, 1, 40_000_000, u64::MAX].map(|msat| Msat(msat).to_string()),
            [
                "0 msat",
                "1 msat",
                "40000000 msat",
                "18446744073709551615 msat"
            ]
        );
    }

    #[test]
    fn msat_ceiled_rounds_fractional_sats_up() {
        assert_eq!(
            [0, 1, 999, 1_000, 1_001].map(|msat| Msat(msat).ceiled()),
            [Sats(0), Sats(1), Sats(1), Sats(1), Sats(2)]
        );
    }
}
