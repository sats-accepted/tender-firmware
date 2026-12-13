//! Spec 04, The update: the updater's screen.

use core::ops::ControlFlow;
use core::time::Duration;

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use emlit_update::Version;

use crate::button::{Bar, Button};
use crate::frame::Frame;
use crate::layout::{self, BODY, Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, text, title};
use crate::style::{ACCENT, BODY_FONT, GOOD, HEADING_FONT, MUTED, TEXT, WAIT};
use crate::touch::Touch;

/// How long the confirm screen waits for a tap when it has a node to go back to (spec 04, The
/// update).
pub const CONFIRM_WITHIN: Duration = Duration::from_secs(300);

/// What the updater is doing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Updater {
    /// Reading the node's slot and the card.
    Checking,
    /// The card holds an update it would install, waiting for Install or Cancel.
    Confirm(Confirm),
    Installing(Installing),
    /// Nothing to install, or no way to confirm it, so it goes on to the node.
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
    /// Of the offered image, the hash its signature covers.
    pub sha256: [u8; 32],
}

/// The confirm screen. Times are since the updater started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Confirm {
    found: Found,
    wait: Wait,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Wait {
    /// Ends at `ends`, `left` whole seconds away, rounded up, as the screen shows it.
    Limited { ends: Duration, left: u64 },
    /// There is no node to go back to.
    Unlimited,
}

/// Installing `offered`, `percent` of the way through `stage`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Installing {
    offered: Version,
    percent: u64,
    stage: Stage,
}

/// A part of an install (spec 04, The update, steps 5 to 8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    /// Reading the slot back.
    Checking,
    /// Erasing `otadata`, before the node's slot is touched.
    Clearing,
    Erasing,
    Writing,
}

impl Installing {
    /// `done` of the stage's `of` bytes, which changes the screen once a percent; a stage of no
    /// bytes is done.
    #[must_use]
    pub fn new(offered: Version, stage: Stage, done: u64, of: u64) -> Self {
        Self {
            offered,
            percent: done
                .min(of)
                .saturating_mul(100)
                .checked_div(of)
                .unwrap_or(100),
            stage,
        }
    }

    fn draw(self, body: Body, frame: &mut Frame) {
        title(&format!("Installing {}", self.offered), WAIT, frame);
        let doing = match self.stage {
            Stage::Checking => "checking the image as written",
            Stage::Clearing => "clearing the boot selection",
            Stage::Erasing => "erasing the node's slot",
            Stage::Writing => "writing the image from the card",
        };
        text(doing, BODY_FONT, MUTED, SUBTITLE, frame);
        let bar = Rectangle::new(Point::new(MARGIN, BAR_TOP), Size::new(LINE, BAR_HEIGHT));
        let Ok(()) = bar
            .into_styled(PrimitiveStyle::with_stroke(ACCENT, 2))
            .draw(frame);
        let filled = u32::try_from(self.percent).map_or(LINE, |percent| LINE * percent / 100);
        let Ok(()) = Rectangle::new(bar.top_left, Size::new(filled, BAR_HEIGHT))
            .into_styled(PrimitiveStyle::with_fill(ACCENT))
            .draw(frame);
        let below = BAR_TOP + BAR_HEIGHT.cast_signed() + 8;
        text(
            &format!("{} %", self.percent),
            BODY_FONT,
            TEXT,
            below,
            frame,
        );
        let warning = match self.stage {
            Stage::Checking => Some("A reset now leaves no node, and the updater starts over."),
            Stage::Clearing => None,
            Stage::Erasing | Stage::Writing => {
                Some("Keep the card in. A reset now leaves no node, and the updater starts over.")
            }
        };
        if let Some(warning) = warning {
            body.paragraph(warning, MUTED, below + 3 * LINE_HEIGHT, frame);
        }
    }
}

const BAR_TOP: i32 = SUBTITLE + 40;
const BAR_HEIGHT: u32 = 16;

