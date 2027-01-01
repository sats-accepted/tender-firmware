//! Specs 03 and 07: the words of a seed whose backup is owed, shown on the running board behind
//! the owner PIN.

use embedded_graphics::prelude::Point;

use crate::boundary::{Answer, NoBackup, Request};
use crate::button::{Bar, Button};
use crate::causes::chain;
use crate::frame::Frame;
use crate::layout::{Body, SUBTITLE, text, title};
use crate::model::{ANSWER_WITHIN, Kept, Screen, Time, waiting};
use crate::pin::{PinEpoch, PinSession};
use crate::seed::{self, Backup};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{BODY_FONT, MUTED, WAIT};
use crate::target::Target;

/// The Back up seed screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SeedReveal {
    /// Waiting since `since` for the seed.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    ConfirmFailed {
        backup: Backup,
        error: NoBackup,
    },
    /// No answer to "I saved it" within [`ANSWER_WITHIN`].
    ConfirmUnanswered(Backup),
    /// Waiting since `since` for the backup to be stored.
    Confirming {
        backup: Backup,
        since: Time,
        spinner: Spinner,
    },
    Refused {
        error: NoBackup,
    },
    Shown(Backup),
    /// No seed within [`ANSWER_WITHIN`].
    Unanswered,
}

fn screen(reveal: SeedReveal, kept: Kept) -> Screen {
    Screen::SeedBackup {
        reveal: Box::new(reveal),
        kept,
    }
}

/// The screen that waits for the seed from `now`, and the request for it.
#[inline(never)]
pub(crate) fn asked(kept: Kept, now: Time) -> (Screen, Option<Request>) {
    let asking = SeedReveal::Asking {
        since: now,
        spinner: Spinner::at(now),
    };
    let request = Request::ReadSeedForBackup {
        epoch: PinEpoch::default(),
    };
    (screen(asking, kept), Some(request))
}

/// The running screen after a tap on the Back up seed screen; leaving it for the menu locks.
#[inline(never)]
pub(crate) fn tapped(
    mut reveal: Box<SeedReveal>,
    kept: Kept,
    target: Target,
    now: Time,
    session: &mut PinSession,
) -> (Screen, Option<Request>) {
    let mut request = None;
    let next = match (
        target,
        core::mem::replace(&mut *reveal, SeedReveal::Unanswered),
    ) {
        (
            Target::Button(Button::Back),
            SeedReveal::ConfirmFailed { backup, .. } | SeedReveal::ConfirmUnanswered(backup),
        ) => SeedReveal::Shown(backup),
        (
            Target::Button(Button::Back),
            SeedReveal::Refused { .. } | SeedReveal::Shown(_) | SeedReveal::Unanswered,
        ) => {
            session.relock();
            return (Screen::More(kept), None);
        }
        (Target::Button(Button::More), SeedReveal::Shown(backup)) => {
            SeedReveal::Shown(backup.turned())
        }
        (Target::Button(Button::Written), SeedReveal::Shown(backup)) => {
            request = Some(Request::ConfirmRunningBackup {
                entropy: backup.entropy().clone(),
                epoch: PinEpoch::default(),
            });
            SeedReveal::Confirming {
                backup,
                since: now,
                spinner: Spinner::at(now),
            }
        }
        (_, unchanged) => unchanged,
    };
    *reveal = next;
    (Screen::SeedBackup { reveal, kept }, request)
}

/// The running screen once the Back up seed screen is answered at `now`.
#[inline(never)]
pub(crate) fn answered(
    mut reveal: Box<SeedReveal>,
    kept: Kept,
    answer: Answer,
    now: Time,
) -> Screen {
    let next = match (
        answer,
        core::mem::replace(&mut *reveal, SeedReveal::Unanswered),
    ) {
        (Answer::BackupConfirmed(outcome), SeedReveal::Confirming { backup, since, .. })
            if waiting(since, now) =>
        {
            match outcome {
                Err(error) => SeedReveal::ConfirmFailed { backup, error },
                Ok(()) => return Screen::More(kept),
            }
        }
        (Answer::SeedForBackup(outcome), SeedReveal::Asking { since, .. })
            if waiting(since, now) =>
        {
            match outcome {
                Err(error) => SeedReveal::Refused { error },
                Ok(entropy) => SeedReveal::Shown(Backup::new(entropy)),
            }
        }
        (_, unchanged) => unchanged,
    };
    *reveal = next;
    Screen::SeedBackup { reveal, kept }
}

