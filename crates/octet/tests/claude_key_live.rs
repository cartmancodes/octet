//! The one check that needs the real `claude`: a key Claude Code refuses
//! must never fall back to the subscription login.
//!
//! Run it before merging, and after every Claude Code upgrade:
//! `scripts/rust-env.sh cargo test -p octet --test claude_key_live -- --ignored`.
//! It needs `claude` installed and logged in, and it makes two real calls: one
//! subscription prompt (a control run, which proves the subscription works, so
//! that a refusal in the key run cannot be a logged-out `claude`), and one key
//! call with a made-up key, which Claude Code must refuse. It uses a temporary
//! data folder with the file store, so no keychain is read or written.
use octet_testkit::TempDir;
use std::{
    os::unix::fs::PermissionsExt as _,
    process::{Command, Output, Stdio},
    time::Duration,
};

/// A made-up key: the right shape, valid for nothing.
const DUMMY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
/// How long each run may take.
const LIMIT: Duration = Duration::from_secs(120);
/// Claude Code's own wording when it has no usable sign-in or refuses a key.
const CLAUDE_REFUSALS: [&str; 4] = [
    "Not logged in",
    "Invalid API key",
    "authentication_error",
    "401",
];
/// What Octet itself says when it stops before it starts `claude`. Seeing one
/// means the key run proved nothing about Claude Code.
const OCTET_REFUSALS: [&str; 3] = [
    "No key stored",
    "--auth applies only",
    "The key couldn't be read",
];

/// Runs `octet --engine claude --auth AUTH -p "Reply with PONG"` in `dir`.
fn run(dir: &TempDir, auth: &str) -> Output {
    let child = Command::new(env!("CARGO_BIN_EXE_octet"))
        .args(["--engine", "claude", "--auth", auth])
        .arg("--journal-dir")
        .arg(dir.path())
        .arg("--cwd")
        .arg(dir.path())
        .args(["-p", "Reply with PONG"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("octet starts");
    // Kills the child if it outlasts the limit, then panics.
    octet_testkit::wait_child(child, LIMIT)
}

/// Everything a run printed.
fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
#[ignore = "needs the real claude, logged in, and makes real calls"]
fn a_dummy_key_never_falls_back_to_the_subscription() {
    let version = Command::new("claude").arg("--version").output();
    assert!(
        version.is_ok_and(|output| output.status.success()),
        "claude must be installed and on PATH for this test"
    );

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

    // The control: the subscription answers, so it was there to be used.
    let control = run(&dir, "subscription");
    let (out, err) = text(&control);
    println!(
        "control exit: {}\nstdout: {out}\nstderr: {err}",
        control.status
    );
    assert!(
        control.status.success() && out.contains("PONG"),
        "claude must be installed and logged in for this test"
    );

    let keyed = run(&dir, "key");
    let (out, err) = text(&keyed);
    println!("key exit: {}\nstdout: {out}\nstderr: {err}", keyed.status);
    let both = format!("{out}\n{err}");
    assert!(
        !keyed.status.success(),
        "a dummy key must not complete a turn"
    );
    assert!(
        !out.contains("PONG"),
        "a dummy key got a reply: the subscription was used"
    );
    for refusal in OCTET_REFUSALS {
        assert!(
            !both.contains(refusal),
            "octet stopped before it started claude ({refusal:?}), so nothing was proved"
        );
    }
    assert!(
        CLAUDE_REFUSALS.iter().any(|refusal| both.contains(refusal)),
        "the key run failed, but not with a Claude Code sign-in failure: {both}"
    );
}
