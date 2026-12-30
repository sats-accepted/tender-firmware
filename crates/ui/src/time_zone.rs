//! Spec 01, Screens: the time zone offset, the dates it gives and the screen that sets it.

use core::fmt;

use embedded_graphics::prelude::Point;
use embedded_graphics::primitives::Rectangle;

use crate::button::{self, Button};
use crate::frame::Frame;
use crate::layout::{SUBTITLE, figure, text, title};
use crate::model::Time;
use crate::style::{ACCENT, BODY_FONT, MUTED, TEXT};

/// What a tap on an offset button moves the offset by, in minutes.
const STEP: i16 = 30;

/// An offset from UTC in minutes, from [`TzOffset::MIN`] to [`TzOffset::MAX`] on a half hour.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TzOffset(i16);

/// Why a number or stored bytes are not a [`TzOffset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TzRefused {
    #[error("a stored offset of {length} bytes, not 2")]
    Length { length: usize },
    #[error("an offset of {minutes} minutes, not on a half hour")]
    OffStep { minutes: i16 },
    #[error("an offset of {minutes} minutes, outside -720 to 840")]
    OutOfRange { minutes: i16 },
}

impl TzOffset {
    pub const MAX: Self = Self(840);
    pub const MIN: Self = Self(-720);
    pub const UTC: Self = Self(0);

    pub const fn new(minutes: i16) -> Result<Self, TzRefused> {
        if minutes < Self::MIN.0 || minutes > Self::MAX.0 {
            Err(TzRefused::OutOfRange { minutes })
        } else if minutes % STEP != 0 {
            Err(TzRefused::OffStep { minutes })
        } else {
            Ok(Self(minutes))
        }
    }

    /// Half an hour further west, if in range.
    #[must_use]
    pub fn earlier(self) -> Option<Self> {
        Self::new(self.0.checked_sub(STEP)?).ok()
    }

    /// Half an hour further east, if in range.
    #[must_use]
    pub fn later(self) -> Option<Self> {
        Self::new(self.0.checked_add(STEP)?).ok()
    }

    /// The bytes NVS keeps.
    #[must_use]
    pub const fn stored(self) -> [u8; 2] {
        self.0.to_le_bytes()
    }

    /// `secs` since the Unix epoch on this offset's clock, held at the epoch if before it.
    const fn shift(self, secs: u64) -> u64 {
        secs.saturating_add_signed(self.0 as i64 * 60)
    }

    /// The date and time of `secs`, and the offset they are in.
    pub(crate) fn full(self, secs: u64) -> String {
        let at = Civil::from(self.shift(secs));
        format!("{:04}-{} {self}", at.year, at.month_to_minute())
    }

    /// A list row's date and time of `secs`, naming the offset only for UTC, as the row has no
    /// room to spare.
    pub(crate) fn compact(self, secs: u64) -> String {
        let at = Civil::from(self.shift(secs)).month_to_minute();
        if self == Self::UTC {
            format!("{at} {self}")
        } else {
            at
        }
    }
}

impl TryFrom<&[u8]> for TzOffset {
    type Error = TzRefused;

    fn try_from(bytes: &[u8]) -> Result<Self, TzRefused> {
        let bytes = bytes.try_into().map_err(|_| TzRefused::Length {
            length: bytes.len(),
        })?;
        Self::new(i16::from_le_bytes(bytes))
    }
}

impl fmt::Display for TzOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UTC")?;
        if *self == Self::UTC {
            return Ok(());
        }
        let sign = if self.0 < 0 { '-' } else { '+' };
        let (hours, minutes) = (self.0.unsigned_abs() / 60, self.0.unsigned_abs() % 60);
        write!(f, "{sign}{hours}")?;
        if minutes == 0 {
            Ok(())
        } else {
            write!(f, ":{minutes:02}")
        }
    }
}

/// A calendar date and time of day.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Civil {
    year: u64,
    month: u64,
    day: u64,
    hour: u64,
    minute: u64,
}

impl From<u64> for Civil {
    // Howard Hinnant's civil_from_days: https://howardhinnant.github.io/date_algorithms.html
    fn from(secs: u64) -> Self {
        let z = secs / 86_400 + 719_468;
        let era = z / 146_097;
        let doe = z % 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        Self {
            year: yoe + era * 400 + u64::from(month <= 2),
            month,
            day: doy - (153 * mp + 2) / 5 + 1,
            hour: secs % 86_400 / 3_600,
            minute: secs % 3_600 / 60,
        }
    }
}

impl Civil {
    fn month_to_minute(self) -> String {
        let Self {
            month,
            day,
            hour,
            minute,
            ..
        } = self;
        format!("{month:02}-{day:02} {hour:02}:{minute:02}")
    }
}

/// 2025-01-01 00:00 UTC: a clock reading before it was never set.
const CLOCK_SET_FROM: u64 = 1_735_689_600;

/// The preview of the clock at `now` in `offset`, if the clock was set.
pub(crate) fn preview(offset: TzOffset, now: Time) -> Option<String> {
    let secs = now.0.as_secs();
    (secs >= CLOCK_SET_FROM).then(|| offset.full(secs))
}

const STEPS_TOP: i32 = SUBTITLE + 120;
const PREVIEW_TOP: i32 = SUBTITLE + 48;

const fn step_area(beside: Rectangle) -> Rectangle {
    Rectangle::new(Point::new(beside.top_left.x, STEPS_TOP), beside.size)
}

/// The offset buttons and where they are drawn, each with whether it can move `offset`.
fn steps(offset: TzOffset) -> [(Button, Rectangle, bool); 2] {
    [
        (
            Button::Earlier,
            step_area(button::LEFT),
            offset.earlier().is_some(),
        ),
        (
            Button::Later,
            step_area(button::RIGHT),
            offset.later().is_some(),
        ),
    ]
}

