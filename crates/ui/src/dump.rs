//! Spec 01, the iteration loop: a frame as console text, run-length encoded RGB565 in base64
//! lines between markers carrying the frame's name, length and checksum, and the decoder that
//! reads it back from a console's lines.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::pixelcolor::raw::{RawData, RawU16};

use crate::frame::{Frame, PIXELS};

/// Every line of a dump starts with this, so the decoder can pick them out of a log.
const PREFIX: &str = "EMLIT-FRAME ";
const BEGIN: &str = "BEGIN";
const END: &str = "END";
/// A full frame as raw RGB565: the only length a dump may carry.
pub const BYTES: usize = PIXELS * 2;
/// Run-length bytes per text line: 96 characters of base64.
const LINE_BYTES: usize = 72;
/// One run: a big-endian count of 1 to 65,535 pixels, then the pixel.
const RUN_BYTES: usize = 4;
/// The most run bytes a frame can take, every run a single pixel.
const MAX_RUN_BYTES: usize = PIXELS * RUN_BYTES;

/// The frame as console lines: a begin marker with `name`, which the decoder takes only if
/// [`is_name`], its length in bytes and its CRC-32, the runs in base64, and an end marker.
pub fn encode<'a>(name: &'a str, frame: &'a Frame) -> impl Iterator<Item = String> + 'a {
    let begin = format!(
        "{PREFIX}{BEGIN} {name} {BYTES} {:08x}",
        checksum(frame.pixels())
    );
    let mut bytes = runs(frame.pixels()).flat_map(|(count, pixel)| {
        let [count_high, count_low] = count.to_be_bytes();
        let [pixel_high, pixel_low] = raw(pixel).to_be_bytes();
        [count_high, count_low, pixel_high, pixel_low]
    });
    let body = core::iter::from_fn(move || {
        let line: Vec<u8> = bytes.by_ref().take(LINE_BYTES).collect();
        (!line.is_empty()).then(|| format!("{PREFIX}{}", STANDARD.encode(line)))
    });
    core::iter::once(begin)
        .chain(body)
        .chain(core::iter::once(format!("{PREFIX}{END}")))
}

fn raw(pixel: Rgb565) -> u16 {
    RawU16::from(pixel).into_inner()
}

fn checksum(pixels: &[Rgb565]) -> u32 {
    pixels
        .iter()
        .fold(crc32fast::Hasher::new(), |mut hasher, pixel| {
            hasher.update(&raw(*pixel).to_be_bytes());
            hasher
        })
        .finalize()
}

/// Consecutive equal pixels as (count, pixel), each run at most `u16::MAX` long.
fn runs(pixels: &[Rgb565]) -> impl Iterator<Item = (u16, Rgb565)> + '_ {
    pixels
        .chunk_by(|a, b| a == b)
        .flat_map(|run| run.chunks(usize::from(u16::MAX)))
        .filter_map(|run| Some((u16::try_from(run.len()).ok()?, *run.first()?)))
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
pub fn is_name(name: &str) -> bool {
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
            } => match STANDARD.decode(content) {
                Err(cause) => Some(Err(Error::Base64 {
                    name,
                    line: lines + 1,
                    cause,
                })),
                Ok(bytes) if runs.len() + bytes.len() > MAX_RUN_BYTES => {
                    Some(Err(Error::Overrun { name }))
                }
                Ok(bytes) => {
                    runs.extend(bytes);
                    *self = Self::Reading {
                        name,
                        checksum,
                        runs,
                        lines: lines + 1,
                    };
                    None
                }
            },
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
    let pixels = runs.iter().try_fold(
        Vec::with_capacity(PIXELS),
        |mut pixels, &[count_high, count_low, pixel_high, pixel_low]| {
            let count = usize::from(u16::from_be_bytes([count_high, count_low]));
            let pixel = Rgb565::from(RawU16::new(u16::from_be_bytes([pixel_high, pixel_low])));
            match count {
                0 => Err(Error::ZeroRun { name: name.clone() }),
                _ if pixels.len() + count > PIXELS => Err(Error::Overrun { name: name.clone() }),
                _ => {
                    pixels.extend(core::iter::repeat_n(pixel, count));
                    Ok(pixels)
                }
            }
        },
    )?;
    if pixels.len() != PIXELS {
        return Err(Error::Short {
            name,
            pixels: pixels.len(),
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
    Frame::try_from(pixels)
        .map(|frame| (name.clone(), frame))
        .map_err(|pixels| Error::Short {
            name,
            pixels: pixels.len(),
        })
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
        let runs: Vec<_> = runs(frame.pixels()).map(|(count, _)| count).collect();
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
}
