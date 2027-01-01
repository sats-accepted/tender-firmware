//! Spec 01, Screens: the amount screen, its keypad and the amount typed on it, in sats or fiat.

use core::num::{NonZeroU32, NonZeroU64};

use embedded_graphics::Drawable;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline};

use crate::amount::{Msat, PositiveSats, Sats};
use crate::button;
use crate::frame::Frame;
use crate::keyboard::Key;
use crate::layout::{BODY, LINE, LINE_HEIGHT, MARGIN, TOGGLE, figure, text, title, toggle};
use crate::mode::{Currency, Preferences};
use crate::model::Time;
use crate::rate::{
    CurrencyQuote, FiatAmount, FiatQuote, RateFreshness, RateTable, fiat_to_sats, sats_at,
};
use crate::style::{BAD, BODY_FONT, KEY_FONT, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::text::{columns, cut, fitting};

/// The most digits an amount takes.
pub const AMOUNT_DIGITS: u32 = 9;
const MAX_TYPED_SATS: u64 = 10_u64.pow(AMOUNT_DIGITS) - 1;

/// An amount typed on the keypad: at least 1 sat, at most [`AMOUNT_DIGITS`] digits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Typed(NonZeroU32);

/// Why a number of sats is no amount the keypad can type.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Untypable {
    #[error("{sats} takes more than {AMOUNT_DIGITS} digits")]
    TooLong { sats: Sats },
    #[error("0 sat is no amount")]
    Zero,
}

impl TryFrom<Sats> for Typed {
    type Error = Untypable;

    fn try_from(sats: Sats) -> Result<Self, Untypable> {
        let typed = u32::try_from(sats.0)
            .ok()
            .filter(|&typed| typed < 10_u32.pow(AMOUNT_DIGITS))
            .ok_or(Untypable::TooLong { sats })?;
        NonZeroU32::new(typed).map(Self).ok_or(Untypable::Zero)
    }
}

impl From<Typed> for Sats {
    fn from(typed: Typed) -> Self {
        Self(u64::from(typed.0.get()))
    }
}

impl From<Typed> for Msat {
    /// At most 999,999,999,000, so the product never overflows.
    fn from(typed: Typed) -> Self {
        Self(u64::from(typed.0.get()) * 1000)
    }
}

impl From<Typed> for PositiveSats {
    fn from(typed: Typed) -> Self {
        Self::from(NonZeroU64::from(typed.0))
    }
}

impl Typed {
    const fn full(self) -> bool {
        self.0.ilog10() + 1 == AMOUNT_DIGITS
    }
}

/// The local currency's rate as the amount screen opened with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Offer {
    pub currency: Currency,
    pub freshness: RateFreshness,
    /// Kept for the visit, so a newer rate never moves under the digits.
    pub quote: CurrencyQuote,
}

impl Offer {
    fn aged(self, now: Time) -> Self {
        let freshness = RateFreshness::of(Some(self.quote), now);
        Self { freshness, ..self }
    }
}

/// Whether the amount screen may take fiat.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalRate {
    /// A shop till with a local currency and no usable rate for it when the screen opened.
    Missing,
    Offered(Offer),
    /// Not a shop till, or its currency is sats.
    Unwanted,
}

impl LocalRate {
    /// What the screen opening at `now` gets.
    pub(crate) fn opened(preferences: Preferences, rates: &RateTable, now: Time) -> Self {
        if !preferences.takes_fiat() {
            return Self::Unwanted;
        }
        let currency = preferences.currency;
        rates
            .get(currency)
            .map(|quote| Offer {
                currency,
                freshness: RateFreshness::of(Some(quote), now),
                quote,
            })
            .filter(|offer| offer.freshness != RateFreshness::Unavailable)
            .map_or(Self::Missing, Self::Offered)
    }

    pub(crate) fn aged(self, now: Time) -> Self {
        match self {
            Self::Missing | Self::Unwanted => self,
            Self::Offered(offer) => Self::Offered(offer.aged(now)),
        }
    }

    /// The offer a switch from sats to fiat takes, while its rate is usable.
    fn usable(self) -> Option<Offer> {
        match self {
            Self::Missing | Self::Unwanted => None,
            Self::Offered(offer) => {
                Some(offer).filter(|offer| offer.freshness != RateFreshness::Unavailable)
            }
        }
    }
}

