//! Specs 01 and 03: the first boot's welcome screen, which picks the device's mode.

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};

use crate::boundary::{NoSave, Request};
use crate::button::Button;
use crate::causes::chain;
use crate::frame::Frame;
use crate::layout::{Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, centred, title};
use crate::mode::DeviceMode;
use crate::style::{ACCENT, BAD, BODY_FONT, HEADING_FONT, MUTED, TEXT};
use crate::target::Target;

const CARD_HEIGHT: u32 = 96;
const CARD_TOP: i32 = SUBTITLE + 2 * LINE_HEIGHT;

const fn card(index: i32) -> Rectangle {
    Rectangle::new(
        Point::new(
            MARGIN,
            CARD_TOP + index * (CARD_HEIGHT.cast_signed() + MARGIN),
        ),
        Size::new(LINE, CARD_HEIGHT),
    )
}

/// Each mode's card and the line under its name.
const CARDS: [(DeviceMode, &str, Rectangle); 2] = [
    (
        DeviceMode::Merchant,
        "Accept payments at a counter",
        card(0),
    ),
    (DeviceMode::Personal, "Your own Lightning wallet", card(1)),
];

/// The top of why a choice was not stored.
const REFUSAL: i32 = CARD_TOP + 2 * (CARD_HEIGHT.cast_signed() + MARGIN);

/// The card at `point`, if any.
pub(crate) fn at(point: Point) -> Option<Button> {
    CARDS
        .iter()
        .find(|(_, _, area)| area.contains(point))
        .map(|&(mode, _, _)| Button::PickMode(mode))
}

/// A card asks for its mode to be stored; the board's next report leaves the screen.
pub(crate) fn tapped(error: Option<NoSave>, target: Target) -> (Option<NoSave>, Option<Request>) {
    match target {
        Target::Button(Button::PickMode(mode)) => (None, Some(Request::ChooseMode(mode))),
        _ => (error, None),
    }
}

#[inline(never)]
pub(crate) fn draw(error: Option<&NoSave>, body: Body, frame: &mut Frame) {
    title("Welcome to Tender", TEXT, frame);
    body.paragraph(
        "Choose how you will use this device",
        MUTED,
        SUBTITLE,
        frame,
    );
    let outline = PrimitiveStyleBuilder::new()
        .stroke_color(ACCENT)
        .stroke_width(2)
        .stroke_alignment(StrokeAlignment::Inside)
        .build();
    for (mode, subtitle, area) in CARDS {
        let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(6))
            .into_styled(outline)
            .draw(frame);
        let middle = area.center().y;
        let name = Button::PickMode(mode).label();
        centred(&name, HEADING_FONT, ACCENT, middle - LINE_HEIGHT, frame);
        centred(subtitle, BODY_FONT, MUTED, middle + MARGIN / 2, frame);
    }
    if let Some(error) = error {
        body.paragraph(&chain(error), BAD, REFUSAL, frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_card_asks_for_its_own_mode() {
        for (mode, _, area) in CARDS {
            assert_eq!(at(area.center()), Some(Button::PickMode(mode)));
            assert_eq!(
                tapped(Some(NoSave::Locked), Target::Button(Button::PickMode(mode))),
                (None, Some(Request::ChooseMode(mode)))
            );
        }
    }

    #[test]
    fn the_cards_are_apart_and_below_the_subtitle() {
        let [(_, _, till), (_, _, wallet)] = CARDS;
        assert!(till.top_left.y >= SUBTITLE + LINE_HEIGHT);
        assert!(till.top_left.y + till.size.height.cast_signed() < wallet.top_left.y);
        assert_eq!(at(Point::new(MARGIN, till.top_left.y - 1)), None);
    }
}
