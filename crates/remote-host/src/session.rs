//! Spec 05, The host program: a run, one step at a time, each with a deadline.

use core::time::Duration;

use tender_fw_remote::{Bad, Command, Id, RESYNC, Reply, ScanChunk, Status, Verb};
use tender_fw_ui::{Frame, dump};

use crate::console::{Joiner, LineRef, Stepped, lossy_text};
use crate::script::{BadStep, Since, Step};

const RESET_DEADLINE: Duration = Duration::from_secs(5);
/// Each chunk's and the final `scan`'s.
const SCAN_DEADLINE: Duration = Duration::from_secs(5);
/// An invoice's shot has taken 13.2 s.
const SHOT_DEADLINE: Duration = Duration::from_secs(30);
const TAP_DEADLINE: Duration = Duration::from_secs(5);

/// How the boot ROM's line starts after any reset.
const ROM_RESET: &str = "rst:0x";

#[derive(Debug, Eq, PartialEq)]
pub enum Done {
    Reset,
    Scanned,
    /// The frame the board sent for this shot, its checksum good.
    Shot(Box<Frame>),
    Tap,
    /// `next` is the byte of the log after the line.
    Waited {
        line: String,
        next: u64,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("the board answered {0}")]
    Board(Status),
    #[error("the shot was damaged")]
    Dump(#[source] dump::Error),
    #[error("no answer in {} s", .deadline.as_secs())]
    NoAnswer {
        deadline: Duration,
        /// Why the shot's dump failed, if it did.
        #[source]
        dump: Option<dump::Error>,
    },
    #[error("no `rst:` line in {} s", RESET_DEADLINE.as_secs())]
    NoBoot,
    #[error("the board answered ok, but no whole dump of this shot came")]
    NoDump,
    #[error("no line holding {needle:?} in {} s", .deadline.as_secs())]
    NoLine { needle: String, deadline: Duration },
    #[error("the log ends at byte {end}, before byte {from}")]
    PastEnd { from: u64, end: u64 },
    #[error("the board refused the line")]
    Refused(#[source] Bad),
    #[error("the board reset")]
    Reset,
    #[error(transparent)]
    Script(#[from] BadStep),
}

#[derive(Debug)]
pub struct Finished {
    /// The byte of the log at which the step's command went out, or a wait started looking.
    pub at: u64,
    pub step: Step,
    pub took: Duration,
    pub result: Result<Done, Failure>,
}

/// What a person should know that fails no step.
#[derive(Debug, Eq, PartialEq)]
pub enum Note {
    /// The board reset, seen at this byte of the log, with no command failed by it.
    Reset { at: u64 },
    /// A console line past the limit was read in pieces.
    Split,
}

/// What the shell is to do, in order.
#[derive(Debug)]
pub enum Effect {
    Finished(Box<Finished>),
    Note(Note),
    /// Give [`Session::replayed`] the log from this byte on.
    Replay {
        from: u64,
    },
    /// Hold the board in reset through the port's lines, read all that waits, call
    /// [`Session::released`], and let it go.
    Reset,
    /// Write this to the port.
    Send(String),
}

/// Where the log stood when something went out.
#[derive(Clone, Copy, Debug)]
struct Mark {
    /// The log's length then.
    at: u64,
    /// Where the line being read then began, which is `at` between lines.
    line: u64,
}

#[derive(Debug)]
enum Awaits {
    /// The boot ROM's line, the board let go.
    Boot,
    /// The board held in reset: no line is of its boot yet.
    Held,
    Line {
        joiner: Joiner,
        needle: String,
    },
    /// `left` are the chunks not yet sent; `None` once the final `scan` is out.
    Scan {
        id: Id,
        left: Option<std::vec::IntoIter<ScanChunk>>,
    },
    Shot {
        id: Id,
        decoder: dump::Decoder,
        dumped: Option<Result<Box<Frame>, dump::Error>>,
    },
    Tap {
        id: Id,
    },
}

#[derive(Debug)]
struct UnderWay {
    at: u64,
    awaits: Awaits,
    deadline: Duration,
    started: Duration,
    step: Step,
}

impl UnderWay {
    /// Spec 05: a line is a step's only if it began after the step's command went out.
    fn counts(&self, begun: u64) -> bool {
        !matches!(self.awaits, Awaits::Held) && begun >= self.at
    }
}

#[derive(Debug)]
struct Core {
    /// The bytes in the log.
    logged: u64,
    next_id: u64,
    /// Resyncs sent whose `error` has not come.
    resyncs: u32,
    /// When the last tap, scan, shot or reset went out, moved on by a reset to the ROM's line that
    /// ends it.
    sent: Mark,
    under_way: Option<UnderWay>,
}

/// Every time is since the run's start.
#[derive(Debug)]
pub struct Session {
    core: Core,
    joiner: Joiner,
}

impl Session {
    /// A run whose ids start at `first_id`, on a log of `logged` bytes, and the resync it opens
    /// with.
    #[must_use]
    pub fn new(first_id: u64, logged: u64) -> (Self, Vec<Effect>) {
        let mut session = Self {
            core: Core {
                logged,
                next_id: first_id,
                resyncs: 0,
                sent: Mark {
                    at: logged,
                    line: logged,
                },
                under_way: None,
            },
            joiner: Joiner::at(logged),
        };
        let resync = session.core.resync();
        (session, vec![resync])
    }

    #[must_use]
    pub const fn idle(&self) -> bool {
        self.core.under_way.is_none()
    }

    /// When [`Self::tick`] is next due.
    #[must_use]
    pub fn deadline(&self) -> Option<Duration> {
        self.core
            .under_way
            .as_ref()
            .map(|under_way| under_way.deadline)
    }

    /// Starts the script's next step. `next` is called only when no step is under way.
    pub fn next(&mut self, now: Duration, next: impl FnOnce() -> Option<Step>) -> Vec<Effect> {
        if !self.idle() {
            return Vec::new();
        }
        next().map_or_else(Vec::new, |step| self.start(now, step))
    }

    /// Takes bytes read from the port and already appended to the log.
    pub fn read(&mut self, now: Duration, bytes: &[u8]) -> Vec<Effect> {
        let mut effects = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let waiting = matches!(
                self.core.under_way,
                Some(UnderWay {
                    awaits: Awaits::Line { .. },
                    ..
                })
            );
            if !waiting {
                self.read_single(now, rest, false, &mut effects);
                break;
            }
            let synced = matches!(
                &self.core.under_way,
                Some(UnderWay {
                    awaits: Awaits::Line { joiner, .. },
                    ..
                }) if self.joiner.same_state(joiner)
            );
            if synced {
                self.read_single(now, rest, true, &mut effects);
                if let Some(UnderWay {
                    awaits: Awaits::Line { joiner, .. },
                    ..
                }) = &mut self.core.under_way
                {
                    joiner.copy_state_from(&self.joiner);
                }
                break;
            }
            // Unsynced wait: advance at most one line or split boundary so waiter precedes main.
            let wait_room = match &self.core.under_way {
                Some(UnderWay {
                    awaits: Awaits::Line { joiner, .. },
                    ..
                }) => joiner.room(),
                _ => usize::MAX,
            };
            let max_room = self.joiner.room().min(wait_room).max(1);
            let window = rest.get(..rest.len().min(max_room)).unwrap_or_default();
            let take = window
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(window.len(), |nl| nl + 1);
            let (piece, tail) = rest.split_at_checked(take).unwrap_or((rest, &[]));
            rest = tail;
            // The waiter first, so that a wait for the ROM's line finds it rather than fails on it.
            self.core.waited_slice(now, piece, &mut effects);
            self.read_single(now, piece, false, &mut effects);
        }
        effects
    }

    fn read_single(
        &mut self,
        now: Duration,
        mut rest: &[u8],
        check_wait: bool,
        effects: &mut Vec<Effect>,
    ) {
        while let Some(stepped) = self.joiner.step(&mut rest) {
            self.core.handle(now, stepped, check_wait, effects);
        }
        self.core.logged = self.joiner.next();
    }

    /// Lets the step know the board is out of the reset [`Effect::Reset`] holds it in, all it
    /// sent before having been read: the reset's command goes out now.
    pub fn released(&mut self) {
        let mark = self.mark();
        if let Some(under_way) = &mut self.core.under_way
            && matches!(under_way.awaits, Awaits::Held)
        {
            under_way.awaits = Awaits::Boot;
            under_way.at = mark.at;
            self.core.sent = mark;
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            at: self.core.logged,
            line: self.joiner.begun().unwrap_or(self.core.logged),
        }
    }

    /// Takes the log's bytes a wait asked for with [`Effect::Replay`].
    pub fn replayed(&mut self, now: Duration, bytes: &[u8]) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.core.waited_slice(now, bytes, &mut effects);
        effects
    }

    /// Fails the step under way if its deadline has passed. Its id is never used again.
    pub fn tick(&mut self, now: Duration) -> Vec<Effect> {
        let Some(under_way) = self
            .core
            .under_way
            .take_if(|under_way| now >= under_way.deadline)
        else {
            return Vec::new();
        };
        let deadline = under_way.deadline.saturating_sub(under_way.started);
        let (failure, sent) = match under_way.awaits {
            Awaits::Boot | Awaits::Held => (Failure::NoBoot, true),
            Awaits::Line { needle, .. } => (Failure::NoLine { needle, deadline }, false),
            Awaits::Scan { .. } => (
                Failure::NoAnswer {
                    deadline: SCAN_DEADLINE,
                    dump: None,
                },
                true,
            ),
            Awaits::Shot { dumped, .. } => {
                let dump = dumped.and_then(Result::err);
                (Failure::NoAnswer { deadline, dump }, true)
            }
            Awaits::Tap { .. } => (
                Failure::NoAnswer {
                    deadline,
                    dump: None,
                },
                true,
            ),
        };
        let failed = finished(
            now,
            under_way.at,
            under_way.step,
            under_way.started,
            Err(failure),
        );
        core::iter::once(failed)
            .chain(sent.then(|| self.core.resync()))
            .collect()
    }

    fn start(&mut self, now: Duration, step: Step) -> Vec<Effect> {
        let mark = self.mark();
        let fail = |at, step, failure| vec![finished(now, at, step, now, Err(failure))];
        let (at, awaits, deadline, effect) = match &step {
            Step::Bad(bad) => {
                let failure = Failure::Script(bad.clone());
                return fail(self.core.logged, step, failure);
            }
            Step::Reset => (
                self.core.logged,
                Awaits::Held,
                RESET_DEADLINE,
                Effect::Reset,
            ),
            Step::Scan(chunks) => {
                let mut left = chunks.clone().into_iter();
                let (id, send, left) = self.core.scan(mark, &mut left);
                let awaits = Awaits::Scan { id, left };
                (self.core.logged, awaits, SCAN_DEADLINE, send)
            }
            Step::Shot(_) => {
                let (id, send) = self.core.command(mark, Verb::Shot);
                let awaits = Awaits::Shot {
                    id,
                    decoder: dump::Decoder::default(),
                    dumped: None,
                };
                (self.core.logged, awaits, SHOT_DEADLINE, send)
            }
            &Step::Tap(at) => {
                let (id, send) = self.core.command(mark, Verb::Tap(at));
                (self.core.logged, Awaits::Tap { id }, TAP_DEADLINE, send)
            }
            Step::Wait {
                deadline,
                from,
                needle,
            } => {
                let Mark { at, line } = match *from {
                    Since::At(at) => Mark { at, line: at },
                    Since::LastSent => self.core.sent,
                };
                if at > self.core.logged {
                    let end = self.core.logged;
                    return fail(at, step, Failure::PastEnd { from: at, end });
                }
                let awaits = Awaits::Line {
                    joiner: Joiner::at(line),
                    needle: needle.clone(),
                };
                (at, awaits, *deadline, Effect::Replay { from: line })
            }
        };
        self.core.under_way = Some(UnderWay {
            at,
            awaits,
            deadline: now.saturating_add(deadline),
            started: now,
            step,
        });
        vec![effect]
    }
}

impl Core {
    fn resync(&mut self) -> Effect {
        self.resyncs = self.resyncs.saturating_add(1);
        Effect::Send(RESYNC.to_owned())
    }

