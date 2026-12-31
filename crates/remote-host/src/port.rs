//! Spec 05, The host program: the board's port, held by its lock, raw, or a Unix socket that
//! stands in for it, and its reset.

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use rustix::io::Errno;
use rustix::termios::{ControlModes, OptionalActions, tcgetattr, tcsetattr};
use serial2::SerialPort;

/// The firmware's console rate (spec 01, External evidence).
const BAUD: u32 = 115_200;
/// How long espflash holds the board in reset (spec 05, External evidence).
const RESET_HELD: Duration = Duration::from_millis(100);
/// How long each read of a socket's greeting waits.
const GREETING_WAIT: Duration = Duration::from_secs(2);
/// The most bytes of a socket's greeting, its line feed included.
const GREETING_MAX: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("setting {path} raw at {BAUD} baud")]
    Configure {
        path: PathBuf,
        #[source]
        source: Errno,
    },
    #[error("connecting to the socket {path}")]
    Connect {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the handshake with the socket {path} failed")]
    Handshake {
        path: PathBuf,
        #[source]
        source: GreetingError,
    },
    #[error("{path} is held: the host program or a recipe has its lock")]
    Held {
        path: PathBuf,
        #[source]
        source: Errno,
    },
    #[error("setting the port's {line} to {state} to reset the board")]
    Line {
        line: &'static str,
        state: bool,
        #[source]
        source: io::Error,
    },
    #[error("locking {path}")]
    Lock {
        path: PathBuf,
        #[source]
        source: Errno,
    },
    #[error("opening {path}")]
    Open {
        path: PathBuf,
        #[source]
        source: Errno,
    },
    #[error("writing SIM-RESET to the socket to reset the board")]
    ResetSocket {
        #[source]
        source: io::Error,
    },
    #[error("setting up the socket {path}")]
    SetUpSocket {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is busy: its server already has a client")]
    SocketBusy { path: PathBuf },
}

/// Why a socket's first line was no greeting; `got` is what came of it.
#[derive(Debug, thiserror::Error)]
pub enum GreetingError {
    #[error("closed after \"{}\", before a line feed", .got.escape_ascii())]
    Closed { got: Vec<u8> },
    #[error("no line feed in {GREETING_MAX} B: \"{}\"", .got.escape_ascii())]
    Long { got: Vec<u8> },
    #[error("reading after \"{}\"", .got.escape_ascii())]
    Read {
        got: Vec<u8>,
        #[source]
        source: io::Error,
    },
    #[error("nothing more in {} s after \"{}\"", GREETING_WAIT.as_secs(), .got.escape_ascii())]
    Silent {
        got: Vec<u8>,
        #[source]
        source: io::Error,
    },
    #[error("\"{}\" is no greeting", .got.escape_ascii())]
    Unknown { got: Vec<u8> },
}

pub enum Port {
    Serial(SerialPort),
    Socket(UnixStream),
}

impl Port {
    /// Connects to `path` if it is itself a socket; else opens it as a serial port.
    pub fn open(path: &Path) -> Result<Self, Error> {
        if std::fs::symlink_metadata(path).is_ok_and(|found| found.file_type().is_socket()) {
            return connect(path).map(Self::Socket);
        }
        serial(path).map(Self::Serial)
    }

    pub fn send(&self, line: &str) -> io::Result<()> {
        match self {
            Self::Serial(port) => port.write_all(line.as_bytes()),
            Self::Socket(stream) => (&*stream).write_all(line.as_bytes()),
        }
    }

    /// Holds a serial port's board in reset for as long as espflash does: RTS holds EN low while
    /// DTR, off, leaves the boot pin high. A socket has no line to hold.
    pub fn hold(&self) -> Result<(), Error> {
        match self {
            Self::Serial(port) => {
                port.set_dtr(false).map_err(|source| Error::Line {
                    line: "DTR",
                    state: false,
                    source,
                })?;
                rts(port, true)?;
                std::thread::sleep(RESET_HELD);
                Ok(())
            }
            Self::Socket(_) => Ok(()),
        }
    }

    /// Lets a held board boot into its app; asks a socket's server for a reset.
    pub fn release(&self) -> Result<(), Error> {
        match self {
            Self::Serial(port) => rts(port, false),
            Self::Socket(stream) => (&*stream)
                .write_all(b"SIM-RESET\n")
                .map_err(|source| Error::ResetSocket { source }),
        }
    }
}

impl AsFd for Port {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Serial(port) => port.as_fd(),
            Self::Socket(stream) => stream.as_fd(),
        }
    }
}

