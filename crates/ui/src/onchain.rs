//! Spec 01, On-chain send flow: from a scanned address to a confirming send.

use core::num::NonZeroU64;

use embedded_graphics::prelude::Point;

use crate::activity::Txid;
use crate::amount::{PositiveSats, Sats};
use crate::amount_entry::{self, Typed};
use crate::boundary::{Request, Ticket};
use crate::button::{Bar, Button, Shown};
use crate::frame::Frame;
use crate::layout::{BODY, Body, LINE, LINE_HEIGHT, SUBTITLE, figure, text, title};
use crate::model::Time;
use crate::pay::{NoSend, PayScreen, PayTap, SEND_SPINNER, SendFee, SentPayment, guard_elapsed};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::style::{BODY_FONT, GOOD, MUTED, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, wrap};

/// The fee-rate limit of a send that names no rate: Tender's `MaxOnchainFeeRate` default.
const DEFAULT_RATE_LIMIT_SAT_PER_VB: u64 = 25;
/// The rows of the longest address a send takes, 90 characters.
const ADDRESS_ROWS: usize = 3;

/// An on-chain destination, its address already checked against the wallet's network.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedOnchain {
    pub address: String,
    /// The amount the QR asks for.
    pub asked: Option<Sats>,
}

/// How much an on-chain send moves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainAmount {
    All,
    Exact(PositiveSats),
}

/// The fee rate an on-chain send names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainFeeChoice {
    /// The wallet's estimate, refused over its limit.
    Default,
    /// This many sat/vB.
    Named(NonZeroU64),
}

/// Whether a send may proceed beside an identical one that may still confirm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainDuplicate {
    Allow,
    Refuse,
}

/// Why an on-chain send's record reads as failed, with nothing able to confirm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnchainFailReason {
    CannotInitiateRbf,
    ChannelClosing,
    ContributionInvalid,
    CounterpartyAborted,
    FeeRateTooLow,
    Interrupted,
    LocallyCanceled,
    NegotiationError,
    PeerDisconnected,
    Refused,
    Unknown,
}

/// What one tap of `Pay` asks for, repeated or amended by a retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OnchainOrder {
    pub amount: OnchainAmount,
    pub duplicate: OnchainDuplicate,
    pub fee_rate: OnchainFeeChoice,
}

/// The on-chain send screens' state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Onchain {
    pub payee: ParsedOnchain,
    pub parse_ticket: Ticket,
    pub stage: OnchainStage,
}

/// The five on-chain send screens (spec 01, On-chain send flow).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OnchainStage {
    Amount {
        typed: Option<Typed>,
    },
    Confirm {
        amount: OnchainAmount,
        entered_at: Time,
        ready: bool,
    },
    Failed {
        entered_at: Time,
        failure: NoSend,
        order: OnchainOrder,
        ready: bool,
    },
    Sending {
        entered_at: Time,
        order: OnchainOrder,
        ready: bool,
        spinner: Spinner,
        ticket: Ticket,
    },
    Sent {
        amount: Option<Sats>,
        fee: SendFee,
        txid: Txid,
    },
}

/// The screen a parsed on-chain destination opens: `Confirm` if it asks for an amount.
pub(crate) fn opened(payee: ParsedOnchain, parse_ticket: Ticket, now: Time) -> Option<PayScreen> {
    let stage = match payee.asked {
        None => OnchainStage::Amount { typed: None },
        Some(asked) => confirm(OnchainAmount::Exact(PositiveSats::new(asked)?), now),
    };
    Some(PayScreen::Onchain(Box::new(Onchain {
        payee,
        parse_ticket,
        stage,
    })))
}

const fn confirm(amount: OnchainAmount, now: Time) -> OnchainStage {
    OnchainStage::Confirm {
        amount,
        entered_at: now,
        ready: false,
    }
}

