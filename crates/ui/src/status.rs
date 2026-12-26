//! Spec 01, Screens: the status screen.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};

use crate::amount::PositiveSats;
use crate::boundary::Readings;
use crate::button::Button;
use crate::frame::{Frame, WIDTH};
use crate::layout::{BODY, BOTTOM, Body, LINE, LINE_HEIGHT, SUBTITLE, figure, text, title};
use crate::model::{Step, Synced};
use crate::spinner::Spinner;
use embedded_graphics::pixelcolor::Rgb565;

use crate::style::{BODY_FONT, GOOD, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::text::{columns, fitting, wrap};

/// Fonts for the lines under the balance, which fit a `u64` at the fallback.
const DETAIL: [&MonoFont<'static>; 1] = [BODY_FONT];
const DETAIL_FALLBACK: &MonoFont<'static> = SMALL_FONT;
/// Even `u64::MAX` sat wraps inside 3 rows of `BODY_FONT` without truncation.
const HELD_ROWS: usize = 3;
/// Where a tap on the running screen's menu icon lands.
const SETTINGS_AREA: Rectangle = Rectangle::new(Point::new(260, 48), Size::new_equal(48));

/// The running screen's button in its body at `point`, if any.
pub(crate) fn at(point: Point) -> Option<Button> {
    SETTINGS_AREA.contains(point).then_some(Button::Settings)
}

pub fn halted(error: &str, body: Body, frame: &mut Frame) {
    body.failure("Halted", error, frame);
}

pub fn running(readings: &Readings, age: Synced, frame: &mut Frame) {
    title("Running", GOOD, frame);
    menu(frame);
    figures(readings, age, frame);
}

pub fn starting(step: Step, spinner: Spinner, frame: &mut Frame) {
    title("Starting", WAIT, frame);
    text(&step.to_string(), BODY_FONT, MUTED, SUBTITLE, frame);
    spinner.draw(SPINNER, frame);
}

/// The starting screen's spinner, centred in the body.
pub(crate) const SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, i32::midpoint(BODY, BOTTOM));

fn menu(frame: &mut Frame) {
    let fill = PrimitiveStyle::with_fill(MUTED);
    for dy in [11, 16, 21] {
        let Ok(()) = Rectangle::new(
            SETTINGS_AREA.top_left + Point::new(30, dy),
            Size::new(18, 2),
        )
        .into_styled(fill)
        .draw(frame);
    }
}

/// The balance and the lines under it.
fn figures(readings: &Readings, age: Synced, frame: &mut Frame) {
    text("Balance", BODY_FONT, MUTED, BODY + 48, frame);
    let font = figure(&readings.spendable.to_string(), TEXT, BALANCE_TOP, frame);
    details(readings, age)
        .iter()
        .zip(detail_rows(font))
        .for_each(|((line, color), y)| {
            let font = fitting(line, LINE, &DETAIL, DETAIL_FALLBACK);
            text(line, font, *color, y, frame);
        });
}

const BALANCE_TOP: i32 = BODY + 70;

/// The rows of the lines under a balance drawn in `font`.
fn detail_rows(font: &MonoFont<'_>) -> impl Iterator<Item = i32> {
    let below = BALANCE_TOP + font.character_size.height.cast_signed() + 8;
    (0..).map(move |row| below + row * LINE_HEIGHT)
}

fn held_lines(held: PositiveSats) -> Vec<String> {
    wrap(
        &format!("{held} set aside. Still yours, but this wallet can't use it for now."),
        columns(BODY_FONT, LINE),
        HELD_ROWS,
    )
}

/// The lines under the balance, each with its colour.
fn details(readings: &Readings, age: Synced) -> Vec<(String, Rgb565)> {
    readings
        .pending
        .map(|pending| (format!("pending {pending}"), MUTED))
        .into_iter()
        .chain(
            readings
                .held
                .into_iter()
                .flat_map(|held| held_lines(held).into_iter().map(|line| (line, WAIT))),
        )
        .chain(
            readings
                .uncounted
                .then(|| ("some funds may be left out".to_owned(), WAIT)),
        )
        .chain([(format!("peers {}", readings.peers), MUTED)])
        .chain([(age.to_string(), if age.warns() { WAIT } else { MUTED })])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::Sats;
    use crate::layout::{MARGIN, RULE};
    use crate::model::{Model, Network, Phase, Time};
    use crate::spinner::{self, STEP};
    use crate::style::{FIGURE_FALLBACK, FIGURE_FONTS, HEADING_FONT};

    #[test]
    fn every_detail_fits_at_the_largest_values() {
        let readings = Readings {
            held: PositiveSats::new(Sats(u64::MAX)),
            peers: usize::MAX,
            pending: Some(Sats(u64::MAX)),
            spendable: Sats(u64::MAX),
            synced: None,
            uncounted: true,
        };
        let ages = [Synced::Ago { minutes: u64::MAX }, Synced::Never];
        assert!(ages.into_iter().all(|age| {
            details(&readings, age).iter().all(|(line, _)| {
                line.chars().count() <= columns(fitting(line, LINE, &DETAIL, DETAIL_FALLBACK), LINE)
            })
        }));
    }

    #[test]
    fn the_figures_end_above_the_receive_button() {
        let readings = Readings {
            held: PositiveSats::new(Sats(u64::MAX)),
            peers: 0,
            pending: Some(Sats(0)),
            spendable: Sats(0),
            synced: None,
            uncounted: true,
        };
        let lines = details(&readings, Synced::Never).len();
        assert_eq!(lines, 7);
        let fonts = FIGURE_FONTS.iter().copied().chain([FIGURE_FALLBACK]);
        assert!(fonts.into_iter().all(|font| {
            detail_rows(font).nth(lines - 1).is_some_and(|last| {
                last + DETAIL[0].character_size.height.cast_signed() <= crate::button::ABOVE
            })
        }));
    }

    #[test]
    fn the_settings_button_sits_between_the_rule_and_the_balance_beside_the_title() {
        let title_right = MARGIN + 7 * HEADING_FONT.character_size.width.cast_signed();
        assert_eq!(SETTINGS_AREA.size, Size::new_equal(48));
        const { assert!(SETTINGS_AREA.top_left.y > RULE) };
        assert!(SETTINGS_AREA.top_left.x > title_right);
        assert!(SETTINGS_AREA.bottom_right().is_some_and(|corner| {
            corner.x < WIDTH.cast_signed() - MARGIN && corner.y < BODY + 48
        }));
    }

    #[test]
    fn a_tap_opens_settings_exactly_inside_its_area() {
        let inside = [(260, 48), (284, 72), (307, 95)];
        let outside = [(259, 72), (308, 72), (284, 47), (284, 96)];
        assert!(
            inside
                .into_iter()
                .all(|(x, y)| at(Point::new(x, y)) == Some(Button::Settings))
        );
        assert!(
            outside
                .into_iter()
                .all(|(x, y)| at(Point::new(x, y)).is_none())
        );
    }

    #[test]
    fn a_spinner_step_redraws_only_its_square() {
        let drawn = |step| {
            let model = Model {
                network: Network::Mutinynet,
                tickets: crate::Ticket::default(),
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
    fn the_sync_line_is_a_warning_exactly_when_the_age_warns() {
        let readings = Readings {
            held: None,
            peers: 1,
            pending: Some(Sats(1)),
            spendable: Sats(0),
            synced: None,
            uncounted: false,
        };
        let colors = |age| {
            details(&readings, age)
                .into_iter()
                .map(|(_, color)| color)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            [
                Synced::Ago { minutes: 4 },
                Synced::Ago { minutes: 5 },
                Synced::Never
            ]
            .map(colors),
            [
                [MUTED, MUTED, MUTED],
                [MUTED, MUTED, WAIT],
                [MUTED, MUTED, WAIT]
            ]
            .map(Vec::from)
        );
    }

    #[test]
    fn the_pending_line_shows_exactly_when_pending_is_some() {
        let first = |pending| {
            let readings = Readings {
                held: None,
                peers: 1,
                pending,
                spendable: Sats(0),
                synced: None,
                uncounted: false,
            };
            details(&readings, Synced::Never).swap_remove(0).0
        };
        assert_eq!(
            [None, Some(Sats(0)), Some(Sats(40_000))].map(first),
            ["peers 1", "pending 0 sat", "pending 40,000 sat"]
        );
    }

    #[test]
    fn the_uncounted_line_shows_exactly_when_tender_sets_it() {
        let lines = |uncounted| {
            let readings = Readings {
                held: None,
                peers: 1,
                pending: Some(Sats(1)),
                spendable: Sats(0),
                synced: None,
                uncounted,
            };
            details(&readings, Synced::Never)
        };
        let text = |uncounted: bool| {
            lines(uncounted)
                .into_iter()
                .map(|(line, _)| line)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            [false, true].map(text),
            [
                vec!["pending 1 sat", "peers 1", "wallet not yet synced"],
                vec![
                    "pending 1 sat",
                    "some funds may be left out",
                    "peers 1",
                    "wallet not yet synced"
                ],
            ]
            .map(|lines| lines.into_iter().map(str::to_owned).collect::<Vec<_>>())
        );
        assert_eq!(lines(true).get(1).map(|(_, color)| *color), Some(WAIT));
    }

    #[test]
    fn the_held_notice_wraps_cleanly_at_typical_and_largest_values() {
        let typical = PositiveSats::new(Sats(12_000)).unwrap();
        assert_eq!(
            held_lines(typical),
            [
                "12,000 sat set aside. Still yours,",
                "but this wallet can't use it for now.",
            ]
        );
        let largest = PositiveSats::new(Sats(u64::MAX)).unwrap();
        assert_eq!(
            held_lines(largest),
            [
                "18,446,744,073,709,551,615 sat set",
                "aside. Still yours, but this wallet",
                "can't use it for now.",
            ]
        );
    }

    #[test]
    fn the_held_notice_never_suppresses_the_uncounted_warning() {
        let held = PositiveSats::new(Sats(12_000));
        let lines = |held, uncounted| {
            let readings = Readings {
                held,
                peers: 1,
                pending: None,
                spendable: Sats(0),
                synced: None,
                uncounted,
            };
            details(&readings, Synced::Never)
        };
        assert_eq!(
            lines(held, true),
            vec![
                ("12,000 sat set aside. Still yours,".to_owned(), WAIT),
                ("but this wallet can't use it for now.".to_owned(), WAIT),
                ("some funds may be left out".to_owned(), WAIT),
                ("peers 1".to_owned(), MUTED),
                ("wallet not yet synced".to_owned(), WAIT),
            ]
        );
        assert_eq!(
            lines(held, false),
            vec![
                ("12,000 sat set aside. Still yours,".to_owned(), WAIT),
                ("but this wallet can't use it for now.".to_owned(), WAIT),
                ("peers 1".to_owned(), MUTED),
                ("wallet not yet synced".to_owned(), WAIT),
            ]
        );
    }

    #[test]
    fn the_pending_amount_changes_no_pixel_of_the_figure() {
        let drawn = |pending| {
            let readings = Readings {
                held: None,
                peers: 1,
                pending,
                spendable: Sats(0),
                synced: None,
                uncounted: false,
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
