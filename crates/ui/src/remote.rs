//! Spec 05, Permissions: what a script on the console may see of the screens and tap on them.

use embedded_graphics::prelude::Point;

use crate::button::Button;
use crate::keyboard::Key;
use crate::model::{Model, Network, Phase, Restart, Screen};
use crate::onchain::Onchain;
use crate::pay::PayScreen;
use crate::pin::{GatedAction, PinDone, PinScreen, SetStep};
use crate::setup::{Networks, Setup, View};
use crate::target::Target;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Permission {
    Open,
    Withheld,
}

impl Model {
    /// Whether a script may have the frame that shows this model.
    #[must_use]
    pub const fn capture(&self) -> Permission {
        match &self.phase {
            Phase::Halted {
                restart: Restart::Idle(_) | Restart::Setup(_) | Restart::Update { .. },
                ..
            } => Permission::Open,
            Phase::Halted {
                restart: Restart::PinUnlock(_),
                ..
            } => on_network(self.network),
            Phase::Running { screen, .. } => capture_running(self.network, screen),
            Phase::Seed(_) | Phase::Setup(_) | Phase::SetupLocked(_) | Phase::Starting { .. } => {
                Permission::Withheld
            }
        }
    }

    /// Whether a script may give this model a scanned payload: on the send flow's camera screen
    /// alone.
    #[must_use]
    pub const fn scan_permission(&self) -> Permission {
        match &self.phase {
            Phase::Running {
                screen:
                    Screen::Pay {
                        pay: PayScreen::Camera { started: _ },
                        kept: _,
                    },
                ..
            } => on_network(self.network),
            Phase::Halted { .. }
            | Phase::Running { .. }
            | Phase::Seed(_)
            | Phase::Setup(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. } => Permission::Withheld,
        }
    }

    /// Whether a script may press or release at `point`, on what this model's screen has there.
    #[must_use]
    pub fn act(&self, point: Point) -> Permission {
        match &self.phase {
            Phase::Running { screen, .. } => match act_running(self.network, screen) {
                Permission::Open => Target::at(self, point)
                    .map_or(Permission::Open, |target| on(self.network, screen, target)),
                Permission::Withheld => Permission::Withheld,
            },
            Phase::Halted { .. }
            | Phase::Seed(_)
            | Phase::Setup(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. } => Permission::Withheld,
        }
    }
}

/// Exhaustive network match so a future network variant fails to compile until decided; an unknown
/// network is not known to be a test one.
const fn on_network(network: Option<Network>) -> Permission {
    match network {
        None => Permission::Withheld,
        Some(Network::Mutinynet | Network::Regtest) => Permission::Open,
    }
}

