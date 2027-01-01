//! Spec 02, Screens: the setup screens, from the networks a scan found.

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline};
use tender_fw_wifi::{
    AccessPoint, Credentials, KEY_LEN, PASSPHRASE_MAX, PASSPHRASE_MIN, Password, SSID_MAX, Scan,
    Ssid, parse_wifi_qr,
};

use crate::boundary::{Answer, Filled, NoJoin, NoScan, Reason, Request};
use crate::button::{self, Bar, Button, Shown};
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::keyboard::{self, Key, Typing};
use crate::layout::{BODY, Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, text, text_at, title};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::pay::{CameraError, draw_viewfinder};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BAD, BODY_FONT, FAINT, GOOD, HEADING_FONT, MUTED, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, cut};

/// Setup's screens and what they hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Setup {
    /// Whether the boot's setup has Back, as onboarding's does.
    pub back: bool,
    /// The last scan, kept while a later screen shows.
    pub networks: Networks,
    pub view: View,
}

/// Whose bar setup shows: a person's has Back, the boot's has none unless onboarding opened it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Opened {
    Boot,
    Hand,
}

/// The setup screen showing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum View {
    /// The camera looking for a Wi-Fi QR code.
    Camera,
    /// Why the camera or the code it read gave no credentials.
    CameraFailed {
        reason: Reason,
    },
    /// After Join, until the board restarts.
    Joining(Joining),
    Name(Name),
    Networks,
    Password(Entry),
}

/// A hidden network's name, at most [`SSID_MAX`] characters.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Name(Typing);

impl Name {
    const fn new() -> Self {
        Self(Typing::new(SSID_MAX))
    }

    /// The SSID typed, if it is one.
    fn ssid(&self) -> Option<Ssid> {
        self.0.field.as_str().parse().ok()
    }
}

#[derive(Clone, Copy, Debug)]
enum Row<'a> {
    /// The scan's row at this index.
    Network(usize, &'a AccessPoint),
    /// The last row, for a hidden network.
    Other,
}

/// A password typed for a network.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub ssid: Ssid,
    /// At most [`KEY_LEN`] characters.
    typing: Typing,
    /// Whether the password is drawn plainly.
    shown: bool,
    /// The `wifi_err_reason_t` with which these credentials last failed, if they did.
    reason: Option<u16>,
}

impl Entry {
    fn new(ssid: Ssid) -> Self {
        Self {
            ssid,
            typing: Typing::new(KEY_LEN),
            shown: false,
            reason: None,
        }
    }

    /// The password screen for stored credentials, the password typed in, masked.
    fn filled(filled: Filled) -> Self {
        let Filled {
            credentials: Credentials { ssid, password },
            reason,
        } = filled;
        let typing = password
            .reveal()
            .chars()
            .map(Key::Char)
            .fold(Typing::new(KEY_LEN), Typing::pressed);
        Self {
            typing,
            reason,
            ..Self::new(ssid)
        }
    }

    /// Whether the password typed is within its bounds.
    fn valid(&self) -> bool {
        Password::check(self.typing.field.as_str()).is_ok()
    }

