//! Spec 01, UI-only image and frame dumps: a frame as console text, run-length encoded RGB565 in
//! base64 lines between markers carrying the frame's name, length and checksum, and the decoder
//! that reads it back from a console's lines.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::frame::{Frame, PIXELS};

/// Every line of a dump starts with this.
const PREFIX: &str = "TENDER-FW-FRAME ";
const BEGIN: &str = "BEGIN";
const END: &str = "END";
/// A full frame as raw RGB565: the only length a dump may carry.
const BYTES: usize = PIXELS * 2;
/// Run-length bytes per text line: 96 characters of base64.
const LINE_BYTES: usize = 72;
/// One run: a big-endian count of 1 to 65,535 pixels, then the pixel.
const RUN_BYTES: usize = 4;
const LINE_RUNS: usize = LINE_BYTES / RUN_BYTES;
const BASE64_LINE_LEN: usize = LINE_BYTES / 3 * 4;
const CHECKSUM_CHUNK_PIXELS: usize = 256;
/// The most run bytes a frame can take, every run a single pixel.
const MAX_RUN_BYTES: usize = PIXELS * RUN_BYTES;

const _: () = assert!(LINE_BYTES.is_multiple_of(RUN_BYTES));
const _: () = assert!(LINE_BYTES.is_multiple_of(3));

/// The frame as console lines: a begin marker with `name`, which the decoder takes only if
/// `is_name`, its length in bytes and its CRC-32, the runs in base64, and an end marker.
pub fn encode<'a>(name: &'a str, frame: &'a Frame) -> impl Iterator<Item = String> + 'a {
    let begin = format!(
        "{PREFIX}{BEGIN} {name} {BYTES} {:08x}",
        checksum(frame.raw_pixels())
    );
    let mut runs = runs(frame.raw_pixels());
    let body = core::iter::from_fn(move || {
        let mut buf = [[0u8; RUN_BYTES]; LINE_RUNS];
        let mut filled = 0;
        for slot in &mut buf {
            let Some((count, pixel)) = runs.next() else {
                break;
            };
            let [count_high, count_low] = count.to_be_bytes();
            let [pixel_high, pixel_low] = pixel.to_be_bytes();
            *slot = [count_high, count_low, pixel_high, pixel_low];
            filled += 1;
        }
        let raw = buf.get(..filled)?.as_flattened();
        if raw.is_empty() {
            return None;
        }
        let mut line = String::with_capacity(PREFIX.len() + BASE64_LINE_LEN + 1);
        line.push_str(PREFIX);
        STANDARD.encode_string(raw, &mut line);
        Some(line)
    });
    core::iter::once(begin)
        .chain(body)
        .chain(core::iter::once(format!("{PREFIX}{END}")))
}

// Kept out of callers so its 512 B conversion buffer does not enlarge their stack frames.
#[inline(never)]
fn checksum(pixels: &[u16]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = [[0u8; 2]; CHECKSUM_CHUNK_PIXELS];
    let (chunks, rest) = pixels.as_chunks::<CHECKSUM_CHUNK_PIXELS>();
    for chunk in chunks {
        buf.iter_mut()
            .zip(chunk)
            .for_each(|(slot, pixel)| *slot = pixel.to_be_bytes());
        hasher.update(buf.as_flattened());
    }
    if let Some(dst) = buf.get_mut(..rest.len())
        && !dst.is_empty()
    {
        dst.iter_mut()
            .zip(rest)
            .for_each(|(slot, pixel)| *slot = pixel.to_be_bytes());
        hasher.update(dst.as_flattened());
    }
    hasher.finalize()
}

/// Consecutive equal pixels as `(count, pixel)`, each run at most `u16::MAX` long.
struct Runs<'a> {
    rest: &'a [u16],
}

impl Iterator for Runs<'_> {
    type Item = (u16, u16);

    fn next(&mut self) -> Option<Self::Item> {
        let (&pixel, tail) = self.rest.split_first()?;
        let max_tail = usize::from(u16::MAX) - 1;
        let probe = tail.get(..max_tail).unwrap_or(tail);
        let same = probe
            .iter()
            .position(|&other| other != pixel)
            .unwrap_or(probe.len());
        let count = same + 1;
        self.rest = self.rest.get(count..).unwrap_or_default();
        Some((u16::try_from(count).unwrap_or(u16::MAX), pixel))
    }
}

fn runs(pixels: &[u16]) -> Runs<'_> {
    Runs { rest: pixels }
}

