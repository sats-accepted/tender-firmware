//! Specs 01 and 02, Screens: the buttons a tap acts on, across a screen's bottom.

use crate::frame::Frame;
use crate::layout::{BOTTOM, LINE, MARGIN};
use crate::model::{Model, Phase, Screen};
use crate::style::{ACCENT, HEADING_FONT, MUTED};
use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

/// A button, named by what a tap on it does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    Back,
    Join,
    More,
    /// Back to the networks screen.
    Networks,
    /// On to the password screen.
    Next,
    Receive,
    Scan,
}

/// A button as a screen shows it: live, or muted and taking no taps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shown {
    Live(Button),
    Muted(Button),
}

/// The buttons across a screen's bottom: none, one across it, or two side by side.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bar {
    Empty,
    One(Shown),
    Two(Shown, Shown),
}

const HEIGHT: u32 = 48;
/// Where a lone button is drawn and a tap on it lands.
pub const AREA: Rectangle = Rectangle::new(
    Point::new(MARGIN, BOTTOM - HEIGHT.cast_signed()),
    Size::new(LINE, HEIGHT),
);
const HALF: u32 = (LINE - MARGIN.unsigned_abs()) / 2;
/// Where the left of two buttons is drawn and a tap on it lands.
pub const LEFT: Rectangle = Rectangle::new(AREA.top_left, Size::new(HALF, HEIGHT));
/// Where the right of two buttons is drawn and a tap on it lands.
pub const RIGHT: Rectangle = Rectangle::new(
    Point::new(
        AREA.top_left.x + AREA.size.width.cast_signed() - HALF.cast_signed(),
        AREA.top_left.y,
    ),
    Size::new(HALF, HEIGHT),
);
/// The row text ends above on a screen with a button: a margin above the button.
pub const ABOVE: i32 = AREA.top_left.y - MARGIN;

impl Bar {
    pub(crate) fn on(model: &Model) -> Self {
        match &model.phase {
            Phase::Halted { .. } | Phase::Starting { .. } => Self::Empty,
            Phase::Running {
                screen: Screen::Receive(_),
                ..
            } => Self::one(Button::Back),
            Phase::Running {
                screen: Screen::Status(_),
                ..
            } => Self::one(Button::Receive),
            Phase::Setup(setup) => setup.bar(),
        }
    }

    pub(crate) const fn one(button: Button) -> Self {
        Self::One(Shown::Live(button))
    }

    pub(crate) const fn two(left: Button, right: Button) -> Self {
        Self::Two(Shown::Live(left), Shown::Live(right))
    }

    fn placed(self) -> impl Iterator<Item = (Shown, Rectangle)> {
        let placed = match self {
            Self::Empty => [None, None],
            Self::One(button) => [Some((button, AREA)), None],
            Self::Two(left, right) => [Some((left, LEFT)), Some((right, RIGHT))],
        };
        placed.into_iter().flatten()
    }

    /// The live button at `point`, if any.
    pub(crate) fn at(self, point: Point) -> Option<Button> {
        self.placed()
            .find(|(_, area)| area.contains(point))
            .and_then(|(shown, _)| match shown {
                Shown::Live(button) => Some(button),
                Shown::Muted(_) => None,
            })
    }

    pub(crate) fn draw(self, frame: &mut Frame) {
        self.placed().for_each(|(shown, area)| match shown {
            Shown::Live(button) => button.draw(area, ACCENT, frame),
            Shown::Muted(button) => button.draw(area, MUTED, frame),
        });
    }
}

impl Button {
    /// Its outline, inside `area`, and its label, in `color`.
    fn draw(self, area: Rectangle, color: Rgb565, frame: &mut Frame) {
        let outline = PrimitiveStyleBuilder::new()
            .stroke_color(color)
            .stroke_width(2)
            .stroke_alignment(StrokeAlignment::Inside)
            .build();
        let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(6))
            .into_styled(outline)
            .draw(frame);
        let centred = TextStyleBuilder::new()
            .alignment(Alignment::Center)
            .baseline(Baseline::Middle)
            .build();
        let Ok(_) = Text::with_text_style(
            self.label(),
            area.center(),
            MonoTextStyle::new(HEADING_FONT, color),
            centred,
        )
        .draw(frame);
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Back => "Back",
            Self::Join => "Join",
            Self::More => "More",
            Self::Networks => "Networks",
            Self::Next => "Next",
            Self::Receive => "Receive",
            Self::Scan => "Scan",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::samples;

    #[test]
    fn each_screen_shows_its_buttons() {
        let bars = samples().map(|sample| (sample.name, Bar::on(&sample.model)));
        let receive = Bar::one(Button::Receive);
        let back = Bar::one(Button::Back);
        let scan = Bar::one(Button::Scan);
        let paged = Bar::two(Button::More, Button::Scan);
        let join = Bar::two(Button::Networks, Button::Join);
        let muted = Bar::Two(Shown::Live(Button::Networks), Shown::Muted(Button::Join));
        let networks = Bar::one(Button::Networks);
        assert_eq!(
            bars,
            [
                ("status-starting", Bar::Empty),
                ("status-running", receive),
                ("status-never-synced", receive),
                ("status-supply", receive),
                ("status-halted", Bar::Empty),
                ("receive", back),
                ("receive-failed", back),
                ("receive-asking", back),
                ("receive-unanswered", back),
                ("setup-networks", paged),
                ("setup-networks-more", paged),
                ("setup-scanning", Bar::Empty),
                ("setup-no-networks", scan),
                ("setup-scan-failed", scan),
                ("setup-unanswered", scan),
                ("setup-name", Bar::two(Button::Networks, Button::Next)),
                ("setup-password", join),
                ("setup-password-short", muted),
                ("setup-password-shown", join),
                ("setup-password-key", join),
                ("setup-join-failed", join),
                ("setup-restarting", Bar::Empty),
                ("setup-not-stored", networks),
            ]
        );
    }

    #[test]
    fn two_buttons_sit_side_by_side_inside_the_lone_ones_area() {
        assert_eq!(LEFT.top_left, AREA.top_left);
        assert_eq!(
            RIGHT.top_left.x + RIGHT.size.width.cast_signed(),
            AREA.top_left.x + AREA.size.width.cast_signed()
        );
        assert!(LEFT.top_left.x + LEFT.size.width.cast_signed() < RIGHT.top_left.x);
        let bar = Bar::two(Button::More, Button::Scan);
        assert_eq!(bar.at(LEFT.center()), Some(Button::More));
        assert_eq!(bar.at(RIGHT.center()), Some(Button::Scan));
        assert_eq!(bar.at(AREA.center()), None);
    }
}
