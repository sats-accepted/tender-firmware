//! Spec 05, Console observability and faucet safety: the script and the built host program against
//! a fake faucet and a fake board, which runs the UI's own model behind a pty. No board and no
//! network.

mod common;

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::process::{Command as Process, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bech32::primitives::iter::{ByteIterExt, Fe32IterExt};
use bech32::{Bech32, Fe32, Hrp};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Drawable, Primitive, RgbColor, Size};
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, Signal, kill_process_group};
use tender_fw_remote::{
    Answer, Ask, Command, Id, PanelState, Pointer, Reader, Reply, Script, Status, Tap, Verb,
};
use tender_fw_ui::{
    Answer as Node, Button, Frame, Invoice, InvoiceText, Model, Msat, Network, Paid, PaymentHash,
    Pending, Point, Readings, Report, Request, Sats, Target, Ticket, Time, Typed, draw, dump,
    sample_address,
};

use crate::common::{Fallible, Pty, Scratch, pty, write};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/receive-test.py");
const HOST: &str = env!("CARGO_BIN_EXE_tender-fw-remote-host");
/// Loads the script as a module, so a test can shorten a deadline, named in `argv[2]`.
const LOAD: &str = "
import importlib.util, sys
spec = importlib.util.spec_from_file_location('receive_test', sys.argv[1])
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)
for name, value in (word.split('=') for word in sys.argv[2].split(',') if word):
    setattr(module, name, int(value))
";
const START_MSAT: u64 = 100_000_000;
/// Above this the fake's LSP takes a fee of a hundredth.
const ROOM_SATS: u64 = 20_000;
const BOLT11_TARGET: &str = "tender_ldk_engine::payment::bolt11";
const LSPS2_TARGET: &str = "tender_ldk_engine::liquidity::client::lsps2";
const NODE_TARGET: &str = "tender_fw_runtime::node";
const ROM_LINE: &str = "rst:0x1 (POWERON),boot:0x10f (SPI_FAST_FLASH_BOOT)\r\n";
const NO_ROUTE: &str = "Payment failed: FailureReasonNoRoute";
const NOW: Time = Time(Duration::from_hours(490_032));
/// A tap here is the script's `reset`, as a pty has no lines to reset a board by.
const RESET: Point = Point::new(0, 0);

/// What the faucet does with one payment asked of it.
#[derive(Clone, Copy, Debug)]
enum Faucet {
    Drops,
    Error(&'static str),
    Garbage,
    /// The script and all it started get SIGINT, as from a terminal.
    Interrupts,
    /// Pays, then says it found no route.
    PaysAndDenies,
    Pays,
    /// `302` back to the callback itself.
    RedirectsBack,
    /// `302` to another server.
    RedirectsElsewhere,
    SaysOk,
    Silent,
}

/// What a board does wrong.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    /// Back on an unpaid invoice's screen is answered and does nothing.
    BackIgnored,
    /// The screen's and the console's invoice asks twice what was typed.
    CodeAsksMore,
    /// The console's invoice goes on past the screen's.
    LoggedLonger,
    /// The console's invoice is not the screen's.
    LoggedOther,
    /// A followed invoice's payment logs no `paid` line.
    NoPaidLine,
    /// The screen after a payment holds a code that does not read.
    ReceivedUnreadable,
    /// The recorded line counts a character more than the invoice has.
    RecordedLength,
    /// The balance grows by a millisatoshi less than was received.
    ShortBalance,
    /// The board crashes once an invoice's screen is shot.
    ResetsAfterAShot,
    /// The board crashes once it has logged a payment it no longer follows.
    ResetsAfterArrival,
    /// LDK logs a spendable-output line containing ", spendable " before the status line.
    SpendableOutputLog,
    /// A millisatoshi more than the fee is withheld.
    Withholds,
}

struct Issued {
    bolt11: String,
    hash: String,
    msat: u64,
    fee_msat: u64,
    ticket: Ticket,
    followed: bool,
    paid: bool,
}

struct Board<'a> {
    master: &'a OwnedFd,
    fault: Option<Fault>,
    model: Model,
    balance_msat: u64,
    issued: Vec<Issued>,
    /// The last shot of an unpaid invoice's screen.
    invoice_shot: Frame,
}

#[derive(Default)]
struct Setup {
    args: &'static [&'static str],
    deadlines: &'static str,
    faucet: &'static [Faucet],
    fault: Option<Fault>,
    ledger: &'static str,
    /// Where the faucet's offer says to send the invoice and how much it pays at most, if not
    /// to itself and 1,000,000 sat.
    offer: (Option<&'static str>, Option<u64>),
}

struct Asked {
    hash: String,
    /// Whether the ledger held the hash when the faucet was asked.
    written_first: bool,
}

struct Ran {
    output: Output,
    asked: Vec<Asked>,
    /// Whether anything reached the server a redirect named.
    went_elsewhere: bool,
    ledger: String,
    shots: Vec<String>,
}

fn running(balance_msat: u64) -> Report {
    Report::Running(Readings {
        held: None,
        offline: false,
        peers: 1,
        pending: Pending {
            closing: None,
            incoming: None,
            sending: None,
        },
        routing_paused: false,
        spendable: Msat(balance_msat).floored(),
        synced: Some(NOW),
        uncounted: false,
    })
}

fn hex(bytes: [u8; 32]) -> String {
    bytes
        .iter()
        .fold(String::new(), |hex, byte| hex + &format!("{byte:02x}"))
}

