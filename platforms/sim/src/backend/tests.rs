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
        fused: false,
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

fn onboard_pinned_till(state: &Arc<StateDir>, code: &Pin) -> SweepWalletId {
    let (mut till, _) = boot(state);
    till.request(Request::ChooseMode(DeviceMode::Merchant), CLOCK);
    till.request(join_request(), CLOCK);
    let (mut till, _) = boot(state);
    till.request(Request::ChooseCurrency(Currency::Usd), CLOCK);
    till.request(
        Request::SetPin {
            epoch: EPOCH,
            pin: code.clone(),
            ticket: Ticket(1),
        },
        CLOCK,
    );
    till.request(Request::CreateMerchantSeed, CLOCK);
    till.request(Request::FinishOnboarding, CLOCK);
    let seed = Seed::try_from(state.read(SEED_KEY).unwrap().unwrap().as_slice()).unwrap();
    SweepWalletId(bitcoin_hashes::sha256::Hash::hash(seed.entropy.reveal()).to_byte_array())
}

fn encode_sweep(record: &tender_fw_boot::sweep::SweepRecord) -> Vec<u8> {
    let mut buf = [0u8; RECORD_MAX_BYTES];
    record.encode_into(&mut buf).to_vec()
}

fn unlock(till: &mut Backend, epoch: PinEpoch, code: &Pin, ticket: u32) {
    till.request(
        Request::VerifyPin {
            epoch,
            pin: code.clone(),
            ticket: Ticket(ticket),
        },
        CLOCK,
    );
}

#[test]
fn sweep_record_disabled_on_personal_mode_and_pin_remove_but_not_stale_epoch() {
    use tender_fw_boot::sweep::{SweepRecord, SweepTarget};

    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let code = pin(*b"123456");
    let wallet_id = onboard_pinned_till(&state, &code);
    let enabled = SweepRecord {
        enabled: true,
        target: SweepTarget::new("till@example.com".to_owned()).unwrap(),
        wallet_id,
    };
    state.write(SWEEP_KEY, &encode_sweep(&enabled)).unwrap();

    let (mut till, _) = boot(&state);
    assert_eq!(
        till.sweep
            .active_target(true, true)
            .map(SweepTarget::as_str),
        Some("till@example.com")
    );

    unlock(&mut till, PinEpoch(1), &code, 2);
    till.request(
        Request::SetCurrency {
            currency: Currency::Eur,
            epoch: PinEpoch(2),
        },
        CLOCK,
    );
    let refused = till.request(
        Request::RemovePin {
            epoch: PinEpoch(1),
            ticket: Ticket(3),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&refused),
        Answer::PinRemoved {
            outcome: Err(NoPin::Locked),
            ticket: Ticket(3),
        }
    );
    assert!(
        SweepRecord::decode(&state.read(SWEEP_KEY).unwrap().unwrap())
            .unwrap()
            .enabled
    );

    unlock(&mut till, PinEpoch(2), &code, 4);
    let saved = till.request(
        Request::SetMode {
            epoch: PinEpoch(2),
            mode: DeviceMode::Personal,
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&saved),
        Answer::Saved(Ok(Preference::Mode(DeviceMode::Personal)))
    );
    assert!(
        !SweepRecord::decode(&state.read(SWEEP_KEY).unwrap().unwrap())
            .unwrap()
            .enabled
    );

    state
        .write(MODE_KEY, &[u8::from(DeviceMode::Merchant)])
        .unwrap();
    state.write(SWEEP_KEY, &encode_sweep(&enabled)).unwrap();
    let (mut till, _) = boot(&state);
    unlock(&mut till, EPOCH, &code, 5);
    let removed = till.request(
        Request::RemovePin {
            epoch: EPOCH,
            ticket: Ticket(6),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&removed),
        Answer::PinRemoved {
            outcome: Ok(()),
            ticket: Ticket(6),
        }
    );
    assert!(
        !SweepRecord::decode(&state.read(SWEEP_KEY).unwrap().unwrap())
            .unwrap()
            .enabled
    );
}

#[test]
fn sweep_record_erased_on_replacement_wallet_boot() {
    use tender_fw_boot::sweep::{SweepRecord, SweepTarget};

    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let code = pin(*b"123456");
    let _ = onboard_pinned_till(&state, &code);
    let stale_wallet = SweepRecord {
        enabled: true,
        target: SweepTarget::new("old@example.com".to_owned()).unwrap(),
        wallet_id: SweepWalletId([0xEE; 32]),
    };
    state
        .write(SWEEP_KEY, &encode_sweep(&stale_wallet))
        .unwrap();
    let (rebooted, _) = boot(&state);
    assert!(state.read(SWEEP_KEY).unwrap().is_none());
    assert!(rebooted.sweep.active_target(true, true).is_none());
}

