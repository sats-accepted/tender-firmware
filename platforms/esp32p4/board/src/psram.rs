//! Spec 00, Behaviour and Boundaries & constraints: Rust's allocations and the node's thread stacks
//! in PSRAM; ESP-IDF's C components keep their own placement.

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::CStr;

use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::{
    EspError, MALLOC_CAP_8BIT, MALLOC_CAP_SPIRAM, heap_caps_aligned_alloc, heap_caps_free,
    heap_caps_realloc,
};

const CAPS: u32 = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;

/// 256 KiB, the stack of an unsized thread (spec 00, Boundaries & constraints).
const UNSIZED_STACK: &CStr = c"262144";

/// ESP-IDF's default block alignment, at or below which an aligned allocation is a plain one
/// (v5.5.2 `components/heap/heap_caps_base.c:101`).
const MIN_ALIGN: usize = 4;

/// Takes every Rust allocation from PSRAM.
pub(crate) struct Psram;

// SAFETY: hands out PSRAM blocks of at least the layout's size and alignment, or null, and frees
// only what it handed out.
#[expect(unsafe_code, reason = "GlobalAlloc is an unsafe trait")]
unsafe impl GlobalAlloc for Psram {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: a layout's alignment is a power of two, as the call requires.
        unsafe { heap_caps_aligned_alloc(layout.align(), layout.size(), CAPS) }.cast()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        // SAFETY: `ptr` came from `alloc`, and heap_caps_free frees aligned blocks too.
        unsafe { heap_caps_free(ptr.cast()) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if layout.align() <= MIN_ALIGN {
            // SAFETY: `ptr` came from `alloc` at an alignment of `MIN_ALIGN` or less, a plain
            // block that heap_caps_realloc may grow in place.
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

/// Must run before the first thread spawned without a size: std reads the size once, at that
/// spawn (spec 00, External evidence).
pub fn size_unsized_threads() -> Result<(), std::io::Error> {
    // SAFETY: two NUL-terminated strings; no other task reads or writes the environment yet.
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    let status =
        unsafe { esp_idf_svc::sys::setenv(c"RUST_MIN_STACK".as_ptr(), UNSIZED_STACK.as_ptr(), 1) };
    match status {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Has the threads the calling thread starts from now on, and the threads they start, keep their
/// stacks in PSRAM under `name`, sized by std, not this configuration (spec 00, External evidence).
pub fn spawn_threads_in_psram(name: &'static CStr) -> Result<(), EspError> {
    ThreadSpawnConfiguration {
        name: Some(name),
        inherit: true,
        stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
        ..Default::default()
    }
    .set()
}
