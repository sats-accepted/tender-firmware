//! Spec 01, Rendering: the view model, a pure value the shell builds from the node's readings.

use core::fmt;
use core::time::Duration;

use bech32::{Hrp, hrp};

use crate::address::Address;
use crate::amount::Sats;
use crate::button::Button;
use crate::spinner::Spinner;

/// What the screens show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Model {
    pub network: Network,
    pub phase: Phase,
}

impl Model {
    /// The model after a tap on `button`: Back shows the status screen, Receive the receive
    /// screen with what `address` gives, asked only then. A button the screen does not show
    /// changes nothing.
    #[must_use]
    pub fn tapped(mut self, button: Button, address: impl FnOnce() -> Receive) -> Self {
        if Button::on(&self) == Some(button)
            && let Phase::Running { screen, .. } = &mut self.phase
        {
            *screen = match button {
                Button::Back => Screen::Status,
                Button::Receive => Screen::Receive(address()),
            };
        }
        self
    }

    /// The model at `now`: a waiting screen's spinner on its step then.
    #[must_use]
    pub fn ticked(mut self, now: Time) -> Self {
        if let Phase::Starting { spinner, .. } = &mut self.phase {
            *spinner = Spinner::at(now);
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
    Halted {
        error: String,
    },
    Running {
        readings: Readings,
        screen: Screen,
    },
    /// The boot step under way, and the spinner while it is.
    Starting {
        spinner: Spinner,
        step: Step,
    },
}

/// The running node's screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Screen {
    Receive(Receive),
    Status,
}

/// The address the node handed out for the receive screen, or why it did not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Receive {
    Address(Address),
    Failed { error: String },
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

/// The running node's figures, as last read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Readings {
    pub peers: usize,
    pub spendable: Sats,
    pub synced: Synced,
    pub total: Sats,
}

/// How long ago the on-chain wallet last synced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Synced {
    Ago { minutes: u64 },
    Never,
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
    use core::cell::Cell;

    use super::*;
    use crate::sample::{address, samples};

    /// The model after a tap on `button`, and how many times the tap asked for an address.
    fn asked(model: &Model, button: Button) -> (Model, usize) {
        let asked = Cell::new(0);
        let model = model.clone().tapped(button, || {
            asked.set(asked.get() + 1);
            address()
        });
        (model, asked.get())
    }

    #[test]
    fn only_a_tap_on_the_shown_receive_button_asks_for_an_address() {
        let [starting, running, _, _, halted, receive, _] = samples().map(|sample| sample.model);
        assert_eq!(asked(&running, Button::Receive), (receive.clone(), 1));
        assert_eq!(asked(&receive, Button::Back), (running.clone(), 0));
        assert_eq!(asked(&receive, Button::Receive), (receive.clone(), 0));
        assert_eq!(asked(&running, Button::Back), (running, 0));
        assert_eq!(asked(&halted, Button::Receive), (halted, 0));
        assert_eq!(asked(&starting, Button::Receive), (starting, 0));
    }

    #[test]
    fn only_a_waiting_screen_changes_with_time() {
        let later = Time(crate::spinner::STEP);
        let [starting, others @ ..] = samples().map(|sample| sample.model);
        assert_ne!(starting.clone().ticked(later), starting);
        assert!(
            others
                .into_iter()
                .all(|model| model.clone().ticked(later) == model)
        );
    }
}
