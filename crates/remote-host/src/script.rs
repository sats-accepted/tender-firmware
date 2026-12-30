//! Spec 05, The host program: the steps a script or stdin names, one a line.

use core::str::FromStr;
use core::time::Duration;
use std::path::PathBuf;

use tender_fw_remote::ScanChunk;
use tender_fw_ui::{HEIGHT, Point, ScanText, ScanTextError, WIDTH};

/// The most bytes of one script line, its line feed aside.
pub const SCRIPT_LINE_MAX: usize = 2096;

/// Where a wait starts looking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Since {
    /// A byte of the log.
    At(u64),
    /// Where the log ended when the last tap, shot, scan or reset went out, or at the run's start.
    LastSent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// A line that names no step, which fails as one.
    Bad(BadStep),
    Reset,
    /// A payload's chunks, never none.
    Scan(Vec<ScanChunk>),
    Shot(PathBuf),
    /// A point on the panel.
    Tap(Point),
    Wait {
        deadline: Duration,
        from: Since,
        needle: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BadStep {
    #[error("the script ended inside {line:?}, before its line feed")]
    Cut { line: String },
    #[error("a script line longer than {SCRIPT_LINE_MAX} B")]
    Long,
    #[error("{word:?} is no number")]
    Number {
        word: String,
        #[source]
        source: core::num::ParseIntError,
    },
    #[error("the point {x} {y} is off the {WIDTH}x{HEIGHT} panel")]
    OffPanel { x: u32, y: u32 },
    #[error("byte {at} of the `scan` payload is a space or not printable ASCII")]
    ScanByte { at: usize },
    #[error("the `scan` payload")]
    ScanSize(#[source] ScanTextError),
    #[error(
        "{line:?} is none of `tap <x> <y>`, `shot <png>`, `scan <text>`, \
         `wait <seconds> <from|-> <text>` and `reset`"
    )]
    Unknown { line: String },
}

impl Step {
    /// What a report calls the step.
    #[must_use]
    pub const fn verb(&self) -> &'static str {
        match self {
            Self::Bad(_) => "line",
            Self::Reset => "reset",
            Self::Scan(_) => "scan",
            Self::Shot(_) => "shot",
            Self::Tap(_) => "tap",
            Self::Wait { .. } => "wait",
        }
    }
}

fn number<T: FromStr<Err = core::num::ParseIntError>>(word: &str) -> Result<T, BadStep> {
    word.parse().map_err(|source| BadStep::Number {
        word: word.to_owned(),
        source,
    })
}

fn scan(payload: &str) -> Result<Vec<ScanChunk>, BadStep> {
    let text = ScanText::new(payload).map_err(BadStep::ScanSize)?;
    ScanChunk::split(text.as_str()).ok_or_else(|| BadStep::ScanByte {
        at: payload.bytes().take_while(u8::is_ascii_graphic).count(),
    })
}

impl FromStr for Step {
    type Err = BadStep;

    fn from_str(line: &str) -> Result<Self, BadStep> {
        let unknown = || BadStep::Unknown {
            line: line.to_owned(),
        };
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        match verb {
            "reset" if rest.is_empty() => Ok(Self::Reset),
            "scan" => scan(rest).map(Self::Scan),
            "shot" if !rest.is_empty() => Ok(Self::Shot(PathBuf::from(rest))),
            "tap" => {
                let (x, y) = rest.split_once(' ').ok_or_else(unknown)?;
                let (x, y): (u32, u32) = (number(x)?, number(y)?);
                if x >= WIDTH || y >= HEIGHT {
                    return Err(BadStep::OffPanel { x, y });
                }
                Ok(Self::Tap(Point::new(x.cast_signed(), y.cast_signed())))
            }
            "wait" => {
                let mut words = rest.splitn(3, ' ');
                let (Some(seconds), Some(from), Some(needle)) =
                    (words.next(), words.next(), words.next())
                else {
                    return Err(unknown());
                };
                if needle.is_empty() {
                    return Err(unknown());
                }
                Ok(Self::Wait {
                    deadline: Duration::from_secs(u64::from(number::<u32>(seconds)?)),
                    from: match from {
                        "-" => Since::LastSent,
                        at => Since::At(number(at)?),
                    },
                    needle: needle.to_owned(),
                })
            }
            _ => Err(unknown()),
        }
    }
}

