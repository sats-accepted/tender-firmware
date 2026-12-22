//! Spec 01, Rendering: the view model, a pure value the shell builds from the node's readings.

use core::fmt;
use core::time::Duration;

use bech32::{Hrp, hrp};

use crate::address::Address;
use crate::amount_entry::{self, Typed};
use crate::boundary::{Answer, Halt, NoAddress, Readings, Report, Request};
use crate::button::Button;
use crate::seed::{Backup, Seed};
use crate::setup::{Joining, Setup};
use crate::spinner::Spinner;
use crate::target::Target;

/// How long the receive screen waits for an address before giving up on it.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(15);

/// What the screens show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Model {
    pub network: Network,
    pub phase: Phase,
}

impl Model {
    /// The model from the backer's first report, on `network`.
    #[must_use]
    pub fn new(network: Network, report: Report, now: Time) -> Self {
        Self {
            network,
            phase: Phase::after(report, now, None),
        }
    }

    /// The model after a tap on `target` at `now`, and the request it makes, if any: Back shows
    /// the status screen, Receive the amount screen, a key there changes the amount, Address the
    /// receive screen, asking for an address only if none is kept or waited for, Wi-Fi opens setup
    /// or, halted, asks for it at the next boot, and setup takes its own (spec 02). A target the
    /// screen does not show changes nothing.
    #[must_use]
    pub fn tapped(self, target: impl Into<Target>, now: Time) -> (Self, Option<Request>) {
        let Self { network, phase } = self;
        let (phase, request) = match (target.into(), phase) {
            (
                Target::Button(Button::Wifi),
                Phase::Halted {
                    error,
                    restart:
                        Restart::Asked(Joining::Failed { .. } | Joining::Unanswered) | Restart::Offered,
                },
            ) => {
                let restart = Restart::Asked(Joining::Asking {
                    since: now,
                    spinner: Spinner::at(now),
                });
                (Phase::Halted { error, restart }, Some(Request::Setup))
            }
            (
                target,
                Phase::Running {
                    age,
                    readings,
                    screen,
                },
            ) => {
                let (screen, request) = screen.tapped(target, now);
                let phase = Phase::Running {
                    age,
                    readings,
                    screen,
                };
                (phase, request)
            }
            (target, Phase::Seed(seed)) => {
                let (seed, request) = seed.tapped(target, now);
                (Phase::Seed(seed), request)
            }
            (target, Phase::Setup(setup)) => {
                let (setup, request) = setup.tapped(target, now);
                (Phase::Setup(setup), request)
            }
            (_, phase) => (phase, None),
        };
        (Self { network, phase }, request)
    }

    /// The model once the backer answers at `now`: an address shown if the receive screen is
    /// waiting for it, else kept for its next visit; setup's and seed setup's answers shown where
    /// they wait, until [`ANSWER_WITHIN`] after the request. Any other answer changes nothing, but
    /// a seed or a refusal to create still shows after the give-up (spec 03, Generating).
    #[must_use]
    pub fn answered(self, answer: Answer, now: Time) -> Self {
        let phase = match (answer, self.phase) {
            (
                Answer::Setup(error),
                Phase::Halted {
                    error: halt,
                    restart: Restart::Asked(Joining::Asking { since, .. }),
                },
            ) if waiting(since, now) => Phase::Halted {
                error: halt,
                restart: Restart::Asked(Joining::Failed { error }),
            },
            (
                answer,
                Phase::Running {
                    age,
                    readings,
                    screen,
                },
            ) => Phase::Running {
                age,
                readings,
                screen: screen.answered(answer, now),
            },
            (answer, Phase::Seed(seed)) => Phase::Seed(seed.took(answer, now)),
            (answer, Phase::Setup(setup)) => Phase::Setup(setup.took(answer, now)),
            (_, phase) => phase,
        };
        Self { phase, ..self }
    }

    /// The model after `report` at `now`. A running report keeps the running screen, a setup
    /// report the setup screen, a seed report the seed screens, and a halted report a request
    /// for setup; any other leaves them.
    #[must_use]
    pub fn reported(self, report: Report, now: Time) -> Self {
        let phase = match (self.phase, report) {
            (Phase::Halted { restart, .. }, Report::Halted { error, on }) => Phase::Halted {
                error,
                restart: restart.after(on),
            },
            (Phase::Running { screen, .. }, report) => Phase::after(report, now, Some(screen)),
            (Phase::Seed(seed), Report::Seed { .. }) => Phase::Seed(seed),
            (Phase::Setup(setup), Report::Setup { .. }) => Phase::Setup(setup),
            (
                Phase::Halted { .. } | Phase::Seed(_) | Phase::Setup(_) | Phase::Starting { .. },
                report,
            ) => Phase::after(report, now, None),
        };
        Self { phase, ..self }
    }

