//! Spec 00, Freshness partition: the partition, the thread that owns its NVS handles, and the
//! records in NVS that say how a start takes the store's lease.

use core::ffi::CStr;
use core::future::Future;
use core::num::NonZeroU64;
use core::pin::Pin;

use esp_idf_svc::nvs::EspNvs;
use esp_idf_svc::sys::{EspError, vTaskPrioritySet};
use tender_fw_board::nvs::{self, NAMESPACE, Nvs, NvsPartition};
use tender_fw_boot::freshness::{
    FreshnessCodecError, IDENTITY_LEN, Key, RECORD_LEN, STATE_LEN, decode_record, encode_record,
};
use tender_fw_boot::stacks::Thread;
use tender_fw_runtime::start_mode::{self, KvBlob, LeaseKey};
use tender_fw_ui::{chain, same};
use tender_node::{
    FreshnessCell, FreshnessCellError, FreshnessCellState, PersistentDeviceId, StoreIdentity,
    VssStartMode,
};
use tokio::sync::{mpsc, oneshot};

use crate::{entropy, seed, stacks};

const _: () = assert!(STATE_LEN == FreshnessCellState::ENCODED_LEN);
const _: () = assert!(same(NAMESPACE, start_mode::NAMESPACE));

const PARTITION: &CStr = c"freshness";
const PARTITION_NAME: &str = match PARTITION.to_str() {
    Ok(name) => name,
    Err(_) => panic!("PARTITION is not UTF-8"),
};
const RECORDS: &str = "f";

pub const STACK: usize = 8 * 1024;
/// Matches ESP-IDF's pthread default (`CONFIG_PTHREAD_TASK_PRIO_DEFAULT`) so startup calls do not
/// invert priority.
const PRIORITY: u32 = 5;
const QUEUE: usize = 4;

const MARKER: [u8; 1] = [1];

