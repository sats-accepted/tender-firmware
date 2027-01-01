//! Specs 00 and 07: identity-bound auto-sweep NVS record, boot repair, and ordered policy
//! persistence.

use core::fmt;
use core::str;

/// NVS key in the `tender` namespace that holds the shop till's auto-sweep record.
pub const SWEEP_KEY: &str = "sweep";

/// Maximum UTF-8 byte length of a stored sweep target.
pub const MAX_TARGET_BYTES: usize = 256;

/// Length of the `StoreIdentity` digest bound into every stored sweep record.
pub const WALLET_ID_BYTES: usize = 32;

const VERSION: u8 = 0x01;
const FLAG_ENABLED: u8 = 0x01;
const HEADER_BYTES: usize = 1 + 1 + WALLET_ID_BYTES;

/// Shortest valid encoded sweep record (version + flags + 32-byte wallet identity + 1-byte target).
pub const RECORD_MIN_BYTES: usize = HEADER_BYTES + 1;

/// Longest valid encoded sweep record.
pub const RECORD_MAX_BYTES: usize = HEADER_BYTES + MAX_TARGET_BYTES;

/// 32-byte `StoreIdentity` digest bound to a sweep record (`Debug` redacted).
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct SweepWalletId(pub [u8; WALLET_ID_BYTES]);

impl fmt::Debug for SweepWalletId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SweepWalletId(<redacted>)")
    }
}

/// Why a candidate sweep target string is rejected before storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TargetError {
    #[error("sweep target contains whitespace or a control character")]
    ControlChar,
    #[error("sweep target is empty")]
    Empty,
    #[error("sweep target is {len} B, over the {MAX_TARGET_BYTES} B limit")]
    TooLong { len: usize },
}

/// Length- and character-bounded auto-sweep destination (`Debug` redacted).
#[derive(Clone, Eq, PartialEq)]
pub struct SweepTarget(String);

impl SweepTarget {
    /// Rejects empty targets, UTF-8 byte lengths over `MAX_TARGET_BYTES`, control bytes, and
    /// whitespace.
    pub fn new(raw: String) -> Result<Self, TargetError> {
        if raw.is_empty() {
            return Err(TargetError::Empty);
        }
        if raw.len() > MAX_TARGET_BYTES {
            return Err(TargetError::TooLong { len: raw.len() });
        }
        if raw.bytes().any(|b| b <= 0x20 || b == 0x7f) || raw.chars().any(char::is_whitespace) {
            return Err(TargetError::ControlChar);
        }
        Ok(Self(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SweepTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SweepTarget(<redacted>)")
    }
}

/// Why a stored `"sweep"` blob could not be decoded.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RecordError {
    #[error("stored sweep target is invalid")]
    InvalidTarget(#[source] TargetError),
    #[error("stored sweep record is {len} B, over {RECORD_MAX_BYTES} B")]
    TooLong { len: usize },
    #[error("stored sweep record is {len} B, under {RECORD_MIN_BYTES} B")]
    TooShort { len: usize },
    #[error("stored sweep record has unknown flag bits 0x{0:02x}")]
    UnknownFlags(u8),
    #[error("stored sweep record has unknown version {0}")]
    UnknownVersion(u8),
    #[error("stored sweep target is not valid UTF-8")]
    Utf8(#[source] str::Utf8Error),
}

/// Decoded payload stored under NVS key `"sweep"`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepRecord {
    pub enabled: bool,
    pub target: SweepTarget,
    pub wallet_id: SweepWalletId,
}

impl SweepRecord {
    /// Encodes `self` into `buf` without heap allocation, returning the written slice.
    #[must_use]
    pub fn encode_into<'a>(&self, buf: &'a mut [u8; RECORD_MAX_BYTES]) -> &'a [u8] {
        let target = self.target.as_str().as_bytes();
        let (ver_flags, rest) = buf.split_at_mut(2);
        let (id_slot, target_slot) = rest.split_at_mut(WALLET_ID_BYTES);
        let flag = if self.enabled { FLAG_ENABLED } else { 0 };
        ver_flags.copy_from_slice(&[VERSION, flag]);
        id_slot.copy_from_slice(&self.wallet_id.0);
        let (dst, _) = target_slot.split_at_mut(target.len());
        dst.copy_from_slice(target);
        let (written, _) = buf.split_at(HEADER_BYTES + target.len());
        written
    }

