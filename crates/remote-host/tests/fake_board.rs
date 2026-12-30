//! Spec 05, The host program: the built program against a fake board on a pty, which reads with the
//! board's own command reader. The fixtures are the board's console bytes, carriage returns and all.

mod common;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Child, Command as Process, Output, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{CWD, FileType, FlockOperation, Mode, OFlags, flock, mknodat};
use rustix::termios::{ControlModes, LocalModes, OptionalActions, tcgetattr, tcsetattr};
use tender_fw_remote::{Bad, Command, Id, Reader, Reply, Status, Verb};
use tender_fw_ui::{Frame, Point, draw, dump, samples};
use tender_fw_ui_png::write_png;

use crate::common::{Fallible, Pty, Scratch, pty, write};

const ANSWERS: &str = include_str!("fixtures/answers.log");
const INSIDE_A_DUMP: &str = include_str!("fixtures/inside-a-dump.log");
const RESET: &str = include_str!("fixtures/reset.log");

const RECEIVE_URI: &str = "bitcoin:TB1QGHFHMD4ZH7NCPMXL3QZHMQ566JK8CKQ4GAFNMG";

/// A line the board read.
type Heard = Result<Command, Bad>;

struct Run {
    heard: Vec<Heard>,
    log: Vec<u8>,
    dir: Scratch,
    output: Output,
}

fn host(pty: &Pty, dir: &Path) -> Fallible<Child> {
    Ok(Process::new(env!("CARGO_BIN_EXE_tender-fw-remote-host"))
        .arg(&pty.path)
        .arg("console.log")
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?)
}

/// Reads the host's lines and gives each to `board`, until `over`.
fn serve(
    master: &OwnedFd,
    over: &AtomicBool,
    mut board: impl FnMut(&Heard, &OwnedFd) -> Fallible,
) -> Fallible<Vec<Heard>> {
    let mut reader = Reader::default();
    let mut heard = Vec::new();
    let tick = Timespec::try_from(Duration::from_millis(20))?;
    while !over.load(Ordering::Acquire) {
        let mut fds = [PollFd::new(master, PollFlags::IN)];
        if poll(&mut fds, Some(&tick))? == 0 {
            continue;
        }
        let mut bytes = [0; 256];
        let length = rustix::io::read(master, &mut bytes)?;
        for &byte in bytes.iter().take(length) {
            if let Some(line) = reader.push(byte) {
                board(&line, master)?;
                heard.push(line);
            }
        }
    }
    Ok(heard)
}

/// Runs the program on `script` against `board`.
fn run(
    test: &str,
    script: &str,
    board: impl FnMut(&Heard, &OwnedFd) -> Fallible + Send,
) -> Fallible<Run> {
    let pty = pty()?;
    let dir = Scratch::new(test)?;
    let mut child = host(&pty, &dir.0)?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    stdin.write_all(script.as_bytes())?;
    drop(stdin);
    let over = AtomicBool::new(false);
    let (output, heard) = std::thread::scope(|scope| {
        let served =
            scope.spawn(|| serve(&pty.master, &over, board).map_err(|error| error.to_string()));
        let output = child.wait_with_output();
        over.store(true, Ordering::Release);
        (output, served.join())
    });
    Ok(Run {
        heard: heard.map_err(|_| "the board's thread panicked")??,
        log: fs::read(dir.0.join("console.log"))?,
        dir,
        output: output?,
    })
}

