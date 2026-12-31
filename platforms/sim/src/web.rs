//! Specs 01 and 05, the simulator's viewer: a page and its WebSocket, served on loopback only.

use std::io::{self, Cursor, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::str::Utf8Error;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bitcoin_hashes::{Hash, sha1};
use serde::Deserialize;
use tender_fw_ui::{
    Battery, BatteryPercent, ChargeState, HEIGHT, PercentOverFull, Point, ScanText, ScanTextError,
    WIDTH, chain,
};

use crate::ui_loop::{Control, FrameHub, FrameSnapshot};

pub const DEFAULT_PORT: u16 = 8090;
/// The longest request head, through its blank line.
pub const HTTP_HEAD_MAX: usize = 8_192;
/// The longest message a viewer may send, its fragments together.
pub const WS_MSG_MAX: usize = 16_384;
/// The most connections at once, viewers' included.
pub const CONNECTIONS_MAX: usize = 16;
/// The most WebSocket viewers at once.
pub const VIEWERS_MAX: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a peer has to hang up after the last thing written to it.
const CLOSE_WAIT: Duration = Duration::from_secs(1);
const DRAIN_MAX: usize = 65_536;
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
const FRAME_WAIT: Duration = Duration::from_secs(3_600);
/// RFC 6455 §1.3.
const ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const PAGE: &str = include_str!("index.html");
/// `frame-ancestors` keeps another site from framing the page and taking a person's clicks.
const PAGE_HEADERS: &str = "Content-Type: text/html; charset=utf-8\r\n\
     Cache-Control: no-store\r\n\
     Content-Security-Policy: frame-ancestors 'none'\r\n";

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("reading the address bound for port {port}")]
    Address {
        port: u16,
        #[source]
        source: io::Error,
    },
    #[error("binding 127.0.0.1:{port}")]
    Bind {
        port: u16,
        #[source]
        source: io::Error,
    },
    #[error("starting the {name} thread")]
    Spawn {
        name: &'static str,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
enum HeadError {
    #[error("closed after {read} B of a request")]
    Closed { read: usize },
    #[error("reading a request")]
    Io(#[source] io::Error),
    #[error("a request head over {HTTP_HEAD_MAX} B")]
    TooLarge,
}

#[derive(Debug, thiserror::Error)]
enum ConnectionError {
    #[error("taking a viewer's request")]
    Head(#[source] HeadError),
    #[error("{doing} for a viewer")]
    Io {
        doing: &'static str,
        #[source]
        source: io::Error,
    },
}

fn failed(doing: &'static str) -> impl FnOnce(io::Error) -> ConnectionError {
    move |source| ConnectionError::Io { doing, source }
}

/// Why a request is turned away.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Refusal {
    BadRequest,
    Forbidden,
    HeadTooLarge,
    MethodNotAllowed,
    NotFound,
    Unavailable,
    UpgradeRequired,
}

impl Refusal {
    const fn status(self) -> &'static str {
        match self {
            Self::BadRequest => "400 Bad Request",
            Self::Forbidden => "403 Forbidden",
            Self::HeadTooLarge => "431 Request Header Fields Too Large",
            Self::MethodNotAllowed => "405 Method Not Allowed",
            Self::NotFound => "404 Not Found",
            Self::Unavailable => "503 Service Unavailable",
            Self::UpgradeRequired => "426 Upgrade Required",
        }
    }

    const fn headers(self) -> &'static str {
        if matches!(self, Self::UpgradeRequired) {
            "Sec-WebSocket-Version: 13\r\n"
        } else {
            ""
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Route {
    Page,
    Socket { accept: String },
}

/// The value of the one header named `name`, `None` if there is none or more than one.
fn header<'a>(headers: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    let mut values = headers
        .iter()
        .filter(|(found, _)| found.eq_ignore_ascii_case(name))
        .map(|&(_, value)| value);
    values.next().filter(|_| values.next().is_none())
}

/// RFC 6455 §4.2.2's `Sec-WebSocket-Accept`.
fn accept_key(key: &str) -> String {
    let hash = sha1::Hash::hash(format!("{key}{ACCEPT_GUID}").as_bytes());
    STANDARD.encode(hash.to_byte_array())
}

/// What the request head asks of the server bound to `port`. `Host` and `Origin` must name it,
/// so that neither a rebound DNS name nor another site's page reaches the board.
fn route(head: &[u8], port: u16) -> Result<Route, Refusal> {
    let head = std::str::from_utf8(head).map_err(|_| Refusal::BadRequest)?;
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(path), Some("HTTP/1.1"), None) = (
        request.next(),
        request.next(),
        request.next(),
        request.next(),
    ) else {
        return Err(Refusal::BadRequest);
    };
    let headers = lines
        .take_while(|line| !line.is_empty())
        .map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name, value.trim()))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(Refusal::BadRequest)?;
    let ours = |value: &str, scheme: &str| {
        ["127.0.0.1", "localhost"]
            .iter()
            .any(|host| value == format!("{scheme}{host}:{port}"))
    };
    if !header(&headers, "Host").is_some_and(|host| ours(host, "")) {
        return Err(Refusal::Forbidden);
    }
    if method != "GET" {
        return Err(Refusal::MethodNotAllowed);
    }
    match path {
        "/" => Ok(Route::Page),
        "/ws" => {
            if !header(&headers, "Origin").is_some_and(|origin| ours(origin, "http://")) {
                return Err(Refusal::Forbidden);
            }
            if header(&headers, "Sec-WebSocket-Version") != Some("13") {
                return Err(Refusal::UpgradeRequired);
            }
            let upgrades = header(&headers, "Upgrade")
                .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
                && header(&headers, "Connection").is_some_and(|value| {
                    value
                        .split(',')
                        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
                });
            header(&headers, "Sec-WebSocket-Key")
                .filter(|key| upgrades && STANDARD.decode(key).is_ok_and(|key| key.len() == 16))
                .map(|key| Route::Socket {
                    accept: accept_key(key),
                })
                .ok_or(Refusal::BadRequest)
        }
        _ => Err(Refusal::NotFound),
    }
}

