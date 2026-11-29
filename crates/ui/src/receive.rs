//! Spec 01, Screens: the receive screen, an address as a QR code and as text.

use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, Point, Size};
use embedded_graphics::primitives::Rectangle;
use qrcode::bits::Bits;
use qrcode::{Color, EcLevel, QrCode, Version};

use crate::address::Address;
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::layout::{Body, RULE};
use crate::model::{ANSWER_WITHIN, Receive};
use crate::spinner;
use crate::style::{MUTED, TEXT};

/// A QR code's quiet zone, in modules on each side.
const QUIET: u32 = 4;
/// The QR code's top, the quiet zone's edge.
const TOP: i32 = RULE + 8;
/// Characters between the spaces in the address as text.
const GROUP: usize = 4;
/// Pixels between the QR code and the address as text.
const GAP: i32 = 12;
/// The waiting spinner's centre: the middle of the widest square a code is drawn in.
const SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, TOP + WIDTH.cast_signed() / 2);
/// A QR code's colours, whatever the screen's.
const DARK: Rgb565 = Rgb565::BLACK;
const LIGHT: Rgb565 = Rgb565::WHITE;

/// A QR code's modules, row by row, light or dark.
struct Code {
    colors: Vec<Color>,
    /// Modules on a side, without the quiet zone.
    modules: u32,
}

pub fn draw(receive: &Receive, body: Body, frame: &mut Frame) {
    match receive {
        Receive::Address(address) => match encode(address) {
            None => body.failure(
                "No address",
                &format!("{address} does not fit in a QR code"),
                frame,
            ),
            Some(code) => {
                let below = code_drawn(&code, frame);
                body.paragraph(&grouped(address), TEXT, below + GAP, frame);
            }
        },
        Receive::Asking { spinner, .. } => {
            spinner.draw(SPINNER, frame);
            let square = spinner::area(SPINNER);
            let below = square.top_left.y + square.size.height.cast_signed();
            body.paragraph("Asking the node for an address", MUTED, below + GAP, frame);
        }
        Receive::Failed { error } => body.failure("No address", &chain(error), frame),
        Receive::Unanswered => body.failure(
            "No address",
            &format!("no answer from the node in {} s", ANSWER_WITHIN.as_secs()),
            frame,
        ),
    }
}

/// The address's URI in alphanumeric mode at level M, at the smallest version it fits.
fn encode(address: &Address) -> Option<Code> {
    let uri = address.uri();
    let bits = (1..=40).find_map(|version| bits(&uri, version))?;
    let code = QrCode::with_bits(bits, EcLevel::M).ok()?;
    let modules = u32::try_from(code.width()).ok()?;
    Some(Code {
        colors: code.into_colors(),
        modules,
    })
}

/// `uri` as one alphanumeric segment at `version`, if it fits at level M.
fn bits(uri: &str, version: i16) -> Option<Bits> {
    let mut bits = Bits::new(Version::Normal(version));
    bits.push_alphanumeric_data(uri.as_bytes()).ok()?;
    bits.push_terminator(EcLevel::M).ok()?;
    Some(bits)
}

/// Pixels per module: the most that fit the code and its quiet zone across the screen.
fn scale(modules: u32) -> u32 {
    WIDTH / (modules + 2 * QUIET)
}

/// Pixels on a side of the code with its quiet zone, at [`scale`].
fn side(modules: u32) -> u32 {
    (modules + 2 * QUIET) * scale(modules)
}

/// Draws `code` centred across the screen, dark on light, and returns the row under it.
fn code_drawn(code: &Code, frame: &mut Frame) -> i32 {
    let scale = scale(code.modules);
    let side = side(code.modules);
    let corner = Point::new(((WIDTH - side) / 2).cast_signed(), TOP);
    let Ok(()) = frame.fill_solid(&Rectangle::new(corner, Size::new_equal(side)), LIGHT);
    let origin = corner + Point::new_equal((QUIET * scale).cast_signed());
    let modules = code.modules.cast_signed();
    let dark = (0..)
        .flat_map(|y| (0..modules).map(move |x| Point::new(x, y)))
        .zip(&code.colors)
        .filter(|(_, color)| **color == Color::Dark);
    dark.for_each(|(at, _)| {
        let module = Rectangle::new(origin + at * scale.cast_signed(), Size::new_equal(scale));
        let Ok(()) = frame.fill_solid(&module, DARK);
    });
    TOP + side.cast_signed()
}

