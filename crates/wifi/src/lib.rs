//! Spec 02, Credentials: a network's name and password, and the one value NVS keeps them in.

use core::fmt;
use core::str::FromStr;

/// In bytes: ESP-IDF's station SSID field (spec 02, Constraints).
pub const SSID_MAX: usize = 32;
/// In characters, the shortest WPA2 passphrase (spec 02, Evidence).
pub const PASSPHRASE_MIN: usize = 8;
/// In characters, the longest WPA2 passphrase (spec 02, Evidence).
pub const PASSPHRASE_MAX: usize = 63;
/// In hexadecimal digits, a raw WPA2 key (spec 02, Evidence).
pub const KEY_LEN: usize = 64;

pub const VERSION: u8 = 1;
/// In bytes, the longest stored value: version, flags, SSID length, SSID, password.
pub const STORED_MAX: usize = 3 + SSID_MAX + KEY_LEN;

const PROVEN: u8 = 0b01;
const SETUP: u8 = 0b10;

/// 1 to [`SSID_MAX`] bytes of UTF-8 without NUL, which ends the driver's SSID (spec 02, Evidence).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ssid(String);

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum SsidError {
    #[error("the SSID is empty")]
    Empty,
    #[error("the SSID is {len} bytes, more than {SSID_MAX}")]
    Long { len: usize },
    #[error("the SSID is not UTF-8")]
    NotUtf8,
    #[error("the SSID has a NUL byte")]
    Nul,
}

impl Ssid {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Ssid {
    type Err = SsidError;

    fn from_str(ssid: &str) -> Result<Self, Self::Err> {
        match ssid.len() {
            0 => Err(SsidError::Empty),
            len if len > SSID_MAX => Err(SsidError::Long { len }),
            _ if ssid.contains('\0') => Err(SsidError::Nul),
            _ => Ok(Self(ssid.to_owned())),
        }
    }
}

impl TryFrom<&[u8]> for Ssid {
    type Error = SsidError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        str::from_utf8(bytes)
            .map_err(|_| SsidError::NotUtf8)?
            .parse()
    }
}

/// [`PASSPHRASE_MIN`] to [`PASSPHRASE_MAX`] printable ASCII characters, or [`KEY_LEN`]
/// hexadecimal digits. `Debug` hides it, and it has no `Display`.
#[derive(Clone, Eq, PartialEq)]
pub struct Password(String);

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum PasswordError {
    #[error("the password is {len} characters, more than {KEY_LEN}")]
    Long { len: usize },
    #[error("the password is {KEY_LEN} characters, not all hexadecimal digits")]
    NotHex,
    #[error("the password is {len} characters, fewer than {PASSPHRASE_MIN}")]
    Short { len: usize },
    #[error("the password has a character outside printable ASCII")]
    Unprintable,
}

impl Password {
    /// The password itself, which must reach no log, panic message or `Debug` impl (spec 02).
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

impl Password {
    /// Whether `password` is within the bounds, without copying it.
    pub fn check(password: &str) -> Result<(), PasswordError> {
        if !password.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            return Err(PasswordError::Unprintable);
        }
        match password.len() {
            len if len < PASSPHRASE_MIN => Err(PasswordError::Short { len }),
            PASSPHRASE_MIN..=PASSPHRASE_MAX => Ok(()),
            KEY_LEN if password.bytes().all(|byte| byte.is_ascii_hexdigit()) => Ok(()),
            KEY_LEN => Err(PasswordError::NotHex),
            len => Err(PasswordError::Long { len }),
        }
    }
}

impl FromStr for Password {
    type Err = PasswordError;

    fn from_str(password: &str) -> Result<Self, Self::Err> {
        Self::check(password).map(|()| Self(password.to_owned()))
    }
}

impl TryFrom<&[u8]> for Password {
    type Error = PasswordError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        str::from_utf8(bytes)
            .map_err(|_| PasswordError::Unprintable)?
            .parse()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Credentials {
    pub ssid: Ssid,
    pub password: Password,
}

/// Access points a scan keeps: the bound passed to the driver (spec 02, Constraints).
pub const SCAN_MAX: usize = 20;

/// At most [`SCAN_MAX`] access points a scan found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Scan(Vec<AccessPoint>);

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("the scan holds {found} access points, more than {SCAN_MAX}")]
pub struct TooMany {
    pub found: usize,
}

impl TryFrom<Vec<AccessPoint>> for Scan {
    type Error = TooMany;