impl Run {
    /// The reports, without where the log stood and how long each step took.
    fn reports(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.output.stdout)
            .lines()
            .map(|line| {
                line.split(' ')
                    .filter_map(|word| match word.split_once('=') {
                        Some(("at" | "ms" | "next", value)) => value.ends_with(':').then_some(":"),
                        _ => Some(word),
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace(" :", ":")
            })
            .collect()
    }

    /// The lines the board read, a command as its verb.
    fn heard(&self) -> Vec<String> {
        self.heard
            .iter()
            .map(|line| match line {
                Ok(Command {
                    verb: Verb::Scan, ..
                }) => "scan".to_owned(),
                Ok(Command {
                    verb: Verb::ScanChunk(chunk),
                    ..
                }) => format!("scan+ {}", chunk.as_str()),
                Ok(Command {
                    verb: Verb::Shot, ..
                }) => "shot".to_owned(),
                Ok(Command {
                    verb: Verb::Tap(at),
                    ..
                }) => format!("tap {} {}", at.x, at.y),
                Err(Bad { cause, length }) => format!("{cause} {length}"),
            })
            .collect()
    }

    fn ids(&self) -> Vec<u64> {
        self.heard
            .iter()
            .filter_map(|line| line.as_ref().ok())
            .map(|&Command { id: Id(id), .. }| id)
            .collect()
    }
}

/// What the board's reader makes of the host's resync.
const RESYNC: &str = "syntax 1";

fn answer(master: &OwnedFd, id: Id, status: Status) -> Fallible {
    write(
        master,
        format!("{}\r\n", Reply::Answer { id, status }).as_bytes(),
    )
}

fn refuse(master: &OwnedFd, bad: Bad) -> Fallible {
    write(master, format!("{}\r\n", Reply::Error(bad)).as_bytes())
}

static RECEIVE_FRAME: LazyLock<Frame> = LazyLock::new(|| {
    let mut frame = Frame::new();
    for sample in samples()
        .into_iter()
        .filter(|sample| sample.name == "receive")
    {
        draw(&sample.model, &mut frame);
    }
    frame
});

/// The receive sample's frame, and its dump as the board writes it.
fn dumped(id: Id) -> (&'static Frame, Vec<String>) {
    let frame = &*RECEIVE_FRAME;
    let name = format!("shot-{}", id.0);
    let lines = dump::encode(&name, frame)
        .map(|line| format!("{line}\r\n"))
        .collect();
    (frame, lines)
}

/// Answers every command as a board that does it.
fn obliging(line: &Heard, master: &OwnedFd) -> Fallible {
    match *line {
        Err(bad) => refuse(master, bad),
        Ok(Command {
            id,
            verb: Verb::Shot,
        }) => {
            write(master, dumped(id).1.concat().as_bytes())?;
            answer(master, id, Status::Done)
        }
        Ok(Command { id, .. }) => answer(master, id, Status::Done),
    }
}

#[test]
fn taps_and_a_shot_are_answered() -> Fallible {
    let run = run("answered", "tap 240 445\nshot a.png\ntap 0 0\n", obliging)?;
    assert_eq!(
        run.reports(),
        [
            "ok tap".to_owned(),
            format!("ok shot qr={RECEIVE_URI}"),
            "ok tap".to_owned()
        ]
    );
    assert_eq!(run.output.status.code(), Some(0));
    assert_eq!(run.heard(), [RESYNC, "tap 240 445", "shot", "tap 0 0"]);
    let ids = run.ids();
    assert!(
        ids.windows(2).all(|pair| pair[1] == pair[0] + 1) && ids[0] > 1_700_000_000_000,
        "{ids:?}"
    );
    let mut png = Vec::new();
    write_png(dumped(Id(0)).0, &mut png)?;
    assert_eq!(fs::read(run.dir.0.join("a.png"))?, png);
    assert!(run.log.ends_with(b" ok\r\n"));
    Ok(())
}

#[test]
fn the_port_is_left_raw_without_echo_and_keeps_its_lines_on_close() -> Fallible {
    let pty = pty()?;
    let mut before = tcgetattr(&pty.slave)?;
    before.control_modes |= ControlModes::HUPCL;
    before.control_modes -= ControlModes::CLOCAL;
    tcsetattr(&pty.slave, OptionalActions::Now, &before)?;
    let dir = Scratch::new("raw")?;
    let mut child = host(&pty, &dir.0)?;
    drop(child.stdin.take());
    assert_eq!(child.wait()?.code(), Some(0));
    let termios = tcgetattr(&pty.slave)?;
    assert!(
        !termios
            .local_modes
            .intersects(LocalModes::ECHO | LocalModes::ICANON)
    );
    assert!(termios.control_modes.contains(ControlModes::CLOCAL));
    assert!(!termios.control_modes.contains(ControlModes::HUPCL));
    assert_eq!(termios.output_speed(), 115_200);
    Ok(())
}

#[test]
fn a_silent_board_fails_the_command_at_its_deadline() -> Fallible {
    let run = run("silence", "tap 1 2\n", |_, _| Ok(()))?;
    assert_eq!(run.reports(), ["failed tap: no answer in 5 s"]);
    assert_eq!(run.output.status.code(), Some(1));
    // The last resync may still be on its way when the host is gone.
    assert_eq!(
        run.heard().get(..2),
        Some(&[RESYNC.to_owned(), "tap 1 2".to_owned()][..])
    );
    Ok(())
}

#[test]
fn a_damaged_first_line_fails_nothing() -> Fallible {
    let mut first = true;
    let run = run("damaged", "tap 1 2\n", |line, master| {
        if core::mem::take(&mut first) {
            write(master, b"\0\0\0\xfe\xffMOTE - error syn")?;
        }
        obliging(line, master)
    })?;
    assert_eq!(run.reports(), ["ok tap"]);
    Ok(())
}

#[test]
fn a_refused_line_fails_the_command() -> Fallible {
    let run = run("refused", "tap 1 2\n", |line, master| {
        if let Err(bad) = line {
            return refuse(master, *bad);
        }
        let point = ANSWERS.lines().last().ok_or("no line")?;
        write(master, format!("{point}\r\n").as_bytes())
    })?;
    assert_eq!(
        run.reports(),
        ["failed tap: the board refused the line: a line of 23 B is no command: point"]
    );
    Ok(())
}

#[test]
fn the_boards_lines_and_the_log_lines_come_apart() -> Fallible {
    let script = "shot a.png\nwait 5 - balance read\nwait 5 - a: one line\n";
    let run = run("apart", script, |line, master| match *line {
        Err(bad) => refuse(master, bad),
        Ok(Command { id, .. }) => {
            let (_, lines) = dumped(id);
            let (before, after) = lines.split_at(lines.len() / 2);
            write(master, before.concat().as_bytes())?;
            write(master, INSIDE_A_DUMP.as_bytes())?;
            write(master, after.concat().as_bytes())?;
            write(master, b"I (1) a: one ")?;
            answer(master, id, Status::Done)?;
            write(master, b"line\r\n")
        }
    })?;
    assert_eq!(
        run.reports(),
        [
            format!("ok shot qr={RECEIVE_URI}"),
            format!("ok wait line={}", INSIDE_A_DUMP.trim_end()),
            "ok wait line=I (1) a: one line".to_owned()
        ]
    );
    Ok(())
}

/// Runs `shot`, `tap`, `wait` with the shot saved into a FIFO, which holds the save, and so the
/// tap, until the board has written `waiting` `millis` after the shot's ok. It writes `tail` when
/// it hears the tap. Gives the reports of the tap and the wait.
fn behind_a_shot(test: &str, millis: u64, waiting: &[u8], tail: &[u8]) -> Fallible<Vec<String>> {
    let fifo = Scratch::path(test).join("fifo");
    let mut reader = None;
    let script = "shot fifo\ntap 1 2\nwait 1 - invoice recorded\n";
    let run = run(test, script, |line, master| match *line {
        Ok(Command {
            verb: Verb::Shot, ..
        }) => {
            mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0)?;
            obliging(line, master)?;
            std::thread::sleep(Duration::from_millis(millis));
            write(master, waiting)?;
            let flags = OFlags::RDONLY | OFlags::NONBLOCK;
            reader = Some(rustix::fs::open(&fifo, flags, Mode::empty())?);
            Ok(())
        }
        Ok(_) => {
            write(master, tail)?;
            obliging(line, master)
        }
        Err(_) => obliging(line, master),
    })?;
    Ok(run.reports().split_off(1))
}

