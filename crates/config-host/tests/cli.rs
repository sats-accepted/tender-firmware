//! Spec 00, Config partition: the program's image reads back, and a missing variable writes none.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml's test allowance does not reach helpers"
)]

use std::path::PathBuf;
use std::process::{Command, Output};

use tender_fw_config::{Config, Endpoints, Network, PARTITION_SIZE, decode};

const NODE_ID: &str = "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const VARS: [(&str, &str); 5] = [
    ("TENDER_FW_VSS_URL", "http://v/vss"),
    ("TENDER_FW_ESPLORA_URL", "http://e"),
    ("TENDER_FW_RGS_URL", "http://r"),
    ("TENDER_FW_LSP_NODE_ID", NODE_ID),
    ("TENDER_FW_LSP_ADDRESS", "l:9735"),
];

fn out(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_file(&path);
    path
}

fn run(out: &PathBuf, vars: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tender-fw-config-host"))
        .env_clear()
        .envs(vars.iter().copied())
        .args(["--network", "regtest", "--out"])
        .arg(out)
        .args(args)
        .output()
        .expect("the program runs")
}

#[test]
fn writes_an_image_that_decodes_with_flags_over_variables() {
    let path = out("round-trip.bin");
    let output = run(&path, &VARS, &["--rgs-url", "https://other"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let image = std::fs::read(&path).expect("the image");
    assert_eq!(image.len(), PARTITION_SIZE);
    let expected = Config::new(
        Network::Regtest,
        Endpoints {
            vss_url: "http://v/vss",
            esplora_url: "http://e",
            rgs_url: "https://other",
            lsp_node_id: NODE_ID,
            lsp_address: "l:9735",
        },
    );
    assert_eq!(decode(&image).ok(), expected.ok());
}

#[test]
fn a_missing_or_empty_variable_is_named_and_nothing_is_written() {
    for (index, (var, _)) in VARS.iter().enumerate() {
        let mut absent = VARS.to_vec();
        absent.remove(index);
        let mut empty = VARS;
        if let Some(entry) = empty.get_mut(index) {
            entry.1 = "";
        }
        for vars in [absent.as_slice(), &empty] {
            let path = out("missing.bin");
            let output = run(&path, vars, &[]);
            assert_eq!(output.status.code(), Some(1));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(&format!("nor {var} is set")), "{stderr}");
            assert!(!path.exists());
        }
    }
}

#[test]
fn an_invalid_value_is_refused_without_echoing_it() {
    let path = out("invalid.bin");
    let output = run(&path, &VARS, &["--vss-url", "http://user:secret@v"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("error: invalid VSS URL: it has an @"),
        "{stderr}"
    );
    assert!(!stderr.contains("secret"), "{stderr}");
    assert!(!path.exists());
}
