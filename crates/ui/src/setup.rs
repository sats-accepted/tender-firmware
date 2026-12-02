//! Spec 02, Screens: the setup screens, from the networks a scan found.

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, StrokeAlignment,
};
use embedded_graphics::text::{Baseline, Text};
use emlit_wifi::{
    AccessPoint, Credentials, KEY_LEN, PASSPHRASE_MAX, PASSPHRASE_MIN, Password, Scan, Ssid,
};

use crate::boundary::{NoJoin, NoScan, Request};
use crate::button::{self, Bar, Button, Shown};
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::keyboard::{self, Field, Key, Layer};
use crate::layout::{Body, LINE, MARGIN, SUBTITLE, text, title};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BODY_FONT, FAINT, GOOD, HEADING_FONT, MUTED, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, cut};

/// Setup's screens and what they hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Setup {
    /// The last scan, kept while a later screen shows.
    pub networks: Networks,
    pub view: View,
}

/// The setup screen showing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum View {
    /// After Join, until the board restarts.
    Joining(Joining),
    Networks,
    Password(Entry),
}

/// A password typed for a network.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub ssid: Ssid,
    field: Field,
    layer: Layer,
    /// Whether the password is drawn plainly.
    shown: bool,
}

impl Entry {
    fn new(ssid: Ssid) -> Self {
        Self {
            ssid,
            field: Field::new(KEY_LEN),
            layer: Layer::default(),
            shown: false,
        }
    }

    /// Whether the password typed is within its bounds.
    fn valid(&self) -> bool {
        Password::check(self.field.as_str()).is_ok()
    }

    #[must_use]
    fn pressed(self, key: Key) -> Self {
        Self {
            field: self.field.typed(key),
            layer: self.layer.after(key),
            shown: self.shown != (key == Key::Show),
            ..self
        }
    }
}

/// The wait for the board to restart after Join, or why it did not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Joining {
    /// Waiting since `since` for the restart.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoJoin,
    },
    /// No restart within [`ANSWER_WITHIN`].
    Unanswered,
}

/// The networks screen: a scan's result, or the wait for one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Networks {
    /// Waiting for the answer to a scan asked for at `since`.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoScan,
    },
    Found(Found),
    /// No answer within [`ANSWER_WITHIN`].
    Unanswered,
}

/// One access point per SSID, the strongest, strongest first, and the page of them shown, one
/// of [`Found::pages`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Found {
    rows: Vec<AccessPoint>,
    page: usize,
}

impl From<Scan> for Found {
    fn from(scan: Scan) -> Self {
        Self {
            rows: strongest(scan.into()),
            page: 0,
        }
    }
}

impl Found {
    /// Pages of rows, one when there are none.
    fn pages(&self) -> usize {
        self.rows.len().div_ceil(PER_PAGE).max(1)
    }

    /// The next page, the first after the last.
    #[must_use]
    pub(crate) fn next(self) -> Self {
        let page = (self.page + 1) % self.pages();
        Self { page, ..self }
    }

    /// The rows on the page shown, with their index among all rows and their tops.
    fn shown(&self) -> impl Iterator<Item = (usize, &AccessPoint, i32)> {
        self.rows
            .iter()
            .enumerate()
            .skip(self.page * PER_PAGE)
            .take(PER_PAGE)
            .zip((0..).map(|row| ROWS_TOP + row * ROW))
            .map(|((at, point), top)| (at, point, top))
    }

    /// The row shown at `point`, if the station can join it.
    fn at(&self, point: Point) -> Option<usize> {
        self.shown()
            .find(|&(_, _, top)| Rectangle::new(Point::new(0, top), ROW_SIZE).contains(point))
            .filter(|(_, access, _)| access.auth.supported())
            .map(|(at, _, _)| at)
    }

    /// The SSID of row `row`, if it is on the page shown and the station can join it.
    fn joinable(&self, row: usize) -> Option<Ssid> {
        self.shown()
            .find(|&(at, _, _)| at == row)
            .filter(|(_, point, _)| point.auth.supported())
            .map(|(_, point, _)| point.ssid.clone())
    }
}

