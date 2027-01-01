//! Spec 05, Order: a script's tap and the finger on one panel.

use tender_fw_ui::{Model, Permission, Point, Target, Touch};

use crate::command::Id;
use crate::reply::{Reply, Status};

/// A script's tap, at a point on the panel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Tap {
    pub id: Id,
    pub at: Point,
}

impl Tap {
    const fn answered(self, status: Status) -> Reply {
        Reply::Answer {
            id: self.id,
            status,
        }
    }
}

/// The screen's power as one sample finds it (spec 01, Screen sleep).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanelState {
    Asleep,
    Awake,
    /// The sample is part of a wake gesture, its lift included, which the screens never see.
    Swallowing,
}

/// The panel's one touch: the finger's, or a script's press, which is down for one sample.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Pointer {
    touch: Touch,
    /// The script's tap whose press `touch` holds.
    pressed: Option<Tap>,
}

impl Pointer {
    #[must_use]
    pub const fn pressing(&self) -> bool {
        self.pressed.is_some()
    }

    /// The pointer after one sample, what that tapped on `model`'s screen, the answer to a
    /// script's tap if this sample settles one, to be sent once the sample's redraw is shown, and
    /// whether the script was active, which wakes the screen and restarts its timeout.
    ///
    /// `finger` is where the finger was read, `None` if lifted. `next` gives the script's next tap
    /// and is called only when one can be taken: not while a script's press is down, nor on the
    /// sample that lifts the finger.
    #[must_use]
    pub fn sampled(
        self,
        model: &Model,
        finger: Option<Point>,
        panel: PanelState,
        next: impl FnOnce() -> Option<Tap>,
    ) -> (Self, Option<Target>, Option<Reply>, bool) {
        match (panel, self.pressed) {
            (PanelState::Asleep, None) => {
                let (reply, woke) = match next() {
                    None => (None, false),
                    Some(tap) => match model.act(tap.at) {
                        Permission::Open => (Some(tap.answered(Status::Done)), true),
                        Permission::Withheld => (Some(tap.answered(Status::Withheld)), false),
                    },
                };
                (self, None, reply, woke)
            }
            (PanelState::Asleep | PanelState::Awake, Some(tap)) => {
                let (free, tapped, reply) = self.released(tap, model, finger);
                (free, tapped, reply, true)
            }
            (PanelState::Awake, None) => self.free(model, finger, next),
            (PanelState::Swallowing, _) if finger.is_some() => self.swallowed(model, next),
            (PanelState::Swallowing, pressed) => {
                let reply = pressed.map(|tap| Self::refusal(tap, model));
                (Self::default(), None, reply, false)
            }
        }
    }

    /// As [`Self::sampled`], on a sample whose touch read failed: the finger is taken to be where
    /// it was last read, which `Swallowing` says is on the panel. While it is there a script's tap
    /// is refused, never waited with.
    #[must_use]
    pub fn unread(
        self,
        model: &Model,
        panel: PanelState,
        next: impl FnOnce() -> Option<Tap>,
    ) -> (Self, Option<Target>, Option<Reply>, bool) {
        if panel == PanelState::Swallowing {
            return self.swallowed(model, next);
        }
        if self.pressed.is_some() || self.touch == Touch::Up {
            return self.sampled(model, None, panel, next);
        }
        let reply = next().map(|tap| Self::refusal(tap, model));
        (self, None, reply, false)
    }

    /// Why a tap is refused while a finger is on the panel.
    fn refusal(tap: Tap, model: &Model) -> Reply {
        tap.answered(match model.act(tap.at) {
            Permission::Open => Status::Busy,
            Permission::Withheld => Status::Withheld,
        })
    }

    /// A finger of a wake gesture is on the panel: it wins over a press, and no screen sees it.
    fn swallowed(
        self,
        model: &Model,
        next: impl FnOnce() -> Option<Tap>,
    ) -> (Self, Option<Target>, Option<Reply>, bool) {
        let reply = self
            .pressed
            .or_else(next)
            .map(|tap| Self::refusal(tap, model));
        (Self::default(), None, reply, false)
    }

