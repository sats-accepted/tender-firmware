//! Spec 01, Screens, and Rendering and backer boundary: the pending parts a balance read shows and
//! logs, one saturating sum per reason.

use core::fmt;

use tender_core::balance::PendingPart;
use tender_core::closing::{ClosingHold, Unlocks};
use tender_fw_ui::{ClosingHold as UiClosingHold, Msat, Pending, PendingClosing, Sats};

/// The status screen's line an amount is summed into.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Line {
    Closing,
    Incoming,
    Sending,
}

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

    const fn of<Tx, Ch, Ph>(part: &PendingPart<Tx, Ch, Ph>) -> Self {
        match part {
            PendingPart::BelowDust { .. } => Self::BelowDust,
            PendingPart::BelowFee { .. } => Self::BelowFee,
            PendingPart::Closing { .. } => Self::Closing,
            PendingPart::FeeOverLimit { .. } => Self::FeeOverLimit,
            PendingPart::FeeOverShare { .. } => Self::FeeOverShare,
            PendingPart::IncomingPayment { .. } => Self::IncomingPayment,
            PendingPart::NoChannel { .. } => Self::NoChannel,
            PendingPart::Outgoing { .. } => Self::Outgoing,
            PendingPart::Splicing { .. } => Self::Splicing,
            PendingPart::Unconfirmed { .. } => Self::Unconfirmed,
            PendingPart::Waiting { .. } => Self::Waiting,
        }
    }

    const fn line(self) -> Line {
        match self {
            Self::BelowDust
            | Self::BelowFee
            | Self::FeeOverLimit
            | Self::FeeOverShare
            | Self::IncomingPayment
            | Self::NoChannel
            | Self::Splicing
            | Self::Unconfirmed
            | Self::Waiting => Line::Incoming,
            Self::Closing => Line::Closing,
            Self::Outgoing => Line::Sending,
        }
    }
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

const fn hold_priority(hold: ClosingHold) -> u8 {
    match hold {
        ClosingHold::FeeOverLimit { .. } => 3,
        ClosingHold::FeeOverShare { .. } => 2,
        ClosingHold::Uneconomic { .. } => 1,
    }
}

/// Commutative, associative merge across channels matching Tender's per-channel precedence
/// (`FeeOverLimit` > `FeeOverShare` > `Uneconomic`).
fn merge_hold(left: ClosingHold, right: ClosingHold) -> ClosingHold {
    match (left, right) {
        (
            ClosingHold::FeeOverLimit {
                estimate: e1,
                limit: l1,
            },
            ClosingHold::FeeOverLimit {
                estimate: e2,
                limit: l2,
            },
        ) => {
            if (e1, l1) >= (e2, l2) {
                ClosingHold::FeeOverLimit {
                    estimate: e1,
                    limit: l1,
                }
            } else {
                ClosingHold::FeeOverLimit {
                    estimate: e2,
                    limit: l2,
                }
            }
        }
        (
            ClosingHold::FeeOverShare {
                fee: f1,
                max_share: s1,
            },
            ClosingHold::FeeOverShare {
                fee: f2,
                max_share: s2,
            },
        ) => {
            if (f1, s1) >= (f2, s2) {
                ClosingHold::FeeOverShare {
                    fee: f1,
                    max_share: s1,
                }
            } else {
                ClosingHold::FeeOverShare {
                    fee: f2,
                    max_share: s2,
                }
            }
        }
        (ClosingHold::Uneconomic { fee: f1 }, ClosingHold::Uneconomic { fee: f2 }) => {
            ClosingHold::Uneconomic { fee: f1.max(f2) }
        }
        (a, b) if hold_priority(a) >= hold_priority(b) => a,
        (_, b) => b,
    }
}

const fn ui_hold(hold: ClosingHold) -> UiClosingHold {
    match hold {
        ClosingHold::FeeOverLimit { .. } | ClosingHold::FeeOverShare { .. } => {
            UiClosingHold::HighFees
        }
        ClosingHold::Uneconomic { .. } => UiClosingHold::TooSmall,
    }
}

fn write_hold(f: &mut fmt::Formatter<'_>, hold: ClosingHold) -> fmt::Result {
    match hold {
        ClosingHold::FeeOverLimit { estimate, limit } => {
            write!(f, " (held: estimate {estimate}, limit {limit})")
        }
        ClosingHold::FeeOverShare { fee, max_share } => {
            write!(f, " (held: fee {fee}, limit {max_share})")
        }
        ClosingHold::Uneconomic { fee } => write!(f, " (held: uneconomic, fee {fee})"),
    }
}

/// Pending parts summed per reason, saturating, so any number of parts displays as at most eleven
/// sums, plus the highest-precedence closing sweep hold if any released closing output is held; a
/// reason at 0 msat displays nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingParts {
    closing_hold: Option<ClosingHold>,
    sums: [Msat; 11],
}

