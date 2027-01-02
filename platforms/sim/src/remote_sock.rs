//! Spec 05: the simulator's port, a Unix socket carrying the protocol and the log, and its remote
//! thread.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use tender_fw_remote::{Answer, Ask, Id, Inbox, Order, Reply, Status};
use tender_fw_ui::{Frame, dump};

use crate::nvs::StateDir;

/// The longest line held before it is passed on in pieces.
pub const SIM_LINE_MAX: usize = 512;
/// The most lines waiting to be written, a boot banner aside. A shot's dump is some 650 lines,
/// and a log line logged behind a full queue is dropped.
pub const QUEUE_MAX: usize = 1_024;
/// A client that takes nothing for this long is disconnected.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// `tender-fw-remote-host` takes a line starting `rst:0x` as the board's reset (spec 05).
const BANNER: &str = "rst:0x1 (POWERON),boot:0x0 (sim)";

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("binding the socket {path}")]
    Bind {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not a socket, so it is left in place")]
    NotASocket { path: PathBuf },
    #[error("starting the {name} thread")]
    Spawn {
        name: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("reading what is at {path}")]
    Stat {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("removing the stale socket {path}")]
    Unlink {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// What the remote thread asks of the UI, which owes one [`FromUi`] for each.
#[derive(Debug)]
pub enum FromRemote {
    Ask(Ask),
    /// `SIM-RESET`: restart the board.
    Reset,
}

#[derive(Debug)]
pub enum FromUi {
    Answer {
        answer: Answer,
        /// The board restarts once this is written.
        then_reboot: bool,
    },
    /// The board restarted instead of answering.
    Rebooted,
}

/// The UI's ends of the channels to the remote thread.
#[derive(Debug)]
pub struct Desk {
    pub asks: Receiver<FromRemote>,
    pub answers: SyncSender<FromUi>,
    /// The boot, which the UI advances before it writes a restart's end.
    pub boot: Arc<AtomicU64>,
    /// Signalled once all that a [`FromUi`] has the remote thread write is queued. Holds one.
    pub written: Receiver<()>,
}

#[derive(Debug)]
pub struct Server {
    pub path: PathBuf,
    pub desk: Desk,
    pub output: Output,
}

#[derive(Debug, Eq, PartialEq)]
enum Line {
    Banner,
    Log(String),
    Protocol(String),
}

/// The lines waiting for the connected client.
#[derive(Debug, Default)]
struct Queue {
    lines: VecDeque<Line>,
    /// Log lines dropped for want of room since the queue last drained.
    dropped: u64,
}

impl Queue {
    fn is_full(&self) -> bool {
        self.lines.len() >= QUEUE_MAX
    }

    fn is_drained(&self) -> bool {
        self.lines.is_empty() && self.dropped == 0
    }

    /// Never dropped: it evicts the newest log line, and follows another banner as one.
    fn banner(&mut self) {
        if self.lines.back() == Some(&Line::Banner) {
            return;
        }
        if self.is_full()
            && let Some(at) = self
                .lines
                .iter()
                .rposition(|line| matches!(line, Line::Log(_)))
        {
            self.lines.remove(at);
            self.dropped += 1;
        }
        self.lines.push_back(Line::Banner);
    }

    fn log(&mut self, line: String) {
        if self.is_full() {
            self.dropped += 1;
        } else {
            self.lines.push_back(Line::Log(line));
        }
    }

    /// The caller waits for room first.
    fn protocol(&mut self, line: String) {
        self.lines.push_back(Line::Protocol(line));
    }

    fn pop(&mut self) -> Option<String> {
        match self.lines.pop_front() {
            None => (self.dropped > 0).then(|| {
                format!(
                    "W (sim) dropped {} log lines",
                    std::mem::take(&mut self.dropped)
                )
            }),
            Some(Line::Banner) => Some(BANNER.to_owned()),
            Some(Line::Log(line) | Line::Protocol(line)) => Some(line),
        }
    }
}

#[derive(Debug)]
struct Client {
    conn: u64,
    stream: Arc<UnixStream>,
}

#[derive(Debug, Default)]
struct State {
    client: Option<Client>,
    /// The last connection's number.
    admitted: u64,
    queue: Queue,
}

impl State {
    fn is_current(&self, conn: u64) -> bool {
        self.client
            .as_ref()
            .is_some_and(|client| client.conn == conn)
    }
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    filled: Condvar,
    drained: Condvar,
}

/// What the simulator writes to the socket, discarded while no client is connected.
#[derive(Clone, Debug, Default)]
pub struct Output(Arc<Shared>);

impl Output {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_current(&self, conn: u64) -> bool {
        self.state().is_current(conn)
    }

    /// Writes the boot banner to the connection `conn`, or to whichever there is.
    pub fn banner(&self, conn: Option<u64>) {
        let mut state = self.state();
        let wanted = state
            .client
            .as_ref()
            .is_some_and(|client| conn.is_none_or(|conn| conn == client.conn));
        if wanted {
            state.queue.banner();
            self.0.filled.notify_all();
        }
    }

    fn log(&self, line: &str) {
        let mut state = self.state();
        if state.client.is_some() {
            state.queue.log(line.to_owned());
            self.0.filled.notify_all();
        }
    }

    /// Waits for room while `conn` is connected, and discards the line once it is not.
    fn protocol(&self, conn: u64, line: String) {
        let mut state = self
            .0
            .drained
            .wait_while(self.state(), |state| {
                state.is_current(conn) && state.queue.is_full()
            })
            .unwrap_or_else(PoisonError::into_inner);
        if state.is_current(conn) {
            state.queue.protocol(line);
            self.0.filled.notify_all();
        }
    }

    /// Admits `stream`, or turns it away while another client is connected.
    fn admit(&self, stream: UnixStream) -> io::Result<Option<(u64, Arc<UnixStream>)>> {
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let mut state = self.state();
        if let Some(client) = &state.client
            && !hung_up(&client.stream)?
        {
            drop(state);
            (&stream).write_all(b"SIM-BUSY\n")?;
            return Ok(None);
        }
        state.admitted += 1;
        let conn = state.admitted;
        let stream = Arc::new(stream);
        state.queue = Queue::default();
        state.queue.protocol("SIM-HELLO".to_owned());
        state.client = Some(Client {
            conn,
            stream: Arc::clone(&stream),
        });
        self.0.filled.notify_all();
        self.0.drained.notify_all();
        Ok(Some((conn, stream)))
    }

    fn disconnect(&self, conn: u64) {
        let mut state = self.state();
        if !state.is_current(conn) {
            return;
        }
        if let Some(client) = state.client.take() {
            // Fails only if the client has gone already.
            client.stream.shutdown(Shutdown::Both).ok();
        }
        state.queue = Queue::default();
        self.0.drained.notify_all();
    }

    /// The next line and where it goes, waiting for one.
    fn next(&self) -> (u64, Arc<UnixStream>, String) {
        let mut state = self.state();
        loop {
            let State { client, queue, .. } = &mut *state;
            if let Some(client) = client
                && let Some(line) = queue.pop()
            {
                let next = (client.conn, Arc::clone(&client.stream), line);
                self.0.drained.notify_all();
                return next;
            }
            state = self
                .0
                .filled
                .wait_while(state, |state| {
                    state.client.is_none() || state.queue.is_drained()
                })
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The writer thread: whole lines, one write each.
    fn write(&self) -> ! {
        loop {
            let (conn, stream, mut line) = self.next();
            line.push('\n');
            if let Err(error) = (&*stream).write_all(line.as_bytes()) {
                self.disconnect(conn);
                log::warn!("disconnecting socket client {conn}, writing to it: {error}");
            }
        }
    }
}

/// Whether the client has closed its end.
fn hung_up(stream: &UnixStream) -> io::Result<bool> {
    let mut fds = [PollFd::new(stream, PollFlags::empty())];
    poll(&mut fds, Some(&Timespec::default()))?;
    Ok(fds
        .iter()
        .any(|fd| fd.revents().intersects(PollFlags::ERR | PollFlags::HUP)))
}

/// What the reader passes to the remote thread.
#[derive(Debug, Eq, PartialEq)]
enum Piece {
    Bytes(Vec<u8>),
    Reset,
}

/// Holds a line until its end, so that `SIM-RESET` is seen before the protocol takes its bytes.
#[derive(Debug, Default)]
struct LineSplitter {
    line: Vec<u8>,
    /// Part of this line has been passed on.
    overlong: bool,
}

impl LineSplitter {
    fn push(&mut self, byte: u8) -> Option<Piece> {
        if byte == b'\n' {
            let mut line = std::mem::take(&mut self.line);
            if !std::mem::take(&mut self.overlong) && line == b"SIM-RESET" {
                return Some(Piece::Reset);
            }
            line.push(byte);
            return Some(Piece::Bytes(line));
        }
        self.line.push(byte);
        (self.line.len() == SIM_LINE_MAX).then(|| {
            self.overlong = true;
            Piece::Bytes(std::mem::take(&mut self.line))
        })
    }
}

fn read(mut stream: &UnixStream, conn: u64, boot: &AtomicU64, pieces: &SyncSender<(u64, Piece)>) {
    let mut splitter = LineSplitter::default();
    let mut seen_boot = boot.load(Ordering::Acquire);
    let mut bytes = [0; 128];
    loop {
        match stream.read(&mut bytes) {
            Ok(0) => return,
            Ok(read) => {
                let current_boot = boot.load(Ordering::Acquire);
                if current_boot != seen_boot {
                    splitter = LineSplitter::default();
                    seen_boot = current_boot;
                }
                let sent = bytes
                    .iter()
                    .take(read)
                    .filter_map(|&byte| splitter.push(byte))
                    .try_for_each(|piece| pieces.send((conn, piece)));
                if sent.is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                log::warn!("reading from socket client {conn}: {error}");
                return;
            }
        }
    }
}

fn listen(
    listener: &UnixListener,
    output: &Output,
    boot: &Arc<AtomicU64>,
    pieces: &SyncSender<(u64, Piece)>,
) -> ! {
    loop {
        let admitted = listener
            .accept()
            .and_then(|(stream, _)| output.admit(stream));
        let spawned = admitted.and_then(|client| {
            let Some((conn, stream)) = client else {
                return Ok(());
            };
            let boot = Arc::clone(boot);
            let output_for_reader = output.clone();
            let pieces = pieces.clone();
            std::thread::Builder::new()
                .name("sim-reader".to_owned())
                .spawn(move || {
                    read(&stream, conn, &boot, &pieces);
                    output_for_reader.disconnect(conn);
                })
                .map(drop)
                .inspect_err(|_| output.disconnect(conn))
        });
        if let Err(error) = spawned {
            log::warn!("taking a socket client: {error}");
            std::thread::sleep(ACCEPT_RETRY);
        }
    }
}

/// The remote thread, one command at a time.
struct Port {
    asks: SyncSender<FromRemote>,
    answered: Receiver<FromUi>,
    boot: Arc<AtomicU64>,
    output: Output,
    written: SyncSender<()>,
    inbox: Inbox,
    /// The connection and boot `inbox`'s partial input belongs to.
    of: (u64, u64),
}

impl Port {
    fn serve(mut self, pieces: &Receiver<(u64, Piece)>) {
        for (conn, piece) in pieces {
            if !self.output.is_current(conn) {
                continue;
            }
            let of = (conn, self.boot.load(Ordering::Acquire));
            if self.of != of {
                self.inbox = Inbox::default();
                self.of = of;
            }
            match piece {
                Piece::Bytes(bytes) => {
                    for byte in bytes {
                        if !self.output.is_current(conn) {
                            break;
                        }
                        if let Some(order) = self.inbox.push(byte) {
                            self.run(conn, order);
                        }
                    }
                }
                Piece::Reset => {
                    if self.asked(FromRemote::Reset).is_some() {
                        self.output.banner(Some(conn));
                        self.acknowledge();
                    }
                }
            }
        }
    }

    fn run(&self, conn: u64, order: Order) {
        let (id, ask) = match order {
            Order::Reply(reply) => return self.output.protocol(conn, reply.to_string()),
            Order::Scan { id, text } => (id, Ask::Scan { id, text }),
            // One buffer per shot, as a restart drops the one it holds.
            Order::Shot(id) => (
                id,
                Ask::Shot {
                    id,
                    frame: Frame::new(),
                },
            ),
            Order::Tap(tap) => (tap.id, Ask::Tap(tap)),
        };
        match self.asked(FromRemote::Ask(ask)) {
            None => {
                let status = Status::Stopped;
                let reply = Reply::Answer { id, status };
                return self.output.protocol(conn, reply.to_string());
            }
            Some(FromUi::Answer {
                answer,
                then_reboot,
            }) => {
                let reply = self.settled(conn, answer);
                self.output.protocol(conn, reply.to_string());
                if then_reboot {
                    self.output.banner(Some(conn));
                }
            }
            Some(FromUi::Rebooted) => self.output.banner(Some(conn)),
        }
        self.acknowledge();
    }

    fn acknowledge(&self) {
        // Full or closed only for a UI that does not wait.
        self.written.try_send(()).ok();
    }

    /// The reply that ends `answer`, its frame's lines written first.
    fn settled(&self, conn: u64, answer: Answer) -> Reply {
        match answer {
            Answer::NoShot { reply, .. } | Answer::Reply(reply) => reply,
            Answer::Shot { id, frame } => {
                dump::encode(&name(id), &frame).for_each(|line| self.output.protocol(conn, line));
                Reply::Answer {
                    id,
                    status: Status::Done,
                }
            }
        }
    }

    /// The UI's answer, `None` if it has stopped.
    fn asked(&self, ask: FromRemote) -> Option<FromUi> {
        self.asks.send(ask).ok()?;
        self.answered.recv().ok()
    }
}

fn name(Id(id): Id) -> String {
    format!("shot-{id}")
}

/// Removes a socket a killed simulator left, which the state directory's lock proves unused.
fn unlink_stale(path: &Path) -> Result<(), BindError> {
    match fs::symlink_metadata(path) {
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(BindError::Stat {
            path: path.to_owned(),
            source,
        }),
        Ok(found) if found.file_type().is_socket() => {
            fs::remove_file(path).map_err(|source| BindError::Unlink {
                path: path.to_owned(),
                source,
            })
        }
        Ok(_) => Err(BindError::NotASocket {
            path: path.to_owned(),
        }),
    }
}

fn spawn(name: &'static str, run: impl FnOnce() + Send + 'static) -> Result<(), BindError> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map(drop)
        .map_err(|source| BindError::Spawn { name, source })
}

impl Server {
    /// Listens at `remote.sock` in `state`, whose lock the caller holds.
    pub fn start(state: &StateDir) -> Result<Self, BindError> {
        let path = state.path().join("remote.sock");
        unlink_stale(&path)?;
        let listener = UnixListener::bind(&path).map_err(|source| BindError::Bind {
            path: path.clone(),
            source,
        })?;
        let (ask, asks) = mpsc::sync_channel(1);
        let (answers, answered) = mpsc::sync_channel(1);
        let (piece, pieces) = mpsc::sync_channel(1);
        let (acknowledge, written) = mpsc::sync_channel(1);
        let boot = Arc::new(AtomicU64::new(0));
        let output = Output::default();

        let writer = output.clone();
        spawn("sim-writer", move || writer.write())?;
        let port = Port {
            asks: ask,
            answered,
            boot: Arc::clone(&boot),
            output: output.clone(),
            written: acknowledge,
            inbox: Inbox::default(),
            of: (0, 0),
        };
        spawn("sim-remote", move || port.serve(&pieces))?;
        let listening = output.clone();
        let reader_boot = Arc::clone(&boot);
        spawn("sim-listener", move || {
            listen(&listener, &listening, &reader_boot, &piece)
        })?;

        Ok(Self {
            path,
            desk: Desk {
                asks,
                answers,
                boot,
                written,
            },
            output,
        })
    }
}

fn write_log(output: &Output, line: &str, mut stderr: impl Write) {
    // Queue or discard before stderr, or a client connecting on a stderr line can receive it.
    output.log(line);
    let _ = writeln!(stderr, "{line}");
}

pub(crate) fn log_line(output: &Output, line: &str) {
    write_log(output, line, io::stderr().lock());
}

/// Writes each log line to the socket and to standard error.
struct Logger(Output);

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!("{} (sim) {}", record.level(), record.args()).replace('\n', " ");
        log_line(&self.0, &line);
    }

    fn flush(&self) {}
}

/// Sends the process's log to `output` too.
pub fn log_to(output: Output) {
    static LOGGER: OnceLock<Logger> = OnceLock::new();
    match log::set_logger(LOGGER.get_or_init(|| Logger(output))) {
        Err(error) => eprintln!("logging stays off the socket: {error}"),
        Ok(()) => log::set_max_level(log::LevelFilter::Info),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(bytes: &[u8]) -> Vec<Piece> {
        let mut splitter = LineSplitter::default();
        bytes
            .iter()
            .filter_map(|&byte| splitter.push(byte))
            .collect()
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| queue.pop()).collect()
    }

    #[test]
    fn only_the_exact_line_resets() {
        assert_eq!(
            split(b"SIM-RESET\nSIM-RESET\r\n SIM-RESET\nSIM-RE"),
            [
                Piece::Reset,
                Piece::Bytes(b"SIM-RESET\r\n".to_vec()),
                Piece::Bytes(b" SIM-RESET\n".to_vec()),
            ]
        );
    }

    #[test]
    fn an_overlong_line_is_passed_on_whole_and_never_resets() {
        let mut bytes = vec![b'x'; SIM_LINE_MAX];
        bytes.extend_from_slice(b"SIM-RESET\n");
        assert_eq!(
            split(&bytes),
            [
                Piece::Bytes(vec![b'x'; SIM_LINE_MAX]),
                Piece::Bytes(b"SIM-RESET\n".to_vec()),
            ]
        );
    }

    #[test]
    fn a_full_queue_drops_log_lines_and_says_how_many() {
        let mut queue = Queue::default();
        for n in 0..QUEUE_MAX + 2 {
            queue.log(n.to_string());
        }
        let lines = drained(&mut queue);
        assert_eq!(lines.len(), QUEUE_MAX + 1);
        assert_eq!(
            lines.last().map(String::as_str),
            Some("W (sim) dropped 2 log lines")
        );
    }

    #[test]
    fn the_queue_holds_1024_lines_behind_a_shot_dump() {
        let mut queue = Queue::default();
        (0..650).for_each(|n| queue.protocol(n.to_string()));
        (650..1_025).for_each(|n| queue.log(n.to_string()));
        let lines = drained(&mut queue);
        assert_eq!(
            lines.get(1_023..),
            Some(["1023".to_owned(), "W (sim) dropped 1 log lines".to_owned()].as_slice())
        );
    }

    #[test]
    fn a_banner_evicts_a_log_line_and_never_a_reply() {
        let mut queue = Queue::default();
        queue.protocol("first".to_owned());
        for n in 1..QUEUE_MAX {
            queue.log(n.to_string());
        }
        queue.banner();
        queue.banner();
        let lines = drained(&mut queue);
        assert_eq!(lines.len(), QUEUE_MAX + 1);
        assert_eq!(lines.first().map(String::as_str), Some("first"));
        assert_eq!(lines.iter().filter(|line| *line == BANNER).count(), 1);
        assert_eq!(
            lines.get(QUEUE_MAX - 2..),
            Some(
                [
                    (QUEUE_MAX - 2).to_string(),
                    BANNER.to_owned(),
                    "W (sim) dropped 1 log lines".to_owned()
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn only_a_stale_socket_is_unlinked() {
        let scratch = crate::nvs::tests::Scratch::new();
        let state = scratch.open();
        let path = state.path().join("remote.sock");
        fs::write(&path, b"kept").unwrap();
        assert!(matches!(
            Server::start(&state),
            Err(BindError::NotASocket { path: found }) if found == path
        ));
        assert_eq!(fs::read(&path).unwrap(), b"kept");
    }

    #[test]
    fn read_resets_partial_and_overlong_lines_when_boot_advances() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let boot = Arc::new(AtomicU64::new(0));
        let (tx, rx) = mpsc::sync_channel(4);
        let reader_boot = Arc::clone(&boot);
        let handle = std::thread::spawn(move || read(&server, 1, &reader_boot, &tx));

        client.write_all(&vec![b'x'; SIM_LINE_MAX]).unwrap();
        let (conn, piece) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(conn, 1);
        assert_eq!(piece, Piece::Bytes(vec![b'x'; SIM_LINE_MAX]));
        client.write_all(b"partial").unwrap();
        std::thread::sleep(Duration::from_millis(20));

        boot.store(1, Ordering::Release);
        client.write_all(b"SIM-RESET\n").unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            (1, Piece::Reset)
        );
        drop(client);
        handle.join().unwrap();
    }

    #[test]
    fn a_client_admitted_on_a_stderr_line_never_receives_that_line() {
        struct AdmitOnWrite {
            output: Output,
            stream: Option<UnixStream>,
        }

        impl Write for AdmitOnWrite {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if let Some(stream) = self.stream.take() {
                    self.output.admit(stream)?;
                }
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let output = Output::default();
        let (_client, server) = UnixStream::pair().unwrap();
        let stderr = AdmitOnWrite {
            output: output.clone(),
            stream: Some(server),
        };
        write_log(&output, "INFO (sim) board child 1 started", stderr);

        assert_eq!(drained(&mut output.state().queue), ["SIM-HELLO"]);

        let mut captured = Vec::new();
        write_log(&output, "INFO (sim) alive 1", &mut captured);
        assert_eq!(captured, b"INFO (sim) alive 1\n");
        assert_eq!(drained(&mut output.state().queue), ["INFO (sim) alive 1"]);
    }
}
