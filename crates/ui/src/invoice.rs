//! Spec 01, Screens: the Lightning invoice the invoice screen shows, checked before it is.

use crate::amount::{Msat, Sats};
use crate::amount_entry::Typed;
use crate::boundary::{InvalidInvoice, NoInvoice};
use crate::model::{Network, Time};

/// The most characters of an invoice the screen shows: `LIGHTNING:` and it fit version 13 at
/// level M (spec 01, Evidence).
pub const INVOICE_MAX: usize = 473;

/// bech32's data characters (BIP 173).
const BECH32: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// An invoice's payment hash.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaymentHash(pub [u8; 32]);

/// The node's invoice for an amount asked: at most [`INVOICE_MAX`] characters of bech32, in
/// lowercase, on the network's prefix, for the amount.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invoice {
    bolt11: String,
    amount: Typed,
    at_least: Option<Sats>,
    expires: Time,
    payment_hash: PaymentHash,
}

impl Invoice {
    /// Checks `bolt11`, whose own amount is `amount`, against the request for `asked` on
    /// `network`. `lsp_fee` is the most the LSP may withhold, and `expires` the invoice's stated
    /// expiry.
    pub fn new(
        bolt11: &str,
        amount: Option<Msat>,
        asked: Typed,
        lsp_fee: Msat,
        expires: Time,
        payment_hash: PaymentHash,
        network: Network,
    ) -> Result<Self, NoInvoice> {
        let length = bolt11.chars().count();
        if length > INVOICE_MAX {
            return Err(NoInvoice::TooLong { length });
        }
        let bolt11 = in_one_case(bolt11).map_err(NoInvoice::Invalid)?;
        let prefix = bolt11.rsplit_once('1').map_or("", |(prefix, _)| prefix);
        let amount_part = prefix.strip_prefix(network.invoice_prefix());
        if !amount_part.is_some_and(|part| part.chars().next().is_none_or(|c| c.is_ascii_digit())) {
            return Err(NoInvoice::Invalid(InvalidInvoice::Network {
                network,
                prefix: prefix.to_owned(),
            }));
        }
        let asked_msat = Msat::from(asked);
        if amount != Some(asked_msat) {
            return Err(NoInvoice::Invalid(InvalidInvoice::Amount {
                asked: asked.into(),
                invoice: amount,
            }));
        }
        Ok(Self {
            bolt11,
            amount: asked,
            at_least: at_least(asked_msat, lsp_fee),
            expires,
            payment_hash,
        })
    }

    /// The BOLT 11 URI a QR code carries: the scheme and the invoice, all uppercase.
    #[must_use]
    pub fn uri(&self) -> String {
        format!("LIGHTNING:{}", self.bolt11.to_ascii_uppercase())
    }

    #[must_use]
    pub const fn amount(&self) -> Typed {
        self.amount
    }

    /// What the payment leaves after the most the LSP may withhold, if it may withhold any.
    #[must_use]
    pub const fn at_least(&self) -> Option<Sats> {
        self.at_least
    }

    /// The expiry the invoice states.
    #[must_use]
    pub const fn expires(&self) -> Time {
        self.expires
    }

    #[must_use]
    pub const fn payment_hash(&self) -> PaymentHash {
        self.payment_hash
    }
}

impl AsRef<str> for Invoice {
    fn as_ref(&self) -> &str {
        &self.bolt11
    }
}

/// `msat` less `lsp_fee` in whole sat rounded down, never below zero; none without a fee.
fn at_least(msat: Msat, lsp_fee: Msat) -> Option<Sats> {
    (lsp_fee.0 > 0).then(|| Sats(msat.0.saturating_sub(lsp_fee.0) / 1000))
}

