//! Spec 00, Config partition: version 1 of the partition's bytes, all integers little-endian.

use core::fmt;
use core::str::Utf8Error;

use crate::auth::{ConfigKeySet, SIGNATURE_LEN, SIGNING_CONTEXT};
use crate::config::{
    Config, ConfigError, Endpoints, LSP_ADDRESS_MAX, LSP_NODE_ID_LEN, Network, URL_MAX,
};

/// In bytes, two flash sectors.
pub const PARTITION_SIZE: usize = 0x2000;
pub const HEADER_LEN: usize = 20;
pub const MAX_PAYLOAD: usize = PARTITION_SIZE - HEADER_LEN;
pub const MAX_PAYLOAD_SIGNED: usize = PARTITION_SIZE - HEADER_LEN - SIGNATURE_LEN;
pub const MAGIC: &[u8; 8] = b"TENDERCF";
pub const VERSION: u8 = 1;
/// Version 2 carries a 64-byte Ed25519 signature after the payload, covered by the CRC-32.
pub const VERSION_SIGNED: u8 = 2;

const ERASED: u8 = 0xFF;
const MUTINYNET: u8 = 1;
const REGTEST: u8 = 2;

const _: () = assert!(
    5 * 2 + 3 * URL_MAX + LSP_NODE_ID_LEN + LSP_ADDRESS_MAX <= MAX_PAYLOAD_SIGNED,
    "the longest configuration must fit the signed partition"
);

/// A string of the payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    EsploraUrl,
    LspAddress,
    LspNodeId,
    RgsUrl,
    VssUrl,
}

impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EsploraUrl => "Esplora URL",
            Self::LspAddress => "LSP address",
            Self::LspNodeId => "LSP node id",
            Self::RgsUrl => "RGS URL",
            Self::VssUrl => "VSS URL",
        })
    }
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum DecodeError {
    #[error("the config partition does not start with the config magic")]
    BadMagic,
    #[error("the config's CRC-32 is {actual:#010x}, not the {expected:#010x} it records")]
    ChecksumMismatch { expected: u32, actual: u32 },
    #[error("no configuration flashed")]
    Empty,
    #[error("the configuration is invalid")]
    InvalidConfig(#[source] ConfigError),
    #[error("the config's signature did not verify under any trusted config key")]
    InvalidSignature,
    #[error("the config's reserved bytes are not zero")]
    NonZeroReserved,
    #[error("the {field} is not UTF-8")]
    NotUtf8 {
        field: Field,
        #[source]
        source: Utf8Error,
    },
    #[error("the config's payload length {len} is too large for the partition")]
    PayloadTooLarge { len: u32 },
    #[error("the config's payload ends inside the {field}")]
    PayloadTruncated { field: Field },
    #[error("byte {at} after the config is not erased")]
    TrailingGarbage { at: usize },
    #[error("the {extra} bytes of the config's payload after its last field are unexpected")]
    TrailingPayload { extra: usize },
    #[error("the config is cut short at {len} bytes")]
    Truncated { len: usize },
    #[error("the config partition is unsigned (version 1) and refused on fused hardware")]
    Unauthenticated,
    #[error("unsupported network code {code}")]
    UnsupportedNetwork { code: u8 },
    #[error("unsupported config version {version}")]
    UnsupportedVersion { version: u8 },
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize()
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "`Config` bounds every field, and the const assertion above their sum"
)]
fn encode_payload(config: &Config) -> (u8, Vec<u8>) {
    let payload: Vec<u8> = [
        config.vss_url(),
        config.esplora_url(),
        config.rgs_url(),
        config.lsp_node_id(),
        config.lsp_address(),
    ]
    .into_iter()
    .flat_map(|field| {
        (field.len() as u16)
            .to_le_bytes()
            .into_iter()
            .chain(field.bytes())
    })
    .collect();
    let network = match config.network() {
        Network::Mutinynet => MUTINYNET,
        Network::Regtest => REGTEST,
    };
    (network, payload)
}

