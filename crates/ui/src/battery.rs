//! Spec 01, Screens and Failure modes: the battery and USB power, decoded from the AXP2101.

use core::time::Duration;

/// A battery's state of charge, at most 100.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatteryPercent(u8);

impl BatteryPercent {
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a battery percentage of {0}, over 100")]
pub struct PercentOverFull(pub u8);

impl TryFrom<u8> for BatteryPercent {
    type Error = PercentOverFull;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        if percent <= 100 {
            Ok(Self(percent))
        } else {
            Err(PercentOverFull(percent))
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChargeState {
    Charging,
    Discharging,
    Full,
    Idle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Battery {
    pub charge: ChargeState,
    /// `None` when the fuel gauge gives no reading.
    pub percent: Option<BatteryPercent>,
}

/// The AXP2101 registers a reading is decoded from (spec 01, External evidence).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Axp2101Regs {
    /// `0x00`.
    pub status1: u8,
    /// `0x01`.
    pub status2: u8,
    /// `0x18`.
    pub gauge_ctrl: u8,
    /// `0xA4`.
    pub percent_raw: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PowerReading {
    /// `None` when no battery is present.
    pub battery: Option<Battery>,
    pub vbus_good: bool,
}

impl PowerReading {
    #[must_use]
    pub fn from_axp2101(regs: Axp2101Regs) -> Self {
        let vbus_good = regs.status1 & 0x20 != 0;
        let present = regs.status1 & 0x08 != 0;
        let direction = (regs.status2 >> 5) & 0x03;
        let status = regs.status2 & 0x07;
        let charge = match (direction, status) {
            (0b00, 0b100) => ChargeState::Full,
            (0b01, _) => ChargeState::Charging,
            (0b10, _) => ChargeState::Discharging,
            _ => ChargeState::Idle,
        };
        let percent = (regs.gauge_ctrl & 0x08 != 0)
            .then(|| BatteryPercent::try_from(regs.percent_raw).ok())
            .flatten();
        Self {
            battery: present.then_some(Battery { charge, percent }),
            vbus_good,
        }
    }
}

const POLL_AWAKE: Duration = Duration::from_secs(5);
const POLL_ASLEEP: Duration = Duration::from_secs(10);
const POLL_FAILING: Duration = Duration::from_secs(30);
/// Consecutive failed reads after which the last battery shown is dropped.
const LOST_AFTER: u8 = 3;

/// Whether the screen sleeps on battery; an unknown supply counts as USB power.
#[must_use]
pub const fn battery_asleep(vbus_good: Option<bool>, screen_asleep: bool) -> bool {
    matches!((vbus_good, screen_asleep), (Some(false), true))
}

/// What a failed read means for what is shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PollFailure {
    /// The first of a run of failures, the one to log.
    First,
    /// The reading shown is too old to keep.
    Lost,
    /// The reading shown still stands.
    Repeated,
}

/// When the power chip is next read, on the monotonic clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct PowerPoll {
    failures: u8,
    last: Option<Duration>,
    vbus_good: Option<bool>,
}

impl PowerPoll {
    #[must_use]
    pub fn due(&self, at: Duration, asleep: bool) -> bool {
        let interval = match (self.failures, asleep) {
            (0, false) => POLL_AWAKE,
            (0, true) => POLL_ASLEEP,
            _ => POLL_FAILING,
        };
        self.last
            .is_none_or(|last| at.saturating_sub(last) >= interval)
    }

    /// Whether USB power is good, `None` before the first reading and while reads fail.
    #[must_use]
    pub const fn vbus_good(&self) -> Option<bool> {
        if self.failures == 0 {
            self.vbus_good
        } else {
            None
        }
    }

    /// Returns whether USB power is good if that differs from the last reading, or is the first.
    pub fn succeeded(&mut self, at: Duration, reading: PowerReading) -> Option<bool> {
        self.failures = 0;
        self.last = Some(at);
        let changed = self.vbus_good != Some(reading.vbus_good);
        self.vbus_good = Some(reading.vbus_good);
        changed.then_some(reading.vbus_good)
    }

