//! Spec 01, Screens: taps, from samples of where the finger is, in panel coordinates.

use embedded_graphics::prelude::Point;

use crate::button::{AREA, Button};
use crate::model::Model;

/// The finger between samples.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Touch {
    /// Down since a press, on the button it landed on if any, last read at `at`.
    Down { button: Option<Button>, at: Point },
    #[default]
    Up,
}

impl Touch {
    /// The touch after the finger was read at `sample`, `None` if lifted, and the button it
    /// tapped, if lifting it made a tap on the model's screen.
    #[must_use]
    pub fn sampled(self, model: &Model, sample: Option<Point>) -> (Self, Option<Button>) {
        let shown = Button::on(model);
        match (self, sample) {
            (Self::Down { button, at }, None) => (
                Self::Up,
                button.filter(|&button| shown == Some(button) && AREA.contains(at)),
            ),
            (Self::Down { button, .. }, Some(at)) => (Self::Down { button, at }, None),
            (Self::Up, None) => (Self::Up, None),
            (Self::Up, Some(at)) => (
                Self::Down {
                    button: shown.filter(|_| AREA.contains(at)),
                    at,
                },
                None,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Phase, Step};
    use crate::sample::address;
    use crate::sample::samples;
    use crate::spinner::Spinner;

    const ON: Point = Point::new(AREA.top_left.x + 1, AREA.top_left.y + 1);
    /// The row above the button.
    const OFF: Point = Point::new(ON.x, AREA.top_left.y - 1);

    fn status() -> Model {
        let [_, running, ..] = samples();
        running.model
    }

    /// The buttons tapped as the finger is read at each of `samples` in turn.
    fn tapped(model: &Model, samples: &[Option<Point>]) -> Vec<Button> {
        samples
            .iter()
            .scan(Touch::Up, |touch, &sample| {
                let (next, tapped) = touch.sampled(model, sample);
                *touch = next;
                Some(tapped)
            })
            .flatten()
            .collect()
    }

    #[test]
    fn a_press_and_release_inside_the_receive_button_taps_it() {
        assert_eq!(
            tapped(&status(), &[Some(ON), Some(ON), None]),
            [Button::Receive]
        );
    }

    #[test]
    fn the_release_is_where_the_finger_was_last_read() {
        let back_in = [Some(ON), Some(OFF), Some(ON), None];
        assert_eq!(tapped(&status(), &back_in), [Button::Receive]);
        assert_eq!(tapped(&status(), &[Some(ON), Some(OFF), None]), []);
    }

    #[test]
    fn a_press_outside_every_button_taps_nothing_wherever_it_is_released() {
        assert_eq!(tapped(&status(), &[Some(OFF), Some(ON), None]), []);
        assert_eq!(tapped(&status(), &[Some(OFF), None]), []);
    }

    #[test]
    fn a_screen_without_a_button_takes_no_taps() {
        let starting = Model {
            phase: Phase::Starting {
                spinner: Spinner::default(),
                step: Step::Wifi,
            },
            ..status()
        };
        assert_eq!(tapped(&starting, &[Some(ON), None]), []);
    }

    #[test]
    fn the_receive_screen_takes_a_tap_on_back() {
        let receiving = status().tapped(Button::Receive, address);
        assert_eq!(tapped(&receiving, &[Some(ON), None]), [Button::Back]);
    }

    #[test]
    fn a_release_taps_only_the_button_the_screen_still_shows() {
        let (down, _) = Touch::Up.sampled(&status(), Some(ON));
        let receiving = status().tapped(Button::Receive, address);
        assert_eq!(down.sampled(&receiving, None), (Touch::Up, None));
    }
}
