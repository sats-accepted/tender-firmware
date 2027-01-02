//! Specs 01, 02, 03 and 04: arbitrary sequences of touches, reports,
//! answers and time drive the view model on the host, as the shell's loop does, behind an
//! arbitrary backer or the fake node, and the rules below hold after every step.

use core::time::Duration;

use proptest::prelude::*;
use tender_fw_seed::Entropy;
use tender_fw_wifi::{AccessPoint, Auth, Credentials, Password, Scan, Ssid};

use crate::activity::{ActivityCursor, ActivityPage, ActivityScreen};
use crate::amount_entry;
use crate::camera::PREVIEW_PIXELS;
use crate::fake::{Route, made};
use crate::invoice::{Invoice, PaymentHash};
use crate::model::{Invoicing, Restart};
use crate::onchain::{OnchainStage, ParsedOnchain};
use crate::pay::{
    CONFIRM_GUARD, CameraError, FeeEstimate, NoParse, NoSend, PARSE_TIMEOUT, ParsedDestination,
    ParsedInvoice, PayScreen, SCAN_TIMEOUT, ScanText, SendFailReason, SendFee, SentPayment,
    UnsupportedMethod,
};
use crate::pin::{
    IDLE_LOCK_TIMEOUT, NoPin, PinOutcome, PinScreen, PinStatus, SETUP_UNLOCK_WITHIN, SetStep,
    Unlocked,
};
use crate::recovery::{Behind, Recovering};
use crate::render::{Rendered, check, render};
use crate::seed::{Seed, Stored, Uncreated};
use crate::settings::{self, Choosing, Updating};
use crate::setup::{Joining, Networks, Setup, View};
use crate::target::Target;
use crate::update::Frames;
use crate::{
    Answer, BalanceDisplay, Button, ClosingHold, Currency, DeviceMode, Elsewhere, Fake, Filled,
    Frame, HEIGHT, Halt, Kept, Model, Msat, Network, NoActivity, NoAddress, NoCreate, NoInvoice,
    NoJoin, NoPayment, NoRecovery, NoSave, NoScan, NoStore, NoUpdate, Onboarding, OnboardingStep,
    Paid, Pending, PendingClosing, Phase, PinSetting, Point, Preference, Readings, Receive,
    Recovery, Report, Request, Sats, Scenario, Screen, Step, Ticket, Time, Touch, Txid, Typed,
    Unsent, WIDTH, draw, sample_address,
};

/// Spec 01: "After 15 s without an answer the screen gives up on it".
const ANSWER_WITHIN: Duration = Duration::from_secs(15);
/// Spec 01: "the board has not restarted within 130 s".
const RESTART_WITHIN: Duration = Duration::from_secs(130);
/// Spec 01: "Without an answer in 90 s the invoice screen gives up".
const INVOICE_WITHIN: Duration = Duration::from_secs(90);
/// Spec 01: "An invoice states its expiry, an hour after it is made".
const EXPIRY: Duration = Duration::from_hours(1);
/// Spec 01: "4 h past its expiry at the earliest".
const LATE_CLAIM: Duration = Duration::from_hours(4);
const BOOT: Time = Time(Duration::from_secs(1_765_000_000));

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        "[ -~]{0,40}",
        prop::collection::vec(any::<char>(), 0..300).prop_map(String::from_iter),
    ]
}

/// Anywhere on the panel and a little past it, on the bar's buttons, on the status screen's menu
/// icon and menu screen's buttons, or on the amount screen's keys, so amounts get typed.
fn point() -> impl Strategy<Value = Point> {
    let (width, height) = (WIDTH.cast_signed(), HEIGHT.cast_signed());
    let keypad: Vec<_> = amount_entry::keys()
        .map(|(_, area)| area.center())
        .collect();
    let mut settings_targets: Vec<_> = settings::menu_buttons(DeviceMode::Personal)
        .chain(settings::menu_buttons(DeviceMode::Merchant))
        .map(|(_, area)| area.center())
        .collect();
    settings_targets.push(Point::new(284, 72));
    prop_oneof![
        (-8..width + 8, -8..height + 8).prop_map(|(x, y)| Point::new(x, y)),
        (prop::sample::select(vec![57, 80, 160, 237, 263]), 430..460)
            .prop_map(|(x, y)| Point::new(x, y)),
        prop::sample::select(keypad),
        prop::sample::select(settings_targets),
        (0..width, 356..420).prop_map(|(x, y)| Point::new(x, y)),
    ]
}

fn time() -> impl Strategy<Value = Time> {
    (0..2 * BOOT.0.as_secs()).prop_map(|secs| Time(Duration::from_secs(secs)))
}

fn entropy() -> impl Strategy<Value = Entropy> {
    prop_oneof![
        any::<[u8; 16]>().prop_map(Entropy::Twelve),
        any::<[u8; 32]>().prop_map(Entropy::TwentyFour),
    ]
}

fn ssid() -> impl Strategy<Value = Ssid> {
    "[ -~]{1,32}".prop_filter_map("an SSID", |text| text.parse().ok())
}

fn scan() -> impl Strategy<Value = Scan> {
    let auth = prop::sample::select(vec![Auth::Open, Auth::Wep, Auth::Wpa2, Auth::Wpa3]);
    let point =
        (auth, any::<i8>(), ssid()).prop_map(|(auth, rssi, ssid)| AccessPoint { auth, rssi, ssid });
    prop::collection::vec(point, 0..30).prop_map(Scan::kept)
}

fn unsent() -> impl Strategy<Value = Unsent> {
    prop_oneof![Just(Unsent::Closed), Just(Unsent::Full)]
}

fn elsewhere() -> impl Strategy<Value = Elsewhere> {
    prop_oneof![
        Just(Elsewhere::Halted),
        Just(Elsewhere::Running),
        Just(Elsewhere::SeedSetup),
        Just(Elsewhere::WifiSetup),
    ]
}

fn no_scan() -> impl Strategy<Value = NoScan> {
    prop_oneof![
        text().prop_map(|reason| NoScan::Driver { reason }),
        elsewhere().prop_map(NoScan::Elsewhere),
        unsent().prop_map(NoScan::Unsent),
    ]
}

fn no_join() -> impl Strategy<Value = NoJoin> {
    prop_oneof![
        elsewhere().prop_map(NoJoin::Elsewhere),
        Just(NoJoin::Showing),
        text().prop_map(|reason| NoJoin::Store { reason }),
        unsent().prop_map(NoJoin::Unsent),
    ]
}

fn no_store() -> impl Strategy<Value = NoStore> {
    prop_oneof![
        Just(NoStore::Absent),
        text().prop_map(|reason| NoStore::Count { reason }),
        Just(NoStore::Differs),
        elsewhere().prop_map(NoStore::Elsewhere),
        text().prop_map(|reason| NoStore::Read { reason }),
        unsent().prop_map(NoStore::Unsent),
        text().prop_map(|reason| NoStore::Write { reason }),
    ]
}

fn no_create() -> impl Strategy<Value = NoCreate> {
    prop_oneof![
        elsewhere().prop_map(NoCreate::Elsewhere),
        text().prop_map(|reason| NoCreate::NewStore { reason }),
        text().prop_map(|reason| NoCreate::Off { reason }),
        text().prop_map(|reason| NoCreate::Read { reason }),
        Just(NoCreate::Stored),
        unsent().prop_map(NoCreate::Unsent),
        text().prop_map(|reason| NoCreate::Write { reason }),
    ]
}

fn no_update() -> impl Strategy<Value = NoUpdate> {
    prop_oneof![
        text().prop_map(|reason| NoUpdate::Count { reason }),
        elsewhere().prop_map(NoUpdate::Elsewhere),
        text().prop_map(|reason| NoUpdate::Erase { reason }),
        unsent().prop_map(NoUpdate::Unsent),
    ]
}

fn invoice_answer() -> impl Strategy<Value = Answer> {
    let invoice = prop_oneof![
        (1..1_000_000_000_u64, any::<bool>(), time()).prop_map(|(sats, jit, now)| {
            let route = if jit { Route::Jit } else { Route::Channel };
            Typed::try_from(Sats(sats))
                .map_err(|_| NoInvoice::Busy)
                .and_then(|amount| made(amount, route, now))
        }),
        Just(Err(NoInvoice::Busy)),
        Just(Err(NoInvoice::DepositJoining)),
        elsewhere().prop_map(|elsewhere| Err(NoInvoice::Elsewhere(elsewhere))),
        text().prop_map(|reason| Err(NoInvoice::Node {
            reason: reason.into()
        })),
        unsent().prop_map(|unsent| Err(NoInvoice::Unsent(unsent))),
    ];
    let ticket = prop_oneof![0..4_u32, Just(u32::MAX), any::<u32>()].prop_map(Ticket);
    (ticket, invoice).prop_map(|(ticket, invoice)| Answer::Invoice { ticket, invoice })
}

/// The payment hash of every invoice [`made`] makes.
const HASH: PaymentHash = PaymentHash([0x5a; 32]);

fn end_answer() -> impl Strategy<Value = Answer> {
    let ticket = prop_oneof![4 => Just(0), 1 => 1..4_u32, 1 => any::<u32>()].prop_map(Ticket);
    let hash = prop_oneof![3 => Just(HASH), 1 => any::<[u8; 32]>().prop_map(PaymentHash)];
    let end = prop_oneof![
        (any::<u64>(), prop_oneof![0..2_000_u64, any::<u64>()])
            .prop_map(|(received, withheld)| Ok(Paid::new(Msat(received), Msat(withheld)))),
        Just(Err(NoPayment::Expired)),
        text().prop_map(|reason| Err(NoPayment::Node {
            reason: reason.into()
        })),
    ];
    (ticket, hash, end).prop_map(|(ticket, payment_hash, end)| Answer::Invoiced {
        ticket,
        payment_hash,
        end,
    })
}