/// Why the partition or its thread did not come up.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("opening NVS namespace {NAMESPACE:?} for the freshness markers")]
    Markers(#[source] EspError),
    #[error("opening NVS partition {PARTITION_NAME:?}")]
    Partition(#[source] nvs::OpenError),
    #[error("opening NVS namespace {RECORDS:?} in partition {PARTITION_NAME:?}")]
    Records(#[source] EspError),
    #[error("starting the freshness thread")]
    Spawn(#[source] std::io::Error),
}

/// Initialises the partition; one ESP-IDF would have to erase is an error.
pub fn partition() -> Result<NvsPartition, OpenError> {
    nvs::open_partition(PARTITION, PARTITION_NAME).map_err(OpenError::Partition)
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
    markers: Nvs,
    records: Nvs,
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

type Reply<T> = oneshot::Sender<Result<T, FreshnessCellError>>;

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
fn serve(records: &Records, mut requests: mpsc::Receiver<Request>) {
    while let Some(request) = requests.blocking_recv() {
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

fn ended() -> FreshnessCellError {
    FreshnessCellError::Storage {
        message: "the freshness thread ended".to_owned(),
    }
}

async fn ask_async<T>(
    requests: mpsc::Sender<Request>,
    request: impl FnOnce(Reply<T>) -> Request,
) -> Result<T, FreshnessCellError> {
    let (reply, replied) = oneshot::channel();
    requests.send(request(reply)).await.map_err(|_| ended())?;
    replied.await.map_err(|_| ended())?
}

/// The freshness records, reached through their thread: LDK Node calls from stacks in PSRAM, on
/// which a flash write fails an assert (ESP-IDF v5.5.6 `components/spi_flash/cache_utils.c:141`).
#[derive(Clone)]
pub struct NvsFreshnessCell {
    requests: mpsc::Sender<Request>,
}

impl NvsFreshnessCell {
    /// Must run before the caller's threads get stacks in PSRAM.
    pub fn spawn(partition: NvsPartition, nvs: NvsPartition) -> Result<Self, OpenError> {
        let records = Records {
            markers: EspNvs::new(nvs, NAMESPACE, true).map_err(OpenError::Markers)?,
            records: EspNvs::new(partition, RECORDS, true).map_err(OpenError::Records)?,
        };
        let (requests, served) = mpsc::channel(QUEUE);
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

    /// Whether the store has a marker or a record. Must run outside a Tokio runtime.
    pub fn is_seeded(&self, identity: &StoreIdentity) -> Result<bool, FreshnessCellError> {
        let identity = *identity;
        let (reply, replied) = oneshot::channel();
        self.requests
            .blocking_send(Request::IsSeeded { identity, reply })
            .map_err(|_| ended())?;
        replied.blocking_recv().map_err(|_| ended())?
    }
}

impl FreshnessCell for NvsFreshnessCell {
    fn read<'a>(
        &'a self,
        id: &'a StoreIdentity,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<FreshnessCellState>, FreshnessCellError>> + Send + 'a,
        >,
    > {
        let identity = *id;
        let requests = self.requests.clone();
        Box::pin(ask_async(requests, move |reply| Request::Read {
            identity,
            reply,
        }))
    }

    fn write<'a>(
        &'a self,
        id: &'a StoreIdentity,
        state: &'a FreshnessCellState,
    ) -> Pin<Box<dyn Future<Output = Result<(), FreshnessCellError>> + Send + 'a>> {
        let (identity, state) = (*id, *state);
        let requests = self.requests.clone();
        Box::pin(ask_async(requests, move |reply| Request::Write {
            identity,
            state,
            reply,
        }))
    }
}

/// The default NVS namespace, as where the lease's values are kept.
struct NvsKv<'a>(&'a Nvs);

impl KvBlob for NvsKv<'_> {
    type Error = EspError;

    fn get<'b>(
        &self,
        key: LeaseKey,
        buffer: &'b mut [u8],
    ) -> Result<Option<Result<&'b [u8], usize>>, EspError> {
        nvs::blob(self.0, key.name(), buffer)
    }

    fn put(&self, key: LeaseKey, value: &[u8]) -> Result<(), EspError> {
        nvs::put(self.0, key.c_name(), value)
    }

    fn remove(&self, key: LeaseKey) -> Result<(), EspError> {
        self.0.remove(key.name()).map(drop)
    }
}

pub type DeviceIdError = start_mode::DeviceIdError<EspError, entropy::Off>;
pub type StartModeError = start_mode::StartModeError<EspError>;

/// The ID this board holds its lease under, drawn and stored if NVS holds none.
pub fn device_id(namespace: &Nvs) -> Result<PersistentDeviceId, DeviceIdError> {
    start_mode::device_id(&NvsKv(namespace), || {
        entropy::check().map(|()| seed::draw())
    })
}

/// Records that the store of a wallet just created may be initialised.
pub fn request_new_store(namespace: &Nvs, identity: &StoreIdentity) -> Result<(), EspError> {
    start_mode::request_new_store(&NvsKv(namespace), identity)
}

/// Records a person's consent to take the lease over, at the next start, from the holder at
/// `epoch`.
pub fn request_takeover(
    namespace: &Nvs,
    identity: &StoreIdentity,
    epoch: NonZeroU64,
) -> Result<(), EspError> {
    start_mode::request_takeover(&NvsKv(namespace), identity, epoch)
}

/// Erases a pending new-store request for `identity` once `identity` has a freshness record.
pub fn settle_new_store(
    namespace: &Nvs,
    cell: &NvsFreshnessCell,
    identity: &StoreIdentity,
) -> Result<(), StartModeError> {
    start_mode::settle_new_store(&NvsKv(namespace), identity, || cell.is_seeded(identity))
}

/// How this start takes the store's lease. It uses up a takeover request, so call it only once the
/// node is about to start.
pub fn start_mode(
    namespace: &Nvs,
    cell: &NvsFreshnessCell,
    identity: &StoreIdentity,
) -> Result<VssStartMode, StartModeError> {
    start_mode::start_mode(&NvsKv(namespace), identity, || cell.is_seeded(identity))
}
