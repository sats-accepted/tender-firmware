//! Spec 05, Protocol: the board's answer lines, as the board writes them and the host reads them.

use core::fmt;
use core::str::FromStr;

use crate::command::{Bad, Cause, Id, number};

/// What starts an answer. These bytes also mark the remote image (spec 05, Image).
const MARK: &str = "TENDER-FW-REMOTE";

/// How a command ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Busy,
    /// `ok`: the tap was taken, or the whole shot was sent.
    Done,
    NoFrame,
    Stopped,
    Withheld,
}

/// One answer line, without its line feed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reply {
    Answer { id: Id, status: Status },
    Error(Bad),
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("not an answer of the board's: {line:?}")]
pub struct NotReply {
    pub line: String,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "busy",
            Self::Done => "ok",
            Self::NoFrame => "no-frame",
            Self::Stopped => "stopped",
            Self::Withheld => "withheld",
        })
    }
}

fn status(word: &str) -> Option<Status> {
    match word {
        "busy" => Some(Status::Busy),
        "no-frame" => Some(Status::NoFrame),
        "ok" => Some(Status::Done),
        "stopped" => Some(Status::Stopped),
        "withheld" => Some(Status::Withheld),
        _ => None,
    }
}

fn cause(word: &str) -> Option<Cause> {
    match word {
        "checksum" => Some(Cause::Checksum),
        "length" => Some(Cause::Length),
        "point" => Some(Cause::Point),
        "syntax" => Some(Cause::Syntax),
        _ => None,
    }
}

impl fmt::Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answer { id, status } => write!(f, "{MARK} {} {status}", id.0),
            Self::Error(Bad { cause, length }) => write!(f, "{MARK} - error {cause} {length}"),
        }
    }
}

/// Reads a line from its mark on; a line ending is passed over.
impl FromStr for Reply {
    type Err = NotReply;

    fn from_str(line: &str) -> Result<Self, NotReply> {
        let words: Vec<&str> = line.trim_end().split(' ').collect();
        let reply = match *words.as_slice() {
            [MARK, "-", "error", word, length] => cause(word)
                .zip(number(length))
                .map(|(cause, length)| Self::Error(Bad { cause, length })),
            [MARK, id, word] => number(id)
                .map(Id)
                .zip(status(word))
                .map(|(id, status)| Self::Answer { id, status }),
            _ => None,
        };
        reply.ok_or_else(|| NotReply {
            line: line.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::command::Reader;

    fn replies() -> impl Strategy<Value = Reply> {
        let status = prop_oneof![
            Just(Status::Busy),
            Just(Status::Done),
            Just(Status::NoFrame),
            Just(Status::Stopped),
            Just(Status::Withheld),
        ];
        let cause = prop_oneof![
            Just(Cause::Checksum),
            Just(Cause::Length),
            Just(Cause::Point),
            Just(Cause::Syntax),
        ];
        prop_oneof![
            (any::<u64>(), status).prop_map(|(id, status)| Reply::Answer { id: Id(id), status }),
            (cause, any::<usize>()).prop_map(|(cause, length)| Reply::Error(Bad { cause, length })),
        ]
    }

    #[test]
    fn answers_are_written_as_the_spec_has_them() {
        let answer = |status| Reply::Answer { id: Id(5), status };
        let error = |cause| Reply::Error(Bad { cause, length: 12 });
        let written = [
            answer(Status::Busy),
            answer(Status::Done),
            answer(Status::NoFrame),
            answer(Status::Stopped),
            answer(Status::Withheld),
            error(Cause::Checksum),
            error(Cause::Length),
            error(Cause::Point),
            error(Cause::Syntax),
        ]
        .map(|reply| reply.to_string());
        assert_eq!(
            written,
            [
                "TENDER-FW-REMOTE 5 busy",
                "TENDER-FW-REMOTE 5 ok",
                "TENDER-FW-REMOTE 5 no-frame",
                "TENDER-FW-REMOTE 5 stopped",
                "TENDER-FW-REMOTE 5 withheld",
                "TENDER-FW-REMOTE - error checksum 12",
                "TENDER-FW-REMOTE - error length 12",
                "TENDER-FW-REMOTE - error point 12",
                "TENDER-FW-REMOTE - error syntax 12",
            ]
        );
    }

    #[test]
    fn other_lines_are_no_answer() {
        let lines = [
            "",
            "I (12) tender-fw: a log line",
            "TENDER-FW-FRAME END",
            "TENDER-FW-REMOTE",
            "TENDER-FW-REMOTE 5",
            "TENDER-FW-REMOTE 5 okay",
            "TENDER-FW-REMOTE +5 ok",
            "TENDER-FW-REMOTE - ok",
            "TENDER-FW-REMOTE 5 ok I (12) tender-fw: a log line",
            "TENDER-FW-REMOTE - error cut 12",
            "TENDER-FW-REMOTE - error syntax",
        ];
        for line in lines {
            assert_eq!(
                line.parse::<Reply>(),
                Err(NotReply {
                    line: line.to_owned()
                })
            );
        }
    }

    proptest! {
        #[test]
        fn every_answer_reads_back(reply in replies()) {
            prop_assert_eq!(format!("{reply}\r\n").parse(), Ok(reply));
        }

        /// A console with echo on sends the board its own answers.
        #[test]
        fn no_answer_is_read_as_a_command(reply in replies()) {
            let mut reader = Reader::default();
            let read: Vec<_> = format!("{reply}\n")
                .bytes()
                .filter_map(|byte| reader.push(byte))
                .collect();
            prop_assert!(matches!(read.as_slice(), [Err(_)]), "{:?}", read);
        }

        #[test]
        fn an_error_never_repeats_the_line(word in "[g-z]{9,40}") {
            let mut reader = Reader::default();
            let answers: Vec<String> = format!("1 {word}\n")
                .bytes()
                .filter_map(|byte| reader.push(byte))
                .filter_map(Result::err)
                .map(|bad| Reply::Error(bad).to_string())
                .collect();
            prop_assert_eq!(answers.len(), 1);
            prop_assert!(answers.iter().all(|answer| !answer.contains(&word)), "{:?}", answers);
        }
    }
}