    #[must_use]
    fn pressed(self, key: Key) -> Self {
        Self {
            typing: self.typing.pressed(key),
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

/// One access point per SSID, the strongest, strongest first, and the page shown, one of
/// [`Found::pages`]; the pages end with the Other network row, which `rows` does not hold.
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
    /// Pages of rows, Other network's included.
    fn pages(&self) -> usize {
        (self.rows.len() + 1).div_ceil(PER_PAGE)
    }

    /// The next page, the first after the last.
    #[must_use]
    pub(crate) fn next(self) -> Self {
        let page = (self.page + 1) % self.pages();
        Self { page, ..self }
    }

    /// The rows on the page shown, and their tops.
    fn shown(&self) -> impl Iterator<Item = (Row<'_>, i32)> {
        self.rows
            .iter()
            .enumerate()
            .map(|(at, point)| Row::Network(at, point))
            .chain([Row::Other])
            .skip(self.page * PER_PAGE)
            .take(PER_PAGE)
            .zip((0..).map(|row| ROWS_TOP + row * ROW))
    }

    /// What a tap at `point` lands on: a row the station can join, or Other network.
    fn at(&self, point: Point) -> Option<Target> {
        self.shown()
            .find(|&(_, top)| Rectangle::new(Point::new(0, top), ROW_SIZE).contains(point))
            .and_then(|(row, _)| match row {
                Row::Network(at, point) => point.auth.supported().then_some(Target::Row(at)),
                Row::Other => Some(Target::Other),
            })
    }

    /// The SSID of row `row`, if it is on the page shown and the station can join it.
    fn joinable(&self, row: usize) -> Option<Ssid> {
        self.shown().find_map(|(shown, _)| match shown {
            Row::Network(at, point) if at == row && point.auth.supported() => {
                Some(point.ssid.clone())
            }
            Row::Network(..) | Row::Other => None,
        })
    }

    fn offers_other(&self) -> bool {
        self.page + 1 == self.pages()
    }
}

impl Setup {
    pub(crate) fn scanned(scan: Result<Scan, NoScan>) -> Self {
        Self::opened(scan, None)
    }

    /// Setup showing `scan`, or the password screen of `filled` when there is one.
    pub(crate) fn opened(scan: Result<Scan, NoScan>, filled: Option<Filled>) -> Self {
        Self {
            back: false,
            networks: scan.into(),
            view: filled.map_or(View::Networks, |filled| {
                View::Password(Entry::filled(filled))
            }),
        }
    }

    /// Setup a person opened at `now`, waiting for the scan it asks for.
    pub(crate) fn by_hand(now: Time) -> Self {
        Self {
            back: false,
            networks: Networks::Asking {
                since: now,
                spinner: Spinner::at(now),
            },
            view: View::Networks,
        }
    }

    /// Whether a join or a scan is out.
    pub(crate) const fn in_flight(&self) -> bool {
        matches!(self.view, View::Joining(Joining::Asking { .. }))
            || matches!(self.networks, Networks::Asking { .. })
    }

    /// The spinner the shown view draws.
    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match (&mut self.view, &mut self.networks) {
            (View::Joining(Joining::Asking { spinner, .. }), _)
            | (View::Networks, Networks::Asking { spinner, .. }) => Some((SPINNER, spinner)),
            (
                View::Camera
                | View::CameraFailed { .. }
                | View::Joining(_)
                | View::Name(_)
                | View::Networks
                | View::Password(_),
                _,
            ) => None,
        }
    }

    /// Whether Back leaves setup from here; only for setup a person opened, as only it shows Back.
    pub(crate) fn leaves(&self) -> bool {
        self.view == View::Networks
    }

    pub(crate) fn bar(&self, opened: Opened) -> Bar {
        match (&self.view, &self.networks) {
            (View::Camera, _) => Bar::one(Button::Networks),
            (View::CameraFailed { .. }, _) => Bar::two(Button::Networks, Button::ScanAgain),
            (View::Joining(Joining::Asking { .. }), _) => Bar::Empty,
            (View::Joining(Joining::Failed { .. } | Joining::Unanswered), _) => {
                Bar::one(Button::Networks)
            }
            (View::Name(name), _) => Bar::Two(
                Shown::Live(Button::Networks),
                live_if(name.ssid().is_some(), Button::Next),
            ),
            (View::Networks, networks) => networks.bar(opened),
            (View::Password(entry), _) => Bar::Two(
                Shown::Live(Button::Networks),
                live_if(entry.valid(), Button::Join),
            ),
        }
    }

    /// What a tap at `point` lands on besides the bar's buttons: on the networks screen Scan QR,
    /// a row the station can join or Other network, on the name and password screens a key.
    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match (&self.view, &self.networks) {
            (View::Name(name), _) => keyboard::at(name.0.layer, false, point).map(Target::Key),
            (View::Networks, _) if SCAN_QR.contains(point) => Some(Target::Button(Button::ScanQr)),
            (View::Networks, Networks::Found(found)) => found.at(point),
            (View::Password(entry), _) => {
                keyboard::at(entry.typing.layer, true, point).map(Target::Key)
            }
            (View::Camera | View::CameraFailed { .. } | View::Joining(_) | View::Networks, _) => {
                None
            }
        }
    }

