//! Specs 01 and 07: a shop till's first boot after Wi-Fi, its local currency and owner PIN.

use embedded_graphics::prelude::Point;
use embedded_graphics::primitives::Rectangle;

use crate::boundary::{Answer, NoSave, Request, Ticket};
use crate::button::{Bar, Button};
use crate::causes::chain;
use crate::frame::Frame;
use crate::layout::{Body, LINE_HEIGHT, SUBTITLE, title};
use crate::model::{ANSWER_WITHIN, Time};
use crate::pin::{NoPin, PinEpoch, PinSetting};
use crate::settings::{self, Pick};
use crate::spinner::Spinner;
use crate::style::{ACCENT, BAD, MUTED, TEXT};
use crate::target::Target;

/// The step the boot waits on, as main reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnboardingStep {
    Currency,
    Pin,
}

/// Onboarding's screens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Onboarding {
    /// The currencies, and why the last choice was not stored, if it was not.
    Currency(Option<NoSave>),
    PinFailed(NoPin),
    PinPrompt,
    PinSet(PinSetting),
    /// No answer to the new PIN within [`ANSWER_WITHIN`].
    PinUnanswered,
}

/// How far below the menu's rows the currencies sit, to clear the line under the title.
const BELOW: Point = Point::new(0, 2 * LINE_HEIGHT);

const PIN_BUTTONS: [(Button, Rectangle); 2] = [
    (Button::SetPin, settings::row(2)),
    (Button::SkipPin, settings::row(3)),
];

fn currencies() -> impl Iterator<Item = (Button, Rectangle)> {
    settings::options(Pick::Currency)
        .map(|(button, area)| (button, Rectangle::new(area.top_left + BELOW, area.size)))
}

impl From<OnboardingStep> for Onboarding {
    fn from(step: OnboardingStep) -> Self {
        match step {
            OnboardingStep::Currency => Self::Currency(None),
            OnboardingStep::Pin => Self::PinPrompt,
        }
    }
}

impl Onboarding {
    /// The step of main's that shows this screen.
    pub(crate) const fn step(&self) -> OnboardingStep {
        match self {
            Self::Currency(_) => OnboardingStep::Currency,
            Self::PinFailed(_) | Self::PinPrompt | Self::PinSet(_) | Self::PinUnanswered => {
                OnboardingStep::Pin
            }
        }
    }

    pub(crate) const fn saving(&self) -> bool {
        match self {
            Self::Currency(_) | Self::PinFailed(_) | Self::PinPrompt | Self::PinUnanswered => false,
            Self::PinSet(setting) => setting.saving(),
        }
    }

    /// The screen after a tap on `target` at `now`, and the request it makes, a new PIN's with
    /// `ticket`.
    #[inline(never)]
    pub(crate) fn tapped(
        self,
        target: Target,
        now: Time,
        ticket: Ticket,
    ) -> (Self, Option<Request>) {
        match (target, self) {
            (Target::Button(Button::Back), Self::Currency(error)) => {
                (Self::Currency(error), Some(Request::BackToWelcome))
            }
            (Target::Button(Button::Back), Self::PinPrompt) => {
                (Self::PinPrompt, Some(Request::BackToCurrency))
            }
            (Target::Button(Button::Back), screen) if !screen.saving() => (Self::PinPrompt, None),
            (Target::Button(Button::PickCurrency(currency)), Self::Currency(_)) => (
                Self::Currency(None),
                Some(Request::ChooseCurrency(currency)),
            ),
            (Target::Button(Button::SetPin), Self::PinPrompt) => {
                (Self::PinSet(PinSetting::new()), None)
            }
            (Target::Button(Button::SkipPin), Self::PinPrompt) => {
                (Self::PinPrompt, Some(Request::SkipPin))
            }
            (Target::Key(key), Self::PinSet(setting)) => {
                let (setting, request) = setting.pressed(key, now, PinEpoch::default(), ticket);
                (Self::PinSet(setting), request)
            }
            (_, screen) => (screen, None),
        }
    }