fn parsed_answer() -> impl Strategy<Value = Answer> {
    let parsed = prop_oneof![
        (prop::option::of(0_u64..100_000_000), text(), time()).prop_map(
            |(amount, desc, expires)| Ok(ParsedInvoice::new(
                amount.map(Msat),
                Some(&desc),
                expires
            ))
        ),
        Just(Err(NoParse::Malformed)),
        Just(Err(NoParse::Expired)),
        Just(Err(NoParse::UnsupportedBolt12)),
        Just(Err(NoParse::UnsupportedMethod(UnsupportedMethod::Lnurl))),
        Just(Err(NoParse::ZeroAmount)),
    ];
    let onchain = prop::option::of(0_u64..100_000).prop_map(|asked| {
        Ok(ParsedDestination::OnChain(ParsedOnchain {
            address: "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg".to_owned(),
            asked: asked.map(Sats),
        }))
    });
    let lnurl = (1_000_u64..10_000_000, 0_u64..10_000_000).prop_map(|(min, span)| {
        Ok(ParsedDestination::Lnurl(crate::pay::ParsedLnurl::new(
            crate::pay::PayTargetText::new("cafe@example.com").unwrap(),
            Msat(min),
            Msat(min.saturating_add(span)),
            Some("Coffee"),
        )))
    });
    let parsed = prop_oneof![
        3 => parsed.prop_map(|parsed| parsed.map(ParsedDestination::Bolt11)),
        1 => onchain,
        1 => lnurl,
    ];
    let ticket = prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    (ticket, parsed).prop_map(|(ticket, parsed)| Answer::Parsed { parsed, ticket })
}

fn lightning_prepared_answer() -> impl Strategy<Value = Answer> {
    let outcome = prop_oneof![
        (1_000_u64..10_000_000, any::<bool>(), time()).prop_map(|(amount, clamped, expires)| {
            let amount = Msat(amount);
            Ok(crate::pay::PreparedLightningQuote::new(
                amount,
                crate::pay::default_routing_fee(amount),
                clamped,
                Some(expires),
                Some("Fresh"),
            ))
        }),
        Just(Err(crate::pay::NoPrepare::BelowMinimum {
            needed: Msat(1_050_000),
        })),
        Just(Err(crate::pay::NoPrepare::Busy)),
        Just(Err(crate::pay::NoPrepare::NothingToSend)),
        Just(Err(crate::pay::NoPrepare::TimedOut)),
    ];
    let ticket = prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    (ticket, outcome).prop_map(|(ticket, outcome)| Answer::LightningPrepared { outcome, ticket })
}

fn sent_answer() -> impl Strategy<Value = Answer> {
    let outcome = prop_oneof![
        (1_u64..100_000_000, prop::option::of(0_u64..50_000)).prop_map(|(amount, fee)| {
            Ok(SentPayment::Bolt11 {
                amount: Msat(amount),
                fee: SendFee::from(fee.map(Msat)),
            })
        }),
        prop::option::of(1_u64..100_000).prop_map(|amount| {
            Ok(SentPayment::OnChain {
                amount: amount.map(Sats),
                fee: SendFee::Unknown,
                txid: Txid([7; 32]),
            })
        }),
        Just(Err(NoSend::DuplicateInFlight)),
        Just(Err(NoSend::RateBelowEstimate {
            estimate: crate::onchain::SatPerKvb::new(40_000).unwrap(),
        })),
        Just(Err(NoSend::AlreadyPaid)),
        Just(Err(NoSend::Busy)),
        Just(Err(NoSend::Failed {
            reason: Some(SendFailReason::RouteNotFound),
        })),
        Just(Err(NoSend::RecordFailed)),
        Just(Err(NoSend::SendFailed)),
        Just(Err(NoSend::Unknown)),
    ];
    let ticket = prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    (ticket, outcome).prop_map(|(ticket, outcome)| Answer::Sent { outcome, ticket })
}

fn estimate_answer() -> impl Strategy<Value = Answer> {
    let estimate = prop_oneof![
        Just(FeeEstimate::Checking),
        any::<u64>().prop_map(|fee| FeeEstimate::from(Msat(fee))),
        Just(FeeEstimate::Unavailable),
    ];
    let ticket = prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    (ticket, estimate).prop_map(|(ticket, estimate)| Answer::EstimatedFee { estimate, ticket })
}

fn onchain_preflight_answer() -> impl Strategy<Value = Answer> {
    use crate::onchain::{CustomQuote, NoPreflight, SatPerKvb, TierOutcome, TierQuote, TiersQuote};

    let ticket = || prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    let no_preflight = || {
        prop_oneof![
            Just(NoPreflight::BelowDust { limit: Sats(546) }),
            Just(NoPreflight::DuplicateInFlight),
            Just(NoPreflight::Offline),
            Just(NoPreflight::OverMaximum { max: Sats(50_000) }),
            Just(NoPreflight::Unavailable),
        ]
    };
    let tier_quote = |rate_kvb: u64, below_estimate: bool| {
        let rate = SatPerKvb::new(rate_kvb).unwrap_or(SatPerKvb::MIN);
        prop_oneof![
            3 => (1_000_u64..100_000, 100_u64..5_000, any::<bool>()).prop_map(
                move |(amount, fee, over_limit)| TierQuote {
                    below_estimate,
                    outcome: TierOutcome::Available {
                        amount: Sats(amount),
                        fee: Sats(fee),
                    },
                    over_limit,
                    rate,
                }
            ),
            1 => no_preflight().prop_map(move |err| TierQuote {
                below_estimate,
                outcome: TierOutcome::Refused(err),
                over_limit: false,
                rate,
            }),
        ]
    };
    let tiers_ok = (
        any::<bool>(),
        tier_quote(1_000, true),
        tier_quote(2_000, false),
        tier_quote(5_000, false),
    )
        .prop_map(|(all_tiers_equal, slow, normal, fast)| {
            Ok(Box::new(TiersQuote {
                all_tiers_equal,
                fast,
                limit: SatPerKvb::new(25_000).unwrap_or(SatPerKvb::MIN),
                normal,
                slow,
            }))
        });
    let tiers = (
        ticket(),
        prop_oneof![3 => tiers_ok, 1 => no_preflight().prop_map(Err)],
    )
        .prop_map(|(ticket, outcome)| Answer::OnchainTiersPreflight { outcome, ticket });
    let custom_ok = (
        100_u64..50_000,
        1_000_u64..100_000,
        100_u64..5_000,
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(rate, amount, fee, below_estimate, over_limit)| {
            Ok(CustomQuote {
                amount: Sats(amount),
                below_estimate,
                estimate: SatPerKvb::new(2_000).unwrap_or(SatPerKvb::MIN),
                fee: Sats(fee),
                over_limit,
                rate: SatPerKvb::new(rate).unwrap_or(SatPerKvb::MIN),
            })
        });
    let custom = (
        ticket(),
        prop_oneof![3 => custom_ok, 1 => no_preflight().prop_map(Err)],
    )
        .prop_map(|(ticket, outcome)| Answer::OnchainCustomPreflight { outcome, ticket });
    prop_oneof![tiers, custom]
}

fn no_pin() -> impl Strategy<Value = NoPin> {
    prop_oneof![
        Just(NoPin::Damaged),
        elsewhere().prop_map(NoPin::Elsewhere),
        Just(NoPin::Locked),
        text().prop_map(|reason| NoPin::Write { reason }),
        unsent().prop_map(NoPin::Unsent),
    ]
}

fn pin_answer() -> impl Strategy<Value = Answer> {
    let ticket = || prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    let wait = || (0..120_u64).prop_map(Duration::from_secs);
    let outcome = || prop_oneof![no_pin().prop_map(Err), Just(Ok(()))];
    let verified = prop_oneof![
        Just(PinOutcome::Verified),
        wait().prop_map(|retry_after| PinOutcome::Wrong { retry_after }),
        wait().prop_map(|retry_after| PinOutcome::Locked { retry_after }),
        no_pin().prop_map(PinOutcome::Refused),
    ];
    let unlocked = prop_oneof![
        no_pin().prop_map(Err),
        scan().prop_map(|scan| Ok(Box::new(Unlocked {
            filled: None,
            scan: Ok(scan),
        }))),
    ];
    prop_oneof![
        (ticket(), verified).prop_map(|(ticket, outcome)| Answer::PinVerified { outcome, ticket }),
        (ticket(), outcome()).prop_map(|(ticket, outcome)| Answer::PinSet { outcome, ticket }),
        (ticket(), outcome()).prop_map(|(ticket, outcome)| Answer::PinRemoved { outcome, ticket }),
        (ticket(), unlocked)
            .prop_map(|(ticket, outcome)| Answer::SetupUnlocked { outcome, ticket }),
    ]
}

fn pin_status() -> impl Strategy<Value = PinStatus> {
    prop_oneof![
        Just(PinStatus::Damaged),
        (0..120_u64).prop_map(|secs| PinStatus::Set {
            locked_for: Duration::from_secs(secs),
        }),
        Just(PinStatus::Unknown),
        Just(PinStatus::Unset),
    ]
}

fn answer() -> BoxedStrategy<Answer> {
    let address = prop_oneof![
        Just(sample_address()),
        elsewhere().prop_map(|elsewhere| Err(NoAddress::Elsewhere(elsewhere))),
        text().prop_map(|reason| Err(NoAddress::Node {
            reason: reason.into()
        })),
        unsent().prop_map(|unsent| Err(NoAddress::Unsent(unsent))),
    ];
    prop_oneof![
        no_store().prop_map(Answer::Acknowledge),
        activity_answer(),
        address.prop_map(Answer::Address),
        bump_answer(),
        prop_oneof![entropy().prop_map(Ok), no_create().prop_map(Err)].prop_map(Answer::Create),
        no_store().prop_map(Answer::Import),
        invoice_answer(),
        end_answer(),
        no_join().prop_map(Answer::Join),
        lightning_prepared_answer(),
        parsed_answer(),
        prop_oneof![scan().prop_map(Ok), no_scan().prop_map(Err)].prop_map(Answer::Scan),
        saved().prop_map(Answer::Saved),
        sent_answer(),
        estimate_answer(),
        onchain_preflight_answer(),
        no_join().prop_map(Answer::Setup),
        no_update().prop_map(Answer::Update),
        pin_answer(),
        no_recovery().prop_map(Answer::Recovery),
    ]
    .boxed()
}

