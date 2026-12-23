//! Spec 01, Screens: the look every screen shares, its fonts and colours, named by role.

use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::mono_font::ascii::FONT_10X20;
use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use profont::{
    PROFONT_9_POINT, PROFONT_12_POINT, PROFONT_14_POINT, PROFONT_18_POINT, PROFONT_24_POINT,
};

/// The header, a body's title and a button's label.
pub const HEADING_FONT: &MonoFont<'static> = &PROFONT_14_POINT;
/// A keyboard's letter and digit keys.
pub const KEY_FONT: &MonoFont<'static> = &PROFONT_18_POINT;
/// The amount under a code.
pub const AMOUNT_FONT: &MonoFont<'static> = &PROFONT_18_POINT;
/// A keyboard's symbol keys: `ProFont`'s `%` reads as another glyph at every size.
pub const SYMBOL_FONT: &MonoFont<'static> = &FONT_10X20;
/// Paragraphs, labels and the lines under a figure.
pub const BODY_FONT: &MonoFont<'static> = &PROFONT_12_POINT;
/// A line too long for [`BODY_FONT`].
pub const SMALL_FONT: &MonoFont<'static> = &PROFONT_9_POINT;
/// A figure's sizes, largest first, and the one it falls back to.
pub const FIGURE_FONTS: [&MonoFont<'static>; 3] =
    [&PROFONT_24_POINT, &PROFONT_18_POINT, &PROFONT_14_POINT];
pub const FIGURE_FALLBACK: &MonoFont<'static> = BODY_FONT;

pub const ACCENT: Rgb565 = Rgb565::new(31, 41, 0);
pub const BACKGROUND: Rgb565 = Rgb565::BLACK;
pub const BAD: Rgb565 = Rgb565::new(31, 12, 8);
/// A spinner's dots away from its head.
pub const FAINT: Rgb565 = Rgb565::new(6, 12, 6);
pub const GOOD: Rgb565 = Rgb565::new(8, 50, 12);
pub const MUTED: Rgb565 = Rgb565::new(16, 32, 16);
pub const TEXT: Rgb565 = Rgb565::WHITE;
pub const WAIT: Rgb565 = Rgb565::new(31, 48, 0);
