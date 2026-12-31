//! Specs 02, 03 and 07: onboarding, the PIN and the seed across simulated restarts.

use tender_fw_pin::{MIN_ITERATIONS, Pin};
use tender_fw_ui::{PinStatus, Ticket, Typed};

use super::*;
use crate::logs;
use crate::nvs::tests::Scratch;

const CLOCK: Clock = Clock {
    mono: Duration::ZERO,
    wall: Time(Duration::from_hours(500_000)),
};
const EPOCH: PinEpoch = PinEpoch(1);

fn options() -> Options {
    Options {
        network: Network::Regtest,
        iterations: Iterations::try_from(MIN_ITERATIONS).unwrap(),
        settle_after: Duration::from_secs(3),
    }
}

fn boot(state: &Arc<StateDir>) -> (Backend, Vec<Output>) {
    Backend::boot(Arc::clone(state), options(), None, CLOCK)
}

fn report(out: &[Output]) -> &Report {
    out.iter()
        .rev()
        .find_map(|output| match output {
            Output::Report(report) => Some(report),
            _ => None,
        })
        .unwrap()
}

fn answer(out: &[Output]) -> &Answer {
    out.iter()
        .find_map(|output| match output {
            Output::Answer(answer) => Some(answer),
            _ => None,
        })
        .unwrap()
}

fn reboots(out: &[Output]) -> bool {
    out.iter().any(|output| matches!(output, Output::Reboot))
}

fn status(out: &[Output]) -> PinStatus {
    out.iter()
        .rev()
        .find_map(|output| match output {
            Output::PinStatus(status) => Some(*status),
            _ => None,
        })
        .unwrap()
}

fn credentials() -> Credentials {
    Credentials {
        ssid: "shop".parse().unwrap(),
        password: "correct horse".parse().unwrap(),
    }
}

fn pin(digits: [u8; 6]) -> Pin {
    Pin::try_from(digits).unwrap()
}

fn join_request() -> Request {
    Request::Join {
        credentials: credentials(),
        epoch: EPOCH,
    }
}

#[test]
fn a_shop_till_onboards_across_restarts_and_keeps_its_pin_and_seed() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());

    let (mut till, out) = boot(&state);
    assert_eq!(*report(&out), Report::Welcome);
    let out = till.request(Request::ChooseMode(DeviceMode::Merchant), CLOCK);
    assert!(matches!(report(&out), Report::Setup { back: true, .. }));
    assert!(reboots(&till.request(join_request(), CLOCK)));

    let (mut till, out) = boot(&state);
    assert_eq!(*report(&out), Report::Onboarding(OnboardingStep::Currency));
    let out = till.request(Request::ChooseCurrency(Currency::Usd), CLOCK);
    assert_eq!(*report(&out), Report::Onboarding(OnboardingStep::Pin));
    let out = till.request(
        Request::SetPin {
            epoch: EPOCH,
            pin: pin(*b"314159"),
            ticket: Ticket(1),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&out),
        Answer::PinSet {
            outcome: Ok(()),
            ticket: Ticket(1)
        }
    );
    assert_eq!(*report(&out), Report::Onboarding(OnboardingStep::Wallet));
    let out = till.request(Request::CreateMerchantSeed, CLOCK);
    let Answer::Create(Ok(entropy)) = answer(&out) else {
        panic!("{:?}", answer(&out));
    };
    let entropy = entropy.clone();
    assert_eq!(entropy.words(), 12);
    assert!(reboots(&till.request(Request::FinishOnboarding, CLOCK)));

    let (mut till, out) = boot(&state);
    assert!(matches!(report(&out), Report::Running(_)));
    assert!(out.iter().any(|o| matches!(o, Output::BackupNeeded(true))));
    assert_eq!(
        status(&out),
        PinStatus::Set {
            locked_for: Duration::ZERO
        }
    );
    assert_eq!(
        till.preferences(),
        Preferences {
            currency: Currency::Usd,
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        }
    );
    let read = Request::ReadSeedForBackup { epoch: EPOCH };
    assert_eq!(
        *answer(&till.request(read.clone(), CLOCK)),
        Answer::SeedForBackup(Err(NoBackup::Locked))
    );
    let verify = |digits: [u8; 6]| Request::VerifyPin {
        epoch: EPOCH,
        pin: pin(digits),
        ticket: Ticket(2),
    };
    assert!(matches!(
        answer(&till.request(verify(*b"000000"), CLOCK)),
        Answer::PinVerified {
            outcome: PinOutcome::Wrong { .. },
            ..
        }
    ));
    assert_eq!(
        *answer(&till.request(verify(*b"314159"), CLOCK)),
        Answer::PinVerified {
            outcome: PinOutcome::Verified,
            ticket: Ticket(2)
        }
    );
    assert_eq!(
        *answer(&till.request(read, CLOCK)),
        Answer::SeedForBackup(Ok(entropy))
    );
}