    /// Decodes a `"sweep"` blob; any length, version, flag, UTF-8, or target defect is an error.
    pub fn decode(bytes: &[u8]) -> Result<Self, RecordError> {
        if bytes.len() > RECORD_MAX_BYTES {
            return Err(RecordError::TooLong { len: bytes.len() });
        }
        let Some((header, rest)) = bytes.split_first_chunk::<HEADER_BYTES>() else {
            return Err(RecordError::TooShort { len: bytes.len() });
        };
        if rest.is_empty() {
            return Err(RecordError::TooShort { len: bytes.len() });
        }
        let Some((&[version, flags], id_bytes)) = header.split_first_chunk::<2>() else {
            return Err(RecordError::TooShort { len: bytes.len() });
        };
        if version != VERSION {
            return Err(RecordError::UnknownVersion(version));
        }
        if flags & !FLAG_ENABLED != 0 {
            return Err(RecordError::UnknownFlags(flags));
        }
        let id: [u8; WALLET_ID_BYTES] = id_bytes
            .try_into()
            .map_err(|_| RecordError::TooShort { len: bytes.len() })?;
        let raw = str::from_utf8(rest).map_err(RecordError::Utf8)?;
        let target = SweepTarget::new(raw.to_owned()).map_err(RecordError::InvalidTarget)?;
        Ok(Self {
            enabled: (flags & FLAG_ENABLED) != 0,
            target,
            wallet_id: SweepWalletId(id),
        })
    }
}

/// Deterministic decode result for a successfully read `"sweep"` key.
#[derive(Clone, Debug, Eq, PartialEq)]
enum DecodedSweep {
    Absent,
    Damaged,
    Record(SweepRecord),
}

/// What NVS holds for `"sweep"`; `Unreadable` represents an I/O read failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoredSweep {
    Absent,
    Damaged,
    Record(SweepRecord),
    Unreadable,
}

impl From<DecodedSweep> for StoredSweep {
    fn from(decoded: DecodedSweep) -> Self {
        match decoded {
            DecodedSweep::Absent => Self::Absent,
            DecodedSweep::Damaged => Self::Damaged,
            DecodedSweep::Record(record) => Self::Record(record),
        }
    }
}

/// Durable NVS repair pending before PIN enrolment or mode transitions may proceed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepairAction {
    Disable,
    Erase,
    Reload,
}

/// Write/erase repair action for a successfully decoded `"sweep"` value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WriteRepair {
    Disable,
    Erase,
}

fn write_repair(
    decoded: &DecodedSweep,
    wallet_id: Option<SweepWalletId>,
    pin_set: bool,
    merchant_mode: bool,
) -> Option<WriteRepair> {
    match decoded {
        DecodedSweep::Absent | DecodedSweep::Damaged => None,
        DecodedSweep::Record(record) => {
            if wallet_id.is_some_and(|id| record.wallet_id != id) {
                Some(WriteRepair::Erase)
            } else if record.enabled && (!pin_set || !merchant_mode) {
                Some(WriteRepair::Disable)
            } else {
                None
            }
        }
    }
}

/// Decides what boot repair `stored` needs given the current wallet identity, PIN state, and mode.
#[must_use]
pub fn boot_repair(
    stored: &StoredSweep,
    wallet_id: Option<SweepWalletId>,
    pin_set: bool,
    merchant_mode: bool,
) -> Option<RepairAction> {
    match stored {
        StoredSweep::Absent | StoredSweep::Damaged => None,
        StoredSweep::Record(record) => {
            if wallet_id.is_some_and(|id| record.wallet_id != id) {
                Some(RepairAction::Erase)
            } else if record.enabled && (!pin_set || !merchant_mode) {
                Some(RepairAction::Disable)
            } else {
                None
            }
        }
        StoredSweep::Unreadable => Some(RepairAction::Reload),
    }
}

/// Platform storage adapter for the `"sweep"` key on `main` (ESP-IDF `nvs::put` or sim `StateDir`).
pub trait SweepKv {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Reads `"sweep"` into `buf`. `Ok(None)` = absent, `Ok(Some(Ok(len)))` = fit in `buf`,
    /// `Ok(Some(Err(len)))` = stored blob exceeded `RECORD_MAX_BYTES`.
    fn read_sweep(
        &self,
        buf: &mut [u8; RECORD_MAX_BYTES],
    ) -> Result<Option<Result<usize, usize>>, Self::Error>;

