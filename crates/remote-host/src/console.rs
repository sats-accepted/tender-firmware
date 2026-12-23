//! Spec 05, Protocol: the console's lines, with each of the board's taken out of the log line it
//! landed in.

/// The most bytes of one line held; a longer log line is given in pieces.
pub const LINE_MAX: usize = 16 * 1024;

/// What starts a line of the board's, at any column.
const MARKS: [&[u8]; 2] = [b"EMLIT-FRAME ", b"EMLIT-REMOTE"];

/// One line, without its line ending.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Line {
    /// From its mark on.
    Board(String),
    Log(String),
    /// The first [`LINE_MAX`] bytes of a log line that goes on.
    Split(String),
}

#[derive(Debug, Default)]
pub struct Joiner {
    /// A log line's pieces, from before the board's lines that cut it.
    log: Vec<u8>,
    /// Where the log line being read began, once a piece of it is set aside.
    begun: Option<u64>,
    /// The bytes since the last line feed.
    raw: Vec<u8>,
    /// Where `raw` began.
    raw_start: u64,
    /// The log's byte the next push takes.
    next: u64,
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

    /// The log's byte the next push takes.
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

    /// Takes the next byte read, and gives the line it ends, after the log's byte it began at.
    pub fn push(&mut self, byte: u8) -> Option<(u64, Line)> {
        if self.raw.is_empty() {
            self.raw_start = self.next;
        }
        self.next += 1;
        if byte != b'\n' {
            self.raw.push(byte);
            return (self.log.len() + self.raw.len() >= LINE_MAX).then(|| {
                let begun = *self.begun.get_or_insert(self.raw_start);
                self.log.append(&mut self.raw);
                (begun, Line::Split(text(&core::mem::take(&mut self.log))))
            });
        }
        let mut raw = core::mem::take(&mut self.raw);
        Some(if let Some(column) = marked(&raw) {
            let board = raw.split_off(column);
            if !raw.is_empty() {
                self.begun.get_or_insert(self.raw_start);
            }
            self.log.append(&mut raw);
            (self.raw_start + column as u64, Line::Board(text(&board)))
        } else {
            self.log.append(&mut raw);
            let begun = self.begun.take().unwrap_or(self.raw_start);
            (begun, Line::Log(text(&core::mem::take(&mut self.log))))
        })
    }
}

/// Where the board's line starts.
fn marked(raw: &[u8]) -> Option<usize> {
    (0..raw.len()).find(|&at| {
        raw.get(at..)
            .is_some_and(|rest| MARKS.iter().any(|mark| rest.starts_with(mark)))
    })
}

fn text(line: &[u8]) -> String {
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn lines(bytes: &[u8]) -> Vec<Line> {
        let mut joiner = Joiner::default();
        bytes
            .iter()
            .filter_map(|&byte| joiner.push(byte))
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
            lines(b"I (1) a: onEMLIT-REMOTE 5 ok\r\nEMLIT-FRAME END\r\ne line\r\n"),
            [
                board("EMLIT-REMOTE 5 ok"),
                board("EMLIT-FRAME END"),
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
        let begun: Vec<(u64, Line)> = b"ab EMLIT-REMOTE 5 ok\ncd\nEMLIT-FRAME END\n\nef"
            .iter()
            .filter_map(|&byte| joiner.push(byte))
            .collect();
        assert_eq!(
            begun,
            [
                (103, board("EMLIT-REMOTE 5 ok")),
                (100, log("ab cd")),
                (124, board("EMLIT-FRAME END")),
                (140, log("")),
            ]
        );
        assert_eq!(joiner.begun(), Some(141));
    }

    #[test]
    fn a_split_lines_pieces_began_with_the_line() {
        let mut joiner = Joiner::at(7);
        let mut sent = vec![b'a'; LINE_MAX + 1];
        sent.push(b'\n');
        let begun: Vec<u64> = sent
            .iter()
            .filter_map(|&byte| joiner.push(byte))
            .map(|(begun, _)| begun)
            .collect();
        assert_eq!(begun, [7, 7]);
        assert_eq!(joiner.begun(), None);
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
                cuts.iter().map(|(_, id)| format!("EMLIT-REMOTE {id} ok")).collect();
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
                            .and_then(|line| line.find("EMLIT"));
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
    }
}
