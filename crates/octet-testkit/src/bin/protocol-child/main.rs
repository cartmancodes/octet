//! A fake Codex/Claude/opencode/Antigravity vendor for tests: it speaks just enough of each
//! protocol to drive Octet through scripted scenarios (`scenario`), and has
//! transport modes for octet-proc's tests.
#![expect(
    clippy::unwrap_used,
    reason = "a test fixture: a panic here fails the test that started it"
)]
mod antigravity;
mod claude;
mod codex;
mod fleet;
mod opencode;
mod wire;

use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Write},
    process::{self, Command, Stdio},
    thread,
    time::Duration,
};
use wire::emit;

fn main() {
    let mode = env::args().nth(1).expect("mode");
    if mode == "--version" {
        // Not a session's start, so not one the script records.
        return opencode::version_command();
    }
    fleet::record_start();
    match mode.as_str() {
        "app-server" => codex::run(),
        "--print" => claude::run(),
        "acp" if env::args().any(|arg| arg == "--cli_dir_name") => antigravity::run(),
        "acp" => opencode::run(),
        "session" => opencode::session_command(),
        // A fleet turn's survivor: sleeps for the seconds given, then exits.
        "fleet-survivor" => {
            let secs = env::args()
                .nth(2)
                .and_then(|secs| secs.parse().ok())
                .unwrap_or(fleet::SURVIVOR_SECS);
            thread::sleep(Duration::from_secs(secs));
        }
        "debug" => opencode::debug_command(),
        "api" => opencode::api_command(),
        "split" => {
            let mut stdout = io::stdout().lock();
            stdout.write_all(b"{\"part\":").unwrap();
            stdout.flush().unwrap();
            thread::sleep(Duration::from_millis(25));
            stdout.write_all(b"\"complete\"}\n").unwrap();
        }
        "oversize" => {
            let mut stdout = io::stdout().lock();
            stdout.write_all(b"{\"x\":\"").unwrap();
            stdout.write_all(&vec![b'x'; 8192]).unwrap();
            stdout.write_all(b"\"}\n").unwrap();
        }
        "env" => emit(&json!({"env": env::var("OCTET_TEST_ENV").ok()})),
        "malformed" => println!("{{invalid\n{{\"valid\":true}}"),
        "blank-lines" => print!("{{\"a\":1}}\n\n  \r\n{{\"b\":2}}\n"),
        "valid-then-invalid" => print!("{{\"a\":1}}\n{{\"b\":2}}\nnot json\n{{\"c\":3}}\n"),
        "exit-at-once" => {}
        "partial" => {
            io::stdout().write_all(b"{\"unfinished\":").unwrap();
        }
        "stderr" => {
            let mut stderr = io::stderr().lock();
            stderr.write_all(&vec![b'z'; 65_536]).unwrap();
            stderr.write_all(b"END-OF-STDERR\n").unwrap();
            stderr.flush().unwrap();
            emit(&json!({"ready":true}));
            thread::sleep(Duration::from_secs(5));
        }
        "stderr-exit" => {
            // Explain on stderr and exit at once, like a CLI rejecting its arguments.
            let mut stderr = io::stderr().lock();
            stderr.write_all(&vec![b'z'; 300_000]).unwrap();
            stderr.write_all(b"FINAL-REASON\n").unwrap();
        }
        "grandchild" => {
            // This fixture intentionally exits before reaping its child so the
            // supervisor must clean up a process group whose leader is gone.
            #[expect(
                clippy::zombie_processes,
                reason = "the leader must exit unreaped, as the test requires"
            )]
            let child = Command::new(env::current_exe().unwrap())
                .arg("sleeper")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            emit(&json!({"pid":child.id()}));
        }
        "sleeper" => loop {
            thread::sleep(Duration::from_secs(10));
        },
        "echo" | "flood" => {
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                let value: Value = serde_json::from_str(&line.unwrap()).unwrap();
                match value["op"].as_str() {
                    Some("exit") => process::exit(0),
                    Some("echo") => emit(&value),
                    Some("flood") if mode == "flood" => {
                        thread::spawn(|| {
                            for i in 0..200 {
                                emit(&json!({"data":i}));
                            }
                        });
                    }
                    Some("interrupt") => emit(&json!({"ack":"interrupt"})),
                    _ => {}
                }
            }
        }
        _ => panic!("invalid mode"),
    }
}
