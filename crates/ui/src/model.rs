//! Spec 01, Rendering: the view model, a pure value the shell builds from the node's readings.

use core::fmt;
use core::time::Duration;

use bech32::{Hrp, hrp};

use crate::address::Address;
use crate::boundary::{Answer, Readings, Report, Request};
use crate::button::Button;
use crate::spinner::Spinner;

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

    /// The model after a tap on `button`, and the request it makes, if any: Back shows the status
    /// screen, Receive the receive screen, asking for an address only if none is kept or asked
    /// for. A button the screen does not show changes nothing.
    #[must_use]
    pub fn tapped(self, button: Button) -> (Self, Option<Request>) {
        let Self { network, phase } = self;
        let (phase, request) = match (button, phase) {
            (
                Button::Back,
                Phase::Running {
                    age,
                    readings,
                    screen: Screen::Receive(receive),
                },
            ) => {
                let screen = Screen::Status(receive.kept());
                let phase = Phase::Running {
                    age,
                    readings,
                    screen,
                };
                (phase, None)
            }
            (
                Button::Receive,
                Phase::Running {
                    age,
                    readings,
                    screen: Screen::Status(kept),
                },
            ) => {
                let (receive, request) = kept.visited();
                let screen = Screen::Receive(receive);
                let phase = Phase::Running {
                    age,
                    readings,
                    screen,
                };
                (phase, request)
            }
            (_, phase) => (phase, None),
        };
        (Self { network, phase }, request)
    }

    /// The model once the backer answers: shown if the receive screen is waiting for it, else
    /// kept for its next visit. An answer nothing asked for changes nothing.
    #[must_use]
    pub fn answered(mut self, answer: Answer) -> Self {
        let Answer::Address(address) = answer;
        if let Phase::Running { screen, .. } = &mut self.phase {
            match screen {
                Screen::Receive(receive @ Receive::Asking(_)) => *receive = address.into(),
                Screen::Status(kept @ Kept::Asking) => {
                    *kept = address.map_or(Kept::Nothing, Kept::Address);
                }
                Screen::Receive(_) | Screen::Status(_) => {}
            }
        }
        self
    }

    /// The model after `report` at `now`. A running report keeps the running screen; any other
    /// leaves it, as the receive screen exists only while the node runs.
    #[must_use]
    pub fn reported(self, report: Report, now: Time) -> Self {
        let screen = match self.phase {
            Phase::Running { screen, .. } => Some(screen),
            Phase::Halted { .. } | Phase::Starting { .. } => None,
        };
        Self {
            phase: Phase::after(report, now, screen),
            ..self
        }
    }

    /// The model at `now`: the sync age in whole minutes then, and a waiting screen's spinner
    /// on its step then.
    #[must_use]
    pub fn ticked(mut self, now: Time) -> Self {
        match &mut self.phase {
            Phase::Running {
                age,
                readings,
                screen,
            } => {
                *age = Synced::at(readings.synced, now);
                if let Screen::Receive(Receive::Asking(spinner)) = screen {
                    *spinner = Spinner::at(now);
                }
            }
            Phase::Starting { spinner, .. } => *spinner = Spinner::at(now),
            Phase::Halted { .. } => {}
        }
        self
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
    /// Its segwit addresses' human-readable part: mutinynet is a signet.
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
    /// The node returned this error and stopped.
    Halted { error: String },
    Running {
        /// How long ago the wallet synced, at the last tick or report.
        age: Synced,
        readings: Readings,
        screen: Screen,
    },
    /// The boot step under way, and the spinner while it is.
    Starting { spinner: Spinner, step: Step },
}

