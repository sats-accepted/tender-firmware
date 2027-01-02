//! Spec 05, Permissions: what a script on the console may see of the screens and tap on them.

use embedded_graphics::prelude::Point;

use crate::button::Button;
use crate::keyboard::Key;
use crate::model::{Model, Network, Phase, Restart, Screen};
use crate::onchain::Onchain;
use crate::pay::PayScreen;
use crate::pin::{GatedAction, PinDone, PinScreen};
use crate::reveal::SeedReveal;
use crate::setup::{Networks, Setup, View};
use crate::sweep::SweepScreen;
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
                restart:
                    Restart::Confirming { .. }
                    | Restart::Idle
                    | Restart::Recovering { .. }
                    | Restart::Setup(_)
                    | Restart::Support { .. }
                    | Restart::Update(_),
                ..
            } => Permission::Open,
            Phase::Halted {
                restart: Restart::PinUnlock { .. },
                ..
            } => on_network(self.network),
            Phase::Running { screen, .. } => capture_running(self.network, screen),
            Phase::Onboarding(_)
            | Phase::Seed(_)
            | Phase::SeedLocked(_)
            | Phase::SetupLocked(_)
            | Phase::Welcome(_) => on_regtest(self.network),
            Phase::Setup(Setup {
                back: _,
                networks: _,
                view,
            }) => setup_view(self.network, view),
            Phase::Starting { .. } => Permission::Withheld,
        }
    }

    /// Whether a script may give this model a scanned payload: on the send flow's camera screen,
    /// and on regtest on setup's.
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
            Phase::Running {
                screen: Screen::Sweep { sweep, kept: _ },
                ..
            } if sweep.is_camera() => on_network(self.network),
            Phase::Running {
                screen:
                    Screen::Setup {
                        setup:
                            Setup {
                                back: _,
                                networks: _,
                                view: View::Camera,
                            },
                        kept: _,
                    },
                ..
            }
            | Phase::Setup(Setup {
                back: _,
                networks: _,
                view: View::Camera,
            }) => on_regtest(self.network),
            Phase::Halted { .. }
            | Phase::Onboarding(_)
            | Phase::Running { .. }
            | Phase::Seed(_)
            | Phase::SeedLocked(_)
            | Phase::Setup(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. }
            | Phase::Welcome(_) => Permission::Withheld,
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
            Phase::Onboarding(_)
            | Phase::Seed(_)
            | Phase::SeedLocked(_)
            | Phase::Setup(_)
            | Phase::SetupLocked(_)
            | Phase::Welcome(_) => match on_regtest(self.network) {
                Permission::Open => Target::at(self, point).map_or(Permission::Open, onboarding),
                Permission::Withheld => Permission::Withheld,
            },
            Phase::Halted { restart, .. } => match on_network(self.network) {
                Permission::Open => match (restart, Target::at(self, point)) {
                    (Restart::Support { .. }, Some(Target::Button(Button::Back))) => {
                        Permission::Open
                    }
                    (restart, Some(Target::Button(Button::Support))) if restart.shows_support() => {
                        Permission::Open
                    }
                    _ => Permission::Withheld,
                },
                Permission::Withheld => Permission::Withheld,
            },
            Phase::Starting { .. } => Permission::Withheld,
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

/// What only a regtest script may do, such as set up a seed or a network.
const fn on_regtest(network: Option<Network>) -> Permission {
    match network {
        None | Some(Network::Mutinynet) => Permission::Withheld,
        Some(Network::Regtest) => Permission::Open,
    }
}

