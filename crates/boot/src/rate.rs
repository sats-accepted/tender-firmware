//! Specs 00 and 01: reading the exchange rates a response holds, and when the next one is asked
//! for.

use core::num::NonZeroU128;
use core::time::Duration;

use tender_fw_ui::{Currency, CurrencyQuote, RateFreshness, RateTable, Time};

/// The longest response read, in bytes.
pub const MAX_BODY: usize = 16 * 1024;
/// The most members the response's outer object may hold.
const MAX_MEMBERS: usize = 8;
const MAX_DIGITS: usize = 24;
/// In the currency's minor units for one bitcoin.
const MAX_RATE: u128 = 1_000_000_000_000_000;
/// How far ahead of the board's clock a response's time may be.
const SKEW: Duration = Duration::from_secs(60);
/// The age past which a rate is neither taken nor holds back a new one.
const EXPIRED_PAST: Duration = Duration::from_hours(1);
const AFTER_SUCCESS: Duration = Duration::from_mins(5);
const AFTER_FAILURE: Duration = Duration::from_mins(1);

const CURRENCIES: [(Currency, &[u8], u32); 7] = [
    (Currency::Aud, b"AUD", 2),
    (Currency::Cad, b"CAD", 2),
    (Currency::Eur, b"EUR", 2),
    (Currency::Gbp, b"GBP", 2),
    (Currency::Jpy, b"JPY", 0),
    (Currency::Krw, b"KRW", 0),
    (Currency::Usd, b"USD", 2),
];

/// Why a response gave no rates. `at` is a byte offset into it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ParseRateError {
    #[error("a key is repeated at byte {at}")]
    Duplicate { at: usize },
    #[error("the rates of {quoted_at:?} are over an hour old at {now:?}")]
    Expired { quoted_at: Time, now: Time },
    #[error("the rates of {quoted_at:?} are ahead of the clock's {now:?}")]
    Future { quoted_at: Time, now: Time },
    #[error("no \"BTC\" object of rates")]
    MissingRates,
    #[error("no \"timestamp\"")]
    MissingTimestamp,
    #[error("the {currency} rate is zero or implausibly large")]
    OutOfRange { currency: Currency },
    #[error("not the expected JSON at byte {at}")]
    Syntax { at: usize },
    #[error("{len} bytes, more than {MAX_BODY}")]
    TooLong { len: usize },
    #[error("a number of more than {MAX_DIGITS} digits at byte {at}")]
    TooManyDigits { at: usize },
    #[error("more than {MAX_MEMBERS} members in the outer object")]
    TooManyMembers,
    #[error("the \"timestamp\" is zero")]
    ZeroTimestamp,
}

/// A JSON number with no sign and no exponent, as its digits.
#[derive(Clone, Copy)]
struct Decimal<'a> {
    whole: &'a [u8],
    fraction: &'a [u8],
}

impl Decimal<'_> {
    /// The number times `10^places`, rounded half up.
    fn scaled(self, places: u32) -> u128 {
        let mut fraction = self.fraction.iter().copied();
        let whole = self.whole.iter().fold(0, |sum, &digit| push(sum, digit));
        let scaled = (0..places).fold(whole, |sum, _| push(sum, fraction.next().unwrap_or(b'0')));
        scaled.saturating_add(u128::from(fraction.next().is_some_and(|next| next >= b'5')))
    }
}

fn push(sum: u128, digit: u8) -> u128 {
    sum.saturating_mul(10)
        .saturating_add(u128::from(digit.saturating_sub(b'0')))
}

#[derive(Clone, Copy)]
enum Scalar<'a> {
    Null,
    Number(Decimal<'a>),
    String,
}

/// What is left of a response to read.
#[derive(Clone, Copy)]
struct Json<'a> {
    len: usize,
    rest: &'a [u8],
}

impl<'a> Json<'a> {
    const fn at(&self) -> usize {
        self.len.saturating_sub(self.rest.len())
    }

    const fn syntax(&self) -> ParseRateError {
        ParseRateError::Syntax { at: self.at() }
    }

