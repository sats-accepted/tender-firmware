//! Spec 04, Images and The update: hardware-backed SHA-256 through ESP-IDF's mbedTLS port.

use core::ffi::c_int;

use esp_idf_svc::sys::{
    mbedtls_sha256_context, mbedtls_sha256_finish, mbedtls_sha256_free, mbedtls_sha256_init,
    mbedtls_sha256_starts, mbedtls_sha256_update,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("finishing SHA-256 failed with mbedTLS status {code}")]
    Finish { code: c_int },
    #[error("starting SHA-256 failed with mbedTLS status {code}")]
    Start { code: c_int },
    #[error("updating SHA-256 with {len} B failed with mbedTLS status {code}")]
    Update { code: c_int, len: usize },
}

/// A running SHA-256 digest backed by ESP-IDF's hardware SHA peripheral.
pub struct Sha256 {
    ctx: mbedtls_sha256_context,
}

impl Sha256 {
    pub fn with_prefix(bytes: &[u8]) -> Result<Self, Error> {
        let mut this = Self {
            ctx: mbedtls_sha256_context::default(),
        };
        // SAFETY: `this.ctx` is a valid `mbedtls_sha256_context`; `0` selects SHA-256
        // (ESP-IDF v5.5.6 `components/mbedtls/port/sha/core/esp_sha256.c:93-104`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let code = unsafe {
            mbedtls_sha256_init(&raw mut this.ctx);
            mbedtls_sha256_starts(&raw mut this.ctx, 0)
        };
        if code != 0 {
            return Err(Error::Start { code });
        }
        this.update(bytes)?;
        Ok(this)
    }

    pub fn update(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        // SAFETY: `self.ctx` was started; `bytes.as_ptr()` is valid for reads of `bytes.len()`.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let code = unsafe { mbedtls_sha256_update(&raw mut self.ctx, bytes.as_ptr(), bytes.len()) };
        if code != 0 {
            return Err(Error::Update {
                code,
                len: bytes.len(),
            });
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<[u8; 32], Error> {
        let mut digest = [0_u8; 32];
        // SAFETY: `self.ctx` was started for SHA-256 and `digest` holds 32 writable bytes.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let code = unsafe { mbedtls_sha256_finish(&raw mut self.ctx, digest.as_mut_ptr()) };
        if code != 0 {
            return Err(Error::Finish { code });
        }
        Ok(digest)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` was initialised by `mbedtls_sha256_init`.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            mbedtls_sha256_free(&raw mut self.ctx);
        }
    }
}
