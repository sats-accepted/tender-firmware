//! Spec 01, the iteration loop: fixed models the host renders and the UI-only image shows.

use core::time::Duration;

use crate::address::Address;
use crate::amount::Sats;
use crate::boundary::Readings;
use crate::model::{Kept, Model, Network, Phase, Receive, Screen, Step, Synced, Time};
use crate::spinner::Spinner;

/// A model with the name its golden PNG goes by.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sample {
    pub name: &'static str,
    pub model: Model,
}

const NETWORK: Network = Network::Mutinynet;
/// When the samples are drawn: 2025-11-26 00:00 UTC.
pub const NOW: Time = Time(Duration::from_hours(490_032));

/// One of each state the screens draw, in the order the UI-only image shows them.
pub fn samples() -> [Sample; 9] {
    let model = |phase| Model {
        network: NETWORK,
        phase,
    };
    let running_on = |readings: Readings, screen| {
        model(Phase::Running {
            age: Synced::at(readings.synced, NOW),
            readings,
            screen,
        })
    };
    let status = |readings| running_on(readings, Screen::Status(Kept::Nothing));
    let receive = |receive| running_on(running(), Screen::Receive(receive));
    [
        Sample {
            name: "status-starting",
            model: model(Phase::Starting {
                spinner: Spinner::default(),
                step: Step::Wifi,
            }),
        },
        Sample {
            name: "status-running",
            model: status(running()),
        },
        Sample {
            name: "status-never-synced",
            model: status(Readings {
                peers: 0,
                spendable: Sats(0),
                synced: None,
                total: Sats(0),
            }),
        },
        // The whole supply, as the widest balance the screen must fit.
        Sample {
            name: "status-supply",
            model: status(Readings {
                peers: 12,
                spendable: Sats(2_100_000_000_000_000),
                synced: Some(ago(1_440)),
                total: Sats(2_100_000_000_000_000),
            }),
        },
        // An address from RFC 5737's documentation range.
        Sample {
            name: "status-halted",
            model: model(Phase::Halted {
                error: "building the node with its state in VSS at http://192.0.2.1:8080: \
                        KVStoreSetupFailed"
                    .to_owned(),
            }),
        },
        Sample {
            name: "receive",
            model: receive(address().into()),
        },
        Sample {
            name: "receive-failed",
            model: receive(Receive::Failed {
                error: "asking the node for an address: Failed to conduct wallet operation."
                    .to_owned(),
            }),
        },
        Sample {
            name: "receive-asking",
            model: receive(Receive::Asking {
                since: NOW,
                spinner: Spinner::at(NOW),
            }),
        },
        Sample {
            name: "receive-unanswered",
            model: receive(Receive::Unanswered),
        },
    ]
}

/// The receive screen's sample: BIP 321's example testnet address.
///
/// # Errors
/// Only if the address no longer parses, as the screen shows it.
pub fn address() -> Result<Address, String> {
    Address::new("tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg", NETWORK)
        .map_err(|error| error.to_string())
}

/// The time `minutes` before [`NOW`].
fn ago(minutes: u64) -> Time {
    Time(NOW.0.saturating_sub(Duration::from_mins(minutes)))
}

/// A running node's readings, behind the status and receive samples.
#[must_use]
pub fn running() -> Readings {
    Readings {
        peers: 2,
        spendable: Sats(25_000),
        synced: Some(ago(3)),
        total: Sats(1_234_567),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_receive_sample_holds_an_address() {
        assert!(samples().iter().any(|sample| matches!(
            sample.model.phase,
            Phase::Running {
                screen: Screen::Receive(Receive::Address(_)),
                ..
            }
        )));
    }
}
