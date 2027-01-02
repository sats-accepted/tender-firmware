//! Specs 01, 02, 03, 04, 05 and 06: the user interface's pure core. A view model and the screens
//! drawn from it into a 320x480 RGB565 frame, the same on the host and on the device.

mod activity;
mod address;
mod amount;
mod amount_entry;
mod battery;
mod boundary;
mod bump;
mod button;
mod camera;
mod causes;
mod diagnostic;
pub mod dump;
mod fake;
mod frame;
mod invoice;
mod keyboard;
mod layout;
#[cfg(test)]
mod machine;
mod mode;
mod model;
mod onboarding;
mod onchain;
mod pay;
mod pin;
mod rate;
mod receive;
mod recovery;
mod remote;
mod render;
mod reveal;
mod sample;
mod seed;
mod settings;
mod setup;
mod sleep;
mod spinner;
mod status;
mod style;
mod support_email_validate;
mod sweep;
mod target;
mod text;
mod time_zone;
mod touch;
mod update;
mod updater;
mod welcome;

pub use activity::{
    ACTIVITY_PAGE_CAP, ActivityCursor, ActivityItem, ActivityPage, ActivityScreen, ActivityStatus,
    CURSOR_MAX, CloseState, Closing, CursorRefused, List, LnSendState, PageTooLarge, SignedMsat,
    Trail, Txid,
};
pub use address::{Address, ParseAddressError};
pub use amount::{Msat, PositiveSats, Sats};
pub use amount_entry::{Entry, LocalRate, Offer, Typed, Untypable};
pub use battery::{
    Axp2101Regs, Battery, BatteryPercent, ChargeState, PercentOverFull, PollFailure, PowerPoll,
    PowerReading, battery_asleep,
};
pub use boundary::{
    Answer, ClosingHold, Elsewhere, Filled, Halt, InvalidInvoice, NoActivity, NoAddress, NoBackup,
    NoCreate, NoInvoice, NoJoin, NoPayment, NoRecovery, NoSave, NoScan, NoStore, NoUpdate, Paid,
    Pending, PendingClosing, ROOM, Readings, Reason, Recovery, Report, Request, Ticket, Unsent,
    Withheld,
};
pub use bump::{
    BUMP_WAIT_TIMEOUT, BumpAnswer, BumpInfo, BumpOrigin, BumpReadAnswer, BumpScreen, BumpTarget,
    BumpedPayment, NoBump, estimated_new_fee,
};
pub use button::{Bar, Button};
pub use camera::{
    DecodedPayload, PREVIEW_PIXELS, PREVIEW_TOP, ROI_SIZE, classify_qr_payload, copy_center_roi_y,
    downscale_preview_y,
};
pub use causes::chain;
pub use diagnostic::{
    DiagnosticCode, DiagnosticSnapshot, DiagnosticsContext, HeapStats, SupportEmail,
    SupportEmailError,
};
pub use embedded_graphics::prelude::Point;
pub use fake::{Fake, Scenario, same};
pub use frame::{BePacker, Frame, HEIGHT, PIXELS, Region, WIDTH};
pub use invoice::{INVOICE_MAX, Invoice, InvoiceText, PaymentHash};
pub use mode::{
    BalanceDisplay, Currency, DeviceMode, Preference, Preferences, QrOrientation, UnknownCode,
};
pub use model::{Invoicing, Kept, Model, Network, Phase, Receive, Screen, Step, Synced, Time};
pub use onboarding::{Onboarding, OnboardingStep};
pub use onchain::{
    ConfirmPreflight, CustomQuote, DecimalRateEntry, FeeTier, NoPreflight, Onchain, OnchainAmount,
    OnchainDuplicate, OnchainFailReason, OnchainOrder, OnchainSendId, OnchainStage, ParsedOnchain,
    QuotedRate, SatPerKvb, TierOutcome, TierQuote, TiersQuote,
};
pub use pay::{
    CameraError, CameraFail, ConfirmLnurl, ConfirmTarget, EstimateTarget, FeeEstimate,
    LightningSendAmount, NoParse, NoPrepare, NoSend, PAY_TARGET_MAX, ParseOrigin,
    ParsedDestination, ParsedInvoice, ParsedLnurl, PayScreen, PayTargetText, PrepareBack,
    PrepareKind, PreparedLightningQuote, SCAN_TEXT_MAX, ScanText, ScanTextError, SendAmountTarget,
    SendConsent, SendFailReason, SendFee, SentPayment, UnsupportedMethod, default_routing_fee,
    draw_roi_guide,
};
pub use pin::{
    GatedAction, IDLE_LOCK_TIMEOUT, NoPin, Pin, PinDone, PinEntry, PinEpoch, PinOutcome, PinScreen,
    PinSetting, PinStatus, PinUnlock, SETUP_UNLOCK_WITHIN, SetStep, SetupGate, UnlockNotice,
    UnlockStage, Unlocked,
};
pub use rate::{
    CurrencyQuote, FiatAmount, FiatApprox, FiatQuote, RateFreshness, RateTable, sats_to_fiat,
};
pub use remote::Permission;
pub use render::{Rendered, render};
pub use reveal::SeedReveal;
pub use sample::{Sample, address as sample_address, samples};
pub use sleep::{PowerTransition, ScreenPower, TouchStep};
pub use spinner::Spinner;
pub use sweep::{
    NoSweep, SWEEP_RESOLVE_WITHIN, SWEEP_TARGET_MAX, SweepChanged, SweepConfig, SweepNotice,
    SweepPreview, SweepSaveKind, SweepScreen, SweepTargetText, SweepUiReason, SweepUiStatus,
};
pub use target::Target;
pub use time_zone::{TzOffset, TzRefused};
pub use touch::Touch;
pub use update::{Frames, Slot, TransferQueue, Update, stream_double_buffered};
pub use updater::{
    CONFIRM_WITHIN, Choice, Confirm, Found, Installing, Read, Stage, Updater, draw as draw_updater,
    samples as updater_samples, update as update_updater,
};

