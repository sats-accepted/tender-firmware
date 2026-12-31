//! Spec 01, Screens: the local currency's rate, its age, and what a fiat amount comes to in sats.

use core::fmt;
use core::num::NonZeroU128;
use core::time::Duration;

use crate::amount::{Grouped, Sats};
use crate::amount_entry::Typed;
use crate::mode::Currency;
use crate::model::Time;

const SATS_PER_BTC: u128 = 100_000_000;
/// How far ahead of the board's clock a rate's time may be.
const SKEW: Duration = Duration::from_secs(60);
/// The age from which a rate is stale.
const STALE_FROM: Duration = Duration::from_mins(15);
/// The age past which a rate is no longer used.
const EXPIRED_PAST: Duration = Duration::from_hours(1);

/// What one bitcoin costs, in the currency's minor units, and when.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CurrencyQuote {
    pub rate: NonZeroU128,
    /// Unix time, by the rate's source.
    pub quoted_at: Time,
}

/// The rates held, one slot for each currency but sats.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RateTable([Option<CurrencyQuote>; 7]);

const fn slot(currency: Currency) -> Option<usize> {
    match currency {
        Currency::Aud => Some(0),
        Currency::Cad => Some(1),
        Currency::Eur => Some(2),
        Currency::Gbp => Some(3),
        Currency::Jpy => Some(4),
        Currency::Krw => Some(5),
        Currency::Sats => None,
        Currency::Usd => Some(6),
    }
}

impl RateTable {
    #[must_use]
    pub fn get(&self, currency: Currency) -> Option<CurrencyQuote> {
        slot(currency).and_then(|at| self.0.get(at).copied().flatten())
    }

    /// The table with `currency`'s rate replaced; sats have none.
    #[must_use]
    pub fn with(mut self, currency: Currency, quote: CurrencyQuote) -> Self {
        if let Some(held) = slot(currency).and_then(|at| self.0.get_mut(at)) {
            *held = Some(quote);
        }
        self
    }
}

/// Whether a rate may still be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RateFreshness {
    Fresh,
    Stale { age_mins: u16 },
    Unavailable,
}

impl RateFreshness {
    /// `quote`'s freshness at `now`.
    #[must_use]
    pub fn of(quote: Option<CurrencyQuote>, now: Time) -> Self {
        let Some(CurrencyQuote { quoted_at, .. }) = quote else {
            return Self::Unavailable;
        };
        let age = now.0.saturating_sub(quoted_at.0);
        if quoted_at.0 > now.0.saturating_add(SKEW) || age > EXPIRED_PAST {
            Self::Unavailable
        } else if age < STALE_FROM {
            Self::Fresh
        } else {
            Self::Stale {
                age_mins: u16::try_from(age.as_secs() / 60).unwrap_or(u16::MAX),
            }
        }
    }
}

/// `minor` in sats at `rate`, rounded half up. No product overflows: `minor` is at most 64 bits.
pub(crate) fn sats_at(minor: u64, rate: NonZeroU128) -> Sats {
    let rate = rate.get();
    let sats = (u128::from(minor) * SATS_PER_BTC + rate / 2) / rate;
    Sats(u64::try_from(sats).unwrap_or(u64::MAX))
}

/// What `minor` comes to as an amount to ask for: `None` if it rounds to 0 sat or is more than
/// the keypad types.
pub(crate) fn fiat_to_sats(minor: u64, rate: NonZeroU128) -> Option<Typed> {
    Typed::try_from(sats_at(minor, rate)).ok()
}

/// An amount of a local currency in its minor units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FiatAmount {
    pub currency: Currency,
    pub minor: u64,
}

/// An approximate fiat display for a satoshi amount, ASCII-only for `ProFont`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FiatApprox {
    Amount(FiatAmount),
    /// Non-zero satoshi amount that rounds below one minor unit (`<0.01` or `<1`).
    SubUnit(Currency),
}

impl fmt::Display for FiatApprox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Amount(amount) => write!(f, "~{amount}"),
            Self::SubUnit(currency) => match currency {
                Currency::Aud | Currency::Cad | Currency::Eur | Currency::Gbp | Currency::Usd => {
                    write!(f, "~<{currency} 0.01")
                }
                Currency::Jpy | Currency::Krw | Currency::Sats => write!(f, "~<{currency} 1"),
            },
        }
    }
}

/// Converts `sats` to an approximate local-currency amount at `quote`, rounded half up.
/// Returns `None` for `Currency::Sats` or on arithmetic overflow.
#[must_use]
pub fn sats_to_fiat(sats: Sats, quote: CurrencyQuote, currency: Currency) -> Option<FiatApprox> {
    if currency == Currency::Sats {
        return None;
    }
    let minor = u128::from(sats.0)
        .checked_mul(quote.rate.get())?
        .checked_add(SATS_PER_BTC / 2)?
        / SATS_PER_BTC;
    let minor = u64::try_from(minor).ok()?;
    if sats.0 > 0 && minor == 0 {
        Some(FiatApprox::SubUnit(currency))
    } else {
        Some(FiatApprox::Amount(FiatAmount { currency, minor }))
    }
}