/// Every field is named, so that a new one has to be decided here.
#[expect(clippy::too_many_lines, reason = "every screen and field named")]
const fn capture_running(network: Option<Network>, screen: &Screen) -> Permission {
    match screen {
        Screen::Activity {
            activity: _,
            kept: _,
        }
        | Screen::Bump { bump: _, kept: _ } => on_network(network),
        Screen::Amount {
            entry: _,
            local: _,
            kept: _,
        }
        | Screen::Choosing {
            choosing: _,
            kept: _,
        }
        | Screen::Invoice {
            invoicing: _,
            kept: _,
        }
        | Screen::More(_)
        | Screen::Receive {
            receive: _,
            amount: _,
        }
        | Screen::Settings(_)
        | Screen::Status(_)
        | Screen::Support {
            kept: _,
            snapshot: _,
        }
        | Screen::TimeZone {
            offset: _,
            now: _,
            kept: _,
        }
        | Screen::Update { update: _, kept: _ }
        | Screen::Why {
            ticket: _,
            invoice: _,
            fee: _,
            fiat: _,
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
                clamped: _,
                consent: _,
                entered_at: _,
                expired: _,
                fee_estimate: _,
                fee_ticket: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                target: _,
            }
            | PayScreen::Parsing {
                asked: _,
                origin: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::Preparing {
                asked: _,
                back: _,
                kind: _,
                parse_ticket: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::SendAmount {
                amount: _,
                notice: _,
                parse_ticket: _,
                target: _,
            }
            | PayScreen::SendFailed {
                amount: _,
                consent: _,
                entered_at: _,
                failure: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                ticket: _,
            }
            | PayScreen::Sending {
                amount: _,
                consent: _,
                entered_at: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::Sent { amount: _, fee: _ }
            | PayScreen::TypeAddress {
                notice: _,
                typing: _,
            } => on_network(network),
        },
        Screen::Pin { pin, kept: _ } => pin_screen(network, pin),
        Screen::SeedBackup { reveal, kept: _ } => seed_reveal(network, reveal),
        Screen::Setup {
            setup:
                Setup {
                    back: _,
                    networks,
                    view,
                },
            kept: _,
        } => match view {
            View::Networks => network_list(networks),
            View::Camera
            | View::CameraFailed { reason: _ }
            | View::Joining(_)
            | View::Name(_)
            | View::Password(_) => setup_view(network, view),
        },
        Screen::Sweep { sweep, kept: _ } => match &**sweep {
            SweepScreen::Camera { started: _ } => Permission::Withheld,
            SweepScreen::Active {
                notice: _,
                status: _,
                target: _,
            }
            | SweepScreen::CameraFailed { reason: _ }
            | SweepScreen::Confirm {
                entered_at: _,
                preview: _,
                ready: _,
                resolve_ticket: _,
            }
            | SweepScreen::Damaged { notice: _ }
            | SweepScreen::Failed { error: _ }
            | SweepScreen::Loading {
                since: _,
                spinner: _,
                ticket: _,
            }
            | SweepScreen::Off { notice: _ }
            | SweepScreen::Paused {
                notice: _,
                target: _,
            }
            | SweepScreen::Removing {
                entered_at: _,
                ready: _,
            }
            | SweepScreen::Resolving {
                since: _,
                spinner: _,
                target: _,
                ticket: _,
            }
            | SweepScreen::Saving {
                kind: _,
                since: _,
                spinner: _,
                ticket: _,
            }
            | SweepScreen::Type {
                notice: _,
                typing: _,
            } => on_network(network),
        },
    }
}

#[expect(clippy::too_many_lines, reason = "every screen and field named")]
const fn act_running(network: Option<Network>, screen: &Screen) -> Permission {
    match screen {
        Screen::Activity {
            activity: _,
            kept: _,
        }
        | Screen::Bump { bump: _, kept: _ }
        | Screen::Support {
            kept: _,
            snapshot: _,
        } => on_network(network),
        Screen::Amount {
            entry: _,
            local: _,
            kept: _,
        }
        | Screen::Choosing {
            choosing: _,
            kept: _,
        }
        | Screen::Invoice {
            invoicing: _,
            kept: _,
        }
        | Screen::More(_)
        | Screen::Receive {
            receive: _,
            amount: _,
        }
        | Screen::Settings(_)
        | Screen::Status(_)
        | Screen::TimeZone {
            offset: _,
            now: _,
            kept: _,
        }
        | Screen::Why {
            ticket: _,
            invoice: _,
            fee: _,
            fiat: _,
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
                clamped: _,
                consent: _,
                entered_at: _,
                expired: _,
                fee_estimate: _,
                fee_ticket: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                target: _,
            }
            | PayScreen::Parsing {
                asked: _,
                origin: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::Preparing {
                asked: _,
                back: _,
                kind: _,
                parse_ticket: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::SendAmount {
                amount: _,
                notice: _,
                parse_ticket: _,
                target: _,
            }
            | PayScreen::SendFailed {
                amount: _,
                consent: _,
                entered_at: _,
                failure: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                ticket: _,
            }
            | PayScreen::Sending {
                amount: _,
                consent: _,
                entered_at: _,
                max_fee: _,
                parse_ticket: _,
                ready: _,
                spinner: _,
                ticket: _,
            }
            | PayScreen::Sent { amount: _, fee: _ }
            | PayScreen::TypeAddress {
                notice: _,
                typing: _,
            } => on_network(network),
        },
        Screen::Pin { pin, kept: _ } => pin_screen(network, pin),
        Screen::SeedBackup { reveal, kept: _ } => seed_reveal(network, reveal),
        Screen::Setup {
            setup:
                Setup {
                    back: _,
                    networks,
                    view,
                },
            kept: _,
        } => match view {
            View::Networks => network_list(networks),
            View::Camera
            | View::CameraFailed { reason: _ }
            | View::Joining(_)
            | View::Name(_)
            | View::Password(_) => on_regtest(network),
        },
        Screen::Sweep { sweep, kept: _ } => match &**sweep {
            SweepScreen::Active {
                notice: _,
                status: _,
                target: _,
            }
            | SweepScreen::Camera { started: _ }
            | SweepScreen::CameraFailed { reason: _ }
            | SweepScreen::Confirm {
                entered_at: _,
                preview: _,
                ready: _,
                resolve_ticket: _,
            }
            | SweepScreen::Damaged { notice: _ }
            | SweepScreen::Failed { error: _ }
            | SweepScreen::Loading {
                since: _,
                spinner: _,
                ticket: _,
            }
            | SweepScreen::Off { notice: _ }
            | SweepScreen::Paused {
                notice: _,
                target: _,
            }
            | SweepScreen::Removing {
                entered_at: _,
                ready: _,
            }
            | SweepScreen::Resolving {
                since: _,
                spinner: _,
                target: _,
                ticket: _,
            }
            | SweepScreen::Saving {
                kind: _,
                since: _,
                spinner: _,
                ticket: _,
            }
            | SweepScreen::Type {
                notice: _,
                typing: _,
            } => on_network(network),
        },
        Screen::Update { update: _, kept: _ } => Permission::Withheld,
    }
}

/// The PIN screens, which only a test network's may be seen or tapped; those that lead to the
/// seed's words, only regtest's.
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
        | PinScreen::Set(_)
        | PinScreen::SetForSweep(_)
        | PinScreen::UnlockBump {
            origin: _,
            unlock: _,
        } => on_network(network),
        PinScreen::SetForBackup(_) => on_regtest(network),
        PinScreen::Unlock { action, unlock: _ } => match action {
            GatedAction::AutoSweep
            | GatedAction::BalanceDisplay(_)
            | GatedAction::Currency
            | GatedAction::ManagePin
            | GatedAction::Mode
            | GatedAction::QrOrientation(_)
            | GatedAction::Send
            | GatedAction::Update
            | GatedAction::Wifi => on_network(network),
            GatedAction::SeedBackup => on_regtest(network),
        },
    }
}

/// Every state of the seed's words, which only regtest's may be seen or tapped.
const fn seed_reveal(network: Option<Network>, reveal: &SeedReveal) -> Permission {
    match reveal {
        SeedReveal::Asking {
            since: _,
            spinner: _,
        }
        | SeedReveal::ConfirmFailed {
            backup: _,
            error: _,
        }
        | SeedReveal::ConfirmUnanswered(_)
        | SeedReveal::Confirming {
            backup: _,
            since: _,
            spinner: _,
        }
        | SeedReveal::Refused { error: _ }
        | SeedReveal::Shown(_)
        | SeedReveal::Unanswered => on_regtest(network),
    }
}

/// Whether a script may type on this PIN screen: not where the sixth digit restarts into the
/// updater (spec 05).
const fn pin_keys(pin: &PinScreen) -> Permission {
    match pin {
        PinScreen::Done { kind: _ }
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
        | PinScreen::Set(_)
        | PinScreen::SetForBackup(_)
        | PinScreen::SetForSweep(_)
        | PinScreen::UnlockBump {
            origin: _,
            unlock: _,
        } => Permission::Open,
        PinScreen::Unlock { action, unlock: _ } => match action {
            GatedAction::AutoSweep
            | GatedAction::BalanceDisplay(_)
            | GatedAction::Currency
            | GatedAction::ManagePin
            | GatedAction::Mode
            | GatedAction::QrOrientation(_)
            | GatedAction::SeedBackup
            | GatedAction::Send
            | GatedAction::Wifi => Permission::Open,
            GatedAction::Update => Permission::Withheld,
        },
    }
}

/// The network list opened from the menu screen, open on any network.
const fn network_list(networks: &Networks) -> Permission {
    match networks {
        Networks::Asking {
            since: _,
            spinner: _,
        }
        | Networks::Failed { error: _ }
        | Networks::Found(_)
        | Networks::Unanswered => Permission::Open,
    }
}

/// Capture of a setup screen on regtest: never the live viewfinder.
const fn setup_view(network: Option<Network>, view: &View) -> Permission {
    match view {
        View::Camera => Permission::Withheld,
        View::CameraFailed { reason: _ }
        | View::Joining(_)
        | View::Name(_)
        | View::Networks
        | View::Password(_) => on_regtest(network),
    }
}

/// The targets of the welcome screen, onboarding, setup and seed setup, which a regtest script
/// may tap.
const fn onboarding(target: Target) -> Permission {
    match target {
        Target::Button(
            Button::Back
            | Button::BackUpLater
            | Button::BackUpNow
            | Button::Create
            | Button::CreateWallet
            | Button::Import
            | Button::Join
            | Button::More
            | Button::Networks
            | Button::Next
            | Button::PickCurrency(_)
            | Button::PickMode(_)
            | Button::Restore
            | Button::RestoreWallet
            | Button::Scan
            | Button::ScanAgain
            | Button::ScanQr
            | Button::SetPin
            | Button::SkipPin
            | Button::TwelveWords
            | Button::TwentyFourWords
            | Button::Written,
        )
        | Target::Key(
            Key::Backspace | Key::Char(_) | Key::Layer | Key::Shift | Key::Show | Key::Space,
        )
        | Target::Letter(_)
        | Target::Offered(_)
        | Target::Other
        | Target::Row(_)
        | Target::Word(_) => Permission::Open,
        Target::ActivityRow(_)
        | Target::Button(
            Button::Activity
            | Button::Address
            | Button::BackUpSeed
            | Button::Cancel
            | Button::ChangePin
            | Button::Code
            | Button::Currency(_)
            | Button::CustomFee
            | Button::Deposit
            | Button::Earlier
            | Button::FlipQr(_)
            | Button::ForceTakeover
            | Button::HideBalance(_)
            | Button::Install
            | Button::Invoice
            | Button::Later
            | Button::Mode(_)
            | Button::Pay
            | Button::Pin
            | Button::Prev
            | Button::Receive
            | Button::RefreshFees
            | Button::Remove
            | Button::RemovePin
            | Button::Save
            | Button::Send
            | Button::SendAll
            | Button::SendAnyway
            | Button::Settings
            | Button::SpeedUp
            | Button::AutoSweep
            | Button::Change
            | Button::Enable
            | Button::Pause
            | Button::Resume
            | Button::Speeds
            | Button::StartFresh
            | Button::StartFreshStore
            | Button::Support
            | Button::SweepNow
            | Button::TakeOver
            | Button::TimeZone
            | Button::TryAgain
            | Button::TypeAddress
            | Button::Update
            | Button::Wifi,
        )
        | Target::Fee
        | Target::FeeTier(_)
        | Target::RoutingSupport
        | Target::TimeFormat
        | Target::Unit => Permission::Withheld,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per permission, every button listed"
)]
const fn on(network: Option<Network>, screen: &Screen, target: Target) -> Permission {
    match (screen, target) {
        (Screen::Setup { .. }, target) if matches!(on_regtest(network), Permission::Open) => {
            onboarding(target)
        }
        (Screen::More(_), Target::Button(Button::BackUpSeed))
        | (Screen::SeedBackup { .. }, Target::Button(Button::Written)) => on_regtest(network),
        (Screen::Pin { pin, .. }, Target::Key(_))
            if matches!(pin_keys(pin), Permission::Withheld) =>
        {
            Permission::Withheld
        }
        (
            Screen::Activity { .. },
            Target::ActivityRow(_)
            | Target::Button(Button::Next | Button::Prev | Button::SpeedUp)
            | Target::TimeFormat,
        )
        | (
            Screen::Bump { .. },
            Target::Button(Button::Back | Button::Next | Button::SpeedUp | Button::TryAgain)
            | Target::Key(Key::Backspace | Key::Char(_)),
        )
        | (Screen::Amount { .. }, Target::Unit)
        | (
            Screen::Choosing { .. },
            Target::Button(Button::PickCurrency(_) | Button::PickMode(_)),
        )
        | (
            Screen::More(_),
            Target::Button(
                Button::AutoSweep
                | Button::Currency(_)
                | Button::Deposit
                | Button::FlipQr(_)
                | Button::HideBalance(_)
                | Button::Mode(_)
                | Button::TimeZone,
            ),
        )
        | (
            Screen::Sweep { .. },
            Target::Button(
                Button::Back
                | Button::Cancel
                | Button::Change
                | Button::Enable
                | Button::Next
                | Button::Pause
                | Button::Remove
                | Button::Resume
                | Button::ScanQr
                | Button::SweepNow
                | Button::TypeAddress,
            )
            | Target::Key(_),
        )
        | (
            Screen::Pay { .. },
            Target::Button(
                Button::Back
                | Button::Cancel
                | Button::CustomFee
                | Button::Next
                | Button::Pay
                | Button::RefreshFees
                | Button::ScanAgain
                | Button::SendAll
                | Button::SendAnyway
                | Button::Speeds
                | Button::TryAgain
                | Button::TypeAddress,
            )
            | Target::FeeTier(_)
            | Target::Key(_),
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
        | (Screen::Settings(_), Target::Button(Button::Activity | Button::Pin | Button::Send))
        | (Screen::Status(_), Target::Button(Button::Send) | Target::RoutingSupport)
        | (
            Screen::TimeZone { .. },
            Target::Button(Button::Earlier | Button::Later | Button::Save),
        ) => on_network(network),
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
                | Button::AutoSweep
                | Button::BackUpLater
                | Button::BackUpNow
                | Button::BackUpSeed
                | Button::Cancel
                | Button::Change
                | Button::ChangePin
                | Button::Create
                | Button::CreateWallet
                | Button::Currency(_)
                | Button::CustomFee
                | Button::Deposit
                | Button::Earlier
                | Button::Enable
                | Button::FlipQr(_)
                | Button::ForceTakeover
                | Button::HideBalance(_)
                | Button::Import
                | Button::Install
                | Button::Join
                | Button::Later
                | Button::Mode(_)
                | Button::Networks
                | Button::Next
                | Button::Pause
                | Button::Pay
                | Button::PickCurrency(_)
                | Button::PickMode(_)
                | Button::Pin
                | Button::Prev
                | Button::RefreshFees
                | Button::Remove
                | Button::RemovePin
                | Button::Restore
                | Button::RestoreWallet
                | Button::Resume
                | Button::Save
                | Button::ScanAgain
                | Button::ScanQr
                | Button::Send
                | Button::SendAll
                | Button::SendAnyway
                | Button::SetPin
                | Button::Settings
                | Button::SkipPin
                | Button::SpeedUp
                | Button::Speeds
                | Button::StartFresh
                | Button::StartFreshStore
                | Button::Support
                | Button::SweepNow
                | Button::TakeOver
                | Button::TimeZone
                | Button::TryAgain
                | Button::TwelveWords
                | Button::TwentyFourWords
                | Button::TypeAddress
                | Button::Update
                | Button::Wifi
                | Button::Written,
            )
            | Target::FeeTier(_)
            | Target::Key(Key::Layer | Key::Shift | Key::Show | Key::Space)
            | Target::Letter(_)
            | Target::Offered(_)
            | Target::Other
            | Target::RoutingSupport
            | Target::Row(_)
            | Target::TimeFormat
            | Target::Unit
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
            ("status-closing-held", Open, "Receive Send Settings blank"),
            ("status-closing-too-small", Open, "Receive Send Settings blank"),
            ("status-held", Open, "Receive Send Settings blank"),
            ("status-never-synced", Open, "Receive Send Settings blank"),
            ("status-routing-paused", Open, "Receive Send Settings blank"),
            ("status-supply", Open, "Receive Send Settings blank"),
            ("status-battery-charging", Open, "Receive Send Settings blank"),
            ("status-battery-discharging", Open, "Receive Send Settings blank"),
            ("status-battery-low", Open, "Receive Send Settings blank"),
            ("status-battery-unknown-pct", Open, "Receive Send Settings blank"),
            ("status-merchant-ready", Open, "Receive Settings blank"),
            ("status-merchant-closing-held", Open, "Receive Settings blank"),
            ("status-merchant-connecting", Open, "Receive Settings blank"),
            ("status-merchant-offline", Open, "Receive Settings blank"),
            ("status-merchant-routing-paused", Open, "Receive Settings blank"),
            (
                "status-merchant-hidden-routing-paused",
                Open,
                "Receive Settings blank",
            ),
            ("status-merchant-hidden", Open, "Receive Settings blank"),
            ("status-running-locked", Open, "Receive Send Settings blank"),
            ("status-halted", Open, ""),
            ("receive", Open, "Back blank"),
            ("receive-failed", Open, "Back blank"),
            ("receive-asking", Open, "Back blank"),
            ("receive-unanswered", Open, "Back blank"),
            ("settings", Open, "Activity Back More Pin Wifi blank"),
            ("more", Open, "Back Currency(Sats) Mode(Personal) TimeZone blank"),
            ("settings-merchant", Open, "Activity Back More Pin Send Wifi blank"),
            ("settings-merchant-locked", Open, "Activity Back More Pin Send Wifi blank"),
            ("more-merchant", Open, "AutoSweep Back Currency(Sats) Deposit FlipQr(Normal) HideBalance(Shown) Mode(Merchant) TimeZone blank"),
            ("more-merchant-flipped", Open, "AutoSweep Back Currency(Sats) Deposit FlipQr(Flipped) HideBalance(Shown) Mode(Merchant) TimeZone blank"),
            ("settings-backup-needed", Open, "Activity Back More Pin Wifi blank"),
            ("more-backup-needed", Open, "Back Currency(Sats) Mode(Personal) TimeZone blank"),
            ("more-merchant-backup-needed", Open, "AutoSweep Back Currency(Sats) Deposit FlipQr(Normal) HideBalance(Shown) Mode(Merchant) TimeZone blank"),
            ("more-personal-sweep", Open, "AutoSweep Back Currency(Sats) Mode(Personal) TimeZone blank"),
            ("sweep-off", Open, "Back ScanQr TypeAddress blank"),
            ("sweep-type", Open, "Back Next blank key"),
            ("sweep-confirm", Open, "Cancel Enable blank"),
            ("sweep-active", Open, "Back Change Pause Remove SweepNow blank"),
            ("sweep-paused", Open, "Back Change Remove Resume blank"),
            ("sweep-paused-personal", Open, "Back Remove blank"),
            ("sweep-removing", Open, "Cancel Remove blank"),
            ("sweep-damaged", Open, "Back Remove blank"),
            ("sweep-set-pin", Open, "Back blank key"),
            ("mode", Open, "Back PickMode(Merchant) PickMode(Personal) blank"),
            ("currency", Open, "Back PickCurrency(Aud) PickCurrency(Cad) PickCurrency(Eur) PickCurrency(Gbp) PickCurrency(Jpy) PickCurrency(Krw) PickCurrency(Sats) PickCurrency(Usd) blank"),
            ("currency-not-saved", Open, "Back blank"),
            ("time-zone", Open, "Back Earlier Later Save blank"),
            ("time-zone-east-most", Open, "Back Earlier Save blank"),
            ("activity-asking", Open, "Back blank"),
            ("activity-list", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(3) ActivityRow(4) Back Next TimeFormat blank"),
            ("activity-list-utc", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(3) ActivityRow(4) Back Next TimeFormat blank"),
            ("activity-list-local-age", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(3) ActivityRow(4) Back Next TimeFormat blank"),
            ("activity-list-local", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(3) ActivityRow(4) Back Next TimeFormat blank"),
            ("activity-detail-local", Open, "Back blank"),
            ("activity-list-next", Open, "ActivityRow(0) ActivityRow(1) ActivityRow(2) ActivityRow(3) Back Next Prev TimeFormat blank"),
            ("activity-list-short", Open, "ActivityRow(0) ActivityRow(1) Back TimeFormat blank"),
            ("activity-empty", Open, "Back blank"),
            ("activity-failed", Open, "Back blank"),
            ("activity-unanswered", Open, "Back blank"),
            ("activity-detail-send-failed", Open, "Back blank"),
            ("activity-detail-close", Open, "Back blank"),
            ("activity-detail-onchain-pending", Open, "Back SpeedUp blank"),
            ("activity-detail-onchain-pending-locked", Open, "Back SpeedUp blank"),
            ("bump-rate", Open, "Back Next blank key"),
            ("bump-rate-min", Open, "Back blank key"),
            ("bump-confirm", Open, "Back SpeedUp blank"),
            ("bump-confirm-high", Open, "Back SpeedUp blank"),
            ("bump-sent", Open, "Back blank"),
            ("bump-confirmed", Open, "Back blank"),
            ("bump-failed", Open, "Back TryAgain blank"),
            ("bump-unknown", Open, "Back blank"),
            ("update-restarting", Open, ""),
            ("update-not-done", Open, ""),
            ("update-unanswered", Open, ""),
            ("amount-empty", Open, "Address Back blank key"),
            ("amount-typed", Open, "Address Back Invoice blank key"),
            ("amount-full", Open, "Address Back Invoice blank key"),
            ("amount-fiat", Open, "Back Invoice Unit blank key"),
            ("amount-fiat-stale", Open, "Back Invoice Unit blank key"),
            ("amount-fiat-expired", Open, "Back Unit blank key"),
            ("amount-fiat-unavailable", Open, "Back blank key"),
            ("amount-fiat-krw", Open, "Back Invoice Unit blank key"),
            ("receive-address-amount", Open, "Back blank"),
            ("invoice-asking", Open, "Back blank"),
            ("invoice-jit", Open, "Back Fee blank"),
            ("invoice-why", Open, "Code blank"),
            ("invoice-jit-large-fee", Open, "Back Fee blank"),
            ("invoice-channel", Open, "Back blank"),
            ("invoice-fiat", Open, "Back blank"),
            ("invoice-fiat-flipped", Open, "Back blank"),
            ("invoice-fiat-long", Open, "Back blank"),
            ("invoice-failed", Open, "Back blank"),
            ("invoice-deposit-joining", Open, "Back blank"),
            ("invoice-received", Open, "Back blank"),
            ("invoice-received-under-1-sat", Open, "Back blank"),
            ("invoice-fiat-paid", Open, "Back blank"),
            ("invoice-fiat-paid-flipped", Open, "Back blank"),
            ("invoice-received-channel", Open, "Back blank"),
            ("invoice-lapsed", Open, "Back blank"),
            ("invoice-expired", Open, "Back blank"),
            ("invoice-unwatched", Open, "Back blank"),
            ("pay-camera", Withheld, "Back TypeAddress blank"),
            ("pay-type-address", Open, "Back Next blank key"),
            ("pay-type-address-error", Open, "Back Next blank key"),
            ("pay-parsing", Open, "Back blank"),
            ("pay-preparing", Open, "Cancel blank"),
            ("pay-amount-empty", Open, "Back SendAll blank key"),
            ("pay-amount-typed", Open, "Back Next SendAll blank key"),
            ("pay-lnurl-amount", Open, "Back Next SendAll blank key"),
            ("pay-lnurl-amount-error", Open, "Back SendAll blank key"),
            ("pay-confirm", Open, "Cancel Pay blank"),
            ("pay-confirm-guarded", Open, "Cancel blank"),
            ("pay-confirm-expired", Open, "Back blank"),
            ("pay-confirm-lnurl-clamped", Open, "Cancel Pay blank"),
            ("pay-confirm-bolt11-send-all", Open, "Cancel Pay blank"),
            ("pay-sending", Open, "blank"),
            ("pay-sent", Open, "Back blank"),
            ("pay-sent-zero-fee", Open, "Back blank"),
            ("pay-sent-under-1-sat", Open, "Back blank"),
            ("pay-failed-retryable", Open, "Back TryAgain blank"),
            ("pay-failed-terminal", Open, "Back blank"),
            ("pay-onchain-amount", Open, "Back Next SendAll blank key"),
            (
                "pay-onchain-confirm",
                Open,
                "Cancel CustomFee FeeTier(Fast) FeeTier(Normal) FeeTier(Slow) Pay blank",
            ),
            ("pay-onchain-confirm-equal", Open, "Cancel CustomFee Pay blank"),
            (
                "pay-onchain-confirm-equal-warn",
                Open,
                "Cancel CustomFee Pay blank",
            ),
            ("pay-onchain-confirm-loading", Open, "Cancel blank"),
            (
                "pay-onchain-confirm-over-cap",
                Open,
                "Cancel CustomFee FeeTier(Fast) FeeTier(Normal) FeeTier(Slow) Pay blank",
            ),
            (
                "pay-onchain-confirm-slow-err",
                Open,
                "Cancel CustomFee FeeTier(Fast) FeeTier(Normal) FeeTier(Slow) Pay blank",
            ),
            (
                "pay-onchain-confirm-refused",
                Open,
                "Cancel CustomFee FeeTier(Fast) FeeTier(Normal) FeeTier(Slow) blank",
            ),
            (
                "pay-onchain-confirm-custom-over-cap",
                Open,
                "Cancel CustomFee Pay Speeds blank",
            ),
            (
                "pay-onchain-confirm-custom",
                Open,
                "Cancel CustomFee Pay Speeds blank",
            ),
            ("pay-onchain-custom-fee", Open, "Back Next blank key"),
            ("pay-onchain-rate-risen", Open, "Back RefreshFees blank"),
            ("pay-onchain-duplicate", Open, "Back SendAnyway blank"),
            ("pay-onchain-sent", Open, "Back blank"),
            ("pay-camera-failed", Open, "Back ScanAgain TypeAddress blank"),
            ("pay-parse-failed", Open, "Back ScanAgain TypeAddress blank"),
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
            ("pin-manage-mandatory", Open, "Back ChangePin blank"),
            ("pin-set", Open, "Back blank key"),
            ("pin-remove-confirm", Open, "Cancel Remove blank"),
            ("more-backup-set-pin", Withheld, ""),
            ("more-backup-words", Withheld, ""),
            ("welcome", Withheld, ""),
            ("welcome-not-saved", Withheld, ""),
            ("onboarding-currency", Withheld, ""),
            ("onboarding-currency-not-saved", Withheld, ""),
            ("onboarding-pin-prompt", Withheld, ""),
            ("onboarding-pin-mandatory", Withheld, ""),
            ("onboarding-pin-set", Withheld, ""),
            ("onboarding-pin-mismatch", Withheld, ""),
            ("onboarding-pin-storing", Withheld, ""),
            ("onboarding-pin-failed", Withheld, ""),
            ("setup-onboarding", Withheld, ""),
            ("onboarding-wallet", Withheld, ""),
            ("onboarding-wallet-not-created", Withheld, ""),
            ("onboarding-creating", Withheld, ""),
            ("onboarding-wallet-ready", Withheld, ""),
            ("onboarding-backup", Withheld, ""),
            ("onboarding-restore-count", Withheld, ""),
            ("onboarding-starting", Withheld, ""),
            ("onboarding-not-started", Withheld, ""),
            ("seed-backup-locked", Withheld, ""),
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
            ("halted-lease-held", Open, ""),
            ("halted-takeover-confirm", Open, ""),
            ("halted-store-not-found", Open, ""),
            ("halted-start-fresh-confirm", Open, ""),
            ("halted-support", Open, "Support"),
            ("halted-lease-held-support", Open, "Support"),
            ("halted-takeover-confirm-support", Open, "Support"),
            ("halted-start-fresh-confirm-support", Open, "Support"),
            (
                "status-routing-paused-support",
                Open,
                "Receive RoutingSupport Settings blank",
            ),
            ("support-halted-qr", Open, "Back"),
            ("support-routing-qr", Open, "Back blank"),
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
            ("setup-onboarding", Open, "Back More Scan blank"),
        ]
        .map(|(name, capture, open)| (name, capture, open.to_owned()));
        assert_eq!(found, expected);
    }

    const fn asks(request: &Request) -> &'static str {
        match request {
            Request::Acknowledge(_) => "acknowledge",
            Request::Activity { .. } => "activity",
            Request::Address => "address",
            Request::BackToCurrency => "back-to-currency",
            Request::BackToWelcome => "back-to-welcome",
            Request::BumpOnchain { .. } => "bump-onchain",
            Request::CancelSweepResolve => "cancel-sweep-resolve",
            Request::ChooseCurrency(_) => "choose-currency",
            Request::ChooseMode(_) => "choose-mode",
            Request::ConfirmRunningBackup { .. } => "confirm-running-backup",
            Request::ConfirmSeedBackup(_) => "confirm-seed-backup",
            Request::Create(_) => "create",
            Request::CreateMerchantSeed => "create-merchant-seed",
            Request::EstimateFee { .. } => "estimate",
            Request::FinishOnboarding => "finish-onboarding",
            Request::ForceTakeover { .. } => "force-takeover",
            Request::Import(_) => "import",
            Request::Invoice { .. } => "invoice",
            Request::Join { .. } => "join",
            Request::ParseInvoice { .. } => "parse",
            Request::PreflightOnchainCustom { .. } => "preflight-onchain-custom",
            Request::PreflightOnchainTiers { .. } => "preflight-onchain-tiers",
            Request::PrepareBolt11SendAll { .. } => "prepare-bolt11-send-all",
            Request::PrepareLnurl { .. } => "prepare-lnurl",
            Request::ReadBump { .. } => "read-bump",
            Request::ReadSeedForBackup { .. } => "read-seed-for-backup",
            Request::ReadSweep { .. } => "read-sweep",
            Request::RemovePin { .. } => "remove-pin",
            Request::RemoveSweep { .. } => "remove-sweep",
            Request::ResolveSweep { .. } => "resolve-sweep",
            Request::SaveSweep { .. } => "save-sweep",
            Request::SaveTimeZone { .. } => "save-time-zone",
            Request::Scan { .. } => "scan",
            Request::Send { .. } => "send",
            Request::SendOnchain { .. } => "send-onchain",
            Request::SetBalanceDisplay { .. } => "set-balance-display",
            Request::SetCurrency { .. } => "set-currency",
            Request::SetMode { .. } => "set-mode",
            Request::SetPin { .. } => "set-pin",
            Request::SetQrOrientation { .. } => "set-qr-orientation",
            Request::SetSweepEnabled { .. } => "set-sweep-enabled",
            Request::Setup { .. } => "setup",
            Request::SkipPin => "skip-pin",
            Request::StartFreshStore { .. } => "start-fresh-store",
            Request::SweepNow { .. } => "sweep-now",
            Request::UnlockSetup { .. } => "unlock-setup",
            Request::Update { .. } => "update",
            Request::VerifyPin { .. } => "verify-pin",
        }
    }

    /// None of these stores a seed or a network, or asks for the updater; a setting is not secret.
    #[test]
    fn a_scripts_taps_ask_only_to_read_keep_a_time_zone_and_for_an_address_invoice_and_send() {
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
                "bump-onchain",
                "cancel-sweep-resolve",
                "estimate",
                "invoice",
                "parse",
                "preflight-onchain-custom",
                "preflight-onchain-tiers",
                "prepare-bolt11-send-all",
                "prepare-lnurl",
                "read-bump",
                "read-sweep",
                "remove-sweep",
                "resolve-sweep",
                "save-sweep",
                "save-time-zone",
                "scan",
                "send",
                "send-onchain",
                "set-balance-display",
                "set-currency",
                "set-mode",
                "set-qr-orientation",
                "set-sweep-enabled",
                "sweep-now"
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
            Target::Button(Button::SendAll),
            Target::Button(Button::TryAgain),
            Target::Button(Button::TypeAddress),
            Target::Key(Key::Layer),
        ];
        assert_eq!(pay_open.map(on_pay), [Open; 9]);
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
                restart: Restart::PinUnlock { .. },
                ..
            }
        ));
        assert!(points().all(|point| model.act(point) == Withheld));
    }

    #[test]
    fn halted_support_act_is_withheld_on_unknown_network_and_every_non_support_target() {
        let mut config_halt = sample("halted-config");
        config_halt.set_device_info(true, "support@example.com".parse().ok());
        assert_eq!(config_halt.network, None);
        assert_eq!(config_halt.capture(), Open);
        assert!(points().all(|point| config_halt.act(point) == Withheld));

        let lease_support = sample("halted-lease-held-support");
        assert_eq!(lease_support.act(crate::layout::TOGGLE.center()), Open);
        assert_eq!(lease_support.act(Point::new(10, 10)), Withheld);
        assert_eq!(lease_support.act(crate::button::AREA.center()), Withheld);
        assert_eq!(lease_support.act(crate::button::UPPER.center()), Withheld);
    }

    /// Every onboarding screen: welcome, a shop till's steps, seed setup, setup at boot and
    /// behind the PIN, and setup opened by hand.
    fn onboarding_screens(network: Option<Network>) -> Vec<(&'static str, Model)> {
        let locked = |name, buttons: &str| {
            let mut model = sample("status-running");
            model.phase = Phase::SetupLocked(Box::new(SetupGate::new(&PinSession::default())));
            let model = buttons.chars().fold(model, |model, digit| {
                model
                    .tapped(Target::Key(Key::Char(digit)), crate::sample::NOW)
                    .0
            });
            (name, model)
        };
        samples()
            .into_iter()
            .filter(|sample| {
                matches!(
                    sample.model.phase,
                    Phase::Onboarding(_)
                        | Phase::Seed(_)
                        | Phase::SeedLocked(_)
                        | Phase::Setup(_)
                        | Phase::Welcome(_)
                )
            })
            .map(|sample| (sample.name, sample.model))
            .chain(opened_by_hand())
            .chain([
                locked("setup-locked", ""),
                locked("setup-locked-typed", "12"),
            ])
            .map(|(name, mut model)| {
                model.network = network;
                (name, model)
            })
            .collect()
    }

    fn targets(model: &Model) -> impl Iterator<Item = (Point, Option<Target>)> {
        points().map(|point| (point, Target::at(model, point)))
    }

    #[test]
    fn on_regtest_onboarding_is_captured_but_for_the_viewfinder() {
        let screens = onboarding_screens(Some(Network::Regtest));
        for (name, model) in &screens {
            let expected = if model.is_camera_open() {
                Withheld
            } else {
                Open
            };
            assert_eq!(model.capture(), expected, "{name}");
        }
        let cameras: Vec<_> = screens
            .iter()
            .filter(|(_, model)| model.is_camera_open())
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(cameras, ["setup-camera", "setup-camera"]);
    }

    #[test]
    fn on_regtest_every_onboarding_target_is_tapped() {
        for (name, model) in onboarding_screens(Some(Network::Regtest)) {
            for (point, target) in targets(&model) {
                assert_eq!(model.act(point), Open, "{name} {target:?} {point:?}");
            }
        }
    }

    #[test]
    fn on_regtest_the_onboarding_samples_reach_each_kind_of_target() {
        let reached: BTreeSet<_> = onboarding_screens(Some(Network::Regtest))
            .iter()
            .flat_map(|(_, model)| targets(model))
            .filter_map(|(_, target)| target)
            .map(|target| match target {
                Target::Button(button) => format!("{button:?}"),
                Target::Key(_) => "key".to_owned(),
                Target::Letter(_) => "letter".to_owned(),
                Target::Offered(_) => "offered".to_owned(),
                Target::Row(_) => "row".to_owned(),
                Target::Word(_) => "word".to_owned(),
                other => format!("{other:?}"),
            })
            .collect();
        let expected = [
            "Back",
            "BackUpLater",
            "BackUpNow",
            "Create",
            "CreateWallet",
            "Import",
            "Join",
            "More",
            "Networks",
            "Next",
            "Other",
            "PickCurrency(Aud)",
            "PickCurrency(Cad)",
            "PickCurrency(Eur)",
            "PickCurrency(Gbp)",
            "PickCurrency(Jpy)",
            "PickCurrency(Krw)",
            "PickCurrency(Sats)",
            "PickCurrency(Usd)",
            "PickMode(Merchant)",
            "PickMode(Personal)",
            "Restore",
            "RestoreWallet",
            "Scan",
            "ScanAgain",
            "ScanQr",
            "SetPin",
            "SkipPin",
            "TwelveWords",
            "TwentyFourWords",
            "Written",
            "key",
            "letter",
            "offered",
            "row",
            "word",
        ]
        .map(str::to_owned);
        assert_eq!(reached, BTreeSet::from(expected));
    }

    #[test]
    fn off_regtest_onboarding_stays_as_it_was() {
        for network in [None, Some(Network::Mutinynet)] {
            for (name, model) in onboarding_screens(network) {
                assert_eq!(model.scan_permission(), Withheld, "{name} {network:?}");
                let by_hand_list = matches!(
                    &model.phase,
                    Phase::Running { screen: Screen::Setup { setup, .. }, .. }
                        if setup.view == View::Networks
                );
                let capture = if by_hand_list { Open } else { Withheld };
                assert_eq!(model.capture(), capture, "{name} {network:?}");
                for (point, target) in targets(&model) {
                    let listed = matches!(
                        target,
                        None | Some(Target::Button(Button::Back | Button::More | Button::Scan))
                    );
                    let act = if by_hand_list && listed {
                        Open
                    } else {
                        Withheld
                    };
                    assert_eq!(model.act(point), act, "{name} {network:?} {target:?}");
                }
            }
        }
    }

    #[test]
    fn a_regtest_script_scans_into_both_camera_screens() {
        for (name, model) in onboarding_screens(Some(Network::Regtest)) {
            let expected = if model.is_camera_open() {
                Open
            } else {
                Withheld
            };
            assert_eq!(model.scan_permission(), expected, "{name}");
        }
        let mut pay = sample("pay-camera");
        pay.network = Some(Network::Regtest);
        assert_eq!(pay.scan_permission(), Open);
        assert_eq!(pay.capture(), Withheld);
    }

    #[test]
    fn no_script_taps_update_or_sees_a_viewfinder() {
        let update = Target::Button(Button::Update);
        assert_eq!(onboarding(update), Withheld);
        for network in [None, Some(Network::Mutinynet), Some(Network::Regtest)] {
            let screens = samples()
                .into_iter()
                .map(|sample| (sample.name, sample.model))
                .chain(onboarding_screens(network));
            for (name, mut model) in screens {
                model.network = network;
                if model.is_camera_open() {
                    assert_eq!(model.capture(), Withheld, "{name} {network:?}");
                }
                if let Phase::Running { screen, .. } = &model.phase {
                    assert_eq!(on(network, screen, update), Withheld, "{name} {network:?}");
                }
                for (point, target) in targets(&model) {
                    if target == Some(update) {
                        assert_eq!(model.act(point), Withheld, "{name} {network:?}");
                    }
                }
            }
        }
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

    #[test]
    fn sweep_screen_permissions_cover_all_states_and_networks() {
        let now = crate::sample::NOW;
        let target = crate::sweep::SweepTargetText::new("till@example.com").unwrap();
        let make = |network, sweep: crate::sweep::SweepScreen| {
            let mut model = sample("sweep-off");
            model.network = network;
            if let Phase::Running { screen, .. } = &mut model.phase {
                *screen = Screen::Sweep {
                    kept: crate::model::Kept::Nothing,
                    sweep: Box::new(sweep),
                };
            }
            model
        };

        for network in [Some(Network::Regtest), Some(Network::Mutinynet)] {
            let cam = make(network, crate::sweep::SweepScreen::Camera { started: now });
            assert_eq!(cam.capture(), Withheld);
            assert_eq!(cam.scan_permission(), Open);
            assert!(points().any(|p| cam.act(p) == Open));

            let active = make(
                network,
                crate::sweep::SweepScreen::Active {
                    notice: None,
                    status: crate::sweep::SweepUiStatus::Idle,
                    target: target.clone(),
                },
            );
            assert_eq!(active.capture(), Open);
            assert_eq!(active.scan_permission(), Withheld);
            assert!(points().any(|p| active.act(p) == Open));
        }

        for sweep in [
            crate::sweep::SweepScreen::Camera { started: now },
            crate::sweep::SweepScreen::Off { notice: None },
            crate::sweep::SweepScreen::Active {
                notice: None,
                status: crate::sweep::SweepUiStatus::Idle,
                target,
            },
        ] {
            let model = make(None, sweep);
            assert_eq!(model.capture(), Withheld);
            assert_eq!(model.scan_permission(), Withheld);
            assert!(points().all(|p| model.act(p) == Withheld));
        }
    }
}