fn no_recovery() -> impl Strategy<Value = NoRecovery> {
    prop_oneof![
        Just(NoRecovery::Absent),
        text().prop_map(|reason| NoRecovery::Count { reason }),
        elsewhere().prop_map(NoRecovery::Elsewhere),
        text().prop_map(|reason| NoRecovery::Identity { reason }),
        Just(NoRecovery::Locked),
        Just(NoRecovery::NotOffered),
        Just(NoRecovery::PinDamaged),
        text().prop_map(|reason| NoRecovery::Read { reason }),
        unsent().prop_map(NoRecovery::Unsent),
        text().prop_map(|reason| NoRecovery::Write { reason }),
    ]
}

fn report() -> BoxedStrategy<Report> {
    let closing_hold = prop_oneof![
        Just(None),
        Just(Some(ClosingHold::HighFees)),
        Just(Some(ClosingHold::TooSmall)),
    ];
    let readings = (
        prop::option::of(1_u64..=u64::MAX),
        any::<usize>(),
        (
            prop::option::of((any::<u64>(), closing_hold)),
            prop::option::of(any::<u64>()),
            prop::option::of(any::<u64>()),
        ),
        any::<u64>(),
        prop::option::of(time()),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(
                held,
                peers,
                (closing, incoming, sending),
                spendable,
                synced,
                uncounted,
                offline,
                routing_paused,
            )| {
                Readings {
                    held: held.and_then(|sats| crate::amount::PositiveSats::new(Sats(sats))),
                    offline,
                    peers,
                    pending: Pending {
                        closing: closing.map(|(amount, held)| PendingClosing {
                            amount: Sats(amount),
                            held,
                        }),
                        incoming: incoming.map(Sats),
                        sending: sending.map(Sats),
                    },
                    routing_paused,
                    spendable: Sats(spendable),
                    synced,
                    uncounted,
                }
            },
        );
    let password = prop_oneof!["[ -~]{8,63}", "[0-9a-f]{64}"]
        .prop_filter_map("a password", |text| text.parse::<Password>().ok());
    let filled =
        (ssid(), password, prop::option::of(any::<u16>())).prop_map(|(ssid, password, reason)| {
            Filled {
                credentials: Credentials { ssid, password },
                reason,
            }
        });
    let step = prop_oneof![Just(Step::Clock), Just(Step::Node), Just(Step::Wifi)];
    prop_oneof![
        (
            text(),
            prop_oneof![
                Just(Halt::Config),
                Just(Halt::Floor),
                Just(Halt::Freshness),
                Just(Halt::lease_refused(Some(1))),
                Just(Halt::lease_refused(Some(7))),
                Just(Halt::Other),
                Just(Halt::Seed),
                Just(Halt::StoreNotFound)
            ]
        )
            .prop_map(|(error, on)| Report::Halted {
                code: on.into(),
                error,
                on,
            }),
        readings.prop_map(Report::Running),
        prop::option::of(entropy()).prop_map(|backup| Report::Seed { backup }),
        (
            any::<bool>(),
            prop::option::of(filled),
            prop_oneof![scan().prop_map(Ok), no_scan().prop_map(Err)]
        )
            .prop_map(|(back, filled, scan)| Report::Setup { back, filled, scan }),
        prop::sample::select(vec![
            OnboardingStep::Currency,
            OnboardingStep::Pin,
            OnboardingStep::Wallet
        ])
        .prop_map(Report::Onboarding),
        Just(Report::SeedLocked),
        Just(Report::SetupLocked),
        step.prop_map(Report::Starting),
        Just(Report::Welcome),
    ]
    .boxed()
}

/// What the shell does next, after a gap since its last step.
#[derive(Clone, Debug)]
enum Input {
    Answer(Answer),
    CameraFailed(CameraError),
    PinStatus(PinStatus),
    Press(Point),
    Release,
    Report(Report),
    Scan(ScanText),
    /// The finger read down at the point, and lifted at the next read.
    Tap(Point),
    Wait,
}

fn scan_text() -> impl Strategy<Value = ScanText> {
    prop_oneof![
        Just("lntbs500n1test".to_owned()),
        Just("amountless".to_owned()),
        Just("WIFI:T:WPA;S:Larkspur;P:correct horse;;".to_owned()),
        "[!-~]{1,64}",
    ]
    .prop_filter_map("scan text", |raw| ScanText::new(raw).ok())
}

fn camera_error() -> impl Strategy<Value = CameraError> {
    prop::sample::select(vec![
        CameraError::LatchedOff,
        CameraError::NotUtf8,
        CameraError::SensorMissing,
        CameraError::StartFailed,
        CameraError::TooLong,
    ])
}

fn touch() -> impl Strategy<Value = Input> {
    prop_oneof![
        1 => point().prop_map(Input::Press),
        1 => Just(Input::Release),
        6 => point().prop_map(Input::Tap),
        2 => Just(Input::Wait),
    ]
}

fn input() -> impl Strategy<Value = Input> {
    prop_oneof![
        3 => answer().prop_map(Input::Answer),
        1 => camera_error().prop_map(Input::CameraFailed),
        1 => point().prop_map(Input::Press),
        1 => Just(Input::Release),
        2 => report().prop_map(Input::Report),
        1 => scan_text().prop_map(Input::Scan),
        1 => pin_status().prop_map(Input::PinStatus),
        4 => point().prop_map(Input::Tap),
        1 => Just(Input::Wait),
    ]
}

fn gap() -> impl Strategy<Value = Duration> {
    let ms = Duration::from_millis(1);
    let edges = vec![
        CONFIRM_GUARD.saturating_sub(ms),
        CONFIRM_GUARD,
        CONFIRM_GUARD + ms,
        ANSWER_WITHIN.saturating_sub(ms),
        ANSWER_WITHIN,
        ANSWER_WITHIN + ms,
        RESTART_WITHIN.saturating_sub(ms),
        RESTART_WITHIN,
        RESTART_WITHIN + ms,
        PARSE_TIMEOUT,
        SCAN_TIMEOUT,
        INVOICE_WITHIN.saturating_sub(ms),
        INVOICE_WITHIN,
        INVOICE_WITHIN + ms,
        EXPIRY.saturating_sub(ms),
        EXPIRY,
        LATE_CLAIM,
    ];
    prop_oneof![
        3 => (0..500_u64).prop_map(Duration::from_millis),
        1 => (0..20_000_u64).prop_map(Duration::from_millis),
        1 => prop::sample::select(edges),
        1 => prop::sample::select(vec![IDLE_LOCK_TIMEOUT, SETUP_UNLOCK_WITHIN]),
    ]
}

#[derive(Clone, Debug)]
struct Ui {
    model: Model,
    touch: Touch,
    now: Time,
    /// When an address request went out that no address answer, nor any report that leaves
    /// the running phase, has followed.
    asked: Option<Time>,
    /// When a request for setup went out that no setup answer, nor any report but a halt off the
    /// seed, has followed.
    setup: Option<Time>,
    /// When a request for the updater went out that no update answer, nor any report of another
    /// phase, has followed.
    update: Option<Time>,
    /// The ticket and time of the latest invoice request.
    invoice: Option<(Ticket, Time)>,
}

fn activity_answer() -> impl Strategy<Value = Answer> {
    let page = (
        0..=crate::sample::activity_items().len(),
        prop::option::of(any::<u8>()),
        any::<bool>(),
    )
        .prop_map(|(count, next, include_pending)| {
            let mut items = Vec::new();
            if include_pending {
                items.push(crate::activity::ActivityItem::OnchainSend {
                    amount: Some(Msat(50_000_000)),
                    at: 10,
                    confirmations: 0,
                    fee: Some(Msat(200_000)),
                    id: crate::onchain::OnchainSendId([0x11; 32]),
                    status: crate::activity::ActivityStatus::Pending,
                    txid: Some(crate::activity::Txid([0xAA; 32])),
                });
            }
            items.extend(crate::sample::activity_items().into_iter().take(count));
            let next = next.and_then(|byte| ActivityCursor::new(vec![byte]).ok());
            ActivityPage::new(items, next).map_err(NoActivity::TooMany)
        });
    let refused = prop_oneof![
        Just(Err(NoActivity::Kv)),
        elsewhere().prop_map(|elsewhere| Err(NoActivity::Elsewhere(elsewhere))),
        unsent().prop_map(|unsent| Err(NoActivity::Unsent(unsent))),
    ];
    let ticket = prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    (ticket, prop_oneof![page, refused])
        .prop_map(|(ticket, page)| Answer::Activity { page, ticket })
}

fn bump_answer() -> impl Strategy<Value = Answer> {
    let ticket = prop_oneof![0..4_u32, any::<u32>()].prop_map(Ticket);
    let payment = crate::bump::BumpedPayment {
        amount: Some(Sats(50_000)),
        fee: Some(Sats(350)),
        txid: crate::activity::Txid([0xBB; 32]),
    };
    let info = crate::bump::BumpInfo {
        amount: Some(Sats(50_000)),
        current_fee: Some(Sats(200)),
        current_rate: crate::onchain::SatPerKvb::new(1_000),
        id: crate::onchain::OnchainSendId([0x11; 32]),
        txid: crate::activity::Txid([0xAA; 32]),
    };
    let read = prop_oneof![
        Just(crate::bump::BumpReadAnswer::Ready(info)),
        Just(crate::bump::BumpReadAnswer::Confirmed(payment)),
        Just(crate::bump::BumpReadAnswer::Refused(
            crate::bump::NoBump::NotConfirming
        )),
        Just(crate::bump::BumpReadAnswer::Refused(
            crate::bump::NoBump::ReadFailed
        )),
    ];
    let bumped = prop_oneof![
        Just(crate::bump::BumpAnswer::Bumped(payment)),
        Just(crate::bump::BumpAnswer::Confirmed(payment)),
        Just(crate::bump::BumpAnswer::Failed(
            crate::bump::NoBump::Offline
        )),
        Just(crate::bump::BumpAnswer::Failed(
            crate::bump::NoBump::RateTooLow {
                min: crate::onchain::SatPerKvb::new(2_000).unwrap(),
            }
        )),
        Just(crate::bump::BumpAnswer::Failed(
            crate::bump::NoBump::Unknown
        )),
    ];
    prop_oneof![
        (ticket.clone(), read).prop_map(|(ticket, outcome)| Answer::BumpRead { outcome, ticket }),
        (ticket, bumped).prop_map(|(ticket, outcome)| Answer::Bumped { outcome, ticket }),
    ]
}