/// What a tap on Address does with an entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Addressing {
    /// Typed fiat that cannot be converted.
    Refused,
    /// Takes the address screen, with this amount if any.
    With(Option<Typed>),
}

/// The amount being typed on the amount screen, in the unit it was opened or switched to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Entry {
    Fiat {
        currency: Currency,
        freshness: RateFreshness,
        /// In the currency's minor units.
        minor: u64,
        quote: CurrencyQuote,
    },
    Sats(Option<Typed>),
}

impl From<Offer> for Entry {
    fn from(offer: Offer) -> Self {
        let Offer {
            currency,
            freshness,
            quote,
        } = offer;
        Self::Fiat {
            currency,
            freshness,
            minor: 0,
            quote,
        }
    }
}

impl From<LocalRate> for Entry {
    fn from(local: LocalRate) -> Self {
        local.usable().map_or(Self::Sats(None), Self::from)
    }
}

impl Entry {
    /// The entry with its rate's freshness as of `now`.
    pub(crate) fn aged(self, now: Time) -> Self {
        match self {
            Self::Fiat {
                currency,
                minor,
                quote,
                ..
            } => Self::Fiat {
                currency,
                freshness: RateFreshness::of(Some(quote), now),
                minor,
                quote,
            },
            Self::Sats(_) => self,
        }
    }

    /// The entry after a tap on `key`. In fiat, digits shift in from the right, and one that
    /// would pass the most sats the keypad types is refused.
    pub(crate) fn pressed(self, key: Key) -> Self {
        match self {
            Self::Fiat {
                currency,
                freshness,
                minor,
                quote,
            } => Self::Fiat {
                currency,
                freshness,
                minor: shifted(minor, key, quote),
                quote,
            },
            Self::Sats(amount) => Self::Sats(pressed(amount, key)),
        }
    }

    /// The sats an invoice asks for, if it can be asked.
    pub(crate) fn invoiced(self) -> Option<Typed> {
        match self {
            Self::Fiat {
                freshness: RateFreshness::Unavailable,
                ..
            } => None,
            Self::Fiat { minor, quote, .. } => fiat_to_sats(minor, quote.rate),
            Self::Sats(amount) => amount,
        }
    }

    /// What an invoice for `sats` was asked for in a local currency, if in one.
    pub(crate) const fn quoted(self, sats: Typed) -> Option<FiatQuote> {
        match self {
            Self::Fiat {
                currency, minor, ..
            } => Some(FiatQuote {
                currency,
                minor,
                sats,
            }),
            Self::Sats(_) => None,
        }
    }

    /// The amount the address screen takes.
    pub(crate) fn addressed(self) -> Addressing {
        match self {
            Self::Fiat { minor: 0, .. } => Addressing::With(None),
            Self::Fiat { .. } => self
                .invoiced()
                .map_or(Addressing::Refused, |typed| Addressing::With(Some(typed))),
            Self::Sats(amount) => Addressing::With(amount),
        }
    }

    /// The other unit, empty: sats from fiat, and fiat from sats while `local`'s rate is usable.
    pub(crate) fn switched(self, local: LocalRate) -> Self {
        match self {
            Self::Fiat { .. } => Self::Sats(None),
            Self::Sats(_) => local.usable().map_or(self, Self::from),
        }
    }

    /// What the unit toggle says, naming the unit a tap switches to, if it shows.
    fn toggle_label(self, local: LocalRate) -> Option<String> {
        match self {
            Self::Fiat { .. } => Some("sat".to_owned()),
            Self::Sats(_) => local.usable().map(|offer| offer.currency.to_string()),
        }
    }

    /// Whether the unit toggle takes a tap at `point`.
    pub(crate) fn toggle_at(self, local: LocalRate, point: Point) -> bool {
        self.toggle_label(local).is_some() && TOGGLE.contains(point)
    }

    /// Whether a tap on `key` changes the entry.
    fn live(self, key: Key) -> bool {
        self.pressed(key) != self
    }

    /// The live key at `point`, if any.
    pub(crate) fn at(self, point: Point) -> Option<Key> {
        key_at(point, |key| self.live(key))
    }
}