/// The version 1 partition image: magic, version, network, two zeros, payload length, the CRC-32
/// of those 16 bytes and the payload, the payload's five `u16`-length-prefixed strings, then
/// `0xFF`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "`Config` bounds every field, and the const assertion above their sum"
)]
pub fn encode(config: &Config) -> Vec<u8> {
    let (network, payload) = encode_payload(config);
    let mut image = Vec::with_capacity(PARTITION_SIZE);
    image.extend_from_slice(MAGIC);
    image.extend_from_slice(&[VERSION, network, 0, 0]);
    image.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let crc = crc32(&[&image, &payload]);
    image.extend_from_slice(&crc.to_le_bytes());
    image.extend_from_slice(&payload);
    image.resize(PARTITION_SIZE, ERASED);
    image
}

/// The version 2 signed partition image for fused units: appends a 64-byte Ed25519 signature over
/// `SIGNING_CONTEXT || prefix[0..16] || payload` right after `payload`, covered by the CRC-32.
#[expect(
    clippy::cast_possible_truncation,
    reason = "`Config` bounds every field, and the const assertion above their sum"
)]
pub fn encode_signed(config: &Config, sign: impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN]) -> Vec<u8> {
    let (network, payload) = encode_payload(config);
    let mut prefix = Vec::with_capacity(16);
    prefix.extend_from_slice(MAGIC);
    prefix.extend_from_slice(&[VERSION_SIGNED, network, 0, 0]);
    prefix.extend_from_slice(&(payload.len() as u32).to_le_bytes());

    let mut transcript = Vec::with_capacity(SIGNING_CONTEXT.len() + prefix.len() + payload.len());
    transcript.extend_from_slice(SIGNING_CONTEXT);
    transcript.extend_from_slice(&prefix);
    transcript.extend_from_slice(&payload);
    let signature = sign(&transcript);

    let crc = crc32(&[&prefix, &payload, &signature]);
    let mut image = Vec::with_capacity(PARTITION_SIZE);
    image.extend_from_slice(&prefix);
    image.extend_from_slice(&crc.to_le_bytes());
    image.extend_from_slice(&payload);
    image.extend_from_slice(&signature);
    image.resize(PARTITION_SIZE, ERASED);
    image
}

/// The next length-prefixed string and what follows it.
fn record(payload: &[u8], field: Field) -> Result<(&[u8], &[u8]), DecodeError> {
    payload
        .split_first_chunk::<2>()
        .and_then(|(len, rest)| rest.split_at_checked(u16::from_le_bytes(*len).into()))
        .ok_or(DecodeError::PayloadTruncated { field })
}

fn text(bytes: &[u8], field: Field) -> Result<&str, DecodeError> {
    core::str::from_utf8(bytes).map_err(|source| DecodeError::NotUtf8 { field, source })
}

fn parse_body(
    network: u8,
    reserved: [u8; 2],
    payload: &[u8],
    padding: &[u8],
    padding_offset: usize,
) -> Result<Config, DecodeError> {
    if reserved != [0, 0] {
        return Err(DecodeError::NonZeroReserved);
    }
    let network = match network {
        MUTINYNET => Network::Mutinynet,
        REGTEST => Network::Regtest,
        code => return Err(DecodeError::UnsupportedNetwork { code }),
    };
    let (vss_url, tail) = record(payload, Field::VssUrl)?;
    let (esplora_url, tail) = record(tail, Field::EsploraUrl)?;
    let (rgs_url, tail) = record(tail, Field::RgsUrl)?;
    let (lsp_node_id, tail) = record(tail, Field::LspNodeId)?;
    let (lsp_address, tail) = record(tail, Field::LspAddress)?;
    if !tail.is_empty() {
        return Err(DecodeError::TrailingPayload { extra: tail.len() });
    }
    let endpoints = Endpoints {
        vss_url: text(vss_url, Field::VssUrl)?,
        esplora_url: text(esplora_url, Field::EsploraUrl)?,
        rgs_url: text(rgs_url, Field::RgsUrl)?,
        lsp_node_id: text(lsp_node_id, Field::LspNodeId)?,
        lsp_address: text(lsp_address, Field::LspAddress)?,
    };
    let config = Config::new(network, endpoints).map_err(DecodeError::InvalidConfig)?;
    if let Some(at) = padding.iter().position(|&byte| byte != ERASED) {
        return Err(DecodeError::TrailingGarbage {
            at: padding_offset + at,
        });
    }
    Ok(config)
}