impl Setup {
    pub(crate) fn scanned(scan: Result<Scan, NoScan>) -> Self {
        Self {
            networks: scan.into(),
            view: View::Networks,
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match (&self.view, &self.networks) {
            (View::Joining(Joining::Asking { .. }), _)
            | (View::Networks, Networks::Asking { .. }) => Bar::Empty,
            (View::Joining(Joining::Failed { .. } | Joining::Unanswered), _) => {
                Bar::one(Button::Networks)
            }
            (View::Networks, Networks::Found(found)) if found.pages() > 1 => {
                Bar::two(Button::More, Button::Scan)
            }
            (
                View::Networks,
                Networks::Failed { .. } | Networks::Found(_) | Networks::Unanswered,
            ) => Bar::one(Button::Scan),
            (View::Password(entry), _) => Bar::Two(
                Shown::Live(Button::Networks),
                if entry.valid() {
                    Shown::Live(Button::Join)
                } else {
                    Shown::Muted(Button::Join)
                },
            ),
        }
    }

    /// What a tap at `point` lands on besides the buttons: a row the station can join, or a key.
    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match (&self.view, &self.networks) {
            (View::Networks, Networks::Found(found)) => found.at(point).map(Target::Row),
            (View::Password(entry), _) => keyboard::at(entry.layer, true, point).map(Target::Key),
            (View::Joining(_) | View::Networks, _) => None,
        }
    }

    /// Setup after a tap on `target` at `now`, and the request it makes. More shows the next
    /// page, Scan asks for a scan, a row opens its password screen, a key types, Networks goes
    /// back to the networks screen, and Join asks to join.
    pub(crate) fn tapped(self, target: Target, now: Time) -> (Self, Option<Request>) {
        let Self { networks, view } = self;
        match (target, view) {
            (Target::Button(Button::Join), View::Password(entry)) => {
                match entry.field.as_str().parse() {
                    Ok(password) => {
                        let credentials = Credentials {
                            ssid: entry.ssid,
                            password,
                        };
                        let joining = Joining::Asking {
                            since: now,
                            spinner: Spinner::at(now),
                        };
                        let view = View::Joining(joining);
                        (Self { networks, view }, Some(Request::Join(credentials)))
                    }
                    Err(_) => (
                        Self {
                            networks,
                            view: View::Password(entry),
                        },
                        None,
                    ),
                }
            }
            (
                Target::Button(Button::Networks),
                View::Joining(Joining::Failed { .. } | Joining::Unanswered) | View::Password(_),
            ) => (
                Self {
                    networks,
                    view: View::Networks,
                },
                None,
            ),
            (Target::Button(button), View::Networks) => {
                let (networks, request) = networks.tapped(button, now);
                (
                    Self {
                        networks,
                        view: View::Networks,
                    },
                    request,
                )
            }
            (Target::Key(key), View::Password(entry)) => (
                Self {
                    networks,
                    view: View::Password(entry.pressed(key)),
                },
                None,
            ),
            (Target::Row(row), View::Networks) => {
                let view = match &networks {
                    Networks::Found(found) => found
                        .joinable(row)
                        .map_or(View::Networks, |ssid| View::Password(Entry::new(ssid))),
                    Networks::Asking { .. } | Networks::Failed { .. } | Networks::Unanswered => {
                        View::Networks
                    }
                };
                (Self { networks, view }, None)
            }
            (_, view) => (Self { networks, view }, None),
        }
    }

    /// Setup once a scan is answered: shown if one is waited for, else unchanged.
    pub(crate) fn answered(self, scan: Result<Scan, NoScan>) -> Self {
        let networks = match self.networks {
            Networks::Asking { .. } => scan.into(),
            networks => networks,
        };
        Self { networks, ..self }
    }

    /// Setup once a join is refused: shown if Join waits, else unchanged.
    pub(crate) fn refused(self, error: NoJoin) -> Self {
        let view = match self.view {
            View::Joining(Joining::Asking { .. }) => View::Joining(Joining::Failed { error }),
            view => view,
        };
        Self { view, ..self }
    }

