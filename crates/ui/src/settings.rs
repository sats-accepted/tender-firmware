//! Specs 01, 04 and 07, Screens, The update and What is gated: the menu's two pages, the
//! screens that choose a setting, and Update's wait for the restart into the updater.

use embedded_graphics::prelude::{Point, Size};
use embedded_graphics::primitives::Rectangle;

use crate::boundary::{NoSave, NoUpdate, Request};
use crate::button::{self, Button};
use crate::causes::chain;
use crate::frame::Frame;
use crate::layout::{Body, LINE, MARGIN, SUBTITLE, text, title};
use crate::mode::{Currency, DeviceMode, Preference, Preferences};
use crate::model::{RESTART_WITHIN, Time, waiting, within};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BODY_FONT, MUTED, TEXT, WAIT};

/// The menu screen's buttons: a shop till puts Send beside Activity on the top row.
pub(crate) fn menu_buttons(mode: DeviceMode) -> impl Iterator<Item = (Button, Rectangle)> {
    let (activity, send) = match mode {
        DeviceMode::Merchant => (half(0, 0), Some((Button::Send, half(0, 1)))),
        DeviceMode::Personal => (row(0), None),
    };
    [
        Some((Button::Activity, activity)),
        send,
        Some((Button::Wifi, row(1))),
        Some((Button::Update, row(2))),
        Some((Button::Pin, row(3))),
        Some((Button::More, row(4))),
    ]
    .into_iter()
    .flatten()
}

/// Under More and Back up seed while a backup is owed.
const OWED: &str = "Backup needed";

/// The buttons of the menu's second page, each setting naming what is chosen; Back up seed last,
/// so that no other moves once the backup is confirmed.
fn more_buttons(
    preferences: Preferences,
    backup_needed: bool,
    sweep_configured: bool,
) -> impl Iterator<Item = (Button, Rectangle)> {
    let (currency, auto_sweep, time_zone, flip_qr, deposit, hide, last) = match preferences.mode {
        DeviceMode::Merchant => (
            half(1, 0),
            Some((Button::AutoSweep, half(1, 1))),
            half(2, 0),
            Some((Button::FlipQr(preferences.qr), half(2, 1))),
            Some((Button::Deposit, half(3, 0))),
            Some((Button::HideBalance(preferences.balance), half(3, 1))),
            row(4),
        ),
        DeviceMode::Personal => {
            if sweep_configured {
                (
                    row(1),
                    Some((Button::AutoSweep, half(2, 1))),
                    half(2, 0),
                    None,
                    None,
                    None,
                    row(3),
                )
            } else {
                (row(1), None, row(2), None, None, None, row(3))
            }
        }
    };
    [
        Some((Button::Mode(preferences.mode), row(0))),
        Some((Button::Currency(preferences.currency), currency)),
        auto_sweep,
        Some((Button::TimeZone, time_zone)),
        flip_qr,
        deposit,
        hide,
        backup_needed.then_some((Button::BackUpSeed, last)),
    ]
    .into_iter()
    .flatten()
}

/// The currencies offered, two to a row, left to right.
const CURRENCIES: [Currency; 8] = [
    Currency::Usd,
    Currency::Eur,
    Currency::Krw,
    Currency::Gbp,
    Currency::Jpy,
    Currency::Cad,
    Currency::Aud,
    Currency::Sats,
];

/// Half of the area of row `index`, the left half if `column` is 0 and the right if 1.
const fn half(index: i32, column: i32) -> Rectangle {
    let whole = row(index);
    let width = (LINE - MARGIN.unsigned_abs()) / 2;
    Rectangle::new(
        Point::new(
            whole.top_left.x + column * (width.cast_signed() + MARGIN),
            whole.top_left.y,
        ),
        Size::new(width, button::HEIGHT),
    )
}