/// Opens and locks the port before changing anything of it, as another may be using it.
fn serial(path: &Path) -> Result<SerialPort, Error> {
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    // espflash's serial library sets TIOCEXCL, which fails an open with EBUSY.
    let fd = rustix::fs::open(path, flags, Mode::empty()).map_err(|source| {
        let path = path.to_owned();
        match source {
            Errno::BUSY => Error::Held { path, source },
            _ => Error::Open { path, source },
        }
    })?;
    flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(|source| {
        let path = path.to_owned();
        match source {
            Errno::WOULDBLOCK => Error::Held { path, source },
            _ => Error::Lock { path, source },
        }
    })?;
    let configured = tcgetattr(&fd).and_then(|mut termios| {
        termios.make_raw();
        // CLOCAL ignores the modem's lines; HUPCL would drop DTR and RTS at the close.
        termios.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
        termios.control_modes -= ControlModes::HUPCL | ControlModes::CSTOPB;
        termios.set_speed(BAUD)?;
        tcsetattr(&fd, OptionalActions::Now, &termios)
    });
    configured.map_err(|source| Error::Configure {
        path: path.to_owned(),
        source,
    })?;
    Ok(SerialPort::from(fd))
}

fn rts(port: &SerialPort, state: bool) -> Result<(), Error> {
    port.set_rts(state).map_err(|source| Error::Line {
        line: "RTS",
        state,
        source,
    })
}

/// Connects, and takes the server's greeting before the stream is made non-blocking.
fn connect(path: &Path) -> Result<UnixStream, Error> {
    let set_up = |source| Error::SetUpSocket {
        path: path.to_owned(),
        source,
    };
    let handshake = |source| Error::Handshake {
        path: path.to_owned(),
        source,
    };
    let stream = UnixStream::connect(path).map_err(|source| Error::Connect {
        path: path.to_owned(),
        source,
    })?;
    stream
        .set_read_timeout(Some(GREETING_WAIT))
        .map_err(set_up)?;
    let line = greeting(&stream).map_err(handshake)?;
    match line.strip_suffix(b"\r").unwrap_or(&line) {
        b"SIM-BUSY" => Err(Error::SocketBusy {
            path: path.to_owned(),
        }),
        b"SIM-HELLO" => {
            stream.set_read_timeout(None).map_err(set_up)?;
            stream.set_nonblocking(true).map_err(set_up)?;
            Ok(stream)
        }
        _ => Err(handshake(GreetingError::Unknown { got: line })),
    }
}

/// Reads one byte at a time, so that nothing after the line feed is taken.
fn greeting(mut stream: &UnixStream) -> Result<Vec<u8>, GreetingError> {
    let mut got = Vec::with_capacity(GREETING_MAX);
    let mut byte = [0];
    while got.len() < GREETING_MAX {
        match stream.read(&mut byte) {
            Ok(0) => return Err(GreetingError::Closed { got }),
            Ok(_) if byte == *b"\n" => return Ok(got),
            Ok(_) => got.extend_from_slice(&byte),
            Err(source) => match source.kind() {
                io::ErrorKind::Interrupted => {}
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                    return Err(GreetingError::Silent { got, source });
                }
                _ => return Err(GreetingError::Read { got, source }),
            },
        }
    }
    Err(GreetingError::Long { got })
}
