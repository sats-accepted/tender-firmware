//! Spec 00, Behaviour: the least stack the node's threads have had free.

use core::fmt;
use core::num::NonZeroU32;
use core::sync::atomic::{AtomicU32, Ordering};

/// What a thread's figure holds until it is first measured.
const UNMEASURED: u32 = u32::MAX;
/// Sentinel timestamp for a [`SampleGate`] that has not admitted a caller yet.
const UNSET: u32 = u32::MAX;

/// The threads whose stacks the node reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Thread {
    Freshness,
    Main,
    Node,
    /// All of tokio's threads, worker and blocking.
    Tokio,
    Ui,
}

impl Thread {
    /// In the line's order.
    const ALL: [Self; 5] = [
        Self::Freshness,
        Self::Main,
        Self::Node,
        Self::Tokio,
        Self::Ui,
    ];
}

impl fmt::Display for Thread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Freshness => "freshness",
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
    freshness: AtomicU32,
    main: AtomicU32,
    node: AtomicU32,
    tokio: AtomicU32,
    ui: AtomicU32,
}

impl LowWater {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            freshness: AtomicU32::new(UNMEASURED),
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
            Thread::Freshness => &self.freshness,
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

/// Lock-free gate that admits at most one caller every `period_secs` seconds.
#[derive(Debug)]
pub struct SampleGate {
    last: AtomicU32,
    period_secs: NonZeroU32,
}

impl SampleGate {
    #[must_use]
    pub const fn new(period_secs: NonZeroU32) -> Self {
        Self {
            last: AtomicU32::new(UNSET),
            period_secs,
        }
    }

    /// True for the single caller that advances the gate at `now_secs` (monotonic seconds).
    pub fn claim(&self, now_secs: u32) -> bool {
        let stamp = now_secs.min(UNSET - 1);
        let last = self.last.load(Ordering::Relaxed);
        let due = last == UNSET || stamp.saturating_sub(last) >= self.period_secs.get();
        due && self
            .last
            .compare_exchange(last, stamp, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }
}

#[derive(Debug)]
pub struct SampleGates {
    freshness: SampleGate,
    main: SampleGate,
    node: SampleGate,
    tokio: SampleGate,
    ui: SampleGate,
}

impl SampleGates {
    #[must_use]
    pub const fn new(period_secs: NonZeroU32) -> Self {
        Self {
            freshness: SampleGate::new(period_secs),
            main: SampleGate::new(period_secs),
            node: SampleGate::new(period_secs),
            tokio: SampleGate::new(period_secs),
            ui: SampleGate::new(period_secs),
        }
    }

    pub fn claim(&self, thread: Thread, now_secs: u32) -> bool {
        self.of(thread).claim(now_secs)
    }

    const fn of(&self, thread: Thread) -> &SampleGate {
        match thread {
            Thread::Freshness => &self.freshness,
            Thread::Main => &self.main,
            Thread::Node => &self.node,
            Thread::Tokio => &self.tokio,
            Thread::Ui => &self.ui,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(thread: Thread) -> u32 {
        match thread {
            Thread::Freshness => 5,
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
            "least stack free: freshness unmeasured of 5 B, \
             main unmeasured of 1 B, node unmeasured of 2 B, \
             tokio unmeasured of 3 B, ui unmeasured of 4 B"
        );
    }

    #[test]
    fn a_line_gives_each_thread_the_least_it_has_recorded() {
        let low = LowWater::new();
        for (thread, free) in [
            (Thread::Freshness, 40),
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
            "least stack free: freshness 40 of 5 B, main 9140 of 1 B, node 20 of 2 B, tokio 30 of 3 B, ui 0 of 4 B"
        );
    }

    #[test]
    fn sample_gate_admits_first_call_then_throttles_until_period_elapses() {
        let gate = SampleGate::new(NonZeroU32::new(60).expect("non-zero"));
        assert!(gate.claim(0), "initial sample at boot must run immediately");
        assert!(!gate.claim(0));
        assert!(!gate.claim(1));
        assert!(!gate.claim(59));
        assert!(gate.claim(60));
        assert!(!gate.claim(60));
        assert!(
            !gate.claim(59),
            "backward timestamp must not underflow or claim"
        );
        assert!(!gate.claim(119));
        assert!(gate.claim(120));
    }

    #[test]
    fn sample_gate_clamps_u32_max_without_reentering_unset() {
        let gate = SampleGate::new(NonZeroU32::new(60).expect("non-zero"));
        assert!(gate.claim(u32::MAX));
        assert!(
            !gate.claim(u32::MAX),
            "u32::MAX must not store the UNSET sentinel"
        );
    }

    #[test]
    fn sample_gates_throttle_each_thread_independently() {
        let gates = SampleGates::new(NonZeroU32::new(60).expect("non-zero"));
        let main_samples = (0..1_200_u32)
            .filter(|&tick| gates.claim(Thread::Main, tick / 10))
            .count();
        assert_eq!(main_samples, 2);

        let ui_samples = (0..960_u32)
            .filter(|&redraw| gates.claim(Thread::Ui, redraw / 8))
            .count();
        assert_eq!(ui_samples, 2);

        let tokio_samples = (0..1_000_u32)
            .filter(|_| gates.claim(Thread::Tokio, 0))
            .count();
        assert_eq!(tokio_samples, 1);
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "multi-threaded contention test verifying SampleGate::claim exclusivity"
    )]
    #[test]
    fn concurrent_claims_at_the_same_timestamp_admit_exactly_one_caller() {
        use std::sync::{Arc, Barrier};

        const THREADS: usize = 8;
        let gate = Arc::new(SampleGate::new(NonZeroU32::new(60).expect("non-zero")));
        for now_secs in [0_u32, 60, 120, 180] {
            let barrier = Arc::new(Barrier::new(THREADS));
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let gate = Arc::clone(&gate);
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        usize::from(gate.claim(now_secs))
                    })
                })
                .collect();
            let winners: usize = handles
                .into_iter()
                .map(|h| h.join().expect("worker joined"))
                .sum();
            assert_eq!(winners, 1, "exactly one thread must claim at t={now_secs}");
        }
    }
}