    /// The model at `now`: the sync age in whole minutes then, a waiting screen's spinner on its
    /// step then, and an address request unanswered for [`ANSWER_WITHIN`] given up on.
    #[must_use]
    pub fn ticked(self, now: Time) -> Self {
        let phase = match self.phase {
            Phase::Halted {
                error,
                restart: Restart::Asked(Joining::Asking { since, .. }),
            } => Phase::Halted {
                error,
                restart: Restart::Asked(if waiting(since, now) {
                    Joining::Asking {
                        since,
                        spinner: Spinner::at(now),
                    }
                } else {
                    Joining::Unanswered
                }),
            },
            halted @ Phase::Halted { .. } => halted,
            Phase::Running {
                readings, screen, ..
            } => Phase::Running {
                age: Synced::at(readings.synced, now),
                readings,
                screen: screen.ticked(now),
            },
            Phase::Seed(seed) => Phase::Seed(seed.ticked(now)),
            Phase::Setup(setup) => Phase::Setup(setup.ticked(now)),
            Phase::Starting { step, .. } => Phase::Starting {
                spinner: Spinner::at(now),
                step,
            },
        };
        Self { phase, ..self }
    }

    /// Whether `self` and `other` draw the same pixels, ignoring unrendered running state.
    #[must_use]
    pub fn same_shown(&self, other: &Self) -> bool {
        if self.network != other.network {
            return false;
        }
        match (&self.phase, &other.phase) {
            (
                Phase::Running {
                    age: _,
                    readings: _,
                    screen:
                        Screen::Amount {
                            amount: left,
                            kept: _,
                        },
                },
                Phase::Running {
                    age: _,
                    readings: _,
                    screen:
                        Screen::Amount {
                            amount: right,
                            kept: _,
                        },
                },
            ) => left == right,
            (
                Phase::Running {
                    age: _,
                    readings: _,
                    screen:
                        Screen::Receive {
                            amount: left_amount,
                            receive: left,
                        },
                },
                Phase::Running {
                    age: _,
                    readings: _,
                    screen:
                        Screen::Receive {
                            amount: right_amount,
                            receive: right,
                        },
                },
            ) => left_amount == right_amount && left == right,
            (
                Phase::Running {
                    age: _,
                    readings: _,
                    screen:
                        Screen::Setup {
                            kept: _,
                            setup: left,
                        },
                },
                Phase::Running {
                    age: _,
                    readings: _,
                    screen:
                        Screen::Setup {
                            kept: _,
                            setup: right,
                        },
                },
            ) => left == right,
            (
                Phase::Running {
                    age: left_age,
                    readings:
                        Readings {
                            peers: left_peers,
                            pending: left_pending,
                            spendable: left_spendable,
                            synced: _,
                            uncounted: left_uncounted,
                        },
                    screen: Screen::Status(_),
                },
                Phase::Running {
                    age: right_age,
                    readings:
                        Readings {
                            peers: right_peers,
                            pending: right_pending,
                            spendable: right_spendable,
                            synced: _,
                            uncounted: right_uncounted,
                        },
                    screen: Screen::Status(_),
                },
            ) => {
                left_age == right_age
                    && left_peers == right_peers
                    && left_pending == right_pending
                    && left_spendable == right_spendable
                    && left_uncounted == right_uncounted
            }
            (left, right) => left == right,
        }
    }
}

/// Time since the Unix epoch, as the shell's clock reads it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Time(pub Duration);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Network {
    Mutinynet,
}

impl Network {
    /// Its segwit addresses' human-readable part: mutinynet is a signet (specs 00, 01 Evidence).
    pub const fn hrp(self) -> Hrp {
        match self {
            Self::Mutinynet => hrp::TB,
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mutinynet => "mutinynet",
        })
    }
}

/// Where the node is in its life.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    /// The node returned this error and stopped, and what the halted screen offers for setup at
    /// the next boot.
    Halted { error: String, restart: Restart },
    Running {
        /// How long ago the wallet synced, at the last tick or report.
        age: Synced,
        readings: Readings,
        screen: Screen,
    },
    /// The boot waits on seed setup (spec 03).
    Seed(Seed),
    /// The boot waits on setup (spec 02).
    Setup(Setup),
    /// The boot step under way, and the spinner while it is.
    Starting { spinner: Spinner, step: Step },
}

/// What the halted screen offers for setup at the next boot, and how a person's request went.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Restart {
    Asked(Joining),
    /// Wi-Fi is shown, untapped.
    Offered,
    /// No Wi-Fi button, so no request for setup (specs 03 and 04).
    Withheld,
}

impl Restart {
    /// After another halt report: a request kept, unless the halt withholds it.
    fn after(self, on: Halt) -> Self {
        match (self, on) {
            (asked @ Self::Asked(_), Halt::Other) => asked,
            (_, on) => Self::from(on),
        }
    }
}

impl From<Halt> for Restart {
    fn from(on: Halt) -> Self {
        match on {
            Halt::Floor | Halt::Seed => Self::Withheld,
            Halt::Other => Self::Offered,
        }
    }
}

