//! Spec 04: the pure core of updates.

#![forbid(unsafe_code)]

mod version;

pub use version::{Floor, ParseVersionError, TEXT_MAX, Version};
