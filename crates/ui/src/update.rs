//! Spec 01, Rendering and backer boundary: what of a frame goes to the panel, the whole frame first
//! and then either the smallest rectangle holding what changed or an explicit `patch` region.

use embedded_graphics::pixelcolor::Rgb565;

use crate::frame::{Frame, Region};

/// A frame and the region of it to send the panel.
#[derive(Clone, Copy, Debug)]
pub struct Update<'a> {
    frame: &'a Frame,
    region: Region,
}

impl<'a> Update<'a> {
    /// All of `frame`.
    pub const fn whole(frame: &'a Frame) -> Self {
        Self {
            frame,
            region: Region::WHOLE,
        }
    }

    pub const fn region(&self) -> Region {
        self.region
    }

    /// The pixels inside the region, row by row from its top left.
    pub fn pixels(&self) -> impl Iterator<Item = Rgb565> + 'a {
        self.frame.pixels_in(self.region)
    }
}

/// The frame being drawn and the one last sent, both allocated up front.
#[derive(Debug, Default)]
pub struct Frames {
    drawn: Frame,
    sent: Frame,
    any_sent: bool,
}

impl Frames {
    /// The frame to draw the next screen into, every pixel of it, as its contents are stale.
    pub fn drawn(&mut self) -> &mut Frame {
        &mut self.drawn
    }

    /// The frame last taken as sent, which the panel shows only once it has taken that update.
    pub const fn sent(&self) -> &Frame {
        &self.sent
    }

    /// Makes the next update the whole frame, so a woken panel is sent one, and lit, even if
    /// nothing changed while it slept.
    pub const fn invalidate(&mut self) {
        self.any_sent = false;
    }

    /// Whether a full frame has been sent since creation or the last [`Self::invalidate`].
    pub(crate) const fn has_sent(&self) -> bool {
        self.any_sent
    }

    /// Updates `sent` in place when a full frame has already been sent, returning `region` without
    /// diffing the whole frame. Precondition: `draw` modifies only pixels within `region`.
    pub(crate) fn patch(
        &mut self,
        region: Region,
        draw: impl FnOnce(&mut Frame),
    ) -> Option<Update<'_>> {
        if !self.any_sent {
            return None;
        }
        draw(&mut self.sent);
        Some(Update {
            frame: &self.sent,
            region,
        })
    }

    /// What takes the panel from the frame last sent to the one drawn, taking it as sent: the
    /// whole frame the first time, else the smallest rectangle holding what changed, if any.
    /// An update the panel did not take leaves later ones wrong: after one, drop the frames.
    pub fn update(&mut self) -> Option<Update<'_>> {
        let region = if self.any_sent {
            self.drawn.changed(&self.sent)?
        } else {
            Region::WHOLE
        };
        core::mem::swap(&mut self.drawn, &mut self.sent);
        self.any_sent = true;
        Some(Update {
            frame: &self.sent,
            region,
        })
    }
}

#[cfg(test)]
mod tests {
    use embedded_graphics::pixelcolor::RgbColor;
    use embedded_graphics::prelude::{DrawTarget, Pixel, Point};

    use super::*;

    fn dot(frames: &mut Frames, at: Point) {
        let Ok(()) = frames.drawn().clear(Rgb565::BLACK);
        let Ok(()) = frames.drawn().draw_iter([Pixel(at, Rgb565::WHITE)]);
    }

    #[test]
    fn the_first_update_is_the_whole_frame_even_unchanged_from_black() {
        let mut frames = Frames::default();
        let update = frames.update().map(|update| update.region());
        assert_eq!(update, Some(Region::WHOLE));
    }

    #[test]
    fn a_frame_unchanged_since_the_last_sent_updates_nothing() {
        let mut frames = Frames::default();
        dot(&mut frames, Point::new(3, 4));
        let _ = frames.update();
        dot(&mut frames, Point::new(3, 4));
        assert!(frames.update().is_none());
    }

    #[test]
    fn a_later_update_is_the_rectangle_that_changed_with_the_drawn_pixels() {
        let mut frames = Frames::default();
        dot(&mut frames, Point::new(3, 4));
        let _ = frames.update();
        dot(&mut frames, Point::new(5, 4));
        let update = frames.update();
        assert_eq!(
            update.map(|update| update.pixels().collect::<Vec<_>>()),
            Some(vec![Rgb565::BLACK, Rgb565::BLACK, Rgb565::WHITE])
        );
    }

    #[test]
    fn an_update_after_invalidating_is_the_whole_frame_even_unchanged() {
        let mut frames = Frames::default();
        dot(&mut frames, Point::new(3, 4));
        let _ = frames.update();
        dot(&mut frames, Point::new(3, 4));
        frames.invalidate();
        let update = frames.update().map(|update| update.region());
        assert_eq!(update, Some(Region::WHOLE));
    }

    #[test]
    fn each_update_is_against_the_frame_last_sent() {
        let mut frames = Frames::default();
        dot(&mut frames, Point::new(3, 4));
        let _ = frames.update();
        dot(&mut frames, Point::new(5, 4));
        let _ = frames.update();
        dot(&mut frames, Point::new(5, 4));
        assert!(frames.update().is_none());
    }

    #[test]
    fn the_frame_sent_is_the_one_last_drawn_and_not_the_one_before() {
        let mut frames = Frames::default();
        dot(&mut frames, Point::new(3, 4));
        let _ = frames.update();
        dot(&mut frames, Point::new(5, 4));
        let _ = frames.update();
        let mut expected = Frames::default();
        dot(&mut expected, Point::new(5, 4));
        assert_eq!(frames.sent(), &expected.drawn);
    }

    #[test]
    fn patch_requires_a_sent_frame_and_updates_sent_in_place() {
        let mut frames = Frames::default();
        let region = Region::from_bounds(3, 4, 5, 4).expect("valid region");
        assert!(frames.patch(region, |_| {}).is_none());
        dot(&mut frames, Point::new(3, 4));
        let _ = frames.update();
        let update = frames.patch(region, |frame| {
            let Ok(()) = frame.draw_iter([Pixel(Point::new(5, 4), Rgb565::WHITE)]);
        });
        assert_eq!(update.map(|u| u.region()), Some(region));
        assert_eq!(
            update.map(|u| u.pixels().collect::<Vec<_>>()),
            Some(vec![Rgb565::WHITE, Rgb565::BLACK, Rgb565::WHITE])
        );
        frames.invalidate();
        assert!(frames.patch(region, |_| {}).is_none());
    }
}