pub(crate) fn options(pick: Pick) -> impl Iterator<Item = (Button, Rectangle)> {
    let (modes, currencies): (&[DeviceMode], &[Currency]) = match pick {
        Pick::Currency => (&[], &CURRENCIES),
        Pick::Mode => (&[DeviceMode::Merchant, DeviceMode::Personal], &[]),
    };
    let modes = (0..)
        .zip(modes)
        .map(|(index, &mode)| (Button::PickMode(mode), row(index)));
    let currencies = (0..)
        .zip(currencies)
        .map(|(index, &currency)| (Button::PickCurrency(currency), half(index / 2, index % 2)));
    modes.chain(currencies)
}

fn hit(buttons: impl IntoIterator<Item = (Button, Rectangle)>, point: Point) -> Option<Button> {
    buttons
        .into_iter()
        .find(|(_, area)| area.contains(point))
        .map(|(button, _)| button)
}

/// The area of the menu screen's button in row `index`, from the top.
pub(crate) const fn row(index: i32) -> Rectangle {
    Rectangle::new(
        Point::new(
            MARGIN,
            SUBTITLE + index * (button::HEIGHT.cast_signed() + MARGIN),
        ),
        Size::new(LINE, button::HEIGHT),
    )
}

/// The menu screen's button at `point`, if any.
pub(crate) fn at(mode: DeviceMode, point: Point) -> Option<Button> {
    hit(menu_buttons(mode), point)
}

/// The button of the menu's second page at `point`, if any.
pub(crate) fn more_at(
    preferences: Preferences,
    backup_needed: bool,
    sweep_configured: bool,
    point: Point,
) -> Option<Button> {
    hit(
        more_buttons(preferences, backup_needed, sweep_configured),
        point,
    )
}

pub(crate) fn draw(mode: DeviceMode, guarded: bool, backup_needed: bool, frame: &mut Frame) {
    title("Menu", TEXT, frame);
    for (button, area) in menu_buttons(mode) {
        if backup_needed && button == Button::More {
            button.draw_noted(area, ACCENT, OWED, frame);
        } else if guarded && button == Button::Send {
            button.draw_locked(area, ACCENT, frame);
        } else {
            button.draw(area, ACCENT, frame);
        }
    }
}

#[inline(never)]
pub(crate) fn draw_more(
    preferences: Preferences,
    backup_needed: bool,
    sweep_configured: bool,
    frame: &mut Frame,
) {
    title("More", TEXT, frame);
    for (button, area) in more_buttons(preferences, backup_needed, sweep_configured) {
        if button == Button::BackUpSeed {
            button.draw_noted(area, ACCENT, OWED, frame);
        } else {
            button.draw(area, ACCENT, frame);
        }
    }
}

/// The setting a screen chooses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pick {
    Currency,
    Mode,
}

impl Pick {
    const fn title(self) -> &'static str {
        match self {
            Self::Currency => "Currency",
            Self::Mode => "Mode",
        }
    }
}

/// A screen that chooses one setting, and the save of the choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Choosing {
    Failed {
        error: NoSave,
    },
    Picking(Pick),
    /// Waiting since `since` for `preference` to be stored.
    Saving {
        preference: Preference,
        since: Time,
        spinner: Spinner,
    },
    /// No answer within [`crate::model::ANSWER_WITHIN`].
    Unanswered,
}

impl Choosing {
    pub(crate) const fn saving(&self) -> bool {
        matches!(self, Self::Saving { .. })
    }

    /// The screen after a tap on `button` at `now`, and the request to store its choice.
    pub(crate) fn tapped(self, button: Button, now: Time) -> (Self, Option<Request>) {
        let epoch = PinEpoch::default();
        let (preference, request) = match (&self, button) {
            (Self::Picking(Pick::Currency), Button::PickCurrency(currency)) => (
                Preference::Currency(currency),
                Request::SetCurrency { currency, epoch },
            ),
            (Self::Picking(Pick::Mode), Button::PickMode(mode)) => {
                (Preference::Mode(mode), Request::SetMode { mode, epoch })
            }
            _ => return (self, None),
        };
        (Self::store(preference, now), Some(request))
    }