    pub fn failed(&mut self, at: Duration) -> PollFailure {
        self.failures = self.failures.saturating_add(1);
        self.last = Some(at);
        match self.failures {
            1 => PollFailure::First,
            count if count >= LOST_AFTER => PollFailure::Lost,
            _ => PollFailure::Repeated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regs(status1: u8, status2: u8, gauge_ctrl: u8, percent_raw: u8) -> Axp2101Regs {
        Axp2101Regs {
            status1,
            status2,
            gauge_ctrl,
            percent_raw,
        }
    }

    #[test]
    fn a_percentage_is_at_most_100() {
        for raw in 0..=u8::MAX {
            let expected = if raw <= 100 {
                Ok(raw)
            } else {
                Err(PercentOverFull(raw))
            };
            assert_eq!(
                BatteryPercent::try_from(raw).map(BatteryPercent::get),
                expected
            );
        }
    }

    #[test]
    fn every_register_combination_decodes() {
        // The bits not decoded are set in one pass and clear in the other.
        for noise in [0x00, 0xFF] {
            for (vbus, present) in [(false, false), (false, true), (true, false), (true, true)] {
                let status1 = (noise & !0x28) | (u8::from(vbus) << 5) | (u8::from(present) << 3);
                for (direction, status) in (0..4).flat_map(|d| (0..8).map(move |s| (d, s))) {
                    let status2 = (noise & !0x67) | (direction << 5) | status;
                    let charge = match direction {
                        1 => ChargeState::Charging,
                        2 => ChargeState::Discharging,
                        0 if status == 4 => ChargeState::Full,
                        _ => ChargeState::Idle,
                    };
                    for gauge in [false, true] {
                        let gauge_ctrl = (noise & !0x08) | (u8::from(gauge) << 3);
                        for raw in 0..=u8::MAX {
                            let percent = (gauge && raw <= 100).then_some(BatteryPercent(raw));
                            assert_eq!(
                                PowerReading::from_axp2101(regs(status1, status2, gauge_ctrl, raw)),
                                PowerReading {
                                    battery: present.then_some(Battery { charge, percent }),
                                    vbus_good: vbus,
                                },
                                "{status1:#04x} {status2:#04x} {gauge_ctrl:#04x} {raw}"
                            );
                        }
                    }
                }
            }
        }
    }

    const fn reading(vbus_good: bool) -> PowerReading {
        PowerReading {
            battery: None,
            vbus_good,
        }
    }

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn polls_are_slower_asleep_and_slowest_while_failing() {
        let mut poll = PowerPoll::default();
        assert!(poll.due(Duration::ZERO, false));
        poll.succeeded(secs(100), reading(true));
        assert!(!poll.due(secs(104), false));
        assert!(poll.due(secs(105), false));
        assert!(!poll.due(secs(109), true));
        assert!(poll.due(secs(110), true));
        poll.failed(secs(200));
        assert!(!poll.due(secs(229), false));
        assert!(poll.due(secs(230), false));
        assert!(poll.due(secs(230), true));
    }

    #[test]
    fn the_third_failure_in_a_row_loses_the_reading() {
        let mut poll = PowerPoll::default();
        let failures = [1, 2, 3, 4].map(|at| poll.failed(secs(at)));
        assert_eq!(
            failures,
            [
                PollFailure::First,
                PollFailure::Repeated,
                PollFailure::Lost,
                PollFailure::Lost
            ]
        );
        poll.succeeded(secs(5), reading(true));
        assert_eq!(poll.failed(secs(6)), PollFailure::First);
    }

    #[test]
    fn a_change_of_usb_power_is_heard_once() {
        let mut poll = PowerPoll::default();
        let heard = [true, true, false, false, true]
            .map(|vbus| poll.succeeded(Duration::ZERO, reading(vbus)));
        assert_eq!(heard, [Some(true), None, Some(false), None, Some(true)]);
    }

    #[test]
    fn usb_power_is_unknown_before_a_reading_and_while_reads_fail() {
        let mut poll = PowerPoll::default();
        assert_eq!(poll.vbus_good(), None);
        poll.succeeded(secs(1), reading(false));
        assert_eq!(poll.vbus_good(), Some(false));
        poll.failed(secs(2));
        assert_eq!(poll.vbus_good(), None);
        poll.failed(secs(3));
        assert_eq!(poll.vbus_good(), None);
        poll.succeeded(secs(4), reading(true));
        assert_eq!(poll.vbus_good(), Some(true));
    }

    #[test]
    fn only_a_sleeping_screen_known_to_be_on_battery_is_battery_asleep() {
        let cases = [
            (None, false, false),
            (None, true, false),
            (Some(false), false, false),
            (Some(false), true, true),
            (Some(true), false, false),
            (Some(true), true, false),
        ];
        for (vbus_good, screen_asleep, expected) in cases {
            assert_eq!(
                battery_asleep(vbus_good, screen_asleep),
                expected,
                "{vbus_good:?} {screen_asleep}"
            );
        }
    }
}