    fn space(&mut self) {
        while let Some((b' ' | b'\t' | b'\r' | b'\n', rest)) = self.rest.split_first() {
            self.rest = rest;
        }
    }

    /// Takes `byte` if it comes next, past any whitespace.
    fn eat(&mut self, byte: u8) -> bool {
        self.space();
        match self.rest.split_first() {
            Some((&next, rest)) if next == byte => {
                self.rest = rest;
                true
            }
            Some(_) | None => false,
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), ParseRateError> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(self.syntax())
        }
    }

    /// A string with no escape in it.
    fn string(&mut self) -> Result<&'a [u8], ParseRateError> {
        self.expect(b'"')?;
        let end = self
            .rest
            .iter()
            .position(|&byte| byte == b'"' || byte == b'\\' || byte < b' ')
            .unwrap_or(self.rest.len());
        let (string, rest) = self
            .rest
            .split_at_checked(end)
            .ok_or_else(|| self.syntax())?;
        self.rest = rest;
        match rest.split_first() {
            Some((b'"', rest)) => {
                self.rest = rest;
                Ok(string)
            }
            Some(_) | None => Err(self.syntax()),
        }
    }

    fn digits(&mut self) -> Result<&'a [u8], ParseRateError> {
        let end = self
            .rest
            .iter()
            .position(|byte| !byte.is_ascii_digit())
            .unwrap_or(self.rest.len());
        let (digits, rest) = self
            .rest
            .split_at_checked(end)
            .ok_or_else(|| self.syntax())?;
        if digits.is_empty() {
            return Err(self.syntax());
        }
        self.rest = rest;
        Ok(digits)
    }

    fn number(&mut self) -> Result<Decimal<'a>, ParseRateError> {
        self.space();
        let at = self.at();
        let whole = self.digits()?;
        if let [b'0', _, ..] = whole {
            return Err(ParseRateError::Syntax { at });
        }
        let fraction: &[u8] = match self.rest.split_first() {
            Some((b'.', rest)) => {
                self.rest = rest;
                self.digits()?
            }
            Some(_) | None => &[],
        };
        if whole.len().saturating_add(fraction.len()) > MAX_DIGITS {
            return Err(ParseRateError::TooManyDigits { at });
        }
        Ok(Decimal { whole, fraction })
    }

    fn scalar(&mut self) -> Result<Scalar<'a>, ParseRateError> {
        self.space();
        if let Some(rest) = self.rest.strip_prefix(b"null") {
            self.rest = rest;
            Ok(Scalar::Null)
        } else if self.rest.first() == Some(&b'"') {
            self.string().map(|_| Scalar::String)
        } else {
            self.number().map(Scalar::Number)
        }
    }

    /// The next member's key inside an object, `None` past its closing brace.
    fn key(&mut self, first: bool) -> Result<Option<&'a [u8]>, ParseRateError> {
        if self.eat(b'}') {
            return Ok(None);
        }
        if !first {
            self.expect(b',')?;
        }
        let key = self.string()?;
        self.expect(b':')?;
        Ok(Some(key))
    }

    /// Whether `key` is among the first `count` members from here, all of them scalars.
    // Re-reads rather than keeping the keys: 145 entries would not fit a 2 KiB stack frame.
    fn holds(mut self, key: &[u8], count: usize) -> Result<bool, ParseRateError> {
        for member in 0..count {
            if self.key(member == 0)? == Some(key) {
                return Ok(true);
            }
            self.scalar()?;
        }
        Ok(false)
    }
}