fn saved() -> impl Strategy<Value = Result<Preference, NoSave>> {
    prop::sample::select(vec![
        Ok(Preference::Balance(BalanceDisplay::Hidden)),
        Ok(Preference::Balance(BalanceDisplay::Shown)),
        Ok(Preference::Currency(Currency::Eur)),
        Ok(Preference::Currency(Currency::Usd)),
        Ok(Preference::Mode(DeviceMode::Merchant)),
        Err(NoSave::Locked),
    ])
}

/// The phases each request comes from (specs 01, 02, 03 and 04, Screens).
#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn asks_from(request: &Request, phase: &Phase) -> bool {
    match request {
        Request::Acknowledge(_) | Request::Create(_) => matches!(phase, Phase::Seed(_)),
        Request::Activity { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Activity { .. } | Screen::Bump { .. } | Screen::Settings(_),
                ..
            }
        ),
        Request::Address => matches!(
            phase,
            Phase::Running {
                screen: Screen::Amount { .. } | Screen::More(_),
                ..
            }
        ),
        Request::BackToCurrency => matches!(
            phase,
            Phase::Onboarding(screen)
                if matches!(**screen, Onboarding::PinPrompt | Onboarding::Wallet(_))
        ),
        Request::BackToWelcome => {
            matches!(phase, Phase::Seed(Seed::Start(_)))
                || matches!(
                    phase,
                    Phase::Onboarding(screen) if matches!(**screen, Onboarding::Currency(_))
                )
                || matches!(phase, Phase::Setup(setup) if setup.back)
        }
        Request::BumpOnchain { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Bump { .. },
                ..
            }
        ),
        Request::CancelSweepResolve => matches!(
            phase,
            Phase::Running {
                screen: Screen::Sweep { .. },
                ..
            }
        ),
        Request::ChooseCurrency(_) => matches!(
            phase,
            Phase::Onboarding(screen) if matches!(**screen, Onboarding::Currency(_))
        ),
        Request::ChooseMode(_) => matches!(phase, Phase::Welcome(_)),
        Request::ConfirmRunningBackup { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::SeedBackup { .. },
                ..
            }
        ),
        Request::ConfirmSeedBackup(_) | Request::CreateMerchantSeed | Request::FinishOnboarding => {
            matches!(
                phase,
                Phase::Onboarding(screen) if screen.step() == OnboardingStep::Wallet
            )
        }
        Request::EstimateFee { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::SendAmount { .. },
                    ..
                },
                ..
            }
        ),
        Request::ForceTakeover { lease_epoch, .. } => confirms(
            Recovery::ForceTakeover {
                lease_epoch: *lease_epoch,
            },
            phase,
        ),
        Request::Import(_) => {
            matches!(phase, Phase::Seed(_))
                || matches!(
                    phase,
                    Phase::Onboarding(screen) if screen.step() == OnboardingStep::Wallet
                )
        }
        Request::Invoice { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Amount { entry, .. },
                ..
            } if entry.invoiced().is_some()
        ),
        Request::Join { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Setup { .. },
                ..
            } | Phase::Setup(_)
        ),
        Request::ParseInvoice { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Camera { .. } | PayScreen::TypeAddress { .. },
                    ..
                },
                ..
            }
        ),
        Request::PrepareBolt11SendAll { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::SendAmount { .. },
                    ..
                },
                ..
            }
        ),
        Request::PrepareLnurl { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Parsing { .. } | PayScreen::SendAmount { .. },
                    ..
                },
                ..
            }
        ),
        Request::ReadBump { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Activity { .. } | Screen::Pin { .. },
                ..
            }
        ),
        Request::ReadSeedForBackup { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pin { .. },
                ..
            }
        ),
        Request::ReadSweep { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::More(_) | Screen::Pin { .. } | Screen::Sweep { .. },
                ..
            }
        ),
        Request::RemovePin { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pin { pin, .. },
                ..
            } if matches!(**pin, PinScreen::RemoveConfirm { .. })
        ),
        Request::RemoveSweep { .. }
        | Request::ResolveSweep { .. }
        | Request::SaveSweep { .. }
        | Request::SetSweepEnabled { .. }
        | Request::SweepNow { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Sweep { .. },
                ..
            }
        ),
        Request::SaveTimeZone { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::TimeZone { .. },
                ..
            }
        ),
        Request::Scan { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Settings(_) | Screen::Setup { .. } | Screen::Pin { .. },
                ..
            } | Phase::Setup(_)
        ),
        Request::Send { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Confirm { .. } | PayScreen::SendFailed { .. },
                    ..
                },
                ..
            }
        ),
        Request::PreflightOnchainCustom { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Onchain(onchain),
                    ..
                },
                ..
            } if matches!(onchain.stage, OnchainStage::CustomFee { .. })
        ),
        Request::PreflightOnchainTiers { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Onchain(onchain),
                    ..
                },
                ..
            } if matches!(
                onchain.stage,
                OnchainStage::Amount { .. }
                    | OnchainStage::Failed { .. }
                    | OnchainStage::PreflightFailed { .. }
            )
        ),
        Request::SendOnchain { fee_rate, .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Onchain(onchain),
                    ..
                },
                ..
            } if match &onchain.stage {
                OnchainStage::Confirm { preflight, .. } => {
                    preflight.selected_rate() == Some(*fee_rate)
                }
                OnchainStage::Failed { .. } => true,
                _ => false,
            }
        ),
        Request::SetBalanceDisplay { .. } | Request::SetQrOrientation { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::More(_) | Screen::Pin { .. },
                ..
            }
        ),
        Request::SetCurrency { .. } | Request::SetMode { .. } => matches!(
            phase,
            Phase::Running {
                screen: Screen::Choosing { .. },
                ..
            }
        ),
        Request::SetPin { .. } => {
            let confirming = |setting: &PinSetting| matches!(setting.step, SetStep::Confirm { .. });
            match phase {
                Phase::Onboarding(screen) => {
                    matches!(&**screen, Onboarding::PinSet(setting) if confirming(setting))
                }
                Phase::Running {
                    screen: Screen::Pin { pin, .. },
                    ..
                } => matches!(
                    &**pin,
                    PinScreen::Set(setting)
                    | PinScreen::SetForBackup(setting)
                    | PinScreen::SetForSweep(setting)
                        if confirming(setting)
                ),
                _ => false,
            }
        }
        Request::Setup { .. } => matches!(
            phase,
            Phase::Halted {
                on: Halt::LeaseHeld { .. } | Halt::Other | Halt::StoreNotFound,
                restart: Restart::Idle
                    | Restart::PinUnlock {
                        behind: Behind::Wifi,
                        ..
                    }
                    | Restart::Recovering {
                        state: Recovering::Failed { .. } | Recovering::Unanswered,
                        ..
                    }
                    | Restart::Setup(Joining::Failed { .. } | Joining::Unanswered)
                    | Restart::Update(Updating::Failed { .. } | Updating::Unanswered),
                ..
            }
        ),
        Request::SkipPin => matches!(
            phase,
            Phase::Onboarding(screen) if matches!(**screen, Onboarding::PinPrompt)
        ),
        Request::StartFreshStore { .. } => confirms(Recovery::StartFresh, phase),
        Request::UnlockSetup { .. } => matches!(phase, Phase::SetupLocked(_)),
        Request::Update { .. } => matches!(
            phase,
            Phase::Halted {
                restart: Restart::Idle
                    | Restart::Recovering {
                        state: Recovering::Failed { .. } | Recovering::Unanswered,
                        ..
                    }
                    | Restart::Setup(Joining::Failed { .. } | Joining::Unanswered)
                    | Restart::Update(Updating::Failed { .. } | Updating::Unanswered),
                ..
            } | Phase::Running {
                screen: Screen::Settings(_) | Screen::Pin { .. },
                ..
            }
        ),
        Request::VerifyPin { .. } => {
            matches!(
                phase,
                Phase::Halted {
                    restart: Restart::PinUnlock { .. },
                    ..
                } | Phase::SeedLocked(_)
                    | Phase::SetupLocked(_)
            ) || matches!(
                phase,
                Phase::Running {
                    screen: Screen::Pin { pin, .. },
                    ..
                } if matches!(**pin, PinScreen::Unlock { .. })
            )
        }
    }
}

/// Spec 00: a recovery is asked for only from its own warning, on a halt that offers it.
fn confirms(asked: Recovery, phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Halted {
            on,
            restart: Restart::Confirming {
                recovery,
                ready: true,
                ..
            },
            ..
        } if *recovery == asked && on.recovery() == Some(asked)
    )
}

