//! Spec 01, Rendering: the 320x480 RGB565 frame, in the panel's portrait orientation.

use core::convert::Infallible;

use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, OriginDimensions, Pixel, Point, Size};

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 480;
/// The pixels in a frame.
pub const PIXELS: usize = (WIDTH * HEIGHT) as usize;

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
