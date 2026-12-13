//! Spec 04, The update: the updater's screen.

use emlit_update::Version;

use crate::button::Bar;
use crate::frame::Frame;
use crate::layout::{self, BODY, LINE_HEIGHT, SUBTITLE, text, title};
use crate::style::{BODY_FONT, GOOD, HEADING_FONT, MUTED, TEXT, WAIT};

/// What the updater is doing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Updater {
    /// Reading the node's slot and the card.
    Checking,
    /// The card holds an update it would install.
    Found(Found),
    /// Nothing to install, so it goes on to the node.
    Refused {
        why: String,
    },
    Starting,
    /// Until the board is reset.
    Stopped {
        why: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Found {
    /// None if the node's slot holds no node that verifies.
    pub installed: Option<Version>,
    pub offered: Version,
    /// Of the offered image.
    pub sha256: [u8; 32],
}

/// Draws the updater's screen over the whole frame.
pub fn draw(updater: &Updater, frame: &mut Frame) {
    let body = layout::screen("updater", Bar::Empty, frame);
    match updater {
        Updater::Checking => doing("Checking", "the node and the card", frame),
        Updater::Found(found) => found.draw(frame),
        Updater::Refused { why } => {
            title("Nothing to install", WAIT, frame);
            body.paragraph(why, TEXT, SUBTITLE, frame);
        }
        Updater::Starting => doing("Starting", "the node", frame),
        Updater::Stopped { why } => body.failure("Stopped", why, frame),
    }
}

fn doing(heading: &str, what: &str, frame: &mut Frame) {
    title(heading, WAIT, frame);
    text(what, BODY_FONT, MUTED, SUBTITLE, frame);
}

impl Found {
    fn draw(&self, frame: &mut Frame) {
        title("Update found", GOOD, frame);
        let installed = self
            .installed
            .map_or_else(|| "none".to_owned(), |version| version.to_string());
        let row = |row: i32| BODY + 40 + row * LINE_HEIGHT;
        text(
            &format!("installed  {installed}"),
            BODY_FONT,
            MUTED,
            row(0),
            frame,
        );
        text(
            &format!("on the card  {}", self.offered),
            BODY_FONT,
            TEXT,
            row(1),
            frame,
        );
        text(
            "SHA-256 of the one on the card",
            BODY_FONT,
            MUTED,
            row(4),
            frame,
        );
        let (pairs, _) = self.sha256.as_chunks::<2>();
        pairs
            .chunks(4)
            .map(|pairs| {
                let groups = pairs
                    .iter()
                    .map(|&pair| format!("{:04x}", u16::from_be_bytes(pair)));
                groups.collect::<Vec<_>>().join(" ")
            })
            .zip(0..)
            .for_each(|(line, at)| text(&line, HEADING_FONT, TEXT, row(5) + 8 + at * 24, frame));
    }
}

/// One of each state the updater's screen draws, with the name its golden PNG goes by.
#[must_use]
pub fn samples() -> [(&'static str, Updater); 6] {
    let found = |installed| {
        Updater::Found(Found {
            installed,
            offered: Version::new(0, 2, 0),
            sha256: core::array::from_fn(|at| u8::try_from(at * 7 % 256).unwrap_or_default()),
        })
    };
    [
        ("updater-checking", Updater::Checking),
        ("updater-found", found(Some(Version::new(0, 1, 3)))),
        ("updater-found-over-none", found(None)),
        (
            "updater-refused",
            Updater::Refused {
                why: "opening EMLIT/UPDATE.BIN on the card: No such file or directory".to_owned(),
            },
        ),
        ("updater-starting", Updater::Starting),
        (
            "updater-stopped",
            Updater::Stopped {
                why: "the node did not start the last time, so it is not started again".to_owned(),
            },
        ),
    ]
}
