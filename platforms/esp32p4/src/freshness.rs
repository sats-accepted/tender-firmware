//! Spec 00, Freshness partition: the partition, the thread that owns its NVS handles, and the
//! records in NVS that say how a start takes the store's lease.

use core::ffi::CStr;
use core::num::NonZeroU64;
use std::sync::mpsc::{self, Receiver, SyncSender};

use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, EspNvsPartition, NvsCustom, NvsDefault};
use esp_idf_svc::sys::{EspError, esp, nvs_flash_init_partition, vTaskPrioritySet};
use tender_fw_board::nvs::{self, NAMESPACE};
use tender_fw_boot::freshness::{
    FreshnessCodecError, IDENTITY_LEN, Key, RECORD_LEN, STATE_LEN, StartModeChoice, TAKEOVER_LEN,
    TakeoverRecord, decode_record, encode_record, resolve_start_mode,
};
use tender_fw_boot::stacks::Thread;
use tender_fw_ui::chain;
use tender_node::{
    FreshnessCell, FreshnessCellError, FreshnessCellState, PersistentDeviceId, StoreIdentity,
    VssStartMode,
};

use crate::{entropy, seed, stacks};

const _: () = assert!(STATE_LEN == FreshnessCellState::ENCODED_LEN);

const PARTITION: &CStr = c"freshness";
const PARTITION_NAME: &str = match PARTITION.to_str() {
    Ok(name) => name,
    Err(_) => panic!("PARTITION is not UTF-8"),
};
const RECORDS: &str = "f";

pub const STACK: usize = 8 * 1024;
/// That of LDK Node's VSS runtime threads, which wait on this one.
const PRIORITY: u32 = 5;
const QUEUE: usize = 4;

const MARKER: [u8; 1] = [1];

const DEVICE_ID_KEY: &CStr = c"dev_id";
const DEVICE_ID_NAME: &str = match DEVICE_ID_KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("DEVICE_ID_KEY is not UTF-8"),
};
const NEW_STORE_KEY: &CStr = c"vss_new";
const NEW_STORE_NAME: &str = match NEW_STORE_KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("NEW_STORE_KEY is not UTF-8"),
};
const TAKEOVER_KEY: &CStr = c"vss_tk";
const TAKEOVER_NAME: &str = match TAKEOVER_KEY.to_str() {
    Ok(name) => name,
    Err(_) => panic!("TAKEOVER_KEY is not UTF-8"),
};