/// Each of [`CURRENCIES`]' rates, `None` for one the object does not give.
fn rates(json: &mut Json<'_>) -> Result<[Option<NonZeroU128>; 7], ParseRateError> {
    json.expect(b'{')?;
    let start = *json;
    let mut rates = [None; 7];
    for count in 0.. {
        let at = json.at();
        let Some(key) = json.key(count == 0)? else {
            break;
        };
        if start.holds(key, count)? {
            return Err(ParseRateError::Duplicate { at });
        }
        json.space();
        let value_at = json.at();
        let value = json.scalar()?;
        let Some((slot, &(currency, _, places))) = rates
            .iter_mut()
            .zip(&CURRENCIES)
            .find(|(_, (_, code, _))| *code == key)
        else {
            continue;
        };
        *slot = match value {
            Scalar::Null => None,
            Scalar::Number(number) => Some(
                NonZeroU128::new(number.scaled(places))
                    .filter(|rate| rate.get() <= MAX_RATE)
                    .ok_or(ParseRateError::OutOfRange { currency })?,
            ),
            Scalar::String => return Err(ParseRateError::Syntax { at: value_at }),
        };
    }
    Ok(rates)
}

/// The response's time, from its milliseconds since the Unix epoch.
fn timestamp(json: &mut Json<'_>) -> Result<Time, ParseRateError> {
    json.space();
    let at = json.at();
    let Decimal { whole, fraction } = json.number()?;
    if !fraction.is_empty() {
        return Err(ParseRateError::Syntax { at });
    }
    let millis = whole.iter().fold(0, |sum, &digit| push(sum, digit));
    match u64::try_from(millis) {
        Ok(0) => Err(ParseRateError::ZeroTimestamp),
        Ok(millis) => Ok(Time(Duration::from_millis(millis))),
        Err(_) => Err(ParseRateError::Syntax { at }),
    }
}

/// The rates and time `body` holds.
fn response(body: &[u8]) -> Result<([Option<NonZeroU128>; 7], Time), ParseRateError> {
    let mut json = Json {
        len: body.len(),
        rest: body,
    };
    json.expect(b'{')?;
    let mut seen: [&[u8]; MAX_MEMBERS] = [&[]; MAX_MEMBERS];
    let (mut found, mut quoted_at) = (None, None);
    for count in 0.. {
        let at = json.at();
        let Some(key) = json.key(count == 0)? else {
            break;
        };
        if seen.iter().take(count).any(|earlier| *earlier == key) {
            return Err(ParseRateError::Duplicate { at });
        }
        *seen.get_mut(count).ok_or(ParseRateError::TooManyMembers)? = key;
        match key {
            b"BTC" => found = Some(rates(&mut json)?),
            b"timestamp" => quoted_at = Some(timestamp(&mut json)?),
            _ => {
                json.scalar()?;
            }
        }
    }
    json.space();
    if !json.rest.is_empty() {
        return Err(json.syntax());
    }
    Ok((
        found.ok_or(ParseRateError::MissingRates)?,
        quoted_at.ok_or(ParseRateError::MissingTimestamp)?,
    ))
}

/// The table after `body`, a response from `yadio.io`'s `/exrates/BTC`, read at `now`. A rate over
/// twice or under half a `previous` one still in use is refused and the previous quote kept, its
/// time unchanged.
pub fn parse_yadio_exrates(
    body: &[u8],
    now: Time,
    previous: &RateTable,
) -> Result<RateTable, ParseRateError> {
    if body.len() > MAX_BODY {
        return Err(ParseRateError::TooLong { len: body.len() });
    }
    let (rates, quoted_at) = response(body)?;
    if quoted_at.0 > now.0.saturating_add(SKEW) {
        return Err(ParseRateError::Future { quoted_at, now });
    }
    if now.0.saturating_sub(quoted_at.0) > EXPIRED_PAST {
        return Err(ParseRateError::Expired { quoted_at, now });
    }
    Ok(CURRENCIES
        .iter()
        .zip(rates)
        .filter_map(|(&(currency, ..), rate)| rate.map(|rate| (currency, rate)))
        .fold(RateTable::default(), |table, (currency, rate)| {
            let quote = previous
                .get(currency)
                .filter(|held| RateFreshness::of(Some(*held), now) != RateFreshness::Unavailable)
                .filter(|held| jumped(held.rate, rate))
                .unwrap_or(CurrencyQuote { rate, quoted_at });
            table.with(currency, quote)
        }))
}

const fn jumped(from: NonZeroU128, to: NonZeroU128) -> bool {
    to.get() > from.get().saturating_mul(2) || to.get().saturating_mul(2) < from.get()
}

