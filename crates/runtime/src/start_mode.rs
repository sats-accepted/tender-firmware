//! Spec 00, Freshness partition: the device ID and the records that say how a start takes the
//! store's lease.

use core::ffi::CStr;
use core::num::NonZeroU64;

use tender_fw_boot::freshness::{
    FreshnessCodecError, IDENTITY_LEN, StartModeChoice, TAKEOVER_LEN, TakeoverRecord,
    resolve_start_mode,
};
use tender_node::{FreshnessCellError, PersistentDeviceId, StoreIdentity, VssStartMode};

/// The NVS namespace the errors and warnings here name, which the platform's store must be in.
pub const NAMESPACE: &str = "tender";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseKey {
    DeviceId,
    NewStore,
    Takeover,
}

impl LeaseKey {
    /// At most 15 bytes, NVS's limit.
    pub const fn c_name(self) -> &'static CStr {
        match self {
            Self::DeviceId => c"dev_id",
            Self::NewStore => c"vss_new",
            Self::Takeover => c"vss_tk",
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::DeviceId => "dev_id",
            Self::NewStore => "vss_new",
            Self::Takeover => "vss_tk",
        }
    }
}

/// Where the lease's values are kept.
pub trait KvBlob {
    type Error: std::error::Error + 'static;

    /// The value under `key`, or its length if `buffer` is too short for it.
    fn get<'b>(
        &self,
        key: LeaseKey,
        buffer: &'b mut [u8],
    ) -> Result<Option<Result<&'b [u8], usize>>, Self::Error>;
    /// A reset during it leaves the old value or the new one.
    fn put(&self, key: LeaseKey, value: &[u8]) -> Result<(), Self::Error>;
    fn remove(&self, key: LeaseKey) -> Result<(), Self::Error>;
}

/// Why this board has no device ID.
#[derive(Debug, thiserror::Error)]
pub enum DeviceIdError<E: std::error::Error + 'static, D: std::error::Error + 'static> {
    #[error("refusing to draw a device ID")]
    Draw(#[source] D),
    #[error(
        "NVS key {NAMESPACE:?}/{:?} holds {found} bytes, not {IDENTITY_LEN}",
        LeaseKey::DeviceId.name()
    )]
    Length { found: usize },
    #[error("reading NVS key {NAMESPACE:?}/{:?}", LeaseKey::DeviceId.name())]
    Read(#[source] E),
    #[error("writing NVS key {NAMESPACE:?}/{:?}", LeaseKey::DeviceId.name())]
    Write(#[source] E),
}

/// The ID this board holds its lease under, drawn and stored if the store holds none.
pub fn device_id<K: KvBlob, D: std::error::Error + 'static>(
    kv: &K,
    draw: impl FnOnce() -> Result<[u8; IDENTITY_LEN], D>,
) -> Result<PersistentDeviceId, DeviceIdError<K::Error, D>> {
    let mut buffer = [0; IDENTITY_LEN];
    let held = kv
        .get(LeaseKey::DeviceId, &mut buffer)
        .map_err(DeviceIdError::Read)?;
    if let Some(held) = held {
        let bytes = held.map_err(|found| DeviceIdError::Length { found })?;
        return bytes
            .try_into()
            .map(PersistentDeviceId)
            .map_err(|_| DeviceIdError::Length { found: bytes.len() });
    }
    let id = draw().map_err(DeviceIdError::Draw)?;
    kv.put(LeaseKey::DeviceId, &id)
        .map_err(DeviceIdError::Write)?;
    log::info!("NVS held no device ID, so stored a new one");
    Ok(PersistentDeviceId(id))
}

/// Records that the store of a wallet just created may be initialised.
pub fn request_new_store<K: KvBlob>(kv: &K, identity: &StoreIdentity) -> Result<(), K::Error> {
    kv.put(LeaseKey::NewStore, &identity.to_bytes())
}

/// Records a person's consent to take the lease over, at the next start, from the holder at
/// `epoch`.
pub fn request_takeover<K: KvBlob>(
    kv: &K,
    identity: &StoreIdentity,
    epoch: NonZeroU64,
) -> Result<(), K::Error> {
    let record = TakeoverRecord {
        identity: identity.to_bytes(),
        epoch,
    };
    kv.put(LeaseKey::Takeover, &record.encode())
}