/// Why the partition or its thread did not come up.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("initialising NVS partition {PARTITION_NAME:?} without erasing it")]
    Init(#[source] EspError),
    #[error("opening NVS namespace {NAMESPACE:?} for the freshness markers")]
    Markers(#[source] EspError),
    #[error("opening NVS namespace {RECORDS:?} in partition {PARTITION_NAME:?}")]
    Records(#[source] EspError),
    #[error("starting the freshness thread")]
    Spawn(#[source] std::io::Error),
    #[error("taking NVS partition {PARTITION_NAME:?}")]
    Take(#[source] EspError),
}

/// Initialises the partition; one ESP-IDF would have to erase is an error.
pub fn partition() -> Result<EspNvsPartition<NvsCustom>, OpenError> {
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    // SAFETY: a NUL-terminated partition name, which the call only reads.
    let initialised = unsafe { nvs_flash_init_partition(PARTITION.as_ptr()) };
    esp!(initialised).map_err(OpenError::Init)?;
    // Only after the init above: `take` erases a partition that init refuses as full or newer
    // (esp-idf-svc 0.53.0 `src/nvs.rs:144-151`).
    EspNvsPartition::<NvsCustom>::take(PARTITION_NAME).map_err(OpenError::Take)
}

/// Why a record was not read or written.
#[derive(Debug, thiserror::Error)]
enum RecordError {
    #[error("decoding NVS key {key:?}")]
    Codec {
        key: String,
        #[source]
        source: FreshnessCodecError,
    },
    #[error("reading NVS key {key:?}")]
    Read {
        key: String,
        #[source]
        source: EspError,
    },
    #[error("writing NVS key {key:?}")]
    Write {
        key: String,
        #[source]
        source: EspError,
    },
}

impl From<RecordError> for FreshnessCellError {
    fn from(error: RecordError) -> Self {
        Self::Storage {
            message: chain(&error),
        }
    }
}

/// The handles the thread owns: the records, and the markers in the partition the seed is in.
struct Records {
    markers: EspNvs<NvsDefault>,
    records: EspNvs<NvsCustom>,
}

impl Records {
    fn marked(&self, identity: &[u8; IDENTITY_LEN]) -> Result<bool, RecordError> {
        let key = Key::marker(identity);
        self.markers
            .blob_len(key.as_str())
            .map(|len| len.is_some())
            .map_err(|source| RecordError::Read {
                key: key.as_str().to_owned(),
                source,
            })
    }

    fn is_seeded(&self, identity: &StoreIdentity) -> Result<bool, FreshnessCellError> {
        let identity = identity.to_bytes();
        if self.marked(&identity)? {
            return Ok(true);
        }
        let key = Key::record(&identity);
        Ok(self
            .records
            .blob_len(key.as_str())
            .map_err(|source| RecordError::Read {
                key: key.as_str().to_owned(),
                source,
            })?
            .is_some())
    }

    fn read(
        &self,
        identity: &StoreIdentity,
    ) -> Result<Option<FreshnessCellState>, FreshnessCellError> {
        let identity = identity.to_bytes();
        let marked = self.marked(&identity)?;
        let key = Key::record(&identity);
        let codec = |source| RecordError::Codec {
            key: key.as_str().to_owned(),
            source,
        };
        let mut buffer = [0; RECORD_LEN];
        let value = nvs::blob(&self.records, key.as_str(), &mut buffer)
            .map_err(|source| RecordError::Read {
                key: key.as_str().to_owned(),
                source,
            })?
            .map(|value| value.map_err(|found| codec(FreshnessCodecError::InvalidLength { found })))
            .transpose()?;
        decode_record(&identity, marked, value)
            .map_err(codec)?
            .map(|state| FreshnessCellState::decode(&state))
            .transpose()
    }

    /// The record first, so a reset between the two leaves no marker without its record.
    fn write(
        &self,
        identity: &StoreIdentity,
        state: &FreshnessCellState,
    ) -> Result<(), FreshnessCellError> {
        let identity = identity.to_bytes();
        let key = Key::record(&identity);
        let record = encode_record(&identity, &state.encode());
        nvs::put(&self.records, key.as_c_str(), &record).map_err(|source| RecordError::Write {
            key: key.as_str().to_owned(),
            source,
        })?;
        if !self.marked(&identity)? {
            let marker = Key::marker(&identity);
            nvs::put(&self.markers, marker.as_c_str(), &MARKER).map_err(|source| {
                RecordError::Write {
                    key: marker.as_str().to_owned(),
                    source,
                }
            })?;
        }
        Ok(())
    }
}

type Reply<T> = SyncSender<Result<T, FreshnessCellError>>;

enum Request {
    IsSeeded {
        identity: StoreIdentity,
        reply: Reply<bool>,
    },
    Read {
        identity: StoreIdentity,
        reply: Reply<Option<FreshnessCellState>>,
    },
    Write {
        identity: StoreIdentity,
        state: FreshnessCellState,
        reply: Reply<()>,
    },
}

// A reply nobody waits for is dropped.
fn serve(records: &Records, requests: Receiver<Request>) {
    for request in requests {
        match request {
            Request::IsSeeded { identity, reply } => {
                reply.send(records.is_seeded(&identity)).ok();
            }
            Request::Read { identity, reply } => {
                reply.send(records.read(&identity)).ok();
            }
            Request::Write {
                identity,
                state,
                reply,
            } => {
                reply.send(records.write(&identity, &state)).ok();
            }
        }
        stacks::measure(Thread::Freshness);
    }
}

/// The freshness records, reached through their thread: LDK Node calls from stacks in PSRAM, on
/// which a flash write fails an assert (ESP-IDF v5.5.6 `components/spi_flash/cache_utils.c:141`).
#[derive(Clone)]
pub struct NvsFreshnessCell {
    requests: SyncSender<Request>,
}

impl NvsFreshnessCell {
    /// Must run before the caller's threads get stacks in PSRAM.
    pub fn spawn(
        partition: EspNvsPartition<NvsCustom>,
        nvs: EspDefaultNvsPartition,
    ) -> Result<Self, OpenError> {
        let records = Records {
            markers: EspNvs::new(nvs, NAMESPACE, true).map_err(OpenError::Markers)?,
            records: EspNvs::new(partition, RECORDS, true).map_err(OpenError::Records)?,
        };
        let (requests, served) = mpsc::sync_channel(QUEUE);
        std::thread::Builder::new()
            .name("freshness".to_owned())
            .stack_size(STACK)
            .spawn(move || {
                #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
                // SAFETY: a null handle names the calling task, and the priority is a valid one.
                unsafe {
                    vTaskPrioritySet(core::ptr::null_mut(), PRIORITY);
                }
                serve(&records, served);
            })
            .map_err(OpenError::Spawn)?;
        Ok(Self { requests })
    }

    fn ask<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T, FreshnessCellError> {
        let ended = || FreshnessCellError::Storage {
            message: "the freshness thread ended".to_owned(),
        };
        let (reply, replied) = mpsc::sync_channel(1);
        self.requests.send(request(reply)).map_err(|_| ended())?;
        replied.recv().map_err(|_| ended())?
    }

    /// Whether the store has a marker or a record.
    pub fn is_seeded(&self, identity: &StoreIdentity) -> Result<bool, FreshnessCellError> {
        let identity = *identity;
        self.ask(|reply| Request::IsSeeded { identity, reply })
    }
}

impl FreshnessCell for NvsFreshnessCell {
    fn read(&self, id: &StoreIdentity) -> Result<Option<FreshnessCellState>, FreshnessCellError> {
        let identity = *id;
        self.ask(|reply| Request::Read { identity, reply })
    }

    fn write(
        &self,
        id: &StoreIdentity,
        state: &FreshnessCellState,
    ) -> Result<(), FreshnessCellError> {
        let (identity, state) = (*id, *state);
        self.ask(|reply| Request::Write {
            identity,
            state,
            reply,
        })
    }
}

/// Why this board has no device ID.
#[derive(Debug, thiserror::Error)]
pub enum DeviceIdError {
    #[error("refusing to draw a device ID")]
    Entropy(#[source] entropy::Off),
    #[error("NVS key {NAMESPACE:?}/{DEVICE_ID_NAME:?} holds {found} bytes, not {IDENTITY_LEN}")]
    Length { found: usize },
    #[error("reading NVS key {NAMESPACE:?}/{DEVICE_ID_NAME:?}")]
    Read(#[source] EspError),
    #[error("writing NVS key {NAMESPACE:?}/{DEVICE_ID_NAME:?}")]
    Write(#[source] EspError),
}

/// The ID this board holds its lease under, drawn and stored if NVS holds none.
pub fn device_id(namespace: &EspNvs<NvsDefault>) -> Result<PersistentDeviceId, DeviceIdError> {
    let mut buffer = [0; IDENTITY_LEN];
    let held = nvs::blob(namespace, DEVICE_ID_NAME, &mut buffer).map_err(DeviceIdError::Read)?;
    if let Some(held) = held {
        let bytes = held.map_err(|found| DeviceIdError::Length { found })?;
        return bytes
            .try_into()
            .map(PersistentDeviceId)
            .map_err(|_| DeviceIdError::Length { found: bytes.len() });
    }
    entropy::check().map_err(DeviceIdError::Entropy)?;
    let id = seed::draw();
    nvs::put(namespace, DEVICE_ID_KEY, &id).map_err(DeviceIdError::Write)?;
    log::info!("NVS held no device ID, so stored a new one");
    Ok(PersistentDeviceId(id))
}

/// Records that the store of a wallet just created may be initialised.
pub fn request_new_store(
    namespace: &EspNvs<NvsDefault>,
    identity: &StoreIdentity,
) -> Result<(), EspError> {
    nvs::put(namespace, NEW_STORE_KEY, &identity.to_bytes())
}

/// Records a person's consent to take the lease over, at the next start, from the holder at
/// `epoch`.
pub fn request_takeover(
    namespace: &EspNvs<NvsDefault>,
    identity: &StoreIdentity,
    epoch: NonZeroU64,
) -> Result<(), EspError> {
    let record = TakeoverRecord {
        identity: identity.to_bytes(),
        epoch,
    };
    nvs::put(namespace, TAKEOVER_KEY, &record.encode())
}

/// Why the lease's records did not say how to start.
#[derive(Debug, thiserror::Error)]
pub enum StartModeError {
    #[error("erasing NVS key {NAMESPACE:?}/{TAKEOVER_NAME:?}, so not taking the lease over")]
    EraseTakeover(#[source] EspError),
    #[error("reading NVS key {NAMESPACE:?}/{NEW_STORE_NAME:?}")]
    ReadNewStore(#[source] EspError),
    #[error("reading NVS key {NAMESPACE:?}/{TAKEOVER_NAME:?}")]
    ReadTakeover(#[source] EspError),
    #[error("reading whether the store has a freshness record")]
    Seeded(#[source] FreshnessCellError),
}

/// Erases a pending new-store request for `identity` once `identity` has a freshness record.
pub fn settle_new_store(
    namespace: &EspNvs<NvsDefault>,
    cell: &NvsFreshnessCell,
    identity: &StoreIdentity,
) -> Result<(), StartModeError> {
    if new_store(namespace)? == Some(identity.to_bytes())
        && cell.is_seeded(identity).map_err(StartModeError::Seeded)?
        && let Err(error) = namespace.remove(NEW_STORE_NAME)
    {
        // A leftover request initialises nothing, as the store has a record.
        log::warn!("erasing NVS key {NAMESPACE:?}/{NEW_STORE_NAME:?}: {error}");
    }
    Ok(())
}

/// The takeover request, erased before it is returned so that it is used at most once.
fn consume_takeover(
    namespace: &EspNvs<NvsDefault>,
) -> Result<Option<TakeoverRecord>, StartModeError> {
    let mut buffer = [0; TAKEOVER_LEN];
    let Some(held) =
        nvs::blob(namespace, TAKEOVER_NAME, &mut buffer).map_err(StartModeError::ReadTakeover)?
    else {
        return Ok(None);
    };
    namespace
        .remove(TAKEOVER_NAME)
        .map_err(StartModeError::EraseTakeover)?;
    Ok(held
        .map_err(|found| FreshnessCodecError::InvalidTakeoverLength { found })
        .and_then(TakeoverRecord::decode)
        .inspect_err(|error| {
            log::warn!("ignoring NVS key {NAMESPACE:?}/{TAKEOVER_NAME:?}: {error}");
        })
        .ok())
}

fn new_store(namespace: &EspNvs<NvsDefault>) -> Result<Option<[u8; IDENTITY_LEN]>, StartModeError> {
    let mut buffer = [0; IDENTITY_LEN];
    Ok(nvs::blob(namespace, NEW_STORE_NAME, &mut buffer)
        .map_err(StartModeError::ReadNewStore)?
        .and_then(|held| {
            let request = held.ok().and_then(|bytes| bytes.try_into().ok());
            if request.is_none() {
                log::warn!(
                    "ignoring NVS key {NAMESPACE:?}/{NEW_STORE_NAME:?}: not {IDENTITY_LEN} bytes"
                );
            }
            request
        }))
}

/// How this start takes the store's lease. It uses up a takeover request, so call it only once the
/// node is about to start.
pub fn start_mode(
    namespace: &EspNvs<NvsDefault>,
    cell: &NvsFreshnessCell,
    identity: &StoreIdentity,
) -> Result<VssStartMode, StartModeError> {
    let takeover = consume_takeover(namespace)?;
    let choice = resolve_start_mode(
        &identity.to_bytes(),
        takeover,
        new_store(namespace)?,
        cell.is_seeded(identity).map_err(StartModeError::Seeded)?,
    );
    Ok(match choice {
        StartModeChoice::InitializeEmpty => VssStartMode::InitializeEmpty,
        StartModeChoice::Normal => VssStartMode::Normal,
        StartModeChoice::Takeover(epoch) => VssStartMode::ForceTakeover {
            expected_epoch: epoch.get(),
        },
    })
}
