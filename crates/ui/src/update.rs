//! Spec 01, Rendering and backer boundary: what of a frame goes to the panel, the whole frame first
//! and then either the smallest rectangle holding what changed or an explicit `patch` region.

use crate::frame::{BePacker, Frame, Region};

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

    /// Streams the region's pixels as big-endian RGB565 bytes into caller-provided buffers.
    pub fn be_packer(&self) -> BePacker<'a> {
        self.frame.be_packer(self.region)
    }

    #[cfg(test)]
    fn pixels(&self) -> impl Iterator<Item = embedded_graphics::pixelcolor::Rgb565> + 'a {
        self.frame.pixels_in(self.region)
    }
}

/// Buffer slot for a 2-deep alternating DMA transfer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    const fn flip(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

/// 2-deep FIFO transfer queue driven by [`stream_double_buffered`].
/// Contract: `wait_one` pops one completed entry whenever one is queued, even on `Err`.
pub trait TransferQueue {
    type Error;

    /// Packs the next chunk from `packer` into `slot` and queues it; returns `Ok(false)` at EOF.
    fn fill_and_queue(
        &mut self,
        slot: Slot,
        packer: &mut BePacker<'_>,
    ) -> Result<bool, Self::Error>;

    /// Waits for and pops the oldest queued transaction.
    fn wait_one(&mut self) -> Result<(), Self::Error>;
}