/// Why the lease's records did not say how to start.
#[derive(Debug, thiserror::Error)]
pub enum StartModeError<E: std::error::Error + 'static> {
    #[error(
        "erasing NVS key {NAMESPACE:?}/{:?}, so not taking the lease over",
        LeaseKey::Takeover.name()
    )]
    EraseTakeover(#[source] E),
    #[error("reading NVS key {NAMESPACE:?}/{:?}", LeaseKey::NewStore.name())]
    ReadNewStore(#[source] E),
    #[error("reading NVS key {NAMESPACE:?}/{:?}", LeaseKey::Takeover.name())]
    ReadTakeover(#[source] E),
    #[error("reading whether the store has a freshness record")]
    Seeded(#[source] FreshnessCellError),
}

/// Erases a pending new-store request for `identity` once `identity` has a freshness record.
pub fn settle_new_store<K: KvBlob>(
    kv: &K,
    identity: &StoreIdentity,
    is_seeded: impl FnOnce() -> Result<bool, FreshnessCellError>,
) -> Result<(), StartModeError<K::Error>> {
    if new_store(kv)? == Some(identity.to_bytes())
        && is_seeded().map_err(StartModeError::Seeded)?
        && let Err(error) = kv.remove(LeaseKey::NewStore)
    {
        // A leftover request initialises nothing, as the store has a record.
        log::warn!(
            "erasing NVS key {NAMESPACE:?}/{:?}: {error}",
            LeaseKey::NewStore.name()
        );
    }
    Ok(())
}

/// The takeover request, erased before it is returned so that it is used at most once.
fn consume_takeover<K: KvBlob>(kv: &K) -> Result<Option<TakeoverRecord>, StartModeError<K::Error>> {
    let mut buffer = [0; TAKEOVER_LEN];
    let Some(held) = kv
        .get(LeaseKey::Takeover, &mut buffer)
        .map_err(StartModeError::ReadTakeover)?
    else {
        return Ok(None);
    };
    kv.remove(LeaseKey::Takeover)
        .map_err(StartModeError::EraseTakeover)?;
    Ok(held
        .map_err(|found| FreshnessCodecError::InvalidTakeoverLength { found })
        .and_then(TakeoverRecord::decode)
        .inspect_err(|error| {
            log::warn!(
                "ignoring NVS key {NAMESPACE:?}/{:?}: {error}",
                LeaseKey::Takeover.name()
            );
        })
        .ok())
}

fn new_store<K: KvBlob>(kv: &K) -> Result<Option<[u8; IDENTITY_LEN]>, StartModeError<K::Error>> {
    let mut buffer = [0; IDENTITY_LEN];
    Ok(kv
        .get(LeaseKey::NewStore, &mut buffer)
        .map_err(StartModeError::ReadNewStore)?
        .and_then(|held| {
            let request = held.ok().and_then(|bytes| bytes.try_into().ok());
            if request.is_none() {
                log::warn!(
                    "ignoring NVS key {NAMESPACE:?}/{:?}: not {IDENTITY_LEN} bytes",
                    LeaseKey::NewStore.name()
                );
            }
            request
        }))
}

/// How this start takes the store's lease. It uses up a takeover request, so call it only once the
/// node is about to start.
pub fn start_mode<K: KvBlob>(
    kv: &K,
    identity: &StoreIdentity,
    is_seeded: impl FnOnce() -> Result<bool, FreshnessCellError>,
) -> Result<VssStartMode, StartModeError<K::Error>> {
    let takeover = consume_takeover(kv)?;
    let choice = resolve_start_mode(
        &identity.to_bytes(),
        takeover,
        new_store(kv)?,
        is_seeded().map_err(StartModeError::Seeded)?,
    );
    Ok(match choice {
        StartModeChoice::InitializeEmpty => VssStartMode::InitializeEmpty,
        StartModeChoice::Normal => VssStartMode::Normal,
        StartModeChoice::Takeover(epoch) => VssStartMode::ForceTakeover {
            expected_epoch: epoch.get(),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::convert::Infallible;

    use super::*;

    #[derive(Default)]
    struct Memory(RefCell<Vec<(LeaseKey, Vec<u8>)>>);

    impl Memory {
        fn held(&self, key: LeaseKey) -> Option<Vec<u8>> {
            self.0
                .borrow()
                .iter()
                .find(|(held, _)| *held == key)
                .map(|(_, value)| value.clone())
        }
    }

    impl KvBlob for Memory {
        type Error = Infallible;

        fn get<'b>(
            &self,
            key: LeaseKey,
            buffer: &'b mut [u8],
        ) -> Result<Option<Result<&'b [u8], usize>>, Infallible> {
            Ok(self.held(key).map(|value| {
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

        fn put(&self, key: LeaseKey, value: &[u8]) -> Result<(), Infallible> {
            self.remove(key)?;
            self.0.borrow_mut().push((key, value.to_vec()));
            Ok(())
        }

        fn remove(&self, key: LeaseKey) -> Result<(), Infallible> {
            self.0.borrow_mut().retain(|(held, _)| *held != key);
            Ok(())
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("no entropy")]
    struct NoEntropy;

    fn identity(url: &str) -> StoreIdentity {
        StoreIdentity::derive(url, "store")
    }

    fn epoch() -> NonZeroU64 {
        NonZeroU64::MIN.saturating_add(8)
    }

    fn started(kv: &Memory, seeded: bool) -> VssStartMode {
        start_mode(kv, &identity("a"), || Ok(seeded)).unwrap()
    }

    #[test]
    fn a_keys_two_names_are_the_same_bytes() {
        for key in [LeaseKey::DeviceId, LeaseKey::NewStore, LeaseKey::Takeover] {
            assert_eq!(key.c_name().to_bytes(), key.name().as_bytes());
        }
    }

    #[test]
    fn a_device_id_is_drawn_once_and_kept() {
        let kv = Memory::default();
        let first = device_id(&kv, || Ok::<_, NoEntropy>([7; IDENTITY_LEN])).unwrap();
        let again = device_id(&kv, || Err(NoEntropy)).unwrap();
        assert_eq!((first.0, again.0), ([7; IDENTITY_LEN], [7; IDENTITY_LEN]));
    }

    #[test]
    fn a_refused_draw_stores_no_device_id() {
        let kv = Memory::default();
        let refused = device_id(&kv, || Err(NoEntropy));
        assert!(matches!(refused, Err(DeviceIdError::Draw(NoEntropy))));
        assert_eq!(kv.held(LeaseKey::DeviceId), None);
    }

    #[test]
    fn a_device_id_of_another_length_is_not_replaced() {
        let kv = Memory::default();
        for found in [IDENTITY_LEN - 1, IDENTITY_LEN + 1] {
            kv.put(LeaseKey::DeviceId, &vec![1; found]).unwrap();
            let refused = device_id(&kv, || Ok::<_, NoEntropy>([7; IDENTITY_LEN]));
            assert!(matches!(refused, Err(DeviceIdError::Length { found: held }) if held == found));
            assert_eq!(kv.held(LeaseKey::DeviceId), Some(vec![1; found]));
        }
    }

    #[test]
    fn a_new_store_request_is_erased_only_for_its_seeded_store() {
        let kv = Memory::default();
        let requested = Some(identity("a").to_bytes().to_vec());
        request_new_store(&kv, &identity("a")).unwrap();

        settle_new_store(&kv, &identity("b"), || Ok(true)).unwrap();
        assert_eq!(kv.held(LeaseKey::NewStore), requested);
        settle_new_store(&kv, &identity("a"), || Ok(false)).unwrap();
        assert_eq!(kv.held(LeaseKey::NewStore), requested);
        settle_new_store(&kv, &identity("a"), || Ok(true)).unwrap();
        assert_eq!(kv.held(LeaseKey::NewStore), None);
    }

    #[test]
    fn a_takeover_is_erased_before_the_record_is_asked_for_and_used_once() {
        let kv = Memory::default();
        request_takeover(&kv, &identity("a"), epoch()).unwrap();
        let asked = Cell::new(false);

        let mode = start_mode(&kv, &identity("a"), || {
            assert_eq!(kv.held(LeaseKey::Takeover), None);
            asked.set(true);
            Ok(true)
        })
        .unwrap();

        assert!(asked.get());
        assert!(matches!(
            mode,
            VssStartMode::ForceTakeover { expected_epoch: 9 }
        ));
        assert!(matches!(started(&kv, true), VssStartMode::Normal));
    }

    #[test]
    fn a_takeover_stays_erased_when_the_record_cannot_be_read() {
        let kv = Memory::default();
        request_takeover(&kv, &identity("a"), epoch()).unwrap();

        let failed = start_mode(&kv, &identity("a"), || {
            Err(FreshnessCellError::Storage {
                message: "gone".to_owned(),
            })
        });

        assert!(matches!(failed, Err(StartModeError::Seeded(_))));
        assert_eq!(kv.held(LeaseKey::Takeover), None);
    }

    #[test]
    fn a_takeover_outranks_a_new_store_which_outranks_a_normal_start() {
        let kv = Memory::default();
        assert!(matches!(started(&kv, false), VssStartMode::Normal));

        request_new_store(&kv, &identity("a")).unwrap();
        assert!(matches!(started(&kv, false), VssStartMode::InitializeEmpty));
        assert!(matches!(started(&kv, true), VssStartMode::Normal));

        request_takeover(&kv, &identity("a"), epoch()).unwrap();
        assert!(matches!(
            started(&kv, false),
            VssStartMode::ForceTakeover { expected_epoch: 9 }
        ));
    }

    #[test]
    fn another_stores_takeover_is_erased_unused() {
        let kv = Memory::default();
        request_takeover(&kv, &identity("b"), epoch()).unwrap();
        assert!(matches!(started(&kv, true), VssStartMode::Normal));
        assert_eq!(kv.held(LeaseKey::Takeover), None);
    }
}
