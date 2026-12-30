//! Spec 01, Screens: the invoice answers the node holds until they cross to the screen, for the
//! latest ticket only, and the count of invoices made this boot.

use tender_fw_ui::{INVOICES_PER_BOOT, NoInvoice, Ticket, Unsent};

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

/// Invoices made this boot, in memory, so a reset starts the count over (spec 01, Failure modes).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Issued(u8);

impl Issued {
    /// Why a request now gets no invoice, once [`INVOICES_PER_BOOT`] were made.
    #[must_use]
    pub const fn refusal(self) -> Option<NoInvoice> {
        if self.0 < INVOICES_PER_BOOT {
            None
        } else {
            Some(NoInvoice::TooMany)
        }
    }

    /// The count once a receive returned `made`: only an invoice made counts.
    #[must_use]
    pub const fn after<T, E>(self, made: &Result<T, E>) -> Self {
        match made {
            Ok(_) => Self(self.0.saturating_add(1)),
            Err(_) => self,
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

    #[test]
    fn the_request_after_16_successes_is_too_many_and_refusals_do_not_count() {
        let made: Result<(), ()> = Ok(());
        let refused: Result<(), ()> = Err(());
        let issued = (0..INVOICES_PER_BOOT - 1).fold(Issued::default(), |issued, _| {
            assert_eq!(issued.refusal(), None);
            issued.after(&made).after(&refused)
        });
        assert_eq!(issued.refusal(), None);
        let issued = issued.after(&made);
        assert_eq!(issued.refusal(), Some(NoInvoice::TooMany));
        assert_eq!(issued.after(&made).refusal(), Some(NoInvoice::TooMany));
        assert_eq!(Issued(u8::MAX).after(&made), Issued(u8::MAX));
    }

    #[test]
    fn a_send_maps_to_what_became_of_it() {
        assert_eq!(Sent::from(Ok(())), Sent::Queued);
        assert_eq!(Sent::from(Err(Unsent::Full)), Sent::Full);
        assert_eq!(Sent::from(Err(Unsent::Closed)), Sent::Closed);
    }
}
