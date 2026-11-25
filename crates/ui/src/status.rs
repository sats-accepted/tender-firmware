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

/// The halted screen, its error ending above row `bottom`.
pub fn halted(network: Network, error: &str, bottom: i32, frame: &mut Frame) {
    blank(network, frame);
    failure("Halted", error, bottom, frame);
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
    text(&total, font, Rgb565::WHITE, BALANCE_TOP, frame);
    details(readings)
        .iter()
        .zip(detail_rows(font))
        .for_each(|(line, y)| {
            let font = fitting(line, LINE, &DETAIL, DETAIL_FALLBACK);
            text(line, font, MUTED, y, frame);
        });
}

const BALANCE_TOP: i32 = BODY + 70;

/// The rows of the lines under a balance drawn in `font`.
fn detail_rows(font: &MonoFont<'_>) -> impl Iterator<Item = i32> {
    let below = BALANCE_TOP + font.character_size.height.cast_signed() + 8;
    (0..).map(move |row| below + row * LINE_HEIGHT)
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
    fn the_figures_end_above_the_receive_button() {
        let lines = details(&Readings {
            peers: 0,
            spendable: Sats(0),
            synced: Synced::Never,
            total: Sats(0),
        })
        .len();
        let fonts = BALANCE.iter().copied().chain([BALANCE_FALLBACK]);
        assert!(fonts.into_iter().all(|font| {
            detail_rows(font).nth(lines - 1).is_some_and(|last| {
                last + DETAIL[0].character_size.height.cast_signed() <= crate::button::ABOVE
            })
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
