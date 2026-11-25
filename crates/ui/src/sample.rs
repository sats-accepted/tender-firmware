//! Spec 01, the iteration loop: fixed models the host renders and the UI-only image shows.

use crate::amount::Sats;
use crate::model::{Model, Network, Phase, Readings, Step, Synced};

/// A model with the name its golden PNG goes by.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sample {
    pub name: &'static str,
    pub model: Model,
}

/// One of each status the screens draw, in the order the UI-only image shows them.
pub fn samples() -> [Sample; 5] {
    let model = |phase| Model {
        network: Network::Mutinynet,
        phase,
    };
    [
        Sample {
            name: "status-starting",
            model: model(Phase::Starting(Step::Wifi)),
        },
        Sample {
            name: "status-running",
            model: model(Phase::Running(Readings {
                peers: 2,
                spendable: Sats(25_000),
                synced: Synced::Ago { minutes: 3 },
                total: Sats(1_234_567),
            })),
        },
        Sample {
            name: "status-never-synced",
            model: model(Phase::Running(Readings {
                peers: 0,
                spendable: Sats(0),
                synced: Synced::Never,
                total: Sats(0),
            })),
        },
        // The whole supply, as the widest balance the screen must fit.
        Sample {
            name: "status-supply",
            model: model(Phase::Running(Readings {
                peers: 12,
                spendable: Sats(2_100_000_000_000_000),
                synced: Synced::Ago { minutes: 1_440 },
                total: Sats(2_100_000_000_000_000),
            })),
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
    ]
}
