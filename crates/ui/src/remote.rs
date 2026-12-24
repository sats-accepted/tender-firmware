//! Spec 05, Permissions: what a script on the console may see of the screens and tap on them.

use embedded_graphics::prelude::Point;

use crate::button::Button;
use crate::keyboard::Key;
use crate::model::{Model, Phase, Screen};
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
            Phase::Halted { .. } => Permission::Open,
            Phase::Running { screen, .. } => running(screen),
            Phase::Seed(_) | Phase::Setup(_) | Phase::Starting { .. } => Permission::Withheld,
        }
    }

    /// Whether a script may press or release at `point`, on what this model's screen has there.
    #[must_use]
    pub fn act(&self, point: Point) -> Permission {
        let screen = match &self.phase {
            Phase::Running { screen, .. } => running(screen),
            Phase::Halted { .. } | Phase::Seed(_) | Phase::Setup(_) | Phase::Starting { .. } => {
                Permission::Withheld
            }
        };
        match screen {
            Permission::Open => Target::at(self, point).map_or(Permission::Open, on),
            Permission::Withheld => Permission::Withheld,
        }
    }
}

/// Every field is named, so that a new one has to be decided here.
const fn running(screen: &Screen) -> Permission {
    match screen {
        Screen::Amount { amount: _, kept: _ }
        | Screen::Invoice {
            invoicing: _,
            kept: _,
        }
        | Screen::Receive {
            receive: _,
            amount: _,
        }
        | Screen::Status(_)
        | Screen::Why {
            ticket: _,
            invoice: _,
            fee: _,
            kept: _,
        } => Permission::Open,
        Screen::Setup { setup, kept: _ } => wifi(setup),
    }
}

/// Wi-Fi opened from the running status screen: its list is open, what a choice leads to is not.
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
        View::Joining(_) | View::Name(_) | View::Password(_) => Permission::Withheld,
    }
}

const fn on(target: Target) -> Permission {
    match target {
        Target::Button(
            Button::Address
            | Button::Back
            | Button::Code
            | Button::Invoice
            | Button::More
            | Button::Receive
            | Button::Scan
            | Button::Wifi,
        )
        | Target::Fee
        | Target::Key(Key::Backspace | Key::Char(_)) => Permission::Open,
        Target::Button(
            Button::Cancel
            | Button::Create
            | Button::Import
            | Button::Install
            | Button::Join
            | Button::Networks
            | Button::Next
            | Button::Restore
            | Button::TwelveWords
            | Button::TwentyFourWords
            | Button::Written,
        )
        | Target::Key(Key::Layer | Key::Shift | Key::Show | Key::Space)
        | Target::Letter(_)
        | Target::Offered(_)
        | Target::Other
        | Target::Row(_)
        | Target::Word(_) => Permission::Withheld,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use emlit_seed::words::Letter;

    use super::Permission::{Open, Withheld};
    use super::*;
    use crate::boundary::Request;
    use crate::frame::{HEIGHT, WIDTH};
    use crate::model::Time;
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
    fn each_sample_screen_has_its_permissions() {
        let found: Vec<_> = samples()
            .into_iter()
            .map(|sample| (sample.name, sample.model.capture(), open(&sample.model)))
            .collect();
        let expected = [
            ("status-starting", Withheld, ""),
            ("status-running", Open, "Receive Wifi blank"),
            ("status-held", Open, "Receive Wifi blank"),
            ("status-never-synced", Open, "Receive Wifi blank"),
            ("status-supply", Open, "Receive Wifi blank"),
            ("status-halted", Open, ""),
            ("receive", Open, "Back blank"),
            ("receive-failed", Open, "Back blank"),
            ("receive-asking", Open, "Back blank"),
            ("receive-unanswered", Open, "Back blank"),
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
            ("setup-networks", Withheld, ""),
            ("setup-networks-more", Withheld, ""),
            ("setup-scanning", Withheld, ""),
            ("setup-no-networks", Withheld, ""),
            ("setup-scan-failed", Withheld, ""),
            ("setup-unanswered", Withheld, ""),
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
            Request::Address => "address",
            Request::Create(_) => "create",
            Request::Import(_) => "import",
            Request::Invoice { .. } => "invoice",
            Request::Join(_) => "join",
            Request::Scan => "scan",
            Request::Setup => "setup",
        }
    }

    /// None of these stores a seed or a network.
    #[test]
    fn a_scripts_taps_ask_only_for_an_address_an_invoice_and_a_scan() {
        let models = samples()
            .into_iter()
            .map(|sample| sample.model)
            .chain(opened_by_hand().map(|(_, model)| model));
        let asked: BTreeSet<_> = models
            .flat_map(|model| {
                points()
                    .filter(|&point| model.act(point) == Open)
                    .filter_map(|point| Target::at(&model, point))
                    .filter_map(|target| {
                        model
                            .clone()
                            .tapped(target, Time(core::time::Duration::ZERO))
                            .1
                    })
                    .map(|request| asks(&request))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(asked, BTreeSet::from(["address", "invoice", "scan"]));
    }

    #[test]
    fn a_script_taps_only_the_open_targets() {
        let open = [
            Target::Button(Button::Address),
            Target::Button(Button::Back),
            Target::Button(Button::Code),
            Target::Button(Button::Invoice),
            Target::Button(Button::More),
            Target::Button(Button::Receive),
            Target::Button(Button::Scan),
            Target::Button(Button::Wifi),
            Target::Fee,
            Target::Key(Key::Backspace),
            Target::Key(Key::Char('1')),
        ];
        let withheld = [
            Target::Button(Button::Cancel),
            Target::Button(Button::Create),
            Target::Button(Button::Import),
            Target::Button(Button::Install),
            Target::Button(Button::Join),
            Target::Button(Button::Networks),
            Target::Button(Button::Next),
            Target::Button(Button::Restore),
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
        assert_eq!(open.map(on), [Open; 11]);
        assert_eq!(withheld.map(on), [Withheld; 20]);
    }
}
