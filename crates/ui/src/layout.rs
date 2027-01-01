//! Spec 01, Screens: what every screen shares, its skeleton, margins and text.

use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{DrawTarget, Point, Primitive, Size};
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline};
use embedded_graphics::{Drawable, Pixel};

use crate::battery::{Battery, BatteryPercent, ChargeState};
use crate::button::{self, Bar};
use crate::frame::{Frame, HEIGHT, WIDTH};
use crate::style::{
    ACCENT, BACKGROUND, BAD, BODY_FONT, FAINT, FIGURE_FALLBACK, FIGURE_FONTS, GOOD, HEADING_FONT,
    MUTED, SMALL_FONT, TEXT,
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
/// The row under the body's title when the top-right `Support` pill (`y = 48..88`) is drawn.
pub const SUBTITLE_SUPPORT: i32 = 96;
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
            Bar::Stacked(..) => button::ABOVE_STACKED,
        },
    }
}

/// The app's name, `right`, and a rule under them.
fn header(right: &str, frame: &mut Frame) {
    text_at(
        "tender",
        HEADING_FONT,
        TEXT,
        Point::new(MARGIN, MARGIN),
        frame,
    );
    frame.draw_text(
        right,
        HEADING_FONT,
        ACCENT,
        Point::new(RIGHT, MARGIN),
        Alignment::Right,
        Baseline::Top,
    );
    let Ok(()) = Line::new(
        Point::new(0, RULE),
        Point::new(WIDTH.cast_signed() - 1, RULE),
    )
    .into_styled(PrimitiveStyle::with_stroke(MUTED, 1))
    .draw(frame);
}

/// Rows of a glyph, each a mask whose highest of `width` bits is the leftmost pixel.
struct Glyph<const ROWS: usize> {
    rows: [u8; ROWS],
    width: u32,
}

const BOLT: Glyph<9> = Glyph {
    rows: [
        0b00011, 0b00110, 0b01100, 0b11000, 0b11111, 0b00011, 0b00110, 0b01100, 0b11000,
    ],
    width: 5,
};
/// `ProFont`'s own `%` reads as another glyph.
const PERCENT: Glyph<7> = Glyph {
    rows: [
        0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011,
    ],
    width: 5,
};

impl<const ROWS: usize> Glyph<ROWS> {
    fn draw(&self, color: Rgb565, at: Point, frame: &mut Frame) {
        let width = self.width;
        let pixels = (0..).zip(self.rows).flat_map(|(y, row)| {
            (0..width)
                .filter(move |x| row & (1 << (width - 1 - x)) != 0)
                .map(move |x| Pixel(at + Point::new(x.cast_signed(), y), color))
        });
        let Ok(()) = frame.draw_iter(pixels);
    }
}

fn fill(color: Rgb565, at: Point, size: Size, frame: &mut Frame) {
    let Ok(()) = frame.fill_solid(&Rectangle::new(at, size), color);
}

/// The battery in the header, left of `right`: its percentage, a bolt while charging, and its icon.
#[inline(never)]
pub fn draw_battery(battery: Battery, right: &str, frame: &mut Frame) {
    let advance = HEADING_FONT.character_size.width + HEADING_FONT.character_spacing;
    let badge = right
        .chars()
        .fold(0_u32, |width, _| width.saturating_add(advance));
    // The icon's body and nub are 22 px, and end 10 px left of the badge.
    let body = RIGHT + 1 - badge.cast_signed() - 10 - 22;
    let level = battery.percent.map(BatteryPercent::get);
    let color = match (battery.charge, level) {
        (_, None) => MUTED,
        (ChargeState::Discharging | ChargeState::Idle, Some(0..=10)) => BAD,
        (ChargeState::Discharging | ChargeState::Idle, Some(11..=20)) => ACCENT,
        (
            ChargeState::Charging
            | ChargeState::Discharging
            | ChargeState::Full
            | ChargeState::Idle,
            Some(_),
        ) => GOOD,
    };
    let Ok(()) = Rectangle::new(Point::new(body, 15), Size::new(20, 10))
        .into_styled(PrimitiveStyle::with_stroke(color, 1))
        .draw(frame);
    fill(color, Point::new(body + 20, 18), Size::new(2, 4), frame);
    if let Some(level) = level {
        let size = Size::new(u32::from(level) * 16 / 100, 6);
        fill(color, Point::new(body + 2, 17), size, frame);
    }
    let mut left = body;
    if battery.charge == ChargeState::Charging {
        left -= 3 + BOLT.width.cast_signed();
        BOLT.draw(ACCENT, Point::new(left, 15), frame);
    }
    if let Some(level) = level {
        left -= 4 + PERCENT.width.cast_signed();
        PERCENT.draw(TEXT, Point::new(left, 17), frame);
        frame.draw_text(
            &level.to_string(),
            SMALL_FONT,
            TEXT,
            Point::new(left - 2, 15),
            Alignment::Right,
            Baseline::Top,
        );
    }
}

impl Body {
    /// `heading` in red over `error`, starting at `SUBTITLE`.
    pub fn failure(self, heading: &str, error: &str, frame: &mut Frame) {
        self.failure_at(heading, error, SUBTITLE, frame);
    }

    /// `heading` in red over `error`, starting at `top`.
    pub fn failure_at(self, heading: &str, error: &str, top: i32, frame: &mut Frame) {
        title(heading, BAD, frame);
        self.paragraph(error, TEXT, top, frame);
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

/// Where a title's toggle is drawn and a tap on it lands.
pub(crate) const TOGGLE: Rectangle = Rectangle::new(Point::new(228, 48), Size::new(80, 40));

/// The toggle beside a title: its outline, naming what a tap switches to.
pub(crate) fn toggle(label: &str, frame: &mut Frame) {
    let Ok(()) = TOGGLE
        .into_styled(PrimitiveStyle::with_stroke(FAINT, 1))
        .draw(frame);
    frame.draw_text(
        label,
        BODY_FONT,
        MUTED,
        TOGGLE.center(),
        Alignment::Center,
        Baseline::Middle,
    );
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
    frame.draw_text(line, font, color, at, Alignment::Left, Baseline::Top);
}

/// One line of text in the middle of the screen, its top at `y`.
pub fn centred(line: &str, font: &MonoFont<'_>, color: Rgb565, y: i32, frame: &mut Frame) {
    let at = Point::new(WIDTH.cast_signed() / 2, y);
    frame.draw_text(line, font, color, at, Alignment::Center, Baseline::Top);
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