/// Whether the phase can take the answer; any other leaves the model as it was.
#[expect(clippy::too_many_lines, reason = "one arm per answer a screen takes")]
fn takes(answer: &Answer, model: &Model) -> bool {
    match (answer, &model.phase) {
        (Answer::Saved(Ok(saved)), _) if model.preferences.with(*saved) != model.preferences => {
            true
        }
        (
            Answer::Saved(outcome),
            Phase::Running {
                screen:
                    Screen::Choosing {
                        choosing: Choosing::Saving { preference, .. },
                        ..
                    },
                ..
            },
        ) => outcome.as_ref().map_or(true, |saved| saved == preference),
        (
            Answer::Activity { ticket, .. },
            Phase::Running {
                screen: Screen::Activity { activity, .. },
                ..
            },
        ) => matches!(&**activity, ActivityScreen::Asking { ticket: asked, .. } if asked == ticket),
        (Answer::Address(_), _) => waits_for_an_address(model),
        (
            Answer::EstimatedFee { ticket, estimate },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay:
                            PayScreen::Confirm {
                                fee_estimate,
                                fee_ticket,
                                ..
                            },
                        ..
                    },
                ..
            },
        ) => ticket == fee_ticket && estimate != fee_estimate,
        (
            Answer::Invoice { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Invoice {
                        invoicing: Invoicing::Asking { ticket: asked, .. },
                        ..
                    },
                ..
            },
        )
        | (
            Answer::LightningPrepared { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Preparing { ticket: asked, .. },
                        ..
                    },
                ..
            },
        )
        | (
            Answer::Parsed { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Parsing { ticket: asked, .. },
                        ..
                    },
                ..
            },
        )
        | (
            Answer::Sent { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Sending { ticket: asked, .. },
                        ..
                    },
                ..
            },
        ) => ticket == asked,
        (
            Answer::OnchainCustomPreflight { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Onchain(onchain),
                        ..
                    },
                ..
            },
        ) => matches!(
            &onchain.stage,
            OnchainStage::Confirm {
                preflight: crate::onchain::ConfirmPreflight::LoadingCustom { ticket: asked, .. },
                ..
            } if asked == ticket
        ),
        (
            Answer::OnchainTiersPreflight { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Onchain(onchain),
                        ..
                    },
                ..
            },
        ) => matches!(
            &onchain.stage,
            OnchainStage::Confirm {
                preflight: crate::onchain::ConfirmPreflight::Loading { ticket: asked, .. },
                ..
            } if asked == ticket
        ),
        (
            Answer::Sent { ticket, .. },
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Onchain(onchain),
                        ..
                    },
                ..
            },
        ) => matches!(
            &onchain.stage,
            OnchainStage::Sending { ticket: asked, .. } if asked == ticket
        ),
        (
            Answer::Invoiced {
                ticket,
                payment_hash,
                ..
            },
            _,
        ) => followed(model) == Some((*ticket, *payment_hash)),
        (Answer::PinSet { ticket, outcome }, Phase::Onboarding(screen)) => {
            outcome.is_err()
                && matches!(
                    &**screen,
                    Onboarding::PinSet(setting)
                        if matches!(setting.step, SetStep::Saving { ticket: asked, .. }
                            if asked == *ticket)
                )
        }
        (Answer::Saved(Err(error)), Phase::Onboarding(screen)) => {
            matches!(&**screen, Onboarding::Currency(shown) if shown.as_ref() != Some(error))
        }
        (Answer::Saved(Err(_)), Phase::Welcome(_))
        | (
            Answer::Setup(_),
            Phase::Halted {
                restart: Restart::Setup(Joining::Asking { .. }),
                ..
            },
        )
        | (
            Answer::Recovery(_),
            Phase::Halted {
                restart:
                    Restart::Recovering {
                        state: Recovering::Asking { .. },
                        ..
                    },
                ..
            },
        )
        | (
            Answer::Update(_),
            Phase::Halted {
                restart: Restart::Update(Updating::Asking { .. }),
                ..
            }
            | Phase::Running {
                screen:
                    Screen::Update {
                        update: Updating::Asking { .. },
                        ..
                    },
                ..
            },
        ) => true,
        (
            answer,
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            }
            | Phase::Setup(setup),
        ) => setup_takes(answer, setup),
        (answer, Phase::Seed(seed)) => seed_takes(answer, seed),
        (Answer::Acknowledge(_) | Answer::Import(_), Phase::Onboarding(screen)) => matches!(
            &**screen,
            Onboarding::Starting {
                state: Stored::Asking { .. },
                ..
            }
        ),
        (Answer::Create(_), Phase::Onboarding(screen)) => matches!(
            &**screen,
            Onboarding::Creating { .. } | Onboarding::Wallet(Some(Uncreated::Unanswered))
        ),
        (Answer::PinVerified { .. }, Phase::SeedLocked(unlock)) => unlock.checking(),
        (
            Answer::PinRemoved { .. } | Answer::PinSet { .. } | Answer::PinVerified { .. },
            Phase::Running {
                screen: Screen::Pin { pin, .. },
                ..
            },
        ) => pin.waiting(),
        (
            Answer::PinVerified { .. },
            Phase::Halted {
                restart: restart @ Restart::PinUnlock { .. },
                ..
            },
        ) => restart.checking(),
        (Answer::PinVerified { .. } | Answer::SetupUnlocked { .. }, Phase::SetupLocked(gate)) => {
            gate.waiting()
        }
        _ => false,
    }
}

/// A scan (spec 02, Failure modes) or a join's refusal is taken only while setup waits for it.
fn setup_takes(answer: &Answer, setup: &Setup) -> bool {
    match answer {
        Answer::Join(_) => matches!(setup.view, View::Joining(Joining::Asking { .. })),
        Answer::Scan(_) => matches!(setup.networks, Networks::Asking { .. }),
        Answer::Acknowledge(_)
        | Answer::Activity { .. }
        | Answer::Address(_)
        | Answer::BackupConfirmed(_)
        | Answer::BumpRead { .. }
        | Answer::Bumped { .. }
        | Answer::Create(_)
        | Answer::EstimatedFee { .. }
        | Answer::Import(_)
        | Answer::Invoice { .. }
        | Answer::Invoiced { .. }
        | Answer::LightningPrepared { .. }
        | Answer::OnchainCustomPreflight { .. }
        | Answer::OnchainTiersPreflight { .. }
        | Answer::Parsed { .. }
        | Answer::PinRemoved { .. }
        | Answer::PinSet { .. }
        | Answer::PinVerified { .. }
        | Answer::Recovery(_)
        | Answer::Saved(_)
        | Answer::SeedForBackup(_)
        | Answer::Sent { .. }
        | Answer::Setup(_)
        | Answer::SetupUnlocked { .. }
        | Answer::SweepChanged { .. }
        | Answer::SweepResolved { .. }
        | Answer::SweepState { .. }
        | Answer::SweepTriggered { .. }
        | Answer::Update(_) => false,
    }
}

/// Spec 03, Generating. Storing hides the screen it returns to, so either store answer counts.
fn seed_takes(answer: &Answer, seed: &Seed) -> bool {
    match (answer, seed) {
        (Answer::Acknowledge(_) | Answer::Import(_), Seed::Storing(storing)) => {
            matches!(storing.state, Stored::Asking { .. })
        }
        (
            Answer::Create(Err(_)),
            Seed::Creating { .. } | Seed::Start(Some(Uncreated::Unanswered)),
        ) => true,
        (Answer::Create(Ok(_)), seed) => !matches!(seed, Seed::Backup(_)),
        _ => false,
    }
}

/// Whether a request made at `since` has gone `ANSWER_WITHIN` unanswered by `now`.
fn given_up(since: Time, now: Time) -> bool {
    gone(ANSWER_WITHIN, since, now)
}

/// Whether a request for the updater made at `since` has gone `RESTART_WITHIN` without a restart.
fn restart_given_up(since: Time, now: Time) -> bool {
    gone(RESTART_WITHIN, since, now)
}

fn gone(limit: Duration, since: Time, now: Time) -> bool {
    now.0.saturating_sub(since.0) >= limit
}

fn waits_for_an_address(model: &Model) -> bool {
    matches!(
        &model.phase,
        Phase::Running {
            screen: Screen::Activity {
                kept: Kept::Asking { .. },
                ..
            } | Screen::Amount {
                kept: Kept::Asking { .. },
                ..
            } | Screen::Receive {
                receive: Receive::Asking { .. },
                ..
            } | Screen::Pin {
                kept: Kept::Asking { .. },
                ..
            } | Screen::Invoice {
                kept: Kept::Asking { .. },
                ..
            } | Screen::Pay {
                kept: Kept::Asking { .. },
                ..
            } | Screen::Settings(Kept::Asking { .. })
                | Screen::More(Kept::Asking { .. })
                | Screen::Choosing {
                    kept: Kept::Asking { .. },
                    ..
                }
                | Screen::Setup {
                    kept: Kept::Asking { .. },
                    ..
                }
                | Screen::Status(Kept::Asking { .. })
                | Screen::Sweep {
                    kept: Kept::Asking { .. },
                    ..
                }
                | Screen::TimeZone {
                    kept: Kept::Asking { .. },
                    ..
                }
                | Screen::Update {
                    kept: Kept::Asking { .. },
                    ..
                }
                | Screen::Why {
                    kept: Kept::Asking { .. },
                    ..
                },
            ..
        }
    )
}

/// The ticket and invoice whose fee the screen explains, if any.
fn explaining(model: &Model) -> Option<(Ticket, &Invoice)> {
    match &model.phase {
        Phase::Running {
            screen: Screen::Why {
                ticket, invoice, ..
            },
            ..
        } => Some((*ticket, invoice)),
        _ => None,
    }
}

/// The ticket and invoice whose code the screen shows, if any.
fn shown(model: &Model) -> Option<(Ticket, &Invoice)> {
    match &model.phase {
        Phase::Running {
            screen:
                Screen::Invoice {
                    invoicing:
                        Invoicing::Shown {
                            ticket, invoice, ..
                        },
                    ..
                },
            ..
        } => Some((*ticket, invoice)),
        _ => None,
    }
}

fn invoicing(model: &Model) -> Option<&Invoicing> {
    match &model.phase {
        Phase::Running {
            screen: Screen::Invoice { invoicing, .. },
            ..
        } => Some(invoicing),
        _ => None,
    }
}

/// The ticket and payment hash of the invoice the screen shows, explains or has seen lapse.
fn followed(model: &Model) -> Option<(Ticket, PaymentHash)> {
    match invoicing(model) {
        Some(Invoicing::Lapsed {
            ticket,
            payment_hash,
            ..
        }) => Some((*ticket, *payment_hash)),
        _ => shown(model)
            .or_else(|| explaining(model))
            .map(|(ticket, invoice)| (ticket, invoice.payment_hash())),
    }
}

fn end_shown(model: &Model) -> Option<Result<Paid, NoPayment>> {
    match invoicing(model)? {
        Invoicing::Expired => Some(Err(NoPayment::Expired)),
        Invoicing::Received { paid, .. } => Some(Ok(*paid)),
        Invoicing::Unwatched { reason } => Some(Err(NoPayment::Node {
            reason: reason.clone(),
        })),
        Invoicing::Asking { .. }
        | Invoicing::Failed { .. }
        | Invoicing::Lapsed { .. }
        | Invoicing::Shown { .. }
        | Invoicing::Unanswered => None,
    }
}

