//! Spec 01, the iteration loop: every sample's screen matches its golden PNG.

use std::error::Error;

use emlit_ui::{Frame, draw, draw_updater, samples, updater_samples};

mod common;

#[test]
fn every_sample_matches_its_golden() -> Result<(), Box<dyn Error>> {
    let mut frame = Frame::new();
    let screens = samples().into_iter().map(|sample| {
        draw(&sample.model, &mut frame);
        (sample.name, frame.clone())
    });
    let mut updater_frame = Frame::new();
    let updaters = updater_samples().into_iter().map(|(name, updater)| {
        draw_updater(&updater, &mut updater_frame);
        (name, updater_frame.clone())
    });
    let failures = screens
        .chain(updaters)
        .map(|(name, frame)| common::compared(&frame, name, name))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{failures:#?}\ncompare tests/golden/<name>.actual.png, and run `just golden` if the \
         change is meant"
    );
    Ok(())
}

#[test]
fn a_redraw_leaves_nothing_of_the_last_screen() {
    let fresh = |model| {
        let mut frame = Frame::new();
        draw(model, &mut frame);
        frame
    };
    let mut reused = Frame::new();
    assert!(
        samples()
            .iter()
            .rev()
            .chain(samples().iter())
            .all(|sample| {
                draw(&sample.model, &mut reused);
                reused == fresh(&sample.model)
            })
    );
}