#[test]
fn sweep_disable_write_failure_aborts_remove_pin_and_personal_mode() {
    use tender_fw_boot::sweep::{SweepRecord, SweepTarget};

    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let code = pin(*b"123456");
    let wallet_id = onboard_pinned_till(&state, &code);
    let enabled = SweepRecord {
        enabled: true,
        target: SweepTarget::new("till@example.com".to_owned()).unwrap(),
        wallet_id,
    };
    state.write(SWEEP_KEY, &encode_sweep(&enabled)).unwrap();

    let (mut till, _) = boot(&state);
    unlock(&mut till, EPOCH, &code, 2);

    // Blocking sweep.bin.tmp with a directory forces StateDir::write("sweep", ...) to fail.
    let blocker = state.path().join("nvs").join("sweep.bin.tmp");
    std::fs::create_dir(&blocker).unwrap();

    let remove_out = till.request(
        Request::RemovePin {
            epoch: EPOCH,
            ticket: Ticket(3),
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&remove_out),
        Answer::PinRemoved {
            outcome: Err(NoPin::Write { .. }),
            ticket: Ticket(3),
        }
    ));
    assert!(state.read(PIN_KEY).unwrap().is_some());
    assert!(state.read(PIN_MARKER_KEY).unwrap().is_some());

    let mode_out = till.request(
        Request::SetMode {
            epoch: EPOCH,
            mode: DeviceMode::Personal,
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&mode_out),
        Answer::Saved(Err(NoSave::Write { .. }))
    ));
    assert_eq!(till.preferences().mode, DeviceMode::Merchant);
    std::fs::remove_dir(&blocker).unwrap();
}