/// The button a failed send offers beside `Back`, if any.
const fn retry_button(failure: NoSend) -> Option<Button> {
    match failure {
        NoSend::DuplicateInFlight => Some(Button::SendAnyway),
        NoSend::RateBelowEstimate {
            estimate_sat_per_vb,
        }
        | NoSend::RateOverLimit {
            estimate_sat_per_vb,
            ..
        } => Some(Button::PayRate(estimate_sat_per_vb)),
        failure => {
            if failure.retryable() {
                Some(Button::TryAgain)
            } else {
                None
            }
        }
    }
}

/// `order` as `button` amends it, if `button` is the one `failure` offers.
fn amended(order: OnchainOrder, failure: NoSend, button: Button) -> Option<OnchainOrder> {
    if retry_button(failure) != Some(button) {
        return None;
    }
    Some(match button {
        Button::PayRate(rate) => OnchainOrder {
            fee_rate: OnchainFeeChoice::Named(rate),
            ..order
        },
        Button::SendAnyway => OnchainOrder {
            duplicate: OnchainDuplicate::Allow,
            ..order
        },
        _ => order,
    })
}

impl Onchain {
    pub(crate) const fn bar(&self) -> Bar {
        match &self.stage {
            OnchainStage::Amount { typed } => Bar::Three(
                Shown::Live(Button::Back),
                Shown::Live(Button::SendAll),
                if typed.is_some() {
                    Shown::Live(Button::Next)
                } else {
                    Shown::Muted(Button::Next)
                },
            ),
            OnchainStage::Confirm { ready, .. } => Bar::Two(
                Shown::Live(Button::Cancel),
                if *ready {
                    Shown::Live(Button::Pay)
                } else {
                    Shown::Muted(Button::Pay)
                },
            ),
            OnchainStage::Failed { failure, ready, .. } => match retry_button(*failure) {
                None => Bar::one(Button::Back),
                Some(retry) => Bar::Two(
                    Shown::Live(Button::Back),
                    if *ready {
                        Shown::Live(retry)
                    } else {
                        Shown::Muted(retry)
                    },
                ),
            },
            OnchainStage::Sending { ready, .. } => Bar::One(if *ready {
                Shown::Live(Button::Back)
            } else {
                Shown::Muted(Button::Back)
            }),
            OnchainStage::Sent { .. } => Bar::one(Button::Back),
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match &mut self.stage {
            OnchainStage::Amount { .. }
            | OnchainStage::Confirm { .. }
            | OnchainStage::Failed { .. }
            | OnchainStage::Sent { .. } => None,
            OnchainStage::Sending { spinner, .. } => Some((SEND_SPINNER, spinner)),
        }
    }

    pub(crate) fn same_shown(&self, other: &Self) -> bool {
        match (&self.stage, &other.stage) {
            (OnchainStage::Amount { typed: left }, OnchainStage::Amount { typed: right }) => {
                left == right && self.payee == other.payee
            }
            (
                OnchainStage::Confirm {
                    amount: left_amount,
                    ready: left_ready,
                    ..
                },
                OnchainStage::Confirm {
                    amount: right_amount,
                    ready: right_ready,
                    ..
                },
            ) => {
                left_amount == right_amount
                    && left_ready == right_ready
                    && self.payee == other.payee
            }
            (
                OnchainStage::Failed {
                    failure: left_failure,
                    ready: left_ready,
                    ..
                },
                OnchainStage::Failed {
                    failure: right_failure,
                    ready: right_ready,
                    ..
                },
            ) => left_failure == right_failure && left_ready == right_ready,
            (
                OnchainStage::Sending {
                    order: left_order,
                    ready: left_ready,
                    spinner: left_spinner,
                    ..
                },
                OnchainStage::Sending {
                    order: right_order,
                    ready: right_ready,
                    spinner: right_spinner,
                    ..
                },
            ) => {
                left_order.amount == right_order.amount
                    && left_ready == right_ready
                    && left_spinner == right_spinner
            }
            (left @ OnchainStage::Sent { .. }, right @ OnchainStage::Sent { .. }) => left == right,
            _ => false,
        }
    }

    /// The screen once the send carrying `ticket` ends in `outcome`; any other answer is stale.
    pub(crate) fn sent(
        mut self: Box<Self>,
        outcome: Result<SentPayment, NoSend>,
        ticket: Ticket,
        now: Time,
    ) -> PayScreen {
        if let OnchainStage::Sending {
            order,
            ticket: asked,
            ..
        } = self.stage
            && ticket == asked
        {
            let failed = |failure| OnchainStage::Failed {
                entered_at: now,
                failure,
                order,
                ready: false,
            };
            self.stage = match outcome {
                Err(failure) => failed(failure),
                Ok(SentPayment::Bolt11 { .. }) => failed(NoSend::Unknown),
                Ok(SentPayment::OnChain { amount, fee, txid }) => {
                    OnchainStage::Sent { amount, fee, txid }
                }
            };
        }
        PayScreen::Onchain(self)
    }

    pub(crate) fn ticked(mut self: Box<Self>, now: Time) -> PayScreen {
        match &mut self.stage {
            OnchainStage::Amount { .. } | OnchainStage::Sent { .. } => {}
            OnchainStage::Confirm {
                entered_at, ready, ..
            }
            | OnchainStage::Failed {
                entered_at, ready, ..
            } => *ready = guard_elapsed(*entered_at, now),
            OnchainStage::Sending {
                entered_at,
                ready,
                spinner,
                ..
            } => {
                *ready = guard_elapsed(*entered_at, now);
                *spinner = Spinner::at(now);
            }
        }
        PayScreen::Onchain(self)
    }

    #[inline(never)]
    pub(crate) fn tapped(
        mut self: Box<Self>,
        target: Target,
        now: Time,
        next_ticket: Ticket,
    ) -> PayTap {
        let order = match (target, &self.stage) {
            (
                Target::Button(Button::Back),
                OnchainStage::Amount { .. }
                | OnchainStage::Failed { .. }
                | OnchainStage::Sent { .. },
            )
            | (Target::Button(Button::Cancel), OnchainStage::Confirm { .. }) => {
                return PayTap::Back;
            }
            (
                Target::Button(Button::Back),
                OnchainStage::Sending {
                    entered_at, ready, ..
                },
            ) if *ready && guard_elapsed(*entered_at, now) => return PayTap::Back,
            (Target::Key(key), OnchainStage::Amount { typed }) => {
                self.stage = OnchainStage::Amount {
                    typed: amount_entry::pressed(*typed, key),
                };
                None
            }
            (Target::Button(Button::Next), OnchainStage::Amount { typed: Some(typed) }) => {
                self.stage = confirm(OnchainAmount::Exact(PositiveSats::from(*typed)), now);
                None
            }
            (Target::Button(Button::SendAll), OnchainStage::Amount { .. }) => {
                self.stage = confirm(OnchainAmount::All, now);
                None
            }
            (
                Target::Button(Button::Pay),
                OnchainStage::Confirm {
                    amount,
                    entered_at,
                    ready,
                },
            ) if *ready && guard_elapsed(*entered_at, now) => Some(OnchainOrder {
                amount: *amount,
                duplicate: OnchainDuplicate::Refuse,
                fee_rate: OnchainFeeChoice::Default,
            }),
            (
                Target::Button(button),
                OnchainStage::Failed {
                    entered_at,
                    failure,
                    order,
                    ready,
                },
            ) if *ready && guard_elapsed(*entered_at, now) => amended(*order, *failure, button),
            _ => None,
        };
        let request = order.map(|order| {
            self.stage = OnchainStage::Sending {
                entered_at: now,
                order,
                ready: false,
                spinner: Spinner::at(now),
                ticket: next_ticket,
            };
            Request::SendOnchain {
                amount: order.amount,
                duplicate: order.duplicate,
                epoch: PinEpoch::default(),
                fee_rate: order.fee_rate,
                parse_ticket: self.parse_ticket,
                ticket: next_ticket,
            }
        });
        PayTap::Stay(PayScreen::Onchain(self), request)
    }

    #[inline(never)]
    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match &self.stage {
            OnchainStage::Amount { typed } => {
                amount_entry::draw_with_subtitle(*typed, Some(&self.payee.address), frame);
            }
            OnchainStage::Confirm { amount, .. } => {
                title("Pay on chain", TEXT, frame);
                let mut y = SUBTITLE;
                for line in wrap(&self.payee.address, columns(BODY_FONT, LINE), ADDRESS_ROWS) {
                    text(&line, BODY_FONT, TEXT, y, frame);
                    y += LINE_HEIGHT;
                }
                y = draw_amount(*amount, y + 12, frame);
                let fee = format!("Fee: wallet est. (max {DEFAULT_RATE_LIMIT_SAT_PER_VB} sat/vB)");
                text(&fee, BODY_FONT, MUTED, y, frame);
            }
            OnchainStage::Failed { failure, .. } => {
                body.failure("Payment failed", &failure.to_string(), frame);
            }
            OnchainStage::Sending { order, spinner, .. } => {
                title("Sending", WAIT, frame);
                let _ = draw_amount(order.amount, BODY + 40, frame);
                spinner.draw(SEND_SPINNER, frame);
            }
            OnchainStage::Sent { amount, fee, txid } => {
                title("Sent on chain", GOOD, frame);
                let headline =
                    amount.map_or_else(|| "Amount unknown".to_owned(), |a| a.to_string());
                let font = figure(&headline, TEXT, BODY + 40, frame);
                let mut y = BODY + 40 + font.character_size.height.cast_signed() + 16;
                for line in [
                    fee.to_string(),
                    short_txid(*txid),
                    "Confirming on chain".to_owned(),
                ] {
                    text(&line, BODY_FONT, MUTED, y, frame);
                    y += LINE_HEIGHT;
                }
                body.paragraph(
                    "New channel liquidity waits until confirmed.",
                    MUTED,
                    y + 8,
                    frame,
                );
            }
        }
    }
}

