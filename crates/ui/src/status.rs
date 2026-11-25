//! Spec 01, Screens: the status screen.

use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use profont::{
    PROFONT_9_POINT, PROFONT_12_POINT, PROFONT_14_POINT, PROFONT_18_POINT, PROFONT_24_POINT,
};

use crate::frame::Frame;
use crate::layout::{
    BODY, GOOD, LINE, LINE_HEIGHT, MUTED, SUBTITLE, WAIT, blank, failure, text, title,
};
use crate::model::{Network, Readings, Step};
use crate::text::fitting;

/// Fonts for the balance, largest first, and the one it falls back to.
const BALANCE: [&MonoFont<'static>; 3] = [&PROFONT_24_POINT, &PROFONT_18_POINT, &PROFONT_14_POINT];
const BALANCE_FALLBACK: &MonoFont<'static> = &PROFONT_12_POINT;
/// Fonts for the lines under the balance, which fit a `u64` at the fallback.
const DETAIL: [&MonoFont<'static>; 1] = [&PROFONT_12_POINT];
const DETAIL_FALLBACK: &MonoFont<'static> = &PROFONT_9_POINT;

pub fn halted(network: Network, error: &str, frame: &mut Frame) {
    blank(network, frame);
    failure("Halted", error, frame);
}

pub fn running(network: Network, readings: &Readings, frame: &mut Frame) {
    titled(network, "Running", GOOD, frame);
    figures(readings, frame);
}

pub fn starting(network: Network, step: Step, frame: &mut Frame) {
    titled(network, "Starting", WAIT, frame);
    text(&step.to_string(), &PROFONT_12_POINT, MUTED, SUBTITLE, frame);
}

/// A blank frame with the header and the phase's name.
fn titled(network: Network, phase: &str, color: Rgb565, frame: &mut Frame) {
    blank(network, frame);
    title(phase, color, frame);
}

/// The balance and the lines under it.
fn figures(readings: &Readings, frame: &mut Frame) {
    text(
        "On-chain balance",
        &PROFONT_12_POINT,
        MUTED,
        BODY + 48,
        frame,
    );
    let total = readings.total.to_string();
    let font = fitting(&total, LINE, &BALANCE, BALANCE_FALLBACK);
    text(&total, font, Rgb565::WHITE, BODY + 70, frame);
    let below = BODY + 70 + font.character_size.height.cast_signed() + 8;
    details(readings)
        .iter()
        .zip((0..).map(|row| below + row * LINE_HEIGHT))
        .for_each(|(line, y)| {
            let font = fitting(line, LINE, &DETAIL, DETAIL_FALLBACK);
            text(line, font, MUTED, y, frame);
        });
}

/// The lines under the balance.
fn details(readings: &Readings) -> [String; 3] {
    [
        format!("spendable {}", readings.spendable),
        format!("peers {}", readings.peers),
        readings.synced.to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::Sats;
    use crate::model::Synced;
    use crate::text::columns;

    #[test]
    fn every_detail_fits_at_the_largest_values() {
        let readings = Readings {
            peers: usize::MAX,
            spendable: Sats(u64::MAX),
            synced: Synced::Ago { minutes: u64::MAX },
            total: Sats(u64::MAX),
        };
        assert!(details(&readings).iter().all(|line| {
            line.chars().count() <= columns(fitting(line, LINE, &DETAIL, DETAIL_FALLBACK), LINE)
        }));
    }

    #[test]
    fn the_balance_fits_at_the_largest_value() {
        let total = Sats(u64::MAX).to_string();
        assert!(
            total.chars().count()
                <= columns(fitting(&total, LINE, &BALANCE, BALANCE_FALLBACK), LINE)
        );
    }
}