/// An invoice of `sats` for `hash`, its signature zeros.
fn bolt11(sats: u64, hash: [u8; 32]) -> Fallible<String> {
    // A timestamp, `p` of 52 words, and the signature (BOLT 11).
    let words = [0; 7]
        .into_iter()
        .chain([1, 1, 20])
        .map(Fe32::try_from)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .chain(hash.into_iter().bytes_to_fes())
        .chain([Fe32::Q; 104]);
    let hrp = Hrp::parse(&format!("lntbs{}n", sats * 10))?;
    Ok(words.with_checksum::<Bech32>(&hrp).chars().collect())
}

impl Board<'_> {
    fn line(target: &str, text: &str) -> String {
        format!("I (1) {target}: {text}\r\n")
    }

    fn log(&self, text: &str) -> Fallible {
        write(self.master, Self::line(NODE_TARGET, text).as_bytes())
    }

    fn status_line(&self) -> String {
        Self::line(
            NODE_TARGET,
            &format!(
                "node 02ab: running true, lsp_connected true, graph 1 nodes, spendable {} pending \
                 0 msat uncounted false, balance synced at Some(1)",
                Msat(self.balance_msat)
            ),
        )
    }

    fn status(&self) -> Fallible {
        write(self.master, self.status_line().as_bytes())
    }

    fn reply(&self, reply: Reply) -> Fallible {
        write(self.master, format!("{reply}\r\n").as_bytes())
    }

    fn done(id: Id) -> String {
        let answer = Reply::Answer {
            id,
            status: Status::Done,
        };
        format!("{answer}\r\n")
    }

    /// Reboots, giving what the console says of it.
    fn boot(&mut self) -> String {
        self.model = Model::new(Some(Network::Mutinynet), running(self.balance_msat), NOW);
        // A reset ends every following (spec 01).
        for issued in &mut self.issued {
            issued.followed = false;
        }
        format!("{ROM_LINE}{}", self.status_line())
    }

    fn heard(&mut self, line: Result<Command, tender_fw_remote::Bad>) -> Fallible {
        match line {
            Err(bad) => self.reply(Reply::Error(bad)),
            Ok(Command {
                verb: verb @ (Verb::Scan | Verb::ScanChunk(_)),
                ..
            }) => Err(format!("the receive test scans nothing: {verb:?}").into()),
            Ok(Command {
                id,
                verb: Verb::Shot,
            }) => self.shot(id),
            Ok(Command {
                id,
                verb: Verb::Tap(at),
            }) if at == RESET => {
                // In one write, so the answer is read before the ROM's line, which would fail it.
                let boot = self.boot();
                let lines = format!("{}{boot}", Self::done(id));
                write(self.master, lines.as_bytes())
            }
            Ok(Command {
                id,
                verb: Verb::Tap(at),
            }) => self.tap(Tap { id, at }),
        }
    }

    fn shot(&mut self, id: Id) -> Fallible {
        let mut shown = Frame::new();
        draw(&self.model, &mut shown);
        let unpaid = self.issued.last().map(|issued| !issued.paid);
        if unpaid == Some(true) {
            self.invoice_shot.copy_from(&shown);
        } else if unpaid == Some(false) && self.fault == Some(Fault::ReceivedUnreadable) {
            shown.copy_from(&self.invoice_shot);
            // Over the middle of the code: found by its corners, and too damaged to read.
            Rectangle::new(Point::new(90, 150), Size::new(140, 140))
                .into_styled(PrimitiveStyle::with_fill(Rgb565::BLACK))
                .draw(&mut shown)?;
        }
        let mut script = Script::default();
        let ask = Ask::Shot {
            id,
            frame: Frame::new(),
        };
        script.sampled(&self.model, Ok(None), PanelState::Awake, || Some(ask));
        match script.passed(&self.model, &shown) {
            Some(Answer::Shot { id, frame }) => {
                let name = format!("shot-{}", id.0);
                let dump: String = dump::encode(&name, &frame)
                    .flat_map(|line| [line, "\r\n".to_owned()])
                    .collect();
                let crash = if unpaid == Some(true) && self.fault == Some(Fault::ResetsAfterAShot) {
                    self.boot()
                } else {
                    String::new()
                };
                let lines = format!("{dump}{}{crash}", Self::done(id));
                write(self.master, lines.as_bytes())
            }
            Some(Answer::NoShot { reply, .. }) => self.reply(reply),
            other => Err(format!("no shot: {other:?}").into()),
        }
    }

    fn tap(&mut self, tap: Tap) -> Fallible {
        let (down, ..) =
            Pointer::default().sampled(&self.model, None, PanelState::Awake, || Some(tap));
        let (_, tapped, reply, _) = down.sampled(&self.model, None, PanelState::Awake, || None);
        self.reply(reply.ok_or("a tap unanswered")?)?;
        let Some(target) = tapped else {
            return Ok(());
        };
        if self.fault == Some(Fault::BackIgnored)
            && target == Target::from(Button::Back)
            && self.issued.last().is_some_and(|issued| !issued.paid)
        {
            return Ok(());
        }
        let (model, request) = self.model.clone().tapped(target, NOW);
        self.model = model;
        match request {
            None => Ok(()),
            Some(Request::Address) => {
                let address = sample_address();
                self.log("new on-chain address tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg")?;
                self.answered(Node::Address(address));
                Ok(())
            }
            Some(Request::Invoice { ticket, amount }) => self.invoice(ticket, amount),
            Some(other) => Err(format!("the script asked for {other:?}").into()),
        }
    }

    fn answered(&mut self, answer: Node) {
        self.model = self.model.clone().answered(answer, NOW).0;
    }

    fn invoice(&mut self, ticket: Ticket, amount: Typed) -> Fallible {
        let sats = Sats::from(amount);
        let msat = Msat::from(amount);
        let fee = Msat(if sats.0 > ROOM_SATS { msat.0 / 100 } else { 0 });
        let number = u8::try_from(self.issued.len() + 1)?;
        let hash = [number; 32];
        let asks = sats.0
            * if self.fault == Some(Fault::CodeAsksMore) {
                2
            } else {
                1
            };
        let bolt11 = bolt11(asks, hash)?;
        let logged = match self.fault {
            Some(Fault::LoggedLonger) => format!("{bolt11}qqqqqq"),
            Some(Fault::LoggedOther) => self::bolt11(asks, [0xee; 32])?,
            _ => bolt11.clone(),
        };
        let (target, what) = if fee.0 > 0 {
            (LSPS2_TARGET, "JIT-channel invoice created")
        } else {
            (BOLT11_TARGET, "Invoice created")
        };
        let created = Self::line(target, &format!("{what}: {logged}"));
        write(self.master, created.as_bytes())?;
        self.log(&format!(
            "invoice {} recorded: {sats}, LSP fee {fee}, {} characters",
            hex(hash),
            bolt11.len() + usize::from(self.fault == Some(Fault::RecordedLength))
        ))?;
        let qr = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
        let invoice = Invoice::new(
            InvoiceText {
                bolt11: &bolt11,
                qr: &qr,
            },
            Some(msat),
            amount,
            fee,
            Time(NOW.0 + Duration::from_hours(1)),
            PaymentHash(hash),
            Network::Mutinynet,
        );
        for issued in &mut self.issued {
            issued.followed = false;
        }
        self.issued.push(Issued {
            bolt11,
            hash: hex(hash),
            msat: msat.0,
            fee_msat: fee.0,
            ticket,
            followed: true,
            paid: false,
        });
        self.answered(Node::Invoice {
            ticket,
            invoice: Ok(invoice?),
        });
        Ok(())
    }

    /// The payment of `bolt11` arrives.
    fn pay(&mut self, bolt11: &str) -> Fallible {
        let number = self
            .issued
            .iter()
            .position(|issued| issued.bolt11 == bolt11)
            .ok_or("the faucet was asked to pay an invoice the board never made")?;
        let Issued {
            ref hash,
            msat,
            fee_msat,
            ticket,
            followed,
            ..
        } = *self.issued.get(number).ok_or("no such invoice")?;
        let hash = hash.clone();
        let withheld = fee_msat + u64::from(self.fault == Some(Fault::Withholds));
        let received = msat - withheld;
        self.balance_msat += received - u64::from(self.fault == Some(Fault::ShortBalance));
        self.issued.get_mut(number).ok_or("no such invoice")?.paid = true;
        let arrived = Self::line(
            NODE_TARGET,
            &format!("balance read woken by PaymentReceived {hash}"),
        );
        if !followed && self.fault == Some(Fault::ResetsAfterArrival) {
            let boot = self.boot();
            return write(self.master, format!("{arrived}{boot}").as_bytes());
        }
        write(self.master, arrived.as_bytes())?;
        if followed {
            if self.fault != Some(Fault::NoPaidLine) {
                self.log(&format!(
                    "invoice {hash} paid: {} received, {} withheld",
                    Msat(received),
                    Msat(withheld)
                ))?;
            }
            self.answered(Node::Invoiced {
                ticket,
                payment_hash: PaymentHash([u8::try_from(number + 1)?; 32]),
                end: Ok(Paid::new(Msat(received), Msat(withheld))),
            });
        }
        self.model = self.model.clone().reported(running(self.balance_msat), NOW);
        if self.fault == Some(Fault::SpendableOutputLog) {
            let ldk = Self::line(
                "lightning::chain::channelmonitor",
                "Received spendable output StaticPaymentOutput 0000:2 marked for spending, spendable at height 130",
            );
            write(self.master, ldk.as_bytes())?;
        }
        self.status()
    }
}

