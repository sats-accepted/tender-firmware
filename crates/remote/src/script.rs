//! Spec 05, Order: what the UI's thread does with a script's commands, one pass at a time.

use tender_fw_ui::{Frame, Model, Permission, Point, ScanText, Target};

use crate::command::Id;
use crate::press::{PanelState, Pointer, Tap};
use crate::reply::{Reply, Status};

/// A command as the UI's thread takes it.
#[derive(Debug, Eq, PartialEq)]
pub enum Ask {
    Scan {
        id: Id,
        text: ScanText,
    },
    /// `frame` is the one buffer shots are copied into, and comes back with the answer.
    Shot {
        id: Id,
        frame: Frame,
    },
    Tap(Tap),
}

/// What the UI's thread hands back for an [`Ask`].
#[derive(Debug, Eq, PartialEq)]
pub enum Answer {
    /// `frame` is untouched.
    NoShot {
        reply: Reply,
        frame: Frame,
    },
    /// A tap's or a scan's.
    Reply(Reply),
    Shot {
        id: Id,
        frame: Frame,
    },
}

/// What a pass's sample does to the model.
#[derive(Debug, Eq, PartialEq)]
pub enum Act {
    Scanned(ScanText),
    Tapped(Target),
}

/// What a pass's sample gives the UI's thread.
#[derive(Debug, Eq, PartialEq)]
pub struct Sampled {
    pub act: Option<Act>,
    /// The script did what wakes the screen and restarts its timeout.
    pub activity: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unread;

/// What waits for the end of the pass.
#[derive(Debug, Eq, PartialEq)]
enum Held {
    Replied(Reply),
    Shot { id: Id, frame: Frame },
}

/// The panel's touch, and the command under way. One is out at a time (spec 05, Protocol), so
/// `next` is called at most once a pass and not while one is held.
#[derive(Debug, Default)]
pub struct Script {
    held: Option<Held>,
    pointer: Pointer,
}

impl Script {
    /// The answer to `ask` while nothing has been shown.
    #[must_use]
    pub fn unshown(ask: Ask) -> Answer {
        let reply = |id| Reply::Answer {
            id,
            status: Status::NoFrame,
        };
        match ask {
            Ask::Scan { id, text: _ } => Answer::Reply(reply(id)),
            Ask::Shot { id, frame } => Answer::NoShot {
                reply: reply(id),
                frame,
            },
            Ask::Tap(tap) => Answer::Reply(reply(tap.id)),
        }
    }

    /// Whether a script's press is down, waiting for its release.
    #[must_use]
    pub const fn pressing(&self) -> bool {
        self.pointer.pressing()
    }

    /// Whether this pass's end copies a shot.
    #[must_use]
    pub const fn shot_pending(&self) -> bool {
        matches!(self.held, Some(Held::Shot { .. }))
    }

    /// What this pass's sample tapped on `model`'s screen, or the scan it takes. `finger` is where
    /// the finger was read, `None` if lifted.
    pub fn sampled(
        &mut self,
        model: &Model,
        finger: Result<Option<Point>, Unread>,
        panel: PanelState,
        next: impl FnOnce() -> Option<Ask>,
    ) -> Sampled {
        let held = &mut self.held;
        let mut scanned = None;
        let tap = || match held.is_none().then(next).flatten()? {
            Ask::Scan { id, text } => {
                let status = match model.scan_permission() {
                    Permission::Open => {
                        scanned = Some(Act::Scanned(text));
                        Status::Done
                    }
                    Permission::Withheld => Status::Withheld,
                };
                *held = Some(Held::Replied(Reply::Answer { id, status }));
                None
            }
            Ask::Shot { id, frame } => {
                *held = Some(Held::Shot { id, frame });
                None
            }
            Ask::Tap(tap) => Some(tap),
        };
        let (pointer, tapped, reply, activity) = match finger {
            Err(Unread) => self.pointer.unread(model, panel, tap),
            Ok(finger) => self.pointer.sampled(model, finger, panel, tap),
        };
        self.pointer = pointer;
        if let Some(reply) = reply {
            self.held = Some(Held::Replied(reply));
        }
        let activity = activity || scanned.is_some();
        Sampled {
            act: scanned.or_else(|| tapped.map(Act::Tapped)),
            activity,
        }
    }

