//! Spec 01, Screens: the status screen.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, Point, Primitive};
use embedded_graphics::primitives::{Line, PrimitiveStyle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use profont::{
    PROFONT_9_POINT, PROFONT_12_POINT, PROFONT_14_POINT, PROFONT_18_POINT, PROFONT_24_POINT,
};

use crate::frame::{Frame, HEIGHT, WIDTH};
use crate::model::{Model, Phase, Readings};
use crate::text::{columns, fitting, wrap};

const MARGIN: i32 = 12;
/// The width text may take between the margins.
const LINE: u32 = WIDTH - 2 * MARGIN.unsigned_abs();
const RIGHT: i32 = WIDTH.cast_signed() - MARGIN;
/// The body's top, under the header.
const BODY: i32 = 56;
const LINE_HEIGHT: i32 = 18;
/// The error's first row, under the phase.
const ERROR_TOP: i32 = BODY + 24;
/// Rows of error text whose glyphs end above the bottom margin.
const ERROR_ROWS: usize = ((HEIGHT
    - ERROR_TOP.unsigned_abs()
    - MARGIN.unsigned_abs()
    - PROFONT_12_POINT.character_size.height)
    / LINE_HEIGHT.unsigned_abs()
    + 1) as usize;

const ACCENT: Rgb565 = Rgb565::new(31, 41, 0);
const GOOD: Rgb565 = Rgb565::new(8, 50, 12);
const BAD: Rgb565 = Rgb565::new(31, 12, 8);
const MUTED: Rgb565 = Rgb565::new(16, 32, 16);
const WAIT: Rgb565 = Rgb565::new(31, 48, 0);

/// Fonts for the balance, largest first, and the one it falls back to.
const BALANCE: [&MonoFont<'static>; 3] = [&PROFONT_24_POINT, &PROFONT_18_POINT, &PROFONT_14_POINT];
const BALANCE_FALLBACK: &MonoFont<'static> = &PROFONT_12_POINT;
/// Fonts for the lines under the balance, which fit a `u64` at the fallback.
const DETAIL: [&MonoFont<'static>; 1] = [&PROFONT_12_POINT];
const DETAIL_FALLBACK: &MonoFont<'static> = &PROFONT_9_POINT;

pub fn draw(model: &Model, frame: &mut Frame) {
    let Ok(()) = frame.clear(Rgb565::BLACK);
    header(model, frame);
    match &model.phase {
        Phase::Halted { error } => {
            phase("Halted", BAD, frame);
            halted(error, frame);
        }
        Phase::Running(readings) => {
            phase("Running", GOOD, frame);
            running(readings, frame);
        }
        Phase::Starting(step) => {
            phase("Starting", WAIT, frame);
            text(
                &step.to_string(),
                &PROFONT_12_POINT,
                MUTED,
                BODY + 24,
                frame,
            );
        }
    }
}

fn header(model: &Model, frame: &mut Frame) {
    let style = MonoTextStyle::new(&PROFONT_14_POINT, Rgb565::WHITE);
    let Ok(_) =
        Text::with_baseline("emlit", Point::new(MARGIN, MARGIN), style, Baseline::Top).draw(frame);
    let right = TextStyleBuilder::new()
        .alignment(Alignment::Right)
        .baseline(Baseline::Top)
        .build();
    let Ok(_) = Text::with_text_style(
        &model.network.to_string(),
        Point::new(RIGHT, MARGIN),
        MonoTextStyle::new(&PROFONT_14_POINT, ACCENT),
        right,
    )
    .draw(frame);
    let Ok(()) = Line::new(Point::new(0, 40), Point::new(WIDTH.cast_signed() - 1, 40))
        .into_styled(PrimitiveStyle::with_stroke(MUTED, 1))
        .draw(frame);
}

fn phase(name: &str, color: Rgb565, frame: &mut Frame) {
    text(name, &PROFONT_14_POINT, color, BODY, frame);
}

fn running(readings: &Readings, frame: &mut Frame) {
    text(
        "On-chain balance",
        &PROFONT_12_POINT,
        MUTED,
        BODY + 48,
        frame,
    );
    let total = readings.total.to_string();
    let font = fitting(&total, LINE, &BALANCE, BALANCE_FALLBACK);
    text(&total, font, Rgb565::WHITE, BODY + 70, frame);
    let below = BODY + 70 + font.character_size.height.cast_signed() + 8;
    details(readings)
        .iter()
        .zip((0..).map(|row| below + row * LINE_HEIGHT))
        .for_each(|(line, y)| {
            let font = fitting(line, LINE, &DETAIL, DETAIL_FALLBACK);
            text(line, font, MUTED, y, frame);
        });
}

/// The lines under the balance.
fn details(readings: &Readings) -> [String; 3] {
    [
        format!("spendable {}", readings.spendable),
        format!("peers {}", readings.peers),
        readings.synced.to_string(),
    ]
}

fn halted(error: &str, frame: &mut Frame) {
    wrap(error, columns(&PROFONT_12_POINT, LINE), ERROR_ROWS)
        .iter()
        .zip((0..).map(|row| ERROR_TOP + row * LINE_HEIGHT))
        .for_each(|(line, y)| text(line, &PROFONT_12_POINT, Rgb565::WHITE, y, frame));
}

/// One line of text at the left margin, its top at `y`.
fn text(line: &str, font: &MonoFont<'_>, color: Rgb565, y: i32, frame: &mut Frame) {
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
    use crate::amount::Sats;
    use crate::model::Synced;
    use crate::text::columns;

    #[test]
    fn every_detail_fits_at_the_largest_values() {
        let readings = Readings {
            peers: usize::MAX,
            spendable: Sats(u64::MAX),
            synced: Synced::Ago { minutes: u64::MAX },
            total: Sats(u64::MAX),
        };
        assert!(details(&readings).iter().all(|line| {
            line.chars().count() <= columns(fitting(line, LINE, &DETAIL, DETAIL_FALLBACK), LINE)
        }));
    }

    #[test]
    fn the_balance_fits_at_the_largest_value() {
        let total = Sats(u64::MAX).to_string();
        assert!(
            total.chars().count()
                <= columns(fitting(&total, LINE, &BALANCE, BALANCE_FALLBACK), LINE)
        );
    }
}
