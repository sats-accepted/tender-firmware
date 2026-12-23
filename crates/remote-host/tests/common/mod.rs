//! Spec 05, The host program: what a test needs of a fake board's pty.

use std::error::Error;
use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

pub type Fallible<T = ()> = Result<T, Box<dyn Error>>;

pub struct Pty {
    pub master: OwnedFd,
    pub path: PathBuf,
    /// Kept open, or the master reads an error while no host has the port.
    pub slave: OwnedFd,
}

pub fn pty() -> Fallible<Pty> {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let path = PathBuf::from(ptsname(&master, Vec::new())?.into_string()?);
    let slave = rustix::fs::open(&path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())?;
    Ok(Pty {
        master,
        path,
        slave,
    })
}

/// An empty directory of one test of one test run, removed with it.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn path(test: &str) -> PathBuf {
        let name = format!("{test}-{}", std::process::id());
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
    }

    pub fn new(test: &str) -> Fallible<Self> {
        let dir = Self::path(test);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A directory left behind costs a little of target/ and fails no test.
        fs::remove_dir_all(&self.0).ok();
    }
}

pub fn write(master: &OwnedFd, mut bytes: &[u8]) -> Fallible {
    while !bytes.is_empty() {
        let written = rustix::io::write(master, bytes)?;
        bytes = bytes.get(written..).unwrap_or_default();
    }
    Ok(())
}
