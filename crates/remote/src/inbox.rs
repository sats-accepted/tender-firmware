//! Spec 05, Protocol: what the board makes of the console's bytes, a scan's chunks staged.

use tender_fw_ui::{SCAN_TEXT_MAX, ScanText, ScanTextError};

use crate::command::{Bad, Cause, Command, Id, Reader, Verb};
use crate::press::Tap;
use crate::reply::{Reply, Status};

/// What a line asks of the remote thread.
#[derive(Debug, Eq, PartialEq)]
pub enum Order {
    /// The line is settled: write this.
    Reply(Reply),
    Scan {
        id: Id,
        text: ScanText,
    },
    Shot(Id),
    Tap(Tap),
}

/// The line being read and the chunks before it, at most [`SCAN_TEXT_MAX`] B of them.
#[derive(Default)]
pub struct Inbox {
    reader: Reader,
    staged: String,
}

impl Inbox {
    /// Takes the next byte read, and gives what a line feed ends, an empty line aside.
    pub fn push(&mut self, byte: u8) -> Option<Order> {
        let length = self.reader.length();
        let read = self.reader.push(byte)?;
        Some(self.order(read, length))
    }

    /// Whatever is not of a scan drops what is staged.
    fn order(&mut self, read: Result<Command, Bad>, length: usize) -> Order {
        let staged = core::mem::take(&mut self.staged);
        let refused = |cause| Order::Reply(Reply::Error(Bad { cause, length }));
        match read {
            Err(bad) => Order::Reply(Reply::Error(bad)),
            Ok(Command { id, verb }) => match verb {
                Verb::Scan => match ScanText::new(staged) {
                    Err(ScanTextError::Empty) => refused(Cause::Syntax),
                    Err(ScanTextError::TooLong { .. }) => refused(Cause::Length),
                    Ok(text) => Order::Scan { id, text },
                },
                Verb::ScanChunk(chunk) => {
                    if staged.len() + chunk.as_str().len() > SCAN_TEXT_MAX {
                        return refused(Cause::Length);
                    }
                    self.staged = staged + chunk.as_str();
                    Order::Reply(Reply::Answer {
                        id,
                        status: Status::Done,
                    })
                }
                Verb::Shot => Order::Shot(id),
                Verb::Tap(at) => Order::Tap(Tap { id, at }),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tender_fw_ui::Point;

    use super::*;
    use crate::command::{RESYNC, ScanChunk};

    fn send(inbox: &mut Inbox, bytes: &str) -> Vec<Order> {
        bytes.bytes().filter_map(|byte| inbox.push(byte)).collect()
    }

    fn line(id: u64, verb: Verb) -> String {
        format!("{}\n", Command { id: Id(id), verb })
    }

    fn chunk(inbox: &mut Inbox, text: &str) -> Vec<Order> {
        send(
            inbox,
            &line(1, Verb::ScanChunk(ScanChunk::new(text).unwrap())),
        )
    }

    fn scan(inbox: &mut Inbox) -> Vec<Order> {
        send(inbox, &line(2, Verb::Scan))
    }

    fn appended() -> Order {
        Order::Reply(Reply::Answer {
            id: Id(1),
            status: Status::Done,
        })
    }

    fn scanned(text: &str) -> Order {
        Order::Scan {
            id: Id(2),
            text: ScanText::new(text).unwrap(),
        }
    }

    fn refused(cause: Cause, sent: &str) -> Order {
        let length = sent.len() - 1;
        Order::Reply(Reply::Error(Bad { cause, length }))
    }

    fn empty() -> Order {
        refused(Cause::Syntax, &line(2, Verb::Scan))
    }

    /// Stages `length` B, each chunk answered `ok`.
    fn fill(inbox: &mut Inbox, length: usize) {
        for piece in ScanChunk::split(&"a".repeat(length)).unwrap() {
            assert_eq!(chunk(inbox, piece.as_str()), [appended()]);
        }
    }

    #[test]
    fn chunks_are_joined_and_a_scan_takes_them_once() {
        let mut inbox = Inbox::default();
        assert_eq!(chunk(&mut inbox, "lntbs"), [appended()]);
        assert_eq!(chunk(&mut inbox, "1abc"), [appended()]);
        assert_eq!(scan(&mut inbox), [scanned("lntbs1abc")]);
        assert_eq!(scan(&mut inbox), [empty()]);
    }

    #[test]
    fn an_empty_line_keeps_what_is_staged() {
        let mut inbox = Inbox::default();
        chunk(&mut inbox, "a");
        assert_eq!(send(&mut inbox, "\n"), []);
        assert_eq!(scan(&mut inbox), [scanned("a")]);
    }

    #[test]
    fn any_other_line_drops_what_is_staged() {
        let others = [
            line(3, Verb::Shot),
            line(3, Verb::Tap(Point::new(1, 2))),
            RESYNC.to_owned(),
            "3 scan 00000000\n".to_owned(),
            format!("{}\n", "a".repeat(100)),
        ];
        for other in others {
            let mut inbox = Inbox::default();
            chunk(&mut inbox, "a");
            assert_eq!(send(&mut inbox, &other).len(), 1, "{other:?}");
            assert_eq!(scan(&mut inbox), [empty()], "{other:?}");
        }
    }

    #[test]
    fn a_scan_holds_2048_bytes_and_one_more_drops_it() {
        let mut inbox = Inbox::default();
        fill(&mut inbox, SCAN_TEXT_MAX);
        assert_eq!(scan(&mut inbox), [scanned(&"a".repeat(SCAN_TEXT_MAX))]);

        fill(&mut inbox, SCAN_TEXT_MAX);
        let over = line(1, Verb::ScanChunk(ScanChunk::new("b").unwrap()));
        assert_eq!(send(&mut inbox, &over), [refused(Cause::Length, &over)]);
        assert_eq!(scan(&mut inbox), [empty()]);
    }

    proptest! {
        #[test]
        fn any_printable_text_arrives_as_it_was_split(text in "[!-~]{1,200}") {
            let mut inbox = Inbox::default();
            for piece in ScanChunk::split(&text).unwrap() {
                prop_assert_eq!(chunk(&mut inbox, piece.as_str()), [appended()]);
            }
            prop_assert_eq!(scan(&mut inbox), [scanned(&text)]);
        }
    }
}