fn lock<'a, 'b>(board: &'a Mutex<Board<'b>>) -> Fallible<MutexGuard<'a, Board<'b>>> {
    board.lock().map_err(|_| "a fake's thread panicked".into())
}

/// Reads the host's lines for the board until `over`, which logs its status now and then.
fn serve_board(board: &Mutex<Board<'_>>, master: &OwnedFd, over: &AtomicBool) -> Fallible {
    let mut reader = Reader::default();
    let tick = Timespec::try_from(Duration::from_millis(20))?;
    let mut logged = Instant::now();
    while !over.load(Ordering::Acquire) {
        if logged.elapsed() >= Duration::from_secs(1) {
            lock(board)?.status()?;
            logged = Instant::now();
        }
        let mut fds = [PollFd::new(master, PollFlags::IN)];
        if poll(&mut fds, Some(&tick))? == 0 {
            continue;
        }
        let mut bytes = [0; 256];
        let length = rustix::io::read(master, &mut bytes)?;
        for &byte in bytes.iter().take(length) {
            if let Some(line) = reader.push(byte) {
                lock(board)?.heard(line)?;
            }
        }
    }
    Ok(())
}

fn request_path(stream: &mut TcpStream) -> Fallible<String> {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Err("a request cut short".into());
        }
        request.extend_from_slice(&byte);
    }
    let text = String::from_utf8(request)?;
    Ok(text.split(' ').nth(1).ok_or("no path")?.to_owned())
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) -> Fallible {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    Ok(stream.write_all(response.as_bytes())?)
}