/// One read of the touch controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Read {
    /// Skipped: the touch stays as it was, so a failed read never lifts a finger that is down.
    Failed,
    /// Where the finger is, `None` if lifted.
    Sample(Option<Point>),
}

/// How the confirm screen ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    Cancel,
    Install,
    /// No tap within [`CONFIRM_WITHIN`], which counts as Cancel.
    Timeout,
}

impl Confirm {
    /// Shown at `now`, ending as Cancel [`CONFIRM_WITHIN`] later without a tap.
    #[must_use]
    pub fn limited(found: Found, now: Duration) -> Self {
        let ends = now.saturating_add(CONFIRM_WITHIN);
        Self {
            found,
            wait: Wait::Limited {
                ends,
                left: seconds_left(ends, now),
            },
        }
    }

    /// Waiting however long, as there is no node to go back to.
    #[must_use]
    pub const fn unlimited(found: Found) -> Self {
        Self {
            found,
            wait: Wait::Unlimited,
        }
    }

    /// The screen at `now`, or how it ended if its time ran out.
    pub fn ticked(self, now: Duration) -> ControlFlow<Choice, Self> {
        match self.wait {
            Wait::Limited { ends, .. } if now >= ends => ControlFlow::Break(Choice::Timeout),
            Wait::Limited { .. } | Wait::Unlimited => ControlFlow::Continue(self.at(now)),
        }
    }

    /// The screen and the touch after the finger was read at `now`, or how the screen ended: by
    /// its time running out, which a tap read at or after it does not undo, or by a tap.
    pub fn read(
        self,
        touch: Touch<Choice>,
        read: Read,
        now: Duration,
    ) -> ControlFlow<Choice, (Self, Touch<Choice>)> {
        let confirm = self.ticked(now)?;
        match read {
            Read::Failed => ControlFlow::Continue((confirm, touch)),
            Read::Sample(sample) => match touch.sampled_on(at, sample) {
                (_, Some(choice)) => ControlFlow::Break(choice),
                (touch, None) => ControlFlow::Continue((confirm, touch)),
            },
        }
    }

    /// The screen as it shows at `now`, ended or not.
    fn at(self, now: Duration) -> Self {
        match self.wait {
            Wait::Limited { ends, .. } => Self {
                wait: Wait::Limited {
                    ends,
                    left: seconds_left(ends, now),
                },
                ..self
            },
            Wait::Unlimited => self,
        }
    }

    fn draw(&self, frame: &mut Frame) {
        title("Update found", GOOD, frame);
        let found = self.found;
        let installed = found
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
            &format!("on the card  {}", found.offered),
            BODY_FONT,
            TEXT,
            row(1),
            frame,
        );
        text("SHA-256 of the image", BODY_FONT, MUTED, row(4), frame);
        let (pairs, _) = found.sha256.as_chunks::<2>();
        let hash = row(5) + 8;
        pairs
            .chunks(4)
            .map(|pairs| {
                let groups = pairs
                    .iter()
                    .map(|&pair| format!("{:04x}", u16::from_be_bytes(pair)));
                groups.collect::<Vec<_>>().join(" ")
            })
            .zip(0..)
            .for_each(|(line, at)| text(&line, HEADING_FONT, TEXT, hash + at * HASH_ROW, frame));
        if let Wait::Limited { left, .. } = self.wait {
            text(
                &format!("cancelled in {}:{:02} without a tap", left / 60, left % 60),
                BODY_FONT,
                MUTED,
                hash + 4 * HASH_ROW + 16,
                frame,
            );
        }
    }
}

/// From the top of one line of the hash to the next.
const HASH_ROW: i32 = 24;
const BAR: Bar = Bar::two(Button::Cancel, Button::Install);

/// What a press at `point` chooses, if it lands on one of the screen's buttons.
fn at(point: Point) -> Option<Choice> {
    BAR.at(point).and_then(|button| match button {
        Button::Cancel => Some(Choice::Cancel),
        Button::Install => Some(Choice::Install),
        _ => None,
    })
}

