//! Specs 00 and 01: the firmware's shell shared by the node's image and the UI-only image. Spec
//! 00's PSRAM allocator and heap reporting, and spec 01's panel, touch controller and UI loop.
//! Nothing here reads the build's secrets.

pub mod display;
pub mod heap;
pub mod psram;
pub mod touch;
pub mod ui;

#[global_allocator]
static ALLOCATOR: psram::Psram = psram::Psram;
