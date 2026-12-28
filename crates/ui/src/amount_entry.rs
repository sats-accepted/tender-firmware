//! Spec 01, Screens: the amount screen, its keypad and the amount typed on it.

use core::num::{NonZeroU32, NonZeroU64};

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use crate::amount::{Msat, PositiveSats, Sats};
use crate::button;
use crate::frame::Frame;
use crate::keyboard::Key;
use crate::layout::{BODY, LINE, MARGIN, figure, text, title};
use crate::style::{BODY_FONT, KEY_FONT, MUTED, TEXT};
use crate::text::{columns, cut};

/// The most digits an amount takes.
pub const AMOUNT_DIGITS: u32 = 9;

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

/// The live key at `point`, if any.
pub fn at(amount: Option<Typed>, point: Point) -> Option<Key> {
    keys()
        .find(|(_, area)| area.contains(point))
        .map(|(key, _)| key)
        .filter(|&key| live(amount, key))
}

/// The amount typed, a note once it is full, and the keypad, a key that is not live muted.
pub fn draw(amount: Option<Typed>, frame: &mut Frame) {
    draw_with_subtitle(amount, None, frame);
}

/// As [`draw`], with an optional one-line muted preview above the figure.
pub fn draw_with_subtitle(amount: Option<Typed>, subtitle: Option<&str>, frame: &mut Frame) {
    title("Amount", TEXT, frame);
    if let Some(subtitle) = subtitle {
        let preview = cut(subtitle, columns(BODY_FONT, LINE));
        text(&preview, BODY_FONT, MUTED, 76, frame);
    }
    let font = match amount {
        None => figure("no amount", MUTED, FIGURE, frame),
        Some(typed) => figure(&Sats::from(typed).to_string(), TEXT, FIGURE, frame),
    };
    if let Some(note) = note(amount) {
        let below = FIGURE + font.character_size.height.cast_signed() + 8;
        text(&note, BODY_FONT, MUTED, below, frame);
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
    let centred = TextStyleBuilder::new()
        .alignment(Alignment::Center)
        .baseline(Baseline::Middle)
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
        let Ok(_) = Text::with_text_style(
            label,
            area.center(),
            MonoTextStyle::new(font, color),
            centred,
        )
        .draw(frame);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::WIDTH;
    use crate::layout::LINE_HEIGHT;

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

    #[test]
    fn the_amount_and_its_note_end_above_the_keypad() {
        let largest = crate::style::FIGURE_FONTS[0]
            .character_size
            .height
            .cast_signed();
        let note = FIGURE + largest + 8;
        assert!(note + LINE_HEIGHT <= TOP);
    }
}
