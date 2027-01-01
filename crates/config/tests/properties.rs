//! Spec 00, Config partition: the partition's bytes, their round trip and every refusal in the
//! order the checks run.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml's test allowance does not reach helpers"
)]

use proptest::prelude::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use tender_fw_config::{
    Config, ConfigError, ConfigKeySet, DecodeError, Endpoints, Field, HEADER_LEN, MAX_PAYLOAD,
    MAX_PAYLOAD_SIGNED, Network, PARTITION_SIZE, SIGNATURE_LEN, TextError, UrlError, decode,
    decode_authenticated, encode, encode_signed,
};

const NODE_ID: &str = "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FIELDS: [&str; 5] = ["http://v", "http://e", "http://r", NODE_ID, "l:1"];

fn config(network: Network, [vss, esplora, rgs, node_id, address]: [&str; 5]) -> Config {
    Config::new(
        network,
        Endpoints {
            vss_url: vss,
            esplora_url: esplora,
            rgs_url: rgs,
            lsp_node_id: node_id,
            lsp_address: address,
        },
    )
    .expect("a valid configuration")
}

fn records(fields: &[&[u8]]) -> Vec<u8> {
    fields
        .iter()
        .flat_map(|field| {
            let len = u16::try_from(field.len()).expect("a short field");
            [&len.to_le_bytes()[..], field].concat()
        })
        .collect()
}

/// An image with a correct CRC over whatever it is given.
fn image(network: u8, reserved: [u8; 2], payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).expect("a short payload");
    let mut image = [
        &b"TENDERCF"[..],
        &[1, network],
        &reserved,
        &len.to_le_bytes(),
    ]
    .concat();
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&image);
    hasher.update(payload);
    image.extend(hasher.finalize().to_le_bytes());
    image.extend_from_slice(payload);
    image
}

fn valid_payload() -> Vec<u8> {
    records(&FIELDS.map(str::as_bytes))
}

/// Where the image of [`FIELDS`] ends.
fn end() -> usize {
    HEADER_LEN + valid_payload().len()
}

#[test]
fn the_layout_is_pinned() {
    let written = encode(&config(Network::Regtest, FIELDS));
    let expected = image(2, [0, 0], &valid_payload());
    assert_eq!(written.len(), PARTITION_SIZE);
    assert_eq!(written[..expected.len()], expected);
    assert!(written[expected.len()..].iter().all(|&byte| byte == 0xFF));
    let mutinynet = encode(&config(Network::Mutinynet, FIELDS));
    assert_eq!(mutinynet[9], 1);
}

#[test]
fn erased_or_absent_is_empty() {
    for bytes in [&[][..], &[0xFF], &[0xFF; 19], &[0xFF; PARTITION_SIZE]] {
        assert_eq!(decode(bytes), Err(DecodeError::Empty));
    }
}

#[test]
fn header_refusals_in_order() {
    let good = encode(&config(Network::Mutinynet, FIELDS));
    for len in 1..HEADER_LEN {
        assert_eq!(decode(&good[..len]), Err(DecodeError::Truncated { len }));
    }
    let mut bytes = good.clone();
    bytes[0] = b't';
    bytes[8] = 2;
    assert_eq!(decode(&bytes), Err(DecodeError::BadMagic));
    bytes[0] = b'T';
    bytes[12..16].fill(0xFF);
    assert_eq!(
        decode(&bytes),
        Err(DecodeError::UnsupportedVersion { version: 2 })
    );
}

#[test]
fn a_payload_length_past_the_bound_is_refused_before_any_sum() {
    for len in [
        u32::try_from(MAX_PAYLOAD).expect("small") + 1,
        u32::MAX - 19,
        u32::MAX,
    ] {
        let mut bytes = encode(&config(Network::Mutinynet, FIELDS));
        bytes[12..16].copy_from_slice(&len.to_le_bytes());
        assert_eq!(decode(&bytes), Err(DecodeError::PayloadTooLarge { len }));
    }
    let mut bytes = encode(&config(Network::Mutinynet, FIELDS));
    let cut = end() - 1;
    bytes.truncate(cut);
    assert_eq!(decode(&bytes), Err(DecodeError::Truncated { len: cut }));
}

