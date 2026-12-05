//! The one check that needs the real `claude`: a key Claude Code refuses
//! must never fall back to the subscription login.
//!
//! Run it before merging, and after every Claude Code upgrade:
//! `scripts/rust-env.sh cargo test -p octet --test claude_key_live -- --ignored`.
//! It needs `claude` installed and logged in (the login is what must not be
//! used), and it makes one real network call, which must fail. It uses a
//! made-up key and a temporary data folder with the file store, so no
//! keychain is read or written.
use octet_testkit::TempDir;
use std::{
    io::Read as _,
    os::unix::fs::PermissionsExt as _,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// A made-up key: the right shape, valid for nothing.
const DUMMY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
/// How long the run may take.
const LIMIT: Duration = Duration::from_secs(120);

#[test]
#[ignore = "needs the real claude, logged in, and makes a network call"]
fn a_dummy_key_never_falls_back_to_the_subscription() {
    let dir = TempDir::new("octet-claude-key-live");
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"claude_auth":"key","key_store":"file"}"#,
    )
    .unwrap();
    let key_file = dir.path().join("claude.key");
    std::fs::write(&key_file, DUMMY).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_octet"))
        .args(["--engine", "claude", "--auth", "key"])
        .arg("--journal-dir")
        .arg(dir.path())
        .arg("--cwd")
        .arg(dir.path())
        .args(["-p", "Reply with PONG"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            start.elapsed() < LIMIT,
            "octet did not finish within {LIMIT:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let out = out.join().unwrap();
    let err = err.join().unwrap();
    println!("exit: {status}\nstdout: {out}\nstderr: {err}");

    assert!(!status.success(), "a dummy key must not complete a turn");
    assert!(
        !out.contains("PONG"),
        "a dummy key got a reply: the subscription was used"
    );
}
