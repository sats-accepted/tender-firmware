//! Specs 01 and 02, Screens: what a tap lands on, a button, a key or a row.

use embedded_graphics::prelude::Point;

use crate::button::{Bar, Button};
use crate::keyboard::Key;
use crate::model::{Model, Phase, Screen};

/// What a tap on the model's screen acts on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Button(Button),
    Key(Key),
    /// The networks screen's row for a hidden network.
    Other,
    /// A network on the networks screen, by its index among all the scan's rows.
    Row(usize),
}

impl From<Button> for Target {
    fn from(button: Button) -> Self {
        Self::Button(button)
    }
}

impl Target {
    /// What `point` lands on in the model's screen, if anything that takes a tap.
    pub(crate) fn at(model: &Model, point: Point) -> Option<Self> {
        Bar::on(model)
            .at(point)
            .map(Self::Button)
            .or_else(|| match &model.phase {
                Phase::Running {
                    screen: Screen::Setup { setup, .. },
                    ..
                }
                | Phase::Setup(setup) => setup.at(point),
                Phase::Halted { .. } | Phase::Running { .. } | Phase::Starting { .. } => None,
            })
    }
}
