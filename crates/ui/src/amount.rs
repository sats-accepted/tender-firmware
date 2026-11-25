//! Spec 01, Screens: amounts in integer satoshis, digits grouped in threes.

use core::fmt::{self, Write};

/// An amount in satoshis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sats(pub u64);

impl fmt::Display for Sats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.0.to_string();
        let len = digits.len();
        digits.chars().enumerate().try_for_each(|(i, digit)| {
            if i > 0 && (len - i) % 3 == 0 {
                f.write_char(',')?;
            }
            f.write_char(digit)
        })?;
        f.write_str(" sat")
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
    }
}
