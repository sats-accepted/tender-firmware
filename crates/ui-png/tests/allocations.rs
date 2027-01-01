//! Spec 01, Rendering and backer boundary: heap allocations of the UI's hot paths stay capped.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::error::Error;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tender_fw_ui::{Frame, Frames, Model, Rendered, Time, draw, render, samples};

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    // Per thread: the test harness's own thread allocates while a test runs.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
}

struct Counting;

fn count() {
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

#[expect(unsafe_code, reason = "GlobalAlloc trait requires unsafe impl")]
// SAFETY: every method forwards its arguments unchanged to `System`; `count` never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System` with this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: `ptr` came from `System` with this `layout`, and the caller bounds `new_size`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Allocations and reallocations `work` makes on this thread.
fn allocations<T>(work: impl FnOnce() -> T) -> (usize, T) {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.set(true);
    let result = black_box(work());
    COUNTING.set(false);
    (ALLOCATIONS.load(Ordering::Relaxed) - before, result)
}

/// A first draw into a new frame, whose QR cache is empty, then a redraw into the same one.
fn cold_and_warm(model: &Model) -> (usize, usize) {
    // The process-wide font atlas fills here, outside the counts.
    draw(model, &mut Frame::new());
    let mut frame = Frame::new();
    let (cold, ()) = allocations(|| draw(model, &mut frame));
    let (warm, ()) = allocations(|| draw(model, &mut frame));
    (cold, warm)
}

// The only test in this binary, so nothing else fills the font atlas or counts alongside it.
#[test]
fn ui_hot_paths_stay_within_allocation_ceilings() -> Result<(), Box<dyn Error>> {
    let all = samples();
    let find = |name: &str| {
        all.iter()
            .find(|sample| sample.name == name)
            .map(|sample| &sample.model)
            .ok_or_else(|| format!("sample {name:?} is missing from tender_fw_ui::samples"))
    };

    let starting = find("status-starting")?;
    let mut sent = Frame::new();
    let mut drawn = Frame::new();
    draw(&starting.clone().ticked(Time(Duration::ZERO)), &mut sent);
    draw(starting, &mut drawn);
    let model = starting.clone();
    let (spinner, changed) = allocations(|| {
        let next = model.ticked(Time(Duration::from_millis(125)));
        draw(&next, &mut drawn);
        drawn.changed(&sent)
    });
    assert!(changed.is_some(), "the spinner tick changed no pixels");

    let step0 = starting.clone().ticked(Time(Duration::ZERO));
    let step1 = starting.clone().ticked(Time(Duration::from_millis(125)));
    let mut frames = Frames::default();
    let _ = render(&mut frames, None, &step0, false, |_| false);
    let (patched, sends) = allocations(|| {
        matches!(
            render(&mut frames, Some(&step0), &step1, false, |_| false),
            Rendered::Redrawn(Some(_))
        )
    });
    assert!(sends, "the patched spinner tick sent nothing");

    let (receive_cold, receive_warm) = cold_and_warm(find("receive")?);
    let (invoice_cold, invoice_warm) = cold_and_warm(find("invoice-jit")?);
    let (support_cold, support_warm) = cold_and_warm(find("support-halted-qr")?);
    let (_, running) = cold_and_warm(find("status-running")?);
    let (_, merchant) = cold_and_warm(find("status-merchant-ready")?);
    let (_, activity) = cold_and_warm(find("activity-list")?);
    let (_, networks) = cold_and_warm(find("setup-networks")?);

    let measured = [
        ("spinner-tick-patched/status-starting", patched, 2),
        ("spinner-tick-full/status-starting", spinner, 2),
        ("draw-cold/receive", receive_cold, 38),
        ("draw-warm/receive", receive_warm, 5),
        ("draw-cold/invoice-jit", invoice_cold, 62),
        ("draw-warm/invoice-jit", invoice_warm, 6),
        ("draw-cold/support-halted-qr", support_cold, 44),
        ("draw-warm/support-halted-qr", support_warm, 6),
        ("draw/status-running", running, 12),
        ("draw/status-merchant-ready", merchant, 12),
        ("draw/activity-list", activity, 17),
        ("draw/setup-networks", networks, 14),
    ];
    for (name, count, ceiling) in measured {
        println!("{name}: {count} allocations (ceiling {ceiling})");
    }
    let over: Vec<_> = measured
        .into_iter()
        .filter(|(_, count, ceiling)| count > ceiling)
        .collect();
    assert!(over.is_empty(), "(path, allocations, ceiling): {over:?}");
    Ok(())
}
