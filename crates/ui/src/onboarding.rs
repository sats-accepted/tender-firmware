//! Specs 01, 03 and 07: a shop till's first boot after Wi-Fi, its local currency, owner PIN and
//! wallet.

use embedded_graphics::prelude::Point;
use embedded_graphics::primitives::Rectangle;
use tender_fw_seed::Entropy;

use crate::boundary::{Answer, NoSave, Request, Ticket};
use crate::button::{Bar, Button};
use crate::causes::chain;
use crate::frame::Frame;
use crate::layout::{Body, LINE_HEIGHT, SUBTITLE, text, title};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::pin::{NoPin, PinEpoch, PinSetting};
use crate::seed::{self, Backup, Goal, Seed, Stored, Uncreated};
use crate::settings::{self, Pick};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BAD, BODY_FONT, MUTED, TEXT, WAIT};
use crate::target::Target;

/// The step the boot waits on, as main reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnboardingStep {
    Currency,
    Pin,
    Wallet,
}

/// Onboarding's screens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Onboarding {
    /// After Create wallet, until the seed comes or the wait is given up.
    Creating {
        since: Time,
        spinner: Spinner,
    },
    /// The currencies, and why the last choice was not stored, if it was not.
    Currency(Option<NoSave>),
    PinFailed(NoPin),
    PinPrompt,
    PinSet(PinSetting),
    /// No answer to the new PIN within [`ANSWER_WITHIN`].
    PinUnanswered,
    /// The words of the new seed, or the steps that restore one from its words.
    Seed(Seed),
    /// After a backup confirmed or put off, or an import, until the board restarts; `before`
    /// is where Back goes if it does not.
    Starting {
        before: Box<Onboarding>,
        state: Stored,
    },
    /// Create a wallet or restore one, and why the last Create made none, if it did not.
    Wallet(Option<Uncreated>),
    /// The new seed, its backup not yet chosen.
    WalletReady(Entropy),
}

/// How far below the menu's rows the currencies sit, to clear the line under the title.
const BELOW: Point = Point::new(0, 2 * LINE_HEIGHT);

const PIN_BUTTONS: [(Button, Rectangle); 2] = [
    (Button::SetPin, settings::row(2)),
    (Button::SkipPin, settings::row(3)),
];

const WALLET_BUTTONS: [(Button, Rectangle); 2] = [
    (Button::CreateWallet, settings::row(2)),
    (Button::RestoreWallet, settings::row(3)),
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
            OnboardingStep::Wallet => Self::Wallet(None),
        }
    }
}

impl Onboarding {
    /// The step of main's that shows this screen.
    pub(crate) const fn step(&self) -> OnboardingStep {
        match self {
            Self::Creating { .. }
            | Self::Seed(_)
            | Self::Starting { .. }
            | Self::Wallet(_)
            | Self::WalletReady(_) => OnboardingStep::Wallet,
            Self::Currency(_) => OnboardingStep::Currency,
            Self::PinFailed(_) | Self::PinPrompt | Self::PinSet(_) | Self::PinUnanswered => {
                OnboardingStep::Pin
            }
        }
    }

