//! Specs 02, 03 and 07: the board's `tender` NVS namespace as files under the state directory,
//! which one simulator holds at a time.

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, flock};

/// The most bytes a key holds.
pub const VALUE_MAX: usize = 4_096;
/// ESP-IDF's bound on a key (v5.5.6 `nvs.h`, `NVS_KEY_NAME_MAX_SIZE`, 16 with its NUL).
const KEY_MAX: usize = 15;

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("creating the directory {}", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is held by another simulator", path.display())]
    Held { path: PathBuf },
    #[error("locking {}", path.display())]
    Lock {
        path: PathBuf,
        #[source]
        source: rustix::io::Errno,
    },
    #[error("opening {}", path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    #[error("keeping the lock on {} open in the board child", path.display())]
    Inherit {
        path: PathBuf,
        #[source]
        source: rustix::io::Errno,
    },
    #[error("{} holds no lock to share", path.display())]
    Unlocked { path: PathBuf },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Op {
    List,
    Read,
    Remove,
    Rename,
    Stat,
    Sync,
    Write,
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::List => "listing",
            Self::Read => "reading",
            Self::Remove => "removing",
            Self::Rename => "renaming",
            Self::Stat => "reading the size of",
            Self::Sync => "syncing",
            Self::Write => "writing",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NvsError {
    #[error("{op} {}", path.display())]
    Io {
        op: Op,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("key {key:?} is not 1 to {KEY_MAX} characters of [a-z0-9_]")]
    Key { key: String },
    #[error("{} would hold {length} B, more than {VALUE_MAX}", path.display())]
    TooLong { path: PathBuf, length: u64 },
}

/// The state directory, held exclusively until dropped, or by a board child until its supervisor
/// and it have both exited.
#[derive(Debug)]
pub struct StateDir {
    root: PathBuf,
    nvs: PathBuf,
    /// `None` in a board child, whose inherited descriptor holds the lock without being used.
    lock: Option<File>,
}

fn is_key(key: &str) -> bool {
    (1..=KEY_MAX).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn create(path: &Path) -> Result<(), LockError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|source| LockError::Create {
            path: path.to_owned(),
            source,
        })
}

fn io_error(op: Op, path: &Path) -> impl FnOnce(io::Error) -> NvsError {
    let path = path.to_owned();
    move |source| NvsError::Io { op, path, source }
}

impl StateDir {
    /// Creates `root` if it is not there and locks it.
    pub fn open(root: &Path) -> Result<Self, LockError> {
        create(root)?;
        let path = root.join("sim.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|source| LockError::Open {
                path: path.clone(),
                source,
            })?;
        flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(|source| {
            if source == rustix::io::Errno::WOULDBLOCK {
                LockError::Held { path }
            } else {
                LockError::Lock { path, source }
            }
        })?;
        Self::unlocked(root, Some(lock))
    }

    /// Opens `root` for a board child, whose supervisor holds the lock the child inherited.
    pub fn open_child(root: &Path) -> Result<Self, LockError> {
        Self::unlocked(root, None)
    }

    fn unlocked(root: &Path, lock: Option<File>) -> Result<Self, LockError> {
        let nvs = root.join("nvs");
        create(&nvs)?;
        Ok(Self {
            root: root.to_owned(),
            nvs,
            lock,
        })
    }

    /// Lets every process spawned from now on inherit the lock, which `flock` keeps until the last
    /// descriptor of this open file is closed.
    pub fn share_lock(&self) -> Result<(), ShareError> {
        let path = self.root.join("sim.lock");
        let Some(lock) = &self.lock else {
            return Err(ShareError::Unlocked { path });
        };
        rustix::io::fcntl_setfd(lock, rustix::io::FdFlags::empty())
            .map_err(|source| ShareError::Inherit { path, source })
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    fn file(&self, key: &str) -> Result<PathBuf, NvsError> {
        if is_key(key) {
            Ok(self.nvs.join(format!("{key}.bin")))
        } else {
            Err(NvsError::Key {
                key: key.to_owned(),
            })
        }
    }

    /// `None` if the key holds nothing.
    pub fn read(&self, key: &str) -> Result<Option<Vec<u8>>, NvsError> {
        let path = self.file(key)?;
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(io_error(Op::Read, &path)(source)),
        };
        let mut value = Vec::new();
        file.take(VALUE_MAX as u64 + 1)
            .read_to_end(&mut value)
            .map_err(io_error(Op::Read, &path))?;
        if value.len() > VALUE_MAX {
            let length = fs::metadata(&path)
                .map_err(io_error(Op::Stat, &path))?
                .len();
            return Err(NvsError::TooLong { path, length });
        }
        Ok(Some(value))
    }

    /// Replaces what the key holds in one rename, so a reader finds the old value or the new.
    pub fn write(&self, key: &str, value: &[u8]) -> Result<(), NvsError> {
        let path = self.file(key)?;
        if value.len() > VALUE_MAX {
            return Err(NvsError::TooLong {
                path,
                length: value.len() as u64,
            });
        }
        let tmp = path.with_extension("bin.tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io_error(Op::Write, &tmp))?;
        file.write_all(value).map_err(io_error(Op::Write, &tmp))?;
        file.sync_all().map_err(io_error(Op::Sync, &tmp))?;
        fs::rename(&tmp, &path).map_err(io_error(Op::Rename, &tmp))
    }

    /// Succeeds if the key holds nothing.
    pub fn remove(&self, key: &str) -> Result<(), NvsError> {
        let path = self.file(key)?;
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(io_error(Op::Remove, &path)(error))
            }
            Ok(()) | Err(_) => Ok(()),
        }
    }

    /// The files of keys and of writes a kill cut short, by key; other files are left alone.
    fn entries(&self) -> Result<Vec<(String, PathBuf)>, NvsError> {
        fs::read_dir(&self.nvs)
            .map_err(io_error(Op::List, &self.nvs))?
            .map(|entry| entry.map_err(io_error(Op::List, &self.nvs)))
            .filter_map(|entry| {
                entry
                    .map(|entry| {
                        let name = entry.file_name().into_string().ok()?;
                        let key = name
                            .strip_suffix(".bin")
                            .or_else(|| name.strip_suffix(".bin.tmp"))?;
                        is_key(key).then(|| (key.to_owned(), entry.path()))
                    })
                    .transpose()
            })
            .collect()
    }

    pub fn wipe_all(&self) -> Result<(), NvsError> {
        self.entries()?
            .into_iter()
            .try_for_each(|(_, path)| fs::remove_file(&path).map_err(io_error(Op::Remove, &path)))
    }

    /// Erases the NVS and then the freshness records, so that a kill between the two leaves no
    /// marker without its record.
    pub fn erase(&self) -> Result<(), NvsError> {
        self.wipe_all()?;
        let freshness = self.root.join("freshness");
        match fs::remove_dir_all(&freshness) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(io_error(Op::Remove, &freshness)(error))
            }
            Ok(()) | Err(_) => Ok(()),
        }
    }

    /// Each key held and its length in bytes, by name; never a value.
    pub fn list_keys(&self) -> Result<Vec<(String, usize)>, NvsError> {
        let mut keys = self
            .entries()?
            .into_iter()
            .filter(|(_, path)| path.extension().is_some_and(|ext| ext == "bin"))
            .map(|(key, path)| {
                let length = fs::metadata(&path)
                    .map_err(io_error(Op::Stat, &path))?
                    .len();
                Ok((key, usize::try_from(length).unwrap_or(usize::MAX)))
            })
            .collect::<Result<Vec<_>, NvsError>>()?;
        keys.sort_unstable();
        Ok(keys)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// A state directory of this test's own, removed on drop.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("sim-{}-{n}", std::process::id()));
            fs::remove_dir_all(&path).ok();
            Self(path)
        }

        pub(crate) fn open(&self) -> StateDir {
            StateDir::open(&self.0).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_value_is_read_back_as_written_and_no_temporary_is_left() {
        let scratch = Scratch::new();
        let state = scratch.open();
        assert_eq!(state.read("mode").unwrap(), None);
        state.write("mode", &[1]).unwrap();
        state.write("mode", &[2]).unwrap();
        assert_eq!(state.read("mode").unwrap(), Some(vec![2]));
        let names: Vec<_> = fs::read_dir(scratch.0.join("nvs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["mode.bin"]);
        state.remove("mode").unwrap();
        state.remove("mode").unwrap();
        assert_eq!(state.read("mode").unwrap(), None);
    }

    #[test]
    fn a_value_over_the_bound_is_refused_both_ways() {
        let scratch = Scratch::new();
        let state = scratch.open();
        state.write("wifi", &[0; VALUE_MAX]).unwrap();
        assert!(matches!(
            state.write("wifi", &[0; VALUE_MAX + 1]),
            Err(NvsError::TooLong { length: 4_097, .. })
        ));
        assert_eq!(state.read("wifi").unwrap(), Some(vec![0; VALUE_MAX]));
        fs::write(scratch.0.join("nvs/wifi.bin"), [0; VALUE_MAX + 2]).unwrap();
        assert!(matches!(
            state.read("wifi"),
            Err(NvsError::TooLong { length: 4_098, .. })
        ));
    }

    #[test]
    fn a_key_outside_the_alphabet_or_bound_is_refused() {
        let scratch = Scratch::new();
        let state = scratch.open();
        for key in ["", "Mode", "../mode", "a-b", "sixteen_chars_xx"] {
            assert!(
                matches!(state.read(key), Err(NvsError::Key { .. })),
                "{key:?}"
            );
        }
        for key in [
            "boot_restarts",
            "currency",
            "flip_qr",
            "hide_bal",
            "mode",
            "pin",
            "pin_on",
            "seed0",
            "seed_bak",
            "tz_min",
            "ver_floor",
            "wifi",
        ] {
            state.write(key, &[1]).unwrap();
        }
    }

    #[test]
    fn keys_are_listed_with_lengths_and_wiped_leaving_other_files() {
        let scratch = Scratch::new();
        let state = scratch.open();
        state.write("seed0", &[0xaa; 18]).unwrap();
        state.write("mode", &[1]).unwrap();
        fs::write(scratch.0.join("nvs/pin.bin.tmp"), [1]).unwrap();
        fs::write(scratch.0.join("nvs/notes.txt"), [1]).unwrap();
        assert_eq!(
            state.list_keys().unwrap(),
            [("mode".to_owned(), 1), ("seed0".to_owned(), 18)]
        );
        state.wipe_all().unwrap();
        assert_eq!(state.list_keys().unwrap(), []);
        let left: Vec<_> = fs::read_dir(scratch.0.join("nvs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["notes.txt"]);
    }

    #[test]
    fn a_child_opens_a_held_state_directory_and_erase_takes_both_stores() {
        let scratch = Scratch::new();
        let parent = scratch.open();
        let child = StateDir::open_child(&scratch.0).unwrap();
        child.write("mode", &[1]).unwrap();
        fs::create_dir(scratch.0.join("freshness")).unwrap();
        fs::write(scratch.0.join("freshness/record.bin"), [1]).unwrap();
        assert!(matches!(
            child.share_lock(),
            Err(ShareError::Unlocked { .. })
        ));
        parent.erase().unwrap();
        assert_eq!(parent.list_keys().unwrap(), []);
        assert!(!scratch.0.join("freshness").exists());
        parent.erase().unwrap();
    }

    #[test]
    fn a_held_state_directory_is_refused_until_dropped() {
        let scratch = Scratch::new();
        let state = scratch.open();
        assert!(matches!(
            StateDir::open(&scratch.0),
            Err(LockError::Held { .. })
        ));
        drop(state);
        scratch.open();
    }
}