    /// The answer due at the end of a pass, when the panel shows `sent`, drawn from `shown`.
    pub fn passed(&mut self, shown: &Model, sent: &Frame) -> Option<Answer> {
        Some(match self.held.take()? {
            Held::Replied(reply) => Answer::Reply(reply),
            Held::Shot { id, mut frame } => match shown.capture() {
                Permission::Open => {
                    frame.copy_from(sent);
                    Answer::Shot { id, frame }
                }
                Permission::Withheld => Answer::NoShot {
                    reply: Reply::Answer {
                        id,
                        status: Status::Withheld,
                    },
                    frame,
                },
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_ui::{Button, Sample, draw, samples};

    use super::*;

    /// Receive on the status screen.
    const RECEIVE: Point = Point::new(140, 421);
    const LIFTED: Result<Option<Point>, Unread> = Ok(None);

    static SAMPLES: std::sync::LazyLock<Vec<Sample>> = std::sync::LazyLock::new(samples);

    fn screen(name: &str) -> Model {
        SAMPLES
            .iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model.clone())
            .unwrap()
    }

    fn drawn(model: &Model) -> Frame {
        let mut frame = Frame::new();
        draw(model, &mut frame);
        frame
    }

    fn shot(id: u64) -> Ask {
        Ask::Shot {
            id: Id(id),
            frame: Frame::new(),
        }
    }

    fn tap(id: u64) -> Ask {
        Ask::Tap(Tap {
            id: Id(id),
            at: RECEIVE,
        })
    }

    fn reply(id: u64, status: Status) -> Reply {
        Reply::Answer { id: Id(id), status }
    }

    #[test]
    fn a_shot_is_the_frame_last_sent() {
        let status = screen("status-running");
        let mut script = Script::default();
        assert_eq!(
            script
                .sampled(&status, LIFTED, PanelState::Awake, || Some(shot(1)))
                .act,
            None
        );
        assert_eq!(
            script.passed(&status, &drawn(&status)),
            Some(Answer::Shot {
                id: Id(1),
                frame: drawn(&status)
            })
        );
        assert_eq!(script.passed(&status, &drawn(&status)), None);
    }

    #[test]
    fn a_shot_is_judged_on_the_screen_shown_and_not_on_the_model_sampled() {
        let (open, secret) = (screen("status-running"), screen("seed-backup"));
        let mut script = Script::default();
        script.sampled(&open, LIFTED, PanelState::Awake, || Some(shot(1)));
        assert_eq!(
            script.passed(&secret, &drawn(&secret)),
            Some(Answer::NoShot {
                reply: reply(1, Status::Withheld),
                frame: Frame::new()
            })
        );
        script.sampled(&secret, LIFTED, PanelState::Awake, || Some(shot(2)));
        assert_eq!(
            script.passed(&open, &drawn(&open)),
            Some(Answer::Shot {
                id: Id(2),
                frame: drawn(&open)
            })
        );
    }

    #[test]
    fn no_withheld_sample_reaches_a_shots_buffer() {
        let blank = Frame::new();
        for Sample { name, model } in samples() {
            let mut script = Script::default();
            script.sampled(&model, LIFTED, PanelState::Awake, || Some(shot(1)));
            let sent = drawn(&model);
            let copied = match script.passed(&model, &sent) {
                Some(Answer::Shot { frame, .. }) => {
                    assert_eq!(frame, sent, "{name}");
                    true
                }
                Some(Answer::NoShot { frame, .. }) => {
                    assert_eq!(frame, blank, "{name}");
                    false
                }
                other => panic!("{name}: {other:?}"),
            };
            assert_eq!(copied, model.capture() == Permission::Open, "{name}");
        }
    }

    #[test]
    fn a_tap_is_answered_at_the_end_of_the_pass_that_releases_it() {
        let status = screen("status-running");
        let sent = Frame::new();
        let mut script = Script::default();
        assert_eq!(
            script
                .sampled(&status, LIFTED, PanelState::Awake, || Some(tap(1)))
                .act,
            None
        );
        assert_eq!(script.passed(&status, &sent), None);
        assert_eq!(
            script
                .sampled(&status, LIFTED, PanelState::Awake, || None)
                .act,
            Some(Act::Tapped(Target::from(Button::Receive)))
        );
        assert_eq!(
            script.passed(&status, &sent),
            Some(Answer::Reply(reply(1, Status::Done)))
        );
    }

    #[test]
    fn no_command_is_taken_while_an_answer_is_due() {
        let status = screen("status-running");
        let mut script = Script::default();
        script.sampled(&status, LIFTED, PanelState::Awake, || Some(shot(1)));
        script.sampled(&status, LIFTED, PanelState::Awake, || {
            panic!("a shot is held")
        });
        assert!(matches!(
            script.passed(&status, &drawn(&status)),
            Some(Answer::Shot { id: Id(1), .. })
        ));
    }

    #[test]
    fn a_shot_is_taken_with_a_finger_down_and_with_reads_failing() {
        let status = screen("status-running");
        for finger in [Ok(Some(RECEIVE)), Err(Unread)] {
            let mut script = Script::default();
            script.sampled(&status, finger, PanelState::Awake, || Some(shot(1)));
            assert!(matches!(
                script.passed(&status, &drawn(&status)),
                Some(Answer::Shot { id: Id(1), .. })
            ));
        }
    }

    #[test]
    fn a_read_that_fails_under_a_finger_is_not_its_lift() {
        let status = screen("status-running");
        let mut script = Script::default();
        script.sampled(&status, Ok(Some(RECEIVE)), PanelState::Awake, || None);
        assert_eq!(
            script
                .sampled(&status, Err(Unread), PanelState::Awake, || None)
                .act,
            None
        );
        assert_eq!(
            script
                .sampled(&status, LIFTED, PanelState::Awake, || None)
                .act,
            Some(Act::Tapped(Target::from(Button::Receive)))
        );
    }

    fn text() -> ScanText {
        ScanText::new("lntbs1abc").unwrap()
    }

    fn scan(id: u64) -> Ask {
        Ask::Scan {
            id: Id(id),
            text: text(),
        }
    }

    #[test]
    fn a_scan_is_taken_on_the_camera_screen_alone() {
        let mut taken = Vec::new();
        for Sample { name, model } in samples() {
            let mut script = Script::default();
            let act = script
                .sampled(&model, LIFTED, PanelState::Awake, || Some(scan(1)))
                .act;
            let status = if act.is_some() {
                assert_eq!(act, Some(Act::Scanned(text())), "{name}");
                taken.push(name);
                Status::Done
            } else {
                Status::Withheld
            };
            assert_eq!(
                script.passed(&model, &Frame::new()),
                Some(Answer::Reply(reply(1, status))),
                "{name}"
            );
        }
        assert_eq!(taken, ["pay-camera"]);
    }

    #[test]
    fn nothing_shown_answers_a_scan_no_frame() {
        assert_eq!(
            Script::unshown(scan(3)),
            Answer::Reply(reply(3, Status::NoFrame))
        );
    }

    #[test]
    fn nothing_shown_answers_no_frame_and_gives_the_buffer_back() {
        assert_eq!(
            Script::unshown(shot(1)),
            Answer::NoShot {
                reply: reply(1, Status::NoFrame),
                frame: Frame::new()
            }
        );
        assert_eq!(
            Script::unshown(tap(2)),
            Answer::Reply(reply(2, Status::NoFrame))
        );
    }

    const PANELS: [PanelState; 3] = [
        PanelState::Asleep,
        PanelState::Awake,
        PanelState::Swallowing,
    ];

    /// The finger a panel state is sampled with: a wake gesture's is down.
    const fn finger(panel: PanelState) -> Result<Option<Point>, Unread> {
        match panel {
            PanelState::Asleep | PanelState::Awake => LIFTED,
            PanelState::Swallowing => Ok(Some(RECEIVE)),
        }
    }

    #[test]
    fn a_shot_is_queued_on_any_panel_and_wakes_none() {
        let status = screen("status-running");
        for panel in PANELS {
            let mut script = Script::default();
            assert!(!script.shot_pending());
            assert_eq!(
                script.sampled(&status, finger(panel), panel, || Some(shot(1))),
                Sampled {
                    act: None,
                    activity: false
                },
                "{panel:?}"
            );
            assert!(script.shot_pending(), "{panel:?}");
            assert!(matches!(
                script.passed(&status, &drawn(&status)),
                Some(Answer::Shot { id: Id(1), .. })
            ));
            assert!(!script.shot_pending());
        }
    }

    #[test]
    fn a_scan_the_screen_takes_is_activity() {
        for (name, activity) in [("pay-camera", true), ("status-running", false)] {
            let model = screen(name);
            for panel in PANELS {
                let sampled =
                    Script::default().sampled(&model, finger(panel), panel, || Some(scan(1)));
                assert_eq!(sampled.activity, activity, "{name} {panel:?}");
            }
        }
    }

    #[test]
    fn a_tap_on_a_sleeping_screen_is_activity_answered_at_the_end_of_its_pass() {
        let status = screen("status-running");
        let mut script = Script::default();
        assert_eq!(
            script.sampled(&status, LIFTED, PanelState::Asleep, || Some(tap(1))),
            Sampled {
                act: None,
                activity: true
            }
        );
        assert!(!script.pressing());
        assert_eq!(
            script.passed(&status, &Frame::new()),
            Some(Answer::Reply(reply(1, Status::Done)))
        );
    }

    #[test]
    fn a_script_is_pressing_between_a_taps_press_and_release() {
        let status = screen("status-running");
        let mut script = Script::default();
        script.sampled(&status, LIFTED, PanelState::Awake, || Some(tap(1)));
        assert!(script.pressing());
        script.sampled(&status, LIFTED, PanelState::Awake, || None);
        assert!(!script.pressing());
    }
}