/// A dump that could not be read back.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("body line {line} of the dump of {name} is not base64")]
    Base64 {
        name: String,
        line: usize,
        #[source]
        cause: base64::DecodeError,
    },
    #[error("the dump of {name} has checksum {found:08x}, its marker {expected:08x}")]
    Checksum {
        name: String,
        expected: u32,
        found: u32,
    },
    /// `next` is why the begin marker that cut it off failed too, if it did.
    #[error("the dump of {name} stopped before its end marker, at another's begin marker")]
    Cut {
        name: String,
        #[source]
        next: Option<Box<Error>>,
    },
    #[error("a begin marker without a name, length and checksum: {marker:?}")]
    Marker {
        marker: String,
        #[source]
        cause: Option<core::num::ParseIntError>,
    },
    #[error("a dump named {name:?}, not a word of letters, digits, '-' and '_'")]
    Name { name: String },
    #[error("the dump of {name} has more than {PIXELS} pixels")]
    Overrun { name: String },
    #[error("the dump of {name} has {run_bytes} run bytes, not whole runs")]
    PartRun { name: String, run_bytes: usize },
    #[error("the dump of {name} ended at {pixels} of {PIXELS} pixels")]
    Short { name: String, pixels: usize },
    #[error("the dump of {name} is {length} B, not a full frame's {BYTES} B")]
    WrongLength { name: String, length: usize },
    #[error("the dump of {name} has a run of zero pixels")]
    ZeroRun { name: String },
}

/// Whether `name` can name a dump, and so a file: a word of ASCII letters, digits, '-' and '_'.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Reads dumps out of a console's lines, one line at a time; other lines pass by.
#[derive(Debug, Default)]
pub enum Decoder {
    #[default]
    Idle,
    Reading {
        name: String,
        checksum: u32,
        runs: Vec<u8>,
        lines: usize,
    },
}

impl Decoder {
    /// Takes the next console line; returns a named frame, or why one failed, at its end marker,
    /// or at a begin marker that cuts it off.
    pub fn feed(&mut self, line: &str) -> Option<Result<(String, Frame), Error>> {
        let content = line.trim_end().strip_prefix(PREFIX)?;
        let state = core::mem::take(self);
        // Base64 has no spaces, so no body line starts with this.
        if let Some(fields) = content
            .strip_prefix(BEGIN)
            .and_then(|rest| rest.strip_prefix(' '))
        {
            let next = Self::begin(fields);
            let (next, failed) = match next {
                Ok(reading) => (reading, None),
                Err(error) => (Self::Idle, Some(error)),
            };
            *self = next;
            return match state {
                Self::Idle => failed.map(Err),
                Self::Reading { name, .. } => Some(Err(Error::Cut {
                    name,
                    next: failed.map(Box::new),
                })),
            };
        }
        match state {
            Self::Idle => None,
            Self::Reading {
                name,
                checksum,
                runs,
                ..
            } if content == END => Some(finish(name, checksum, &runs)),
            Self::Reading {
                name,
                checksum,
                mut runs,
                lines,
            } => {
                let mut scratch = [0u8; LINE_BYTES];
                let decoded = match STANDARD.decode_slice(content, &mut scratch) {
                    Ok(len) => {
                        let written = len.min(scratch.len());
                        if runs.len() + written > MAX_RUN_BYTES {
                            return Some(Err(Error::Overrun { name }));
                        }
                        runs.extend(scratch.iter().take(written).copied());
                        Ok(())
                    }
                    Err(base64::DecodeSliceError::DecodeError(cause)) => Err(cause),
                    Err(base64::DecodeSliceError::OutputSliceTooSmall) => {
                        match STANDARD.decode(content) {
                            Err(cause) => Err(cause),
                            Ok(bytes) if runs.len() + bytes.len() > MAX_RUN_BYTES => {
                                return Some(Err(Error::Overrun { name }));
                            }
                            Ok(bytes) => {
                                runs.extend_from_slice(&bytes);
                                Ok(())
                            }
                        }
                    }
                };
                if let Err(cause) = decoded {
                    Some(Err(Error::Base64 {
                        name,
                        line: lines + 1,
                        cause,
                    }))
                } else {
                    *self = Self::Reading {
                        name,
                        checksum,
                        runs,
                        lines: lines + 1,
                    };
                    None
                }
            }
        }
    }

    /// The reading state for a begin marker's fields: name, length and checksum.
    fn begin(fields: &str) -> Result<Self, Error> {
        let malformed = |cause| Error::Marker {
            marker: fields.to_owned(),
            cause,
        };
        let mut words = fields.split_whitespace();
        let (Some(name), Some(length), Some(checksum), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(malformed(None));
        };
        if !is_name(name) {
            return Err(Error::Name {
                name: name.to_owned(),
            });
        }
        let length = length
            .parse::<usize>()
            .map_err(|cause| malformed(Some(cause)))?;
        let checksum = u32::from_str_radix(checksum, 16).map_err(|cause| malformed(Some(cause)))?;
        if length != BYTES {
            return Err(Error::WrongLength {
                name: name.to_owned(),
                length,
            });
        }
        Ok(Self::Reading {
            name: name.to_owned(),
            checksum,
            runs: Vec::new(),
            lines: 0,
        })
    }
}

