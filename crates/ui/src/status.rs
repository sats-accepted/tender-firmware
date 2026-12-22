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
pub(crate) const SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, i32::midpoint(BODY, BOTTOM));

/// The balance and the lines under it.
fn figures(readings: &Readings, age: Synced, frame: &mut Frame) {
    text("Balance", BODY_FONT, MUTED, BODY + 48, frame);
    let font = figure(&readings.spendable.to_string(), TEXT, BALANCE_TOP, frame);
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
fn details(readings: &Readings, age: Synced) -> Vec<String> {
    readings
        .pending
        .map(|pending| format!("pending {pending}"))
        .into_iter()
        .chain([format!("peers {}", readings.peers), age.to_string()])
        .collect()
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
            pending: Some(Sats(u64::MAX)),
            spendable: Sats(u64::MAX),
            synced: None,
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
            pending: Some(Sats(0)),
            spendable: Sats(0),
            synced: None,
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
        let corner = |x: u16, y: u16| Point::new(x.into(), y.into());
        assert!((1..8).all(|step| {
            drawn(step).changed(&first).is_some_and(|region| {
                square.contains(corner(region.left(), region.top()))
                    && square.contains(corner(region.right(), region.bottom()))
            })
        }));
    }

    #[test]
    fn the_balance_fits_at_the_largest_value() {
        let balance = Sats(u64::MAX).to_string();
        assert!(
            balance.chars().count()
                <= columns(
                    fitting(&balance, LINE, &FIGURE_FONTS, FIGURE_FALLBACK),
                    LINE
                )
        );
    }

    #[test]
    fn the_pending_line_shows_exactly_when_pending_is_some() {
        let first = |pending| {
            let readings = Readings {
                peers: 1,
                pending,
                spendable: Sats(0),
                synced: None,
            };
            details(&readings, Synced::Never).swap_remove(0)
        };
        assert_eq!(
            [None, Some(Sats(0)), Some(Sats(40_000))].map(first),
            ["peers 1", "pending 0 sat", "pending 40,000 sat"]
        );
    }

    #[test]
    fn the_pending_amount_changes_no_pixel_of_the_figure() {
        let drawn = |pending| {
            let readings = Readings {
                peers: 1,
                pending,
                spendable: Sats(0),
                synced: None,
            };
            let mut frame = Frame::new();
            running(&readings, Synced::Never, &mut frame);
            frame
        };
        let first_detail = detail_rows(FIGURE_FONTS[0]).next();
        assert!(
            drawn(Some(Sats(40_000)))
                .changed(&drawn(None))
                .is_some_and(|region| Some(i32::from(region.top())) >= first_detail)
        );
    }
}