    /// Setup after a tap on `target` at `now`, and the request it makes. More shows the next
    /// page, Scan asks for a scan, a row opens its password screen and Other network the name
    /// screen, a key types, Next takes the name to the password screen, Scan QR and Scan again
    /// open the camera, Networks goes back to the networks screen, and Join asks to join.
    pub(crate) fn tapped(self, target: Target, now: Time) -> (Self, Option<Request>) {
        let Self {
            back,
            networks,
            view,
        } = self;
        let (networks, view, request) = match (target, view) {
            (Target::Button(Button::Back), View::Networks) if back => {
                (networks, View::Networks, Some(Request::BackToWelcome))
            }
            (Target::Button(Button::Join), View::Password(entry)) => {
                match entry.typing.field.as_str().parse() {
                    Ok(password) => {
                        let credentials = Credentials {
                            ssid: entry.ssid,
                            password,
                        };
                        let joining = Joining::Asking {
                            since: now,
                            spinner: Spinner::at(now),
                        };
                        let request = Some(Request::Join {
                            credentials,
                            epoch: PinEpoch::default(),
                        });
                        (networks, View::Joining(joining), request)
                    }
                    Err(_) => (networks, View::Password(entry), None),
                }
            }
            (
                Target::Button(Button::Networks),
                View::Camera
                | View::CameraFailed { .. }
                | View::Joining(Joining::Failed { .. } | Joining::Unanswered)
                | View::Name(_)
                | View::Password(_),
            ) => (networks, View::Networks, None),
            (Target::Button(Button::Next), View::Name(name)) => {
                let view = name
                    .ssid()
                    .map_or(View::Name(name), |ssid| View::Password(Entry::new(ssid)));
                (networks, view, None)
            }
            (Target::Button(Button::ScanAgain), View::CameraFailed { .. })
            | (Target::Button(Button::ScanQr), View::Networks) => (networks, View::Camera, None),
            (Target::Button(button), View::Networks) => {
                let (networks, request) = networks.tapped(button, now);
                (networks, View::Networks, request)
            }
            (Target::Key(key), View::Name(Name(typing))) => {
                (networks, View::Name(Name(typing.pressed(key))), None)
            }
            (Target::Key(key), View::Password(entry)) => {
                (networks, View::Password(entry.pressed(key)), None)
            }
            (Target::Other, View::Networks) => {
                let view = match &networks {
                    Networks::Found(found) if found.offers_other() => View::Name(Name::new()),
                    Networks::Asking { .. }
                    | Networks::Failed { .. }
                    | Networks::Found(_)
                    | Networks::Unanswered => View::Networks,
                };
                (networks, view, None)
            }
            (Target::Row(row), View::Networks) => {
                let view = match &networks {
                    Networks::Found(found) => found
                        .joinable(row)
                        .map_or(View::Networks, |ssid| View::Password(Entry::new(ssid))),
                    Networks::Asking { .. } | Networks::Failed { .. } | Networks::Unanswered => {
                        View::Networks
                    }
                };
                (networks, view, None)
            }
            (_, view) => (networks, view, None),
        };
        (
            Self {
                back,
                networks,
                view,
            },
            request,
        )
    }

    pub(crate) const fn is_camera_open(&self) -> bool {
        matches!(self.view, View::Camera)
    }

    /// Says why the camera failed, if it is open.
    pub(crate) fn camera_failed(&mut self, error: CameraError) {
        if self.is_camera_open() {
            self.view = View::CameraFailed {
                reason: error.to_string().into(),
            };
        }
    }

    /// The password screen for the credentials in a QR `payload` the open camera read, or why
    /// it holds none. Ignored while the camera is closed.
    // Out of line so the parser does not sit on the UI loop's frame (`just frames`).
    #[inline(never)]
    pub(crate) fn read_qr(&mut self, payload: &str) {
        if !self.is_camera_open() {
            return;
        }
        self.view = match parse_wifi_qr(payload) {
            Ok(credentials) => View::Password(Entry::filled(Filled {
                credentials,
                reason: None,
            })),
            Err(error) => View::CameraFailed {
                reason: chain(&error).into(),
            },
        };
    }

