//! Spec 01, Buttons, taps, and spinners: the spinner a waiting screen shows, dots stepping round.

use core::time::Duration;

use embedded_graphics::Drawable;
use embedded_graphics::geometry::Dimensions;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{DrawTarget, Point, Primitive, Size};
use embedded_graphics::primitives::{Circle, PrimitiveStyle, Rectangle};

use crate::frame::{Frame, Region};
use crate::model::Time;
use crate::style::{BACKGROUND, FAINT, MUTED, WAIT};

/// How long the spinner rests on each step.
pub const STEP: Duration = Duration::from_millis(125);
const STEPS: u8 = 8;
/// The dots' centres from the ring's, clockwise from the top: radius 14, the diagonals at 14/√2.
const DOTS: [Point; STEPS as usize] = [
    Point::new(0, -14),
    Point::new(10, -10),
    Point::new(14, 0),
    Point::new(10, 10),
    Point::new(0, 14),
    Point::new(-10, 10),
    Point::new(-14, 0),
    Point::new(-10, -10),
];
const DOT: u32 = 7;
/// The square the spinner draws in, around its centre.
const SIDE: u32 = 40;

/// The step the spinner is on: the dot at the head.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Spinner(u8);

impl Spinner {
    /// The step at `now`, so every spinner shown at one time is on the same step.
    #[must_use]
    pub fn at(now: Time) -> Self {
        let step = now.0.as_millis() / STEP.as_millis() % u128::from(STEPS);
        #[expect(clippy::cast_possible_truncation, reason = "below STEPS")]
        Self(step as u8)
    }

    const fn color_at(self, at: u8) -> Rgb565 {
        match (self.0 + STEPS - at) % STEPS {
            0 => WAIT,
            1 | 2 => MUTED,
            _ => FAINT,
        }
    }

    /// Clears its square around `centre` and draws the ring, the head brightest.
    pub(crate) fn draw(self, centre: Point, frame: &mut Frame) {
        let Ok(()) = frame.fill_solid(&area(centre), BACKGROUND);
        DOTS.iter().zip(0..STEPS).for_each(|(&dot, at)| {
            let Ok(()) = Circle::with_center(centre + dot, DOT)
                .into_styled(PrimitiveStyle::with_fill(self.color_at(at)))
                .draw(frame);
        });
    }
}

/// The smallest region holding the dots whose colour differs between `from` and `to` around
/// `centre`; `None` if none does or one lies off the frame.
pub(crate) fn changed_region(centre: Point, from: Spinner, to: Spinner) -> Option<Region> {
    DOTS.iter()
        .zip(0..STEPS)
        .filter(|&(_, at)| from.color_at(at) != to.color_at(at))
        .try_fold(None, |union: Option<Region>, (&dot, _)| {
            let bounds = Circle::with_center(centre + dot, DOT).bounding_box();
            let corner = bounds.bottom_right()?;
            let square = Region::from_bounds(
                u16::try_from(bounds.top_left.x).ok()?,
                u16::try_from(bounds.top_left.y).ok()?,
                u16::try_from(corner.x).ok()?,
                u16::try_from(corner.y).ok()?,
            )?;
            Some(Some(union.map_or(square, |union| union.union(square))))
        })?
}

/// The square a spinner centred on `centre` draws in.
pub(crate) fn area(centre: Point) -> Rectangle {
    Rectangle::with_center(centre, Size::new_equal(SIDE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spinner_steps_every_125_ms_and_comes_round_in_a_second() {
        let at = |millis| Spinner::at(Time(Duration::from_millis(millis)));
        assert_eq!(at(0), at(124));
        assert_ne!(at(124), at(125));
        assert_eq!(at(0), at(1_000));
        assert!((0..8).all(|step| (step + 1..8).all(|later| at(step * 125) != at(later * 125))));
    }

    #[test]
    fn the_changed_region_holds_every_pixel_a_step_changes() {
        let centre = Point::new(100, 100);
        let drawn = |step| {
            let mut frame = Frame::new();
            Spinner(step).draw(centre, &mut frame);
            frame
        };
        for from in 0..STEPS {
            for to in 0..STEPS {
                let changed = drawn(to).changed(&drawn(from));
                let region = changed_region(centre, Spinner(from), Spinner(to));
                assert_eq!(changed.is_some(), region.is_some(), "{from} -> {to}");
                assert!(
                    changed
                        .zip(region)
                        .is_none_or(|(changed, region)| region.union(changed) == region),
                    "{from} -> {to}"
                );
            }
        }
    }

    #[test]
    fn every_dot_is_inside_the_square() {
        let centre = Point::new(100, 100);
        assert!(DOTS.iter().all(|&dot| {
            let bounds = Circle::with_center(centre + dot, DOT).bounding_box();
            area(centre).contains(bounds.top_left)
                && bounds
                    .bottom_right()
                    .is_some_and(|corner| area(centre).contains(corner))
        }));
    }
}
