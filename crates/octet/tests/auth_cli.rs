//! `octet auth`, as a process. Nothing here may reach the real keychain: the
//! macOS login keychain, or the Linux Secret Service. That is enforced, not
//! just meant. Every run goes through `auth`, which first checks the data
//! folder's settings (`guard`) and panics, before spawning anything, unless the
//! store recorded there is the file store. A `set-key` with no recorded store
//! would pick the real keychain, so it panics too.
#![expect(
    clippy::unwrap_used,
    reason = "test code: an unwrap that fails is the test failing"
)]
use octet_testkit::TempDir;
use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Output, Stdio},
};

/// A made-up key.
const DUMMY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
/// What the dummy looks like when shown.
const SHOWN: &str = "sk-ant-usr\u{2026}wxyz";
/// A made-up workspace ID.
const WORKSPACE: &str = "wrkspc_01GpUkrzzqwEzhDNC4kqVigJ";

/// A data folder whose settings record the file store.
fn data(prefix: &str) -> TempDir {
    let dir = TempDir::new(prefix);
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join("settings.json"), r#"{"key_store":"file"}"#).unwrap();
    dir
}

thread_local! {
    /// How many times this test thread has started the binary.
    static SPAWNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Panics unless running `octet auth ARGS` in `dir` is certain to stay off the
/// real keychain: the settings there must record the file store. With no
/// store recorded, only an action that never opens a store may run; `set-key`
/// would pick the real keychain.
fn guard(dir: &Path, args: &[&str]) {
    let text = std::fs::read(dir.join("settings.json")).unwrap_or_default();
    let settings: serde_json::Value = serde_json::from_slice(&text).unwrap_or_default();
    match settings.get("key_store").and_then(|store| store.as_str()) {
        Some("file") => {}
        None if !args.contains(&"set-key") => {}
        other => panic!(
            "refusing to run `octet auth {args:?}`: key_store is {other:?}, not \"file\", \
             so it could reach the real keychain"
        ),
    }
}

/// Runs `octet auth ARGS --journal-dir DIR` with `stdin` as its input, after
/// the guard has agreed to it.
fn auth(dir: &Path, args: &[&str], stdin: &str) -> Output {
    guard(dir, args);
    SPAWNED.set(SPAWNED.get() + 1);
    let mut child = Command::new(env!("CARGO_BIN_EXE_octet"))
        .arg("auth")
        .args(args)
        .arg("--journal-dir")
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The child may exit before reading; a closed pipe is fine then.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn settings(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap()
}

#[test]
fn set_key_reads_stdin_and_never_echoes_it() {
    let dir = data("octet-auth-cli-set");
    let output = auth(dir.path(), &["set-key"], &format!("{DUMMY}\n"));
    assert_eq!(output.status.code(), Some(0), "{}", err(&output));
    for text in [out(&output), err(&output)] {
        assert!(!text.contains(DUMMY), "{text}");
    }
    assert!(
        out(&output).contains(&format!("Saved {SHOWN} in ")),
        "{}",
        out(&output)
    );
    let file = dir.path().join("claude.key");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), DUMMY);
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(out(&output).contains("No keychain service was found, so the key is in "));
}

#[test]
fn set_key_records_the_store_it_used() {
    let dir = TempDir::new("octet-auth-cli-record");
    std::fs::create_dir_all(dir.path()).unwrap();
    // A recorded file store is used as is; nothing is recorded over it.
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"key_store":"file","claude_auth":"key"}"#,
    )
    .unwrap();
    assert_eq!(auth(dir.path(), &["set-key"], DUMMY).status.code(), Some(0));
    let settings = settings(dir.path());
    assert_eq!(settings["key_store"], "file");
    assert_eq!(settings["claude_auth"], "key");
}

#[test]
fn set_key_rejects_an_argument() {
    let dir = data("octet-auth-cli-arg");
    for argument in [DUMMY, "--key", "extra"] {
        let output = auth(dir.path(), &["set-key", argument], "");
        assert_eq!(output.status.code(), Some(2), "{argument}");
        assert!(
            err(&output).contains(
                "octet auth set-key takes no arguments: it asks for the key, or reads it from stdin"
            ),
            "{}",
            err(&output)
        );
        for text in [out(&output), err(&output)] {
            assert!(!text.contains(argument), "{text}");
        }
    }
    assert!(!dir.path().join("claude.key").exists());
}