/// Every field is named, so that a new one has to be decided here.
const fn capture_running(network: Option<Network>, screen: &Screen) -> Permission {
    match screen {
        Screen::Activity {
            activity: _,
            kept: _,
        } => on_network(network),
        Screen::Amount { amount: _, kept: _ }
        | Screen::Invoice {
            invoicing: _,
            kept: _,
        }
        | Screen::Receive {
            receive: _,
            amount: _,
        }
        | Screen::Settings(_)
        | Screen::Status(_)
        | Screen::Update { update: _, kept: _ }
        | Screen::Why {
            ticket: _,
            invoice: _,
            fee: _,
            kept: _,
        } => Permission::Open,
        Screen::Pay { pay, kept: _ } => match pay {
            PayScreen::Camera { started: _ } => Permission::Withheld,
            PayScreen::Onchain(onchain) => {
                let Onchain {
                    payee: _,
                    parse_ticket: _,
                    stage: _,
                } = &**onchain;
                on_network(network)
            }
            PayScreen::CameraFailed { reason: _ }
            | PayScreen::Confirm {
                amount: _,
                entered: _,
                entered_at: _,
                expired: _,
                fee_estimate: _,
                fee_ticket: _,
                invoice: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
            }
            | PayScreen::Parsing {
                asked: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::SendAmount {
                amount: _,
                invoice: _,
                parse_ticket: _,
            }
            | PayScreen::SendFailed {
                amount: _,
                entered: _,
                entered_at: _,
                failure: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                ticket: _,
            }
            | PayScreen::Sending {
                amount: _,
                entered: _,
                entered_at: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::Sent { amount: _, fee: _ } => on_network(network),
        },
        Screen::Pin { pin, kept: _ } => pin_screen(network, pin),
        Screen::Setup { setup, kept: _ } => wifi(setup),
    }
}

const fn act_running(network: Option<Network>, screen: &Screen) -> Permission {
    match screen {
        Screen::Activity {
            activity: _,
            kept: _,
        } => on_network(network),
        Screen::Amount { amount: _, kept: _ }
        | Screen::Invoice {
            invoicing: _,
            kept: _,
        }
        | Screen::Receive {
            receive: _,
            amount: _,
        }
        | Screen::Settings(_)
        | Screen::Status(_)
        | Screen::Why {
            ticket: _,
            invoice: _,
            fee: _,
            kept: _,
        } => Permission::Open,
        Screen::Pay { pay, kept: _ } => match pay {
            PayScreen::Onchain(onchain) => {
                let Onchain {
                    payee: _,
                    parse_ticket: _,
                    stage: _,
                } = &**onchain;
                on_network(network)
            }
            PayScreen::Camera { started: _ }
            | PayScreen::CameraFailed { reason: _ }
            | PayScreen::Confirm {
                amount: _,
                entered: _,
                entered_at: _,
                expired: _,
                fee_estimate: _,
                fee_ticket: _,
                invoice: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
            }
            | PayScreen::Parsing {
                asked: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::SendAmount {
                amount: _,
                invoice: _,
                parse_ticket: _,
            }
            | PayScreen::SendFailed {
                amount: _,
                entered: _,
                entered_at: _,
                failure: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                ticket: _,
            }
            | PayScreen::Sending {
                amount: _,
                entered: _,
                entered_at: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::Sent { amount: _, fee: _ } => on_network(network),
        },
        Screen::Pin { pin, kept: _ } => pin_screen(network, pin),
        Screen::Setup { setup, kept: _ } => wifi(setup),
        Screen::Update { update: _, kept: _ } => Permission::Withheld,
    }
}

/// The PIN screens, which only a test network's may be seen or tapped.
const fn pin_screen(network: Option<Network>, pin: &PinScreen) -> Permission {
    match pin {
        PinScreen::Done {
            kind: PinDone::Failed(_) | PinDone::OutcomeUnknown | PinDone::Removed | PinDone::Set,
        }
        | PinScreen::Manage
        | PinScreen::RemoveConfirm {
            entered_at: _,
            ready: _,
        }
        | PinScreen::Removing {
            since: _,
            spinner: _,
            ticket: _,
        }
        | PinScreen::Set {
            entry: _,
            mismatched: _,
            step:
                SetStep::Confirm { first: _ }
                | SetStep::EnterNew
                | SetStep::Saving {
                    since: _,
                    spinner: _,
                    ticket: _,
                },
        }
        | PinScreen::Unlock {
            action:
                GatedAction::ManagePin | GatedAction::Send | GatedAction::Update | GatedAction::Wifi,
            unlock: _,
        } => on_network(network),
    }
}

/// Wi-Fi opened from the menu screen: its list is open, what a choice or Scan QR leads to is not.
const fn wifi(Setup { networks, view }: &Setup) -> Permission {
    match view {
        View::Networks => match networks {
            Networks::Asking {
                since: _,
                spinner: _,
            }
            | Networks::Failed { error: _ }
            | Networks::Found(_)
            | Networks::Unanswered => Permission::Open,
        },
        View::Camera
        | View::CameraFailed { reason: _ }
        | View::Joining(_)
        | View::Name(_)
        | View::Password(_) => Permission::Withheld,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per permission, every button listed"
)]
const fn on(network: Option<Network>, screen: &Screen, target: Target) -> Permission {
    match (screen, target) {
        // The sixth digit here restarts into the updater, which a script may not do (spec 05).
        (Screen::Pin { pin, .. }, Target::Key(_))
            if matches!(
                &**pin,
                PinScreen::Unlock {
                    action: GatedAction::Update,
                    ..
                }
            ) =>
        {
            Permission::Withheld
        }
        (
            Screen::Activity { .. },
            Target::ActivityRow(_)
            | Target::Button(Button::Next | Button::Prev)
            | Target::TimeFormat,
        )
        | (
            Screen::Pay { .. },
            Target::Button(
                Button::Back
                | Button::Cancel
                | Button::Next
                | Button::Pay
                | Button::PayRate(_)
                | Button::ScanAgain
                | Button::SendAll
                | Button::SendAnyway
                | Button::TryAgain,
            )
            | Target::Key(Key::Backspace | Key::Char(_)),
        )
        | (
            Screen::Pin { .. },
            Target::Button(
                Button::Back
                | Button::Cancel
                | Button::ChangePin
                | Button::Remove
                | Button::RemovePin,
            )
            | Target::Key(Key::Backspace | Key::Char(_)),
        )
        | (Screen::Settings(_), Target::Button(Button::Activity | Button::Pin))
        | (Screen::Status(_), Target::Button(Button::Send)) => on_network(network),
        (Screen::Settings(_), Target::Button(Button::Wifi))
        | (Screen::Status(_), Target::Button(Button::Settings))
        | (
            _,
            Target::Button(
                Button::Address
                | Button::Back
                | Button::Code
                | Button::Invoice
                | Button::More
                | Button::Receive
                | Button::Scan,
            )
            | Target::Fee
            | Target::Key(Key::Backspace | Key::Char(_)),
        ) => Permission::Open,
        (
            _,
            Target::ActivityRow(_)
            | Target::Button(
                Button::Activity
                | Button::Cancel
                | Button::ChangePin
                | Button::Create
                | Button::Import
                | Button::Install
                | Button::Join
                | Button::Networks
                | Button::Next
                | Button::Pay
                | Button::PayRate(_)
                | Button::Pin
                | Button::Prev
                | Button::Remove
                | Button::RemovePin
                | Button::Restore
                | Button::ScanAgain
                | Button::ScanQr
                | Button::Send
                | Button::SendAll
                | Button::SendAnyway
                | Button::Settings
                | Button::TryAgain
                | Button::TwelveWords
                | Button::TwentyFourWords
                | Button::Update
                | Button::Wifi
                | Button::Written,
            )
            | Target::Key(Key::Layer | Key::Shift | Key::Show | Key::Space)
            | Target::Letter(_)
            | Target::Offered(_)
            | Target::Other
            | Target::Row(_)
            | Target::TimeFormat
            | Target::Word(_),
        ) => Permission::Withheld,
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;
    use std::collections::BTreeSet;

    use tender_fw_seed::words::Letter;

    use super::Permission::{Open, Withheld};
    use super::*;
    use crate::boundary::Request;
    use crate::frame::{HEIGHT, WIDTH};
    use crate::model::Kept;
    use crate::model::Time;
    use crate::pin::{PinSession, PinStatus, SetupGate, prompt};
    use crate::sample::samples;

    fn points() -> impl Iterator<Item = Point> {
        (0..HEIGHT.cast_signed()).step_by(8).flat_map(|y| {
            (0..WIDTH.cast_signed())
                .step_by(8)
                .map(move |x| Point::new(x, y))
        })
    }

    /// Each setup screen of the boot's samples, as a person reaches it from the running status
    /// screen.
    fn opened_by_hand() -> impl Iterator<Item = (&'static str, Model)> {
        let base = samples()
            .into_iter()
            .find(|sample| sample.name == "setup-by-hand")
            .unwrap()
            .model;
        samples().into_iter().filter_map(move |sample| {
            let Phase::Setup(boots) = sample.model.phase else {
                return None;
            };
            let mut model = base.clone();
            let Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            } = &mut model.phase
            else {
                panic!("{model:?}");
            };
            *setup = boots;
            Some((sample.name, model))
        })
    }

    /// What of the model's screen a script may tap, `blank` for a point that lands on nothing.
    fn open(model: &Model) -> String {
        points()
            .filter(|&point| model.act(point) == Open)
            .map(|point| match Target::at(model, point) {
                None => "blank".to_owned(),
                Some(Target::Button(button)) => format!("{button:?}"),
                Some(Target::Key(_)) => "key".to_owned(),
                Some(other) => format!("{other:?}"),
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one entry per sample screen")]
    fn each_sample_screen_has_its_permissions() {
        let found: Vec<_> = samples()
            .into_iter()
            .map(|sample| (sample.name, sample.model.capture(), open(&sample.model)))
            .collect();
        let expected = [
            ("status-starting", Withheld, ""),
            ("status-running", Open, "Receive Send Settings blank"),
            ("status-held", Open, "Receive Send Settings blank"),
            ("status-never-synced", Open, "Receive Send Settings blank"),
            ("status-supply", Open, "Receive Send Settings blank"),
            ("status-battery-charging", Open, "Receive Send Settings blank"),
            ("status-battery-discharging", Open, "Receive Send Settings blank"),
            ("status-battery-low", Open, "Receive Send Settings blank"),
            ("status-battery-unknown-pct", Open, "Receive Send Settings blank"),
            ("status-halted", Open, ""),
            ("receive", Open, "Back blank"),
            ("receive-failed", Open, "Back blank"),
            ("receive-asking", Open, "Back blank"),
            ("receive-unanswered", Open, "Back blank"),
            ("settings", Open, "Activity Back Pin Wifi blank"),
            ("activity-asking", Open, "Back blank"),
            ("activity-list", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(3) ActivityRow(4) Back Next TimeFormat blank"),
            ("activity-list-utc", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(3) ActivityRow(4) Back Next TimeFormat blank"),
            ("activity-list-next", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(2) ActivityRow(3) Back Next Prev TimeFormat blank"),
            ("activity-list-short", Open, "ActivityRow(0) ActivityRow(1) Back TimeFormat blank"),
            ("activity-empty", Open, "Back blank"),
            ("activity-failed", Open, "Back blank"),
            ("activity-unanswered", Open, "Back blank"),
            ("activity-detail-send-failed", Open, "Back blank"),
            ("activity-detail-close", Open, "Back blank"),
            ("update-restarting", Open, ""),
            ("update-not-done", Open, ""),
            ("update-unanswered", Open, ""),
            ("amount-empty", Open, "Address Back blank key"),
            ("amount-typed", Open, "Address Back Invoice blank key"),
            ("amount-full", Open, "Address Back Invoice blank key"),
            ("receive-address-amount", Open, "Back blank"),
            ("invoice-asking", Open, "Back blank"),
            ("invoice-jit", Open, "Back Fee blank"),
            ("invoice-why", Open, "Code blank"),
            ("invoice-jit-large-fee", Open, "Back Fee blank"),
            ("invoice-channel", Open, "Back blank"),
            ("invoice-failed", Open, "Back blank"),
            ("invoice-deposit-joining", Open, "Back blank"),
            ("invoice-too-many", Open, "Back blank"),
            ("invoice-received", Open, "Back blank"),
            ("invoice-received-under-1-sat", Open, "Back blank"),
            ("invoice-received-channel", Open, "Back blank"),
            ("invoice-lapsed", Open, "Back blank"),
            ("invoice-expired", Open, "Back blank"),
            ("invoice-unwatched", Open, "Back blank"),
            ("pay-camera", Withheld, "Back blank"),
            ("pay-parsing", Open, "Back blank"),
            ("pay-amount-empty", Open, "Back blank key"),
            ("pay-amount-typed", Open, "Back Next blank key"),
            ("pay-confirm", Open, "Cancel Pay blank"),
            ("pay-confirm-guarded", Open, "Cancel blank"),
            ("pay-confirm-expired", Open, "Back blank"),
            ("pay-sending", Open, "blank"),
            ("pay-sent", Open, "Back blank"),
            ("pay-sent-zero-fee", Open, "Back blank"),
            ("pay-sent-under-1-sat", Open, "Back blank"),
            ("pay-failed-retryable", Open, "Back TryAgain blank"),
            ("pay-failed-terminal", Open, "Back blank"),
            ("pay-onchain-amount", Open, "Back Next SendAll blank key"),
            ("pay-onchain-confirm", Open, "Cancel Pay blank"),
            ("pay-onchain-rate-over-limit", Open, "Back PayRate(40) blank"),
            ("pay-onchain-duplicate", Open, "Back SendAnyway blank"),
            ("pay-onchain-sent", Open, "Back blank"),
            ("pay-camera-failed", Open, "Back ScanAgain blank"),
            ("pay-parse-failed", Open, "Back ScanAgain blank"),
            ("setup-networks", Withheld, ""),
            ("setup-networks-more", Withheld, ""),
            ("setup-scanning", Withheld, ""),
            ("setup-no-networks", Withheld, ""),
            ("setup-scan-failed", Withheld, ""),
            ("setup-unanswered", Withheld, ""),
            ("setup-camera", Withheld, ""),
            ("setup-camera-failed", Withheld, ""),
            ("setup-name", Withheld, ""),
            ("setup-password", Withheld, ""),
            ("setup-password-short", Withheld, ""),
            ("setup-password-shown", Withheld, ""),
            ("setup-password-key", Withheld, ""),
            ("setup-join-failed", Withheld, ""),
            ("setup-restarting", Withheld, ""),
            ("setup-not-stored", Withheld, ""),
            ("setup-by-hand", Open, "Back More Scan blank"),
            ("status-halted-restarting", Open, ""),
            ("status-halted-updating", Open, ""),
            ("status-halted-not-updated", Open, ""),
            ("pin-enter", Open, "Back blank key"),
            ("pin-locked", Open, "Back blank"),
            ("pin-manage", Open, "Back ChangePin RemovePin blank"),
            ("pin-set", Open, "Back blank key"),
            ("pin-remove-confirm", Open, "Cancel Remove blank"),
            ("seed-start", Withheld, ""),
            ("seed-create-count", Withheld, ""),
            ("seed-creating", Withheld, ""),
            ("seed-create-refused", Withheld, ""),
            ("seed-count", Withheld, ""),
            ("seed-word", Withheld, ""),
            ("seed-word-offered", Withheld, ""),
            ("seed-word-one", Withheld, ""),
            ("seed-word-typed", Withheld, ""),
            ("seed-word-last", Withheld, ""),
            ("seed-review", Withheld, ""),
            ("seed-review-wrong", Withheld, ""),
            ("seed-review-more", Withheld, ""),
            ("seed-restarting", Withheld, ""),
            ("seed-not-stored", Withheld, ""),
            ("seed-backup", Withheld, ""),
            ("seed-backup-more", Withheld, ""),
            ("seed-halted", Open, ""),
            ("halted-config", Open, ""),
        ]
        .map(|(name, capture, open)| (name, capture, open.to_owned()));
        assert_eq!(found, expected);
    }

    #[test]
    fn opened_by_hand_only_the_network_list_is_open() {
        let found: Vec<_> = opened_by_hand()
            .map(|(name, model)| (name, model.capture(), open(&model)))
            .collect();
        let expected = [
            ("setup-networks", Open, "Back More Scan blank"),
            ("setup-networks-more", Open, "Back More Scan blank"),
            ("setup-scanning", Open, "Back blank"),
            ("setup-no-networks", Open, "Back Scan blank"),
            ("setup-scan-failed", Open, "Back Scan blank"),
            ("setup-unanswered", Open, "Back Scan blank"),
            ("setup-camera", Withheld, ""),
            ("setup-camera-failed", Withheld, ""),
            ("setup-name", Withheld, ""),
            ("setup-password", Withheld, ""),
            ("setup-password-short", Withheld, ""),
            ("setup-password-shown", Withheld, ""),
            ("setup-password-key", Withheld, ""),
            ("setup-join-failed", Withheld, ""),
            ("setup-restarting", Withheld, ""),
            ("setup-not-stored", Withheld, ""),
        ]
        .map(|(name, capture, open)| (name, capture, open.to_owned()));
        assert_eq!(found, expected);
    }

    const fn asks(request: &Request) -> &'static str {
        match request {
            Request::Acknowledge(_) => "acknowledge",
            Request::Activity { .. } => "activity",
            Request::Address => "address",
            Request::Create(_) => "create",
            Request::EstimateFee { .. } => "estimate",
            Request::Import(_) => "import",
            Request::Invoice { .. } => "invoice",
            Request::Join { .. } => "join",
            Request::ParseInvoice { .. } => "parse",
            Request::RemovePin { .. } => "remove-pin",
            Request::Scan { .. } => "scan",
            Request::Send { .. } => "send",
            Request::SendOnchain { .. } => "send-onchain",
            Request::SetPin { .. } => "set-pin",
            Request::Setup { .. } => "setup",
            Request::UnlockSetup { .. } => "unlock-setup",
            Request::Update { .. } => "update",
            Request::VerifyPin { .. } => "verify-pin",
        }
    }

    /// None of these stores a seed or a network, or asks for the updater.
    #[test]
    fn a_scripts_taps_ask_only_to_read_and_for_an_address_an_invoice_and_a_send() {
        let models = samples()
            .into_iter()
            .map(|sample| sample.model)
            .chain(opened_by_hand().map(|(_, model)| model));
        let asked: BTreeSet<_> = models
            .flat_map(|model| {
                points()
                    .filter(|&point| model.act(point) == Open)
                    .filter_map(|point| Target::at(&model, point))
                    .filter_map(|target| model.clone().tapped(target, crate::sample::NOW).1)
                    .map(|request| asks(&request))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            asked,
            BTreeSet::from([
                "activity",
                "address",
                "estimate",
                "invoice",
                "scan",
                "send",
                "send-onchain"
            ])
        );
    }

    #[test]
    fn a_script_taps_only_the_open_targets() {
        let status = Screen::Status(crate::model::Kept::Nothing);
        let pay = Screen::Pay {
            pay: PayScreen::Camera {
                started: Time(core::time::Duration::ZERO),
            },
            kept: crate::model::Kept::Nothing,
        };
        let setup = Screen::Setup {
            setup: Setup::by_hand(Time(core::time::Duration::ZERO)),
            kept: crate::model::Kept::Nothing,
        };
        let on_status = |target| on(Some(Network::Mutinynet), &status, target);
        let on_pay = |target| on(Some(Network::Mutinynet), &pay, target);
        let on_setup = |target| on(Some(Network::Mutinynet), &setup, target);

        let open_common = [
            Target::Button(Button::Address),
            Target::Button(Button::Back),
            Target::Button(Button::Code),
            Target::Button(Button::Invoice),
            Target::Button(Button::More),
            Target::Button(Button::Receive),
            Target::Button(Button::Scan),
            Target::Fee,
            Target::Key(Key::Backspace),
            Target::Key(Key::Char('1')),
        ];
        assert_eq!(open_common.map(on_status), [Open; 10]);
        assert_eq!(on_status(Target::Button(Button::Send)), Open);
        assert_eq!(on_status(Target::Button(Button::Settings)), Open);
        assert_eq!(on_status(Target::Button(Button::Update)), Withheld);
        assert_eq!(on_status(Target::Button(Button::Wifi)), Withheld);
        assert_eq!(on_status(Target::Button(Button::Cancel)), Withheld);
        assert_eq!(on_status(Target::Button(Button::Next)), Withheld);

        let pay_open = [
            Target::Button(Button::Back),
            Target::Button(Button::Cancel),
            Target::Button(Button::Next),
            Target::Button(Button::Pay),
            Target::Button(Button::ScanAgain),
            Target::Button(Button::TryAgain),
        ];
        assert_eq!(pay_open.map(on_pay), [Open; 6]);
        assert_eq!(on_setup(Target::Button(Button::Cancel)), Withheld);
        assert_eq!(on_setup(Target::Button(Button::Next)), Withheld);
        assert_eq!(on_setup(Target::Button(Button::Pay)), Withheld);

        let withheld = [
            Target::Button(Button::Cancel),
            Target::Button(Button::Create),
            Target::Button(Button::Import),
            Target::Button(Button::Install),
            Target::Button(Button::Join),
            Target::Button(Button::Networks),
            Target::Button(Button::Next),
            Target::Button(Button::Restore),
            Target::Button(Button::ScanAgain),
            Target::Button(Button::ScanQr),
            Target::Button(Button::TwelveWords),
            Target::Button(Button::TwentyFourWords),
            Target::Button(Button::Written),
            Target::Key(Key::Layer),
            Target::Key(Key::Shift),
            Target::Key(Key::Show),
            Target::Key(Key::Space),
            Target::Letter(Letter::all().next().unwrap()),
            Target::Offered(0),
            Target::Other,
            Target::Row(0),
            Target::Word(0),
        ];
        assert_eq!(withheld.map(on_setup), [Withheld; 22]);
    }

    #[test]
    fn a_script_reaches_wi_fi_through_settings_and_never_update() {
        let screen = |name: &str| {
            samples()
                .into_iter()
                .find(|sample| sample.name == name)
                .unwrap()
                .model
        };
        let act = |model: &Model, button| {
            points()
                .find(|&point| Target::at(model, point) == Some(Target::Button(button)))
                .map(|point| model.act(point))
        };
        let settings = screen("settings");
        assert_eq!(act(&settings, Button::Activity), Some(Open));
        assert_eq!(act(&settings, Button::Back), Some(Open));
        assert_eq!(act(&settings, Button::Wifi), Some(Open));
        assert_eq!(act(&settings, Button::Update), Some(Withheld));
        assert_eq!(
            act(&screen("update-not-done"), Button::Back),
            Some(Withheld)
        );
        assert_eq!(
            act(&screen("status-halted"), Button::Update),
            Some(Withheld)
        );
        let Phase::Running { screen, .. } = screen("update-restarting").phase else {
            panic!("not running");
        };
        let update = Target::Button(Button::Update);
        assert_eq!(on(Some(Network::Mutinynet), &screen, update), Withheld);
        assert_eq!(act_running(Some(Network::Mutinynet), &screen), Withheld);
    }

    fn running(network: Option<Network>, screen: Screen) -> Model {
        let mut model = sample("status-running");
        model.network = network;
        let Phase::Running { screen: shown, .. } = &mut model.phase else {
            panic!("{model:?}");
        };
        *shown = screen;
        model
    }

    fn sample(name: &str) -> Model {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model)
            .unwrap()
    }

    #[test]
    fn a_script_may_leave_the_update_prompt_and_not_type_into_it() {
        let session = PinSession::default();
        let screen = prompt(GatedAction::Update, Kept::Nothing, &session);
        let model = running(Some(Network::Regtest), screen);
        let acts: BTreeSet<_> = points()
            .filter_map(|point| {
                let target = Target::at(&model, point)?;
                Some((format!("{target:?}"), model.act(point) == Open))
            })
            .collect();
        let typed = |key: Key| (format!("{:?}", Target::Key(key)), false);
        assert!(acts.contains(&typed(Key::Char('1'))), "{acts:?}");
        assert!(
            acts.contains(&("Button(Back)".to_owned(), true)),
            "{acts:?}"
        );
        assert!(
            acts.iter()
                .all(|(target, open)| *open == (target == "Button(Back)")),
            "{acts:?}"
        );
        let Phase::Running { screen, .. } = &model.phase else {
            panic!("{model:?}");
        };
        for key in [Key::Char('1'), Key::Backspace] {
            assert_eq!(
                on(Some(Network::Regtest), screen, Target::Key(key)),
                Withheld
            );
        }
    }

    #[test]
    fn a_script_neither_sees_nor_taps_the_boot_setup_prompt() {
        let mut model = sample("status-running");
        model.phase = Phase::SetupLocked(Box::new(SetupGate::new(&PinSession::default())));
        assert_eq!(model.capture(), Withheld);
        assert!(points().all(|point| model.act(point) == Withheld));
    }

    #[test]
    fn a_script_may_not_tap_the_halted_prompt() {
        let mut model = sample("status-halted");
        model.pin_status(
            PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            Duration::ZERO,
        );
        let (model, _) = model.tapped(Button::Wifi, crate::sample::NOW);
        assert!(matches!(
            model.phase,
            Phase::Halted {
                restart: Restart::PinUnlock(_),
                ..
            }
        ));
        assert!(points().all(|point| model.act(point) == Withheld));
    }

    #[test]
    fn with_no_network_what_a_test_network_gates_is_withheld() {
        assert_eq!(on_network(None), Withheld);
        for name in ["activity-list", "pay-confirm", "pin-manage"] {
            let mut model = sample(name);
            model.network = None;
            assert_eq!(model.capture(), Withheld, "{name}");
            assert!(points().all(|point| model.act(point) == Withheld), "{name}");
        }
        let mut camera = sample("pay-camera");
        assert_eq!(camera.scan_permission(), Open);
        camera.network = None;
        assert_eq!(camera.scan_permission(), Withheld);
    }

    #[test]
    fn with_no_network_a_halt_is_captured_and_not_tapped() {
        let mut model = sample("halted-config");
        assert_eq!(model.network, None);
        assert_eq!(model.capture(), Open);
        assert!(points().all(|point| model.act(point) == Withheld));
        model.phase = sample("status-halted").phase;
        model.pin_status(
            PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            Duration::ZERO,
        );
        let (prompt, _) = model.tapped(Button::Wifi, crate::sample::NOW);
        assert_eq!(prompt.capture(), Withheld);
    }
}
