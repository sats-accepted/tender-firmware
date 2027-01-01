//! Spec 04, Images: which public key(s) the updater trusts.

use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{fs, io};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn main() -> io::Result<()> {
    embuild::espidf::sysenv::output();
    println!("cargo:rerun-if-env-changed=TENDER_FW_UPDATE_KEY");
    println!("cargo:rerun-if-env-changed=TENDER_FW_UPDATE_KEYS");
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = here.join("../../..");
    let release = here.join("release-key.der");
    println!("cargo:rerun-if-changed={}", release.display());

    let fused = env::var_os("CARGO_FEATURE_FUSED").is_some();
    let single = env::var_os("TENDER_FW_UPDATE_KEY");
    let multi = env::var_os("TENDER_FW_UPDATE_KEYS");
    if single.is_some() && multi.is_some() {
        return Err(invalid(
            "set either TENDER_FW_UPDATE_KEY or TENDER_FW_UPDATE_KEYS, not both",
        ));
    }

    let files: Vec<PathBuf> = if fused {
        if single.is_some() {
            return Err(invalid(
                "fused updater requires TENDER_FW_UPDATE_KEYS with 2 to 3 distinct DER public keys",
            ));
        }
        let list = multi.ok_or_else(|| {
            invalid("fused updater requires TENDER_FW_UPDATE_KEYS (never falls back to release-key.der)")
        })?;
        let text = list
            .into_string()
            .map_err(|_| invalid("TENDER_FW_UPDATE_KEYS must be valid UTF-8"))?;
        let parsed: Vec<PathBuf> = text
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| root.join(entry))
            .collect();
        if parsed.len() < 2 {
            return Err(invalid(
                "fused updater requires 2 to 3 distinct SLH-DSA-SHA2-128s public keys in TENDER_FW_UPDATE_KEYS",
            ));
        }
        parsed
    } else if let Some(list) = multi {
        let text = list
            .into_string()
            .map_err(|_| invalid("TENDER_FW_UPDATE_KEYS must be valid UTF-8"))?;
        let parsed: Vec<PathBuf> = text
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| root.join(entry))
            .collect();
        if parsed.is_empty() {
            return Err(invalid(
                "TENDER_FW_UPDATE_KEYS must name 1 to 3 DER public key files",
            ));
        }
        parsed
    } else if let Some(key) = single {
        vec![root.join(key)]
    } else if release.exists() {
        vec![release]
    } else {
        Vec::new()
    };

    let mut generated = String::from("const KEY_DERS: &[&[u8]] = &[\n");
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let path = file
            .to_str()
            .ok_or_else(|| invalid("update public key path must be valid UTF-8"))?;
        let _ = writeln!(generated, "    include_bytes!({path:?}),");
    }
    generated.push_str("];\n");

    let out = env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?;
    fs::write(Path::new(&out).join("update_keys.rs"), generated)
}