    /// A command under a new id, which the log's position is remembered for.
    fn command(&mut self, mark: Mark, verb: Verb) -> (Id, Effect) {
        let id = Id(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        self.sent = mark;
        (id, Effect::Send(format!("{}\n", Command { id, verb })))
    }

    /// The next of a scan's commands: a chunk of `left`, or the `scan` that ends it.
    fn scan(
        &mut self,
        mark: Mark,
        left: &mut std::vec::IntoIter<ScanChunk>,
    ) -> (Id, Effect, Option<std::vec::IntoIter<ScanChunk>>) {
        let chunk = left.next();
        let rest = chunk.is_some().then(|| core::mem::take(left));
        let (id, send) = self.command(mark, chunk.map_or(Verb::Scan, Verb::ScanChunk));
        (id, send, rest)
    }

    fn finish(&mut self, now: Duration, result: Result<Done, Failure>) -> Option<Effect> {
        self.under_way
            .take()
            .map(|under| finished(now, under.at, under.step, under.started, result))
    }

    fn handle(
        &mut self,
        now: Duration,
        stepped: Stepped<'_>,
        check_wait: bool,
        effects: &mut Vec<Effect>,
    ) {
        self.logged = stepped.next;
        match stepped.line {
            LineRef::Board(raw) => {
                let line = String::from_utf8_lossy(raw);
                effects.extend(self.board(now, stepped.begun, stepped.line_begun, &line));
            }
            LineRef::Log(raw) => {
                if check_wait {
                    self.match_wait(now, stepped.begun, stepped.next, raw, effects);
                }
                if raw.starts_with(ROM_RESET.as_bytes()) {
                    self.rebooted(now, stepped.begun, effects);
                }
            }
            LineRef::Split(raw) => {
                if check_wait {
                    self.match_wait(now, stepped.begun, stepped.next, raw, effects);
                }
                effects.push(Effect::Note(Note::Split));
            }
        }
    }

    /// Bytes for the wait under way, if one is.
    fn waited_slice(&mut self, now: Duration, mut rest: &[u8], effects: &mut Vec<Effect>) {
        let Some(under_way) = &mut self.under_way else {
            return;
        };
        let Awaits::Line { joiner, needle } = &mut under_way.awaits else {
            return;
        };
        let at = under_way.at;
        let mut matched = None;
        while let Some(stepped) = joiner.step(&mut rest) {
            if let LineRef::Log(raw) | LineRef::Split(raw) = stepped.line
                && stepped.begun >= at
                && contains_needle(raw, needle)
            {
                matched = Some((lossy_text(raw), stepped.next));
                break;
            }
        }
        if let Some((line, next)) = matched {
            effects.extend(self.finish(now, Ok(Done::Waited { line, next })));
        }
    }

    fn match_wait(
        &mut self,
        now: Duration,
        begun: u64,
        next: u64,
        raw: &[u8],
        effects: &mut Vec<Effect>,
    ) {
        let matched = match &self.under_way {
            Some(under) => match &under.awaits {
                Awaits::Line { needle, .. }
                    if under.counts(begun) && contains_needle(raw, needle) =>
                {
                    Some(lossy_text(raw))
                }
                _ => None,
            },
            None => None,
        };
        if let Some(line) = matched {
            effects.extend(self.finish(now, Ok(Done::Waited { line, next })));
        }
    }

    /// The boot ROM's line: the board forgot what it held, and any command with it.
    fn rebooted(&mut self, now: Duration, begun: u64, effects: &mut Vec<Effect>) {
        let at = self.logged;
        self.resyncs = 0;
        let step = self.under_way.as_ref().filter(|under| under.counts(begun));
        let outcome = match step.map(|under| &under.awaits) {
            None | Some(Awaits::Held) => None,
            Some(Awaits::Boot) => {
                self.sent = Mark {
                    at: begun,
                    line: begun,
                };
                self.finish(now, Ok(Done::Reset))
            }
            Some(
                Awaits::Line { .. }
                | Awaits::Scan { .. }
                | Awaits::Shot { .. }
                | Awaits::Tap { .. },
            ) => self.finish(now, Err(Failure::Reset)),
        };
        effects.push(outcome.unwrap_or(Effect::Note(Note::Reset { at })));
        effects.push(self.resync());
    }

    /// A line of the board's: a shot's dump, or an answer.
    fn board(
        &mut self,
        now: Duration,
        begun: u64,
        line_begun: Option<u64>,
        line: &str,
    ) -> Option<Effect> {
        // A line that does not parse is a damaged one, or a dump's: the log has it.
        let reply = line.parse::<Reply>().ok();
        // A resync's error is no step's, whenever it began.
        if matches!(reply, Some(Reply::Error(_))) && self.resyncs > 0 {
            self.resyncs -= 1;
            return None;
        }
        let under_way = self
            .under_way
            .as_mut()
            .filter(|under| under.counts(begun))?;
        if let Awaits::Shot {
            id,
            decoder,
            dumped,
        } = &mut under_way.awaits
            && let Some(dump) = decoder.feed(line)
        {
            let name = format!("shot-{}", id.0);
            match dump {
                Ok((found, frame)) if found == name => *dumped = Some(Ok(Box::new(frame))),
                Err(error) if may_be(&error, &name) => *dumped = Some(Err(error)),
                // A retired shot's, still on its way.
                Err(_) | Ok(_) => {}
            }
            return None;
        }
        match reply? {
            Reply::Answer { id, status } => self.answered(now, line_begun, id, status),
            Reply::Error(bad) => match under_way.awaits {
                Awaits::Scan { .. } | Awaits::Shot { .. } | Awaits::Tap { .. } => {
                    self.finish(now, Err(Failure::Refused(bad)))
                }
                Awaits::Boot | Awaits::Held | Awaits::Line { .. } => None,
            },
        }
    }

    fn answered(
        &mut self,
        now: Duration,
        line_begun: Option<u64>,
        id: Id,
        status: Status,
    ) -> Option<Effect> {
        let under_way = self.under_way.as_mut()?;
        let result = match &mut under_way.awaits {
            Awaits::Scan { id: sent, left } if *sent == id => match (status, left.take()) {
                (Status::Done, Some(left)) => return Some(self.continued(now, line_begun, left)),
                (Status::Done, None) => Ok(Done::Scanned),
                (status, _) => Err(Failure::Board(status)),
            },
            Awaits::Shot {
                id: sent, dumped, ..
            } if *sent == id => match (status, dumped.take()) {
                (Status::Done, Some(Ok(frame))) => Ok(Done::Shot(frame)),
                (Status::Done, Some(Err(error))) => Err(Failure::Dump(error)),
                (Status::Done, None) => Err(Failure::NoDump),
                (status, _) => Err(Failure::Board(status)),
            },
            Awaits::Tap { id: sent } if *sent == id => match status {
                Status::Done => Ok(Done::Tap),
                status => Err(Failure::Board(status)),
            },
            // A retired command's answer, late.
            Awaits::Boot
            | Awaits::Held
            | Awaits::Line { .. }
            | Awaits::Scan { .. }
            | Awaits::Shot { .. }
            | Awaits::Tap { .. } => {
                return None;
            }
        };
        // Its command came after every resync, so their answers have come or are lost.
        self.resyncs = 0;
        self.finish(now, result)
    }

    /// A chunk was taken: sends what follows it, under a deadline of its own.
    fn continued(
        &mut self,
        now: Duration,
        line_begun: Option<u64>,
        mut left: std::vec::IntoIter<ScanChunk>,
    ) -> Effect {
        self.resyncs = 0;
        let mark = Mark {
            at: self.logged,
            line: line_begun.unwrap_or(self.logged),
        };
        let (id, send, left) = self.scan(mark, &mut left);
        if let Some(under_way) = &mut self.under_way {
            under_way.awaits = Awaits::Scan { id, left };
            under_way.deadline = now.saturating_add(SCAN_DEADLINE);
        }
        send
    }
}

fn contains_needle(raw: &[u8], needle: &str) -> bool {
    // Valid UTF-8 sequences are self-synchronising, so raw byte search matches
    // `String::from_utf8_lossy(raw).contains(needle)` unless `needle` holds U+FFFD.
    if needle.contains('\u{FFFD}') {
        return lossy_text(raw).contains(needle);
    }
    let needle_bytes = needle.as_bytes();
    let Some(&first) = needle_bytes.first() else {
        return true;
    };
    let mut offset = 0;
    while let Some(rest) = raw.get(offset..) {
        if rest.len() < needle_bytes.len() {
            return false;
        }
        let Some(pos) = rest.iter().position(|&byte| byte == first) else {
            return false;
        };
        let at = offset + pos;
        if let Some(tail) = raw.get(at..)
            && tail.starts_with(needle_bytes)
        {
            return true;
        }
        offset = at + 1;
    }
    false
}

fn finished(
    now: Duration,
    at: u64,
    step: Step,
    started: Duration,
    result: Result<Done, Failure>,
) -> Effect {
    Effect::Finished(Box::new(Finished {
        at,
        step,
        took: now.saturating_sub(started),
        result,
    }))
}

/// Whether a failed dump may be the one named `name`: it says so, or names none.
fn may_be(error: &dump::Error, name: &str) -> bool {
    use dump::Error;
    match error {
        Error::Base64 { name: found, .. }
        | Error::Checksum { name: found, .. }
        | Error::Cut { name: found, .. }
        | Error::Overrun { name: found }
        | Error::PartRun { name: found, .. }
        | Error::Short { name: found, .. }
        | Error::WrongLength { name: found, .. }
        | Error::ZeroRun { name: found } => found == name,
        Error::Marker { .. } | Error::Name { .. } => true,
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_remote::Cause;
    use tender_fw_ui::{Point, draw, samples};

    use super::*;

    const FIRST: u64 = 1000;

    fn at(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn session() -> Session {
        Session::new(FIRST, 0).0
    }

    /// Each effect as a word or two, so a test states them all.
    fn effects(effects: Vec<Effect>) -> Vec<String> {
        effects
            .into_iter()
            .map(|effect| match effect {
                Effect::Finished(finished) => match finished.result {
                    Ok(Done::Reset) => "done reset".to_owned(),
                    Ok(Done::Scanned) => "done scan".to_owned(),
                    Ok(Done::Shot(_)) => "done shot".to_owned(),
                    Ok(Done::Tap) => "done tap".to_owned(),
                    Ok(Done::Waited { line, next }) => format!("done wait {next} {line}"),
                    Err(failure) => format!("failed {}", tender_fw_ui::chain(&failure)),
                },
                Effect::Note(note) => format!("note {note:?}"),
                Effect::Replay { from } => format!("replay {from}"),
                Effect::Reset => "reset".to_owned(),
                Effect::Send(line) => format!("send {}", line.trim_end()),
            })
            .collect()
    }

    fn start(session: &mut Session, step: &str) -> Vec<String> {
        effects(session.next(at(0), || step.parse().ok()))
    }

    fn read(session: &mut Session, text: &str) -> Vec<String> {
        effects(session.read(at(100), text.as_bytes()))
    }

    fn sent(id: u64, verb: Verb) -> String {
        format!("send {}", Command { id: Id(id), verb })
    }

    fn tapped(session: &mut Session, id: u64) {
        let tap = Verb::Tap(Point::new(1, 2));
        assert_eq!(start(session, "tap 1 2"), [sent(id, tap)]);
    }

    fn shot() -> (Frame, Vec<String>) {
        let mut frame = Frame::new();
        draw(&samples()[1].model, &mut frame);
        let lines = dump::encode("shot-1000", &frame)
            .map(|line| format!("{line}\r\n"))
            .collect();
        (frame, lines)
    }

    #[test]
    fn a_run_opens_with_a_resync_whose_error_is_passed_over() {
        let (mut session, opening) = Session::new(FIRST, 0);
        assert_eq!(effects(opening), ["send ?"]);
        tapped(&mut session, FIRST);
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE - error syntax 1\r\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            ["done tap"]
        );
    }

    #[test]
    fn an_error_while_nothing_is_under_way_still_answers_the_resync() {
        let mut session = session();
        read(&mut session, "TENDER-FW-REMOTE - error syntax 1\r\n");
        tapped(&mut session, FIRST);
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE - error point 23\r\n"),
            ["failed the board refused the line: a line of 23 B is no command: point"]
        );
    }

    #[test]
    fn an_answer_under_its_id_ends_the_wait_for_the_resync() {
        let mut session = session();
        tapped(&mut session, FIRST);
        read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n");
        tapped(&mut session, FIRST + 1);
        let refused = Bad {
            cause: Cause::Checksum,
            length: 30,
        };
        assert_eq!(
            read(&mut session, &format!("{}\r\n", Reply::Error(refused))),
            ["failed the board refused the line: a line of 30 B is no command: checksum"]
        );
    }

    #[test]
    fn a_refusal_is_the_steps_failure() {
        let mut session = session();
        tapped(&mut session, FIRST);
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 withheld\r\n"),
            ["failed the board answered withheld"]
        );
    }

