//! Spec 00, Config partition: which Ed25519 public key(s) a fused node trusts for `TENDERCF` v2.

use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{fs, io};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn main() -> io::Result<()> {
    embuild::espidf::sysenv::output();
    println!("cargo:rerun-if-env-changed=TENDER_FW_CONFIG_KEY");
    println!("cargo:rerun-if-env-changed=TENDER_FW_CONFIG_KEYS");
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = here.join("../..");

    let single = env::var_os("TENDER_FW_CONFIG_KEY");
    let multi = env::var_os("TENDER_FW_CONFIG_KEYS");
    if single.is_some() && multi.is_some() {
        return Err(invalid(
            "set either TENDER_FW_CONFIG_KEY or TENDER_FW_CONFIG_KEYS, not both",
        ));
    }

    let files: Vec<PathBuf> = if let Some(list) = multi {
        let text = list
            .into_string()
            .map_err(|_| invalid("TENDER_FW_CONFIG_KEYS must be valid UTF-8"))?;
        let parsed: Vec<PathBuf> = text
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| root.join(entry))
            .collect();
        if parsed.is_empty() {
            return Err(invalid(
                "TENDER_FW_CONFIG_KEYS must name 1 to 3 Ed25519 SPKI DER public key files",
            ));
        }
        parsed
    } else if let Some(key) = single {
        vec![root.join(key)]
    } else {
        Vec::new()
    };

    let mut generated = String::from("const CONFIG_KEY_DERS: &[&[u8]] = &[\n");
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let path = file
            .to_str()
            .ok_or_else(|| invalid("config public key path must be valid UTF-8"))?;
        let _ = writeln!(generated, "    include_bytes!({path:?}),");
    }
    generated.push_str("];\n");

    let out = env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?;
    fs::write(Path::new(&out).join("config_keys.rs"), generated)
}