/// The reports of a tap that was done and a wait that found nothing.
fn nothing_found() -> Vec<String> {
    vec![
        "ok tap".to_owned(),
        "failed wait: no line holding \"invoice recorded\" in 1 s".to_owned(),
    ]
}

/// Nothing reads the port while a shot is saved.
#[test]
fn a_line_already_waiting_is_not_the_next_steps_effect() -> Fallible {
    let waits = std::thread::scope(|scope| {
        let handles: Vec<_> = [1, 3, 6]
            .into_iter()
            .map(|millis| {
                scope.spawn(move || {
                    let line = b"I (1) node: invoice recorded OLD\r\n";
                    let reports = behind_a_shot(&format!("waiting-{millis}"), millis, line, b"")
                        .map_err(|error| error.to_string())?;
                    Ok::<_, String>((millis, reports))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().map_err(|_| "worker panicked".to_owned())?)
            .collect::<Result<Vec<_>, _>>()
    })?;
    assert_eq!(waits, [1, 3, 6].map(|millis| (millis, nothing_found())));
    Ok(())
}

#[test]
fn a_line_half_read_when_a_step_starts_is_not_its_effect() -> Fallible {
    let reports = behind_a_shot("half-read", 1, b"I (1) node: ", b"invoice recorded OLD\r\n")?;
    assert_eq!(reports, nothing_found());
    Ok(())
}

#[test]
fn a_script_cut_inside_a_line_runs_none_of_it() -> Fallible {
    let run = run("cut-script", "tap 1 2\ntap 240 44", obliging)?;
    assert_eq!(run.heard(), [RESYNC, "tap 1 2"]);
    assert_eq!(
        run.reports(),
        [
            "ok tap",
            "failed line: the script ended inside \"tap 240 44\", before its line feed"
        ]
    );
    Ok(())
}

#[test]
fn a_reset_mid_dump_fails_the_shot_and_saves_nothing() -> Fallible {
    let run = run("reset-mid-dump", "shot a.png\ntap 1 2\n", |line, master| {
        match *line {
            Ok(Command {
                id,
                verb: Verb::Shot,
            }) => {
                let (_, lines) = dumped(id);
                let sent = lines.get(..lines.len() / 2).unwrap_or_default().concat();
                // Cut inside a line, as a reset cuts a write.
                write(master, sent.trim_end().as_bytes())?;
                write(master, RESET.as_bytes())
            }
            _ => obliging(line, master),
        }
    })?;
    assert_eq!(run.reports(), ["failed shot: the board reset", "ok tap"]);
    assert_eq!(run.heard(), [RESYNC, "shot", RESYNC, "tap 1 2"]);
    assert!(!run.dir.0.join("a.png").exists());
    Ok(())
}

#[test]
fn a_stale_answer_is_passed_over() -> Fallible {
    let run = run("stale", "tap 1 2\n", |line, master| match line {
        Ok(Command { id: Id(id), .. }) => {
            answer(master, Id(id - 1), Status::Withheld)?;
            obliging(line, master)
        }
        Err(_) => obliging(line, master),
    })?;
    assert_eq!(run.reports(), ["ok tap"]);
    Ok(())
}

#[test]
fn an_answer_after_its_deadline_does_not_answer_the_next_command() -> Fallible {
    let run = run("late", "tap 1 2\ntap 3 4\n", |line, master| match *line {
        Ok(Command {
            id,
            verb: Verb::Tap(at),
        }) if at == Point::new(1, 2) => {
            std::thread::sleep(Duration::from_millis(5500));
            answer(master, id, Status::Done)
        }
        Ok(Command { id, .. }) => answer(master, id, Status::Withheld),
        Err(bad) => refuse(master, bad),
    })?;
    assert_eq!(
        run.reports(),
        [
            "failed tap: no answer in 5 s",
            "failed tap: the board answered withheld"
        ]
    );
    assert_eq!(run.heard(), [RESYNC, "tap 1 2", RESYNC, "tap 3 4"]);
    Ok(())
}

#[test]
fn a_scan_goes_as_chunks_and_then_its_end() -> Fallible {
    let payload: String = ('a'..='z').collect();
    let run = run("scan", &format!("scan {payload}\n"), obliging)?;
    assert_eq!(run.reports(), ["ok scan"]);
    assert_eq!(run.output.status.code(), Some(0));
    assert_eq!(
        run.heard(),
        [RESYNC, "scan+ abcdefghijklmnopqrstuvwx", "scan+ yz", "scan"]
    );
    Ok(())
}

#[test]
fn a_chunk_not_answered_ok_ends_the_scan() -> Fallible {
    let script = format!("scan {}\ntap 1 2\n", "a".repeat(60));
    let mut chunks = 0;
    let run = run("scan-refused", &script, |line, master| match line {
        Ok(Command {
            id,
            verb: Verb::ScanChunk(_),
        }) => {
            chunks += 1;
            let status = if chunks == 2 {
                Status::Stopped
            } else {
                Status::Done
            };
            answer(master, *id, status)
        }
        _ => obliging(line, master),
    })?;
    assert_eq!(
        run.reports(),
        ["failed scan: the board answered stopped", "ok tap"]
    );
    let chunk = format!("scan+ {}", "a".repeat(24));
    assert_eq!(run.heard(), [RESYNC, &chunk, &chunk, "tap 1 2"]);
    Ok(())
}

#[test]
fn a_line_that_is_no_step_fails_and_sends_nothing() -> Fallible {
    let run = run("no-step", "tap 320 0\ntap 1 2\n", obliging)?;
    assert_eq!(
        run.reports(),
        [
            "failed line: the point 320 0 is off the 320x480 panel",
            "ok tap"
        ]
    );
    assert_eq!(run.output.status.code(), Some(1));
    assert_eq!(run.heard(), [RESYNC, "tap 1 2"]);
    Ok(())
}

/// A pty has no modem lines, so the reset cannot be tried here past the port saying so, of its
/// first line: the release fails too, and the first error is the one told.
#[test]
fn a_port_that_cannot_reset_ends_the_run() -> Fallible {
    let run = run("no-lines", "reset\ntap 1 2\n", obliging)?;
    assert_eq!(run.output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.output.stderr);
    assert!(
        stderr.starts_with("error: setting the port's DTR to false to reset the board: "),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn a_held_port_is_left_alone() -> Fallible {
    let pty = pty()?;
    flock(&pty.slave, FlockOperation::NonBlockingLockExclusive)?;
    let before = tcgetattr(&pty.slave)?.local_modes;
    let dir = Scratch::new("held")?;
    let output = host(&pty, &dir.0)?.wait_with_output()?;
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(" is held: "), "{stderr}");
    assert_eq!(tcgetattr(&pty.slave)?.local_modes, before);
    Ok(())
}

/// The lock the recipes take (scripts/port-lock.sh) is the program's.
#[test]
fn the_recipes_lock_and_the_programs_keep_each_other_out() -> Fallible {
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/port-lock.sh");
    let pty = pty()?;
    let dir = Scratch::new("lock")?;
    let probe = || Process::new(&lock).arg(&pty.path).output();

    let mut running = host(&pty, &dir.0)?;
    // Its first write, the resync, comes after its lock.
    let mut first = [0; 2];
    File::from(pty.master.try_clone()?).read_exact(&mut first)?;
    let refused = probe()?;
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains(" is held"), "{stderr}");
    drop(running.stdin.take());
    assert_eq!(running.wait()?.code(), Some(0));
    assert_eq!(probe()?.status.code(), Some(0));

    let mut holder = Process::new(&lock)
        .arg(&pty.path)
        .args(["sh", "-c", "echo held; read _"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut said = [0; 5];
    holder
        .stdout
        .take()
        .ok_or("no stdout")?
        .read_exact(&mut said)?;
    let output = host(&pty, &dir.0)?.wait_with_output()?;
    drop(holder.stdin.take());
    holder.wait()?;
    assert_eq!(output.status.code(), Some(2));
    Ok(())
}