impl PendingParts {
    /// Summarizes Tender's pending balance parts.
    #[must_use]
    pub fn from_parts<Tx, Ch, Ph>(parts: &[PendingPart<Tx, Ch, Ph>]) -> Self {
        let Self { sums, .. } = parts
            .iter()
            .map(|part| (PendingReason::of(part), Msat(part.amount().0)))
            .collect();
        let closing_hold = parts
            .iter()
            .filter_map(|part| match part {
                PendingPart::Closing {
                    amount,
                    unlocks: Unlocks::Released { held: Some(hold) },
                    ..
                } if amount.0 > 0 => Some(*hold),
                _ => None,
            })
            .reduce(merge_hold);
        Self { closing_hold, sums }
    }

    /// Every part, saturating.
    pub fn total(self) -> Msat {
        Msat(
            self.sums
                .iter()
                .fold(0, |total, sum| total.saturating_add(sum.0)),
        )
    }

    /// The status screen's amounts, truncated to whole satoshis, `None` only at zero
    /// millisatoshis.
    pub fn lines(self) -> Pending {
        let sats = |line| {
            let msat = PendingReason::ALL
                .into_iter()
                .zip(self.sums)
                .filter(|(reason, _)| reason.line() == line)
                .fold(0_u64, |total, (_, sum)| total.saturating_add(sum.0));
            (msat != 0).then_some(Sats(msat / 1_000))
        };
        Pending {
            closing: sats(Line::Closing).map(|amount| PendingClosing {
                amount,
                held: self.closing_hold.map(ui_hold),
            }),
            incoming: sats(Line::Incoming),
            sending: sats(Line::Sending),
        }
    }
}

impl FromIterator<(PendingReason, Msat)> for PendingParts {
    fn from_iter<I: IntoIterator<Item = (PendingReason, Msat)>>(parts: I) -> Self {
        let sums = parts
            .into_iter()
            .fold([Msat(0); 11], |mut sums, (reason, amount)| {
                sums.iter_mut()
                    .zip(PendingReason::ALL)
                    .filter(|(_, slot)| *slot == reason)
                    .for_each(|(sum, _)| *sum = Msat(sum.0.saturating_add(amount.0)));
                sums
            });
        Self {
            closing_hold: None,
            sums,
        }
    }
}

