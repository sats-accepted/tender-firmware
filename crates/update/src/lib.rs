//! Spec 04: the pure core of updates.

#![forbid(unsafe_code)]

mod file;
mod image;
mod install;
mod signature;
mod version;

pub use file::{FileError, HEADER, PREFIX, SIGNATURE, check_prefix, image_length};
pub use image::{HEAD, ImageError, node};
pub use install::{Miswritten, SECTOR, erased, keep, rechecked};
pub use signature::{Key, Signed, Untrusted};
pub use version::{Floor, ParseVersionError, Refused, TEXT_MAX, Version, may_install};
