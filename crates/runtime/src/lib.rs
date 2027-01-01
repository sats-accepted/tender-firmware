//! Specs 00, 01, 02 and 04: the node's runtime, for any platform that runs the node.

#![forbid(unsafe_code)]

pub mod asks;
pub mod config;
pub mod host;
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::result_large_err,
        reason = "the start's error holds its store's id and URL, past the limit only here"
    )
)]
pub mod node;
pub mod start_mode;
pub mod sweep;
