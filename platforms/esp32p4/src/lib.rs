//! Specs 00, 01, 04, 05 and 06: the shell both of this package's images link, so nothing here may read the build's secrets.

#[cfg(all(feature = "fused", any(feature = "remote", feature = "regtest")))]
compile_error!("the fused release profile forbids the remote and regtest features (spec 05)");

mod camera;
pub mod heap;
#[cfg(feature = "remote")]
pub mod remote;
pub mod trial;
pub mod ui;
