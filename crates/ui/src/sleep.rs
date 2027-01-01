//! Spec 01, Screen sleep: when the screen turns off after inactivity and what wakes it.

use core::time::Duration;

use embedded_graphics::prelude::Point;

use crate::model::{Invoicing, Model, Phase, Receive, Restart, Screen};
use crate::onchain::OnchainStage;
use crate::pay::PayScreen;
use crate::pin::SEED_BACKUP_TIMEOUT;
use crate::settings::Updating;

/// The inactivity after which the screen turns off.
const SCREEN_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PowerState {
    Asleep,
    Awake {
        last_active: Duration,
        /// True after a non-touch wake until a lifted read is seen, so a finger already resting
        /// on the dark panel is swallowed instead of pressing a button.
        swallow_resting: bool,
    },
    /// Lit by a touch whose finger has not lifted yet.
    Waking,
}

/// What an input or an observation did to the screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerTransition {
    Slept,
    Unchanged,
    Woke,
}

impl PowerTransition {
    /// Both transitions in order: the later change, if it made one.
    #[must_use]
    pub const fn then(self, next: Self) -> Self {
        match next {
            Self::Slept | Self::Woke => next,
            Self::Unchanged => self,
        }
    }
}

/// What a touch sample gives the screens and does to the screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TouchStep {
    /// The finger the screens see, `None` for lifted or swallowed.
    pub point: Option<Point>,
    /// Part of a wake gesture, its lift sample included.
    pub swallowed: bool,
    pub transition: PowerTransition,
}

/// Whether the screen is lit, on a monotonic clock the caller passes as time since any fixed start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenPower {
    state: PowerState,
    was_halted: bool,
}

impl ScreenPower {
    /// A lit screen, active at `at`.
    #[must_use]
    pub const fn new(at: Duration) -> Self {
        Self {
            state: PowerState::Awake {
                last_active: at,
                swallow_resting: false,
            },
            was_halted: false,
        }
    }

    #[must_use]
    pub const fn is_asleep(&self) -> bool {
        matches!(self.state, PowerState::Asleep)
    }

    /// The finger read at `at`, `None` if lifted. Only a successful read is a sample.
    pub fn touch_input(&mut self, sample: Option<Point>, at: Duration) -> TouchStep {
        let (state, point, swallowed, transition) = match (self.state, sample) {
            (PowerState::Asleep, None) => {
                (PowerState::Asleep, None, false, PowerTransition::Unchanged)
            }
            (PowerState::Asleep, Some(_)) => {
                (PowerState::Waking, None, true, PowerTransition::Woke)
            }
            (
                PowerState::Awake {
                    swallow_resting: true,
                    ..
                },
                Some(_),
            ) => (PowerState::Waking, None, true, PowerTransition::Unchanged),
            (
                PowerState::Awake {
                    swallow_resting: false,
                    ..
                },
                Some(point),
            ) => (
                PowerState::Awake {
                    last_active: at,
                    swallow_resting: false,
                },
                Some(point),
                false,
                PowerTransition::Unchanged,
            ),
            (PowerState::Awake { last_active, .. }, None) => (
                PowerState::Awake {
                    last_active,
                    swallow_resting: false,
                },
                None,
                false,
                PowerTransition::Unchanged,
            ),
            (PowerState::Waking, None) => (
                PowerState::Awake {
                    last_active: at,
                    swallow_resting: false,
                },
                None,
                true,
                PowerTransition::Unchanged,
            ),
            (PowerState::Waking, Some(_)) => {
                (PowerState::Waking, None, true, PowerTransition::Unchanged)
            }
        };
        self.state = state;
        TouchStep {
            point,
            swallowed,
            transition,
        }
    }

