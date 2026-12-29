//! Spec 07, Attempts and lockout: how long wrong attempts delay the next, on time since boot.

use std::time::Duration;

use crate::StoredPin;

/// The wait after `failed_attempts` wrong attempts in a row.
pub const fn cooldown(failed_attempts: u8) -> Duration {
    Duration::from_secs(match failed_attempts {
        0..=3 => 0,
        4 => 30,
        5 => 60,
        6 => 300,
        7 => 900,
        8.. => 1800,
    })
}

/// Every `now` is the time since boot; no wall clock reaches a lockout.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Backoff {
    locked_until: Option<Duration>,
}

impl Backoff {
    pub const fn new() -> Self {
        Self { locked_until: None }
    }

    /// A boot starts the stored count's whole cooldown again.
    pub fn at_boot(stored: Option<&StoredPin>, now: Duration) -> Self {
        let mut backoff = Self::new();
        if let Some(stored) = stored {
            backoff.record_failure(stored.failed_attempts(), now);
        }
        backoff
    }

    pub fn remaining(&self, now: Duration) -> Duration {
        self.locked_until
            .map_or(Duration::ZERO, |until| until.saturating_sub(now))
    }

    /// Starts the count's cooldown at `now` and returns it.
    pub fn record_failure(&mut self, failed_attempts: u8, now: Duration) -> Duration {
        let wait = cooldown(failed_attempts);
        self.locked_until = (!wait.is_zero()).then(|| now.saturating_add(wait));
        wait
    }

    pub fn clear(&mut self) {
        self.locked_until = None;
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{STORED_LEN, VERSION};

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn stored(attempts: u8) -> StoredPin {
        let mut bytes = [0; STORED_LEN];
        bytes[..6].copy_from_slice(&[VERSION, attempts, 0, 0, 0x4e, 0x20]);
        StoredPin::try_from(bytes.as_slice()).unwrap()
    }

    #[test]
    fn tiers() {
        let waits = [0, 0, 0, 0, 30, 60, 300, 900, 1800, 1800];
        for (attempts, wait) in (0..).zip(waits) {
            assert_eq!(cooldown(attempts), secs(wait), "{attempts}");
        }
        assert_eq!(cooldown(u8::MAX), secs(1800));
    }

    #[test]
    fn a_boot_restarts_the_whole_cooldown() {
        let mut backoff = Backoff::new();
        assert_eq!(backoff.record_failure(5, secs(100)), secs(60));
        assert_eq!(backoff.remaining(secs(150)), secs(10));
        let rebooted = Backoff::at_boot(Some(&stored(5)), secs(2));
        assert_eq!(rebooted.remaining(secs(2)), secs(60));
        assert_eq!(Backoff::at_boot(Some(&stored(3)), secs(2)), Backoff::new());
        assert_eq!(Backoff::at_boot(None, secs(2)), Backoff::new());
    }

    proptest! {
        #[test]
        fn a_lockout_ends_after_its_wait(attempts: u8, now in 0_u64..1 << 40) {
            let mut backoff = Backoff::new();
            let wait = backoff.record_failure(attempts, secs(now));
            prop_assert_eq!(backoff.remaining(secs(now)), wait);
            prop_assert_eq!(backoff.remaining(secs(now) + wait), Duration::ZERO);
            backoff.clear();
            prop_assert_eq!(backoff.remaining(secs(now)), Duration::ZERO);
        }
    }
}