/// The head through its blank line and the bytes after it, within [`REQUEST_TIMEOUT`] in all.
fn read_head(mut stream: &TcpStream) -> Result<(Vec<u8>, Vec<u8>), HeadError> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut head = Vec::new();
    let mut chunk = [0; 1_024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HeadError::Io(io::ErrorKind::TimedOut.into()));
        }
        stream.set_read_timeout(Some(left)).map_err(HeadError::Io)?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err(HeadError::Closed { read: head.len() }),
            Ok(read) => head.extend(chunk.iter().take(read)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(HeadError::Io(error)),
        }
        match head.windows(4).position(|window| window == b"\r\n\r\n") {
            Some(at) if at + 4 <= HTTP_HEAD_MAX => {
                let rest = head.split_off(at + 4);
                return Ok((head, rest));
            }
            Some(_) => return Err(HeadError::TooLarge),
            None if head.len() >= HTTP_HEAD_MAX => return Err(HeadError::TooLarge),
            None => {}
        }
    }
}

/// Writes a whole response and ends the sending side.
fn respond(mut stream: &TcpStream, status: &str, headers: &str, body: &str) -> io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let response = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.shutdown(Shutdown::Write)
}

// Closing on unread bytes resets the connection, which loses what was just written.
fn drain(mut stream: &TcpStream) {
    let deadline = Instant::now() + CLOSE_WAIT;
    let mut chunk = [0; 1_024];
    let mut room = DRAIN_MAX;
    while room > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => room = room.saturating_sub(read),
        }
    }
}

fn refuse(stream: &TcpStream, refusal: Refusal) -> Result<(), ConnectionError> {
    respond(stream, refusal.status(), refusal.headers(), "").map_err(failed("refusing"))?;
    drain(stream);
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Opcode {
    Binary,
    Close,
    Continuation,
    Ping,
    Pong,
    Text,
}

impl Opcode {
    const fn code(self) -> u8 {
        match self {
            Self::Binary => 0x2,
            Self::Close => 0x8,
            Self::Continuation => 0x0,
            Self::Ping => 0x9,
            Self::Pong => 0xA,
            Self::Text => 0x1,
        }
    }

    const fn is_control(self) -> bool {
        matches!(self, Self::Close | Self::Ping | Self::Pong)
    }
}

impl TryFrom<u8> for Opcode {
    type Error = u8;

    fn try_from(code: u8) -> Result<Self, Self::Error> {
        [
            Self::Binary,
            Self::Close,
            Self::Continuation,
            Self::Ping,
            Self::Pong,
            Self::Text,
        ]
        .into_iter()
        .find(|opcode| opcode.code() == code)
        .ok_or(code)
    }
}

/// Why a viewer's frames are no longer read (RFC 6455 §5 and §7.4.1).
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("a binary message, which no viewer sends")]
    Binary,
    #[error("a fragmented {opcode:?} frame")]
    FragmentedControl { opcode: Opcode },
    #[error("reading a frame")]
    Io(#[source] io::Error),
    #[error("a control frame of {len} B, above 125 B")]
    LongControl { len: u64 },
    #[error("a text message that is not UTF-8")]
    NotUtf8(#[source] Utf8Error),
    #[error("a {opcode:?} frame out of place")]
    OutOfPlace { opcode: Opcode },
    #[error("reserved bits {bits:#04x} set")]
    Reserved { bits: u8 },
    #[error("a message of {len} B, above {WS_MSG_MAX} B")]
    TooLong { len: u64 },
    #[error("an unknown opcode {opcode:#x}")]
    UnknownOpcode { opcode: u8 },
    #[error("an unmasked frame")]
    Unmasked,
}

impl ReadError {
    /// The status to close with, `None` when the connection itself failed.
    const fn close_code(&self) -> Option<u16> {
        match self {
            Self::Binary => Some(1003),
            Self::FragmentedControl { .. }
            | Self::LongControl { .. }
            | Self::OutOfPlace { .. }
            | Self::Reserved { .. }
            | Self::UnknownOpcode { .. }
            | Self::Unmasked => Some(1002),
            Self::Io(_) => None,
            Self::NotUtf8(_) => Some(1007),
            Self::TooLong { .. } => Some(1009),
        }
    }
}

fn array<const N: usize>(input: &mut impl Read) -> Result<[u8; N], ReadError> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).map_err(ReadError::Io)?;
    Ok(bytes)
}