/// The amount's headline at `top`, returning the next free row beneath it.
fn draw_amount(amount: OnchainAmount, top: i32, frame: &mut Frame) -> i32 {
    let headline = match amount {
        OnchainAmount::All => "All available".to_owned(),
        OnchainAmount::Exact(sats) => sats.to_string(),
    };
    let font = figure(&headline, TEXT, top, frame);
    top + font.character_size.height.cast_signed() + 16
}

/// The first and last four hex digits of `txid`, in the reversed order explorers show.
fn short_txid(Txid(mut bytes): Txid) -> String {
    bytes.reverse();
    let [a, b, .., y, z] = bytes;
    format!("Txid {a:02x}{b:02x}...{y:02x}{z:02x}")
}

#[cfg(test)]
mod tests {
    use crate::pin::PinEpoch;
    use core::time::Duration;

    use super::*;
    use crate::amount::Msat;
    use crate::boundary::Answer;
    use crate::keyboard::Key;
    use crate::pay::{CONFIRM_GUARD, CameraFail, NoParse, ParsedDestination};

    const T0: Time = Time(Duration::from_secs(1_765_000_000));
    const LATER: Time = Time(Duration::from_secs(1_765_000_001));

    fn payee(asked: Option<u64>) -> ParsedOnchain {
        ParsedOnchain {
            address: "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg".to_owned(),
            asked: asked.map(Sats),
        }
    }

