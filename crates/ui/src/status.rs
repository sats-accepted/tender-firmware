//! Spec 01, Screens: the status screen.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};

use crate::amount::PositiveSats;
use crate::boundary::{ClosingHold, Pending, Readings};
use crate::button::{self, Button};
use crate::diagnostic;
use crate::frame::{Frame, WIDTH};
use crate::layout::{
    BODY, BOTTOM, Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, SUBTITLE_SUPPORT, figure, text, title,
};
use crate::mode::{BalanceDisplay, DeviceMode, Preferences};
use crate::model::{Step, Synced};
use crate::receive;
use crate::spinner::Spinner;
use crate::target::Target;
use embedded_graphics::pixelcolor::Rgb565;

use crate::style::{
    BAD, BODY_FONT, FIGURE_FALLBACK, FIGURE_FONTS, GOOD, MUTED, SMALL_FONT, TEXT, WAIT,
};
use crate::text::{columns, fitting, wrap};

/// Fonts for the lines under the balance, which fit a `u64` at the fallback.
const DETAIL: [&MonoFont<'static>; 1] = [BODY_FONT];
const DETAIL_FALLBACK: &MonoFont<'static> = SMALL_FONT;
/// Even `u64::MAX` sat wraps inside 3 rows of `BODY_FONT` without truncation.
const HELD_ROWS: usize = 3;
/// Minimum vertical hit-strip height for the tappable degraded-routing Support row.
const ROUTING_SUPPORT_MIN_HEIGHT: i32 = 40;
/// Where a tap on the running screen's menu icon lands.
const SETTINGS_AREA: Rectangle = Rectangle::new(Point::new(260, 48), Size::new_equal(48));

/// The running screen's target in its body at `point`, if any.
pub(crate) fn at(
    readings: &Readings,
    age: Synced,
    preferences: Preferences,
    has_support: bool,
    point: Point,
) -> Option<Target> {
    if SETTINGS_AREA.contains(point) {
        return Some(Target::Button(Button::Settings));
    }
    routing_support_area(readings, age, preferences, has_support)
        .filter(|area| area.contains(point))
        .map(|_| Target::RoutingSupport)
}

pub fn halted(error: &str, support: bool, body: Body, frame: &mut Frame) {
    let top = if support {
        diagnostic::draw_support_pill(frame);
        SUBTITLE_SUPPORT
    } else {
        SUBTITLE
    };
    body.failure_at("Halted", error, top, frame);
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
pub fn running(
    readings: &Readings,
    age: Synced,
    preferences: Preferences,
    has_support: bool,
    frame: &mut Frame,
) {
    let view = View::from(preferences);
    let (heading, color) = match view {
        View::Till(_) => Readiness::of(readings, age).heading(),
        View::Wallet => ("Running", GOOD),
    };
    title(heading, color, frame);
    menu(frame);
    figures(readings, age, view, has_support, frame);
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
fn figures(readings: &Readings, age: Synced, view: View, has_support: bool, frame: &mut Frame) {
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
    details(readings, age, view, has_support)
        .iter()
        .zip(detail_rows(font))
        .for_each(|(row, y)| {
            let font = fitting(&row.text, LINE, &DETAIL, DETAIL_FALLBACK);
            text(&row.text, font, row.color, y, frame);
            if row.support_mark {
                let advance = BODY_FONT.character_size.width + BODY_FONT.character_spacing;
                let chars = u32::try_from(row.text.chars().count()).unwrap_or(u32::MAX);
                let text_w = chars
                    .saturating_mul(advance)
                    .saturating_sub(BODY_FONT.character_spacing);
                let mark_x = MARGIN + text_w.saturating_add(receive::MARK_GAP).cast_signed();
                receive::mark(Point::new(mark_x, y - 1), frame);
            }
        });
}

/// The hit strip covering the degraded-routing warning rows when Support is configured, clamped
/// inside `[BALANCE_TOP, button::ABOVE]` with at least `ROUTING_SUPPORT_MIN_HEIGHT` px height.
pub(crate) fn routing_support_area(
    readings: &Readings,
    age: Synced,
    preferences: Preferences,
    has_support: bool,
) -> Option<Rectangle> {
    if !readings.routing_paused || !has_support {
        return None;
    }
    let view = View::from(preferences);
    let font = match view {
        View::Till(BalanceDisplay::Hidden) => BODY_FONT,
        View::Till(BalanceDisplay::Shown) | View::Wallet => fitting(
            &readings.spendable.to_string(),
            LINE,
            &FIGURE_FONTS,
            FIGURE_FALLBACK,
        ),
    };
    let rows = details(readings, age, view, true);
    let mut first_y = None;
    let mut last_y = None;
    for (row, y) in rows.iter().zip(detail_rows(font)) {
        if row.routing_paused {
            first_y.get_or_insert(y);
            last_y = Some(y);
        }
    }
    let (top, last) = (first_y?, last_y?);
    let bottom = last + BODY_FONT.character_size.height.cast_signed();
    let span = bottom - top;
    let (rect_top, rect_bottom) = if span >= ROUTING_SUPPORT_MIN_HEIGHT {
        (top.max(BALANCE_TOP), bottom.min(button::ABOVE))
    } else {
        let pad = (ROUTING_SUPPORT_MIN_HEIGHT - span + 1) / 2;
        let top = (top - pad).max(BALANCE_TOP);
        let bottom = (top + ROUTING_SUPPORT_MIN_HEIGHT).min(button::ABOVE);
        let top = (bottom - ROUTING_SUPPORT_MIN_HEIGHT).max(BALANCE_TOP);
        (top, bottom)
    };
    let height = u32::try_from(rect_bottom - rect_top).ok()?;
    (height > 0).then(|| Rectangle::new(Point::new(0, rect_top), Size::new(WIDTH, height)))
}

const BALANCE_TOP: i32 = BODY + 70;

/// The rows of the lines under a balance drawn in `font`.
fn detail_rows(font: &MonoFont<'_>) -> impl Iterator<Item = i32> {
    let below = BALANCE_TOP + font.character_size.height.cast_signed() + 8;
    (0..).map(move |row| below + row * LINE_HEIGHT)
}

const fn closing_hold_lines(hold: ClosingHold, hidden: bool) -> &'static [&'static str] {
    match (hold, hidden) {
        (ClosingHold::HighFees, false) => &[
            "Still yours. Moves automatically when",
            "network fees fall.",
        ],
        (ClosingHold::HighFees, true) => &["Still yours. Waiting for lower fees."],
        (ClosingHold::TooSmall, false) => &[
            "Still yours, too small to move now.",
            "Moves if network fees fall enough.",
        ],
        (ClosingHold::TooSmall, true) => &["Still yours. Too small to move now."],
    }
}

fn held_lines(held: PositiveSats) -> Vec<String> {
    wrap(
        &format!("{held} set aside. Still yours, but this wallet can't use it for now."),
        columns(BODY_FONT, LINE),
        HELD_ROWS,
    )
}

fn routing_paused_lines(can_receive: bool, has_support: bool) -> &'static [(&'static str, bool)] {
    let action = if has_support {
        ("Sending may fail - Support", true)
    } else {
        ("Sending may fail - contact support", false)
    };
    match (can_receive, action.1) {
        (true, true) => &[
            ("You can still receive payments.", false),
            ("Sending may fail - Support", true),
        ],
        (true, false) => &[
            ("You can still receive payments.", false),
            ("Sending may fail - contact support", false),
        ],
        (false, true) => &[("Sending may fail - Support", true)],
        (false, false) => &[("Sending may fail - contact support", false)],
    }
}