/// A client frame's head, its payload still unread.
struct FrameHead {
    fin: bool,
    opcode: Opcode,
    len: u64,
    mask: [u8; 4],
}

impl FrameHead {
    fn read(input: &mut impl Read) -> Result<Self, ReadError> {
        let [first, second] = array(input)?;
        if first & 0x70 != 0 {
            return Err(ReadError::Reserved { bits: first & 0x70 });
        }
        let opcode =
            Opcode::try_from(first & 0x0f).map_err(|opcode| ReadError::UnknownOpcode { opcode })?;
        if second & 0x80 == 0 {
            return Err(ReadError::Unmasked);
        }
        let len = match second & 0x7f {
            126 => u64::from(u16::from_be_bytes(array(input)?)),
            127 => u64::from_be_bytes(array(input)?),
            short => u64::from(short),
        };
        let fin = first & 0x80 != 0;
        if opcode.is_control() && !fin {
            return Err(ReadError::FragmentedControl { opcode });
        }
        if opcode.is_control() && len > 125 {
            return Err(ReadError::LongControl { len });
        }
        Ok(Self {
            fin,
            opcode,
            len,
            mask: array(input)?,
        })
    }

    /// The payload unmasked. The caller bounds `len` first, as this allocates it.
    fn payload(&self, input: &mut impl Read) -> Result<Vec<u8>, ReadError> {
        let len = usize::try_from(self.len).map_err(|_| ReadError::TooLong { len: self.len })?;
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes).map_err(ReadError::Io)?;
        bytes
            .iter_mut()
            .zip(self.mask.iter().cycle())
            .for_each(|(byte, key)| *byte ^= key);
        Ok(bytes)
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Message {
    /// Its status code, or nothing.
    Close(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Text(String),
}

/// Reassembles messages from frames, control frames passing between fragments.
#[derive(Debug, Default)]
struct Messages {
    /// A text message's fragments so far.
    partial: Option<Vec<u8>>,
}

impl Messages {
    fn receive(&mut self, input: &mut impl Read) -> Result<Message, ReadError> {
        loop {
            let head = FrameHead::read(input)?;
            let opcode = head.opcode;
            match opcode {
                Opcode::Binary => return Err(ReadError::Binary),
                Opcode::Close => {
                    let payload = head.payload(input)?;
                    let status = payload.get(..2).map_or_default(<[u8]>::to_vec);
                    return Ok(Message::Close(status));
                }
                Opcode::Continuation | Opcode::Text => {
                    let mut message = match (opcode, self.partial.take()) {
                        (Opcode::Continuation, Some(partial)) => partial,
                        (Opcode::Text, None) => Vec::new(),
                        _ => return Err(ReadError::OutOfPlace { opcode }),
                    };
                    let len = head.len.saturating_add(message.len() as u64);
                    if len > WS_MSG_MAX as u64 {
                        return Err(ReadError::TooLong { len });
                    }
                    message.append(&mut head.payload(input)?);
                    if head.fin {
                        return String::from_utf8(message)
                            .map(Message::Text)
                            .map_err(|error| ReadError::NotUtf8(error.utf8_error()));
                    }
                    self.partial = Some(message);
                }
                Opcode::Ping => return head.payload(input).map(Message::Ping),
                Opcode::Pong => return head.payload(input).map(|_| Message::Pong),
            }
        }
    }
}

/// A final, unmasked server frame's head.
fn server_head(opcode: Opcode, len: usize) -> Vec<u8> {
    let mut head = vec![0x80 | opcode.code()];
    if let Some(short) = u8::try_from(len).ok().filter(|&short| short < 126) {
        head.push(short);
    } else if let Ok(medium) = u16::try_from(len) {
        head.push(126);
        head.extend(medium.to_be_bytes());
    } else {
        head.push(127);
        head.extend((len as u64).to_be_bytes());
    }
    head
}

fn send(mut stream: &TcpStream, opcode: Opcode, payload: &[u8]) -> io::Result<()> {
    stream.write_all(&server_head(opcode, payload.len()))?;
    stream.write_all(payload)
}

/// A viewer's command, as the page writes it.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Command {
    /// No `percent` takes the battery away.
    Battery {
        percent: Option<u8>,
        #[serde(default)]
        charging: bool,
    },
    /// Neither coordinate lifts the finger.
    Pointer {
        x: Option<i32>,
        y: Option<i32>,
    },
    Reboot,
    Scan {
        text: String,
    },
    Sleep,
    Wake,
    Wipe,
}

#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("setting the battery")]
    Battery(#[source] PercentOverFull),
    #[error("reading a command")]
    Json(#[source] serde_json::Error),
    #[error("a pointer off the panel at x {x:?}, y {y:?}")]
    Pointer { x: Option<i32>, y: Option<i32> },
    #[error("taking a pasted scan")]
    Scan(#[source] ScanTextError),
}

fn point(x: Option<i32>, y: Option<i32>) -> Result<Option<Point>, CommandError> {
    let on_panel = |at: i32, size: u32| u32::try_from(at).is_ok_and(|at| at < size);
    match (x, y) {
        (None, None) => Ok(None),
        (Some(at_x), Some(at_y)) if on_panel(at_x, WIDTH) && on_panel(at_y, HEIGHT) => {
            Ok(Some(Point::new(at_x, at_y)))
        }
        _ => Err(CommandError::Pointer { x, y }),
    }
}

fn command(text: &str, client: u64) -> Result<Control, CommandError> {
    Ok(
        match serde_json::from_str::<Command>(text).map_err(CommandError::Json)? {
            Command::Battery { percent, charging } => Control::Battery(
                percent
                    .map(|percent| {
                        BatteryPercent::try_from(percent).map(|percent| Battery {
                            charge: if charging {
                                ChargeState::Charging
                            } else {
                                ChargeState::Discharging
                            },
                            percent: Some(percent),
                        })
                    })
                    .transpose()
                    .map_err(CommandError::Battery)?,
            ),
            Command::Pointer { x, y } => Control::Pointer {
                client,
                point: point(x, y)?,
            },
            Command::Reboot => Control::Reboot,
            Command::Scan { text } => {
                Control::Scan(ScanText::new(text).map_err(CommandError::Scan)?)
            }
            Command::Sleep => Control::Sleep,
            Command::Wake => Control::Wake,
            Command::Wipe => Control::Wipe,
        },
    )
}

#[derive(Debug, Eq, PartialEq)]
enum End {
    /// Echo or send a close frame with this payload.
    Close(Vec<u8>),
    /// The connection is finished with.
    Gone,
}

/// What a viewer's writer has yet to send, one of each at most, so nothing stale queues.
#[derive(Debug, Default)]
struct ClientOut {
    end: Option<End>,
    frame: Option<Arc<FrameSnapshot>>,
    pong: Option<Vec<u8>>,
}

impl ClientOut {
    const fn is_empty(&self) -> bool {
        self.end.is_none() && self.frame.is_none() && self.pong.is_none()
    }
}

#[derive(Debug, Default)]
struct Outbox {
    out: Mutex<ClientOut>,
    changed: Condvar,
}

impl Outbox {
    fn out(&self) -> MutexGuard<'_, ClientOut> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn post(&self, change: impl FnOnce(&mut ClientOut)) {
        change(&mut self.out());
        self.changed.notify_one();
    }

    fn wait(&self) -> ClientOut {
        let mut out = self
            .changed
            .wait_while(self.out(), |out| out.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *out)
    }
}

fn deliver(stream: &TcpStream, outbox: &Outbox) -> io::Result<()> {
    loop {
        let due = outbox.wait();
        if let Some(pong) = due.pong {
            send(stream, Opcode::Pong, &pong)?;
        }
        match due.end {
            Some(End::Close(payload)) => return send(stream, Opcode::Close, &payload),
            Some(End::Gone) => return Ok(()),
            None => {}
        }
        if let Some(frame) = due.frame {
            let status = serde_json::to_string(&frame.status)?;
            send(stream, Opcode::Text, status.as_bytes())?;
            send(stream, Opcode::Binary, &frame.rgb565)?;
        }
    }
}

/// The writer thread, the only one to write to an upgraded connection.
fn write_to(stream: &TcpStream, outbox: &Outbox, client: u64) {
    let how = match deliver(stream, outbox) {
        Ok(()) => Shutdown::Write,
        Err(error) => {
            log::warn!("disconnecting viewer {client}, writing to it: {error}");
            // Both, so the blocked reader wakes and gives up the viewer's slot.
            Shutdown::Both
        }
    };
    // Fails only if the viewer has gone already.
    stream.shutdown(how).ok();
}

#[derive(Debug, Default)]
struct Audience {
    latest: Option<Arc<FrameSnapshot>>,
    outboxes: Vec<(u64, Arc<Outbox>)>,
}

#[derive(Debug, Default)]
struct Viewers(Mutex<Audience>);

impl Viewers {
    fn audience(&self) -> MutexGuard<'_, Audience> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn join(&self, client: u64, outbox: Arc<Outbox>) {
        let mut audience = self.audience();
        if let Some(frame) = audience.latest.clone() {
            outbox.post(|out| out.frame = Some(frame));
        }
        audience.outboxes.push((client, outbox));
    }

    fn leave(&self, client: u64) {
        self.audience()
            .outboxes
            .retain(|(other, _)| *other != client);
    }

    fn show(&self, frame: &Arc<FrameSnapshot>) {
        let mut audience = self.audience();
        audience.latest = Some(Arc::clone(frame));
        for (_, outbox) in &audience.outboxes {
            outbox.post(|out| out.frame = Some(Arc::clone(frame)));
        }
    }
}

/// One of a bounded number of places, given back on drop.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(taken: &Arc<AtomicUsize>, most: usize) -> Option<Self> {
        taken
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < most).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(taken)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Shared {
    port: u16,
    connections: Arc<AtomicUsize>,
    viewing: Arc<AtomicUsize>,
    next_client: AtomicU64,
    viewers: Viewers,
    controls: SyncSender<Control>,
}

