//! Spec 00, Freshness partition: the records, markers and lease values of a live node, as files
//! under the state directory.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use bitcoin_hashes::{Hash, sha256};
use tender_fw_boot::freshness::{FreshnessCodecError, RECORD_LEN, decode_record, encode_record};
use tender_fw_runtime::start_mode::{KvBlob, LeaseKey};
use tender_fw_ui::chain;
use tender_node::{FreshnessCell, FreshnessCellError, FreshnessCellState, StoreIdentity};

use crate::nvs::{NvsError, Op, StateDir};

const MARKER: [u8; 1] = [1];
/// With the `fm_` prefix, the most an NVS key holds.
const MARKER_HEX_LEN: usize = 12;

#[derive(Debug, thiserror::Error)]
enum RecordError {
    #[error("decoding {}", path.display())]
    Codec {
        path: PathBuf,
        #[source]
        source: FreshnessCodecError,
    },
    #[error("{op} {}", path.display())]
    Io {
        op: Op,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("reaching the freshness marker")]
    Marker(#[source] NvsError),
    #[error("decoding the state in {}", path.display())]
    State {
        path: PathBuf,
        #[source]
        source: Box<FreshnessCellError>,
    },
}

impl From<RecordError> for FreshnessCellError {
    fn from(error: RecordError) -> Self {
        match error {
            error @ (RecordError::Codec { .. }
            | RecordError::Io { .. }
            | RecordError::Marker(_)) => Self::Storage {
                message: chain(&error),
            },
            RecordError::State { source, .. } => *source,
        }
    }
}

fn io_error(op: Op, path: &Path) -> impl FnOnce(io::Error) -> RecordError {
    let path = path.to_owned();
    move |source| RecordError::Io { op, path, source }
}

/// Makes the directory's entries as they are now survive a power cut.
fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn digest(identity: &StoreIdentity) -> String {
    sha256::Hash::hash(&identity.to_bytes()).to_string()
}

fn marker_key(identity: &StoreIdentity) -> String {
    let tail: String = digest(identity).chars().take(MARKER_HEX_LEN).collect();
    format!("fm_{tail}")
}

/// The freshness records, one file for each store in `freshness/`, with a marker in the NVS that
/// one was written.
#[derive(Clone, Debug)]
pub struct FileFreshnessCell {
    state: Arc<StateDir>,
    /// Writers of a record share its temporary file.
    writes: Arc<Mutex<()>>,
}

impl FileFreshnessCell {
    pub fn new(state: Arc<StateDir>) -> Self {
        Self {
            state,
            writes: Arc::default(),
        }
    }

    fn record_path(&self, identity: &StoreIdentity) -> PathBuf {
        self.state
            .path()
            .join("freshness")
            .join(format!("{}.bin", digest(identity)))
    }

    fn marked(&self, identity: &StoreIdentity) -> Result<bool, RecordError> {
        self.state
            .read(&marker_key(identity))
            .map(|marker| marker.is_some())
            .map_err(RecordError::Marker)
    }

    /// Whether the store has a marker or a record.
    pub fn is_seeded(&self, identity: &StoreIdentity) -> Result<bool, FreshnessCellError> {
        let path = self.record_path(identity);
        Ok(self.marked(identity)? || path.try_exists().map_err(io_error(Op::Stat, &path))?)
    }

