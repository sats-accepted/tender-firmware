//! Spec 05: the board scripts' tap points land on what they are named for.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::LazyLock;

use tender_fw_ui::{Button, Point, Sample, Target, Touch, samples};

static SAMPLES: LazyLock<Vec<Sample>> = LazyLock::new(samples);

const REGTEST: &str = include_str!("../../../scripts/regtest-board.py");
const RECEIVE_TEST: &str = include_str!("../../../scripts/receive-test.py");

/// A script's name for a point, a sample screen it taps there, and what that must land on.
type Aim = (&'static str, &'static str, Target);

/// Each script's point that wakes a sleeping screen, which must do nothing on a lit one.
const WAKE: &str = "WAKE";

const SHARED: [Aim; 6] = [
    ("ADDRESS", "amount-empty", Target::Button(Button::Address)),
    ("BACK", "invoice-jit", Target::Button(Button::Back)),
    ("BACK", "receive", Target::Button(Button::Back)),
    ("INVOICE", "amount-typed", Target::Button(Button::Invoice)),
    ("RECEIVE", "status-running", Target::Button(Button::Receive)),
    ("ADDRESS", "amount-typed", Target::Button(Button::Address)),
];

const REGTEST_ONLY: [Aim; 30] = [
    ("ACTIVITY", "settings", Target::Button(Button::Activity)),
    (
        "ACTIVITY_BACK_PAGED",
        "activity-list",
        Target::Button(Button::Back),
    ),
    (
        "ACTIVITY_BACK_PAGED",
        "activity-list-next",
        Target::Button(Button::Back),
    ),
    (
        "ACTIVITY_ROW_0",
        "activity-list-utc",
        Target::ActivityRow(0),
    ),
    ("ACTIVITY_TOGGLE", "activity-list", Target::TimeFormat),
    (
        "BACK",
        "activity-detail-close",
        Target::Button(Button::Back),
    ),
    ("BACK", "activity-list-short", Target::Button(Button::Back)),
    ("BACK", "pay-sent", Target::Button(Button::Back)),
    ("BACK", "settings", Target::Button(Button::Back)),
    ("BACK", "pin-enter", Target::Button(Button::Back)),
    ("BACK", "pin-locked", Target::Button(Button::Back)),
    ("BACK", "pin-manage", Target::Button(Button::Back)),
    ("BACK", "pin-set", Target::Button(Button::Back)),
    (
        "CHANGE_PIN",
        "pin-manage",
        Target::Button(Button::ChangePin),
    ),
    ("LEFT", "pin-remove-confirm", Target::Button(Button::Cancel)),
    ("MENU_PIN", "settings", Target::Button(Button::Pin)),
    (
        "REMOVE_PIN",
        "pin-manage",
        Target::Button(Button::RemovePin),
    ),
    (
        "RIGHT",
        "pin-remove-confirm",
        Target::Button(Button::Remove),
    ),
    ("LEFT", "pay-camera-failed", Target::Button(Button::Back)),
    ("LEFT", "pay-parse-failed", Target::Button(Button::Back)),
    ("MENU", "status-running", Target::Button(Button::Settings)),
    ("RIGHT", "pay-amount-typed", Target::Button(Button::Next)),
    ("RIGHT", "pay-confirm", Target::Button(Button::Pay)),
    (
        "RIGHT",
        "pay-parse-failed",
        Target::Button(Button::ScanAgain),
    ),
    ("SEND", "status-running", Target::Button(Button::Send)),
    ("BACK", "pay-onchain-sent", Target::Button(Button::Back)),
    (
        "LEFT",
        "pay-onchain-confirm",
        Target::Button(Button::Cancel),
    ),
    (
        "ONCHAIN_NEXT",
        "pay-onchain-amount",
        Target::Button(Button::Next),
    ),
    ("RIGHT", "pay-onchain-confirm", Target::Button(Button::Pay)),
    (
        "RIGHT",
        "pay-camera-failed",
        Target::Button(Button::ScanAgain),
    ),
];

