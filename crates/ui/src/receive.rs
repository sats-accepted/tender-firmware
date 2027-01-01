//! Spec 01, Screens: the receive screen, an address as a QR code and as text, with the amount
//! typed for it, and the invoice screen, an invoice as a QR code with its amount and its fee, and
//! the explanation of that fee.

use std::borrow::Cow;

use embedded_graphics::Drawable;
use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
use embedded_graphics::prelude::{DrawTarget, Point, Size};
use embedded_graphics::primitives::{Circle, Primitive, PrimitiveStyle, Rectangle};
use qrcodegen::{DataTooLong, QrCode, QrCodeEcc, QrSegment, Version};

use crate::address::Address;
use crate::amount::{PositiveSats, Sats};
use crate::amount_entry::Typed;
use crate::boundary::{Paid, Reason, Withheld};
use crate::button;
use crate::causes::chain;
use crate::frame::{Frame, QrBlit, WIDTH};
use crate::invoice::Invoice;
use crate::layout::{Body, LINE, LINE_HEIGHT, RULE, SUBTITLE, centred, figure, text_at, title};
use crate::mode::DeviceMode;
use crate::model::{ANSWER_WITHIN, INVOICE_WITHIN, Invoicing, Receive};
use crate::rate::{FiatAmount, FiatQuote};
use crate::spinner;
use crate::style::{ACCENT, AMOUNT_FONT, BODY_FONT, GOOD, MUTED, TEXT};
use crate::text::{columns, cut, fitting, wrap};

/// A QR code's quiet zone, in modules on each side.
const QUIET: u32 = 4;
/// The QR code's top, the quiet zone's edge.
const TOP: i32 = RULE + 8;
/// Characters between the spaces in the address as text.
const GROUP: usize = 4;
/// Pixels between the QR code and the rows under it.
const GAP: i32 = 12;
/// Pixels between the QR code and the amount under it.
const AMOUNT_GAP: i32 = 8;
/// From the amount's top to the line under it.
const AMOUNT_HEIGHT: i32 = 23;
/// The diameter of the mark after a fee's sentence.
pub(crate) const MARK: u32 = 16;
/// Pixels between the sentence and its mark.
pub(crate) const MARK_GAP: u32 = 5;
/// The waiting spinner's centre: the middle of the widest square a code is drawn in.
pub(crate) const SPINNER: Point =
    Point::new(WIDTH.cast_signed() / 2, TOP + WIDTH.cast_signed() / 2);
/// A QR code's colours, whatever the screen's.
const DARK: Rgb565 = Rgb565::BLACK;
const LIGHT: Rgb565 = Rgb565::WHITE;
const SATS_PER_BTC: u64 = 100_000_000;

/// A QR code's modules, row by row, `true` dark.
struct Code {
    colors: Vec<bool>,
    /// Modules on a side, without the quiet zone.
    modules: u32,
}

pub(crate) struct QrCache {
    code: Code,
    payload: Box<str>,
    prefix: Box<str>,
    query: Option<Box<str>>,
}

impl QrCache {
    fn matches(&self, prefix: &str, payload: &str, query: Option<&str>) -> bool {
        self.prefix.as_ref() == prefix
            && self.payload.as_ref() == payload
            && self.query.as_deref() == query
    }

    fn matches_ascii_ci(&self, prefix: &str, payload: &str, query: Option<&str>) -> bool {
        self.prefix.as_ref() == prefix
            && self.payload.eq_ignore_ascii_case(payload)
            && self.query.as_deref() == query
    }
}

mod alphanumeric {
    use super::Unencodable;

    /// QR's alphanumeric set: qrcodegen 1.8.0's `make_alphanumeric` panics on any other character
    /// (spec 01, External evidence).
    const SET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

    const MASK: u64 = {
        let mut mask = 0_u64;
        let mut rest = SET;
        while let [byte, tail @ ..] = rest {
            mask |= 1_u64 << (*byte - 32);
            rest = tail;
        }
        mask
    };

    const fn contains(byte: u8) -> bool {
        let shifted = byte.wrapping_sub(32);
        shifted < 64 && (MASK & (1_u64 << shifted)) != 0
    }

    /// Borrowed text whose every byte is in QR's alphanumeric set: only [`checked`] makes one.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) struct Alphanumeric<'a>(&'a str);

    impl<'a> Alphanumeric<'a> {
        pub(super) const fn as_str(self) -> &'a str {
            self.0
        }

        pub(super) const fn len(self) -> usize {
            self.0.len()
        }
    }

    pub(super) fn checked(text: &str) -> Result<Alphanumeric<'_>, Unencodable> {
        text.bytes()
            .find(|&byte| !contains(byte))
            .map_or(Ok(Alphanumeric(text)), |byte| {
                Err(Unencodable::Outside { byte })
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn bitmask_matches_the_set_across_ascii_and_rejects_non_ascii_utf8() {
            for byte in 0..=127_u8 {
                let expected = SET.contains(&byte);
                let bytes = [byte];
                let text = core::str::from_utf8(&bytes).unwrap_or_default();
                assert_eq!(checked(text).is_ok(), expected, "byte {byte:#04x}");
            }
            for (sample, first_byte) in [("é", 0xC3), ("€", 0xE2), ("😀", 0xF0)] {
                assert_eq!(
                    checked(sample),
                    Err(Unencodable::Outside { byte: first_byte })
                );
            }
        }
    }
}

use alphanumeric::Alphanumeric;

/// Why an address or an invoice is not drawn as a QR code.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
enum Unencodable {
    #[error("does not fit in a QR code at level M")]
    Long,
    #[error("has the byte {byte:#04x}, outside a QR code's alphanumeric set")]
    Outside { byte: u8 },
    #[error("needs {bits} bits, over the {capacity} its QR version holds at level M")]
    Over { bits: usize, capacity: usize },
    #[error("does not fit above the button with its {rows} rows of text")]
    Tall { rows: usize },
}

/// `text` split after its last `:` or `=`, neither of which bech32 has.
fn split_uri(text: &str) -> (&str, &str) {
    let at = text.rfind([':', '=']).map_or(0, |at| at + 1);
    text.split_at(at)
}

/// Holds a BIP 321 `?amount=` query, at most 29 ASCII bytes.
struct QueryBuf {
    bytes: [u8; 32],
    len: usize,
}

impl QueryBuf {
    fn new(sats: Sats) -> Self {
        let mut buf = Self {
            bytes: [0; 32],
            len: 0,
        };
        let _ = write_btc_query(&mut buf, sats);
        buf
    }

    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .unwrap_or_default()
    }
}