    /// Setup at `now`: each wait on its spinner's step then, or given up on.
    pub(crate) fn ticked(self, now: Time) -> Self {
        let networks = match self.networks {
            Networks::Asking { since, .. } if waiting(since, now) => Networks::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Networks::Asking { .. } => Networks::Unanswered,
            networks => networks,
        };
        let view = match self.view {
            View::Joining(Joining::Asking { since, .. }) if waiting(since, now) => {
                View::Joining(Joining::Asking {
                    since,
                    spinner: Spinner::at(now),
                })
            }
            View::Joining(Joining::Asking { .. }) => View::Joining(Joining::Unanswered),
            view => view,
        };
        Self { networks, view }
    }
}

impl Networks {
    /// The networks after a tap on `button` at `now`, and the request it makes.
    fn tapped(self, button: Button, now: Time) -> (Self, Option<Request>) {
        match (button, self) {
            (Button::More, Self::Found(found)) => (Self::Found(found.next()), None),
            (Button::Scan, Self::Failed { .. } | Self::Found(_) | Self::Unanswered) => (
                Self::Asking {
                    since: now,
                    spinner: Spinner::at(now),
                },
                Some(Request::Scan),
            ),
            (_, networks) => (networks, None),
        }
    }
}

impl From<Result<Scan, NoScan>> for Networks {
    fn from(scan: Result<Scan, NoScan>) -> Self {
        scan.map_or_else(
            |error| Self::Failed { error },
            |scan| Self::Found(scan.into()),
        )
    }
}

/// The strongest access point of each SSID, strongest first, ties in the order found.
fn strongest(mut found: Vec<AccessPoint>) -> Vec<AccessPoint> {
    found.sort_by_key(|point| core::cmp::Reverse(point.rssi));
    found.into_iter().fold(Vec::new(), |mut rows, point| {
        if rows.iter().all(|row: &AccessPoint| row.ssid != point.ssid) {
            rows.push(point);
        }
        rows
    })
}

/// In pixels, each row's height.
const ROW: i32 = 40;
/// The first row's top, under a line for the page.
const ROWS_TOP: i32 = SUBTITLE + 18;
/// Where a row takes a tap: the screen's width and the row's height.
const ROW_SIZE: Size = Size::new(WIDTH, ROW.unsigned_abs());
/// Rows on a page, each ending above the buttons.
const PER_PAGE: usize = ((button::ABOVE - ROWS_TOP) / ROW).unsigned_abs() as usize;

pub fn draw(setup: &Setup, body: Body, frame: &mut Frame) {
    match &setup.view {
        View::Joining(joining) => draw_joining(joining, body, frame),
        View::Networks => draw_networks(&setup.networks, body, frame),
        View::Password(entry) => draw_password(entry, frame),
    }
}

fn draw_joining(joining: &Joining, body: Body, frame: &mut Frame) {
    match joining {
        Joining::Asking { spinner, .. } => {
            title("Restarting", WAIT, frame);
            text(
                "storing, then restarting",
                BODY_FONT,
                MUTED,
                SUBTITLE,
                frame,
            );
            spinner.draw(SPINNER, frame);
        }
        Joining::Failed { error } => body.failure("Not stored", &chain(error), frame),
        Joining::Unanswered => body.failure(
            "No restart",
            &format!("no answer from the board in {} s", ANSWER_WITHIN.as_secs()),
            frame,
        ),
    }
}

/// The field's top, under the title.
const FIELD_TOP: i32 = SUBTITLE;
const FIELD_HEIGHT: i32 = 30;
/// Inside the field's outline, each side.
const FIELD_PAD: i32 = 6;

