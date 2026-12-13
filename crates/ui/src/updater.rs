//! Spec 04, The update: the updater's screen.

use crate::button::Bar;
use crate::frame::Frame;
use crate::layout::{self, SUBTITLE, text, title};
use crate::style::{BODY_FONT, MUTED, WAIT};

/// What the updater is doing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Updater {
    Starting,
    /// Until the board is reset.
    Stopped {
        why: String,
    },
}

/// Draws the updater's screen over the whole frame.
pub fn draw(updater: &Updater, frame: &mut Frame) {
    let body = layout::screen("updater", Bar::Empty, frame);
    match updater {
        Updater::Starting => {
            title("Starting", WAIT, frame);
            text("checking the node", BODY_FONT, MUTED, SUBTITLE, frame);
        }
        Updater::Stopped { why } => body.failure("Stopped", why, frame),
    }
}

/// One of each state the updater's screen draws, with the name its golden PNG goes by.
#[must_use]
pub fn samples() -> [(&'static str, Updater); 2] {
    [
        ("updater-starting", Updater::Starting),
        (
            "updater-stopped",
            Updater::Stopped {
                why: "the node did not start the last time, so it is not started again".to_owned(),
            },
        ),
    ]
}
