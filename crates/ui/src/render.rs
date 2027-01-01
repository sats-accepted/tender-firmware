//! Specs 01 and 06, Rendering and backer boundary: what a pass of the UI loop redraws.

use crate::frame::{Frame, Region};
use crate::model::Model;
use crate::pay::draw_roi_guide;
use crate::spinner;
use crate::update::{Frames, Update};

/// What a pass of [`render`] did.
#[derive(Clone, Copy, Debug)]
pub enum Rendered<'a> {
    /// The frame last sent was brought to the current model; `None` if no pixel differs.
    Redrawn(Option<Update<'a>>),
    /// There was nothing to redraw.
    Unchanged,
}

/// Brings `frames` to `current`, `shown` being the model of the frame last sent. A spinner's step
/// or a camera preview alone is patched in place; anything else draws and compares the whole frame.
///
/// `blit` writes the latest preview into the rows from [`crate::PREVIEW_TOP`], returning false and
/// writing nothing if it has none. `preview_due` says a newer preview than the one sent waits.
pub fn render<'a>(
    frames: &'a mut Frames,
    shown: Option<&Model>,
    current: &Model,
    preview_due: bool,
    blit: impl FnOnce(&mut Frame) -> bool,
) -> Rendered<'a> {
    let camera = current.is_camera_open();
    let changed = !shown.is_some_and(|shown| shown.same_shown(current));
    if frames.has_sent() {
        if !changed {
            if !(camera && preview_due) {
                return Rendered::Unchanged;
            }
            return frames
                .try_patch(Region::PREVIEW, |frame| overlay(frame, blit))
                .map_or(Rendered::Unchanged, |update| {
                    Rendered::Redrawn(Some(update))
                });
        }
        let step = shown
            .and_then(|shown| shown.spinner_only_change(current))
            .and_then(|(centre, from, to)| {
                Some((centre, to, spinner::changed_region(centre, from, to)?))
            });
        if let Some((centre, to, region)) = step {
            return Rendered::Redrawn(frames.patch(region, |frame| to.draw(centre, frame)));
        }
    }
    crate::draw(current, frames.drawn());
    if camera {
        overlay(frames.drawn(), blit);
    }
    Rendered::Redrawn(frames.update())
}

/// The preview under its corner guide, if `blit` has one.
fn overlay(frame: &mut Frame, blit: impl FnOnce(&mut Frame) -> bool) -> bool {
    let blitted = blit(frame);
    if blitted {
        draw_roi_guide(frame);
    }
    blitted
}

/// The checks the redraw tests share.
#[cfg(test)]
pub(crate) mod check {
    use super::*;
    use crate::camera::PREVIEW_TOP;

    /// The frame a full redraw of `model` gives with `luma` as the camera's latest preview.
    pub(crate) fn fresh(model: &Model, luma: Option<&[u8]>) -> Frame {
        let mut frame = Frame::new();
        crate::draw(model, &mut frame);
        if let Some(luma) = luma.filter(|_| model.is_camera_open()) {
            frame.blit_luma_rows(PREVIEW_TOP, luma);
            draw_roi_guide(&mut frame);
        }
        frame
    }

    pub(crate) fn blit(luma: Option<&[u8]>) -> impl FnOnce(&mut Frame) -> bool {
        move |frame| {
            if let Some(luma) = luma {
                frame.blit_luma_rows(PREVIEW_TOP, luma);
            }
            luma.is_some()
        }
    }

    /// The region `rendered` sends, `None` if nothing.
    pub(crate) fn region(rendered: Rendered<'_>) -> Option<Region> {
        match rendered {
            Rendered::Redrawn(update) => update.map(|update| update.region()),
            Rendered::Unchanged => None,
        }
    }

