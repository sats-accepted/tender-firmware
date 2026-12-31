//! Spec 05, The host program: the built program against a fake server on a Unix socket.

use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command as Process, Output, Stdio};
use std::time::{Duration, Instant};

use tender_fw_remote::{Command, Reader, Reply, Status, Verb};
use tender_fw_ui::{Frame, dump};

type Fallible<T = ()> = Result<T, Box<dyn Error>>;

/// Under the temporary directory, as a socket's path holds at most 107 B.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Fallible<Self> {
        let dir = std::env::temp_dir().join(format!("tfw-{test}-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A directory left behind fails no test.
        fs::remove_dir_all(&self.0).ok();
    }
}

/// The program started on a socket with `script`, and the connection it made.
fn connected(dir: &Scratch, script: &str) -> Fallible<(Child, UnixStream)> {
    let path = dir.0.join("s");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let mut child = Process::new(env!("CARGO_BIN_EXE_tender-fw-remote-host"))
        .arg(&path)
        .arg("console.log")
        .current_dir(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(script.as_bytes())?;
    let started = Instant::now();
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == ErrorKind::WouldBlock
                    && started.elapsed() < Duration::from_secs(10) =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error.into()),
        }
    };
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok((child, stream))
}

/// Answers the host's commands until it closes; gives what it heard, resyncs aside.
fn serve(stream: &UnixStream) -> Fallible<Vec<String>> {
    let mut lines = BufReader::new(stream);
    let mut out = stream;
    let mut reader = Reader::default();
    let mut heard = Vec::new();
    loop {
        let mut line = String::new();
        match lines.read_line(&mut line) {
            Ok(0) => return Ok(heard),
            Ok(_) => {}
            // The host closed with bytes of ours unread.
            Err(error) if error.kind() == ErrorKind::ConnectionReset => return Ok(heard),
            Err(error) => return Err(error.into()),
        }
        if line == "SIM-RESET\n" {
            heard.push("SIM-RESET".to_owned());
            out.write_all(b"rst:0x1 (POWERON)\n")?;
            continue;
        }
        for command in line.bytes().filter_map(|byte| reader.push(byte)) {
            let Ok(Command { id, verb }) = command else {
                continue;
            };
            if verb == Verb::Shot {
                for part in dump::encode(&format!("shot-{}", id.0), &Frame::new()) {
                    out.write_all(format!("{part}\r\n").as_bytes())?;
                }
                heard.push("shot".to_owned());
            } else if let Verb::Tap(at) = verb {
                heard.push(format!("tap {} {}", at.x, at.y));
            } else {
                return Err(format!("an unexpected command: {line:?}").into());
            }
            let status = Status::Done;
            out.write_all(format!("{}\r\n", Reply::Answer { id, status }).as_bytes())?;
        }
    }
}

/// Each report's outcome and verb.
fn outcomes(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| {
            let words: Vec<&str> = line.split([' ', ':']).take(2).collect();
            words.join(" ")
        })
        .collect()
}

#[test]
fn a_greeted_host_waits_taps_shoots_and_resets() -> Fallible {
    let dir = Scratch::new("hello")?;
    let script = "wait 5 - ready\ntap 1 2\nshot a.png\nreset\n";
    let (child, stream) = connected(&dir, script)?;
    // One write, so a host that reads past the greeting loses the line waited for.
    (&stream).write_all(b"SIM-HELLO\nready\n")?;
    let heard = serve(&stream)?;
    let output = child.wait_with_output()?;
    assert_eq!(
        outcomes(&output),
        ["ok wait", "ok tap", "ok shot", "ok reset"]
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(heard, ["tap 1 2", "shot", "SIM-RESET"]);
    // A banner read while held is noted as an earlier reset's.
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert!(dir.0.join("a.png").exists());
    Ok(())
}

/// The exit code and stderr of a host greeted with `greeting`, the connection then closed if
/// `close`; and the socket's path.
fn refused(test: &str, greeting: &[u8], close: bool) -> Fallible<(Option<i32>, String, String)> {
    let dir = Scratch::new(test)?;
    let (child, stream) = connected(&dir, "tap 1 2\n")?;
    (&stream).write_all(greeting)?;
    let held = (!close).then_some(stream);
    let output = child.wait_with_output()?;
    drop(held);
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        dir.0.join("s").display().to_string(),
    ))
}

#[test]
fn a_busy_socket_ends_the_run() -> Fallible {
    let (code, stderr, path) = refused("busy", b"SIM-BUSY\n", true)?;
    assert_eq!(code, Some(2));
    assert_eq!(
        stderr,
        format!("error: {path} is busy: its server already has a client\n")
    );
    Ok(())
}

#[test]
fn a_failed_handshake_ends_the_run() -> Fallible {
    let long = [b'a'; 33];
    for (test, greeting, close, cause) in [
        (
            "other",
            &b"SIM-WHAT\n"[..],
            true,
            "\"SIM-WHAT\" is no greeting".to_owned(),
        ),
        (
            "eof",
            b"",
            true,
            "closed after \"\", before a line feed".to_owned(),
        ),
        (
            "long",
            &long,
            false,
            format!("no line feed in 32 B: \"{}\"", "a".repeat(32)),
        ),
    ] {
        let (code, stderr, path) = refused(test, greeting, close)?;
        assert_eq!(code, Some(2), "{test}");
        assert_eq!(
            stderr,
            format!("error: the handshake with the socket {path} failed: {cause}\n")
        );
    }
    let (code, stderr, path) = refused("silent", b"SIM", false)?;
    assert_eq!(code, Some(2));
    let expected = format!(
        "error: the handshake with the socket {path} failed: nothing more in 2 s after \"SIM\": "
    );
    assert!(stderr.starts_with(&expected), "{stderr}");
    Ok(())
}
