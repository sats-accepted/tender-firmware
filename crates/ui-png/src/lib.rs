//! Spec 01, the iteration loop: a frame as a PNG, through the one RGB565-to-RGB888 widening.

use std::io::Write;

use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use emlit_ui::{Frame, HEIGHT, WIDTH};

/// Writes the frame as an 8-bit RGB PNG.
pub fn write_png<W: Write>(frame: &Frame, out: W) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(out, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&to_rgb888(frame))?;
    writer.finish()
}

/// The frame as 8-bit RGB triples, each channel widened by repeating its high bits.
pub fn to_rgb888(frame: &Frame) -> Vec<u8> {
    frame.pixels().iter().copied().flat_map(widen).collect()
}

fn widen(color: Rgb565) -> [u8; 3] {
    let (r, g, b) = (color.r(), color.g(), color.b());
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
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
}
