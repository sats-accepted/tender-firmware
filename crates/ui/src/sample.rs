//! Spec 01, the iteration loop: fixed models the host renders and the UI-only image shows.

use crate::address::Address;
use crate::amount::Sats;
use crate::model::{Model, Network, Phase, Readings, Receive, Screen, Step, Synced};
use crate::spinner::Spinner;

/// A model with the name its golden PNG goes by.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sample {
    pub name: &'static str,
    pub model: Model,
}

const NETWORK: Network = Network::Mutinynet;

/// One of each state the screens draw, in the order the UI-only image shows them.
pub fn samples() -> [Sample; 7] {
    let model = |phase| Model {
        network: NETWORK,
        phase,
    };
    let status = |readings| {
        model(Phase::Running {
            readings,
            screen: Screen::Status,
        })
    };
    let receive = |receive| {
        model(Phase::Running {
            readings: running(),
            screen: Screen::Receive(receive),
        })
    };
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
                synced: Synced::Never,
                total: Sats(0),
            }),
        },
        // The whole supply, as the widest balance the screen must fit.
        Sample {
            name: "status-supply",
            model: status(Readings {
                peers: 12,
                spendable: Sats(2_100_000_000_000_000),
                synced: Synced::Ago { minutes: 1_440 },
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
            model: receive(address()),
        },
        Sample {
            name: "receive-failed",
            model: receive(Receive::Failed {
                error: "asking the node for an address: Failed to conduct wallet operation."
                    .to_owned(),
            }),
        },
    ]
}

/// The receive screen's sample: BIP 321's example testnet address.
pub fn address() -> Receive {
    Address::new("tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg", NETWORK).map_or_else(
        |error| Receive::Failed {
            error: error.to_string(),
        },
        Receive::Address,
    )
}

/// A running node's readings, behind the status and receive samples.
fn running() -> Readings {
    Readings {
        peers: 2,
        spendable: Sats(25_000),
        synced: Synced::Ago { minutes: 3 },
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