fn hear(
    input: &mut impl Read,
    client: u64,
    outbox: &Outbox,
    controls: &SyncSender<Control>,
) -> End {
    let mut messages = Messages::default();
    loop {
        match messages.receive(input) {
            Ok(Message::Close(status)) => return End::Close(status),
            Ok(Message::Ping(payload)) => outbox.post(|out| out.pong = Some(payload)),
            Ok(Message::Pong) => {}
            Ok(Message::Text(text)) => match command(&text, client) {
                Ok(control) => {
                    if controls.send(control).is_err() {
                        return End::Gone;
                    }
                }
                Err(error) => log::warn!("viewer {client}: {}", chain(&error)),
            },
            Err(error) => {
                log::info!("viewer {client}: {}", chain(&error));
                return error
                    .close_code()
                    .map_or(End::Gone, |code| End::Close(code.to_be_bytes().to_vec()));
            }
        }
    }
}

fn view(
    stream: &TcpStream,
    early: Vec<u8>,
    accept: &str,
    shared: &Shared,
) -> Result<(), ConnectionError> {
    // A viewer of a still screen sends nothing for as long as it likes.
    stream
        .set_read_timeout(None)
        .map_err(failed("clearing the read timeout"))?;
    stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .map_err(failed("setting the write timeout"))?;
    stream
        .set_nodelay(true)
        .map_err(failed("turning off Nagle's delay"))?;
    let half = stream.try_clone().map_err(failed("cloning the socket"))?;
    let mut raw = stream;
    raw.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .as_bytes(),
    )
    .map_err(failed("accepting the upgrade"))?;
    let client = shared.next_client.fetch_add(1, Ordering::Relaxed);
    let outbox = Arc::new(Outbox::default());
    let outgoing = Arc::clone(&outbox);
    let writer = spawn("sim-ws-writer", move || write_to(&half, &outgoing, client))
        .map_err(failed("starting the writer thread"))?;
    shared.viewers.join(client, Arc::clone(&outbox));
    let end = hear(
        &mut Cursor::new(early).chain(stream),
        client,
        &outbox,
        &shared.controls,
    );
    shared.viewers.leave(client);
    outbox.post(|out| out.end = Some(end));
    // Lifts a finger the viewer left down. Fails only once the UI loop has gone.
    shared.controls.send(Control::Disconnect { client }).ok();
    drain(stream);
    // An error is the writer's panic, which has already been reported.
    writer.join().ok();
    Ok(())
}

