//! Specs 01, 02, 03 and 04: what a tap lands on, a button, a key, a row, a word or a fee.

use embedded_graphics::prelude::Point;
use tender_fw_seed::words::Letter;

use crate::amount_entry;
use crate::button::{Bar, Button};
use crate::keyboard::Key;
use crate::layout;
use crate::model::{Invoicing, Model, Phase, Restart, Screen};
use crate::onchain::FeeTier;
use crate::pay::PayScreen;
use crate::receive;
use crate::settings;
use crate::status;
use crate::time_zone;
use crate::welcome;

/// What a tap on the model's screen acts on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    /// A row of the activity list, by its place on the screen.
    ActivityRow(usize),
    Button(Button),
    /// The rows under an invoice's code that state the LSP's fee: a tap asks why.
    Fee,
    /// A confirmation speed tier on the on-chain confirm screen.
    FeeTier(FeeTier),
    /// A key of the setup keyboard (spec 02) or of the amount screen's keypad.
    Key(Key),
    /// A letter key of the word screen's keyboard (spec 03).
    Letter(Letter),
    /// A word the word screen offers, by its place among them (spec 03).
    Offered(usize),
    /// The networks screen's row for a hidden network.
    Other,
    /// The degraded-routing warning strip on the running status screen: opens Support QR.
    RoutingSupport,
    /// A network on the networks screen, by its index among all the scan's rows.
    Row(usize),
    /// The activity list's toggle between ages and dates.
    TimeFormat,
    /// The amount screen's toggle between sats and the local currency.
    Unit,
    /// A word on the review screen, by its place in the phrase (spec 03).
    Word(usize),
}

impl From<Button> for Target {
    fn from(button: Button) -> Self {
        Self::Button(button)
    }
}

impl Target {
    /// What `point` lands on in the model's screen, if anything that takes a tap.
    #[expect(clippy::too_many_lines, reason = "one arm per screen")]
    pub(crate) fn at(model: &Model, point: Point) -> Option<Self> {
        Bar::on(model)
            .at(point)
            .map(Self::Button)
            .or_else(|| match &model.phase {
                Phase::Running {
                    screen: Screen::Activity { activity, .. },
                    ..
                } => activity.at(point),
                Phase::Running {
                    screen: Screen::Amount { entry, local, .. },
                    ..
                } => {
                    if entry.toggle_at(*local, point) {
                        Some(Self::Unit)
                    } else {
                        entry.at(point).map(Self::Key)
                    }
                }
                Phase::Running {
                    screen: Screen::Bump { bump, .. },
                    ..
                } => bump.at(point),
                Phase::Running {
                    screen:
                        Screen::Pay {
                            pay: PayScreen::SendAmount { amount, .. },
                            ..
                        },
                    ..
                } => amount_entry::at(*amount, point).map(Self::Key),
                Phase::Running {
                    screen:
                        Screen::Pay {
                            pay: PayScreen::Onchain(onchain),
                            ..
                        },
                    ..
                } => onchain.at(point),
                Phase::Running {
                    screen:
                        Screen::Invoice {
                            invoicing: Invoicing::Shown { invoice, .. },
                            ..
                        },
                    ..
                } => receive::on_fee(invoice, model.preferences.mode, point).then_some(Self::Fee),
                Phase::Halted {
                    restart: Restart::PinUnlock { unlock, .. },
                    ..
                }
                | Phase::SeedLocked(unlock) => unlock.at(point),
                Phase::Halted { restart, .. }
                    if model.support_email.is_some()
                        && restart.shows_support()
                        && layout::TOGGLE.contains(point) =>
                {
                    Some(Self::Button(Button::Support))
                }
                Phase::Running {
                    screen: Screen::Pin { pin, .. },
                    ..
                } => pin.at(point, model.session.mandatory),
                Phase::Running {
                    screen: Screen::Setup { setup, .. },
                    ..
                }
                | Phase::Setup(setup) => setup.at(point),
                Phase::Running {
                    screen: Screen::Settings(_),
                    ..
                } => settings::at(model.preferences.mode, point).map(Self::Button),
                Phase::Running {
                    screen: Screen::More(_),
                    ..
                } => settings::more_at(
                    model.preferences,
                    model.backup_needed,
                    model.sweep_configured,
                    point,
                )
                .map(Self::Button),
                Phase::Running {
                    screen: Screen::Sweep { sweep, .. },
                    ..
                } => sweep.at(model.preferences.mode, point),
                Phase::Running {
                    screen: Screen::Choosing { choosing, .. },
                    ..
                } => choosing.at(point).map(Self::Button),
                Phase::Running {
                    screen: Screen::TimeZone { offset, .. },
                    ..
                } => time_zone::at(*offset, point).map(Self::Button),
                Phase::Running {
                    age,
                    readings,
                    screen: Screen::Status(_),
                } => status::at(
                    readings,
                    *age,
                    model.preferences,
                    model.support_email.is_some(),
                    point,
                ),
                Phase::Onboarding(onboarding) => onboarding.at(point, model.session.mandatory),
                Phase::Seed(seed) => seed.at(point),
                Phase::SetupLocked(gate) => gate.at(point),
                Phase::Welcome(_) => welcome::at(point).map(Self::Button),
                Phase::Halted { .. } | Phase::Running { .. } | Phase::Starting { .. } => None,
            })
    }
}
