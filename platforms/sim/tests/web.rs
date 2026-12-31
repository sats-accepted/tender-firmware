//! Specs 01 and 05: the simulator's viewer socket, fed by the real UI loop.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    const PATIENCE: Duration = Duration::from_secs(30);

    /// A simulator of this test's own, killed and its state removed on drop.
    struct Sim {
        child: Child,
        state: PathBuf,
    }

    impl Drop for Sim {
        fn drop(&mut self) {
            self.child.kill().ok();
            self.child.wait().ok();
            fs::remove_dir_all(&self.state).ok();
        }
    }

    #[test]
    fn the_browser_gets_the_boards_first_screen() {
        let state = std::env::temp_dir().join(format!("sim-web-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        let child = Command::new(env!("CARGO_BIN_EXE_tender-fw-sim"))
            .arg("--state-dir")
            .arg(&state)
            .args(["--network", "regtest", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut sim = Sim { child, state };
        let mut ready = String::new();
        BufReader::new(sim.child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        let address = ready
            .strip_prefix("SIM-READY http=http://")
            .and_then(|rest| rest.split_once(' '))
            .map(|(address, _)| address)
            .unwrap();
        assert!(address.starts_with("127.0.0.1:"), "{ready}");

        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            stream,
            "GET /ws HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\n\
             Upgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();
        let mut stream = BufReader::new(stream);
        let lines: Vec<_> = std::iter::repeat_with(|| {
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            line
        })
        .take_while(|line| line != "\r\n")
        .collect();
        assert_eq!(
            lines.first().map(String::as_str),
            Some("HTTP/1.1 101 Switching Protocols\r\n")
        );

        // The status, then the pixels.
        let mut head = [0; 2];
        stream.read_exact(&mut head).unwrap();
        let [first, short] = head;
        assert_eq!(first, 0x81);
        let length = if short == 126 {
            let mut length = [0; 2];
            stream.read_exact(&mut length).unwrap();
            u16::from_be_bytes(length)
        } else {
            u16::from(short)
        };
        let mut status = vec![0; usize::from(length)];
        stream.read_exact(&mut status).unwrap();
        let status = String::from_utf8(status).unwrap();
        assert!(status.starts_with(r#"{"network":"regtest","#), "{status}");
        stream.read_exact(&mut head).unwrap();
        assert_eq!(head, [0x82, 127]);
        let mut length = [0; 8];
        stream.read_exact(&mut length).unwrap();
        assert_eq!(u64::from_be_bytes(length), 307_200);
    }
}
