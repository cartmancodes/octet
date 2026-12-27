//! The `octet-relay` binary's settings, run as a process.
use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpStream,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// The relay binary with a clean environment but for `settings`.
fn relay(settings: &[(&str, &str)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_octet-relay"));
    command.env_clear().envs(settings.iter().copied());
    command
}

#[test]
fn a_host_that_is_not_an_address_stops_it_before_it_listens() {
    let output = relay(&[("OCTET_RELAY_HOST", "every-interface"), ("PORT", "0")])
        .output()
        .expect("the relay ran");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("OCTET_RELAY_HOST"), "{stderr}");
    assert!(!stderr.contains("listening"), "{stderr}");
}

/// How long the relay has to say which port it listens on, and to answer.
const WITHIN: Duration = Duration::from_secs(10);

/// A relay process, killed and reaped however the test ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn it_listens_on_the_host_named() {
    let mut running = Running(
        relay(&[("OCTET_RELAY_HOST", "127.0.0.1"), ("PORT", "0")])
            .stderr(Stdio::piped())
            .spawn()
            .expect("the relay started"),
    );
    // Its lines are read on a thread of their own, so a relay that says nothing fails the test
    // at the deadline rather than hanging it.
    let stderr = BufReader::new(running.0.stderr.take().expect("stderr"));
    let (lines, heard) = mpsc::channel();
    thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                return;
            }
        }
    });
    let started = Instant::now();
    let port: u16 = loop {
        let left = WITHIN.saturating_sub(started.elapsed());
        let line = heard
            .recv_timeout(left)
            .expect("the port it listens on, in time");
        if let Some(port) = line
            .trim()
            .strip_prefix("octet-relay: listening on port ")
            .and_then(|port| port.parse().ok())
        {
            break port;
        }
    };
    let response = loop {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            stream.set_read_timeout(Some(WITHIN)).expect("a timeout");
            stream
                .write_all(b"GET /healthz HTTP/1.1\r\nHost: relay\r\n\r\n")
                .expect("write");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read");
            break response;
        }
        assert!(started.elapsed() < WITHIN, "never answered");
        thread::sleep(Duration::from_millis(20));
    };
    drop(running);
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
}
