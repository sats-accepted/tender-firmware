//! Spec 01: the user interface's pure core. A view model and the screens drawn from it into a
//! 320x480 RGB565 frame, the same on the host and on the device; and, for the host, the frame
//! as a PNG.

mod address;
mod amount;
mod button;
pub mod dump;
mod frame;
mod image;
mod layout;
mod model;
mod receive;
mod sample;
mod status;
mod text;
mod touch;

pub use address::{Address, ParseAddressError};
pub use amount::Sats;
pub use button::Button;
pub use embedded_graphics::prelude::Point;
pub use frame::{Frame, HEIGHT, PIXELS, WIDTH};
pub use image::write_png;
pub use model::{Model, Network, Phase, Readings, Receive, Screen, Step, Synced};
pub use sample::{Sample, address as sample_address, samples};
pub use touch::Touch;

/// Draws the model's screen, and its button, over the whole frame.
pub fn draw(model: &Model, frame: &mut Frame) {
    let network = model.network;
    let button = Button::on(model);
    // Where wrapped text ends: clear of the button, if the screen has one.
    let bottom = button.map_or(layout::BOTTOM, |_| button::ABOVE);
    match &model.phase {
        Phase::Halted { error } => status::halted(network, error, bottom, frame),
        Phase::Running {
            screen: Screen::Receive(receive),
            ..
        } => receive::draw(network, receive, bottom, frame),
        Phase::Running {
            readings,
            screen: Screen::Status,
        } => status::running(network, readings, frame),
        Phase::Starting(step) => status::starting(network, *step, frame),
    }
    if let Some(button) = button {
        button.draw(frame);
    }
}
