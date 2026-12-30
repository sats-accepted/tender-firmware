//! Spec 02, Credentials and Boundaries & constraints: a network's name and password, the value NVS
//! keeps them in and what Join, a request for setup and a join change in it, and a scan's bound,
//! over arbitrary inputs.

use core::error::Error;
use core::iter::successors;

use proptest::prelude::*;
use tender_fw_wifi::{
    AccessPoint, Auth, Credentials, KEY_LEN, PASSPHRASE_MAX, PASSPHRASE_MIN, Password,
    PasswordError, Proof, SCAN_MAX, SSID_MAX, STORED_MAX, Scan, Setup, Ssid, SsidError, Stored,
    TooMany, Unreadable, parse_wifi_qr,
};

/// Lengths at and one byte outside each bound: SSID, passphrase and hex key.
const EDGES: [usize; 9] = [
    0,
    1,
    PASSPHRASE_MIN - 1,
    PASSPHRASE_MIN,
    SSID_MAX,
    SSID_MAX + 1,
    PASSPHRASE_MAX,
    KEY_LEN,
    KEY_LEN + 1,
];

/// Text of any characters, NUL, 0x1f and 0x7f among them, up to a few bytes past every bound.
fn text() -> impl Strategy<Value = String> {
    let unprintable = prop::sample::select(vec!['\x1f', '\x7f']);
    prop_oneof![
        prop::collection::vec(any::<char>(), 0..48).prop_map(String::from_iter),
        "[ -~]{0,70}",
        "[0-9A-Fa-g]{64}",
        "[a-z]{0,40}\0[a-z]{0,40}",
        ("[ -~]{0,35}", unprintable, "[ -~]{0,35}")
            .prop_map(|(before, byte, after)| format!("{before}{byte}{after}")),
        prop::sample::select(&EDGES[..])
            .prop_flat_map(|len| prop::collection::vec(prop::char::range(' ', '~'), len))
            .prop_map(String::from_iter),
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

/// A value as a WIFI: QR payload carries it.
fn escaped(value: &str) -> String {
    value
        .chars()
        .flat_map(|c| {
            matches!(c, '"' | ',' | ':' | ';' | '\\')
                .then_some('\\')
                .into_iter()
                .chain([c])
        })
        .collect()
}

fn stored() -> impl Strategy<Value = Stored> {
    stored_of((ssid(), password()).prop_map(|(ssid, password)| Credentials { ssid, password }))
}

/// Credentials from two fixed SSIDs and two fixed passwords two times in three, so that a Join
/// and a stored value share an SSID, a password or both.
fn near() -> impl Strategy<Value = Credentials> {
    let fixed = (
        prop_oneof![Just("Larkspur"), Just("Foxglove")],
        prop_oneof![Just("correct horse"), Just("battery staple")],
    )
        .prop_map(|(ssid, password)| {
            ssid.parse()
                .ok()
                .zip(password.parse().ok())
                .map(|(ssid, password)| Credentials { ssid, password })
        });
    prop_oneof![
        2 => fixed,
        1 => (ssid(), password()).prop_map(|(ssid, password)| Some(Credentials { ssid, password })),
    ]
    .prop_filter_map("fixed credentials within the bounds", |credentials| {
        credentials
    })
}

/// What a boot and its screens do to the stored value.
#[derive(Clone, Debug)]
enum Change {
    Asked,
    Joined(Credentials),
    Proven,
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        Just(Change::Asked),
        near().prop_map(Change::Joined),
        Just(Change::Proven),
    ]
}

/// The value after `change`, applied to any value, a request for setup over none writing none.
fn changed(stored: Option<Stored>, change: &Change) -> Option<Stored> {
    match change {
        Change::Asked => stored.map(|stored| stored.asked()),
        Change::Joined(credentials) => Some(Stored::joined(stored.as_ref(), credentials.clone())),
        Change::Proven => stored.map(|stored| stored.proven().unwrap_or(stored)),
    }
}

fn stored_of(credentials: impl Strategy<Value = Credentials>) -> impl Strategy<Value = Stored> {
    (credentials, any::<bool>(), any::<bool>()).prop_map(|(credentials, proven, asked)| Stored {
        credentials,
        proof: if proven {
            Proof::Proven
        } else {
            Proof::Unproven
        },
        setup: if asked { Setup::Asked } else { Setup::Unasked },
    })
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
    fn a_scan_keeps_the_strongest_20_strongest_first_ties_as_found(
        points in prop_oneof![
            prop::collection::vec(access_point(), 0..64),
            prop::collection::vec(access_point(), 1..8)
                .prop_flat_map(|few| prop::collection::vec(prop::sample::select(few), 0..64)),
        ],
    ) {
        let kept = Vec::from(Scan::kept(points.clone()));
        let mut strongest = points.iter().enumerate().collect::<Vec<_>>();
        strongest.sort_unstable_by_key(|&(at, point)| (core::cmp::Reverse(point.rssi), at));
        let strongest = strongest.into_iter().take(SCAN_MAX).map(|(_, point)| point.clone());
        prop_assert_eq!(kept, strongest.collect::<Vec<_>>());
    }

    #[test]
    fn a_scan_of_more_than_20_is_refused_with_their_count(
        points in prop::collection::vec(access_point(), 0..64),
    ) {
        let found = points.len();
        let expected = if found > SCAN_MAX { Err(TooMany { found }) } else { Ok(points.clone()) };
        prop_assert_eq!(Scan::try_from(points).map(Vec::from), expected);
    }

    /// Spec 02: Join stores the credentials "with no setup asked for", unproven "unless they are
    /// the stored proven ones unchanged, which stay proven".
    #[test]
    fn join_stores_the_credentials_proven_only_if_they_are_the_stored_proven_ones_unchanged(
        previous in prop::option::of(stored_of(near())),
        credentials in near(),
    ) {
        let joined = Stored::joined(previous.as_ref(), credentials.clone());
        let kept = previous
            .is_some_and(|previous| previous.proof == Proof::Proven && previous.credentials == credentials);
        prop_assert_eq!(&joined.credentials, &credentials);
        prop_assert_eq!(joined.setup, Setup::Unasked);
        prop_assert_eq!(joined.proof == Proof::Proven, kept);
    }

    #[test]
    fn a_request_for_setup_changes_only_whether_setup_is_asked_for(stored in stored()) {
        let asked = stored.asked();
        prop_assert_eq!(asked.setup, Setup::Asked);
        prop_assert_eq!(&asked.credentials, &stored.credentials);
        prop_assert_eq!(asked.proof, stored.proof);
        prop_assert_eq!(asked.asked(), asked);
    }

    #[test]
    fn a_boot_marks_only_unproven_credentials_proven_and_changes_nothing_else(stored in stored()) {
        match stored.proven() {
            None => prop_assert_eq!(stored.proof, Proof::Proven),
            Some(proven) => {
                prop_assert_eq!(stored.proof, Proof::Unproven);
                prop_assert_eq!(proven.proof, Proof::Proven);
                prop_assert_eq!(&proven.credentials, &stored.credentials);
                prop_assert_eq!(proven.setup, stored.setup);
                prop_assert_eq!(proven.proven(), None);
            }
        }
    }

    /// Spec 02: over any run of Joins, requests for setup and boots that join, credentials lose
    /// their proof only to a Join of other credentials.
    #[test]
    fn credentials_lose_their_proof_only_to_a_join_of_other_credentials(
        stored in prop::option::of(stored_of(near())),
        changes in prop::collection::vec(change(), 1..16),
    ) {
        changes.iter().try_fold(stored, |stored, change| {
            let next = changed(stored.clone(), change);
            match (change, &stored, &next) {
                (Change::Joined(credentials), Some(before), Some(after)) => {
                    let same = before.credentials == *credentials;
                    prop_assert_eq!(after.proof == Proof::Proven, same && before.proof == Proof::Proven);
                }
                (Change::Joined(_), None, Some(after)) => prop_assert_eq!(after.proof, Proof::Unproven),
                (Change::Asked | Change::Proven, Some(before), Some(after)) => {
                    prop_assert_eq!(&after.credentials, &before.credentials);
                    prop_assert!(before.proof == Proof::Unproven || after.proof == Proof::Proven);
                }
                (Change::Asked | Change::Proven, None, None) => {}
                (change, before, after) => {
                    prop_assert!(false, "{change:?} took {before:?} to {after:?}");
                }
            }
            Ok(next)
        })?;
    }

    #[test]
    fn a_wifi_qr_payload_reads_back_the_credentials_it_carries(
        ssid in ssid(),
        password in password(),
        auth in prop::sample::select(vec!["WPA", "WPA2", "WPA/WPA2", "SAE", "wpa", "sae"]),
    ) {
        let payload = format!(
            "WIFI:T:{auth};S:{};P:{};;",
            escaped(ssid.as_str()),
            escaped(password.reveal()),
        );
        prop_assert_eq!(parse_wifi_qr(&payload), Ok(Credentials { ssid, password }));
    }

    #[test]
    fn any_wifi_qr_payload_is_parsed_without_an_error_naming_its_password(
        before in "(WIFI:)?([TSPH]:(WPA|WEP|nopass)?;|\\PC|[;:\\\\]){0,12}",
        secret in "Zq9~[A-Za-z0-9]{4,70}",
        after in "([TSPH]:(WPA|WEP|nopass)?;|\\PC|[;:\\\\]){0,12}",
    ) {
        for payload in [
            format!("{before}{secret}{after}"),
            format!("WIFI:{before};P:{secret};{after}"),
            format!("WIFI:T:WPA;S:home;P:{secret}{after}"),
        ] {
            if let Err(error) = parse_wifi_qr(&payload) {
                let text = format!("{} {error:?}", chain(&error));
                prop_assert!(!text.contains(&secret), "{text}");
            }
        }
    }

    #[test]
    fn any_text_is_parsed_as_a_wifi_qr_payload_without_a_panic(
        payload in prop_oneof![any::<String>(), any::<String>().prop_map(|rest| format!("WIFI:{rest}"))],
    ) {
        let _parsed = parse_wifi_qr(&payload);
    }
}