/// `minor` after a tap on `key` at `quote`'s rate.
fn shifted(minor: u64, key: Key, quote: CurrencyQuote) -> u64 {
    match key {
        Key::Backspace => minor / 10,
        Key::Char(digit) => digit
            .to_digit(10)
            .and_then(|digit| appended(minor, digit, quote))
            .unwrap_or(minor),
        Key::Layer | Key::Shift | Key::Show | Key::Space => minor,
    }
}

/// `minor` with `digit` after it, unless that passes the most sats the keypad types.
fn appended(minor: u64, digit: u32, quote: CurrencyQuote) -> Option<u64> {
    minor
        .checked_mul(10)?
        .checked_add(u64::from(digit))
        .filter(|&next| sats_at(next, quote.rate).0 <= MAX_TYPED_SATS)
}

/// The amount after a tap on `key`: a digit added unless it would lead with 0 or be a tenth.
pub fn pressed(amount: Option<Typed>, key: Key) -> Option<Typed> {
    let sats = amount.map_or(0, |typed| Sats::from(typed).0);
    match key {
        Key::Backspace => amount.and_then(|_| Typed::try_from(Sats(sats / 10)).ok()),
        Key::Char(digit) => digit
            .to_digit(10)
            .and_then(|digit| Typed::try_from(Sats(sats * 10 + u64::from(digit))).ok())
            .or(amount),
        Key::Layer | Key::Shift | Key::Show | Key::Space => amount,
    }
}

/// Whether a tap on `key` changes `amount`, so it is drawn plainly and takes taps.
fn live(amount: Option<Typed>, key: Key) -> bool {
    pressed(amount, key) != amount
}

/// What the screen says under a full amount.
fn note(amount: Option<Typed>) -> Option<String> {
    amount
        .is_some_and(Typed::full)
        .then(|| format!("at most {AMOUNT_DIGITS} digits"))
}

/// Divides the line evenly: 3 keys of 94 and 2 gaps of 7 are its 296 pixels.
const COLUMN_GAP: i32 = 7;
const KEY_WIDTH: i32 = (LINE.cast_signed() - 2 * COLUMN_GAP) / 3;
const KEY_HEIGHT: i32 = 48;
const ROW_STEP: i32 = KEY_HEIGHT + 8;
/// The keypad's first row, its last ending above the buttons.
const TOP: i32 = button::ABOVE - (3 * ROW_STEP + KEY_HEIGHT);
/// The amount's row, under the title.
const FIGURE: i32 = BODY + 40;

/// The key in `column` of `row`, both from 0.
const fn place(row: i32, column: i32) -> Rectangle {
    Rectangle::new(
        Point::new(
            MARGIN + column * (KEY_WIDTH + COLUMN_GAP),
            TOP + row * ROW_STEP,
        ),
        Size::new(KEY_WIDTH.unsigned_abs(), KEY_HEIGHT.unsigned_abs()),
    )
}

/// The keys and where each is: 1 to 9 in rows of three, then 0 and delete under 8 and 9.
pub(crate) fn keys() -> impl Iterator<Item = (Key, Rectangle)> {
    ('1'..='9')
        .zip(0..)
        .map(|(digit, at)| (Key::Char(digit), place(at / 3, at % 3)))
        .chain([(Key::Char('0'), place(3, 1)), (Key::Backspace, place(3, 2))])
}

/// The live key at `point` on a keypad typing sats, if any.
pub fn at(amount: Option<Typed>, point: Point) -> Option<Key> {
    key_at(point, |key| live(amount, key))
}

/// The key at `point` that is `live`, if any.
fn key_at(point: Point, live: impl Fn(Key) -> bool) -> Option<Key> {
    keys()
        .find(|(_, area)| area.contains(point))
        .map(|(key, _)| key)
        .filter(|&key| live(key))
}

/// A line under the figure: its text and colour.
type Under = (String, Rgb565);

/// The figure and the lines under it.
fn draw_figure(figured: &str, color: Rgb565, under: &[Under], frame: &mut Frame) {
    let font = figure(figured, color, FIGURE, frame);
    let below = FIGURE + font.character_size.height.cast_signed() + 8;
    under
        .iter()
        .zip((0..).map(|row| below + row * LINE_HEIGHT))
        .for_each(|((line, color), y)| {
            let font = fitting(line, LINE, &[BODY_FONT], SMALL_FONT);
            text(line, font, *color, y, frame);
        });
}

