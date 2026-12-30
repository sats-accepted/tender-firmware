//! Spec 01, Rendering and backer boundary: what ends the running node's wait between polls, an ask
//! from main, a balance read, or the end of a task its loop started.

use core::pin::Pin;
use core::task::{Context, Poll, Waker};

use tender_fw_ui::{ROOM, Unsent};

const _: () = assert!(ROOM == 1, "Waiting has one ask's place");

#[derive(Debug, Eq, PartialEq)]
pub struct Waiting<A> {
    ask: Option<A>,
    closed: bool,
    rung: bool,
}

impl<A> Default for Waiting<A> {
    fn default() -> Self {
        Self {
            ask: None,
            closed: false,
            rung: false,
        }
    }
}

impl<A> Waiting<A> {
    pub fn ask(&mut self, ask: A) -> Result<(), Unsent> {
        if self.closed {
            return Err(Unsent::Closed);
        }
        if self.ask.is_some() {
            return Err(Unsent::Full);
        }
        self.ask = Some(ask);
        Ok(())
    }

    /// Ends the loop's wait without an ask, whose place it leaves free. Rings add up to one.
    pub const fn ring(&mut self) {
        self.rung = true;
    }

    pub const fn ends_wait(&self) -> bool {
        self.rung || self.ask.is_some()
    }

    /// The ask, if any, and every ring so far with it.
    pub const fn take(&mut self) -> Option<A> {
        self.rung = false;
        self.ask.take()
    }

    /// The loop is gone: an ask it did not take is dropped, and later ones are refused.
    pub fn close(&mut self) {
        self.ask = None;
        self.closed = true;
    }
}