impl Phase {
    /// The phase `report` at `now` gives, a running one on `screen` if one was showing.
    fn after(report: Report, now: Time, screen: Option<Screen>) -> Self {
        match report {
            Report::Halted { error, on } => Self::Halted {
                error,
                restart: Restart::from(on),
            },
            Report::Running(readings) => Self::Running {
                age: Synced::at(readings.synced, now),
                readings,
                screen: screen.unwrap_or(Screen::Status(Kept::Nothing)),
            },
            Report::Seed { backup } => Self::Seed(backup.map_or(Seed::Start(None), |entropy| {
                Seed::Backup(Backup::new(entropy))
            })),
            Report::Setup { filled, scan } => Self::Setup(Setup::opened(scan, filled)),
            Report::Starting(step) => Self::Starting {
                spinner: Spinner::at(now),
                step,
            },
        }
    }
}

/// The running node's screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Screen {
    /// The amount screen: the amount typed so far, and what the status screen kept.
    Amount { amount: Option<Typed>, kept: Kept },
    /// The receive screen, and the amount its visit's keypad typed, which Back drops.
    Receive {
        receive: Receive,
        amount: Option<Typed>,
    },
    /// Setup a person opened, and what the status screen kept, for Back.
    Setup { setup: Setup, kept: Kept },
    /// The status screen, and what it keeps of the receive screen for the next visit.
    Status(Kept),
}

impl Screen {
    /// The screen once an address request is answered at `now`: shown if the receive screen
    /// waits for it then, kept if the status, amount or setup screen does.
    fn answered(self, answer: Answer, now: Time) -> Self {
        match (answer, self) {
            (
                Answer::Address(address),
                Self::Amount {
                    amount,
                    kept: Kept::Asking { since },
                },
            ) if waiting(since, now) => Self::Amount {
                amount,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            (
                Answer::Address(address),
                Self::Receive {
                    receive: Receive::Asking { since, .. },
                    amount,
                },
            ) if waiting(since, now) => Self::Receive {
                receive: address.into(),
                amount,
            },
            (
                Answer::Address(address),
                Self::Setup {
                    setup,
                    kept: Kept::Asking { since },
                },
            ) if waiting(since, now) => Self::Setup {
                setup,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            (Answer::Address(address), Self::Status(Kept::Asking { since }))
                if waiting(since, now) =>
            {
                Self::Status(address.map_or(Kept::Nothing, Kept::Address))
            }
            (answer @ (Answer::Join(_) | Answer::Scan(_)), Self::Setup { setup, kept }) => {
                Self::Setup {
                    setup: setup.took(answer, now),
                    kept,
                }
            }
            (_, screen) => screen,
        }
    }

    /// The screen after a tap on `target` at `now`, and the request it makes.
    fn tapped(self, target: Target, now: Time) -> (Self, Option<Request>) {
        match (target, self) {
            (Target::Button(Button::Address), Self::Amount { amount, kept }) => {
                let (receive, request) = kept.visited(now);
                (Self::Receive { receive, amount }, request)
            }
            (Target::Button(Button::Back), Self::Amount { kept, .. }) => (Self::Status(kept), None),
            (Target::Button(Button::Back), Self::Receive { receive, .. }) => {
                (Self::Status(receive.kept()), None)
            }
            (Target::Button(Button::Back), Self::Setup { setup, kept }) if setup.leaves() => {
                (Self::Status(kept), None)
            }
            (Target::Button(Button::Receive), Self::Status(kept)) => {
                (Self::Amount { amount: None, kept }, None)
            }
            (Target::Button(Button::Wifi), Self::Status(kept)) => (
                Self::Setup {
                    setup: Setup::by_hand(now),
                    kept,
                },
                Some(Request::Scan),
            ),
            (Target::Key(key), Self::Amount { amount, kept }) => (
                Self::Amount {
                    amount: amount_entry::pressed(amount, key),
                    kept,
                },
                None,
            ),
            (target, Self::Setup { setup, kept }) => {
                let (setup, request) = setup.tapped(target, now);
                (Self::Setup { setup, kept }, request)
            }
            (_, screen) => (screen, None),
        }
    }

    fn ticked(self, now: Time) -> Self {
        match self {
            Self::Amount { amount, kept } => Self::Amount {
                amount,
                kept: kept.ticked(now),
            },
            Self::Receive { receive, amount } => Self::Receive {
                receive: receive.ticked(now),
                amount,
            },
            Self::Setup { setup, kept } => Self::Setup {
                setup: setup.ticked(now),
                kept: kept.ticked(now),
            },
            Self::Status(kept) => Self::Status(kept.ticked(now)),
        }
    }
}

/// What the next visit to the receive screen finds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Kept {
    /// The address the node handed out, shown again without asking.
    Address(Address),
    /// A request made at `since` the node has not answered, waited for without asking again.
    Asking { since: Time },
    /// Nothing, a failure, or a request given up on: the visit asks.
    #[default]
    Nothing,
}

impl Kept {
    /// The receive screen a visit at `now` shows, and the request it makes, if any.
    fn visited(self, now: Time) -> (Receive, Option<Request>) {
        let spinner = Spinner::at(now);
        match self.ticked(now) {
            Self::Address(address) => (Receive::Address(address), None),
            Self::Asking { since } => (Receive::Asking { since, spinner }, None),
            Self::Nothing => (
                Receive::Asking {
                    since: now,
                    spinner,
                },
                Some(Request::Address),
            ),
        }
    }