use model::{ANSWER_WITHIN, Restart};
use recovery::Recovering;
use settings::Updating;
use setup::Joining;

/// Draws the model's screen, and its button, over the whole frame.
#[expect(clippy::too_many_lines, reason = "one arm per screen")]
pub fn draw(model: &Model, frame: &mut Frame) {
    let network = model
        .network
        .map_or_else(String::new, |network| network.to_string());
    let body = layout::screen(&network, Bar::on(model), frame);
    if let Some(battery) = model.battery {
        layout::draw_battery(battery, &network, frame);
    }
    match &model.phase {
        Phase::Halted {
            restart: Restart::Support { snapshot, .. },
            ..
        }
        | Phase::Running {
            screen: Screen::Support { snapshot, .. },
            ..
        } => {
            if let Some(email) = &model.support_email {
                let _ = diagnostic::draw_support(snapshot, email, frame);
            }
        }
        Phase::Halted {
            restart: Restart::Confirming { recovery, .. },
            ..
        } => recovery.draw_warning(model.support_email.is_some(), body, frame),
        Phase::Halted {
            restart: Restart::PinUnlock { unlock, .. },
            ..
        }
        | Phase::SeedLocked(unlock) => unlock.draw(body, frame),
        Phase::Halted {
            restart:
                Restart::Recovering {
                    state: state @ Recovering::Asking { .. },
                    ..
                },
            ..
        } => state.draw_restarting(frame),
        Phase::Halted {
            restart: Restart::Setup(restart @ Joining::Asking { .. }),
            ..
        } => setup::draw_joining(restart, body, frame),
        Phase::Halted {
            restart: Restart::Update(update @ Updating::Asking { .. }),
            ..
        }
        | Phase::Running {
            screen: Screen::Update { update, .. },
            ..
        } => update.draw(body, frame),
        Phase::Halted {
            error, on, restart, ..
        } => {
            let why = match restart {
                Restart::Confirming { .. }
                | Restart::Idle
                | Restart::PinUnlock { .. }
                | Restart::Setup(Joining::Asking { .. })
                | Restart::Support { .. } => None,
                Restart::Recovering { state, .. } => {
                    state.why().map(|why| format!("asking to recover: {why}"))
                }
                Restart::Setup(Joining::Failed { error }) => {
                    Some(format!("asking for setup: {}", chain(error)))
                }
                Restart::Setup(Joining::Unanswered) => Some(format!(
                    "asking for setup: no answer from the board in {} s",
                    ANSWER_WITHIN.as_secs()
                )),
                Restart::Update(update) => update
                    .why()
                    .map(|why| format!("asking for the updater: {why}")),
            };
            let support = model.support_email.is_some() && restart.shows_support();
            if on.recovery().is_some() {
                recovery::draw_halted(*on, why.as_deref(), support, body, frame);
            } else {
                let shown = why.map_or_else(|| error.clone(), |why| format!("{error}; {why}"));
                status::halted(&shown, support, body, frame);
            }
        }
        Phase::Running {
            screen: Screen::Activity { activity, .. },
            ..
        } => activity.draw(body, model.time_zone, frame),
        Phase::Running {
            screen: Screen::Amount { entry, local, .. },
            ..
        } => amount_entry::draw_entry(*entry, *local, frame),
        Phase::Running {
            screen: Screen::Bump { bump, .. },
            ..
        } => bump.draw(body, frame),
        Phase::Running {
            screen: Screen::Invoice { invoicing, .. },
            ..
        } => {
            receive::draw_invoice(invoicing, model.preferences.mode, body, frame);
            if model.preferences.mode == DeviceMode::Merchant
                && model.preferences.qr == QrOrientation::Flipped
                && matches!(
                    invoicing,
                    Invoicing::Shown { .. } | Invoicing::Received { .. }
                )
            {
                frame.rotate_180_rows(
                    (layout::RULE + 1).unsigned_abs(),
                    button::AREA.top_left.y.unsigned_abs(),
                );
            }
        }
        Phase::Running {
            screen: Screen::Pay { pay, .. },
            ..
        } => pay::draw(pay, body, frame),
        Phase::Running {
            screen: Screen::Pin { pin, .. },
            ..
        } => pin.draw(body, model.session.mandatory, frame),
        Phase::Running {
            screen: Screen::Receive { receive, amount },
            ..
        } => receive::draw(receive, *amount, body, frame),
        Phase::Running {
            screen: Screen::Why { fee, .. },
            ..
        } => receive::draw_why(*fee, body, frame),
        Phase::Running {
            screen: Screen::Setup { setup, .. },
            ..
        }
        | Phase::Setup(setup) => setup::draw(setup, body, frame),
        Phase::Onboarding(onboarding) => onboarding.draw(body, model.session.mandatory, frame),
        Phase::Seed(seed) => seed::draw(seed, body, frame),
        Phase::SetupLocked(gate) => gate.draw(body, frame),
        Phase::Running {
            screen: Screen::SeedBackup { reveal, .. },
            ..
        } => reveal.draw(body, frame),
        Phase::Running {
            screen: Screen::Settings(_),
            ..
        } => settings::draw(
            model.preferences.mode,
            model.session.guards(),
            model.backup_needed,
            frame,
        ),
        Phase::Running {
            screen: Screen::More(_),
            ..
        } => settings::draw_more(
            model.preferences,
            model.backup_needed,
            model.sweep_configured,
            frame,
        ),
        Phase::Running {
            screen: Screen::Sweep { sweep, .. },
            ..
        } => sweep.draw(model.preferences.mode, body, frame),
        Phase::Running {
            screen: Screen::Choosing { choosing, .. },
            ..
        } => choosing.draw(body, frame),
        Phase::Running {
            screen: Screen::TimeZone { offset, now, .. },
            ..
        } => time_zone::draw(*offset, *now, frame),
        Phase::Running {
            age,
            readings,
            screen: Screen::Status(_),
        } => status::running(
            readings,
            *age,
            model.preferences,
            model.support_email.is_some(),
            frame,
        ),
        Phase::Starting { spinner, step } => status::starting(*step, *spinner, frame),
        Phase::Welcome(error) => welcome::draw(error.as_ref(), body, frame),
    }
}