#[test]
fn failed_boot_repair_blocks_set_pin_and_merchant_mode_until_nvs_recovers() {
    use tender_fw_boot::sweep::{SweepRecord, SweepTarget};

    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let code = pin(*b"123456");
    let wallet_id = onboard_pinned_till(&state, &code);
    let enabled = SweepRecord {
        enabled: true,
        target: SweepTarget::new("till@example.com".to_owned()).unwrap(),
        wallet_id,
    };
    state.write(SWEEP_KEY, &encode_sweep(&enabled)).unwrap();
    state.remove(PIN_MARKER_KEY).unwrap();
    state.remove(PIN_KEY).unwrap();
    state
        .write(MODE_KEY, &[u8::from(DeviceMode::Personal)])
        .unwrap();

    let blocker = state.path().join("nvs").join("sweep.bin.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let (mut unrepaired, _) = boot(&state);

    let set_pin_out = unrepaired.request(
        Request::SetPin {
            epoch: EPOCH,
            pin: code.clone(),
            ticket: Ticket(4),
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&set_pin_out),
        Answer::PinSet {
            outcome: Err(NoPin::Write { .. }),
            ticket: Ticket(4),
        }
    ));
    assert!(state.read(PIN_KEY).unwrap().is_none());

    let merchant_out = unrepaired.request(
        Request::SetMode {
            epoch: EPOCH,
            mode: DeviceMode::Merchant,
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&merchant_out),
        Answer::Saved(Err(NoSave::Write { .. }))
    ));
    assert_eq!(unrepaired.preferences().mode, DeviceMode::Personal);

    std::fs::remove_dir(&blocker).unwrap();
    let ok_pin = unrepaired.request(
        Request::SetPin {
            epoch: EPOCH,
            pin: code,
            ticket: Ticket(5),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&ok_pin),
        Answer::PinSet {
            outcome: Ok(()),
            ticket: Ticket(5),
        }
    );
    assert!(
        !SweepRecord::decode(&state.read(SWEEP_KEY).unwrap().unwrap())
            .unwrap()
            .enabled
    );
    let ok_merchant = unrepaired.request(
        Request::SetMode {
            epoch: EPOCH,
            mode: DeviceMode::Merchant,
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&ok_merchant),
        Answer::Saved(Ok(Preference::Mode(DeviceMode::Merchant)))
    );
    assert_eq!(unrepaired.preferences().mode, DeviceMode::Merchant);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "walks the full sweep setup, mode switch, and remove lifecycle"
)]
fn sweep_setup_requires_pin_merchant_mode_and_fresh_ticket_epoch_and_policy_gen() {
    use tender_fw_boot::sweep::SweepRecord;

    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let code = pin(*b"123456");
    let _ = onboard_pinned_till(&state, &code);
    state.remove(PIN_MARKER_KEY).unwrap();
    state.remove(PIN_KEY).unwrap();

    let (mut backend, out) = boot(&state);
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::SweepConfigured(false)))
    );

    let target = tender_fw_ui::SweepTargetText::new("till@example.com").unwrap();

    // Without PIN set, ResolveSweep is refused with PinUnset.
    let no_pin = backend.request(
        Request::ResolveSweep {
            epoch: EPOCH,
            target: target.clone(),
            ticket: Ticket(1),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&no_pin),
        Answer::SweepResolved {
            outcome: Err(NoSweep::PinUnset),
            ticket: Ticket(1),
        }
    );

    // Set PIN -> unlocks at EPOCH.
    let set_out = backend.request(
        Request::SetPin {
            epoch: EPOCH,
            pin: code,
            ticket: Ticket(2),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&set_out),
        Answer::PinSet {
            outcome: Ok(()),
            ticket: Ticket(2),
        }
    );

    // Resolve succeeds and binds (ticket=3, epoch=EPOCH, gen=0).
    let res_out = backend.request(
        Request::ResolveSweep {
            epoch: EPOCH,
            target: target.clone(),
            ticket: Ticket(3),
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&res_out),
        Answer::SweepResolved {
            outcome: Ok(_),
            ticket: Ticket(3),
        }
    ));

    // Wrong resolve_ticket is rejected as Stale without persisting.
    let stale_ticket = backend.request(
        Request::SaveSweep {
            epoch: EPOCH,
            resolve_ticket: Ticket(99),
            ticket: Ticket(4),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&stale_ticket),
        Answer::SweepChanged {
            outcome: Err(NoSweep::Stale),
            ticket: Ticket(4),
        }
    );
    assert!(state.read(SWEEP_KEY).unwrap().is_none());

    // Re-resolve and save cleanly -> persists & emits SweepConfigured(true).
    let res_out = backend.request(
        Request::ResolveSweep {
            epoch: EPOCH,
            target: target.clone(),
            ticket: Ticket(5),
        },
        CLOCK,
    );
    assert!(matches!(
        answer(&res_out),
        Answer::SweepResolved {
            outcome: Ok(_),
            ticket: Ticket(5),
        }
    ));
    let save_out = backend.request(
        Request::SaveSweep {
            epoch: EPOCH,
            resolve_ticket: Ticket(5),
            ticket: Ticket(6),
        },
        CLOCK,
    );
    assert!(
        save_out
            .iter()
            .any(|o| matches!(o, Output::SweepConfigured(true)))
    );
    assert!(matches!(
        answer(&save_out),
        Answer::SweepChanged {
            outcome: Ok(tender_fw_ui::SweepChanged {
                config: tender_fw_ui::SweepConfig::Active { .. },
                ..
            }),
            ticket: Ticket(6),
        }
    ));

    // SweepNow succeeds while Active.
    let now_out = backend.request(
        Request::SweepNow {
            epoch: EPOCH,
            ticket: Ticket(7),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&now_out),
        Answer::SweepTriggered {
            outcome: Ok(()),
            ticket: Ticket(7),
        }
    );

    // Switching to Personal mode pauses auto-sweep and refuses ResolveSweep.
    let mode_out = backend.request(
        Request::SetMode {
            epoch: EPOCH,
            mode: DeviceMode::Personal,
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&mode_out),
        Answer::Saved(Ok(Preference::Mode(DeviceMode::Personal)))
    );
    assert!(
        !SweepRecord::decode(&state.read(SWEEP_KEY).unwrap().unwrap())
            .unwrap()
            .enabled
    );
    let personal_res = backend.request(
        Request::ResolveSweep {
            epoch: EPOCH,
            target,
            ticket: Ticket(8),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&personal_res),
        Answer::SweepResolved {
            outcome: Err(NoSweep::NotMerchant),
            ticket: Ticket(8),
        }
    );

    // RemoveSweep works from Personal mode and emits SweepConfigured(false).
    let rm_out = backend.request(
        Request::RemoveSweep {
            epoch: EPOCH,
            ticket: Ticket(9),
        },
        CLOCK,
    );
    assert!(
        rm_out
            .iter()
            .any(|o| matches!(o, Output::SweepConfigured(false)))
    );
    assert!(state.read(SWEEP_KEY).unwrap().is_none());
}