    /// What it keeps at `now`: a request unanswered for [`ANSWER_WITHIN`] is given up on.
    fn ticked(self, now: Time) -> Self {
        match self {
            Self::Address(_) | Self::Nothing => self,
            Self::Asking { since } if waiting(since, now) => self,
            Self::Asking { .. } => Self::Nothing,
        }
    }
}

/// Whether a request made at `since` is still waited for at `now`; a clock that reads earlier
/// than the request waits on.
pub(crate) fn waiting(since: Time, now: Time) -> bool {
    now.0.saturating_sub(since.0) < ANSWER_WITHIN
}

/// The address the node handed out for the receive screen, the wait for it, or why it did not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Receive {
    Address(Address),
    /// Waiting for the answer to a request made at `since`.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoAddress,
    },
    /// The node gave no answer within [`ANSWER_WITHIN`].
    Unanswered,
}

impl Receive {
    /// What the status screen keeps of it for the next visit: a failure is not kept.
    fn kept(self) -> Kept {
        match self {
            Self::Address(address) => Kept::Address(address),
            Self::Asking { since, .. } => Kept::Asking { since },
            Self::Failed { .. } | Self::Unanswered => Kept::Nothing,
        }
    }

    /// The screen at `now`: a wait on its spinner's step then, or given up on.
    fn ticked(self, now: Time) -> Self {
        match self {
            Self::Address(_) | Self::Failed { .. } | Self::Unanswered => self,
            Self::Asking { since, .. } if waiting(since, now) => Self::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Self::Asking { .. } => Self::Unanswered,
        }
    }
}

impl From<Result<Address, NoAddress>> for Receive {
    fn from(answer: Result<Address, NoAddress>) -> Self {
        answer.map_or_else(|error| Self::Failed { error }, Self::Address)
    }
}

/// The boot step under way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Clock,
    Node,
    Wifi,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Clock => "setting the clock",
            Self::Node => "building the node",
            Self::Wifi => "joining Wi-Fi",
        })
    }
}

/// How long ago the chain view behind the balance last synced, the older wallet's sync.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Synced {
    Ago { minutes: u64 },
    Never,
}

impl Synced {
    /// The age at `now` of a sync at `synced`, in whole minutes, zero if the clock reads earlier.
    #[must_use]
    pub fn at(synced: Option<Time>, now: Time) -> Self {
        synced.map_or(Self::Never, |synced| Self::Ago {
            minutes: now.0.saturating_sub(synced.0).as_secs() / 60,
        })
    }

    /// Whether the age is a warning: from 5 whole minutes, or until both wallets have synced.
    #[must_use]
    pub const fn warns(self) -> bool {
        match self {
            Self::Ago { minutes } => minutes >= STALE_MINUTES,
            Self::Never => true,
        }
    }
}

/// Whole minutes from which a sync age is stale: Tender's 300 s default (spec 01, Evidence).
const STALE_MINUTES: u64 = 5;