    pub(crate) const fn saving(&self) -> bool {
        match self {
            Self::Creating { .. }
            | Self::Starting {
                state: Stored::Asking { .. },
                ..
            } => true,
            Self::Currency(_)
            | Self::PinFailed(_)
            | Self::PinPrompt
            | Self::PinUnanswered
            | Self::Seed(_)
            | Self::Starting { .. }
            | Self::Wallet(_)
            | Self::WalletReady(_) => false,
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
        pin_mandatory: bool,
    ) -> (Self, Option<Request>) {
        match (target, self) {
            (Target::Button(Button::Back), Self::Currency(error)) => {
                (Self::Currency(error), Some(Request::BackToWelcome))
            }
            (Target::Button(Button::Back), screen @ (Self::PinFailed(_) | Self::PinSet(_)))
                if !screen.saving() =>
            {
                (Self::PinPrompt, None)
            }
            (Target::Button(Button::Back), Self::PinPrompt) => {
                (Self::PinPrompt, Some(Request::BackToCurrency))
            }
            (Target::Button(Button::Back), Self::PinUnanswered) => (Self::PinPrompt, None),
            (target, Self::Seed(seed)) => seed_tapped(seed, target, now),
            (Target::Button(Button::Back), Self::Starting { before, state })
                if !matches!(state, Stored::Asking { .. }) =>
            {
                (*before, None)
            }
            (Target::Button(Button::Back), Self::Wallet(uncreated)) => {
                (Self::Wallet(uncreated), Some(Request::BackToCurrency))
            }
            (Target::Button(Button::BackUpLater), Self::WalletReady(_)) => (
                starting(Self::Wallet(None), now),
                Some(Request::FinishOnboarding),
            ),
            (Target::Button(Button::BackUpNow), Self::WalletReady(entropy)) => {
                (Self::Seed(Seed::Backup(Backup::new(entropy))), None)
            }
            (Target::Button(Button::CreateWallet), Self::Wallet(_)) => {
                let creating = Self::Creating {
                    since: now,
                    spinner: Spinner::at(now),
                };
                (creating, Some(Request::CreateMerchantSeed))
            }
            (Target::Button(Button::PickCurrency(currency)), Self::Currency(_)) => (
                Self::Currency(None),
                Some(Request::ChooseCurrency(currency)),
            ),
            (Target::Button(Button::RestoreWallet), Self::Wallet(_)) => {
                (Self::Seed(Seed::Count(Goal::Restore)), None)
            }
            (Target::Button(Button::SetPin), Self::PinPrompt) => {
                (Self::PinSet(PinSetting::new()), None)
            }
            (Target::Button(Button::SkipPin), Self::PinPrompt) if !pin_mandatory => {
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
                Answer::Acknowledge(error) | Answer::Import(error),
                Self::Starting {
                    before,
                    state: Stored::Asking { since, .. },
                },
            ) if waiting(since, now) => Self::Starting {
                before,
                state: Stored::Failed { error },
            },
            (
                Answer::Create(Ok(entropy)),
                Self::Creating { .. } | Self::Wallet(Some(Uncreated::Unanswered)),
            ) => Self::WalletReady(entropy),
            (
                Answer::Create(Err(error)),
                Self::Creating { .. } | Self::Wallet(Some(Uncreated::Unanswered)),
            ) => Self::Wallet(Some(Uncreated::Refused(error))),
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
            Self::Creating { since, .. } if waiting(since, now) => Self::Creating {
                since,
                spinner: Spinner::at(now),
            },
            Self::Creating { .. } => Self::Wallet(Some(Uncreated::Unanswered)),
            screen @ (Self::Currency(_)
            | Self::PinFailed(_)
            | Self::PinPrompt
            | Self::PinUnanswered
            | Self::Seed(_)
            | Self::Starting {
                state: Stored::Failed { .. } | Stored::Unanswered,
                ..
            }
            | Self::Wallet(_)
            | Self::WalletReady(_)) => screen,
            Self::PinSet(mut setting) => {
                if setting.ticked(now) {
                    Self::PinSet(setting)
                } else {
                    Self::PinUnanswered
                }
            }
            Self::Starting {
                before,
                state: Stored::Asking { since, .. },
            } => Self::Starting {
                before,
                state: if waiting(since, now) {
                    Stored::Asking {
                        since,
                        spinner: Spinner::at(now),
                    }
                } else {
                    Stored::Unanswered
                },
            },
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Creating { spinner, .. }
            | Self::Starting {
                state: Stored::Asking { spinner, .. },
                ..
            } => Some((SPINNER, spinner)),
            Self::Currency(_)
            | Self::PinFailed(_)
            | Self::PinPrompt
            | Self::PinUnanswered
            | Self::Seed(_)
            | Self::Starting { .. }
            | Self::Wallet(_)
            | Self::WalletReady(_) => None,
            Self::PinSet(setting) => setting.spinner_mut(),
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Seed(seed) => seed.bar(),
            Self::WalletReady(_) => Bar::two(Button::BackUpLater, Button::BackUpNow),
            screen if screen.saving() => Bar::Empty,
            _ => Bar::one(Button::Back),
        }
    }

    /// What a tap at `point` lands on besides the bar's button.
    pub(crate) fn at(&self, point: Point, pin_mandatory: bool) -> Option<Target> {
        let hit = |(button, area): (Button, Rectangle)| {
            area.contains(point).then_some(Target::Button(button))
        };
        match self {
            Self::Creating { .. }
            | Self::PinFailed(_)
            | Self::PinUnanswered
            | Self::Starting { .. }
            | Self::WalletReady(_) => None,
            Self::Currency(_) => currencies().find_map(hit),
            Self::PinPrompt if pin_mandatory => hit(PIN_BUTTONS[0]),
            Self::PinPrompt => PIN_BUTTONS.into_iter().find_map(hit),
            Self::PinSet(setting) => setting.at(point),
            Self::Seed(seed) => seed.at(point),
            Self::Wallet(_) => WALLET_BUTTONS.into_iter().find_map(hit),
        }
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, pin_mandatory: bool, frame: &mut Frame) {
        match self {
            Self::Creating { spinner, .. } => {
                title("Creating wallet", WAIT, frame);
                text("storing a new seed", BODY_FONT, MUTED, SUBTITLE, frame);
                spinner.draw(SPINNER, frame);
            }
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
                if pin_mandatory {
                    body.paragraph(
                        "Set a 6-digit PIN to protect Send and Settings. Receiving stays open. This device requires it, and a forgotten PIN can't be reset.",
                        TEXT,
                        SUBTITLE,
                        frame,
                    );
                    let (first, above) = PIN_BUTTONS[0];
                    first.draw(above, ACCENT, frame);
                } else {
                    body.paragraph(
                        "Set a 6-digit PIN to protect Send and Settings. Staff can still accept \
                         payments.",
                        TEXT,
                        SUBTITLE,
                        frame,
                    );
                    draw_choices(PIN_BUTTONS, frame);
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
            Self::Seed(Seed::Backup(backup)) => seed::draw_warned(backup, body, frame),
            Self::Seed(seed) => seed::draw(seed, body, frame),
            Self::Starting { state, .. } => match state {
                Stored::Asking { spinner, .. } => {
                    title("Starting your till...", WAIT, frame);
                    spinner.draw(SPINNER, frame);
                }
                Stored::Failed { error } => body.failure("Not started", &chain(error), frame),
                Stored::Unanswered => body.failure(
                    "No restart",
                    &format!("no answer from the board in {} s", ANSWER_WITHIN.as_secs()),
                    frame,
                ),
            },
            Self::Wallet(uncreated) => draw_wallet(uncreated.as_ref(), body, frame),
            Self::WalletReady(_) => {
                title("Wallet ready", TEXT, frame);
                body.paragraph(
                    "Save in a password manager or on paper.",
                    WAIT,
                    SUBTITLE,
                    frame,
                );
                body.paragraph(
                    "Until your 12 words are saved, losing this device loses your funds.",
                    TEXT,
                    SUBTITLE + 3 * LINE_HEIGHT,
                    frame,
                );
            }
        }
    }
}

/// The row's two choices, the first in amber.
fn draw_choices(buttons: [(Button, Rectangle); 2], frame: &mut Frame) {
    let [(first, above), (second, below)] = buttons;
    first.draw(above, ACCENT, frame);
    // Not muted, which is how a disabled button draws.
    second.draw(below, TEXT, frame);
}

fn draw_wallet(uncreated: Option<&Uncreated>, body: Body, frame: &mut Frame) {
    title("Create wallet", TEXT, frame);
    body.paragraph(
        "Your wallet is a 12-word recovery phrase. It is the only way back to your funds if \
         this device is lost.",
        TEXT,
        SUBTITLE,
        frame,
    );
    draw_choices(WALLET_BUTTONS, frame);
    let why = uncreated.map(|uncreated| match uncreated {
        Uncreated::Refused(error) => chain(error),
        Uncreated::Unanswered => {
            format!("no answer from the board in {} s", ANSWER_WITHIN.as_secs())
        }
    });
    if let Some(why) = why {
        let [_, (_, last)] = WALLET_BUTTONS;
        let below = last.top_left.y + last.size.height.cast_signed() + LINE_HEIGHT;
        body.paragraph(&why, BAD, below, frame);
    }
}

fn starting(before: Onboarding, now: Time) -> Onboarding {
    Onboarding::Starting {
        before: Box::new(before),
        state: seed::asking(now),
    }
}

/// A tap on the seed screens inside onboarding: a backup confirmed or an import starts the till,
/// and Back from the word count returns to the wallet.
#[inline(never)]
fn seed_tapped(seed: Seed, target: Target, now: Time) -> (Onboarding, Option<Request>) {
    let before = seed.clone();
    match seed.tapped(target, now) {
        (_, Some(Request::Acknowledge(entropy))) => (
            starting(Onboarding::Seed(before), now),
            Some(Request::ConfirmSeedBackup(entropy)),
        ),
        (_, request @ Some(Request::Import(_))) => {
            (starting(Onboarding::Seed(before), now), request)
        }
        (Seed::Start(_), _) => (Onboarding::Wallet(None), None),
        (seed, request) => (Onboarding::Seed(seed), request),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boundary::{NoCreate, NoStore};
    use crate::button::AREA;
    use crate::keyboard::Key;
    use crate::mode::Currency;

    const NOW: Time = Time(core::time::Duration::from_secs(1_000));
    const TICKET: Ticket = Ticket(7);

    fn tap(screen: Onboarding, button: Button) -> (Onboarding, Option<Request>) {
        screen.tapped(Target::Button(button), NOW, TICKET, false)
    }

    fn typed(screen: Onboarding, digits: &str) -> (Onboarding, Option<Request>) {
        digits.chars().fold((screen, None), |(screen, _), digit| {
            screen.tapped(Target::Key(Key::Char(digit)), NOW, TICKET, false)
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
    fn skip_asks_main_to_go_on_unless_pin_is_mandatory() {
        assert_eq!(
            tap(Onboarding::PinPrompt, Button::SkipPin),
            (Onboarding::PinPrompt, Some(Request::SkipPin))
        );
        assert_eq!(
            Onboarding::PinPrompt.tapped(Target::Button(Button::SkipPin), NOW, TICKET, true),
            (Onboarding::PinPrompt, None)
        );
        assert_eq!(
            Onboarding::PinPrompt.at(PIN_BUTTONS[1].1.center(), true),
            None
        );
        assert_eq!(
            Onboarding::PinPrompt.at(PIN_BUTTONS[0].1.center(), true),
            Some(Target::Button(Button::SetPin))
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

    const ZEROS: Entropy = Entropy::Twelve([0; 16]);

    fn wallet_ready() -> Onboarding {
        tap(Onboarding::Wallet(None), Button::CreateWallet)
            .0
            .answered(Answer::Create(Ok(ZEROS)), NOW)
    }

    fn before_of(screen: Onboarding) -> Option<Onboarding> {
        match screen {
            Onboarding::Starting { before, .. } => Some(*before),
            _ => None,
        }
    }

    #[test]
    fn a_wallet_is_created_only_on_a_tap() {
        let entered = Onboarding::from(OnboardingStep::Wallet);
        assert_eq!(entered, Onboarding::Wallet(None));
        assert_eq!(entered.clone().ticked(NOW), entered);
        let (creating, request) = tap(entered, Button::CreateWallet);
        assert_eq!(request, Some(Request::CreateMerchantSeed));
        assert_eq!(creating.bar(), Bar::Empty);
    }

    #[test]
    fn a_create_refused_or_unanswered_shows_why_and_a_late_seed_is_taken() {
        let (creating, _) = tap(Onboarding::Wallet(None), Button::CreateWallet);
        let refused = NoCreate::Stored;
        assert_eq!(
            creating
                .clone()
                .answered(Answer::Create(Err(refused.clone())), NOW),
            Onboarding::Wallet(Some(Uncreated::Refused(refused)))
        );
        let unanswered = creating.ticked(Time(NOW.0 + ANSWER_WITHIN));
        assert_eq!(unanswered, Onboarding::Wallet(Some(Uncreated::Unanswered)));
        assert_eq!(
            unanswered.answered(Answer::Create(Ok(ZEROS)), NOW),
            Onboarding::WalletReady(ZEROS)
        );
    }

    #[test]
    fn a_put_off_backup_drops_the_seed_and_starts_the_till() {
        let (screen, request) = tap(wallet_ready(), Button::BackUpLater);
        assert_eq!(request, Some(Request::FinishOnboarding));
        assert_eq!(before_of(screen), Some(Onboarding::Wallet(None)));
    }

    #[test]
    fn a_backup_now_shows_the_words_and_their_tap_confirms_them() {
        let (words, request) = tap(wallet_ready(), Button::BackUpNow);
        assert_eq!(request, None);
        assert_eq!(words.bar(), Bar::one(Button::Written));
        let (screen, request) = tap(words.clone(), Button::Written);
        assert_eq!(request, Some(Request::ConfirmSeedBackup(ZEROS)));
        let failed = screen.answered(Answer::Acknowledge(NoStore::Differs), NOW);
        assert_eq!(failed.bar(), Bar::one(Button::Back));
        assert_eq!(tap(failed, Button::Back), (words, None));
    }

    #[test]
    fn a_start_unanswered_for_too_long_offers_back() {
        let (screen, _) = tap(wallet_ready(), Button::BackUpLater);
        let late = screen.ticked(Time(NOW.0 + ANSWER_WITHIN));
        assert_eq!(late.bar(), Bar::one(Button::Back));
        assert_eq!(tap(late, Button::Back), (Onboarding::Wallet(None), None));
    }

    #[test]
    fn restore_returns_to_the_wallet_from_the_word_count() {
        let (count, request) = tap(Onboarding::Wallet(None), Button::RestoreWallet);
        assert_eq!(request, None);
        assert_eq!(count, Onboarding::Seed(Seed::Count(Goal::Restore)));
        assert_eq!(tap(count, Button::Back), (Onboarding::Wallet(None), None));
    }

    #[test]
    fn back_from_the_wallet_asks_main_to_step_back() {
        assert_eq!(
            tap(Onboarding::Wallet(None), Button::Back).1,
            Some(Request::BackToCurrency)
        );
    }

    #[test]
    fn each_button_is_its_own_above_the_bar() {
        for screen in [
            Onboarding::Currency(None),
            Onboarding::PinPrompt,
            Onboarding::Wallet(None),
        ] {
            let buttons: Vec<_> = match screen {
                Onboarding::Currency(_) => currencies().collect(),
                Onboarding::Wallet(_) => WALLET_BUTTONS.to_vec(),
                _ => PIN_BUTTONS.to_vec(),
            };
            for (button, area) in buttons {
                assert!(area.top_left.y >= SUBTITLE + 2 * LINE_HEIGHT);
                assert!(area.top_left.y + area.size.height.cast_signed() < AREA.top_left.y);
                assert_eq!(
                    screen.at(area.center(), false),
                    Some(Target::Button(button))
                );
            }
        }
    }
}