    fn parsed(asked: Option<u64>) -> (PayScreen, Option<Request>) {
        let parsing = PayScreen::Parsing {
            asked: T0,
            spinner: Spinner::at(T0),
            ticket: Ticket(1),
        };
        parsing.answered(
            Answer::Parsed {
                parsed: Ok(ParsedDestination::OnChain(payee(asked))),
                ticket: Ticket(1),
            },
            T0,
            Ticket(2),
        )
    }

    fn screen(stage: OnchainStage) -> PayScreen {
        PayScreen::Onchain(Box::new(Onchain {
            payee: payee(None),
            parse_ticket: Ticket(1),
            stage,
        }))
    }

    fn tap(screen: PayScreen, button: Button, at: Time) -> (PayScreen, Option<Request>) {
        match screen.tapped(Target::Button(button), at, Ticket(5)) {
            PayTap::Back => panic!("{button:?} went back"),
            PayTap::Stay(screen, request) => (screen, request),
        }
    }

    fn stage(screen: &PayScreen) -> &OnchainStage {
        match screen {
            PayScreen::Onchain(onchain) => &onchain.stage,
            other => panic!("{other:?}"),
        }
    }

    fn rate(sat_per_vb: u64) -> NonZeroU64 {
        NonZeroU64::new(sat_per_vb).expect("positive rate")
    }