    fn load(&self, identity: &StoreIdentity) -> Result<Option<FreshnessCellState>, RecordError> {
        let marked = self.marked(identity)?;
        let path = self.record_path(identity);
        let codec = |source| RecordError::Codec {
            path: path.clone(),
            source,
        };
        let value = match File::open(&path) {
            Ok(file) => {
                let mut value = Vec::new();
                file.take(RECORD_LEN as u64 + 1)
                    .read_to_end(&mut value)
                    .map_err(io_error(Op::Read, &path))?;
                if value.len() > RECORD_LEN {
                    let length = fs::metadata(&path)
                        .map_err(io_error(Op::Stat, &path))?
                        .len();
                    return Err(codec(FreshnessCodecError::InvalidLength {
                        found: usize::try_from(length).unwrap_or(usize::MAX),
                    }));
                }
                Some(value)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(source) => return Err(io_error(Op::Read, &path)(source)),
        };
        decode_record(&identity.to_bytes(), marked, value.as_deref())
            .map_err(codec)?
            .map(|state| {
                FreshnessCellState::decode(&state).map_err(|source| RecordError::State {
                    path: path.clone(),
                    source: Box::new(source),
                })
            })
            .transpose()
    }

    /// The record first, so a kill between the two leaves no marker without its record.
    fn store(
        &self,
        identity: &StoreIdentity,
        state: &FreshnessCellState,
    ) -> Result<(), RecordError> {
        let _writing = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let root = self.state.path();
        let dir = root.join("freshness");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(io_error(Op::Write, &dir))?;
        sync_dir(root).map_err(io_error(Op::Sync, root))?;
        let path = self.record_path(identity);
        let tmp = path.with_extension("bin.tmp");
        let result = (|| {
            let mut file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(io_error(Op::Write, &tmp))?;
            file.write_all(&encode_record(&identity.to_bytes(), &state.encode()))
                .map_err(io_error(Op::Write, &tmp))?;
            file.sync_all().map_err(io_error(Op::Sync, &tmp))?;
            drop(file);
            fs::rename(&tmp, &path).map_err(io_error(Op::Rename, &tmp))
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }
        sync_dir(&dir).map_err(io_error(Op::Sync, &dir))?;
        if !self.marked(identity)? {
            self.state
                .put_durably(&marker_key(identity), &MARKER)
                .map_err(RecordError::Marker)?;
        }
        Ok(())
    }
}

impl FreshnessCell for FileFreshnessCell {
    fn read(&self, id: &StoreIdentity) -> Result<Option<FreshnessCellState>, FreshnessCellError> {
        Ok(self.load(id)?)
    }

    fn write(
        &self,
        id: &StoreIdentity,
        state: &FreshnessCellState,
    ) -> Result<(), FreshnessCellError> {
        Ok(self.store(id, state)?)
    }
}

impl StateDir {
    fn sync_nvs(&self) -> Result<(), NvsError> {
        let path = self.path().join("nvs");
        sync_dir(&path).map_err(|source| NvsError::Io {
            op: Op::Sync,
            path,
            source,
        })
    }

    fn put_durably(&self, key: &str, value: &[u8]) -> Result<(), NvsError> {
        self.write(key, value)?;
        self.sync_nvs()
    }
}

impl KvBlob for StateDir {
    type Error = NvsError;

    fn get<'b>(
        &self,
        key: LeaseKey,
        buffer: &'b mut [u8],
    ) -> Result<Option<Result<&'b [u8], usize>>, NvsError> {
        Ok(self.read(key.name())?.map(|value| {
            let found = value.len();
            buffer
                .get_mut(..found)
                .map(|head| {
                    head.copy_from_slice(&value);
                    &*head
                })
                .ok_or(found)
        }))
    }

    fn put(&self, key: LeaseKey, value: &[u8]) -> Result<(), NvsError> {
        self.put_durably(key.name(), value)
    }