    /// Setup once `answer` comes at `now`: a join's refusal or a scan, each shown if waited for.
    pub(crate) fn took(self, answer: Answer, now: Time) -> Self {
        match answer {
            Answer::Join(error) => self.refused(error, now),
            Answer::Scan(scan) => self.answered(scan, now),
            Answer::Acknowledge(_)
            | Answer::Activity { .. }
            | Answer::Address(_)
            | Answer::BackupConfirmed(_)
            | Answer::BumpRead { .. }
            | Answer::Bumped { .. }
            | Answer::Create(_)
            | Answer::EstimatedFee { .. }
            | Answer::Import(_)
            | Answer::Invoice { .. }
            | Answer::Invoiced { .. }
            | Answer::LightningPrepared { .. }
            | Answer::OnchainCustomPreflight { .. }
            | Answer::OnchainTiersPreflight { .. }
            | Answer::Parsed { .. }
            | Answer::PinRemoved { .. }
            | Answer::PinSet { .. }
            | Answer::PinVerified { .. }
            | Answer::Recovery(_)
            | Answer::Saved(_)
            | Answer::SeedForBackup(_)
            | Answer::Sent { .. }
            | Answer::Setup(_)
            | Answer::SetupUnlocked { .. }
            | Answer::SweepChanged { .. }
            | Answer::SweepResolved { .. }
            | Answer::SweepState { .. }
            | Answer::SweepTriggered { .. }
            | Answer::Update(_) => self,
        }
    }

    /// Setup once a scan is answered at `now`: shown if one is waited for then, else unchanged.
    pub(crate) fn answered(self, scan: Result<Scan, NoScan>, now: Time) -> Self {
        let networks = match self.networks {
            Networks::Asking { since, .. } if waiting(since, now) => scan.into(),
            networks => networks,
        };
        Self { networks, ..self }
    }

    /// Setup once a join is refused at `now`: shown if Join waits then, else unchanged.
    pub(crate) fn refused(self, error: NoJoin, now: Time) -> Self {
        let view = match self.view {
            View::Joining(Joining::Asking { since, .. }) if waiting(since, now) => {
                View::Joining(Joining::Failed { error })
            }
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
        Self {
            back: self.back,
            networks,
            view,
        }
    }
}

pub(crate) const fn live_if(live: bool, button: Button) -> Shown {
    if live {
        Shown::Live(button)
    } else {
        Shown::Muted(button)
    }
}

impl Networks {
    /// More while there are pages, Scan unless one runs, and Back first if a person opened it.
    fn bar(&self, opened: Opened) -> Bar {
        let paged = matches!(self, Self::Found(found) if found.pages() > 1);
        match (opened, self, paged) {
            (Opened::Boot, Self::Asking { .. }, _) => Bar::Empty,
            (Opened::Boot, _, false) => Bar::one(Button::Scan),
            (Opened::Boot, _, true) => Bar::two(Button::More, Button::Scan),
            (Opened::Hand, Self::Asking { .. }, _) => Bar::one(Button::Back),
            (Opened::Hand, _, false) => Bar::two(Button::Back, Button::Scan),
            (Opened::Hand, _, true) => Bar::three(Button::Back, Button::More, Button::Scan),
        }
    }

