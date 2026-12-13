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

#[cfg(test)]
mod tests {
    use super::*;

    const fn version(major: u32, minor: u32, patch: u32) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn a_version_reads_back_as_written() {
        let written = [
            ("0.0.0", version(0, 0, 0)),
            ("1.20.3", version(1, 20, 3)),
            ("99999.99999.99999", version(99_999, 99_999, 99_999)),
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
            version(0, 0, 0),
            version(0, 0, 1),
            version(0, 0, 10),
            version(0, 2, 0),
            version(0, 10, 0),
            version(1, 0, 0),
        ];
        assert!(rising.is_sorted_by(|lower, higher| lower < higher));
    }

    #[test]
    fn a_board_no_version_has_run_on_takes_any() {
        assert_eq!(Floor::of(version(0, 0, 0), None), Floor::Rises);
    }

    #[test]
    fn the_floor_rises_to_a_higher_version_and_stops_a_lower_one() {
        let floor = version(1, 2, 3);
        assert_eq!(
            [4, 3, 2].map(|patch| Floor::of(version(1, 2, patch), Some(floor))),
            [Floor::Rises, Floor::Met, Floor::Below { floor }]
        );
    }
}