/// `bolt11` in lowercase if it is bech32 in one case: lowercase letters and digits before its
/// last `1`, and bech32's characters after it.
fn in_one_case(bolt11: &str) -> Result<String, InvalidInvoice> {
    let upper = bolt11
        .chars()
        .find(char::is_ascii_alphabetic)
        .is_some_and(|c| c.is_ascii_uppercase());
    let lowered = bolt11.to_ascii_lowercase();
    let separator = lowered.rfind('1').unwrap_or(0);
    let wrong = bolt11.chars().enumerate().find(|&(at, c)| {
        let cased = if upper {
            c.is_ascii_lowercase()
        } else {
            c.is_ascii_uppercase()
        };
        let lower = c.to_ascii_lowercase();
        let allowed = match at.cmp(&separator) {
            core::cmp::Ordering::Less => lower.is_ascii_lowercase() || lower.is_ascii_digit(),
            core::cmp::Ordering::Equal => lower == '1',
            core::cmp::Ordering::Greater => BECH32.contains(lower),
        };
        cased || !allowed
    });
    match wrong {
        Some((at, character)) => Err(InvalidInvoice::Characters { at, character }),
        None => Ok(lowered),
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use proptest::prelude::*;

    use super::*;
    use crate::boundary::{REASON_MAX, Reason};

    const BOLT11: &str = "lntbs200u1pqqqqqqqqqqq";

    fn typed(sats: u64) -> Typed {
        Typed::try_from(Sats(sats)).unwrap_or_else(|_| unreachable!("a typable amount"))
    }

    fn made(bolt11: &str, amount: Option<Msat>, lsp_fee: Msat) -> Result<Invoice, NoInvoice> {
        Invoice::new(
            bolt11,
            amount,
            typed(20_000),
            lsp_fee,
            Time(Duration::ZERO),
            PaymentHash([7; 32]),
            Network::Mutinynet,
        )
    }

    #[test]
    fn an_invoice_for_the_amount_on_the_network_is_shown_in_lowercase() {
        let invoice = made(
            &BOLT11.to_ascii_uppercase(),
            Some(Msat(20_000_000)),
            Msat(0),
        );
        assert_eq!(invoice.as_ref().map(AsRef::as_ref), Ok(BOLT11));
        assert_eq!(
            invoice.map(|invoice| invoice.uri()),
            Ok("LIGHTNING:LNTBS200U1PQQQQQQQQQQQ".to_owned())
        );
    }

    #[test]
    fn too_long_invalid_and_wrong_amount_are_named() {
        let amount = Some(Msat(20_000_000));
        let longest = format!("lntbs200u1{}", "q".repeat(INVOICE_MAX - 10));
        assert!(made(&longest, amount, Msat(0)).is_ok());
        assert_eq!(
            made(&format!("{longest}q"), amount, Msat(0)),
            Err(NoInvoice::TooLong { length: 474 })
        );
        let invalid = |bolt11, amount| match made(bolt11, amount, Msat(0)) {
            Err(NoInvoice::Invalid(invalid)) => Some(invalid),
            _ => None,
        };
        assert_eq!(
            invalid("lntbs200u1pqqBqq", amount),
            Some(InvalidInvoice::Characters {
                at: 13,
                character: 'B'
            })
        );
        assert_eq!(
            invalid("lntbs200u1pqqbqq", amount),
            Some(InvalidInvoice::Characters {
                at: 13,
                character: 'b'
            })
        );
        assert_eq!(
            invalid("lntbs-00u1pqqqqq", amount),
            Some(InvalidInvoice::Characters {
                at: 5,
                character: '-'
            })
        );
        assert_eq!(
            invalid("lntb200u1pqqqqq", amount),
            Some(InvalidInvoice::Network {
                network: Network::Mutinynet,
                prefix: "lntb200u".to_owned()
            })
        );
        assert_eq!(
            invalid("lnbc200u1pqqqqq", amount),
            Some(InvalidInvoice::Network {
                network: Network::Mutinynet,
                prefix: "lnbc200u".to_owned()
            })
        );
        assert_eq!(
            invalid(BOLT11, Some(Msat(19_999_999))),
            Some(InvalidInvoice::Amount {
                asked: Sats(20_000),
                invoice: Some(Msat(19_999_999))
            })
        );
        assert_eq!(
            invalid(BOLT11, None),
            Some(InvalidInvoice::Amount {
                asked: Sats(20_000),
                invoice: None
            })
        );
    }

    #[test]
    fn the_errors_say_what_they_found() {
        let amount = InvalidInvoice::Amount {
            asked: Sats(20_000),
            invoice: None,
        };
        assert_eq!(
            amount.to_string(),
            "an invoice for no amount, not the 20,000 sat asked for"
        );
        let network = InvalidInvoice::Network {
            network: Network::Mutinynet,
            prefix: "lnbc200u".to_owned(),
        };
        assert_eq!(
            network.to_string(),
            "an invoice starting \"lnbc200u\", not mutinynet's \"lntbs\""
        );
    }

    #[test]
    fn no_fee_gives_no_at_least_row() {
        let invoice = made(BOLT11, Some(Msat(20_000_000)), Msat(0));
        assert_eq!(invoice.map(|invoice| invoice.at_least()), Ok(None));
    }

    #[test]
    fn a_node_reason_is_cut_at_160_characters() {
        let fits = "x".repeat(REASON_MAX);
        assert_eq!(Reason::from(fits.as_str()).as_ref(), fits);
        let long = format!("{fits}y");
        let cut = Reason::from(long);
        assert_eq!(cut.as_ref().chars().count(), REASON_MAX);
        assert!(cut.as_ref().ends_with("..."));
        let wide = "é".repeat(REASON_MAX);
        assert_eq!(Reason::from(wide.as_str()).as_ref(), wide);
    }

    /// The floor by another path: through u128.
    fn oracle(msat: u64, fee: u64) -> Option<u64> {
        (fee > 0).then(|| {
            let left = u128::from(msat).saturating_sub(u128::from(fee)) / 1000;
            u64::try_from(left).unwrap_or(u64::MAX)
        })
    }

    proptest! {
        #[test]
        fn at_least_floors_and_saturates(sats in 1..1_000_000_000_u64, fee in any::<u64>()) {
            let msat = Msat::from(typed(sats));
            prop_assert_eq!(at_least(msat, Msat(fee)).map(|sats| sats.0), oracle(msat.0, fee));
        }

        #[test]
        fn at_least_near_the_amount(sats in 1..1_000_000_000_u64, under in 0..2_000_u64) {
            let msat = Msat::from(typed(sats));
            let fee = msat.0.saturating_sub(under).max(1);
            prop_assert_eq!(at_least(msat, Msat(fee)).map(|sats| sats.0), oracle(msat.0, fee));
        }
    }
}
