//! Specs 00 and 01: the shell both images link, so nothing here may read the build's secrets.

pub mod display;
pub mod heap;
pub mod psram;
pub mod touch;
pub mod ui;

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;