/// Spec 01, Screens: an end the step newly shows is the one in `taken`, the answer for the
/// followed invoice the screen took in it, if any, and one shown already never changes.
fn end_shown_only_from(
    taken: Option<&Answer>,
    before: &Model,
    after: &Model,
) -> Result<(), TestCaseError> {
    let answered = match taken {
        Some(Answer::Invoiced { end, .. }) => Some(end.clone()),
        _ => None,
    };
    let new = end_shown(after).filter(|_| end_shown(before).is_none());
    prop_assert_eq!(new, answered, "ends newly shown and answered");
    if let (Some(was), Some(_)) = (end_shown(before), invoicing(after)) {
        prop_assert_eq!(end_shown(after), Some(was), "an end is final");
    }
    Ok(())
}

/// Spec 01, Screens: a code the step newly shows is the invoice in `taken`, the answer the screen
/// waited for and took in it, or `returned`, the one a tap went back to from its explanation. An
/// explanation is of an invoice that charges the fee it states.
fn code_shown_only_from(
    taken: Option<&Answer>,
    returned: Option<(Ticket, &Invoice)>,
    before: &Model,
    after: &Model,
) -> Result<(), TestCaseError> {
    if let Phase::Running {
        screen: Screen::Why { invoice, fee, .. },
        ..
    } = &after.phase
    {
        prop_assert_eq!(invoice.fee(), Some(*fee));
    }
    let answered = match taken {
        Some(Answer::Invoice {
            ticket,
            invoice: Ok(invoice),
        }) => Some((*ticket, invoice)),
        _ => None,
    };
    let new = shown(after).filter(|&code| shown(before) != Some(code));
    prop_assert_eq!(new, answered.or(returned), "codes newly shown and answered");
    end_shown_only_from(taken, before, after)
}

#[expect(clippy::too_many_lines, reason = "one arm per request")]
fn sampled(mut ui: Ui, sample: Option<Point>) -> Result<(Ui, Option<Request>), TestCaseError> {
    if sample.is_some() {
        ui.model.note_activity(monotonic(ui.now));
    }
    let (touch, tapped) = ui.touch.sampled(&ui.model, sample);
    if sample.is_none() {
        prop_assert_eq!(touch, Touch::Up);
    }
    prop_assert!(tapped.is_none() || (sample.is_none() && ui.touch != Touch::Up));
    let Some(target) = tapped else {
        return Ok((Ui { touch, ..ui }, None));
    };
    let previous = ui.model.clone();
    let before = ui.model.phase.clone();
    let (model, request) = ui.model.tapped(target, ui.now);
    let ended = |since| given_up(since, ui.now);
    let (asked, setup, update, invoice) = match &request {
        None => (ui.asked, ui.setup, ui.update, ui.invoice),
        Some(request) => {
            prop_assert!(asks_from(request, &before), "{request:?} from {before:?}");
            match request {
                Request::Address => {
                    prop_assert!(ui.asked.is_none_or(ended), "asked again at {:?}", ui.now);
                    (Some(ui.now), ui.setup, ui.update, ui.invoice)
                }
                Request::Invoice { ticket, .. } => {
                    prop_assert_eq!(*ticket, previous.tickets);
                    (ui.asked, ui.setup, ui.update, Some((*ticket, ui.now)))
                }
                Request::Setup { .. } => {
                    prop_assert!(ui.setup.is_none_or(ended), "setup again at {:?}", ui.now);
                    (ui.asked, Some(ui.now), ui.update, ui.invoice)
                }
                Request::Update { .. } => {
                    let restart_ended = |since| restart_given_up(since, ui.now);
                    prop_assert!(
                        ui.update.is_none_or(restart_ended),
                        "update again at {:?}",
                        ui.now
                    );
                    (ui.asked, ui.setup, Some(ui.now), ui.invoice)
                }
                Request::Acknowledge(_)
                | Request::Activity { .. }
                | Request::BackToCurrency
                | Request::BackToWelcome
                | Request::BumpOnchain { .. }
                | Request::CancelSweepResolve
                | Request::ChooseCurrency(_)
                | Request::ChooseMode(_)
                | Request::ConfirmRunningBackup { .. }
                | Request::ConfirmSeedBackup(_)
                | Request::Create(_)
                | Request::CreateMerchantSeed
                | Request::EstimateFee { .. }
                | Request::FinishOnboarding
                | Request::ForceTakeover { .. }
                | Request::Import(_)
                | Request::Join { .. }
                | Request::ParseInvoice { .. }
                | Request::PreflightOnchainCustom { .. }
                | Request::PreflightOnchainTiers { .. }
                | Request::PrepareBolt11SendAll { .. }
                | Request::PrepareLnurl { .. }
                | Request::ReadBump { .. }
                | Request::ReadSeedForBackup { .. }
                | Request::ReadSweep { .. }
                | Request::RemovePin { .. }
                | Request::RemoveSweep { .. }
                | Request::ResolveSweep { .. }
                | Request::SaveSweep { .. }
                | Request::SaveTimeZone { .. }
                | Request::Scan { .. }
                | Request::Send { .. }
                | Request::SendOnchain { .. }
                | Request::SetBalanceDisplay { .. }
                | Request::SetCurrency { .. }
                | Request::SetMode { .. }
                | Request::SetPin { .. }
                | Request::SetQrOrientation { .. }
                | Request::SetSweepEnabled { .. }
                | Request::SkipPin
                | Request::StartFreshStore { .. }
                | Request::SweepNow { .. }
                | Request::UnlockSetup { .. }
                | Request::VerifyPin { .. } => (ui.asked, ui.setup, ui.update, ui.invoice),
            }
        }
    };
    let tickets = match request {
        Some(
            Request::Activity { .. }
            | Request::BumpOnchain { .. }
            | Request::EstimateFee { .. }
            | Request::Invoice { .. }
            | Request::ParseInvoice { .. }
            | Request::PreflightOnchainCustom { .. }
            | Request::PreflightOnchainTiers { .. }
            | Request::PrepareBolt11SendAll { .. }
            | Request::PrepareLnurl { .. }
            | Request::ReadBump { .. }
            | Request::ReadSweep { .. }
            | Request::RemovePin { .. }
            | Request::RemoveSweep { .. }
            | Request::ResolveSweep { .. }
            | Request::SaveSweep { .. }
            | Request::Send { .. }
            | Request::SendOnchain { .. }
            | Request::SetPin { .. }
            | Request::SetSweepEnabled { .. }
            | Request::SweepNow { .. }
            | Request::UnlockSetup { .. }
            | Request::VerifyPin { .. },
        ) => previous.tickets.next(),
        _ => previous.tickets,
    };
    prop_assert_eq!(model.tickets, tickets);
    // Spec 01, Screens: only the fee's rows explain it, only Code leaves the explanation, and
    // neither shows anything of an invoice at or past its stated expiry.
    let live = |code: &(Ticket, &Invoice)| ui.now < code.1.expires();
    let opened = shown(&previous)
        .filter(|_| target == Target::Fee && previous.preferences.mode == DeviceMode::Personal)
        .filter(|code| live(code) && code.1.fee().is_some());
    let returned = explaining(&previous)
        .filter(|_| target == Target::Button(Button::Code))
        .filter(live);
    if target == Target::Fee {
        prop_assert_eq!(explaining(&model), opened.or_else(|| explaining(&previous)));
        prop_assert_eq!(followed(&model), followed(&previous));
    } else if target == Target::Button(Button::Code) {
        prop_assert_eq!(explaining(&model), None);
        prop_assert_eq!(followed(&model), followed(&previous));
    } else {
        prop_assert_eq!(explaining(&model), explaining(&previous));
    }
    code_shown_only_from(None, returned, &previous, &model)?;
    Ok((
        Ui {
            model,
            touch,
            asked,
            setup,
            update,
            invoice,
            ..ui
        },
        request,
    ))
}

fn is_pay_confirm(model: &Model) -> bool {
    matches!(
        model.phase,
        Phase::Running {
            screen: Screen::Pay {
                pay: PayScreen::Confirm { .. },
                ..
            },
            ..
        }
    )
}

fn is_pay_parsing(model: &Model) -> bool {
    matches!(
        model.phase,
        Phase::Running {
            screen: Screen::Pay {
                pay: PayScreen::Parsing { .. },
                ..
            },
            ..
        }
    )
}

fn is_pay_preparing(model: &Model) -> bool {
    matches!(
        model.phase,
        Phase::Running {
            screen: Screen::Pay {
                pay: PayScreen::Preparing { .. },
                ..
            },
            ..
        }
    )
}

fn is_pay_onchain_loading(model: &Model) -> bool {
    matches!(
        model.phase,
        Phase::Running {
            screen: Screen::Pay {
                pay: PayScreen::Onchain(ref onchain),
                ..
            },
            ..
        } if matches!(
            onchain.stage,
            OnchainStage::Confirm {
                preflight: crate::onchain::ConfirmPreflight::Loading { .. },
                ..
            }
        )
    )
}

