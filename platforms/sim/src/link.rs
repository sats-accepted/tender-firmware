//! Specs 01 and 05: the messages between the simulator's supervisor and its board child, each a
//! little-endian length, a tag and a body over their socket pair.

use std::io::{self, Read};

use tender_fw_remote::{Answer, Ask, Id, Reply, Tap};
use tender_fw_ui::{
    Battery, BatteryPercent, ChargeState, Frame, PIXELS, Point, SCAN_TEXT_MAX, ScanText,
};

use crate::ui_loop::Control;

/// The longest body: a frame's pixels and what goes with them.
pub const BODY_MAX: usize = PIXELS * 2 + 16;
/// The longest log line carried, the rest cut off and marked.
pub const LOG_MAX: usize = 4_096;
const CUT: &str = " [cut]";
const HEAD: usize = 5;
const _: () = assert!(SCAN_TEXT_MAX + 16 <= BODY_MAX);

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("the other end closed the link")]
    Closed,
    #[error("reading from the link")]
    Io(#[source] io::Error),
    #[error("a {what} that does not decode, in a message of tag {tag}")]
    Malformed { tag: u8, what: &'static str },
    #[error("a message body of {length} B, more than {BODY_MAX}")]
    Oversized { length: usize },
    #[error("an unknown message tag {tag}")]
    Tag { tag: u8 },
}

/// What the supervisor sends the board.
#[derive(Debug, Eq, PartialEq)]
pub enum ToChild {
    Ask(Ask),
    Control(Control),
}

/// What the board sends the supervisor.
#[derive(Debug, Eq, PartialEq)]
pub enum ToParent {
    Answer {
        answer: Answer,
        /// The board restarts once this is written.
        then_reboot: bool,
    },
    Frame {
        asleep: bool,
        camera: bool,
        /// Little-endian RGB565, row by row.
        rgb565: Vec<u8>,
    },
    Log(String),
    /// The board asks to be restarted, and does nothing more.
    Restart,
}

mod tag {
    pub const ASK_SCAN: u8 = 1;
    pub const ASK_SHOT: u8 = 2;
    pub const ASK_TAP: u8 = 3;
    pub const BATTERY: u8 = 4;
    pub const DISCONNECT: u8 = 5;
    pub const POINTER: u8 = 6;
    pub const REBOOT: u8 = 7;
    pub const SCAN: u8 = 8;
    pub const SLEEP: u8 = 9;
    pub const WAKE: u8 = 10;
    pub const WIPE: u8 = 11;

    pub const FRAME: u8 = 32;
    pub const LOG: u8 = 33;
    pub const REPLY: u8 = 34;
    pub const RESTART: u8 = 35;
    pub const SHOT: u8 = 36;
}

fn message(tag: u8, body: &[&[u8]]) -> Vec<u8> {
    let length: usize = body.iter().map(|part| part.len()).sum();
    let mut message = Vec::with_capacity(HEAD + length);
    // Every encoder stays under BODY_MAX, and the reader refuses what does not.
    message.extend_from_slice(&u32::try_from(length).unwrap_or(u32::MAX).to_le_bytes());
    message.push(tag);
    for part in body {
        message.extend_from_slice(part);
    }
    message
}

fn point_bytes(point: Point) -> [u8; 8] {
    let mut bytes = [0; 8];
    let (x, y) = bytes.split_at_mut(4);
    x.copy_from_slice(&point.x.to_le_bytes());
    y.copy_from_slice(&point.y.to_le_bytes());
    bytes
}

const fn charge_code(charge: ChargeState) -> u8 {
    match charge {
        ChargeState::Charging => 0,
        ChargeState::Discharging => 1,
        ChargeState::Full => 2,
        ChargeState::Idle => 3,
    }
}

fn control(control: &Control) -> Vec<u8> {
    match control {
        Control::Battery(None) => message(tag::BATTERY, &[]),
        Control::Battery(Some(battery)) => {
            let percent = battery.percent.map_or(u8::MAX, BatteryPercent::get);
            message(tag::BATTERY, &[&[charge_code(battery.charge), percent]])
        }
        Control::Disconnect { client } => message(tag::DISCONNECT, &[&client.to_le_bytes()]),
        Control::Pointer { client, point } => {
            let point = point.map(point_bytes);
            message(
                tag::POINTER,
                &[
                    &client.to_le_bytes(),
                    point.as_ref().map_or(&[], |point| point.as_slice()),
                ],
            )
        }
        Control::Reboot => message(tag::REBOOT, &[]),
        Control::Scan(text) => message(tag::SCAN, &[text.as_str().as_bytes()]),
        Control::Sleep => message(tag::SLEEP, &[]),
        Control::Wake => message(tag::WAKE, &[]),
        Control::Wipe => message(tag::WIPE, &[]),
    }
}

impl ToChild {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Ask(Ask::Scan { id, text }) => message(
                tag::ASK_SCAN,
                &[&id.0.to_le_bytes(), text.as_str().as_bytes()],
            ),
            // The frame is an empty buffer, which the board makes its own.
            Self::Ask(Ask::Shot { id, frame: _ }) => message(tag::ASK_SHOT, &[&id.0.to_le_bytes()]),
            Self::Ask(Ask::Tap(tap)) => message(
                tag::ASK_TAP,
                &[&tap.id.0.to_le_bytes(), &point_bytes(tap.at)],
            ),
            Self::Control(found) => control(found),
        }
    }

    pub fn read(from: &mut impl Read) -> Result<Self, LinkError> {
        let (tag, mut body) = Body::read(from)?;
        let found = match tag {
            tag::ASK_SCAN => Self::Ask(Ask::Scan {
                id: Id(body.u64()?),
                text: body.scan_text()?,
            }),
            tag::ASK_SHOT => Self::Ask(Ask::Shot {
                id: Id(body.u64()?),
                frame: Frame::new(),
            }),
            tag::ASK_TAP => Self::Ask(Ask::Tap(Tap {
                id: Id(body.u64()?),
                at: body.point()?,
            })),
            tag::BATTERY if body.is_empty() => Self::Control(Control::Battery(None)),
            tag::BATTERY => Self::Control(Control::Battery(Some(body.battery()?))),
            tag::DISCONNECT => Self::Control(Control::Disconnect {
                client: body.u64()?,
            }),
            tag::POINTER => {
                let client = body.u64()?;
                let point = (!body.is_empty()).then(|| body.point()).transpose()?;
                Self::Control(Control::Pointer { client, point })
            }
            tag::REBOOT => Self::Control(Control::Reboot),
            tag::SCAN => Self::Control(Control::Scan(body.scan_text()?)),
            tag::SLEEP => Self::Control(Control::Sleep),
            tag::WAKE => Self::Control(Control::Wake),
            tag::WIPE => Self::Control(Control::Wipe),
            tag => return Err(LinkError::Tag { tag }),
        };
        body.end()?;
        Ok(found)
    }
}