    /// The wait, from `now`, for `preference` to be stored.
    pub(crate) fn store(preference: Preference, now: Time) -> Self {
        Self::Saving {
            preference,
            since: now,
            spinner: Spinner::at(now),
        }
    }

    /// The screen once the save is answered at `now`, `None` once the choice is stored.
    pub(crate) fn answered(self, outcome: Result<Preference, NoSave>, now: Time) -> Option<Self> {
        match self {
            Self::Saving {
                preference, since, ..
            } if waiting(since, now) => match outcome {
                Err(error) => Some(Self::Failed { error }),
                Ok(saved) if saved == preference => None,
                Ok(_) => Some(self),
            },
            Self::Failed { .. } | Self::Picking(_) | Self::Saving { .. } | Self::Unanswered => {
                Some(self)
            }
        }
    }

    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Saving {
                preference, since, ..
            } if waiting(since, now) => Self::Saving {
                preference,
                since,
                spinner: Spinner::at(now),
            },
            Self::Saving { .. } => Self::Unanswered,
            Self::Failed { .. } | Self::Picking(_) | Self::Unanswered => self,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Saving { spinner, .. } => Some((SPINNER, spinner)),
            Self::Failed { .. } | Self::Picking(_) | Self::Unanswered => None,
        }
    }

    pub(crate) fn at(&self, point: Point) -> Option<Button> {
        match self {
            Self::Picking(pick) => hit(options(*pick), point),
            Self::Failed { .. } | Self::Saving { .. } | Self::Unanswered => None,
        }
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match self {
            Self::Failed { error, .. } => body.failure("Not saved", &chain(error), frame),
            Self::Picking(pick) => {
                title(pick.title(), TEXT, frame);
                for (button, area) in options(*pick) {
                    button.draw(area, ACCENT, frame);
                }
            }
            Self::Saving { spinner, .. } => {
                title("Saving", WAIT, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Unanswered => body.failure(
                "No answer",
                "the board did not answer; the setting may or may not be saved",
                frame,
            ),
        }
    }
}

/// The wait for the restart into the updater, or why there was none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Updating {
    /// Waiting since `since` for the restart.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoUpdate,
    },
    /// No restart within [`RESTART_WITHIN`].
    Unanswered,
}

impl Updating {
    /// The wait for a request made at `now`.
    pub(crate) fn asked(now: Time) -> Self {
        Self::Asking {
            since: now,
            spinner: Spinner::at(now),
        }
    }

    pub(crate) const fn asking(&self) -> bool {
        matches!(self, Self::Asking { .. })
    }

    /// The screen once main answers `error` at `now`, shown only while it waits.
    pub(crate) fn answered(self, error: NoUpdate, now: Time) -> Self {
        match self {
            Self::Asking { since, .. } if within(RESTART_WITHIN, since, now) => {
                Self::Failed { error }
            }
            Self::Asking { .. } | Self::Failed { .. } | Self::Unanswered => self,
        }
    }

    /// The screen at `now`: a wait on its spinner's step then, or given up on.
    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Asking { since, .. } if within(RESTART_WITHIN, since, now) => Self::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Self::Asking { .. } => Self::Unanswered,
            Self::Failed { .. } | Self::Unanswered => self,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Asking { spinner, .. } => Some((SPINNER, spinner)),
            Self::Failed { .. } | Self::Unanswered => None,
        }
    }

    /// Why there was no restart, once there was none.
    pub(crate) fn why(&self) -> Option<String> {
        match self {
            Self::Asking { .. } => None,
            Self::Failed { error } => Some(chain(error)),
            Self::Unanswered => Some(unanswered()),
        }
    }

    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match self {
            Self::Asking { spinner, .. } => {
                title("Restarting", WAIT, frame);
                text(
                    "restarting into the updater",
                    BODY_FONT,
                    MUTED,
                    SUBTITLE,
                    frame,
                );
                spinner.draw(SPINNER, frame);
            }
            Self::Failed { error } => body.failure("No restart", &chain(error), frame),
            Self::Unanswered => body.failure("No restart", &unanswered(), frame),
        }
    }
}

