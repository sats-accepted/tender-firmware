//! Spec 01, Screens: the receive screen, an address as a QR code and as text, with the amount
//! typed for it, and the invoice screen, an invoice as a QR code with its amount.

use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, Point, Size};
use embedded_graphics::primitives::Rectangle;
use qrcode::bits::Bits;
use qrcode::types::QrError;
use qrcode::{Color, EcLevel, QrCode, Version};

use crate::address::Address;
use crate::amount::Sats;
use crate::amount_entry::Typed;
use crate::boundary::{Paid, Reason, Withheld};
use crate::button;
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::invoice::Invoice;
use crate::layout::{self, Body, LINE, LINE_HEIGHT, RULE, SUBTITLE, figure, text, title};
use crate::model::{ANSWER_WITHIN, INVOICE_WITHIN, Invoicing, Receive};
use crate::spinner;
use crate::style::{BODY_FONT, GOOD, MUTED, TEXT};
use crate::text::{columns, wrap};

/// A QR code's quiet zone, in modules on each side.
const QUIET: u32 = 4;
/// The QR code's top, the quiet zone's edge.
const TOP: i32 = RULE + 8;
/// Characters between the spaces in the address as text.
const GROUP: usize = 4;
/// Pixels between the QR code and the rows under it.
const GAP: i32 = 12;
/// The waiting spinner's centre: the middle of the widest square a code is drawn in.
const SPINNER: Point = Point::new(WIDTH.cast_signed() / 2, TOP + WIDTH.cast_signed() / 2);
/// A QR code's colours, whatever the screen's.
const DARK: Rgb565 = Rgb565::BLACK;
const LIGHT: Rgb565 = Rgb565::WHITE;
const SATS_PER_BTC: u64 = 100_000_000;

/// A QR code's modules, row by row, light or dark.
struct Code {
    colors: Vec<Color>,
    /// Modules on a side, without the quiet zone.
    modules: u32,
}

mod alphanumeric {
    use super::Unencodable;

    /// QR's alphanumeric set: qrcode 0.15.0 encodes any other byte as `0` without an error
    /// (`src/bits.rs`, `alphanumeric_digit`; spec 01, Evidence).
    const SET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

    /// Text whose every byte is in QR's alphanumeric set: only [`checked`] makes one.
    #[derive(Debug, Eq, PartialEq)]
    pub(super) struct Alphanumeric(String);

    /// `text` if every byte of it is in the set.
    pub(super) fn checked(text: String) -> Result<Alphanumeric, Unencodable> {
        text.bytes()
            .find(|byte| !SET.contains(byte))
            .map_or(Ok(Alphanumeric(text)), |byte| {
                Err(Unencodable::Outside { byte })
            })
    }

    impl AsRef<[u8]> for Alphanumeric {
        fn as_ref(&self) -> &[u8] {
            self.0.as_bytes()
        }
    }
}

use alphanumeric::Alphanumeric;

/// The URI a QR code carries, in its segments.
#[derive(Debug, Eq, PartialEq)]
struct Uri {
    /// The scheme, and for an invoice the key, in byte mode.
    prefix: String,
    /// The address or the invoice.
    payload: Alphanumeric,
    /// `?amount=` and the amount in decimal bitcoin, in byte mode, if one was typed.
    query: Option<String>,
}

/// Why an address or an invoice is not drawn as a QR code.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
enum Unencodable {
    #[error("does not fit in a QR code at level M")]
    Long,
    #[error("has the byte {byte:#04x}, outside a QR code's alphanumeric set")]
    Outside { byte: u8 },
    #[error("cannot be drawn as a QR code")]
    Qr(#[source] QrError),
    #[error("does not fit above the button with its {rows} rows of text")]
    Tall { rows: usize },
}

impl Uri {
    fn new(address: &Address, amount: Option<Typed>) -> Result<Self, Unencodable> {
        let query = amount.map(|typed| format!("?amount={}", btc_decimal(typed.into())));
        Self::split(&address.uri(), query)
    }

