//! Spec 05: the simulator run as `tender-fw-remote-host` finds it, driven over its socket.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    use tender_fw_remote::{Command as Line, Id, ScanChunk, Verb};
    use tender_fw_ui::Point;

    const PATIENCE: Duration = Duration::from_secs(30);

    /// A simulator of this test's own, killed and its state removed on drop.
    struct Sim {
        child: Child,
        state: PathBuf,
    }

    fn simulator(state: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tender-fw-sim"));
        command.arg("--state-dir").arg(state).args([
            "--network",
            "regtest",
            "--headless",
            "--no-sleep",
        ]);
        command
    }

    impl Sim {
        fn start(name: &str, flags: &[&str]) -> Self {
            Self::start_seeded(name, flags, |_| {})
        }

        fn start_seeded(name: &str, flags: &[&str], prepare: impl FnOnce(&Path)) -> Self {
            let state = std::env::temp_dir().join(format!("sim-{name}-{}", std::process::id()));
            fs::remove_dir_all(&state).ok();
            prepare(&state);
            let mut child = simulator(&state)
                .args(flags)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut ready = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            let sim = Self { child, state };
            assert_eq!(
                ready,
                format!(
                    "SIM-READY http=disabled socket={}\n",
                    sim.socket().display()
                )
            );
            sim
        }

        fn socket(&self) -> PathBuf {
            self.state.join("remote.sock")
        }
    }

    impl Drop for Sim {
        fn drop(&mut self) {
            self.child.kill().ok();
            self.child.wait().ok();
            fs::remove_dir_all(&self.state).ok();
        }
    }

    struct Client(BufReader<UnixStream>);

    impl Client {
        fn connect(sim: &Sim) -> Self {
            let stream = UnixStream::connect(sim.socket()).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            Self(BufReader::new(stream))
        }

        fn line(&mut self) -> String {
            let mut line = String::new();
            assert_ne!(self.0.read_line(&mut line).unwrap(), 0, "the socket closed");
            line.trim_end_matches('\n').to_owned()
        }

        /// The next line starting `prefix`, log lines before it skipped.
        fn next(&mut self, prefix: &str) -> String {
            std::iter::repeat_with(|| self.line())
                .find(|line| line.starts_with(prefix))
                .unwrap()
        }

        fn send(&mut self, bytes: &str) {
            self.0.get_mut().write_all(bytes.as_bytes()).unwrap();
        }

        fn command(&mut self, id: u64, verb: Verb) {
            self.send(&format!("{}\n", Line { id: Id(id), verb }));
        }

        fn answer(&mut self) -> String {
            self.next("TENDER-FW-REMOTE ")
        }

        fn shot(&mut self, id: u64) {
            self.command(id, Verb::Shot);
            let begin = self.next("TENDER-FW-FRAME ");
            assert!(
                begin.starts_with(&format!("TENDER-FW-FRAME BEGIN shot-{id} 307200 ")),
                "{begin}"
            );
            self.next("TENDER-FW-FRAME END");
            assert_eq!(self.answer(), format!("TENDER-FW-REMOTE {id} ok"));
        }
    }

    #[test]
    fn a_script_shoots_taps_scans_and_resets_the_board() {
        script(&Sim::start("script", &[]));
    }

    #[test]
    fn a_script_drives_a_supervised_board_the_same() {
        script(&Sim::start("supervised", &["--supervise"]));
    }

    fn script(sim: &Sim) {
        let mut client = Client::connect(sim);
        assert_eq!(client.line(), "SIM-HELLO");
        assert_eq!(Client::connect(sim).line(), "SIM-BUSY");

        client.shot(1);
        client.command(2, Verb::Tap(Point::new(1, 1)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 2 ok");
        client.command(3, Verb::ScanChunk(ScanChunk::new("WIFI:S:net;;").unwrap()));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 3 ok");
        // No camera is open on the first screen.
        client.command(4, Verb::Scan);
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 4 withheld");
        client.send(&format!("{}\n", "x".repeat(600)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE - error length 600");

        client.send("SIM-RESET\n");
        assert!(client.next("rst:").starts_with("rst:0x1 (POWERON)"));
        client.shot(5);

        drop(client);
        let mut again = Client::connect(sim);
        assert_eq!(again.line(), "SIM-HELLO");
        again.shot(6);
    }

    #[test]
    fn a_second_simulator_on_one_state_directory_is_refused() {
        let sim = Sim::start("locked", &[]);
        let second = simulator(&sim.state).output().unwrap();
        assert_eq!(second.status.code(), Some(2));
        let said = String::from_utf8_lossy(&second.stderr);
        assert!(said.contains("sim.lock"), "{said}");
        assert_eq!(Client::connect(&sim).line(), "SIM-HELLO");
    }

    #[test]
    fn halted_support_modal_opens_only_when_support_email_is_configured() {
        let corrupt_seed = |state: &Path| {
            let nvs = state.join("nvs");
            fs::create_dir_all(&nvs).unwrap();
            fs::write(nvs.join("seed0.bin"), [0x02, 0x00, 0x00]).unwrap();
        };

        // Configured build: Support pill and Back work on Halted, Update stays withheld.
        let configured = Sim::start_seeded(
            "halted-support",
            &["--support-email", "support@example.com"],
            corrupt_seed,
        );
        let mut client = Client::connect(&configured);
        assert_eq!(client.line(), "SIM-HELLO");
        client.shot(1);
        client.command(2, Verb::Tap(Point::new(268, 68)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 2 ok");
        client.shot(3);
        client.command(4, Verb::Tap(Point::new(160, 444)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 4 ok");
        // Back on the halted screen, the bottom Update button stays withheld.
        client.command(5, Verb::Tap(Point::new(160, 444)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 5 withheld");
        drop(client);
        drop(configured);

        // Unconfigured (DIY) build: top-right Support position is blank and withheld.
        let diy = Sim::start_seeded("halted-diy", &[], corrupt_seed);
        let mut client = Client::connect(&diy);
        assert_eq!(client.line(), "SIM-HELLO");
        client.shot(1);
        client.command(2, Verb::Tap(Point::new(268, 68)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 2 withheld");
    }
}
