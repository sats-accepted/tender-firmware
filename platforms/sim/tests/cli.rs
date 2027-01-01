//! Specs 01 and 05: what the simulator's command line refuses before it starts a board.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    const ENDPOINTS: [(&str, &str); 5] = [
        ("TENDER_FW_ESPLORA_URL", "http://127.0.0.1:3000"),
        ("TENDER_FW_LSP_ADDRESS", "127.0.0.1:9735"),
        (
            "TENDER_FW_LSP_NODE_ID",
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        ),
        ("TENDER_FW_RGS_URL", "http://127.0.0.1:3001"),
        ("TENDER_FW_VSS_URL", "http://127.0.0.1:3002/vss"),
    ];

    /// A state directory that no refusal may create.
    fn state(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("cli-{name}-{}", std::process::id()));
        fs::remove_dir_all(&path).ok();
        path
    }

    /// Runs the simulator to its end with only the endpoints `set`.
    fn run(state: &Path, args: &[&str], set: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tender-fw-sim"));
        for (var, _) in ENDPOINTS {
            command.env_remove(var);
        }
        command
            .args(["--headless", "--state-dir"])
            .arg(state)
            .args(args)
            .envs(set.iter().copied())
            .output()
            .unwrap()
    }

    /// Exit 2 with `said`, no board child started and no state directory taken.
    fn refused(state: &Path, output: &Output, said: &str) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(said), "{stderr}");
        assert!(!stderr.contains("board child"), "{stderr}");
        assert!(!state.exists());
    }

    #[test]
    fn invalid_or_missing_support_email_is_refused() {
        let state = state("support-email");
        let output = run(&state, &["--support-email"], &[]);
        refused(&state, &output, "--support-email takes a value");
        let output = run(&state, &["--support-email", "not-an-email"], &[]);
        refused(&state, &output, "valid ASCII email address");
        let long = format!("{}@example.com", "a".repeat(60));
        let output = run(&state, &["--support-email", &long], &[]);
        refused(&state, &output, "valid ASCII email address");
    }

    #[test]
    fn live_without_an_explicit_network_or_on_mainnet_is_refused() {
        let state = state("network");
        let output = run(&state, &["--live"], &ENDPOINTS);
        refused(&state, &output, "explicit --network");
        let output = run(&state, &["--live", "--network", "bitcoin"], &ENDPOINTS);
        refused(&state, &output, "not \"bitcoin\"");
    }

    #[cfg(not(feature = "live"))]
    #[test]
    fn live_in_a_build_without_it_is_refused() {
        let state = state("feature");
        let output = run(&state, &["--live", "--network", "regtest"], &ENDPOINTS);
        refused(&state, &output, "--features tender-fw-sim/live");
    }

    #[cfg(feature = "live")]
    #[test]
    fn live_with_a_missing_or_invalid_endpoint_is_refused() {
        let state = state("endpoint");
        let args = ["--live", "--network", "regtest"];
        for (var, _) in ENDPOINTS {
            let others: Vec<_> = ENDPOINTS
                .into_iter()
                .filter(|(held, _)| *held != var)
                .collect();
            let output = run(&state, &args, &others);
            refused(&state, &output, &format!("{var} is not set"));
        }
        let mut invalid = ENDPOINTS.to_vec();
        invalid.push(("TENDER_FW_VSS_URL", "ftp://h"));
        let output = run(&state, &args, &invalid);
        refused(&state, &output, "invalid VSS URL");
    }
}
