//! Spec 01, Screens: what every screen shares, its header, colours, margins and text.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, Point, Primitive};
use embedded_graphics::primitives::{Line, PrimitiveStyle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use profont::{PROFONT_12_POINT, PROFONT_14_POINT};

use crate::frame::{Frame, HEIGHT, WIDTH};
use crate::model::Network;
use crate::text::{columns, wrap};

pub const MARGIN: i32 = 12;
/// The width text may take between the margins.
pub const LINE: u32 = WIDTH - 2 * MARGIN.unsigned_abs();
const RIGHT: i32 = WIDTH.cast_signed() - MARGIN;
/// The header rule's row.
pub const RULE: i32 = 40;
/// The body's top, under the header.
pub const BODY: i32 = 56;
pub const LINE_HEIGHT: i32 = 18;
/// The row under the body's title.
pub const SUBTITLE: i32 = BODY + 24;
/// The bottom margin's top row, which text ends above.
pub const BOTTOM: i32 = HEIGHT.cast_signed() - MARGIN;

pub const ACCENT: Rgb565 = Rgb565::new(31, 41, 0);
pub const BAD: Rgb565 = Rgb565::new(31, 12, 8);
pub const GOOD: Rgb565 = Rgb565::new(8, 50, 12);
pub const MUTED: Rgb565 = Rgb565::new(16, 32, 16);
pub const WAIT: Rgb565 = Rgb565::new(31, 48, 0);

/// A black frame under the header.
pub fn blank(network: Network, frame: &mut Frame) {
    let Ok(()) = frame.clear(Rgb565::BLACK);
    header(network, frame);
}

/// The app's name, the network, and a rule under them.
fn header(network: Network, frame: &mut Frame) {
    let style = MonoTextStyle::new(&PROFONT_14_POINT, Rgb565::WHITE);
    let Ok(_) =
        Text::with_baseline("emlit", Point::new(MARGIN, MARGIN), style, Baseline::Top).draw(frame);
    let right = TextStyleBuilder::new()
        .alignment(Alignment::Right)
        .baseline(Baseline::Top)
        .build();
    let Ok(_) = Text::with_text_style(
        &network.to_string(),
        Point::new(RIGHT, MARGIN),
        MonoTextStyle::new(&PROFONT_14_POINT, ACCENT),
        right,
    )
    .draw(frame);
    let Ok(()) = Line::new(
        Point::new(0, RULE),
        Point::new(WIDTH.cast_signed() - 1, RULE),
    )
    .into_styled(PrimitiveStyle::with_stroke(MUTED, 1))
    .draw(frame);
}

/// The body's title, in 14 point.
pub fn title(title: &str, color: Rgb565, frame: &mut Frame) {
    text(title, &PROFONT_14_POINT, color, BODY, frame);
}

/// `heading` in red over `error`, wrapped to end above row `bottom`.
pub fn failure(heading: &str, error: &str, bottom: i32, frame: &mut Frame) {
    title(heading, BAD, frame);
    paragraph(error, Rgb565::WHITE, SUBTITLE, bottom, frame);
}

/// `text` wrapped in 12 point from row `top`, ending above row `bottom`.
pub fn paragraph(text: &str, color: Rgb565, top: i32, bottom: i32, frame: &mut Frame) {
    wrap(text, columns(&PROFONT_12_POINT, LINE), rows(top, bottom))
        .iter()
        .zip((0..).map(|row| top + row * LINE_HEIGHT))
        .for_each(|(line, y)| self::text(line, &PROFONT_12_POINT, color, y, frame));
}

/// Rows of 12 point text from `top` whose glyphs end above row `bottom`.
pub(crate) fn rows(top: i32, bottom: i32) -> usize {
    let glyph = PROFONT_12_POINT.character_size.height.cast_signed();
    usize::try_from(bottom - glyph - top)
        .map_or(0, |room| room / LINE_HEIGHT.unsigned_abs() as usize + 1)
}

/// One line of text at the left margin, its top at `y`.
pub fn text(line: &str, font: &MonoFont<'_>, color: Rgb565, y: i32, frame: &mut Frame) {
    let Ok(_) = Text::with_baseline(
        line,
        Point::new(MARGIN, y),
        MonoTextStyle::new(font, color),
        Baseline::Top,
    )
    .draw(frame);
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLYPH: i32 = PROFONT_12_POINT.character_size.height.cast_signed();

    #[test]
    fn a_paragraph_takes_every_row_that_ends_above_its_bottom() {
        assert!([BODY, SUBTITLE, 300].iter().all(|&top| {
            [BOTTOM, 400].iter().all(|&bottom| {
                let ends = (0..).map(|row| top + row * LINE_HEIGHT + GLYPH);
                ends.take_while(|&end| end <= bottom).count() == rows(top, bottom)
            })
        }));
    }

    #[test]
    fn a_paragraph_with_no_room_for_a_glyph_has_no_rows() {
        assert_eq!(rows(BOTTOM - GLYPH, BOTTOM), 1);
        assert_eq!(rows(BOTTOM - GLYPH + 1, BOTTOM), 0);
    }
}
