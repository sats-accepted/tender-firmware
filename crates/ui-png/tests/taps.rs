//! Spec 01, UI-only image and frame dumps: a script of taps drives the screens on the host, and the
//! frame after each tap matches its golden.

use core::time::Duration;
use std::error::Error;

use tender_fw_ui::{
    Answer, Frame, Model, Point, Request, Time, Touch, draw, sample_address, samples,
};

mod common;

/// Each tap's point in panel coordinates and the golden the frame after it matches.
const SCRIPT: [(Point, &str); 8] = [
    (Point::new(83, 444), "amount-empty"),
    (Point::new(160, 444), "receive"),
    (Point::new(160, 200), "receive"),
    (Point::new(160, 444), "status-running"),
    (Point::new(284, 72), "settings"),
    (Point::new(160, 104), "activity-asking"),
    (Point::new(160, 444), "settings"),
    (Point::new(160, 444), "status-running"),
];

/// The model after a press and a release at `at`, an address request answered with the sample's.
fn tapped(model: Model, at: Point) -> Model {
    let (touch, _) = Touch::Up.sampled(&model, Some(at));
    match touch.sampled(&model, None) {
        (_, None) => model,
        (_, Some(button)) => match model.tapped(button, Time(Duration::ZERO)) {
            (
                model,
                None
                | Some(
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
                    | Request::Invoice { .. }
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
                    | Request::Setup { .. }
                    | Request::SkipPin
                    | Request::StartFreshStore { .. }
                    | Request::SweepNow { .. }
                    | Request::UnlockSetup { .. }
                    | Request::Update { .. }
                    | Request::VerifyPin { .. },
                ),
            ) => model,
            (model, Some(Request::Address)) => {
                model
                    .answered(Answer::Address(sample_address()), Time(Duration::ZERO))
                    .0
            }
        },
    }
}

/// From an invoice that charges a fee: on its code, on its fee, then back to the code.
const WHY: [(Point, &str); 3] = [
    (Point::new(160, 200), "invoice-jit"),
    (Point::new(160, 390), "invoice-why"),
    (Point::new(160, 444), "invoice-jit"),
];

#[test]
fn a_script_of_taps_goes_to_the_receive_and_settings_screens_and_back() -> Result<(), Box<dyn Error>>
{
    followed("status-running", &SCRIPT, "tap")
}

#[test]
fn a_script_of_taps_asks_why_there_is_a_fee_and_returns() -> Result<(), Box<dyn Error>> {
    followed("invoice-jit", &WHY, "why-tap")
}

#[test]
fn merchant_more_five_rows_and_back_do_not_overlap() {
    let model = samples()
        .into_iter()
        .find(|s| s.name == "more-merchant-backup-needed")
        .expect("sample more-merchant-backup-needed")
        .model;
    let at = |x, y| {
        let point = Point::new(x, y);
        let (touch, _) = Touch::Up.sampled(&model, Some(point));
        touch.sampled(&model, None).1
    };
    assert_eq!(
        at(160, 104),
        Some(tender_fw_ui::Target::Button(tender_fw_ui::Button::Mode(
            tender_fw_ui::DeviceMode::Merchant
        )))
    );
    assert_eq!(
        at(83, 164),
        Some(tender_fw_ui::Target::Button(
            tender_fw_ui::Button::Currency(tender_fw_ui::Currency::Sats)
        ))
    );
    assert_eq!(
        at(235, 164),
        Some(tender_fw_ui::Target::Button(
            tender_fw_ui::Button::AutoSweep
        ))
    );
    assert_eq!(
        at(83, 224),
        Some(tender_fw_ui::Target::Button(tender_fw_ui::Button::TimeZone))
    );
    assert_eq!(
        at(235, 224),
        Some(tender_fw_ui::Target::Button(tender_fw_ui::Button::FlipQr(
            tender_fw_ui::QrOrientation::Normal
        )))
    );
    assert_eq!(
        at(83, 284),
        Some(tender_fw_ui::Target::Button(tender_fw_ui::Button::Deposit))
    );
    assert_eq!(
        at(235, 284),
        Some(tender_fw_ui::Target::Button(
            tender_fw_ui::Button::HideBalance(tender_fw_ui::BalanceDisplay::Shown)
        ))
    );
    assert_eq!(
        at(160, 344),
        Some(tender_fw_ui::Target::Button(
            tender_fw_ui::Button::BackUpSeed
        ))
    );
    assert_eq!(
        at(160, 444),
        Some(tender_fw_ui::Target::Button(tender_fw_ui::Button::Back))
    );
}

/// Taps through `script` from the sample `from`, comparing the frame after each with its golden.
fn followed(from: &str, script: &[(Point, &str)], actual: &str) -> Result<(), Box<dyn Error>> {
    let from = samples()
        .into_iter()
        .find(|sample| sample.name == from)
        .ok_or("no such sample")?;
    let mut frame = Frame::new();
    let failures = script
        .iter()
        .enumerate()
        .scan(from.model, |model, (step, &(at, golden))| {
            *model = tapped(model.clone(), at);
            draw(model, &mut frame);
            Some(common::compared(
                &frame,
                golden,
                &format!("{actual}-{step}"),
            ))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{failures:#?}\ncompare tests/golden/{actual}-<step>.actual.png"
    );
    Ok(())
}
