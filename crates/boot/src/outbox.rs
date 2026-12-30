//! Spec 01, Screens: the invoice answers the node holds until they cross to the screen, for the
//! latest ticket only, and the bound on invoice followers abandoned lately.

use std::time::Duration;

use tender_fw_ui::{NoInvoice, Ticket, Unsent};

/// The most answers the outbox holds for one ticket: the invoice, then how it ended.
const ROOM: usize = 2;

/// Answers for the latest ticket asked for, oldest first, waiting to cross a boundary that may be
/// full.
#[derive(Debug, Eq, PartialEq)]
pub struct Outbox<A> {
    latest: Option<Ticket>,
    entries: Vec<A>,
}

impl<A> Default for Outbox<A> {
    fn default() -> Self {
        Self {
            latest: None,
            entries: Vec::with_capacity(ROOM),
        }
    }
}

/// What became of an answer offered to the outbox.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Offered {
    Held,
    /// A later ticket was asked for, so the answer is dropped.
    Superseded,
}

/// The outbox already holds `ROOM` answers for the ticket.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{ROOM} answers already wait for ticket {}, the most there can be", ticket.0)]
pub struct Overfull {
    pub ticket: Ticket,
}

/// What became of the answer at the head when it was sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sent {
    /// The other end has stopped: nothing it holds can cross any more.
    Closed,
    /// The boundary was full: the answer waits for the next try.
    Full,
    Queued,
}

impl From<Result<(), Unsent>> for Sent {
    fn from(sent: Result<(), Unsent>) -> Self {
        match sent {
            Err(Unsent::Closed) => Self::Closed,
            Err(Unsent::Full) => Self::Full,
            Ok(()) => Self::Queued,
        }
    }
}

impl<A> Outbox<A> {
    /// A request took `ticket`: the answers held for any other ticket are dropped.
    pub fn supersede(&mut self, ticket: Ticket) {
        if self.latest != Some(ticket) {
            self.entries.clear();
            self.latest = Some(ticket);
        }
    }

    /// Holds `answer` behind those already held for `ticket`, if it is the latest.
    pub fn offer(&mut self, ticket: Ticket, answer: A) -> Result<Offered, Overfull> {
        if self.latest != Some(ticket) {
            return Ok(Offered::Superseded);
        }
        if self.entries.len() >= ROOM {
            return Err(Overfull { ticket });
        }
        self.entries.push(answer);
        Ok(Offered::Held)
    }

    /// The answer to send next, if any.
    pub fn head(&self) -> Option<&A> {
        self.entries.first()
    }

    /// The outbox once the head was sent: dropped once queued, kept while the boundary is full,
    /// and everything dropped once the other end has stopped.
    pub fn sent(&mut self, sent: Sent) {
        match sent {
            Sent::Closed => self.entries.clear(),
            Sent::Full => {}
            Sent::Queued => {
                if !self.entries.is_empty() {
                    self.entries.remove(0);
                }
            }
        }
    }

    /// Drops every answer held, keeping the latest ticket.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Sends the head, unless `halted` names a cause: then everything held is dropped unsent.
    pub fn flush_unless_halted<C>(
        &mut self,
        halted: impl FnOnce() -> Option<C>,
        send: impl FnOnce(&A) -> Sent,
    ) -> Result<(), C> {
        if let Some(cause) = halted() {
            self.clear();
            return Err(cause);
        }
        if let Some(head) = self.head() {
            let outcome = send(head);
            self.sent(outcome);
        }
        Ok(())
    }
}

/// Abandoning this many running followers within [`ABANDONED_TTL`] refuses new invoices.
pub const ABANDONED_MAX: usize = 16;

/// How long an abandoned follower's blocking lookup is taken to hold its thread.
pub const ABANDONED_TTL: Duration = Duration::from_secs(300);

/// What the invoice follower being replaced was doing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Follower {
    Ended,
    Running,
}

/// When each follower lately abandoned while still running was stopped, as time since a fixed
/// monotonic origin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Abandoned([Option<Duration>; ABANDONED_MAX]);

impl Abandoned {
    /// Why a request at `now` gets no invoice, while [`ABANDONED_MAX`] abandonments are each
    /// younger than [`ABANDONED_TTL`].
    #[must_use]
    pub fn refusal(&self, now: Duration) -> Option<NoInvoice> {
        self.0
            .iter()
            .all(|at| at.is_some_and(|at| now.saturating_sub(at) < ABANDONED_TTL))
            .then_some(NoInvoice::TooMany)
    }