fn draw_sats(amount: Option<Typed>, noted: Option<Under>, frame: &mut Frame) {
    let under: Vec<_> = noted
        .into_iter()
        .chain(note(amount).map(|note| (note, MUTED)))
        .collect();
    match amount {
        None => draw_figure("no amount", MUTED, &under, frame),
        Some(typed) => draw_figure(&Sats::from(typed).to_string(), TEXT, &under, frame),
    }
    draw_keys(|key| live(amount, key), frame);
}

/// The sats a fiat amount comes to and how old its rate is, or that the rate has expired.
fn under_fiat(freshness: RateFreshness, minor: u64, quote: CurrencyQuote) -> Vec<Under> {
    let age = match freshness {
        RateFreshness::Fresh => None,
        RateFreshness::Stale { age_mins } => Some((format!("Rate {age_mins} min old"), WAIT)),
        RateFreshness::Unavailable => {
            return vec![("Rate expired; switch to sats or reopen".to_owned(), BAD)];
        }
    };
    let sats = (minor > 0).then(|| (sats_at(minor, quote.rate).to_string(), MUTED));
    let full = (0..=9)
        .any(|digit| appended(minor, digit, quote).is_none())
        .then(|| (format!("at most {}", Sats(MAX_TYPED_SATS)), MUTED));
    sats.into_iter().chain(age).chain(full).collect()
}

/// The amount screen: the entry, its unit toggle and the keypad, a key that is not live muted.
pub fn draw_entry(entry: Entry, local: LocalRate, frame: &mut Frame) {
    title("Amount", TEXT, frame);
    if let Some(label) = entry.toggle_label(local) {
        toggle(&label, frame);
    }
    match entry {
        Entry::Fiat {
            currency,
            freshness,
            minor,
            quote,
        } => {
            let figured = FiatAmount { currency, minor }.to_string();
            let color = if minor == 0 { MUTED } else { TEXT };
            draw_figure(&figured, color, &under_fiat(freshness, minor, quote), frame);
            draw_keys(|key| entry.live(key), frame);
        }
        Entry::Sats(amount) => {
            let missing = (local == LocalRate::Missing)
                .then(|| ("Rate unavailable; enter sats".to_owned(), MUTED));
            draw_sats(amount, missing, frame);
        }
    }
}

/// A send's amount in sats, with an optional one-line muted preview above the figure.
pub fn draw_with_subtitle(amount: Option<Typed>, subtitle: Option<&str>, frame: &mut Frame) {
    draw_send_sats(amount, subtitle, &[], frame);
}

/// A send's amount in sats, with an optional preview above the figure and up to two notes beneath.
pub(crate) fn draw_send_sats(
    amount: Option<Typed>,
    subtitle: Option<&str>,
    notes: &[(String, Rgb565)],
    frame: &mut Frame,
) {
    title("Amount", TEXT, frame);
    if let Some(subtitle) = subtitle {
        let preview = cut(subtitle, columns(BODY_FONT, LINE));
        text(&preview, BODY_FONT, MUTED, 76, frame);
    }
    let under: Vec<_> = notes
        .iter()
        .take(2)
        .cloned()
        .chain(note(amount).map(|note| (note, MUTED)))
        .collect();
    match amount {
        None => draw_figure("no amount", MUTED, &under, frame),
        Some(typed) => draw_figure(&Sats::from(typed).to_string(), TEXT, &under, frame),
    }
    draw_keys(|key| live(amount, key), frame);
}

