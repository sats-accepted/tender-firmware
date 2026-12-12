//! Spec 02, Credentials and Constraints: a network's name and password, the value NVS keeps them
//! in, and a scan's bound, over arbitrary inputs.

use core::error::Error;
use core::iter::successors;

use emlit_wifi::{
    AccessPoint, Auth, Credentials, KEY_LEN, PASSPHRASE_MAX, PASSPHRASE_MIN, Password,
    PasswordError, Proof, SCAN_MAX, SSID_MAX, STORED_MAX, Scan, Setup, Ssid, SsidError, Stored,
    TooMany, Unreadable,
};
use proptest::prelude::*;

/// Text of any characters, NUL among them, up to a few bytes past every bound.
fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::collection::vec(any::<char>(), 0..48).prop_map(String::from_iter),
        "[ -~]{0,70}",
        "[0-9A-Fa-g]{64}",
        "[a-z]{0,40}\0[a-z]{0,40}",
    ]
}

fn ssid() -> impl Strategy<Value = Ssid> {
    prop_oneof!["[ -~]{1,32}", "\\PC{1,8}"]
        .prop_filter_map("an SSID of at most 32 bytes", |text| text.parse().ok())
}

fn password() -> impl Strategy<Value = Password> {
    prop_oneof!["[ -~]{8,63}", "[0-9A-Fa-f]{64}"]
        .prop_filter_map("a password within the bounds", |text| text.parse().ok())
}

fn stored() -> impl Strategy<Value = Stored> {
    (ssid(), password(), any::<bool>(), any::<bool>()).prop_map(
        |(ssid, password, proven, asked)| Stored {
            credentials: Credentials { ssid, password },
            proof: if proven {
                Proof::Proven
            } else {
                Proof::Unproven
            },
            setup: if asked { Setup::Asked } else { Setup::Unasked },
        },
    )
}

/// A stored value's bytes with one byte changed, cut short, or run long.
fn corrupted(value: Vec<u8>) -> impl Strategy<Value = Vec<u8>> {
    let len = value.len();
    prop_oneof![
        (0..len, any::<u8>()).prop_map({
            let value = value.clone();
            move |(at, byte)| {
                let changed = |(index, &old)| if index == at { byte } else { old };
                value.iter().enumerate().map(changed).collect()
            }
        }),
        (0..len).prop_map({
            let value = value.clone();
            move |cut| value.iter().take(cut).copied().collect()
        }),
        prop::collection::vec(any::<u8>(), 1..=STORED_MAX).prop_map(move |more| [
            value.as_slice(),
            &more
        ]
        .concat()),
    ]
}

fn access_point() -> impl Strategy<Value = AccessPoint> {
    let auth = prop::sample::select(vec![
        Auth::Open,
        Auth::Unknown,
        Auth::Wapi,
        Auth::Wep,
        Auth::Wpa,
        Auth::Wpa2,
        Auth::Wpa2Enterprise,
        Auth::Wpa2Wpa3,
        Auth::Wpa3,
        Auth::WpaWpa2,
    ]);
    (auth, any::<i8>(), ssid()).prop_map(|(auth, rssi, ssid)| AccessPoint { auth, rssi, ssid })
}

fn chain(error: &(dyn Error + 'static)) -> String {
    successors(Some(error), |&error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

proptest! {
    #[test]
    fn an_ssid_is_1_to_32_bytes_without_nul(text in text()) {
        let expected = match text.len() {
            0 => Err(SsidError::Empty),
            len if len > SSID_MAX => Err(SsidError::Long { len }),
            _ if text.contains('\0') => Err(SsidError::Nul),
            _ => Ok(text.as_str()),
        };
        let parsed = text.parse::<Ssid>();
        prop_assert_eq!(parsed.as_ref().map(Ssid::as_str), expected.as_ref().copied());
    }

    #[test]
    fn a_password_is_8_to_63_printable_characters_or_64_hex_digits(text in text()) {
        let printable = text.bytes().all(|byte| (b' '..=b'~').contains(&byte));
        let expected = match text.len() {
            _ if !printable => Err(PasswordError::Unprintable),
            len if len < PASSPHRASE_MIN => Err(PasswordError::Short { len }),
            len if len <= PASSPHRASE_MAX => Ok(()),
            KEY_LEN if text.bytes().all(|byte| byte.is_ascii_hexdigit()) => Ok(()),
            KEY_LEN => Err(PasswordError::NotHex),
            len => Err(PasswordError::Long { len }),
        };
        let parsed = text.parse::<Password>().map(|password| password.reveal() == text);
        prop_assert_eq!(parsed, Password::check(&text).map(|()| true));
        prop_assert_eq!(Password::check(&text), expected);
    }

    #[test]
    fn password_debug_shows_nothing_of_it(password in password()) {
        prop_assert_eq!(format!("{password:?}"), "Password(..)");
    }

    #[test]
    fn stored_credentials_read_back_as_written_within_stored_max(stored in stored()) {
        let bytes = Vec::from(&stored);
        prop_assert!(bytes.len() <= STORED_MAX);
        prop_assert_eq!(Stored::try_from(bytes.as_slice()), Ok(stored));
    }

    #[test]
    fn a_stored_value_reads_only_as_the_credentials_that_write_it(
        bytes in prop_oneof![
            prop::collection::vec(any::<u8>(), 0..=2 * STORED_MAX),
            stored().prop_flat_map(|stored| corrupted(Vec::from(&stored))),
        ],
    ) {
        match Stored::try_from(bytes.as_slice()) {
            Ok(stored) => prop_assert_eq!(Vec::from(&stored), bytes),
            Err(Unreadable::Long { len }) => prop_assert!(len == bytes.len() && len > STORED_MAX),
            Err(_) => prop_assert!(bytes.len() <= STORED_MAX),
        }
    }

    #[test]
    fn an_unreadable_value_names_neither_its_ssid_nor_its_password(
        (ssid, password, bytes) in (stored().prop_filter("long enough to find", |stored| {
            stored.credentials.ssid.as_str().len() >= PASSPHRASE_MIN
        }))
        .prop_flat_map(|stored| {
            let ssid = stored.credentials.ssid.as_str().to_owned();
            let password = stored.credentials.password.reveal().to_owned();
            (Just(ssid), Just(password), corrupted(Vec::from(&stored)))
        }),
    ) {
        if let Err(error) = Stored::try_from(bytes.as_slice()) {
            let text = chain(&error);
            prop_assert!(!text.contains(&ssid) && !text.contains(&password), "{text}");
        }
    }

    #[test]
    fn a_scan_keeps_the_strongest_20_strongest_first(
        points in prop::collection::vec(access_point(), 0..64),
    ) {
        let kept = Vec::from(Scan::kept(points.clone()));
        prop_assert_eq!(kept.len(), points.len().min(SCAN_MAX));
        prop_assert!(kept.windows(2).all(|pair| pair[0].rssi >= pair[1].rssi));
        let weakest = kept.last().map_or(i8::MAX, |point| point.rssi);
        let mut stronger = points.iter().filter(|point| point.rssi > weakest);
        prop_assert!(stronger.all(|point| kept.contains(point)));
        prop_assert!(kept.iter().all(|point| points.contains(point)));
    }

    #[test]
    fn a_scan_of_more_than_20_is_refused_with_their_count(
        points in prop::collection::vec(access_point(), 0..64),
    ) {
        let found = points.len();
        let expected = if found > SCAN_MAX { Err(TooMany { found }) } else { Ok(points.clone()) };
        prop_assert_eq!(Scan::try_from(points).map(Vec::from), expected);
    }
}
