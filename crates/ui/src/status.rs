//! Spec 01, Screens: the status screen.

use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::prelude::Point;

use crate::boundary::Readings;
use crate::frame::{Frame, WIDTH};
use crate::layout::{BODY, BOTTOM, Body, LINE, LINE_HEIGHT, SUBTITLE, figure, text, title};
use crate::model::{Step, Synced};
use crate::spinner::Spinner;
use crate::style::{BODY_FONT, GOOD, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::text::fitting;

/// Fonts for the lines under the balance, which fit a `u64` at the fallback.
const DETAIL: [&MonoFont<'static>; 1] = [BODY_FONT];
const DETAIL_FALLBACK: &MonoFont<'static> = SMALL_FONT;

pub fn halted(error: &str, body: Body, frame: &mut Frame) {
    body.failure("Halted", error, frame);
}

pub fn running(readings: &Readings, age: Synced, frame: &mut Frame) {
    title("Running", GOOD, frame);
    figures(readings, age, frame);
}

pub fn starting(step: Step, spinner: Spinner, frame: &mut Frame) {
    title("Starting", WAIT, frame);
    text(&step.to_string(), BODY_FONT, MUTED, SUBTITLE, frame);
    spinner.draw(SPINNER, frame);
}

/// The starting screen's spinner, centred in the body.
const SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, i32::midpoint(BODY, BOTTOM));

/// The balance and the lines under it.
fn figures(readings: &Readings, age: Synced, frame: &mut Frame) {
    text("On-chain balance", BODY_FONT, MUTED, BODY + 48, frame);
    let font = figure(&readings.total.to_string(), TEXT, BALANCE_TOP, frame);
    details(readings, age)
        .iter()
        .zip(detail_rows(font))
        .for_each(|(line, y)| {
            let font = fitting(line, LINE, &DETAIL, DETAIL_FALLBACK);
            text(line, font, MUTED, y, frame);
        });
}

const BALANCE_TOP: i32 = BODY + 70;

/// The rows of the lines under a balance drawn in `font`.
fn detail_rows(font: &MonoFont<'_>) -> impl Iterator<Item = i32> {
    let below = BALANCE_TOP + font.character_size.height.cast_signed() + 8;
    (0..).map(move |row| below + row * LINE_HEIGHT)
}

/// The lines under the balance.
fn details(readings: &Readings, age: Synced) -> [String; 3] {
    [
        format!("spendable {}", readings.spendable),
        format!("peers {}", readings.peers),
        age.to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::Sats;
    use crate::model::{Model, Network, Phase, Time};
    use crate::spinner::{self, STEP};
    use crate::style::{FIGURE_FALLBACK, FIGURE_FONTS};
    use crate::text::columns;

    #[test]
    fn every_detail_fits_at_the_largest_values() {
        let readings = Readings {
            peers: usize::MAX,
            spendable: Sats(u64::MAX),
            synced: None,
            total: Sats(u64::MAX),
        };
        let oldest = Synced::Ago { minutes: u64::MAX };
        assert!(details(&readings, oldest).iter().all(|line| {
            line.chars().count() <= columns(fitting(line, LINE, &DETAIL, DETAIL_FALLBACK), LINE)
        }));
    }

    #[test]
    fn the_figures_end_above_the_receive_button() {
        let readings = Readings {
            peers: 0,
            spendable: Sats(0),
            synced: None,
            total: Sats(0),
        };
        let lines = details(&readings, Synced::Never).len();
        let fonts = FIGURE_FONTS.iter().copied().chain([FIGURE_FALLBACK]);
        assert!(fonts.into_iter().all(|font| {
            detail_rows(font).nth(lines - 1).is_some_and(|last| {
                last + DETAIL[0].character_size.height.cast_signed() <= crate::button::ABOVE
            })
        }));
    }

    #[test]
    fn a_spinner_step_redraws_only_its_square() {
        let drawn = |step| {
            let model = Model {
                network: Network::Mutinynet,
                phase: Phase::Starting {
                    spinner: Spinner::at(Time(STEP * step)),
                    step: Step::Wifi,
                },
            };
            let mut frame = Frame::new();
            crate::draw(&model, &mut frame);
            frame
        };
        let first = drawn(0);
        let square = spinner::area(SPINNER);
        assert!((1..8).all(|step| {
            let next = drawn(step);
            let mut changed = (0..)
                .zip(first.pixels().iter().zip(next.pixels()))
                .filter(|(_, (was, is))| was != is)
                .map(|(at, _)| Point::new(at % WIDTH.cast_signed(), at / WIDTH.cast_signed()))
                .peekable();
            changed.peek().is_some() && changed.all(|at| square.contains(at))
        }));
    }

    #[test]
    fn the_balance_fits_at_the_largest_value() {
        let total = Sats(u64::MAX).to_string();
        assert!(
            total.chars().count()
                <= columns(fitting(&total, LINE, &FIGURE_FONTS, FIGURE_FALLBACK), LINE)
        );
    }
}