#[test]
fn a_personal_wallet_stores_its_seed_before_wifi() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());

    let (mut wallet, _) = boot(&state);
    let out = wallet.request(Request::ChooseMode(DeviceMode::Personal), CLOCK);
    assert_eq!(*report(&out), Report::Seed { backup: None });
    let out = wallet.request(Request::Create(Count::TwentyFour), CLOCK);
    let Answer::Create(Ok(entropy)) = answer(&out) else {
        panic!("{:?}", answer(&out));
    };
    let entropy = entropy.clone();
    assert_eq!(entropy.words(), 24);

    // A restart before the words are confirmed shows the same ones.
    let (mut wallet, out) = boot(&state);
    assert_eq!(
        *report(&out),
        Report::Seed {
            backup: Some(entropy.clone())
        }
    );
    assert!(reboots(
        &wallet.request(Request::Acknowledge(entropy), CLOCK)
    ));

    let (mut wallet, out) = boot(&state);
    assert!(matches!(report(&out), Report::Setup { back: false, .. }));
    assert!(reboots(&wallet.request(join_request(), CLOCK)));

    let (_, out) = boot(&state);
    assert!(matches!(report(&out), Report::Running(_)));
}

#[test]
fn a_damaged_pin_record_is_damaged_with_or_without_its_marker() {
    for marked in [false, true] {
        let scratch = Scratch::new();
        let state = Arc::new(scratch.open());
        state.write(PIN_KEY, b"not a pin").unwrap();
        if marked {
            state.write(PIN_MARKER_KEY, &MARKER).unwrap();
        }
        let (_, out) = boot(&state);
        assert_eq!(status(&out), PinStatus::Damaged, "marked {marked}");
    }
}

#[test]
fn an_unreadable_seed_halts_the_boot() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    state.write(SEED_KEY, b"not a seed").unwrap();
    let (_, out) = boot(&state);
    assert!(matches!(
        report(&out),
        Report::Halted { on: Halt::Seed, .. }
    ));
}

#[test]
fn an_invoice_settles_after_its_delay() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    state
        .write(MODE_KEY, &[u8::from(DeviceMode::Personal)])
        .unwrap();
    let seed = Seed {
        backup: Backup::Acknowledged,
        entropy: Entropy::Twelve([0; 16]),
    };
    state.write(SEED_KEY, &Vec::from(&seed)).unwrap();
    state
        .write(WIFI_KEY, &Vec::from(&Wifi::joined(None, credentials())))
        .unwrap();
    let (mut node, out) = boot(&state);
    assert!(matches!(report(&out), Report::Running(_)));
    let asked = Typed::try_from(tender_fw_ui::Sats(1_000)).unwrap();
    let out = node.request(
        Request::Invoice {
            ticket: Ticket(7),
            amount: asked,
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&out),
        Answer::Invoice {
            ticket: Ticket(7),
            invoice: Ok(_)
        }
    ));
    let at = |mono| Clock { mono, ..CLOCK };
    assert!(node.poll(at(Duration::from_secs(2))).is_empty());
    let out = node.poll(at(Duration::from_secs(3)));
    assert!(matches!(
        answer(&out),
        Answer::Invoiced {
            ticket: Ticket(7),
            end: Ok(_),
            ..
        }
    ));
    let Report::Running(readings) = report(&out) else {
        panic!("{out:?}");
    };
    assert_eq!(readings.spendable, tender_fw_ui::Sats(31_000));
}

/// The lines since the last call, each duration in one as `N`.
fn logged() -> Vec<String> {
    logs::take()
        .into_iter()
        .map(|line| match line.split_once('(') {
            Some((head, tail)) if tail.ends_with(" ms)") => format!("{head}(N ms)"),
            _ => line,
        })
        .collect()
}

