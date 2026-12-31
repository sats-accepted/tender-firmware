//! Spec 00, Freshness partition: the NVS keys and records, and which way a start goes.

use std::ffi::CString;
use std::num::{NonZeroU8, NonZeroU64};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub const IDENTITY_LEN: usize = 32;
pub const STATE_LEN: usize = 50;
pub const RECORD_LEN: usize = IDENTITY_LEN + STATE_LEN;
pub const TAKEOVER_LEN: usize = IDENTITY_LEN + size_of::<u64>();

/// Characters of the identity's base64url in a key: with the prefix, NVS's limit of 15.
const KEY_TAIL_LEN: usize = 14;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FreshnessCodecError {
    #[error("the freshness record names another store")]
    IdentityMismatch,
    #[error("the freshness record is {found} bytes, not {RECORD_LEN}")]
    InvalidLength { found: usize },
    #[error("the takeover request is {found} bytes, not {TAKEOVER_LEN}")]
    InvalidTakeoverLength { found: usize },
    #[error("the freshness record is missing, though its marker says one was written")]
    MissingValueAfterMarker,
    #[error("the takeover request names lease epoch 0")]
    ZeroTakeoverEpoch,
}

/// An NVS key of at most 15 ASCII bytes, none NUL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Key {
    name: String,
    terminated: CString,
}

impl Key {
    fn new(prefix: char, identity: &[u8; IDENTITY_LEN]) -> Self {
        let name: String = std::iter::once(prefix)
            .chain(URL_SAFE_NO_PAD.encode(identity).chars().take(KEY_TAIL_LEN))
            .collect();
        // Neither the prefix nor base64url has a NUL, so the filter drops nothing.
        let terminated = CString::from(name.bytes().filter_map(NonZeroU8::new).collect::<Vec<_>>());
        Self { name, terminated }
    }

    /// The key of the store's record, in `freshness`.
    pub fn record(identity: &[u8; IDENTITY_LEN]) -> Self {
        Self::new('f', identity)
    }

    /// The key of the store's marker that a record was written, in `nvs`.
    pub fn marker(identity: &[u8; IDENTITY_LEN]) -> Self {
        Self::new('s', identity)
    }

    pub fn as_str(&self) -> &str {
        &self.name
    }

    pub fn as_c_str(&self) -> &std::ffi::CStr {
        &self.terminated
    }
}

pub fn encode_record(identity: &[u8; IDENTITY_LEN], state: &[u8; STATE_LEN]) -> [u8; RECORD_LEN] {
    concat(identity, state)
}

/// The state the store's record holds, or `None` if the store never had one.
pub fn decode_record(
    identity: &[u8; IDENTITY_LEN],
    marker_present: bool,
    raw_value: Option<&[u8]>,
) -> Result<Option<[u8; STATE_LEN]>, FreshnessCodecError> {
    let Some(bytes) = raw_value else {
        return if marker_present {
            Err(FreshnessCodecError::MissingValueAfterMarker)
        } else {
            Ok(None)
        };
    };
    let (found, state) =
        split(bytes).ok_or(FreshnessCodecError::InvalidLength { found: bytes.len() })?;
    if found == identity {
        Ok(Some(*state))
    } else {
        Err(FreshnessCodecError::IdentityMismatch)
    }
}

/// A person's confirmed request to take the lease over from its holder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TakeoverRecord {
    pub identity: [u8; IDENTITY_LEN],
    pub epoch: NonZeroU64,
}

