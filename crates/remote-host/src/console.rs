//! Spec 05, Protocol: the console's lines, with each of the board's taken out of the log line it
//! landed in.

/// The most bytes of one line held; a longer log line is given in pieces.
pub const LINE_MAX: usize = 16 * 1024;

/// What starts a line of the board's, at any column.
const MARKS: [&[u8]; 2] = [b"TENDER-FW-FRAME ", b"TENDER-FW-REMOTE"];
const MARK_LEN: usize = 16;

const _: () = assert!(
    MARKS[0].len() == MARK_LEN
        && MARKS[1].len() == MARK_LEN
        && matches!(MARKS, [[b'T', ..], [b'T', ..]])
);

/// One borrowed line, without its line ending.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineRef<'a> {
    /// From its mark on.
    Board(&'a [u8]),
    Log(&'a [u8]),
    /// The first [`LINE_MAX`] bytes of a log line that goes on.
    Split(&'a [u8]),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stepped<'a> {
    /// The log's byte where the line began.
    pub begun: u64,
    /// The line's bytes, without its line ending or trailing `\r`.
    pub line: LineRef<'a>,
    /// Where any remaining partial log line began after this line, as [`Joiner::begun`].
    pub line_begun: Option<u64>,
    /// The log's byte immediately after this line.
    pub next: u64,
}

#[derive(Debug, Default)]
pub struct Joiner {
    /// Where the log line being read began, once a piece of it is set aside.
    begun: Option<u64>,
    emit: Vec<u8>,
    /// A log line's pieces, from before the board's lines that cut it.
    log: Vec<u8>,
    /// The log's byte the next step reads.
    next: u64,
    /// The bytes since the last line feed.
    raw: Vec<u8>,
    /// Where `raw` began.
    raw_start: u64,
}

impl Joiner {
    /// A joiner whose first byte is the log's byte `next`.
    #[must_use]
    pub fn at(next: u64) -> Self {
        Self {
            next,
            ..Self::default()
        }
    }

    /// The log's byte the next step reads.
    #[must_use]
    pub const fn next(&self) -> u64 {
        self.next
    }

    /// Where the line being read began, if one is.
    #[must_use]
    pub fn begun(&self) -> Option<u64> {
        self.begun
            .or_else(|| (!self.raw.is_empty()).then_some(self.raw_start))
    }

    /// Bytes remaining before the current line splits at [`LINE_MAX`].
    #[must_use]
    pub fn room(&self) -> usize {
        LINE_MAX.saturating_sub(self.log.len() + self.raw.len())
    }

    /// Whether both joiners are at the same offset with identical buffered state.
    #[must_use]
    pub fn same_state(&self, other: &Self) -> bool {
        self.next == other.next
            && self.begun == other.begun
            && self.log == other.log
            && self.raw == other.raw
            && (self.raw.is_empty() || self.raw_start == other.raw_start)
    }

    /// Copies the offset and buffered line state from `other`, keeping existing buffer capacities.
    pub fn copy_state_from(&mut self, other: &Self) {
        self.begun = other.begun;
        self.log.clear();
        self.log.extend_from_slice(&other.log);
        self.next = other.next;
        self.raw.clear();
        self.raw.extend_from_slice(&other.raw);
        self.raw_start = other.raw_start;
    }

    /// Advances `bytes` to the next line or split, updating `bytes` to the unconsumed tail.
    pub fn step<'a, 'b: 'a>(&'a mut self, bytes: &mut &'b [u8]) -> Option<Stepped<'a>> {
        if bytes.is_empty() {
            return None;
        }
        if self.raw.is_empty() && self.log.is_empty() {
            return self.step_direct(bytes);
        }
        self.step_buffered(bytes)
    }

    fn step_direct<'a, 'b: 'a>(&'a mut self, bytes: &mut &'b [u8]) -> Option<Stepped<'a>> {
        let limit = bytes.len().min(LINE_MAX);
        let window = bytes.get(..limit).unwrap_or_default();
        if let Some(pos) = window.iter().position(|&byte| byte == b'\n') {
            let line = bytes.get(..pos).unwrap_or_default();
            let start = self.next;
            *bytes = bytes.get(pos + 1..).unwrap_or_default();
            self.next += (pos + 1) as u64;
            if let Some(column) = marked(line) {
                if column > 0 {
                    self.begun.get_or_insert(start);
                    self.log
                        .extend_from_slice(line.get(..column).unwrap_or_default());
                }
                let board = strip_cr(line.get(column..).unwrap_or_default());
                return Some(Stepped {
                    begun: start + column as u64,
                    line: LineRef::Board(board),
                    line_begun: self.begun,
                    next: self.next,
                });
            }
            let begun = self.begun.take().unwrap_or(start);
            return Some(Stepped {
                begun,
                line: LineRef::Log(strip_cr(line)),
                line_begun: None,
                next: self.next,
            });
        }
        if window.len() == LINE_MAX {
            let start = self.next;
            let begun = *self.begun.get_or_insert(start);
            *bytes = bytes.get(LINE_MAX..).unwrap_or_default();
            self.next += LINE_MAX as u64;
            return Some(Stepped {
                begun,
                line: LineRef::Split(strip_cr(window)),
                line_begun: self.begun,
                next: self.next,
            });
        }
        self.raw_start = self.next;
        self.raw.extend_from_slice(bytes);
        self.next += bytes.len() as u64;
        *bytes = &[];
        None
    }

    fn step_buffered<'a, 'b: 'a>(&'a mut self, bytes: &mut &'b [u8]) -> Option<Stepped<'a>> {
        let limit = bytes.len().min(self.room());
        let window = bytes.get(..limit).unwrap_or_default();
        if let Some(pos) = window.iter().position(|&byte| byte == b'\n') {
            if self.raw.is_empty() {
                self.raw_start = self.next;
            }
            self.raw
                .extend_from_slice(window.get(..pos).unwrap_or_default());
            *bytes = bytes.get(pos + 1..).unwrap_or_default();
            self.next += (pos + 1) as u64;
            if let Some(column) = marked(&self.raw) {
                self.emit.clear();
                self.emit
                    .extend_from_slice(self.raw.get(column..).unwrap_or_default());
                if column > 0 {
                    self.begun.get_or_insert(self.raw_start);
                    self.log
                        .extend_from_slice(self.raw.get(..column).unwrap_or_default());
                }
                self.raw.clear();
                return Some(Stepped {
                    begun: self.raw_start + column as u64,
                    line: LineRef::Board(strip_cr(&self.emit)),
                    line_begun: self.begun,
                    next: self.next,
                });
            }
            self.emit.clear();
            self.emit.extend_from_slice(&self.log);
            self.emit.extend_from_slice(&self.raw);
            self.log.clear();
            self.raw.clear();
            let begun = self.begun.take().unwrap_or(self.raw_start);
            return Some(Stepped {
                begun,
                line: LineRef::Log(strip_cr(&self.emit)),
                line_begun: None,
                next: self.next,
            });
        }
        if self.raw.is_empty() && !window.is_empty() {
            self.raw_start = self.next;
        }
        self.raw.extend_from_slice(window);
        *bytes = bytes.get(limit..).unwrap_or_default();
        self.next += limit as u64;
        if self.log.len() + self.raw.len() >= LINE_MAX {
            let begun = *self.begun.get_or_insert(self.raw_start);
            self.emit.clear();
            self.emit.extend_from_slice(&self.log);
            self.emit.extend_from_slice(&self.raw);
            self.log.clear();
            self.raw.clear();
            return Some(Stepped {
                begun,
                line: LineRef::Split(strip_cr(&self.emit)),
                line_begun: self.begun,
                next: self.next,
            });
        }
        None
    }
}

pub fn lossy_text(line: &[u8]) -> String {
    String::from_utf8_lossy(line).into_owned()
}

/// Where the board's line starts.
fn marked(raw: &[u8]) -> Option<usize> {
    let mut offset = 0;
    while let Some(rest) = raw.get(offset..) {
        if rest.len() < MARK_LEN {
            return None;
        }
        let pos = rest.iter().position(|&byte| byte == b'T')?;
        let at = offset + pos;
        if let Some(tail) = raw.get(at..)
            && MARKS.iter().any(|mark| tail.starts_with(mark))
        {
            return Some(at);
        }
        offset = at + 1;
    }
    None
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[derive(Clone, Debug, Eq, PartialEq)]
    enum Line {
        Board(String),
        Log(String),
        Split(String),
    }

    impl From<LineRef<'_>> for Line {
        fn from(line: LineRef<'_>) -> Self {
            match line {
                LineRef::Board(raw) => Self::Board(lossy_text(raw)),
                LineRef::Log(raw) => Self::Log(lossy_text(raw)),
                LineRef::Split(raw) => Self::Split(lossy_text(raw)),
            }
        }
    }

    fn feed_slice(joiner: &mut Joiner, mut bytes: &[u8]) -> Vec<(u64, Line)> {
        let mut out = Vec::new();
        while let Some(stepped) = joiner.step(&mut bytes) {
            out.push((stepped.begun, Line::from(stepped.line)));
        }
        out
    }

    fn feed_bytes(joiner: &mut Joiner, bytes: &[u8]) -> Vec<(u64, Line)> {
        bytes
            .iter()
            .flat_map(|byte| feed_slice(joiner, core::slice::from_ref(byte)))
            .collect()
    }

    fn lines(bytes: &[u8]) -> Vec<Line> {
        let mut joiner = Joiner::default();
        feed_slice(&mut joiner, bytes)
            .into_iter()
            .map(|(_, line)| line)
            .collect()
    }

    fn board(line: &str) -> Line {
        Line::Board(line.to_owned())
    }

    fn log(line: &str) -> Line {
        Line::Log(line.to_owned())
    }

    #[test]
    fn the_boards_lines_are_taken_out_of_a_log_line() {
        assert_eq!(
            lines(b"I (1) a: onTENDER-FW-REMOTE 5 ok\r\nTENDER-FW-FRAME END\r\ne line\r\n"),
            [
                board("TENDER-FW-REMOTE 5 ok"),
                board("TENDER-FW-FRAME END"),
                log("I (1) a: one line")
            ]
        );
    }

    #[test]
    fn a_line_past_the_limit_is_given_in_pieces() {
        let mut sent = vec![b'a'; LINE_MAX + 1];
        sent.push(b'\n');
        assert_eq!(lines(&sent), [Line::Split("a".repeat(LINE_MAX)), log("a")]);
    }

    #[test]
    fn a_line_begins_at_its_first_byte() {
        let mut joiner = Joiner::at(100);
        let begun = feed_bytes(
            &mut joiner,
            b"ab TENDER-FW-REMOTE 5 ok\ncd\nTENDER-FW-FRAME END\n\nef",
        );
        assert_eq!(
            begun,
            [
                (103, board("TENDER-FW-REMOTE 5 ok")),
                (100, log("ab cd")),
                (128, board("TENDER-FW-FRAME END")),
                (148, log("")),
            ]
        );
        assert_eq!(joiner.begun(), Some(149));
    }

    #[test]
    fn a_split_lines_pieces_began_with_the_line() {
        let mut joiner = Joiner::at(7);
        let mut sent = vec![b'a'; LINE_MAX + 1];
        sent.push(b'\n');
        let begun: Vec<u64> = feed_bytes(&mut joiner, &sent)
            .into_iter()
            .map(|(begun, _)| begun)
            .collect();
        assert_eq!(begun, [7, 7]);
        assert_eq!(joiner.begun(), None);
    }

    #[test]
    fn only_a_single_trailing_carriage_return_is_stripped() {
        assert_eq!(lines(b"foo\r\r\n"), [log("foo\r")]);
        let mut joiner = Joiner::default();
        let chunked = [b"foo\r".as_slice(), b"\r\n".as_slice()]
            .into_iter()
            .flat_map(|chunk| feed_slice(&mut joiner, chunk))
            .map(|(_, line)| line)
            .collect::<Vec<_>>();
        assert_eq!(chunked, [log("foo\r")]);
    }

    proptest! {
        /// Board lines written anywhere into the log change neither what the log says nor theirs.
        #[test]
        fn interleaved_lines_come_apart(
            logged in proptest::collection::vec("[a-z ]{0,20}", 1..5),
            cuts in proptest::collection::vec((any::<prop::sample::Index>(), 0..100u32), 0..5),
        ) {
            let mut sent: String = logged.iter().flat_map(|line| [line, "\r\n"]).collect();
            let answers: Vec<String> =
                cuts.iter().map(|(_, id)| format!("TENDER-FW-REMOTE {id} ok")).collect();
            for ((at, _), answer) in cuts.iter().zip(&answers) {
                // Between two of the log's writes: not inside a line ending or another answer.
                let places: Vec<usize> = (0..sent.len())
                    .filter(|&at| {
                        let (before, after) = sent.split_at(at);
                        let start = before.rfind('\n').map_or(0, |end| end + 1);
                        let mark = sent
                            .split_at(start)
                            .1
                            .split('\n')
                            .next()
                            .and_then(|line| line.find("TENDER-FW"));
                        !before.ends_with('\r')
                            && !after.starts_with('\n')
                            && mark.is_none_or(|mark| at <= start + mark)
                    })
                    .collect();
                sent.insert_str(places[at.index(places.len())], &format!("{answer}\r\n"));
            }
            let (mut boards, logs): (Vec<Line>, Vec<Line>) = lines(sent.as_bytes())
                .into_iter()
                .partition(|line| matches!(line, Line::Board(_)));
            let mut expected: Vec<Line> = answers.iter().map(|answer| board(answer)).collect();
            boards.sort_by_cached_key(|line| format!("{line:?}"));
            expected.sort_by_cached_key(|line| format!("{line:?}"));
            prop_assert_eq!(boards, expected);
            prop_assert_eq!(logs, logged.iter().map(|line| log(line)).collect::<Vec<_>>());
        }

        #[test]
        fn chunked_stepping_matches_byte_by_byte(
            pieces in proptest::collection::vec(
                prop_oneof![
                    Just(b"hello ".to_vec()),
                    Just(b"TENDER-FW-REMOTE 1 ok\r\n".to_vec()),
                    Just(b"TENDER-FW-FRAME END\n".to_vec()),
                    Just(b"T".to_vec()),
                    Just(b"\r".to_vec()),
                    Just(b"\n".to_vec()),
                    proptest::collection::vec(any::<u8>(), 0..32),
                ],
                0..20,
            ),
            splits in proptest::collection::vec(1usize..16, 1..20),
        ) {
            let stream: Vec<u8> = pieces.into_iter().flatten().collect();
            let mut byte_joiner = Joiner::at(42);
            let expected = feed_bytes(&mut byte_joiner, &stream);

            let mut chunk_joiner = Joiner::at(42);
            let mut actual = Vec::new();
            let mut pos = 0;
            for &size in splits.iter().cycle() {
                if pos >= stream.len() {
                    break;
                }
                let end = (pos + size).min(stream.len());
                actual.extend(feed_slice(&mut chunk_joiner, &stream[pos..end]));
                pos = end;
            }
            prop_assert_eq!(actual, expected);
            prop_assert_eq!(chunk_joiner.next(), byte_joiner.next());
            prop_assert_eq!(chunk_joiner.begun(), byte_joiner.begun());
            prop_assert!(chunk_joiner.same_state(&byte_joiner));
        }
    }

    #[test]
    fn chunked_stepping_matches_byte_by_byte_across_line_max_splits() {
        let mut streams: Vec<Vec<u8>> = Vec::new();

        for pad in [LINE_MAX - 2, LINE_MAX - 1, LINE_MAX, LINE_MAX + 1] {
            for tail in [&b"\r\n"[..], b"\rx\n", b"TENDER-FW-REMOTE 1 ok\r\ntail\n"] {
                let mut stream = vec![b'a'; pad];
                stream.extend_from_slice(tail);
                streams.push(stream);
            }
        }
        let mut cut = vec![b'x'; LINE_MAX - 5];
        cut.extend_from_slice(b"TENDER-FW-FRAME END\r\n");
        cut.extend_from_slice(&[b'y'; 20]);
        cut.extend_from_slice(b"\r\n");
        streams.push(cut);

        for stream in &streams {
            let mut byte_joiner = Joiner::at(7);
            let expected = feed_bytes(&mut byte_joiner, stream);
            for chunk_size in [1, 3, 7, 13, 64, 512, LINE_MAX - 1, LINE_MAX, stream.len()] {
                let mut chunk_joiner = Joiner::at(7);
                let mut actual = Vec::new();
                for chunk in stream.chunks(chunk_size) {
                    actual.extend(feed_slice(&mut chunk_joiner, chunk));
                }
                assert_eq!(actual, expected, "chunk_size={chunk_size}");
                assert!(chunk_joiner.same_state(&byte_joiner));
            }
        }
    }
}
