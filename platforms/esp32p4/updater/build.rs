//! Spec 04, Images: which public key the updater trusts.

use std::env;
use std::path::{Path, PathBuf};
use std::{fs, io};

fn main() -> io::Result<()> {
    embuild::espidf::sysenv::output();
    println!("cargo:rerun-if-env-changed=TENDER_FW_UPDATE_KEY");
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let release = here.join("release-key.der");
    println!("cargo:rerun-if-changed={}", release.display());
    let file = match env::var_os("TENDER_FW_UPDATE_KEY") {
        // A relative path is from the workspace's root.
        Some(key) => here.join("../../..").join(key),
        None if release.exists() => release,
        None => unkeyed()?,
    };
    println!("cargo:rerun-if-changed={}", file.display());
    println!(
        "cargo:rustc-env=TENDER_FW_UPDATE_KEY_FILE={}",
        file.display()
    );
    Ok(())
}

/// An empty file, in place of a key.
fn unkeyed() -> io::Result<PathBuf> {
    let out = env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?;
    let file = Path::new(&out).join("no-key.der");
    fs::write(&file, [])?;
    Ok(file)
}