    /// Records the replacing of `follower` at `now`: only a running one is abandoned.
    pub fn replace(&mut self, follower: Follower, now: Duration) {
        match follower {
            Follower::Ended => {}
            // Overwriting the oldest loses nothing: `refusal` depends on the newest ones only.
            Follower::Running => {
                if let Some(oldest) = self.0.iter_mut().min() {
                    *oldest = Some(now);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(tickets: &[u32]) -> Outbox<&'static str> {
        tickets
            .iter()
            .fold(Outbox::default(), |mut outbox, &ticket| {
                outbox.supersede(Ticket(ticket));
                outbox
            })
    }

    #[test]
    fn a_full_slot_keeps_the_head_until_queued() {
        let mut outbox = held(&[3]);
        assert_eq!(outbox.offer(Ticket(3), "invoice"), Ok(Offered::Held));
        assert_eq!(outbox.offer(Ticket(3), "end"), Ok(Offered::Held));
        assert_eq!(
            outbox.offer(Ticket(3), "third"),
            Err(Overfull { ticket: Ticket(3) })
        );
        (0..5).for_each(|_| {
            outbox.sent(Sent::Full);
            assert_eq!(outbox.head(), Some(&"invoice"));
        });
        outbox.sent(Sent::Queued);
        assert_eq!(outbox.head(), Some(&"end"));
        outbox.sent(Sent::Queued);
        assert_eq!(outbox.head(), None);
        outbox.sent(Sent::Queued);
        assert_eq!(outbox.head(), None);
    }

    #[test]
    fn the_terminal_answer_waits_behind_the_invoice_answer() {
        for full in [0, 1, 5] {
            let mut outbox = held(&[3]);
            assert_eq!(outbox.offer(Ticket(3), "invoice"), Ok(Offered::Held));
            assert_eq!(outbox.offer(Ticket(3), "end"), Ok(Offered::Held));
            let sends =
                (0..full)
                    .map(|_| Sent::Full)
                    .chain([Sent::Queued, Sent::Full, Sent::Queued]);
            let crossed: Vec<_> = sends
                .filter_map(|sent| {
                    let head = outbox.head().copied();
                    outbox.sent(sent);
                    head.filter(|_| sent == Sent::Queued)
                })
                .collect();
            assert_eq!(crossed, ["invoice", "end"], "full {full} times first");
        }
    }

    #[test]
    fn closed_clears_and_stops_retries() {
        let mut outbox = held(&[0]);
        assert_eq!(outbox.offer(Ticket(0), "invoice"), Ok(Offered::Held));
        assert_eq!(outbox.offer(Ticket(0), "end"), Ok(Offered::Held));
        outbox.sent(Sent::Closed);
        assert_eq!(outbox.head(), None);
    }

    #[test]
    fn a_fail_stop_drops_the_retained_answer_unsent() {
        let mut outbox = held(&[3]);
        assert_eq!(outbox.offer(Ticket(3), "sent"), Ok(Offered::Held));
        assert_eq!(
            outbox.flush_unless_halted(|| None::<&str>, |_| Sent::Full),
            Ok(())
        );
        assert_eq!(outbox.head(), Some(&"sent"));
        let mut calls = 0;
        assert_eq!(
            outbox.flush_unless_halted(
                || Some("fail-stop"),
                |_| {
                    calls += 1;
                    Sent::Queued
                }
            ),
            Err("fail-stop")
        );
        assert_eq!(calls, 0);
        assert_eq!(outbox.head(), None);
    }

    #[test]
    fn a_retained_answer_survives_a_handoff_to_a_second_flush_loop_unless_fail_stopped() {
        fn first_loop(outbox: &mut Outbox<&'static str>) {
            assert_eq!(outbox.offer(Ticket(3), "not serving"), Ok(Offered::Held));
            assert_eq!(
                outbox.flush_unless_halted(|| None::<()>, |_| Sent::Full),
                Ok(())
            );
        }
        fn second_loop(
            outbox: &mut Outbox<&'static str>,
            fail_stopped: bool,
        ) -> (Result<(), ()>, Vec<&'static str>) {
            let mut crossed = Vec::new();
            let result = outbox.flush_unless_halted(
                || fail_stopped.then_some(()),
                |answer| {
                    crossed.push(*answer);
                    Sent::Queued
                },
            );
            (result, crossed)
        }
        for (fail_stopped, expected_result, expected_crossed) in [
            (false, Ok(()), vec!["not serving"]),
            (true, Err(()), vec![]),
        ] {
            let mut outbox = held(&[3]);
            first_loop(&mut outbox);
            assert_eq!(
                second_loop(&mut outbox, fail_stopped),
                (expected_result, expected_crossed)
            );
            assert_eq!(outbox.head(), None);
        }
    }

    #[test]
    fn a_newer_ticket_supersedes_the_old_entries() {
        let mut outbox = held(&[u32::MAX]);
        assert_eq!(outbox.offer(Ticket(u32::MAX), "old"), Ok(Offered::Held));
        outbox.supersede(Ticket(u32::MAX).next());
        assert_eq!(outbox.head(), None);
        assert_eq!(
            outbox.offer(Ticket(u32::MAX), "late"),
            Ok(Offered::Superseded)
        );
        assert_eq!(outbox.offer(Ticket(0), "new"), Ok(Offered::Held));
        outbox.supersede(Ticket(0));
        assert_eq!(
            outbox.head(),
            Some(&"new"),
            "the same ticket again keeps it"
        );
        assert_eq!(
            held(&[]).offer(Ticket(0), "unasked"),
            Ok(Offered::Superseded)
        );
    }

    fn abandoned(times: impl IntoIterator<Item = u64>) -> Abandoned {
        times
            .into_iter()
            .fold(Abandoned::default(), |mut abandoned, secs| {
                abandoned.replace(Follower::Running, Duration::from_secs(secs));
                abandoned
            })
    }

    fn refusal_at(abandoned: &Abandoned, secs: u64) -> Option<NoInvoice> {
        abandoned.refusal(Duration::from_secs(secs))
    }

    #[test]
    fn the_17th_request_after_16_abandonments_within_300_s_is_too_many() {
        let fifteen = abandoned(0..15);
        assert_eq!(refusal_at(&fifteen, 15), None);
        let sixteen = abandoned(0..16);
        assert_eq!(refusal_at(&sixteen, 16), Some(NoInvoice::TooMany));
    }

    #[test]
    fn an_abandonment_is_reclaimed_at_exactly_300_s() {
        let full = abandoned([10; ABANDONED_MAX]);
        assert_eq!(refusal_at(&full, 10), Some(NoInvoice::TooMany));
        assert_eq!(refusal_at(&full, 309), Some(NoInvoice::TooMany));
        assert_eq!(
            full.refusal(Duration::from_secs(310) - Duration::from_nanos(1)),
            Some(NoInvoice::TooMany)
        );
        assert_eq!(refusal_at(&full, 310), None);
    }

    #[test]
    fn slots_are_reclaimed_one_at_a_time_oldest_first() {
        let full = abandoned(0..16);
        assert_eq!(refusal_at(&full, 299), Some(NoInvoice::TooMany));
        assert_eq!(refusal_at(&full, 300), None);
        let mut again = full;
        again.replace(Follower::Running, Duration::from_secs(300));
        assert_eq!(refusal_at(&again, 300), Some(NoInvoice::TooMany));
        assert_eq!(refusal_at(&again, 301), None);
    }

    #[test]
    fn past_the_bound_the_newest_16_are_kept() {
        let over = abandoned(0..40);
        assert_eq!(refusal_at(&over, 323), Some(NoInvoice::TooMany));
        assert_eq!(refusal_at(&over, 324), None);
    }

    #[test]
    fn replacing_ended_followers_never_refuses_an_invoice() {
        let ended = (0..200).fold(Abandoned::default(), |mut abandoned, secs| {
            let now = Duration::from_secs(secs);
            assert_eq!(abandoned.refusal(now), None);
            abandoned.replace(Follower::Ended, now);
            abandoned
        });
        assert_eq!(ended, Abandoned::default());
    }

    #[test]
    fn a_time_before_an_abandonment_counts_it_as_fresh() {
        assert_eq!(
            refusal_at(&abandoned([1_000; ABANDONED_MAX]), 0),
            Some(NoInvoice::TooMany)
        );
    }

    #[test]
    fn a_send_maps_to_what_became_of_it() {
        assert_eq!(Sent::from(Ok(())), Sent::Queued);
        assert_eq!(Sent::from(Err(Unsent::Full)), Sent::Full);
        assert_eq!(Sent::from(Err(Unsent::Closed)), Sent::Closed);
    }
}