    fn sats(amount: u64) -> PositiveSats {
        PositiveSats::new(Sats(amount)).expect("positive amount")
    }

    fn request(order: OnchainOrder) -> Request {
        Request::SendOnchain {
            amount: order.amount,
            duplicate: order.duplicate,
            epoch: PinEpoch::default(),
            fee_rate: order.fee_rate,
            parse_ticket: Ticket(1),
            ticket: Ticket(5),
        }
    }

    const PLAIN: OnchainOrder = OnchainOrder {
        amount: OnchainAmount::All,
        duplicate: OnchainDuplicate::Refuse,
        fee_rate: OnchainFeeChoice::Default,
    };

    #[test]
    fn a_bare_address_takes_a_typed_amount_or_everything_to_confirm() {
        let (amount, asked) = parsed(None);
        assert_eq!(asked, None);
        assert_eq!(stage(&amount), &OnchainStage::Amount { typed: None });
        assert_eq!(
            amount.bar(),
            Bar::Three(
                Shown::Live(Button::Back),
                Shown::Live(Button::SendAll),
                Shown::Muted(Button::Next)
            )
        );

        let (all, asked) = tap(amount.clone(), Button::SendAll, T0);
        assert_eq!(asked, None);
        assert_eq!(stage(&all), &confirm(OnchainAmount::All, T0));

        let PayTap::Stay(typed, None) = amount.tapped(Target::Key(Key::Char('7')), T0, Ticket(5))
        else {
            panic!("a key stays and asks nothing");
        };
        let (exact, asked) = tap(typed, Button::Next, T0);
        assert_eq!(asked, None);
        assert_eq!(stage(&exact), &confirm(OnchainAmount::Exact(sats(7)), T0));
    }

    #[test]
    fn a_qr_amount_opens_confirm_and_a_zero_one_is_refused() {
        let (fixed, request) = parsed(Some(2_000_000_000));
        assert_eq!(request, None);
        assert_eq!(
            stage(&fixed),
            &confirm(OnchainAmount::Exact(sats(2_000_000_000)), T0)
        );
        assert_eq!(
            parsed(Some(0)).0,
            PayScreen::CameraFailed {
                reason: CameraFail::Refused(NoParse::ZeroAmount)
            }
        );
    }

    #[test]
    fn pay_waits_out_the_guard_and_sends_at_the_default_rate_refusing_duplicates() {
        let confirming = screen(confirm(OnchainAmount::All, T0));
        let (early, asked) = tap(confirming, Button::Pay, T0);
        assert_eq!(asked, None);

        let (sending, asked) = tap(early.ticked(LATER), Button::Pay, LATER);
        assert_eq!(asked, Some(request(PLAIN)));
        assert!(matches!(
            stage(&sending),
            OnchainStage::Sending {
                ready: false,
                ticket: Ticket(5),
                ..
            }
        ));
        assert!(matches!(
            sending
                .clone()
                .tapped(Target::Button(Button::Back), LATER, Ticket(6)),
            PayTap::Stay(_, None)
        ));
        let later = Time(LATER.0 + CONFIRM_GUARD);
        assert_eq!(
            sending
                .ticked(later)
                .tapped(Target::Button(Button::Back), later, Ticket(6)),
            PayTap::Back
        );
    }