    /// Activity at `at` other than the finger: wakes the screen and restarts the timeout.
    pub fn note_activity(&mut self, at: Duration) -> PowerTransition {
        let (state, transition) = match self.state {
            PowerState::Asleep => (
                PowerState::Awake {
                    last_active: at,
                    swallow_resting: true,
                },
                PowerTransition::Woke,
            ),
            PowerState::Awake {
                swallow_resting, ..
            } => (
                PowerState::Awake {
                    last_active: at,
                    swallow_resting,
                },
                PowerTransition::Unchanged,
            ),
            PowerState::Waking => (PowerState::Waking, PowerTransition::Unchanged),
        };
        self.state = state;
        transition
    }

    /// The model as of `at`, once a pass. `can_sleep` is false while a sleeping screen could not
    /// be woken by touch, or a press is under way that sleep would split.
    pub fn observe(&mut self, model: &Model, can_sleep: bool, at: Duration) -> PowerTransition {
        let halted = matches!(model.phase, Phase::Halted { .. });
        let entered_halted = halted && !self.was_halted;
        self.was_halted = halted;
        if !can_sleep || entered_halted || !allows_sleep(model) {
            return self.note_activity(at);
        }
        match self.state {
            PowerState::Awake { last_active, .. }
                if at.saturating_sub(last_active) >= timeout(model) =>
            {
                self.state = PowerState::Asleep;
                PowerTransition::Slept
            }
            PowerState::Asleep | PowerState::Awake { .. } | PowerState::Waking => {
                PowerTransition::Unchanged
            }
        }
    }
}

/// The inactivity after which the model's screen turns off.
const fn timeout(model: &Model) -> Duration {
    if model.shows_words() {
        SEED_BACKUP_TIMEOUT
    } else {
        SCREEN_TIMEOUT
    }
}