impl SeedReveal {
    pub(crate) const fn waiting(&self) -> bool {
        matches!(self, Self::Asking { .. } | Self::Confirming { .. })
    }

    #[inline(never)]
    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Asking { since, .. } if waiting(since, now) => Self::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Self::Asking { .. } => Self::Unanswered,
            Self::Confirming { backup, since, .. } if waiting(since, now) => Self::Confirming {
                backup,
                since,
                spinner: Spinner::at(now),
            },
            Self::Confirming { backup, .. } => Self::ConfirmUnanswered(backup),
            reveal @ (Self::ConfirmFailed { .. }
            | Self::ConfirmUnanswered(_)
            | Self::Refused { .. }
            | Self::Shown(_)
            | Self::Unanswered) => reveal,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Asking { spinner, .. } | Self::Confirming { spinner, .. } => {
                Some((SPINNER, spinner))
            }
            Self::ConfirmFailed { .. }
            | Self::ConfirmUnanswered(_)
            | Self::Refused { .. }
            | Self::Shown(_)
            | Self::Unanswered => None,
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Asking { .. } | Self::Confirming { .. } => Bar::Empty,
            Self::ConfirmFailed { .. }
            | Self::ConfirmUnanswered(_)
            | Self::Refused { .. }
            | Self::Unanswered => Bar::one(Button::Back),
            Self::Shown(backup) => backup.bar_after(Some(Button::Back)),
        }
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        let unanswered = |what: &str| {
            format!(
                "no answer from the board in {} s; {what}",
                ANSWER_WITHIN.as_secs()
            )
        };
        match self {
            Self::Asking { spinner, .. } => {
                title("Reading", WAIT, frame);
                text("reading the seed", BODY_FONT, MUTED, SUBTITLE, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::ConfirmFailed { error, .. } => body.failure("Not saved", &chain(error), frame),
            Self::ConfirmUnanswered(_) => body.failure(
                "No answer",
                &unanswered("the backup may or may not be confirmed"),
                frame,
            ),
            Self::Confirming { spinner, .. } => {
                title("Saving", WAIT, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Refused { error } => body.failure("Not shown", &chain(error), frame),
            Self::Shown(backup) => seed::draw_warned(backup, body, frame),
            Self::Unanswered => body.failure("No answer", &unanswered("try again"), frame),
        }
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use tender_fw_seed::Entropy;

    use super::*;
    use crate::model::{Model, Network, Phase};
    use crate::pin::{PinOutcome, PinStatus};
    use crate::remote::Permission;
    use crate::sample::{NOW, samples};
    use crate::{Elsewhere, Halt, Report, Ticket};

    const ZEROS: Entropy = Entropy::Twelve([0; 16]);
    const SET: PinStatus = PinStatus::Set {
        locked_for: Duration::ZERO,
    };

    fn owed(status: PinStatus) -> Model {
        let mut model = samples()
            .into_iter()
            .find(|sample| sample.name == "more-backup-needed")
            .unwrap()
            .model;
        model.pin_status(status, Duration::ZERO);
        model
    }

    fn typed(model: Model) -> (Model, Option<Request>) {
        "123456".chars().fold((model, None), |(model, _), digit| {
            model.tapped(Target::Key(crate::keyboard::Key::Char(digit)), NOW)
        })
    }

    fn reveal_of(model: &Model) -> Option<&SeedReveal> {
        match &model.phase {
            Phase::Running {
                screen: Screen::SeedBackup { reveal, .. },
                ..
            } => Some(reveal),
            _ => None,
        }
    }

    fn screen_of(model: &Model) -> &Screen {
        match &model.phase {
            Phase::Running { screen, .. } => screen,
            phase => panic!("{phase:?}"),
        }
    }

    /// The PIN entered and accepted after Back up seed, with what that asked main for.
    fn asked_after_unlock() -> (Model, Option<Request>) {
        let (prompted, request) = owed(SET).tapped(Button::BackUpSeed, NOW);
        assert_eq!(request, None);
        let (checking, request) = typed(prompted);
        let Some(Request::VerifyPin { epoch, ticket, .. }) = request else {
            panic!("{request:?}");
        };
        let outcome = PinOutcome::Verified;
        let (model, request) = checking.answered(Answer::PinVerified { outcome, ticket }, NOW);
        assert_eq!(request, Some(Request::ReadSeedForBackup { epoch }));
        (model, request)
    }

    fn shown() -> Model {
        let (asking, _) = asked_after_unlock();
        asking.answered(Answer::SeedForBackup(Ok(ZEROS)), NOW).0
    }

    #[test]
    fn the_words_show_only_once_the_pin_is_accepted_and_main_gives_the_seed() {
        let (asking, _) = asked_after_unlock();
        assert!(matches!(
            reveal_of(&asking),
            Some(SeedReveal::Asking { .. })
        ));
        assert_eq!(
            reveal_of(&shown()),
            Some(&SeedReveal::Shown(Backup::new(ZEROS)))
        );
    }

    #[test]
    fn an_owner_already_unlocked_is_asked_again() {
        let mut model = owed(SET);
        model.session.unlocked = true;
        let (model, request) = model.tapped(Button::BackUpSeed, NOW);
        assert_eq!(request, None);
        assert!(matches!(screen_of(&model), Screen::Pin { .. }));
    }

    #[test]
    fn with_no_pin_one_is_set_first_and_then_the_seed_asked_for() {
        let (set, request) = owed(PinStatus::Unset).tapped(Button::BackUpSeed, NOW);
        assert_eq!(request, None);
        let (confirm, _) = typed(set);
        let (saving, request) = typed(confirm);
        let Some(Request::SetPin { epoch, ticket, .. }) = request else {
            panic!("{request:?}");
        };
        let outcome = Ok(());
        let (model, request) = saving.answered(Answer::PinSet { outcome, ticket }, NOW);
        assert_eq!(request, Some(Request::ReadSeedForBackup { epoch }));
        assert!(matches!(reveal_of(&model), Some(SeedReveal::Asking { .. })));
    }

    #[test]
    fn a_damaged_pin_opens_no_seed() {
        let (model, request) = owed(PinStatus::Damaged).tapped(Button::BackUpSeed, NOW);
        assert_eq!(request, None);
        let (model, request) = typed(model);
        assert_eq!(request, None);
        assert_eq!(reveal_of(&model), None);
    }

    #[test]
    fn written_down_confirms_and_a_stored_backup_leaves_no_reminder() {
        let (confirming, request) = shown().tapped(Button::Written, NOW);
        let Some(Request::ConfirmRunningBackup { entropy, .. }) = request else {
            panic!("{request:?}");
        };
        assert_eq!(entropy, ZEROS);
        let (model, _) = confirming.answered(Answer::BackupConfirmed(Ok(())), NOW);
        assert!(matches!(screen_of(&model), Screen::More(_)));
        assert!(!model.backup_needed);
    }

    #[test]
    fn a_refused_confirm_keeps_the_reminder_and_back_returns_to_the_words() {
        let (confirming, _) = shown().tapped(Button::Written, NOW);
        let error = NoBackup::Write {
            reason: "full".to_owned(),
        };
        let (failed, _) = confirming.answered(Answer::BackupConfirmed(Err(error)), NOW);
        assert!(failed.backup_needed);
        let (words, _) = failed.tapped(Button::Back, NOW);
        assert_eq!(
            reveal_of(&words),
            Some(&SeedReveal::Shown(Backup::new(ZEROS)))
        );
    }

    #[test]
    fn a_seed_main_calls_acknowledged_ends_the_reminder() {
        let (asking, _) = asked_after_unlock();
        let answer = Answer::SeedForBackup(Err(NoBackup::Acknowledged));
        let (model, _) = asking.answered(answer, NOW);
        assert!(!model.backup_needed);
        assert!(matches!(
            reveal_of(&model),
            Some(SeedReveal::Refused { .. })
        ));
    }

    #[test]
    fn a_seed_that_comes_after_the_wait_is_given_up_is_not_shown() {
        let (asking, _) = asked_after_unlock();
        let late = Time(NOW.0 + ANSWER_WITHIN);
        let given_up = asking.ticked(late);
        assert_eq!(reveal_of(&given_up), Some(&SeedReveal::Unanswered));
        let (model, _) = given_up.answered(Answer::SeedForBackup(Ok(ZEROS)), late);
        assert_eq!(reveal_of(&model), Some(&SeedReveal::Unanswered));
    }

    #[test]
    fn back_leaves_for_the_menu_and_locks() {
        let shown = shown();
        let epoch = shown.session.epoch;
        let (model, _) = shown.tapped(Button::Back, NOW);
        assert!(matches!(screen_of(&model), Screen::More(_)));
        assert!(!model.session.unlocked);
        assert!(model.session.epoch > epoch);
    }

    #[test]
    fn a_lock_drops_the_words_with_or_without_a_pin() {
        for status in [SET, PinStatus::Unset] {
            let mut model = shown();
            model.pin_status(status, Duration::ZERO);
            model.lock_now();
            assert!(matches!(screen_of(&model), Screen::Status(_)), "{status:?}");
        }
    }

    #[test]
    fn a_halt_drops_the_words() {
        let report = Report::Halted {
            code: crate::DiagnosticCode::HaltOther,
            error: "halted".to_owned(),
            on: Halt::Other,
        };
        assert_eq!(reveal_of(&shown().reported(report, NOW)), None);
    }

    #[test]
    fn the_words_idle_lock_at_300_s_not_60() {
        let mut model = shown();
        model.note_activity(Duration::ZERO);
        model.tick_mono(Duration::from_secs(60));
        assert!(reveal_of(&model).is_some());
        model.tick_mono(Duration::from_secs(299));
        assert!(reveal_of(&model).is_some());
        model.tick_mono(Duration::from_secs(300));
        assert!(matches!(screen_of(&model), Screen::Status(_)));
    }

    #[test]
    fn only_regtest_may_see_or_tap_the_seed_screens() {
        let (prompt, _) = owed(SET).tapped(Button::BackUpSeed, NOW);
        let (set, _) = owed(PinStatus::Unset).tapped(Button::BackUpSeed, NOW);
        let states = [prompt, set, asked_after_unlock().0, shown()];
        for (network, expected) in [
            (Some(Network::Regtest), Permission::Open),
            (Some(Network::Mutinynet), Permission::Withheld),
            (None, Permission::Withheld),
        ] {
            for mut model in states.clone() {
                model.network = network;
                assert_eq!(model.capture(), expected, "{network:?}");
                assert_eq!(
                    model.act(crate::button::RIGHT.center()),
                    expected,
                    "{network:?}"
                );
            }
        }
    }

    #[test]
    fn only_regtest_may_tap_back_up_seed_or_written_down() {
        let row = crate::settings::row(3).center();
        for (network, expected) in [
            (Network::Regtest, Permission::Open),
            (Network::Mutinynet, Permission::Withheld),
        ] {
            let mut menu = owed(SET);
            menu.network = Some(network);
            assert_eq!(menu.act(row), expected, "{network:?}");
            let mut words = shown();
            words.network = Some(network);
            assert_eq!(words.act(crate::button::RIGHT.center()), expected);
        }
    }

    #[test]
    fn a_refusal_from_a_stopping_node_shows_why() {
        let (asking, _) = asked_after_unlock();
        let error = NoBackup::Elsewhere(Elsewhere::Halted);
        let answer = Answer::SeedForBackup(Err(error.clone()));
        let (model, _) = asking.answered(answer, NOW);
        assert_eq!(reveal_of(&model), Some(&SeedReveal::Refused { error }));
        assert_eq!(model.tickets, Ticket(1));
    }
}
