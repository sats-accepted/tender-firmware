//! Spec 01, the iteration loop: a frame as a PNG, through the one RGB565-to-RGB888 widening.

use std::io::Write;

use crate::frame::{Frame, HEIGHT, WIDTH};

/// Writes the frame as an 8-bit RGB PNG.
///
/// # Errors
/// The encoder's, including the writer's I/O errors.
pub fn write_png<W: Write>(frame: &Frame, out: W) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(out, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&frame.to_rgb888())?;
    writer.finish()
}