    /// The screen once `answer` comes at `now`. A stored PIN keeps the wait until main reports
    /// the next step.
    pub(crate) fn answered(self, answer: Answer, now: Time) -> Self {
        match (answer, self) {
            (
                Answer::PinSet {
                    outcome: Err(error),
                    ticket,
                },
                Self::PinSet(setting),
            ) if setting.awaits(ticket, now) => Self::PinFailed(error),
            (Answer::Saved(Err(error)), Self::Currency(_)) => Self::Currency(Some(error)),
            (_, screen) => screen,
        }
    }

    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            screen @ (Self::Currency(_)
            | Self::PinFailed(_)
            | Self::PinPrompt
            | Self::PinUnanswered) => screen,
            Self::PinSet(mut setting) => {
                if setting.ticked(now) {
                    Self::PinSet(setting)
                } else {
                    Self::PinUnanswered
                }
            }
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Currency(_) | Self::PinFailed(_) | Self::PinPrompt | Self::PinUnanswered => None,
            Self::PinSet(setting) => setting.spinner_mut(),
        }
    }

    pub(crate) const fn bar(&self) -> Bar {
        if self.saving() {
            Bar::Empty
        } else {
            Bar::one(Button::Back)
        }
    }

    /// What a tap at `point` lands on besides the bar's button.
    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        let hit = |(button, area): (Button, Rectangle)| {
            area.contains(point).then_some(Target::Button(button))
        };
        match self {
            Self::Currency(_) => currencies().find_map(hit),
            Self::PinFailed(_) | Self::PinUnanswered => None,
            Self::PinPrompt => PIN_BUTTONS.into_iter().find_map(hit),
            Self::PinSet(setting) => setting.at(point),
        }
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match self {
            Self::Currency(error) => {
                title("Local currency", TEXT, frame);
                body.paragraph("Choose your till currency", MUTED, SUBTITLE, frame);
                let mut bottom = SUBTITLE;
                for (button, area) in currencies() {
                    button.draw(area, ACCENT, frame);
                    bottom = area.top_left.y + area.size.height.cast_signed();
                }
                if let Some(error) = error {
                    body.paragraph(&chain(error), BAD, bottom + LINE_HEIGHT, frame);
                }
            }
            Self::PinFailed(error) => body.failure("Not done", &chain(error), frame),
            Self::PinPrompt => {
                title("Owner PIN", TEXT, frame);
                body.paragraph(
                    "Set a 6-digit PIN to protect Send and Settings. Staff can still accept \
                     payments.",
                    TEXT,
                    SUBTITLE,
                    frame,
                );
                for (button, area) in PIN_BUTTONS {
                    // Not muted, which is how a disabled button draws.
                    let colour = if button == Button::SetPin {
                        ACCENT
                    } else {
                        TEXT
                    };
                    button.draw(area, colour, frame);
                }
            }
            Self::PinSet(setting) => setting.draw(frame),
            Self::PinUnanswered => body.failure(
                "No answer",
                &format!(
                    "no answer from the board in {} s; the PIN may or may not have been set",
                    ANSWER_WITHIN.as_secs()
                ),
                frame,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::AREA;
    use crate::keyboard::Key;
    use crate::mode::Currency;

    const NOW: Time = Time(core::time::Duration::from_secs(1_000));
    const TICKET: Ticket = Ticket(7);

    fn tap(screen: Onboarding, button: Button) -> (Onboarding, Option<Request>) {
        screen.tapped(Target::Button(button), NOW, TICKET)
    }

    fn typed(screen: Onboarding, digits: &str) -> (Onboarding, Option<Request>) {
        digits.chars().fold((screen, None), |(screen, _), digit| {
            screen.tapped(Target::Key(Key::Char(digit)), NOW, TICKET)
        })
    }

    fn saving() -> Onboarding {
        let (set, _) = tap(Onboarding::PinPrompt, Button::SetPin);
        typed(typed(set, "123456").0, "123456").0
    }

    #[test]
    fn a_currency_asks_to_be_stored_and_a_refusal_shows() {
        let (screen, request) = tap(
            Onboarding::Currency(None),
            Button::PickCurrency(Currency::Krw),
        );
        assert_eq!(request, Some(Request::ChooseCurrency(Currency::Krw)));
        assert_eq!(
            screen.answered(Answer::Saved(Err(NoSave::Locked)), NOW),
            Onboarding::Currency(Some(NoSave::Locked))
        );
    }

    #[test]
    fn back_goes_a_step_back() {
        assert_eq!(
            tap(Onboarding::Currency(None), Button::Back).1,
            Some(Request::BackToWelcome)
        );
        assert_eq!(
            tap(Onboarding::PinPrompt, Button::Back).1,
            Some(Request::BackToCurrency)
        );
        let (set, _) = tap(Onboarding::PinPrompt, Button::SetPin);
        assert_eq!(tap(set, Button::Back), (Onboarding::PinPrompt, None));
    }

    #[test]
    fn skip_asks_main_to_go_on() {
        assert_eq!(
            tap(Onboarding::PinPrompt, Button::SkipPin),
            (Onboarding::PinPrompt, Some(Request::SkipPin))
        );
    }

    #[test]
    fn a_pin_typed_twice_is_sent_and_a_refusal_shows() {
        let (set, _) = tap(Onboarding::PinPrompt, Button::SetPin);
        let (_, request) = typed(typed(set, "123456").0, "123456");
        assert!(
            matches!(request, Some(Request::SetPin { ticket: TICKET, .. })),
            "{request:?}"
        );
        let answer = |ticket| Answer::PinSet {
            outcome: Err(NoPin::Damaged),
            ticket,
        };
        assert_eq!(saving().answered(answer(Ticket(8)), NOW), saving());
        assert_eq!(
            saving().answered(answer(TICKET), NOW),
            Onboarding::PinFailed(NoPin::Damaged)
        );
    }

    #[test]
    fn two_pins_that_differ_start_again() {
        let (set, _) = tap(Onboarding::PinPrompt, Button::SetPin);
        let (screen, request) = typed(typed(set, "123456").0, "654321");
        assert_eq!(request, None);
        assert_eq!(screen.bar(), Bar::one(Button::Back));
    }

    #[test]
    fn a_new_pin_unanswered_for_too_long_is_given_up_on() {
        let late = Time(NOW.0 + ANSWER_WITHIN);
        assert_eq!(saving().ticked(late), Onboarding::PinUnanswered);
        assert_eq!(saving().bar(), Bar::Empty);
    }

    #[test]
    fn a_stored_pin_waits_for_the_next_step() {
        let stored = Answer::PinSet {
            outcome: Ok(()),
            ticket: TICKET,
        };
        assert_eq!(saving().answered(stored, NOW), saving());
    }

    #[test]
    fn each_button_is_its_own_above_the_bar() {
        for screen in [Onboarding::Currency(None), Onboarding::PinPrompt] {
            let buttons: Vec<_> = match screen {
                Onboarding::Currency(_) => currencies().collect(),
                _ => PIN_BUTTONS.to_vec(),
            };
            for (button, area) in buttons {
                assert!(area.top_left.y >= SUBTITLE + 2 * LINE_HEIGHT);
                assert!(area.top_left.y + area.size.height.cast_signed() < AREA.top_left.y);
                assert_eq!(screen.at(area.center()), Some(Target::Button(button)));
            }
        }
    }
}