impl TakeoverRecord {
    pub fn encode(&self) -> [u8; TAKEOVER_LEN] {
        concat(&self.identity, &self.epoch.get().to_be_bytes())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FreshnessCodecError> {
        let (identity, epoch) = split(bytes)
            .ok_or(FreshnessCodecError::InvalidTakeoverLength { found: bytes.len() })?;
        NonZeroU64::new(u64::from_be_bytes(*epoch))
            .map(|epoch| Self {
                identity: *identity,
                epoch,
            })
            .ok_or(FreshnessCodecError::ZeroTakeoverEpoch)
    }
}

/// Whether a new-store request is for this store.
pub fn new_store_matches(identity: &[u8; IDENTITY_LEN], request: &[u8; IDENTITY_LEN]) -> bool {
    identity == request
}

/// Which way a start takes the store's lease.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartModeChoice {
    InitializeEmpty,
    Normal,
    /// Takes over the lease held at this epoch.
    Takeover(NonZeroU64),
}

/// `seeded` is whether the store has a marker or a record.
pub fn resolve_start_mode(
    identity: &[u8; IDENTITY_LEN],
    takeover: Option<TakeoverRecord>,
    new_store: Option<[u8; IDENTITY_LEN]>,
    seeded: bool,
) -> StartModeChoice {
    match takeover.filter(|takeover| takeover.identity == *identity) {
        None if !seeded
            && new_store.is_some_and(|request| new_store_matches(identity, &request)) =>
        {
            StartModeChoice::InitializeEmpty
        }
        None => StartModeChoice::Normal,
        Some(takeover) => StartModeChoice::Takeover(takeover.epoch),
    }
}

fn concat<const N: usize>(identity: &[u8; IDENTITY_LEN], rest: &[u8]) -> [u8; N] {
    let mut joined = [0; N];
    joined
        .iter_mut()
        .zip(identity.iter().chain(rest))
        .for_each(|(to, from)| *to = *from);
    joined
}