    /// Whether every pixel of `fresh` that differs from `previous` is in `sent`.
    pub(crate) fn covers(sent: Option<Region>, fresh: &Frame, previous: &Frame) -> bool {
        fresh
            .changed(previous)
            .is_none_or(|changed| sent.is_some_and(|sent| sent.union(changed) == sent))
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::check::{blit, covers, fresh, region};
    use super::*;
    use crate::battery::{Battery, BatteryPercent, ChargeState};
    use crate::camera::PREVIEW_PIXELS;
    use crate::model::{Kept, Phase, Restart, Screen, Time};
    use crate::onchain::OnchainStage;
    use crate::pay::{CONFIRM_GUARD, PayScreen};
    use crate::pin::{GatedAction, PinScreen, PinSetting, PinUnlock, SetupGate, UnlockStage};
    use crate::recovery::Behind;
    use crate::sample::{NOW, samples};
    use crate::spinner::{STEP, Spinner};
    use crate::{
        LocalRate, OnchainAmount, OnchainDuplicate, OnchainOrder, QuotedRate, SatPerKvb, Ticket,
    };

    fn sample(name: &str) -> Model {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map_or_else(|| panic!("no sample {name}"), |sample| sample.model)
    }

    fn luma(seed: usize) -> Vec<u8> {
        (0..PREVIEW_PIXELS)
            .map(|at| u8::try_from((at * 7 + seed) % 251).unwrap_or(0))
            .collect()
    }

    /// `frames` holding `model`'s full frame as sent.
    fn sent(model: &Model) -> Frames {
        let mut frames = Frames::default();
        let _ = render(&mut frames, None, model, false, blit(None));
        frames
    }

    /// Renders `next` over `previous`, asserting the frame and region a full redraw would need.
    fn stepped(frames: &mut Frames, previous: &Model, next: &Model, name: &str) -> Option<Region> {
        let was = frames.sent().clone();
        let rendered = region(render(frames, Some(previous), next, false, blit(None)));
        let fresh = fresh(next, None);
        assert_eq!(frames.sent(), &fresh, "{name}");
        assert!(covers(rendered, &fresh, &was), "{name}: {rendered:?}");
        rendered
    }

    fn running(screen: Screen) -> Model {
        let mut model = sample("status-running");
        if let Phase::Running { screen: shown, .. } = &mut model.phase {
            *shown = screen;
        }
        model
    }

    fn phase(phase: Phase) -> Model {
        Model {
            phase,
            ..sample("status-running")
        }
    }

    fn checking() -> PinUnlock {
        let mut unlock = PinUnlock::new(&sample("status-running").session);
        unlock.stage = UnlockStage::Checking {
            since: NOW,
            spinner: Spinner::at(NOW),
            ticket: Ticket(1),
        };
        unlock
    }

    fn pin(pin: PinScreen) -> Model {
        running(Screen::Pin {
            pin: Box::new(pin),
            kept: Kept::Nothing,
        })
    }

    fn onchain_sending() -> Model {
        let mut model = sample("pay-onchain-confirm");
        if let Phase::Running {
            screen:
                Screen::Pay {
                    pay: PayScreen::Onchain(onchain),
                    ..
                },
            ..
        } = &mut model.phase
        {
            onchain.stage = OnchainStage::Sending {
                entered_at: NOW,
                local: LocalRate::Unwanted,
                order: OnchainOrder {
                    amount: OnchainAmount::All,
                    duplicate: OnchainDuplicate::Refuse,
                    fee_rate: QuotedRate {
                        below_estimate: false,
                        rate: SatPerKvb::new(2_000).unwrap(),
                    },
                },
                ready: false,
                spinner: Spinner::at(NOW),
                ticket: Ticket(1),
            };
        }
        model
    }

    /// The places a spinner is held that no sample shows.
    fn unsampled() -> Vec<(&'static str, Model)> {
        let joining = match sample("setup-restarting").phase {
            Phase::Setup(setup) => setup,
            other => panic!("not setup: {other:?}"),
        };
        let scanning = match sample("setup-scanning").phase {
            Phase::Setup(setup) => setup,
            other => panic!("not setup: {other:?}"),
        };
        let mut unlocking = sample("status-halted");
        if let Phase::Halted { restart, .. } = &mut unlocking.phase {
            *restart = Restart::PinUnlock {
                behind: Behind::Wifi,
                unlock: Box::new(checking()),
            };
        }
        let setup = |setup| {
            running(Screen::Setup {
                setup,
                kept: Kept::Nothing,
            })
        };
        vec![
            ("halted pin check", unlocking),
            ("onchain sending", onchain_sending()),
            (
                "pin removing",
                pin(PinScreen::Removing {
                    since: NOW,
                    spinner: Spinner::at(NOW),
                    ticket: Ticket(1),
                }),
            ),
            (
                "pin saving",
                pin(PinScreen::Set(PinSetting::saving_for_test(NOW, Ticket(1)))),
            ),
            (
                "pin unlock check",
                pin(PinScreen::Unlock {
                    action: GatedAction::Send,
                    unlock: checking(),
                }),
            ),
            (
                "setup gate check",
                phase(Phase::SetupLocked(Box::new(SetupGate::Unlock(checking())))),
            ),
            (
                "setup gate unlocking",
                phase(Phase::SetupLocked(Box::new(SetupGate::Unlocking {
                    since: NOW,
                    spinner: Spinner::at(NOW),
                    ticket: Ticket(1),
                }))),
            ),
            ("running setup joining", setup(joining)),
            ("running setup scanning", setup(scanning)),
        ]
    }

    /// One model for every place a spinner is held.
    fn spinning() -> Vec<(&'static str, Model)> {
        let sampled = [
            "activity-asking",
            "invoice-asking",
            "pay-onchain-confirm-loading",
            "pay-parsing",
            "pay-preparing",
            "pay-sending",
            "receive-asking",
            "seed-creating",
            "seed-restarting",
            "setup-restarting",
            "setup-scanning",
            "status-halted-restarting",
            "status-halted-updating",
            "status-starting",
            "update-restarting",
            "onboarding-pin-storing",
            "onboarding-creating",
            "onboarding-starting",
        ];
        sampled
            .into_iter()
            .map(|name| (name, sample(name)))
            .chain(unsampled())
            .collect()
    }

    #[test]
    fn every_spinner_takes_the_fast_path_on_a_tick() {
        for (name, model) in spinning() {
            let previous = model.ticked(NOW);
            let next = previous.clone().ticked(Time(NOW.0 + STEP));
            let (centre, from, to) = previous
                .spinner_only_change(&next)
                .unwrap_or_else(|| panic!("{name}: no spinner step"));
            let mut frames = sent(&previous);
            let rendered = stepped(&mut frames, &previous, &next, name);
            assert_eq!(
                rendered,
                spinner::changed_region(centre, from, to),
                "{name}"
            );
        }
    }

    #[test]
    fn every_sample_holding_a_spinner_is_in_the_list() {
        let listed = spinning();
        for sample in samples() {
            let spins = format!("{:?}", sample.model.phase).contains("Spinner(");
            assert!(
                !spins || listed.iter().any(|(name, _)| *name == sample.name),
                "{}",
                sample.name
            );
        }
    }

    #[test]
    fn a_confirm_guard_ending_on_a_spinner_tick_redraws_the_back_button() {
        for (name, model) in [
            ("lightning", sample("pay-sending")),
            ("onchain", onchain_sending()),
        ] {
            let previous = model.ticked(NOW);
            let next = previous.clone().ticked(Time(NOW.0 + CONFIRM_GUARD));
            assert_eq!(previous.spinner_only_change(&next), None, "{name}");
            let mut frames = sent(&previous);
            let rendered = stepped(&mut frames, &previous, &next, name);
            assert!(
                rendered.is_some_and(|region| {
                    i32::from(region.bottom()) >= crate::button::AREA.top_left.y
                }),
                "{name}: {rendered:?}"
            );
        }
    }

    fn charged(mut model: Model, percent: u8) -> Model {
        model.set_battery(Some(Battery {
            charge: ChargeState::Discharging,
            percent: BatteryPercent::try_from(percent).ok(),
        }));
        model
    }

    #[test]
    fn a_change_of_battery_alone_redraws_the_header() {
        let none = sample("status-running");
        let full = charged(none.clone(), 90);
        let lower = charged(none.clone(), 89);
        let mut frames = sent(&none);
        for (previous, next) in [(&none, &full), (&full, &lower), (&lower, &none)] {
            let rendered = stepped(&mut frames, previous, next, "battery");
            assert!(
                rendered.is_some_and(|region| i32::from(region.bottom()) < crate::layout::RULE),
                "{rendered:?}"
            );
        }
    }

    #[test]
    fn a_change_of_battery_on_a_spinner_tick_redraws_both() {
        let previous = charged(sample("status-starting").ticked(NOW), 90);
        let next = charged(previous.clone().ticked(Time(NOW.0 + STEP)), 89);
        assert_eq!(previous.spinner_only_change(&next), None);
        let mut frames = sent(&previous);
        stepped(&mut frames, &previous, &next, "battery and spinner");
    }

    #[test]
    fn a_change_of_battery_under_the_camera_redraws_the_header_and_keeps_the_preview() {
        let previous = charged(sample("pay-camera"), 90);
        let next = charged(previous.clone(), 89);
        let luma = luma(5);
        let mut frames = Frames::default();
        let _ = render(&mut frames, None, &previous, false, blit(Some(&luma)));
        let was = frames.sent().clone();
        let rendered = region(render(
            &mut frames,
            Some(&previous),
            &next,
            false,
            blit(Some(&luma)),
        ));
        let fresh = fresh(&next, Some(&luma));
        assert!(rendered.is_some());
        assert_eq!(frames.sent(), &fresh);
        assert!(covers(rendered, &fresh, &was));
    }

    #[test]
    fn a_model_that_draws_the_same_is_unchanged() {
        let model = sample("status-running");
        let mut frames = sent(&model);
        let rendered = render(&mut frames, Some(&model), &model, true, |_| {
            panic!("blitted")
        });
        assert!(matches!(rendered, Rendered::Unchanged), "{rendered:?}");
    }

    #[test]
    fn a_preview_alone_patches_its_rows_under_the_guide() {
        let camera = sample("pay-camera");
        let mut frames = sent(&camera);
        for seed in [1, 2] {
            let luma = luma(seed);
            let was = frames.sent().clone();
            let rendered = region(render(
                &mut frames,
                Some(&camera),
                &camera,
                true,
                blit(Some(&luma)),
            ));
            let fresh = fresh(&camera, Some(&luma));
            assert_eq!(rendered, Some(Region::PREVIEW));
            assert_eq!(frames.sent(), &fresh);
            assert!(covers(rendered, &fresh, &was));
        }
        let was = frames.sent().clone();
        let rendered = render(&mut frames, Some(&camera), &camera, true, blit(None));
        assert!(matches!(rendered, Rendered::Unchanged), "{rendered:?}");
        assert_eq!(frames.sent(), &was);
    }

    #[test]
    fn a_full_redraw_of_the_camera_keeps_its_preview() {
        let camera = sample("pay-camera");
        let luma = luma(3);
        let mut frames = Frames::default();
        let rendered = region(render(&mut frames, None, &camera, false, blit(Some(&luma))));
        assert_eq!(rendered, Some(Region::WHOLE));
        assert_eq!(frames.sent(), &fresh(&camera, Some(&luma)));
    }

    #[test]
    fn after_invalidating_the_whole_frame_is_sent_whatever_would_have_been_patched() {
        let previous = sample("status-starting").ticked(NOW);
        let next = previous.clone().ticked(Time(NOW.0 + STEP));
        let camera = sample("pay-camera");
        let luma = luma(4);
        for (shown, current) in [
            (&previous, &next),
            (&previous, &previous),
            (&camera, &camera),
        ] {
            let mut frames = sent(shown);
            frames.invalidate();
            let rendered = region(render(
                &mut frames,
                Some(shown),
                current,
                true,
                blit(Some(&luma)),
            ));
            assert_eq!(rendered, Some(Region::WHOLE));
            assert_eq!(frames.sent(), &fresh(current, Some(&luma)));
        }
    }

    #[test]
    fn a_thousand_spinner_ticks_never_drift_from_a_full_redraw() {
        let mut previous = sample("status-starting").ticked(Time(Duration::ZERO));
        let mut frames = sent(&previous);
        for tick in 1..=1_000 {
            let next = previous.clone().ticked(Time(STEP * tick));
            stepped(&mut frames, &previous, &next, "status-starting");
            previous = next;
        }
    }

    #[test]
    fn leaving_a_patched_spinner_screen_redraws_the_next_whole() {
        let previous = sample("status-starting").ticked(NOW);
        let next = previous.clone().ticked(Time(NOW.0 + STEP));
        let mut frames = sent(&previous);
        stepped(&mut frames, &previous, &next, "tick");
        let status = running(Screen::Status(Kept::Nothing));
        stepped(&mut frames, &next, &status, "switch");
        let settings = running(Screen::Settings(Kept::Nothing));
        stepped(&mut frames, &status, &settings, "menu");
        let mut halted = sample("status-halted");
        if let Phase::Halted { restart, .. } = &mut halted.phase {
            *restart = Restart::Idle;
        }
        stepped(&mut frames, &settings, &halted, "halt");
    }
}
