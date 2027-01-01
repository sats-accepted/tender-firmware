//! Spec 01, Screens: the status screen.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};

use crate::amount::PositiveSats;
use crate::boundary::{Pending, Readings};
use crate::button::Button;
use crate::frame::{Frame, WIDTH};
use crate::layout::{BODY, BOTTOM, Body, LINE, LINE_HEIGHT, SUBTITLE, figure, text, title};
use crate::mode::{BalanceDisplay, DeviceMode, Preferences};
use crate::model::{Step, Synced};
use crate::spinner::Spinner;
use embedded_graphics::pixelcolor::Rgb565;

use crate::style::{BAD, BODY_FONT, GOOD, MUTED, SMALL_FONT, TEXT, WAIT};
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

/// Whether a shop till can take a payment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Readiness {
    Connecting,
    Offline,
    Ready,
}

impl Readiness {
    fn of(readings: &Readings, age: Synced) -> Self {
        match readings.peers {
            0 if readings.offline => Self::Offline,
            0 => Self::Connecting,
            _ if age.warns() => Self::Connecting,
            _ => Self::Ready,
        }
    }

    const fn heading(self) -> (&'static str, Rgb565) {
        match self {
            Self::Connecting => ("Connecting...", WAIT),
            Self::Offline => ("Offline", BAD),
            Self::Ready => ("Ready", GOOD),
        }
    }
}

/// What the status screen shows: a personal wallet's has no balance to hide.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum View {
    Till(BalanceDisplay),
    Wallet,
}

impl From<Preferences> for View {
    fn from(preferences: Preferences) -> Self {
        match preferences.mode {
            DeviceMode::Merchant => Self::Till(preferences.balance),
            DeviceMode::Personal => Self::Wallet,
        }
    }
}