    fn invoice(invoice: &Invoice) -> Result<Self, Unencodable> {
        Self::split(invoice.uri(), None)
    }

    /// `text` split after its last `:` or `=`, neither of which bech32 has.
    fn split(text: &str, query: Option<String>) -> Result<Self, Unencodable> {
        let at = text.rfind([':', '=']).map_or(0, |at| at + 1);
        let (prefix, payload) = text.split_at(at);
        Ok(Self {
            prefix: prefix.to_owned(),
            payload: alphanumeric::checked(payload.to_owned())?,
            query,
        })
    }
}

/// `sats` in decimal bitcoin, as BIP 321 requires: the whole bitcoins, then, if any satoshis
/// remain, a period and the eight-digit remainder without its trailing zeros.
fn btc_decimal(sats: Sats) -> String {
    let (whole, remainder) = (sats.0 / SATS_PER_BTC, sats.0 % SATS_PER_BTC);
    if remainder == 0 {
        return whole.to_string();
    }
    let (remainder, places) = (0..8).fold((remainder, 8), |(digits, places), _| {
        if digits % 10 == 0 {
            (digits / 10, places - 1)
        } else {
            (digits, places)
        }
    });
    format!("{whole}.{remainder:0places$}")
}

pub fn draw(receive: &Receive, amount: Option<Typed>, body: Body, frame: &mut Frame) {
    match receive {
        Receive::Address(address) => match fitted(address, amount) {
            Err(error) => {
                body.failure("No address", &format!("{address} {}", chain(&error)), frame);
            }
            Ok((code, scale)) => {
                let below = code_drawn(&code, scale, frame) + GAP;
                let below = amount.map_or(below, |typed| {
                    text(
                        &Sats::from(typed).to_string(),
                        BODY_FONT,
                        TEXT,
                        below,
                        frame,
                    );
                    below + LINE_HEIGHT
                });
                body.paragraph(&grouped(address), TEXT, below, frame);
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

/// The invoice screen: the invoice's code and its rows, the wait for it, why there is none, or how
/// it ended.
pub fn draw_invoice(invoicing: &Invoicing, body: Body, frame: &mut Frame) {
    match invoicing {
        Invoicing::Asking { spinner, .. } => {
            spinner.draw(SPINNER, frame);
            let square = spinner::area(SPINNER);
            let below = square.top_left.y + square.size.height.cast_signed();
            body.paragraph("Asking the node for an invoice", MUTED, below + GAP, frame);
        }
        Invoicing::Expired => {
            body.failure(
                "Invoice expired",
                "No payment was received, and it is no longer watched.",
                frame,
            );
        }
        Invoicing::Failed { error } => body.failure("No invoice", &chain(error), frame),
        Invoicing::Lapsed { .. } => body.failure(
            "Invoice expired",
            "A payment already on its way may still arrive, and shows here if it does.",
            frame,
        ),
        Invoicing::Received(paid) => received(paid, body, frame),
        Invoicing::Shown { invoice, .. } => match fitted_invoice(invoice) {
            Err(error) => body.failure("No invoice", &chain(&error), frame),
            Ok((code, scale)) => {
                let top = code_drawn(&code, scale, frame) + GAP;
                invoice_rows(invoice).iter().fold(top, |top, row| {
                    body.paragraph(row, TEXT, top, frame);
                    let lines = i32::try_from(lines(row)).unwrap_or(i32::MAX);
                    top.saturating_add(LINE_HEIGHT.saturating_mul(lines))
                });
            }
        },
        Invoicing::Unanswered => body.failure(
            "No invoice",
            &format!("no answer from the node in {} s", INVOICE_WITHIN.as_secs()),
            frame,
        ),
        Invoicing::Unwatched { reason } => {
            body.failure("No longer watched", &unwatched(reason), frame);
        }
    }
}

fn unwatched(reason: &Reason) -> String {
    format!("A payment to the invoice still reaches the balance. Cause: {reason}")
}

fn received(paid: &Paid, body: Body, frame: &mut Frame) {
    title("Received", GOOD, frame);
    let font = figure(&paid.received.to_string(), TEXT, SUBTITLE, frame);
    if let Some(kept) = kept_row(paid.withheld) {
        let below = SUBTITLE + font.character_size.height.cast_signed() + GAP;
        body.paragraph(&kept, MUTED, below, frame);
    }
}

fn kept_row(withheld: Withheld) -> Option<String> {
    match withheld {
        Withheld::None => None,
        Withheld::Sats(sats) => Some(format!("the LSP kept {}", Sats::from(sats))),
        Withheld::UnderOneSat => Some("the LSP kept <1 sat".to_owned()),
    }
}

/// The rows under an invoice's code: its amount, and what the payment leaves after the LSP's
/// fee, if it may take one.
fn invoice_rows(invoice: &Invoice) -> Vec<String> {
    core::iter::once(Sats::from(invoice.amount()).to_string())
        .chain(
            invoice
                .at_least()
                .map(|left| format!("you receive at least {left}")),
        )
        .collect()
}

/// Lines `row` takes, wrapped across the line.
fn lines(row: &str) -> usize {
    wrap(row, columns(BODY_FONT, LINE), usize::MAX).len()
}

/// The code for `invoice`, and the pixels per module it is drawn at.
fn fitted_invoice(invoice: &Invoice) -> Result<(Code, u32), Unencodable> {
    let code = encode(&Uri::invoice(invoice)?)?;
    let rows = invoice_rows(invoice).iter().map(|row| lines(row)).sum();
    let scale = scale(code.modules, rows).ok_or(Unencodable::Tall { rows })?;
    Ok((code, scale))
}

/// The code for `address` with `amount`, and the pixels per module it is drawn at.
fn fitted(address: &Address, amount: Option<Typed>) -> Result<(Code, u32), Unencodable> {
    let code = encode(&Uri::new(address, amount)?)?;
    let rows = under(address, amount);
    let scale = scale(code.modules, rows).ok_or(Unencodable::Tall { rows })?;
    Ok((code, scale))
}

/// The rows of text under the code: the amount's, if any, and the address's lines.
fn under(address: &Address, amount: Option<Typed>) -> usize {
    let lines = wrap(&grouped(address), columns(BODY_FONT, LINE), usize::MAX).len();
    lines + usize::from(amount.is_some())
}

/// `uri` at level M, at the smallest version it fits.
fn encode(uri: &Uri) -> Result<Code, Unencodable> {
    let (version, bits) = (1..=40)
        .find_map(|version| bits(uri, version).map(|bits| (version, bits)))
        .ok_or(Unencodable::Long)?;
    let code = QrCode::with_bits(bits, EcLevel::M).map_err(Unencodable::Qr)?;
    Ok(Code {
        colors: code.into_colors(),
        modules: modules(version),
    })
}

/// Modules on a side of a code at `version`, without the quiet zone.
fn modules(version: i16) -> u32 {
    u32::from(Version::Normal(version).width().unsigned_abs())
}

/// `uri` at `version`, a segment for each of its parts, if it fits at level M.
fn bits(uri: &Uri, version: i16) -> Option<Bits> {
    let mut bits = Bits::new(Version::Normal(version));
    bits.push_byte_data(uri.prefix.as_bytes()).ok()?;
    bits.push_alphanumeric_data(uri.payload.as_ref()).ok()?;
    if let Some(query) = &uri.query {
        bits.push_byte_data(query.as_bytes()).ok()?;
    }
    bits.push_terminator(EcLevel::M).ok()?;
    Some(bits)
}

/// Pixels per module: the most at which the code, its quiet zone and `rows` fit above the button.
fn scale(modules: u32, rows: usize) -> Option<u32> {
    (1..=WIDTH / (modules + 2 * QUIET)).rev().find(|&scale| {
        let below = TOP + side(modules, scale).cast_signed() + GAP;
        rows <= layout::rows(below, button::ABOVE)
    })
}

/// Pixels on a side of the code with its quiet zone, at `scale` pixels a module.
const fn side(modules: u32, scale: u32) -> u32 {
    (modules + 2 * QUIET) * scale
}

/// Draws `code` at `scale`, centred and dark on light, and returns the row under it.
fn code_drawn(code: &Code, scale: u32, frame: &mut Frame) -> i32 {
    let side = side(code.modules, scale);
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

    use bech32::Fe32;
    use bech32::segwit::{self, VERSION_0, VERSION_1};
    use proptest::prelude::*;

    use super::*;
    use crate::amount::Msat;
    use crate::boundary::NoInvoice;
    use crate::invoice::{INVOICE_MAX, InvoiceText, PaymentHash};
    use crate::model::{Network, Time};
    use crate::style::{FIGURE_FALLBACK, FIGURE_FONTS};
    use crate::text::fitting;

    const P2WPKH: &str = "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg";

    fn address(text: &str) -> Option<Address> {
        Address::new(text, Network::Mutinynet).ok()
    }

    fn typed(sats: u64) -> Option<Typed> {
        Typed::try_from(Sats(sats)).ok()
    }

    fn segwit(version: Fe32, length: usize) -> Result<Address, Box<dyn Error>> {
        let text = segwit::encode(Network::Mutinynet.hrp(), version, &vec![0; length])?;
        Ok(Address::new(&text, Network::Mutinynet)?)
    }

    /// Segwit's longest program, 40 bytes (spec 01, Evidence).
    fn longest() -> Result<Address, Box<dyn Error>> {
        segwit(VERSION_1, 40)
    }

    /// Every program length segwit allows: 20 and 32 bytes at version 0, 2 to 40 at version 1.
    fn every_address() -> Result<Vec<Address>, Box<dyn Error>> {
        [(VERSION_0, 20), (VERSION_0, 32)]
            .into_iter()
            .chain((2..=40).map(|length| (VERSION_1, length)))
            .map(|(version, length)| segwit(version, length))
            .collect()
    }

    /// The largest amounts' query is as long as the smallest's: 10 characters after `=`.
    const AMOUNTS: [Option<u64>; 5] = [
        None,
        Some(1),
        Some(20_000),
        Some(100_000_000),
        Some(999_999_999),
    ];

    #[test]
    fn the_drawn_code_is_a_byte_scheme_then_an_alphanumeric_address() -> Result<(), Box<dyn Error>>
    {
        let address = Address::new(P2WPKH, Network::Mutinynet)?;
        let uri = Uri::new(&address, None)?;
        let segment = || bits(&uri, 3).ok_or("the URI does not fit version 3");
        let bytes = segment()?.into_bytes();
        let ([first, second, ..], Some([tenth, eleventh, twelfth])) =
            (bytes.as_slice(), bytes.get(9..12))
        else {
            return Err("fewer than twelve bytes".into());
        };
        // Each segment's 4 bits of mode, then its count, 8 bits for bytes and 9 for alphanumeric
        // at versions 1 to 9 (qrcode 0.15.0 `src/types.rs`, `Mode::length_bits_count`).
        let scheme = (first >> 4, (first & 0x0F) << 4 | second >> 4);
        assert_eq!(scheme, (0b0100, 8));
        let address = (
            tenth & 0x0F,
            u16::from(*eleventh) << 1 | u16::from(twelfth >> 7),
        );
        assert_eq!(address, (0b0010, 42));
        let code = QrCode::with_bits(segment()?, EcLevel::M).map_err(|error| error.to_string())?;
        assert_eq!(encode(&uri)?.colors, code.into_colors());
        Ok(())
    }

    #[test]
    fn no_amount_gives_the_plain_uri_at_version_3() -> Result<(), Box<dyn Error>> {
        let address = Address::new(P2WPKH, Network::Mutinynet)?;
        let uri = Uri::new(&address, None)?;
        assert_eq!(
            (uri.prefix.as_str(), uri.payload.as_ref()),
            (
                "bitcoin:",
                b"TB1QGHFHMD4ZH7NCPMXL3QZHMQ566JK8CKQ4GAFNMG".as_slice()
            )
        );
        assert_eq!(uri.query, None);
        assert_eq!(encode(&uri)?.modules, 29, "version 3");
        Ok(())
    }

    #[test]
    fn an_amount_goes_on_as_bip_321_decimal_bitcoin() -> Result<(), Box<dyn Error>> {
        let address = Address::new(P2WPKH, Network::Mutinynet)?;
        let uri = Uri::new(&address, typed(20_000))?;
        assert_eq!(uri.query.as_deref(), Some("?amount=0.0002"));
        let modules = |sats| {
            Uri::new(&address, typed(sats))
                .and_then(|uri| encode(&uri))
                .map(|code| code.modules)
                .ok()
        };
        assert_eq!([1, 999_999_999].map(modules), [Some(33); 2], "version 4");
        Ok(())
    }

    #[test]
    fn the_longest_address_with_9_digits_is_v5_at_6_px() -> Result<(), Box<dyn Error>> {
        let longest = longest()?;
        assert_eq!(longest.as_ref().len(), 74);
        let (code, scale) = fitted(&longest, typed(999_999_999))?;
        assert_eq!((code.modules, scale), (37, 6), "version 5");
        Ok(())
    }

    #[test]
    fn every_address_with_or_without_an_amount_fits_whole_above_the_button()
    -> Result<(), Box<dyn Error>> {
        let addresses = every_address()?;
        assert!(addresses.iter().all(|address| {
            AMOUNTS.iter().all(|&sats| {
                let amount = sats.and_then(typed);
                fitted(address, amount).is_ok_and(|(code, scale)| {
                    let below = TOP + side(code.modules, scale).cast_signed() + GAP;
                    side(code.modules, scale) <= WIDTH
                        && under(address, amount) <= layout::rows(below, button::ABOVE)
                })
            })
        }));
        Ok(())
    }

    #[test]
    fn the_amount_row_can_decide_the_scale() -> Result<(), Box<dyn Error>> {
        // 60 characters, 3 lines: version 4 at 7 px leaves 3 rows, so the amount's takes it to 6.
        let long = segwit(VERSION_1, 31)?;
        assert_eq!(long.as_ref().len(), 60);
        assert_eq!(under(&long, typed(100_000_000)), 4);
        let modules_and_scale =
            |amount| fitted(&long, amount).map(|(code, scale)| (code.modules, scale));
        assert_eq!(modules_and_scale(typed(100_000_000))?, (33, 6));
        assert_eq!(modules_and_scale(None)?, (33, 7));
        // 31 characters, 2 lines: version 3 at 8 px leaves 3 rows, 1 px to spare (296 of 297).
        let short = segwit(VERSION_1, 13)?;
        assert_eq!(short.as_ref().len(), 31);
        assert_eq!(under(&short, typed(100_000_000)), 3);
        let (code, scale) = fitted(&short, typed(100_000_000))?;
        assert_eq!((code.modules, scale), (29, 8));
        Ok(())
    }

    #[test]
    fn every_version_fits_across_the_screen_at_a_whole_pixel_a_module() {
        assert!((1..=40).all(|version| {
            let modules = modules(version);
            scale(modules, 0).is_some_and(|scale| {
                side(modules, scale) <= WIDTH
                    && TOP + side(modules, scale).cast_signed() <= button::ABOVE
            })
        }));
    }

    #[test]
    fn no_amount_keeps_todays_scale() -> Result<(), Box<dyn Error>> {
        let today = |modules: u32| WIDTH / (modules + 2 * QUIET);
        let scales = every_address()?
            .iter()
            .map(|address| fitted(address, None).map(|(code, scale)| (scale, today(code.modules))))
            .collect::<Result<Vec<_>, _>>()?;
        assert!(scales.iter().all(|(scale, today)| scale == today));
        let p2wpkh = Address::new(P2WPKH, Network::Mutinynet)?;
        let modules_and_scale =
            |address| fitted(address, None).map(|(code, scale)| (code.modules, scale));
        assert_eq!(modules_and_scale(&p2wpkh)?, (29, 8), "version 3");
        assert_eq!(modules_and_scale(&longest()?)?, (33, 7), "version 4");
        Ok(())
    }

    #[test]
    fn a_non_alphanumeric_address_byte_is_refused_not_zeroed() {
        let text = "TB1Q?A=1";
        assert_eq!(
            alphanumeric::checked(text.to_owned()),
            Err(Unencodable::Outside { byte: b'?' })
        );
        assert_eq!(
            alphanumeric::checked("TB1QGHFH".to_owned()).map(|text| text.as_ref().to_vec()),
            Ok(b"TB1QGHFH".to_vec())
        );
        // What the check stands in front of: qrcode pushes `?` and `=` as `0`, without an error.
        let pushed = |text: &str| {
            let mut bits = Bits::new(Version::Normal(1));
            bits.push_alphanumeric_data(text.as_bytes())
                .map(|()| bits.into_bytes())
        };
        assert_eq!(pushed(text), pushed("TB1Q0A01"));
        assert!(pushed(text).is_ok());
    }

    #[test]
    fn btc_decimal_at_1_20000_100000000_and_999999999_sats() {
        assert_eq!(
            [
                1,
                10,
                20_000,
                100_000_000,
                100_000_010,
                150_000_000,
                999_999_999,
                2_100_000_000_000_000,
                u64::MAX
            ]
            .map(|sats| btc_decimal(Sats(sats))),
            [
                "0.00000001",
                "0.0000001",
                "0.0002",
                "1",
                "1.0000001",
                "1.5",
                "9.99999999",
                "21000000",
                "184467440737.09551615"
            ]
        );
    }

    /// `sats` in decimal bitcoin by another path: through u128 and the digits as text.
    fn reference(sats: u64) -> String {
        let digits = format!("{:09}", u128::from(sats));
        let (whole, remainder) = digits.split_at(digits.len() - 8);
        let whole = whole.trim_start_matches('0');
        let whole = if whole.is_empty() { "0" } else { whole };
        match remainder.trim_end_matches('0') {
            "" => whole.to_owned(),
            remainder => format!("{whole}.{remainder}"),
        }
    }

    proptest! {
        #[test]
        fn btc_decimal_matches_a_reference_over_every_u64(sats in any::<u64>()) {
            prop_assert_eq!(btc_decimal(Sats(sats)), reference(sats));
        }

        #[test]
        fn btc_decimal_matches_a_reference_over_every_typed_amount(sats in 1..1_000_000_000_u64) {
            prop_assert_eq!(btc_decimal(Sats(sats)), reference(sats));
        }
    }

    /// The URI of an invoice of `length` characters.
    fn lightning(length: usize) -> Result<Uri, Unencodable> {
        Uri::split(&format!("bitcoin:?lightning={}", "Q".repeat(length)), None)
    }

    #[test]
    fn invoices_of_387_and_388_characters_are_v12_and_v13() -> Result<(), Box<dyn Error>> {
        assert_eq!(encode(&lightning(387)?)?.modules, 65, "version 12");
        assert_eq!(encode(&lightning(388)?)?.modules, 69, "version 13");
        Ok(())
    }

    #[test]
    fn invoices_of_451_and_452_characters_are_v13_and_refused() -> Result<(), Box<dyn Error>> {
        assert_eq!(encode(&lightning(451)?)?.modules, 69, "version 13");
        // 452 would need version 14, which draws at 3 px; the invoice's cap refuses it first.
        assert_eq!(encode(&lightning(452)?)?.modules, 73, "version 14");
        let longer = format!("lntbs200u1{}", "q".repeat(INVOICE_MAX - 9));
        assert_eq!(
            made_from(&longer, 20_000, Msat(0)),
            Err(NoInvoice::TooLong { length: 452 })
        );
        Ok(())
    }

    fn made_from(bolt11: &str, sats: u64, lsp_fee: Msat) -> Result<Invoice, NoInvoice> {
        let asked = typed(sats).ok_or(NoInvoice::TooMany)?;
        let qr = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
        Invoice::new(
            InvoiceText { bolt11, qr: &qr },
            Some(Msat::from(asked)),
            asked,
            lsp_fee,
            Time(core::time::Duration::ZERO),
            PaymentHash([0; 32]),
            Network::Mutinynet,
        )
    }

    #[test]
    fn withheld_below_the_quote_reads_what_was_withheld() -> Result<(), Box<dyn Error>> {
        let quoted = crate::fake::made(
            typed(20_000).ok_or("untypable")?,
            crate::fake::Route::Jit,
            Time(core::time::Duration::ZERO),
        )?;
        assert_eq!(quoted.at_least(), Some(Sats(19_800)), "up to 200 sat");
        let rows = [150_999, 1_000, 999, 1, 0].map(|withheld| {
            let paid = Paid::new(Msat(20_000_000 - withheld), Msat(withheld));
            kept_row(paid.withheld)
        });
        assert_eq!(
            rows.each_ref().map(Option::as_deref),
            [
                Some("the LSP kept 150 sat"),
                Some("the LSP kept 1 sat"),
                Some("the LSP kept <1 sat"),
                Some("the LSP kept <1 sat"),
                None
            ]
        );
        Ok(())
    }

    #[test]
    fn the_largest_received_amount_fits_its_row() {
        let most = Paid::new(Msat(u64::MAX), Msat(u64::MAX));
        assert_eq!(most.received, Sats(18_446_744_073_709_551));
        let figure = most.received.to_string();
        let font = fitting(&figure, LINE, &FIGURE_FONTS, FIGURE_FALLBACK);
        assert!(figure.len() <= columns(font, LINE), "{figure}");
        assert_eq!(kept_row(most.withheld).map(|row| lines(&row)), Some(2));
    }

    #[test]
    fn the_longest_reason_an_invoice_is_unwatched_for_is_drawn_whole() {
        let reason = Reason::from("m".repeat(400));
        let text = unwatched(&reason);
        assert!(lines(&text) <= layout::rows(SUBTITLE, button::ABOVE));
        assert!(text.ends_with(reason.as_ref()));
    }

    #[test]
    fn the_longest_invoice_and_its_rows_end_above_the_button() -> Result<(), Box<dyn Error>> {
        let head = "lntbs9999999990n1";
        let longest = format!("{head}{}", "q".repeat(INVOICE_MAX - head.len()));
        let invoice = made_from(&longest, 999_999_999, Msat(1))?;
        assert_eq!(
            invoice_rows(&invoice)
                .iter()
                .map(|row| lines(row))
                .sum::<usize>(),
            2
        );
        let (code, scale) = fitted_invoice(&invoice)?;
        assert_eq!((code.modules, scale), (69, 4), "version 13");
        let below = TOP + side(code.modules, scale).cast_signed() + GAP;
        assert!(2 <= layout::rows(below, button::ABOVE));
        Ok(())
    }

    #[test]
    fn a_jit_invoice_is_v13_at_4_px_for_every_amount() -> Result<(), Box<dyn Error>> {
        [1, 999, 20_000, 129_999, 100_000_000, 999_999_999]
            .into_iter()
            .try_for_each(|sats| {
                let amount = typed(sats).ok_or("untypable")?;
                let invoice = crate::fake::made(
                    amount,
                    crate::fake::Route::Jit,
                    Time(core::time::Duration::ZERO),
                )?;
                assert!(invoice.as_ref().len() <= 398, "{sats}");
                let (code, scale) = fitted_invoice(&invoice)?;
                assert_eq!((code.modules, scale), (69, 4), "{sats}: version 13");
                Ok::<_, Box<dyn Error>>(())
            })
    }

    #[test]
    fn the_address_is_grouped_in_fours() {
        assert_eq!(
            address(P2WPKH).map(|a| grouped(&a)),
            Some("tb1q ghfh md4z h7nc pmxl 3qzh mq56 6jk8 ckq4 gafn mg".to_owned())
        );
    }
}
