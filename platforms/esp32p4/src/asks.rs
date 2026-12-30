//! Specs 01 and 04, Rendering and backer boundary, and The update: how main and the node's tasks
//! end the wait of the node's loop.

use core::task::Waker;
use core::time::Duration;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::Wake;

use tender_fw_boot::asks::Waiting;
use tender_fw_ui::Unsent;

struct Line<A> {
    ready: Condvar,
    waiting: Mutex<Waiting<A>>,
}

impl<A> Line<A> {
    fn waiting(&self) -> MutexGuard<'_, Waiting<A>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<A: Send + 'static> Wake for Line<A> {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.waiting().ring();
        self.ready.notify_one();
    }
}

/// Main's end.
pub struct Asker<A>(Arc<Line<A>>);

impl<A> Asker<A> {
    /// Never waits for the loop.
    pub fn ask(&self, ask: A) -> Result<(), Unsent> {
        self.0.waiting().ask(ask)?;
        self.0.ready.notify_one();
        Ok(())
    }

    /// Ends the loop's wait without taking a queue slot.
    pub fn wake(&self) {
        self.0.waiting().ring();
        self.0.ready.notify_one();
    }
}

/// The loop's end.
pub struct Asks<A>(Arc<Line<A>>);

impl<A: Send + 'static> Asks<A> {
    /// The next ask, or `None` once `within` has passed or [`Asks::waker`] has ended the wait.
    pub fn next(&self, within: Duration) -> Option<A> {
        let (mut waiting, _) = self
            .0
            .ready
            .wait_timeout_while(self.0.waiting(), within, |waiting| !waiting.ends_wait())
            .unwrap_or_else(PoisonError::into_inner);
        waiting.take()
    }

    /// Ends the wait under way, or else the next one.
    pub fn waker(&self) -> Waker {
        Waker::from(Arc::clone(&self.0))
    }
}

impl<A> Drop for Asks<A> {
    fn drop(&mut self) {
        self.0.waiting().close();
    }
}

pub fn line<A>() -> (Asker<A>, Asks<A>) {
    let line = Arc::new(Line {
        ready: Condvar::new(),
        waiting: Mutex::default(),
    });
    (Asker(Arc::clone(&line)), Asks(line))
}