    fn try_from(points: Vec<AccessPoint>) -> Result<Self, Self::Error> {
        match points.len() {
            found if found > SCAN_MAX => Err(TooMany { found }),
            _ => Ok(Self(points)),
        }
    }
}

impl Scan {
    /// The strongest [`SCAN_MAX`] of `points`, strongest first, equals in the order given.
    #[must_use]
    pub fn kept(mut points: Vec<AccessPoint>) -> Self {
        // Not `sort_by_key`: with std's `optimize_for_size`, as the firmware builds it, that puts a
        // 4 KiB buffer on the caller's stack (`core/src/slice/sort/stable/mod.rs`).
        points.sort_by_cached_key(|point| core::cmp::Reverse(point.rssi));
        points.truncate(SCAN_MAX);
        Self(points)
    }
}

impl From<Scan> for Vec<AccessPoint> {
    fn from(scan: Scan) -> Self {
        scan.0
    }
}

/// An access point a scan found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessPoint {
    pub auth: Auth,
    /// In dBm.
    pub rssi: i8,
    pub ssid: Ssid,
}

/// An access point's security, as a scan reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Auth {
    Open,
    /// The scan named none.
    Unknown,
    Wapi,
    Wep,
    Wpa,
    Wpa2,
    Wpa2Enterprise,
    Wpa2Wpa3,
    Wpa3,
    WpaWpa2,
}

impl Auth {
    /// Whether the station joins it: WPA2-Personal or stronger (spec 02, Credentials).
    pub const fn supported(self) -> bool {
        match self {
            Self::Wpa2 | Self::Wpa2Wpa3 | Self::Wpa3 | Self::WpaWpa2 => true,
            Self::Open
            | Self::Unknown
            | Self::Wapi
            | Self::Wep
            | Self::Wpa
            | Self::Wpa2Enterprise => false,
        }
    }
}

/// Whether the credentials have joined at least once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Proof {
    Proven,
    Unproven,
}

/// Whether a person asked, from the halted screen, for setup at the next boot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Setup {
    Asked,
    Unasked,
}

/// The value NVS keeps under `emlit`/`wifi`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stored {
    pub credentials: Credentials,
    pub proof: Proof,
    pub setup: Setup,
}

impl Stored {
    /// What Join stores over `previous`: no setup asked for, and proven only if `credentials` are
    /// the stored proven ones unchanged.
    #[must_use]
    pub fn joined(previous: Option<&Self>, credentials: Credentials) -> Self {
        let proof = match previous {
            Some(Self {
                credentials: stored,
                proof: Proof::Proven,
                ..
            }) if *stored == credentials => Proof::Proven,
            Some(_) | None => Proof::Unproven,
        };
        Self {
            credentials,
            proof,
            setup: Setup::Unasked,
        }
    }

    /// The value asking for setup at the next boot.
    #[must_use]
    pub fn asked(&self) -> Self {
        Self {
            setup: Setup::Asked,
            ..self.clone()
        }
    }

    /// The value marked proven, if it was not.
    #[must_use]
    pub fn proven(&self) -> Option<Self> {
        (self.proof == Proof::Unproven).then(|| Self {
            proof: Proof::Proven,
            ..self.clone()
        })
    }
}