    /// The networks after a tap on `button` at `now`, and the request it makes.
    fn tapped(self, button: Button, now: Time) -> (Self, Option<Request>) {
        match (button, self) {
            (Button::More, Self::Found(found)) => (Self::Found(found.next()), None),
            (Button::Scan, Self::Failed { .. } | Self::Found(_) | Self::Unanswered) => (
                Self::Asking {
                    since: now,
                    spinner: Spinner::at(now),
                },
                Some(Request::Scan {
                    epoch: PinEpoch::default(),
                }),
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
    found.sort_by_cached_key(|point| core::cmp::Reverse(point.rssi));
    found.into_iter().fold(Vec::new(), |mut rows, point| {
        if rows.iter().all(|row: &AccessPoint| row.ssid != point.ssid) {
            rows.push(point);
        }
        rows
    })
}

/// Where Scan QR takes a tap: the title row's right, above the first network row.
const SCAN_QR: Rectangle = Rectangle::new(Point::new(212, 44), Size::new(96, 48));
/// In pixels, each row's height.
const ROW: i32 = 40;
/// The first row's top, under a line for the page.
const ROWS_TOP: i32 = SUBTITLE + 18;
/// Where a row takes a tap: the screen's width and the row's height.
const ROW_SIZE: Size = Size::new(WIDTH, ROW.unsigned_abs());
/// Rows that fit above the buttons.
const ROWS: i32 = (button::ABOVE - ROWS_TOP) / ROW;
/// Rows on a page.
const PER_PAGE: usize = ROWS.unsigned_abs() as usize;
/// The band hint's top, under a full page's last row.
const HINT_TOP: i32 = ROWS_TOP + ROWS * ROW + 8;

pub fn draw(setup: &Setup, body: Body, frame: &mut Frame) {
    match &setup.view {
        View::Camera => draw_viewfinder("Scan Wi-Fi QR", frame),
        View::CameraFailed { reason } => body.failure("Can't scan", reason.as_ref(), frame),
        View::Joining(joining) => draw_joining(joining, body, frame),
        View::Name(name) => draw_name(name, frame),
        View::Networks => draw_networks(&setup.networks, body, frame),
        View::Password(entry) => draw_password(entry, frame),
    }
}

pub(crate) fn draw_joining(joining: &Joining, body: Body, frame: &mut Frame) {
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
pub(crate) const FIELD_TOP: i32 = SUBTITLE;
pub(crate) const FIELD_HEIGHT: i32 = 30;
/// Inside the field's outline, each side.
pub(crate) const FIELD_PAD: i32 = 6;

/// The SSID, the password's field, its bounds, and the keyboard with Show.
fn draw_password(entry: &Entry, frame: &mut Frame) {
    title(
        &cut(entry.ssid.as_str(), columns(HEADING_FONT, LINE)),
        ACCENT,
        frame,
    );
    let typed = entry.typing.field.as_str();
    let drawn = if entry.shown {
        typed.to_owned()
    } else {
        "*".repeat(typed.len())
    };
    draw_field(&drawn, frame);
    let bounds =
        format!("{PASSPHRASE_MIN} to {PASSPHRASE_MAX} characters, or {KEY_LEN} hex digits");
    draw_bounds(&bounds, entry.valid(), frame);
    if let Some(reason) = entry.reason {
        let top = FIELD_TOP + FIELD_HEIGHT + 8 + LINE_HEIGHT;
        text(failed(reason), BODY_FONT, BAD, top, frame);
        let code = format!("wifi_err_reason_t {reason}");
        text(&code, BODY_FONT, MUTED, top + LINE_HEIGHT, frame);
    }
    keyboard::draw(entry.typing.layer, Some(entry.shown), frame);
}

fn draw_name(name: &Name, frame: &mut Frame) {
    title("Other network", ACCENT, frame);
    draw_field(name.0.field.as_str(), frame);
    let bounds = format!("1 to {SSID_MAX} characters");
    draw_bounds(&bounds, name.ssid().is_some(), frame);
    keyboard::draw(name.0.layer, None, frame);
}

/// A field's outline and `drawn` with a cursor after it, only its end when longer than the line.
pub(crate) fn draw_field(drawn: &str, frame: &mut Frame) {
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
    let room = columns(BODY_FONT, LINE - 2 * FIELD_PAD.unsigned_abs()) - 1;
    let tail: String = drawn
        .chars()
        .skip(drawn.chars().count().saturating_sub(room))
        .chain(['_'])
        .collect();
    let glyph = BODY_FONT.character_size.height.cast_signed();
    let at = Point::new(MARGIN + FIELD_PAD, FIELD_TOP + (FIELD_HEIGHT - glyph) / 2);
    text_at(&tail, BODY_FONT, TEXT, at, frame);
}

/// The line under a field stating its bounds, green once they hold.
fn draw_bounds(bounds: &str, held: bool, frame: &mut Frame) {
    let color = if held { GOOD } else { MUTED };
    text(
        bounds,
        BODY_FONT,
        color,
        FIELD_TOP + FIELD_HEIGHT + 8,
        frame,
    );
}

/// A failed join's `wifi_err_reason_t` in words, as ESP-IDF's tables read it; no code alone
/// means a wrong password (spec 02, External evidence).
const fn failed(reason: u16) -> &'static str {
    match reason {
        15 | 204 => "Wrong password?",
        201 => "Network not found",
        202 => "The network refused; try Join again",
        _ => "Join failed",
    }
}

fn draw_networks(networks: &Networks, body: Body, frame: &mut Frame) {
    match networks {
        Networks::Asking { spinner, .. } => {
            title("Wi-Fi", ACCENT, frame);
            text("scanning for networks", BODY_FONT, MUTED, SUBTITLE, frame);
            spinner.draw(SPINNER, frame);
        }
        Networks::Failed { error } => body.failure("No scan", &chain(error), frame),
        Networks::Found(found) => {
            title("Wi-Fi", ACCENT, frame);
            let pages = found.pages();
            if found.rows.is_empty() {
                text("No networks found", BODY_FONT, MUTED, SUBTITLE, frame);
            } else if pages > 1 {
                let line = format!("page {} of {pages}", found.page + 1);
                text(&line, BODY_FONT, MUTED, SUBTITLE, frame);
            }
            found.shown().for_each(|(row, top)| match row {
                Row::Network(_, point) => draw_row(point, top, frame),
                Row::Other => text("Other network", BODY_FONT, ACCENT, text_top(top), frame),
            });
            text("2.4 GHz networks only", BODY_FONT, MUTED, HINT_TOP, frame);
        }
        Networks::Unanswered => body.failure(
            "No scan",
            &format!("no answer from the Wi-Fi in {} s", ANSWER_WITHIN.as_secs()),
            frame,
        ),
    }
    let at = Point::new(WIDTH.cast_signed() - MARGIN, BODY);
    frame.draw_text(
        "Scan QR",
        HEADING_FONT,
        ACCENT,
        at,
        Alignment::Right,
        Baseline::Top,
    );
}

const BAR_WIDTH: u32 = 4;
const BAR_GAP: u32 = 3;
const BARS: u8 = 4;
/// The width the bars take at a row's right.
const BARS_WIDTH: u32 = BARS as u32 * (BAR_WIDTH + BAR_GAP) - BAR_GAP;
/// The width an SSID may take, left of the bars and a gap.
const SSID_WIDTH: u32 = LINE - BARS_WIDTH - 2 * MARGIN.unsigned_abs();

/// The top of a row's text, centred in the row whose top is `top`.
fn text_top(top: i32) -> i32 {
    top + (ROW - BODY_FONT.character_size.height.cast_signed()) / 2
}

/// The row's SSID, cut to fit, and its signal, muted if the station cannot join it.
fn draw_row(point: &AccessPoint, top: i32, frame: &mut Frame) {
    let supported = point.auth.supported();
    let glyph = BODY_FONT.character_size.height.cast_signed();
    let text_top = text_top(top);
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
    use crate::pin::PinEpoch;
    use tender_fw_wifi::Auth;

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
    fn equally_strong_networks_stay_in_the_order_found() {
        let strength = |at: i8| -40 - at % 3;
        let rows = strongest(
            (0..60)
                .filter_map(|at| point(&format!("net{at}"), strength(at)))
                .collect(),
        );
        let shown: Vec<_> = rows.iter().map(|row| row.ssid.as_str()).collect();
        let expected: Vec<_> = (0..3)
            .flat_map(|third| (third..60).step_by(3))
            .map(|at| format!("net{at}"))
            .collect();
        assert_eq!(shown, expected);
    }

    #[test]
    fn more_pages_through_the_rows_and_wraps() {
        let page = |setup: &Setup| match &setup.networks {
            Networks::Found(found) => Some(found.page),
            Networks::Asking { .. } | Networks::Failed { .. } | Networks::Unanswered => None,
        };
        let setup = found(PER_PAGE + 1);
        assert_eq!(
            setup.bar(Opened::Boot),
            Bar::two(Button::More, Button::Scan)
        );
        let (second, _) = setup.tapped(Button::More.into(), START);
        assert_eq!(page(&second), Some(1));
        let (first, _) = second.tapped(Button::More.into(), START);
        assert_eq!(page(&first), Some(0));
    }

    #[test]
    fn one_page_shows_only_scan() {
        assert_eq!(
            found(PER_PAGE - 1).bar(Opened::Boot),
            Bar::one(Button::Scan)
        );
        assert_eq!(found(0).bar(Opened::Boot), Bar::one(Button::Scan));
    }

    #[test]
    fn other_network_counts_toward_paging() {
        assert_eq!(
            found(PER_PAGE).bar(Opened::Boot),
            Bar::two(Button::More, Button::Scan)
        );
    }

    #[test]
    fn scan_asks_and_waits_without_buttons() {
        let (asking, request) = found(1).tapped(Button::Scan.into(), START);
        assert_eq!(
            request,
            Some(Request::Scan {
                epoch: PinEpoch::default()
            })
        );
        assert_eq!(asking.bar(Opened::Boot), Bar::Empty);
        let (again, request) = asking.clone().tapped(Button::Scan.into(), START);
        assert_eq!((again, request), (asking, None));
    }

    #[test]
    fn a_scan_unanswered_for_15_s_is_given_up_on() {
        let (asking, _) = found(1).tapped(Button::Scan.into(), START);
        let late = Time(ANSWER_WITHIN);
        assert_eq!(asking.clone().answered(Ok(Scan::default()), late), asking);
        assert_eq!(asking.ticked(late).networks, Networks::Unanswered);
    }

    #[test]
    fn only_a_waiting_scan_takes_an_answer() {
        let shown = found(1);
        assert_eq!(shown.clone().answered(Ok(Scan::default()), START), shown);
        let (asking, _) = shown.tapped(Button::Scan.into(), START);
        assert_eq!(asking.answered(Ok(Scan::default()), START), found(0));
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
            short.bar(Opened::Boot),
            Bar::Two(Shown::Live(Button::Networks), Shown::Muted(Button::Join))
        );
        assert_eq!(
            short.clone().tapped(Button::Join.into(), START),
            (short.clone(), None)
        );
        let long = typed(short, "8");
        assert_eq!(
            long.bar(Opened::Boot),
            Bar::two(Button::Networks, Button::Join)
        );
    }

    #[test]
    fn join_asks_to_join_with_what_was_typed_and_waits() {
        let (joining, request) =
            typed(password(), "correct horse").tapped(Button::Join.into(), START);
        let credentials = match request {
            Some(Request::Join { credentials, .. }) => Some(credentials),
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
        assert_eq!(joining.bar(Opened::Boot), Bar::Empty);
    }

    #[test]
    fn a_refused_join_says_why_and_offers_networks() {
        let (joining, _) = typed(password(), "correct horse").tapped(Button::Join.into(), START);
        let error = NoJoin::Store {
            reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
        };
        let late = joining.clone().refused(error.clone(), Time(ANSWER_WITHIN));
        assert_eq!(late, joining);
        let refused = joining.clone().refused(error.clone(), START);
        assert_eq!(view(&refused), &View::Joining(Joining::Failed { error }));
        assert_eq!(refused.bar(Opened::Boot), Bar::one(Button::Networks));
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
            matches!(view(&tap(back, Target::Row(0))), View::Password(entry) if entry.typing.field.as_str().is_empty())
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
    fn other_network_is_the_last_row_and_opens_the_name_screen() {
        let open = Setup::scanned(Ok(crate::sample::access_points()));
        assert_eq!(tap(open.clone(), Target::Other), open);
        let last = tap(open, Target::Button(Button::More));
        let row = |at: i32| Point::new(MARGIN, ROWS_TOP + at * ROW + 1);
        assert_eq!(last.at(row(3)), Some(Target::Other));
        assert!(matches!(view(&tap(last, Target::Other)), View::Name(_)));
        let empty = found(0);
        assert_eq!(empty.at(row(0)), Some(Target::Other));
    }

    #[test]
    fn next_is_muted_until_a_name_is_typed_then_opens_its_password_screen() {
        let name = tap(found(0), Target::Other);
        assert_eq!(
            name.bar(Opened::Boot),
            Bar::Two(Shown::Live(Button::Networks), Shown::Muted(Button::Next))
        );
        let named = typed(name, "Hidden");
        assert_eq!(
            named.bar(Opened::Boot),
            Bar::two(Button::Networks, Button::Next)
        );
        assert!(matches!(
            view(&tap(named, Target::Button(Button::Next))),
            View::Password(entry) if entry.ssid.as_str() == "Hidden"
        ));
    }

    #[test]
    fn stored_credentials_open_their_password_screen_filled_and_masked() {
        let credentials = "Larkspur".parse().ok().zip("correct horse".parse().ok());
        let opened = credentials.map(|(ssid, password)| {
            let filled = Filled {
                credentials: Credentials { ssid, password },
                reason: Some(15),
            };
            Setup::opened(Ok(crate::sample::access_points()), Some(filled))
        });
        assert!(opened.as_ref().is_some_and(|setup| matches!(
            view(setup),
            View::Password(entry) if entry.ssid.as_str() == "Larkspur"
                && entry.typing.field.as_str() == "correct horse"
                && !entry.shown
                && entry.reason == Some(15)
        )));
        assert!(
            opened.is_some_and(|setup| tap(setup, Target::Button(Button::Networks))
                == Setup::scanned(Ok(crate::sample::access_points())))
        );
    }

    fn camera() -> Setup {
        tap(
            Setup::scanned(Ok(crate::sample::access_points())),
            Target::Button(Button::ScanQr),
        )
    }

    #[test]
    fn scan_qr_opens_the_camera_from_every_networks_state_and_networks_closes_it() {
        let states = [
            Setup::by_hand(START),
            Setup::scanned(Err(NoScan::Driver {
                reason: "ESP_ERR_WIFI_STATE".to_owned(),
            })),
            found(1),
            Setup {
                back: false,
                networks: Networks::Unanswered,
                view: View::Networks,
            },
        ];
        for open in states {
            assert_eq!(
                open.at(SCAN_QR.center()),
                Some(Target::Button(Button::ScanQr))
            );
            let (camera, request) = open.clone().tapped(Button::ScanQr.into(), START);
            assert_eq!((view(&camera), request), (&View::Camera, None));
            assert_eq!(camera.bar(Opened::Boot), Bar::one(Button::Networks));
            assert_eq!(tap(camera, Target::Button(Button::Networks)), open);
        }
    }

    #[test]
    fn scan_qr_overlaps_no_row() {
        let bottom = SCAN_QR.top_left.y + SCAN_QR.size.height.cast_signed();
        assert!(bottom <= ROWS_TOP);
    }

    #[test]
    fn a_wi_fi_code_opens_its_password_screen_filled_and_masked() {
        let mut setup = camera();
        setup.read_qr("WIFI:T:WPA;S:Larkspur;P:correct horse;;");
        assert!(matches!(
            view(&setup),
            View::Password(entry) if entry.ssid.as_str() == "Larkspur"
                && entry.typing.field.as_str() == "correct horse"
                && !entry.shown
                && entry.reason.is_none()
        ));
    }

    #[test]
    fn a_code_with_no_credentials_says_why_and_offers_to_scan_again() {
        let mut setup = camera();
        setup.read_qr("lnbc1notwifi");
        assert_eq!(
            view(&setup),
            &View::CameraFailed {
                reason: "the QR code is not a Wi-Fi code".into()
            }
        );
        assert_eq!(
            setup.bar(Opened::Boot),
            Bar::two(Button::Networks, Button::ScanAgain)
        );
        assert_eq!(
            view(&tap(setup, Target::Button(Button::ScanAgain))),
            &View::Camera
        );
    }

    #[test]
    fn a_camera_failure_or_code_is_taken_only_by_the_open_camera() {
        let mut failed = camera();
        failed.camera_failed(CameraError::SensorMissing);
        assert_eq!(
            view(&failed),
            &View::CameraFailed {
                reason: "Camera not found".into()
            }
        );
        let closed = found(1);
        let mut other = closed.clone();
        other.camera_failed(CameraError::SensorMissing);
        other.read_qr("WIFI:T:WPA;S:Larkspur;P:correct horse;;");
        assert_eq!(other, closed);
    }

    #[test]
    fn a_failed_join_reads_in_words_where_esp_idf_gives_some() {
        assert_eq!(
            [15, 204, 201, 202, 2].map(failed),
            [
                "Wrong password?",
                "Wrong password?",
                "Network not found",
                "The network refused; try Join again",
                "Join failed"
            ]
        );
        assert!(
            [15, 201, 202, 2]
                .map(failed)
                .iter()
                .all(|line| line.len() <= columns(BODY_FONT, LINE))
        );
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
