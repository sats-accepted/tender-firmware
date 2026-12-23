//! Spec 01, Rendering: the pending parts a balance read logs, one saturating sum per reason.

use core::fmt;

use emlit_ui::Msat;

/// Why an amount is pending, by Tender's name for it (Tender spec 03, The balance).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingReason {
    BelowDust,
    BelowFee,
    Closing,
    FeeOverLimit,
    FeeOverShare,
    IncomingPayment,
    NoChannel,
    Outgoing,
    Splicing,
    Unconfirmed,
    Waiting,
}

impl PendingReason {
    /// Every reason, in logging order; a reason left out folds into no sum.
    const ALL: [Self; 11] = [
        Self::BelowDust,
        Self::BelowFee,
        Self::Closing,
        Self::FeeOverLimit,
        Self::FeeOverShare,
        Self::IncomingPayment,
        Self::NoChannel,
        Self::Outgoing,
        Self::Splicing,
        Self::Unconfirmed,
        Self::Waiting,
    ];
}

impl fmt::Display for PendingReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BelowDust => "below_dust",
            Self::BelowFee => "below_fee",
            Self::Closing => "closing",
            Self::FeeOverLimit => "fee_over_limit",
            Self::FeeOverShare => "fee_over_share",
            Self::IncomingPayment => "incoming_payment",
            Self::NoChannel => "no_channel",
            Self::Outgoing => "outgoing",
            Self::Splicing => "splicing",
            Self::Unconfirmed => "unconfirmed",
            Self::Waiting => "waiting",
        })
    }
}

/// Pending parts summed per reason, saturating, so any number of parts displays as at most eleven
/// sums; a reason at 0 msat displays nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingParts([Msat; 11]);

impl FromIterator<(PendingReason, Msat)> for PendingParts {
    fn from_iter<I: IntoIterator<Item = (PendingReason, Msat)>>(parts: I) -> Self {
        parts
            .into_iter()
            .fold(Self([Msat(0); 11]), |Self(mut sums), (reason, amount)| {
                sums.iter_mut()
                    .zip(PendingReason::ALL)
                    .filter(|(_, slot)| *slot == reason)
                    .for_each(|(sum, _)| *sum = Msat(sum.0.saturating_add(amount.0)));
                Self(sums)
            })
    }
}

impl fmt::Display for PendingParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut sums = PendingReason::ALL
            .into_iter()
            .zip(self.0)
            .filter(|(_, sum)| *sum != Msat(0));
        match sums.next() {
            None => f.write_str("none"),
            Some((reason, sum)) => {
                write!(f, "{reason} {sum}")?;
                sums.try_for_each(|(reason, sum)| write!(f, ", {reason} {sum}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn reason() -> impl Strategy<Value = PendingReason> {
        prop::sample::select(PendingReason::ALL.to_vec())
    }

    #[test]
    fn every_reason_folds_into_a_sum_of_its_own_in_order() {
        let parts: PendingParts = PendingReason::ALL
            .into_iter()
            .rev()
            .map(|reason| (reason, Msat(1)))
            .collect();
        assert_eq!(
            parts.to_string(),
            "below_dust 1 msat, below_fee 1 msat, closing 1 msat, fee_over_limit 1 msat, \
             fee_over_share 1 msat, incoming_payment 1 msat, no_channel 1 msat, outgoing 1 msat, \
             splicing 1 msat, unconfirmed 1 msat, waiting 1 msat"
        );
    }

    #[test]
    fn ten_thousand_unconfirmed_parts_log_one_sum() {
        let parts: PendingParts = (0..10_000)
            .map(|_| (PendingReason::Unconfirmed, Msat(1_000)))
            .collect();
        assert_eq!(parts.to_string(), "unconfirmed 10000000 msat");
    }

    #[test]
    fn parts_summing_to_zero_msat_log_none() {
        let parts: PendingParts = [
            (PendingReason::Splicing, Msat(0)),
            (PendingReason::Waiting, Msat(0)),
        ]
        .into_iter()
        .collect();
        assert_eq!(parts.to_string(), "none");
    }

    proptest! {
        #[test]
        fn parts_fold_to_one_saturating_sum_per_reason(
            parts in prop::collection::vec((reason(), any::<u64>()), 0..10_000),
        ) {
            let folded: PendingParts = parts
                .iter()
                .map(|(reason, amount)| (*reason, Msat(*amount)))
                .collect();
            let expected = PendingReason::ALL.map(|reason| {
                let sum: u128 = parts
                    .iter()
                    .filter(|(part, _)| *part == reason)
                    .map(|(_, amount)| u128::from(*amount))
                    .sum();
                Msat(u64::try_from(sum).unwrap_or(u64::MAX))
            });
            prop_assert_eq!(folded.0, expected);
        }
    }
}