#[test]
fn set_key_rejects_a_bad_shape() {
    let dir = data("octet-auth-cli-shape");
    let bad = "sk-ant-usr-tooshort";
    let output = auth(dir.path(), &["set-key"], &format!("{bad}\n"));
    assert_eq!(output.status.code(), Some(1));
    for text in [out(&output), err(&output)] {
        assert!(!text.contains(bad), "{text}");
    }
    assert!(!dir.path().join("claude.key").exists());
    let output = auth(dir.path(), &["set-key"], "");
    assert_eq!(output.status.code(), Some(1), "an empty line is not a key");
    assert!(!dir.path().join("claude.key").exists());
}

#[test]
fn status_shows_redacted_key_and_workspace() {
    let dir = data("octet-auth-cli-status");
    let output = auth(dir.path(), &[], "");
    assert_eq!(
        out(&output),
        "Claude sign-in: subscription (default for new sessions)\nKey: none\nWorkspace: none\n"
    );
    assert_eq!(auth(dir.path(), &["set-key"], DUMMY).status.code(), Some(0));
    assert_eq!(
        auth(dir.path(), &["set-workspace", WORKSPACE], "")
            .status
            .code(),
        Some(0)
    );
    assert_eq!(auth(dir.path(), &["use", "key"], "").status.code(), Some(0));
    for args in [&[][..], &["status"][..]] {
        let output = auth(dir.path(), args, "");
        let shown = out(&output);
        assert_eq!(
            shown,
            format!(
                "Claude sign-in: key (default for new sessions)\nKey: {SHOWN} (in {}, owner-only)\nWorkspace: {WORKSPACE}\n",
                std::fs::canonicalize(dir.path())
                    .unwrap()
                    .join("claude.key")
                    .display()
            )
        );
        assert!(!shown.contains(DUMMY));
    }
}