/// The address in groups of [`GROUP`] characters.
fn grouped(address: &Address) -> String {
    let address = address.as_ref();
    address.chars().enumerate().fold(
        String::with_capacity(address.len() + address.len() / GROUP),
        |mut grouped, (at, c)| {
            if at > 0 && at.is_multiple_of(GROUP) {
                grouped.push(' ');
            }
            grouped.push(c);
            grouped
        },
    )
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use bech32::segwit::{self, VERSION_1};

    use super::*;
    use crate::button;
    use crate::layout::{LINE, rows};
    use crate::model::Network;
    use crate::style::BODY_FONT;
    use crate::text::{columns, wrap};

    const P2WPKH: &str = "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg";

    fn address(text: &str) -> Option<Address> {
        Address::new(text, Network::Mutinynet).ok()
    }

    #[test]
    fn the_drawn_code_is_the_uri_as_one_alphanumeric_segment() -> Result<(), Box<dyn Error>> {
        let address = Address::new(P2WPKH, Network::Mutinynet)?;
        let segment = || bits(&address.uri(), 3).ok_or("the URI does not fit version 3");
        let bytes = segment()?.into_bytes();
        let [first, second, ..] = bytes.as_slice() else {
            return Err("fewer than two bytes".into());
        };
        // The mode indicator's 4 bits, then a 9-bit character count, as versions 1 to 9 have
        // (qrcode 0.15.0 `src/types.rs`, `Mode::length_bits_count`).
        let header = (
            first >> 4,
            (u16::from(first & 0x0F) << 5) | u16::from(second >> 3),
        );
        assert_eq!(header, (0b0010, 50));
        let code = QrCode::with_bits(segment()?, EcLevel::M).map_err(|error| error.to_string())?;
        assert_eq!(
            encode(&address).map(|code| code.colors),
            Some(code.into_colors())
        );
        Ok(())
    }

    #[test]
    fn a_p2wpkh_address_is_version_3_at_8_pixels_a_module() {
        let modules = address(P2WPKH)
            .and_then(|a| encode(&a))
            .map(|code| code.modules);
        assert_eq!(modules, Some(29));
        assert_eq!(modules.map(scale), Some(8));
    }

    #[test]
    fn every_version_fits_above_the_button_at_a_whole_pixel_a_module() {
        assert!((1..=40).all(|version| {
            let modules = u32::from(Version::Normal(version).width().unsigned_abs());
            scale(modules) >= 1
                && side(modules) <= WIDTH
                && TOP + side(modules).cast_signed() <= button::ABOVE
        }));
    }

    #[test]
    fn the_longest_address_fits_whole_between_its_code_and_the_button() -> Result<(), Box<dyn Error>>
    {
        // Segwit's longest program, 40 bytes (spec 01, Evidence).
        let longest = segwit::encode(Network::Mutinynet.hrp(), VERSION_1, &[0; 40])?;
        let longest = Address::new(&longest, Network::Mutinynet)?;
        assert_eq!(longest.as_ref().len(), 74);
        let code = encode(&longest).ok_or("no QR code")?;
        let lines = wrap(&grouped(&longest), columns(BODY_FONT, LINE), usize::MAX).len();
        assert_eq!(code.modules, 33, "version 4");
        assert!(lines <= rows(TOP + side(code.modules).cast_signed() + GAP, button::ABOVE));
        Ok(())
    }

    #[test]
    fn the_address_is_grouped_in_fours() {
        assert_eq!(
            address(P2WPKH).map(|a| grouped(&a)),
            Some("tb1q ghfh md4z h7nc pmxl 3qzh mq56 6jk8 ckq4 gafn mg".to_owned())
        );
    }
}