/// `line` within [`LOG_MAX`], cut at a character and marked if longer.
fn bounded(line: &str) -> (&str, &str) {
    if line.len() <= LOG_MAX {
        return (line, "");
    }
    let end = line.floor_char_boundary(LOG_MAX - CUT.len());
    (line.get(..end).unwrap_or_default(), CUT)
}

impl ToParent {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Answer {
                answer: Answer::NoShot { reply, frame: _ } | Answer::Reply(reply),
                then_reboot,
            } => message(
                tag::REPLY,
                &[&[u8::from(*then_reboot)], reply.to_string().as_bytes()],
            ),
            Self::Answer {
                answer: Answer::Shot { id, frame },
                then_reboot,
            } => {
                let pixels: Vec<u8> = frame
                    .raw_pixels()
                    .iter()
                    .flat_map(|pixel| pixel.to_le_bytes())
                    .collect();
                message(
                    tag::SHOT,
                    &[&[u8::from(*then_reboot)], &id.0.to_le_bytes(), &pixels],
                )
            }
            Self::Frame {
                asleep,
                camera,
                rgb565,
            } => message(
                tag::FRAME,
                &[&[u8::from(*asleep), u8::from(*camera)], rgb565],
            ),
            Self::Log(line) => {
                let (line, mark) = bounded(line);
                message(tag::LOG, &[line.as_bytes(), mark.as_bytes()])
            }
            Self::Restart => message(tag::RESTART, &[]),
        }
    }

    pub fn read(from: &mut impl Read) -> Result<Self, LinkError> {
        let (tag, mut body) = Body::read(from)?;
        let found = match tag {
            tag::FRAME => Self::Frame {
                asleep: body.flag()?,
                camera: body.flag()?,
                rgb565: body.rest(),
            },
            tag::LOG => {
                let line = body.text()?;
                if line.len() > LOG_MAX {
                    return Err(body.malformed("log"));
                }
                Self::Log(line)
            }
            tag::REPLY => {
                let then_reboot = body.flag()?;
                let reply: Reply = body.text()?.parse().map_err(|_| body.malformed("reply"))?;
                Self::Answer {
                    answer: Answer::Reply(reply),
                    then_reboot,
                }
            }
            tag::RESTART => Self::Restart,
            tag::SHOT => {
                let then_reboot = body.flag()?;
                let id = Id(body.u64()?);
                let bytes = body.rest();
                let (pairs, odd) = bytes.as_chunks::<2>();
                if !odd.is_empty() {
                    return Err(body.malformed("frame"));
                }
                let pixels: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
                let frame = Frame::try_from(pixels).map_err(|_| body.malformed("frame"))?;
                Self::Answer {
                    answer: Answer::Shot { id, frame },
                    then_reboot,
                }
            }
            tag => return Err(LinkError::Tag { tag }),
        };
        body.end()?;
        Ok(found)
    }
}

