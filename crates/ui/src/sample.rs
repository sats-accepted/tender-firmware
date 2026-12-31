//! Spec 01, UI-only image and frame dumps: fixed models to render and show.

use core::num::NonZeroU64;
use core::time::Duration;

use tender_fw_seed::Entropy;
use tender_fw_wifi::{AccessPoint, Auth, Credentials, Scan};

use crate::activity::{
    ActivityCursor, ActivityItem, ActivityPage, ActivityScreen, ActivityStatus, ActivityTap,
    CloseState, Closing, LnSendState, SignedMsat, Txid,
};
use crate::address::Address;
use crate::amount::{Msat, Sats};
use crate::amount_entry::{Entry, LocalRate, Typed};
use crate::battery::{Battery, BatteryPercent, ChargeState};
use tender_fw_seed::words::Letter;

use crate::boundary::{
    Answer, Filled, Halt, NoActivity, NoAddress, NoCreate, NoInvoice, NoJoin, NoSave, NoScan,
    NoStore, NoUpdate, Paid, Pending, Readings, Report, Ticket,
};
use crate::button::Button;
use crate::fake::{Route, made, paid, sample_rates};
use crate::invoice::PaymentHash;
use crate::keyboard::Key;
use crate::mode::{BalanceDisplay, Currency, DeviceMode, Preferences};
use crate::model::{
    Invoicing, Kept, Model, Network, Phase, Receive, Restart, Screen, Step, Synced, Time,
};
use crate::onboarding::OnboardingStep;
use crate::onchain::{
    Onchain, OnchainAmount, OnchainDuplicate, OnchainFeeChoice, OnchainOrder, OnchainStage,
    ParsedOnchain,
};
use crate::pay::{
    CONFIRM_GUARD, CameraError, CameraFail, FeeEstimate, NoParse, NoSend, ParsedInvoice, PayScreen,
    SendFailReason, SendFee, default_routing_fee,
};
use crate::pin::{NoPin, PinOutcome, PinSession, PinStatus};
use crate::rate::FiatQuote;
use crate::seed::Seed;
use crate::settings::{Choosing, Pick, Updating};
use crate::setup::{Found, Networks, Setup, View};
use crate::spinner::Spinner;
use crate::target::Target;
use crate::time_zone::TzOffset;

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
#[must_use]
pub fn samples() -> Vec<Sample> {
    let model = |phase| Model {
        backup_needed: false,
        battery: None,
        network: Some(NETWORK),
        phase,
        preferences: Preferences::default(),
        rates: std::sync::Arc::default(),
        tickets: Ticket::default(),
        time_zone: TzOffset::default(),
        session: Box::new(PinSession::unset()),
    };
    let running_on = |readings: Readings, screen| {
        model(Phase::Running {
            age: Synced::at(readings.synced, NOW),
            readings,
            screen,
        })
    };
    let status = |readings| running_on(readings, Screen::Status(Kept::Nothing));
    let receive = |receive| {
        running_on(
            running(),
            Screen::Receive {
                receive,
                amount: None,
            },
        )
    };
    let amount = |amount: Option<Typed>| {
        running_on(
            running(),
            Screen::Amount {
                entry: Entry::Sats(amount),
                local: LocalRate::Unwanted,
                kept: Kept::Nothing,
            },
        )
    };
    let setup = |networks| {
        model(Phase::Setup(Setup {
            back: false,
            networks,
            view: View::Networks,
        }))
    };
    let entered = |text: &str, keys: &[Key]| model(Phase::Setup(entered(text, keys)));
    let joined = || {
        let (setup, _) = self::entered("correct horse", &[]).tapped(Button::Join.into(), NOW);
        setup
    };
    let found = || Found::from(access_points());

    let activity = |activity| {
        running_on(
            running(),
            Screen::Activity {
                activity: Box::new(activity),
                kept: Kept::Nothing,
            },
        )
    };

    let update = |update| {
        running_on(
            running(),
            Screen::Update {
                update,
                kept: Kept::Nothing,
            },
        )
    };

    // Push directly into `Vec` (not `vec![...]`) so the array is never built on the stack.
    let mut list = Vec::with_capacity(120);
    let mut push = |name, model| list.push(Sample { name, model });
    push(
        "status-starting",
        model(Phase::Starting {
            spinner: Spinner::default(),
            step: Step::Wifi,
        }),
    );
    push("status-running", status(running()));
    push(
        "status-held",
        status(Readings {
            held: crate::amount::PositiveSats::new(Sats(12_000)),
            uncounted: true,
            ..running()
        }),
    );
    push(
        "status-never-synced",
        status(Readings {
            held: None,
            offline: false,
            peers: 0,
            pending: Pending {
                closing: None,
                incoming: None,
                sending: None,
            },
            spendable: Sats(0),
            synced: None,
            uncounted: false,
        }),
    );
    // The whole supply, as the widest balance and pending amounts, with every line under them.
    push(
        "status-supply",
        status(Readings {
            held: crate::amount::PositiveSats::new(Sats(2_100_000_000_000_000)),
            offline: false,
            peers: 12,
            pending: Pending {
                closing: Some(Sats(2_100_000_000_000_000)),
                incoming: Some(Sats(2_100_000_000_000_000)),
                sending: Some(Sats(2_100_000_000_000_000)),
            },
            spendable: Sats(2_100_000_000_000_000),
            synced: Some(ago(1_440)),
            uncounted: true,
        }),
    );
    for (name, charge, percent) in [
        ("status-battery-charging", ChargeState::Charging, Some(64)),
        (
            "status-battery-discharging",
            ChargeState::Discharging,
            Some(78),
        ),
        ("status-battery-low", ChargeState::Discharging, Some(8)),
        ("status-battery-unknown-pct", ChargeState::Charging, None),
    ] {
        let mut model = status(running());
        model.set_battery(Some(Battery {
            charge,
            percent: percent.and_then(|percent| BatteryPercent::try_from(percent).ok()),
        }));
        push(name, model);
    }
    let till_status = |readings, balance| {
        let mut till = status(readings);
        till.set_preferences(Preferences {
            balance,
            currency: Currency::Sats,
            mode: DeviceMode::Merchant,
        });
        till
    };
    let unlinked = |offline| Readings {
        offline,
        peers: 0,
        ..running()
    };
    push(
        "status-merchant-ready",
        till_status(running(), BalanceDisplay::Shown),
    );
    push(
        "status-merchant-connecting",
        till_status(unlinked(false), BalanceDisplay::Shown),
    );
    push(
        "status-merchant-offline",
        till_status(unlinked(true), BalanceDisplay::Shown),
    );
    push(
        "status-merchant-hidden",
        till_status(
            Readings {
                held: crate::amount::PositiveSats::new(Sats(12_000)),
                uncounted: true,
                ..running()
            },
            BalanceDisplay::Hidden,
        ),
    );
    push(
        "status-running-locked",
        tapped_on_status(
            PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            &[],
        ),
    );
    push("status-halted", halted());
    push("receive", receive(address().into()));
    push(
        "receive-failed",
        receive(Receive::Failed {
            error: NoAddress::Node {
                reason: "Failed to conduct wallet operation.".into(),
            },
        }),
    );
    push(
        "receive-asking",
        receive(Receive::Asking {
            since: NOW,
            spinner: Spinner::at(NOW),
        }),
    );
    push("receive-unanswered", receive(Receive::Unanswered));
    push(
        "settings",
        running_on(running(), Screen::Settings(Kept::Nothing)),
    );
    push("more", running_on(running(), Screen::More(Kept::Nothing)));
    let shop = |mut model: Model| {
        model.set_preferences(Preferences {
            balance: BalanceDisplay::Shown,
            currency: Currency::Sats,
            mode: DeviceMode::Merchant,
        });
        model
    };
    push(
        "more-merchant",
        shop(running_on(running(), Screen::More(Kept::Nothing))),
    );
    let owed = |screen| Model {
        backup_needed: true,
        ..running_on(running(), screen)
    };
    push(
        "settings-backup-needed",
        owed(Screen::Settings(Kept::Nothing)),
    );
    push("more-backup-needed", owed(Screen::More(Kept::Nothing)));
    push(
        "more-merchant-backup-needed",
        shop(owed(Screen::More(Kept::Nothing))),
    );
    let choose = |choosing| {
        running_on(
            running(),
            Screen::Choosing {
                choosing,
                kept: Kept::Nothing,
            },
        )
    };
    push("mode", choose(Choosing::Picking(Pick::Mode)));
    push("currency", choose(Choosing::Picking(Pick::Currency)));
    push(
        "currency-not-saved",
        choose(Choosing::Failed {
            error: NoSave::Write {
                reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
            },
        }),
    );
    let zone = |offset| {
        running_on(
            running(),
            Screen::TimeZone {
                offset,
                now: NOW,
                kept: Kept::Nothing,
            },
        )
    };
    push("time-zone", zone(TzOffset::UTC));
    push("time-zone-east-most", zone(TzOffset::MAX));
    let asked = || ActivityScreen::opened(NOW, Ticket(1)).0;
    let listed = |items, next: Option<ActivityCursor>| {
        ActivityPage::new(items, next).map_or(ActivityScreen::Unanswered, |page| {
            asked().answered(Ok(page), Ticket(1), NOW)
        })
    };
    let full = || listed(activity_items(), ActivityCursor::new(vec![1]).ok());
    let after = |screen: ActivityScreen, target: Target| match screen.tapped(target, NOW, Ticket(2))
    {
        ActivityTap::Left => ActivityScreen::Unanswered,
        ActivityTap::Stay(screen, _) => screen,
    };
    push("activity-asking", activity(asked()));
    push("activity-list", activity(full()));
    push(
        "activity-list-utc",
        activity(after(full(), Target::TimeFormat)),
    );
    // UTC+5:30, among the longest labels.
    let local = TzOffset::new(330).unwrap_or_default();
    let localised = |mut model: Model| {
        model.set_time_zone(local);
        model
    };
    push("activity-list-local-age", localised(activity(full())));
    push(
        "activity-list-local",
        localised(activity(after(full(), Target::TimeFormat))),
    );
    push(
        "activity-detail-local",
        localised(activity(after(full(), Target::ActivityRow(1)))),
    );
    push(
        "activity-list-next",
        activity(after(full(), Button::Next.into())),
    );
    push(
        "activity-list-short",
        activity(listed(activity_items().into_iter().take(3).collect(), None)),
    );
    push("activity-empty", activity(ActivityScreen::Empty));
    push(
        "activity-failed",
        activity(ActivityScreen::Failed {
            error: NoActivity::Kv,
        }),
    );
    push("activity-unanswered", activity(ActivityScreen::Unanswered));
    push(
        "activity-detail-send-failed",
        activity(after(full(), Target::ActivityRow(1))),
    );
    push(
        "activity-detail-close",
        activity(after(full(), Target::ActivityRow(3))),
    );
    push("update-restarting", update(Updating::asked(NOW)));
    push(
        "update-not-done",
        update(Updating::Failed { error: erase() }),
    );
    push("update-unanswered", update(Updating::Unanswered));
    push("amount-empty", amount(None));
    push("amount-typed", amount(Typed::try_from(Sats(20_000)).ok()));
    push(
        "amount-full",
        amount(Typed::try_from(Sats(999_999_999)).ok()),
    );
    // A till's amount screen, opened and typed on at `opened` with rates quoted at `quoted`, and
    // shown at [`NOW`].
    let till = |currency, quoted: Option<Time>, opened: Time, digits: &str| {
        let mut till = status(running());
        till.set_preferences(Preferences {
            balance: BalanceDisplay::Shown,
            currency,
            mode: DeviceMode::Merchant,
        });
        if let Some(quoted) = quoted {
            till.set_rates(sample_rates(quoted));
        }
        let open = till.tapped(Button::Receive, opened).0;
        digits
            .chars()
            .fold(open, |till, digit| {
                till.tapped(Target::Key(Key::Char(digit)), opened).0
            })
            .ticked(NOW)
    };
    let before = |minutes| Time(NOW.0.saturating_sub(Duration::from_mins(minutes)));
    push("amount-fiat", till(Currency::Usd, Some(NOW), NOW, "450"));
    push(
        "amount-fiat-stale",
        till(Currency::Usd, Some(before(24)), NOW, "450"),
    );
    push(
        "amount-fiat-expired",
        till(Currency::Usd, Some(before(61)), before(61), "450"),
    );
    push(
        "amount-fiat-unavailable",
        till(Currency::Usd, None, NOW, ""),
    );
    push(
        "amount-fiat-krw",
        till(Currency::Krw, Some(NOW), NOW, "5000"),
    );
    push(
        "receive-address-amount",
        running_on(
            running(),
            Screen::Receive {
                receive: address().into(),
                amount: Typed::try_from(Sats(20_000)).ok(),
            },
        ),
    );
    let invoice = |invoicing| {
        running_on(
            running(),
            Screen::Invoice {
                invoicing,
                kept: Kept::Nothing,
            },
        )
    };
    push(
        "invoice-asking",
        invoice(Invoicing::Asking {
            ticket: Ticket::default(),
            since: NOW,
            spinner: Spinner::at(NOW),
            fiat: None,
        }),
    );
    let shown = |sats, route, fiat| {
        Typed::try_from(Sats(sats))
            .map_err(|_| NoInvoice::TooMany)
            .and_then(|amount| made(amount, route, NOW))
            .map_or_else(
                |error| Invoicing::Failed { error },
                |invoice| Invoicing::Shown {
                    ticket: Ticket::default(),
                    invoice,
                    fiat,
                },
            )
    };
    let jit = invoice(shown(20_000, Route::Jit, None));
    push("invoice-jit", jit.clone());
    push("invoice-why", jit.tapped(Target::Fee, NOW).0);
    // A 2,500 sat fee, the dev LSP's largest.
    push(
        "invoice-jit-large-fee",
        invoice(shown(250_000, Route::Jit, None)),
    );
    push(
        "invoice-channel",
        invoice(shown(20_000, Route::Channel, None)),
    );
    let asked = |currency, minor, sats| {
        Typed::try_from(Sats(sats)).ok().map(|sats| FiatQuote {
            currency,
            minor,
            sats,
        })
    };
    push(
        "invoice-fiat",
        shop(invoice(shown(
            9_327,
            Route::Jit,
            asked(Currency::Usd, 450, 9_327),
        ))),
    );
    push(
        "invoice-fiat-long",
        shop(invoice(shown(
            7_407_407,
            Route::Jit,
            asked(Currency::Krw, 5_000_000, 7_407_407),
        ))),
    );
    push(
        "invoice-failed",
        invoice(Invoicing::Failed {
            error: NoInvoice::Node {
                reason: "buying inbound liquidity for 20000000 msat from the LSP: the LSP is \
                         unreachable"
                    .into(),
            },
        }),
    );
    push(
        "invoice-deposit-joining",
        invoice(Invoicing::Failed {
            error: NoInvoice::DepositJoining,
        }),
    );
    push(
        "invoice-too-many",
        invoice(Invoicing::Failed {
            error: NoInvoice::TooMany,
        }),
    );
    let received = |route| {
        Typed::try_from(Sats(20_000)).map_or(Invoicing::Unanswered, |amount| Invoicing::Received {
            paid: paid(amount, route),
            fiat: None,
        })
    };
    push("invoice-received", invoice(received(Route::Jit)));
    push(
        "invoice-received-under-1-sat",
        invoice(Invoicing::Received {
            paid: Paid::new(Msat(49_500), Msat(500)),
            fiat: None,
        }),
    );
    push(
        "invoice-fiat-paid",
        invoice(Invoicing::Received {
            paid: Paid::new(Msat(9_327_000), Msat(0)),
            fiat: asked(Currency::Usd, 450, 9_327),
        }),
    );
    push(
        "invoice-received-channel",
        invoice(received(Route::Channel)),
    );
    push(
        "invoice-lapsed",
        invoice(Invoicing::Lapsed {
            ticket: Ticket::default(),
            payment_hash: PaymentHash([0x5a; 32]),
            fiat: None,
        }),
    );
    push("invoice-expired", invoice(Invoicing::Expired));
    push(
        "invoice-unwatched",
        invoice(Invoicing::Unwatched {
            reason: "reading the invoice's record in the node's KV store: the request timed out"
                .into(),
        }),
    );
    let pay = |pay| {
        running_on(
            running(),
            Screen::Pay {
                pay,
                kept: Kept::Nothing,
            },
        )
    };
    let sample_invoice = |amount| {
        Box::new(ParsedInvoice::new(
            amount,
            Some("Coffee at corner cafe"),
            Time(NOW.0 + Duration::from_hours(1)),
        ))
    };
    let fixed_amount = Msat(500_500);
    let fixed_fee = default_routing_fee(fixed_amount);
    let guarded_done = Time(NOW.0.saturating_sub(CONFIRM_GUARD));
    push("pay-camera", pay(PayScreen::Camera { started: NOW }));
    push(
        "pay-parsing",
        pay(PayScreen::Parsing {
            asked: NOW,
            spinner: Spinner::at(NOW),
            ticket: Ticket(1),
        }),
    );
    push(
        "pay-amount-empty",
        pay(PayScreen::SendAmount {
            amount: None,
            invoice: sample_invoice(None),
            parse_ticket: Ticket(1),
        }),
    );
    push(
        "pay-amount-typed",
        pay(PayScreen::SendAmount {
            amount: Typed::try_from(Sats(300)).ok(),
            invoice: sample_invoice(None),
            parse_ticket: Ticket(1),
        }),
    );
    push(
        "pay-confirm",
        pay(PayScreen::Confirm {
            amount: fixed_amount,
            entered: None,
            entered_at: guarded_done,
            expired: false,
            fee_estimate: FeeEstimate::from(Msat(1_000)),
            fee_ticket: Ticket(2),
            invoice: sample_invoice(Some(fixed_amount)),
            max_fee: fixed_fee,
            parse_ticket: Ticket(1),
            ready: true,
        }),
    );
    push(
        "pay-confirm-guarded",
        pay(PayScreen::Confirm {
            amount: fixed_amount,
            entered: None,
            entered_at: NOW,
            expired: false,
            fee_estimate: FeeEstimate::Checking,
            fee_ticket: Ticket(2),
            invoice: sample_invoice(Some(fixed_amount)),
            max_fee: fixed_fee,
            parse_ticket: Ticket(1),
            ready: false,
        }),
    );
    push(
        "pay-confirm-expired",
        pay(PayScreen::Confirm {
            amount: fixed_amount,
            entered: None,
            entered_at: guarded_done,
            expired: true,
            fee_estimate: FeeEstimate::Unavailable,
            fee_ticket: Ticket(2),
            invoice: Box::new(ParsedInvoice::new(
                Some(fixed_amount),
                Some("Coffee at corner cafe"),
                NOW,
            )),
            max_fee: fixed_fee,
            parse_ticket: Ticket(1),
            ready: true,
        }),
    );
    push(
        "pay-sending",
        pay(PayScreen::Sending {
            amount: fixed_amount,
            entered: None,
            entered_at: NOW,
            max_fee: fixed_fee,
            parse_ticket: Ticket(1),
            ready: false,
            spinner: Spinner::at(NOW),
            ticket: Ticket(2),
        }),
    );
    push(
        "pay-sent",
        pay(PayScreen::Sent {
            amount: Msat(500_000),
            fee: SendFee::from(Some(Msat(2_000))),
        }),
    );
    push(
        "pay-sent-zero-fee",
        pay(PayScreen::Sent {
            amount: Msat(500_000),
            fee: SendFee::from(Some(Msat(0))),
        }),
    );
    push(
        "pay-sent-under-1-sat",
        pay(PayScreen::Sent {
            amount: Msat(500_000),
            fee: SendFee::from(Some(Msat(400))),
        }),
    );
    push(
        "pay-failed-retryable",
        pay(PayScreen::SendFailed {
            amount: fixed_amount,
            entered: None,
            entered_at: guarded_done,
            failure: NoSend::Failed {
                reason: Some(SendFailReason::RouteNotFound),
            },
            max_fee: fixed_fee,
            parse_ticket: Ticket(1),
            ready: true,
            ticket: Ticket(2),
        }),
    );
    push(
        "pay-failed-terminal",
        pay(PayScreen::SendFailed {
            amount: fixed_amount,
            entered: None,
            entered_at: guarded_done,
            failure: NoSend::AlreadyPaid,
            max_fee: fixed_fee,
            parse_ticket: Ticket(1),
            ready: true,
            ticket: Ticket(2),
        }),
    );
    let onchain = |stage| {
        pay(PayScreen::Onchain(Box::new(Onchain {
            payee: onchain_payee(),
            parse_ticket: Ticket(1),
            stage,
        })))
    };
    let failed = |failure| {
        onchain(OnchainStage::Failed {
            entered_at: guarded_done,
            failure,
            order: OnchainOrder {
                amount: OnchainAmount::All,
                duplicate: OnchainDuplicate::Refuse,
                fee_rate: OnchainFeeChoice::Default,
            },
            ready: true,
        })
    };
    push(
        "pay-onchain-amount",
        onchain(OnchainStage::Amount {
            typed: Typed::try_from(Sats(50_000)).ok(),
        }),
    );
    push(
        "pay-onchain-confirm",
        onchain(OnchainStage::Confirm {
            amount: OnchainAmount::All,
            entered_at: guarded_done,
            ready: true,
        }),
    );
    push(
        "pay-onchain-rate-over-limit",
        failed(NoSend::RateOverLimit {
            estimate_sat_per_vb: NonZeroU64::MIN.saturating_add(39),
            limit_sat_per_vb: NonZeroU64::MIN.saturating_add(24),
        }),
    );
    push("pay-onchain-duplicate", failed(NoSend::DuplicateInFlight));
    push(
        "pay-onchain-sent",
        onchain(OnchainStage::Sent {
            amount: Some(Sats(50_000)),
            fee: SendFee::from(Some(Msat(300_000))),
            txid: Txid([0x7e; 32]),
        }),
    );
    push(
        "pay-camera-failed",
        pay(PayScreen::CameraFailed {
            reason: CameraFail::Hardware(CameraError::SensorMissing),
        }),
    );
    push(
        "pay-parse-failed",
        pay(PayScreen::CameraFailed {
            reason: CameraFail::Refused(NoParse::UnsupportedBolt12),
        }),
    );
    push("setup-networks", setup(Networks::Found(found())));
    push(
        "setup-networks-more",
        setup(Networks::Found(found().next())),
    );
    push(
        "setup-scanning",
        setup(Networks::Asking {
            since: NOW,
            spinner: Spinner::at(NOW),
        }),
    );
    push(
        "setup-no-networks",
        setup(Networks::Found(Found::default())),
    );
    push("setup-scan-failed", setup(scan_failed()));
    push("setup-unanswered", setup(Networks::Unanswered));
    push("setup-camera", model(Phase::Setup(camera())));
    push("setup-camera-failed", model(Phase::Setup(camera_failed())));
    push("setup-name", model(Phase::Setup(named_hidden("Hidden"))));
    push("setup-password", entered("correct horse", &[]));
    push("setup-password-short", entered("seven77", &[Key::Shift]));
    push(
        "setup-password-shown",
        entered("correct horse", &[Key::Show, Key::Layer]),
    );
    push(
        "setup-password-key",
        entered(
            &"0123456789abcdef".repeat(4),
            &[Key::Show, Key::Layer, Key::Shift],
        ),
    );
    push("setup-join-failed", model(Phase::Setup(join_failed())));
    push("setup-restarting", model(Phase::Setup(joined())));
    push(
        "setup-not-stored",
        model(Phase::Setup(joined().refused(
            NoJoin::Store {
                reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
            },
            NOW,
        ))),
    );
    push("setup-by-hand", by_hand());
    push(
        "status-halted-restarting",
        halted().tapped(Button::Wifi, NOW).0,
    );
    push(
        "status-halted-updating",
        halted().tapped(Button::Update, NOW).0,
    );
    push(
        "status-halted-not-updated",
        halted()
            .tapped(Button::Update, NOW)
            .0
            .answered(Answer::Update(erase()), NOW)
            .0,
    );
    push(
        "pin-enter",
        digits(pin_set(Duration::ZERO, &[Button::Send]), "123"),
    );
    push(
        "pin-locked",
        pin_set(Duration::from_secs(90), &[Button::Send]),
    );
    push("pin-manage", managing());
    push(
        "pin-set",
        digits(
            tapped_on_status(PinStatus::Unset, &[Button::Settings, Button::Pin]),
            "12",
        ),
    );
    push(
        "pin-remove-confirm",
        managing()
            .tapped(Button::RemovePin, NOW)
            .0
            .ticked(Time(NOW.0 + CONFIRM_GUARD)),
    );
    push("more-backup-set-pin", more_owed(PinStatus::Unset));
    push("more-backup-words", running_words());
    push("welcome", model(Phase::Welcome(None)));
    push(
        "welcome-not-saved",
        model(Phase::Welcome(Some(NoSave::Write {
            reason: "writing 1 to NVS key \"tender\"/\"mode\": ESP_ERR_NVS_NOT_ENOUGH_SPACE"
                .to_owned(),
        }))),
    );
    push("onboarding-currency", onboarding(OnboardingStep::Currency));
    push(
        "onboarding-currency-not-saved",
        onboarding(OnboardingStep::Currency)
            .answered(
                Answer::Saved(Err(NoSave::Write {
                    reason: "writing 1 to NVS key \"tender\"/\"currency\": \
                             ESP_ERR_NVS_NOT_ENOUGH_SPACE"
                        .to_owned(),
                })),
                NOW,
            )
            .0,
    );
    push("onboarding-pin-prompt", onboarding(OnboardingStep::Pin));
    push("onboarding-pin-set", digits(setting_pin(), "12"));
    push(
        "onboarding-pin-mismatch",
        digits(setting_pin(), "123456654321"),
    );
    push(
        "onboarding-pin-storing",
        digits(setting_pin(), "123456123456"),
    );
    push(
        "onboarding-pin-failed",
        digits(setting_pin(), "123456123456")
            .answered(
                Answer::PinSet {
                    outcome: Err(NoPin::Write {
                        reason: "writing NVS key \"tender\"/\"pin\": ESP_ERR_NVS_NOT_ENOUGH_SPACE"
                            .to_owned(),
                    }),
                    ticket: Ticket::default(),
                },
                NOW,
            )
            .0,
    );
    push(
        "setup-onboarding",
        model(Phase::Setup(Setup {
            back: true,
            ..Setup::scanned(Ok(access_points()))
        })),
    );
    let wallet = || onboarding(OnboardingStep::Wallet);
    let creating = || wallet().tapped(Button::CreateWallet, NOW).0;
    let ready = || {
        creating()
            .answered(Answer::Create(Ok(Entropy::Twelve([0; 16]))), NOW)
            .0
    };
    push("onboarding-wallet", wallet());
    push(
        "onboarding-wallet-not-created",
        creating()
            .answered(
                Answer::Create(Err(NoCreate::Write {
                    reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
                })),
                NOW,
            )
            .0,
    );
    push("onboarding-creating", creating());
    push("onboarding-wallet-ready", ready());
    push(
        "onboarding-backup",
        ready().tapped(Button::BackUpNow, NOW).0,
    );
    push(
        "onboarding-restore-count",
        wallet().tapped(Button::RestoreWallet, NOW).0,
    );
    push(
        "onboarding-starting",
        ready().tapped(Button::BackUpLater, NOW).0,
    );
    push(
        "onboarding-not-started",
        ready()
            .tapped(Button::BackUpLater, NOW)
            .0
            .answered(
                Answer::Acknowledge(NoStore::Count {
                    reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
                }),
                NOW,
            )
            .0,
    );
    push("seed-backup-locked", locked_backup());
    push("seed-start", restoring(&[], &[]));
    push("seed-create-count", restoring(&[Button::Create], &[]));
    push(
        "seed-creating",
        restoring(&[Button::Create, Button::TwelveWords], &[]),
    );
    push(
        "seed-create-refused",
        restoring(&[Button::Create, Button::TwelveWords], &[])
            .answered(
                Answer::Create(Err(NoCreate::Off {
                    reason: "the RNG's SAR ADC entropy source is off: Sar1Digital reads 0, Timer \
                         reads 0"
                        .to_owned(),
                })),
                NOW,
            )
            .0,
    );
    push("seed-count", restoring(&[Button::Restore], &[]));
    push("seed-word", restoring(&TWELVE, &[letters("ab")]));
    push("seed-word-offered", restoring(&TWELVE, &[letters("abs")]));
    push("seed-word-one", restoring(&TWELVE, &[letters("zoo")]));
    push("seed-word-typed", restoring(&TWELVE, &[letters("can")]));
    push(
        "seed-word-last",
        restoring(&TWELVE, &[words(&ZEROS_12[..11]), letters("a")]),
    );
    push("seed-review", restoring(&TWELVE, &[words(&ZEROS_12)]));
    push(
        "seed-review-wrong",
        restoring(
            &TWELVE,
            &[words(&ZEROS_12), vec![Target::Word(3)], words(&["ability"])],
        ),
    );
    push(
        "seed-review-more",
        restoring(
            &[Button::Restore, Button::TwentyFourWords],
            &[words(&ZEROS_24), vec![Button::More.into()]],
        ),
    );
    push(
        "seed-restarting",
        restoring(&TWELVE, &[words(&ZEROS_12), vec![Button::Import.into()]]),
    );
    push(
        "seed-not-stored",
        restoring(&TWELVE, &[words(&ZEROS_12), vec![Button::Import.into()]])
            .answered(
                Answer::Import(NoStore::Write {
                    reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
                }),
                NOW,
            )
            .0,
    );
    push("seed-backup", backup(Entropy::Twelve([0; 16])));
    push(
        "seed-backup-more",
        backup(Entropy::TwentyFour([0; 32]))
            .tapped(Button::More, NOW)
            .0,
    );
    push(
        "seed-halted",
        model(Phase::Halted {
            error: "reading the seed: the seed in NVS key \"tender\"/\"seed0\" does not \
                    parse: the stored seed is format version 2, 18 bytes, not version 1"
                .to_owned(),
            on: Halt::Seed,
            restart: Restart::Idle,
        }),
    );
    push(
        "halted-config",
        Model {
            network: None,
            ..model(Phase::Halted {
                error: "reading the config partition: no configuration flashed".to_owned(),
                on: Halt::Config,
                restart: Restart::Idle,
            })
        },
    );
    push("halted-lease-held", lease_held());
    push(
        "halted-takeover-confirm",
        lease_held()
            .tapped(Button::ForceTakeover, NOW)
            .0
            .ticked(Time(NOW.0 + CONFIRM_GUARD)),
    );
    push("halted-store-not-found", store_not_found());
    push(
        "halted-start-fresh-confirm",
        store_not_found()
            .tapped(Button::StartFreshStore, NOW)
            .0
            .ticked(Time(NOW.0 + CONFIRM_GUARD)),
    );
    list
}

