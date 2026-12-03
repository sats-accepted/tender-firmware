//! Spec 02, Screens: the on-screen keyboard, its layers and keys, and the field it types into.

use core::fmt;

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use crate::button;
use crate::frame::Frame;
use crate::layout::MARGIN;
use crate::style::{ACCENT, BODY_FONT, KEY_FONT, MUTED, SYMBOL_FONT, TEXT};

/// The characters a layer types.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Layer {
    /// Digits and the common symbols.
    Digits,
    #[default]
    Lower,
    /// The other symbols.
    Symbols,
    Upper,
}

/// A key, named by what a tap on it does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Backspace,
    Char(char),
    /// Between the letters and the symbols.
    Layer,
    /// Between the cases, or between the two symbol layers.
    Shift,
    /// Draws the password plainly, or masks it again.
    Show,
    Space,
}

impl Layer {
    /// Its three rows of characters, at most 10, 9 and 7.
    const fn rows(self) -> [&'static str; 3] {
        match self {
            Self::Digits => ["1234567890", "-/:;()$&@", ".,?!'\"_"],
            Self::Lower => ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
            Self::Symbols => ["[]{}#%^*+=", "\\|~<>`", ""],
            Self::Upper => ["QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"],
        }
    }

    /// The layer after a tap on `key`.
    #[must_use]
    pub const fn after(self, key: Key) -> Self {
        match (key, self) {
            (Key::Backspace | Key::Char(_) | Key::Show | Key::Space, layer) => layer,
            (Key::Layer, Self::Digits | Self::Symbols) | (Key::Shift, Self::Upper) => Self::Lower,
            (Key::Layer, Self::Lower | Self::Upper) | (Key::Shift, Self::Symbols) => Self::Digits,
            (Key::Shift, Self::Digits) => Self::Symbols,
            (Key::Shift, Self::Lower) => Self::Upper,
        }
    }
}

/// Text typed into a field, at most `max` characters, each printable ASCII. `Debug` shows its
/// length only, as it may hold a password.
#[derive(Clone, Eq, PartialEq)]
pub struct Field {
    text: String,
    max: usize,
}

impl fmt::Debug for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Field")
            .field("len", &self.text.len())
            .field("max", &self.max)
            .finish()
    }
}

impl Field {
    pub const fn new(max: usize) -> Self {
        Self {
            text: String::new(),
            max,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The field after a tap on `key`: a character or space added while there is room, one
    /// taken off by backspace. Other keys leave it.
    #[must_use]
    pub fn typed(mut self, key: Key) -> Self {
        let room = self.text.len() < self.max;
        match key {
            Key::Backspace => {
                self.text.pop();
            }
            Key::Char(char) if room && (' '..='~').contains(&char) => self.text.push(char),
            Key::Space if room => self.text.push(' '),
            Key::Char(_) | Key::Layer | Key::Shift | Key::Show | Key::Space => {}
        }
        self
    }
}

/// A field and the layer of the keyboard typing into it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Typing {
    pub field: Field,
    pub layer: Layer,
}

impl Typing {
    /// An empty field of at most `max` characters, on the first layer.
    pub const fn new(max: usize) -> Self {
        Self {
            field: Field::new(max),
            layer: Layer::Lower,
        }
    }

    /// After a tap on `key`, which may type and may change the layer.
    #[must_use]
    pub fn pressed(self, key: Key) -> Self {
        Self {
            field: self.field.typed(key),
            layer: self.layer.after(key),
        }
    }
}

/// In half key widths: 20 span the line.
const HALF: i32 = 15;
pub(crate) const GAP: i32 = 4;
pub(crate) const KEY_HEIGHT: i32 = 40;
pub(crate) const ROW_STEP: i32 = KEY_HEIGHT + 6;
/// The top of the keyboard's first row, its last ending above the buttons.
pub const TOP: i32 = button::ABOVE - (4 * ROW_STEP - (ROW_STEP - KEY_HEIGHT));

/// A key `wide` half widths across, `from` half widths along row `row`.
fn place(row: i32, from: i32, wide: i32) -> Rectangle {
    Rectangle::new(
        Point::new(MARGIN + from * HALF, TOP + row * ROW_STEP),
        Size::new(
            (wide * HALF - GAP).unsigned_abs(),
            KEY_HEIGHT.unsigned_abs(),
        ),
    )
}

/// The keys of `layer` and where each is, with Show when `show` holds.
pub fn keys(layer: Layer, show: bool) -> impl Iterator<Item = (Key, Rectangle)> {
    let [first, second, third] = layer.rows();
    let chars = |row: i32, from: i32, text: &'static str| {
        text.chars()
            .zip((0..).map(move |at| from + 2 * at))
            .map(move |(char, from)| (Key::Char(char), place(row, from, 2)))
    };
    chars(0, 0, first)
        .chain(chars(1, 1, second))
        .chain([(Key::Shift, place(2, 0, 3))])
        .chain(chars(2, 3, third))
        .chain([
            (Key::Backspace, place(2, 17, 3)),
            (Key::Layer, place(3, 0, 5)),
            (Key::Space, place(3, 5, 10)),
        ])
        .chain(show.then(|| (Key::Show, place(3, 15, 5))))
}

/// The key of `layer` at `point`, if any.
pub fn at(layer: Layer, show: bool, point: Point) -> Option<Key> {
    keys(layer, show)
        .find(|(_, area)| area.contains(point))
        .map(|(key, _)| key)
}

