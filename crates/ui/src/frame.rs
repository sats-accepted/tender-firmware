//! Spec 01, Rendering: the 320x480 RGB565 frame, in the panel's portrait orientation.

use core::convert::Infallible;

use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, OriginDimensions, Pixel, Point, Size};

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 480;
/// The pixels in a frame.
pub const PIXELS: usize = (WIDTH * HEIGHT) as usize;
const _: () = assert!(WIDTH <= u16::MAX as u32);
const _: () = assert!(HEIGHT <= u16::MAX as u32);

/// A rectangle inside the frame, its corners inclusive: `left <= right < WIDTH` and
/// `top <= bottom < HEIGHT`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Region {
    left: u16,
    top: u16,
    right: u16,
    bottom: u16,
}

impl Region {
    #[expect(clippy::cast_possible_truncation, reason = "WIDTH and HEIGHT fit u16")]
    pub(crate) const WHOLE: Self = Self {
        left: 0,
        top: 0,
        right: (WIDTH - 1) as u16,
        bottom: (HEIGHT - 1) as u16,
    };

    pub const fn left(self) -> u16 {
        self.left
    }

    pub const fn top(self) -> u16 {
        self.top
    }

    pub const fn right(self) -> u16 {
        self.right
    }

    pub const fn bottom(self) -> u16 {
        self.bottom
    }

    /// The smallest region holding both.
    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// One screenful of pixels, row by row from the top left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pixels: Box<[Rgb565]>,
}

impl Frame {
    /// A black frame.
    pub fn new() -> Self {
        Self {
            pixels: vec![Rgb565::BLACK; PIXELS].into_boxed_slice(),
        }
    }

    pub fn pixels(&self) -> &[Rgb565] {
        &self.pixels
    }

    /// The smallest region holding every pixel that differs from `sent`'s, if any does.
    pub(crate) fn changed(&self, sent: &Self) -> Option<Region> {
        self.rows()
            .zip(sent.rows())
            .zip(0..)
            .filter_map(|((row, was), y)| {
                let differs = |(now, was): (&Rgb565, &Rgb565)| now != was;
                let left = row.iter().zip(was).position(differs)?;
                let right = row.iter().zip(was).rposition(differs)?;
                #[expect(clippy::cast_possible_truncation, reason = "below WIDTH")]
                Some(Region {
                    left: left as u16,
                    top: y,
                    right: right as u16,
                    bottom: y,
                })
            })
            .reduce(Region::union)
    }

    /// The pixels inside `region`, row by row from its top left.
    pub(crate) fn pixels_in(&self, region: Region) -> impl Iterator<Item = Rgb565> + '_ {
        let columns = usize::from(region.left)..=usize::from(region.right);
        self.rows()
            .skip(usize::from(region.top))
            .take(usize::from(region.bottom - region.top) + 1)
            .flat_map(move |row| row.get(columns.clone()).unwrap_or_default().iter().copied())
    }

    fn rows(&self) -> impl Iterator<Item = &[Rgb565; WIDTH as usize]> {
        self.pixels.as_chunks().0.iter()
    }

    /// The frame as 8-bit RGB triples, each channel widened by repeating its high bits.
    pub fn to_rgb888(&self) -> Vec<u8> {
        self.pixels.iter().copied().flat_map(widen).collect()
    }

    fn index(point: Point) -> Option<usize> {
        let x = u32::try_from(point.x).ok().filter(|x| *x < WIDTH)?;
        let y = u32::try_from(point.y).ok().filter(|y| *y < HEIGHT)?;
        usize::try_from(y * WIDTH + x).ok()
    }
}

impl TryFrom<Vec<Rgb565>> for Frame {
    type Error = Vec<Rgb565>;

    /// The pixels, row by row, if there are exactly a frame's worth.
    fn try_from(pixels: Vec<Rgb565>) -> Result<Self, Self::Error> {
        if pixels.len() == PIXELS {
            Ok(Self {
                pixels: pixels.into_boxed_slice(),
            })
        } else {
            Err(pixels)
        }
    }
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

fn widen(color: Rgb565) -> [u8; 3] {
    let (r, g, b) = (color.r(), color.g(), color.b());
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for Frame {
    type Color = Rgb565;
    type Error = Infallible;

    /// Pixels outside the frame are clipped.
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        pixels
            .into_iter()
            .filter_map(|Pixel(point, color)| Some((Self::index(point)?, color)))
            .for_each(|(index, color)| {
                if let Some(pixel) = self.pixels.get_mut(index) {
                    *pixel = color;
                }
            });
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.pixels.fill(color);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widening_repeats_the_high_bits() {
        assert_eq!(
            [
                Rgb565::BLACK,
                Rgb565::WHITE,
                Rgb565::new(16, 32, 16),
                Rgb565::new(1, 1, 1)
            ]
            .map(widen),
            [[0, 0, 0], [255, 255, 255], [132, 130, 132], [8, 4, 8]]
        );
    }

    #[test]
    fn pixels_outside_the_frame_are_clipped() {
        let mut frame = Frame::new();
        let Ok(()) = frame.draw_iter(
            [
                Point::new(-1, 0),
                Point::new(0, -1),
                Point::new(320, 0),
                Point::new(0, 480),
            ]
            .map(|point| Pixel(point, Rgb565::WHITE)),
        );
        assert_eq!(frame, Frame::new());
    }

    fn with(points: &[Point]) -> Frame {
        let mut frame = Frame::new();
        let Ok(()) = frame.draw_iter(points.iter().map(|&point| Pixel(point, Rgb565::WHITE)));
        frame
    }

    #[test]
    fn a_frame_unchanged_has_no_changed_region() {
        assert_eq!(Frame::new().changed(&Frame::new()), None);
    }

    #[test]
    fn the_changed_region_is_the_smallest_holding_every_change() {
        let frame = with(&[Point::new(30, 5), Point::new(10, 7), Point::new(20, 9)]);
        assert_eq!(
            frame.changed(&Frame::new()),
            Some(Region {
                left: 10,
                top: 5,
                right: 30,
                bottom: 9
            })
        );
    }

    #[test]
    fn a_change_in_a_corner_reaches_the_frames_edge() {
        let corner = Point::new((WIDTH - 1).cast_signed(), (HEIGHT - 1).cast_signed());
        let frame = with(&[Point::zero(), corner]);
        assert_eq!(frame.changed(&Frame::new()), Some(Region::WHOLE));
    }

    #[test]
    fn the_pixels_in_a_region_are_its_rows_left_to_right() {
        let frame = with(&[Point::new(2, 1), Point::new(1, 2)]);
        let region = Region {
            left: 1,
            top: 1,
            right: 2,
            bottom: 2,
        };
        let (black, white) = (Rgb565::BLACK, Rgb565::WHITE);
        assert_eq!(
            frame.pixels_in(region).collect::<Vec<_>>(),
            [black, white, white, black]
        );
    }

    #[test]
    fn the_whole_frames_pixels_are_all_of_them() {
        let frame = with(&[Point::new(5, 5)]);
        assert!(
            frame
                .pixels_in(Region::WHOLE)
                .eq(frame.pixels().iter().copied())
        );
    }

    #[test]
    fn pixels_land_row_by_row() {
        let mut frame = Frame::new();
        let Ok(()) = frame.draw_iter([Pixel(Point::new(2, 1), Rgb565::WHITE)]);
        assert_eq!(
            frame
                .pixels()
                .iter()
                .position(|pixel| *pixel == Rgb565::WHITE),
            Some(322)
        );
    }
}
