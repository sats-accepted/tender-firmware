//! Specs 00, 01 and 07: the halted screen's ways past a store the node would not open.

use embedded_graphics::prelude::Point;

use crate::boundary::{Halt, NoRecovery, Recovery, Request};
use crate::button::Button;
use crate::causes::chain;
use crate::diagnostic;
use crate::frame::Frame;
use crate::layout::{Body, LINE_HEIGHT, SUBTITLE, SUBTITLE_SUPPORT, text, title};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{BAD, BODY_FONT, MUTED, TEXT, WAIT};

/// What the halted screen's PIN prompt was asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Behind {
    Recovery(Recovery),
    Wifi,
}

/// The wait for the restart a confirmed recovery asks for, or why there was none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Recovering {
    /// Waiting since `since` for the restart.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoRecovery,
    },
    /// No restart within [`ANSWER_WITHIN`].
    Unanswered,
}

impl Recovery {
    /// The halted screen's button that opens this recovery's warning.
    pub(crate) const fn opened_by(self) -> Button {
        match self {
            Self::ForceTakeover { .. } => Button::ForceTakeover,
            Self::StartFresh => Button::StartFreshStore,
        }
    }

    /// The warning's button that goes through with it.
    pub(crate) const fn confirmed_by(self) -> Button {
        match self {
            Self::ForceTakeover { .. } => Button::TakeOver,
            Self::StartFresh => Button::StartFresh,
        }
    }

    pub(crate) fn request(self) -> Request {
        let epoch = PinEpoch::default();
        match self {
            Self::ForceTakeover { lease_epoch } => Request::ForceTakeover { epoch, lease_epoch },
            Self::StartFresh => Request::StartFreshStore { epoch },
        }
    }

    pub(crate) fn draw_warning(self, support: bool, body: Body, frame: &mut Frame) {
        let (heading, lead, note) = match self {
            Self::ForceTakeover { .. } => (
                "Take over wallet?",
                "Another device is using this wallet. Power off the old device first so it \
                 cannot conflict with this one.",
                "Only continue if the old device is permanently off.",
            ),
            Self::StartFresh => (
                "Start fresh wallet?",
                "Starting fresh creates an empty backup. If this till already had channels, \
                 continuing can lose funds.",
                "Check Wi-Fi or contact support first. Only continue for a brand-new wallet.",
            ),
        };
        title(heading, BAD, frame);
        let top = if support {
            diagnostic::draw_support_pill(frame);
            SUBTITLE_SUPPORT
        } else {
            SUBTITLE
        };
        let lines = body.paragraph(lead, TEXT, top, frame);
        let next = top + i32::try_from(lines).unwrap_or(0) * LINE_HEIGHT + 12;
        body.paragraph(note, MUTED, next, frame);
    }
}

/// Draws the plain-English halted screen for a recoverable VSS store refusal, with a muted
/// diagnostic line for operators (full URL and cause chain stay on UART).
pub(crate) fn draw_halted(
    on: Halt,
    why: Option<&str>,
    support: bool,
    body: Body,
    frame: &mut Frame,
) {
    let (heading, explanation, detail) = match on {
        Halt::LeaseHeld { epoch } => (
            "Wallet in use",
            "Another device is using this wallet. Power off the other device before taking over, \
             or they will conflict.",
            format!("Lease held (epoch {epoch})"),
        ),
        Halt::StoreNotFound => (
            "No backup found",
            "The backup server has no state for this wallet. Check Wi-Fi or contact support \
             first if this till already had channels.",
            "Server holds no store for this seed".to_owned(),
        ),
        Halt::Config | Halt::Floor | Halt::Freshness | Halt::Other | Halt::Seed => return,
    };
    title(heading, BAD, frame);
    let top = if support {
        diagnostic::draw_support_pill(frame);
        SUBTITLE_SUPPORT
    } else {
        SUBTITLE
    };
    let lines = body.paragraph(explanation, TEXT, top, frame);
    let mut next = top + i32::try_from(lines).unwrap_or(0) * LINE_HEIGHT + 12;
    let detail_lines = body.paragraph(&detail, MUTED, next, frame);
    if let Some(why) = why {
        next += i32::try_from(detail_lines).unwrap_or(0) * LINE_HEIGHT + 12;
        body.paragraph(why, TEXT, next, frame);
    }
}

impl Recovering {
    /// The wait for a request made at `now`.
    pub(crate) fn asked(now: Time) -> Self {
        Self::Asking {
            since: now,
            spinner: Spinner::at(now),
        }
    }

    pub(crate) const fn asking(&self) -> bool {
        matches!(self, Self::Asking { .. })
    }

    /// The screen once main answers `error` at `now`, shown only while it waits.
    pub(crate) fn answered(self, error: NoRecovery, now: Time) -> Self {
        match self {
            Self::Asking { since, .. } if waiting(since, now) => Self::Failed { error },
            Self::Asking { .. } | Self::Failed { .. } | Self::Unanswered => self,
        }
    }

