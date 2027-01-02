//! Specs 00 and 01: offline redacted `mailto:` diagnostic Support QR.

use core::fmt::{self, Write as _};
use core::str::FromStr;

use embedded_graphics::Drawable;
use embedded_graphics::prelude::{Primitive, Size};
use embedded_graphics::primitives::{PrimitiveStyleBuilder, RoundedRectangle, StrokeAlignment};
use embedded_graphics::text::{Alignment, Baseline};
use tender_fw_update::Version;

use crate::boundary::Halt;
use crate::button;
use crate::frame::Frame;
use crate::layout::{LINE, LINE_HEIGHT, RULE, SUBTITLE, TOGGLE, centred, title};
use crate::mode::DeviceMode;
use crate::model::Network;
use crate::receive;
use crate::style::{ACCENT, BODY_FONT, MUTED, SMALL_FONT, TEXT};
pub use crate::support_email_validate::SupportEmailError;
use crate::support_email_validate::validate_support_email;
use crate::text::columns;

/// Byte capacity of QR version 13 at ECC-M in Byte mode (ISO/IEC 18004:2006 Table 7).
pub(crate) const URI_MAX: usize = 331;

/// Top of the QR code (matching `receive::TOP`).
const QR_TOP: i32 = RULE + 8;
const GAP_BELOW_QR: i32 = 10;
const GAP_BEFORE_FALLBACK: i32 = 6;
const SMALL_STEP: i32 = 14;
const SMALL_COLS: usize = 49;
const _: () = {
    let advance = SMALL_FONT.character_size.width + SMALL_FONT.character_spacing;
    assert!(((LINE + SMALL_FONT.character_spacing) / advance) as usize == SMALL_COLS);
};

/// Strictly validated ASCII email (`1..=SUPPORT_EMAIL_MAX` bytes, `[A-Za-z0-9._+-]` + `@` + DNS labels).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupportEmail(Box<str>);

impl SupportEmail {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for SupportEmail {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SupportEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SupportEmail {
    type Err = SupportEmailError;

    fn from_str(email: &str) -> Result<Self, Self::Err> {
        validate_support_email(email)?;
        Ok(Self(email.into()))
    }
}

/// Non-secret PSRAM heap counters in KiB (rounded down, saturated at `u32::MAX`); `None` on sim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeapStats {
    pub psram_free_kib: u32,
    pub psram_largest_kib: u32,
}

/// Shell-supplied point-in-time telemetry sampled only when the Support modal opens.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiagnosticsContext {
    pub heap: Option<HeapStats>,
    pub uptime_secs: u32,
}

/// Closed allowlist of diagnostic fault codes; carries no raw strings, URLs, store IDs,
/// addresses, invoices, payment hashes, balances, SSIDs, or key material.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticCode {
    HaltBootTimeout,
    HaltClock,
    HaltConfig,
    HaltEventsEnded,
    HaltFailStop,
    HaltFloor,
    HaltFreshness,
    HaltInitialBalance,
    /// Saturated to `u32::MAX` to bound serialized URI length.
    HaltLeaseHeld {
        epoch: u32,
    },
    HaltNodeStart,
    HaltOther,
    HaltPinDamaged,
    HaltSeed,
    HaltStartTimeout,
    HaltStatus,
    HaltStoreNotFound,
    HaltWifi,
    RgsRejected,
}

impl DiagnosticCode {
    #[must_use]
    pub const fn code_str(self) -> &'static str {
        match self {
            Self::HaltBootTimeout => "HALT_BOOT_TIMEOUT",
            Self::HaltClock => "HALT_CLOCK",
            Self::HaltConfig => "HALT_CONFIG",
            Self::HaltEventsEnded => "HALT_EVENTS_ENDED",
            Self::HaltFailStop => "HALT_FAIL_STOP",
            Self::HaltFloor => "HALT_FLOOR",
            Self::HaltFreshness => "HALT_FRESHNESS",
            Self::HaltInitialBalance => "HALT_INITIAL_BALANCE",
            Self::HaltLeaseHeld { .. } => "HALT_LEASE_HELD",
            Self::HaltNodeStart => "HALT_NODE_START",
            Self::HaltOther => "HALT_OTHER",
            Self::HaltPinDamaged => "HALT_PIN_DAMAGED",
            Self::HaltSeed => "HALT_SEED",
            Self::HaltStartTimeout => "HALT_START_TIMEOUT",
            Self::HaltStatus => "HALT_STATUS",
            Self::HaltStoreNotFound => "HALT_STORE_NOT_FOUND",
            Self::HaltWifi => "HALT_WIFI",
            Self::RgsRejected => "RGS_REJECTED",
        }
    }
}

impl From<Halt> for DiagnosticCode {
    fn from(on: Halt) -> Self {
        match on {
            Halt::Config => Self::HaltConfig,
            Halt::Floor => Self::HaltFloor,
            Halt::Freshness => Self::HaltFreshness,
            Halt::LeaseHeld { epoch } => Self::HaltLeaseHeld {
                epoch: u32::try_from(epoch.get()).unwrap_or(u32::MAX),
            },
            Halt::Other => Self::HaltOther,
            Halt::Seed => Self::HaltSeed,
            Halt::StoreNotFound => Self::HaltStoreNotFound,
        }
    }
}

/// Frozen non-secret telemetry captured when the Support QR modal opens.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiagnosticSnapshot {
    pub code: DiagnosticCode,
    pub fused: bool,
    pub fw: Version,
    pub heap: Option<HeapStats>,
    pub mode: DeviceMode,
    pub network: Option<Network>,
    pub peers: Option<u8>,
    pub sync_mins: Option<u32>,
    pub uptime_secs: u32,
}