fn answered(ui: Ui, answer: Answer) -> Result<Ui, TestCaseError> {
    let address = matches!(answer, Answer::Address(_));
    let setup = ui.setup.filter(|_| !matches!(answer, Answer::Setup(_)));
    let update = ui.update.filter(|_| !matches!(answer, Answer::Update(_)));
    let before = ui.model.clone();
    let takes = takes(&answer, &before.clone().ticked(ui.now));
    let waited_on = takes.then(|| answer.clone());
    let (model, request) = ui.model.answered(answer, ui.now);
    if !takes {
        prop_assert_eq!(&model, &before, "an answer nothing waits for is dropped");
    }
    prop_assert!(explaining(&model).is_none_or(|code| explaining(&before) == Some(code)));
    code_shown_only_from(waited_on.as_ref(), None, &before, &model)?;
    let (tickets, setup, update) = match request {
        None => (before.tickets, setup, update),
        Some(Request::EstimateFee { ticket, .. }) => {
            prop_assert_eq!(ticket, before.tickets);
            prop_assert!(!is_pay_confirm(&before) && is_pay_confirm(&model));
            (before.tickets.next(), setup, update)
        }
        Some(Request::PrepareLnurl { ticket, .. }) => {
            prop_assert_eq!(ticket, before.tickets);
            prop_assert!(is_pay_parsing(&before) && is_pay_preparing(&model));
            (before.tickets.next(), setup, update)
        }
        Some(Request::PreflightOnchainTiers { ticket, .. }) => {
            prop_assert_eq!(ticket, before.tickets);
            prop_assert!(is_pay_parsing(&before) && is_pay_onchain_loading(&model));
            (before.tickets.next(), setup, update)
        }
        Some(request) => {
            prop_assert!(
                asks_from(&request, &before.phase),
                "{request:?} from an answer"
            );
            match request {
                Request::ReadBump { ticket, .. } | Request::ReadSweep { ticket, .. } => {
                    prop_assert_eq!(ticket, before.tickets);
                    (before.tickets.next(), setup, update)
                }
                Request::Scan { .. }
                | Request::SetBalanceDisplay { .. }
                | Request::SetQrOrientation { .. } => (before.tickets, setup, update),
                Request::Setup { .. } => (before.tickets, Some(ui.now), update),
                Request::UnlockSetup { ticket, .. } => {
                    prop_assert_eq!(ticket, before.tickets);
                    (before.tickets.next(), setup, update)
                }
                Request::Update { .. } => (before.tickets, setup, Some(ui.now)),
                _ => return Err(TestCaseError::fail(format!("{request:?} from an answer"))),
            }
        }
    };
    prop_assert_eq!(model.tickets, tickets);
    let asked = ui.asked.filter(|_| !address);
    Ok(Ui {
        model,
        asked,
        setup,
        update,
        ..ui
    })
}

fn reported(ui: Ui, report: Report) -> Result<Ui, TestCaseError> {
    let setup = ui.setup.filter(|_| {
        matches!(
            report,
            Report::Halted {
                on: Halt::LeaseHeld { .. } | Halt::Other | Halt::StoreNotFound,
                ..
            }
        )
    });
    let update = ui.update.filter(|_| {
        matches!(
            (&ui.model.phase, &report),
            (Phase::Halted { .. }, Report::Halted { .. })
                | (Phase::Running { .. }, Report::Running(_))
        )
    });
    let before = ui.model.clone();
    let running = matches!(report, Report::Running(_));
    let model = ui.model.reported(report, ui.now);
    code_shown_only_from(None, None, &before, &model)?;
    if running {
        prop_assert_eq!(end_shown(&model), end_shown(&before));
        prop_assert_eq!(explaining(&model), explaining(&before));
    }
    prop_assert_eq!(model.tickets, before.tickets);
    let asked = ui
        .asked
        .filter(|_| matches!(model.phase, Phase::Running { .. }));
    Ok(Ui {
        model,
        asked,
        setup,
        update,
        ..ui
    })
}

fn ticked(ui: Ui) -> Result<Ui, TestCaseError> {
    let before = ui.model.clone();
    let model = ui.model.ticked(ui.now);
    code_shown_only_from(None, None, &before, &model)?;
    prop_assert_eq!(model.tickets, before.tickets);
    if let Phase::Running {
        screen:
            Screen::Invoice {
                invoicing: Invoicing::Asking { ticket, since, .. },
                ..
            },
        ..
    } = model.phase
    {
        // Spec 01, Screens: the invoice screen waits only on its latest request, for 90 s.
        prop_assert_eq!(ui.invoice, Some((ticket, since)));
        prop_assert!(ui.now.0.saturating_sub(since.0) < INVOICE_WITHIN);
    }
    // Spec 01, Screens: at the stated expiry the code goes and the invoice is still followed.
    prop_assert!(shown(&model).is_none_or(|(_, invoice)| ui.now < invoice.expires()));
    prop_assert_eq!(followed(&model), followed(&before));
    prop_assert_eq!(end_shown(&model), end_shown(&before));
    if let Some((_, invoice)) = shown(&before) {
        prop_assert_eq!(shown(&model).is_some(), ui.now < invoice.expires());
    }
    // Spec 01, Screens: the explanation lasts until the same expiry, and no code follows it.
    if let Some((_, invoice)) = explaining(&before) {
        prop_assert_eq!(explaining(&model).is_some(), ui.now < invoice.expires());
        prop_assert_eq!(shown(&model), None);
    }
    prop_assert_eq!(&model.clone().ticked(ui.now), &model);
    let waiting = |since: Option<Time>| since.is_some_and(|since| !given_up(since, ui.now));
    prop_assert_eq!(waits_for_an_address(&model), waiting(ui.asked));
    let asking = matches!(
        model.phase,
        Phase::Halted {
            restart: Restart::Setup(Joining::Asking { .. }),
            ..
        }
    );
    prop_assert_eq!(asking, waiting(ui.setup));
    let updating = matches!(
        model.phase,
        Phase::Halted {
            restart: Restart::Update(Updating::Asking { .. }),
            ..
        } | Phase::Running {
            screen: Screen::Update {
                update: Updating::Asking { .. },
                ..
            },
            ..
        }
    );
    let restarting = ui
        .update
        .is_some_and(|since| !restart_given_up(since, ui.now));
    prop_assert_eq!(updating, restarting);
    if let Phase::Setup(Setup { back: false, .. }) = model.phase {
        // Spec 02, When setup opens: setup opened by the boot has no Back.
        let back = model.clone().tapped(Button::Back, ui.now);
        prop_assert_eq!(back, (model.clone(), None));
    }
    Ok(Ui { model, ..ui })
}

fn later(ui: Ui, gap: Duration) -> Ui {
    let now = Time(ui.now.0 + gap);
    Ui { now, ..ui }
}

fn step(ui: Ui, input: Input) -> Result<(Ui, Vec<Request>), TestCaseError> {
    let (ui, requests) = match input {
        Input::Answer(answer) => (answered(ui, answer)?, vec![]),
        Input::CameraFailed(error) => (
            Ui {
                model: ui.model.camera_failed(error),
                ..ui
            },
            vec![],
        ),
        Input::PinStatus(status) => {
            let mut ui = ui;
            ui.model.pin_status(status, monotonic(ui.now));
            (ui, vec![])
        }
        Input::Press(at) => {
            let (ui, request) = sampled(ui, Some(at))?;
            (ui, request.into_iter().collect())
        }
        Input::Release => {
            let (ui, request) = sampled(ui, None)?;
            (ui, request.into_iter().collect())
        }
        Input::Report(report) => (reported(ui, report)?, vec![]),
        Input::Scan(raw) => {
            let (model, request) = ui.model.scanned(raw, ui.now);
            (Ui { model, ..ui }, request.into_iter().collect())
        }
        Input::Tap(at) => {
            let (ui, pressed) = sampled(ui, Some(at))?;
            let (ui, released) = sampled(ticked(ui)?, None)?;
            (ui, pressed.into_iter().chain(released).collect())
        }
        Input::Wait => (ui, vec![]),
    };
    let mut ui = ticked(ui)?;
    ui.model.tick_mono(monotonic(ui.now));
    Ok((ui, requests))
}

/// The time since the image started, as the shell's monotonic clock would tell it.
fn monotonic(now: Time) -> Duration {
    now.0.saturating_sub(BOOT.0)
}

fn first(report: Report) -> Ui {
    let mut model = Model::new(Some(Network::Mutinynet), report, BOOT);
    model.pin_status(PinStatus::Unset, Duration::ZERO);
    Ui {
        model,
        touch: Touch::Up,
        now: BOOT,
        asked: None,
        setup: None,
        update: None,
        invoice: None,
    }
}

/// The fake node and the UI it backs, the fake's last report, and the time since the image
/// started.
struct Backed {
    fake: Fake,
    ui: Ui,
    last: Report,
    elapsed: Duration,
    /// The PIN status the UI last heard.
    fake_status: PinStatus,
}

/// One turn of the UI-only image's loops: the fake reports and answers, then the UI takes the
/// finger, and the fake takes the requests it makes.
fn turned(backed: Backed, (gap, input): (Duration, Input)) -> Result<Backed, TestCaseError> {
    let elapsed = backed.elapsed + gap;
    let (fake, report, answer) = backed.fake.at(elapsed);
    let fake_status = fake.pin_status();
    let mut ui = later(backed.ui, gap);
    if fake.pin_status() != backed.fake_status {
        ui.model.pin_status(fake.pin_status(), monotonic(ui.now));
    }
    let ui = if report == backed.last {
        ui
    } else {
        reported(ui, report.clone())?
    };
    let ui = match answer {
        None => ui,
        Some(answer) => answered(ui, answer)?,
    };
    let (ui, requests) = step(ui, input)?;
    let fake = requests
        .iter()
        .fold(fake, |fake, request| fake.asked(request, elapsed));
    Ok(Backed {
        fake,
        ui,
        last: report,
        elapsed,
        fake_status,
    })
}

fn scenario() -> impl Strategy<Value = Scenario> {
    prop::sample::select(Scenario::ALL.to_vec())
}

/// The UI once a tap has asked for ticket 0's invoice at `BOOT`.
fn asked() -> Result<Ui, TestCaseError> {
    let readings = Readings {
        held: None,
        offline: false,
        peers: 1,
        pending: Pending {
            closing: None,
            incoming: None,
            sending: None,
        },
        routing_paused: false,
        spendable: Sats(0),
        synced: None,
        uncounted: false,
    };
    let (receive, key, invoice) = (
        Point::new(83, 444),
        Point::new(160, 216),
        Point::new(263, 444),
    );
    let asked = [receive, key, invoice]
        .into_iter()
        .try_fold(first(Report::Running(readings)), |ui, at| {
            step(ui, Input::Tap(at)).map(|(ui, _)| ui)
        })?;
    prop_assert_eq!(asked.invoice, Some((Ticket(0), BOOT)));
    Ok(asked)
}

/// The UI showing ticket 0's invoice, made at `BOOT`.
fn showing() -> Result<Ui, TestCaseError> {
    let amount = Typed::try_from(Sats(20_000)).map_err(|_| TestCaseError::fail("untypable"))?;
    let answer = Answer::Invoice {
        ticket: Ticket(0),
        invoice: made(amount, Route::Jit, BOOT),
    };
    let (shown, _) = step(asked()?, Input::Answer(answer))?;
    prop_assert_eq!(followed(&shown.model), Some((Ticket(0), HASH)));
    Ok(shown)
}