#[test]
fn use_key_without_a_key_warns() {
    let dir = data("octet-auth-cli-use");
    let output = auth(dir.path(), &["use", "key"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        out(&output),
        "New Claude sessions will use your key\nNo key stored yet: run octet auth set-key\n"
    );
    assert_eq!(settings(dir.path())["claude_auth"], "key");
    let output = auth(dir.path(), &["use", "subscription"], "");
    assert_eq!(
        out(&output),
        "New Claude sessions will use the subscription\n"
    );
    assert_eq!(settings(dir.path())["claude_auth"], "subscription");
    // With a key stored there is nothing to warn about.
    auth(dir.path(), &["set-key"], DUMMY);
    let output = auth(dir.path(), &["use", "key"], "");
    assert_eq!(out(&output), "New Claude sessions will use your key\n");
    // Anything else is a usage error.
    let output = auth(dir.path(), &["use", "both"], "");
    assert_eq!(output.status.code(), Some(2));
    assert!(!err(&output).contains("both"), "{}", err(&output));
}

#[test]
fn clear_key_removes_the_file() {
    let dir = data("octet-auth-cli-clear");
    auth(dir.path(), &["set-key"], DUMMY);
    assert!(dir.path().join("claude.key").exists());
    let output = auth(dir.path(), &["clear-key"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(out(&output), "Removed the key\n");
    assert!(!dir.path().join("claude.key").exists());
    assert!(settings(dir.path()).get("key_store").is_none());
    assert_eq!(
        out(&auth(dir.path(), &["status"], "")).lines().nth(1),
        Some("Key: none")
    );
}

#[test]
fn clear_key_with_nothing_stored_says_so() {
    // Nothing may follow a clear in a test: it unrecords the file store, and a
    // later `set-key` would pick the real keychain.
    let dir = data("octet-auth-cli-clear-empty");
    let output = auth(dir.path(), &["clear-key"], "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(out(&output), "No key was stored\n");
    assert!(settings(dir.path()).get("key_store").is_none());
}

#[test]
fn set_workspace_checks_the_shape_and_can_clear() {
    let dir = data("octet-auth-cli-workspace");
    let output = auth(dir.path(), &["set-workspace", "nonsense"], "");
    assert_eq!(output.status.code(), Some(2));
    assert!(!err(&output).contains("nonsense"), "{}", err(&output));
    assert!(settings(dir.path()).get("workspace").is_none());
    assert_eq!(
        auth(dir.path(), &["set-workspace", WORKSPACE], "")
            .status
            .code(),
        Some(0)
    );
    assert_eq!(settings(dir.path())["workspace"], WORKSPACE);
    assert_eq!(
        auth(dir.path(), &["set-workspace", "--clear"], "")
            .status
            .code(),
        Some(0)
    );
    assert!(settings(dir.path()).get("workspace").is_none());
    for args in [
        &["set-workspace"][..],
        &["set-workspace", "--clear", WORKSPACE][..],
    ] {
        assert_eq!(
            auth(dir.path(), args, "").status.code(),
            Some(2),
            "{args:?}"
        );
    }
}

#[test]
fn other_usage_errors_exit_2_without_echoing() {
    let dir = data("octet-auth-cli-usage");
    for args in [
        &["nonsense"][..],
        &["status", DUMMY][..],
        &["clear-key", "x"][..],
    ] {
        let output = auth(dir.path(), args, "");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        for text in [out(&output), err(&output)] {
            assert!(
                !text.contains(DUMMY) && !text.contains("nonsense"),
                "{text}"
            );
        }
    }
    let help = auth(dir.path(), &["--help"], "");
    assert_eq!(help.status.code(), Some(0));
    assert!(out(&help).contains("octet auth"), "{}", out(&help));
}

#[test]
fn the_guard_stops_a_set_key_that_could_reach_the_real_keychain() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let dir = TempDir::new("octet-auth-cli-guard");
    std::fs::create_dir_all(dir.path()).unwrap();
    let spawned = SPAWNED.get();
    let refused = |dir: &Path| {
        let caught = catch_unwind(AssertUnwindSafe(|| auth(dir, &["set-key"], DUMMY)));
        let message = caught.expect_err("the guard must panic");
        let text = message
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(text.contains("refusing to run"), "{text}");
        assert!(!text.contains(DUMMY), "{text}");
    };
    // No settings at all: `set-key` would pick the real keychain.
    refused(dir.path());
    // Settings with no store recorded.
    std::fs::write(dir.path().join("settings.json"), r#"{"claude_auth":"key"}"#).unwrap();
    refused(dir.path());
    // The keychain recorded: even a read would touch it.
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"key_store":"keychain"}"#,
    )
    .unwrap();
    refused(dir.path());
    let caught = catch_unwind(AssertUnwindSafe(|| auth(dir.path(), &["status"], "")));
    assert!(caught.is_err(), "status would read the real keychain");
    // Not one of those started the binary.
    assert_eq!(SPAWNED.get(), spawned, "the binary was started");
    assert!(!dir.path().join("claude.key").exists());
    // An action that never opens a store may run with none recorded.
    std::fs::write(dir.path().join("settings.json"), "{}").unwrap();
    assert_eq!(auth(dir.path(), &["status"], "").status.code(), Some(0));
    assert_eq!(SPAWNED.get(), spawned + 1);
}

#[test]
fn key_mode_with_no_key_stored_exits_2_before_a_session_starts() {
    let no_key = "No key stored: run octet auth set-key, or use --auth subscription";
    // The file store named and empty, then no settings at all (no store is
    // named, so none is opened).
    for named in [true, false] {
        let dir = if named {
            data("octet-auth-cli-no-key")
        } else {
            let dir = TempDir::new("octet-auth-cli-no-settings");
            std::fs::create_dir_all(dir.path()).unwrap();
            dir
        };
        let args = ["--engine", "claude", "--auth", "key", "-p", "hello"];
        guard(dir.path(), &args);
        let output = Command::new(env!("CARGO_BIN_EXE_octet"))
            .args(args)
            .arg("--journal-dir")
            .arg(dir.path())
            .arg("--cwd")
            .arg(dir.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{}", err(&output));
        assert!(err(&output).contains(no_key), "{}", err(&output));
        // No session started, so no journal was written.
        let left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "settings.json")
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}