impl Phase {
    /// The phase `report` at `now` gives, a running one on `screen` if one was showing.
    fn after(report: Report, now: Time, screen: Option<Screen>) -> Self {
        match report {
            Report::Halted { error } => Self::Halted { error },
            Report::Running(readings) => Self::Running {
                age: Synced::at(readings.synced, now),
                readings,
                screen: screen.unwrap_or(Screen::Status(Kept::Nothing)),
            },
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
    Receive(Receive),
    /// The status screen, and what it keeps of the receive screen for the next visit.
    Status(Kept),
}

/// What the next visit to the receive screen finds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Kept {
    /// The address the node handed out, shown again without asking.
    Address(Address),
    /// A request the node has not answered, waited for without asking again.
    Asking,
    /// Nothing, or a failure: the visit asks.
    #[default]
    Nothing,
}

impl Kept {
    /// The receive screen a visit shows, and the request it makes, if any.
    fn visited(self) -> (Receive, Option<Request>) {
        match self {
            Self::Address(address) => (Receive::Address(address), None),
            Self::Asking => (Receive::Asking(Spinner::default()), None),
            Self::Nothing => (Receive::Asking(Spinner::default()), Some(Request::Address)),
        }
    }
}

/// The address the node handed out for the receive screen, the wait for it, or why it did not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Receive {
    Address(Address),
    Asking(Spinner),
    Failed { error: String },
}

impl Receive {
    /// What the status screen keeps of it for the next visit: a failure is not kept.
    fn kept(self) -> Kept {
        match self {
            Self::Address(address) => Kept::Address(address),
            Self::Asking(_) => Kept::Asking,
            Self::Failed { .. } => Kept::Nothing,
        }
    }
}