fn while_shown() -> impl Strategy<Value = Vec<(Duration, Input)>> {
    let input = prop_oneof![
        3 => end_answer().prop_map(Input::Answer),
        3 => Just(Input::Wait),
        1 => input(),
    ];
    prop::collection::vec((gap(), input), 1..20)
}

/// `showing` once a tap on the fee under its code has asked why.
fn explained() -> Result<Ui, TestCaseError> {
    let (explained, _) = step(showing()?, Input::Tap(FEE))?;
    prop_assert!(
        explaining(&explained.model).is_some(),
        "{:?}",
        explained.model
    );
    Ok(explained)
}

/// On the fee's rows under the invoice's code, and on the explanation's button.
const FEE: Point = Point::new(160, 390);
const BUTTON: Point = Point::new(160, 444);

fn end_of(end: Result<Paid, NoPayment>) -> Input {
    Input::Answer(Answer::Invoiced {
        ticket: Ticket(0),
        payment_hash: HASH,
        end,
    })
}

fn ends(paid: u64, reason: &str) -> [Result<Paid, NoPayment>; 3] {
    [
        Err(NoPayment::Expired),
        Err(NoPayment::Node {
            reason: reason.into(),
        }),
        Ok(Paid::new(Msat(paid), Msat(1_000))),
    ]
}

/// `showing` once its stated expiry has passed and the screen has ticked since.
fn lapsed() -> Result<Ui, TestCaseError> {
    let (lapsed, _) = step(later(showing()?, EXPIRY), Input::Wait)?;
    let hidden = matches!(invoicing(&lapsed.model), Some(Invoicing::Lapsed { .. }));
    prop_assert!(hidden, "{:?}", lapsed.model);
    Ok(lapsed)
}

#[test]
fn each_end_shows_from_shown_from_explained_and_from_lapsed() -> Result<(), TestCaseError> {
    for from in [showing, explained, lapsed] {
        for end in ends(19_800_000, "offline") {
            let (ended, _) = step(from()?, end_of(end.clone()))?;
            prop_assert_eq!(end_shown(&ended.model), Some(end));
        }
    }
    Ok(())
}

#[test]
fn an_end_shown_outlives_every_later_end_report_and_tick() -> Result<(), TestCaseError> {
    let readings = Readings {
        held: None,
        offline: false,
        peers: 2,
        pending: Pending {
            closing: None,
            incoming: None,
            sending: None,
        },
        routing_paused: false,
        spendable: Sats(19_800),
        synced: Some(BOOT),
        uncounted: false,
    };
    for from in [showing, explained, lapsed] {
        for end in ends(19_800_000, "offline") {
            for next in ends(5_000_000, "no route") {
                let (ended, _) = step(from()?, end_of(end.clone()))?;
                [
                    (Duration::ZERO, end_of(next.clone())),
                    (
                        Duration::ZERO,
                        Input::Report(Report::Running(readings.clone())),
                    ),
                    (EXPIRY, Input::Wait),
                    (LATE_CLAIM, Input::Wait),
                    (Duration::ZERO, end_of(next)),
                ]
                .into_iter()
                .try_fold(ended, |ui, (gap, input)| {
                    let (ui, _) = step(later(ui, gap), input)?;
                    prop_assert_eq!(end_shown(&ui.model), Some(end.clone()));
                    Ok(ui)
                })?;
            }
        }
    }
    Ok(())
}

#[test]
fn the_explanation_returns_to_the_code_until_the_stated_expiry() -> Result<(), TestCaseError> {
    let (back, _) = step(explained()?, Input::Tap(BUTTON))?;
    let showing = showing()?;
    prop_assert_eq!(shown(&back.model), shown(&showing.model));
    let (lapsed, _) = step(later(explained()?, EXPIRY), Input::Wait)?;
    let hidden = matches!(invoicing(&lapsed.model), Some(Invoicing::Lapsed { .. }));
    prop_assert!(hidden, "{:?}", lapsed.model);
    [BUTTON, FEE, FEE].into_iter().try_fold(lapsed, |ui, at| {
        let (ui, _) = step(ui, Input::Tap(at))?;
        prop_assert_eq!(shown(&ui.model), None);
        prop_assert_eq!(explaining(&ui.model), None);
        Ok::<_, TestCaseError>(ui)
    })?;
    Ok(())
}

#[test]
fn parsed_onchain_with_amount_starts_tiered_preflight() -> Result<(), TestCaseError> {
    let model = crate::sample::samples()
        .into_iter()
        .find(|sample| sample.name == "pay-parsing")
        .expect("pay-parsing sample")
        .model;
    let parse_ticket = match &model.phase {
        Phase::Running {
            screen:
                Screen::Pay {
                    pay: PayScreen::Parsing { ticket, .. },
                    ..
                },
            ..
        } => *ticket,
        other => panic!("expected Parsing, got {other:?}"),
    };
    let ui = Ui {
        asked: None,
        invoice: None,
        model,
        now: crate::sample::NOW,
        setup: None,
        touch: Touch::Up,
        update: None,
    };
    let before_tickets = ui.model.tickets;
    let (ui, _) = step(
        ui,
        Input::Answer(Answer::Parsed {
            parsed: Ok(ParsedDestination::OnChain(ParsedOnchain {
                address: "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg".to_owned(),
                asked: Some(Sats(50_000)),
            })),
            ticket: parse_ticket,
        }),
    )?;
    prop_assert_eq!(ui.model.tickets, before_tickets.next());
    let loading = matches!(
        ui.model.phase,
        Phase::Running {
            screen: Screen::Pay {
                pay: PayScreen::Onchain(ref onchain),
                ..
            },
            ..
        } if matches!(
            onchain.stage,
            OnchainStage::Confirm {
                preflight: crate::onchain::ConfirmPreflight::Loading { .. },
                ..
            }
        )
    );
    prop_assert!(loading, "unexpected phase: {:?}", ui.model.phase);
    Ok(())
}

proptest! {
    #[test]
    fn behind_any_backer_every_step_keeps_the_screens_rules(
        report in report(),
        inputs in prop::collection::vec((gap(), input()), 1..120),
    ) {
        inputs.into_iter().try_fold(first(report), |ui, (gap, input)| {
            step(later(ui, gap), input).map(|(ui, _)| ui)
        })?;
    }

    /// The first invoice request's ticket is one the answers often carry, which few sequences
    /// from the boot get to.
    #[test]
    fn once_an_invoice_is_asked_for_every_step_keeps_the_screens_rules(
        inputs in prop::collection::vec(
            (gap(), prop_oneof![3 => invoice_answer().prop_map(Input::Answer), 1 => input()]),
            1..40,
        ),
    ) {
        inputs.into_iter().try_fold(asked()?, |ui, (gap, input)| {
            step(later(ui, gap), input).map(|(ui, _)| ui)
        })?;
    }

    #[test]
    fn once_an_invoice_shows_every_step_keeps_the_screens_rules(inputs in while_shown()) {
        inputs.into_iter().try_fold(showing()?, |ui, (gap, input)| {
            step(later(ui, gap), input).map(|(ui, _)| ui)
        })?;
    }

    #[test]
    fn once_a_fee_is_explained_every_step_keeps_the_screens_rules(inputs in while_shown()) {
        inputs.into_iter().try_fold(explained()?, |ui, (gap, input)| {
            step(later(ui, gap), input).map(|(ui, _)| ui)
        })?;
    }

    #[test]
    fn behind_the_fake_node_every_step_keeps_the_screens_rules(
        scenario in scenario(),
        touches in prop::collection::vec((gap(), touch()), 1..200),
    ) {
        let (fake, report, _) = Fake::new(scenario, BOOT).at(Duration::ZERO);
        let backed = Backed { fake, ui: first(report.clone()), last: report, elapsed: Duration::ZERO, fake_status: PinStatus::Unset };
        touches.into_iter().try_fold(backed, turned)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Spec 01, Rendering and backer boundary: a model gives one frame, whatever it held, and
    /// the region a pass sends holds every pixel that changed.
    #[test]
    fn every_model_a_sequence_reaches_draws_the_same_frame_over_any_other(
        report in report(),
        inputs in prop::collection::vec(
            (gap(), input(), prop::bool::weighted(0.05), prop::option::of(any::<u8>())),
            1..40,
        ),
    ) {
        let mut shown = Frame::new();
        let mut frames = Frames::default();
        let mut on_panel: Option<Model> = None;
        let mut latest: Option<Vec<u8>> = None;
        inputs.into_iter().try_fold(first(report), |ui, (gap, input, slept, preview)| {
            let previous = ui.model.clone();
            let (ui, _) = step(later(ui, gap), input)?;
            let mut fresh = Frame::new();
            draw(&ui.model, &mut shown);
            draw(&ui.model, &mut fresh);
            prop_assert_eq!(shown.raw_pixels(), fresh.raw_pixels());
            if previous.same_shown(&ui.model) {
                let mut before = Frame::new();
                draw(&previous, &mut before);
                prop_assert_eq!(before.raw_pixels(), fresh.raw_pixels());
            }
            latest = if ui.model.is_camera_open() {
                preview
                    .map(|luma| vec![luma; PREVIEW_PIXELS])
                    .or_else(|| latest.take())
            } else {
                None
            };
            if slept {
                frames.invalidate();
            }
            let was = frames.sent().clone();
            let rendered = render(
                &mut frames,
                on_panel.as_ref(),
                &ui.model,
                preview.is_some(),
                check::blit(latest.as_deref()),
            );
            if matches!(rendered, Rendered::Redrawn(_)) {
                on_panel = Some(ui.model.clone());
            }
            let sent = check::region(rendered);
            let full = check::fresh(&ui.model, latest.as_deref());
            prop_assert_eq!(frames.sent(), &full);
            prop_assert!(check::covers(sent, &full, &was), "{:?} from {:?}", sent, previous);
            Ok(ui)
        })?;
    }
}
