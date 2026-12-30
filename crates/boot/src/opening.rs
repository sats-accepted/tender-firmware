//! Spec 03, Where setup sits in the boot: what a boot does with the seed, the deferred backup's
//! marker and the owner PIN it finds.

use tender_fw_seed::{Backup, Entropy, Stored};
use tender_fw_ui::PinStatus;

/// What NVS holds under `seed_bak`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Marker {
    Absent,
    /// A shop till put its backup off.
    Pending,
    /// Something other than the value written, or a failed read.
    Unreadable,
}

/// Where a boot goes with what it found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Opening {
    /// Build the node on this seed, erasing the marker first where `stale_marker`.
    Node {
        entropy: Entropy,
        stale_marker: bool,
    },
    Setup(Setup),
    /// A backup is owed, and the PIN that guards its words cannot be read: halt.
    Withheld,
}

/// What seed setup opens on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Setup {
    /// The words of a seed whose backup is owed.
    Backup(Entropy),
    /// The owner PIN, then the words.
    Locked(Entropy),
    /// No seed: the welcome screen or the steps after it.
    Onboard,
}

#[must_use]
pub fn opening(seed: Option<Stored>, marker: Marker, pin: PinStatus) -> Opening {
    let Some(Stored { backup, entropy }) = seed else {
        return Opening::Setup(Setup::Onboard);
    };
    match (backup, marker) {
        (Backup::Acknowledged, marker) => Opening::Node {
            entropy,
            stale_marker: marker != Marker::Absent,
        },
        (Backup::Shown, Marker::Pending) => Opening::Node {
            entropy,
            stale_marker: false,
        },
        (Backup::Shown, Marker::Absent | Marker::Unreadable) => match pin {
            PinStatus::Damaged | PinStatus::Unknown => Opening::Withheld,
            PinStatus::Set { .. } => Opening::Setup(Setup::Locked(entropy)),
            PinStatus::Unset => Opening::Setup(Setup::Backup(entropy)),
        },
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::*;

    /// Entropy of BIP 39's published English test vectors, never a real seed (spec 03, Secrets).
    const ZEROS: Entropy = Entropy::Twelve([0; 16]);
    const MARKERS: [Marker; 3] = [Marker::Absent, Marker::Pending, Marker::Unreadable];
    const PINS: [PinStatus; 4] = [
        PinStatus::Damaged,
        PinStatus::Set {
            locked_for: Duration::ZERO,
        },
        PinStatus::Unknown,
        PinStatus::Unset,
    ];

    const fn stored(backup: Backup) -> Stored {
        Stored {
            backup,
            entropy: ZEROS,
        }
    }

    fn node(stale_marker: bool) -> Opening {
        Opening::Node {
            entropy: ZEROS,
            stale_marker,
        }
    }

    #[test]
    fn no_seed_onboards_whatever_the_marker_and_pin() {
        for marker in MARKERS {
            for pin in PINS {
                assert_eq!(
                    opening(None, marker, pin),
                    Opening::Setup(Setup::Onboard),
                    "{marker:?} {pin:?}"
                );
            }
        }
    }

    #[test]
    fn an_acknowledged_seed_starts_the_node_and_drops_any_marker() {
        let cases = [
            (Marker::Absent, false),
            (Marker::Pending, true),
            (Marker::Unreadable, true),
        ];
        for (marker, stale) in cases {
            for pin in PINS {
                assert_eq!(
                    opening(Some(stored(Backup::Acknowledged)), marker, pin),
                    node(stale),
                    "{marker:?} {pin:?}"
                );
            }
        }
    }

    #[test]
    fn a_deferred_backup_starts_the_node() {
        for pin in PINS {
            assert_eq!(
                opening(Some(stored(Backup::Shown)), Marker::Pending, pin),
                node(false),
                "{pin:?}"
            );
        }
    }

    #[test]
    fn a_shown_seed_with_no_marker_shows_its_words_only_as_the_pin_allows() {
        let [damaged, set, unknown, unset] = PINS;
        for marker in [Marker::Absent, Marker::Unreadable] {
            let found = |pin| opening(Some(stored(Backup::Shown)), marker, pin);
            for pin in [damaged, unknown] {
                assert_eq!(found(pin), Opening::Withheld, "{marker:?}");
            }
            assert_eq!(
                found(set),
                Opening::Setup(Setup::Locked(ZEROS)),
                "{marker:?}"
            );
            assert_eq!(
                found(unset),
                Opening::Setup(Setup::Backup(ZEROS)),
                "{marker:?}"
            );
        }
    }
}
