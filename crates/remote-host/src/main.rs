//! Spec 05, The host program: holds the board's port for one run, appends its console to a log,
//! and takes the steps on stdin, reporting each on stdout.

mod port;

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use tender_fw_remote_host::{
    Done, Effect, Finished, Note, Script, Session, Step, codes, report, while_held,
};
use tender_fw_ui::{Frame, chain};
use tender_fw_ui_png::write_png;

use crate::port::Port;

/// The most bytes taken from the port, the script or the log at once.
const CHUNK: usize = 4096;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("the clock is before 1970")]
    Clock(#[source] std::time::SystemTimeError),
    #[error("opening the log {path}")]
    OpenLog {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("appending to the log {path}")]
    WriteLog {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("reading the log {path} from byte {from}")]
    ReadLog {
        path: PathBuf,
        from: u64,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Port(#[from] port::Error),
    #[error("waiting for the port or the script")]
    Poll(#[source] Errno),
    #[error("reading the port")]
    ReadPort(#[source] Errno),
    #[error("the port closed")]
    Closed,
    #[error("writing {line:?} to the port")]
    Send {
        line: String,
        #[source]
        source: io::Error,
    },
    #[error("reading the script from stdin")]
    ReadScript(#[source] Errno),
    #[error("writing a report to stdout")]
    Report(#[source] io::Error),
    #[error("usage: tender-fw-remote-host <port> <log>, with the script on stdin")]
    Usage,
}

#[derive(Debug, thiserror::Error)]
enum SaveError {
    #[error("creating {path}")]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing {path} as a PNG")]
    Encode {
        path: PathBuf,
        #[source]
        source: png::EncodingError,
    },
}

struct Log {
    file: File,
    path: PathBuf,
}

struct Shell {
    failed: bool,
    log: Log,
    port: Port,
    session: Session,
    started: Instant,
}

impl Log {
    fn open(path: PathBuf) -> Result<(Self, u64), Error> {
        let opened = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .and_then(|file| file.metadata().map(|metadata| (file, metadata.len())));
        match opened {
            Ok((file, length)) => Ok((Self { file, path }, length)),
            Err(source) => Err(Error::OpenLog { path, source }),
        }
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.file
            .write_all(bytes)
            .map_err(|source| Error::WriteLog {
                path: self.path.clone(),
                source,
            })
    }
}

impl Shell {
    /// Does what `effects` ask, in order.
    fn perform(&mut self, effects: Vec<Effect>) -> Result<(), Error> {
        effects.into_iter().try_for_each(|effect| match effect {
            Effect::Finished(finished) => self.report(*finished),
            Effect::Note(Note::Reset { at }) => {
                eprintln!("the board reset, at byte {at} of the log");
                Ok(())
            }
            Effect::Note(Note::Split) => {
                eprintln!("a console line was too long and was read in pieces");
                Ok(())
            }
            Effect::Replay { from } => self.replay(from),
            Effect::Reset => self.reset(),
            Effect::Send(line) => self
                .port
                .send(&line)
                .map_err(|source| Error::Send { line, source }),
        })
    }

    fn reset(&mut self) -> Result<(), Error> {
        while_held(
            self,
            |shell| Ok(shell.port.hold()?),
            |shell| {
                // A held board prints nothing, so all that waits now is from before this reset.
                while receive(shell)? {}
                shell.session.released();
                Ok(())
            },
            |shell| Ok(shell.port.release()?),
        )
    }

    /// Gives the session the log from `from` to its end, until the wait is over.
    fn replay(&mut self, from: u64) -> Result<(), Error> {
        let path = self.log.path.clone();
        let read = |source| Error::ReadLog {
            path: path.clone(),
            from,
            source,
        };
        let mut log = File::open(&path).map_err(read)?;
        log.seek(SeekFrom::Start(from)).map_err(read)?;
        let mut chunk = [0; CHUNK];
        while !self.session.idle() {
            let length = log.read(&mut chunk).map_err(read)?;
            if length == 0 {
                break;
            }
            let now = self.started.elapsed();
            let bytes = chunk.get(..length).unwrap_or_default();
            let effects = self.session.replayed(now, bytes);
            self.perform(effects)?;
        }
        Ok(())
    }

    fn report(&mut self, finished: Finished) -> Result<(), Error> {
        let Finished {
            at,
            step,
            took,
            result,
        } = finished;
        let result = match result {
            Err(failure) => Err(chain(&failure)),
            Ok(Done::Reset | Done::Scanned | Done::Tap) => Ok(String::new()),
            Ok(Done::Shot(frame)) => match &step {
                Step::Shot(path) => save(path, &frame).map_err(|error| chain(&error)),
                Step::Bad(_) | Step::Reset | Step::Scan(_) | Step::Tap(_) | Step::Wait { .. } => {
                    Ok(String::new())
                }
            },
            Ok(Done::Waited { line, next }) => Ok(format!("next={next} line={line}")),
        };
        self.failed |= result.is_err();
        let line = report(
            step.verb(),
            at,
            took,
            result.as_deref().map_err(String::as_str),
        );
        let mut out = io::stdout().lock();
        writeln!(out, "{line}")
            .and_then(|()| out.flush())
            .map_err(Error::Report)
    }
}

/// Saves the shot, and says what codes it holds.
fn save(path: &Path, frame: &Frame) -> Result<String, SaveError> {
    let file = File::create(path).map_err(|source| SaveError::Create {
        path: path.to_owned(),
        source,
    })?;
    write_png(frame, BufWriter::new(file)).map_err(|source| SaveError::Encode {
        path: path.to_owned(),
        source,
    })?;
    let codes: Vec<String> = codes(frame)
        .into_iter()
        .map(|code| match code {
            Ok(text) => format!("qr={}", text.escape_debug()),
            Err(error) => format!("qr-error={}", chain(&error)),
        })
        .collect();
    Ok(codes.join(" "))
}

/// Takes one read of the port into the log and the session; whether more may be waiting.
fn receive(shell: &mut Shell) -> Result<bool, Error> {
    let mut chunk = [0; CHUNK];
    let length = match rustix::io::read(shell.port.as_fd(), &mut chunk) {
        Err(Errno::AGAIN) => return Ok(false),
        Err(Errno::INTR) => return Ok(true),
        // A pty's or an unplugged adapter's end
        Ok(0) | Err(Errno::IO) => return Err(Error::Closed),
        read => read.map_err(Error::ReadPort)?,
    };
    let bytes = chunk.get(..length).unwrap_or_default();
    shell.log.append(bytes)?;
    let now = shell.started.elapsed();
    let effects = shell.session.read(now, bytes);
    shell.perform(effects)?;
    Ok(true)
}

fn take_script(script: &mut Script) -> Result<(), Error> {
    let mut chunk = [0; CHUNK];
    match rustix::io::read(io::stdin().as_fd(), &mut chunk) {
        Err(Errno::AGAIN | Errno::INTR) => {}
        Err(source) => return Err(Error::ReadScript(source)),
        Ok(0) => script.end(),
        Ok(length) => script.push(chunk.get(..length).unwrap_or_default()),
    }
    Ok(())
}

/// Waits for the port, for the script if it is wanted, or for the session's deadline; whether
/// each has something to read.
fn ready(shell: &Shell, script_wanted: bool) -> Result<(bool, bool), Error> {
    let stdin = io::stdin();
    let left = shell
        .session
        .deadline()
        .map(|deadline| deadline.saturating_sub(shell.started.elapsed()));
    let timeout = left.map(|left| Timespec {
        tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: left.subsec_nanos().into(),
    });
    let mut fds = vec![PollFd::new(&shell.port, PollFlags::IN)];
    if script_wanted {
        fds.push(PollFd::new(&stdin, PollFlags::IN));
    }
    match poll(&mut fds, timeout.as_ref()) {
        Err(Errno::INTR) => return Ok((false, false)),
        polled => polled.map_err(Error::Poll)?,
    };
    let has = |at: usize| fds.get(at).is_some_and(|fd| !fd.revents().is_empty());
    Ok((has(0), has(1)))
}

/// Whether every step was done.
fn run() -> Result<bool, Error> {
    let mut args = std::env::args_os().skip(1);
    let (Some(port), Some(log), None) = (args.next(), args.next(), args.next()) else {
        return Err(Error::Usage);
    };
    let port = Port::open(Path::new(&port))?;
    let (log, logged) = Log::open(PathBuf::from(log))?;
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(Error::Clock)?;
    // Ids start at the clock's milliseconds, so none repeats across runs.
    let first_id = since_1970
        .as_secs()
        .saturating_mul(1000)
        .saturating_add(u64::from(since_1970.subsec_millis()));
    let (session, effects) = Session::new(first_id, logged);
    let mut shell = Shell {
        failed: false,
        log,
        port,
        session,
        started: Instant::now(),
    };
    shell.perform(effects)?;
    let mut script = Script::default();
    loop {
        // What waits on the port came before the next step: unread, it would pass for its effect.
        if shell.session.idle() {
            while receive(&mut shell)? {}
        }
        let now = shell.started.elapsed();
        let effects = shell.session.next(now, || script.step());
        if !effects.is_empty() {
            shell.perform(effects)?;
            continue;
        }
        let idle = shell.session.idle();
        if idle && script.ended() {
            return Ok(!shell.failed);
        }
        // The script is read only between steps, so no more of it is held than a step needs.
        let (port, stdin) = ready(&shell, idle)?;
        if port {
            receive(&mut shell)?;
        }
        if stdin {
            take_script(&mut script)?;
        }
        let effects = shell.session.tick(shell.started.elapsed());
        shell.perform(effects)?;
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {}", chain(&error));
            ExitCode::from(2)
        }
    }
}