impl fmt::Display for Synced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ago { minutes } if self.warns() => {
                write!(f, "stale: synced {minutes} min ago")
            }
            Self::Ago { minutes } => write!(f, "wallet synced {minutes} min ago"),
            Self::Never => f.write_str("wallet not yet synced"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::Sats;
    use crate::boundary::NoJoin;
    use crate::button::Bar;
    use crate::keyboard::Key;
    use crate::sample::{NOW, address, samples};
    use crate::seed::{Stored, Storing};
    use crate::setup::{Joining, Networks, View};
    use crate::spinner::STEP;
    use emlit_wifi::Scan;

    fn status() -> Model {
        samples().swap_remove(1).model
    }

    fn answered() -> Answer {
        Answer::Address(address())
    }

    fn failed() -> Answer {
        Answer::Address(Err(NoAddress::Node {
            reason: "offline".to_owned(),
        }))
    }

    /// The model after tapping each of `targets` in turn, and the requests the taps made.
    fn targets(model: Model, targets: impl IntoIterator<Item = Target>) -> (Model, Vec<Request>) {
        targets
            .into_iter()
            .fold((model, Vec::new()), |(model, mut requests), target| {
                let (model, request) = model.tapped(target, NOW);
                requests.extend(request);
                (model, requests)
            })
    }

    /// The model after tapping each of `buttons` in turn, and the requests the taps made.
    fn taps(model: Model, buttons: &[Button]) -> (Model, Vec<Request>) {
        targets(model, buttons.iter().copied().map(Target::from))
    }

    /// The keypad's keys for `digits`.
    fn keyed(digits: &str) -> impl Iterator<Item = Target> {
        digits.chars().map(|digit| Target::Key(Key::Char(digit)))
    }

    /// The receive screen from `model`'s status screen at `now`, no amount, and its request.
    fn visit(model: Model, now: Time) -> (Model, Option<Request>) {
        let (amount, _) = model.tapped(Button::Receive, now);
        amount.tapped(Button::Address, now)
    }

    #[test]
    fn only_a_tap_on_the_amount_screens_address_button_asks_for_an_address() {
        let starting = sample("status-starting").unwrap();
        let running = sample("status-running").unwrap();
        let halted = sample("status-halted").unwrap();
        let receive = sample("receive").unwrap();
        let asking = sample("receive-asking").unwrap();
        let amount = sample("amount-empty").unwrap();
        assert_eq!(
            running.clone().tapped(Button::Receive, NOW),
            (amount.clone(), None)
        );
        assert_eq!(
            amount.clone().tapped(Button::Address, NOW),
            (asking, Some(Request::Address))
        );
        assert_eq!(amount.tapped(Button::Back, NOW), (running.clone(), None));
        assert_eq!(
            running.clone().tapped(Button::Address, NOW),
            (running.clone(), None)
        );
        assert_eq!(
            receive.clone().tapped(Button::Back, NOW),
            (status_keeping(), None)
        );
        assert_eq!(
            receive.clone().tapped(Button::Receive, NOW),
            (receive, None)
        );
        assert_eq!(running.clone().tapped(Button::Back, NOW), (running, None));
        assert_eq!(halted.clone().tapped(Button::Receive, NOW), (halted, None));
        assert_eq!(
            starting.clone().tapped(Button::Receive, NOW),
            (starting, None)
        );
    }

    /// The running status screen keeping the sample address.
    fn status_keeping() -> Model {
        let mut model = status();
        if let Phase::Running { screen, .. } = &mut model.phase {
            *screen = Screen::Status(address().map_or(Kept::Nothing, Kept::Address));
        }
        model
    }

    #[test]
    fn the_receive_screen_shows_the_answer_it_waits_for() {
        let receive = sample("receive").unwrap();
        let failed_screen = sample("receive-failed").unwrap();
        let (asking, _) = visit(status(), NOW);
        assert_eq!(asking.clone().answered(answered(), NOW), receive);
        let failure = asking.answered(failed(), NOW);
        assert!(matches!(
            failure.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Failed { .. },
                    ..
                },
                ..
            }
        ));
        assert_eq!(Bar::on(&failure), Bar::on(&failed_screen));
    }

    #[test]
    fn a_later_visit_shows_the_handed_out_address_without_asking() {
        let (shown, _) = visit(status(), NOW);
        let (revisited, requests) = taps(
            shown.answered(answered(), NOW),
            &[Button::Back, Button::Receive, Button::Address],
        );
        assert_eq!(requests, []);
        assert_eq!(revisited, samples()[5].model);
    }

    #[test]
    fn a_visit_while_the_node_has_not_answered_does_not_ask_again() {
        let (waiting, requests) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Receive,
                Button::Address,
            ],
        );
        assert_eq!(requests, [Request::Address]);
        assert!(matches!(
            waiting.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn an_answer_after_back_is_shown_on_the_next_visit() {
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (back, requests) = visit(away.answered(answered(), NOW), NOW);
        assert_eq!(requests, None);
        assert_eq!(back, samples()[5].model);
    }

    #[test]
    fn after_a_failure_the_next_visit_asks_again() {
        let (shown, _) = visit(status(), NOW);
        let (_, requests) = taps(
            shown.answered(failed(), NOW),
            &[Button::Back, Button::Receive, Button::Address],
        );
        assert_eq!(requests, [Request::Address]);
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (_, request) = visit(away.answered(failed(), NOW), NOW);
        assert_eq!(request, Some(Request::Address));
    }

    #[test]
    fn a_request_unanswered_for_15_s_is_given_up_on() {
        let unanswered = sample("receive-unanswered").unwrap();
        let (asking, _) = visit(status(), NOW);
        let before = Time(NOW.0 + ANSWER_WITHIN.saturating_sub(Duration::from_millis(1)));
        assert!(matches!(
            asking.clone().ticked(before).phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    ..
                },
                ..
            }
        ));
        assert_eq!(asking.ticked(Time(NOW.0 + ANSWER_WITHIN)), unanswered);
    }

    #[test]
    fn an_answer_15_s_after_its_request_is_dropped_with_no_tick_between() {
        let late = Time(NOW.0 + ANSWER_WITHIN);
        let in_time = Time(NOW.0 + ANSWER_WITHIN.saturating_sub(Duration::from_millis(1)));
        let (asking, _) = visit(status(), NOW);
        assert_eq!(asking.clone().answered(answered(), late), asking);
        assert_eq!(asking.answered(answered(), in_time), samples()[5].model);
        let halted = sample("status-halted").unwrap();
        let (asking, _) = halted.tapped(Button::Wifi, NOW);
        let refusal = || Answer::Setup(NoJoin::Showing);
        assert_eq!(asking.clone().answered(refusal(), late), asking);
        assert!(matches!(
            asking.answered(refusal(), in_time).phase,
            Phase::Halted {
                restart: Restart::Asked(Joining::Failed {
                    error: NoJoin::Showing
                }),
                ..
            }
        ));
    }

    #[test]
    fn a_visit_after_giving_up_asks_again() {
        let given_up = Time(NOW.0 + ANSWER_WITHIN);
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        assert_eq!(away.clone().ticked(given_up), status());
        let (_, request) = visit(away, given_up);
        assert_eq!(request, Some(Request::Address));
        let (shown, _) = visit(status(), NOW);
        let (_, requests) = taps(
            shown.ticked(given_up),
            &[Button::Back, Button::Receive, Button::Address],
        );
        assert_eq!(requests, [Request::Address]);
    }

    #[test]
    fn an_answer_nothing_waits_for_changes_nothing() {
        assert!(
            samples()
                .into_iter()
                .map(|sample| sample.model)
                .filter(|model| !matches!(
                    model.phase,
                    Phase::Running {
                        screen: Screen::Receive {
                            receive: Receive::Asking { .. },
                            ..
                        },
                        ..
                    }
                ))
                .all(|model| model.clone().answered(answered(), NOW) == model)
        );
    }

    fn at(seconds: u64) -> Time {
        Time(NOW.0 + Duration::from_secs(seconds))
    }

    fn readings(synced: Option<Time>) -> Readings {
        Readings {
            peers: 1,
            pending: None,
            spendable: Sats(0),
            synced,
            uncounted: false,
        }
    }

    #[test]
    fn the_sync_age_is_whole_minutes_and_zero_when_the_clock_reads_earlier() {
        let synced = Some(NOW);
        assert_eq!(Synced::at(synced, at(59)), Synced::Ago { minutes: 0 });
        assert_eq!(Synced::at(synced, at(60)), Synced::Ago { minutes: 1 });
        assert_eq!(Synced::at(synced, at(3_599)), Synced::Ago { minutes: 59 });
        assert_eq!(Synced::at(Some(at(60)), NOW), Synced::Ago { minutes: 0 });
        assert_eq!(Synced::at(None, NOW), Synced::Never);
    }

    #[test]
    fn the_sync_age_warns_from_5_whole_minutes() {
        let synced = Some(NOW);
        let shown = |seconds| {
            let age = Synced::at(synced, at(seconds));
            (age.warns(), age.to_string())
        };
        assert_eq!(
            [299, 300].map(shown),
            [
                (false, "wallet synced 4 min ago".to_owned()),
                (true, "stale: synced 5 min ago".to_owned()),
            ]
        );
        assert!(Synced::Never.warns());
        assert_eq!(Synced::Never.to_string(), "wallet not yet synced");
    }

    #[test]
    fn time_alone_changes_a_running_model_at_most_once_a_minute() {
        let model = status().reported(Report::Running(readings(Some(at(30)))), at(30));
        let changes = (30..=150)
            .map(|second| model.clone().ticked(at(second)))
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|pair| pair[0] != pair[1])
            .count();
        assert_eq!(changes, 2);
    }

    #[test]
    fn a_running_report_keeps_the_running_screen() {
        let (asking, _) = visit(status(), NOW);
        let reported = asking
            .clone()
            .reported(Report::Running(readings(None)), NOW);
        assert!(matches!(
            reported.phase,
            Phase::Running {
                age: Synced::Never,
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn wi_fi_on_the_status_screen_opens_setup_and_back_returns_with_what_it_kept() {
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (opened, request) = away.clone().tapped(Button::Wifi, NOW);
        assert_eq!(request, Some(Request::Scan));
        assert!(matches!(
            &opened.phase,
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            } if setup.leaves()
        ));
        assert_eq!(opened.tapped(Button::Back, NOW), (away, None));
    }

    #[test]
    fn wi_fi_on_the_halted_screen_asks_for_setup_and_shows_a_refusal() {
        let halted = sample("status-halted").unwrap();
        let (asking, request) = halted.tapped(Button::Wifi, NOW);
        assert_eq!(request, Some(Request::Setup));
        let error = NoJoin::Store {
            reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
        };
        let refused = asking.answered(Answer::Setup(error.clone()), NOW);
        assert!(matches!(
            refused.phase,
            Phase::Halted {
                restart: Restart::Asked(Joining::Failed { error: shown }),
                ..
            } if shown == error
        ));
    }

    #[test]
    fn a_halt_on_the_seed_or_the_version_withholds_wi_fi() {
        for on in [Halt::Floor, Halt::Seed] {
            let report = Report::Halted {
                error: "halted".to_owned(),
                on,
            };
            let halted = Model::new(Network::Mutinynet, report, NOW);
            assert_eq!(Bar::on(&halted), Bar::Empty);
            assert_eq!(halted.clone().tapped(Button::Wifi, NOW), (halted, None));
        }
    }

    #[test]
    fn a_repeated_halt_report_keeps_a_request_for_setup_unless_on_the_seed() {
        let halted = sample("status-halted").unwrap();
        let (asking, _) = halted.tapped(Button::Wifi, NOW);
        let restart = |on| match asking
            .clone()
            .reported(
                Report::Halted {
                    error: String::new(),
                    on,
                },
                NOW,
            )
            .phase
        {
            Phase::Halted { restart, .. } => Some(restart),
            Phase::Running { .. } | Phase::Seed(_) | Phase::Setup(_) | Phase::Starting { .. } => {
                None
            }
        };
        assert!(matches!(
            restart(Halt::Other),
            Some(Restart::Asked(Joining::Asking { .. }))
        ));
        assert_eq!(restart(Halt::Seed), Some(Restart::Withheld));
    }

    fn sample(name: &str) -> Option<Model> {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model)
    }

    #[test]
    fn a_setup_report_keeps_the_setup_screen() {
        let failed = sample("setup-join-failed");
        let report = Report::Setup {
            filled: None,
            scan: Ok(Scan::default()),
        };
        assert_eq!(
            failed.clone().map(|model| model.reported(report, NOW)),
            failed
        );
    }

    #[test]
    fn a_seed_report_keeps_the_seed_screen() {
        let review = sample("seed-review");
        assert!(review.is_some());
        assert_eq!(
            review
                .clone()
                .map(|model| model.reported(Report::Seed { backup: None }, NOW)),
            review
        );
    }

    #[test]
    fn a_node_that_starts_running_shows_the_status_screen() {
        let starting = sample("status-starting").unwrap();
        let reported = starting.reported(Report::Running(readings(None)), NOW);
        assert!(matches!(
            reported.phase,
            Phase::Running {
                screen: Screen::Status(Kept::Nothing),
                ..
            }
        ));
    }

    #[test]
    fn a_halt_leaves_the_receive_screen_for_the_halted_one() {
        let halted = sample("status-halted").unwrap();
        let receive = sample("receive").unwrap();
        let error = match &halted.phase {
            Phase::Halted { error, .. } => Some(error.clone()),
            Phase::Running { .. } | Phase::Seed(_) | Phase::Setup(_) | Phase::Starting { .. } => {
                None
            }
        };
        assert_eq!(
            error.map(|error| receive.reported(
                Report::Halted {
                    error,
                    on: Halt::Other
                },
                NOW
            )),
            Some(halted)
        );
    }

    #[test]
    fn the_first_report_gives_the_model_and_a_running_one_the_status_screen() {
        let starting = sample("status-starting").unwrap();
        let running = sample("status-running").unwrap();
        let network = Network::Mutinynet;
        let first = Model::new(network, Report::Starting(Step::Wifi), Time(Duration::ZERO));
        assert_eq!(first, starting);
        let report = Report::Running(crate::sample::running());
        assert_eq!(Model::new(network, report, NOW), running);
    }

    #[test]
    fn a_starting_report_shows_the_step_with_its_spinner_at_now() {
        let starting = sample("status-starting").unwrap();
        let running = sample("status-running").unwrap();
        let reported = running.reported(Report::Starting(Step::Wifi), Time(Duration::ZERO));
        assert_eq!(reported, starting);
    }

    #[test]
    fn only_a_waiting_screen_changes_with_time() {
        let later = Time(NOW.0 + STEP);
        let setup_waits = |setup: &Setup| {
            matches!(
                setup,
                Setup {
                    networks: Networks::Asking { .. },
                    ..
                } | Setup {
                    view: View::Joining(Joining::Asking { .. }),
                    ..
                }
            )
        };
        let waiting = |model: &Model| match &model.phase {
            Phase::Halted { restart, .. } => {
                matches!(restart, Restart::Asked(Joining::Asking { .. }))
            }
            Phase::Running {
                screen: Screen::Receive { receive, .. },
                ..
            } => matches!(receive, Receive::Asking { .. }),
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            }
            | Phase::Setup(setup) => setup_waits(setup),
            Phase::Running {
                screen: Screen::Amount { .. } | Screen::Status(_),
                ..
            } => false,
            Phase::Seed(seed) => matches!(
                seed,
                Seed::Creating { .. }
                    | Seed::Storing(Storing {
                        state: Stored::Asking { .. },
                        ..
                    })
            ),
            Phase::Starting { .. } => true,
        };
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (amount_asking, _) = taps(away.clone(), &[Button::Receive]);
        assert!(
            samples()
                .into_iter()
                .map(|sample| sample.model)
                .chain([away, amount_asking])
                .all(|model| (model.clone().ticked(later) == model) != waiting(&model))
        );
    }

    fn rendered(model: &Model) -> crate::Frame {
        let mut frame = crate::Frame::new();
        crate::draw(model, &mut frame);
        frame
    }

    #[test]
    fn age_and_readings_changes_leave_receive_and_setup_shown_unchanged() {
        let receive = samples()
            .into_iter()
            .find(|sample| sample.name == "receive")
            .unwrap()
            .model;
        let setup_hand = samples()
            .into_iter()
            .find(|sample| sample.name == "setup-by-hand")
            .unwrap()
            .model;
        let setup_boot = samples()
            .into_iter()
            .find(|sample| sample.name == "setup-networks")
            .unwrap()
            .model;
        let later = at(120);
        let updated = Readings {
            peers: 9,
            pending: Some(Sats(23_457)),
            spendable: Sats(99_999),
            synced: Some(later),
            uncounted: false,
        };

        for base in [receive.clone(), setup_hand.clone()] {
            let ticked = base.clone().ticked(later);
            assert_ne!(ticked, base);
            assert!(base.same_shown(&ticked));
            assert_eq!(rendered(&base), rendered(&ticked));

            let reported = base
                .clone()
                .reported(Report::Running(updated.clone()), later);
            assert_ne!(reported, base);
            assert!(base.same_shown(&reported));
            assert_eq!(rendered(&base), rendered(&reported));
        }

        assert!(!setup_hand.same_shown(&setup_boot));

        let amount = sample("amount-typed").unwrap();
        let (amount_asking, _) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Receive,
            ],
        );
        let (amount_asking, _) = targets(amount_asking, keyed("20000"));
        assert_ne!(amount_asking, amount);
        assert!(amount.same_shown(&amount_asking));
        assert_eq!(rendered(&amount), rendered(&amount_asking));
        let amount_reported = amount
            .clone()
            .reported(Report::Running(updated.clone()), later);
        assert!(amount.same_shown(&amount_reported));
        assert_eq!(rendered(&amount), rendered(&amount_reported));
        assert!(!amount.same_shown(&sample("amount-empty").unwrap()));
        assert!(!amount.same_shown(&sample("amount-full").unwrap()));
        let receive_amount = sample("receive-address-amount").unwrap();
        assert!(!receive_amount.same_shown(&receive));
        let receive_amount_reported = receive_amount
            .clone()
            .reported(Report::Running(updated.clone()), later);
        assert!(receive_amount.same_shown(&receive_amount_reported));

        let status_base = status();
        let status_keeping = status_keeping();
        assert_ne!(status_base, status_keeping);
        assert!(status_base.same_shown(&status_keeping));
        assert_eq!(rendered(&status_base), rendered(&status_keeping));

        let status_resynced = status_base.clone().reported(
            Report::Running(Readings {
                synced: Some(Time(NOW.0.saturating_sub(Duration::from_secs(181)))),
                ..crate::sample::running()
            }),
            NOW,
        );
        assert_ne!(status_resynced, status_base);
        assert!(status_base.same_shown(&status_resynced));
        assert_eq!(rendered(&status_base), rendered(&status_resynced));

        let status_ticked = status_base.clone().ticked(later);
        assert!(!status_base.same_shown(&status_ticked));
        let status_reported = status_base.clone().reported(Report::Running(updated), NOW);
        assert!(!status_base.same_shown(&status_reported));
    }

    #[test]
    fn the_kept_address_survives_the_amount_screen() {
        let (shown, _) = visit(status(), NOW);
        let (back, _) = taps(
            shown.answered(answered(), NOW),
            &[Button::Back, Button::Receive],
        );
        let (typed, requests) =
            targets(back, keyed("20000").chain([Target::from(Button::Address)]));
        assert_eq!(requests, []);
        assert_eq!(Some(typed), sample("receive-address-amount"));
    }

    #[test]
    fn an_address_answer_during_amount_entry_is_kept() {
        let (amount, requests) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Receive,
            ],
        );
        assert_eq!(requests, [Request::Address]);
        let kept = amount.answered(answered(), NOW);
        assert!(matches!(
            &kept.phase,
            Phase::Running {
                screen: Screen::Amount {
                    amount: None,
                    kept: Kept::Address(_),
                },
                ..
            }
        ));
        let (typed, requests) =
            targets(kept, keyed("20000").chain([Target::from(Button::Address)]));
        assert_eq!(requests, []);
        assert_eq!(Some(typed), sample("receive-address-amount"));
    }

    #[test]
    fn back_drops_the_amount_not_the_address() {
        let shown = sample("receive-address-amount").unwrap();
        let (keeping, requests) = taps(shown, &[Button::Back]);
        assert_eq!(keeping, status_keeping());
        let (amount, _) = taps(keeping, &[Button::Receive]);
        assert!(matches!(
            &amount.phase,
            Phase::Running {
                screen: Screen::Amount {
                    amount: None,
                    kept: Kept::Address(_),
                },
                ..
            }
        ));
        let (revisited, more) = taps(amount, &[Button::Address]);
        assert_eq!(requests.into_iter().chain(more).collect::<Vec<_>>(), []);
        assert_eq!(Some(revisited), sample("receive"));
        let (back, _) = taps(sample("amount-typed").unwrap(), &[Button::Back]);
        assert_eq!(back, status());
    }

    #[test]
    fn readings_differing_only_in_pending_are_not_shown_the_same() {
        let base = status();
        let pending = |pending| {
            base.clone().reported(
                Report::Running(Readings {
                    pending,
                    ..crate::sample::running()
                }),
                NOW,
            )
        };
        let [none, zero, some] = [None, Some(Sats(0)), Some(Sats(1))].map(pending);
        assert!(!none.same_shown(&zero) && !zero.same_shown(&some) && !none.same_shown(&some));
        assert!(some.same_shown(&pending(Some(Sats(1)))));
    }

    #[test]
    fn readings_differing_only_in_uncounted_are_not_shown_the_same() {
        let base = status();
        let uncounted = |uncounted| {
            base.clone().reported(
                Report::Running(Readings {
                    uncounted,
                    ..crate::sample::running()
                }),
                NOW,
            )
        };
        assert!(!uncounted(false).same_shown(&uncounted(true)));
        assert!(uncounted(true).same_shown(&uncounted(true)));
    }
}