/// Onboarding's screen for `step`, on a board with no PIN.
fn onboarding(step: OnboardingStep) -> Model {
    let mut model = Model::new(Some(NETWORK), Report::Onboarding(step), NOW);
    model.pin_status(PinStatus::Unset, Duration::ZERO);
    model
}

/// The PIN prompt before the words of a backup owed, on a board with one set.
fn locked_backup() -> Model {
    let mut model = Model::new(Some(NETWORK), Report::SeedLocked, NOW);
    model.pin_status(
        PinStatus::Set {
            locked_for: Duration::ZERO,
        },
        Duration::ZERO,
    );
    model
}

/// Onboarding's new PIN, after Set PIN.
fn setting_pin() -> Model {
    onboarding(OnboardingStep::Pin)
        .tapped(Button::SetPin, NOW)
        .0
}

/// The status sample with the gate at `status`, after taps on `buttons`.
fn tapped_on_status(status: PinStatus, buttons: &[Button]) -> Model {
    let mut start = Model {
        backup_needed: false,
        battery: None,
        preferences: Preferences::default(),
        rates: std::sync::Arc::default(),
        tickets: Ticket::default(),
        time_zone: TzOffset::default(),
        session: Box::default(),
        network: Some(NETWORK),
        phase: Phase::Running {
            age: Synced::at(running().synced, NOW),
            readings: running(),
            screen: Screen::Status(Kept::Nothing),
        },
    };
    start.pin_status(status, Duration::ZERO);
    buttons
        .iter()
        .fold(start, |model, &button| model.tapped(button, NOW).0)
}