impl fmt::Display for PendingParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut sums = PendingReason::ALL
            .into_iter()
            .zip(self.sums)
            .filter(|(_, sum)| *sum != Msat(0));
        let write_one = |f: &mut fmt::Formatter<'_>, reason, sum| -> fmt::Result {
            write!(f, "{reason} {sum}")?;
            if reason == PendingReason::Closing
                && let Some(hold) = self.closing_hold
            {
                write_hold(f, hold)?;
            }
            Ok(())
        };
        match sums.next() {
            None => f.write_str("none"),
            Some((reason, sum)) => {
                write_one(f, reason, sum)?;
                sums.try_for_each(|(reason, sum)| {
                    f.write_str(", ")?;
                    write_one(f, reason, sum)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tender_core::amount::{Msat as CoreMsat, Sat as CoreSat};
    use tender_core::balance::{BalanceSnapshot, compute_balance};
    use tender_core::closing::{ChannelClaim, Claim, Listing, MaxSweepFeeShare};
    use tender_core::fee_rate::{Bid, FeeRate, MaxSpliceInFeeRate, MaxSweepFeeRate, SatPerVb};
    use tender_core::outgoing::StuckSendAfter;
    use tender_core::splice_in::{Channel, MaxSpliceInFeeShare};

    use super::*;

    fn reason() -> impl Strategy<Value = PendingReason> {
        prop::sample::select(PendingReason::ALL.to_vec())
    }

    fn lines(parts: &[(PendingReason, u64)]) -> Pending {
        parts
            .iter()
            .map(|&(reason, msat)| (reason, Msat(msat)))
            .collect::<PendingParts>()
            .lines()
    }

    #[test]
    fn each_reason_shows_on_its_line() {
        let shown = |reason| {
            let Pending {
                closing,
                incoming,
                sending,
            } = lines(&[(reason, 1_000)]);
            [closing.is_some(), incoming.is_some(), sending.is_some()]
        };
        let closing = [true, false, false];
        let incoming = [false, true, false];
        let sending = [false, false, true];
        assert_eq!(
            PendingReason::ALL.map(shown),
            [
                incoming, incoming, closing, incoming, incoming, incoming, incoming, sending,
                incoming, incoming, incoming
            ]
        );
    }

    #[test]
    fn a_line_is_none_only_at_zero_msat() {
        let shown = |msat| lines(&[(PendingReason::Closing, msat)]).closing;
        let closing = |sats| {
            Some(PendingClosing {
                amount: Sats(sats),
                held: None,
            })
        };
        assert_eq!(
            [0, 1, 999, 1_000, u64::MAX].map(shown),
            [
                None,
                closing(0),
                closing(0),
                closing(1),
                closing(18_446_744_073_709_551),
            ]
        );
    }

    #[test]
    fn a_lines_reasons_sum_before_truncating() {
        let parts = [
            (PendingReason::Unconfirmed, 600),
            (PendingReason::Waiting, 600),
            (PendingReason::Outgoing, 999),
        ];
        assert_eq!(
            lines(&parts),
            Pending {
                closing: None,
                incoming: Some(Sats(1)),
                sending: Some(Sats(0)),
            }
        );
    }

    #[test]
    fn the_sums_saturate() {
        let parts: PendingParts = [
            (PendingReason::Splicing, Msat(u64::MAX)),
            (PendingReason::Waiting, Msat(1)),
        ]
        .into_iter()
        .collect();
        assert_eq!(parts.total(), Msat(u64::MAX));
        assert_eq!(parts.lines().incoming, Some(Sats(u64::MAX / 1_000)));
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

    #[test]
    fn closing_unlocks_and_holds_map_to_ui_and_log() {
        let closing = |amount, unlocks| PendingPart::<(), u8, ()>::Closing {
            amount: CoreMsat(amount),
            channel: 1,
            unlocks,
        };
        let fee_over_limit = ClosingHold::FeeOverLimit {
            estimate: SatPerVb::new(50).unwrap(),
            limit: MaxSweepFeeRate::default(),
        };
        let fee_over_share = ClosingHold::FeeOverShare {
            fee: CoreMsat(3_019_000),
            max_share: MaxSweepFeeShare::default(),
        };
        let uneconomic = ClosingHold::Uneconomic {
            fee: CoreMsat(111_000),
        };

        let locked = PendingParts::from_parts(&[closing(40_000_000, Unlocks::AtHeight(200))]);
        assert_eq!(
            locked.lines().closing,
            Some(PendingClosing {
                amount: Sats(40_000),
                held: None,
            })
        );
        assert_eq!(locked.to_string(), "closing 40000000 msat");

        let released =
            PendingParts::from_parts(&[closing(40_000_000, Unlocks::Released { held: None })]);
        assert_eq!(
            released.lines().closing,
            Some(PendingClosing {
                amount: Sats(40_000),
                held: None,
            })
        );
        assert_eq!(released.to_string(), "closing 40000000 msat");

        let limit_parts = PendingParts::from_parts(&[closing(
            40_000_000,
            Unlocks::Released {
                held: Some(fee_over_limit),
            },
        )]);
        assert_eq!(
            limit_parts.lines().closing,
            Some(PendingClosing {
                amount: Sats(40_000),
                held: Some(UiClosingHold::HighFees),
            })
        );
        assert_eq!(
            limit_parts.to_string(),
            "closing 40000000 msat (held: estimate 50 sat/vB, limit 25 sat/vB)"
        );

        let share_parts = PendingParts::from_parts(&[closing(
            4_000_000,
            Unlocks::Released {
                held: Some(fee_over_share),
            },
        )]);
        assert_eq!(
            share_parts.lines().closing,
            Some(PendingClosing {
                amount: Sats(4_000),
                held: Some(UiClosingHold::HighFees),
            })
        );
        assert_eq!(
            share_parts.to_string(),
            "closing 4000000 msat (held: fee 3019000 msat, limit 30%)"
        );

        let small_parts = PendingParts::from_parts(&[closing(
            400_000,
            Unlocks::Released {
                held: Some(uneconomic),
            },
        )]);
        assert_eq!(
            small_parts.lines().closing,
            Some(PendingClosing {
                amount: Sats(400),
                held: Some(UiClosingHold::TooSmall),
            })
        );
        assert_eq!(
            small_parts.to_string(),
            "closing 400000 msat (held: uneconomic, fee 111000 msat)"
        );

        let zero_held = PendingParts::from_parts(&[closing(
            0,
            Unlocks::Released {
                held: Some(fee_over_limit),
            },
        )]);
        assert_eq!(zero_held.lines().closing, None);
        assert_eq!(zero_held.to_string(), "none");
    }

    #[test]
    fn closing_holds_across_channels_fold_by_precedence_regardless_of_order() {
        let closing = |channel, amount, hold| PendingPart::<(), u8, ()>::Closing {
            amount: CoreMsat(amount),
            channel,
            unlocks: Unlocks::Released { held: hold },
        };
        let limit = ClosingHold::FeeOverLimit {
            estimate: SatPerVb::new(50).unwrap(),
            limit: MaxSweepFeeRate::default(),
        };
        let share = ClosingHold::FeeOverShare {
            fee: CoreMsat(3_019_000),
            max_share: MaxSweepFeeShare::default(),
        };
        let uneconomic = ClosingHold::Uneconomic {
            fee: CoreMsat(111_000),
        };

        for order in [
            [None, Some(uneconomic), Some(share), Some(limit)],
            [Some(limit), Some(share), Some(uneconomic), None],
            [Some(share), None, Some(limit), Some(uneconomic)],
        ] {
            let parts: Vec<_> = order
                .into_iter()
                .enumerate()
                .map(|(i, hold)| closing(u8::try_from(i).unwrap(), 10_000, hold))
                .collect();
            let folded = PendingParts::from_parts(&parts);
            assert_eq!(folded.closing_hold, Some(limit));
            assert_eq!(
                folded.lines().closing,
                Some(PendingClosing {
                    amount: Sats(40),
                    held: Some(UiClosingHold::HighFees),
                })
            );
        }

        let share_over_uneconomic = PendingParts::from_parts(&[
            closing(1, 10_000, Some(uneconomic)),
            closing(2, 20_000, Some(share)),
        ]);
        assert_eq!(share_over_uneconomic.closing_hold, Some(share));
        assert_eq!(
            share_over_uneconomic.lines().closing,
            Some(PendingClosing {
                amount: Sats(30),
                held: Some(UiClosingHold::HighFees),
            })
        );

        let locked_and_held = PendingParts::from_parts(&[
            PendingPart::<(), u8, ()>::Closing {
                amount: CoreMsat(50_000),
                channel: 1,
                unlocks: Unlocks::AtHeight(150),
            },
            closing(2, 20_000, Some(uneconomic)),
        ]);
        assert_eq!(
            locked_and_held.lines().closing,
            Some(PendingClosing {
                amount: Sats(70),
                held: Some(UiClosingHold::TooSmall),
            })
        );
    }

    fn any_hold() -> impl Strategy<Value = ClosingHold> {
        prop_oneof![
            (2..=200_u64, 1..=100_u64).prop_map(|(est, lim)| ClosingHold::FeeOverLimit {
                estimate: SatPerVb::new(est.max(lim + 1)).unwrap(),
                limit: MaxSweepFeeRate(SatPerVb::new(lim).unwrap()),
            }),
            (1..=100_000_u64, 1..=99_u8).prop_map(|(fee, pct)| ClosingHold::FeeOverShare {
                fee: CoreMsat(fee * 1_000),
                max_share: MaxSweepFeeShare::new(pct).unwrap(),
            }),
            (1..=100_000_u64).prop_map(|fee| ClosingHold::Uneconomic {
                fee: CoreMsat(fee * 1_000),
            }),
        ]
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
            prop_assert_eq!(folded.sums, expected);
        }

        #[test]
        fn merge_hold_is_commutative_and_associative(
            a in any_hold(),
            b in any_hold(),
            c in any_hold(),
        ) {
            prop_assert_eq!(merge_hold(a, b), merge_hold(b, a));
            prop_assert_eq!(merge_hold(merge_hold(a, b), c), merge_hold(a, merge_hold(b, c)));
        }

        #[test]
        fn merge_hold_matches_tender_core_compute_balance(
            a in any_hold(),
            b in any_hold(),
        ) {
            let computed = compute_balance(BalanceSnapshot::<(), u8, ()> {
                spendable: Vec::new(),
                incoming_htlcs: Vec::new(),
                unconfirmed: Vec::new(),
                confirmed: Vec::new(),
                live_splice_ins: Vec::new(),
                channel: Channel::Ready,
                bid: Bid::Estimate(FeeRate::from(MaxSpliceInFeeRate::default())),
                max_splice_in_fee_share: MaxSpliceInFeeShare::default(),
                claims: vec![
                    ChannelClaim {
                        channel: Some(1),
                        listing: Listing::Unlisted,
                        claim: Claim::Unswept { hold: Some(a) },
                        amount: CoreSat(10_000),
                    },
                    ChannelClaim {
                        channel: Some(1),
                        listing: Listing::Unlisted,
                        claim: Claim::Unswept { hold: Some(b) },
                        amount: CoreSat(10_000),
                    },
                ],
                tip: 100,
                sends: Vec::new(),
                stuck_send_after: StuckSendAfter::default(),
                has_closing_or_changed_channel: false,
                has_missing_splice_in_record: false,
                has_unaccounted_locked_coins: false,
                has_undecodable_splice_in_record: false,
            });
            prop_assert_eq!(
                computed.pending,
                vec![PendingPart::Closing {
                    amount: CoreMsat(20_000_000),
                    channel: 1,
                    unlocks: Unlocks::Released {
                        held: Some(merge_hold(a, b)),
                    },
                }]
            );
        }
    }
}
