//! Spec 04: the pure core of updates.

#![forbid(unsafe_code)]

mod file;
mod image;
mod install;
mod signature;
mod version;

pub use file::{FileError, HEADER, IMAGE_ALIGN, PREFIX, SIGNATURE, check_prefix, image_length};
pub use image::{HEAD, ImageError, ImageProfile, node};
pub use install::{ImageBuffer, Miswritten, SECTOR, erased, keep, rechecked, stage_buffered};
pub use signature::{Key, KeySet, KeySetError, MAX_KEYS, Signed, Untrusted};
pub use version::{Floor, ParseVersionError, Refused, TEXT_MAX, Version, may_install};