/// [`tapped_on_status`] with a PIN set and locked out for `locked_for`.
fn pin_set(locked_for: Duration, buttons: &[Button]) -> Model {
    tapped_on_status(PinStatus::Set { locked_for }, buttons)
}

/// `model` after taps typing `digits`.
fn digits(model: Model, digits: &str) -> Model {
    digits.chars().fold(model, |model, digit| {
        model.tapped(Target::Key(Key::Char(digit)), NOW).0
    })
}

/// The manage screen, once the PIN was entered.
fn managing() -> Model {
    let asked = pin_set(Duration::ZERO, &[Button::Settings, Button::Pin]);
    let checking = digits(asked, "123456");
    let ticket = Ticket::default();
    let outcome = PinOutcome::Verified;
    checking
        .answered(Answer::PinVerified { outcome, ticket }, NOW)
        .0
}

/// Back up seed tapped on the menu's second page, the gate at `status`.
fn more_owed(status: PinStatus) -> Model {
    let mut model = tapped_on_status(status, &[Button::Settings, Button::More]);
    model.set_backup_needed(true);
    model.tapped(Button::BackUpSeed, NOW).0
}

/// The words of a published test vector (spec 03, Secrets), once the PIN was entered.
fn running_words() -> Model {
    let locked_for = Duration::ZERO;
    let checking = digits(more_owed(PinStatus::Set { locked_for }), "123456");
    let ticket = Ticket::default();
    let outcome = PinOutcome::Verified;
    checking
        .answered(Answer::PinVerified { outcome, ticket }, NOW)
        .0
        .answered(Answer::SeedForBackup(Ok(Entropy::Twelve([0; 16]))), NOW)
        .0
}