fn serve(stream: &TcpStream, shared: &Shared) -> Result<(), ConnectionError> {
    let (head, early) = match read_head(stream) {
        Err(HeadError::TooLarge) => return refuse(stream, Refusal::HeadTooLarge),
        head => head.map_err(ConnectionError::Head)?,
    };
    match route(&head, shared.port) {
        Err(refusal) => refuse(stream, refusal),
        Ok(Route::Page) => {
            respond(stream, "200 OK", PAGE_HEADERS, PAGE).map_err(failed("sending the page"))?;
            drain(stream);
            Ok(())
        }
        Ok(Route::Socket { accept }) => match Slot::take(&shared.viewing, VIEWERS_MAX) {
            None => refuse(stream, Refusal::Unavailable),
            Some(_viewing) => view(stream, early, &accept, shared),
        },
    }
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name(name.to_owned()).spawn(run)
}

fn admit(stream: TcpStream, shared: &Arc<Shared>) -> io::Result<()> {
    let Some(slot) = Slot::take(&shared.connections, CONNECTIONS_MAX) else {
        let refusal = Refusal::Unavailable;
        // Not drained, which would hold up the next connection.
        return respond(&stream, refusal.status(), refusal.headers(), "");
    };
    let shared = Arc::clone(shared);
    spawn("sim-http-client", move || {
        let _slot = slot;
        if let Err(error) = serve(&stream, &shared) {
            log::info!("{}", chain(&error));
        }
    })
    .map(drop)
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) -> ! {
    loop {
        let admitted = listener
            .accept()
            .and_then(|(stream, _)| admit(stream, shared));
        if let Err(error) = admitted {
            log::warn!("taking a viewer's connection: {error}");
            std::thread::sleep(ACCEPT_RETRY);
        }
    }
}

