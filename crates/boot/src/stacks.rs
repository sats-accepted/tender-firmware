//! Spec 00, Behaviour: the least stack the node's threads have had free.

use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

/// What a thread's figure holds until it is first measured.
const UNMEASURED: u32 = u32::MAX;

/// The threads whose stacks the node reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Thread {
    Main,
    Node,
    /// All of tokio's threads, worker and blocking.
    Tokio,
    Ui,
}

impl Thread {
    /// In the line's order.
    const ALL: [Self; 4] = [Self::Main, Self::Node, Self::Tokio, Self::Ui];
}

impl fmt::Display for Thread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Main => "main",
            Self::Node => "node",
            Self::Tokio => "tokio",
            Self::Ui => "ui",
        })
    }
}

/// In bytes, the least free stack recorded for each [`Thread`].
#[derive(Debug)]
pub struct LowWater {
    main: AtomicU32,
    node: AtomicU32,
    tokio: AtomicU32,
    ui: AtomicU32,
}

impl LowWater {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            main: AtomicU32::new(UNMEASURED),
            node: AtomicU32::new(UNMEASURED),
            tokio: AtomicU32::new(UNMEASURED),
            ui: AtomicU32::new(UNMEASURED),
        }
    }

    /// Keeps the lesser of `free` and what `thread` has.
    pub fn record(&self, thread: Thread, free: u32) {
        self.of(thread).fetch_min(free, Ordering::Relaxed);
    }

    /// Each thread's least free stack and, from `size`, its stack's size, both in bytes.
    pub fn line(&self, size: impl Fn(Thread) -> u32) -> String {
        let each = Thread::ALL.map(|thread| match self.of(thread).load(Ordering::Relaxed) {
            UNMEASURED => format!("{thread} unmeasured of {} B", size(thread)),
            free => format!("{thread} {free} of {} B", size(thread)),
        });
        format!("least stack free: {}", each.join(", "))
    }

    const fn of(&self, thread: Thread) -> &AtomicU32 {
        match thread {
            Thread::Main => &self.main,
            Thread::Node => &self.node,
            Thread::Tokio => &self.tokio,
            Thread::Ui => &self.ui,
        }
    }
}

impl Default for LowWater {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(thread: Thread) -> u32 {
        match thread {
            Thread::Main => 1,
            Thread::Node => 2,
            Thread::Tokio => 3,
            Thread::Ui => 4,
        }
    }

    #[test]
    fn a_line_gives_every_thread_its_size_before_any_is_measured() {
        assert_eq!(
            LowWater::new().line(size),
            "least stack free: main unmeasured of 1 B, node unmeasured of 2 B, \
             tokio unmeasured of 3 B, ui unmeasured of 4 B"
        );
    }

    #[test]
    fn a_line_gives_each_thread_the_least_it_has_recorded() {
        let low = LowWater::new();
        for (thread, free) in [
            (Thread::Main, 9_200),
            (Thread::Main, 9_140),
            (Thread::Main, 9_500),
            (Thread::Node, 20),
            (Thread::Tokio, 30),
            (Thread::Ui, 0),
        ] {
            low.record(thread, free);
        }
        assert_eq!(
            low.line(size),
            "least stack free: main 9140 of 1 B, node 20 of 2 B, tokio 30 of 3 B, ui 0 of 4 B"
        );
    }
}
