//! Spec 01, Screens: the Lightning invoice the invoice screen shows, checked before it is.

use crate::amount::{Msat, PositiveSats, Sats};
use crate::amount_entry::Typed;
use crate::boundary::{InvalidInvoice, NoInvoice};
use crate::model::{Network, Time};
use crate::text::cut;

/// The most characters of an invoice the screen shows: [`QR_PREFIX_MAX`] bytes and it fit version
/// 13 at level M (spec 01, External evidence).
pub const INVOICE_MAX: usize = 451;

/// The most bytes of a QR text before its invoice.
pub(crate) const QR_PREFIX_MAX: usize = 19;

/// The most characters of a refused QR text its error keeps.
const QR_START_MAX: usize = 40;

/// bech32's data characters (BIP 173).
const BECH32: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// An invoice's payment hash.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaymentHash(pub [u8; 32]);

/// An invoice as the node gives it.
#[derive(Clone, Copy, Debug)]
pub struct InvoiceText<'a> {
    pub bolt11: &'a str,
    /// The text of its QR code: a URI of at most [`QR_PREFIX_MAX`] bytes to its last `=`, then
    /// `bolt11` in uppercase.
    pub qr: &'a str,
}

/// The node's invoice for an amount asked: at most [`INVOICE_MAX`] characters of bech32, in
/// lowercase, on the network's prefix, for the amount.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invoice {
    bolt11: String,
    qr: String,
    qr_prefix_len: usize,
    amount: Typed,
    fee: Option<PositiveSats>,
    expires: Time,
    payment_hash: PaymentHash,
}

impl Invoice {
    /// Checks the invoice, whose own amount is `amount`, against the request for `asked` on
    /// `network`. `lsp_fee` is the most the LSP may withhold, and `expires` the invoice's stated
    /// expiry.
    pub fn new(
        InvoiceText { bolt11, qr }: InvoiceText<'_>,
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
        let qr_prefix_len = check_qr(qr, &bolt11).map_err(NoInvoice::Invalid)?;
        Ok(Self {
            bolt11,
            qr: qr.to_owned(),
            qr_prefix_len,
            amount: asked,
            fee: fee(asked_msat, lsp_fee),
            expires,
            payment_hash,
        })
    }

    /// The QR URI split into its byte-mode prefix and uppercase alphanumeric invoice.
    pub(crate) fn uri_parts(&self) -> (&str, &str) {
        self.qr.split_at(self.qr_prefix_len)
    }

    #[must_use]
    pub const fn amount(&self) -> Typed {
        self.amount
    }