#[test]
fn the_receive_tests_points_land_on_their_targets() -> Result<(), Box<dyn Error>> {
    checked(RECEIVE_TEST, &SHARED, &["amount-typed"])
}

#[test]
fn the_regtest_scripts_points_land_on_their_targets() -> Result<(), Box<dyn Error>> {
    let aims = [SHARED.as_slice(), &REGTEST_ONLY].concat();
    checked(
        REGTEST,
        &aims,
        &[
            "amount-typed",
            "pay-amount-typed",
            "pay-onchain-amount",
            "pin-enter",
            "pin-set",
        ],
    )
}

/// Every point `script` defines has an aim and hits it, and each digit's key is that digit on
/// each of the `keypads`.
fn checked(script: &str, aims: &[Aim], keypads: &[&str]) -> Result<(), Box<dyn Error>> {
    let mut points = points(script)?;
    let wake = points.remove(WAKE).ok_or(WAKE)?;
    for sample in &*SAMPLES {
        assert_eq!(
            landed(sample.name, wake)?,
            None,
            "{WAKE} on {}",
            sample.name
        );
    }
    let mut named: Vec<_> = aims.iter().map(|&(name, ..)| name).collect();
    named.sort_unstable();
    named.dedup();
    assert_eq!(points.keys().copied().collect::<Vec<_>>(), named);
    for &(name, sample, target) in aims {
        let at = *points.get(name).ok_or(name)?;
        assert_eq!(landed(sample, at)?, Some(target), "{name} on {sample}");
    }
    let keys = keys(script)?;
    assert_eq!(
        keys.keys().copied().collect::<String>(),
        "0123456789",
        "KEYS"
    );
    for &sample in keypads {
        for (&digit, &at) in &keys {
            // `tender_fw_ui` exports no `Key` to build one of, so its `Debug` names it.
            assert_eq!(
                format!("{:?}", landed(sample, at)?),
                format!("Some(Key(Char({digit:?})))"),
                "key {digit} on {sample}"
            );
        }
    }
    Ok(())
}

/// What a press and a release at `at` tap on the sample screen `name`.
fn landed(name: &str, at: Point) -> Result<Option<Target>, Box<dyn Error>> {
    let model = &SAMPLES
        .iter()
        .find(|sample| sample.name == name)
        .ok_or_else(|| format!("no sample {name}"))?
        .model;
    let (touch, _) = Touch::Up.sampled(model, Some(at));
    Ok(touch.sampled(model, None).1)
}

fn point(text: &str) -> Result<Point, Box<dyn Error>> {
    let (x, y) = text
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'))
        .and_then(|text| text.split_once(", "))
        .ok_or_else(|| format!("not a point: {text}"))?;
    Ok(Point::new(x.parse()?, y.parse()?))
}

/// The script's top-level `NAME = (x, y)` lines.
fn points(script: &str) -> Result<BTreeMap<&str, Point>, Box<dyn Error>> {
    script
        .lines()
        .filter_map(|line| line.split_once(" = "))
        .filter(|(name, value)| {
            name.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && value
                    .strip_prefix('(')
                    .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .map(|(name, value)| Ok((name, point(value)?)))
        .collect()
}

/// The entries of the script's `KEYS` table.
fn keys(script: &str) -> Result<BTreeMap<char, Point>, Box<dyn Error>> {
    script
        .lines()
        .skip_while(|&line| line != "KEYS = {")
        .skip(1)
        .take_while(|&line| line != "}")
        .map(|line| {
            let entry = line.trim().trim_end_matches(',');
            let (digit, value) = entry
                .split_once(": ")
                .ok_or_else(|| format!("not a key: {line}"))?;
            Ok((digit.trim_matches('"').parse()?, point(value)?))
        })
        .collect()
}