/// Whole seconds from `now` to `ends`, rounded up.
fn seconds_left(ends: Duration, now: Duration) -> u64 {
    let left = ends.saturating_sub(now);
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

/// Draws the updater's screen over the whole frame.
pub fn draw(updater: &Updater, frame: &mut Frame) {
    let bar = if matches!(updater, Updater::Confirm(_)) {
        BAR
    } else {
        Bar::Empty
    };
    let body = layout::screen("updater", bar, frame);
    match updater {
        Updater::Checking => doing("Checking", "the node and the card", frame),
        Updater::Confirm(confirm) => confirm.draw(frame),
        Updater::Installing(installing) => installing.draw(body, frame),
        Updater::Refused { why } => {
            title("Not installing", WAIT, frame);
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

/// One of each state the updater's screen draws, with the name its golden PNG goes by.
#[must_use]
pub fn samples() -> [(&'static str, Updater); 11] {
    let offered = Version::new(0, 2, 0);
    let found = |installed| Found {
        installed,
        offered,
        sha256: [
            0, 7, 14, 21, 28, 35, 42, 49, 56, 63, 70, 77, 84, 91, 98, 105, 112, 119, 126, 133, 140,
            147, 154, 161, 168, 175, 182, 189, 196, 203, 210, 217,
        ],
    };
    let installed = found(Some(Version::new(0, 1, 3)));
    let limited = Confirm::limited(installed, Duration::ZERO);
    let later = limited.at(Duration::from_millis(60_500));
    [
        ("updater-checking", Updater::Checking),
        ("updater-confirm", Updater::Confirm(limited)),
        ("updater-confirm-later", Updater::Confirm(later)),
        (
            "updater-confirm-over-none",
            Updater::Confirm(Confirm::unlimited(found(None))),
        ),
        (
            "updater-installing-clearing",
            Updater::Installing(Installing::new(offered, Stage::Clearing, 0, 1)),
        ),
        (
            "updater-installing-erasing",
            Updater::Installing(Installing::new(offered, Stage::Erasing, 0, 1)),
        ),
        (
            "updater-installing-writing",
            Updater::Installing(Installing::new(offered, Stage::Writing, 37, 100)),
        ),
        (
            "updater-installing-checking",
            Updater::Installing(Installing::new(offered, Stage::Checking, 1, 1)),
        ),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::{LEFT, RIGHT};

    const FOUND: Found = Found {
        installed: Some(Version::new(0, 1, 3)),
        offered: Version::new(0, 2, 0),
        sha256: [0; 32],
    };
    const SHOWN: Duration = Duration::from_secs(12);
    /// [`CONFIRM_WITHIN`] after [`SHOWN`].
    const ENDS: Duration = Duration::from_secs(312);

    fn left(confirm: Confirm) -> Option<u64> {
        match confirm.wait {
            Wait::Limited { left, .. } => Some(left),
            Wait::Unlimited => None,
        }
    }

    /// How the screen ends as the finger is read at each of `samples` in turn, 20 ms apart
    /// from [`SHOWN`], and when.
    fn ended(confirm: Confirm, samples: &[Read]) -> Option<(Choice, Duration)> {
        let poll = Duration::from_millis(20);
        let times = (1..).map(|at| SHOWN + poll * at);
        samples
            .iter()
            .zip(times)
            .try_fold((confirm, Touch::Up), |(confirm, touch), (&read, now)| {
                confirm
                    .read(touch, read, now)
                    .map_break(|choice| (choice, now))
            })
            .break_value()
    }

    /// A press at `point` and its release there.
    fn tap(point: Point) -> [Read; 2] {
        [Read::Sample(Some(point)), Read::Sample(None)]
    }

    #[test]
    fn cancel_and_install_are_the_screens_two_buttons() {
        let confirm = Confirm::limited(FOUND, SHOWN);
        let chosen = |point| ended(confirm, &tap(point)).map(|(choice, _)| choice);
        assert_eq!(chosen(LEFT.center()), Some(Choice::Cancel));
        assert_eq!(chosen(RIGHT.center()), Some(Choice::Install));
        assert_eq!(chosen(Point::new(LEFT.center().x, BODY)), None);
    }

    #[test]
    fn with_a_node_to_go_back_to_no_tap_within_300_s_counts_as_cancel() {
        let confirm = Confirm::limited(FOUND, SHOWN);
        assert_eq!(SHOWN + CONFIRM_WITHIN, ENDS);
        assert!(matches!(
            confirm.ticked(Duration::from_millis(311_999)),
            ControlFlow::Continue(_)
        ));
        assert_eq!(confirm.ticked(ENDS), ControlFlow::Break(Choice::Timeout));
    }

    #[test]
    fn a_touch_does_not_restart_the_limit() {
        let off = Point::new(LEFT.center().x, BODY);
        let fifteen_thousand_reads = tap(off).repeat(7_500);
        assert_eq!(
            ended(Confirm::limited(FOUND, SHOWN), &fifteen_thousand_reads),
            Some((Choice::Timeout, ENDS))
        );
    }

    #[test]
    fn a_failed_read_never_lifts_a_finger() {
        let install = Read::Sample(Some(RIGHT.center()));
        let reads = [install, Read::Failed, install, Read::Sample(None)];
        let (choice, at) = ended(Confirm::limited(FOUND, SHOWN), &reads).unzip();
        assert_eq!(choice, Some(Choice::Install));
        assert_eq!(at, Some(SHOWN + Duration::from_millis(80)));
    }

    #[test]
    fn a_tap_that_ends_at_the_limit_is_too_late() {
        let pressed = Confirm::limited(FOUND, SHOWN).read(
            Touch::Up,
            Read::Sample(Some(RIGHT.center())),
            Duration::from_secs(311),
        );
        assert_eq!(
            pressed.continue_value().map(|(confirm, down)| confirm.read(
                down,
                Read::Sample(None),
                ENDS
            )),
            Some(ControlFlow::Break(Choice::Timeout))
        );
    }

    #[test]
    fn the_install_screen_changes_once_a_percent() {
        let at = |done| Installing::new(FOUND.offered, Stage::Writing, done, 1_000);
        assert_eq!(at(10), at(19));
        assert_ne!(at(19), at(20));
        assert_eq!(at(1_000), at(2_000));
        assert_eq!(
            Installing::new(FOUND.offered, Stage::Writing, 0, 0),
            at(1_000)
        );
    }

    #[test]
    fn with_no_node_to_go_back_to_it_waits_however_long() {
        let confirm = Confirm::unlimited(Found {
            installed: None,
            ..FOUND
        });
        assert_eq!(
            confirm.ticked(Duration::MAX),
            ControlFlow::Continue(confirm)
        );
        assert_eq!(left(confirm), None);
    }

    #[test]
    fn the_time_left_is_whole_seconds_rounded_up() {
        let confirm = Confirm::limited(FOUND, SHOWN);
        assert_eq!(left(confirm), Some(300));
        let at = |after: Duration| match confirm.ticked(SHOWN + after) {
            ControlFlow::Continue(confirm) => left(confirm),
            ControlFlow::Break(_) => None,
        };
        assert_eq!(at(Duration::from_millis(1)), Some(300));
        assert_eq!(at(Duration::from_secs(1)), Some(299));
        assert_eq!(at(Duration::from_millis(299_001)), Some(1));
    }

    #[test]
    fn the_time_left_changes_the_screen_only_once_a_second() {
        let confirm = Confirm::limited(FOUND, SHOWN);
        let at = |after: u64| confirm.ticked(SHOWN + Duration::from_millis(after));
        assert_eq!(at(20), at(980));
        assert_ne!(at(980), at(1_000));
    }
}