    /// The most the LSP may withhold, if any, rounded up so that it and what arrives make the amount.
    #[must_use]
    pub const fn fee(&self) -> Option<PositiveSats> {
        self.fee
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

/// `qr`'s prefix length, if it is at most [`QR_PREFIX_MAX`] bytes and uppercase `bolt11` follows.
fn check_qr(qr: &str, bolt11: &str) -> Result<usize, InvalidInvoice> {
    let start = || cut(qr, QR_START_MAX);
    let at = qr.rfind('=').map_or(0, |at| at + 1);
    let (prefix, payload) = qr.split_at(at);
    if prefix.is_empty() || payload != bolt11.to_ascii_uppercase() {
        return Err(InvalidInvoice::Qr {
            length: qr.len(),
            start: start(),
        });
    }
    if prefix.len() > QR_PREFIX_MAX {
        return Err(InvalidInvoice::QrPrefix {
            length: prefix.len(),
            start: start(),
        });
    }
    Ok(at)
}

/// `lsp_fee` in whole sat rounded up, at most `amount`, of whole sat; none without a fee.
fn fee(amount: Msat, lsp_fee: Msat) -> Option<PositiveSats> {
    PositiveSats::new(Sats(lsp_fee.0.min(amount.0).div_ceil(1000)))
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
        let qr = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
        with_qr(bolt11, &qr, amount, lsp_fee)
    }

    fn with_qr(
        bolt11: &str,
        qr: &str,
        amount: Option<Msat>,
        lsp_fee: Msat,
    ) -> Result<Invoice, NoInvoice> {
        Invoice::new(
            InvoiceText { bolt11, qr },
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
            invoice.as_ref().map(Invoice::uri_parts),
            Ok(("bitcoin:?lightning=", "LNTBS200U1PQQQQQQQQQQQ"))
        );
    }

    #[test]
    fn a_qr_text_that_does_not_carry_the_invoice_in_uppercase_is_refused() {
        for qr in [
            "",
            "LNTBS200U1PQQQQQQQQQQQ",
            "bitcoin:LNTBS200U1PQQQQQQQQQQQ",
            "bitcoin:?lightning=",
            "bitcoin:?lightning=lntbs200u1pqqqqqqqqqqq",
            "bitcoin:?lightning=LNTBS200U1PQQQQQQQQQQ",
            "bitcoin:?lightning=LNTBS200U1PQQQQQQQQQQP",
            "bitcoin:?lightning=LNTBS200U1PQQQQQQQQQQQ&pop=A",
            "LNTBS200U1PQQQQQQQQQQQ=bitcoin:?lightning",
        ] {
            assert_eq!(
                with_qr(BOLT11, qr, Some(Msat(20_000_000)), Msat(0)),
                Err(NoInvoice::Invalid(InvalidInvoice::Qr {
                    length: qr.len(),
                    start: cut(qr, 40)
                }))
            );
        }
    }

    #[test]
    fn a_qr_text_with_more_than_19_bytes_before_the_longest_invoice_is_refused() {
        let longest = format!("lntbs200u1{}", "q".repeat(INVOICE_MAX - 10));
        let with_prefix = |prefix: &str| {
            let qr = format!("{prefix}{}", longest.to_ascii_uppercase());
            with_qr(&longest, &qr, Some(Msat(20_000_000)), Msat(0)).map(|_| ())
        };
        let refused = |length, start: &str| {
            Err(NoInvoice::Invalid(InvalidInvoice::QrPrefix {
                length,
                start: start.to_owned(),
            }))
        };
        assert_eq!(with_prefix("bitcoin:?lightning="), Ok(()));
        assert_eq!(
            with_prefix("bitcoin:?xlightning="),
            refused(20, "bitcoin:?xlightning=LNTBS200U1QQQQQQQ...")
        );
        // 19 characters, 20 bytes: a byte segment holds bytes.
        assert_eq!(
            with_prefix("bitcoin:?lightnin\u{e9}="),
            refused(20, "bitcoin:?lightnin\u{e9}=LNTBS200U1QQQQQQQQ...")
        );
    }

    #[test]
    fn a_refused_qr_text_is_kept_only_to_its_length_and_start() {
        let long = "x".repeat(10_000);
        assert_eq!(
            with_qr(BOLT11, &long, Some(Msat(20_000_000)), Msat(0)),
            Err(NoInvoice::Invalid(InvalidInvoice::Qr {
                length: 10_000,
                start: format!("{}...", "x".repeat(37)),
            }))
        );
    }

    #[test]
    fn too_long_invalid_and_wrong_amount_are_named() {
        let amount = Some(Msat(20_000_000));
        let longest = format!("lntbs200u1{}", "q".repeat(INVOICE_MAX - 10));
        assert!(made(&longest, amount, Msat(0)).is_ok());
        assert_eq!(
            made(&format!("{longest}q"), amount, Msat(0)),
            Err(NoInvoice::TooLong { length: 452 })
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
        let qr = InvalidInvoice::Qr {
            length: 8,
            start: "bitcoin:".to_owned(),
        };
        assert_eq!(
            qr.to_string(),
            "a QR text of 8 bytes, starting \"bitcoin:\", that does not end in \"=\" and the \
             invoice in uppercase"
        );
        let prefix = InvalidInvoice::QrPrefix {
            length: 20,
            start: "bitcoin:?xlightning=".to_owned(),
        };
        assert_eq!(
            prefix.to_string(),
            "a QR text, starting \"bitcoin:?xlightning=\", with 20 bytes before the invoice, \
             more than 19"
        );
    }

    #[test]
    fn a_fee_rounds_up_to_a_whole_sat_and_none_is_none() {
        let fees = [0, 1, 999, 1_000, 1_001, 200_000, 20_000_000, u64::MAX].map(|lsp_fee| {
            made(BOLT11, Some(Msat(20_000_000)), Msat(lsp_fee))
                .map(|invoice| invoice.fee().map(|fee| Sats::from(fee).0))
        });
        let sats = [
            None,
            Some(1),
            Some(1),
            Some(1),
            Some(2),
            Some(200),
            Some(20_000),
            Some(20_000),
        ];
        assert_eq!(fees, sats.map(Ok));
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

    #[test]
    fn a_joining_deposit_says_to_try_later_or_ask_for_less() {
        assert_eq!(
            NoInvoice::DepositJoining.to_string(),
            "a deposit may be joining the channel: try again later, or ask for less"
        );
    }

    /// The fee by another path: the amount less what is left of it in whole sat rounded down.
    fn oracle(msat: u64, lsp_fee: u64) -> Option<u64> {
        let left = u128::from(msat).saturating_sub(u128::from(lsp_fee)) / 1000;
        let fee = u64::try_from(u128::from(msat) / 1000 - left).unwrap_or(u64::MAX);
        (lsp_fee > 0).then_some(fee)
    }

    fn charged(msat: Msat, lsp_fee: u64) -> Option<u64> {
        fee(msat, Msat(lsp_fee)).map(|fee| Sats::from(fee).0)
    }

    proptest! {
        #[test]
        fn what_arrives_and_the_fee_add_up_to_the_amount(
            sats in 1..1_000_000_000_u64,
            lsp_fee in any::<u64>(),
        ) {
            let msat = Msat::from(typed(sats));
            prop_assert_eq!(charged(msat, lsp_fee), oracle(msat.0, lsp_fee));
        }

        #[test]
        fn a_fee_near_the_amount_adds_up_too(
            sats in 1..1_000_000_000_u64,
            under in 0..2_000_u64,
        ) {
            let msat = Msat::from(typed(sats));
            let lsp_fee = msat.0.saturating_sub(under).max(1);
            prop_assert_eq!(charged(msat, lsp_fee), oracle(msat.0, lsp_fee));
        }
    }

    #[test]
    fn a_regtest_invoice_is_accepted_and_other_networks_are_rejected() {
        let regtest_bolt11 = "lnbcrt200u1pqqqqqqqqqqq";
        let regtest_qr = format!("bitcoin:?lightning={}", regtest_bolt11.to_ascii_uppercase());
        let parse = |bolt11: &str, qr: &str, network: Network| {
            Invoice::new(
                InvoiceText { bolt11, qr },
                Some(Msat(20_000_000)),
                typed(20_000),
                Msat(0),
                Time(Duration::ZERO),
                PaymentHash([7; 32]),
                network,
            )
        };
        let accepted = parse(regtest_bolt11, &regtest_qr, Network::Regtest);
        assert_eq!(accepted.as_ref().map(AsRef::as_ref), Ok(regtest_bolt11));
        assert_eq!(
            accepted.as_ref().map(Invoice::uri_parts),
            Ok((
                "bitcoin:?lightning=",
                regtest_bolt11.to_ascii_uppercase().as_str()
            ))
        );
        assert_eq!(
            parse(
                &regtest_bolt11.to_ascii_uppercase(),
                &regtest_qr,
                Network::Regtest
            )
            .as_ref()
            .map(AsRef::as_ref),
            Ok(regtest_bolt11)
        );
        assert_eq!(
            parse(regtest_bolt11, &regtest_qr, Network::Mutinynet),
            Err(NoInvoice::Invalid(InvalidInvoice::Network {
                network: Network::Mutinynet,
                prefix: "lnbcrt200u".to_owned(),
            }))
        );
        for (other, prefix) in [
            (BOLT11, "lntbs200u"),
            ("lntb200u1pqqqqqqqqqqq", "lntb200u"),
            ("lnbc200u1pqqqqqqqqqqq", "lnbc200u"),
        ] {
            let qr = format!("bitcoin:?lightning={}", other.to_ascii_uppercase());
            assert_eq!(
                parse(other, &qr, Network::Regtest),
                Err(NoInvoice::Invalid(InvalidInvoice::Network {
                    network: Network::Regtest,
                    prefix: prefix.to_owned(),
                }))
            );
        }
        let signet_error = InvalidInvoice::Network {
            network: Network::Regtest,
            prefix: "lntbs200u".to_owned(),
        };
        assert_eq!(
            signet_error.to_string(),
            "an invoice starting \"lntbs200u\", not regtest's \"lnbcrt\""
        );
    }
}