/// A message's body, taken from the front.
struct Body {
    tag: u8,
    bytes: Vec<u8>,
    at: usize,
}

fn exactly(from: &mut impl Read, into: &mut [u8]) -> Result<(), LinkError> {
    from.read_exact(into).map_err(|error| match error.kind() {
        // A killed peer that left bytes unread resets the connection instead of ending it.
        io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof => LinkError::Closed,
        _ => LinkError::Io(error),
    })
}

impl Body {
    fn read(from: &mut impl Read) -> Result<(u8, Self), LinkError> {
        let mut head = [0; HEAD];
        exactly(from, &mut head)?;
        let [a, b, c, d, tag] = head;
        let length = usize::try_from(u32::from_le_bytes([a, b, c, d])).unwrap_or(usize::MAX);
        if length > BODY_MAX {
            return Err(LinkError::Oversized { length });
        }
        let mut bytes = vec![0; length];
        exactly(from, &mut bytes)?;
        Ok((tag, Self { tag, bytes, at: 0 }))
    }

    const fn malformed(&self, what: &'static str) -> LinkError {
        LinkError::Malformed {
            tag: self.tag,
            what,
        }
    }

    const fn is_empty(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn array<const N: usize>(&mut self, what: &'static str) -> Result<[u8; N], LinkError> {
        let found = self
            .bytes
            .get(self.at..)
            .and_then(<[u8]>::first_chunk::<N>)
            .copied()
            .ok_or_else(|| self.malformed(what))?;
        self.at += N;
        Ok(found)
    }

    fn rest(&mut self) -> Vec<u8> {
        let rest = self.bytes.split_off(self.at);
        self.at = self.bytes.len();
        rest
    }

    fn u64(&mut self) -> Result<u64, LinkError> {
        self.array("number").map(u64::from_le_bytes)
    }

    fn flag(&mut self) -> Result<bool, LinkError> {
        match self.array("flag")? {
            [0] => Ok(false),
            [1] => Ok(true),
            [_] => Err(self.malformed("flag")),
        }
    }

    fn point(&mut self) -> Result<Point, LinkError> {
        let x = self.array("point").map(i32::from_le_bytes)?;
        let y = self.array("point").map(i32::from_le_bytes)?;
        Ok(Point::new(x, y))
    }

    fn text(&mut self) -> Result<String, LinkError> {
        String::from_utf8(self.rest()).map_err(|_| self.malformed("text"))
    }

    fn scan_text(&mut self) -> Result<ScanText, LinkError> {
        let text = self.text()?;
        ScanText::new(text).map_err(|_| self.malformed("scanned text"))
    }

    fn battery(&mut self) -> Result<Battery, LinkError> {
        let [charge, percent] = self.array("battery")?;
        let charge = match charge {
            0 => ChargeState::Charging,
            1 => ChargeState::Discharging,
            2 => ChargeState::Full,
            3 => ChargeState::Idle,
            _ => return Err(self.malformed("charge state")),
        };
        let percent = (percent != u8::MAX)
            .then(|| BatteryPercent::try_from(percent))
            .transpose()
            .map_err(|_| self.malformed("battery percentage"))?;
        Ok(Battery { charge, percent })
    }

    fn end(&self) -> Result<(), LinkError> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(self.malformed("length"))
        }
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_remote::Status;

    use super::*;