    fn remove(&self, key: LeaseKey) -> Result<(), NvsError> {
        // The inherent `remove`, by key name. The sync keeps a used takeover request erased.
        StateDir::remove(self, key.name())?;
        self.sync_nvs()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::convert::Infallible;
    use std::num::NonZeroU64;
    use std::os::unix::fs::PermissionsExt;

    use tender_fw_boot::freshness::IDENTITY_LEN;
    use tender_fw_runtime::start_mode::{
        DeviceIdError, device_id, request_new_store, request_takeover, settle_new_store, start_mode,
    };
    use tender_node::VssStartMode;

    use super::*;
    use crate::nvs::tests::Scratch;

    fn identity(url: &str) -> StoreIdentity {
        StoreIdentity::derive(url, "store")
    }

    fn state(seq: u8) -> FreshnessCellState {
        let mut bytes = [0; FreshnessCellState::ENCODED_LEN];
        let [format, .., last] = &mut bytes;
        (*format, *last) = (1, seq);
        FreshnessCellState::decode(&bytes).unwrap()
    }

    fn cell(scratch: &Scratch) -> FileFreshnessCell {
        FileFreshnessCell::new(Arc::new(scratch.open()))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn a_written_state_is_read_back_and_seeds_only_its_store() {
        let scratch = Scratch::new();
        let cell = cell(&scratch);
        let (a, b) = (identity("a"), identity("b"));
        assert_eq!(cell.read(&a).unwrap(), None);
        assert!(!cell.is_seeded(&a).unwrap());

        cell.write(&a, &state(1)).unwrap();
        cell.write(&a, &state(2)).unwrap();

        assert_eq!(cell.read(&a).unwrap(), Some(state(2)));
        assert!(cell.is_seeded(&a).unwrap());
        assert_eq!(cell.read(&b).unwrap(), None);
        assert!(!cell.is_seeded(&b).unwrap());
        let freshness = scratch.0.join("freshness");
        assert_eq!(names(&freshness), [format!("{}.bin", digest(&a))]);
        assert_eq!(
            fs::metadata(&freshness).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let marker = marker_key(&a);
        assert_eq!(marker.len(), 15);
        assert_eq!(names(&scratch.0.join("nvs")), [format!("{marker}.bin")]);
    }

    #[test]
    fn losing_the_records_but_not_the_marker_fails_closed() {
        let scratch = Scratch::new();
        let cell = cell(&scratch);
        let a = identity("a");
        cell.write(&a, &state(1)).unwrap();
        fs::remove_dir_all(scratch.0.join("freshness")).unwrap();

        assert!(cell.is_seeded(&a).unwrap());
        assert!(matches!(
            cell.load(&a),
            Err(RecordError::Codec {
                source: FreshnessCodecError::MissingValueAfterMarker,
                ..
            })
        ));
        assert!(matches!(
            cell.read(&a),
            Err(FreshnessCellError::Storage { .. })
        ));
    }

    #[test]
    fn a_record_of_another_length_fails_closed() {
        let scratch = Scratch::new();
        let cell = cell(&scratch);
        let a = identity("a");
        cell.write(&a, &state(1)).unwrap();
        for length in [0, RECORD_LEN - 1, RECORD_LEN + 1, RECORD_LEN + 100] {
            fs::write(cell.record_path(&a), vec![0; length]).unwrap();
            assert!(
                matches!(
                    cell.load(&a),
                    Err(RecordError::Codec {
                        source: FreshnessCodecError::InvalidLength { found },
                        ..
                    }) if found == length
                ),
                "{length}"
            );
        }
    }

    #[test]
    fn a_record_of_another_store_fails_closed() {
        let scratch = Scratch::new();
        let cell = cell(&scratch);
        let (a, b) = (identity("a"), identity("b"));
        cell.write(&b, &state(1)).unwrap();
        fs::copy(cell.record_path(&b), cell.record_path(&a)).unwrap();

        assert!(matches!(
            cell.load(&a),
            Err(RecordError::Codec {
                source: FreshnessCodecError::IdentityMismatch,
                ..
            })
        ));
    }

    #[test]
    fn a_record_that_is_not_written_leaves_no_marker() {
        let scratch = Scratch::new();
        let cell = cell(&scratch);
        let a = identity("a");
        // A directory where the record goes fails the rename, the last step before the marker.
        fs::create_dir_all(cell.record_path(&a)).unwrap();

        assert!(matches!(
            cell.store(&a, &state(1)),
            Err(RecordError::Io { op: Op::Rename, .. })
        ));
        assert!(!cell.marked(&a).unwrap());
        assert!(!cell.record_path(&a).with_extension("bin.tmp").exists());
    }

    #[test]
    fn a_device_id_is_kept_across_opens() {
        let scratch = Scratch::new();
        let first = device_id(&scratch.open(), || Ok::<_, io::Error>([7; IDENTITY_LEN])).unwrap();
        let again = device_id(&scratch.open(), || {
            Err(io::Error::other("drawn a second time"))
        })
        .unwrap();
        assert_eq!((first.0, again.0), ([7; IDENTITY_LEN], [7; IDENTITY_LEN]));
    }

    #[test]
    fn a_new_store_request_is_erased_only_once_its_store_is_seeded() {
        let scratch = Scratch::new();
        let cell = cell(&scratch);
        let kv = &*cell.state;
        let (a, b) = (identity("a"), identity("b"));
        let requested = Some(a.to_bytes().to_vec());
        request_new_store(kv, &a).unwrap();

        cell.write(&b, &state(1)).unwrap();
        settle_new_store(kv, &b, || cell.is_seeded(&b)).unwrap();
        settle_new_store(kv, &a, || cell.is_seeded(&a)).unwrap();
        assert_eq!(kv.read("vss_new").unwrap(), requested);
        assert!(matches!(
            start_mode(kv, &a, || cell.is_seeded(&a)),
            Ok(VssStartMode::InitializeEmpty)
        ));

        cell.write(&a, &state(1)).unwrap();
        settle_new_store(kv, &a, || cell.is_seeded(&a)).unwrap();
        assert_eq!(kv.read("vss_new").unwrap(), None);
    }

    #[test]
    fn a_takeover_is_erased_before_the_record_is_asked_for_and_used_once() {
        let scratch = Scratch::new();
        let kv = scratch.open();
        let a = identity("a");
        let epoch = NonZeroU64::MIN.saturating_add(8);
        request_takeover(&kv, &a, epoch).unwrap();
        let asked = Cell::new(false);

        let mode = start_mode(&kv, &a, || {
            assert_eq!(kv.read("vss_tk").unwrap(), None);
            asked.set(true);
            Ok(true)
        })
        .unwrap();

        assert!(asked.get());
        assert!(matches!(
            mode,
            VssStartMode::ForceTakeover { expected_epoch: 9 }
        ));
        assert!(matches!(
            start_mode(&kv, &a, || Ok(true)),
            Ok(VssStartMode::Normal)
        ));
    }

    #[test]
    fn a_value_too_long_for_the_buffer_is_reported_by_its_length() {
        let scratch = Scratch::new();
        let kv = scratch.open();
        kv.write("dev_id", &[1; IDENTITY_LEN + 1]).unwrap();
        let mut buffer = [0; IDENTITY_LEN];
        assert_eq!(
            kv.get(LeaseKey::DeviceId, &mut buffer).unwrap(),
            Some(Err(IDENTITY_LEN + 1))
        );
        let refused = device_id(&kv, || Ok::<_, Infallible>([7; IDENTITY_LEN]));
        assert!(matches!(
            refused,
            Err(DeviceIdError::Length { found }) if found == IDENTITY_LEN + 1
        ));
    }
}
