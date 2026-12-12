//! Spec 01, the iteration loop: fixed models the host renders and the UI-only image shows.

use core::time::Duration;

use emlit_seed::Entropy;
use emlit_wifi::{AccessPoint, Auth, Credentials, Scan};

use crate::address::Address;
use crate::amount::Sats;
use emlit_seed::words::Letter;

use crate::boundary::{
    Answer, Filled, NoAddress, NoCreate, NoJoin, NoScan, NoStore, Readings, Report,
};
use crate::button::Button;
use crate::keyboard::Key;
use crate::model::{Kept, Model, Network, Phase, Receive, Restart, Screen, Step, Synced, Time};
use crate::seed::Seed;
use crate::setup::{Found, Networks, Setup, View};
use crate::spinner::Spinner;
use crate::target::Target;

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
#[expect(clippy::too_many_lines, reason = "one entry per sample screen")]
pub fn samples() -> [Sample; 43] {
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
    let setup = |networks| {
        model(Phase::Setup(Setup {
            networks,
            view: View::Networks,
        }))
    };
    let named = |name, model| Sample { name, model };
    let entered = |text: &str, keys: &[Key]| model(Phase::Setup(entered(text, keys)));
    let joined = || {
        let (setup, _) = self::entered("correct horse", &[]).tapped(Button::Join.into(), NOW);
        setup
    };
    let found = || Found::from(access_points());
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
        Sample {
            name: "status-halted",
            model: halted(),
        },
        Sample {
            name: "receive",
            model: receive(address().into()),
        },
        Sample {
            name: "receive-failed",
            model: receive(Receive::Failed {
                error: NoAddress::Node {
                    reason: "Failed to conduct wallet operation.".to_owned(),
                },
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
        named("setup-networks", setup(Networks::Found(found()))),
        named(
            "setup-networks-more",
            setup(Networks::Found(found().next())),
        ),
        named(
            "setup-scanning",
            setup(Networks::Asking {
                since: NOW,
                spinner: Spinner::at(NOW),
            }),
        ),
        named(
            "setup-no-networks",
            setup(Networks::Found(Found::default())),
        ),
        named("setup-scan-failed", setup(scan_failed())),
        named("setup-unanswered", setup(Networks::Unanswered)),
        named("setup-name", model(Phase::Setup(named_hidden("Hidden")))),
        named("setup-password", entered("correct horse", &[])),
        named("setup-password-short", entered("seven77", &[Key::Shift])),
        named(
            "setup-password-shown",
            entered("correct horse", &[Key::Show, Key::Layer]),
        ),
        named(
            "setup-password-key",
            entered(
                &"0123456789abcdef".repeat(4),
                &[Key::Show, Key::Layer, Key::Shift],
            ),
        ),
        named("setup-join-failed", model(Phase::Setup(join_failed()))),
        named("setup-restarting", model(Phase::Setup(joined()))),
        named(
            "setup-not-stored",
            model(Phase::Setup(joined().refused(
                NoJoin::Store {
                    reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
                },
                NOW,
            ))),
        ),
        named("setup-by-hand", by_hand()),
        named(
            "status-halted-restarting",
            halted().tapped(Button::Wifi, NOW).0,
        ),
        named("seed-start", restoring(&[], &[])),
        named("seed-create-count", restoring(&[Button::Create], &[])),
        named(
            "seed-creating",
            restoring(&[Button::Create, Button::TwelveWords], &[]),
        ),
        named(
            "seed-create-refused",
            restoring(&[Button::Create, Button::TwelveWords], &[]).answered(
                Answer::Create(Err(NoCreate::Off {
                    reason: "the RNG's SAR ADC entropy source is off: Sar1Digital reads 0, Timer \
                             reads 0"
                        .to_owned(),
                })),
                NOW,
            ),
        ),
        named("seed-count", restoring(&[Button::Restore], &[])),
        named("seed-word", restoring(&TWELVE, &[letters("ab")])),
        named("seed-word-offered", restoring(&TWELVE, &[letters("abs")])),
        named("seed-word-one", restoring(&TWELVE, &[letters("zoo")])),
        named("seed-word-typed", restoring(&TWELVE, &[letters("can")])),
        named(
            "seed-word-last",
            restoring(&TWELVE, &[words(&ZEROS_12[..11]), letters("a")]),
        ),
        named("seed-review", restoring(&TWELVE, &[words(&ZEROS_12)])),
        named(
            "seed-review-wrong",
            restoring(
                &TWELVE,
                &[words(&ZEROS_12), vec![Target::Word(3)], words(&["ability"])],
            ),
        ),
        named(
            "seed-review-more",
            restoring(
                &[Button::Restore, Button::TwentyFourWords],
                &[words(&ZEROS_24), vec![Button::More.into()]],
            ),
        ),
        named(
            "seed-restarting",
            restoring(&TWELVE, &[words(&ZEROS_12), vec![Button::Import.into()]]),
        ),
        named(
            "seed-not-stored",
            restoring(&TWELVE, &[words(&ZEROS_12), vec![Button::Import.into()]]).answered(
                Answer::Import(NoStore::Write {
                    reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
                }),
                NOW,
            ),
        ),
        named("seed-backup", backup(Entropy::Twelve([0; 16]))),
        named(
            "seed-backup-more",
            backup(Entropy::TwentyFour([0; 32]))
                .tapped(Button::More, NOW)
                .0,
        ),
        named(
            "seed-halted",
            model(Phase::Halted {
                error: "reading the seed: the seed in NVS key \"emlit\"/\"seed0\" does not \
                        parse: the stored seed is format version 2, 18 bytes, not version 1"
                    .to_owned(),
                restart: Restart::Withheld,
            }),
        ),
    ]
}

/// BIP 39's published English test vectors, never a real seed (spec 03, Secrets).
const ZEROS_12: [&str; 12] = [
    "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon",
    "abandon", "abandon", "abandon", "about",
];
const ZEROS_24: [&str; 24] = [
    "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon",
    "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon",
    "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "abandon", "art",
];
const TWELVE: [Button; 2] = [Button::Restore, Button::TwelveWords];

/// The backup screen of a published BIP 39 test vector's entropy (spec 03, Secrets).
fn backup(entropy: Entropy) -> Model {
    Model::new(
        NETWORK,
        Report::Seed {
            backup: Some(entropy),
        },
        NOW,
    )
}

/// The seed screens as the boot opens them, after taps on `buttons` and then `then`.
fn restoring(buttons: &[Button], then: &[Vec<Target>]) -> Model {
    let start = Model {
        network: NETWORK,
        phase: Phase::Seed(Seed::Start(None)),
    };
    buttons
        .iter()
        .map(|&button| Target::from(button))
        .chain(then.iter().flatten().copied())
        .fold(start, |model, target| model.tapped(target, NOW).0)
}

/// Taps on the letter keys of `text`.
fn letters(text: &str) -> Vec<Target> {
    text.chars()
        .filter_map(|char| Letter::all().find(|letter| letter.char() == char))
        .map(Target::Letter)
        .collect()
}

/// Taps typing each word's first four letters, which leave it the first word offered.
fn words(words: &[&str]) -> Vec<Target> {
    words
        .iter()
        .flat_map(|word| {
            letters(word.get(..4).unwrap_or(word))
                .into_iter()
                .chain([Target::Offered(0)])
        })
        .collect()
}

/// The halted screen, after a build with VSS at an address from RFC 5737's documentation range.
fn halted() -> Model {
    Model {
        network: NETWORK,
        phase: Phase::Halted {
            error: "building the node with its state in VSS at http://192.0.2.1:8080: \
                    KVStoreSetupFailed"
                .to_owned(),
            restart: Restart::Offered,
        },
    }
}

/// The running status sample after a tap on Wi-Fi and the sample scan's answer.
fn by_hand() -> Model {
    let status = Model {
        network: NETWORK,
        phase: Phase::Running {
            age: Synced::at(running().synced, NOW),
            readings: running(),
            screen: Screen::Status(Kept::Nothing),
        },
    };
    let (asking, _) = status.tapped(Button::Wifi, NOW);
    asking.answered(Answer::Scan(Ok(access_points())), NOW)
}

/// The password screen of the sample scan's first row, `text` typed and then `keys`.
fn entered(text: &str, keys: &[Key]) -> Setup {
    let (open, _) = Setup::scanned(Ok(access_points())).tapped(Target::Row(0), NOW);
    text.chars()
        .map(|char| Target::Key(Key::Char(char)))
        .chain(keys.iter().map(|&key| Target::Key(key)))
        .fold(open, |setup, target| setup.tapped(target, NOW).0)
}

/// Setup as the boot opens it after credentials that never joined failed with reason 15.
fn join_failed() -> Setup {
    Setup::opened(Ok(access_points()), stored(Some(15)))
}

/// Made-up stored credentials, for the sample scan's first row, and the reason they failed.
pub(crate) fn stored(reason: Option<u16>) -> Option<Filled> {
    let credentials = "Larkspur".parse().ok().zip("correct horse".parse().ok());
    credentials.map(|(ssid, password)| Filled {
        credentials: Credentials { ssid, password },
        reason,
    })
}

/// The name screen from the empty scan's Other network row, `text` typed.
fn named_hidden(text: &str) -> Setup {
    let (open, _) = Setup::scanned(Ok(Scan::default())).tapped(Target::Other, NOW);
    text.chars()
        .map(|char| Target::Key(Key::Char(char)))
        .fold(open, |setup, target| setup.tapped(target, NOW).0)
}

/// A scan that failed, with an error ESP-IDF gives while the station is connecting.
fn scan_failed() -> Networks {
    Networks::Failed {
        error: NoScan::Driver {
            reason: "ESP_ERR_WIFI_STATE".to_owned(),
        },
    }
}

/// A scan's access points, made up: one SSID twice, names the font lacks glyphs for or too long
/// for a row, networks the station cannot join, and more than a page.
pub fn access_points() -> Scan {
    [
        ("Larkspur", -48, Auth::Wpa2),
        ("Orchard Lane 2.4", -59, Auth::WpaWpa2),
        ("café-guest", -63, Auth::Open),
        ("茶室", -66, Auth::Wpa3),
        ("a-network-name-of-thirty-two-cha", -70, Auth::Wpa2Wpa3),
        ("Larkspur", -71, Auth::Wpa2),
        ("DIRECT-printer", -74, Auth::Wpa2),
        ("Office", -77, Auth::Wpa2Enterprise),
        ("Workshop", -81, Auth::Wpa2),
        ("OldRouter", -84, Auth::Wep),
        ("Attic", -90, Auth::Wpa2),
    ]
    .into_iter()
    .filter_map(|(ssid, rssi, auth)| {
        ssid.parse()
            .ok()
            .map(|ssid| AccessPoint { auth, rssi, ssid })
    })
    .collect::<Vec<_>>()
    .try_into()
    .unwrap_or_default()
}

/// The receive screen's sample: BIP 321's example testnet address.
pub fn address() -> Result<Address, NoAddress> {
    Address::new("tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg", NETWORK).map_err(NoAddress::Invalid)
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
    fn no_sample_shows_a_word_or_the_letters_typed_through_debug() {
        let drawn = ["abandon", "about", "ability", "zoo", "abs"];
        let shown = samples()
            .into_iter()
            .find(|sample| {
                let debug = format!("{:?}", sample.model);
                drawn.iter().any(|drawn| debug.contains(drawn))
            })
            .map(|sample| sample.name);
        assert_eq!(shown, None);
    }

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