fn onboard_fused_till(state: &Arc<StateDir>, pin: &Pin) -> Options {
    state
        .write(WIFI_KEY, &Vec::from(&Wifi::joined(None, credentials())))
        .unwrap();
    let fused_opts = Options {
        fused: true,
        ..options()
    };
    let (mut backend, out) = Backend::boot(Arc::clone(state), fused_opts, None, CLOCK);
    assert!(out.iter().any(|o| matches!(o, Output::PinMandatory(true))));
    assert_eq!(status(&out), PinStatus::Unset);
    let out = backend.request(Request::ChooseMode(DeviceMode::Merchant), CLOCK);
    assert!(matches!(
        report(&out),
        Report::Onboarding(OnboardingStep::Currency)
    ));
    let out = backend.request(Request::ChooseCurrency(Currency::Usd), CLOCK);
    assert!(matches!(
        report(&out),
        Report::Onboarding(OnboardingStep::Pin)
    ));
    assert!(backend.request(Request::SkipPin, CLOCK).is_empty());
    let out = backend.request(
        Request::SetPin {
            epoch: PinEpoch(1),
            pin: pin.clone(),
            ticket: Ticket(1),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&out),
        Answer::PinSet {
            outcome: Ok(()),
            ticket: Ticket(1),
        }
    );
    assert!(state.read(PIN_KEY).unwrap().is_none());
    assert!(state.read(PIN_MARKER_KEY).unwrap().is_none());
    assert!(matches!(
        report(&out),
        Report::Onboarding(OnboardingStep::Wallet)
    ));
    let out = backend.request(Request::CreateMerchantSeed, CLOCK);
    assert!(matches!(answer(&out), Answer::Create(Ok(_))));
    fused_opts
}

#[test]
fn fused_sim_enforces_mandatory_seed_bound_pin_end_to_end() {
    let scratch = Scratch::new();
    let state = Arc::new(scratch.open());
    let pin1 = Pin::try_from(*b"123456").unwrap();
    let fused_opts = onboard_fused_till(&state, &pin1);

    let stored_pin = StoredPin::try_from(state.read(PIN_KEY).unwrap().unwrap().as_slice()).unwrap();
    let stored_seed = Seed::try_from(state.read(SEED_KEY).unwrap().unwrap().as_slice()).unwrap();
    assert!(stored_pin.matches_seed(stored_seed.entropy.reveal()));
    assert_eq!(
        state.read(PIN_MARKER_KEY).unwrap().as_deref(),
        Some(&MARKER[..])
    );

    let (mut backend, out) = Backend::boot(Arc::clone(&state), fused_opts, None, CLOCK);
    assert!(matches!(report(&out), Report::Running(_)));
    assert!(matches!(status(&out), PinStatus::Set { .. }));
    let verify_out = backend.request(
        Request::VerifyPin {
            epoch: PinEpoch(1),
            pin: pin1,
            ticket: Ticket(2),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&verify_out),
        Answer::PinVerified {
            outcome: PinOutcome::Verified,
            ticket: Ticket(2),
        }
    );
    let rm_out = backend.request(
        Request::RemovePin {
            epoch: PinEpoch(1),
            ticket: Ticket(3),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&rm_out),
        Answer::PinRemoved {
            outcome: Err(NoPin::Mandatory),
            ticket: Ticket(3),
        }
    );

    let pin2 = Pin::try_from(*b"654321").unwrap();
    let chg_out = backend.request(
        Request::SetPin {
            epoch: PinEpoch(1),
            pin: pin2.clone(),
            ticket: Ticket(4),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&chg_out),
        Answer::PinSet {
            outcome: Ok(()),
            ticket: Ticket(4),
        }
    );
    let (mut backend, _) = Backend::boot(Arc::clone(&state), fused_opts, None, CLOCK);
    let verify2 = backend.request(
        Request::VerifyPin {
            epoch: PinEpoch(1),
            pin: pin2,
            ticket: Ticket(5),
        },
        CLOCK,
    );
    assert_eq!(
        *answer(&verify2),
        Answer::PinVerified {
            outcome: PinOutcome::Verified,
            ticket: Ticket(5),
        }
    );
}