impl DiagnosticSnapshot {
    /// Serialises the snapshot into an RFC 6068 `mailto:` URI bounded to [`URI_MAX`] bytes.
    #[must_use]
    pub fn mailto_uri(&self, email: &SupportEmail) -> String {
        let mut out = String::with_capacity(URI_MAX);
        out.push_str("mailto:");
        out.push_str(email.as_str());
        out.push_str("?subject=");
        push_hfvalue(&mut out, "Tender ");
        push_hfvalue(&mut out, self.code.code_str());
        out.push_str("&body=");

        let mut body = String::with_capacity(192);
        let _ = write!(body, "v:{}\r\n", self.fw);
        let _ = write!(body, "net:{}\r\n", network_str(self.network));
        let _ = write!(body, "code:{}\r\n", self.code.code_str());
        if let DiagnosticCode::HaltLeaseHeld { epoch } = self.code {
            let _ = write!(body, "epoch:{epoch}\r\n");
        }
        let _ = write!(body, "mode:{}\r\n", mode_str(self.mode));
        let _ = write!(body, "fused:{}\r\n", u8::from(self.fused));
        match self.sync_mins {
            Some(mins) => {
                let _ = write!(body, "sync:{mins}m\r\n");
            }
            None => body.push_str("sync:none\r\n"),
        }
        match self.peers {
            Some(peers) => {
                let _ = write!(body, "peers:{peers}\r\n");
            }
            None => body.push_str("peers:none\r\n"),
        }
        let _ = write!(body, "up:{}s", self.uptime_secs);
        if let Some(heap) = self.heap {
            let _ = write!(
                body,
                "\r\npsram:{}k,{}k",
                heap.psram_free_kib, heap.psram_largest_kib
            );
        }

        push_hfvalue(&mut out, &body);
        out
    }

    /// Compact single-line plain-text footer fitting inside `SMALL_FONT`'s 49-column limit.
    #[must_use]
    pub fn footer(&self) -> String {
        format!(
            "{} v{} {}",
            self.code.code_str(),
            self.fw,
            network_str(self.network)
        )
    }
}

const fn network_str(network: Option<Network>) -> &'static str {
    match network {
        None => "none",
        Some(Network::Mutinynet) => "mutinynet",
        Some(Network::Regtest) => "regtest",
    }
}

const fn mode_str(mode: DeviceMode) -> &'static str {
    match mode {
        DeviceMode::Merchant => "till",
        DeviceMode::Personal => "personal",
    }
}

/// Encodes `input` as an RFC 6068 §2 `hfvalue`, keeping `unreserved` plus `:` and `,` unescaped.
fn push_hfvalue(out: &mut String, input: &str) {
    for byte in input.bytes() {
        let safe =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b':' | b',');
        if safe {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(hex_nibble(byte >> 4));
            out.push(hex_nibble(byte & 0x0F));
        }
    }
}