#[test]
fn the_checksum_is_checked_before_what_it_covers() {
    let mut bytes = image(9, [1, 0], &[]);
    let expected = u32::from_le_bytes(bytes[16..20].try_into().expect("four bytes"));
    bytes[16] ^= 1;
    assert_eq!(
        decode(&bytes),
        Err(DecodeError::ChecksumMismatch {
            expected: expected ^ 1,
            actual: expected,
        })
    );
}

#[test]
fn reserved_then_network() {
    assert_eq!(
        decode(&image(9, [0, 1], &[])),
        Err(DecodeError::NonZeroReserved)
    );
    for code in [0, 3, 0xFF] {
        assert_eq!(
            decode(&image(code, [0, 0], &[])),
            Err(DecodeError::UnsupportedNetwork { code })
        );
    }
}

#[test]
fn a_payload_short_of_a_field_names_it() {
    let payload = valid_payload();
    let starts = [
        (Field::VssUrl, 0),
        (Field::EsploraUrl, 10),
        (Field::RgsUrl, 20),
        (Field::LspNodeId, 30),
        (Field::LspAddress, 98),
    ];
    for (field, start) in starts {
        for cut in [start, start + 1, start + 2] {
            assert_eq!(
                decode(&image(1, [0, 0], &payload[..cut])),
                Err(DecodeError::PayloadTruncated { field }),
                "{cut}"
            );
        }
    }
}

#[test]
fn a_payload_past_its_fields_is_refused_before_they_are_read() {
    let mut payload = records(&[b"\xff", b"", b"", b"", b""]);
    payload.push(0);
    assert_eq!(
        decode(&image(1, [0, 0], &payload)),
        Err(DecodeError::TrailingPayload { extra: 1 })
    );
}

#[test]
fn bad_fields() {
    let mut fields = FIELDS.map(str::as_bytes);
    fields[2] = b"\xff";
    let source = core::str::from_utf8(std::hint::black_box(b"\xff")).expect_err("not UTF-8");
    assert_eq!(
        decode(&image(1, [0, 0], &records(&fields))),
        Err(DecodeError::NotUtf8 {
            field: Field::RgsUrl,
            source,
        })
    );
    fields[2] = b"";
    assert_eq!(
        decode(&image(1, [0, 0], &records(&fields))),
        Err(DecodeError::InvalidConfig(ConfigError::RgsUrl(
            UrlError::Text(TextError::Empty)
        )))
    );
}

#[test]
fn padding_must_be_erased() {
    let good = encode(&config(Network::Mutinynet, FIELDS));
    for at in [end(), PARTITION_SIZE - 1] {
        let mut bytes = good.clone();
        bytes[at] = 0xFE;
        assert_eq!(decode(&bytes), Err(DecodeError::TrailingGarbage { at }));
    }
}

#[test]
fn every_flipped_bit_is_refused() {
    let good = encode(&config(Network::Mutinynet, FIELDS));
    for at in 0..end() {
        for bit in 0..8 {
            let mut bytes = good.clone();
            bytes[at] ^= 1 << bit;
            let error = decode(&bytes).expect_err("a flipped bit");
            let checksummed = (9..12).contains(&at) || (16..end()).contains(&at);
            if checksummed {
                assert!(
                    matches!(error, DecodeError::ChecksumMismatch { .. }),
                    "{at}.{bit}: {error:?}"
                );
            }
        }
    }
}

fn network() -> impl Strategy<Value = Network> {
    prop::sample::select(vec![Network::Mutinynet, Network::Regtest])
}

proptest! {
    #[test]
    fn round_trips(
        network in network(),
        hosts in prop::array::uniform3("[a-z0-9.-]{1,60}"),
        path in "(/[!-~&&[^?#@/]]{1,20}){0,3}",
        node_id in "0[23][0-9a-fA-F]{64}",
        address in "[a-z0-9_-]{1,60}:[1-9][0-9]{0,3}",
    ) {
        let [vss, esplora, rgs] = hosts.map(|host| format!("https://{host}{path}"));
        let config = config(network, [&vss, &esplora, &rgs, &node_id, &address]);
        prop_assert_eq!(decode(&encode(&config)), Ok(config));
    }

    #[test]
    fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let _ = decode(&bytes);
    }

    #[test]
    fn arbitrary_payloads_never_panic(payload in prop::collection::vec(any::<u8>(), 0..256)) {
        let _ = decode(&image(1, [0, 0], &payload));
    }
}

const SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn key_pair(seed: u8) -> (Ed25519KeyPair, [u8; 44]) {
    let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("a 32-byte Ed25519 seed");
    let mut der = [0_u8; 44];
    der[..12].copy_from_slice(&SPKI_PREFIX);
    der[12..].copy_from_slice(pair.public_key().as_ref());
    (pair, der)
}

fn sign_with(pair: &Ed25519KeyPair, cfg: &Config) -> Vec<u8> {
    encode_signed(cfg, |message| {
        let sig = pair.sign(message);
        sig.as_ref()
            .try_into()
            .expect("a 64-byte Ed25519 signature")
    })
}

#[test]
fn signed_v2_round_trips_and_refuses_v1_wrong_key_and_tampering() {
    let (pair1, key1) = key_pair(1);
    let (pair2, key2) = key_pair(2);
    let (pair3, key3) = key_pair(3);
    let (other_pair, _) = key_pair(9);
    let trusted = ConfigKeySet::from_ders(&[&key1, &key2, &key3]).expect("three distinct keys");

    let cfg = config(Network::Mutinynet, FIELDS);
    // Unsigned v1 image is refused as Unauthenticated on fused hardware.
    let unsigned = encode(&cfg);
    assert_eq!(
        decode_authenticated(&unsigned, &trusted),
        Err(DecodeError::Unauthenticated)
    );

    // Every key in a 3-key set authenticates its own signed image.
    for pair in [&pair1, &pair2, &pair3] {
        let signed = sign_with(pair, &cfg);
        assert_eq!(signed.len(), PARTITION_SIZE);
        assert_eq!(signed[8], 2);
        assert_eq!(decode_authenticated(&signed, &trusted), Ok(cfg.clone()));
    }

    // Wrong signing key fails signature verification.
    let wrong = sign_with(&other_pair, &cfg);
    assert_eq!(
        decode_authenticated(&wrong, &trusted),
        Err(DecodeError::InvalidSignature)
    );

    // Payload exceeding MAX_PAYLOAD_SIGNED is refused.
    let mut huge = sign_with(&pair1, &cfg);
    let too_big = u32::try_from(MAX_PAYLOAD_SIGNED + 1).expect("small");
    huge[12..16].copy_from_slice(&too_big.to_le_bytes());
    assert_eq!(
        decode_authenticated(&huge, &trusted),
        Err(DecodeError::PayloadTooLarge { len: too_big })
    );

    // Truncated signature is refused.
    let mut short = sign_with(&pair1, &cfg);
    let cut = end() + SIGNATURE_LEN - 1;
    short.truncate(cut);
    assert_eq!(
        decode_authenticated(&short, &trusted),
        Err(DecodeError::Truncated { len: cut })
    );

    // Trailing non-erased byte after the signature is refused.
    let mut dirty = sign_with(&pair1, &cfg);
    dirty[end() + SIGNATURE_LEN] = 0xFE;
    assert_eq!(
        decode_authenticated(&dirty, &trusted),
        Err(DecodeError::TrailingGarbage {
            at: end() + SIGNATURE_LEN
        })
    );

    // Flipping a bit in the payload and recomputing CRC still fails Ed25519 verification.
    let mut forged = sign_with(&pair1, &cfg);
    forged[HEADER_LEN + 2] ^= 1;
    let payload_end = end();
    let sig_end = payload_end + SIGNATURE_LEN;
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&forged[..16]);
    hasher.update(&forged[HEADER_LEN..sig_end]);
    forged[16..20].copy_from_slice(&hasher.finalize().to_le_bytes());
    assert_eq!(
        decode_authenticated(&forged, &trusted),
        Err(DecodeError::InvalidSignature)
    );
}

#[test]
fn signed_v2_every_flipped_bit_is_refused() {
    let (pair, key) = key_pair(7);
    let keys = ConfigKeySet::from_ders(&[&key]).expect("one key");
    let good = sign_with(&pair, &config(Network::Mutinynet, FIELDS));
    let signed_end = end() + SIGNATURE_LEN;
    for at in 0..signed_end {
        for bit in 0..8 {
            let mut bytes = good.clone();
            bytes[at] ^= 1 << bit;
            let error = decode_authenticated(&bytes, &keys).expect_err("a flipped bit");
            let checksummed = (9..12).contains(&at) || (16..signed_end).contains(&at);
            if checksummed {
                assert!(
                    matches!(error, DecodeError::ChecksumMismatch { .. }),
                    "{at}.{bit}: {error:?}"
                );
            }
        }
    }
}