    #[test]
    fn a_deadline_retires_the_id_and_resyncs() {
        let mut session = session();
        tapped(&mut session, FIRST);
        assert_eq!(effects(session.tick(at(4999))), Vec::<String>::new());
        assert_eq!(
            effects(session.tick(at(5000))),
            ["failed no answer in 5 s", "send ?"]
        );
        tapped(&mut session, FIRST + 1);
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1001 busy\r\n"),
            ["failed the board answered busy"]
        );
    }

    fn scan(length: usize) -> String {
        format!("scan {}", "a".repeat(length))
    }

    fn chunk(length: usize) -> Verb {
        Verb::ScanChunk(ScanChunk::new(&"a".repeat(length)).unwrap())
    }

    #[test]
    fn a_scan_sends_each_chunk_on_the_last_ones_ok() {
        let mut session = session();
        assert_eq!(start(&mut session, &scan(25)), [sent(FIRST, chunk(24))]);
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            [sent(FIRST + 1, chunk(1))]
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1001 ok\r\n"),
            [sent(FIRST + 2, Verb::Scan)]
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1002 ok\r\n"),
            ["done scan"]
        );
    }

    #[test]
    fn a_scan_stops_at_the_first_answer_that_is_not_ok() {
        for (answer, failure) in [
            (
                "TENDER-FW-REMOTE 1000 withheld",
                "failed the board answered withheld",
            ),
            (
                "TENDER-FW-REMOTE - error length 45",
                "failed the board refused the line: a line of 45 B is no command: length",
            ),
        ] {
            let mut session = answered_session();
            start(&mut session, &scan(25));
            assert_eq!(read(&mut session, &format!("{answer}\r\n")), [failure]);
            assert!(session.idle());
        }
    }

    #[test]
    fn each_chunk_has_a_deadline_of_its_own() {
        let mut session = session();
        start(&mut session, &scan(25));
        session.read(at(4000), b"TENDER-FW-REMOTE 1000 ok\r\n");
        assert_eq!(effects(session.tick(at(8999))), Vec::<String>::new());
        assert_eq!(
            effects(session.tick(at(9000))),
            ["failed no answer in 5 s", "send ?"]
        );
    }

    #[test]
    fn a_shot_takes_its_frame_and_then_its_ok() {
        let mut session = session();
        assert_eq!(start(&mut session, "shot a.png"), [sent(FIRST, Verb::Shot)]);
        let (frame, lines) = shot();
        for line in &lines {
            assert_eq!(read(&mut session, line), Vec::<String>::new());
        }
        let done = session.read(at(200), b"TENDER-FW-REMOTE 1000 ok\r\n");
        assert!(
            matches!(
                done.as_slice(),
                [Effect::Finished(finished)]
                    if matches!(&finished.result, Ok(Done::Shot(shot)) if **shot == frame)
                        && finished.took == at(200)
            ),
            "{done:?}"
        );
    }

    #[test]
    fn an_ok_without_the_frame_is_no_shot() {
        let mut session = session();
        start(&mut session, "shot a.png");
        let (_, lines) = shot();
        read(&mut session, &lines[..lines.len() - 1].concat());
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            ["failed the board answered ok, but no whole dump of this shot came"]
        );
    }

    #[test]
    fn a_garbled_dump_fails_the_shot_at_its_ok() {
        let mut session = session();
        start(&mut session, "shot a.png");
        let (_, lines) = shot();
        assert_eq!(
            read(
                &mut session,
                &format!("{}TENDER-FW-FRAME END\r\n", lines[0])
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            ["failed the shot was damaged: the dump of shot-1000 ended at 0 of 153600 pixels"]
        );
    }

    #[test]
    fn a_garbled_dump_with_no_ok_fails_the_shot_for_both() {
        let mut session = session();
        start(&mut session, "shot a.png");
        let (_, lines) = shot();
        read(
            &mut session,
            &format!("{}TENDER-FW-FRAME END\r\n", lines[0]),
        );
        assert_eq!(
            effects(session.tick(at(30_000))),
            [
                "failed no answer in 30 s: the dump of shot-1000 ended at 0 of 153600 pixels",
                "send ?"
            ]
        );
    }

    #[test]
    fn a_retired_shots_dump_is_not_the_next_ones() {
        let mut session = session();
        start(&mut session, "shot a.png");
        session.tick(at(30_000));
        start(&mut session, "shot b.png");
        let (_, lines) = shot();
        read(&mut session, &lines.concat());
        read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n");
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1001 ok\r\n"),
            ["failed the board answered ok, but no whole dump of this shot came"]
        );
    }

    #[test]
    fn the_roms_line_fails_the_step_under_way() {
        let mut session = session();
        tapped(&mut session, FIRST);
        assert_eq!(
            read(&mut session, "rst:0xc (SW_CPU_RESET),boot:0xf\r\n"),
            ["failed the board reset", "send ?"]
        );
        assert_eq!(
            read(&mut session, "rst:0xc (SW_CPU_RESET),boot:0xf\r\n"),
            ["note Reset { at: 66 }", "send ?"]
        );
    }

    /// The firmware's own lines end a word in "rst:".
    #[test]
    fn a_log_line_holding_rst_is_no_reset() {
        let mut session = session();
        tapped(&mut session, FIRST);
        assert_eq!(
            read(
                &mut session,
                "W (1) tender-fw: skipping console reads that fail, the first: eof\r\n"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_reset_is_done_at_the_roms_line() {
        let mut session = session();
        assert_eq!(start(&mut session, "reset"), ["reset"]);
        session.released();
        assert_eq!(
            read(&mut session, "ESP-ROM:esp32p4\r\nrst:0x1 (POWERON)\r\n"),
            ["done reset", "send ?"]
        );
    }

    #[test]
    fn after_a_reset_a_wait_looks_from_the_roms_line() {
        let mut session = session();
        start(&mut session, "reset");
        session.released();
        read(&mut session, "old ready\r\nrst:0x1 (POWERON)\r\nboot\r\n");
        assert_eq!(start(&mut session, "wait 1 - ready"), ["replay 11"]);
        assert_eq!(
            effects(session.replayed(at(0), b"rst:0x1 (POWERON)\r\nboot\r\n")),
            Vec::<String>::new()
        );
    }

    /// A session whose opening resync has been answered.
    fn answered_session() -> Session {
        let mut session = session();
        read(&mut session, "TENDER-FW-REMOTE - error syntax 1\r\n");
        session
    }

    /// What a `wait 9 <from> <needle>` finds in the log so far, `logged`.
    fn waited(session: &mut Session, from: &str, needle: &str, logged: &str) -> Vec<String> {
        let asked = start(session, &format!("wait 9 {from} {needle}"));
        let from = asked[0]
            .strip_prefix("replay ")
            .and_then(|from| from.parse().ok());
        let rest = from.map(|from| &logged.as_bytes()[from..]);
        let found = effects(session.replayed(at(0), rest.expect("a replay")));
        session.tick(at(9000));
        found
    }

    #[test]
    fn a_rom_line_begun_before_a_reset_is_an_earlier_resets() {
        let mut session = session();
        read(&mut session, "rst:0xc (SW_CPU_RE");
        assert_eq!(start(&mut session, "reset"), ["reset"]);
        session.released();
        assert_eq!(
            read(&mut session, "SET)\r\nold ready\r\n"),
            ["note Reset { at: 24 }", "send ?"]
        );
        assert_eq!(
            read(&mut session, "rst:0x1 (POWERON)\r\n"),
            ["done reset", "send ?"]
        );
        let logged = "rst:0xc (SW_CPU_RESET)\r\nold ready\r\nrst:0x1 (POWERON)\r\n";
        assert_eq!(
            waited(&mut session, "-", "ready", logged),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_line_begun_before_a_command_is_not_waited_for() {
        let mut session = session();
        read(&mut session, "I (1) node: ");
        tapped(&mut session, FIRST);
        read(&mut session, "recorded OLD\r\nTENDER-FW-REMOTE 1000 ok\r\n");
        let logged = "I (1) node: recorded OLD\r\nTENDER-FW-REMOTE 1000 ok\r\n";
        assert_eq!(
            waited(&mut session, "-", "recorded", logged),
            Vec::<String>::new()
        );
        // A byte of the log, named by the script, is read from as it says.
        assert_eq!(
            waited(&mut session, "12", "recorded", logged),
            ["done wait 26 recorded OLD"]
        );
        assert_eq!(
            waited(&mut session, "0", "recorded", logged),
            ["done wait 26 I (1) node: recorded OLD"]
        );
    }

    /// The last line feed before the tap ends the board's line, not the log's.
    #[test]
    fn a_log_line_cut_by_the_boards_began_with_its_first_piece() {
        let mut session = session();
        read(&mut session, "I (1) node: TENDER-FW-REMOTE 9 ok\r\n");
        tapped(&mut session, FIRST);
        read(&mut session, "recorded OLD\r\nTENDER-FW-REMOTE 1000 ok\r\n");
        let logged =
            "I (1) node: TENDER-FW-REMOTE 9 ok\r\nrecorded OLD\r\nTENDER-FW-REMOTE 1000 ok\r\n";
        assert_eq!(
            waited(&mut session, "-", "recorded", logged),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_error_begun_before_a_command_does_not_refuse_it() {
        let mut session = answered_session();
        read(&mut session, "TENDER-FW-REMOTE - error syn");
        tapped(&mut session, FIRST);
        assert_eq!(read(&mut session, "tax 4\r\n"), Vec::<String>::new());
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            ["done tap"]
        );
    }

    #[test]
    fn a_dump_line_begun_before_a_shot_is_not_its_dump() {
        let mut session = answered_session();
        read(&mut session, "TENDER-FW-FRAME BEGIN ");
        start(&mut session, "shot a.png");
        read(&mut session, "x\r\n");
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            ["failed the board answered ok, but no whole dump of this shot came"]
        );
    }

    #[test]
    fn a_rom_line_begun_before_a_command_does_not_fail_it() {
        let mut session = answered_session();
        read(&mut session, "rst:0x1 (POW");
        tapped(&mut session, FIRST);
        assert_eq!(
            read(&mut session, "ERON)\r\n"),
            ["note Reset { at: 54 }", "send ?"]
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 1000 ok\r\n"),
            ["done tap"]
        );
    }

    /// The shell reads what waits while the board is held, and only then lets it go.
    #[test]
    fn a_rom_line_read_while_the_board_is_held_is_an_earlier_resets() {
        let mut session = session();
        start(&mut session, "reset");
        assert_eq!(
            read(&mut session, "rst:0x1 (POWERON)\r\n"),
            ["note Reset { at: 19 }", "send ?"]
        );
        session.released();
        assert_eq!(
            read(&mut session, "rst:0x1 (POWERON)\r\n"),
            ["done reset", "send ?"]
        );
    }

    #[test]
    fn a_reset_without_the_roms_line_fails() {
        let mut session = session();
        start(&mut session, "reset");
        session.released();
        assert_eq!(
            effects(session.tick(at(5000))),
            ["failed no `rst:` line in 5 s", "send ?"]
        );
    }

    #[test]
    fn a_wait_looks_from_where_the_last_command_went_out() {
        let mut session = session();
        read(&mut session, "old wanted line\r\n");
        tapped(&mut session, FIRST);
        read(
            &mut session,
            "a wanted line\r\nTENDER-FW-REMOTE 1000 ok\r\n",
        );
        assert_eq!(start(&mut session, "wait 1 - wanted"), ["replay 17"]);
        assert_eq!(
            effects(session.replayed(at(0), b"a wanted line\r\nTENDER-FW-REMOTE 1000 ok\r\n")),
            ["done wait 32 a wanted line"]
        );
    }

    #[test]
    fn a_wait_joins_what_was_logged_to_what_comes() {
        let mut session = session();
        read(&mut session, "a wan");
        assert_eq!(start(&mut session, "wait 1 0 wanted"), ["replay 0"]);
        assert_eq!(
            effects(session.replayed(at(0), b"a wan")),
            Vec::<String>::new()
        );
        assert_eq!(
            read(&mut session, "TENDER-FW-REMOTE 7 ok\r\nted line\r\n"),
            ["done wait 38 a wanted line"]
        );
    }

    #[test]
    fn a_wait_fails_at_its_deadline_and_sends_nothing() {
        let mut session = session();
        start(&mut session, "wait 2 - never");
        assert_eq!(
            effects(session.tick(at(2000))),
            ["failed no line holding \"never\" in 2 s"]
        );
    }

    #[test]
    fn a_reset_fails_a_wait_for_another_line() {
        let mut session = session();
        start(&mut session, "wait 2 - ready");
        assert_eq!(
            read(&mut session, "rst:0x1 (POWERON)\r\n"),
            ["failed the board reset", "send ?"]
        );
        start(&mut session, "wait 2 19 rst:");
        assert_eq!(
            read(&mut session, "rst:0x1 (POWERON)\r\n"),
            [
                "done wait 38 rst:0x1 (POWERON)",
                "note Reset { at: 38 }",
                "send ?"
            ]
        );
    }

    #[test]
    fn a_wait_from_past_the_log_fails() {
        let mut session = session();
        assert_eq!(
            start(&mut session, "wait 1 9 x"),
            ["failed the log ends at byte 0, before byte 9"]
        );
    }

    #[test]
    fn one_step_is_under_way_at_a_time() {
        let mut session = session();
        tapped(&mut session, FIRST);
        let next = session.next(at(0), || Some(Step::Reset));
        assert_eq!(effects(next), Vec::<String>::new());
    }

    #[test]
    fn an_unsynced_mid_line_wait_matches_and_resyncs_cleanly() {
        let mut session = session();
        read(&mut session, "hello TENDER-FW-REMOTE 1 ok\n");
        assert_eq!(start(&mut session, "wait 2 6 world"), ["replay 6"]);
        assert_eq!(
            effects(session.replayed(at(0), b"TENDER-FW-REMOTE 1 ok\n")),
            Vec::<String>::new()
        );
        assert_eq!(
            read(&mut session, "world\r\nnext line\r\n"),
            ["done wait 35 world"]
        );
    }

    #[test]
    fn a_replacement_char_needle_matches_invalid_utf8_lines() {
        let mut session = session();
        start(&mut session, "wait 2 0 \u{FFFD}");
        assert_eq!(
            effects(session.read(at(100), b"bad \xff byte\r\n")),
            ["done wait 12 bad \u{FFFD} byte"]
        );
    }

    #[test]
    fn large_interleaved_log_with_dumps_and_reset_replays_cleanly() {
        let mut session = answered_session();
        let (frame, lines) = shot();
        let mut log = Vec::new();
        let noise = b"I (100) tender_fw::node: periodic status tick spendable=50000 sat\r\n";
        for _ in 0..20_000 {
            log.extend_from_slice(noise);
        }
        for chunk in log.chunks(4096) {
            assert_eq!(effects(session.read(at(10), chunk)), Vec::<String>::new());
        }
        assert_eq!(start(&mut session, "shot a.png"), [sent(FIRST, Verb::Shot)]);
        let mut stream = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if i % 10 == 0 {
                stream.extend_from_slice(b"I (101) tender-fw: mid-dump ");
            }
            stream.extend_from_slice(line.as_bytes());
            if i % 10 == 0 {
                stream.extend_from_slice(b"log tail\r\n");
            }
        }
        stream.extend_from_slice(b"TENDER-FW-REMOTE 1000 ok\r\n");
        let mut got_shot = false;
        for chunk in stream.chunks(512) {
            for effect in session.read(at(200), chunk) {
                if let Effect::Finished(done) = effect
                    && matches!(&done.result, Ok(Done::Shot(s)) if **s == frame)
                {
                    got_shot = true;
                }
            }
        }
        assert!(got_shot);
        let replay_from = "TENDER-FW-REMOTE - error syntax 1\r\n".len() + log.len();
        assert_eq!(
            start(&mut session, "wait 5 - never_seen"),
            [format!("replay {replay_from}")]
        );
        assert_eq!(
            effects(session.replayed(at(250), &stream)),
            Vec::<String>::new()
        );
        let mut combined = Vec::new();
        for _ in 0..1000 {
            combined.extend_from_slice(noise);
        }
        combined.extend_from_slice(b"rst:0xc (SW_CPU_RESET)\r\n");
        assert_eq!(
            effects(session.read(at(300), &combined)),
            ["failed the board reset", "send ?"]
        );
    }
}