    /// Atomically replaces `"sweep"` in one write (ESP-IDF `nvs::put`, never `EspNvs::set_blob`).
    fn write_sweep(&self, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Erases `"sweep"`, succeeding if already absent.
    fn erase_sweep(&self) -> Result<(), Self::Error>;
}

/// Storage I/O failure on NVS key `"sweep"`, naming the operation that failed.
#[derive(Debug, thiserror::Error)]
pub enum SweepIoError<E: std::error::Error + 'static> {
    #[error("erasing NVS key {SWEEP_KEY:?}")]
    Erase(#[source] E),
    #[error("reading NVS key {SWEEP_KEY:?}")]
    Read(#[source] E),
    #[error("writing NVS key {SWEEP_KEY:?}")]
    Write(#[source] E),
}

/// Failure observed during boot load or repair, logged by the caller without leaking target text.
#[derive(Debug, thiserror::Error)]
pub enum SweepLoadError<E: std::error::Error + 'static> {
    #[error("decoding NVS key {SWEEP_KEY:?}")]
    Decode(#[source] RecordError),
    #[error(transparent)]
    Io(#[from] SweepIoError<E>),
}

/// `main`-owned auto-sweep persistence state enforcing boot repair, identity binding, and ordered
/// durable disablement before PIN removal or switching to Personal Wallet mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepPersistence {
    repair_failed: Option<RepairAction>,
    stored: StoredSweep,
    wallet_id: Option<SweepWalletId>,
}

impl SweepPersistence {
    /// Loads `"sweep"` from NVS and runs durable boot repair when the wallet changed, the PIN is
    /// unset/damaged, or the device is in Personal Wallet mode.
    pub fn load_and_repair<K: SweepKv>(
        kv: &K,
        wallet_id: Option<SweepWalletId>,
        pin_set: bool,
        merchant_mode: bool,
    ) -> (Self, Option<SweepLoadError<K::Error>>) {
        let (stored, load_err) = match read_decoded(kv) {
            Err(io) => (StoredSweep::Unreadable, Some(SweepLoadError::Io(io))),
            Ok((decoded, decode_err)) => (
                StoredSweep::from(decoded),
                decode_err.map(SweepLoadError::Decode),
            ),
        };
        let mut state = Self {
            repair_failed: None,
            stored,
            wallet_id,
        };
        let repair_err = state.apply_boot_repair(kv, pin_set, merchant_mode);
        (state, repair_err.or(load_err))
    }

    /// Binds `wallet_id` once known and runs boot repair.
    pub fn bind_wallet<K: SweepKv>(
        &mut self,
        kv: &K,
        wallet_id: SweepWalletId,
        pin_set: bool,
        merchant_mode: bool,
    ) -> Option<SweepLoadError<K::Error>> {
        self.wallet_id = Some(wallet_id);
        self.apply_boot_repair(kv, pin_set, merchant_mode)
    }

    fn apply_boot_repair<K: SweepKv>(
        &mut self,
        kv: &K,
        pin_set: bool,
        merchant_mode: bool,
    ) -> Option<SweepLoadError<K::Error>> {
        match boot_repair(&self.stored, self.wallet_id, pin_set, merchant_mode)? {
            RepairAction::Disable => self
                .run_write_repair(kv, WriteRepair::Disable)
                .err()
                .map(SweepLoadError::Io),
            RepairAction::Erase => self
                .run_write_repair(kv, WriteRepair::Erase)
                .err()
                .map(SweepLoadError::Io),
            RepairAction::Reload => {
                self.repair_failed = Some(RepairAction::Reload);
                None
            }
        }
    }

    fn run_write_repair<K: SweepKv>(
        &mut self,
        kv: &K,
        action: WriteRepair,
    ) -> Result<(), SweepIoError<K::Error>> {
        match action {
            WriteRepair::Disable => match self.write_disabled(kv) {
                Ok(()) => {
                    self.repair_failed = None;
                    Ok(())
                }
                Err(error) => {
                    self.repair_failed = Some(RepairAction::Disable);
                    Err(error)
                }
            },
            WriteRepair::Erase => match kv.erase_sweep().map_err(SweepIoError::Erase) {
                Ok(()) => {
                    self.stored = StoredSweep::Absent;
                    self.repair_failed = None;
                    Ok(())
                }
                Err(error) => {
                    self.repair_failed = Some(RepairAction::Erase);
                    Err(error)
                }
            },
        }
    }

    /// Re-runs any pending boot repair (or reloads an unreadable `"sweep"` key) before `SetPin` or
    /// switching to Shop Till mode. Returns any decode error found on reload for logging.
    pub fn ensure_repaired<K: SweepKv>(
        &mut self,
        kv: &K,
        pin_set: bool,
        merchant_mode: bool,
    ) -> Result<Option<RecordError>, SweepIoError<K::Error>> {
        let Some(action) = self.repair_failed else {
            return Ok(None);
        };
        match action {
            RepairAction::Disable => self
                .run_write_repair(kv, WriteRepair::Disable)
                .map(|()| None),
            RepairAction::Erase => self.run_write_repair(kv, WriteRepair::Erase).map(|()| None),
            RepairAction::Reload => {
                let (decoded, record_err) = read_decoded(kv)?;
                let repair = write_repair(&decoded, self.wallet_id, pin_set, merchant_mode);
                self.stored = StoredSweep::from(decoded);
                self.repair_failed = None;
                if let Some(write_action) = repair {
                    self.run_write_repair(kv, write_action)?;
                }
                Ok(record_err)
            }
        }
    }

    /// Durably disables an enabled sweep record (or reloads/repairs a pending failure) before
    /// removing the PIN or switching to Personal Wallet mode.
    pub fn disable_before_transition<K: SweepKv>(
        &mut self,
        kv: &K,
    ) -> Result<Option<RecordError>, SweepIoError<K::Error>> {
        let decode_err = self.ensure_repaired(kv, false, false)?;
        if matches!(&self.stored, StoredSweep::Record(rec) if rec.enabled) {
            self.write_disabled(kv)?;
        }
        Ok(decode_err)
    }

    fn write_disabled<K: SweepKv>(&mut self, kv: &K) -> Result<(), SweepIoError<K::Error>> {
        let StoredSweep::Record(record) = &self.stored else {
            return Ok(());
        };
        let mut disabled = record.clone();
        disabled.enabled = false;
        let mut buf = [0u8; RECORD_MAX_BYTES];
        let encoded = disabled.encode_into(&mut buf);
        kv.write_sweep(encoded).map_err(SweepIoError::Write)?;
        self.stored = StoredSweep::Record(disabled);
        Ok(())
    }

    /// The active sweep target, `Some` only when no repair is pending, a PIN is set, the device is
    /// in Shop Till mode, the stored record is enabled, and its wallet identity matches.
    #[must_use]
    pub fn active_target(&self, pin_set: bool, merchant_mode: bool) -> Option<&SweepTarget> {
        if self.repair_failed.is_some() || !pin_set || !merchant_mode {
            return None;
        }
        match &self.stored {
            StoredSweep::Record(record)
                if record.enabled && self.wallet_id == Some(record.wallet_id) =>
            {
                Some(&record.target)
            }
            StoredSweep::Absent
            | StoredSweep::Damaged
            | StoredSweep::Record(_)
            | StoredSweep::Unreadable => None,
        }
    }

    /// True whenever NVS holds any record, damaged blob, or unreadable state for `More` visibility.
    #[must_use]
    pub const fn is_configured(&self) -> bool {
        !matches!(self.stored, StoredSweep::Absent)
    }

    #[must_use]
    pub const fn has_repair_failure(&self) -> bool {
        self.repair_failed.is_some()
    }

    /// Durably writes `target` with `enabled` bound to the current wallet identity, returning
    /// `Ok(None)` if no wallet identity has been bound yet.
    pub fn save_target<K: SweepKv>(
        &mut self,
        kv: &K,
        target: SweepTarget,
        enabled: bool,
    ) -> Result<Option<SweepRecord>, SweepIoError<K::Error>> {
        let Some(wallet_id) = self.wallet_id else {
            return Ok(None);
        };
        let record = SweepRecord {
            enabled,
            target,
            wallet_id,
        };
        let mut buf = [0u8; RECORD_MAX_BYTES];
        let encoded = record.encode_into(&mut buf);
        kv.write_sweep(encoded).map_err(SweepIoError::Write)?;
        self.stored = StoredSweep::Record(record.clone());
        self.repair_failed = None;
        Ok(Some(record))
    }

    /// Durably updates `enabled` on an existing matching record, returning `Ok(None)` if no
    /// matching record exists.
    pub fn set_enabled<K: SweepKv>(
        &mut self,
        kv: &K,
        enabled: bool,
    ) -> Result<Option<SweepRecord>, SweepIoError<K::Error>> {
        let StoredSweep::Record(record) = &self.stored else {
            return Ok(None);
        };
        if self.wallet_id != Some(record.wallet_id) {
            return Ok(None);
        }
        let mut updated = record.clone();
        updated.enabled = enabled;
        let mut buf = [0u8; RECORD_MAX_BYTES];
        let encoded = updated.encode_into(&mut buf);
        kv.write_sweep(encoded).map_err(SweepIoError::Write)?;
        self.stored = StoredSweep::Record(updated.clone());
        self.repair_failed = None;
        Ok(Some(updated))
    }

    /// Durably erases `"sweep"` from NVS and clears any damaged or unreadable state.
    pub fn remove<K: SweepKv>(&mut self, kv: &K) -> Result<(), SweepIoError<K::Error>> {
        kv.erase_sweep().map_err(SweepIoError::Erase)?;
        self.stored = StoredSweep::Absent;
        self.repair_failed = None;
        Ok(())
    }

    /// Projects persisted state plus live runtime status into the UI's `SweepConfig`.
    #[must_use]
    pub fn ui_config(
        &self,
        pin_set: bool,
        merchant_mode: bool,
        live_status: Option<crate::sweep_loop::SweepStatus>,
    ) -> tender_fw_ui::SweepConfig {
        use crate::sweep_loop::{SweepStatus, SweepStatusReason};
        use tender_fw_ui::{SweepConfig, SweepTargetText, SweepUiReason, SweepUiStatus};

        let map_reason = |reason| match reason {
            SweepStatusReason::AddressRejected => SweepUiReason::AddressRejected,
            SweepStatusReason::CouldNotRoute => SweepUiReason::CouldNotRoute,
            SweepStatusReason::Failed => SweepUiReason::Failed,
            SweepStatusReason::RangeUnsupported => SweepUiReason::RangeUnsupported,
            SweepStatusReason::ServerUnreachable => SweepUiReason::ServerUnreachable,
            SweepStatusReason::ServiceRefused => SweepUiReason::ServiceRefused,
            SweepStatusReason::WaitingForChannel => SweepUiReason::WaitingForChannel,
        };
        let ui_status = live_status.map(|status| match status {
            SweepStatus::Idle => SweepUiStatus::Idle,
            SweepStatus::Refused(reason) => SweepUiStatus::Refused(map_reason(reason)),
            SweepStatus::Sending => SweepUiStatus::Sending,
            SweepStatus::Sent { amount } => SweepUiStatus::Sent {
                amount: amount.floored(),
            },
            SweepStatus::Unfollowed => SweepUiStatus::Unfollowed,
        });
        match &self.stored {
            StoredSweep::Absent => SweepConfig::Off,
            StoredSweep::Damaged | StoredSweep::Unreadable => SweepConfig::Damaged,
            StoredSweep::Record(record) => {
                if self.wallet_id != Some(record.wallet_id) {
                    return SweepConfig::Damaged;
                }
                let Ok(target) = SweepTargetText::new(record.target.as_str()) else {
                    return SweepConfig::Damaged;
                };
                if let Some(status) = ui_status
                    && record.enabled
                    && self.repair_failed.is_none()
                    && pin_set
                    && merchant_mode
                {
                    SweepConfig::Active { status, target }
                } else {
                    SweepConfig::Paused { target }
                }
            }
        }
    }
}

fn read_decoded<K: SweepKv>(
    kv: &K,
) -> Result<(DecodedSweep, Option<RecordError>), SweepIoError<K::Error>> {
    let mut buf = [0u8; RECORD_MAX_BYTES];
    match kv.read_sweep(&mut buf).map_err(SweepIoError::Read)? {
        None => Ok((DecodedSweep::Absent, None)),
        Some(Err(len)) => Ok((DecodedSweep::Damaged, Some(RecordError::TooLong { len }))),
        Some(Ok(len)) => match buf
            .get(..len)
            .ok_or(RecordError::TooLong { len })
            .and_then(SweepRecord::decode)
        {
            Ok(record) => Ok((DecodedSweep::Record(record), None)),
            Err(source) => Ok((DecodedSweep::Damaged, Some(source))),
        },
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use super::*;

    #[derive(Debug, Eq, PartialEq, thiserror::Error)]
    #[error("mock NVS {0} failed")]
    struct MockErr(&'static str);

    struct MockKv {
        blob: RefCell<Option<Vec<u8>>>,
        fail_erase: RefCell<bool>,
        fail_read: RefCell<bool>,
        fail_write: RefCell<bool>,
    }

    impl MockKv {
        fn with(blob: Option<Vec<u8>>) -> Self {
            Self {
                blob: RefCell::new(blob),
                fail_erase: RefCell::new(false),
                fail_read: RefCell::new(false),
                fail_write: RefCell::new(false),
            }
        }
    }

    impl SweepKv for MockKv {
        type Error = MockErr;

        fn read_sweep(
            &self,
            buf: &mut [u8; RECORD_MAX_BYTES],
        ) -> Result<Option<Result<usize, usize>>, Self::Error> {
            if *self.fail_read.borrow() {
                return Err(MockErr("read"));
            }
            let guard = self.blob.borrow();
            let Some(bytes) = guard.as_deref() else {
                return Ok(None);
            };
            let Some(dst) = buf.get_mut(..bytes.len()) else {
                return Ok(Some(Err(bytes.len())));
            };
            dst.copy_from_slice(bytes);
            Ok(Some(Ok(bytes.len())))
        }

        fn write_sweep(&self, bytes: &[u8]) -> Result<(), Self::Error> {
            if *self.fail_write.borrow() {
                return Err(MockErr("write"));
            }
            *self.blob.borrow_mut() = Some(bytes.to_vec());
            Ok(())
        }

        fn erase_sweep(&self) -> Result<(), Self::Error> {
            if *self.fail_erase.borrow() {
                return Err(MockErr("erase"));
            }
            *self.blob.borrow_mut() = None;
            Ok(())
        }
    }

    fn encode(record: &SweepRecord) -> Vec<u8> {
        let mut buf = [0u8; RECORD_MAX_BYTES];
        record.encode_into(&mut buf).to_vec()
    }

    fn id(byte: u8) -> SweepWalletId {
        SweepWalletId([byte; WALLET_ID_BYTES])
    }

    fn record(enabled: bool, byte: u8, target: &str) -> SweepRecord {
        SweepRecord {
            enabled,
            target: SweepTarget::new(target.to_owned()).unwrap(),
            wallet_id: id(byte),
        }
    }

    #[test]
    fn codec_round_trips_min_and_max_bounds() {
        let min_rec = record(true, 0x11, "a");
        let min_bytes = encode(&min_rec);
        assert_eq!(min_bytes.len(), RECORD_MIN_BYTES);
        assert_eq!(SweepRecord::decode(&min_bytes), Ok(min_rec));

        let max_target = "x".repeat(MAX_TARGET_BYTES);
        let max_rec = record(false, 0x22, &max_target);
        let max_bytes = encode(&max_rec);
        assert_eq!(max_bytes.len(), RECORD_MAX_BYTES);
        assert_eq!(SweepRecord::decode(&max_bytes), Ok(max_rec));
    }

    #[test]
    fn codec_rejects_short_overlong_bad_version_flags_utf8_and_target() {
        assert_eq!(
            SweepRecord::decode(&[0u8; RECORD_MIN_BYTES - 1]),
            Err(RecordError::TooShort {
                len: RECORD_MIN_BYTES - 1
            })
        );
        assert_eq!(
            SweepRecord::decode(&[0u8; RECORD_MAX_BYTES + 1]),
            Err(RecordError::TooLong {
                len: RECORD_MAX_BYTES + 1
            })
        );

        let mut bad_ver = encode(&record(true, 0x33, "shop@example.com"));
        bad_ver[0] = 0x02;
        assert_eq!(
            SweepRecord::decode(&bad_ver),
            Err(RecordError::UnknownVersion(0x02))
        );

        let mut bad_flags = encode(&record(true, 0x33, "shop@example.com"));
        bad_flags[1] = 0x02;
        assert_eq!(
            SweepRecord::decode(&bad_flags),
            Err(RecordError::UnknownFlags(0x02))
        );

        let mut bad_utf8 = encode(&record(true, 0x33, "shop@example.com"));
        bad_utf8[HEADER_BYTES] = 0xff;
        assert!(matches!(
            SweepRecord::decode(&bad_utf8),
            Err(RecordError::Utf8(_))
        ));

        let mut bad_ctrl = encode(&record(true, 0x33, "shop@example.com"));
        bad_ctrl[HEADER_BYTES] = b'\n';
        assert_eq!(
            SweepRecord::decode(&bad_ctrl),
            Err(RecordError::InvalidTarget(TargetError::ControlChar))
        );

        assert_eq!(SweepTarget::new(String::new()), Err(TargetError::Empty));
        assert_eq!(
            SweepTarget::new("a".repeat(MAX_TARGET_BYTES + 1)),
            Err(TargetError::TooLong {
                len: MAX_TARGET_BYTES + 1
            })
        );
    }

    #[test]
    fn corrupt_nvs_loads_as_damaged_while_io_read_failure_latches_reload() {
        let kv = MockKv::with(Some(vec![0x99; RECORD_MIN_BYTES]));
        let (state, err) = SweepPersistence::load_and_repair(&kv, Some(id(1)), true, true);
        assert_eq!(state.stored, StoredSweep::Damaged);
        assert_eq!(state.repair_failed, None);
        assert!(state.active_target(true, true).is_none());
        assert!(matches!(
            err,
            Some(SweepLoadError::Decode(RecordError::UnknownVersion(0x99)))
        ));

        let kv_over = MockKv::with(Some(vec![0x01; RECORD_MAX_BYTES + 5]));
        let (state_over, err_over) =
            SweepPersistence::load_and_repair(&kv_over, Some(id(1)), true, true);
        assert_eq!(state_over.stored, StoredSweep::Damaged);
        assert!(matches!(
            err_over,
            Some(SweepLoadError::Decode(RecordError::TooLong { .. }))
        ));

        let kv_io = MockKv::with(Some(encode(&record(true, 1, "shop@example.com"))));
        *kv_io.fail_read.borrow_mut() = true;
        let (mut state_io, err_io) =
            SweepPersistence::load_and_repair(&kv_io, Some(id(1)), true, true);
        assert_eq!(state_io.stored, StoredSweep::Unreadable);
        assert_eq!(state_io.repair_failed, Some(RepairAction::Reload));
        assert!(matches!(
            err_io,
            Some(SweepLoadError::Io(SweepIoError::Read(MockErr("read"))))
        ));
        assert!(matches!(
            state_io.disable_before_transition(&kv_io),
            Err(SweepIoError::Read(MockErr("read")))
        ));
        assert!(matches!(
            state_io.ensure_repaired(&kv_io, false, true),
            Err(SweepIoError::Read(MockErr("read")))
        ));

        *kv_io.fail_read.borrow_mut() = false;
        assert_eq!(state_io.disable_before_transition(&kv_io).unwrap(), None);
        assert_eq!(state_io.repair_failed, None);
        let persisted = SweepRecord::decode(kv_io.blob.borrow().as_deref().unwrap()).unwrap();
        assert!(!persisted.enabled);
        let (rebooted, reboot_err) =
            SweepPersistence::load_and_repair(&kv_io, Some(id(1)), true, true);
        assert!(reboot_err.is_none());
        assert!(rebooted.active_target(true, true).is_none());
    }

    #[test]
    fn reload_write_failure_transitions_latch_from_reload_to_disable_or_erase() {
        let kv = MockKv::with(Some(encode(&record(true, 1, "shop@example.com"))));
        *kv.fail_read.borrow_mut() = true;
        let (mut state, _) = SweepPersistence::load_and_repair(&kv, Some(id(1)), false, true);
        assert_eq!(state.repair_failed, Some(RepairAction::Reload));

        *kv.fail_read.borrow_mut() = false;
        *kv.fail_write.borrow_mut() = true;
        assert!(matches!(
            state.ensure_repaired(&kv, false, true),
            Err(SweepIoError::Write(MockErr("write")))
        ));
        assert_eq!(state.repair_failed, Some(RepairAction::Disable));

        *kv.fail_write.borrow_mut() = false;
        assert_eq!(state.ensure_repaired(&kv, false, true).unwrap(), None);
        assert_eq!(state.repair_failed, None);
        let persisted = SweepRecord::decode(kv.blob.borrow().as_deref().unwrap()).unwrap();
        assert!(!persisted.enabled);

        let kv_corrupt = MockKv::with(Some(vec![0x99; RECORD_MIN_BYTES]));
        *kv_corrupt.fail_read.borrow_mut() = true;
        let (mut corrupt_state, _) =
            SweepPersistence::load_and_repair(&kv_corrupt, Some(id(1)), true, true);
        *kv_corrupt.fail_read.borrow_mut() = false;
        assert_eq!(
            corrupt_state
                .ensure_repaired(&kv_corrupt, true, true)
                .unwrap(),
            Some(RecordError::UnknownVersion(0x99))
        );
        assert_eq!(corrupt_state.stored, StoredSweep::Damaged);
    }

    #[test]
    fn replacement_seed_erases_previous_wallet_sweep_on_boot() {
        let old = record(true, 0xaa, "old-owner@example.com");
        let kv = MockKv::with(Some(encode(&old)));
        let (state, err) = SweepPersistence::load_and_repair(&kv, Some(id(0xbb)), true, true);
        assert!(err.is_none());
        assert_eq!(state.stored, StoredSweep::Absent);
        assert!(kv.blob.borrow().is_none());
        assert!(state.active_target(true, true).is_none());
    }

    #[test]
    fn unset_pin_or_personal_mode_durably_disables_sweep_on_boot() {
        for (pin_set, merchant_mode) in [(false, true), (true, false), (false, false)] {
            let rec = record(true, 0x44, "shop@example.com");
            let kv = MockKv::with(Some(encode(&rec)));
            let (state, err) =
                SweepPersistence::load_and_repair(&kv, Some(id(0x44)), pin_set, merchant_mode);
            assert!(err.is_none());
            assert!(state.active_target(true, true).is_none());
            let persisted = SweepRecord::decode(kv.blob.borrow().as_deref().unwrap()).unwrap();
            assert!(!persisted.enabled);
        }
    }

    #[test]
    fn failed_boot_repair_blocks_set_pin_and_merchant_switch_until_durable_repair_succeeds() {
        let rec = record(true, 0x55, "shop@example.com");
        let kv = MockKv::with(Some(encode(&rec)));
        *kv.fail_write.borrow_mut() = true;

        let (mut state, err) = SweepPersistence::load_and_repair(&kv, Some(id(0x55)), false, true);
        assert!(matches!(
            err,
            Some(SweepLoadError::Io(SweepIoError::Write(MockErr("write"))))
        ));
        assert_eq!(state.repair_failed, Some(RepairAction::Disable));
        assert!(state.active_target(true, true).is_none());

        assert!(matches!(
            state.ensure_repaired(&kv, false, true),
            Err(SweepIoError::Write(MockErr("write")))
        ));
        assert_eq!(state.repair_failed, Some(RepairAction::Disable));
        assert!(state.active_target(true, true).is_none());

        *kv.fail_write.borrow_mut() = false;
        assert_eq!(state.ensure_repaired(&kv, false, true).unwrap(), None);
        assert_eq!(state.repair_failed, None);
        let persisted = SweepRecord::decode(kv.blob.borrow().as_deref().unwrap()).unwrap();
        assert!(!persisted.enabled);
        assert!(state.active_target(true, true).is_none());
    }

    #[test]
    fn failed_identity_erase_blocks_transitions_until_erase_succeeds() {
        let old = record(true, 0xaa, "old@example.com");
        let kv = MockKv::with(Some(encode(&old)));
        *kv.fail_erase.borrow_mut() = true;

        let (mut state, err) = SweepPersistence::load_and_repair(&kv, Some(id(0xbb)), true, true);
        assert!(matches!(
            err,
            Some(SweepLoadError::Io(SweepIoError::Erase(MockErr("erase"))))
        ));
        assert_eq!(state.repair_failed, Some(RepairAction::Erase));
        assert!(state.active_target(true, true).is_none());
        assert!(matches!(
            state.ensure_repaired(&kv, true, true),
            Err(SweepIoError::Erase(MockErr("erase")))
        ));

        *kv.fail_erase.borrow_mut() = false;
        assert_eq!(state.ensure_repaired(&kv, true, true).unwrap(), None);
        assert_eq!(state.stored, StoredSweep::Absent);
        assert!(kv.blob.borrow().is_none());
    }

    #[test]
    fn disable_before_transition_writes_disabled_and_aborts_on_write_error() {
        let rec = record(true, 0x77, "till@example.com");
        let kv = MockKv::with(Some(encode(&rec)));
        let (mut state, err) = SweepPersistence::load_and_repair(&kv, Some(id(0x77)), true, true);
        assert!(err.is_none());
        assert_eq!(
            state.active_target(true, true).map(SweepTarget::as_str),
            Some("till@example.com")
        );

        *kv.fail_write.borrow_mut() = true;
        assert!(matches!(
            state.disable_before_transition(&kv),
            Err(SweepIoError::Write(MockErr("write")))
        ));
        let still_enabled = SweepRecord::decode(kv.blob.borrow().as_deref().unwrap()).unwrap();
        assert!(still_enabled.enabled);

        *kv.fail_write.borrow_mut() = false;
        assert_eq!(state.disable_before_transition(&kv).unwrap(), None);
        let persisted = SweepRecord::decode(kv.blob.borrow().as_deref().unwrap()).unwrap();
        assert!(!persisted.enabled);
        assert!(state.active_target(true, true).is_none());
    }

    #[test]
    fn debug_impls_redact_target_and_wallet_id() {
        let rec = record(true, 0xab, "secret-merchant@private.example");
        let kv = MockKv::with(Some(encode(&rec)));
        let (state, _) = SweepPersistence::load_and_repair(&kv, Some(id(0xab)), true, true);
        let rendered = format!("{rec:?} {:?} {state:?}", rec.target);
        assert!(!rendered.contains("secret-merchant"));
        assert!(!rendered.contains("private.example"));
        assert!(!rendered.contains("171"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn ui_config_shows_paused_when_live_policy_is_disarmed() {
        let rec = record(true, 0x55, "till@example.com");
        let kv = MockKv::with(Some(encode(&rec)));
        let (state, _) = SweepPersistence::load_and_repair(&kv, Some(id(0x55)), true, true);
        assert!(matches!(
            state.ui_config(true, true, Some(crate::sweep_loop::SweepStatus::Idle)),
            tender_fw_ui::SweepConfig::Active { .. }
        ));
        assert!(matches!(
            state.ui_config(true, true, None),
            tender_fw_ui::SweepConfig::Paused { .. }
        ));
    }

    #[test]
    fn ui_config_hides_previous_wallet_target_as_damaged_when_erase_fails() {
        let old = record(false, 0xaa, "previous-owner@example.com");
        let kv = MockKv::with(Some(encode(&old)));
        *kv.fail_erase.borrow_mut() = true;
        let (state, _) = SweepPersistence::load_and_repair(&kv, Some(id(0xbb)), false, false);
        assert_eq!(
            state.ui_config(false, false, None),
            tender_fw_ui::SweepConfig::Damaged
        );
    }
}