const fn hex_nibble(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

/// Splits an ASCII `SupportEmail` (`<= 64` B) into 1 or 2 lines of at most `SMALL_COLS` (49) bytes.
fn email_lines(email: &SupportEmail) -> (&str, Option<&str>) {
    let text = email.as_str();
    match text.split_at_checked(SMALL_COLS) {
        Some((first, rest)) if !rest.is_empty() => (first, Some(rest)),
        _ => (text, None),
    }
}

/// Height reserved below the QR code for the plain-English caption, email fallback, and footer.
fn under_height(two_email_lines: bool) -> i32 {
    let body_h = BODY_FONT.character_size.height.cast_signed();
    let small_h = SMALL_FONT.character_size.height.cast_signed();
    let email_rows = if two_email_lines { 2 } else { 1 };
    GAP_BELOW_QR
        + 2 * LINE_HEIGHT
        + body_h
        + GAP_BEFORE_FALLBACK
        + email_rows * SMALL_STEP
        + small_h
}

/// Draws the top-right `Support` pill on halted and recovery-warning screens.
pub(crate) fn draw_support_pill(frame: &mut Frame) {
    let outline = PrimitiveStyleBuilder::new()
        .stroke_color(ACCENT)
        .stroke_width(2)
        .stroke_alignment(StrokeAlignment::Inside)
        .build();
    let Ok(()) = RoundedRectangle::with_equal_corners(TOGGLE, Size::new_equal(6))
        .into_styled(outline)
        .draw(frame);
    frame.draw_text(
        "Support",
        BODY_FONT,
        ACCENT,
        TOGGLE.center(),
        Alignment::Center,
        Baseline::Middle,
    );
}

/// Draws the Support QR modal: QR code (when encodable), plain-English privacy reassurance,
/// plain-text email fallback, and compact code footer. Returns `(qr_scale, last_pixel_bottom)`
/// for layout verification.
#[inline(never)]
pub(crate) fn draw_support(
    snapshot: &DiagnosticSnapshot,
    email: &SupportEmail,
    frame: &mut Frame,
) -> (Option<u32>, i32) {
    let uri = snapshot.mailto_uri(email);
    let (email_first, email_second) = email_lines(email);
    let under_h = under_height(email_second.is_some());
    let max_qr_side = u32::try_from(button::ABOVE - QR_TOP - under_h).unwrap_or(0);
    let footer = snapshot.footer();

    let (scale, text_top) =
        if let Some((qr_bot, scale)) = receive::draw_byte_qr(&uri, max_qr_side, frame) {
            (Some(scale), qr_bot + GAP_BELOW_QR)
        } else {
            title("Support", ACCENT, frame);
            (None, SUBTITLE)
        };

    centred(
        "Scan with phone to email support",
        BODY_FONT,
        TEXT,
        text_top,
        frame,
    );
    centred(
        "No keys, balances, or personal",
        BODY_FONT,
        MUTED,
        text_top + LINE_HEIGHT,
        frame,
    );
    centred(
        "data are included.",
        BODY_FONT,
        MUTED,
        text_top + 2 * LINE_HEIGHT,
        frame,
    );

    let body_h = BODY_FONT.character_size.height.cast_signed();
    let small_h = SMALL_FONT.character_size.height.cast_signed();
    let mut y = text_top + 2 * LINE_HEIGHT + body_h + GAP_BEFORE_FALLBACK;
    centred(email_first, SMALL_FONT, MUTED, y, frame);
    y += SMALL_STEP;
    if let Some(second) = email_second {
        centred(second, SMALL_FONT, MUTED, y, frame);
        y += SMALL_STEP;
    }
    debug_assert!(footer.chars().count() <= columns(SMALL_FONT, LINE));
    centred(&footer, SMALL_FONT, MUTED, y, frame);
    (scale, y + small_h)
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use embedded_graphics::pixelcolor::RgbColor;
    use proptest::prelude::*;
    use tender_fw_seed::Entropy;
    use tender_fw_wifi::{Credentials, Password, Ssid};

    use super::*;
    use crate::address::Address;
    use crate::amount::{PositiveSats, Sats};
    use crate::amount_entry::Typed;
    use crate::boundary::{Pending, Readings, Report};
    use crate::button::Button;
    use crate::fake::{Route, made};
    use crate::frame::{HEIGHT, WIDTH};
    use crate::model::{Model, Time};
    use crate::sample::NOW;
    use crate::support_email_validate::SUPPORT_EMAIL_MAX;

    fn decode_qr(frame: &Frame) -> Vec<String> {
        let pixels: Vec<u8> = frame
            .pixels()
            .map(|p| u8::from(p.r() >= 16) * 255)
            .collect();
        let mut img =
            rqrr::PreparedImage::prepare_from_greyscale(WIDTH as usize, HEIGHT as usize, |x, y| {
                pixels[y * WIDTH as usize + x]
            });
        img.detect_grids()
            .into_iter()
            .filter_map(|grid| grid.decode().ok().map(|(_, text)| text))
            .collect()
    }

    fn all_codes() -> [DiagnosticCode; 18] {
        [
            DiagnosticCode::HaltBootTimeout,
            DiagnosticCode::HaltClock,
            DiagnosticCode::HaltConfig,
            DiagnosticCode::HaltEventsEnded,
            DiagnosticCode::HaltFailStop,
            DiagnosticCode::HaltFloor,
            DiagnosticCode::HaltFreshness,
            DiagnosticCode::HaltInitialBalance,
            DiagnosticCode::HaltLeaseHeld { epoch: u32::MAX },
            DiagnosticCode::HaltNodeStart,
            DiagnosticCode::HaltOther,
            DiagnosticCode::HaltPinDamaged,
            DiagnosticCode::HaltSeed,
            DiagnosticCode::HaltStartTimeout,
            DiagnosticCode::HaltStatus,
            DiagnosticCode::HaltStoreNotFound,
            DiagnosticCode::HaltWifi,
            DiagnosticCode::RgsRejected,
        ]
    }

    fn arb_email() -> impl Strategy<Value = SupportEmail> {
        let short = "[A-Za-z0-9][A-Za-z0-9_+\\-]{0,12}@[a-z0-9]{1,8}\\.[a-z]{2,4}";
        let dotted =
            "[A-Za-z0-9]{1,6}\\.[A-Za-z0-9]{1,6}@[a-z0-9]{1,6}\\.[a-z0-9]{1,6}\\.[a-z]{2,4}";
        let long_cap = (1_usize..=52).prop_map(|n| format!("{}@example.com", "a".repeat(n)));
        prop_oneof![short, dotted, long_cap]
            .prop_filter_map("valid support email", |s| s.parse::<SupportEmail>().ok())
    }

    fn arb_code() -> impl Strategy<Value = DiagnosticCode> {
        prop_oneof![
            Just(DiagnosticCode::HaltBootTimeout),
            Just(DiagnosticCode::HaltClock),
            Just(DiagnosticCode::HaltConfig),
            Just(DiagnosticCode::HaltEventsEnded),
            Just(DiagnosticCode::HaltFailStop),
            Just(DiagnosticCode::HaltFloor),
            Just(DiagnosticCode::HaltFreshness),
            Just(DiagnosticCode::HaltInitialBalance),
            any::<u32>().prop_map(|epoch| DiagnosticCode::HaltLeaseHeld { epoch }),
            Just(DiagnosticCode::HaltNodeStart),
            Just(DiagnosticCode::HaltOther),
            Just(DiagnosticCode::HaltPinDamaged),
            Just(DiagnosticCode::HaltSeed),
            Just(DiagnosticCode::HaltStartTimeout),
            Just(DiagnosticCode::HaltStatus),
            Just(DiagnosticCode::HaltStoreNotFound),
            Just(DiagnosticCode::HaltWifi),
            Just(DiagnosticCode::RgsRejected),
        ]
    }

    fn arb_version() -> impl Strategy<Value = Version> {
        (0_u32..=99_999, 0_u32..=99_999, 0_u32..=99_999).prop_map(|(maj, min, pat)| {
            format!("{maj}.{min}.{pat}")
                .parse::<Version>()
                .expect("5-digit version parses")
        })
    }

    fn arb_snapshot() -> impl Strategy<Value = DiagnosticSnapshot> {
        let heap = prop::option::of((any::<u32>(), any::<u32>()).prop_map(
            |(psram_free_kib, psram_largest_kib)| HeapStats {
                psram_free_kib,
                psram_largest_kib,
            },
        ));
        let mode = prop_oneof![Just(DeviceMode::Merchant), Just(DeviceMode::Personal)];
        let network = prop_oneof![
            Just(None),
            Just(Some(Network::Mutinynet)),
            Just(Some(Network::Regtest)),
        ];
        (
            arb_code(),
            any::<bool>(),
            arb_version(),
            heap,
            mode,
            network,
            prop::option::of(any::<u8>()),
            prop::option::of(any::<u32>()),
            any::<u32>(),
        )
            .prop_map(
                |(code, fused, fw, heap, mode, network, peers, sync_mins, uptime_secs)| {
                    DiagnosticSnapshot {
                        code,
                        fused,
                        fw,
                        heap,
                        mode,
                        network,
                        peers,
                        sync_mins,
                        uptime_secs,
                    }
                },
            )
    }

    #[test]
    fn support_email_accepts_valid_and_rejects_invalid_without_echoing_input() {
        for valid in [
            "a@b.co",
            "support@example.com",
            "first.last+tag_1-2@sub-1.example.org",
            &format!("{}@example.com", "a".repeat(52)),
        ] {
            let parsed: SupportEmail = valid.parse().expect("valid email");
            assert_eq!(parsed.as_str(), valid);
        }

        let rejected = [
            ("", SupportEmailError::Empty),
            (
                &format!("{}@example.com", "a".repeat(53)),
                SupportEmailError::TooLong {
                    len: 65,
                    max: crate::support_email_validate::SUPPORT_EMAIL_MAX,
                },
            ),
            ("a b@example.com", SupportEmailError::InvalidAscii),
            ("a@example.com\n", SupportEmailError::InvalidAscii),
            ("café@example.com", SupportEmailError::InvalidAscii),
            ("missing-at.example.com", SupportEmailError::MissingAt),
            ("a@b@example.com", SupportEmailError::MultipleAt),
            ("@example.com", SupportEmailError::BadLocalPart),
            (".a@example.com", SupportEmailError::BadLocalPart),
            ("a.@example.com", SupportEmailError::BadLocalPart),
            ("a..b@example.com", SupportEmailError::BadLocalPart),
            ("a?b@example.com", SupportEmailError::BadLocalPart),
            ("a&b@example.com", SupportEmailError::BadLocalPart),
            ("a#b@example.com", SupportEmailError::BadLocalPart),
            ("a%20b@example.com", SupportEmailError::BadLocalPart),
            ("a@", SupportEmailError::BadDomainLabel),
            ("a@-bad.com", SupportEmailError::BadDomainLabel),
            ("a@bad-.com", SupportEmailError::BadDomainLabel),
            ("a@bad..com", SupportEmailError::BadDomainLabel),
            ("a@localhost", SupportEmailError::TooFewDomainLabels),
            ("a@example.c", SupportEmailError::BadTld),
            ("a@example.12", SupportEmailError::BadTld),
        ];
        for (input, expected) in rejected {
            let err = input.parse::<SupportEmail>().unwrap_err();
            assert_eq!(err, expected, "input={input:?}");
            if input.len() >= 4 {
                assert!(
                    !err.to_string().contains(input),
                    "error leaked rejected input: {err}"
                );
            }
        }

        // Cross-check the shared vector file also asserted by scripts/test-provision-fused.py.
        let mut ok_count = 0_usize;
        let mut err_count = 0_usize;
        for line in include_str!("../../../scripts/support-email-vectors.txt").lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (kind, value) = line.split_once(':').expect("vector line has prefix");
            match kind {
                "ok" => {
                    assert_eq!(value.parse::<SupportEmail>().unwrap().as_str(), value);
                    ok_count += 1;
                }
                "err" => {
                    assert!(
                        value.parse::<SupportEmail>().is_err(),
                        "expected rejection for {value:?}"
                    );
                    err_count += 1;
                }
                other => panic!("unknown vector kind {other:?}"),
            }
        }
        assert!(ok_count > 0 && err_count > 0);
    }

    #[test]
    fn typical_and_worst_case_uris_match_verified_byte_budgets() {
        let email: SupportEmail = "support@satsaccepted.com".parse().unwrap();
        let typical = DiagnosticSnapshot {
            code: DiagnosticCode::HaltFreshness,
            fused: true,
            fw: Version::new(0, 0, 1),
            heap: Some(HeapStats {
                psram_free_kib: 14_200,
                psram_largest_kib: 12_000,
            }),
            mode: DeviceMode::Merchant,
            network: Some(Network::Mutinynet),
            peers: Some(1),
            sync_mins: Some(5),
            uptime_secs: 420,
        };
        let uri = typical.mailto_uri(&email);
        assert_eq!(
            uri,
            "mailto:support@satsaccepted.com?subject=Tender%20HALT_FRESHNESS&\
             body=v:0.0.1%0D%0Anet:mutinynet%0D%0Acode:HALT_FRESHNESS%0D%0Amode:till\
             %0D%0Afused:1%0D%0Async:5m%0D%0Apeers:1%0D%0Aup:420s%0D%0Apsram:14200k,12000k"
        );
        assert_eq!(uri.len(), 212);

        let max_email: SupportEmail = format!("{}@example.com", "a".repeat(52)).parse().unwrap();
        assert_eq!(max_email.as_str().len(), SUPPORT_EMAIL_MAX);
        let max_fw: Version = "99999.99999.99999".parse().unwrap();
        let worst = DiagnosticSnapshot {
            code: DiagnosticCode::HaltLeaseHeld { epoch: u32::MAX },
            fused: true,
            fw: max_fw,
            heap: Some(HeapStats {
                psram_free_kib: u32::MAX,
                psram_largest_kib: u32::MAX,
            }),
            mode: DeviceMode::Personal,
            network: Some(Network::Mutinynet),
            peers: Some(u8::MAX),
            sync_mins: Some(u32::MAX),
            uptime_secs: u32::MAX,
        };
        let worst_uri = worst.mailto_uri(&max_email);
        assert_eq!(worst_uri.len(), 320);
        assert!(worst_uri.len() <= URI_MAX);

        // Every code fits the 49-col footer even with 5-digit versions and `mutinynet`.
        for code in all_codes() {
            let snap = DiagnosticSnapshot { code, ..worst };
            let footer = snap.footer();
            assert!(
                footer.chars().count() <= SMALL_COLS,
                "footer overflow ({} > {SMALL_COLS}): {footer:?}",
                footer.chars().count()
            );
            let mut frame = Frame::new();
            let (scale, bot) = draw_support(&snap, &max_email, &mut frame);
            assert!(
                scale.is_some_and(|s| s >= 3),
                "scale={scale:?} code={code:?}"
            );
            assert!(bot <= button::ABOVE, "bottom {bot} > {}", button::ABOVE);
            assert_eq!(decode_qr(&frame), vec![snap.mailto_uri(&max_email)]);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn rfc6068_uri_bounds_footer_fit_and_qr_roundtrip(
            snap in arb_snapshot(),
            email in arb_email(),
        ) {
            let uri = snap.mailto_uri(&email);
            let prefix = format!("mailto:{}?subject=Tender%20", email.as_str());
            prop_assert!(uri.starts_with(&prefix), "uri={uri}");
            prop_assert_eq!(uri.matches('?').count(), 1);
            prop_assert_eq!(uri.matches("&body=").count(), 1);
            prop_assert!(uri.bytes().all(|b| matches!(b, 0x21..=0x7E)));
            let bytes = uri.as_bytes();
            for (i, &b) in bytes.iter().enumerate() {
                if b == b'%' {
                    let hi = bytes.get(i + 1).copied();
                    let lo = bytes.get(i + 2).copied();
                    prop_assert!(
                        hi.is_some_and(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F'))
                            && lo.is_some_and(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F')),
                        "invalid pct-encoding at {i} in {uri}"
                    );
                }
            }
            prop_assert!(uri.len() <= URI_MAX, "len {} > {URI_MAX}: {uri}", uri.len());

            let (first, second) = email_lines(&email);
            prop_assert!(first.chars().count() <= SMALL_COLS);
            if let Some(second) = second {
                prop_assert!(second.chars().count() <= SMALL_COLS);
            }
            let footer = snap.footer();
            prop_assert!(
                footer.chars().count() <= SMALL_COLS,
                "footer {} cols > {SMALL_COLS}: {footer}",
                footer.chars().count()
            );

            let mut frame = Frame::new();
            let (scale, bot) = draw_support(&snap, &email, &mut frame);
            prop_assert!(scale.is_some_and(|s| s >= 3), "scale={scale:?}");
            prop_assert!(bot <= button::ABOVE, "bot={bot} > {}", button::ABOVE);
            prop_assert_eq!(decode_qr(&frame), vec![uri]);
        }

        #[test]
        fn secret_and_financial_state_never_interfere_with_support_qr(
            seed_bytes_a in any::<[u8; 32]>(),
            seed_bytes_b in any::<[u8; 32]>(),
            spendable_a in any::<u64>(),
            spendable_b in any::<u64>(),
            pending_in_a in any::<u64>(),
            pending_in_b in any::<u64>(),
            pending_out_a in any::<u64>(),
            pending_out_b in any::<u64>(),
            pending_close_a in any::<u64>(),
            pending_close_b in any::<u64>(),
            held_sat_a in 1_u64..=10_000_000,
            held_sat_b in 1_u64..=10_000_000,
            uncounted_a in any::<bool>(),
            uncounted_b in any::<bool>(),
            ssid_a in "[a-z]{6,10}",
            ssid_b in "[a-z]{6,10}",
            pass_a in "[a-z]{8,12}",
            pass_b in "[a-z]{8,12}",
            pin_a in "[3-6]{6}",
            pin_b in "[3-6]{6}",
            store_suffix in "[a-f0-9]{12,16}",
        ) {
            let email: SupportEmail = "support@example.com".parse().unwrap();
            let vss_url = format!("https://vss-secret-{store_suffix}.invalid/vss");
            let store_id = format!("store-{store_suffix}-secret");
            let raw_halt_a = format!("starting on VSS store {store_id} at {vss_url}: raw leak");
            let raw_halt_b = "clean".to_owned();
            let ssid_text_a = format!("CafeWifi-{ssid_a}");
            let ssid_text_b = format!("OtherWifi-{ssid_b}");
            let pass_text_a = format!("SecretPass-{pass_a}");
            let pass_text_b = format!("OtherPass-{pass_b}");
            let creds_a = Credentials {
                ssid: ssid_text_a.parse::<Ssid>().unwrap(),
                password: pass_text_a.parse::<Password>().unwrap(),
            };
            let creds_b = Credentials {
                ssid: ssid_text_b.parse::<Ssid>().unwrap(),
                password: pass_text_b.parse::<Password>().unwrap(),
            };
            let entropy_a = Entropy::TwentyFour(seed_bytes_a);
            let entropy_b = Entropy::TwentyFour(seed_bytes_b);
            let phrase_a = tender_fw_seed::words::Phrase::from(&entropy_a);
            let phrase_head_a = phrase_a
                .words()
                .iter()
                .take(3)
                .map(|w| w.text())
                .collect::<Vec<_>>()
                .join(" ");
            let addr_a = Address::new("tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg", Network::Mutinynet).unwrap();
            let addr_b = Address::new("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", Network::Mutinynet).unwrap();
            let inv_a = made(Typed::try_from(Sats(10_000)).unwrap(), Route::Jit, NOW).unwrap();
            let inv_b = made(Typed::try_from(Sats(25_000)).unwrap(), Route::Channel, NOW).unwrap();
            let (inv_prefix_a, inv_body_a) = inv_a.uri_parts();
            let inv_text_a = format!("{inv_prefix_a}{inv_body_a}");
            let mut payment_hash_hex_a = String::with_capacity(64);
            for byte in inv_a.payment_hash().0 {
                let _ = write!(payment_hash_hex_a, "{byte:02x}");
            }
            let addr_text_a = addr_a.as_ref().to_owned();

            let diag = DiagnosticsContext {
                heap: Some(HeapStats {
                    psram_free_kib: 14_200,
                    psram_largest_kib: 12_000,
                }),
                uptime_secs: 777,
            };

            let build_running = |creds: Credentials,
                                 entropy: Entropy,
                                 pin_digits: &str,
                                 addr: Address,
                                 inv: crate::Invoice,
                                 readings: Readings| {
                // Feed Wi-Fi credentials, seed backup, PIN digits, address, and invoice through Model.
                let mut model = Model::new(
                    Some(Network::Mutinynet),
                    Report::Setup {
                        back: false,
                        filled: Some(crate::Filled {
                            credentials: creds,
                            reason: None,
                        }),
                        scan: Ok(tender_fw_wifi::Scan::default()),
                    },
                    NOW,
                );
                model.set_device_info(true, Some(email.clone()));
                model.pin_status(
                    crate::PinStatus::Set {
                        locked_for: Duration::ZERO,
                    },
                    Duration::ZERO,
                );
                let model = model.reported(
                    Report::Seed {
                        backup: Some(entropy),
                    },
                    NOW,
                );
                let model = model.reported(Report::Running(readings), NOW);
                // Type PIN digits on the PIN gate, then cancel back to Status.
                let (settings, _) = model.tapped(Button::Settings, NOW);
                let (pin_screen, _) = settings.tapped(Button::Pin, NOW);
                let pin_typed = pin_digits.chars().fold(pin_screen, |m, d| {
                    m.tapped(crate::Target::Key(crate::keyboard::Key::Char(d)), NOW).0
                });
                let (back_to_settings, _) = pin_typed.tapped(Button::Back, NOW);
                let (status, _) = back_to_settings.tapped(Button::Back, NOW);
                // Request and keep a Receive address in `Kept::Address`, then inspect an Invoice.
                let (amount, _) = status.tapped(Button::Receive, NOW);
                let (asking_addr, _) = amount.tapped(Button::Address, NOW);
                let (shown_addr, _) = asking_addr.answered(crate::Answer::Address(Ok(addr)), NOW);
                let (status_kept, _) = shown_addr.tapped(Button::Back, NOW);
                let (amount2, _) = status_kept.tapped(Button::Receive, NOW);
                let (typed_amt, _) =
                    amount2.tapped(crate::Target::Key(crate::keyboard::Key::Char('1')), NOW);
                let (asking_inv, req) = typed_amt.tapped(Button::Invoice, NOW);
                let ticket = match req {
                    Some(crate::Request::Invoice { ticket, .. }) => ticket,
                    other => panic!("expected invoice request, got {other:?}"),
                };
                let (shown_inv, _) = asking_inv.answered(
                    crate::Answer::Invoice {
                        invoice: Ok(inv),
                        ticket,
                    },
                    NOW,
                );
                shown_inv.tapped(Button::Back, NOW).0
            };

            let readings_a = Readings {
                held: PositiveSats::new(Sats(held_sat_a)),
                offline: false,
                peers: 2,
                pending: Pending {
                    closing: Some(crate::boundary::PendingClosing {
                        amount: Sats(pending_close_a),
                        held: Some(crate::boundary::ClosingHold::HighFees),
                    }),
                    incoming: Some(Sats(pending_in_a)),
                    sending: Some(Sats(pending_out_a)),
                },
                routing_paused: true,
                spendable: Sats(spendable_a),
                synced: Some(Time(NOW.0.saturating_sub(Duration::from_mins(5)))),
                uncounted: uncounted_a,
            };
            let readings_b = Readings {
                held: PositiveSats::new(Sats(held_sat_b)),
                offline: false,
                peers: 2,
                pending: Pending {
                    closing: Some(crate::boundary::PendingClosing {
                        amount: Sats(pending_close_b),
                        held: Some(crate::boundary::ClosingHold::TooSmall),
                    }),
                    incoming: Some(Sats(pending_in_b)),
                    sending: Some(Sats(pending_out_b)),
                },
                routing_paused: true,
                spendable: Sats(spendable_b),
                synced: Some(Time(NOW.0.saturating_sub(Duration::from_mins(5)))),
                uncounted: uncounted_b,
            };

            let running_a = build_running(creds_a, entropy_a, &pin_a, addr_a, inv_a, readings_a);
            let running_b = build_running(creds_b, entropy_b, &pin_b, addr_b, inv_b, readings_b);

            // Path 1: Running degraded-routing (`RgsRejected`) with `Kept::Address` live in the screen.
            let (rgs_a, _) = running_a
                .clone()
                .tapped_with(crate::Target::RoutingSupport, NOW, || diag);
            let (rgs_b, _) = running_b
                .clone()
                .tapped_with(crate::Target::RoutingSupport, NOW, || diag);
            let rgs_snap_a = rgs_a.support_snapshot().expect("running support modal opened");
            let rgs_snap_b = rgs_b.support_snapshot().expect("running support modal opened");
            let (rgs_uri_a, rgs_footer_a) = (rgs_snap_a.mailto_uri(&email), rgs_snap_a.footer());
            let (rgs_uri_b, rgs_footer_b) = (rgs_snap_b.mailto_uri(&email), rgs_snap_b.footer());
            prop_assert_eq!(&rgs_uri_a, &rgs_uri_b);
            prop_assert_eq!(&rgs_footer_a, &rgs_footer_b);

            // Path 2: Transition to `Phase::Halted` with raw error text containing VSS URL & store ID.
            let (halted_a, _) = running_a
                .reported(
                    Report::Halted {
                        error: raw_halt_a,
                        on: Halt::Freshness,
                        code: DiagnosticCode::HaltFreshness,
                    },
                    NOW,
                )
                .tapped_with(Button::Support, NOW, || diag);
            let (halted_b, _) = running_b
                .reported(
                    Report::Halted {
                        error: raw_halt_b,
                        on: Halt::Freshness,
                        code: DiagnosticCode::HaltFreshness,
                    },
                    NOW,
                )
                .tapped_with(Button::Support, NOW, || diag);
            let halt_snap_a = halted_a.support_snapshot().expect("halted support modal opened");
            let halt_snap_b = halted_b.support_snapshot().expect("halted support modal opened");
            let (halt_uri_a, halt_footer_a) = (halt_snap_a.mailto_uri(&email), halt_snap_a.footer());
            let (halt_uri_b, halt_footer_b) = (halt_snap_b.mailto_uri(&email), halt_snap_b.footer());
            prop_assert_eq!(&halt_uri_a, &halt_uri_b);
            prop_assert_eq!(&halt_footer_a, &halt_footer_b);

            // Distinct non-numeric secret canaries never appear in URI or footer on either path.
            for canary in [
                vss_url.as_str(),
                store_id.as_str(),
                ssid_text_a.as_str(),
                pass_text_a.as_str(),
                addr_text_a.as_str(),
                inv_text_a.as_str(),
                payment_hash_hex_a.as_str(),
                pin_a.as_str(),
                phrase_head_a.as_str(),
            ] {
                for text in [&rgs_uri_a, &rgs_footer_a, &halt_uri_a, &halt_footer_a] {
                    prop_assert!(!text.contains(canary), "leaked canary {canary:?} in {text}");
                }
            }
        }
    }

    fn email() -> SupportEmail {
        "support@example.com".parse().unwrap()
    }

    #[test]
    fn second_halt_while_support_open_filters_back_to_target() {
        let on_lease7 = Halt::lease_refused(Some(7));
        let mut halted = Model::new(
            Some(Network::Mutinynet),
            Report::Halted {
                code: on_lease7.into(),
                error: "lease held".to_owned(),
                on: on_lease7,
            },
            NOW,
        );
        halted.set_device_info(true, Some(email()));
        halted.pin_status(crate::PinStatus::Unset, Duration::ZERO);
        let confirmed = halted
            .tapped(Button::ForceTakeover, NOW)
            .0
            .ticked(Time(NOW.0 + crate::pay::CONFIRM_GUARD));
        let (support, req) = confirmed.tapped(Button::Support, NOW);
        assert_eq!(req, None);
        assert!(support.support_snapshot().is_some());

        // Same halt keeps Confirming on Back, and re-arms CONFIRM_GUARD (muted TakeOver).
        let same_halt = support.clone().reported(
            Report::Halted {
                code: on_lease7.into(),
                error: "lease held".to_owned(),
                on: on_lease7,
            },
            NOW,
        );
        let (returned, _) = same_halt.tapped(Button::Back, NOW);
        assert_eq!(
            crate::button::Bar::on(&returned),
            crate::button::Bar::Two(
                crate::button::Shown::Live(Button::Cancel),
                crate::button::Shown::Muted(Button::TakeOver),
            )
        );

        // Different halt drops Confirming so Back cannot restore an unoffered warning.
        for other in [
            Halt::lease_refused(Some(8)),
            Halt::StoreNotFound,
            Halt::Freshness,
        ] {
            let updated = support.clone().reported(
                Report::Halted {
                    code: other.into(),
                    error: "new halt".to_owned(),
                    on: other,
                },
                NOW,
            );
            assert!(updated.support_snapshot().is_some());
            let (returned, _) = updated.tapped(Button::Back, NOW);
            assert_eq!(
                crate::button::Bar::on(&returned),
                crate::button::Bar::on(&Model::new(
                    Some(Network::Mutinynet),
                    Report::Halted {
                        code: other.into(),
                        error: "new halt".to_owned(),
                        on: other,
                    },
                    NOW,
                ))
            );
        }
    }

    #[test]
    fn halted_support_advances_sync_age_and_freezes_while_open() {
        let synced_at = NOW;
        let halted_at = Time(NOW.0 + Duration::from_mins(5));
        let tapped_at = Time(NOW.0 + Duration::from_mins(185));
        let mut model = Model::new(
            Some(Network::Mutinynet),
            Report::Running(Readings {
                held: None,
                offline: false,
                peers: 3,
                pending: Pending {
                    closing: None,
                    incoming: None,
                    sending: None,
                },
                routing_paused: false,
                spendable: Sats(0),
                synced: Some(synced_at),
                uncounted: false,
            }),
            halted_at,
        );
        model.set_device_info(true, Some(email()));
        let halted = model.reported(
            Report::Halted {
                code: DiagnosticCode::HaltFailStop,
                error: "fail-stop".to_owned(),
                on: Halt::Other,
            },
            halted_at,
        );
        let (opened, _) = halted.tapped_with(Button::Support, tapped_at, || DiagnosticsContext {
            heap: None,
            uptime_secs: 11_100,
        });
        let snap = opened.support_snapshot().copied().expect("snapshot open");
        assert_eq!(snap.sync_mins, Some(185));
        assert_eq!(snap.peers, Some(3));
        assert_eq!(snap.code, DiagnosticCode::HaltFailStop);

        // Freeze-on-open: ticking 10 minutes later keeps snapshot & rendered screen identical.
        let later = opened
            .clone()
            .ticked(Time(tapped_at.0 + Duration::from_secs(600)));
        assert_eq!(later.support_snapshot().copied(), Some(snap));
        assert!(opened.same_shown(&later));

        // Halted before ever running reports sync:none and peers:none.
        let mut early = Model::new(
            None,
            Report::Halted {
                code: DiagnosticCode::HaltConfig,
                error: "no config".to_owned(),
                on: Halt::Config,
            },
            NOW,
        );
        early.set_device_info(false, Some(email()));
        let (early_open, _) = early.tapped(Button::Support, NOW);
        let early_snap = early_open.support_snapshot().copied().expect("open");
        assert_eq!(early_snap.sync_mins, None);
        assert_eq!(early_snap.peers, None);
        assert_eq!(early_snap.network, None);
    }

    #[test]
    fn support_back_preserves_halted_refusal_reasons_and_lock_downgrades_confirming() {
        let mut base = Model::new(
            Some(Network::Mutinynet),
            Report::Halted {
                code: DiagnosticCode::HaltStoreNotFound,
                error: "no store".to_owned(),
                on: Halt::StoreNotFound,
            },
            NOW,
        );
        base.set_device_info(true, Some(email()));
        base.pin_status(crate::PinStatus::Unset, Duration::ZERO);

        // Failed update refusal survives Support -> Back.
        let (asking_upd, _) = base.clone().tapped(Button::Update, NOW);
        let (failed_upd, _) = asking_upd.answered(
            crate::Answer::Update(crate::NoUpdate::Erase {
                reason: "flash".to_owned(),
            }),
            NOW,
        );
        let (opened, _) = failed_upd.clone().tapped(Button::Support, NOW);
        let (back, _) = opened.tapped(Button::Back, NOW);
        assert_eq!(back.phase, failed_upd.phase);

        // Failed setup refusal survives Support -> Back.
        let (asking_wifi, _) = base.clone().tapped(Button::Wifi, NOW);
        let (failed_wifi, _) = asking_wifi.answered(
            crate::Answer::Setup(crate::NoJoin::Store {
                reason: "nvs".to_owned(),
            }),
            NOW,
        );
        let (opened, _) = failed_wifi.clone().tapped(Button::Support, NOW);
        let (back, _) = opened.tapped(Button::Back, NOW);
        assert_eq!(back.phase, failed_wifi.phase);

        // Lock while Support opened from Confirming keeps Support open but downgrades Back to Idle.
        let mut pinned = base;
        pinned.pin_status(
            crate::PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            Duration::ZERO,
        );
        let (prompt, _) = pinned.tapped(Button::StartFreshStore, NOW);
        let checking = "123456".chars().fold(prompt, |m, d| {
            m.tapped(crate::Target::Key(crate::keyboard::Key::Char(d)), NOW)
                .0
        });
        let (confirming, _) = checking.answered(
            crate::Answer::PinVerified {
                outcome: crate::PinOutcome::Verified,
                ticket: crate::Ticket::default(),
            },
            NOW,
        );
        let (mut opened, _) = confirming.tapped(Button::Support, NOW);
        assert!(opened.support_snapshot().is_some());
        opened.lock_now();
        assert!(opened.support_snapshot().is_some());
        let (after_back, _) = opened.tapped(Button::Back, NOW);
        assert!(matches!(
            after_back.phase,
            crate::Phase::Halted {
                restart: crate::model::Restart::Idle,
                ..
            }
        ));
    }

    #[test]
    fn diy_default_hides_support_and_flip_qr_never_rotates_support_modal() {
        // Without support_email, neither halted TOGGLE nor routing_paused opens Support.
        let mut called = false;
        let halted_diy = Model::new(
            Some(Network::Mutinynet),
            Report::Halted {
                code: DiagnosticCode::HaltOther,
                error: "err".to_owned(),
                on: Halt::Other,
            },
            NOW,
        );
        assert_eq!(crate::Target::at(&halted_diy, TOGGLE.center()), None);
        let (after, req) = halted_diy.clone().tapped_with(Button::Support, NOW, || {
            called = true;
            DiagnosticsContext::default()
        });
        assert!(!called);
        assert_eq!(req, None);
        assert_eq!(after, halted_diy);

        // Running Support opens from routing_paused without PIN, preserves Kept, and is superseded by halt.
        let mut running = Model::new(
            Some(Network::Mutinynet),
            Report::Running(Readings {
                held: None,
                offline: false,
                peers: 1,
                pending: Pending {
                    closing: None,
                    incoming: None,
                    sending: None,
                },
                routing_paused: true,
                spendable: Sats(0),
                synced: Some(NOW),
                uncounted: false,
            }),
            NOW,
        );
        running.set_device_info(true, Some(email()));
        running.set_preferences(crate::Preferences {
            mode: DeviceMode::Merchant,
            qr: crate::QrOrientation::Flipped,
            ..crate::Preferences::default()
        });
        running.pin_status(
            crate::PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            Duration::ZERO,
        );
        let (opened, req) = running.tapped(crate::Target::RoutingSupport, NOW);
        assert_eq!(req, None);
        let snap = opened.support_snapshot().copied().expect("running support");
        assert_eq!(snap.code, DiagnosticCode::RgsRejected);

        // Even with Flip QR enabled in Shop Till mode, Support QR renders unrotated and decodes cleanly.
        let mut frame = Frame::new();
        crate::draw(&opened, &mut frame);
        assert_eq!(decode_qr(&frame), vec![snap.mailto_uri(&email())]);

        // Report::Halted supersedes Screen::Support immediately.
        let superseded = opened.reported(
            Report::Halted {
                code: DiagnosticCode::HaltFailStop,
                error: "fail-stop".to_owned(),
                on: Halt::Other,
            },
            NOW,
        );
        assert!(matches!(
            superseded.phase,
            crate::Phase::Halted {
                restart: crate::model::Restart::Idle,
                ..
            }
        ));
    }
}
