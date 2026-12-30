//! Spec 02, The joined station: the station's power save, and when main asks the C6 to change it.

use core::time::Duration;

const FIRST_RETRY: Duration = Duration::from_secs(10);
const REPEAT_RETRY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WifiPower {
    /// `WIFI_PS_NONE`.
    Active,
    /// `WIFI_PS_MIN_MODEM`.
    ModemSleep,
}

/// The power save a running node's station should have.
#[must_use]
pub const fn wifi_power(battery_asleep: bool, offline: bool) -> WifiPower {
    match (battery_asleep, offline) {
        (true, false) => WifiPower::ModemSleep,
        (false, _) | (true, true) => WifiPower::Active,
    }
}

/// What the C6 is known to have applied, and when a refused change may be tried again.
#[derive(Debug)]
pub struct WifiPowerSync {
    /// `None` when the last call failed, so the C6 may hold either mode.
    applied: Option<WifiPower>,
    next_retry: Option<Duration>,
    failures: u8,
}

impl WifiPowerSync {
    /// `boot_ok` is whether the C6 accepted [`WifiPower::Active`] as the station started.
    #[must_use]
    pub fn new(boot_ok: bool) -> Self {
        Self {
            applied: boot_ok.then_some(WifiPower::Active),
            next_retry: None,
            failures: 0,
        }
    }

    pub fn reset_after_start(&mut self, boot_ok: bool) {
        *self = Self::new(boot_ok);
    }

    /// The mode to ask for at `at`, `None` if it is applied or a retry is not yet due.
    #[must_use]
    pub fn due(&self, desired: WifiPower, at: Duration) -> Option<WifiPower> {
        let waited = self.next_retry.is_none_or(|retry| at >= retry);
        (self.applied != Some(desired) && waited).then_some(desired)
    }

    pub fn record(&mut self, attempted: WifiPower, ok: bool, at: Duration) {
        if ok {
            *self = Self {
                applied: Some(attempted),
                next_retry: None,
                failures: 0,
            };
        } else {
            self.applied = None;
            self.failures = self.failures.saturating_add(1);
            let wait = if self.failures == 1 {
                FIRST_RETRY
            } else {
                REPEAT_RETRY
            };
            self.next_retry = Some(at.saturating_add(wait));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn modem_sleep_is_only_for_an_online_node_asleep_on_battery() {
        let cases = [
            (false, false, WifiPower::Active),
            (false, true, WifiPower::Active),
            (true, false, WifiPower::ModemSleep),
            (true, true, WifiPower::Active),
        ];
        for (battery_asleep, offline, expected) in cases {
            assert_eq!(
                wifi_power(battery_asleep, offline),
                expected,
                "{battery_asleep} {offline}"
            );
        }
    }

    #[test]
    fn an_applied_mode_is_not_asked_for_again() {
        let mut sync = WifiPowerSync::new(true);
        assert_eq!(sync.due(WifiPower::Active, secs(0)), None);
        assert_eq!(
            sync.due(WifiPower::ModemSleep, secs(0)),
            Some(WifiPower::ModemSleep)
        );
        sync.record(WifiPower::ModemSleep, true, secs(0));
        assert_eq!(sync.due(WifiPower::ModemSleep, secs(1)), None);
        assert_eq!(
            sync.due(WifiPower::Active, secs(1)),
            Some(WifiPower::Active)
        );
    }

    #[test]
    fn a_start_refused_power_save_off_asks_for_it_again() {
        let sync = WifiPowerSync::new(false);
        assert_eq!(
            sync.due(WifiPower::Active, secs(0)),
            Some(WifiPower::Active)
        );
    }

    #[test]
    fn a_failed_modem_sleep_leaves_active_to_be_sent() {
        let mut sync = WifiPowerSync::new(true);
        sync.record(WifiPower::ModemSleep, false, secs(100));
        assert_eq!(sync.due(WifiPower::Active, secs(109)), None);
        assert_eq!(
            sync.due(WifiPower::Active, secs(110)),
            Some(WifiPower::Active)
        );
    }

    #[test]
    fn the_first_retry_waits_10_s_and_later_ones_60_s() {
        let mut sync = WifiPowerSync::new(false);
        sync.record(WifiPower::Active, false, secs(100));
        assert_eq!(sync.due(WifiPower::Active, secs(109)), None);
        assert_eq!(
            sync.due(WifiPower::Active, secs(110)),
            Some(WifiPower::Active)
        );
        for at in [110, 170] {
            sync.record(WifiPower::Active, false, secs(at));
            assert_eq!(sync.due(WifiPower::Active, secs(at + 59)), None);
            assert_eq!(
                sync.due(WifiPower::Active, secs(at + 60)),
                Some(WifiPower::Active)
            );
        }
    }

    #[test]
    fn a_success_ends_the_backoff() {
        let mut sync = WifiPowerSync::new(true);
        sync.record(WifiPower::ModemSleep, false, secs(0));
        sync.record(WifiPower::ModemSleep, false, secs(10));
        sync.record(WifiPower::ModemSleep, true, secs(70));
        assert_eq!(
            sync.due(WifiPower::Active, secs(70)),
            Some(WifiPower::Active)
        );
        sync.record(WifiPower::Active, false, secs(70));
        assert_eq!(
            sync.due(WifiPower::Active, secs(80)),
            Some(WifiPower::Active)
        );
    }

    #[test]
    fn a_start_clears_the_backoff() {
        let mut sync = WifiPowerSync::new(true);
        sync.record(WifiPower::ModemSleep, false, secs(0));
        sync.reset_after_start(true);
        assert_eq!(sync.due(WifiPower::Active, secs(0)), None);
        assert_eq!(
            sync.due(WifiPower::ModemSleep, secs(0)),
            Some(WifiPower::ModemSleep)
        );
    }
}