/// Streams all bytes from `packer` through a 2-deep alternating A/B queue, draining every queued
/// entry before returning and preserving the first error.
pub fn stream_double_buffered<Q: TransferQueue>(
    mut packer: BePacker<'_>,
    queue: &mut Q,
) -> Result<(), Q::Error> {
    let mut slot = Slot::A;
    let mut queued: u8 = 0;
    let mut first_err: Option<Q::Error> = None;

    loop {
        match queue.fill_and_queue(slot, &mut packer) {
            Err(err) => {
                first_err = Some(err);
                break;
            }
            Ok(false) => break,
            Ok(true) => {
                queued += 1;
                if queued == 2 {
                    match queue.wait_one() {
                        Err(err) => {
                            queued -= 1;
                            first_err = Some(err);
                            break;
                        }
                        Ok(()) => queued -= 1,
                    }
                }
                slot = slot.flip();
            }
        }
    }

    while queued > 0 {
        let step = queue.wait_one();
        queued -= 1;
        if first_err.is_none()
            && let Err(err) = step
        {
            first_err = Some(err);
        }
    }

    match first_err {
        None => Ok(()),
        Some(err) => Err(err),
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

    /// As [`Self::patch`], with nothing to send if `draw` returns false. Precondition: `draw`
    /// modifies only pixels within `region`, and none when it returns false.
    pub(crate) fn try_patch(
        &mut self,
        region: Region,
        draw: impl FnOnce(&mut Frame) -> bool,
    ) -> Option<Update<'_>> {
        (self.any_sent && draw(&mut self.sent)).then_some(Update {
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
    use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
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

    #[test]
    fn be_packer_matches_pixels_across_region_shapes_and_buffer_sizes() {
        use embedded_graphics::pixelcolor::raw::{RawData, RawU16};

        let mut frame = Frame::default();
        for y in 0..480_i32 {
            for x in 0..320_i32 {
                let raw = u16::try_from((y * 37 + x * 13) & 0xFFFF).expect("fits u16");
                let Ok(()) =
                    frame.draw_iter([Pixel(Point::new(x, y), Rgb565::from(RawU16::new(raw)))]);
            }
        }
        let regions = [
            Region::from_bounds(0, 0, 0, 0).expect("1x1"),
            Region::from_bounds(17, 29, 19, 31).expect("3x3"),
            Region::from_bounds(0, 100, 318, 100).expect("319x1"),
            Region::from_bounds(5, 10, 35, 30).expect("31x21"),
            Region::from_bounds(0, 10, 319, 25).expect("full-width band"),
            Region::WHOLE,
        ];
        for region in regions {
            let expected: Vec<u8> = frame
                .pixels_in(region)
                .flat_map(|px| RawU16::from(px).into_inner().to_be_bytes())
                .collect();
            for chunk_len in [2, 3, 17, 16_384] {
                let mut packer = frame.be_packer(region);
                let mut got = Vec::new();
                let mut buf = vec![0_u8; chunk_len];
                loop {
                    let n = packer.fill(&mut buf);
                    if n == 0 {
                        break;
                    }
                    assert_eq!(n % 2, 0);
                    got.extend_from_slice(&buf[..n]);
                }
                assert_eq!(got, expected, "region={region:?} chunk_len={chunk_len}");
            }
            let mut packer = frame.be_packer(region);
            let mut tiny = [0_u8; 1];
            assert_eq!(packer.fill(&mut tiny), 0);
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum FakeErr {
        Drain(usize),
        Queue(usize),
        SlotInFlight(Slot),
        Wait(usize),
    }

    struct FakeQueue {
        chunk_bytes: usize,
        fail_queue_at: Option<usize>,
        fail_wait_at: Option<usize>,
        in_flight: std::collections::VecDeque<Slot>,
        out: Vec<u8>,
        queue_calls: usize,
        wait_calls: usize,
    }

    impl FakeQueue {
        fn new(chunk_bytes: usize) -> Self {
            Self {
                chunk_bytes,
                fail_queue_at: None,
                fail_wait_at: None,
                in_flight: std::collections::VecDeque::new(),
                out: Vec::new(),
                queue_calls: 0,
                wait_calls: 0,
            }
        }
    }

    impl TransferQueue for FakeQueue {
        type Error = FakeErr;

        fn fill_and_queue(
            &mut self,
            slot: Slot,
            packer: &mut BePacker<'_>,
        ) -> Result<bool, Self::Error> {
            if self.in_flight.contains(&slot) {
                return Err(FakeErr::SlotInFlight(slot));
            }
            let mut buf = vec![0_u8; self.chunk_bytes];
            let n = packer.fill(&mut buf);
            if n == 0 {
                return Ok(false);
            }
            self.queue_calls += 1;
            if self.fail_queue_at == Some(self.queue_calls) {
                return Err(FakeErr::Queue(self.queue_calls));
            }
            self.in_flight.push_back(slot);
            assert!(self.in_flight.len() <= 2);
            self.out.extend_from_slice(&buf[..n]);
            Ok(true)
        }

        fn wait_one(&mut self) -> Result<(), Self::Error> {
            assert!(self.in_flight.pop_front().is_some());
            self.wait_calls += 1;
            if self.fail_wait_at == Some(self.wait_calls) {
                return Err(if self.in_flight.is_empty() {
                    FakeErr::Drain(self.wait_calls)
                } else {
                    FakeErr::Wait(self.wait_calls)
                });
            }
            Ok(())
        }
    }

    #[test]
    fn double_buffered_stream_drains_and_keeps_first_error_across_failure_points() {
        let frame = Frame::default();
        let region = Region::from_bounds(0, 0, 9, 9).expect("10x10 = 200 B");

        let mut ok = FakeQueue::new(32);
        assert_eq!(
            stream_double_buffered(frame.be_packer(region), &mut ok),
            Ok(())
        );
        assert_eq!(ok.out.len(), 200);
        assert!(ok.in_flight.is_empty());

        let mut q1 = FakeQueue::new(32);
        q1.fail_queue_at = Some(1);
        assert_eq!(
            stream_double_buffered(frame.be_packer(region), &mut q1),
            Err(FakeErr::Queue(1))
        );
        assert!(q1.in_flight.is_empty());

        let mut q2 = FakeQueue::new(32);
        q2.fail_queue_at = Some(2);
        q2.fail_wait_at = Some(1);
        assert_eq!(
            stream_double_buffered(frame.be_packer(region), &mut q2),
            Err(FakeErr::Queue(2))
        );
        assert!(q2.in_flight.is_empty());
        assert_eq!(q2.wait_calls, 1);

        let mut w1 = FakeQueue::new(32);
        w1.fail_wait_at = Some(1);
        assert_eq!(
            stream_double_buffered(frame.be_packer(region), &mut w1),
            Err(FakeErr::Wait(1))
        );
        assert!(w1.in_flight.is_empty());
        assert_eq!(w1.wait_calls, 2);

        let mut d_last = FakeQueue::new(32);
        d_last.fail_wait_at = Some(7);
        assert_eq!(
            stream_double_buffered(frame.be_packer(region), &mut d_last),
            Err(FakeErr::Drain(7))
        );
        assert!(d_last.in_flight.is_empty());
        assert_eq!(d_last.wait_calls, 7);
    }
}