fn broadcast(frames: &FrameHub, viewers: &Viewers) -> ! {
    let mut seen = 0;
    loop {
        if let Some(frame) = frames.newer(seen, FRAME_WAIT) {
            seen = frame.seq;
            viewers.show(&frame);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Server {
    pub addr: SocketAddr,
}

impl Server {
    /// Binds `127.0.0.1` only; port 0 takes any free one, reported in `addr`.
    pub fn start(
        port: u16,
        frames: Arc<FrameHub>,
        controls: SyncSender<Control>,
    ) -> Result<Self, ServeError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|source| ServeError::Bind { port, source })?;
        let addr = listener
            .local_addr()
            .map_err(|source| ServeError::Address { port, source })?;
        let shared = Arc::new(Shared {
            port: addr.port(),
            connections: Arc::default(),
            viewing: Arc::default(),
            next_client: AtomicU64::new(0),
            viewers: Viewers::default(),
            controls,
        });
        let showing = Arc::clone(&shared);
        let name = "sim-viewers";
        spawn(name, move || broadcast(&frames, &showing.viewers))
            .map_err(|source| ServeError::Spawn { name, source })?;
        let name = "sim-http";
        spawn(name, move || accept(&listener, &shared))
            .map_err(|source| ServeError::Spawn { name, source })?;
        Ok(Self { addr })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use tender_core::network::Network as CoreNetwork;
    use tender_core::scan::{Destination, destination};
    use tender_fw_ui::PIXELS;

    use super::*;
    use crate::ui_loop::{CONTROLS_MAX, SimStatus};

    const PATIENCE: Duration = Duration::from_secs(30);
    const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

    struct Served {
        port: u16,
        controls: Receiver<Control>,
        frames: Arc<FrameHub>,
    }

    fn served() -> Served {
        let frames = Arc::new(FrameHub::default());
        let (to_board, controls) = mpsc::sync_channel(CONTROLS_MAX);
        let server = Server::start(0, Arc::clone(&frames), to_board).unwrap();
        assert!(server.addr.ip().is_loopback());
        Served {
            port: server.addr.port(),
            controls,
            frames,
        }
    }

    fn upgrade(host: &str, origin: &str, version: &str) -> String {
        format!(
            "GET /ws HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nUpgrade: websocket\r\n\
             Connection: keep-alive, Upgrade\r\nSec-WebSocket-Key: {KEY}\r\n\
             Sec-WebSocket-Version: {version}\r\n\r\n"
        )
    }

    fn own_upgrade(port: u16) -> String {
        let host = format!("127.0.0.1:{port}");
        upgrade(&host, &format!("http://{host}"), "13")
    }

    fn connect(port: u16) -> TcpStream {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        stream
    }

    /// The response's head, read no further than its blank line.
    fn response(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.extend(byte);
        }
        String::from_utf8(head).unwrap()
    }

    fn status_of(port: u16, request: &str) -> String {
        let mut stream = connect(port);
        stream.write_all(request.as_bytes()).unwrap();
        response(&mut stream).lines().next().unwrap().to_owned()
    }

    fn viewer(port: u16) -> TcpStream {
        let mut stream = connect(port);
        stream.write_all(own_upgrade(port).as_bytes()).unwrap();
        let head = response(&mut stream);
        assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
        assert!(head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
        stream
    }

    /// A masked client frame, `first` being its first byte.
    fn frame(first: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [1, 2, 3, 4];
        let mut bytes = vec![first];
        match u8::try_from(payload.len()) {
            Ok(len) if len < 126 => bytes.push(0x80 | len),
            _ => {
                bytes.push(0x80 | 0x7e);
                bytes.extend(u16::try_from(payload.len()).unwrap().to_be_bytes());
            }
        }
        bytes.extend(mask);
        bytes.extend(payload.iter().zip(mask.iter().cycle()).map(|(b, k)| b ^ k));
        bytes
    }

    /// The next server frame's first byte and payload.
    fn received(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let [first, second] = array(stream).unwrap();
        let len = match second {
            126 => u64::from(u16::from_be_bytes(array(stream).unwrap())),
            127 => u64::from_be_bytes(array(stream).unwrap()),
            short => u64::from(short),
        };
        let mut payload = vec![0; usize::try_from(len).unwrap()];
        stream.read_exact(&mut payload).unwrap();
        (first, payload)
    }

    fn close_status(stream: &mut TcpStream) -> u16 {
        let (first, payload) = received(stream);
        assert_eq!(first, 0x88);
        u16::from_be_bytes(payload.try_into().unwrap())
    }

    fn next_control(served: &Served) -> Control {
        served.controls.recv_timeout(PATIENCE).unwrap()
    }

    fn snapshot_status() -> SimStatus {
        SimStatus {
            network: "regtest".to_owned(),
            live: true,
            asleep: false,
            camera: true,
            boot: 2,
            nvs: vec![("mode".to_owned(), 1)],
        }
    }

    #[test]
    fn the_accept_key_is_rfc_6455s() {
        assert_eq!(accept_key(KEY), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn a_request_is_routed_by_its_host_origin_version_and_path() {
        let routed = |request: &str| route(request.as_bytes(), 8090);
        let get = |path: &str, host: &str| format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let socket = Ok(Route::Socket {
            accept: accept_key(KEY),
        });

        assert_eq!(routed(&get("/", "127.0.0.1:8090")), Ok(Route::Page));
        assert_eq!(routed(&get("/", "localhost:8090")), Ok(Route::Page));
        for host in ["127.0.0.1", "127.0.0.1:8091", "evil.example:8090"] {
            assert_eq!(routed(&get("/", host)), Err(Refusal::Forbidden), "{host}");
        }
        assert_eq!(
            routed("GET / HTTP/1.1\r\nHost: localhost:8090\r\nHost: localhost:8090\r\n\r\n"),
            Err(Refusal::Forbidden)
        );
        assert_eq!(routed(&get("/x", "localhost:8090")), Err(Refusal::NotFound));
        assert_eq!(
            routed("POST / HTTP/1.1\r\nHost: localhost:8090\r\n\r\n"),
            Err(Refusal::MethodNotAllowed)
        );
        assert_eq!(routed("GET /\r\n\r\n"), Err(Refusal::BadRequest));

        let ws = |origin: &str, version: &str| routed(&upgrade("localhost:8090", origin, version));
        assert_eq!(ws("http://localhost:8090", "13"), socket);
        assert_eq!(ws("http://127.0.0.1:8090", "13"), socket);
        for origin in ["http://evil.example", "https://localhost:8090", "null"] {
            assert_eq!(ws(origin, "13"), Err(Refusal::Forbidden), "{origin}");
        }
        assert_eq!(
            ws("http://localhost:8090", "8"),
            Err(Refusal::UpgradeRequired)
        );
    }

    #[test]
    fn the_server_answers_each_request_with_its_status() {
        let served = served();
        let port = served.port;
        let host = format!("127.0.0.1:{port}");
        let origin = format!("http://{host}");

        assert_eq!(
            status_of(port, "GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n"),
            "HTTP/1.1 403 Forbidden"
        );
        assert_eq!(
            status_of(port, &upgrade(&host, "http://evil.example", "13")),
            "HTTP/1.1 403 Forbidden"
        );
        assert_eq!(
            status_of(port, &upgrade(&host, &origin, "8")),
            "HTTP/1.1 426 Upgrade Required"
        );
        let long = format!(
            "GET / HTTP/1.1\r\nHost: {host}\r\nX: {}\r\n\r\n",
            "x".repeat(HTTP_HEAD_MAX)
        );
        assert_eq!(
            status_of(port, &long),
            "HTTP/1.1 431 Request Header Fields Too Large"
        );

        let mut stream = connect(port);
        write!(stream, "GET / HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
        assert!(
            page.contains("Content-Security-Policy: frame-ancestors 'none'\r\n"),
            "{page}"
        );
        assert!(page.ends_with(PAGE));
        assert!(PAGE.contains("SIMULATED WALLET"));
        assert!(PAGE.contains("LIVE NODE (${status.network})"));
        assert!(PAGE.contains(".badge.live { background: #ff4d4d; }"));
    }

    #[test]
    fn a_bad_frame_closes_with_its_status() {
        let served = served();
        let half = vec![b'x'; 9_000];
        let cases: [(&str, Vec<u8>, u16); 10] = [
            ("unmasked", vec![0x81, 0x01, b'x'], 1002),
            ("reserved bit", frame(0xc1, b"x"), 1002),
            ("unknown opcode", frame(0x83, b"x"), 1002),
            ("fragmented ping", frame(0x09, b"x"), 1002),
            ("long ping", frame(0x89, &[0; 126]), 1002),
            ("stray continuation", frame(0x80, b"x"), 1002),
            ("binary", frame(0x82, b"x"), 1003),
            ("not UTF-8", frame(0x81, &[0xff]), 1007),
            // Only the head, so the refusal cannot have waited for the payload.
            (
                "declared too long",
                vec![0x81, 0xfe, 0x40, 0x01, 1, 2, 3, 4],
                1009,
            ),
            (
                "too long in fragments",
                [frame(0x01, &half), frame(0x80, &half)].concat(),
                1009,
            ),
        ];
        for (name, bytes, status) in cases {
            let mut stream = viewer(served.port);
            stream.write_all(&bytes).unwrap();
            assert_eq!(close_status(&mut stream), status, "{name}");
        }
    }

    #[test]
    fn a_ping_between_fragments_is_answered_and_the_message_still_read() {
        let served = served();
        let mut stream = viewer(served.port);
        stream.write_all(&frame(0x01, br#"{"type":"#)).unwrap();
        stream.write_all(&frame(0x89, b"here")).unwrap();
        assert_eq!(received(&mut stream), (0x8a, b"here".to_vec()));
        stream.write_all(&frame(0x80, br#""sleep"}"#)).unwrap();
        assert_eq!(next_control(&served), Control::Sleep);
    }

    #[test]
    fn a_viewer_gets_the_frame_drives_the_board_and_disconnects() {
        let served = served();
        served
            .frames
            .publish(vec![7; PIXELS * 2], snapshot_status());
        let mut stream = viewer(served.port);

        let (first, status) = received(&mut stream);
        assert_eq!(first, 0x81);
        assert_eq!(
            String::from_utf8(status).unwrap(),
            r#"{"network":"regtest","live":true,"asleep":false,"camera":true,"boot":2,"nvs":[["mode",1]]}"#
        );
        let (first, pixels) = received(&mut stream);
        assert_eq!((first, pixels.len()), (0x82, 307_200));
        assert_eq!(pixels, vec![7; 307_200]);

        stream
            .write_all(&frame(0x81, br#"{"type":"pointer","x":160,"y":444}"#))
            .unwrap();
        stream
            .write_all(&frame(0x81, br#"{"type":"reboot"}"#))
            .unwrap();
        assert_eq!(
            next_control(&served),
            Control::Pointer {
                client: 0,
                point: Some(Point::new(160, 444)),
            }
        );
        assert_eq!(next_control(&served), Control::Reboot);

        stream.write_all(&frame(0x88, &[0x03, 0xe8])).unwrap();
        assert_eq!(close_status(&mut stream), 1000);
        assert_eq!(next_control(&served), Control::Disconnect { client: 0 });
    }

    #[test]
    fn a_viewer_past_the_cap_is_refused_until_one_leaves() {
        let served = served();
        let mut viewers: Vec<_> = (0..VIEWERS_MAX).map(|_| viewer(served.port)).collect();
        assert_eq!(
            status_of(served.port, &own_upgrade(served.port)),
            "HTTP/1.1 503 Service Unavailable"
        );

        // No frame was ever published: the writer must leave without one.
        drop(viewers.pop());
        assert!(matches!(next_control(&served), Control::Disconnect { .. }));
        let deadline = Instant::now() + PATIENCE;
        while status_of(served.port, &own_upgrade(served.port))
            != "HTTP/1.1 101 Switching Protocols"
        {
            assert!(Instant::now() < deadline, "the slot was never given back");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_connection_past_the_cap_is_refused() {
        let served = served();
        let _held: Vec<_> = (0..CONNECTIONS_MAX).map(|_| connect(served.port)).collect();
        assert_eq!(
            response(&mut connect(served.port)).lines().next(),
            Some("HTTP/1.1 503 Service Unavailable")
        );
    }

    #[test]
    fn only_the_request_is_timed_and_an_idle_viewer_stays() {
        let served = served();
        let mut silent = connect(served.port);
        let mut stream = viewer(served.port);
        std::thread::sleep(REQUEST_TIMEOUT + Duration::from_secs(1));
        assert_eq!(silent.read(&mut [0]).unwrap(), 0);
        stream.write_all(&frame(0x89, b"")).unwrap();
        assert_eq!(received(&mut stream), (0x8a, Vec::new()));
    }

    #[test]
    fn a_viewer_that_stops_reading_is_disconnected() {
        let served = served();
        let _stuck = viewer(served.port);
        let deadline = Instant::now() + PATIENCE;
        let control = std::iter::repeat_with(|| {
            assert!(Instant::now() < deadline, "the viewer was never dropped");
            served
                .frames
                .publish(vec![0; PIXELS * 2], snapshot_status());
            served.controls.recv_timeout(Duration::from_millis(50)).ok()
        })
        .flatten()
        .next();
        assert_eq!(control, Some(Control::Disconnect { client: 0 }));
    }

    #[test]
    fn each_command_becomes_its_control() {
        let battery = |charge, percent: u8| {
            Control::Battery(Some(Battery {
                charge,
                percent: Some(BatteryPercent::try_from(percent).unwrap()),
            }))
        };
        let cases = [
            (
                r#"{"type":"battery","percent":85,"charging":true}"#,
                battery(ChargeState::Charging, 85),
            ),
            (
                r#"{"type":"battery","percent":5,"charging":false}"#,
                battery(ChargeState::Discharging, 5),
            ),
            (
                r#"{"type":"battery","percent":null}"#,
                Control::Battery(None),
            ),
            (
                r#"{"type":"pointer","x":null,"y":null}"#,
                Control::Pointer {
                    client: 3,
                    point: None,
                },
            ),
            (r#"{"type":"reboot"}"#, Control::Reboot),
            (
                r#"{"type":"scan","text":"WIFI:S:net;;"}"#,
                Control::Scan(ScanText::new("WIFI:S:net;;").unwrap()),
            ),
            (r#"{"type":"sleep"}"#, Control::Sleep),
            (r#"{"type":"wake"}"#, Control::Wake),
            (r#"{"type":"wipe"}"#, Control::Wipe),
        ];
        for (text, control) in cases {
            assert_eq!(command(text, 3).unwrap(), control, "{text}");
        }
        assert!(matches!(
            command(r#"{"type":"battery","percent":101}"#, 3),
            Err(CommandError::Battery(PercentOverFull(101)))
        ));
        assert!(matches!(
            command(r#"{"type":"pointer","x":320,"y":0}"#, 3),
            Err(CommandError::Pointer {
                x: Some(320),
                y: Some(0)
            })
        ));
        assert!(matches!(
            command(r#"{"type":"pointer","x":1}"#, 3),
            Err(CommandError::Pointer {
                x: Some(1),
                y: None
            })
        ));
        assert!(matches!(
            command(r#"{"type":"erase"}"#, 3),
            Err(CommandError::Json(_))
        ));
    }

    #[test]
    fn every_preset_the_page_offers_is_read() {
        let presets: Vec<_> = PAGE
            .split("<button data-scan=\"")
            .skip(1)
            .map(|rest| {
                let (scan, rest) = rest.split_once('"').unwrap();
                let network = rest
                    .strip_prefix(" data-network=\"")
                    .and_then(|rest| rest.split_once('"'))
                    .map(|(network, _)| network);
                (scan, network)
            })
            .collect();
        assert_eq!(presets.len(), 5);
        let mut bolt11 = 0;
        let mut onchain = 0;
        for (scan, network) in presets {
            let network = match network {
                None => {
                    assert!(tender_fw_wifi::parse_wifi_qr(scan).is_ok(), "{scan}");
                    continue;
                }
                Some("mutinynet") => CoreNetwork::Signet,
                Some("regtest") => CoreNetwork::Regtest,
                Some(other) => panic!("a preset for {other}"),
            };
            match destination(scan, network, Duration::from_hours(500_000)) {
                Ok(Destination::Bolt11(_)) => bolt11 += 1,
                Ok(Destination::OnChain(_)) => onchain += 1,
                other => panic!("unexpected preset parse for {scan}: {other:?}"),
            }
        }
        assert_eq!((bolt11, onchain), (2, 2));
    }
}