/// The SSID, the password's field, its bounds, and the keyboard with Show.
fn draw_password(entry: &Entry, frame: &mut Frame) {
    title(
        &cut(entry.ssid.as_str(), columns(HEADING_FONT, LINE)),
        ACCENT,
        frame,
    );
    let outline = PrimitiveStyleBuilder::new()
        .stroke_color(MUTED)
        .stroke_width(1)
        .stroke_alignment(StrokeAlignment::Inside)
        .build();
    let Ok(()) = Rectangle::new(
        Point::new(MARGIN, FIELD_TOP),
        Size::new(LINE, FIELD_HEIGHT.unsigned_abs()),
    )
    .into_styled(outline)
    .draw(frame);
    let typed = entry.field.as_str();
    let drawn: String = if entry.shown {
        typed.to_owned()
    } else {
        "*".repeat(typed.len())
    };
    let room = columns(BODY_FONT, LINE - 2 * FIELD_PAD.unsigned_abs()) - 1;
    let tail: String = drawn
        .chars()
        .skip(drawn.chars().count().saturating_sub(room))
        .chain(['_'])
        .collect();
    let glyph = BODY_FONT.character_size.height.cast_signed();
    let Ok(_) = Text::with_baseline(
        &tail,
        Point::new(MARGIN + FIELD_PAD, FIELD_TOP + (FIELD_HEIGHT - glyph) / 2),
        MonoTextStyle::new(BODY_FONT, TEXT),
        Baseline::Top,
    )
    .draw(frame);
    text(
        &format!("{PASSPHRASE_MIN} to {PASSPHRASE_MAX} characters, or {KEY_LEN} hex digits"),
        BODY_FONT,
        if entry.valid() { GOOD } else { MUTED },
        FIELD_TOP + FIELD_HEIGHT + 8,
        frame,
    );
    keyboard::draw(entry.layer, Some(entry.shown), frame);
}

fn draw_networks(networks: &Networks, body: Body, frame: &mut Frame) {
    match networks {
        Networks::Asking { spinner, .. } => {
            title("Wi-Fi", ACCENT, frame);
            text("scanning for networks", BODY_FONT, MUTED, SUBTITLE, frame);
            spinner.draw(SPINNER, frame);
        }
        Networks::Failed { error } => body.failure("No scan", &chain(error), frame),
        Networks::Found(found) if found.rows.is_empty() => {
            title("Wi-Fi", ACCENT, frame);
            text("No networks found", BODY_FONT, MUTED, SUBTITLE, frame);
        }
        Networks::Found(found) => {
            title("Wi-Fi", ACCENT, frame);
            let pages = found.pages();
            if pages > 1 {
                let line = format!("page {} of {pages}", found.page + 1);
                text(&line, BODY_FONT, MUTED, SUBTITLE, frame);
            }
            found
                .shown()
                .for_each(|(_, point, top)| draw_row(point, top, frame));
        }
        Networks::Unanswered => body.failure(
            "No scan",
            &format!("no answer from the Wi-Fi in {} s", ANSWER_WITHIN.as_secs()),
            frame,
        ),
    }
}

const BAR_WIDTH: u32 = 4;
const BAR_GAP: u32 = 3;
const BARS: u8 = 4;
/// The width the bars take at a row's right.
const BARS_WIDTH: u32 = BARS as u32 * (BAR_WIDTH + BAR_GAP) - BAR_GAP;
/// The width an SSID may take, left of the bars and a gap.
const SSID_WIDTH: u32 = LINE - BARS_WIDTH - 2 * MARGIN.unsigned_abs();

/// The row's SSID, cut to fit, and its signal, muted if the station cannot join it.
fn draw_row(point: &AccessPoint, top: i32, frame: &mut Frame) {
    let supported = point.auth.supported();
    let glyph = BODY_FONT.character_size.height.cast_signed();
    let text_top = top + (ROW - glyph) / 2;
    let ssid = cut(point.ssid.as_str(), columns(BODY_FONT, SSID_WIDTH));
    text(
        &ssid,
        BODY_FONT,
        if supported { TEXT } else { MUTED },
        text_top,
        frame,
    );
    let lit = if supported { ACCENT } else { MUTED };
    let left = WIDTH.cast_signed() - MARGIN - BARS_WIDTH.cast_signed();
    (1..=BARS).for_each(|bar| {
        let height = 4 * u32::from(bar) + 2;
        let x = left + i32::from(bar - 1) * (BAR_WIDTH + BAR_GAP).cast_signed();
        let bottom = text_top + glyph - 2;
        let color = if bar <= bars(point.rssi) { lit } else { FAINT };
        let Ok(()) = Rectangle::new(
            Point::new(x, bottom - height.cast_signed()),
            Size::new(BAR_WIDTH, height),
        )
        .into_styled(PrimitiveStyle::with_fill(color))
        .draw(frame);
    });
}