/// The live offset button at `point`, if any.
pub(crate) fn at(offset: TzOffset, point: Point) -> Option<Button> {
    steps(offset)
        .into_iter()
        .find(|(_, area, live)| *live && area.contains(point))
        .map(|(button, ..)| button)
}

pub(crate) fn draw(offset: TzOffset, now: Time, frame: &mut Frame) {
    title("Time zone", TEXT, frame);
    figure(&offset.to_string(), TEXT, SUBTITLE, frame);
    if let Some(preview) = preview(offset, now) {
        text(&preview, BODY_FONT, MUTED, PREVIEW_TOP, frame);
    }
    for (button, area, live) in steps(offset) {
        button.draw(area, if live { ACCENT } else { MUTED }, frame);
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::*;
    use crate::button::ABOVE;

    fn offset(minutes: i16) -> TzOffset {
        TzOffset::new(minutes).unwrap()
    }

    #[test]
    fn an_offset_is_bounded_and_on_a_half_hour() {
        assert_eq!(TzOffset::new(-720), Ok(TzOffset::MIN));
        assert_eq!(TzOffset::new(840), Ok(TzOffset::MAX));
        assert_eq!(
            [-750, 870, i16::MIN, i16::MAX].map(TzOffset::new),
            [-750, 870, i16::MIN, i16::MAX].map(|minutes| Err(TzRefused::OutOfRange { minutes }))
        );
        assert_eq!(TzOffset::new(45), Err(TzRefused::OffStep { minutes: 45 }));
        assert_eq!(TzOffset::new(-1), Err(TzRefused::OffStep { minutes: -1 }));
        assert_eq!(TzOffset::default(), TzOffset::UTC);
    }

    #[test]
    fn steps_stop_at_the_ends() {
        assert_eq!(TzOffset::MIN.earlier(), None);
        assert_eq!(TzOffset::MAX.later(), None);
        assert_eq!(TzOffset::UTC.later(), Some(offset(30)));
        assert_eq!(TzOffset::UTC.earlier(), Some(offset(-30)));
        let all: Vec<_> =
            core::iter::successors(Some(TzOffset::MIN), |from| from.later()).collect();
        assert_eq!((all.len(), all.last()), (53, Some(&TzOffset::MAX)));
    }

    #[test]
    fn an_offset_reads_as_utc_and_its_hours() {
        assert_eq!(
            [0, 540, 330, -300, -210, 30, -30, 840, -720].map(|m| offset(m).to_string()),
            [
                "UTC", "UTC+9", "UTC+5:30", "UTC-5", "UTC-3:30", "UTC+0:30", "UTC-0:30", "UTC+14",
                "UTC-12"
            ]
        );
    }

    #[test]
    fn stored_bytes_read_back_or_say_why_not() {
        for minutes in [-720, -30, 0, 330, 840] {
            let stored = offset(minutes).stored();
            assert_eq!(TzOffset::try_from(&stored[..]), Ok(offset(minutes)));
        }
        assert_eq!(
            TzOffset::try_from(&[0][..]),
            Err(TzRefused::Length { length: 1 })
        );
        assert_eq!(
            TzOffset::try_from(&[0xff, 0x7f][..]),
            Err(TzRefused::OutOfRange { minutes: i16::MAX })
        );
    }

    #[test]
    fn dates_shift_across_day_month_year_and_leap_boundaries() {
        // 2025-12-31 23:30, 2025-01-01 00:00, 2000-02-28 23:00, 2100-02-28 23:00, 2000-03-01 00:00, all UTC.
        assert_eq!(
            [
                offset(30).full(1_767_223_800),
                offset(-30).full(1_735_689_600),
                offset(60).full(951_778_800),
                offset(60).full(4_107_538_800),
                offset(-60).full(951_868_800),
            ],
            [
                "2026-01-01 00:00 UTC+0:30",
                "2024-12-31 23:30 UTC-0:30",
                "2000-02-29 00:00 UTC+1",
                "2100-03-01 00:00 UTC+1",
                "2000-02-29 23:00 UTC-1",
            ]
        );
    }

    #[test]
    fn a_time_shifted_before_the_epoch_reads_as_the_epoch() {
        assert_eq!(TzOffset::MIN.full(60), "1970-01-01 00:00 UTC-12");
        assert_eq!(TzOffset::MAX.full(0), "1970-01-01 14:00 UTC+14");
        assert_eq!(offset(30).shift(u64::MAX), u64::MAX);
    }

    #[test]
    fn a_list_date_names_only_utc() {
        assert_eq!(TzOffset::UTC.compact(0), "01-01 00:00 UTC");
        assert_eq!(offset(330).compact(0), "01-01 05:30");
    }

    #[test]
    fn a_clock_never_set_has_no_preview() {
        let at = |secs| preview(offset(540), Time(Duration::from_secs(secs)));
        assert_eq!(at(CLOCK_SET_FROM - 1), None);
        assert_eq!(
            at(CLOCK_SET_FROM),
            Some("2025-01-01 09:00 UTC+9".to_owned())
        );
    }

    #[test]
    fn the_offset_buttons_are_apart_above_the_bar_and_dead_at_the_ends() {
        let [(_, left, _), (_, right, _)] = steps(TzOffset::UTC);
        assert!(left.intersection(&right).is_zero_sized());
        assert!(left.top_left.y + left.size.height.cast_signed() <= ABOVE);
        assert_eq!(at(TzOffset::MIN, left.center()), None);
        assert_eq!(at(TzOffset::MIN, right.center()), Some(Button::Later));
        assert_eq!(at(TzOffset::MAX, right.center()), None);
        assert_eq!(at(TzOffset::MAX, left.center()), Some(Button::Earlier));
    }
}