/// The lines the regtest driver waits for, none of which holds a PIN, seed word, network name or
/// password: each boot's and request's lines are pinned whole.
#[test]
fn onboarding_and_the_pin_log_the_boards_lines_and_no_secret() {
    logs::capture();
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());

    let (mut till, _) = boot(&state);
    assert_eq!(
        logged(),
        ["owner PIN: unset", "seed: none in NVS, opening seed setup"]
    );
    till.request(Request::ChooseMode(DeviceMode::Merchant), CLOCK);
    assert_eq!(logged(), ["scan found 3 access points, kept 3"]);
    till.request(join_request(), CLOCK);
    assert_eq!(
        logged(),
        ["storing the credentials entered, then restarting"]
    );

    let (mut till, _) = boot(&state);
    assert_eq!(
        logged(),
        [
            "owner PIN: unset",
            "seed: none in NVS, opening seed setup",
            "joining the stored network"
        ]
    );
    till.request(Request::ChooseCurrency(Currency::Usd), CLOCK);
    till.request(
        Request::SetPin {
            epoch: EPOCH,
            pin: pin(*b"314159"),
            ticket: Ticket(1),
        },
        CLOCK,
    );
    assert_eq!(logged(), ["pin stored (N ms)"]);
    let out = till.request(Request::CreateMerchantSeed, CLOCK);
    let Answer::Create(Ok(entropy)) = answer(&out) else {
        panic!("{:?}", answer(&out));
    };
    let entropy = entropy.clone();
    assert_eq!(logged(), ["storing a new seed of 12 words, backup shown"]);
    till.request(Request::FinishOnboarding, CLOCK);
    assert_eq!(logged(), ["seed backup put off; restarting"]);

    let (mut till, _) = boot(&state);
    assert_eq!(logged(), ["owner PIN: set", "joining the stored network"]);
    let verify = |digits: [u8; 6]| Request::VerifyPin {
        epoch: EPOCH,
        pin: pin(digits),
        ticket: Ticket(2),
    };
    till.request(verify(*b"000000"), CLOCK);
    assert_eq!(logged(), ["pin wrong: attempts=1, cooldown=0s (N ms)"]);
    till.request(verify(*b"314159"), CLOCK);
    assert_eq!(logged(), ["pin verified (N ms)"]);
    till.request(
        Request::ConfirmRunningBackup {
            entropy,
            epoch: EPOCH,
        },
        CLOCK,
    );
    assert_eq!(logged(), ["storing the seed's backup as acknowledged"]);
    till.request(
        Request::RemovePin {
            epoch: EPOCH,
            ticket: Ticket(3),
        },
        CLOCK,
    );
    assert_eq!(logged(), ["pin removed"]);
}

#[test]
fn a_damaged_pin_is_logged_as_damaged() {
    logs::capture();
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    state.write(PIN_KEY, b"not a pin").unwrap();
    boot(&state);
    assert!(logged().contains(&"owner PIN: damaged".to_owned()));
}

#[test]
fn a_24_word_seed_is_logged_by_its_length() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let (mut wallet, _) = boot(&state);
    wallet.request(Request::ChooseMode(DeviceMode::Personal), CLOCK);
    logs::capture();
    wallet.request(Request::Create(Count::TwentyFour), CLOCK);
    assert_eq!(logged(), ["storing a new seed of 24 words, backup shown"]);
}

#[test]
fn flip_qr_round_trips_through_sim_nvs_across_reboots() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());

    let (mut till, _) = boot(&state);
    till.request(Request::ChooseMode(DeviceMode::Merchant), CLOCK);
    till.request(join_request(), CLOCK);
    let (mut till, _) = boot(&state);
    till.request(Request::ChooseCurrency(Currency::Usd), CLOCK);
    till.request(Request::SkipPin, CLOCK);
    till.request(Request::CreateMerchantSeed, CLOCK);
    till.request(Request::FinishOnboarding, CLOCK);

    let (mut till, _) = boot(&state);
    assert_eq!(till.preferences().qr, tender_fw_ui::QrOrientation::Normal);
    let out = till.request(
        Request::SetQrOrientation {
            orientation: tender_fw_ui::QrOrientation::Flipped,
            epoch: EPOCH,
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&out),
        Answer::Saved(Ok(Preference::QrOrientation(
            tender_fw_ui::QrOrientation::Flipped
        )))
    );

    let (rebooted, _) = boot(&state);
    assert_eq!(
        rebooted.preferences().qr,
        tender_fw_ui::QrOrientation::Flipped
    );
}
