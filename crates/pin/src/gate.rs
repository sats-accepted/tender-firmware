//! Spec 07, What is gated: what a set, unset or damaged PIN lets through, and the order in which
//! the shell writes, verifies and unlocks.

use std::time::Duration;

use crate::{Backoff, StoredPin};

/// One stretch of the screen being in use; the UI starts a new one whenever it locks.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct PinEpoch(pub u64);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PinStatus {
    Damaged,
    Set {
        locked_for: Duration,
    },
    /// Not heard from the gate yet, which the gate itself never answers.
    #[default]
    Unknown,
    Unset,
}

/// What a request wants to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateCheck {
    /// A way past a halt on the store, which changes what the next boot does with it (spec 00).
    HaltedRecovery,
    /// An update from the halted screen, which its signature guards instead (spec 04).
    HaltedUpdate,
    HaltedWifi,
    /// What only a set PIN opens, such as the seed's words: unlike the others, refused with none.
    RequirePin,
    /// Anything gated on a running node, its update included, unlike [`Self::HaltedUpdate`].
    RunningAction,
    SetPin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum GateRefusal {
    #[error("PIN storage unreadable")]
    Damaged,
    #[error("locked")]
    Locked,
    #[error("no PIN is set")]
    Unset,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VerifyStep {
    Damaged,
    Locked {
        attempts: u8,
        retry_after: Duration,
    },
    /// No PIN is set.
    Verified,
    /// Write `next_stored`, and the marker if `write_marker`, before comparing anything.
    WriteAttempt {
        next_stored: StoredPin,
        write_marker: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FinishStep {
    /// Write `zeroed_stored`, then call [`PinGate::complete_unlock`].
    ResetAttempts {
        zeroed_stored: StoredPin,
    },
    Wrong {
        attempts: u8,
        retry_after: Duration,
    },
}

#[derive(Clone, Debug)]
struct Enrolled {
    backoff: Backoff,
    needs_marker: bool,
    stored: StoredPin,
    unlocked_for: Option<PinEpoch>,
}

#[derive(Clone, Debug)]
enum State {
    Damaged,
    Set(Enrolled),
    Unset,
}

/// The PIN as RAM holds it. The `apply_` methods follow each write or erase that succeeded,
/// so that it matches flash after any step that fails.
#[derive(Clone, Debug)]
pub struct PinGate {
    /// The newest epoch heard of; nothing older unlocks.
    highest_epoch: PinEpoch,
    state: State,
}

impl PinGate {
    /// The gate a boot starts with: `pin` is the stored value and `marker` whether its marker
    /// is there, each an error when it could not be read. The caller keeps the error.
    pub fn from_nvs<P, M>(
        pin: &Result<Option<StoredPin>, P>,
        marker: &Result<bool, M>,
        now: Duration,
    ) -> Self {
        let state = match (pin, marker) {
            (Ok(Some(stored)), Ok(marker)) => State::Set(Enrolled {
                backoff: Backoff::at_boot(Some(stored), now),
                needs_marker: !marker,
                stored: stored.clone(),
                unlocked_for: None,
            }),
            (Ok(None), Ok(false)) => State::Unset,
            // A marker without its PIN: NVS erases a value whose CRC fails.
            (Ok(None), Ok(true)) | (Err(_), _) | (_, Err(_)) => State::Damaged,
        };
        Self {
            highest_epoch: PinEpoch::default(),
            state,
        }
    }

    /// The UI has started `next_epoch`: an unlock of an older one ends, and none can follow.
    pub fn lock(&mut self, next_epoch: PinEpoch) {
        self.highest_epoch = self.highest_epoch.max(next_epoch);
        if let State::Set(set) = &mut self.state {
            set.unlocked_for = set
                .unlocked_for
                .filter(|&unlocked| unlocked >= self.highest_epoch);
        }
    }

    pub fn status(&self, now: Duration) -> PinStatus {
        match &self.state {
            State::Damaged => PinStatus::Damaged,
            State::Set(set) => PinStatus::Set {
                locked_for: set.backoff.remaining(now),
            },
            State::Unset => PinStatus::Unset,
        }
    }

    pub fn check_gated(&self, action: GateCheck, epoch: PinEpoch) -> Result<(), GateRefusal> {
        let unset = match action {
            GateCheck::HaltedRecovery
            | GateCheck::HaltedWifi
            | GateCheck::RunningAction
            | GateCheck::SetPin => Ok(()),
            GateCheck::HaltedUpdate => return Ok(()),
            GateCheck::RequirePin => Err(GateRefusal::Unset),
        };
        match &self.state {
            State::Damaged => Err(GateRefusal::Damaged),
            State::Set(set) if set.unlocked_for == Some(epoch) => Ok(()),
            State::Set(_) => Err(GateRefusal::Locked),
            State::Unset => unset,
        }
    }

    pub fn begin_verify(&self, now: Duration) -> VerifyStep {
        match &self.state {
            State::Damaged => VerifyStep::Damaged,
            State::Set(set) => {
                let retry_after = set.backoff.remaining(now);
                let attempts = set.stored.failed_attempts();
                if retry_after.is_zero() {
                    VerifyStep::WriteAttempt {
                        next_stored: set.stored.with_failed_attempts(attempts.saturating_add(1)),
                        write_marker: set.needs_marker,
                    }
                } else {
                    VerifyStep::Locked {
                        attempts,
                        retry_after,
                    }
                }
            }
            State::Unset => VerifyStep::Verified,
        }
    }

    pub fn record_attempt_written(&mut self, next_stored: StoredPin) {
        if let State::Set(set) = &mut self.state {
            set.stored = next_stored;
        }
    }

    /// What follows comparing the PIN, or `None` when none is set to compare with.
    pub fn finish_verify(&mut self, matched: bool, now: Duration) -> Option<FinishStep> {
        let State::Set(set) = &mut self.state else {
            return None;
        };
        Some(if matched {
            FinishStep::ResetAttempts {
                zeroed_stored: set.stored.with_failed_attempts(0),
            }
        } else {
            set.unlocked_for = None;
            let attempts = set.stored.failed_attempts();
            FinishStep::Wrong {
                attempts,
                retry_after: set.backoff.record_failure(attempts, now),
            }
        })
    }

    /// The count is back at zero on flash. Unlocks `epoch`, unless a newer one was heard of.
    pub fn complete_unlock(&mut self, epoch: PinEpoch) {
        if let State::Set(set) = &mut self.state {
            set.stored = set.stored.with_failed_attempts(0);
            set.backoff.clear();
            if epoch >= self.highest_epoch {
                self.highest_epoch = epoch;
                set.unlocked_for = Some(epoch);
            }
        }
    }

    /// A new PIN is on flash, its marker not yet known to be.
    pub fn apply_pin_written(&mut self, stored: StoredPin, epoch: PinEpoch) {
        let previous = match &self.state {
            State::Damaged => return,
            State::Set(set) => set.unlocked_for,
            State::Unset => None,
        };
        let unlocked_for = if epoch >= self.highest_epoch {
            self.highest_epoch = epoch;
            Some(epoch)
        } else {
            previous
        };
        self.state = State::Set(Enrolled {
            backoff: Backoff::new(),
            needs_marker: true,
            stored,
            unlocked_for,
        });
    }

    pub fn apply_marker_written(&mut self) {
        if let State::Set(set) = &mut self.state {
            set.needs_marker = false;
        }
    }

    pub fn apply_marker_erased(&mut self) {
        if let State::Set(set) = &mut self.state {
            set.needs_marker = true;
        }
    }

    pub fn apply_pin_erased(&mut self) {
        if let State::Set(_) = self.state {
            self.state = State::Unset;
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{STORED_LEN, VERSION};

    const NOW: Duration = Duration::from_secs(10);
    const GATED: [GateCheck; 4] = [
        GateCheck::HaltedRecovery,
        GateCheck::HaltedWifi,
        GateCheck::RunningAction,
        GateCheck::SetPin,
    ];
    const ONE: PinEpoch = PinEpoch(1);
    const TWO: PinEpoch = PinEpoch(2);

    fn stored(attempts: u8) -> StoredPin {
        let mut bytes = [0; STORED_LEN];
        bytes[..6].copy_from_slice(&[VERSION, attempts, 0, 0, 0x4e, 0x20]);
        StoredPin::try_from(bytes.as_slice()).unwrap()
    }

    fn boot(pin: Option<StoredPin>, marker: bool) -> PinGate {
        PinGate::from_nvs::<(), ()>(&Ok(pin), &Ok(marker), NOW)
    }

    fn set(attempts: u8) -> PinGate {
        boot(Some(stored(attempts)), true)
    }

    fn locked(gate: &PinGate, epoch: PinEpoch) -> bool {
        GATED
            .iter()
            .all(|&check| gate.check_gated(check, epoch) == Err(GateRefusal::Locked))
    }

    fn open(gate: &PinGate, epoch: PinEpoch) -> bool {
        GATED
            .iter()
            .all(|&check| gate.check_gated(check, epoch) == Ok(()))
    }

    /// Writes the attempt and returns what it asked to be written.
    fn attempt(gate: &mut PinGate, now: Duration) -> (StoredPin, bool) {
        let VerifyStep::WriteAttempt {
            next_stored,
            write_marker,
        } = gate.begin_verify(now)
        else {
            unreachable!("not ready: {gate:?}")
        };
        gate.record_attempt_written(next_stored.clone());
        (next_stored, write_marker)
    }

    #[test]
    fn the_boot_reads_both_keys() {
        let pin = || Ok::<_, ()>(Some(stored(0)));
        let status = |pin: Result<Option<StoredPin>, ()>, marker: Result<bool, ()>| {
            PinGate::from_nvs(&pin, &marker, NOW).status(NOW)
        };
        let is_set = PinStatus::Set {
            locked_for: Duration::ZERO,
        };
        assert_eq!(status(Ok(None), Ok(false)), PinStatus::Unset);
        assert_eq!(status(pin(), Ok(true)), is_set);
        assert_eq!(status(pin(), Ok(false)), is_set);
        assert_eq!(status(Ok(None), Ok(true)), PinStatus::Damaged);
        assert_eq!(status(Err(()), Ok(true)), PinStatus::Damaged);
        assert_eq!(status(Err(()), Ok(false)), PinStatus::Damaged);
        assert_eq!(status(Ok(None), Err(())), PinStatus::Damaged);
        assert_eq!(status(pin(), Err(())), PinStatus::Damaged);
    }

    #[test]
    fn a_damaged_pin_refuses_everything_gated_and_stays_damaged() {
        let mut gate = boot(None, true);
        assert_eq!(gate.begin_verify(NOW), VerifyStep::Damaged);
        assert_eq!(gate.finish_verify(true, NOW), None);
        gate.complete_unlock(ONE);
        gate.apply_pin_written(stored(0), ONE);
        gate.apply_pin_erased();
        for check in GATED {
            assert_eq!(gate.check_gated(check, ONE), Err(GateRefusal::Damaged));
        }
        assert_eq!(gate.check_gated(GateCheck::HaltedUpdate, ONE), Ok(()));
    }

    #[test]
    fn no_pin_gates_nothing() {
        let gate = boot(None, false);
        assert!(open(&gate, ONE));
        assert_eq!(gate.begin_verify(NOW), VerifyStep::Verified);
    }

    #[test]
    fn what_requires_a_pin_is_refused_with_none_or_a_damaged_one() {
        let require = |gate: &PinGate| gate.check_gated(GateCheck::RequirePin, ONE);
        assert_eq!(require(&boot(None, false)), Err(GateRefusal::Unset));
        assert_eq!(require(&boot(None, true)), Err(GateRefusal::Damaged));
    }

    #[test]
    fn what_requires_a_pin_opens_only_the_current_unlocked_epoch() {
        let require = |gate: &PinGate, epoch| gate.check_gated(GateCheck::RequirePin, epoch);
        let mut gate = set(0);
        assert_eq!(require(&gate, ONE), Err(GateRefusal::Locked));
        gate.complete_unlock(ONE);
        assert_eq!(require(&gate, ONE), Ok(()));
        assert_eq!(require(&gate, TWO), Err(GateRefusal::Locked));
        gate.lock(TWO);
        assert_eq!(require(&gate, ONE), Err(GateRefusal::Locked));
        gate.apply_pin_erased();
        assert_eq!(require(&gate, TWO), Err(GateRefusal::Unset));
    }

    #[test]
    fn a_halted_update_is_ungated_and_a_running_one_is_not() {
        let gate = set(0);
        assert_eq!(gate.check_gated(GateCheck::HaltedUpdate, ONE), Ok(()));
        assert_eq!(
            gate.check_gated(GateCheck::RunningAction, ONE),
            Err(GateRefusal::Locked)
        );
    }

    #[test]
    fn a_match_unlocks_its_epoch_only_after_the_reset_is_written() {
        let mut gate = set(0);
        let (written, write_marker) = attempt(&mut gate, NOW);
        assert_eq!((written.failed_attempts(), write_marker), (1, false));
        let zeroed_stored = stored(0);
        assert_eq!(
            gate.finish_verify(true, NOW),
            Some(FinishStep::ResetAttempts { zeroed_stored })
        );
        // A failed reset write: no call follows, so nothing opens and the attempt stays counted.
        assert!(locked(&gate, ONE));
        assert_eq!(attempt(&mut gate, NOW).0.failed_attempts(), 2);
        gate.complete_unlock(ONE);
        assert!(open(&gate, ONE));
        assert!(locked(&gate, TWO));
        assert_eq!(attempt(&mut gate, NOW).0.failed_attempts(), 1);
    }

    #[test]
    fn a_failed_attempt_write_changes_nothing() {
        let gate = set(3);
        let first = gate.begin_verify(NOW);
        assert_eq!(gate.begin_verify(NOW), first);
        assert!(locked(&gate, ONE));
    }

    #[test]
    fn a_wrong_pin_starts_the_cooldown_and_a_reboot_restarts_it() {
        let mut gate = set(3);
        let (written, _) = attempt(&mut gate, NOW);
        let retry_after = Duration::from_secs(30);
        assert_eq!(
            gate.finish_verify(false, NOW),
            Some(FinishStep::Wrong {
                attempts: 4,
                retry_after
            })
        );
        let later = NOW + Duration::from_secs(20);
        assert_eq!(
            gate.begin_verify(later),
            VerifyStep::Locked {
                attempts: 4,
                retry_after: Duration::from_secs(10)
            }
        );
        let rebooted = boot(Some(written), true);
        assert_eq!(
            rebooted.status(NOW),
            PinStatus::Set {
                locked_for: retry_after
            }
        );
        assert!(matches!(
            gate.begin_verify(NOW + retry_after),
            VerifyStep::WriteAttempt { .. }
        ));
    }

    #[test]
    fn the_count_saturates() {
        let mut gate = set(u8::MAX);
        let ready = NOW + Duration::from_mins(30);
        assert_eq!(attempt(&mut gate, ready).0.failed_attempts(), u8::MAX);
    }

    #[test]
    fn a_verify_finished_late_opens_no_newer_epoch() {
        let mut gate = set(0);
        gate.complete_unlock(ONE);
        // The UI has moved on to epoch 2.
        assert!(locked(&gate, TWO));
        gate.complete_unlock(TWO);
        gate.complete_unlock(ONE);
        assert!(open(&gate, TWO));
        assert!(locked(&gate, ONE));
    }

    #[test]
    fn a_new_pin_is_set_and_unlocked_before_its_marker_is_written() {
        let mut gate = boot(None, false);
        gate.apply_pin_written(stored(0), ONE);
        assert!(open(&gate, ONE));
        assert!(locked(&gate, TWO));
        assert!(matches!(
            gate.begin_verify(NOW),
            VerifyStep::WriteAttempt {
                write_marker: true,
                ..
            }
        ));
        gate.apply_marker_written();
        assert!(matches!(
            gate.begin_verify(NOW),
            VerifyStep::WriteAttempt {
                write_marker: false,
                ..
            }
        ));
    }

    #[test]
    fn a_half_removed_pin_is_still_set() {
        let mut gate = set(0);
        gate.apply_marker_erased();
        assert!(locked(&gate, ONE));
        assert!(matches!(
            gate.begin_verify(NOW),
            VerifyStep::WriteAttempt {
                write_marker: true,
                ..
            }
        ));
        gate.apply_pin_erased();
        assert_eq!(gate.status(NOW), PinStatus::Unset);
    }

    #[test]
    fn a_lock_refuses_the_older_epoch() {
        let mut gate = set(0);
        gate.complete_unlock(ONE);
        gate.lock(ONE);
        assert!(open(&gate, ONE), "the same epoch");
        gate.lock(TWO);
        assert!(locked(&gate, ONE));
        assert!(locked(&gate, TWO));
    }

    #[test]
    fn a_match_finished_after_a_lock_resets_the_count_and_unlocks_nothing() {
        let mut gate = set(3);
        attempt(&mut gate, NOW);
        gate.finish_verify(false, NOW);
        let ready = NOW + Duration::from_secs(30);
        attempt(&mut gate, ready);
        gate.lock(TWO);
        gate.complete_unlock(ONE);
        assert!(locked(&gate, ONE));
        assert!(locked(&gate, TWO));
        assert_eq!(attempt(&mut gate, ready).0.failed_attempts(), 1);
    }

    #[test]
    fn a_pin_written_after_a_lock_unlocks_nothing() {
        for mut gate in [boot(None, false), set(5)] {
            gate.lock(TWO);
            gate.apply_pin_written(stored(0), ONE);
            assert!(locked(&gate, ONE));
            assert!(locked(&gate, TWO));
            assert_eq!(attempt(&mut gate, NOW).0.failed_attempts(), 1);
        }
    }

    #[test]
    fn a_lock_outlasts_the_pin_being_removed_and_set_again() {
        let mut gate = set(0);
        gate.lock(TWO);
        gate.apply_pin_erased();
        gate.apply_pin_written(stored(0), ONE);
        assert!(locked(&gate, ONE));
    }

    #[test]
    fn a_wrong_pin_revokes_the_unlock() {
        let mut gate = set(0);
        gate.complete_unlock(ONE);
        attempt(&mut gate, NOW);
        gate.finish_verify(false, NOW);
        assert!(locked(&gate, ONE));
    }

    /// The two keys as flash holds them.
    #[derive(Clone, Default)]
    struct Flash {
        marker: bool,
        pin: Option<StoredPin>,
    }

    impl Flash {
        fn boot(&self) -> PinGate {
            boot(self.pin.clone(), self.marker)
        }
    }

    /// Whether a boot and the gate that wrote `flash` agree on the status and on the marker.
    fn agree(gate: &PinGate, flash: &Flash) -> bool {
        let marker = |gate: &PinGate| match gate.begin_verify(NOW) {
            VerifyStep::WriteAttempt { write_marker, .. } => Some(write_marker),
            _ => None,
        };
        let rebooted = flash.boot();
        gate.status(NOW) == rebooted.status(NOW) && marker(gate) == marker(&rebooted)
    }

    #[test]
    fn a_set_pin_cut_short_at_either_write_matches_flash() {
        let mut flash = Flash::default();
        let mut gate = flash.boot();
        assert!(agree(&gate, &flash), "nothing written");

        flash.pin = Some(stored(0));
        gate.apply_pin_written(stored(0), ONE);
        assert!(agree(&gate, &flash), "the marker is missing");
        assert!(locked(&flash.boot(), ONE));

        flash.marker = true;
        gate.apply_marker_written();
        assert!(agree(&gate, &flash), "both written");
    }

    #[test]
    fn a_removal_cut_short_stays_set_until_the_pin_is_erased() {
        let mut flash = Flash {
            marker: true,
            pin: Some(stored(0)),
        };
        let mut gate = flash.boot();

        flash.marker = false;
        gate.apply_marker_erased();
        assert!(agree(&gate, &flash), "the marker is erased");
        assert!(locked(&flash.boot(), ONE));

        flash.pin = None;
        gate.apply_pin_erased();
        assert!(agree(&gate, &flash), "both erased");
        assert!(open(&flash.boot(), ONE));
    }

    proptest! {
        /// Across reboots and attempts, the stored count never falls without a match.
        #[test]
        fn only_a_match_lowers_the_count(steps in proptest::collection::vec((any::<bool>(), 0_u64..4000), 1..60)) {
            let mut flash = stored(0);
            let mut gate = boot(Some(flash.clone()), true);
            let mut now = NOW;
            for (reboot, wait) in steps {
                if reboot {
                    gate = boot(Some(flash.clone()), true);
                    now = NOW;
                }
                now += Duration::from_secs(wait);
                let before = flash.failed_attempts();
                if let VerifyStep::WriteAttempt { next_stored, .. } = gate.begin_verify(now) {
                    flash = next_stored.clone();
                    gate.record_attempt_written(next_stored);
                    gate.finish_verify(false, now);
                    prop_assert_eq!(flash.failed_attempts(), before.saturating_add(1));
                } else {
                    prop_assert!(before >= 4);
                }
            }
        }

        #[test]
        fn a_set_pin_opens_only_the_unlocked_epoch(unlocked: u64, asked: u64) {
            let mut gate = set(0);
            gate.complete_unlock(PinEpoch(unlocked));
            prop_assert_eq!(open(&gate, PinEpoch(asked)), asked == unlocked);
            prop_assert_eq!(locked(&gate, PinEpoch(asked)), asked != unlocked);
        }
    }
}