fn unanswered() -> String {
    format!(
        "the board did not restart within {} s",
        RESTART_WITHIN.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::AREA;

    #[test]
    fn the_menu_buttons_sit_below_the_title_and_above_the_bar() {
        let personal: Vec<_> = menu_buttons(DeviceMode::Personal).collect();
        let [(_, activity), (_, wifi), (_, update), (_, pin), (_, more)] = personal.as_slice()
        else {
            panic!("expected 5 personal menu buttons");
        };
        assert!(activity.top_left.y >= SUBTITLE);
        assert!(activity.top_left.y + activity.size.height.cast_signed() < wifi.top_left.y);
        assert!(wifi.top_left.y + wifi.size.height.cast_signed() < update.top_left.y);
        assert!(update.top_left.y + update.size.height.cast_signed() < pin.top_left.y);
        assert!(pin.top_left.y + pin.size.height.cast_signed() < more.top_left.y);
        assert!(more.top_left.y + more.size.height.cast_signed() < AREA.top_left.y);
        assert_eq!(at(DeviceMode::Personal, more.center()), Some(Button::More));
        assert_eq!(
            at(DeviceMode::Personal, activity.center()),
            Some(Button::Activity)
        );
        assert_eq!(at(DeviceMode::Personal, wifi.center()), Some(Button::Wifi));
        assert_eq!(
            at(DeviceMode::Personal, update.center()),
            Some(Button::Update)
        );
        assert_eq!(at(DeviceMode::Personal, pin.center()), Some(Button::Pin));
        assert_eq!(at(DeviceMode::Personal, AREA.center()), None);

        let merchant: Vec<_> = menu_buttons(DeviceMode::Merchant).collect();
        assert_eq!(merchant.len(), 6);
        assert_eq!(
            at(DeviceMode::Merchant, merchant[0].1.center()),
            Some(Button::Activity)
        );
        assert_eq!(
            at(DeviceMode::Merchant, merchant[1].1.center()),
            Some(Button::Send)
        );
        assert_eq!(merchant[2..], personal[1..]);
    }

    #[test]
    fn each_option_is_a_button_of_its_own_above_the_bar() {
        for pick in [Pick::Currency, Pick::Mode] {
            let options: Vec<_> = options(pick).collect();
            for (button, area) in &options {
                assert!(area.top_left.y + area.size.height.cast_signed() < AREA.top_left.y);
                assert_eq!(hit(options.clone(), area.center()), Some(*button));
            }
        }
        assert_eq!(options(Pick::Currency).count(), 8);
        assert_eq!(options(Pick::Mode).count(), 2);
    }

    const NOW: Time = Time(core::time::Duration::from_secs(1_000));
    const EUR: Preference = Preference::Currency(Currency::Eur);

    fn saving() -> Choosing {
        Choosing::Picking(Pick::Currency)
            .tapped(Button::PickCurrency(Currency::Eur), NOW)
            .0
    }

    #[test]
    fn a_choice_asks_to_be_stored() {
        let (_, request) =
            Choosing::Picking(Pick::Mode).tapped(Button::PickMode(DeviceMode::Merchant), NOW);
        assert_eq!(
            request,
            Some(Request::SetMode {
                mode: DeviceMode::Merchant,
                epoch: PinEpoch::default(),
            })
        );
    }

    #[test]
    fn a_save_leaves_once_stored_and_says_why_it_was_not() {
        assert_eq!(saving().answered(Ok(EUR), NOW), None);
        assert_eq!(
            saving().answered(Err(NoSave::Locked), NOW),
            Some(Choosing::Failed {
                error: NoSave::Locked,
            })
        );
    }

    #[test]
    fn a_save_unanswered_for_too_long_is_given_up_on() {
        let late = Time(NOW.0 + crate::model::ANSWER_WITHIN);
        assert_eq!(saving().ticked(late), Choosing::Unanswered);
    }
}