    #[test]
    fn only_the_sends_own_answer_ends_it() {
        let (sending, _) = tap(
            screen(confirm(OnchainAmount::All, T0)).ticked(LATER),
            Button::Pay,
            LATER,
        );
        let answer = |ticket, outcome| Answer::Sent { outcome, ticket };
        let paid = SentPayment::OnChain {
            amount: Some(Sats(9)),
            fee: SendFee::Unknown,
            txid: Txid([1; 32]),
        };
        let (stale, _) = sending
            .clone()
            .answered(answer(Ticket(4), Ok(paid)), LATER, Ticket(6));
        assert_eq!(stale, sending);

        let (sent, _) = sending
            .clone()
            .answered(answer(Ticket(5), Ok(paid)), LATER, Ticket(6));
        assert_eq!(
            stage(&sent),
            &OnchainStage::Sent {
                amount: Some(Sats(9)),
                fee: SendFee::Unknown,
                txid: Txid([1; 32]),
            }
        );
        assert!(!sent.same_shown(&sending));

        let lightning = SentPayment::Bolt11 {
            amount: Msat(1),
            fee: SendFee::Unknown,
        };
        let (mismatched, _) = sending.answered(answer(Ticket(5), Ok(lightning)), LATER, Ticket(6));
        assert!(matches!(
            stage(&mismatched),
            OnchainStage::Failed {
                failure: NoSend::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn each_failure_offers_only_its_own_retry_which_keeps_the_rest_of_the_order() {
        let named = OnchainOrder {
            fee_rate: OnchainFeeChoice::Named(rate(40)),
            ..PLAIN
        };
        let allowed = OnchainOrder {
            duplicate: OnchainDuplicate::Allow,
            ..PLAIN
        };
        let estimate = rate(50);
        let cases = [
            (
                NoSend::RateOverLimit {
                    estimate_sat_per_vb: estimate,
                    limit_sat_per_vb: rate(25),
                },
                allowed,
                Button::PayRate(estimate),
                OnchainOrder {
                    fee_rate: OnchainFeeChoice::Named(estimate),
                    ..allowed
                },
            ),
            (
                NoSend::RateBelowEstimate {
                    estimate_sat_per_vb: estimate,
                },
                named,
                Button::PayRate(estimate),
                OnchainOrder {
                    fee_rate: OnchainFeeChoice::Named(estimate),
                    ..named
                },
            ),
            (
                NoSend::DuplicateInFlight,
                named,
                Button::SendAnyway,
                OnchainOrder {
                    duplicate: OnchainDuplicate::Allow,
                    ..named
                },
            ),
            (NoSend::LspOffline, named, Button::TryAgain, named),
        ];
        for (failure, order, button, resent) in cases {
            let failed = screen(OnchainStage::Failed {
                entered_at: T0,
                failure,
                order,
                ready: false,
            });
            assert_eq!(
                failed.bar(),
                Bar::Two(Shown::Live(Button::Back), Shown::Muted(button))
            );
            assert_eq!(tap(failed.clone(), button, T0).1, None, "{failure:?}");
            let ready = failed.ticked(LATER);
            for other in [Button::PayRate(rate(49)), Button::Pay] {
                assert_eq!(tap(ready.clone(), other, LATER).1, None, "{failure:?}");
            }
            assert_eq!(
                tap(ready, button, LATER).1,
                Some(request(resent)),
                "{failure:?}"
            );
        }
        let terminal = screen(OnchainStage::Failed {
            entered_at: T0,
            failure: NoSend::OnchainConflicted,
            order: PLAIN,
            ready: true,
        });
        assert_eq!(terminal.bar(), Bar::one(Button::Back));
    }

    #[test]
    fn a_txid_is_cut_from_its_reversed_bytes() {
        let mut bytes = [0; 32];
        bytes[0] = 0x12;
        bytes[1] = 0x34;
        bytes[31] = 0xab;
        bytes[30] = 0xcd;
        assert_eq!(short_txid(Txid(bytes)), "Txid abcd...3412");
    }
}