#[inline(never)]
pub fn running(readings: &Readings, age: Synced, preferences: Preferences, frame: &mut Frame) {
    let view = View::from(preferences);
    let (heading, color) = match view {
        View::Till(_) => Readiness::of(readings, age).heading(),
        View::Wallet => ("Running", GOOD),
    };
    title(heading, color, frame);
    menu(frame);
    figures(readings, age, view, frame);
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
fn figures(readings: &Readings, age: Synced, view: View, frame: &mut Frame) {
    let font = match view {
        View::Till(BalanceDisplay::Hidden) => {
            text("Balance hidden", BODY_FONT, MUTED, BODY + 48, frame);
            BODY_FONT
        }
        View::Till(BalanceDisplay::Shown) | View::Wallet => {
            text("Balance", BODY_FONT, MUTED, BODY + 48, frame);
            figure(&readings.spendable.to_string(), TEXT, BALANCE_TOP, frame)
        }
    };
    details(readings, age, view)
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

fn routing_paused_lines(can_receive: bool) -> &'static [&'static str] {
    if can_receive {
        &[
            "You can still receive payments.",
            "Sending may fail - contact support",
        ]
    } else {
        &["Sending may fail - contact support"]
    }
}

/// The lines under the balance, each with its colour.
fn details(readings: &Readings, age: Synced, view: View) -> Vec<(String, Rgb565)> {
    let hidden = view == View::Till(BalanceDisplay::Hidden);
    let Pending {
        closing,
        incoming,
        sending,
    } = readings.pending;
    let link = (view == View::Wallet).then(|| {
        [
            (format!("peers {}", readings.peers), MUTED),
            (age.to_string(), if age.warns() { WAIT } else { MUTED }),
        ]
    });
    [
        ("incoming", incoming),
        ("sending", sending),
        ("closing", closing),
    ]
    .into_iter()
    .filter(|_| !hidden)
    .filter_map(|(name, sats)| sats.map(|sats| (format!("{name} {sats}"), MUTED)))
    .chain(readings.held.into_iter().flat_map(|held| {
        let lines = if hidden {
            vec!["Some funds set aside.".to_owned()]
        } else {
            held_lines(held)
        };
        lines.into_iter().map(|line| (line, WAIT))
    }))
    .chain(
        readings
            .uncounted
            .then(|| ("some funds may be left out".to_owned(), WAIT)),
    )
    .chain(
        readings
            .routing_paused
            .then(|| routing_paused_lines(Readiness::of(readings, age) == Readiness::Ready))
            .into_iter()
            .flatten()
            .map(|&line| (line.to_owned(), WAIT)),
    )
    .chain(link.into_iter().flatten())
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

    fn incoming(sats: Option<u64>) -> Pending {
        Pending {
            closing: None,
            incoming: sats.map(Sats),
            sending: None,
        }
    }

    fn every_line(sats: u64) -> Pending {
        Pending {
            closing: Some(Sats(sats)),
            incoming: Some(Sats(sats)),
            sending: Some(Sats(sats)),
        }
    }

    #[test]
    fn every_detail_fits_at_the_largest_values() {
        let readings = Readings {
            held: PositiveSats::new(Sats(u64::MAX)),
            offline: false,
            peers: usize::MAX,
            pending: every_line(u64::MAX),
            routing_paused: true,
            spendable: Sats(u64::MAX),
            synced: None,
            uncounted: true,
        };
        let ages = [
            Synced::Ago {
                minutes: u64::MAX,
                stale: true,
            },
            Synced::Never,
        ];
        assert!(ages.into_iter().all(|age| {
            details(&readings, age, View::Wallet)
                .iter()
                .all(|(line, _)| {
                    line.chars().count()
                        <= columns(fitting(line, LINE, &DETAIL, DETAIL_FALLBACK), LINE)
                })
        }));
    }

    #[test]
    fn the_figures_end_above_the_receive_button() {
        let readings = Readings {
            held: PositiveSats::new(Sats(u64::MAX)),
            offline: false,
            peers: 1,
            pending: every_line(0),
            routing_paused: true,
            spendable: Sats(0),
            synced: None,
            uncounted: true,
        };
        let lines = details(
            &readings,
            Synced::Ago {
                minutes: 1,
                stale: false,
            },
            View::Wallet,
        )
        .len();
        assert_eq!(lines, 11);
        let fonts = FIGURE_FONTS.iter().copied().chain([FIGURE_FALLBACK]);
        assert!(fonts.into_iter().all(|font| {
            detail_rows(font).nth(lines - 1).is_some_and(|last| {
                last + DETAIL[0].character_size.height.cast_signed() <= crate::button::ABOVE
            })
        }));
    }

    #[test]
    fn the_settings_button_sits_between_the_rule_and_the_balance_beside_the_title() {
        let title_right = MARGIN + 13 * HEADING_FONT.character_size.width.cast_signed();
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
                backup_needed: false,
                battery: None,
                preferences: crate::mode::Preferences::default(),
                rates: std::sync::Arc::default(),
                network: Some(Network::Mutinynet),
                time_zone: crate::time_zone::TzOffset::default(),
                tickets: crate::Ticket::default(),
                session: Box::default(),
                sweep_configured: false,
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
            offline: false,
            peers: 1,
            pending: incoming(Some(1)),
            routing_paused: false,
            spendable: Sats(0),
            synced: None,
            uncounted: false,
        };
        let colors = |age| {
            details(&readings, age, View::Wallet)
                .into_iter()
                .map(|(_, color)| color)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            [
                Synced::Ago {
                    minutes: 5,
                    stale: false,
                },
                Synced::Ago {
                    minutes: 5,
                    stale: true,
                },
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
    fn each_pending_line_shows_exactly_when_its_amount_is_some() {
        let shown = |pending| {
            let readings = Readings {
                held: None,
                offline: false,
                peers: 1,
                pending,
                routing_paused: false,
                spendable: Sats(0),
                synced: None,
                uncounted: false,
            };
            details(&readings, Synced::Never, View::Wallet)
                .into_iter()
                .take_while(|(line, _)| !line.starts_with("peers"))
                .map(|(line, color)| (line, color == MUTED))
                .collect::<Vec<_>>()
        };
        let all = Pending {
            closing: Some(Sats(3)),
            incoming: Some(Sats(1)),
            sending: Some(Sats(40_000)),
        };
        let cases = [
            incoming(None),
            incoming(Some(0)),
            Pending {
                closing: Some(Sats(3)),
                ..incoming(None)
            },
            Pending {
                sending: Some(Sats(2)),
                ..incoming(None)
            },
            all,
        ];
        let lines = |lines: &[&str]| {
            lines
                .iter()
                .map(|line| ((*line).to_owned(), true))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            cases.map(shown),
            [
                lines(&[]),
                lines(&["incoming 0 sat"]),
                lines(&["closing 3 sat"]),
                lines(&["sending 2 sat"]),
                lines(&["incoming 1 sat", "sending 40,000 sat", "closing 3 sat"]),
            ]
        );
    }

    #[test]
    fn the_uncounted_line_shows_exactly_when_tender_sets_it() {
        let lines = |uncounted| {
            let readings = Readings {
                held: None,
                offline: false,
                peers: 1,
                pending: incoming(Some(1)),
                routing_paused: false,
                spendable: Sats(0),
                synced: None,
                uncounted,
            };
            details(&readings, Synced::Never, View::Wallet)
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
                vec!["incoming 1 sat", "peers 1", "wallet not yet synced"],
                vec![
                    "incoming 1 sat",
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
                offline: false,
                peers: 1,
                pending: incoming(None),
                routing_paused: false,
                spendable: Sats(0),
                synced: None,
                uncounted,
            };
            details(&readings, Synced::Never, View::Wallet)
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
                offline: false,
                peers: 1,
                pending,
                routing_paused: false,
                spendable: Sats(0),
                synced: None,
                uncounted: false,
            };
            let mut frame = Frame::new();
            running(&readings, Synced::Never, Preferences::default(), &mut frame);
            frame
        };
        let first_detail = detail_rows(FIGURE_FONTS[0]).next();
        assert!(
            drawn(incoming(Some(40_000)))
                .changed(&drawn(incoming(None)))
                .is_some_and(|region| Some(i32::from(region.top())) >= first_detail)
        );
    }

    const TILL_SHOWN: View = View::Till(BalanceDisplay::Shown);
    const TILL_HIDDEN: View = View::Till(BalanceDisplay::Hidden);

    fn link(peers: usize, offline: bool) -> Readings {
        Readings {
            held: None,
            offline,
            peers,
            pending: incoming(Some(1)),
            routing_paused: false,
            spendable: Sats(0),
            synced: None,
            uncounted: false,
        }
    }

    #[test]
    fn routing_paused_warns_without_dropping_readiness() {
        let paused = Readings {
            routing_paused: true,
            ..link(1, false)
        };
        let fresh = Synced::Ago {
            minutes: 1,
            stale: false,
        };
        assert_eq!(Readiness::of(&paused, fresh), Readiness::Ready);
        let expected: Vec<_> = routing_paused_lines(true)
            .iter()
            .map(|&line| (line.to_owned(), WAIT))
            .collect();
        for &line in routing_paused_lines(true) {
            assert!(
                line.len() <= columns(BODY_FONT, LINE),
                "line exceeds BODY_FONT width: {line:?}"
            );
        }
        assert_eq!(
            routing_paused_lines(true),
            [
                "You can still receive payments.",
                "Sending may fail - contact support",
            ]
        );
        for view in [View::Wallet, TILL_SHOWN, TILL_HIDDEN] {
            let shown = details(&paused, fresh, view);
            for line in &expected {
                assert!(shown.contains(line), "{view:?}: {shown:?}");
            }
        }
    }

    #[test]
    fn routing_paused_omits_receive_reassurance_unless_ready() {
        let send_only = ("Sending may fail - contact support".to_owned(), WAIT);
        let receive = ("You can still receive payments.".to_owned(), WAIT);
        let cases = [
            (
                link(0, true),
                Synced::Ago {
                    minutes: 1,
                    stale: false,
                },
            ),
            (
                link(0, false),
                Synced::Ago {
                    minutes: 1,
                    stale: false,
                },
            ),
            (
                link(1, false),
                Synced::Ago {
                    minutes: 5,
                    stale: true,
                },
            ),
            (link(1, false), Synced::Never),
        ];
        for (base, age) in cases {
            let paused = Readings {
                routing_paused: true,
                ..base
            };
            assert_ne!(Readiness::of(&paused, age), Readiness::Ready);
            for view in [View::Wallet, TILL_SHOWN, TILL_HIDDEN] {
                let shown = details(&paused, age, view);
                assert!(shown.contains(&send_only), "{view:?} {age:?}: {shown:?}");
                assert!(!shown.contains(&receive), "{view:?} {age:?}: {shown:?}");
            }
        }
    }

    #[test]
    fn a_till_is_ready_only_with_a_peer_and_a_fresh_sync() {
        let fresh = Synced::Ago {
            minutes: 5,
            stale: false,
        };
        let stale = Synced::Ago {
            minutes: 5,
            stale: true,
        };
        let cases = [
            (1, false, fresh, Readiness::Ready),
            (1, false, stale, Readiness::Connecting),
            (1, false, Synced::Never, Readiness::Connecting),
            (0, false, fresh, Readiness::Connecting),
            (0, false, stale, Readiness::Connecting),
            (0, true, fresh, Readiness::Offline),
            (0, true, Synced::Never, Readiness::Offline),
        ];
        for (peers, offline, age, expected) in cases {
            assert_eq!(
                Readiness::of(&link(peers, offline), age),
                expected,
                "{peers} {offline} {age:?}"
            );
        }
    }

    #[test]
    fn a_till_shows_no_link_lines_and_hides_every_amount_when_asked_to() {
        let readings = Readings {
            held: PositiveSats::new(Sats(12_000)),
            pending: every_line(7),
            uncounted: true,
            ..link(0, true)
        };
        let lines = |view| {
            details(&readings, Synced::Never, view)
                .into_iter()
                .map(|(line, _)| line)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines(TILL_SHOWN),
            [
                "incoming 7 sat",
                "sending 7 sat",
                "closing 7 sat",
                "12,000 sat set aside. Still yours,",
                "but this wallet can't use it for now.",
                "some funds may be left out",
            ]
        );
        assert_eq!(
            lines(TILL_HIDDEN),
            ["Some funds set aside.", "some funds may be left out"]
        );
        assert!(
            details(&readings, Synced::Never, TILL_HIDDEN)
                .into_iter()
                .all(|(_, color)| color == WAIT)
        );
    }

    #[test]
    fn a_personal_wallet_ignores_a_hidden_balance() {
        let preferences = |balance| Preferences {
            balance,
            ..Preferences::default()
        };
        let drawn = |balance| {
            let mut frame = Frame::new();
            running(
                &link(1, false),
                Synced::Never,
                preferences(balance),
                &mut frame,
            );
            frame
        };
        assert!(
            drawn(BalanceDisplay::Hidden)
                .changed(&drawn(BalanceDisplay::Shown))
                .is_none()
        );
    }
}
