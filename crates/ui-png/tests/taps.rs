//! Spec 01, the iteration loop: a script of taps drives the screens on the host, and the frame
//! after each tap matches its golden.

use core::time::Duration;
use std::error::Error;

use emlit_ui::{Answer, Frame, Model, Point, Request, Time, Touch, draw, sample_address, samples};

mod common;

/// Each tap's point in panel coordinates and the golden the frame after it matches.
const SCRIPT: [(Point, &str); 4] = [
    (Point::new(237, 444), "amount-empty"),
    (Point::new(160, 444), "receive"),
    (Point::new(160, 200), "receive"),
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
                    | Request::Create(_)
                    | Request::Import(_)
                    | Request::Invoice { .. }
                    | Request::Join(_)
                    | Request::Scan
                    | Request::Setup,
                ),
            ) => model,
            (model, Some(Request::Address)) => {
                model.answered(Answer::Address(sample_address()), Time(Duration::ZERO))
            }
        },
    }
}

#[test]
fn a_script_of_taps_goes_to_the_receive_screen_and_back() -> Result<(), Box<dyn Error>> {
    let running = samples().swap_remove(1);
    let mut frame = Frame::new();
    let failures = SCRIPT
        .iter()
        .enumerate()
        .scan(running.model, |model, (step, &(at, golden))| {
            *model = tapped(model.clone(), at);
            draw(model, &mut frame);
            Some(common::compared(&frame, golden, &format!("tap-{step}")))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{failures:#?}\ncompare tests/golden/tap-<step>.actual.png"
    );
    Ok(())
}