    /// The screen at `now`: a wait on its spinner's step then, or given up on.
    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Asking { since, .. } if waiting(since, now) => Self::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Self::Asking { .. } => Self::Unanswered,
            Self::Failed { .. } | Self::Unanswered => self,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Asking { spinner, .. } => Some((SPINNER, spinner)),
            Self::Failed { .. } | Self::Unanswered => None,
        }
    }

    /// Why there was no restart, once there was none.
    pub(crate) fn why(&self) -> Option<String> {
        match self {
            Self::Asking { .. } => None,
            Self::Failed { error } => Some(chain(error)),
            Self::Unanswered => Some(format!(
                "no answer from the board in {} s",
                ANSWER_WITHIN.as_secs()
            )),
        }
    }

    pub(crate) fn draw_restarting(&self, frame: &mut Frame) {
        if let Self::Asking { spinner, .. } = self {
            title("Restarting", WAIT, frame);
            text("restarting the board", BODY_FONT, MUTED, SUBTITLE, frame);
            spinner.draw(SPINNER, frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::*;
    use crate::boundary::{Answer, Elsewhere, Halt, Report};
    use crate::button::{Bar, Shown};
    use crate::model::Model;
    use crate::pay::CONFIRM_GUARD;
    use crate::sample::{NOW, samples};

    const PAST_GUARD: Time = Time(NOW.0.saturating_add(CONFIRM_GUARD));

    fn sample(name: &str) -> Model {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model)
            .unwrap()
    }

    /// The warning of each recovery, its button live, and the halted screen it opens from.
    fn warnings() -> [(Model, Model, Button, Request); 2] {
        let epoch = PinEpoch::default();
        let lease_epoch = core::num::NonZeroU64::new(7).unwrap();
        [
            (
                sample("halted-lease-held"),
                sample("halted-takeover-confirm"),
                Button::TakeOver,
                Request::ForceTakeover { epoch, lease_epoch },
            ),
            (
                sample("halted-store-not-found"),
                sample("halted-start-fresh-confirm"),
                Button::StartFresh,
                Request::StartFreshStore { epoch },
            ),
        ]
    }

    fn halted(model: Model, on: Halt) -> Model {
        let report = Report::Halted {
            code: on.into(),
            error: "halted".to_owned(),
            on,
        };
        model.reported(report, NOW)
    }

    #[test]
    fn a_recovery_is_asked_for_only_from_its_warning_once_the_guard_has_passed() {
        for (screen, _, confirms, expected) in warnings() {
            let opens = match expected {
                Request::ForceTakeover { .. } => Button::ForceTakeover,
                _ => Button::StartFreshStore,
            };
            let (warned, request) = screen.tapped(opens, NOW);
            assert_eq!(request, None);
            let early = Time(PAST_GUARD.0.saturating_sub(Duration::from_millis(1)));
            let guarded = warned.clone().ticked(early);
            assert_eq!(
                Bar::on(&guarded),
                Bar::Two(Shown::Live(Button::Cancel), Shown::Muted(confirms))
            );
            assert_eq!(guarded.clone().tapped(confirms, early), (guarded, None));
            let (asking, request) = warned.ticked(PAST_GUARD).tapped(confirms, PAST_GUARD);
            assert_eq!(request, Some(expected));
            assert_eq!(Bar::on(&asking), Bar::Empty);
        }
    }

    #[test]
    fn cancel_leaves_a_recovery_warning_for_the_halted_screen() {
        for (screen, warned, ..) in warnings() {
            let (left, request) = warned.tapped(Button::Cancel, PAST_GUARD);
            assert_eq!((left.phase, request), (screen.phase, None));
        }
    }

    #[test]
    fn a_refused_or_unanswered_recovery_offers_the_halts_buttons_again() {
        for (screen, warned, confirms, _) in warnings() {
            let (asking, _) = warned.tapped(confirms, PAST_GUARD);
            let error = NoRecovery::Elsewhere(Elsewhere::Halted);
            let refused = asking
                .clone()
                .answered(Answer::Recovery(error), PAST_GUARD)
                .0;
            assert_eq!(Bar::on(&refused), Bar::on(&screen));
            let given_up = asking.ticked(Time(PAST_GUARD.0 + ANSWER_WITHIN));
            assert_eq!(Bar::on(&given_up), Bar::on(&screen));
        }
    }

    #[test]
    fn a_repeated_halt_report_keeps_a_warning_only_while_the_halt_still_offers_it() {
        let warned = sample("halted-takeover-confirm");
        let lease = |epoch| Halt::lease_refused(Some(epoch));
        assert_eq!(Bar::on(&halted(warned.clone(), lease(7))), Bar::on(&warned));
        for on in [lease(8), Halt::StoreNotFound] {
            let dropped = halted(warned.clone(), on);
            assert_eq!(Bar::on(&dropped), Bar::on(&halted(sample("receive"), on)));
        }
        assert_eq!(
            Bar::on(&halted(warned, Halt::Freshness)),
            Bar::one(Button::Update)
        );
    }

    #[test]
    fn a_halt_on_the_freshness_cell_takes_no_recovery() {
        let halted = halted(sample("status-halted"), Halt::Freshness);
        for button in [
            Button::ForceTakeover,
            Button::StartFresh,
            Button::StartFreshStore,
            Button::TakeOver,
        ] {
            assert_eq!(
                halted.clone().tapped(button, PAST_GUARD),
                (halted.clone(), None)
            );
        }
    }
}
