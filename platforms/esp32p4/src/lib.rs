//! Specs 00, 01 and 04: the shell both images link, so nothing here may read the build's secrets.

pub mod description;
pub mod display;
pub mod heap;
pub mod psram;
pub mod touch;
pub mod trial;
pub mod ui;

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;
