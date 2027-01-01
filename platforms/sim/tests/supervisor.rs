//! Specs 01 and 05: the supervised simulator's restarts, crashes and deaths, with this test binary
//! as the supervisor and as its board child, so that a child can be made to fail.

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal, kill_process, test_kill_process};
    use tender_fw_remote::{Answer, Ask, Command as Line, Id, ScanChunk, Verb};
    #[cfg(feature = "live")]
    use tender_fw_runtime::host::RuntimeHost;
    use tender_fw_sim::link::{ToChild, ToParent};
    #[cfg(feature = "live")]
    use tender_fw_sim::live::SimHost;
    use tender_fw_sim::nvs::{LockError, StateDir};
    use tender_fw_sim::{Config, Error, child, supervisor};
    use tender_fw_ui::{Frame, HEIGHT, Network, Point, WIDTH};
    #[cfg(feature = "live")]
    use tender_node::VssLeaseLost;

    const PATIENCE: Duration = Duration::from_secs(30);
    const ROLE: &str = "SIM_TEST_ROLE";
    const STATE: &str = "SIM_TEST_STATE";
    /// How the board child behaves: `farewell`, `noisy`, `refuse`, `restart` or `run`.
    const BOARD: &str = "SIM_TEST_BOARD";
    const FRESH: &str = "SIM_TEST_FRESH";

    fn config(state: PathBuf) -> Config {
        Config {
            state_dir: state,
            network: Network::Regtest,
            pin_policy: tender_fw_pin::PinPolicy::Optional,
            live: false,
            fresh: std::env::var_os(FRESH).is_some(),
            no_sleep: true,
            http: Some(0),
            support_email: None,
        }
    }

    /// This test binary running only the test `role`.
    fn as_role(role: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([&format!("tests::{role}"), "--exact", "--nocapture", "-q"])
            .env(ROLE, role);
        command
    }

    /// The state directory, in the process started to play `role` and no other.
    fn playing(role: &str) -> Option<PathBuf> {
        (std::env::var(ROLE).ok()? == role).then(|| std::env::var_os(STATE).unwrap().into())
    }

    #[test]
    fn supervisor_parent() {
        let Some(state) = playing("supervisor_parent") else {
            return;
        };
        let Err(error) = supervisor::run(&config(state), || as_role("board_child"));
        eprintln!("{error}");
        std::process::exit(if matches!(error, Error::Refused) {
            2
        } else {
            1
        });
    }

    /// A frame no two neighbours of which match, so its dump far outruns the socket and the queue.
    fn checkerboard() -> Frame {
        let pixels: Vec<u16> = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| if (x + y) % 2 == 0 { u16::MAX } else { 0 }))
            .collect();
        Frame::try_from(pixels).unwrap()
    }

    #[test]
    fn board_child() {
        let Some(state) = playing("board_child") else {
            return;
        };
        match std::env::var(BOARD).unwrap().as_str() {
            "refuse" => {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(state.join("starts"))
                    .unwrap()
                    .write_all(b"start\n")
                    .unwrap();
                std::process::exit(2);
            }
            // Asks for one restart, as the board's own reboot does, then behaves.
            "restart" if !state.join("restarted").exists() => {
                fs::write(state.join("restarted"), []).unwrap();
                let link = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
                UnixStream::from(link)
                    .write_all(&ToParent::Restart.encode())
                    .unwrap();
                std::thread::sleep(PATIENCE);
            }
            // Answers one shot, `farewell` with a restart too, then behaves.
            board @ ("farewell" | "noisy") if !state.join("answered").exists() => {
                fs::write(state.join("answered"), []).unwrap();
                let link = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
                let mut link = UnixStream::from(link);
                let ToChild::Ask(Ask::Shot { id, .. }) = ToChild::read(&mut link).unwrap() else {
                    panic!("not a shot");
                };
                let answer = Answer::Shot {
                    id,
                    frame: checkerboard(),
                };
                let message = ToParent::Answer {
                    answer,
                    then_reboot: board == "farewell",
                };
                link.write_all(&message.encode()).unwrap();
                std::thread::sleep(PATIENCE);
            }
            "farewell" | "noisy" | "restart" | "run" => {
                let pid = std::process::id();
                std::thread::spawn(move || {
                    // Off until the child's logger is in place.
                    while log::max_level() == log::LevelFilter::Off {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    log::info!("booted {pid}");
                    loop {
                        log::info!("alive {pid}");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                });
                let panic = state.join("panic");
                std::thread::spawn(move || {
                    while fs::remove_file(&panic).is_err() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    panic!("injected");
                });
                #[cfg(feature = "live")]
                lose_lease_on(state.join("lease_lost"));
                let Err(error) = child::run(&config(state));
                panic!("{error}");
            }
            other => panic!("no board {other:?}"),
        }
    }

    /// Calls the live host's lease callback, off the main thread as the store does, once `asked`
    /// exists.
    #[cfg(feature = "live")]
    fn lose_lease_on(asked: PathBuf) {
        std::thread::spawn(move || {
            while fs::remove_file(&asked).is_err() {
                std::thread::sleep(Duration::from_millis(10));
            }
            SimHost.on_lease_lost(VssLeaseLost { lease_epoch: 7 });
        });
    }

    /// A state directory of this test's own, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sup-{name}-{}", std::process::id()));
            fs::remove_dir_all(&path).ok();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn parent(state: &Path, board: &str) -> Command {
        let mut command = as_role("supervisor_parent");
        command
            .env(STATE, state)
            .env(BOARD, board)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// A supervisor, killed on drop, its children going with it.
    struct Sim {
        parent: Child,
        said: Receiver<String>,
        viewer: String,
        _stdout: BufReader<std::process::ChildStdout>,
    }

    impl Sim {
        fn start(mut command: Command) -> Self {
            let mut parent = command.spawn().unwrap();
            let stderr = BufReader::new(parent.stderr.take().unwrap());
            let (line, said) = mpsc::channel();
            std::thread::spawn(move || {
                stderr
                    .lines()
                    .map_while(Result::ok)
                    .try_for_each(|found| line.send(found))
            });
            let mut stdout = BufReader::new(parent.stdout.take().unwrap());
            // libtest writes on the same stream, and may leave its own line unfinished.
            let ready = std::iter::repeat_with(|| {
                let mut read = String::new();
                assert_ne!(stdout.read_line(&mut read).unwrap(), 0, "never ready");
                read
            })
            .find(|read| read.contains("SIM-READY "))
            .unwrap();
            let viewer = ready
                .split_once("http=http://")
                .and_then(|(_, rest)| rest.split_once(' '))
                .map(|(address, _)| address.to_owned())
                .unwrap();
            Self {
                parent,
                said,
                viewer,
                _stdout: stdout,
            }
        }

        /// The next line on standard error holding `part`.
        fn said(&self, part: &str) -> String {
            std::iter::repeat_with(|| self.said.recv_timeout(PATIENCE).unwrap())
                .find(|line| line.contains(part))
                .unwrap()
        }

        /// The process of the next child started.
        fn started(&self) -> Pid {
            let line = self.said(" (sim) board child ");
            let pid = line
                .split_whitespace()
                .find_map(|word| word.parse().ok())
                .and_then(Pid::from_raw);
            assert!(line.ends_with(" started"), "{line}");
            pid.unwrap()
        }
    }

    impl Drop for Sim {
        fn drop(&mut self) {
            self.parent.kill().ok();
            self.parent.wait().ok();
        }
    }

    struct Client(BufReader<UnixStream>);

    impl Client {
        fn connect(state: &Path) -> Self {
            let stream = UnixStream::connect(state.join("remote.sock")).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            let mut client = Self(BufReader::new(stream));
            assert_eq!(client.line(), "SIM-HELLO");
            client
        }

        fn line(&mut self) -> String {
            let mut line = String::new();
            assert_ne!(self.0.read_line(&mut line).unwrap(), 0, "the socket closed");
            line.trim_end_matches('\n').to_owned()
        }

        /// The lines up to and with the next one `wanted`.
        fn through(&mut self, wanted: impl Fn(&str) -> bool) -> Vec<String> {
            let deadline = Instant::now() + PATIENCE;
            let mut lines = Vec::new();
            while !lines.last().is_some_and(|line: &String| wanted(line)) {
                assert!(Instant::now() < deadline, "never found");
                lines.push(self.line());
            }
            lines
        }

        fn alive(&mut self, child: Pid) {
            let line = format!("alive {}", child.as_raw_nonzero());
            self.through(|found| found.ends_with(&line));
        }

        fn banner(&mut self) {
            self.through(|line| line.starts_with("rst:0x1 (POWERON)"));
        }

        fn send(&mut self, bytes: &str) {
            self.0.get_mut().write_all(bytes.as_bytes()).unwrap();
        }

        fn command(&mut self, id: u64, verb: Verb) {
            self.send(&format!("{}\n", Line { id: Id(id), verb }));
        }

        fn answer(&mut self) -> String {
            self.through(|line| line.starts_with("TENDER-FW-REMOTE "))
                .pop()
                .unwrap()
        }

        fn shot(&mut self, id: u64) {
            self.command(id, Verb::Shot);
            let begin = format!("TENDER-FW-FRAME BEGIN shot-{id} 307200 ");
            self.through(|line| line.starts_with(&begin));
            self.through(|line| line.starts_with("TENDER-FW-FRAME END"));
            assert_eq!(self.answer(), format!("TENDER-FW-REMOTE {id} ok"));
        }
    }

    fn gone(pid: Pid) -> bool {
        test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
    }

    fn eventually(what: &str, holds: impl Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !holds() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_reset_reaps_the_child_before_the_banner_and_boots_another() {
        let scratch = Scratch::new("reset");
        let sim = Sim::start(parent(&scratch.0, "run"));
        let first = sim.started();
        let mut client = Client::connect(&scratch.0);
        client.alive(first);
        client.shot(1);
        client.command(2, Verb::Tap(Point::new(1, 1)));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 2 ok");
        client.command(3, Verb::ScanChunk(ScanChunk::new("WIFI:S:net;;").unwrap()));
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 3 ok");
        client.command(4, Verb::Scan);
        assert_eq!(client.answer(), "TENDER-FW-REMOTE 4 withheld");

        client.send("SIM-RESET\n");
        client.banner();
        assert!(gone(first));
        let second = sim.started();
        assert_ne!(first, second);
        let stale = format!("alive {}", first.as_raw_nonzero());
        let current = format!("alive {}", second.as_raw_nonzero());
        let after = client.through(|line| line.ends_with(&current));
        assert!(
            !after.iter().any(|line| line.ends_with(&stale)),
            "{after:?}"
        );
        client.shot(5);
    }

    #[test]
    fn a_reset_writes_the_banner_before_anything_of_the_next_board() {
        let scratch = Scratch::new("order");
        let sim = Sim::start(parent(&scratch.0, "run"));
        let first = sim.started();
        let mut client = Client::connect(&scratch.0);
        client.alive(first);

        client.send("SIM-RESET\n");
        let before = client.through(|line| line.starts_with("rst:0x1 (POWERON)"));
        let second = sim.started();
        let started = format!("board child {} started", second.as_raw_nonzero());
        let booted = format!("booted {}", second.as_raw_nonzero());
        assert!(
            !before
                .iter()
                .any(|line| line.ends_with(&started) || line.ends_with(&booted)),
            "{before:?}"
        );
        client.through(|line| line.ends_with(&started));
        client.through(|line| line.ends_with(&booted));
    }

    #[test]
    fn an_answer_that_restarts_is_written_whole_before_the_banner() {
        let scratch = Scratch::new("farewell");
        let sim = Sim::start(parent(&scratch.0, "farewell"));
        sim.started();
        let mut client = Client::connect(&scratch.0);
        client.command(7, Verb::Shot);
        // Unread, the frame holds the remote thread long enough for a next board to talk over it.
        std::thread::sleep(Duration::from_millis(500));

        let before = client.through(|line| line.starts_with("rst:0x1 (POWERON)"));
        let tail: Vec<_> = before.iter().rev().skip(1).take(2).collect();
        assert_eq!(
            tail,
            ["TENDER-FW-REMOTE 7 ok", "TENDER-FW-FRAME END"],
            "the reply does not lead into the banner"
        );
        assert!(
            before
                .iter()
                .rev()
                .skip(1)
                .all(|line| line.starts_with("TENDER-FW-")),
            "the next board talked over the reply"
        );
        client.alive(sim.started());
    }

    #[test]
    fn a_reboot_during_a_reply_writes_the_banner_after_it() {
        let scratch = Scratch::new("midreply");
        let sim = Sim::start(parent(&scratch.0, "noisy"));
        sim.started();
        let mut client = Client::connect(&scratch.0);
        client.command(1, Verb::Shot);
        std::thread::sleep(Duration::from_millis(500));
        let _viewer = view(&sim.viewer, r#"{"type":"reboot"}"#);
        std::thread::sleep(Duration::from_millis(500));

        let before = client.through(|line| line.starts_with("rst:0x1 (POWERON)"));
        assert!(
            before.iter().any(|line| line == "TENDER-FW-REMOTE 1 ok"),
            "the banner split the reply"
        );
        client.alive(sim.started());
    }

    #[test]
    fn a_panic_on_any_thread_aborts_the_child_which_is_respawned() {
        let scratch = Scratch::new("panic");
        let sim = Sim::start(parent(&scratch.0, "run"));
        let first = sim.started();
        let mut client = Client::connect(&scratch.0);
        client.alive(first);

        fs::write(scratch.0.join("panic"), []).unwrap();
        // 6 is SIGABRT.
        sim.said("board child exited: signal: 6");
        client.banner();
        assert!(gone(first));
        let second = sim.started();
        client.alive(second);
        client.shot(1);
    }

    #[cfg(feature = "live")]
    #[test]
    fn a_lost_lease_aborts_the_child_which_is_respawned() {
        let scratch = Scratch::new("lease");
        let sim = Sim::start(parent(&scratch.0, "run"));
        let first = sim.started();
        let mut client = Client::connect(&scratch.0);
        client.alive(first);

        fs::write(scratch.0.join("lease_lost"), []).unwrap();
        sim.said("VSS lease lost at epoch 7: resetting");
        // 6 is SIGABRT.
        sim.said("board child exited: signal: 6");
        client.banner();
        assert!(gone(first));
        let second = sim.started();
        client.alive(second);
        client.shot(1);
    }

    #[test]
    fn a_board_that_asks_for_a_restart_gets_one() {
        let scratch = Scratch::new("restart");
        let sim = Sim::start(parent(&scratch.0, "restart"));
        let first = sim.started();
        let second = sim.started();
        assert!(gone(first));
        Client::connect(&scratch.0).alive(second);
    }

    #[test]
    fn a_dead_supervisors_child_exits_and_holds_the_lock_until_it_has() {
        let scratch = Scratch::new("orphan");
        let mut sim = Sim::start(parent(&scratch.0, "run"));
        let board = sim.started();
        Client::connect(&scratch.0).alive(board);

        // Stopped, it cannot yet see its supervisor die.
        kill_process(board, Signal::STOP).unwrap();
        sim.parent.kill().unwrap();
        sim.parent.wait().unwrap();
        assert!(matches!(
            StateDir::open(&scratch.0),
            Err(LockError::Held { .. })
        ));
        kill_process(board, Signal::CONT).unwrap();
        eventually("the orphan stays", || gone(board));
        StateDir::open(&scratch.0).unwrap();
    }

    #[test]
    fn a_child_that_exits_2_is_not_respawned() {
        let scratch = Scratch::new("refused");
        let output = parent(&scratch.0, "refuse").output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(
            fs::read_to_string(scratch.0.join("starts")).unwrap(),
            "start\n"
        );
    }

    /// A key and a freshness record that only an erasure removes.
    fn seeded(state: &Path) -> [PathBuf; 2] {
        ["nvs/marker.bin", "freshness/marker.bin"].map(|name| {
            let path = state.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, [1]).unwrap();
            path
        })
    }

    /// Sends a viewer's command as one masked text frame (RFC 6455 §5.2), with a zero mask.
    fn view(address: &str, command: &str) -> TcpStream {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            stream,
            "GET /ws HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\n\
             Upgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();
        let mut status = [0; 12];
        stream.read_exact(&mut status).unwrap();
        assert_eq!(&status, b"HTTP/1.1 101");
        let length = u8::try_from(command.len()).unwrap();
        assert!(length < 126);
        stream
            .write_all(&[0x81, 0x80 | length, 0, 0, 0, 0])
            .unwrap();
        stream.write_all(command.as_bytes()).unwrap();
        stream
    }

    #[test]
    fn a_viewers_reboot_keeps_the_stores_and_a_wipe_erases_both() {
        let scratch = Scratch::new("wipe");
        let sim = Sim::start(parent(&scratch.0, "run"));
        let first = sim.started();
        let mut client = Client::connect(&scratch.0);
        client.alive(first);
        let kept = seeded(&scratch.0);

        let viewer = view(&sim.viewer, r#"{"type":"reboot"}"#);
        client.banner();
        assert!(gone(first));
        let second = sim.started();
        assert!(kept.iter().all(|path| path.exists()));
        client.alive(second);

        drop(viewer);
        let _viewer = view(&sim.viewer, r#"{"type":"wipe"}"#);
        client.banner();
        assert!(gone(second));
        assert!(!kept.iter().any(|path| path.exists()));
    }

    #[test]
    fn a_fresh_start_erases_both_stores_once() {
        let scratch = Scratch::new("fresh");
        let erased = seeded(&scratch.0);
        let mut command = parent(&scratch.0, "run");
        command.env(FRESH, "1");
        let sim = Sim::start(command);
        sim.started();
        assert!(!erased.iter().any(|path| path.exists()));

        let kept = seeded(&scratch.0);
        let mut client = Client::connect(&scratch.0);
        client.send("SIM-RESET\n");
        client.banner();
        client.alive(sim.started());
        assert!(kept.iter().all(|path| path.exists()));
    }
}