/// The identity and the `N` bytes after it, if `bytes` is exactly those.
fn split<const N: usize>(bytes: &[u8]) -> Option<(&[u8; IDENTITY_LEN], &[u8; N])> {
    let (identity, rest) = bytes.split_first_chunk()?;
    Some((identity, rest.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const IDENTITY: [u8; IDENTITY_LEN] = [0xfb; IDENTITY_LEN];
    const OTHER: [u8; IDENTITY_LEN] = [0x11; IDENTITY_LEN];
    const STATE: [u8; STATE_LEN] = [7; STATE_LEN];

    fn epoch(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("a non-zero epoch")
    }

    fn takeover(identity: [u8; IDENTITY_LEN]) -> TakeoverRecord {
        TakeoverRecord {
            identity,
            epoch: epoch(9),
        }
    }

    #[test]
    fn keys_are_the_prefix_and_14_base64url_characters() {
        // 0xfb repeated uses both characters base64url has and base64 does not.
        let record = Key::record(&IDENTITY);
        assert_eq!(record.as_str(), "f-_v7-_v7-_v7-_");
        assert_eq!(record.as_c_str().to_bytes(), record.as_str().as_bytes());
        assert_eq!(Key::marker(&IDENTITY).as_str(), "s-_v7-_v7-_v7-_");
    }

    #[test]
    fn a_record_is_the_identity_then_the_state() {
        let blob = encode_record(&IDENTITY, &STATE);
        assert_eq!(blob.to_vec(), [&IDENTITY[..], &STATE[..]].concat());
    }

    #[test]
    fn neither_marker_nor_record_is_an_unseeded_store() {
        assert_eq!(decode_record(&IDENTITY, false, None), Ok(None));
    }

    #[test]
    fn a_marker_without_a_record_is_refused() {
        assert_eq!(
            decode_record(&IDENTITY, true, None),
            Err(FreshnessCodecError::MissingValueAfterMarker)
        );
    }

    #[test]
    fn a_record_of_another_length_is_refused() {
        for marker in [false, true] {
            for found in [0, 31, 32, RECORD_LEN - 1, RECORD_LEN + 1] {
                assert_eq!(
                    decode_record(&IDENTITY, marker, Some(&vec![0xfb; found])),
                    Err(FreshnessCodecError::InvalidLength { found })
                );
            }
        }
    }

    #[test]
    fn a_record_of_another_store_is_refused() {
        let blob = encode_record(&OTHER, &STATE);
        for marker in [false, true] {
            assert_eq!(
                decode_record(&IDENTITY, marker, Some(&blob)),
                Err(FreshnessCodecError::IdentityMismatch)
            );
        }
    }

    #[test]
    fn a_takeover_request_is_the_identity_then_the_big_endian_epoch() {
        let record = TakeoverRecord {
            identity: IDENTITY,
            epoch: epoch(0x0102_0304_0506_0708),
        };
        assert_eq!(
            record.encode().to_vec(),
            [&IDENTITY[..], &[1, 2, 3, 4, 5, 6, 7, 8]].concat()
        );
    }

    #[test]
    fn a_takeover_request_of_another_length_is_refused() {
        for found in [0, IDENTITY_LEN, TAKEOVER_LEN - 1, TAKEOVER_LEN + 1] {
            assert_eq!(
                TakeoverRecord::decode(&vec![1; found]),
                Err(FreshnessCodecError::InvalidTakeoverLength { found })
            );
        }
    }

    #[test]
    fn a_takeover_request_for_epoch_0_is_refused() {
        let bytes: [u8; TAKEOVER_LEN] = concat(&IDENTITY, &[0; 8]);
        assert_eq!(
            TakeoverRecord::decode(&bytes),
            Err(FreshnessCodecError::ZeroTakeoverEpoch)
        );
    }

    #[test]
    fn a_takeover_request_beats_a_new_store_request_seeded_or_not() {
        for seeded in [false, true] {
            assert_eq!(
                resolve_start_mode(&IDENTITY, Some(takeover(IDENTITY)), Some(IDENTITY), seeded),
                StartModeChoice::Takeover(epoch(9))
            );
        }
    }

    #[test]
    fn only_an_unseeded_store_named_by_a_new_store_request_is_initialised() {
        let resolve = |request, seeded| resolve_start_mode(&IDENTITY, None, request, seeded);
        assert_eq!(
            resolve(Some(IDENTITY), false),
            StartModeChoice::InitializeEmpty
        );
        assert_eq!(resolve(Some(IDENTITY), true), StartModeChoice::Normal);
        assert_eq!(resolve(Some(OTHER), false), StartModeChoice::Normal);
        assert_eq!(resolve(None, false), StartModeChoice::Normal);
    }

    #[test]
    fn a_takeover_request_for_another_store_is_ignored() {
        assert_eq!(
            resolve_start_mode(&IDENTITY, Some(takeover(OTHER)), None, true),
            StartModeChoice::Normal
        );
        assert_eq!(
            resolve_start_mode(&IDENTITY, Some(takeover(OTHER)), Some(IDENTITY), false),
            StartModeChoice::InitializeEmpty
        );
    }

    proptest! {
        #[test]
        fn keys_fit_nvs_for_any_identity(identity: [u8; IDENTITY_LEN]) {
            for key in [Key::record(&identity), Key::marker(&identity)] {
                prop_assert_eq!(key.as_str().len(), 15);
                prop_assert_eq!(key.as_c_str().to_bytes(), key.as_str().as_bytes());
                prop_assert!(key.as_str().bytes().all(
                    |byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
                ));
            }
        }

        #[test]
        fn a_record_decodes_to_its_state(
            identity: [u8; IDENTITY_LEN],
            state in prop::collection::vec(any::<u8>(), STATE_LEN),
            marker: bool,
        ) {
            let state: [u8; STATE_LEN] = state.try_into().expect("STATE_LEN bytes");
            let blob = encode_record(&identity, &state);
            prop_assert_eq!(decode_record(&identity, marker, Some(&blob)), Ok(Some(state)));
        }

        #[test]
        fn a_takeover_request_round_trips(identity: [u8; IDENTITY_LEN], epoch: NonZeroU64) {
            let record = TakeoverRecord { identity, epoch };
            prop_assert_eq!(TakeoverRecord::decode(&record.encode()), Ok(record));
        }
    }
}