fn finish(name: String, expected: u32, bytes: &[u8]) -> Result<(String, Frame), Error> {
    let (runs, rest) = bytes.as_chunks::<RUN_BYTES>();
    if !rest.is_empty() {
        return Err(Error::PartRun {
            name,
            run_bytes: bytes.len(),
        });
    }
    let mut pixels = vec![0u16; PIXELS];
    let mut tail = pixels.as_mut_slice();
    for &[count_high, count_low, pixel_high, pixel_low] in runs {
        let count = usize::from(u16::from_be_bytes([count_high, count_low]));
        if count == 0 {
            return Err(Error::ZeroRun { name });
        }
        let Some((head, next)) = tail.split_at_mut_checked(count) else {
            return Err(Error::Overrun { name });
        };
        head.fill(u16::from_be_bytes([pixel_high, pixel_low]));
        tail = next;
    }
    if !tail.is_empty() {
        return Err(Error::Short {
            name,
            pixels: PIXELS - tail.len(),
        });
    }
    let found = checksum(&pixels);
    if found != expected {
        return Err(Error::Checksum {
            name,
            expected,
            found,
        });
    }
    match Frame::try_from(pixels) {
        Ok(frame) => Ok((name, frame)),
        Err(pixels) => Err(Error::Short {
            name,
            pixels: pixels.len(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{draw, samples};

    fn sample_frame() -> Frame {
        let mut frame = Frame::new();
        draw(&samples()[1].model, &mut frame);
        frame
    }

    fn decode<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Result<(String, Frame), Error>> {
        let mut decoder = Decoder::default();
        lines
            .into_iter()
            .filter_map(|line| decoder.feed(line))
            .collect()
    }

    #[test]
    fn a_dump_reads_back_as_the_frame() {
        let frame = sample_frame();
        let lines: Vec<String> = encode("status-running", &frame).collect();
        assert_eq!(
            decode(lines.iter().map(String::as_str)),
            [Ok(("status-running".to_owned(), frame))]
        );
    }

    #[test]
    fn log_lines_and_carriage_returns_around_a_dump_change_nothing() {
        let frame = sample_frame();
        let lines: Vec<String> = encode("x", &frame)
            .flat_map(|line| [format!("{line}\r"), "I (42) other: a log line".to_owned()])
            .collect();
        assert_eq!(
            decode(lines.iter().map(String::as_str)),
            [Ok(("x".to_owned(), frame))]
        );
    }

    #[test]
    fn runs_longer_than_a_count_split() {
        let frame = Frame::new();
        let runs: Vec<_> = runs(frame.raw_pixels()).map(|(count, _)| count).collect();
        assert_eq!(runs, [u16::MAX, u16::MAX, 22_530]);
    }

    #[test]
    fn a_wrong_length_is_refused_at_the_marker() {
        assert_eq!(
            decode([format!("{PREFIX}BEGIN x 1000000000 00000000").as_str()]),
            [Err(Error::WrongLength {
                name: "x".to_owned(),
                length: 1_000_000_000
            })]
        );
    }

    #[test]
    fn a_changed_pixel_fails_the_checksum() {
        let lines: Vec<String> = encode("x", &sample_frame()).collect();
        let tampered: Vec<String> = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let body = line
                    .strip_prefix(PREFIX)
                    .and_then(|body| STANDARD.decode(body).ok());
                match (index, body) {
                    (1, Some(mut runs)) => {
                        if let Some(pixel_low) = runs.get_mut(3) {
                            *pixel_low ^= 1;
                        }
                        format!("{PREFIX}{}", STANDARD.encode(runs))
                    }
                    _ => line.clone(),
                }
            })
            .collect();
        assert!(matches!(
            decode(tampered.iter().map(String::as_str)).as_slice(),
            [Err(Error::Checksum { .. })]
        ));
    }

    #[test]
    fn a_dump_cut_off_by_the_next_is_reported() {
        let frame = sample_frame();
        let first: Vec<String> = encode("first", &frame).take(3).collect();
        let second: Vec<String> = encode("second", &frame).collect();
        assert_eq!(
            decode(first.iter().chain(&second).map(String::as_str)),
            [
                Err(Error::Cut {
                    name: "first".to_owned(),
                    next: None
                }),
                Ok(("second".to_owned(), frame))
            ]
        );
    }

    #[test]
    fn a_dump_cut_off_by_a_bad_marker_reports_both() {
        let first: Vec<String> = encode("first", &sample_frame()).take(3).collect();
        let bad = format!("{PREFIX}BEGIN ../x {BYTES} 00000000");
        assert_eq!(
            decode(first.iter().map(String::as_str).chain([bad.as_str()])),
            [Err(Error::Cut {
                name: "first".to_owned(),
                next: Some(Box::new(Error::Name {
                    name: "../x".to_owned()
                }))
            })]
        );
    }

    #[test]
    fn names_that_are_not_plain_words_are_refused() {
        assert!(
            ["../x", "/etc/x", "a.b", ""]
                .iter()
                .all(|name| !is_name(name))
                && samples().iter().all(|sample| is_name(sample.name))
        );
    }

    #[test]
    fn a_dump_too_short_is_refused() {
        let lines: Vec<String> = encode("x", &sample_frame()).collect();
        let short: Vec<&str> = lines
            .iter()
            .take(1)
            .chain(lines.last())
            .map(String::as_str)
            .collect();
        assert!(matches!(
            decode(short).as_slice(),
            [Err(Error::Short { .. })]
        ));
    }

    #[test]
    fn chunked_checksum_matches_byte_by_byte_crc32() {
        let naive = |pixels: &[u16]| {
            pixels
                .iter()
                .fold(crc32fast::Hasher::new(), |mut hasher, pixel| {
                    hasher.update(&pixel.to_be_bytes());
                    hasher
                })
                .finalize()
        };
        for len in [0, 1, 7, 255, 256, 257, 513, PIXELS] {
            let pixels: Vec<u16> = (0..len)
                .map(|i| u16::try_from((i.wrapping_mul(2_654_435_761) >> 16) & 0xffff).unwrap())
                .collect();
            assert_eq!(checksum(&pixels), naive(&pixels), "len={len}");
        }
        assert_eq!(
            checksum(sample_frame().raw_pixels()),
            naive(sample_frame().raw_pixels())
        );
    }

    #[test]
    fn worst_case_checkerboard_round_trips() {
        let pixels: Vec<u16> = (0..PIXELS)
            .map(|i| {
                let x = i % (crate::WIDTH as usize);
                let y = i / (crate::WIDTH as usize);
                if (x + y).is_multiple_of(2) {
                    0xffff
                } else {
                    0x0000
                }
            })
            .collect();
        let frame = Frame::try_from(pixels).unwrap();
        let lines: Vec<String> = encode("checker", &frame).collect();
        assert_eq!(
            decode(lines.iter().map(String::as_str)),
            [Ok(("checker".to_owned(), frame))]
        );
    }

    #[test]
    fn malformed_runs_and_long_body_lines_are_handled() {
        let frame = Frame::new();
        let expected = checksum(frame.raw_pixels());
        let begin = format!("{PREFIX}{BEGIN} x {BYTES} {expected:08x}");
        let end = format!("{PREFIX}{END}");

        let zero = format!("{PREFIX}{}", STANDARD.encode([0, 0, 0, 0]));
        assert_eq!(
            decode([begin.as_str(), zero.as_str(), end.as_str()]),
            [Err(Error::ZeroRun {
                name: "x".to_owned()
            })]
        );

        let part = format!("{PREFIX}{}", STANDARD.encode([0, 1, 0]));
        assert_eq!(
            decode([begin.as_str(), part.as_str(), end.as_str()]),
            [Err(Error::PartRun {
                name: "x".to_owned(),
                run_bytes: 3
            })]
        );

        let over = format!(
            "{PREFIX}{}",
            STANDARD.encode([0xff, 0xff, 0, 0, 0xff, 0xff, 0, 0, 0xff, 0xff, 0, 0])
        );
        assert_eq!(
            decode([begin.as_str(), over.as_str(), end.as_str()]),
            [Err(Error::Overrun {
                name: "x".to_owned()
            })]
        );

        let mut long_runs = Vec::new();
        for _ in 0..32 {
            long_runs.extend_from_slice(&[0, 1, 0, 0]);
        }
        let rem = PIXELS - 32 - 2 * usize::from(u16::MAX);
        for count in [u16::MAX, u16::MAX, u16::try_from(rem).unwrap()] {
            let [hi, lo] = count.to_be_bytes();
            long_runs.extend_from_slice(&[hi, lo, 0, 0]);
        }
        let long_line = format!("{PREFIX}{}", STANDARD.encode(&long_runs));
        assert!(long_line.len() > PREFIX.len() + 128);
        assert_eq!(
            decode([begin.as_str(), long_line.as_str(), end.as_str()]),
            [Ok(("x".to_owned(), frame))]
        );
    }
}