/// The script's lines as they are read, giving a step for each but an empty one or a `#` comment.
#[derive(Debug, Default)]
pub struct Script {
    ended: bool,
    held: Vec<u8>,
    /// Bytes before `offset` are consumed.
    offset: usize,
    /// Dropping the rest of an overlong line.
    skipping: bool,
}

impl Script {
    /// Takes more of the script. No more is wanted while [`Self::step`] gives steps.
    pub fn push(&mut self, bytes: &[u8]) {
        self.held.extend_from_slice(bytes);
    }

    /// The script is over, so a line still held never ended.
    pub const fn end(&mut self) {
        self.ended = true;
    }

    #[must_use]
    pub const fn ended(&self) -> bool {
        self.ended
    }

    fn consume(&mut self, count: usize) {
        self.offset = self.offset.saturating_add(count).min(self.held.len());
        if self.offset == self.held.len() {
            self.held.clear();
            self.offset = 0;
        } else if self.offset >= self.held.len() / 2 {
            self.held.drain(..self.offset);
            self.offset = 0;
        }
    }

    /// The next step among the lines held.
    pub fn step(&mut self) -> Option<Step> {
        loop {
            let rest = self.held.get(self.offset..).unwrap_or_default();
            let end = rest.iter().position(|&byte| byte == b'\n');
            let length = end.unwrap_or(rest.len());
            if self.skipping {
                self.consume(end.map_or(length, |end| end + 1));
                self.skipping = end.is_none();
                if self.skipping {
                    return None;
                }
                continue;
            }
            if length > SCRIPT_LINE_MAX {
                self.skipping = true;
                return Some(Step::Bad(BadStep::Long));
            }
            if end.is_none() && !(self.ended && length > 0) {
                return None;
            }
            let consumed = end.map_or(length, |end| end + 1);
            let raw = rest.get(..consumed).unwrap_or_default();
            let parsed = {
                let line = String::from_utf8_lossy(raw);
                // Cut, `tap 240 445` reads as a tap elsewhere.
                if end.is_none() {
                    Some(Step::Bad(BadStep::Cut {
                        line: line.into_owned(),
                    }))
                } else {
                    let line = line.trim_end_matches(['\n', '\r']);
                    (!line.is_empty() && !line.starts_with('#'))
                        .then(|| line.parse().unwrap_or_else(Step::Bad))
                }
            };
            self.consume(consumed);
            if let Some(step) = parsed {
                return Some(step);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(script: &[u8]) -> Vec<Step> {
        let mut read = Script::default();
        read.push(script);
        read.end();
        core::iter::from_fn(|| read.step()).collect()
    }

    #[test]
    fn each_step_is_read() {
        assert_eq!(
            steps(
                b"# a test\n\ntap 319 479\r\nshot a b.png\nwait 30 - a  line: \nwait 0 7 x\nreset\n"
            ),
            [
                Step::Tap(Point::new(319, 479)),
                Step::Shot(PathBuf::from("a b.png")),
                Step::Wait {
                    deadline: Duration::from_secs(30),
                    from: Since::LastSent,
                    needle: "a  line: ".to_owned()
                },
                Step::Wait {
                    deadline: Duration::ZERO,
                    from: Since::At(7),
                    needle: "x".to_owned()
                },
                Step::Reset,
            ]
        );
    }

    #[test]
    fn a_point_off_the_panel_is_never_a_step_to_send() {
        assert_eq!(
            steps(b"tap 320 0\ntap 0 480\n"),
            [
                Step::Bad(BadStep::OffPanel { x: 320, y: 0 }),
                Step::Bad(BadStep::OffPanel { x: 0, y: 480 })
            ]
        );
    }

    #[test]
    fn other_lines_fail() {
        let found: Vec<bool> =
            steps(b"tap 1\ntap a 1\nshot\nwait 1 -\nwait 1 - \nreset now\nhold\n")
                .into_iter()
                .map(|step| matches!(step, Step::Bad(_)))
                .collect();
        assert_eq!(found, [true; 7]);
    }

    #[test]
    fn a_scan_is_split_into_chunks_of_24_bytes() {
        let lengths =
            |length: usize| match steps(format!("scan {}\n", "a".repeat(length)).as_bytes())
                .as_slice()
            {
                [Step::Scan(chunks)] => {
                    Ok(chunks.iter().map(|chunk| chunk.as_str().len()).collect())
                }
                [Step::Bad(bad)] => Err(bad.clone()),
                other => panic!("{other:?}"),
            };
        assert_eq!(lengths(1), Ok(vec![1]));
        assert_eq!(lengths(24), Ok(vec![24]));
        assert_eq!(lengths(25), Ok(vec![24, 1]));
        let most: Vec<usize> = lengths(2048).unwrap();
        assert_eq!((most.len(), most.iter().sum::<usize>()), (86, 2048));
        assert_eq!(lengths(0), Err(BadStep::ScanSize(ScanTextError::Empty)));
        assert_eq!(
            lengths(2049),
            Err(BadStep::ScanSize(ScanTextError::TooLong { len: 2049 }))
        );
    }

    #[test]
    fn a_scan_of_a_byte_no_chunk_takes_is_no_step() {
        assert_eq!(
            steps("scan a b\nscan a\té\nscan ab\u{e9}\n".as_bytes()),
            [1, 1, 2].map(|at| Step::Bad(BadStep::ScanByte { at }))
        );
    }

    #[test]
    fn a_line_is_a_step_only_once_it_ends() {
        let mut script = Script::default();
        script.push(b"res");
        assert_eq!(script.step(), None);
        script.push(b"et\n");
        assert_eq!(script.step(), Some(Step::Reset));
    }

    #[test]
    fn a_last_line_without_its_line_feed_is_no_step() {
        let cut = |line: &str| {
            Step::Bad(BadStep::Cut {
                line: line.to_owned(),
            })
        };
        assert_eq!(
            steps(b"reset\ntap 240 44"),
            [Step::Reset, cut("tap 240 44")]
        );
        assert_eq!(steps(b"reset"), [cut("reset")]);
    }

    #[test]
    fn an_overlong_line_fails_once_and_holds_nothing_of_it() {
        let mut script = Script::default();
        script.push(&[b'a'; SCRIPT_LINE_MAX + 1]);
        assert_eq!(script.step(), Some(Step::Bad(BadStep::Long)));
        assert_eq!(script.step(), None);
        script.push(&[b'a'; 5000]);
        assert_eq!(script.step(), None);
        assert_eq!(script.held.len(), 0);
        script.push(b"a\nreset\n");
        assert_eq!(script.step(), Some(Step::Reset));
    }

    #[test]
    fn ten_thousand_lines_parse_in_order_and_release_buffer() {
        let mut input = Vec::with_capacity(200_000);
        for i in 0..10_000u32 {
            let line = match i % 4 {
                0 => format!("tap {} {}\n", i % WIDTH, i % HEIGHT),
                1 => format!("wait 30 - needle-{i}\n"),
                2 => format!("shot frame-{i}.png\n"),
                _ => "# comment\n".to_owned(),
            };
            input.extend_from_slice(line.as_bytes());
        }
        let mut script = Script::default();
        script.push(&input);
        script.end();
        let steps: Vec<Step> = core::iter::from_fn(|| script.step()).collect();
        assert_eq!(steps.len(), 7_500);
        assert_eq!(script.held.len(), 0);
        assert_eq!(script.offset, 0);
        assert_eq!(steps.first(), Some(&Step::Tap(Point::new(0, 0))));
        assert_eq!(
            steps.last(),
            Some(&Step::Shot(PathBuf::from("frame-9998.png")))
        );
    }
}