/// Serves the faucet until `over`, giving what was asked of it.
fn redirect(stream: &mut TcpStream, to: &str) -> Fallible {
    // A no-route body, which a 3xx does not make a no-route.
    let body = format!("{{\"status\":\"ERROR\",\"reason\":\"{NO_ROUTE}\"}}");
    let status = format!("302 Found\r\nLocation: {to}");
    respond(stream, &status, &body)
}

fn serve_faucet(
    listener: &TcpListener,
    elsewhere: &str,
    script: Pid,
    board: &Mutex<Board<'_>>,
    ledger: &std::path::Path,
    setup: &Setup,
    over: &AtomicBool,
) -> Fallible<Vec<Asked>> {
    let base = format!("http://{}", listener.local_addr()?);
    let mut asked = Vec::new();
    let mut unanswered = Vec::new();
    while !over.load(Ordering::Acquire) {
        let mut stream = match listener.accept() {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            accepted => accepted?.0,
        };
        stream.set_nonblocking(false)?;
        let path = request_path(&mut stream)?;
        let Some((_, query)) = path.split_once("/callback?") else {
            let (elsewhere, most) = setup.offer;
            let offer = format!(
                "{{\"tag\":\"withdrawRequest\",\"callback\":\"{}/api/lnurlw/callback\",\
                 \"k1\":\"k1\",\"maxWithdrawable\":{}}}",
                elsewhere.unwrap_or(&base),
                most.unwrap_or(1_000_000_000)
            );
            respond(&mut stream, "200 OK", &offer)?;
            continue;
        };
        let bolt11 = query
            .split('&')
            .find_map(|word| word.strip_prefix("pr="))
            .ok_or("no invoice asked")?;
        let hash = lock(board)?
            .issued
            .iter()
            .find(|issued| issued.bolt11 == bolt11)
            .map(|issued| issued.hash.clone())
            .ok_or("asked to pay an invoice the board never made")?;
        let held = fs::read_to_string(ledger)?;
        let written_first = held.lines().any(|line| line == hash);
        let answer = setup
            .faucet
            .get(asked.len())
            .copied()
            .unwrap_or(Faucet::Pays);
        asked.push(Asked {
            hash,
            written_first,
        });
        let error = |reason| format!("{{\"status\":\"ERROR\",\"reason\":\"{reason}\"}}");
        match answer {
            Faucet::Drops => {}
            Faucet::Error(reason) => respond(&mut stream, "200 OK", &error(reason))?,
            Faucet::Garbage => respond(&mut stream, "500 Internal Server Error", "Error: no")?,
            Faucet::Interrupts => {
                kill_process_group(script, Signal::INT)?;
                unanswered.push(stream);
            }
            Faucet::RedirectsBack => {
                redirect(&mut stream, &format!("{base}/api/lnurlw/callback?{query}"))?;
            }
            Faucet::RedirectsElsewhere => {
                redirect(&mut stream, &format!("{elsewhere}/x?{query}"))?;
            }
            Faucet::Pays => {
                lock(board)?.pay(bolt11)?;
                respond(&mut stream, "200 OK", "{\"status\":\"OK\"}")?;
            }
            Faucet::PaysAndDenies => {
                lock(board)?.pay(bolt11)?;
                respond(&mut stream, "200 OK", &error(NO_ROUTE))?;
            }
            Faucet::SaysOk => respond(&mut stream, "200 OK", "{\"status\":\"OK\"}")?,
            Faucet::Silent => unanswered.push(stream),
        }
    }
    Ok(asked)
}