impl fmt::Display for FiatAmount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { currency, minor } = *self;
        match currency {
            Currency::Aud | Currency::Cad | Currency::Eur | Currency::Gbp | Currency::Usd => {
                write!(f, "{currency} {}.{:02}", Grouped(minor / 100), minor % 100)
            }
            Currency::Jpy | Currency::Krw | Currency::Sats => {
                write!(f, "{currency} {}", Grouped(minor))
            }
        }
    }
}

/// What an invoice was asked for in a local currency, frozen when it was asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FiatQuote {
    pub currency: Currency,
    /// In the currency's minor units.
    pub minor: u64,
    /// What `minor` came to at the rate the amount screen kept.
    pub sats: Typed,
}

impl From<FiatQuote> for FiatAmount {
    fn from(quote: FiatQuote) -> Self {
        let FiatQuote {
            currency, minor, ..
        } = quote;
        Self { currency, minor }
    }
}

impl fmt::Display for FiatQuote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", FiatAmount::from(*self), Sats::from(self.sats))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const NOW: Time = Time(Duration::from_hours(500_000));

    fn rate(minor_per_btc: u128) -> NonZeroU128 {
        NonZeroU128::new(minor_per_btc).unwrap()
    }

    fn quoted(at: Time) -> CurrencyQuote {
        CurrencyQuote {
            rate: rate(4_824_647),
            quoted_at: at,
        }
    }

    fn aged(secs: u64) -> RateFreshness {
        let at = Time(NOW.0.saturating_sub(Duration::from_secs(secs)));
        RateFreshness::of(Some(quoted(at)), NOW)
    }

    #[test]
    fn a_rate_is_fresh_then_stale_then_unavailable_by_its_age() {
        assert_eq!(aged(0), RateFreshness::Fresh);
        assert_eq!(aged(899), RateFreshness::Fresh);
        assert_eq!(aged(900), RateFreshness::Stale { age_mins: 15 });
        assert_eq!(aged(3_000), RateFreshness::Stale { age_mins: 50 });
        assert_eq!(aged(3_600), RateFreshness::Stale { age_mins: 60 });
        assert_eq!(aged(3_601), RateFreshness::Unavailable);
        assert_eq!(RateFreshness::of(None, NOW), RateFreshness::Unavailable);
    }

    #[test]
    fn a_rate_from_ahead_of_the_clock_is_fresh_only_within_the_skew() {
        let ahead =
            |secs| RateFreshness::of(Some(quoted(Time(NOW.0 + Duration::from_secs(secs)))), NOW);
        assert_eq!(ahead(30), RateFreshness::Fresh);
        assert_eq!(ahead(60), RateFreshness::Fresh);
        assert_eq!(ahead(61), RateFreshness::Unavailable);
    }

    #[test]
    fn a_clock_under_an_hour_from_the_epoch_does_not_underflow() {
        let now = Time(Duration::from_secs(10));
        let at = |secs| Some(quoted(Time(Duration::from_secs(secs))));
        assert_eq!(RateFreshness::of(at(0), now), RateFreshness::Fresh);
        assert_eq!(RateFreshness::of(at(40), now), RateFreshness::Fresh);
    }

    #[test]
    fn a_table_holds_each_currency_apart_and_none_for_sats() {
        let currencies = [
            Currency::Aud,
            Currency::Cad,
            Currency::Eur,
            Currency::Gbp,
            Currency::Jpy,
            Currency::Krw,
            Currency::Usd,
        ];
        let quote = |n: u128| CurrencyQuote {
            rate: rate(n),
            quoted_at: NOW,
        };
        let table = currencies
            .into_iter()
            .zip(1..)
            .fold(RateTable::default(), |table, (currency, n)| {
                table.with(currency, quote(n))
            });
        assert!(
            currencies
                .into_iter()
                .zip(1..)
                .all(|(currency, n)| table.get(currency) == Some(quote(n)))
        );
        assert_eq!(table.with(Currency::Sats, quote(9)), table);
        assert_eq!(table.get(Currency::Sats), None);
    }

    #[test]
    fn a_conversion_rounds_half_up_and_never_to_an_amount_it_is_not() {
        let sats = |minor, per_btc| fiat_to_sats(minor, rate(per_btc)).map(Sats::from);
        assert_eq!(sats(450, 4_824_647), Some(Sats(9_327)));
        // Exactly half a sat.
        assert_eq!(sats(1, 200_000_000), Some(Sats(1)));
        assert_eq!(sats(1, 200_000_001), None);
        assert_eq!(sats(0, 4_824_647), None);
        assert_eq!(sats(999_999_999, 100_000_000), Some(Sats(999_999_999)));
        assert_eq!(sats(1_000_000_000, 100_000_000), None);
        assert_eq!(sats(u64::MAX, 1), None);
    }

    #[test]
    fn a_fiat_amount_shows_its_code_and_its_decimals() {
        let shown = |currency, minor| FiatAmount { currency, minor }.to_string();
        assert_eq!(
            [
                shown(Currency::Aud, 700),
                shown(Currency::Cad, 600),
                shown(Currency::Eur, 450),
                shown(Currency::Gbp, 350),
                shown(Currency::Jpy, 500),
                shown(Currency::Krw, 5_000),
                shown(Currency::Usd, 4),
                shown(Currency::Usd, 123_456_789),
            ],
            [
                "AUD 7.00",
                "CAD 6.00",
                "EUR 4.50",
                "GBP 3.50",
                "JPY 500",
                "KRW 5,000",
                "USD 0.04",
                "USD 1,234,567.89",
            ]
        );
    }

    #[test]
    fn sats_to_fiat_rounds_half_up_handles_sub_unit_sats_and_overflow() {
        let usd = CurrencyQuote {
            rate: rate(10_000_000), // USD 100,000.00 / BTC
            quoted_at: NOW,
        };
        let krw = CurrencyQuote {
            rate: rate(140_000_000), // KRW 140,000,000 / BTC
            quoted_at: NOW,
        };
        assert_eq!(sats_to_fiat(Sats(100), usd, Currency::Sats), None);
        assert_eq!(
            sats_to_fiat(Sats(0), usd, Currency::Usd).map(|v| v.to_string()),
            Some("~USD 0.00".to_owned())
        );
        assert_eq!(
            sats_to_fiat(Sats(1), usd, Currency::Usd).map(|v| v.to_string()),
            Some("~<USD 0.01".to_owned())
        );
        assert_eq!(
            sats_to_fiat(Sats(5), usd, Currency::Usd).map(|v| v.to_string()),
            Some("~USD 0.01".to_owned())
        );
        assert_eq!(
            sats_to_fiat(Sats(183), usd, Currency::Usd).map(|v| v.to_string()),
            Some("~USD 0.18".to_owned())
        );
        assert_eq!(
            sats_to_fiat(Sats(183), krw, Currency::Krw).map(|v| v.to_string()),
            Some("~KRW 256".to_owned())
        );
        let tiny_krw = CurrencyQuote {
            rate: rate(10_000_000),
            quoted_at: NOW,
        };
        assert_eq!(
            sats_to_fiat(Sats(1), tiny_krw, Currency::Krw).map(|v| v.to_string()),
            Some("~<KRW 1".to_owned())
        );
        let huge = CurrencyQuote {
            rate: rate(u128::MAX),
            quoted_at: NOW,
        };
        assert_eq!(sats_to_fiat(Sats(u64::MAX), huge, Currency::Usd), None);
        for currency in [
            Currency::Aud,
            Currency::Cad,
            Currency::Eur,
            Currency::Gbp,
            Currency::Jpy,
            Currency::Krw,
            Currency::Usd,
        ] {
            assert!(
                sats_to_fiat(Sats(1), tiny_krw, currency)
                    .unwrap()
                    .to_string()
                    .is_ascii()
            );
            assert!(
                sats_to_fiat(Sats(183), usd, currency)
                    .unwrap()
                    .to_string()
                    .is_ascii()
            );
        }
    }

    proptest! {
        #[test]
        fn a_conversion_is_within_half_a_sat_of_exact(
            minor in any::<u64>(),
            per_btc in 1..=u128::from(u64::MAX),
        ) {
            let sats = u128::from(sats_at(minor, rate(per_btc)).0);
            if sats < u128::from(u64::MAX) {
                prop_assert!((sats * per_btc).abs_diff(u128::from(minor) * SATS_PER_BTC) <= per_btc / 2);
            }
        }

        #[test]
        fn a_larger_amount_never_converts_to_fewer_sats(
            minor in any::<u64>(),
            more in any::<u64>(),
            per_btc in 1..=u128::MAX,
        ) {
            let larger = minor.saturating_add(more);
            prop_assert!(sats_at(minor, rate(per_btc)).0 <= sats_at(larger, rate(per_btc)).0);
        }

        #[test]
        fn any_times_give_a_freshness(now in any::<u64>(), at in any::<u64>()) {
            let now = Time(Duration::from_secs(now));
            let freshness = RateFreshness::of(Some(quoted(Time(Duration::from_secs(at)))), now);
            let usable = at <= now.0.as_secs().saturating_add(60)
                && now.0.as_secs().saturating_sub(at) <= 3_600;
            prop_assert_eq!(freshness != RateFreshness::Unavailable, usable);
        }
    }
}
