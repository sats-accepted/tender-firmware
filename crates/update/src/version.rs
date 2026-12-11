//! Spec 04, Versions: an image's version, and the highest that has run on the board.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;

/// The longest a version's text can be: three numbers of [`DIGITS`] and two dots.
pub const TEXT_MAX: usize = 3 * DIGITS + 2;
const DIGITS: usize = 5;

/// Ordered by the first number that differs.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "{text:?} is not a version: three numbers of one to {DIGITS} digits, joined by dots, as in 1.20.3"
)]
pub struct ParseVersionError {
    text: String,
}

impl Version {
    #[must_use]
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major: major as u32,
            minor: minor as u32,
            patch: patch as u32,
        }
    }
}

impl FromStr for Version {
    type Err = ParseVersionError;

    fn from_str(text: &str) -> Result<Self, ParseVersionError> {
        let numbers: Option<Vec<u32>> = text.splitn(4, '.').map(number).collect();
        match numbers.as_deref() {
            Some(&[major, minor, patch]) => Ok(Self {
                major,
                minor,
                patch,
            }),
            _ => Err(ParseVersionError {
                text: text.to_owned(),
            }),
        }
    }
}

fn number(text: &str) -> Option<u32> {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    (digits && text.len() <= DIGITS)
        .then(|| text.parse().ok())
        .flatten()
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            major,
            minor,
            patch,
        } = self;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// Where a node's version stands against the highest that has run on the board.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Floor {
    Below {
        floor: Version,
    },
    Met,
    /// The floor must rise to the node's version before the node writes any state.
    Rises,
}

impl Floor {
    /// `stored` is None on a board no version has run on.
    #[must_use]
    pub fn of(running: Version, stored: Option<Version>) -> Self {
        match stored.map(|floor| (running.cmp(&floor), floor)) {
            None | Some((Ordering::Greater, _)) => Self::Rises,
            Some((Ordering::Equal, _)) => Self::Met,
            Some((Ordering::Less, floor)) => Self::Below { floor },
        }
    }
}

/// Why an update is not installed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Refused {
    #[error("the update is version {offered}, and {floor} has run on this board")]
    BelowFloor { floor: Version, offered: Version },
    #[error("the update is version {offered}, and {installed} is installed already")]
    NotNewer {
        installed: Version,
        offered: Version,
    },
}

/// Whether the updater installs `offered`, over the node of version `installed` if the slot holds
/// one that verifies.
pub fn may_install(
    offered: Version,
    floor: Option<Version>,
    installed: Option<Version>,
) -> Result<(), Refused> {
    if let Some(floor) = floor.filter(|&floor| offered < floor) {
        return Err(Refused::BelowFloor { floor, offered });
    }
    match installed.filter(|&installed| offered <= installed) {
        None => Ok(()),
        Some(installed) => Err(Refused::NotNewer { installed, offered }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_reads_back_as_written() {
        let written = [
            ("0.0.0", Version::new(0, 0, 0)),
            ("1.20.3", Version::new(1, 20, 3)),
            ("65535.0.65535", Version::new(65_535, 0, 65_535)),
        ];
        assert!(
            written
                .into_iter()
                .all(|(text, version)| text.parse() == Ok(version) && version.to_string() == text)
        );
    }

    #[test]
    fn the_workspace_s_version_parses() {
        assert!(env!("CARGO_PKG_VERSION").parse::<Version>().is_ok());
    }

    #[test]
    fn the_longest_version_is_text_max_long() {
        assert_eq!("99999.99999.99999".len(), TEXT_MAX);
    }

    #[test]
    fn anything_but_three_numbers_of_one_to_five_digits_is_refused() {
        let refused = [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.",
            ".2.3",
            "1..3",
            "1.2.3-rc1",
            "v1.2.3",
            "1.2.3 ",
            "+1.2.3",
            "-1.2.3",
            "1.2.100000",
            "1.2.٣",
        ];
        assert!(refused.iter().all(|text| {
            text.parse::<Version>()
                == Err(ParseVersionError {
                    text: (*text).to_owned(),
                })
        }));
    }

    #[test]
    fn versions_order_by_the_first_number_that_differs() {
        let rising = [
            Version::new(0, 0, 0),
            Version::new(0, 0, 1),
            Version::new(0, 0, 10),
            Version::new(0, 2, 0),
            Version::new(0, 10, 0),
            Version::new(1, 0, 0),
        ];
        assert!(rising.is_sorted_by(|lower, higher| lower < higher));
    }

    #[test]
    fn a_board_no_version_has_run_on_takes_any() {
        assert_eq!(Floor::of(Version::new(0, 0, 0), None), Floor::Rises);
    }

    #[test]
    fn the_floor_rises_to_a_higher_version_and_stops_a_lower_one() {
        let floor = Version::new(1, 2, 3);
        assert_eq!(
            [4, 3, 2].map(|patch| Floor::of(Version::new(1, 2, patch), Some(floor))),
            [Floor::Rises, Floor::Met, Floor::Below { floor }]
        );
    }

    #[test]
    fn a_newer_update_installs() {
        let (old, new) = (Version::new(1, 2, 3), Version::new(1, 2, 4));
        assert_eq!(may_install(new, Some(old), Some(old)), Ok(()));
    }

    #[test]
    fn any_update_at_the_floor_installs_over_no_node() {
        let offered = Version::new(1, 2, 3);
        assert_eq!(may_install(offered, Some(offered), None), Ok(()));
        assert_eq!(may_install(offered, None, None), Ok(()));
    }

    #[test]
    fn an_update_below_the_floor_is_refused() {
        let (offered, floor) = (Version::new(1, 2, 3), Version::new(1, 2, 4));
        for installed in [None, Some(Version::new(0, 0, 1))] {
            assert_eq!(
                may_install(offered, Some(floor), installed),
                Err(Refused::BelowFloor { floor, offered })
            );
        }
    }

    #[test]
    fn the_installed_version_and_older_ones_are_refused() {
        let installed = Version::new(1, 2, 3);
        for offered in [installed, Version::new(1, 2, 2)] {
            assert_eq!(
                may_install(offered, None, Some(installed)),
                Err(Refused::NotNewer { installed, offered })
            );
        }
    }
}
