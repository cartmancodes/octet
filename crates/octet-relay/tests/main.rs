//! The `octet-relay` binary's settings, run as a process.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Command, Stdio},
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

#[test]
fn it_listens_on_the_host_named() {
    let mut child = relay(&[("OCTET_RELAY_HOST", "127.0.0.1"), ("PORT", "0")])
        .stderr(Stdio::piped())
        .spawn()
        .expect("the relay started");
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr"));
    let mut line = String::new();
    stderr.read_line(&mut line).expect("a line");
    let port: u16 = line
        .trim()
        .strip_prefix("octet-relay: listening on port ")
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in {line:?}"));
    let started = Instant::now();
    let response = loop {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            stream
                .write_all(b"GET /healthz HTTP/1.1\r\nHost: relay\r\n\r\n")
                .expect("write");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read");
            break response;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "never answered");
        std::thread::sleep(Duration::from_millis(20));
    };
    child.kill().expect("stopped");
    child.wait().expect("reaped");
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
}