/// Runs the script against the fake board and faucet.
fn run(test: &str, setup: &Setup) -> Fallible<Ran> {
    // The slave is held open, or the master reads an error while no host has the port.
    let Pty {
        master,
        path,
        slave: _held,
    } = pty()?;
    let dir = Scratch::new(test)?;
    let ledger = dir.0.join("ledger");
    if !setup.ledger.is_empty() {
        fs::write(&ledger, setup.ledger)?;
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let faucet = format!("http://{}/api/lnurlw", listener.local_addr()?);
    let board = Mutex::new(Board {
        master: &master,
        fault: setup.fault,
        model: Model::new(Some(Network::Mutinynet), running(START_MSAT), NOW),
        balance_msat: START_MSAT,
        issued: Vec::new(),
        invoice_shot: Frame::new(),
    });
    let other = TcpListener::bind("127.0.0.1:0")?;
    other.set_nonblocking(true)?;
    let elsewhere = format!("http://{}", other.local_addr()?);
    let child = Process::new("python3")
        .args([
            "-B",
            "-c",
            &format!("{LOAD}sys.exit(module.main(sys.argv[3:]))"),
        ])
        .args([SCRIPT, setup.deadlines])
        .args([
            "--faucet", &faucet, "--ledger", "ledger", "--shots", "shots",
        ])
        .args(setup.args)
        .args(["--", "sh", "-c"])
        .arg("sed -u 's/^reset$/tap 0 0/' | \"$0\" \"$1\" console.log")
        .args([HOST.as_ref(), path.as_os_str()])
        .current_dir(&dir.0)
        .env_remove("http_proxy")
        .env_remove("HTTP_PROXY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A group of its own, to be interrupted as one.
        .process_group(0)
        .spawn()?;
    let script = Pid::from_child(&child);
    let over = AtomicBool::new(false);
    let (output, served, asked) = std::thread::scope(|scope| {
        let served =
            scope.spawn(|| serve_board(&board, &master, &over).map_err(|error| error.to_string()));
        let asked = scope.spawn(|| {
            serve_faucet(&listener, &elsewhere, script, &board, &ledger, setup, &over)
                .map_err(|error| error.to_string())
        });
        let output = child.wait_with_output();
        over.store(true, Ordering::Release);
        (output, served.join(), asked.join())
    });
    served.map_err(|_| "the board's thread panicked")??;
    let mut shots = fs::read_dir(dir.0.join("shots")).map_or_else(
        |_| Ok(Vec::new()),
        |entries| {
            entries
                .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                .collect::<Fallible<Vec<_>>>()
        },
    )?;
    shots.sort_unstable();
    Ok(Ran {
        output: output?,
        asked: asked.map_err(|_| "the faucet's thread panicked")??,
        // A connection made waits in the listener's backlog.
        went_elsewhere: other.accept().is_ok(),
        ledger: fs::read_to_string(&ledger).unwrap_or_default(),
        shots,
    })
}

impl Ran {
    fn out(&self) -> String {
        String::from_utf8_lossy(&self.output.stdout).into_owned()
    }

    /// Each report up to its first colon.
    fn verdicts(&self) -> Vec<String> {
        self.out()
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(verdict, _)| verdict.to_owned())
            .collect()
    }

    fn line(&self, start: &str) -> String {
        self.out()
            .lines()
            .find(|line| line.starts_with(start))
            .map_or_else(|| format!("no {start:?} in {}", self.out()), str::to_owned)
    }

    fn hashes(&self) -> Vec<String> {
        self.asked.iter().map(|asked| asked.hash.clone()).collect()
    }

    fn code(&self) -> Option<i32> {
        self.output.status.code()
    }
}

fn hashes(numbers: &[u8]) -> Vec<String> {
    numbers.iter().map(|&number| hex([number; 32])).collect()
}

const ALL: [&str; 5] = [
    "PASS address",
    "PASS invoice",
    "PASS paid after Back",
    "PASS paid after a reset",
    "PASS balance",
];

#[test]
fn every_case_passes_and_each_hash_is_written_before_it_is_asked() -> Fallible {
    let ran = run(
        "all",
        &Setup {
            // Between them, every key.
            args: &["--amount", "10987", "--fee-amount", "65432"],
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted.insert(4, "PASS with a fee");
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    assert_eq!(ran.code(), Some(0));
    assert_eq!(ran.hashes(), hashes(&[1, 2, 3, 4]));
    assert!(ran.asked.iter().all(|asked| asked.written_first));
    assert_eq!(
        ran.ledger.lines().collect::<Vec<_>>(),
        hashes(&[1, 2, 3, 4])
    );
    assert!(ran.line("PASS with a fee").contains(": 64777680 msat,"));
    assert_eq!(
        ran.line("PASS balance"),
        "PASS balance: spendable 100000000 + 97738680 = 197738680 msat"
    );
    assert_eq!(
        ran.shots,
        [
            "address.png",
            "after-back.png",
            "back.png",
            "fee-received.png",
            "fee.png",
            "invoice-received.png",
            "invoice.png",
            "reset.png",
            "status.png"
        ]
    );
    Ok(())
}

#[test]
fn a_no_route_fails_its_case_and_the_run_goes_on() -> Fallible {
    let ran = run(
        "no-route",
        &Setup {
            faucet: &[Faucet::Error(NO_ROUTE)],
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted[1] = "FAIL invoice";
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    assert_eq!(ran.code(), Some(1));
    assert_eq!(ran.hashes(), hashes(&[1, 2, 3]));
    assert_eq!(
        ran.line("FAIL invoice"),
        "FAIL invoice: the faucet found no route: Payment failed: FailureReasonNoRoute"
    );
    Ok(())
}

/// Asked once, unclear, and nothing after.
fn stopped(test: &str, faucet: &'static [Faucet], deadlines: &'static str) -> Fallible<String> {
    let ran = run(
        test,
        &Setup {
            deadlines,
            faucet,
            ..Setup::default()
        },
    )?;
    assert_eq!(ran.verdicts(), ["PASS address", "STOPPED"], "{}", ran.out());
    assert_eq!(ran.code(), Some(2));
    assert_eq!(ran.hashes(), hashes(&[1]));
    let last = format!("the last payment hash asked for is {}", hex([1; 32]));
    assert!(ran.out().contains(&last), "{}", ran.out());
    Ok(ran.line("STOPPED"))
}

#[test]
fn an_unclear_answer_stops_the_run() -> Fallible {
    let [unclear, garbage, dropped] = std::thread::scope(|scope| {
        let h1 = scope.spawn(|| {
            stopped("unclear", &[Faucet::Error("Too many payments")], "")
                .map_err(|error| error.to_string())
        });
        let h2 = scope.spawn(|| {
            stopped("garbage", &[Faucet::Garbage], "").map_err(|error| error.to_string())
        });
        let h3 = scope
            .spawn(|| stopped("dropped", &[Faucet::Drops], "").map_err(|error| error.to_string()));
        [h1, h2, h3].map(|handle| handle.join().map_err(|_| "worker panicked".to_owned())?)
    });
    let reason = unclear?;
    assert!(reason.contains("unclear: HTTP 200:"), "{reason}");
    let reason = garbage?;
    assert!(
        reason.contains("unclear: HTTP 500: 'Error: no'"),
        "{reason}"
    );
    let reason = dropped?;
    assert!(reason.contains("unclear: no answer:"), "{reason}");
    Ok(())
}

#[test]
fn a_faucet_that_never_answers_stops_the_run() -> Fallible {
    let reason = stopped("silent", &[Faucet::Silent], "FAUCET_S=2")?;
    assert!(reason.contains("no answer"), "{reason}");
    Ok(())
}

#[test]
fn an_ok_without_the_payment_stops_the_run() -> Fallible {
    let reason = stopped("ok-only", &[Faucet::SaysOk], "ARRIVE_S=1")?;
    assert_eq!(
        reason,
        "STOPPED: invoice: the faucet said OK, and nothing came in 1 s"
    );
    Ok(())
}

#[test]
fn a_no_route_for_a_payment_that_came_stops_the_run() -> Fallible {
    let reason = stopped("denied", &[Faucet::PaysAndDenies], "")?;
    assert_eq!(
        reason,
        "STOPPED: invoice: the payment arrived, but the faucet answered \
         NoRoute(reason='Payment failed: FailureReasonNoRoute')"
    );
    Ok(())
}

#[test]
fn a_hash_in_the_ledger_is_never_asked_again() -> Fallible {
    let ran = run(
        "asked-before",
        &Setup {
            ledger: "0101010101010101010101010101010101010101010101010101010101010101\n",
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted[1] = "FAIL invoice";
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    assert_eq!(ran.hashes(), hashes(&[2, 3]));
    assert!(ran.line("FAIL invoice").ends_with("never asked twice"));
    Ok(())
}

#[test]
fn a_ledger_that_is_not_hashes_stops_before_the_faucet_is_asked() -> Fallible {
    let ran = run(
        "cut-ledger",
        &Setup {
            ledger: "01010101",
            ..Setup::default()
        },
    )?;
    assert_eq!(ran.verdicts(), ["PASS address", "STOPPED"], "{}", ran.out());
    assert_eq!(ran.hashes(), Vec::<String>::new());
    assert_eq!(
        ran.line("STOPPED"),
        "STOPPED: invoice: ledger is not one payment hash a line"
    );
    Ok(())
}

/// The reason the first invoice failed for, every invoice having failed and nothing asked.
fn never_paid(test: &str, setup: &Setup) -> Fallible<String> {
    let ran = run(test, setup)?;
    assert_eq!(
        ran.verdicts(),
        [
            "PASS address",
            "FAIL invoice",
            "FAIL paid after Back",
            "FAIL paid after a reset",
            "PASS balance"
        ],
        "{}",
        ran.out()
    );
    assert_eq!(ran.hashes(), Vec::<String>::new());
    assert_eq!(ran.ledger, "");
    Ok(ran.line("FAIL invoice"))
}

#[test]
fn an_invoice_the_console_did_not_make_is_never_paid() -> Fallible {
    let faulty = |test, fault| {
        never_paid(
            test,
            &Setup {
                deadlines: "LOGGED_S=1",
                fault: Some(fault),
                ..Setup::default()
            },
        )
        .map_err(|error| error.to_string())
    };
    let [other, longer, length] = std::thread::scope(|scope| {
        let h1 = scope.spawn(|| faulty("other-invoice", Fault::LoggedOther));
        let h2 = scope.spawn(|| faulty("longer-invoice", Fault::LoggedLonger));
        let h3 = scope.spawn(|| faulty("other-length", Fault::RecordedLength));
        [h1, h2, h3].map(|handle| handle.join().map_err(|_| "worker panicked".to_owned())?)
    });
    let reason = other?;
    assert!(
        reason.contains("no line holding 'nvoice created: lntbs10000n1"),
        "{reason}"
    );
    let reason = longer?;
    assert!(
        reason.starts_with("FAIL invoice: the console's invoice is longer than the code's"),
        "{reason}"
    );
    let reason = length?;
    assert!(
        reason.starts_with("FAIL invoice: the recorded line is not this invoice's"),
        "{reason}"
    );
    Ok(())
}

#[test]
fn a_code_that_asks_another_amount_is_never_paid() -> Fallible {
    let reason = never_paid(
        "asks-more",
        &Setup {
            fault: Some(Fault::CodeAsksMore),
            ..Setup::default()
        },
    )?;
    assert!(
        reason.starts_with("FAIL invoice: asked 1000 sat of signet, the code asks"),
        "{reason}"
    );
    Ok(())
}

#[test]
fn an_offer_that_sends_the_invoice_elsewhere_or_pays_too_little_is_never_asked() -> Fallible {
    let elsewhere = Setup {
        offer: (Some("http://127.0.0.2:9"), None),
        ..Setup::default()
    };
    let no_url = Setup {
        offer: (Some("http://[x"), None),
        ..Setup::default()
    };
    let little = Setup {
        offer: (None, Some(999_999)),
        ..Setup::default()
    };
    let [r_elsewhere, r_no_url, r_little] = std::thread::scope(|scope| {
        let h1 = scope.spawn(|| never_paid("elsewhere", &elsewhere).map_err(|e| e.to_string()));
        let h2 = scope.spawn(|| never_paid("no-url", &no_url).map_err(|e| e.to_string()));
        let h3 = scope.spawn(|| never_paid("little", &little).map_err(|e| e.to_string()));
        [h1, h2, h3].map(|handle| handle.join().map_err(|_| "worker panicked".to_owned())?)
    });
    let reason = r_elsewhere?;
    assert!(reason.contains("sends the invoice elsewhere"), "{reason}");
    let reason = r_no_url?;
    assert!(reason.contains("gives no callback URL"), "{reason}");
    assert_eq!(
        r_little?,
        "FAIL invoice: the faucet pays 0 to 999999 msat, not 1000000"
    );
    Ok(())
}

#[test]
fn a_fee_case_whose_invoice_has_none_pays_nothing() -> Fallible {
    let ran = run(
        "no-fee",
        &Setup {
            args: &["--fee-amount", "2000"],
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted.insert(4, "FAIL with a fee");
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    assert_eq!(ran.hashes(), hashes(&[1, 2, 3]));
    assert_eq!(
        ran.line("FAIL with a fee"),
        "FAIL with a fee: wanted a fee: LSP fee 0 msat"
    );
    Ok(())
}

#[test]
fn an_invoice_with_a_fee_where_none_is_wanted_is_never_paid() -> Fallible {
    let setup = Setup {
        args: &["--amount", "20001"],
        ..Setup::default()
    };
    assert_eq!(
        never_paid("unwanted-fee", &setup)?,
        "FAIL invoice: wanted no fee: LSP fee 200010 msat"
    );
    Ok(())
}

#[test]
fn a_payment_withheld_past_its_fee_fails_the_case() -> Fallible {
    let ran = run(
        "withheld",
        &Setup {
            deadlines: "BALANCE_S=3",
            fault: Some(Fault::Withholds),
            ..Setup::default()
        },
    )?;
    // The reset case has no paid line, so only the balance can show what it lost.
    assert_eq!(
        ran.verdicts(),
        [
            "PASS address",
            "FAIL invoice",
            "FAIL paid after Back",
            "PASS paid after a reset",
            "FAIL balance"
        ],
        "{}",
        ran.out()
    );
    assert!(
        ran.line("FAIL invoice")
            .starts_with("FAIL invoice: of 1000000 msat at a fee of 0: "),
        "{}",
        ran.out()
    );
    Ok(())
}

#[test]
fn a_balance_that_grew_by_less_fails() -> Fallible {
    let ran = run(
        "short",
        &Setup {
            deadlines: "BALANCE_S=3",
            fault: Some(Fault::ShortBalance),
            ..Setup::default()
        },
    )?;
    assert_eq!(ran.code(), Some(1));
    assert_eq!(
        ran.line("FAIL balance"),
        "FAIL balance: spendable 102999997 msat, not 100000000 + 3000000 = 103000000"
    );
    Ok(())
}

#[test]
fn balance_skips_ldk_spendable_output_log() -> Fallible {
    let ran = run(
        "spendable-output-log",
        &Setup {
            fault: Some(Fault::SpendableOutputLog),
            ..Setup::default()
        },
    )?;
    assert_eq!(ran.verdicts(), ALL, "{}", ran.out());
    assert_eq!(ran.code(), Some(0));
    assert_eq!(
        ran.line("PASS balance"),
        "PASS balance: spendable 100000000 + 3000000 = 103000000 msat"
    );
    Ok(())
}

#[test]
fn a_run_over_its_limits_is_refused_before_anything_starts() -> Fallible {
    let refused = |args: &[&str]| -> Fallible<(Option<i32>, String)> {
        let output = Process::new("python3")
            .args(["-B", SCRIPT, "--ledger", "l", "--shots", "s"])
            .args(args)
            .args(["--", "false"])
            .current_dir(env!("CARGO_TARGET_TMPDIR"))
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().last().unwrap_or_default();
        Ok((output.status.code(), last.to_owned()))
    };
    let said = |message: &str| (Some(2), format!("receive-test.py: error: {message}"));
    assert_eq!(
        refused(&["--amount", "50001"])?,
        said("the run would ask 150003 sat, over 150000")
    );
    assert_eq!(
        refused(&["--fee-amount", "100001"])?,
        said("argument --fee-amount: 0 to 100000 sat, not 100001")
    );
    assert_eq!(
        refused(&["--amount", "0"])?,
        said("--amount must be at least 1 sat")
    );
    Ok(())
}

#[test]
fn a_redirect_is_not_followed_and_stops_the_run() -> Fallible {
    let cases = [
        (
            "redirect-elsewhere",
            &[Faucet::RedirectsElsewhere] as &'static [Faucet],
        ),
        ("redirect-back", &[Faucet::RedirectsBack]),
    ];
    let runs = std::thread::scope(|scope| {
        let handles = cases.map(|(test, faucet)| {
            scope.spawn(move || {
                run(
                    test,
                    &Setup {
                        deadlines: "FAUCET_S=5",
                        faucet,
                        ..Setup::default()
                    },
                )
                .map_err(|error| error.to_string())
            })
        });
        handles.map(|handle| handle.join().map_err(|_| "worker panicked".to_owned())?)
    });
    for ran in runs {
        let ran = ran?;
        assert_eq!(ran.verdicts(), ["PASS address", "STOPPED"], "{}", ran.out());
        assert_eq!(ran.hashes(), hashes(&[1]));
        assert!(!ran.went_elsewhere);
        assert!(
            ran.line("STOPPED").contains("unclear: HTTP 302:"),
            "{}",
            ran.out()
        );
    }
    Ok(())
}

#[test]
fn a_stop_by_hand_with_a_payment_asked_for_still_sums_up() -> Fallible {
    let reason = stopped("interrupted", &[Faucet::Interrupts], "")?;
    assert_eq!(reason, "STOPPED: KeyboardInterrupt");
    Ok(())
}

#[test]
fn a_back_that_does_nothing_fails_before_anything_is_paid() -> Fallible {
    let ran = run(
        "back-ignored",
        &Setup {
            deadlines: "SHOTS=2",
            fault: Some(Fault::BackIgnored),
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted[2] = "FAIL paid after Back";
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    assert_eq!(ran.hashes(), hashes(&[1, 3]));
    assert!(
        ran.line("FAIL paid after Back")
            .contains("the after-back screen still shows"),
        "{}",
        ran.out()
    );
    Ok(())
}

#[test]
fn a_received_screen_with_a_code_that_does_not_read_fails() -> Fallible {
    let ran = run(
        "unreadable",
        &Setup {
            deadlines: "SHOTS=2",
            fault: Some(Fault::ReceivedUnreadable),
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted[1] = "FAIL invoice";
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    let line = ran.line("FAIL invoice");
    assert!(
        line.contains("the invoice-received screen still shows") && line.contains("qr-error="),
        "{line}"
    );
    Ok(())
}

#[test]
fn a_payment_with_no_paid_line_where_one_is_due_fails() -> Fallible {
    let ran = run(
        "no-paid-line",
        &Setup {
            deadlines: "PAID_S=1,BALANCE_S=3",
            fault: Some(Fault::NoPaidLine),
            ..Setup::default()
        },
    )?;
    assert_eq!(
        ran.verdicts(),
        [
            "PASS address",
            "FAIL invoice",
            "FAIL paid after Back",
            "PASS paid after a reset",
            "FAIL balance"
        ],
        "{}",
        ran.out()
    );
    let wanted = format!("no line holding 'invoice {} paid: '", hex([1; 32]));
    assert!(ran.line("FAIL invoice").contains(&wanted), "{}", ran.out());
    Ok(())
}

#[test]
fn a_reset_not_asked_for_fails_the_case_and_nothing_more_is_asked() -> Fallible {
    let reason = never_paid(
        "crash-before-paying",
        &Setup {
            fault: Some(Fault::ResetsAfterAShot),
            ..Setup::default()
        },
    )?;
    assert!(
        reason.starts_with("FAIL invoice: the board reset unasked: 'rst:0x1"),
        "{reason}"
    );
    Ok(())
}

#[test]
fn a_reset_between_steps_fails_the_case_that_would_pass() -> Fallible {
    let ran = run(
        "crash-after-arrival",
        &Setup {
            fault: Some(Fault::ResetsAfterArrival),
            ..Setup::default()
        },
    )?;
    let mut wanted = ALL.to_vec();
    wanted[3] = "FAIL paid after a reset";
    assert_eq!(ran.verdicts(), wanted, "{}", ran.out());
    assert!(
        ran.line("FAIL paid after a reset")
            .starts_with("FAIL paid after a reset: the board reset unasked: 'rst:0x1"),
        "{}",
        ran.out()
    );
    assert_eq!(ran.code(), Some(1));
    Ok(())
}

/// The invoices are BOLT 11's examples.
#[test]
fn the_scripts_pure_rules_hold() -> Fallible {
    let checks = r#"
donation = ('lnbc1pvjluezsp5zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zygspp5qqqsyqcyq5rqwzqf'
    'qqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqypqdpl2pkx2ctnv5sxxmmwwd5kgetjypeh2ursdae8g6twvus8g6rfwvs8qun0'
    'dfjkxaq9qrsgq357wnc5r2ueh7ck6q93dj32dlqnls087fxdwk8qakdyafkq3yap9us6v52vjjsrvywa6rt52cm9r9zqt8r2'
    't7mlcwspyetp5h2tztugp9lfyql')
coffee = ('lnbc2500u1pvjluezsp5zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zygspp5qqqsyqcyq5rqwz'
    'qfqqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqypqdq5xysxxatsyp3k7enxv4jsxqzpu9qrsgquk0rl77nj30yxdy8j9vdx85f'
    'kpmdla2087ne0xh8nhedh8w27kyke0lp53ut353s06fv3qfegext0eh0ymjpf39tuven09sam30g4vgpfna3rh')
hash = '0001020304050607080900010203040506070809000102030405060708090102'
assert module.decode(coffee) == module.Bolt11('bc', 250_000_000, hash), module.decode(coffee)
for bad in (donation, coffee[:-1] + 'q', coffee.upper(), 'lnbc1'):
    try:
        module.decode(bad)
    except module.BadInvoice:
        continue
    raise AssertionError(bad)

judge = module.judge
assert judge(200, '{"status":"OK"}') == module.Accepted()
no_route = '{"status":"ERROR","reason":"Payment failed: FailureReasonNoRoute"}'
for status in (301, 302, 303, 307, 308):
    assert isinstance(judge(status, no_route), module.Unclear), status
reason = 'Payment failed: FailureReasonNoRoute'
assert judge(500, '{"status":"ERROR","reason":"%s"}' % reason) == module.NoRoute(reason)
for status, body in ((500, '{"status":"OK"}'), (200, '{"status":"ERROR"}'), (200, '[]'),
        (200, '{"status":"ERROR","reason":"Payment failed: FailureReasonTimeout"}'),
        (200, '{"status":"ERROR","reason":"no_route"}')):
    assert isinstance(judge(status, body), module.Unclear), body

# The limits hold where the money is asked, before the faucet is: this one has no server.
run = module.Run(None, 'http://127.0.0.1:9/', 'never-written')
for asked, sats in ((0, 100_001), (149_001, 1_000)):
    run.asked_sats = asked
    try:
        run.pay(module.Shown('', '', sats * 1000, 0, 0, 0.0))
    except module.CaseFailed as error:
        assert 'over' in str(error), error
        continue
    raise AssertionError(sats)
"#;
    let output = Process::new("python3")
        .args(["-B", "-c", &format!("{LOAD}{checks}"), SCRIPT, ""])
        .current_dir(env!("CARGO_TARGET_TMPDIR"))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