/// Empties `slot` once its task has ended, giving the task's output; until then, that end wakes
/// `waker`. A task never passed here ends without a wake.
pub fn take_ended<T, F: Future + Unpin>(
    slot: &mut Option<T>,
    handle: impl FnOnce(&mut T) -> &mut F,
    waker: &Waker,
) -> Option<(T, F::Output)> {
    let task = slot.as_mut()?;
    match Pin::new(handle(task)).poll(&mut Context::from_waker(waker)) {
        Poll::Pending => None,
        // Taken in the same step, as a tokio handle polled again after its output panics.
        Poll::Ready(output) => slot.take().map(|task| (task, output)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::task::Wake;

    use tokio::runtime::Runtime;
    use tokio::sync::oneshot;
    use tokio::task::{AbortHandle, JoinHandle};

    use super::*;

    fn runtime() -> Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
    }

    struct Task(u8, JoinHandle<&'static str>);

    fn ended(slot: &mut Option<Task>, waker: &Waker) -> Option<(u8, &'static str)> {
        take_ended(slot, |task| &mut task.1, waker)
            .map(|(task, output)| (task.0, output.expect("the task did not panic")))
    }

    /// Notes at each wake whether the task had ended by then.
    struct Watch {
        task: AbortHandle,
        wakes: Mutex<Vec<bool>>,
    }

    impl Watch {
        fn of(handle: &JoinHandle<&'static str>) -> Arc<Self> {
            Arc::new(Self {
                task: handle.abort_handle(),
                wakes: Mutex::default(),
            })
        }

        fn wakes(&self) -> Vec<bool> {
            self.wakes.lock().expect("no wake panicked").clone()
        }
    }

    impl Wake for Watch {
        fn wake(self: Arc<Self>) {
            let ended = self.task.is_finished();
            self.wakes.lock().expect("no wake panicked").push(ended);
        }
    }

    #[test]
    fn a_wait_ends_on_an_ask_or_a_ring_and_on_nothing_else() {
        let mut waiting = Waiting::default();
        assert!(!waiting.ends_wait());
        assert_eq!(waiting.ask(1), Ok(()));
        assert!(waiting.ends_wait());
        assert_eq!(waiting.take(), Some(1));
        assert!(!waiting.ends_wait());
        waiting.ring();
        assert!(waiting.ends_wait());
        assert_eq!(waiting.take(), None);
        assert!(!waiting.ends_wait());
    }

    #[test]
    fn rings_add_up_to_one_round_and_come_with_an_ask() {
        let mut waiting = Waiting::default();
        (0..3).for_each(|_| waiting.ring());
        assert_eq!(waiting.ask(1), Ok(()));
        waiting.ring();
        assert_eq!(waiting.take(), Some(1));
        assert!(!waiting.ends_wait(), "four rings and an ask cost one round");
    }

    #[test]
    fn a_ring_takes_no_ask_s_place_and_a_second_ask_is_full() {
        let mut waiting = Waiting::default();
        waiting.ring();
        assert_eq!(waiting.ask(1), Ok(()));
        assert_eq!(waiting.ask(2), Err(Unsent::Full));
        assert_eq!(waiting.take(), Some(1), "the refused ask replaced nothing");
        assert_eq!(waiting.ask(3), Ok(()));
        assert_eq!(waiting.take(), Some(3));
    }

    #[test]
    fn an_ask_to_a_loop_that_is_gone_is_closed_and_not_full() {
        let mut waiting = Waiting::default();
        assert_eq!(waiting.ask(1), Ok(()));
        waiting.close();
        assert_eq!(waiting.ask(2), Err(Unsent::Closed));
        assert_eq!(waiting.take(), None);
    }

    #[test]
    fn a_task_s_end_wakes_once_when_its_output_can_be_taken_and_is_taken_once() {
        let runtime = runtime();
        let (end, ending) = oneshot::channel();
        let handle = runtime.spawn(async move { ending.await.expect("an end") });
        let watch = Watch::of(&handle);
        let waker = Waker::from(Arc::clone(&watch));
        let mut slot = Some(Task(7, handle));
        (0..3).for_each(|_| assert_eq!(ended(&mut slot, &waker), None));
        assert!(slot.is_some(), "a task still running stays");
        end.send("paid").expect("the task waits");
        assert_eq!(watch.wakes(), []);
        runtime.block_on(tokio::task::yield_now());
        assert_eq!(watch.wakes(), [true]);
        assert_eq!(ended(&mut slot, &waker), Some((7, "paid")));
        assert!(slot.is_none());
        assert_eq!(ended(&mut slot, &waker), None);
        assert_eq!(watch.wakes(), [true]);
    }

    #[test]
    fn a_task_that_ended_before_it_was_looked_at_is_taken_at_once() {
        let runtime = runtime();
        let handle = runtime.spawn(async { "expired" });
        runtime.block_on(tokio::task::yield_now());
        assert!(handle.is_finished());
        let mut slot = Some(Task(1, handle));
        assert_eq!(ended(&mut slot, Waker::noop()), Some((1, "expired")));
    }

    /// As a halt does with a receive, then with a follower.
    #[test]
    fn a_task_looked_at_can_still_be_awaited_or_aborted_and_lets_go_of_the_wallet() {
        let runtime = runtime();
        let wallet = Arc::new(());

        let (end, ending) = oneshot::channel();
        let held = Arc::clone(&wallet);
        let receive = runtime.spawn(async move {
            let made = ending.await.expect("an end");
            drop(held);
            made
        });
        let mut receive = Some(Task(1, receive));
        assert_eq!(ended(&mut receive, Waker::noop()), None);
        end.send("recorded").expect("the task waits");
        let Task(_, handle) = receive.expect("still running when looked at");
        assert_eq!(runtime.block_on(handle).ok(), Some("recorded"));

        let held = Arc::clone(&wallet);
        let follow = runtime.spawn(async move {
            core::future::pending::<()>().await;
            drop(held);
            "never"
        });
        let mut follow = Some(Task(2, follow));
        assert_eq!(ended(&mut follow, Waker::noop()), None);
        let Task(_, handle) = follow.expect("still running");
        handle.abort();
        let aborted = runtime.block_on(handle).expect_err("aborted");
        assert!(aborted.is_cancelled());

        assert_eq!(Arc::try_unwrap(wallet), Ok(()));
    }
}
