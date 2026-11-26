//! Spec 01, Screens: the buttons a tap acts on, one at most on a screen, across its bottom.

use crate::frame::Frame;
use crate::layout::{BOTTOM, LINE, MARGIN};
use crate::model::{Model, Phase, Screen};
use crate::style::{ACCENT, HEADING_FONT};
use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

/// A button, named by what a tap on it shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    Back,
    Receive,
}

const HEIGHT: u32 = 48;
/// Where a button is drawn and a tap on it lands.
pub const AREA: Rectangle = Rectangle::new(
    Point::new(MARGIN, BOTTOM - HEIGHT.cast_signed()),
    Size::new(LINE, HEIGHT),
);
/// The row text ends above on a screen with a button: a margin above the button.
pub const ABOVE: i32 = AREA.top_left.y - MARGIN;

impl Button {
    /// The button on the model's screen, if it has one.
    pub(crate) fn on(model: &Model) -> Option<Self> {
        match model.phase {
            Phase::Halted { .. } | Phase::Starting { .. } => None,
            Phase::Running {
                screen: Screen::Receive(_),
                ..
            } => Some(Self::Back),
            Phase::Running {
                screen: Screen::Status(_),
                ..
            } => Some(Self::Receive),
        }
    }

    /// Its outline, inside [`AREA`], and its label.
    pub(crate) fn draw(self, frame: &mut Frame) {
        let outline = PrimitiveStyleBuilder::new()
            .stroke_color(ACCENT)
            .stroke_width(2)
            .stroke_alignment(StrokeAlignment::Inside)
            .build();
        let Ok(()) = RoundedRectangle::with_equal_corners(AREA, Size::new_equal(6))
            .into_styled(outline)
            .draw(frame);
        let centred = TextStyleBuilder::new()
            .alignment(Alignment::Center)
            .baseline(Baseline::Middle)
            .build();
        let Ok(_) = Text::with_text_style(
            self.label(),
            AREA.center(),
            MonoTextStyle::new(HEADING_FONT, ACCENT),
            centred,
        )
        .draw(frame);
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Back => "Back",
            Self::Receive => "Receive",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::samples;

    #[test]
    fn only_the_running_status_and_receive_screens_have_a_button() {
        let buttons = samples().map(|sample| (sample.name, Button::on(&sample.model)));
        assert_eq!(
            buttons,
            [
                ("status-starting", None),
                ("status-running", Some(Button::Receive)),
                ("status-never-synced", Some(Button::Receive)),
                ("status-supply", Some(Button::Receive)),
                ("status-halted", None),
                ("receive", Some(Button::Back)),
                ("receive-failed", Some(Button::Back)),
                ("receive-asking", Some(Button::Back)),
                ("receive-unanswered", Some(Button::Back)),
            ]
        );
    }
}