/// Why a stored value is treated as none. Its text never carries the value's SSID or password.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unreadable {
    #[error("the stored value has unknown flags {found:#04x}")]
    Flags { found: u8 },
    #[error("the stored value is {len} bytes, more than {STORED_MAX}")]
    Long { len: usize },
    #[error("the stored value is {len} bytes, and its SSID claims {ssid}")]
    Overrun { len: usize, ssid: usize },
    #[error("the stored password")]
    Password(#[source] PasswordError),
    #[error("the stored value is {len} bytes, shorter than its header")]
    Short { len: usize },
    #[error("the stored SSID")]
    Ssid(#[source] SsidError),
    #[error("the stored value is format version {found}, not {VERSION}")]
    Version { found: u8 },
}

impl From<&Stored> for Vec<u8> {
    fn from(stored: &Stored) -> Self {
        let ssid = stored.credentials.ssid.as_str().as_bytes();
        let flags = match stored.proof {
            Proof::Proven => PROVEN,
            Proof::Unproven => 0,
        } | match stored.setup {
            Setup::Asked => SETUP,
            Setup::Unasked => 0,
        };
        const { assert!(SSID_MAX <= u8::MAX as usize) };
        let len = u8::try_from(ssid.len()).unwrap_or(u8::MAX);
        [
            &[VERSION, flags, len][..],
            ssid,
            stored.credentials.password.reveal().as_bytes(),
        ]
        .concat()
    }
}

impl TryFrom<&[u8]> for Stored {
    type Error = Unreadable;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        if bytes.len() > STORED_MAX {
            return Err(Unreadable::Long { len: bytes.len() });
        }
        let [version, flags, ssid_len, rest @ ..] = bytes else {
            return Err(Unreadable::Short { len: bytes.len() });
        };
        if *version != VERSION {
            return Err(Unreadable::Version { found: *version });
        }
        if flags & !(PROVEN | SETUP) != 0 {
            return Err(Unreadable::Flags { found: *flags });
        }
        let (ssid, password) =
            rest.split_at_checked(usize::from(*ssid_len))
                .ok_or(Unreadable::Overrun {
                    len: bytes.len(),
                    ssid: usize::from(*ssid_len),
                })?;
        Ok(Self {
            credentials: Credentials {
                ssid: Ssid::try_from(ssid).map_err(Unreadable::Ssid)?,
                password: Password::try_from(password).map_err(Unreadable::Password)?,
            },
            proof: if flags & PROVEN == 0 {
                Proof::Unproven
            } else {
                Proof::Proven
            },
            setup: if flags & SETUP == 0 {
                Setup::Unasked
            } else {
                Setup::Asked
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "correct horse";

    fn stored(flags: u8, ssid: &[u8], password: &[u8]) -> Vec<u8> {
        let len = u8::try_from(ssid.len()).unwrap_or(u8::MAX);
        [&[VERSION, flags, len], ssid, password].concat()
    }

    #[test]
    fn ssid_is_1_to_32_bytes() {
        assert_eq!("".parse::<Ssid>(), Err(SsidError::Empty));
        assert!("a".parse::<Ssid>().is_ok());
        assert!("a".repeat(32).parse::<Ssid>().is_ok());
        assert_eq!(
            "a".repeat(33).parse::<Ssid>(),
            Err(SsidError::Long { len: 33 })
        );
        assert_eq!(
            "é".repeat(17).parse::<Ssid>(),
            Err(SsidError::Long { len: 34 })
        );
    }

    #[test]
    fn ssid_refuses_nul() {
        assert_eq!("home\0x".parse::<Ssid>(), Err(SsidError::Nul));
    }

    #[test]
    fn password_is_8_to_63_printable_or_64_hex() {
        assert_eq!(
            "a".repeat(7).parse::<Password>(),
            Err(PasswordError::Short { len: 7 })
        );
        assert!("a".repeat(8).parse::<Password>().is_ok());
        assert!(" ~".repeat(31).parse::<Password>().is_ok());
        assert!("aF09".repeat(16).parse::<Password>().is_ok());
        assert_eq!(
            "g".repeat(64).parse::<Password>(),
            Err(PasswordError::NotHex)
        );
        assert_eq!(
            "a".repeat(65).parse::<Password>(),
            Err(PasswordError::Long { len: 65 })
        );
    }

    #[test]
    fn password_is_refused_outside_printable_ascii() {
        assert!(
            ["password\t", "pässword", "password\u{7f}"]
                .iter()
                .all(|password| password.parse::<Password>() == Err(PasswordError::Unprintable))
        );
        assert_eq!(
            Password::try_from(&[0xff; 10][..]),
            Err(PasswordError::Unprintable)
        );
    }

    #[test]
    fn password_debug_is_redacted() {
        let value = stored(0, b"home", PASSWORD.as_bytes());
        let credentials = Stored::try_from(value.as_slice()).map(|stored| stored.credentials);
        assert!(credentials.is_ok_and(|credentials| {
            let debug = format!("{credentials:?}");
            debug.contains("home") && !debug.contains(PASSWORD)
        }));
    }

    #[test]
    fn stored_reads_its_flags() {
        let read = |flags| {
            Stored::try_from(stored(flags, b"home", PASSWORD.as_bytes()).as_slice())
                .map(|stored| (stored.proof, stored.setup))
        };
        assert_eq!(read(0b00), Ok((Proof::Unproven, Setup::Unasked)));
        assert_eq!(read(0b01), Ok((Proof::Proven, Setup::Unasked)));
        assert_eq!(read(0b10), Ok((Proof::Unproven, Setup::Asked)));
        assert_eq!(read(0b11), Ok((Proof::Proven, Setup::Asked)));
        assert_eq!(read(0b100), Err(Unreadable::Flags { found: 0b100 }));
    }

    #[test]
    fn stored_reads_its_credentials() {
        let value = stored(0, b"home", PASSWORD.as_bytes());
        let credentials = Stored::try_from(value.as_slice()).map(|stored| stored.credentials);
        assert_eq!(
            credentials
                .as_ref()
                .map(|c| (c.ssid.as_str(), c.password.reveal())),
            Ok(("home", PASSWORD))
        );
    }

    #[test]
    fn a_stored_value_reads_back_as_written() {
        let credentials = "Larkspur".parse().ok().zip(PASSWORD.parse().ok());
        let all = credentials.map(|(ssid, password)| {
            let credentials = Credentials { ssid, password };
            [Proof::Proven, Proof::Unproven].map(|proof| {
                [Setup::Asked, Setup::Unasked].map(|setup| Stored {
                    credentials: credentials.clone(),
                    proof,
                    setup,
                })
            })
        });
        assert!(all.is_some_and(|all| all.iter().flatten().all(|stored| {
            Stored::try_from(Vec::from(stored).as_slice()).as_ref() == Ok(stored)
        })));
        let written = stored(0b01, b"Larkspur", PASSWORD.as_bytes());
        assert_eq!(
            Stored::try_from(written.as_slice()).map(|stored| Vec::from(&stored)),
            Ok(written)
        );
    }

    #[test]
    fn stored_refuses_what_it_cannot_parse() {
        let read = |bytes: &[u8]| Stored::try_from(bytes).err();
        assert_eq!(read(&[]), Some(Unreadable::Short { len: 0 }));
        assert_eq!(read(&[VERSION, 0]), Some(Unreadable::Short { len: 2 }));
        assert_eq!(
            read(&[2, 0, 4, b'h', b'o', b'm', b'e']),
            Some(Unreadable::Version { found: 2 })
        );
        assert_eq!(
            read(&[VERSION, 0, 9, b'h', b'o', b'm', b'e']),
            Some(Unreadable::Overrun { len: 7, ssid: 9 })
        );
        assert_eq!(
            read(&stored(0, b"", PASSWORD.as_bytes())),
            Some(Unreadable::Ssid(SsidError::Empty))
        );
        assert_eq!(
            read(&stored(0, &[0xff], PASSWORD.as_bytes())),
            Some(Unreadable::Ssid(SsidError::NotUtf8))
        );
        assert_eq!(
            read(&stored(0, b"home", b"short")),
            Some(Unreadable::Password(PasswordError::Short { len: 5 }))
        );
    }

    #[test]
    fn unreadable_names_no_contents() {
        let ssid = "zebra";
        let values = [
            stored(0b100, ssid.as_bytes(), PASSWORD.as_bytes()),
            [&[2, 0, 5][..], ssid.as_bytes(), PASSWORD.as_bytes()].concat(),
            stored(0, ssid.as_bytes(), b"s3cr3t"),
            stored(0, ssid.as_bytes(), "s3cr3t\tpassword".as_bytes()),
            stored(0, ssid.as_bytes(), "s3cr3tpw".repeat(8).as_bytes()),
            stored(0, ssid.as_bytes(), &[b's'; KEY_LEN + 1]),
            stored(0, b"zebra\0", PASSWORD.as_bytes()),
            stored(
                0,
                &[0xff, b'z', b'e', b'b', b'r', b'a'],
                PASSWORD.as_bytes(),
            ),
        ];
        let text = |bytes: &[u8]| {
            Stored::try_from(bytes).err().map(|error| {
                core::iter::successors(Some(&error as &dyn std::error::Error), |e| e.source())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(": ")
            })
        };
        assert!(values.iter().all(|value| text(value).is_some_and(|text| {
            !text.contains(ssid) && !text.contains("s3cr3t") && !text.contains(PASSWORD)
        })));
    }

    #[test]
    fn stored_refuses_more_than_stored_max() {
        let value = stored(0, &[b'a'; SSID_MAX], &[b'0'; KEY_LEN + 1]);
        assert_eq!(
            Stored::try_from(value.as_slice()),
            Err(Unreadable::Long {
                len: STORED_MAX + 1
            })
        );
    }

    #[test]
    fn a_scan_holds_at_most_20_access_points() {
        let points = |count| {
            (0..count)
                .filter_map(|at: usize| at.to_string().parse().ok())
                .map(|ssid| AccessPoint {
                    auth: Auth::Wpa2,
                    rssi: -50,
                    ssid,
                })
                .collect::<Vec<_>>()
        };
        assert!(Scan::try_from(points(SCAN_MAX)).is_ok());
        assert_eq!(
            Scan::try_from(points(SCAN_MAX + 1)),
            Err(TooMany {
                found: SCAN_MAX + 1
            })
        );
    }

    #[test]
    fn a_scan_keeps_the_strongest_20() {
        let points = (0..30)
            .filter_map(|at: i8| {
                at.to_string().parse().ok().map(|ssid| AccessPoint {
                    auth: Auth::Wpa2,
                    rssi: -90 + at,
                    ssid,
                })
            })
            .collect();
        let kept = Vec::from(Scan::kept(points));
        assert_eq!(kept.len(), SCAN_MAX);
        assert_eq!(kept.first().map(|point| point.rssi), Some(-61));
        assert_eq!(kept.last().map(|point| point.rssi), Some(-80));
    }

    #[test]
    fn only_wpa2_personal_or_stronger_is_supported() {
        let supported = [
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
        ]
        .map(Auth::supported);
        assert_eq!(
            supported,
            [
                false, false, false, false, false, true, false, true, true, true
            ]
        );
    }

    fn credentials(ssid: &str) -> Option<Credentials> {
        ssid.parse()
            .ok()
            .zip(PASSWORD.parse().ok())
            .map(|(ssid, password)| Credentials { ssid, password })
    }

    fn value(credentials: Credentials, proof: Proof, setup: Setup) -> Stored {
        Stored {
            credentials,
            proof,
            setup,
        }
    }

    #[test]
    fn join_stores_the_credentials_unproven_unless_they_are_the_stored_proven_ones_unchanged() {
        let pair = credentials("Larkspur").zip(credentials("Foxglove"));
        let rekeyed = credentials("Larkspur")
            .zip("battery staple".parse().ok())
            .map(|(home, password)| Credentials { password, ..home });
        let proofs = pair.zip(rekeyed).map(|((home, other), rekeyed)| {
            let proven = value(home.clone(), Proof::Proven, Setup::Asked);
            let unproven = value(home.clone(), Proof::Unproven, Setup::Unasked);
            [
                Stored::joined(None, home.clone()),
                Stored::joined(Some(&proven), home.clone()),
                Stored::joined(Some(&proven), other),
                Stored::joined(Some(&proven), rekeyed),
                Stored::joined(Some(&unproven), home),
            ]
            .map(|joined| joined.proof)
        });
        assert_eq!(
            proofs,
            Some([
                Proof::Unproven,
                Proof::Proven,
                Proof::Unproven,
                Proof::Unproven,
                Proof::Unproven
            ])
        );
    }

    #[test]
    fn join_stores_the_credentials_entered_with_no_setup_asked_for() {
        let joined = credentials("Larkspur").map(|home| {
            let asked = value(home.clone(), Proof::Proven, Setup::Asked);
            (Stored::joined(Some(&asked), home.clone()), home)
        });
        assert!(joined.is_some_and(|(joined, home)| {
            joined == value(home, Proof::Proven, Setup::Unasked)
        }));
    }

    #[test]
    fn a_request_for_setup_marks_the_value_as_asking_and_changes_nothing_else() {
        let marked = credentials("Larkspur").map(|home| {
            let stored = value(home.clone(), Proof::Proven, Setup::Unasked);
            (stored.asked(), value(home, Proof::Proven, Setup::Asked))
        });
        assert!(marked.is_some_and(|(asked, expected)| asked == expected));
    }

    #[test]
    fn a_boot_marks_unproven_credentials_proven_and_leaves_proven_ones() {
        let marked = credentials("Larkspur").map(|home| {
            let unproven = value(home.clone(), Proof::Unproven, Setup::Asked);
            let proven = value(home, Proof::Proven, Setup::Asked);
            (unproven.proven(), proven.proven(), proven)
        });
        assert!(
            marked.is_some_and(|(marked, again, proven)| {
                marked == Some(proven) && again.is_none()
            })
        );
    }

    #[test]
    fn stored_max_holds_the_longest_value() {
        let value = stored(0, &[b'a'; SSID_MAX], &[b'0'; KEY_LEN]);
        assert_eq!(value.len(), STORED_MAX);
        assert!(Stored::try_from(value.as_slice()).is_ok());
    }
}