/// The keyboard on `layer`, with a Show key if `show` is some, lit while it holds true.
pub fn draw(layer: Layer, show: Option<bool>, frame: &mut Frame) {
    keys(layer, show.is_some()).for_each(|(key, area)| {
        let lit = matches!(
            (key, layer, show),
            (Key::Shift, Layer::Upper | Layer::Symbols, _) | (Key::Show, _, Some(true))
        );
        let outline = PrimitiveStyleBuilder::new()
            .stroke_color(if lit { ACCENT } else { MUTED })
            .stroke_width(1)
            .stroke_alignment(StrokeAlignment::Inside)
            .build();
        let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(4))
            .into_styled(outline)
            .draw(frame);
        let mut glyph = [0; 4];
        let (label, font) = match key {
            Key::Backspace => ("del", BODY_FONT),
            Key::Char(typed) => (
                &*typed.encode_utf8(&mut glyph),
                if typed.is_ascii_alphanumeric() {
                    KEY_FONT
                } else {
                    SYMBOL_FONT
                },
            ),
            Key::Layer => (
                match layer {
                    Layer::Digits | Layer::Symbols => "abc",
                    Layer::Lower | Layer::Upper => "123",
                },
                BODY_FONT,
            ),
            Key::Shift => (
                match layer {
                    Layer::Digits => "#+=",
                    Layer::Lower => "shift",
                    Layer::Symbols => "123",
                    Layer::Upper => "SHIFT",
                },
                BODY_FONT,
            ),
            Key::Show => (if show == Some(true) { "hide" } else { "show" }, BODY_FONT),
            Key::Space => ("space", BODY_FONT),
        };
        let centred = TextStyleBuilder::new()
            .alignment(Alignment::Center)
            .baseline(Baseline::Middle)
            .build();
        let Ok(_) = Text::with_text_style(
            label,
            area.center(),
            MonoTextStyle::new(font, if lit { ACCENT } else { TEXT }),
            centred,
        )
        .draw(frame);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::WIDTH;
    use crate::text::columns;

    const LAYERS: [Layer; 4] = [Layer::Digits, Layer::Lower, Layer::Symbols, Layer::Upper];

    #[test]
    fn the_layers_and_space_type_all_of_printable_ascii_once() {
        let mut typed: Vec<char> = LAYERS
            .iter()
            .flat_map(|layer| layer.rows().concat().chars().collect::<Vec<_>>())
            .chain([' '])
            .collect();
        typed.sort_unstable();
        assert_eq!(typed, (' '..='~').collect::<Vec<_>>());
    }

    #[test]
    fn every_key_is_inside_the_screen_above_the_buttons_and_apart() {
        assert!(LAYERS.iter().all(|&layer| {
            let keys: Vec<_> = keys(layer, true).collect();
            keys.iter().all(|(_, area)| {
                area.top_left.x >= MARGIN
                    && area.top_left.x + area.size.width.cast_signed()
                        <= WIDTH.cast_signed() - MARGIN
                    && area.top_left.y + area.size.height.cast_signed() <= button::ABOVE
            }) && keys.iter().enumerate().all(|(at, (_, area))| {
                keys.iter()
                    .skip(at + 1)
                    .all(|(_, other)| area.intersection(other).is_zero_sized())
            })
        }));
    }

    #[test]
    fn a_tap_finds_the_key_under_it() {
        assert!(LAYERS.iter().all(|&layer| {
            keys(layer, true).all(|(key, area)| at(layer, true, area.center()) == Some(key))
        }));
        assert_eq!(
            at(
                Layer::Lower,
                false,
                Point::new(MARGIN + 16 * HALF, TOP + 3 * ROW_STEP + 1)
            ),
            None
        );
    }

    #[test]
    fn shift_flips_case_or_symbols_and_layer_flips_letters_and_symbols() {
        assert_eq!(
            LAYERS.map(|layer| layer.after(Key::Shift)),
            [Layer::Symbols, Layer::Upper, Layer::Digits, Layer::Lower]
        );
        assert_eq!(
            LAYERS.map(|layer| layer.after(Key::Layer)),
            [Layer::Lower, Layer::Digits, Layer::Lower, Layer::Digits]
        );
        assert_eq!(Layer::Upper.after(Key::Char('A')), Layer::Upper);
    }

    #[test]
    fn a_field_ignores_keys_once_full_and_backspace_takes_one_off() {
        let typed = [Key::Char('a'), Key::Space, Key::Char('b'), Key::Char('c')]
            .into_iter()
            .fold(Field::new(3), Field::typed);
        assert_eq!(typed.as_str(), "a b");
        assert_eq!(typed.clone().typed(Key::Backspace).as_str(), "a ");
        assert_eq!(Field::new(3).typed(Key::Backspace).as_str(), "");
    }

    #[test]
    fn a_fields_debug_shows_its_length_not_its_text() {
        let field = "secret"
            .chars()
            .map(Key::Char)
            .fold(Field::new(64), Field::typed);
        let debug = format!("{field:?}");
        assert!(debug.contains("len: 6") && !debug.contains("secret"));
    }

    #[test]
    fn every_label_fits_its_key() {
        assert!(LAYERS.iter().all(|&layer| {
            keys(layer, true).all(|(key, area)| {
                let wide = area.size.width;
                match key {
                    Key::Char(_) => columns(KEY_FONT, wide) >= 1 && columns(SYMBOL_FONT, wide) >= 1,
                    Key::Backspace | Key::Layer | Key::Shift | Key::Show | Key::Space => {
                        columns(BODY_FONT, wide) >= 5
                    }
                }
            })
        }));
    }
}