    #[test]
    fn every_message_to_the_board_reads_back() {
        let text = || ScanText::new("WIFI:S:net;;").unwrap();
        let battery = |charge, percent: Option<u8>| {
            Control::Battery(Some(Battery {
                charge,
                percent: percent.map(|percent| BatteryPercent::try_from(percent).unwrap()),
            }))
        };
        let messages = [
            ToChild::Ask(Ask::Scan {
                id: Id(1),
                text: text(),
            }),
            ToChild::Ask(Ask::Shot {
                id: Id(2),
                frame: Frame::new(),
            }),
            ToChild::Ask(Ask::Tap(Tap {
                id: Id(3),
                at: Point::new(-1, 479),
            })),
            ToChild::Control(Control::Battery(None)),
            ToChild::Control(battery(ChargeState::Charging, Some(100))),
            ToChild::Control(battery(ChargeState::Discharging, None)),
            ToChild::Control(battery(ChargeState::Full, Some(0))),
            ToChild::Control(battery(ChargeState::Idle, Some(7))),
            ToChild::Control(Control::Disconnect { client: 4 }),
            ToChild::Control(Control::Pointer {
                client: 5,
                point: Some(Point::new(1, 2)),
            }),
            ToChild::Control(Control::Pointer {
                client: 5,
                point: None,
            }),
            ToChild::Control(Control::Reboot),
            ToChild::Control(Control::Scan(text())),
            ToChild::Control(Control::Sleep),
            ToChild::Control(Control::Wake),
            ToChild::Control(Control::Wipe),
        ];
        let bytes: Vec<u8> = messages.iter().flat_map(ToChild::encode).collect();
        let mut from = bytes.as_slice();
        for message in messages {
            assert_eq!(ToChild::read(&mut from).unwrap(), message);
        }
        assert!(matches!(ToChild::read(&mut from), Err(LinkError::Closed)));
    }

    #[test]
    fn every_message_to_the_supervisor_reads_back() {
        let mut pixels = vec![0; PIXELS];
        pixels[1] = 0x1234;
        let messages = [
            ToParent::Answer {
                answer: Answer::Reply(Reply::Answer {
                    id: Id(1),
                    status: Status::Done,
                }),
                then_reboot: true,
            },
            ToParent::Answer {
                answer: Answer::Shot {
                    id: Id(2),
                    frame: Frame::try_from(pixels).unwrap(),
                },
                then_reboot: false,
            },
            ToParent::Frame {
                asleep: true,
                camera: false,
                rgb565: vec![1, 2, 3, 4],
            },
            ToParent::Log("I (sim) line".to_owned()),
            ToParent::Restart,
        ];
        let bytes: Vec<u8> = messages.iter().flat_map(ToParent::encode).collect();
        let mut from = bytes.as_slice();
        for message in messages {
            assert_eq!(ToParent::read(&mut from).unwrap(), message);
        }
    }

    #[test]
    fn a_long_log_line_is_cut_and_marked() {
        let line = "é".repeat(LOG_MAX);
        let bytes = ToParent::Log(line).encode();
        let Ok(ToParent::Log(read)) = ToParent::read(&mut bytes.as_slice()) else {
            panic!("no log line");
        };
        assert!(
            read.len() <= LOG_MAX && read.ends_with(CUT),
            "{}",
            read.len()
        );
    }

    #[test]
    fn an_uncut_log_line_over_the_bound_is_refused() {
        let bytes = message(tag::LOG, &[&[b'x'; LOG_MAX + 1]]);
        assert!(matches!(
            ToParent::read(&mut bytes.as_slice()),
            Err(LinkError::Malformed {
                tag: tag::LOG,
                what: "log"
            })
        ));
    }

    #[test]
    fn a_body_over_the_bound_an_unknown_tag_and_trailing_bytes_are_refused() {
        let over = u32::try_from(BODY_MAX + 1).unwrap().to_le_bytes();
        let head = [over.as_slice(), &[tag::LOG]].concat();
        assert!(matches!(
            ToParent::read(&mut head.as_slice()),
            Err(LinkError::Oversized { length }) if length == BODY_MAX + 1
        ));
        assert!(matches!(
            ToChild::read(&mut message(99, &[]).as_slice()),
            Err(LinkError::Tag { tag: 99 })
        ));
        assert!(matches!(
            ToChild::read(&mut message(tag::SLEEP, &[&[0]]).as_slice()),
            Err(LinkError::Malformed {
                tag: tag::SLEEP,
                what: "length"
            })
        ));
    }
}