/// The keypad, a key that is not `live` muted.
pub(crate) fn draw_keys(live: impl Fn(Key) -> bool, frame: &mut Frame) {
    let outline = PrimitiveStyleBuilder::new()
        .stroke_color(MUTED)
        .stroke_width(1)
        .stroke_alignment(StrokeAlignment::Inside)
        .build();
    keys().for_each(|(key, area)| {
        let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(4))
            .into_styled(outline)
            .draw(frame);
        let mut glyph = [0; 4];
        let (label, font) = match key {
            Key::Backspace | Key::Layer | Key::Shift | Key::Show | Key::Space => ("del", BODY_FONT),
            Key::Char(digit) => (&*digit.encode_utf8(&mut glyph), KEY_FONT),
        };
        let color = if live(key) { TEXT } else { MUTED };
        frame.draw_text(
            label,
            font,
            color,
            area.center(),
            Alignment::Center,
            Baseline::Middle,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::WIDTH;
    use crate::mode::{BalanceDisplay, DeviceMode};

    fn typed(text: &str) -> Option<Typed> {
        text.chars().map(Key::Char).fold(None, pressed)
    }

    fn sats(amount: Option<Typed>) -> Option<u64> {
        amount.map(|typed| Sats::from(typed).0)
    }

    #[test]
    fn zero_cannot_lead() {
        assert_eq!(pressed(None, Key::Char('0')), None);
        assert_eq!(at(None, place(3, 1).center()), None);
        assert_eq!(sats(typed("0020")), Some(20));
        assert_eq!(sats(typed("100")), Some(100));
        assert_eq!(Typed::try_from(Sats(0)), Err(Untypable::Zero));
    }

    #[test]
    fn nine_digits_disable_the_digit_keys_and_say_so() {
        let full = typed("999999999");
        assert_eq!(sats(full), Some(999_999_999));
        assert_eq!(note(full).as_deref(), Some("at most 9 digits"));
        assert_eq!(note(typed("99999999")), None);
        assert!(('0'..='9').all(|digit| pressed(full, Key::Char(digit)) == full));
        assert!(
            keys().all(
                |(key, area)| (at(full, area.center()) == Some(key)) == (key == Key::Backspace)
            )
        );
        assert_eq!(
            Typed::try_from(Sats(1_000_000_000)),
            Err(Untypable::TooLong {
                sats: Sats(1_000_000_000)
            })
        );
        assert_eq!(
            sats(Typed::try_from(Sats(999_999_999)).ok()),
            Some(999_999_999)
        );
    }

    #[test]
    fn delete_back_to_empty_gives_no_amount() {
        let deleted =
            |amount, times| (0..times).fold(amount, |amount, _| pressed(amount, Key::Backspace));
        assert_eq!(sats(deleted(typed("20000"), 1)), Some(2_000));
        assert_eq!(sats(deleted(typed("20000"), 4)), Some(2));
        assert_eq!(deleted(typed("20000"), 5), None);
        assert_eq!(deleted(None, 1), None);
        assert_eq!(at(None, place(3, 2).center()), None);
    }

    #[test]
    fn a_key_is_live_exactly_when_a_tap_on_it_changes_the_amount() {
        let amounts = [None, typed("1"), typed("20000"), typed("999999999")];
        assert!(amounts.iter().all(|&amount| {
            keys().all(|(key, area)| {
                (at(amount, area.center()) == Some(key)) == (pressed(amount, key) != amount)
            })
        }));
    }

    #[test]
    fn the_keypad_spans_the_line_between_the_margins() {
        let (left, right) = keys().fold((i32::MAX, i32::MIN), |(left, right), (_, area)| {
            let end = area.top_left.x + area.size.width.cast_signed();
            (left.min(area.top_left.x), right.max(end))
        });
        assert_eq!((left, right), (MARGIN, MARGIN + LINE.cast_signed()));
    }

    #[test]
    fn every_key_is_inside_the_screen_above_the_buttons_and_apart() {
        let keys: Vec<_> = keys().collect();
        assert_eq!(keys.len(), 11);
        assert!(keys.iter().all(|(_, area)| {
            area.top_left.x >= MARGIN
                && area.top_left.x + area.size.width.cast_signed() <= WIDTH.cast_signed() - MARGIN
                && area.top_left.y + area.size.height.cast_signed() <= button::ABOVE
        }));
        assert!(keys.iter().enumerate().all(|(at, (_, area))| {
            keys.iter()
                .skip(at + 1)
                .all(|(_, other)| area.intersection(other).is_zero_sized())
        }));
    }

    const NOW: Time = Time(core::time::Duration::from_hours(500_000));
    const EXPIRED: Time = Time(core::time::Duration::from_secs(1_800_003_601));

    fn offer(currency: Currency, per_btc: u128) -> Offer {
        Offer {
            currency,
            freshness: RateFreshness::Fresh,
            quote: CurrencyQuote {
                rate: core::num::NonZeroU128::new(per_btc).unwrap(),
                quoted_at: NOW,
            },
        }
    }

    fn keyed(entry: Entry, digits: &str) -> Entry {
        digits.chars().map(Key::Char).fold(entry, Entry::pressed)
    }

    fn minor(entry: Entry) -> Option<u64> {
        match entry {
            Entry::Fiat { minor, .. } => Some(minor),
            Entry::Sats(_) => None,
        }
    }

    #[test]
    fn fiat_digits_shift_in_from_the_right() {
        let empty = Entry::from(offer(Currency::Usd, 4_824_647));
        assert_eq!(minor(keyed(empty, "4")), Some(4));
        assert_eq!(minor(keyed(empty, "45")), Some(45));
        assert_eq!(minor(keyed(empty, "450")), Some(450));
        assert_eq!(minor(keyed(empty, "450").pressed(Key::Backspace)), Some(45));
        assert_eq!(minor(keyed(empty, "0")), Some(0));
        assert!(!empty.live(Key::Char('0')) && !empty.live(Key::Backspace));
        assert_eq!(sats(keyed(empty, "450").invoiced()), Some(9_327));
    }

    #[test]
    fn a_digit_past_the_most_sats_is_refused_and_said() {
        // One minor unit to the sat.
        let offer = offer(Currency::Jpy, 100_000_000);
        let full = keyed(Entry::from(offer), "9999999999");
        assert_eq!(minor(full), Some(999_999_999));
        assert!(('0'..='9').all(|digit| !full.live(Key::Char(digit))));
        assert!(full.live(Key::Backspace));
        assert_eq!(
            under_fiat(RateFreshness::Fresh, 999_999_999, offer.quote).last(),
            Some(&("at most 999,999,999 sat".to_owned(), MUTED))
        );
        assert_eq!(under_fiat(RateFreshness::Fresh, 500, offer.quote).len(), 1);
    }

    #[test]
    fn switching_units_clears_the_digits() {
        let offer = offer(Currency::Usd, 4_824_647);
        let local = LocalRate::Offered(offer);
        let sat = keyed(Entry::from(offer), "450").switched(local);
        assert_eq!(sat, Entry::Sats(None));
        assert_eq!(keyed(sat, "450").switched(local), Entry::from(offer));
    }

    #[test]
    fn an_expired_rate_is_not_switched_to() {
        let local = LocalRate::Offered(offer(Currency::Usd, 4_824_647)).aged(EXPIRED);
        let entry = keyed(Entry::Sats(None), "5");
        assert_eq!(entry.switched(local), entry);
        assert_eq!(entry.toggle_label(local), None);
    }

    #[test]
    fn an_expired_rate_keeps_the_digits_in_fiat_and_converts_nothing() {
        let empty = Entry::from(offer(Currency::Usd, 4_824_647));
        let typed = keyed(empty, "450").aged(EXPIRED);
        assert_eq!(minor(typed), Some(450));
        assert_eq!(
            (typed.invoiced(), typed.addressed()),
            (None, Addressing::Refused)
        );
        assert_eq!(empty.aged(EXPIRED).addressed(), Addressing::With(None));
    }

    #[test]
    fn only_a_till_with_a_currency_and_a_usable_rate_opens_in_fiat() {
        let offer = offer(Currency::Usd, 4_824_647);
        let rates = RateTable::default().with(Currency::Usd, offer.quote);
        let till = Preferences {
            balance: BalanceDisplay::Shown,
            currency: Currency::Usd,
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        };
        let opened = |preferences, now| LocalRate::opened(preferences, &rates, now);
        assert_eq!(opened(till, NOW), LocalRate::Offered(offer));
        assert_eq!(opened(till, EXPIRED), LocalRate::Missing);
        let eur = Preferences {
            currency: Currency::Eur,
            ..till
        };
        assert_eq!(opened(eur, NOW), LocalRate::Missing);
        let personal = Preferences {
            mode: DeviceMode::Personal,
            ..till
        };
        assert_eq!(opened(personal, NOW), LocalRate::Unwanted);
        let sat = Preferences {
            currency: Currency::Sats,
            ..till
        };
        assert_eq!(opened(sat, NOW), LocalRate::Unwanted);
    }

    #[test]
    fn three_lines_under_the_largest_figure_end_above_the_keypad() {
        let largest = crate::style::FIGURE_FONTS[0]
            .character_size
            .height
            .cast_signed();
        assert!(FIGURE + largest + 8 + 3 * LINE_HEIGHT <= TOP);
    }
}