impl From<Result<Address, String>> for Receive {
    fn from(answer: Result<Address, String>) -> Self {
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

/// How long ago the on-chain wallet last synced.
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
}

impl fmt::Display for Synced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ago { minutes } => write!(f, "wallet synced {minutes} min ago"),
            Self::Never => f.write_str("wallet never synced"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::Sats;
    use crate::sample::{NOW, address, samples};
    use crate::spinner::STEP;

    fn status() -> Model {
        let [_, running, ..] = samples();
        running.model
    }

    fn answered() -> Answer {
        Answer::Address(address())
    }

    fn failed() -> Answer {
        Answer::Address(Err("asking the node for an address: offline".to_owned()))
    }

    /// The model after tapping each of `buttons` in turn, and the requests the taps made.
    fn taps(model: Model, buttons: &[Button]) -> (Model, Vec<Request>) {
        buttons
            .iter()
            .fold((model, Vec::new()), |(model, mut requests), &button| {
                let (model, request) = model.tapped(button);
                requests.extend(request);
                (model, requests)
            })
    }

    #[test]
    fn only_a_tap_on_the_shown_receive_button_asks_for_an_address() {
        let [starting, running, _, _, halted, receive, _, asking] =
            samples().map(|sample| sample.model);
        assert_eq!(
            running.clone().tapped(Button::Receive),
            (asking, Some(Request::Address))
        );
        assert_eq!(
            receive.clone().tapped(Button::Back),
            (status_keeping(), None)
        );
        assert_eq!(receive.clone().tapped(Button::Receive), (receive, None));
        assert_eq!(running.clone().tapped(Button::Back), (running, None));
        assert_eq!(halted.clone().tapped(Button::Receive), (halted, None));
        assert_eq!(starting.clone().tapped(Button::Receive), (starting, None));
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
        let [.., receive, failed_screen, _] = samples().map(|sample| sample.model);
        let (asking, _) = status().tapped(Button::Receive);
        assert_eq!(asking.clone().answered(answered()), receive);
        let failure = asking.answered(failed());
        assert!(matches!(
            failure.phase,
            Phase::Running {
                screen: Screen::Receive(Receive::Failed { .. }),
                ..
            }
        ));
        assert_eq!(Button::on(&failure), Button::on(&failed_screen));
    }

    #[test]
    fn a_later_visit_shows_the_handed_out_address_without_asking() {
        let (shown, _) = status().tapped(Button::Receive);
        let (revisited, requests) =
            taps(shown.answered(answered()), &[Button::Back, Button::Receive]);
        assert_eq!(requests, []);
        assert_eq!(revisited, samples()[5].model);
    }

    #[test]
    fn a_visit_while_the_node_has_not_answered_does_not_ask_again() {
        let (waiting, requests) = taps(status(), &[Button::Receive, Button::Back, Button::Receive]);
        assert_eq!(requests, [Request::Address]);
        assert!(matches!(
            waiting.phase,
            Phase::Running {
                screen: Screen::Receive(Receive::Asking(_)),
                ..
            }
        ));
    }

    #[test]
    fn an_answer_after_back_is_shown_on_the_next_visit() {
        let (away, _) = taps(status(), &[Button::Receive, Button::Back]);
        let (back, requests) = away.answered(answered()).tapped(Button::Receive);
        assert_eq!(requests, None);
        assert_eq!(back, samples()[5].model);
    }

    #[test]
    fn after_a_failure_the_next_visit_asks_again() {
        let (shown, _) = status().tapped(Button::Receive);
        let (_, requests) = taps(shown.answered(failed()), &[Button::Back, Button::Receive]);
        assert_eq!(requests, [Request::Address]);
        let (away, _) = taps(status(), &[Button::Receive, Button::Back]);
        let (_, request) = away.answered(failed()).tapped(Button::Receive);
        assert_eq!(request, Some(Request::Address));
    }

    #[test]
    fn an_answer_nothing_waits_for_changes_nothing() {
        let [starting, running, _, _, halted, receive, failed_screen, _] =
            samples().map(|sample| sample.model);
        assert!(
            [starting, running, halted, receive, failed_screen]
                .into_iter()
                .all(|model| model.clone().answered(answered()) == model)
        );
    }

    fn at(seconds: u64) -> Time {
        Time(NOW.0 + Duration::from_secs(seconds))
    }

    fn readings(synced: Option<Time>) -> Readings {
        Readings {
            peers: 1,
            spendable: Sats(0),
            synced,
            total: Sats(0),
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
        let (asking, _) = status().tapped(Button::Receive);
        let reported = asking
            .clone()
            .reported(Report::Running(readings(None)), NOW);
        assert!(matches!(
            reported.phase,
            Phase::Running {
                age: Synced::Never,
                screen: Screen::Receive(Receive::Asking(_)),
                ..
            }
        ));
    }

    #[test]
    fn a_node_that_starts_running_shows_the_status_screen() {
        let [starting, ..] = samples().map(|sample| sample.model);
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
        let [.., halted, receive, _, _] = samples().map(|sample| sample.model);
        let error = match &halted.phase {
            Phase::Halted { error } => Some(error.clone()),
            Phase::Running { .. } | Phase::Starting { .. } => None,
        };
        assert_eq!(
            error.map(|error| receive.reported(Report::Halted { error }, NOW)),
            Some(halted)
        );
    }

    #[test]
    fn the_first_report_gives_the_model_and_a_running_one_the_status_screen() {
        let [starting, running, ..] = samples().map(|sample| sample.model);
        let network = Network::Mutinynet;
        let first = Model::new(network, Report::Starting(Step::Wifi), Time(Duration::ZERO));
        assert_eq!(first, starting);
        let report = Report::Running(crate::sample::running());
        assert_eq!(Model::new(network, report, NOW), running);
    }

    #[test]
    fn a_starting_report_shows_the_step_with_its_spinner_at_now() {
        let [starting, running, ..] = samples().map(|sample| sample.model);
        let reported = running.reported(Report::Starting(Step::Wifi), Time(Duration::ZERO));
        assert_eq!(reported, starting);
    }

    #[test]
    fn only_a_waiting_screen_changes_with_time() {
        let later = Time(NOW.0 + STEP);
        let waiting = |model: &Model| {
            matches!(
                model.phase,
                Phase::Starting { .. }
                    | Phase::Running {
                        screen: Screen::Receive(Receive::Asking(_)),
                        ..
                    }
            )
        };
        let (away, _) = taps(status(), &[Button::Receive, Button::Back]);
        assert!(
            samples()
                .map(|sample| sample.model)
                .into_iter()
                .chain([away])
                .all(|model| (model.clone().ticked(later) == model) != waiting(&model))
        );
    }
}
