//! Spec 05, Protocol: a command line, `<id> tap <x> <y> <crc>`, `<id> shot <crc>`,
//! `<id> scan+ <chunk> <crc>` or `<id> scan <crc>`.

use emlit_ui::{HEIGHT, Point, WIDTH};

/// The most bytes a command line takes, its line feed included.
pub const LINE_MAX: usize = 64;
/// The most bytes of one `scan+` chunk, which keeps its line within [`LINE_MAX`].
pub const SCAN_CHUNK_MAX: usize = 24;

/// Its `?` spoils what the board holds of a line, so a command that lost its line feed never taps.
pub const RESYNC: &str = "?\n";

/// The host's number for a command, which its answer repeats.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Id(pub u64);

/// A piece of a scanned payload: 1 to [`SCAN_CHUNK_MAX`] printable ASCII bytes, no space.
#[derive(Clone, Eq, PartialEq)]
pub struct ScanChunk(String);

impl ScanChunk {
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let fits = (1..=SCAN_CHUNK_MAX).contains(&text.len());
        (fits && text.bytes().all(|byte| byte.is_ascii_graphic())).then(|| Self(text.to_owned()))
    }

    /// `text` in chunks, `None` if it holds a byte no chunk takes.
    #[must_use]
    pub fn split(text: &str) -> Option<Vec<Self>> {
        text.as_bytes()
            .chunks(SCAN_CHUNK_MAX)
            .map(|chunk| core::str::from_utf8(chunk).ok().and_then(Self::new))
            .collect()
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The length alone: a payload reaches no log.
impl core::fmt::Debug for ScanChunk {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "ScanChunk({} B)", self.0.len())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Verb {
    /// Ends a scan, giving the UI the chunks before it.
    Scan,
    ScanChunk(ScanChunk),
    Shot,
    /// A point on the panel.
    Tap(Point),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Command {
    pub id: Id,
    pub verb: Verb,
}

/// Why a line is no command.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Cause {
    #[error("checksum")]
    Checksum,
    #[error("length")]
    Length,
    #[error("point")]
    Point,
    #[error("syntax")]
    Syntax,
}

/// A line that is no command. It holds none of the line's bytes, so an answer cannot repeat them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a line of {length} B is no command: {cause}")]
pub struct Bad {
    pub cause: Cause,
    /// The line's bytes, its line feed aside.
    pub length: usize,
}

/// The command's line, without its line feed.
impl core::fmt::Display for Command {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Id(id) = self.id;
        let head = match &self.verb {
            Verb::Scan => format!("{id} scan"),
            Verb::ScanChunk(chunk) => format!("{id} scan+ {}", chunk.as_str()),
            Verb::Shot => format!("{id} shot"),
            Verb::Tap(point) => format!("{id} tap {} {}", point.x, point.y),
        };
        write!(f, "{head} {:08x}", checksum(&head))
    }
}

fn checksum(head: &str) -> u32 {
    crc32fast::hash(head.as_bytes())
}

/// The line being read, holding at most [`LINE_MAX`] - 1 of its bytes.
#[derive(Default)]
pub struct Reader {
    held: Vec<u8>,
    length: usize,
}

/// The length alone: the bytes held may be a payload's.
impl core::fmt::Debug for Reader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Reader({} B)", self.length)
    }
}

impl Reader {
    /// The bytes of the line so far.
    pub(crate) const fn length(&self) -> usize {
        self.length
    }

    /// Takes the next byte read, and gives what a line feed ends, an empty line aside.
    pub fn push(&mut self, byte: u8) -> Option<Result<Command, Bad>> {
        if byte != b'\n' {
            if self.held.len() < LINE_MAX - 1 {
                self.held.push(byte);
            }
            self.length = self.length.saturating_add(1);
            return None;
        }
        let Self { held, length } = core::mem::take(self);
        let bad = |cause| Bad { cause, length };
        match length {
            0 => None,
            _ if length > held.len() => Some(Err(bad(Cause::Length))),
            _ => Some(parse(&held).map_err(bad)),
        }
    }
}