/// Whether nothing on the model's screen is waited for or shown to be scanned or read.
fn allows_sleep(model: &Model) -> bool {
    match &model.phase {
        Phase::Halted { restart, .. } => {
            !restart.asking() && !restart.checking() && !matches!(restart, Restart::Support { .. })
        }
        Phase::Running { screen, .. } => match screen {
            Screen::Activity { .. }
            | Screen::Amount { .. }
            | Screen::More(_)
            | Screen::Settings(_)
            | Screen::Status(_)
            | Screen::TimeZone { .. } => true,
            Screen::Bump { bump, .. } => bump.allows_sleep(),
            Screen::Choosing { choosing, .. } => !choosing.saving(),
            Screen::Invoice { invoicing, .. } => match invoicing {
                Invoicing::Asking { .. } | Invoicing::Lapsed { .. } | Invoicing::Shown { .. } => {
                    false
                }
                Invoicing::Expired
                | Invoicing::Failed { .. }
                | Invoicing::Received { .. }
                | Invoicing::Unanswered
                | Invoicing::Unwatched { .. } => true,
            },
            Screen::Pay { pay, .. } => match pay {
                PayScreen::Onchain(onchain) => match onchain.stage {
                    OnchainStage::Confirm { .. }
                    | OnchainStage::CustomFee { .. }
                    | OnchainStage::Sending { .. } => false,
                    OnchainStage::Amount { .. }
                    | OnchainStage::Failed { .. }
                    | OnchainStage::PreflightFailed { .. }
                    | OnchainStage::Sent { .. } => true,
                },
                PayScreen::Camera { .. }
                | PayScreen::Confirm { expired: false, .. }
                | PayScreen::Parsing { .. }
                | PayScreen::Preparing { .. }
                | PayScreen::Sending { .. } => false,
                PayScreen::CameraFailed { .. }
                | PayScreen::Confirm { expired: true, .. }
                | PayScreen::SendAmount { .. }
                | PayScreen::SendFailed { .. }
                | PayScreen::Sent { .. }
                | PayScreen::TypeAddress { .. } => true,
            },
            Screen::Pin { pin, .. } => !pin.waiting(),
            Screen::Sweep { sweep, .. } => !sweep.in_flight() && !sweep.is_camera(),
            Screen::Receive { receive, .. } => match receive {
                Receive::Address(_) | Receive::Asking { .. } => false,
                Receive::Failed { .. } | Receive::Unanswered => true,
            },
            Screen::SeedBackup { reveal, .. } => !reveal.waiting(),
            Screen::Setup { .. } | Screen::Support { .. } | Screen::Why { .. } => false,
            Screen::Update { update, .. } => match update {
                Updating::Asking { .. } => false,
                Updating::Failed { .. } | Updating::Unanswered => true,
            },
        },
        Phase::Onboarding(_)
        | Phase::Seed(_)
        | Phase::Setup(_)
        | Phase::Starting { .. }
        | Phase::Welcome(_) => false,
        Phase::SeedLocked(unlock) => !unlock.checking(),
        Phase::SetupLocked(gate) => !gate.waiting(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use proptest::prelude::*;

    use super::*;
    use crate::boundary::{Answer, Halt, NoJoin, Ticket};
    use crate::button::Button;
    use crate::mode::Currency;
    use crate::model::{Kept, Restart};
    use crate::sample::{NOW, Sample, samples};
    use crate::settings::Choosing;
    use crate::setup::Joining;

    const FINGER: Point = Point::new(100, 200);

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    static SAMPLES: LazyLock<Vec<Sample>> = LazyLock::new(samples);
    static STATUS: LazyLock<Model> = LazyLock::new(|| named("status-running"));
    static INVOICE_JIT: LazyLock<Model> = LazyLock::new(|| named("invoice-jit"));

    fn named(name: &str) -> Model {
        SAMPLES
            .iter()
            .find(|sample| sample.name == name)
            .map_or_else(|| panic!("no sample {name}"), |sample| sample.model.clone())
    }

    fn status() -> &'static Model {
        &STATUS
    }

    /// A screen that fell asleep on the status screen at 60 s.
    fn asleep() -> ScreenPower {
        let mut power = ScreenPower::new(Duration::ZERO);
        assert_eq!(
            power.observe(status(), true, SCREEN_TIMEOUT),
            PowerTransition::Slept
        );
        power
    }

    const fn step(point: Option<Point>, swallowed: bool, transition: PowerTransition) -> TouchStep {
        TouchStep {
            point,
            swallowed,
            transition,
        }
    }

    #[test]
    fn the_screen_sleeps_at_the_timeout_and_not_before() {
        let mut power = ScreenPower::new(secs(5));
        let short = Duration::new(64, 999_999_999);
        assert_eq!(
            power.observe(status(), true, short),
            PowerTransition::Unchanged
        );
        assert!(!power.is_asleep());
        assert_eq!(
            power.observe(status(), true, secs(65)),
            PowerTransition::Slept
        );
        assert!(power.is_asleep());
        assert_eq!(
            power.observe(status(), true, secs(200)),
            PowerTransition::Unchanged
        );
        assert!(power.is_asleep());
    }

    #[test]
    fn the_seed_words_stay_lit_until_300_s_not_60() {
        let words = named("more-backup-words");
        let mut power = ScreenPower::new(Duration::ZERO);
        assert_eq!(
            power.observe(&words, true, secs(60)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(&words, true, secs(299)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(&words, true, secs(300)),
            PowerTransition::Slept
        );
    }

    #[test]
    fn a_touch_restarts_the_timeout_and_a_lift_does_not() {
        let mut power = ScreenPower::new(Duration::ZERO);
        assert_eq!(
            power.touch_input(Some(FINGER), secs(30)),
            step(Some(FINGER), false, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.touch_input(None, secs(50)),
            step(None, false, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.observe(status(), true, secs(89)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(status(), true, secs(90)),
            PowerTransition::Slept
        );
    }

    #[test]
    fn a_wake_press_drag_and_lift_are_swallowed_and_the_next_press_is_not() {
        let mut power = asleep();
        assert_eq!(
            power.touch_input(None, secs(70)),
            step(None, false, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.touch_input(Some(FINGER), secs(71)),
            step(None, true, PowerTransition::Woke)
        );
        assert_eq!(
            power.touch_input(Some(Point::new(10, 10)), secs(72)),
            step(None, true, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.touch_input(None, secs(73)),
            step(None, true, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.touch_input(Some(FINGER), secs(74)),
            step(Some(FINGER), false, PowerTransition::Unchanged)
        );
    }

    #[test]
    fn the_timeout_after_a_wake_starts_at_the_lift() {
        let mut power = asleep();
        let _ = power.touch_input(Some(FINGER), secs(70));
        assert_eq!(
            power.observe(status(), true, secs(500)),
            PowerTransition::Unchanged
        );
        let _ = power.touch_input(None, secs(500));
        assert_eq!(
            power.observe(status(), true, secs(559)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(status(), true, secs(560)),
            PowerTransition::Slept
        );
    }

    #[test]
    fn a_held_finger_never_sleeps() {
        let mut power = ScreenPower::new(Duration::ZERO);
        for at in (0..600).map(secs) {
            let _ = power.touch_input(Some(FINGER), at);
            assert_eq!(
                power.observe(status(), true, at),
                PowerTransition::Unchanged
            );
        }
    }

    #[test]
    fn a_finger_resting_through_a_non_touch_wake_is_swallowed_until_lift() {
        let mut power = asleep();
        assert_eq!(power.note_activity(secs(70)), PowerTransition::Woke);
        assert_eq!(
            power.touch_input(Some(FINGER), secs(71)),
            step(None, true, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.touch_input(None, secs(72)),
            step(None, true, PowerTransition::Unchanged)
        );
        assert_eq!(
            power.touch_input(Some(FINGER), secs(73)),
            step(Some(FINGER), false, PowerTransition::Unchanged)
        );
    }

    #[test]
    fn activity_wakes_and_restarts_the_timeout() {
        let mut power = asleep();
        assert_eq!(power.note_activity(secs(70)), PowerTransition::Woke);
        assert_eq!(power.note_activity(secs(80)), PowerTransition::Unchanged);
        assert_eq!(
            power.observe(status(), true, secs(139)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(status(), true, secs(140)),
            PowerTransition::Slept
        );
    }

    #[test]
    fn a_screen_that_cannot_sleep_wakes_and_stays_lit() {
        let mut power = asleep();
        assert_eq!(
            power.observe(status(), false, secs(70)),
            PowerTransition::Woke
        );
        assert_eq!(
            power.observe(status(), false, secs(600)),
            PowerTransition::Unchanged
        );
        assert!(!power.is_asleep());
        assert_eq!(
            power.observe(status(), true, secs(659)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(status(), true, secs(660)),
            PowerTransition::Slept
        );
    }

    #[test]
    fn a_screen_waited_on_wakes_a_sleeping_screen() {
        let mut power = asleep();
        assert_eq!(
            power.observe(&named("invoice-jit"), true, secs(70)),
            PowerTransition::Woke
        );
    }

    #[test]
    fn a_halt_wakes_once_and_sleeps_again_after_the_timeout() {
        let mut power = asleep();
        let halted = named("status-halted");
        assert_eq!(
            power.observe(&halted, true, secs(70)),
            PowerTransition::Woke
        );
        assert_eq!(
            power.observe(&halted, true, secs(129)),
            PowerTransition::Unchanged
        );
        assert_eq!(
            power.observe(&halted, true, secs(130)),
            PowerTransition::Slept
        );
        assert_eq!(
            power.observe(&halted, true, secs(500)),
            PowerTransition::Unchanged
        );
        assert!(power.is_asleep());
    }

    #[test]
    fn a_halt_restarts_the_timeout_of_a_lit_screen() {
        let mut power = ScreenPower::new(Duration::ZERO);
        assert_eq!(
            power.observe(&named("status-halted"), true, secs(100)),
            PowerTransition::Unchanged
        );
        assert!(!power.is_asleep());
    }

    #[test]
    fn a_later_transition_wins_unless_it_changed_nothing() {
        use PowerTransition::{Slept, Unchanged, Woke};
        let table = [
            (Slept, Slept, Slept),
            (Slept, Unchanged, Slept),
            (Slept, Woke, Woke),
            (Unchanged, Slept, Slept),
            (Unchanged, Unchanged, Unchanged),
            (Unchanged, Woke, Woke),
            (Woke, Slept, Slept),
            (Woke, Unchanged, Woke),
            (Woke, Woke, Woke),
        ];
        for (first, next, merged) in table {
            assert_eq!(first.then(next), merged, "{first:?} then {next:?}");
        }
    }

    #[test]
    fn only_screens_nobody_waits_on_allow_sleep() {
        let inhibiting: Vec<_> = samples()
            .into_iter()
            .filter(|sample| !allows_sleep(&sample.model))
            .map(|Sample { name, .. }| name)
            .collect();
        assert_eq!(inhibiting, INHIBITING);
    }

    /// The states no sample draws.
    #[test]
    fn states_without_a_sample_allow_sleep_once_nothing_is_waited_for() {
        let invoice = |invoicing| {
            let mut model = status().clone();
            if let Phase::Running { screen, .. } = &mut model.phase {
                *screen = Screen::Invoice {
                    invoicing,
                    kept: Kept::Nothing,
                };
            }
            model
        };
        assert!(allows_sleep(&invoice(Invoicing::Unanswered)));
        let halted = |restart| Model {
            backup_needed: false,
            battery: None,
            fused: false,
            fw: crate::model::workspace_version(),
            last_peers: None,
            last_synced_at: None,
            preferences: crate::mode::Preferences::default(),
            rates: std::sync::Arc::default(),
            network: status().network,
            support_email: None,
            time_zone: crate::time_zone::TzOffset::default(),
            phase: Phase::Halted {
                code: crate::DiagnosticCode::HaltOther,
                error: "halted".to_owned(),
                on: Halt::Other,
                restart,
            },
            tickets: Ticket::default(),
            session: Box::default(),
            sweep_configured: false,
        };
        assert!(allows_sleep(&halted(Restart::Idle)));
        assert!(allows_sleep(&halted(Restart::Setup(Joining::Unanswered))));
        let (refused, _) = named("status-halted")
            .tapped(Button::Wifi, NOW)
            .0
            .answered(Answer::Setup(NoJoin::Showing), NOW);
        assert!(matches!(
            refused.phase,
            Phase::Halted {
                restart: Restart::Setup(Joining::Failed { .. }),
                ..
            }
        ));
        assert!(allows_sleep(&refused));
        let (saving, _) = named("currency").tapped(Button::PickCurrency(Currency::Eur), NOW);
        assert!(matches!(
            saving.phase,
            Phase::Running {
                screen: Screen::Choosing {
                    choosing: Choosing::Saving { .. },
                    ..
                },
                ..
            }
        ));
        assert!(!allows_sleep(&named("support-halted-qr")));
        assert!(!allows_sleep(&named("support-routing-qr")));
        assert!(!allows_sleep(&saving));
    }

    const INHIBITING: &[&str] = &[
        "status-starting",
        "receive",
        "receive-asking",
        "bump-rate",
        "bump-rate-min",
        "bump-confirm",
        "bump-confirm-high",
        "update-restarting",
        "receive-address-amount",
        "invoice-asking",
        "invoice-jit",
        "invoice-why",
        "invoice-jit-large-fee",
        "invoice-channel",
        "invoice-fiat",
        "invoice-fiat-flipped",
        "invoice-fiat-long",
        "invoice-lapsed",
        "pay-camera",
        "pay-parsing",
        "pay-preparing",
        "pay-confirm",
        "pay-confirm-guarded",
        "pay-confirm-lnurl-clamped",
        "pay-confirm-bolt11-send-all",
        "pay-sending",
        "pay-onchain-confirm",
        "pay-onchain-confirm-equal",
        "pay-onchain-confirm-equal-warn",
        "pay-onchain-confirm-loading",
        "pay-onchain-confirm-over-cap",
        "pay-onchain-confirm-slow-err",
        "pay-onchain-confirm-refused",
        "pay-onchain-confirm-custom-over-cap",
        "pay-onchain-confirm-custom",
        "pay-onchain-custom-fee",
        "setup-networks",
        "setup-networks-more",
        "setup-scanning",
        "setup-no-networks",
        "setup-scan-failed",
        "setup-unanswered",
        "setup-camera",
        "setup-camera-failed",
        "setup-name",
        "setup-password",
        "setup-password-short",
        "setup-password-shown",
        "setup-password-key",
        "setup-join-failed",
        "setup-restarting",
        "setup-not-stored",
        "setup-by-hand",
        "status-halted-restarting",
        "status-halted-updating",
        "welcome",
        "welcome-not-saved",
        "onboarding-currency",
        "onboarding-currency-not-saved",
        "onboarding-pin-prompt",
        "onboarding-pin-mandatory",
        "onboarding-pin-set",
        "onboarding-pin-mismatch",
        "onboarding-pin-storing",
        "onboarding-pin-failed",
        "setup-onboarding",
        "onboarding-wallet",
        "onboarding-wallet-not-created",
        "onboarding-creating",
        "onboarding-wallet-ready",
        "onboarding-backup",
        "onboarding-restore-count",
        "onboarding-starting",
        "onboarding-not-started",
        "seed-start",
        "seed-create-count",
        "seed-creating",
        "seed-create-refused",
        "seed-count",
        "seed-word",
        "seed-word-offered",
        "seed-word-one",
        "seed-word-typed",
        "seed-word-last",
        "seed-review",
        "seed-review-wrong",
        "seed-review-more",
        "seed-restarting",
        "seed-not-stored",
        "seed-backup",
        "seed-backup-more",
        "support-halted-qr",
        "support-routing-qr",
    ];

    #[derive(Clone, Copy, Debug)]
    enum Event {
        Activity,
        Observe { can_sleep: bool, waited_on: bool },
        Touch(bool),
    }

    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            Just(Event::Activity),
            (any::<bool>(), any::<bool>()).prop_map(|(can_sleep, waited_on)| Event::Observe {
                can_sleep,
                waited_on
            }),
            any::<bool>().prop_map(Event::Touch),
        ]
    }

    proptest! {
        #[test]
        fn transitions_track_the_screen_and_sleep_only_after_the_timeout(
            events in prop::collection::vec((0..90_u64, event()), 1..60),
        ) {
            let (idle, waiting) = (status(), &*INVOICE_JIT);
            let mut power = ScreenPower::new(Duration::ZERO);
            let mut now = Duration::ZERO;
            let mut active = Duration::ZERO;
            let mut lit = true;
            let mut swallowing = false;
            let mut swallow_resting = false;
            for (passed, event) in events {
                now += secs(passed);
                let transition = match event {
                    Event::Activity => {
                        active = now;
                        if !lit {
                            swallow_resting = true;
                        }
                        power.note_activity(now)
                    }
                    Event::Observe { can_sleep, waited_on } => {
                        let model = if waited_on { waiting } else { idle };
                        if !can_sleep || waited_on {
                            active = now;
                            if !lit {
                                swallow_resting = true;
                            }
                        }
                        power.observe(model, can_sleep, now)
                    }
                    Event::Touch(down) => {
                        let wakes = down && !lit;
                        let swallowed = swallowing || wakes || (down && swallow_resting);
                        swallowing = swallowed && down;
                        swallow_resting = false;
                        if down || swallowed {
                            active = now;
                        }
                        let touched = power.touch_input(down.then_some(FINGER), now);
                        prop_assert_eq!(touched.swallowed, swallowed);
                        prop_assert_eq!(touched.point, (down && !swallowed).then_some(FINGER));
                        touched.transition
                    }
                };
                match transition {
                    PowerTransition::Slept => {
                        prop_assert!(lit);
                        prop_assert!(!swallowing);
                        prop_assert!(now.saturating_sub(active) >= SCREEN_TIMEOUT);
                        lit = false;
                        swallow_resting = false;
                    }
                    PowerTransition::Unchanged => {}
                    PowerTransition::Woke => {
                        prop_assert!(!lit);
                        lit = true;
                    }
                }
                prop_assert_eq!(power.is_asleep(), !lit);
            }
        }
    }
}