struct DetailRow {
    color: Rgb565,
    routing_paused: bool,
    support_mark: bool,
    text: String,
}

/// The lines under the balance, each with its colour and optional Support mark.
fn details(readings: &Readings, age: Synced, view: View, has_support: bool) -> Vec<DetailRow> {
    let hidden = view == View::Till(BalanceDisplay::Hidden);
    let Pending {
        closing,
        incoming,
        sending,
    } = readings.pending;
    let link = (view == View::Wallet).then(|| {
        [
            DetailRow {
                color: MUTED,
                routing_paused: false,
                support_mark: false,
                text: format!("peers {}", readings.peers),
            },
            DetailRow {
                color: if age.warns() { WAIT } else { MUTED },
                routing_paused: false,
                support_mark: false,
                text: age.to_string(),
            },
        ]
    });
    [
        ("incoming", incoming),
        ("sending", sending),
        ("closing", closing.map(|closing| closing.amount)),
    ]
    .into_iter()
    .filter(|_| !hidden)
    .filter_map(|(name, sats)| {
        sats.map(|sats| DetailRow {
            color: MUTED,
            routing_paused: false,
            support_mark: false,
            text: format!("{name} {sats}"),
        })
    })
    .chain(
        closing
            .and_then(|closing| closing.held)
            .into_iter()
            .flat_map(|hold| closing_hold_lines(hold, hidden))
            .map(|&line| DetailRow {
                color: WAIT,
                routing_paused: false,
                support_mark: false,
                text: line.to_owned(),
            }),
    )
    .chain(readings.held.into_iter().flat_map(|held| {
        let lines = if hidden {
            vec!["Some funds set aside.".to_owned()]
        } else {
            held_lines(held)
        };
        lines.into_iter().map(|text| DetailRow {
            color: WAIT,
            routing_paused: false,
            support_mark: false,
            text,
        })
    }))
    .chain(readings.uncounted.then(|| DetailRow {
        color: WAIT,
        routing_paused: false,
        support_mark: false,
        text: "some funds may be left out".to_owned(),
    }))
    .chain(
        readings
            .routing_paused
            .then(|| {
                routing_paused_lines(
                    Readiness::of(readings, age) == Readiness::Ready,
                    has_support,
                )
            })
            .into_iter()
            .flatten()
            .map(|&(line, support_mark)| DetailRow {
                color: WAIT,
                routing_paused: true,
                support_mark,
                text: line.to_owned(),
            }),
    )
    .chain(link.into_iter().flatten())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::Sats;
    use crate::boundary::PendingClosing;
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
            closing: Some(PendingClosing {
                amount: Sats(sats),
                held: None,
            }),
            incoming: Some(Sats(sats)),
            sending: Some(Sats(sats)),
        }
    }

    fn every_line_held(sats: u64, hold: ClosingHold) -> Pending {
        Pending {
            closing: Some(PendingClosing {
                amount: Sats(sats),
                held: Some(hold),
            }),
            incoming: Some(Sats(sats)),
            sending: Some(Sats(sats)),
        }
    }

    #[test]
    fn every_detail_fits_at_the_largest_values() {
        for hold in [
            None,
            Some(ClosingHold::HighFees),
            Some(ClosingHold::TooSmall),
        ] {
            let readings = Readings {
                held: PositiveSats::new(Sats(u64::MAX)),
                offline: false,
                peers: usize::MAX,
                pending: match hold {
                    None => every_line(u64::MAX),
                    Some(hold) => every_line_held(u64::MAX, hold),
                },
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
                details(&readings, age, View::Wallet, false)
                    .iter()
                    .all(|row| {
                        row.text.chars().count()
                            <= columns(fitting(&row.text, LINE, &DETAIL, DETAIL_FALLBACK), LINE)
                    })
            }));
        }
    }

    #[test]
    fn the_figures_end_above_the_receive_button() {
        let readings = Readings {
            held: PositiveSats::new(Sats(u64::MAX)),
            offline: false,
            peers: 1,
            pending: every_line_held(0, ClosingHold::HighFees),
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
            false,
        )
        .len();
        assert_eq!(lines, 13);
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
        let readings = link(1, false);
        let inside = [(260, 48), (284, 72), (307, 95)];
        let outside = [(259, 72), (308, 72), (284, 47), (284, 96)];
        assert!(inside.into_iter().all(|(x, y)| {
            at(
                &readings,
                Synced::Never,
                Preferences::default(),
                false,
                Point::new(x, y),
            ) == Some(Target::Button(Button::Settings))
        }));
        assert!(outside.into_iter().all(|(x, y)| {
            at(
                &readings,
                Synced::Never,
                Preferences::default(),
                false,
                Point::new(x, y),
            )
            .is_none()
        }));
    }

    #[test]
    fn routing_support_strip_is_bounded_and_present_only_with_support_email() {
        let paused = Readings {
            routing_paused: true,
            ..link(1, false)
        };
        let fresh = Synced::Ago {
            minutes: 1,
            stale: false,
        };
        assert_eq!(
            routing_support_area(&paused, fresh, Preferences::default(), false),
            None
        );
        assert_eq!(
            routing_support_area(&link(1, false), fresh, Preferences::default(), true),
            None
        );
        for prefs in [
            Preferences::default(),
            Preferences {
                mode: DeviceMode::Merchant,
                balance: BalanceDisplay::Shown,
                ..Preferences::default()
            },
            Preferences {
                mode: DeviceMode::Merchant,
                balance: BalanceDisplay::Hidden,
                ..Preferences::default()
            },
        ] {
            let area = routing_support_area(&paused, fresh, prefs, true)
                .expect("routing support strip present");
            assert_eq!(area.top_left.x, 0);
            assert_eq!(area.size.width, WIDTH);
            assert!(area.size.height >= 40);
            assert!(area.top_left.y >= BALANCE_TOP);
            assert!(area.top_left.y + area.size.height.cast_signed() <= button::ABOVE);
            assert!(area.intersection(&SETTINGS_AREA).is_zero_sized());
            assert_eq!(
                at(&paused, fresh, prefs, true, area.center()),
                Some(Target::RoutingSupport)
            );
        }
    }

    #[test]
    fn a_spinner_step_redraws_only_its_square() {
        let drawn = |step| {
            let model = Model {
                backup_needed: false,
                battery: None,
                fused: false,
                fw: crate::model::workspace_version(),
                last_peers: None,
                last_synced_at: None,
                preferences: crate::mode::Preferences::default(),
                rates: std::sync::Arc::default(),
                network: Some(Network::Mutinynet),
                support_email: None,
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
            details(&readings, age, View::Wallet, false)
                .into_iter()
                .map(|row| row.color)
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
            details(&readings, Synced::Never, View::Wallet, false)
                .into_iter()
                .take_while(|row| !row.text.starts_with("peers"))
                .map(|row| (row.text, row.color == MUTED))
                .collect::<Vec<_>>()
        };
        let all = Pending {
            closing: Some(PendingClosing {
                amount: Sats(3),
                held: None,
            }),
            incoming: Some(Sats(1)),
            sending: Some(Sats(40_000)),
        };
        let cases = [
            incoming(None),
            incoming(Some(0)),
            Pending {
                closing: Some(PendingClosing {
                    amount: Sats(3),
                    held: None,
                }),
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
            details(&readings, Synced::Never, View::Wallet, false)
        };
        let text = |uncounted: bool| {
            lines(uncounted)
                .into_iter()
                .map(|row| row.text)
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
        assert_eq!(lines(true).get(1).map(|row| row.color), Some(WAIT));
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
            details(&readings, Synced::Never, View::Wallet, false)
                .into_iter()
                .map(|row| (row.text, row.color))
                .collect::<Vec<_>>()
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
            running(
                &readings,
                Synced::Never,
                Preferences::default(),
                false,
                &mut frame,
            );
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
        let expected: Vec<_> = routing_paused_lines(true, false)
            .iter()
            .map(|&(line, _)| (line.to_owned(), WAIT))
            .collect();
        for &(line, _) in routing_paused_lines(true, false) {
            assert!(
                line.len() <= columns(BODY_FONT, LINE),
                "line exceeds BODY_FONT width: {line:?}"
            );
        }
        assert_eq!(
            routing_paused_lines(true, false),
            [
                ("You can still receive payments.", false),
                ("Sending may fail - contact support", false),
            ]
        );
        assert_eq!(
            routing_paused_lines(true, true),
            [
                ("You can still receive payments.", false),
                ("Sending may fail - Support", true),
            ]
        );
        for view in [View::Wallet, TILL_SHOWN, TILL_HIDDEN] {
            let shown: Vec<_> = details(&paused, fresh, view, false)
                .into_iter()
                .map(|row| (row.text, row.color))
                .collect();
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
                let shown: Vec<_> = details(&paused, age, view, false)
                    .into_iter()
                    .map(|row| (row.text, row.color))
                    .collect();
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
            details(&readings, Synced::Never, view, false)
                .into_iter()
                .map(|row| row.text)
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
            details(&readings, Synced::Never, TILL_HIDDEN, false)
                .into_iter()
                .all(|row| row.color == WAIT)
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
                false,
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

    #[test]
    fn closing_hold_lines_fit_body_width_and_avoid_jargon() {
        for hold in [ClosingHold::HighFees, ClosingHold::TooSmall] {
            for hidden in [false, true] {
                for &line in closing_hold_lines(hold, hidden) {
                    assert!(
                        line.chars().count() <= columns(BODY_FONT, LINE),
                        "line exceeds BODY_FONT width: {line:?}"
                    );
                    let lower = line.to_ascii_lowercase();
                    for jargon in ["sat/vb", "kwu", "channel", "sweep", "utxo"] {
                        assert!(!lower.contains(jargon), "{jargon} leaked into {line:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn closing_hold_shows_calm_warning_under_closing_and_shortens_when_hidden() {
        let with_hold = |amount, hold| Readings {
            held: None,
            offline: false,
            peers: 1,
            pending: Pending {
                closing: Some(PendingClosing {
                    amount: Sats(amount),
                    held: Some(hold),
                }),
                incoming: None,
                sending: None,
            },
            routing_paused: false,
            spendable: Sats(25_000),
            synced: Some(Time(core::time::Duration::from_secs(60))),
            uncounted: false,
        };
        let fresh = Synced::Ago {
            minutes: 1,
            stale: false,
        };
        let rows = |readings, view| {
            details(&readings, fresh, view, false)
                .into_iter()
                .map(|row| (row.text, row.color))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            rows(with_hold(40_000, ClosingHold::HighFees), TILL_SHOWN),
            vec![
                ("closing 40,000 sat".to_owned(), MUTED),
                ("Still yours. Moves automatically when".to_owned(), WAIT),
                ("network fees fall.".to_owned(), WAIT),
            ]
        );
        assert_eq!(
            rows(with_hold(40_000, ClosingHold::HighFees), TILL_HIDDEN),
            vec![("Still yours. Waiting for lower fees.".to_owned(), WAIT)]
        );
        assert_eq!(
            rows(with_hold(400, ClosingHold::TooSmall), TILL_SHOWN),
            vec![
                ("closing 400 sat".to_owned(), MUTED),
                ("Still yours, too small to move now.".to_owned(), WAIT),
                ("Moves if network fees fall enough.".to_owned(), WAIT),
            ]
        );
        assert_eq!(
            rows(with_hold(400, ClosingHold::TooSmall), TILL_HIDDEN),
            vec![("Still yours. Too small to move now.".to_owned(), WAIT)]
        );
        assert_eq!(
            rows(with_hold(40_000, ClosingHold::HighFees), View::Wallet),
            vec![
                ("closing 40,000 sat".to_owned(), MUTED),
                ("Still yours. Moves automatically when".to_owned(), WAIT),
                ("network fees fall.".to_owned(), WAIT),
                ("peers 1".to_owned(), MUTED),
                ("wallet synced 1 min ago".to_owned(), MUTED),
            ]
        );
    }

    #[test]
    fn routing_support_strip_stays_bounded_with_all_thirteen_rows() {
        let crowded = Readings {
            held: PositiveSats::new(Sats(u64::MAX)),
            offline: false,
            peers: 1,
            pending: every_line_held(0, ClosingHold::HighFees),
            routing_paused: true,
            spendable: Sats(0),
            synced: None,
            uncounted: true,
        };
        let fresh = Synced::Ago {
            minutes: 1,
            stale: false,
        };
        let area = routing_support_area(&crowded, fresh, Preferences::default(), true)
            .expect("routing support strip present");
        assert!(area.size.height >= 40);
        assert!(area.top_left.y >= BALANCE_TOP);
        assert!(area.top_left.y + area.size.height.cast_signed() <= button::ABOVE);
        assert!(area.intersection(&SETTINGS_AREA).is_zero_sized());
    }
}