impl core::fmt::Write for QueryBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let src = s.as_bytes();
        let end = self.len.checked_add(src.len()).ok_or(core::fmt::Error)?;
        let dst = self.bytes.get_mut(self.len..end).ok_or(core::fmt::Error)?;
        dst.copy_from_slice(src);
        self.len = end;
        Ok(())
    }
}

/// Writes `sats` in BIP 321 decimal bitcoin without trailing fractional zeros.
fn write_btc_decimal(out: &mut impl core::fmt::Write, sats: Sats) -> core::fmt::Result {
    let (whole, remainder) = (sats.0 / SATS_PER_BTC, sats.0 % SATS_PER_BTC);
    if remainder == 0 {
        return write!(out, "{whole}");
    }
    let (remainder, places) = (0..8).fold((remainder, 8), |(digits, places), _| {
        if digits % 10 == 0 {
            (digits / 10, places - 1)
        } else {
            (digits, places)
        }
    });
    write!(out, "{whole}.{remainder:0places$}")
}

fn write_btc_query(out: &mut impl core::fmt::Write, sats: Sats) -> core::fmt::Result {
    out.write_str("?amount=")?;
    write_btc_decimal(out, sats)
}

pub fn draw(receive: &Receive, amount: Option<Typed>, body: Body, frame: &mut Frame) {
    match receive {
        Receive::Address(address) => {
            let lines = address_lines(address);
            let under = Under {
                amount: amount.is_some(),
                lines: lines.len(),
            };
            match draw_address_code(address, amount, under, frame) {
                Err(error) => {
                    body.failure("No address", &format!("{address} {}", chain(&error)), frame);
                }
                Ok(below) => {
                    if let Some(typed) = amount {
                        amount_drawn(&Sats::from(typed).to_string(), below, frame);
                    }
                    let first = below + under.first();
                    lines
                        .iter()
                        .zip((0..).map(|row| first + row * LINE_HEIGHT))
                        .for_each(|(line, y)| centred(line, BODY_FONT, MUTED, y, frame));
                }
            }
        }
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
pub fn draw_invoice(invoicing: &Invoicing, mode: DeviceMode, body: Body, frame: &mut Frame) {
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
        Invoicing::Received { paid, fiat } => received(paid, *fiat, body, frame),
        Invoicing::Shown { invoice, fiat, .. } => match draw_invoice_code(invoice, mode, frame) {
            Err(error) => body.failure("No invoice", &chain(&error), frame),
            Ok(below) => {
                let row = fiat.map_or_else(
                    || Sats::from(invoice.amount()).to_string(),
                    |fiat| fiat.to_string(),
                );
                amount_drawn(&row, below, frame);
                if let Some(fee) = shown_fee(invoice, mode) {
                    let first = below + under_invoice(invoice, mode).first();
                    fee_drawn(fee.into(), first, frame);
                }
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

fn received(paid: &Paid, fiat: Option<FiatQuote>, body: Body, frame: &mut Frame) {
    title("Received", GOOD, frame);
    let font = figure(&paid.received.to_string(), TEXT, SUBTITLE, frame);
    if let Some(row) = received_row(paid, fiat) {
        let below = SUBTITLE + font.character_size.height.cast_signed() + GAP;
        body.paragraph(&row, MUTED, below, frame);
    }
}

/// The line under the received amount: what was taken to make room, else the local amount asked for,
/// only beside the sats it was converted to.
fn received_row(paid: &Paid, fiat: Option<FiatQuote>) -> Option<String> {
    kept_row(paid.withheld).or_else(|| {
        fiat.filter(|fiat| paid.received == Sats::from(fiat.sats))
            .map(|fiat| FiatAmount::from(fiat).to_string())
    })
}

fn kept_row(withheld: Withheld) -> Option<String> {
    match withheld {
        Withheld::None => None,
        Withheld::Sats(sats) => Some(format!("{} taken to make room", Sats::from(sats))),
        Withheld::UnderOneSat => Some("<1 sat taken to make room".to_owned()),
    }
}

/// Why the invoice costs `fee`.
pub fn draw_why(fee: PositiveSats, body: Body, frame: &mut Frame) {
    title("Why a fee?", TEXT, frame);
    why(fee).iter().fold(SUBTITLE, |top, paragraph| {
        let drawn = body.paragraph(paragraph, TEXT, top, frame);
        let rows = i32::try_from(drawn.saturating_add(1)).unwrap_or(i32::MAX);
        top.saturating_add(LINE_HEIGHT.saturating_mul(rows))
    });
}

/// The explanation's paragraphs.
fn why(fee: PositiveSats) -> [Cow<'static, str>; 3] {
    let fee = Sats::from(fee);
    [
        Cow::Borrowed(
            "Think of your wallet as a jar. It can only hold what it has space for, and this \
             payment needs a bigger jar.",
        ),
        Cow::Owned(format!(
            "Making it bigger costs up to {fee}, taken from this payment."
        )),
        Cow::Borrowed("Payments that still fit in the jar are free."),
    ]
}

/// `row`, the amount, under a code whose bottom is `code`: large if it fits across the screen.
fn amount_drawn(row: &str, code: i32, frame: &mut Frame) {
    let top = code + AMOUNT_GAP;
    let font = fitting(row, WIDTH, &[AMOUNT_FONT], BODY_FONT);
    let width = columns(font, WIDTH);
    let shortened = (row.chars().count() > width).then(|| cut(row, width));
    centred(shortened.as_deref().unwrap_or(row), font, TEXT, top, frame);
}

/// The fee's sentence and the mark that says a tap explains it, centred together, at row `y`.
fn fee_drawn(fee: Sats, y: i32, frame: &mut Frame) {
    let sentence = fee_sentence(fee);
    let width = marked_width(&sentence);
    let left = (WIDTH.saturating_sub(width) / 2).cast_signed();
    text_at(&sentence, BODY_FONT, MUTED, Point::new(left, y), frame);
    let right = left + width.cast_signed();
    mark(Point::new(right - MARK.cast_signed(), y - 1), frame);
}

fn fee_sentence(fee: Sats) -> String {
    format!("Includes up to {fee} fee")
}

/// Pixels a sentence and the mark after it take.
fn marked_width(sentence: &str) -> u32 {
    let advance = BODY_FONT.character_size.width + BODY_FONT.character_spacing;
    let chars = u32::try_from(sentence.chars().count()).unwrap_or(u32::MAX);
    let text = chars
        .saturating_mul(advance)
        .saturating_sub(BODY_FONT.character_spacing);
    text.saturating_add(MARK_GAP + MARK)
}

/// An `i` in a circle, in the buttons' colour as a tap on it acts, its box's top left at `at`.
pub(crate) fn mark(at: Point, frame: &mut Frame) {
    let Ok(()) = Circle::new(at, MARK)
        .into_styled(PrimitiveStyle::with_stroke(ACCENT, 1))
        .draw(frame);
    let dot = Rectangle::new(at + Point::new(7, 3), Size::new(2, 2));
    let stem = Rectangle::new(at + Point::new(7, 7), Size::new(2, 6));
    let Ok(()) = frame.fill_solid(&dot, ACCENT);
    let Ok(()) = frame.fill_solid(&stem, ACCENT);
}

/// Whether a tap at `point` asks why: under a charging invoice's code and above the button.
pub fn on_fee(invoice: &Invoice, mode: DeviceMode, point: Point) -> bool {
    if shown_fee(invoice, mode).is_none() {
        return false;
    }
    let (prefix, payload) = invoice.uri_parts();
    let Some(version) = min_version(prefix.len(), payload.len(), None) else {
        return false;
    };
    let count = modules(version);
    scale(count, under_invoice(invoice, mode)).is_some_and(|scale| {
        let top = TOP + side(count, scale).cast_signed();
        let height = (button::AREA.top_left.y - top).unsigned_abs();
        Rectangle::new(Point::new(0, top), Size::new(WIDTH, height)).contains(point)
    })
}

/// The fee the invoice screen states: none on a till, whose screen faces the customer.
fn shown_fee(invoice: &Invoice, mode: DeviceMode) -> Option<PositiveSats> {
    match mode {
        DeviceMode::Merchant => None,
        DeviceMode::Personal => invoice.fee(),
    }
}

/// What is under an invoice's code: its amount, and its fee's line if the screen states one.
fn under_invoice(invoice: &Invoice, mode: DeviceMode) -> Under {
    Under {
        amount: true,
        lines: usize::from(shown_fee(invoice, mode).is_some()),
    }
}

/// Encodes a URI at the smallest level-M QR version and largest pixel scale above `under`.
fn encode_fitted(
    prefix: &str,
    payload: &str,
    query: Option<&str>,
    under: Under,
) -> Result<(Code, u32), Unencodable> {
    let payload = alphanumeric::checked(payload)?;
    let version =
        min_version(prefix.len(), payload.len(), query.map(str::len)).ok_or(Unencodable::Long)?;
    let scale = scale(modules(version), under).ok_or(Unencodable::Tall { rows: under.lines })?;
    Ok((coded(version, &segments(prefix, payload, query))?, scale))
}

/// Draws `address` (with `amount`) using `frame`'s single-entry QR cache, returning the row under it.
fn draw_address_code(
    address: &Address,
    amount: Option<Typed>,
    under: Under,
    frame: &mut Frame,
) -> Result<i32, Unencodable> {
    let query_buf = amount.map(|typed| QueryBuf::new(typed.into()));
    let query = query_buf.as_ref().map(QueryBuf::as_str);
    let cached = frame.take_qr_cache();
    if let Some(cache) = cached.as_ref()
        && cache.matches_ascii_ci(Address::URI_SCHEME, address.as_ref(), query)
    {
        let result = scale(cache.code.modules, under)
            .ok_or(Unencodable::Tall { rows: under.lines })
            .map(|scale| code_drawn(&cache.code, scale, frame));
        frame.put_qr_cache(cached);
        return result;
    }
    let uri = address.uri();
    let (prefix, payload) = split_uri(&uri);
    match encode_fitted(prefix, payload, query, under) {
        Err(error) => {
            frame.put_qr_cache(cached);
            Err(error)
        }
        Ok((code, scale)) => {
            let below = code_drawn(&code, scale, frame);
            frame.put_qr_cache(Some(Box::new(QrCache {
                code,
                payload: payload.into(),
                prefix: prefix.into(),
                query: query.map(Into::into),
            })));
            Ok(below)
        }
    }
}

/// Draws `invoice` using `frame`'s single-entry QR cache, returning the row under it.
fn draw_invoice_code(
    invoice: &Invoice,
    mode: DeviceMode,
    frame: &mut Frame,
) -> Result<i32, Unencodable> {
    let (prefix, payload) = invoice.uri_parts();
    let under = under_invoice(invoice, mode);
    let cached = frame.take_qr_cache();
    if let Some(cache) = cached.as_ref()
        && cache.matches(prefix, payload, None)
    {
        let result = scale(cache.code.modules, under)
            .ok_or(Unencodable::Tall { rows: under.lines })
            .map(|scale| code_drawn(&cache.code, scale, frame));
        frame.put_qr_cache(cached);
        return result;
    }
    match encode_fitted(prefix, payload, None, under) {
        Err(error) => {
            frame.put_qr_cache(cached);
            Err(error)
        }
        Ok((code, scale)) => {
            let below = code_drawn(&code, scale, frame);
            frame.put_qr_cache(Some(Box::new(QrCache {
                code,
                payload: payload.into(),
                prefix: prefix.into(),
                query: None,
            })));
            Ok(below)
        }
    }
}

/// Draws a single byte-mode ECC-M QR for `text` fitting inside `max_side`, using `frame`'s
/// single-entry QR cache; returns `(bottom_y, scale)`.
#[inline(never)]
pub(crate) fn draw_byte_qr(text: &str, max_side: u32, frame: &mut Frame) -> Option<(i32, u32)> {
    let max_side = max_side.min(WIDTH);
    let cached = frame.take_qr_cache();
    if let Some(cache) = cached.as_ref()
        && cache.matches("", text, None)
    {
        let result = cache.code.modules.checked_add(2 * QUIET).and_then(|total| {
            let scale = max_side / total;
            (scale >= 1).then(|| (code_drawn(&cache.code, scale, frame), scale))
        });
        frame.put_qr_cache(cached);
        return result;
    }
    let Ok(qr) = QrCode::encode_binary(text.as_bytes(), QrCodeEcc::Medium) else {
        frame.put_qr_cache(cached);
        return None;
    };
    let side = qr.size();
    let Ok(modules) = u32::try_from(side) else {
        frame.put_qr_cache(cached);
        return None;
    };
    let code = Code {
        colors: (0..side)
            .flat_map(|y| (0..side).map(move |x| (x, y)))
            .map(|(x, y)| qr.get_module(x, y))
            .collect(),
        modules,
    };
    let Some(total) = code.modules.checked_add(2 * QUIET) else {
        frame.put_qr_cache(cached);
        return None;
    };
    let scale = max_side / total;
    if scale == 0 {
        frame.put_qr_cache(cached);
        return None;
    }
    let below = code_drawn(&code, scale, frame);
    frame.put_qr_cache(Some(Box::new(QrCache {
        code,
        payload: text.into(),
        prefix: Box::from(""),
        query: None,
    })));
    Some((below, scale))
}

/// The address as the lines of text under its code.
fn address_lines(address: &Address) -> Vec<String> {
    wrap(&grouped(address), columns(BODY_FONT, LINE), usize::MAX)
}

/// Level-M data bit capacities for QR versions 1 to 40 (ISO/IEC 18004:2006 §6.4.10 Table 7).
const LEVEL_M_BITS: [usize; 40] = [
    128, 224, 352, 512, 688, 864, 992, 1_232, 1_456, 1_728, 2_032, 2_320, 2_672, 2_920, 3_320,
    3_624, 4_056, 4_504, 5_016, 5_352, 5_712, 6_256, 6_880, 7_312, 8_000, 8_496, 9_024, 9_544,
    10_136, 10_984, 11_640, 12_328, 13_048, 13_800, 14_496, 15_312, 15_936, 16_816, 17_728, 18_672,
];

/// Data bits for byte `prefix`, alphanumeric `payload`, and optional byte `query` in one band.
fn encoded_bits(
    prefix_len: usize,
    payload_len: usize,
    query_len: Option<usize>,
    byte_len_bits: usize,
    alpha_len_bits: usize,
) -> usize {
    let byte_segment = |len: usize| {
        4_usize
            .saturating_add(byte_len_bits)
            .saturating_add(len.saturating_mul(8))
    };
    let alpha_segment = 4_usize
        .saturating_add(alpha_len_bits)
        .saturating_add(payload_len.saturating_mul(11).div_ceil(2));
    byte_segment(prefix_len)
        .saturating_add(alpha_segment)
        .saturating_add(query_len.map_or(0, byte_segment))
}

/// Smallest QR version (1..=40) that fits byte `prefix`, alphanumeric `payload`, and `query`.
fn min_version(prefix_len: usize, payload_len: usize, query_len: Option<usize>) -> Option<u8> {
    // Version bands where the character-count width changes (ISO/IEC 18004:2006 §6.4.1 Table 3).
    const BANDS: [(usize, usize, usize, usize); 3] =
        [(0, 9, 8, 9), (9, 26, 16, 11), (26, 40, 16, 13)];
    BANDS
        .into_iter()
        .find_map(|(start, end, byte_bits, alpha_bits)| {
            let needed = encoded_bits(prefix_len, payload_len, query_len, byte_bits, alpha_bits);
            let slice = LEVEL_M_BITS.get(start..end)?;
            let offset = slice.partition_point(|&cap| cap < needed);
            if offset < slice.len() {
                u8::try_from(start + offset + 1).ok()
            } else {
                None
            }
        })
}

/// The code of `segments` at `version`, 1 to 40, at level M.
fn coded(version: u8, segments: &[QrSegment]) -> Result<Code, Unencodable> {
    // `Version::new` panics outside 1 to 40.
    let only = Version::new(version);
    let code =
        QrCode::encode_segments_advanced(segments, QrCodeEcc::Medium, only, only, None, false)
            .map_err(|error| match error {
                DataTooLong::DataOverCapacity(bits, capacity) => {
                    Unencodable::Over { bits, capacity }
                }
                DataTooLong::SegmentTooLong => Unencodable::Long,
            })?;
    let side = code.size();
    Ok(Code {
        colors: (0..side)
            .flat_map(|y| (0..side).map(move |x| (x, y)))
            .map(|(x, y)| code.get_module(x, y))
            .collect(),
        modules: modules(version),
    })
}

/// Modules on a side of a code at `version`, without the quiet zone.
fn modules(version: u8) -> u32 {
    4 * u32::from(version) + 17
}

/// Byte `prefix`, alphanumeric `payload`, and optional byte `query`.
fn segments(prefix: &str, payload: Alphanumeric<'_>, query: Option<&str>) -> Vec<QrSegment> {
    [
        Some(QrSegment::make_bytes(prefix.as_bytes())),
        Some(QrSegment::make_alphanumeric(payload.as_str())),
        query.map(|query| QrSegment::make_bytes(query.as_bytes())),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What is drawn under a code, which bounds the code's size.
#[derive(Clone, Copy, Debug)]
struct Under {
    /// The amount, drawn first and larger.
    amount: bool,
    /// Lines of body text after it: the address's, or a fee's.
    lines: usize,
}

impl Under {
    /// Pixels from the code's bottom to the first line's top.
    const fn first(self) -> i32 {
        if self.amount {
            AMOUNT_GAP + AMOUNT_HEIGHT
        } else {
            GAP
        }
    }

    /// Pixels from the code's bottom to the last glyphs', with room for one line at least.
    fn height(self) -> i32 {
        i32::try_from(self.lines.saturating_sub(1))
            .unwrap_or(i32::MAX)
            .saturating_mul(LINE_HEIGHT)
            .saturating_add(self.first() + BODY_FONT.character_size.height.cast_signed())
    }
}

/// Pixels per module: the most at which the code, its quiet zone and `under` fit above the button.
fn scale(modules: u32, under: Under) -> Option<u32> {
    let total = modules.checked_add(2 * QUIET)?;
    let room = button::ABOVE
        .checked_sub(TOP)?
        .checked_sub(under.height())?;
    let max_side = u32::try_from(room).ok()?.min(WIDTH);
    let scale = max_side / total;
    (scale >= 1).then_some(scale)
}

/// Pixels on a side of the code with its quiet zone, at `scale` pixels a module.
const fn side(modules: u32, scale: u32) -> u32 {
    (modules + 2 * QUIET) * scale
}

/// Draws `code` at `scale`, centred and dark on light, and returns the row under it.
fn code_drawn(code: &Code, scale: u32, frame: &mut Frame) -> i32 {
    let side = side(code.modules, scale);
    let left = ((WIDTH - side) / 2) as usize;
    let top = TOP.unsigned_abs() as usize;
    frame.draw_qr(&QrBlit {
        colors: &code.colors,
        dark: DARK,
        left,
        light: LIGHT,
        modules: code.modules as usize,
        quiet: QUIET as usize,
        scale: scale as usize,
        top,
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
    use qrcodegen::{Mask, QrSegmentMode};

    use super::*;
    use crate::amount::Msat;
    use crate::amount_entry::AMOUNT_DIGITS;
    use crate::boundary::{NoInvoice, Ticket};
    use crate::button::{Bar, Button};
    use crate::invoice::{INVOICE_MAX, InvoiceText, PaymentHash};
    use crate::layout;
    use crate::mode::Currency;
    use crate::model::{Network, Time};
    use crate::style::{BACKGROUND, FIGURE_FALLBACK, FIGURE_FONTS};

    const P2WPKH: &str = "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg";

    fn address(text: &str) -> Option<Address> {
        Address::new(text, Network::Mutinynet).ok()
    }

    fn typed(sats: u64) -> Option<Typed> {
        Typed::try_from(Sats(sats)).ok()
    }

    fn btc_decimal(sats: Sats) -> String {
        let mut out = String::new();
        let _ = write_btc_decimal(&mut out, sats);
        out
    }

    fn lines(row: &str) -> usize {
        wrap(row, columns(BODY_FONT, LINE), usize::MAX).len()
    }

    fn under(address: &Address, amount: Option<Typed>) -> Under {
        Under {
            amount: amount.is_some(),
            lines: address_lines(address).len(),
        }
    }

    fn encode_parts(prefix: &str, payload: &str, query: Option<&str>) -> Result<Code, Unencodable> {
        encode_fitted(
            prefix,
            payload,
            query,
            Under {
                amount: false,
                lines: 0,
            },
        )
        .map(|(code, _)| code)
    }

    fn fitted(address: &Address, amount: Option<Typed>) -> Result<(Code, u32), Unencodable> {
        let query_buf = amount.map(|typed| QueryBuf::new(typed.into()));
        let uri = address.uri();
        let (prefix, payload) = split_uri(&uri);
        encode_fitted(
            prefix,
            payload,
            query_buf.as_ref().map(QueryBuf::as_str),
            under(address, amount),
        )
    }

    fn fitted_invoice(invoice: &Invoice) -> Result<(Code, u32), Unencodable> {
        let (prefix, payload) = invoice.uri_parts();
        encode_fitted(
            prefix,
            payload,
            None,
            under_invoice(invoice, DeviceMode::Personal),
        )
    }

    fn segwit(version: Fe32, length: usize) -> Result<Address, Box<dyn Error>> {
        let text = segwit::encode(Network::Mutinynet.hrp(), version, &vec![0; length])?;
        Ok(Address::new(&text, Network::Mutinynet)?)
    }

    /// Segwit's longest program, 40 bytes (spec 01, External evidence).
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
        let uri = address.uri();
        let (prefix, payload) = split_uri(&uri);
        let parts = segments(prefix, alphanumeric::checked(payload)?, None);
        let shape: Vec<_> = parts
            .iter()
            .map(|part| (part.mode(), part.num_chars()))
            .collect();
        assert!(matches!(
            shape.as_slice(),
            [(QrSegmentMode::Byte, 8), (QrSegmentMode::Alphanumeric, 42)]
        ));
        assert_eq!(
            encode_parts(prefix, payload, None)?.colors,
            coded(3, &parts)?.colors
        );
        Ok(())
    }

    #[test]
    fn no_amount_gives_the_plain_uri_at_version_3() -> Result<(), Box<dyn Error>> {
        let address = Address::new(P2WPKH, Network::Mutinynet)?;
        let uri = address.uri();
        let (prefix, payload) = split_uri(&uri);
        assert_eq!(
            (prefix, payload),
            ("bitcoin:", "TB1QGHFHMD4ZH7NCPMXL3QZHMQ566JK8CKQ4GAFNMG")
        );
        assert_eq!(
            encode_parts(prefix, payload, None)?.modules,
            29,
            "version 3"
        );
        Ok(())
    }

    #[test]
    fn an_amount_goes_on_as_bip_321_decimal_bitcoin() -> Result<(), Box<dyn Error>> {
        let address = Address::new(P2WPKH, Network::Mutinynet)?;
        let query = QueryBuf::new(Sats(20_000));
        assert_eq!(query.as_str(), "?amount=0.0002");
        assert_eq!(
            QueryBuf::new(Sats(u64::MAX)).as_str(),
            "?amount=184467440737.09551615"
        );
        let uri = address.uri();
        let (prefix, payload) = split_uri(&uri);
        let modules = |sats| {
            let query = QueryBuf::new(Sats(sats));
            encode_parts(prefix, payload, Some(query.as_str()))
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
                        && below - GAP + under(address, amount).height() <= button::ABOVE
                })
            })
        }));
        Ok(())
    }

    #[test]
    fn the_amount_row_can_decide_the_scale() -> Result<(), Box<dyn Error>> {
        // 60 characters, 3 lines: version 4 at 7 px leaves 3 rows, so the amount takes it to 6.
        let long = segwit(VERSION_1, 31)?;
        assert_eq!(long.as_ref().len(), 60);
        assert_eq!(under(&long, typed(100_000_000)).lines, 3);
        let modules_and_scale =
            |amount| fitted(&long, amount).map(|(code, scale)| (code.modules, scale));
        assert_eq!(modules_and_scale(typed(100_000_000))?, (33, 6));
        assert_eq!(modules_and_scale(None)?, (33, 7));
        // 31 characters, 2 lines: version 3 at 8 px with the amount ends exactly at the button.
        let short = segwit(VERSION_1, 13)?;
        assert_eq!(short.as_ref().len(), 31);
        let under = under(&short, typed(100_000_000));
        assert_eq!(under.lines, 2);
        let (code, scale) = fitted(&short, typed(100_000_000))?;
        assert_eq!((code.modules, scale), (29, 8));
        let end = TOP + side(code.modules, scale).cast_signed() + under.height();
        assert_eq!(end, button::ABOVE);
        Ok(())
    }

    #[test]
    fn every_version_fits_across_the_screen_at_a_whole_pixel_a_module() {
        assert!((1..=40).all(|version| {
            let modules = modules(version);
            let nothing = Under {
                amount: false,
                lines: 0,
            };
            scale(modules, nothing).is_some_and(|scale| {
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
    fn a_non_alphanumeric_address_byte_is_refused_before_encoding() {
        let text = "TB1Q?A=1";
        assert_eq!(
            alphanumeric::checked(text),
            Err(Unencodable::Outside { byte: b'?' })
        );
        assert_eq!(
            alphanumeric::checked("TB1QGHFH").map(Alphanumeric::as_str),
            Ok("TB1QGHFH")
        );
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

    /// Encoded QR code for a synthetic lightning invoice URI of `length` characters.
    fn lightning(length: usize) -> Result<Code, Unencodable> {
        let uri = format!("bitcoin:?lightning={}", "Q".repeat(length));
        let (prefix, payload) = split_uri(&uri);
        encode_parts(prefix, payload, None)
    }

    #[test]
    fn invoices_of_387_and_388_characters_are_v12_and_v13() -> Result<(), Box<dyn Error>> {
        assert_eq!(lightning(387)?.modules, 65, "version 12");
        assert_eq!(lightning(388)?.modules, 69, "version 13");
        Ok(())
    }

    #[test]
    fn invoices_of_451_and_452_characters_are_v13_and_refused() -> Result<(), Box<dyn Error>> {
        assert_eq!(lightning(451)?.modules, 69, "version 13");
        // 452 would need version 14, which draws at 3 px; the invoice's cap refuses it first.
        assert_eq!(lightning(452)?.modules, 73, "version 14");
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
        assert_eq!(
            quoted.fee().map(Sats::from),
            Some(Sats(200)),
            "up to 200 sat"
        );
        let rows = [150_999, 1_000, 999, 1, 0].map(|withheld| {
            let paid = Paid::new(Msat(20_000_000 - withheld), Msat(withheld));
            kept_row(paid.withheld)
        });
        assert_eq!(
            rows.each_ref().map(Option::as_deref),
            [
                Some("150 sat taken to make room"),
                Some("1 sat taken to make room"),
                Some("<1 sat taken to make room"),
                Some("<1 sat taken to make room"),
                None
            ]
        );
        Ok(())
    }

    #[test]
    fn the_fiat_amount_shows_as_received_only_when_nothing_was_withheld()
    -> Result<(), Box<dyn Error>> {
        let fiat = Some(FiatQuote {
            currency: Currency::Usd,
            minor: 450,
            sats: typed(9_327).ok_or("untypable")?,
        });
        let rows = [0, 1, 200_000].map(|withheld| {
            let paid = Paid::new(Msat(9_327_000 - withheld), Msat(withheld));
            received_row(&paid, fiat)
        });
        assert_eq!(
            rows.each_ref().map(Option::as_deref),
            [
                Some("USD 4.50"),
                Some("<1 sat taken to make room"),
                Some("200 sat taken to make room")
            ]
        );
        let unfee = |received| received_row(&Paid::new(Msat(received), Msat(0)), fiat);
        assert_eq!(unfee(18_654_000), None, "overpaid");
        assert_eq!(unfee(9_326_000), None, "short with no fee");
        assert_eq!(
            received_row(&Paid::new(Msat(9_327_000), Msat(0)), None),
            None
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
    fn the_longest_invoice_and_what_is_under_it_end_above_the_button() -> Result<(), Box<dyn Error>>
    {
        let head = "lntbs9999999990n1";
        let longest = format!("{head}{}", "q".repeat(INVOICE_MAX - head.len()));
        let invoice = made_from(&longest, 999_999_999, Msat(1))?;
        assert_eq!(under_invoice(&invoice, DeviceMode::Personal).lines, 1);
        let (code, scale) = fitted_invoice(&invoice)?;
        assert_eq!((code.modules, scale), (69, 4), "version 13");
        let end = TOP
            + side(code.modules, scale).cast_signed()
            + under_invoice(&invoice, DeviceMode::Personal).height();
        assert!(end <= button::ABOVE);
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

    /// Whether the screen's rows between the text's end and the button are empty.
    fn clear_above_the_button(frame: &Frame) -> bool {
        let width = WIDTH as usize;
        let [above, button] =
            [button::ABOVE, button::AREA.top_left.y].map(|y| y.unsigned_abs() as usize * width);
        frame
            .pixels()
            .skip(above)
            .take(button - above)
            .all(|color| color == BACKGROUND)
    }

    /// The largest scale by the rule of plain rows: every line 18 px, 12 px under the code.
    fn plain_scale(modules: u32, rows: usize) -> Option<u32> {
        (1..=WIDTH / (modules + 2 * QUIET)).rev().find(|&scale| {
            let below = TOP + side(modules, scale).cast_signed() + 12;
            rows <= layout::rows(below, button::ABOVE)
        })
    }

    #[test]
    fn a_large_amount_never_makes_an_address_code_smaller_or_goes_under_the_button()
    -> Result<(), Box<dyn Error>> {
        let mut frame = Frame::new();
        for address in every_address()? {
            for sats in AMOUNTS {
                let amount = sats.and_then(typed);
                let (code, scale) = fitted(&address, amount)?;
                let rows = address_lines(&address).len() + usize::from(amount.is_some());
                assert_eq!(
                    Some(scale),
                    plain_scale(code.modules, rows),
                    "{address} {sats:?}"
                );
                let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut frame);
                draw(&Receive::Address(address.clone()), amount, body, &mut frame);
                assert!(clear_above_the_button(&frame), "{address} {sats:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn no_amount_or_fee_makes_an_invoice_code_smaller_or_goes_under_the_button()
    -> Result<(), Box<dyn Error>> {
        let head = "lntbs9999999990n1";
        let longest = format!("{head}{}", "q".repeat(INVOICE_MAX - head.len()));
        let mut frame = Frame::new();
        for sats in [1, 250_000, 999_999_999] {
            for lsp_fee in [0, 1, 2_500_000, 10_000_000, u64::MAX] {
                let invoice = made_from(&longest, sats, Msat(lsp_fee))?;
                let (code, scale) = fitted_invoice(&invoice)?;
                assert_eq!((code.modules, scale), (69, 4), "{sats} {lsp_fee}");
                let end = TOP
                    + side(69, 4).cast_signed()
                    + under_invoice(&invoice, DeviceMode::Personal).height();
                assert!(end <= button::ABOVE, "{sats} {lsp_fee}");
                let shown = Invoicing::Shown {
                    ticket: Ticket::default(),
                    invoice,
                    fiat: None,
                };
                let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut frame);
                draw_invoice(&shown, DeviceMode::Personal, body, &mut frame);
                assert!(clear_above_the_button(&frame), "{sats} {lsp_fee}");
            }
        }
        Ok(())
    }

    #[test]
    fn an_amount_row_takes_the_large_font_then_the_body_font_then_is_cut() {
        let drawn = |row: &str| {
            let mut frame = Frame::new();
            amount_drawn(row, TOP, &mut frame);
            frame
        };
        let expected = |row: &str, font| {
            let mut frame = Frame::new();
            centred(row, font, TEXT, TOP + AMOUNT_GAP, &mut frame);
            frame
        };
        let [large, body] = [AMOUNT_FONT, BODY_FONT].map(|font| columns(font, WIDTH));
        let row = |chars| "8".repeat(chars);
        assert_eq!(drawn(&row(large)), expected(&row(large), AMOUNT_FONT));
        assert_eq!(drawn(&row(large + 1)), expected(&row(large + 1), BODY_FONT));
        assert_eq!(drawn(&row(body)), expected(&row(body), BODY_FONT));
        let shortened = format!("{}...", row(body - 3));
        assert_eq!(drawn(&row(body + 1)), expected(&shortened, BODY_FONT));
    }

    #[test]
    fn a_long_fiat_quote_keeps_the_longest_fee_invoice_at_4_px_and_above_the_button()
    -> Result<(), Box<dyn Error>> {
        let head = "lntbs9999999990n1";
        let longest = format!("{head}{}", "q".repeat(INVOICE_MAX - head.len()));
        let invoice = made_from(&longest, 999_999_999, Msat(1))?;
        assert!(invoice.fee().is_some());
        let (code, scale) = fitted_invoice(&invoice)?;
        assert_eq!((code.modules, scale), (69, 4));
        let shown = Invoicing::Shown {
            ticket: Ticket::default(),
            invoice,
            fiat: Some(FiatQuote {
                currency: Currency::Krw,
                minor: u64::MAX,
                sats: typed(999_999_999).ok_or("untypable")?,
            }),
        };
        let mut frame = Frame::new();
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut frame);
        draw_invoice(&shown, DeviceMode::Personal, body, &mut frame);
        assert!(clear_above_the_button(&frame));
        Ok(())
    }

    #[test]
    fn the_longest_fee_sentence_the_keypad_allows_fits_the_buttons_width() {
        let width = |fee| {
            let sentence = fee_sentence(Sats(fee));
            (marked_width(&sentence), sentence)
        };
        assert_eq!(width(200), (228, "Includes up to 200 sat fee".to_owned()));
        // The fee is at most the amount, 9 digits.
        let longest = 10_u64.pow(AMOUNT_DIGITS) - 1;
        assert_eq!(
            width(longest),
            (292, "Includes up to 999,999,999 sat fee".to_owned())
        );
        assert_eq!(button::AREA.size.width, 296);
    }

    proptest! {
        #[test]
        fn every_fee_an_invoice_can_carry_is_a_sentence_no_wider_than_the_button(
            fee in 1..1_000_000_000_u64,
        ) {
            let sentence = fee_sentence(Sats(fee));
            prop_assert_eq!(&sentence, &format!("Includes up to {} fee", Sats(fee)));
            prop_assert!(marked_width(&sentence) <= button::AREA.size.width);
        }
    }

    #[test]
    fn the_explanation_is_drawn_whole_at_the_largest_fee() -> Result<(), Box<dyn Error>> {
        let fee = PositiveSats::new(Sats(999_999_999)).ok_or("no fee")?;
        let paragraphs = why(fee);
        assert!(paragraphs.join(" ").contains("up to 999,999,999 sat"));
        let rows = paragraphs.iter().map(|text| lines(text) + 1).sum::<usize>() - 1;
        assert!(rows <= layout::rows(SUBTITLE, button::ABOVE));
        Ok(())
    }

    #[test]
    fn the_explanation_needs_no_lightning_words() -> Result<(), Box<dyn Error>> {
        let fee = PositiveSats::new(Sats(200)).ok_or("no fee")?;
        let text = why(fee).join(" ").to_lowercase();
        for word in ["channel", "liquidity", "lsp", "inbound"] {
            assert!(!text.contains(word), "{word}: {text}");
        }
        Ok(())
    }

    #[test]
    fn a_tap_asks_why_only_between_a_charging_invoices_code_and_the_button()
    -> Result<(), Box<dyn Error>> {
        let amount = typed(20_000).ok_or("untypable")?;
        let now = Time(core::time::Duration::ZERO);
        let charged = crate::fake::made(amount, crate::fake::Route::Jit, now)?;
        let free = crate::fake::made(amount, crate::fake::Route::Channel, now)?;
        // Version 13 at 4 px ends at row 356, and the button starts at row 420.
        let on = [(0, 356), (319, 356), (0, 419), (319, 419), (160, 390)];
        let off = [(160, 355), (160, 420), (-1, 390), (320, 390), (160, 100)];
        for (x, y) in on {
            assert!(
                on_fee(&charged, DeviceMode::Personal, Point::new(x, y)),
                "({x}, {y})"
            );
            assert!(
                !on_fee(&free, DeviceMode::Personal, Point::new(x, y)),
                "({x}, {y}) with no fee"
            );
        }
        for (x, y) in off {
            assert!(
                !on_fee(&charged, DeviceMode::Personal, Point::new(x, y)),
                "({x}, {y})"
            );
        }
        Ok(())
    }

    #[test]
    fn a_till_draws_and_taps_a_charging_invoice_as_one_without_a_fee() -> Result<(), Box<dyn Error>>
    {
        let text = format!("lntbs200u1{}", "q".repeat(300));
        let [charged, free] = [Msat(200_000), Msat(0)].map(|fee| made_from(&text, 20_000, fee));
        let (charged, free) = (charged?, free?);
        assert!(charged.fee().is_some() && free.fee().is_none());
        let drawn = |invoice: &Invoice, mode| {
            let shown = Invoicing::Shown {
                ticket: Ticket::default(),
                invoice: invoice.clone(),
                fiat: None,
            };
            let mut frame = Frame::new();
            let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut frame);
            draw_invoice(&shown, mode, body, &mut frame);
            frame
        };
        let bare = drawn(&free, DeviceMode::Personal);
        let till = drawn(&charged, DeviceMode::Merchant);
        let wallet = drawn(&charged, DeviceMode::Personal);
        assert!(till.pixels().eq(bare.pixels()), "a fee line on the till");
        assert!(
            wallet.pixels().ne(bare.pixels()),
            "no fee line on the wallet"
        );
        assert!(!on_fee(
            &charged,
            DeviceMode::Merchant,
            Point::new(160, 390)
        ));
        Ok(())
    }

    #[test]
    fn the_address_is_grouped_in_fours() {
        assert_eq!(
            address(P2WPKH).map(|a| grouped(&a)),
            Some("tb1q ghfh md4z h7nc pmxl 3qzh mq56 6jk8 ckq4 gafn mg".to_owned())
        );
    }

    fn trial_version(
        prefix_len: usize,
        payload_len: usize,
        query_len: Option<usize>,
    ) -> Option<u8> {
        let prefix = "a".repeat(prefix_len);
        let payload = "Q".repeat(payload_len);
        let checked = alphanumeric::checked(&payload).ok()?;
        let query = query_len.map(|len| "b".repeat(len));
        // A fixed mask skips the mask search, which does not affect the version.
        QrCode::encode_segments_advanced(
            &segments(&prefix, checked, query.as_deref()),
            QrCodeEcc::Medium,
            Version::MIN,
            Version::MAX,
            Some(Mask::new(0)),
            false,
        )
        .ok()
        .map(|code| code.version().value())
    }

    #[test]
    fn min_version_matches_trial_encoding_across_all_40_versions_and_overflow()
    -> Result<(), Box<dyn Error>> {
        let prefix_len = "bitcoin:?lightning=".len();
        for payload_len in 0..=3_500 {
            assert_eq!(
                min_version(prefix_len, payload_len, None),
                trial_version(prefix_len, payload_len, None),
                "payload_len={payload_len}"
            );
        }
        for addr in every_address()? {
            let uri = addr.uri();
            let (prefix, payload) = split_uri(&uri);
            for sats in AMOUNTS {
                let query_buf = sats.and_then(typed).map(|t| QueryBuf::new(t.into()));
                let query_len = query_buf.as_ref().map(|q| q.as_str().len());
                assert_eq!(
                    min_version(prefix.len(), payload.len(), query_len),
                    trial_version(prefix.len(), payload.len(), query_len),
                    "{addr} {sats:?}"
                );
            }
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn min_version_matches_trial_encoding_for_arbitrary_segment_lengths(
            prefix_len in 0_usize..=40,
            payload_len in 0_usize..=3_600,
            query_len in prop::option::of(0_usize..=40),
        ) {
            prop_assert_eq!(
                min_version(prefix_len, payload_len, query_len),
                trial_version(prefix_len, payload_len, query_len),
            );
        }
    }

    fn reference_code_drawn(code: &Code, scale: u32, frame: &mut Frame) -> i32 {
        let side = side(code.modules, scale);
        let corner = Point::new(((WIDTH - side) / 2).cast_signed(), TOP);
        let Ok(()) = frame.fill_solid(&Rectangle::new(corner, Size::new_equal(side)), LIGHT);
        let origin = corner + Point::new_equal((QUIET * scale).cast_signed());
        let modules = code.modules.cast_signed();
        (0..)
            .flat_map(|y| (0..modules).map(move |x| Point::new(x, y)))
            .zip(&code.colors)
            .filter(|(_, dark)| **dark)
            .for_each(|(at, _)| {
                let module =
                    Rectangle::new(origin + at * scale.cast_signed(), Size::new_equal(scale));
                let Ok(()) = frame.fill_solid(&module, DARK);
            });
        TOP + side.cast_signed()
    }

    #[test]
    fn fast_qr_blit_matches_per_module_fill_solid_across_versions_and_scales()
    -> Result<(), Box<dyn Error>> {
        let p2wpkh = Address::new(P2WPKH, Network::Mutinynet)?;
        let longest_addr = longest()?;
        let head = "lntbs9999999990n1";
        let max_bolt11 = format!("{head}{}", "q".repeat(INVOICE_MAX - head.len()));
        let max_invoice = made_from(&max_bolt11, 999_999_999, Msat(10_000_000))?;
        let short_invoice = made_from(
            &format!("{head}{}", "q".repeat(387 - head.len())),
            20_000,
            Msat(0),
        )?;
        let cases = [
            fitted(&p2wpkh, None)?,
            fitted(&p2wpkh, typed(20_000))?,
            fitted(&longest_addr, typed(999_999_999))?,
            fitted_invoice(&short_invoice)?,
            fitted_invoice(&max_invoice)?,
        ];
        for (code, s) in cases {
            let mut fast = Frame::new();
            let mut reference = Frame::new();
            assert_eq!(
                code_drawn(&code, s, &mut fast),
                reference_code_drawn(&code, s, &mut reference)
            );
            assert_eq!(fast, reference, "modules={} scale={s}", code.modules);
        }
        Ok(())
    }

    #[test]
    fn qr_cache_matches_cold_draws_and_stays_invisible_to_frame_equality()
    -> Result<(), Box<dyn Error>> {
        let addr = Address::new(P2WPKH, Network::Mutinynet)?;
        let amount = typed(20_000);
        let head = "lntbs9999999990n1";
        let max_bolt11 = format!("{head}{}", "q".repeat(INVOICE_MAX - head.len()));
        let invoice = made_from(&max_bolt11, 999_999_999, Msat(10_000_000))?;
        let shown = Invoicing::Shown {
            ticket: Ticket::default(),
            invoice,
            fiat: None,
        };
        let mut reused = Frame::new();
        let draw_addr_fresh = |amt| {
            let mut fresh = Frame::new();
            let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut fresh);
            draw(&Receive::Address(addr.clone()), amt, body, &mut fresh);
            fresh
        };
        let draw_inv_fresh = || {
            let mut fresh = Frame::new();
            let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut fresh);
            draw_invoice(&shown, DeviceMode::Personal, body, &mut fresh);
            fresh
        };

        let cache_addr = |frame: &mut Frame| -> Option<usize> {
            let cached = frame.take_qr_cache();
            let addr = cached
                .as_ref()
                .map(|entry| core::ptr::from_ref(entry.as_ref()) as usize);
            frame.put_qr_cache(cached);
            addr
        };

        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw(&Receive::Address(addr.clone()), None, body, &mut reused);
        assert_eq!(reused, draw_addr_fresh(None));
        let first_addr = cache_addr(&mut reused);
        assert!(first_addr.is_some());

        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw(&Receive::Address(addr.clone()), None, body, &mut reused);
        assert_eq!(reused, draw_addr_fresh(None));
        assert_eq!(cache_addr(&mut reused), first_addr);

        let too_tall = Under {
            amount: true,
            lines: 100,
        };
        assert_eq!(
            draw_address_code(&addr, amount, too_tall, &mut reused),
            Err(Unencodable::Tall { rows: 100 })
        );
        assert_eq!(cache_addr(&mut reused), first_addr);

        for amt in [amount, amount] {
            let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
            draw(&Receive::Address(addr.clone()), amt, body, &mut reused);
            assert_eq!(reused, draw_addr_fresh(amt));
        }

        let other = longest()?;
        let mut other_fresh = Frame::new();
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut other_fresh);
        draw(
            &Receive::Address(other.clone()),
            amount,
            body,
            &mut other_fresh,
        );
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw(&Receive::Address(other.clone()), amount, body, &mut reused);
        assert_eq!(reused, other_fresh);
        let cached = reused.take_qr_cache();
        assert_eq!(
            cached.as_ref().map(|entry| entry.payload.as_ref()),
            Some(other.as_ref().to_ascii_uppercase().as_str())
        );
        reused.put_qr_cache(cached);
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw_invoice(&shown, DeviceMode::Personal, body, &mut reused);
        assert_eq!(reused, draw_inv_fresh());
        let inv_addr = cache_addr(&mut reused);
        assert!(inv_addr.is_some());
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw_invoice(&shown, DeviceMode::Personal, body, &mut reused);
        assert_eq!(reused, draw_inv_fresh());
        assert_eq!(cache_addr(&mut reused), inv_addr);
        let fee = PositiveSats::new(Sats(10_000)).ok_or("fee")?;
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw_why(fee, body, &mut reused);
        let body = layout::screen("mutinynet", Bar::one(Button::Back), &mut reused);
        draw_invoice(&shown, DeviceMode::Personal, body, &mut reused);
        assert_eq!(reused, draw_inv_fresh());
        assert_eq!(reused.clone(), reused);

        let Ok(()) = reused.clear(Rgb565::BLACK);
        assert_eq!(reused, Frame::new());
        Ok(())
    }
}
