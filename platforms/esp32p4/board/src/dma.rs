//! Specs 01 and 04: 64-byte-aligned internal DMA-capable byte buffers.

use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use esp_idf_svc::sys::{
    MALLOC_CAP_DMA, MALLOC_CAP_INTERNAL, heap_caps_aligned_alloc, heap_caps_free,
};

/// ESP32-P4 L1 cache line and DMA alignment (ESP-IDF v5.5.6
/// `components/esp_system/port/soc/esp32p4/Kconfig.cache:43-45`).
const ALIGN: usize = 64;
const CAPS: u32 = MALLOC_CAP_INTERNAL | MALLOC_CAP_DMA;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("allocating {len} B of {ALIGN}-byte-aligned internal DMA RAM failed")]
    OutOfMemory { len: usize },
    #[error("DMA buffer length must be non-zero")]
    ZeroLength,
}

/// An owned, zero-initialised, `ALIGN`-byte-aligned buffer in internal DMA-capable RAM.
pub struct DmaBuf {
    len: usize,
    ptr: NonNull<u8>,
}

impl DmaBuf {
    pub fn zeroed(len: usize) -> Result<Self, Error> {
        if len == 0 {
            return Err(Error::ZeroLength);
        }
        if len > usize::try_from(isize::MAX).unwrap_or(usize::MAX) {
            return Err(Error::OutOfMemory { len });
        }
        // SAFETY: `ALIGN` is a non-zero power of two and `len > 0` (`heap_caps.c:484-507`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let raw = unsafe { heap_caps_aligned_alloc(ALIGN, len, CAPS) };
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or(Error::OutOfMemory { len })?;
        // SAFETY: `ptr` is valid for writes of `len` bytes from `heap_caps_aligned_alloc`.
        #[expect(
            unsafe_code,
            reason = "initialising memory from heap_caps_aligned_alloc"
        )]
        unsafe {
            ptr.as_ptr().write_bytes(0, len);
        }
        Ok(Self { len, ptr })
    }

    pub(crate) fn leak(self) -> &'static mut [u8] {
        let this = ManuallyDrop::new(self);
        // SAFETY: `this` is never dropped, `this.ptr` owns `this.len` (<= `isize::MAX`)
        // initialised bytes, and no other reference aliases it.
        #[expect(
            unsafe_code,
            reason = "exposing a leaked heap_caps_aligned_alloc slice"
        )]
        unsafe {
            core::slice::from_raw_parts_mut(this.ptr.as_ptr(), this.len)
        }
    }
}

impl Deref for DmaBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.len` (<= `isize::MAX`) initialised bytes owned by `self`.
        #[expect(unsafe_code, reason = "exposing a heap_caps_aligned_alloc slice")]
        unsafe {
            core::slice::from_raw_parts(self.ptr.as_ptr(), self.len)
        }
    }
}

impl DerefMut for DmaBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` points to `self.len` (<= `isize::MAX`) initialised bytes exclusively owned by `self`.
        #[expect(unsafe_code, reason = "exposing a heap_caps_aligned_alloc slice")]
        unsafe {
            core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len)
        }
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` came from `heap_caps_aligned_alloc`, which `heap_caps_free` frees
        // (ESP-IDF v5.5.6 `heap_caps.c:557-560`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            heap_caps_free(self.ptr.as_ptr().cast());
        }
    }
}