/// Reads an unfused version 1 image; the checks run in the order written, so each error implies
/// the ones before it passed.
pub fn decode(bytes: &[u8]) -> Result<Config, DecodeError> {
    if bytes.iter().all(|&byte| byte == ERASED) {
        return Err(DecodeError::Empty);
    }
    let (header, rest) = bytes
        .split_first_chunk::<HEADER_LEN>()
        .ok_or(DecodeError::Truncated { len: bytes.len() })?;
    let [prefix @ .., c0, c1, c2, c3] = *header;
    let [magic @ .., version, network, r0, r1, l0, l1, l2, l3] = prefix;
    if magic != *MAGIC {
        return Err(DecodeError::BadMagic);
    }
    if version != VERSION {
        return Err(DecodeError::UnsupportedVersion { version });
    }
    let len = u32::from_le_bytes([l0, l1, l2, l3]);
    // Bounded before any arithmetic: on the device `usize` is 32 bits.
    let payload_len = usize::try_from(len)
        .ok()
        .filter(|&len| len <= MAX_PAYLOAD)
        .ok_or(DecodeError::PayloadTooLarge { len })?;
    let (payload, padding) = rest
        .split_at_checked(payload_len)
        .ok_or(DecodeError::Truncated { len: bytes.len() })?;
    let expected = u32::from_le_bytes([c0, c1, c2, c3]);
    let actual = crc32(&[&prefix, payload]);
    if actual != expected {
        return Err(DecodeError::ChecksumMismatch { expected, actual });
    }
    parse_body(
        network,
        [r0, r1],
        payload,
        padding,
        HEADER_LEN + payload_len,
    )
}

/// Reads a version 2 authenticated image for fused hardware, requiring a valid Ed25519 signature
/// under `keys`. Version 1 images are refused with [`DecodeError::Unauthenticated`].
pub fn decode_authenticated(bytes: &[u8], keys: &ConfigKeySet) -> Result<Config, DecodeError> {
    if bytes.iter().all(|&byte| byte == ERASED) {
        return Err(DecodeError::Empty);
    }
    let (header, rest) = bytes
        .split_first_chunk::<HEADER_LEN>()
        .ok_or(DecodeError::Truncated { len: bytes.len() })?;
    let [prefix @ .., c0, c1, c2, c3] = *header;
    let [magic @ .., version, network, r0, r1, l0, l1, l2, l3] = prefix;
    if magic != *MAGIC {
        return Err(DecodeError::BadMagic);
    }
    if version == VERSION {
        return Err(DecodeError::Unauthenticated);
    }
    if version != VERSION_SIGNED {
        return Err(DecodeError::UnsupportedVersion { version });
    }
    let len = u32::from_le_bytes([l0, l1, l2, l3]);
    let payload_len = usize::try_from(len)
        .ok()
        .filter(|&len| len <= MAX_PAYLOAD_SIGNED)
        .ok_or(DecodeError::PayloadTooLarge { len })?;
    let (payload, after_payload) = rest
        .split_at_checked(payload_len)
        .ok_or(DecodeError::Truncated { len: bytes.len() })?;
    let (signature, padding) = after_payload
        .split_first_chunk::<SIGNATURE_LEN>()
        .ok_or(DecodeError::Truncated { len: bytes.len() })?;
    let expected = u32::from_le_bytes([c0, c1, c2, c3]);
    let actual = crc32(&[&prefix, payload, signature]);
    if actual != expected {
        return Err(DecodeError::ChecksumMismatch { expected, actual });
    }
    let mut transcript = Vec::with_capacity(SIGNING_CONTEXT.len() + prefix.len() + payload.len());
    transcript.extend_from_slice(SIGNING_CONTEXT);
    transcript.extend_from_slice(&prefix);
    transcript.extend_from_slice(payload);
    if !keys.verify(&transcript, signature) {
        return Err(DecodeError::InvalidSignature);
    }
    parse_body(
        network,
        [r0, r1],
        payload,
        padding,
        HEADER_LEN + payload_len + SIGNATURE_LEN,
    )
}
