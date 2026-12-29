//! Spec 01, Screens: what every screen shares, its skeleton, margins and text.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{DrawTarget, Point, Primitive};
use embedded_graphics::primitives::{Line, PrimitiveStyle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use crate::button::{self, Bar};
use crate::frame::{Frame, HEIGHT, WIDTH};
use crate::style::{
    ACCENT, BACKGROUND, BAD, BODY_FONT, FIGURE_FALLBACK, FIGURE_FONTS, HEADING_FONT, MUTED, TEXT,
};
use crate::text::{columns, fitting, wrap};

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

/// Under the header and above the screen's button, if it has one.
#[derive(Clone, Copy, Debug)]
pub struct Body {
    /// The row wrapped text ends above.
    bottom: i32,
}

/// Clears the frame, draws the header, with `right` at its right, and `bar`, and returns the body
/// between them.
pub fn screen(right: &str, bar: Bar, frame: &mut Frame) -> Body {
    let Ok(()) = frame.clear(BACKGROUND);
    header(right, frame);
    bar.draw(frame);
    Body {
        bottom: match bar {
            Bar::Empty => BOTTOM,
            Bar::One(_) | Bar::Three(..) | Bar::Two(..) => button::ABOVE,
        },
    }
}

/// The app's name, `right`, and a rule under them.
fn header(right: &str, frame: &mut Frame) {
    let style = MonoTextStyle::new(HEADING_FONT, TEXT);
    let Ok(_) =
        Text::with_baseline("emlit", Point::new(MARGIN, MARGIN), style, Baseline::Top).draw(frame);
    let aligned = TextStyleBuilder::new()
        .alignment(Alignment::Right)
        .baseline(Baseline::Top)
        .build();
    let Ok(_) = Text::with_text_style(
        right,
        Point::new(RIGHT, MARGIN),
        MonoTextStyle::new(HEADING_FONT, ACCENT),
        aligned,
    )
    .draw(frame);
    let Ok(()) = Line::new(
        Point::new(0, RULE),
        Point::new(WIDTH.cast_signed() - 1, RULE),
    )
    .into_styled(PrimitiveStyle::with_stroke(MUTED, 1))
    .draw(frame);
}

impl Body {
    /// `heading` in red over `error`.
    pub fn failure(self, heading: &str, error: &str, frame: &mut Frame) {
        title(heading, BAD, frame);
        self.paragraph(error, TEXT, SUBTITLE, frame);
    }

    /// `text` wrapped from row `top`, returning the number of lines drawn.
    pub fn paragraph(self, text: &str, color: Rgb565, top: i32, frame: &mut Frame) -> usize {
        let lines = wrap(text, columns(BODY_FONT, LINE), rows(top, self.bottom));
        lines
            .iter()
            .zip((0..).map(|row| top + row * LINE_HEIGHT))
            .for_each(|(line, y)| self::text(line, BODY_FONT, color, y, frame));
        lines.len()
    }
}

/// The body's title.
pub fn title(title: &str, color: Rgb565, frame: &mut Frame) {
    text(title, HEADING_FONT, color, BODY, frame);
}

/// `figure` in the largest figure font it fits the line at, its top at `y`; returns the font.
pub fn figure(
    figure: &str,
    color: Rgb565,
    y: i32,
    frame: &mut Frame,
) -> &'static MonoFont<'static> {
    let font = fitting(figure, LINE, &FIGURE_FONTS, FIGURE_FALLBACK);
    text(figure, font, color, y, frame);
    font
}

/// Rows of body text from `top` whose glyphs end above row `bottom`.
pub(crate) fn rows(top: i32, bottom: i32) -> usize {
    let glyph = BODY_FONT.character_size.height.cast_signed();
    usize::try_from(bottom - glyph - top)
        .map_or(0, |room| room / LINE_HEIGHT.unsigned_abs() as usize + 1)
}

/// One line of text at the left margin, its top at `y`.
pub fn text(line: &str, font: &MonoFont<'_>, color: Rgb565, y: i32, frame: &mut Frame) {
    text_at(line, font, color, Point::new(MARGIN, y), frame);
}

/// One line of text, its top left at `at`.
pub fn text_at(line: &str, font: &MonoFont<'_>, color: Rgb565, at: Point, frame: &mut Frame) {
    let style = MonoTextStyle::new(font, color);
    let Ok(_) = Text::with_baseline(line, at, style, Baseline::Top).draw(frame);
}

/// One line of text in the middle of the screen, its top at `y`.
pub fn centred(line: &str, font: &MonoFont<'_>, color: Rgb565, y: i32, frame: &mut Frame) {
    let aligned = TextStyleBuilder::new()
        .alignment(Alignment::Center)
        .baseline(Baseline::Top)
        .build();
    let at = Point::new(WIDTH.cast_signed() / 2, y);
    let style = MonoTextStyle::new(font, color);
    let Ok(_) = Text::with_text_style(line, at, style, aligned).draw(frame);
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLYPH: i32 = BODY_FONT.character_size.height.cast_signed();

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
