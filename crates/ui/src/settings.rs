//! Specs 01 and 04, Screens and The update: the menu screen, and Update's wait for the
//! restart into the updater.

use embedded_graphics::prelude::{Point, Size};
use embedded_graphics::primitives::Rectangle;

use crate::boundary::NoUpdate;
use crate::button::{self, Button};
use crate::causes::chain;
use crate::frame::Frame;
use crate::layout::{Body, LINE, MARGIN, SUBTITLE, text, title};
use crate::model::{RESTART_WITHIN, Time, within};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BODY_FONT, MUTED, TEXT, WAIT};

/// Where the menu screen draws its buttons, one under the other below its title.
pub(crate) const BUTTONS: [(Button, Rectangle); 5] = [
    (Button::Activity, row(0)),
    (Button::Wifi, row(1)),
    (Button::Update, row(2)),
    (Button::Pin, row(3)),
    (Button::TimeZone, row(4)),
];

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
pub(crate) fn at(point: Point) -> Option<Button> {
    BUTTONS
        .into_iter()
        .find(|(_, area)| area.contains(point))
        .map(|(button, _)| button)
}

pub(crate) fn draw(frame: &mut Frame) {
    title("Menu", TEXT, frame);
    for (button, area) in BUTTONS {
        button.draw(area, ACCENT, frame);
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
        let [(_, activity), (_, wifi), (_, update), (_, pin), (_, zone)] = BUTTONS;
        assert!(activity.top_left.y >= SUBTITLE);
        assert!(activity.top_left.y + activity.size.height.cast_signed() < wifi.top_left.y);
        assert!(wifi.top_left.y + wifi.size.height.cast_signed() < update.top_left.y);
        assert!(update.top_left.y + update.size.height.cast_signed() < pin.top_left.y);
        assert!(pin.top_left.y + pin.size.height.cast_signed() < zone.top_left.y);
        assert!(zone.top_left.y + zone.size.height.cast_signed() < AREA.top_left.y);
        assert_eq!(at(activity.center()), Some(Button::Activity));
        assert_eq!(at(wifi.center()), Some(Button::Wifi));
        assert_eq!(at(update.center()), Some(Button::Update));
        assert_eq!(at(pin.center()), Some(Button::Pin));
        assert_eq!(at(zone.center()), Some(Button::TimeZone));
        assert_eq!(at(AREA.center()), None);
    }
}