/// When the rates were last asked for, by a monotonic clock, and whether they came.
#[derive(Clone, Copy, Debug, Default)]
pub struct RateSchedule(Option<(Duration, bool)>);

impl RateSchedule {
    /// Whether to ask at `now`: only for a lit, online till in a local currency that is not
    /// stopping, five minutes after an answer and one after a failure.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "four independent gates, each read from its own thread's flag"
    )]
    #[must_use]
    pub fn due(
        self,
        now: Duration,
        awake: bool,
        online: bool,
        active_fiat: bool,
        stopping: bool,
    ) -> bool {
        awake
            && online
            && active_fiat
            && !stopping
            && self.0.is_none_or(|(at, succeeded)| {
                let interval = if succeeded {
                    AFTER_SUCCESS
                } else {
                    AFTER_FAILURE
                };
                now.saturating_sub(at) >= interval
            })
    }

    /// The schedule after an attempt made at `at`.
    #[must_use]
    pub const fn attempted(self, at: Duration, succeeded: bool) -> Self {
        Self(Some((at, succeeded)))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const CAPTURED: &[u8] = include_bytes!("../testdata/yadio-exrates-btc.json");
    const STAMP: u64 = 1_798_662_007_567;
    const QUOTED: Time = Time(Duration::from_millis(STAMP));

    fn after(secs: u64) -> Time {
        Time(QUOTED.0 + Duration::from_secs(secs))
    }

    fn body(usd: &str, at: Time) -> String {
        let millis = at.0.as_millis();
        format!(r#"{{"BTC":{{"BTC":1,"USD":{usd}}},"base":"BTC","timestamp":{millis}}}"#)
    }

    fn parse(body: &str) -> Result<RateTable, ParseRateError> {
        parse_yadio_exrates(body.as_bytes(), QUOTED, &RateTable::default())
    }

    fn quote(minor: u128, quoted_at: Time) -> Option<CurrencyQuote> {
        NonZeroU128::new(minor).map(|rate| CurrencyQuote { rate, quoted_at })
    }

    fn usd(table: Result<RateTable, ParseRateError>) -> Option<CurrencyQuote> {
        table.unwrap().get(Currency::Usd)
    }

    #[test]
    fn a_captured_response_gives_each_currency_its_minor_units() {
        let table = parse_yadio_exrates(CAPTURED, after(5), &RateTable::default()).unwrap();
        let expected = [
            (Currency::Aud, 7_478_285),
            (Currency::Cad, 6_974_435),
            (Currency::Eur, 4_569_264),
            (Currency::Gbp, 3_810_040),
            (Currency::Jpy, 7_855_067),
            (Currency::Krw, 65_347_360),
            (Currency::Usd, 4_839_271),
        ];
        for (currency, minor) in expected {
            assert_eq!(table.get(currency), quote(minor, QUOTED), "{currency}");
        }
    }

    #[test]
    fn a_missing_or_null_currency_leaves_the_others() {
        let table = parse(&format!(
            r#"{{"timestamp":{STAMP},"BTC":{{"EUR":null,"USD":2}}}}"#
        ))
        .unwrap();
        assert_eq!(table.get(Currency::Eur), None);
        assert_eq!(table.get(Currency::Aud), None);
        assert_eq!(table.get(Currency::Usd), quote(200, QUOTED));
    }

    #[test]
    fn whitespace_is_allowed_and_an_outer_currency_is_not_read() {
        let table = parse(&format!(
            "\r\n{{ \"USD\" : 9 ,\t\"BTC\" : {{ }} , \"timestamp\" : {STAMP} }}\n"
        ));
        assert_eq!(table, Ok(RateTable::default()));
    }

    #[test]
    fn a_rate_is_rounded_half_up_to_its_minor_units() {
        assert_eq!(usd(parse(&body("1.005", QUOTED))), quote(101, QUOTED));
        assert_eq!(usd(parse(&body("1.00499", QUOTED))), quote(100, QUOTED));
        assert_eq!(usd(parse(&body("0.005", QUOTED))), quote(1, QUOTED));
    }

    #[test]
    fn a_rate_that_is_zero_or_too_large_is_refused() {
        let refused = Err(ParseRateError::OutOfRange {
            currency: Currency::Usd,
        });
        assert_eq!(parse(&body("0.004", QUOTED)), refused);
        assert_eq!(parse(&body("10000000000000.01", QUOTED)), refused);
        assert_eq!(
            usd(parse(&body("10000000000000", QUOTED))),
            quote(MAX_RATE, QUOTED)
        );
    }

    #[test]
    fn a_response_without_its_rates_or_time_is_refused() {
        assert_eq!(
            parse(r#"{"BTC":{"USD":1}}"#),
            Err(ParseRateError::MissingTimestamp)
        );
        assert_eq!(
            parse(r#"{"BTC":{"USD":1},"timestamp":0}"#),
            Err(ParseRateError::ZeroTimestamp)
        );
        assert_eq!(
            parse(&format!(r#"{{"base":"BTC","timestamp":{STAMP}}}"#)),
            Err(ParseRateError::MissingRates)
        );
    }

    #[test]
    fn a_timestamp_is_taken_within_the_skew_and_the_hour() {
        let read = |quoted_at, now| {
            parse_yadio_exrates(body("1", quoted_at).as_bytes(), now, &RateTable::default())
        };
        assert_eq!(usd(read(after(30), QUOTED)), quote(100, after(30)));
        assert_eq!(usd(read(after(60), QUOTED)), quote(100, after(60)));
        assert_eq!(
            read(after(61), QUOTED),
            Err(ParseRateError::Future {
                quoted_at: after(61),
                now: QUOTED
            })
        );
        assert_eq!(usd(read(QUOTED, after(3_600))), quote(100, QUOTED));
        assert_eq!(
            read(QUOTED, after(3_601)),
            Err(ParseRateError::Expired {
                quoted_at: QUOTED,
                now: after(3_601)
            })
        );
    }

    #[test]
    fn a_jump_keeps_the_old_quote_until_it_expires() {
        let held = parse(&body("100", QUOTED)).unwrap();
        let read = |rate: &str, secs, previous: &RateTable| {
            parse_yadio_exrates(body(rate, after(secs)).as_bytes(), after(secs), previous)
        };
        assert_eq!(usd(read("200", 60, &held)), quote(20_000, after(60)));
        assert_eq!(usd(read("50", 60, &held)), quote(5_000, after(60)));
        assert_eq!(usd(read("200.01", 60, &held)), quote(10_000, QUOTED));
        assert_eq!(usd(read("49.99", 60, &held)), quote(10_000, QUOTED));
        let again = read("300", 1_800, &held).unwrap();
        let still = read("300", 3_600, &again).unwrap();
        assert_eq!(still.get(Currency::Usd), quote(10_000, QUOTED));
        assert_eq!(
            RateFreshness::of(still.get(Currency::Usd), after(3_601)),
            RateFreshness::Unavailable
        );
        assert_eq!(usd(read("300", 3_601, &still)), quote(30_000, after(3_601)));
    }

    #[test]
    fn a_quote_the_clock_has_fallen_behind_does_not_hold_back_a_new_one() {
        let held = parse_yadio_exrates(
            body("100", after(61)).as_bytes(),
            after(61),
            &RateTable::default(),
        )
        .unwrap();
        let read = parse_yadio_exrates(body("300", QUOTED).as_bytes(), QUOTED, &held);
        assert_eq!(usd(read), quote(30_000, QUOTED));
    }

    #[test]
    fn a_repeated_key_is_refused_where_it_repeats() {
        let cases = [
            (r#"{"BTC":{"USD":1,"USD":2},"timestamp":1}"#, 15),
            (r#"{"BTC":{"XYZ":1,"USD":2,"XYZ":1},"timestamp":1}"#, 23),
            (r#"{"BTC":{},"BTC":{}}"#, 9),
            (r#"{"timestamp":1,"timestamp":2}"#, 14),
        ];
        for (body, at) in cases {
            assert_eq!(parse(body), Err(ParseRateError::Duplicate { at }), "{body}");
        }
    }

    #[test]
    fn anything_but_the_expected_json_is_refused_where_it_is() {
        let cases = [
            (r#"{"BTC":{"USD":1e5}}"#, 15),
            (r#"{"BTC":{"USD":1E5}}"#, 15),
            (r#"{"BTC":{"USD":-1}}"#, 14),
            (r#"{"BTC":{"USD":+1}}"#, 14),
            (r#"{"BTC":{"USD":01}}"#, 14),
            (r#"{"BTC":{"USD":1.}}"#, 16),
            (r#"{"BTC":{"USD":.5}}"#, 14),
            (r#"{"BTC":{"US\u0044":1}}"#, 11),
            (r#"{"BTC":{"USD":"1"}}"#, 14),
            (r#"{"BTC":{"USD":{}}}"#, 14),
            (r#"{"BTC":{"USD":1,}}"#, 16),
            (r#"{"BTC":1}"#, 7),
            (r#"{"other":{}}"#, 9),
            (r#"{"timestamp":1.5}"#, 13),
            (r#"{"BTC":{},"timestamp":1}x"#, 24),
            (r#"{"BTC":{},"timestamp":1}{}"#, 24),
        ];
        for (body, at) in cases {
            assert_eq!(parse(body), Err(ParseRateError::Syntax { at }), "{body}");
        }
    }

    #[test]
    fn a_truncated_response_is_refused() {
        for end in 0..CAPTURED.len() {
            let cut = CAPTURED.get(..end).unwrap();
            let read = parse_yadio_exrates(cut, QUOTED, &RateTable::default());
            assert!(
                matches!(read, Err(ParseRateError::Syntax { .. })),
                "{end}: {read:?}"
            );
        }
    }

    #[test]
    fn what_is_too_long_is_refused_by_its_limit() {
        assert_eq!(
            parse(&" ".repeat(MAX_BODY + 1)),
            Err(ParseRateError::TooLong { len: MAX_BODY + 1 })
        );
        assert_eq!(
            parse(&body(&"1".repeat(25), QUOTED)),
            Err(ParseRateError::TooManyDigits { at: 22 })
        );
        let members = (0..=MAX_MEMBERS)
            .map(|n| format!(r#""{n}":1"#))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            parse(&format!("{{{members}}}")),
            Err(ParseRateError::TooManyMembers)
        );
    }

    #[test]
    fn a_first_attempt_waits_only_for_its_gates() {
        let due = |awake, online, fiat, stopping| {
            RateSchedule::default().due(Duration::ZERO, awake, online, fiat, stopping)
        };
        assert!(due(true, true, true, false));
        assert!(!due(false, true, true, false), "asleep");
        assert!(!due(true, false, true, false), "offline");
        assert!(!due(true, true, false, false), "no local currency");
        assert!(!due(true, true, true, true), "stopping");
    }

    #[test]
    fn the_next_attempt_waits_longer_after_an_answer_than_after_a_failure() {
        let at = Duration::from_secs(1_000);
        let due = |succeeded, secs, awake| {
            RateSchedule::default().attempted(at, succeeded).due(
                at + Duration::from_secs(secs),
                awake,
                true,
                true,
                false,
            )
        };
        assert!(!due(true, 299, true));
        assert!(due(true, 300, true));
        assert!(!due(false, 59, true));
        assert!(due(false, 60, true));
        assert!(due(true, 3_000, true));
        assert!(!due(true, 3_000, false));
    }

    proptest! {
        #[test]
        fn any_bytes_are_read_or_refused(body in proptest::collection::vec(any::<u8>(), 0..256)) {
            let _ = parse_yadio_exrates(&body, QUOTED, &RateTable::default());
        }

        #[test]
        fn any_mangled_response_is_read_or_refused(at in 0..CAPTURED.len(), byte in any::<u8>()) {
            let mut body = CAPTURED.to_vec();
            *body.get_mut(at).unwrap() = byte;
            let _ = parse_yadio_exrates(&body, QUOTED, &RateTable::default());
        }
    }
}
