//! Spec 00, Behavior: Rust's allocations in PSRAM, where the graph fits, while
//! ESP-IDF's C components keep their own placement.

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::CStr;

use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::{
    EspError, MALLOC_CAP_8BIT, MALLOC_CAP_SPIRAM, heap_caps_aligned_alloc, heap_caps_free,
    heap_caps_realloc,
};

const CAPS: u32 = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;

/// The alignment every ESP-IDF heap block has, which `heap_caps_realloc` keeps.
const MIN_ALIGN: usize = 4;

/// The global allocator: every Rust allocation from PSRAM, aligned as its layout asks.
pub struct Psram;

// SAFETY: hands out PSRAM blocks of at least the layout's size and alignment, or null, and frees
// only what it handed out.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Psram {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: a layout's alignment is a power of two, as the call requires; at 4 or less
        // ESP-IDF allocates as plain malloc does.
        unsafe { heap_caps_aligned_alloc(layout.align(), layout.size(), CAPS) }.cast()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        // SAFETY: `ptr` came from `alloc`, and heap_caps_free frees aligned blocks too.
        unsafe { heap_caps_free(ptr.cast()) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if layout.align() <= MIN_ALIGN {
            // SAFETY: `ptr` came from `alloc` at an alignment of 4 or less, a plain malloc block
            // that heap_caps_realloc may grow in place.
            return unsafe { heap_caps_realloc(ptr.cast(), new_size, CAPS) }.cast();
        }
        // SAFETY: `realloc`'s contract makes this a valid, nonzero layout of the old alignment.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // SAFETY: `new_layout` has a nonzero size, as `alloc` requires.
        let new = unsafe { self.alloc(new_layout) };
        if !new.is_null() {
            // SAFETY: both blocks are live and distinct, and each holds at least the bytes copied.
            unsafe { core::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size)) };
            // SAFETY: `ptr` came from `alloc` with `layout`, and nothing uses it after this.
            unsafe { self.dealloc(ptr, layout) };
        }
        new
    }
}

/// Has the threads the calling thread starts from now on, and the threads they start, keep their
/// stacks in PSRAM under `name`. A size the spawner passes wins over `stack_size`.
///
/// # Errors
/// ESP-IDF's error when it refuses the pthread configuration.
pub fn spawn_threads_in_psram(name: &'static CStr, stack_size: usize) -> Result<(), EspError> {
    ThreadSpawnConfiguration {
        name: Some(name),
        stack_size,
        inherit: true,
        stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
        ..Default::default()
    }
    .set()
}