/// A send to the receive sample's address.
fn onchain_payee() -> ParsedOnchain {
    ParsedOnchain {
        address: "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg".to_owned(),
        asked: None,
    }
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
        Some(NETWORK),
        Report::Seed {
            backup: Some(entropy),
        },
        NOW,
    )
}

/// The seed screens as the boot opens them, after taps on `buttons` and then `then`.
fn restoring(buttons: &[Button], then: &[Vec<Target>]) -> Model {
    let start = Model {
        backup_needed: false,
        battery: None,
        preferences: Preferences::default(),
        rates: std::sync::Arc::default(),
        tickets: Ticket::default(),
        time_zone: TzOffset::default(),
        session: Box::new(PinSession::unset()),
        network: Some(NETWORK),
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
    halted_on(Halt::Other, "KVStoreSetupFailed")
}

/// [`halted`] on a store whose lease another node holds.
fn lease_held() -> Model {
    let on = Halt::lease_refused(Some(7));
    halted_on(on, "the store's lease is held at epoch 7")
}

/// [`halted`] on a server that holds no store for the wallet.
fn store_not_found() -> Model {
    halted_on(Halt::StoreNotFound, "the server holds no store")
}

/// The halted screen on `on`, its error ending in `cause`.
fn halted_on(on: Halt, cause: &str) -> Model {
    Model {
        backup_needed: false,
        battery: None,
        preferences: Preferences::default(),
        rates: std::sync::Arc::default(),
        tickets: Ticket::default(),
        time_zone: TzOffset::default(),
        session: Box::new(PinSession::unset()),
        network: Some(NETWORK),
        phase: Phase::Halted {
            error: format!(
                "building the node with its state in VSS at http://192.0.2.1:8080: {cause}"
            ),
            on,
            restart: Restart::Idle,
        },
    }
}

/// A failed erase of `otadata`, as ESP-IDF names its error.
fn erase() -> NoUpdate {
    NoUpdate::Erase {
        reason: "ESP_ERR_FLASH_OP_FAIL".to_owned(),
    }
}

/// The running status sample after taps on Settings and Wi-Fi and the sample scan's answer.
fn by_hand() -> Model {
    let status = Model {
        backup_needed: false,
        battery: None,
        preferences: Preferences::default(),
        rates: std::sync::Arc::default(),
        tickets: Ticket::default(),
        time_zone: TzOffset::default(),
        session: Box::new(PinSession::unset()),
        network: Some(NETWORK),
        phase: Phase::Running {
            age: Synced::at(running().synced, NOW),
            readings: running(),
            screen: Screen::Status(Kept::Nothing),
        },
    };
    let (settings, _) = status.tapped(Button::Settings, NOW);
    let (asking, _) = settings.tapped(Button::Wifi, NOW);
    asking.answered(Answer::Scan(Ok(access_points())), NOW).0
}

/// Setup's camera, opened from the sample scan.
fn camera() -> Setup {
    let open = Setup::scanned(Ok(access_points()));
    open.tapped(Button::ScanQr.into(), NOW).0
}

/// Setup's camera after it read a code that is not a Wi-Fi code.
fn camera_failed() -> Setup {
    let mut setup = camera();
    setup.read_qr("https://example.com");
    setup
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

/// Entries of every kind, newest first, as the samples and the fake node list them.
pub(crate) fn activity_items() -> Vec<ActivityItem> {
    let ago = |secs| NOW.0.as_secs().saturating_sub(secs);
    vec![
        ActivityItem::LnReceive {
            at: ago(30),
            amount: Msat(20_000_000),
            fee: Msat(200_000),
            payment_hash: PaymentHash([0x5a; 32]),
        },
        ActivityItem::LnSend {
            at: ago(180),
            amount: Msat(500_500),
            fee: None,
            payment_hash: PaymentHash([0x3c; 32]),
            state: LnSendState::Failed {
                reason: Some(SendFailReason::RouteNotFound),
            },
        },
        ActivityItem::Unreadable,
        ActivityItem::ChannelClose {
            at: ago(7_200),
            claimed: SignedMsat(98_500_000),
            closing: Closing::LocalForce,
            fee: Some(Msat(0)),
            state: CloseState::Closing,
            unlock_height: Some(2_450_000),
        },
        ActivityItem::OnchainSend {
            at: ago(90_000),
            amount: Some(Msat(1_000_000_000)),
            confirmations: 6,
            fee: Some(Msat(0)),
            status: ActivityStatus::Settled,
            txid: Some(Txid([0x7e; 32])),
        },
        ActivityItem::OnchainDeposit {
            at: ago(172_800),
            amount: Msat(5_000_000_000),
            confirmations: 0,
            status: ActivityStatus::Pending,
            txid: Txid([0x1f; 32]),
        },
        ActivityItem::SpliceIn {
            at: ago(259_200),
            added: Msat(250_000_000),
            confirmations: 3,
            fee: Msat(400_000),
            status: ActivityStatus::Settled,
            txid: Some(Txid([0x2d; 32])),
        },
        ActivityItem::AnchorBump {
            at: ago(345_600),
            confirmations: 1,
            fee: Some(Msat(350_000)),
            status: ActivityStatus::Settled,
            txid: Txid([0x99; 32]),
        },
        ActivityItem::Unattributed {
            at: ago(432_000),
            delta: SignedMsat(-12_345),
        },
    ]
}

/// A running node's readings, behind the status and receive samples.
#[must_use]
pub fn running() -> Readings {
    Readings {
        held: None,
        offline: false,
        peers: 2,
        pending: Pending {
            closing: None,
            incoming: Some(Sats(9_567)),
            sending: None,
        },
        spendable: Sats(25_000),
        synced: Some(ago(3)),
        uncounted: false,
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
                screen: Screen::Receive {
                    receive: Receive::Address(_),
                    ..
                },
                ..
            }
        )));
    }
}
