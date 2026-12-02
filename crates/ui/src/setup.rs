//! Spec 02, Screens: the setup screens, from the networks a scan found.

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use emlit_wifi::{AccessPoint, Scan};

use crate::boundary::{NoScan, Request};
use crate::button::{self, Bar, Button};
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::layout::{Body, LINE, MARGIN, SUBTITLE, text, title};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BODY_FONT, FAINT, MUTED, TEXT};
use crate::text::{columns, cut};

/// Setup's screens and what they hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Setup {
    pub networks: Networks,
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
}

impl Setup {
    pub(crate) fn scanned(scan: Result<Scan, NoScan>) -> Self {
        Self {
            networks: scan.into(),
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match &self.networks {
            Networks::Asking { .. } => Bar::Empty,
            Networks::Found(found) if found.pages() > 1 => Bar::Two(Button::More, Button::Scan),
            Networks::Failed { .. } | Networks::Found(_) | Networks::Unanswered => {
                Bar::One(Button::Scan)
            }
        }
    }

    /// Setup after a tap on `button` at `now`, and the request it makes: More shows the next
    /// page, and Scan asks for a scan.
    pub(crate) fn tapped(self, button: Button, now: Time) -> (Self, Option<Request>) {
        let (networks, request) = match (button, self.networks) {
            (Button::More, Networks::Found(found)) => (Networks::Found(found.next()), None),
            (Button::Scan, Networks::Failed { .. } | Networks::Found(_) | Networks::Unanswered) => {
                (
                    Networks::Asking {
                        since: now,
                        spinner: Spinner::at(now),
                    },
                    Some(Request::Scan),
                )
            }
            (_, networks) => (networks, None),
        };
        (Self { networks }, request)
    }

    /// Setup once a scan is answered: shown if it waits for one, else unchanged.
    pub(crate) fn answered(self, scan: Result<Scan, NoScan>) -> Self {
        match self.networks {
            Networks::Asking { .. } => Self::scanned(scan),
            networks => Self { networks },
        }
    }

    /// Setup at `now`: a wait on its spinner's step then, or given up on.
    pub(crate) fn ticked(self, now: Time) -> Self {
        let networks = match self.networks {
            Networks::Asking { since, .. } if waiting(since, now) => Networks::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Networks::Asking { .. } => Networks::Unanswered,
            networks => networks,
        };
        Self { networks }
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
/// Rows on a page, each ending above the buttons.
const PER_PAGE: usize = ((button::ABOVE - ROWS_TOP) / ROW).unsigned_abs() as usize;

pub fn draw(setup: &Setup, body: Body, frame: &mut Frame) {
    match &setup.networks {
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
                .rows
                .iter()
                .skip(found.page * PER_PAGE)
                .take(PER_PAGE)
                .zip((0..).map(|row| ROWS_TOP + row * ROW))
                .for_each(|(point, top)| draw_row(point, top, frame));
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
        assert_eq!(setup.bar(), Bar::Two(Button::More, Button::Scan));
        let (second, _) = setup.tapped(Button::More, START);
        assert_eq!(page(&second), Some(1));
        let (first, _) = second.tapped(Button::More, START);
        assert_eq!(page(&first), Some(0));
    }

    #[test]
    fn one_page_shows_only_scan() {
        assert_eq!(found(PER_PAGE).bar(), Bar::One(Button::Scan));
        assert_eq!(found(0).bar(), Bar::One(Button::Scan));
    }

    #[test]
    fn scan_asks_and_waits_without_buttons() {
        let (asking, request) = found(1).tapped(Button::Scan, START);
        assert_eq!(request, Some(Request::Scan));
        assert_eq!(asking.bar(), Bar::Empty);
        let (again, request) = asking.clone().tapped(Button::Scan, START);
        assert_eq!((again, request), (asking, None));
    }

    #[test]
    fn a_scan_unanswered_for_15_s_is_given_up_on() {
        let (asking, _) = found(1).tapped(Button::Scan, START);
        let late = Time(ANSWER_WITHIN);
        assert_eq!(asking.ticked(late).networks, Networks::Unanswered);
    }

    #[test]
    fn only_a_waiting_scan_takes_an_answer() {
        let shown = found(1);
        assert_eq!(shown.clone().answered(Ok(Scan::default())), shown);
        let (asking, _) = shown.tapped(Button::Scan, START);
        assert_eq!(asking.answered(Ok(Scan::default())), found(0));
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