/// Bars lit, 1 to 4, for a signal of `rssi` dBm; the thresholds are a choice (spec 02, Open
/// Questions).
fn bars(rssi: i8) -> u8 {
    match rssi {
        -55.. => 4,
        -67..=-56 => 3,
        -78..=-68 => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emlit_wifi::Auth;

    fn point(ssid: &str, rssi: i8) -> Option<AccessPoint> {
        ssid.parse().ok().map(|ssid| AccessPoint {
            auth: Auth::Wpa2,
            rssi,
            ssid,
        })
    }

    fn found(count: usize) -> Setup {
        let points = (0..count)
            .filter_map(|at| point(&format!("net{at}"), -40))
            .collect::<Vec<_>>();
        Setup::scanned(Ok(Scan::try_from(points).unwrap_or_default()))
    }

    const START: Time = Time(core::time::Duration::ZERO);

    #[test]
    fn each_ssid_shows_once_at_its_strongest_strongest_first() {
        let rows = strongest(
            [("b", -70), ("a", -60), ("b", -50), ("c", -60)]
                .iter()
                .filter_map(|&(ssid, rssi)| point(ssid, rssi))
                .collect(),
        );
        let shown: Vec<_> = rows
            .iter()
            .map(|row| (row.ssid.as_str(), row.rssi))
            .collect();
        assert_eq!(shown, [("b", -50), ("a", -60), ("c", -60)]);
    }

    #[test]
    fn more_pages_through_the_rows_and_wraps() {
        let page = |setup: &Setup| match &setup.networks {
            Networks::Found(found) => Some(found.page),
            Networks::Asking { .. } | Networks::Failed { .. } | Networks::Unanswered => None,
        };
        let setup = found(PER_PAGE + 1);
        assert_eq!(setup.bar(), Bar::two(Button::More, Button::Scan));
        let (second, _) = setup.tapped(Button::More.into(), START);
        assert_eq!(page(&second), Some(1));
        let (first, _) = second.tapped(Button::More.into(), START);
        assert_eq!(page(&first), Some(0));
    }

    #[test]
    fn one_page_shows_only_scan() {
        assert_eq!(found(PER_PAGE).bar(), Bar::one(Button::Scan));
        assert_eq!(found(0).bar(), Bar::one(Button::Scan));
    }

    #[test]
    fn scan_asks_and_waits_without_buttons() {
        let (asking, request) = found(1).tapped(Button::Scan.into(), START);
        assert_eq!(request, Some(Request::Scan));
        assert_eq!(asking.bar(), Bar::Empty);
        let (again, request) = asking.clone().tapped(Button::Scan.into(), START);
        assert_eq!((again, request), (asking, None));
    }

    #[test]
    fn a_scan_unanswered_for_15_s_is_given_up_on() {
        let (asking, _) = found(1).tapped(Button::Scan.into(), START);
        let late = Time(ANSWER_WITHIN);
        assert_eq!(asking.ticked(late).networks, Networks::Unanswered);
    }

    #[test]
    fn only_a_waiting_scan_takes_an_answer() {
        let shown = found(1);
        assert_eq!(shown.clone().answered(Ok(Scan::default())), shown);
        let (asking, _) = shown.tapped(Button::Scan.into(), START);
        assert_eq!(asking.answered(Ok(Scan::default())), found(0));
    }

    fn tap(setup: Setup, target: Target) -> Setup {
        setup.tapped(target, START).0
    }

    fn typed(setup: Setup, text: &str) -> Setup {
        text.chars()
            .map(|char| Target::Key(Key::Char(char)))
            .fold(setup, tap)
    }

    fn view(setup: &Setup) -> &View {
        &setup.view
    }

    /// The sample scan, on the password screen of its first row, "Larkspur".
    fn password() -> Setup {
        tap(
            Setup::scanned(Ok(crate::sample::access_points())),
            Target::Row(0),
        )
    }

    #[test]
    fn a_row_the_station_can_join_opens_its_password_screen() {
        assert!(matches!(
            view(&password()),
            View::Password(entry) if entry.ssid.as_str() == "Larkspur"
        ));
        let open = Setup::scanned(Ok(crate::sample::access_points()));
        assert_eq!(tap(open.clone(), Target::Row(2)), open);
        assert_eq!(tap(open.clone(), Target::Row(99)), open);
        assert_eq!(tap(open.clone(), Target::Row(PER_PAGE)), open);
    }

    #[test]
    fn a_muted_row_takes_no_tap() {
        let open = Setup::scanned(Ok(crate::sample::access_points()));
        let row = |at: i32| Point::new(MARGIN, ROWS_TOP + at * ROW + 1);
        assert_eq!(open.at(row(0)), Some(Target::Row(0)));
        assert_eq!(open.at(row(2)), None);
    }

    #[test]
    fn join_is_muted_until_the_password_is_within_its_bounds() {
        let short = typed(password(), "seven77");
        assert_eq!(
            short.bar(),
            Bar::Two(Shown::Live(Button::Networks), Shown::Muted(Button::Join))
        );
        assert_eq!(
            short.clone().tapped(Button::Join.into(), START),
            (short.clone(), None)
        );
        let long = typed(short, "8");
        assert_eq!(long.bar(), Bar::two(Button::Networks, Button::Join));
    }

    #[test]
    fn join_asks_to_join_with_what_was_typed_and_waits() {
        let (joining, request) =
            typed(password(), "correct horse").tapped(Button::Join.into(), START);
        let credentials = match request {
            Some(Request::Join(credentials)) => Some(credentials),
            _ => None,
        };
        assert_eq!(
            credentials.map(|c| (c.ssid.as_str().to_owned(), c.password.reveal().to_owned())),
            Some(("Larkspur".to_owned(), "correct horse".to_owned()))
        );
        assert!(matches!(
            view(&joining),
            View::Joining(Joining::Asking { .. })
        ));
        assert_eq!(joining.bar(), Bar::Empty);
    }

    #[test]
    fn a_refused_join_says_why_and_offers_networks() {
        let (joining, _) = typed(password(), "correct horse").tapped(Button::Join.into(), START);
        let error = NoJoin::Store {
            reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
        };
        let refused = joining.clone().refused(error.clone());
        assert_eq!(view(&refused), &View::Joining(Joining::Failed { error }));
        assert_eq!(refused.bar(), Bar::one(Button::Networks));
        assert!(matches!(
            view(&joining.ticked(Time(ANSWER_WITHIN))),
            View::Joining(Joining::Unanswered)
        ));
    }

    #[test]
    fn networks_returns_to_the_scan_with_nothing_kept() {
        let open = Setup::scanned(Ok(crate::sample::access_points()));
        let back = tap(typed(password(), "abc"), Target::Button(Button::Networks));
        assert_eq!(back, open);
        assert!(
            matches!(view(&tap(back, Target::Row(0))), View::Password(entry) if entry.field.as_str().is_empty())
        );
    }

    #[test]
    fn show_draws_the_password_until_tapped_again_or_the_screen_is_left() {
        let shown = tap(password(), Target::Key(Key::Show));
        assert!(matches!(view(&shown), View::Password(entry) if entry.shown));
        let hidden = tap(shown.clone(), Target::Key(Key::Show));
        assert!(matches!(view(&hidden), View::Password(entry) if !entry.shown));
        let left = tap(tap(shown, Target::Button(Button::Networks)), Target::Row(0));
        assert!(matches!(view(&left), View::Password(entry) if !entry.shown));
    }

    #[test]
    fn the_bars_rise_with_the_signal() {
        assert_eq!(
            [-30, -55, -56, -67, -68, -78, -79, -100].map(bars),
            [4, 4, 3, 3, 2, 2, 1, 1]
        );
    }

    #[test]
    fn a_full_page_ends_above_the_buttons() {
        let last = i32::try_from(PER_PAGE).map(|rows| ROWS_TOP + rows * ROW);
        assert!(last.is_ok_and(|last| last <= button::ABOVE));
        const { assert!(PER_PAGE > 0) };
    }
}
