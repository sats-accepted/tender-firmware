//! Specs 01 and 04, Screens: taps, from samples of where the finger is, in panel coordinates.

use embedded_graphics::prelude::Point;

use crate::model::Model;
use crate::target::Target;

/// The finger between samples, and what of `T` the press landed on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Touch<T = Target> {
    /// Down since a press, on what it landed on if anything, last read at `at`.
    Down { target: Option<T>, at: Point },
    #[default]
    Up,
}

impl Touch {
    /// The touch after the finger was read at `sample`, `None` if lifted, and what it tapped,
    /// if lifting it made a tap on the model's screen: a release on what the press landed on.
    #[must_use]
    pub fn sampled(self, model: &Model, sample: Option<Point>) -> (Self, Option<Target>) {
        self.sampled_on(|point| Target::at(model, point), sample)
    }
}

impl<T: Copy + PartialEq> Touch<T> {
    /// As [`Touch::sampled`], on a screen where `on` gives what a point lands on.
    #[must_use]
    pub fn sampled_on(
        self,
        on: impl Fn(Point) -> Option<T>,
        sample: Option<Point>,
    ) -> (Self, Option<T>) {
        match (self, sample) {
            (Self::Down { target, at }, None) => {
                (Self::Up, target.filter(|&target| on(at) == Some(target)))
            }
            (Self::Down { target, .. }, Some(at)) => (Self::Down { target, at }, None),
            (Self::Up, None) => (Self::Up, None),
            (Self::Up, Some(at)) => (Self::Down { target: on(at), at }, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::button::{Button, RIGHT};
    use crate::model::{Phase, Step};
    use crate::sample::{NOW, samples};
    use crate::spinner::Spinner;

    /// Inside Receive on the status screen, Address on the amount screen and Back on receive.
    const ON: Point = Point::new(RIGHT.top_left.x + 1, RIGHT.top_left.y + 1);
    /// The row above the button.
    const OFF: Point = Point::new(ON.x, RIGHT.top_left.y - 1);

    fn status() -> Model {
        samples().swap_remove(1).model
    }

    /// The receive screen, after Receive and Address.
    fn receiving() -> Model {
        let (amount, _) = status().tapped(Button::Receive, NOW);
        amount.tapped(Button::Address, NOW).0
    }

    /// What is tapped as the finger is read at each of `samples` in turn.
    fn tapped(model: &Model, samples: &[Option<Point>]) -> Vec<Target> {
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
            [Target::from(Button::Receive)]
        );
    }

    #[test]
    fn the_release_is_where_the_finger_was_last_read() {
        let back_in = [Some(ON), Some(OFF), Some(ON), None];
        assert_eq!(tapped(&status(), &back_in), [Target::from(Button::Receive)]);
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
        assert_eq!(
            tapped(&receiving(), &[Some(ON), None]),
            [Target::from(Button::Back)]
        );
    }

    #[test]
    fn the_amount_screen_takes_a_tap_on_address() {
        let (amount, _) = status().tapped(Button::Receive, NOW);
        assert_eq!(
            tapped(&amount, &[Some(ON), None]),
            [Target::from(Button::Address)]
        );
    }

    /// The sample `name`.
    fn sample(name: &str) -> Model {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .unwrap()
            .model
    }

    /// On the rows under the invoice's code, and above them on the code.
    const FEE: Point = Point::new(160, 390);
    const CODE: Point = Point::new(160, 300);

    #[test]
    fn a_tap_on_an_invoices_fee_follows_the_buttons_rules() {
        let charged = sample("invoice-jit");
        let tap = |samples: &[Option<Point>]| tapped(&charged, samples);
        assert_eq!(tap(&[Some(FEE), None]), [Target::Fee]);
        assert_eq!(
            tap(&[Some(FEE), Some(CODE), Some(FEE), None]),
            [Target::Fee]
        );
        assert_eq!(tap(&[Some(FEE), Some(CODE), None]), []);
        assert_eq!(tap(&[Some(CODE), Some(FEE), None]), []);
        assert_eq!(tap(&[Some(FEE), Some(ON), None]), []);
        assert_eq!(tapped(&sample("invoice-channel"), &[Some(FEE), None]), []);
    }

    #[test]
    fn a_release_taps_no_fee_once_the_code_is_gone() {
        let (down, _) = Touch::Up.sampled(&sample("invoice-jit"), Some(FEE));
        assert_eq!(
            down.sampled(&sample("invoice-lapsed"), None),
            (Touch::Up, None)
        );
    }

    #[test]
    fn a_release_taps_only_the_button_the_screen_still_shows() {
        let (down, _) = Touch::Up.sampled(&status(), Some(ON));
        assert_eq!(down.sampled(&receiving(), None), (Touch::Up, None));
    }
}