/// The checksum is judged before the words, so a line that lost a byte fails on it.
fn parse(line: &[u8]) -> Result<Command, Cause> {
    let (head, crc) = core::str::from_utf8(line)
        .ok()
        .and_then(|line| line.rsplit_once(' '))
        .ok_or(Cause::Syntax)?;
    if crc != format!("{:08x}", checksum(head)) {
        return Err(Cause::Checksum);
    }
    let mut words = head.split(' ');
    let id = words.next().and_then(number).map(Id).ok_or(Cause::Syntax)?;
    let verb = match (words.next(), words.next(), words.next(), words.next()) {
        (Some("scan"), None, None, None) => Verb::Scan,
        (Some("scan+"), Some(chunk), None, None) => {
            Verb::ScanChunk(ScanChunk::new(chunk).ok_or(Cause::Syntax)?)
        }
        (Some("shot"), None, None, None) => Verb::Shot,
        (Some("tap"), Some(x), Some(y), None) => {
            Verb::Tap(Point::new(coordinate(x, WIDTH)?, coordinate(y, HEIGHT)?))
        }
        _ => return Err(Cause::Syntax),
    };
    Ok(Command { id, verb })
}

fn is_decimal(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

/// Digits only: `parse` alone would take a `+`.
pub(crate) fn number<T: core::str::FromStr>(word: &str) -> Option<T> {
    Some(word)
        .filter(|word| is_decimal(word))
        .and_then(|word| word.parse().ok())
}

/// A coordinate below `end`, the panel's width or height.
fn coordinate(word: &str, end: u32) -> Result<i32, Cause> {
    if !is_decimal(word) {
        return Err(Cause::Syntax);
    }
    number::<u32>(word)
        .filter(|&at| at < end)
        .map(u32::cast_signed)
        .ok_or(Cause::Point)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// The command line for `head`, as a host sends it.
    fn line(head: &str) -> String {
        format!("{head} {:08x}\n", crc32fast::hash(head.as_bytes()))
    }

    fn read(bytes: &[u8]) -> Vec<Result<Command, Bad>> {
        let mut reader = Reader::default();
        bytes.iter().filter_map(|&byte| reader.push(byte)).collect()
    }

    fn command(id: u64, verb: Verb) -> Command {
        Command { id: Id(id), verb }
    }

    fn head(id: u64, verb: &Verb) -> String {
        match verb {
            Verb::Scan => format!("{id} scan"),
            Verb::ScanChunk(chunk) => format!("{id} scan+ {}", chunk.as_str()),
            Verb::Shot => format!("{id} shot"),
            Verb::Tap(point) => format!("{id} tap {} {}", point.x, point.y),
        }
    }

    fn verb() -> impl Strategy<Value = Verb> {
        prop_oneof![
            Just(Verb::Scan),
            "[!-~]{1,24}".prop_map(|text| Verb::ScanChunk(ScanChunk::new(&text).unwrap())),
            Just(Verb::Shot),
            (0..WIDTH.cast_signed(), 0..HEIGHT.cast_signed())
                .prop_map(|(x, y)| Verb::Tap(Point::new(x, y))),
        ]
    }

    /// Bytes with line feeds common enough to end many lines, some overlong.
    fn bytes() -> impl Strategy<Value = Vec<u8>> {
        let byte = prop_oneof![1 => Just(b'\n'), 30 => any::<u8>()];
        proptest::collection::vec(byte, 0..1024)
    }

    #[test]
    fn a_shot_and_a_tap_are_read() {
        assert_eq!(read(b"1 shot 35660d08\n"), [Ok(command(1, Verb::Shot))]);
        assert_eq!(
            read(b"18446744073709551615 tap 319 479 6a663d4a\n"),
            [Ok(command(u64::MAX, Verb::Tap(Point::new(319, 479))))]
        );
    }

    #[test]
    fn a_chunk_is_1_to_24_printable_bytes_and_no_space() {
        let chunk = "a".repeat(SCAN_CHUNK_MAX);
        assert_eq!(
            read(line(&format!("1 scan+ {chunk}")).as_bytes()),
            [Ok(command(
                1,
                Verb::ScanChunk(ScanChunk::new(&chunk).unwrap())
            ))]
        );
        let long = format!("1 scan+ {chunk}a");
        let heads = [
            long.as_str(),
            "1 scan+",
            "1 scan+ ",
            "1 scan+ a b",
            "1 scan+ a\tb",
            "1 scan+ a\u{7f}",
            "1 scan+ é",
            "1 scan a",
        ];
        let causes: Vec<_> = heads
            .into_iter()
            .flat_map(|head| read(line(head).as_bytes()))
            .map(|read| read.map_err(|bad| bad.cause))
            .collect();
        assert_eq!(causes, vec![Err(Cause::Syntax); heads.len()]);
    }

    #[test]
    fn the_longest_chunk_line_fits() {
        let chunk = ScanChunk::new(&"~".repeat(SCAN_CHUNK_MAX)).unwrap();
        let written = format!("{}\n", command(u64::MAX, Verb::ScanChunk(chunk)));
        assert_eq!(written.len(), 61);
    }

    #[test]
    fn no_debug_output_holds_a_payload() {
        let chunk = ScanChunk::new("lnbcsecret").unwrap();
        let mut reader = Reader::default();
        for byte in b"1 scan+ lnbcsecret" {
            reader.push(*byte);
        }
        assert_eq!(
            format!("{:?} {reader:?}", command(1, Verb::ScanChunk(chunk))),
            "Command { id: Id(1), verb: ScanChunk(ScanChunk(10 B)) } Reader(18 B)"
        );
    }

    #[test]
    fn a_point_off_the_panel_is_refused() {
        let causes: Vec<_> = ["1 tap 320 0", "1 tap 0 480", "1 tap 99999999999 0"]
            .into_iter()
            .flat_map(|head| read(line(head).as_bytes()))
            .map(|read| read.map_err(|bad| bad.cause))
            .collect();
        assert_eq!(causes, vec![Err(Cause::Point); 3]);
    }

    #[test]
    fn words_that_are_no_command_are_refused_under_a_good_checksum() {
        let heads = [
            "1",
            "1 hold 1 1",
            "1 shot 1",
            "1 tap 1",
            "1 tap 1 1 1",
            "1 tap -1 1",
            "1 tap +1 1",
            "1 tap 1 y",
            "1  shot",
            "+1 shot",
            "- shot",
            "18446744073709551616 shot",
        ];
        let causes: Vec<_> = heads
            .into_iter()
            .flat_map(|head| read(line(head).as_bytes()))
            .map(|read| read.map_err(|bad| bad.cause))
            .collect();
        assert_eq!(causes, vec![Err(Cause::Syntax); 12]);
    }

    #[test]
    fn a_line_without_a_checksum_field_is_no_command() {
        assert_eq!(
            read(b"shot\n\xff 00000000\n"),
            [
                Err(Bad {
                    cause: Cause::Syntax,
                    length: 4
                }),
                Err(Bad {
                    cause: Cause::Syntax,
                    length: 10
                })
            ]
        );
    }

    #[test]
    fn a_checksum_in_capitals_is_not_it() {
        assert_eq!(
            read(b"1 shot 35660D08\n"),
            [Err(Bad {
                cause: Cause::Checksum,
                length: 15
            })]
        );
    }

    #[test]
    fn an_overlong_line_is_dropped_and_answered_once() {
        let mut sent = vec![b'a'; 1000];
        sent.push(b'\n');
        sent.extend(line("2 shot").bytes());
        assert_eq!(
            read(&sent),
            [
                Err(Bad {
                    cause: Cause::Length,
                    length: 1000
                }),
                Ok(command(2, Verb::Shot))
            ]
        );
    }

    #[test]
    fn the_hosts_resync_spoils_a_command_held_without_its_line_feed() {
        let held = line("1 tap 10 20").replace('\n', "");
        assert_eq!(
            read(format!("{held}{RESYNC}").as_bytes()),
            [Err(Bad {
                cause: Cause::Checksum,
                length: held.len() + 1
            })]
        );
    }

    #[test]
    fn the_longest_line_is_64_bytes_with_its_line_feed() {
        let causes: Vec<_> = [63, 64]
            .into_iter()
            .flat_map(|length| read(format!("{}\n", "a".repeat(length)).as_bytes()))
            .map(|read| read.map_err(|bad| bad.cause))
            .collect();
        assert_eq!(causes, [Err(Cause::Syntax), Err(Cause::Length)]);
    }

    #[test]
    fn an_empty_line_is_passed_over() {
        assert_eq!(read(b"\n\n\n"), []);
        assert_eq!(read(b"\n1 shot 35660d08\n\n"), [Ok(command(1, Verb::Shot))]);
    }

    proptest! {
        #[test]
        fn every_command_is_read(id in any::<u64>(), verb in verb()) {
            let sent = line(&head(id, &verb));
            prop_assert_eq!(read(sent.as_bytes()), [Ok(command(id, verb))]);
        }

        #[test]
        fn every_command_written_is_read_back(id in any::<u64>(), verb in verb()) {
            let written = format!("{}\n", command(id, verb.clone()));
            prop_assert!(written.len() <= LINE_MAX, "{:?}", written);
            prop_assert_eq!(read(written.as_bytes()), [Ok(command(id, verb))]);
        }

        #[test]
        fn a_lost_digit_fails_the_checksum(
            id in any::<u64>(),
            verb in verb(),
            lost in any::<prop::sample::Index>(),
        ) {
            let mut sent = line(&head(id, &verb));
            // The checksum's letters are digits too.
            let digits: Vec<usize> = sent
                .char_indices()
                .filter(|&(at, c)| {
                    c.is_ascii_digit() || (at >= sent.len() - 9 && c.is_ascii_hexdigit())
                })
                .map(|(at, _)| at)
                .collect();
            sent.remove(digits[lost.index(digits.len())]);
            let causes: Vec<_> = read(sent.as_bytes())
                .into_iter()
                .map(|read| read.map_err(|bad| bad.cause))
                .collect();
            prop_assert_eq!(causes, [Err(Cause::Checksum)]);
        }

        #[test]
        fn any_bytes_are_answered_line_by_line_and_end_nothing(bytes in bytes()) {
            let mut sent = bytes.clone();
            sent.push(b'\n');
            sent.extend(line("7 shot").bytes());
            let found = read(&sent);
            let lengths: Vec<usize> = bytes
                .split(|&byte| byte == b'\n')
                .map(<[u8]>::len)
                .filter(|&length| length > 0)
                .collect();
            prop_assert_eq!(found.last(), Some(&Ok(command(7, Verb::Shot))));
            prop_assert_eq!(found.len(), lengths.len() + 1);
            for (read, length) in found.iter().zip(lengths) {
                let bad = read.as_ref().err().copied();
                prop_assert_eq!(bad.map(|bad| bad.length), Some(length));
                prop_assert_eq!(
                    bad.map(|bad| bad.cause == Cause::Length),
                    Some(length >= LINE_MAX)
                );
            }
        }

        #[test]
        fn a_reader_holds_less_than_a_line(bytes in proptest::collection::vec(1..=9u8, 0..1024)) {
            let mut reader = Reader::default();
            for byte in bytes {
                prop_assert_eq!(reader.push(byte), None);
                prop_assert!(reader.held.len() < LINE_MAX);
            }
        }
    }
}