    fn free(
        self,
        model: &Model,
        finger: Option<Point>,
        next: impl FnOnce() -> Option<Tap>,
    ) -> (Self, Option<Target>, Option<Reply>, bool) {
        let lifting = finger.is_none() && self.touch != Touch::Up;
        let (touch, tapped) = self.touch.sampled(model, finger);
        let as_read = Self {
            touch,
            pressed: None,
        };
        let Some(tap) = (if lifting { None } else { next() }) else {
            return (as_read, tapped, None, false);
        };
        match (model.act(tap.at), finger) {
            (Permission::Open, None) => {
                let (touch, tapped) = touch.sampled(model, Some(tap.at));
                let pressed = Some(tap);
                (Self { touch, pressed }, tapped, None, true)
            }
            (Permission::Open, Some(_)) => {
                (as_read, tapped, Some(tap.answered(Status::Busy)), false)
            }
            (Permission::Withheld, _) => {
                (as_read, tapped, Some(tap.answered(Status::Withheld)), false)
            }
        }
    }

    /// The sample after a script's press: its release, unless a finger has landed.
    fn released(
        self,
        tap: Tap,
        model: &Model,
        finger: Option<Point>,
    ) -> (Self, Option<Target>, Option<Reply>) {
        let permission = model.act(tap.at);
        let (touch, tapped) = match (finger, permission) {
            // The script's touch is dropped unreleased, as releasing it could tap.
            (Some(_), _) => Touch::Up.sampled(model, finger),
            (None, Permission::Open) => self.touch.sampled(model, None),
            (None, Permission::Withheld) => (Touch::Up, None),
        };
        let status = match (permission, finger) {
            (Permission::Open, None) => Status::Done,
            (Permission::Open, Some(_)) => Status::Busy,
            (Permission::Withheld, _) => Status::Withheld,
        };
        let free = Self {
            touch,
            pressed: None,
        };
        (free, tapped, Some(tap.answered(status)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::LazyLock;

    use proptest::prelude::*;
    use tender_fw_ui::{Answer, Button, Halt, NoInvoice, Report, Sample, Ticket, Time, samples};

    use super::*;

    /// Receive on the status screen, Address on the amount screen and Back on receive.
    const RECEIVE: Point = Point::new(140, 421);
    /// Receive on the status screen, and Back on the amount, invoice and hand-opened setup screens.
    const LEFT: Point = Point::new(13, 421);
    /// Send on the status screen.
    const SEND: Point = Point::new(167, 421);
    const BLANK: Point = Point::new(160, 200);
    /// The first network on the hand-opened list.
    const ROW: Point = Point::new(160, 100);
    const NOW: Time = Time(core::time::Duration::from_hours(490_032));

    static SAMPLES: LazyLock<Vec<Sample>> = LazyLock::new(samples);

    fn screen(name: &str) -> Model {
        SAMPLES
            .iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model.clone())
            .unwrap()
    }

    /// The password screen a finger reaches from the list, with Networks at [`LEFT`].
    fn password() -> Model {
        screen("setup-by-hand").tapped(Target::Row(0), NOW).0
    }

    fn tap(id: u64, at: Point) -> Tap {
        Tap { id: Id(id), at }
    }

    fn answer(id: u64, status: Status) -> Reply {
        Reply::Answer { id: Id(id), status }
    }

    fn button(button: Button) -> Target {
        Target::from(button)
    }

    /// One sample: the model then, the finger, and a script's tap waiting to be taken.
    type Read<'a> = (&'a Model, Option<Point>, Option<Tap>);

    /// What each sample tapped and answered.
    fn run(reads: &[Read<'_>]) -> Vec<(Option<Target>, Option<Reply>)> {
        reads
            .iter()
            .scan(Pointer::default(), |pointer, &(model, finger, next)| {
                let (after, tapped, reply, _) =
                    pointer.sampled(model, finger, PanelState::Awake, || next);
                *pointer = after;
                Some((tapped, reply))
            })
            .collect()
    }

    const NOTHING: (Option<Target>, Option<Reply>) = (None, None);

    #[test]
    fn a_tap_presses_on_one_sample_and_releases_on_the_next() {
        let status = screen("status-running");
        assert_eq!(
            run(&[
                (&status, None, Some(tap(1, RECEIVE))),
                (&status, None, None),
                (&status, None, None),
            ]),
            [
                NOTHING,
                (Some(button(Button::Receive)), Some(answer(1, Status::Done))),
                NOTHING
            ]
        );
    }

    #[test]
    fn a_tap_goes_on_while_reads_fail_with_no_finger_last_read() {
        let status = screen("status-running");
        let (down, tapped, reply, _) =
            Pointer::default().unread(&status, PanelState::Awake, || Some(tap(1, RECEIVE)));
        assert_eq!((tapped, reply), NOTHING);
        let (up, tapped, reply, _) =
            down.unread(&status, PanelState::Awake, || panic!("a press is down"));
        assert_eq!(
            (tapped, reply),
            (Some(button(Button::Receive)), Some(answer(1, Status::Done)))
        );
        assert_eq!(up, Pointer::default());
    }

    #[test]
    fn a_read_that_fails_under_a_finger_neither_lifts_it_nor_takes_a_tap() {
        let status = screen("status-running");
        let (down, ..) =
            Pointer::default().sampled(&status, Some(RECEIVE), PanelState::Awake, || None);
        let unread = |model, next| down.unread(model, PanelState::Awake, || next);
        assert_eq!(unread(&status, None), (down, None, None, false));
        assert_eq!(
            unread(&status, Some(tap(1, RECEIVE))),
            (down, None, Some(answer(1, Status::Busy)), false)
        );
        assert_eq!(
            unread(&password(), Some(tap(1, LEFT))),
            (down, None, Some(answer(1, Status::Withheld)), false)
        );
        let (_, tapped, ..) = down.sampled(&status, None, PanelState::Awake, || None);
        assert_eq!(tapped, Some(button(Button::Receive)));
    }

    #[test]
    fn a_release_whose_read_fails_is_judged_like_any_other() {
        let status = screen("status-running");
        let secret = screen("seed-backup");
        let (down, ..) =
            Pointer::default().sampled(&status, None, PanelState::Awake, || Some(tap(1, RECEIVE)));
        assert_eq!(
            down.unread(&secret, PanelState::Awake, || None),
            (
                Pointer::default(),
                None,
                Some(answer(1, Status::Withheld)),
                true
            )
        );
    }

    #[test]
    fn a_tap_on_nothing_is_done() {
        let status = screen("status-running");
        assert_eq!(
            run(&[(&status, None, Some(tap(1, BLANK))), (&status, None, None)]),
            [NOTHING, (None, Some(answer(1, Status::Done)))]
        );
    }

    #[test]
    fn a_withheld_tap_is_answered_at_once_and_presses_nothing() {
        let password = password();
        assert_eq!(
            run(&[
                (&password, None, Some(tap(1, LEFT))),
                (&password, None, None)
            ]),
            [(None, Some(answer(1, Status::Withheld))), NOTHING]
        );
    }

    #[test]
    fn a_finger_landing_mid_press_starts_its_own_press() {
        let status = screen("status-running");
        let press = (&status, None, Some(tap(1, RECEIVE)));
        // On the script's button: no tap until the finger lifts.
        assert_eq!(
            run(&[press, (&status, Some(RECEIVE), None), (&status, None, None)]),
            [
                NOTHING,
                (None, Some(answer(1, Status::Busy))),
                (Some(button(Button::Receive)), None)
            ]
        );
        // On nothing: the script's Receive is never released.
        assert_eq!(
            run(&[press, (&status, Some(BLANK), None), (&status, None, None)]),
            [NOTHING, (None, Some(answer(1, Status::Busy))), NOTHING]
        );
        // On another button: the finger's is the one tapped.
        assert_eq!(
            run(&[press, (&status, Some(SEND), None), (&status, None, None)]),
            [
                NOTHING,
                (None, Some(answer(1, Status::Busy))),
                (Some(button(Button::Send)), None)
            ]
        );
    }

    #[test]
    fn a_screen_turning_withheld_mid_press_takes_no_release() {
        let settings = screen("settings");
        let failed = screen("update-not-done");
        // LEFT is on the lone Back too: a finger held across the same change taps it there.
        assert_eq!(
            run(&[(&settings, Some(LEFT), None), (&failed, None, None)]),
            [NOTHING, (Some(button(Button::Back)), None)]
        );
        assert_eq!(
            run(&[
                (&settings, None, Some(tap(1, LEFT))),
                (&failed, None, None),
                (&settings, None, None),
            ]),
            [NOTHING, (None, Some(answer(1, Status::Withheld))), NOTHING]
        );
    }

    #[test]
    fn a_screen_turning_open_after_a_withheld_press_takes_no_release() {
        let amount = screen("amount-typed");
        let setup = password();
        assert_eq!(
            run(&[
                (&setup, None, Some(tap(1, LEFT))),
                (&amount, None, None),
                (&amount, None, None),
            ]),
            [(None, Some(answer(1, Status::Withheld))), NOTHING, NOTHING]
        );
    }

    #[test]
    fn a_network_listed_under_a_press_withholds_it() {
        let listed = screen("setup-by-hand");
        let (scanning, _) = listed.clone().tapped(Button::Scan, NOW);
        assert_eq!(
            run(&[(&listed, Some(ROW), None), (&listed, None, None)]),
            [NOTHING, (Some(Target::Row(0)), None)]
        );
        assert_eq!(
            run(&[(&scanning, None, Some(tap(1, ROW))), (&listed, None, None)]),
            [NOTHING, (None, Some(answer(1, Status::Withheld)))]
        );
    }

    #[test]
    fn a_halt_between_press_and_release_withholds_the_tap() {
        let status = screen("status-running");
        let halted = status.clone().reported(
            Report::Halted {
                code: tender_fw_ui::DiagnosticCode::HaltOther,
                error: "stopped".to_owned(),
                on: Halt::Other,
            },
            NOW,
        );
        assert_eq!(
            run(&[
                (&status, None, Some(tap(1, RECEIVE))),
                (&halted, None, None)
            ]),
            [NOTHING, (None, Some(answer(1, Status::Withheld)))]
        );
    }

    #[test]
    fn an_answer_arriving_on_release_leaves_an_open_screens_tap() {
        let asking = screen("invoice-asking");
        let failed = asking
            .clone()
            .answered(
                Answer::Invoice {
                    ticket: Ticket::default(),
                    invoice: Err(NoInvoice::Busy),
                },
                NOW,
            )
            .0;
        assert_ne!(failed, asking);
        assert_eq!(
            run(&[(&asking, None, Some(tap(1, LEFT))), (&failed, None, None)]),
            [
                NOTHING,
                (Some(button(Button::Back)), Some(answer(1, Status::Done)))
            ]
        );
    }

    #[test]
    fn withheld_is_answered_before_busy() {
        let status = screen("status-running");
        let setup = password();
        assert_eq!(
            run(&[(&setup, Some(BLANK), Some(tap(1, LEFT)))]),
            [(None, Some(answer(1, Status::Withheld)))]
        );
        assert_eq!(
            run(&[
                (&status, None, Some(tap(1, RECEIVE))),
                (&setup, Some(BLANK), None),
            ]),
            [NOTHING, (None, Some(answer(1, Status::Withheld)))]
        );
    }

    #[test]
    fn a_tap_while_a_finger_is_down_is_busy_and_the_finger_still_taps() {
        let status = screen("status-running");
        assert_eq!(
            run(&[
                (&status, Some(RECEIVE), None),
                (&status, Some(RECEIVE), Some(tap(1, BLANK))),
                (&status, None, None),
            ]),
            [
                NOTHING,
                (None, Some(answer(1, Status::Busy))),
                (Some(button(Button::Receive)), None)
            ]
        );
    }

    #[test]
    fn two_taps_are_taken_one_after_the_other() {
        let mut queue = VecDeque::from([tap(1, RECEIVE), tap(2, RECEIVE)]);
        let mut model = screen("status-running");
        let mut pointer = Pointer::default();
        let found: Vec<_> = (0..4)
            .map(|_| {
                let (after, tapped, reply, _) =
                    pointer.sampled(&model, None, PanelState::Awake, || queue.pop_front());
                pointer = after;
                if let Some(target) = tapped {
                    model = model.clone().tapped(target, NOW).0;
                }
                (tapped, reply, queue.len())
            })
            .collect();
        assert_eq!(
            found,
            [
                (None, None, 1),
                (
                    Some(button(Button::Receive)),
                    Some(answer(1, Status::Done)),
                    1
                ),
                (None, None, 0),
                (
                    Some(button(Button::Address)),
                    Some(answer(2, Status::Done)),
                    0
                ),
            ]
        );
    }

    #[test]
    fn no_tap_is_taken_on_the_sample_that_lifts_the_finger() {
        let status = screen("status-running");
        let mut pointer = Pointer::default();
        (pointer, ..) = pointer.sampled(&status, Some(RECEIVE), PanelState::Awake, || None);
        let mut taken = false;
        let (_, tapped, reply, _) = pointer.sampled(&status, None, PanelState::Awake, || {
            taken = true;
            Some(tap(1, RECEIVE))
        });
        assert_eq!(
            (tapped, reply, taken),
            (Some(button(Button::Receive)), None, false)
        );
    }

    const PANELS: [PanelState; 3] = [
        PanelState::Asleep,
        PanelState::Awake,
        PanelState::Swallowing,
    ];

    #[test]
    fn a_sample_with_no_tap_and_no_finger_is_no_activity() {
        let status = screen("status-running");
        for panel in PANELS {
            assert_eq!(
                Pointer::default().sampled(&status, None, panel, || None),
                (Pointer::default(), None, None, false),
                "{panel:?}"
            );
        }
    }

    #[test]
    fn an_open_tap_on_a_sleeping_screen_wakes_it_and_presses_nothing() {
        let status = screen("status-running");
        assert_eq!(
            Pointer::default().sampled(&status, None, PanelState::Asleep, || {
                Some(tap(1, RECEIVE))
            }),
            (
                Pointer::default(),
                None,
                Some(answer(1, Status::Done)),
                true
            )
        );
    }

    #[test]
    fn a_withheld_tap_leaves_a_sleeping_screen_asleep() {
        assert_eq!(
            Pointer::default()
                .sampled(&password(), None, PanelState::Asleep, || Some(tap(1, LEFT))),
            (
                Pointer::default(),
                None,
                Some(answer(1, Status::Withheld)),
                false
            )
        );
    }

    #[test]
    fn a_tap_under_a_waking_finger_is_refused() {
        let status = screen("status-running");
        for (model, at, status) in [
            (&status, RECEIVE, Status::Busy),
            (&password(), LEFT, Status::Withheld),
        ] {
            let next = || Some(tap(1, at));
            let refused = (Pointer::default(), None, Some(answer(1, status)), false);
            assert_eq!(
                Pointer::default().sampled(model, Some(SEND), PanelState::Swallowing, next),
                refused
            );
            assert_eq!(
                Pointer::default().unread(model, PanelState::Swallowing, next),
                refused
            );
        }
    }

    #[test]
    fn a_waking_finger_taps_nothing_and_takes_no_tap_on_its_lift() {
        let status = screen("status-running");
        let swallow =
            |finger| Pointer::default().sampled(&status, finger, PanelState::Swallowing, || None);
        let nothing = (Pointer::default(), None, None, false);
        assert_eq!(swallow(Some(RECEIVE)), nothing);
        assert_eq!(
            Pointer::default().sampled(&status, None, PanelState::Swallowing, || {
                panic!("the lift sample takes no tap")
            }),
            nothing
        );
    }

    #[test]
    fn a_waking_finger_cancels_a_press_unreleased() {
        let status = screen("status-running");
        let (down, ..) =
            Pointer::default().sampled(&status, None, PanelState::Awake, || Some(tap(1, RECEIVE)));
        assert!(down.pressing());
        assert_eq!(
            down.sampled(&status, Some(BLANK), PanelState::Swallowing, || {
                panic!("a press is down")
            }),
            (
                Pointer::default(),
                None,
                Some(answer(1, Status::Busy)),
                false
            )
        );
    }

    #[test]
    fn an_awake_tap_is_activity_and_pressing_from_press_to_release() {
        let status = screen("status-running");
        assert!(!Pointer::default().pressing());
        let (down, _, _, pressed) =
            Pointer::default().sampled(&status, None, PanelState::Awake, || Some(tap(1, RECEIVE)));
        assert_eq!((down.pressing(), pressed), (true, true));
        let (up, _, _, released) = down.sampled(&status, None, PanelState::Awake, || None);
        assert_eq!((up.pressing(), released), (false, true));
    }

    /// Screens open and withheld, with and without something at the sampled points.
    static MODELS: LazyLock<Vec<Model>> = LazyLock::new(|| {
        [
            "status-running",
            "status-halted",
            "amount-empty",
            "amount-typed",
            "receive",
            "invoice-asking",
            "setup-by-hand",
            "setup-password",
            "seed-start",
        ]
        .map(screen)
        .to_vec()
    });

    fn point() -> impl Strategy<Value = Point> {
        prop_oneof![Just(RECEIVE), Just(SEND), Just(LEFT), Just(BLANK)]
    }

    /// A screen by its place, often the same as the last sample's.
    fn reads() -> impl Strategy<Value = Vec<(usize, Option<Point>, Option<Point>)>> {
        let read = (
            prop_oneof![3 => Just(0usize), 2 => Just(3usize), 2 => 0..9usize],
            prop_oneof![3 => Just(None), 1 => point().prop_map(Some)],
            proptest::option::of(point()),
        );
        proptest::collection::vec(read, 0..24)
    }

    proptest! {
        /// A script changes nothing a finger does, and taps only its point's open target.
        #[test]
        fn a_script_never_adds_to_or_takes_from_the_fingers_taps(reads in reads()) {
            let models = &*MODELS;
            let mut pointer = Pointer::default();
            let mut alone = Touch::Up;
            let mut waiting: Option<(Tap, usize)> = None;
            for (id, (screen, finger, at)) in (0..).zip(reads) {
                let model = &models[screen];
                let mut taken = None;
                let (after, tapped, reply, _) = pointer.sampled(model, finger, PanelState::Awake, || {
                    taken = at.map(|at| tap(id, at));
                    taken
                });
                pointer = after;
                let (next_alone, finger_tapped) = alone.sampled(model, finger);
                alone = next_alone;

                let pressed = waiting.take();
                let done = matches!(reply, Some(Reply::Answer { status: Status::Done, .. }));
                if let (true, Some((tap, before))) = (done, pressed) {
                    prop_assert_eq!(finger_tapped, None);
                    prop_assert_eq!(models[before].act(tap.at), Permission::Open);
                    prop_assert_eq!(model.act(tap.at), Permission::Open);
                    let (down, _) = Touch::Up.sampled(&models[before], Some(tap.at));
                    prop_assert_eq!(tapped, down.sampled(model, None).1);
                } else {
                    prop_assert!(!done);
                    prop_assert_eq!(tapped, finger_tapped);
                }
                // Every tap taken is answered on its own sample or the next.
                match (pressed, taken, reply) {
                    (Some((tap, _)), None, Some(Reply::Answer { id, .. })) => {
                        prop_assert_eq!(id, tap.id);
                    }
                    (None, Some(tap), Some(Reply::Answer { id, .. })) => {
                        prop_assert_eq!(id, tap.id);
                    }
                    (None, Some(tap), None) => waiting = Some((tap, screen)),
                    (None, None, None) => {}
                    other => prop_assert!(false, "unanswered or answered twice: {:?}", other),
                }
            }
        }
    }
}
