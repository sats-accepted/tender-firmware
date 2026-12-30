//! Spec 00, Failure modes: what a start logs of the coins held locked for a reason that was lost.

use core::fmt;

use tender_fw_ui::Sats;

/// The one line for a record rebuilt because of `rebuilt` and `held` coins worth `total`; `None`
/// if neither applies.
#[must_use]
pub fn lock_warning(
    rebuilt: Option<impl fmt::Display>,
    held: usize,
    total: Sats,
) -> Option<String> {
    let coins = match held {
        0 => None,
        1 => Some(format!(
            "1 on-chain coin, {total}, is held locked for a reason that was lost: no deposit uses \
             it, and it may stay so for good"
        )),
        _ => Some(format!(
            "{held} on-chain coins, {total} in all, are held locked for a reason that was lost: \
             no deposit uses them, and they may stay so for good"
        )),
    };
    match rebuilt {
        None => coins,
        Some(lost) => {
            let coins = coins.unwrap_or_else(|| "no coin is held for it".to_owned());
            Some(format!(
                "the record of who holds each locked coin was lost ({lost}) and rebuilt; {coins}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_with_nothing_lost_or_held_logs_no_warning() {
        assert_eq!(lock_warning(None::<&str>, 0, Sats(0)), None);
    }

    #[test]
    fn coins_held_since_an_earlier_start_are_still_warned_of() {
        assert_eq!(
            lock_warning(None::<&str>, 2, Sats(40_000)).as_deref(),
            Some(
                "2 on-chain coins, 40,000 sat in all, are held locked for a reason that was lost: \
                 no deposit uses them, and they may stay so for good"
            )
        );
    }

    #[test]
    fn one_held_coin_is_warned_of_in_the_singular() {
        assert_eq!(
            lock_warning(None::<&str>, 1, Sats(40_000)).as_deref(),
            Some(
                "1 on-chain coin, 40,000 sat, is held locked for a reason that was lost: no \
                 deposit uses it, and it may stay so for good"
            )
        );
    }

    #[test]
    fn a_rebuilt_record_is_warned_of_with_why_and_what_is_held() {
        assert_eq!(
            lock_warning(Some("it was deleted"), 2, Sats(40_000)).as_deref(),
            Some(
                "the record of who holds each locked coin was lost (it was deleted) and rebuilt; \
                 2 on-chain coins, 40,000 sat in all, are held locked for a reason that was lost: \
                 no deposit uses them, and they may stay so for good"
            )
        );
        assert_eq!(
            lock_warning(Some("it was deleted"), 0, Sats(0)).as_deref(),
            Some(
                "the record of who holds each locked coin was lost (it was deleted) and rebuilt; \
                 no coin is held for it"
            )
        );
    }
}
