//! Spec 01: the user interface's pure core. A view model and the screens drawn from it into a
//! 320x480 RGB565 frame, the same on the host and on the device; and, for the host, the frame
//! as a PNG.

mod amount;
pub mod dump;
mod frame;
mod image;
mod layout;
mod model;
mod sample;
mod status;
mod text;

pub use amount::Sats;
pub use frame::{Frame, HEIGHT, PIXELS, WIDTH};
pub use image::write_png;
pub use model::{Model, Network, Phase, Readings, Step, Synced};
pub use sample::{Sample, samples};

/// Draws the model's screen over the whole frame.
pub fn draw(model: &Model, frame: &mut Frame) {
    status::draw(model, frame);
}
