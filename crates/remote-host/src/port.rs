//! Spec 05, The host program: the board's port, held by its lock, raw, and its reset.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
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

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path} is held: the host program or a recipe has its lock")]
    Held {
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
    #[error("locking {path}")]
    Lock {
        path: PathBuf,
        #[source]
        source: Errno,
    },
    #[error("setting {path} raw at {BAUD} baud")]
    Configure {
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
}

pub struct Port(SerialPort);

impl Port {
    /// Opens and locks the port before changing anything of it, as another may be using it.
    pub fn open(path: &Path) -> Result<Self, Error> {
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
        Ok(Self(SerialPort::from(fd)))
    }

    pub fn send(&self, line: &str) -> io::Result<()> {
        self.0.write_all(line.as_bytes())
    }

    /// Holds the board in reset for as long as espflash does: RTS holds EN low while DTR, off,
    /// leaves the boot pin high.
    pub fn hold(&self) -> Result<(), Error> {
        self.0.set_dtr(false).map_err(|source| Error::Line {
            line: "DTR",
            state: false,
            source,
        })?;
        self.rts(true)?;
        std::thread::sleep(RESET_HELD);
        Ok(())
    }

    /// Lets a held board boot into its app.
    pub fn release(&self) -> Result<(), Error> {
        self.rts(false)
    }

    fn rts(&self, state: bool) -> Result<(), Error> {
        self.0.set_rts(state).map_err(|source| Error::Line {
            line: "RTS",
            state,
            source,
        })
    }
}

impl AsFd for Port {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
