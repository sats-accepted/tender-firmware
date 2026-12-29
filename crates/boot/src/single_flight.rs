//! Spec 00: at most one run of a kind at a time, the newest request waiting behind it.

/// The request waiting for the run under way to end. Whether one is under way is the caller's to
/// say, as it holds the task.
#[derive(Debug, Eq, PartialEq)]
pub struct SingleFlight<Req> {
    pending: Option<Req>,
}

impl<Req> Default for SingleFlight<Req> {
    fn default() -> Self {
        Self { pending: None }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Submit<Req> {
    Queued,
    Start(Req),
}

#[derive(Debug, Eq, PartialEq)]
pub enum Complete<Req> {
    Deliver,
    /// The result is stale: start this instead.
    StartNext(Req),
}

impl<Req> SingleFlight<Req> {
    /// Starts `req` if nothing is `running`, else holds it in place of any request already held.
    pub fn submit(&mut self, running: bool, req: Req) -> Submit<Req> {
        if running {
            self.pending = Some(req);
            Submit::Queued
        } else {
            self.pending = None;
            Submit::Start(req)
        }
    }

    pub fn complete(&mut self) -> Complete<Req> {
        self.pending
            .take()
            .map_or(Complete::Deliver, Complete::StartNext)
    }

    /// Drops the held request, for a newer one that starts no run.
    pub fn clear_pending(&mut self) {
        self.pending = None;
    }
}

/// Takes ended runs until none is left to take or one is delivered, so a run `start` began that
/// has already ended is taken in the same pass. `halted` is asked before anything else is done
/// with an ended run.
pub fn collect_latest<S, Req, T, C>(
    flight: &mut SingleFlight<Req>,
    state: &mut S,
    mut take: impl FnMut(&mut S) -> Option<T>,
    mut halted: impl FnMut(&T) -> Option<C>,
    mut start: impl FnMut(&mut S, Req),
    deliver: impl FnOnce(&mut S, T) -> Result<(), C>,
) -> Result<(), C> {
    while let Some(ended) = take(state) {
        if let Some(cause) = halted(&ended) {
            return Err(cause);
        }
        match flight.complete() {
            Complete::Deliver => return deliver(state, ended),
            Complete::StartNext(next) => start(state, next),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use emlit_ui::Ticket;
    use proptest::prelude::*;

    use super::*;
    use crate::outbox::{Offered, Outbox};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct Req {
        id: u32,
        /// Ends before it is first looked at.
        immediate: bool,
    }

    #[derive(Clone, Copy, Debug)]
    struct Run {
        req: Req,
        ended: bool,
    }

    /// The caller's side: `live` holds every run started and not yet taken.
    #[derive(Debug, Default)]
    struct Model {
        live: Vec<Run>,
        most: usize,
        started: Vec<u32>,
        delivered: Vec<u32>,
    }

    impl Model {
        fn start(&mut self, req: Req) {
            self.live.push(Run {
                req,
                ended: req.immediate,
            });
            self.most = self.most.max(self.live.len());
            self.started.push(req.id);
        }

        fn end(&mut self) {
            self.live.iter_mut().for_each(|run| run.ended = true);
        }
    }

    fn ask(flight: &mut SingleFlight<Req>, model: &mut Model, req: Req) {
        match flight.submit(!model.live.is_empty(), req) {
            Submit::Queued => {}
            Submit::Start(req) => model.start(req),
        }
    }

    fn collect(flight: &mut SingleFlight<Req>, model: &mut Model) {
        let collected = collect_latest(
            flight,
            model,
            |model| {
                let at = model.live.iter().position(|run| run.ended)?;
                Some(model.live.remove(at))
            },
            |_| None::<()>,
            Model::start,
            |model, run| {
                model.delivered.push(run.req.id);
                Ok(())
            },
        );
        assert_eq!(collected, Ok(()));
    }

    fn slow(id: u32) -> Req {
        Req {
            id,
            immediate: false,
        }
    }

    #[test]
    fn a_burst_runs_only_the_first_and_the_latest() {
        let mut flight = SingleFlight::default();
        let mut model = Model::default();
        (1..=5).for_each(|id| ask(&mut flight, &mut model, slow(id)));
        model.end();
        collect(&mut flight, &mut model);
        assert_eq!(model.delivered, [] as [u32; 0], "the first result is stale");
        model.end();
        collect(&mut flight, &mut model);
        assert_eq!(model.started, [1, 5]);
        assert_eq!(model.delivered, [5]);
        assert_eq!(model.most, 1);
    }

    #[test]
    fn a_next_run_that_ended_at_once_is_delivered_in_the_same_pass() {
        let mut flight = SingleFlight::default();
        let mut model = Model::default();
        ask(&mut flight, &mut model, slow(1));
        ask(
            &mut flight,
            &mut model,
            Req {
                id: 2,
                immediate: true,
            },
        );
        model.end();
        collect(&mut flight, &mut model);
        assert_eq!(model.delivered, [2]);
        assert!(model.live.is_empty());
    }

    #[test]
    fn submitting_while_idle_drops_a_request_left_held() {
        let mut flight = SingleFlight::default();
        assert_eq!(flight.submit(true, 1), Submit::Queued);
        assert_eq!(flight.submit(false, 2), Submit::Start(2));
        assert_eq!(flight.complete(), Complete::Deliver);
    }

    #[test]
    fn a_next_request_that_starts_nothing_ends_the_pass() {
        let mut flight = SingleFlight::default();
        assert_eq!(flight.submit(true, 2), Submit::Queued);
        let mut ended = Some(1);
        let mut refused = Vec::new();
        let collected = collect_latest(
            &mut flight,
            &mut refused,
            |_| ended.take(),
            |_| None::<()>,
            Vec::push,
            |_, stale| panic!("delivered {stale}"),
        );
        assert_eq!(collected, Ok(()));
        assert_eq!(refused, [2]);
    }

    #[test]
    fn a_halt_neither_delivers_nor_starts_the_held_request() {
        for held in [None, Some(2)] {
            let mut flight = SingleFlight { pending: held };
            let mut ended = Some(1);
            let collected = collect_latest(
                &mut flight,
                &mut (),
                |()| ended.take(),
                |_| Some("fail-stop"),
                |(), next| panic!("started {next}"),
                |(), stale| panic!("delivered {stale}"),
            );
            assert_eq!(collected, Err("fail-stop"));
            assert_eq!(flight.pending, held);
        }
    }

    #[test]
    fn a_refused_request_drops_the_held_one_and_the_stale_result_never_crosses() {
        let mut flight = SingleFlight::default();
        let mut pages = Outbox::default();
        let mut running = None;

        pages.supersede(Ticket(1));
        assert_eq!(flight.submit(false, Ticket(1)), Submit::Start(Ticket(1)));
        running.replace(Ticket(1));
        pages.supersede(Ticket(2));
        assert_eq!(flight.submit(true, Ticket(2)), Submit::Queued);
        pages.supersede(Ticket(3));
        flight.clear_pending();
        assert_eq!(pages.offer(Ticket(3), "invalid cursor"), Ok(Offered::Held));

        let collected = collect_latest(
            &mut flight,
            &mut pages,
            |_| running.take(),
            |_| None::<()>,
            |_, next| panic!("started ticket {}", next.0),
            |pages, ticket| {
                assert_eq!(pages.offer(ticket, "stale page"), Ok(Offered::Superseded));
                Ok(())
            },
        );
        assert_eq!(collected, Ok(()));
        assert_eq!(pages.head(), Some(&"invalid cursor"));
    }

    #[derive(Clone, Copy, Debug)]
    enum Op {
        Collect,
        End,
        Submit { immediate: bool },
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            Just(Op::Collect),
            Just(Op::End),
            any::<bool>().prop_map(|immediate| Op::Submit { immediate }),
        ]
    }

    proptest! {
        #[test]
        fn one_run_at_a_time_and_the_latest_request_is_always_delivered(
            ops in prop::collection::vec(op(), 0..64),
        ) {
            let mut flight = SingleFlight::default();
            let mut model = Model::default();
            let latest = ops.into_iter().fold(None, |latest, op| match op {
                Op::Collect => {
                    let before = model.delivered.len();
                    collect(&mut flight, &mut model);
                    assert!(model.delivered[before..].iter().all(|&id| Some(id) == latest));
                    latest
                }
                Op::End => {
                    model.end();
                    latest
                }
                Op::Submit { immediate } => {
                    let id = latest.map_or(0, |id| id + 1);
                    ask(&mut flight, &mut model, Req { id, immediate });
                    Some(id)
                }
            });
            for _ in 0..2 {
                model.end();
                collect(&mut flight, &mut model);
            }
            prop_assert!(model.most <= 1);
            prop_assert!(model.live.is_empty());
            prop_assert_eq!(model.delivered.last().copied(), latest);
        }
    }
}
