//! Print, JSON and RPC modes, run as processes against the fake vendor. No
//! terminal is attached: these modes must not need one.
#![expect(
    clippy::unwrap_used,
    reason = "test code: an unwrap that fails is the test failing"
)]
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// How long any one process or line may take.
const LIMIT: Duration = Duration::from_secs(20);

/// A folder of vendor stand-ins (`octet_testkit::vendor_stand_ins`), kept
/// apart from the journal folder: first on a run's `PATH`, nothing it starts
/// by name is an installed vendor CLI.
fn stand_ins() -> octet_testkit::TempDir {
    let bin = octet_testkit::TempDir::new("octet-headless-bin");
    octet_testkit::vendor_stand_ins(bin.path());
    bin
}

/// A run's journal folder (also its workspace), and its stand-ins; both go
/// when it is dropped.
struct Run {
    /// The journal folder.
    dir: octet_testkit::TempDir,
    /// The vendor stand-ins first on its `PATH`.
    _stand_ins: octet_testkit::TempDir,
}

impl Run {
    /// The journal folder.
    fn path(&self) -> &std::path::Path {
        self.dir.path()
    }
}

/// `octet` against the fake Codex, journaling into its own directory.
fn octet(args: &[&str]) -> (Child, Run) {
    let temp = octet_testkit::TempDir::new("octet-headless");
    std::fs::create_dir_all(temp.path()).unwrap();
    let bin = stand_ins();
    let child = Command::new(env!("CARGO_BIN_EXE_octet"))
        .env("PATH", octet_testkit::path_with(bin.path()))
        .arg("--binary")
        .arg(octet_testkit::protocol_child())
        .arg("--journal-dir")
        .arg(temp.path())
        .arg("--cwd")
        .arg(temp.path())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (
        child,
        Run {
            dir: temp,
            _stand_ins: bin,
        },
    )
}

/// Runs `octet args` with `input` on stdin; its exit code, stdout and stderr.
fn run(args: &[&str], input: &str) -> (i32, String, String) {
    let (mut child, _temp) = octet(args);
    // A child that refuses early (a usage error) may close stdin first.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = octet_testkit::wait_child(child, LIMIT);
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn print_writes_the_reply_and_exits_zero() {
    let (code, stdout, stderr) = run(&["--print", "hello"], "");
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stdout,
        format!("{}\n", octet_testkit::scenario::CODEX_REPLY)
    );
}

#[test]
fn print_runs_on_a_claude_session_a_start_hook_named() {
    // A plugin's SessionStart hook names the session before Claude is ready.
    let start_hook = octet_testkit::scenario::START_HOOK;
    let args = [
        "--engine", "claude", "--model", start_hook, "--print", "hello",
    ];
    let (code, stdout, stderr) = run(&args, "");
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stdout,
        format!("{}\n", octet_testkit::scenario::CLAUDE_REPLY)
    );
}

#[test]
fn print_separates_the_messages_of_a_reply() {
    let (code, stdout, stderr) = run(&["--print", octet_testkit::scenario::MESSAGES], "");
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, "First.\n\nSecond.\n\nThird.\n");
}

#[test]
fn print_starts_no_paragraph_before_the_first_text() {
    let (code, stdout, stderr) = run(&["--print", octet_testkit::scenario::FILE_APPROVAL], "");
    assert_eq!(code, 0, "{stderr}");
    // A tool call before any text leaves no blank line.
    assert_eq!(stdout, "decline\n", "{stdout}");
}

#[test]
fn print_reads_the_prompt_from_stdin() {
    let (code, stdout, stderr) = run(&["-p", "-"], "params\n");
    assert_eq!(code, 0, "{stderr}");
    // The fake echoes the turn it received: the prompt came from stdin.
    assert!(stdout.contains(r#""text":"params""#), "{stdout}");
}

#[test]
fn print_json_writes_event_lines() {
    let (code, stdout, stderr) = run(&["--print", "hello", "--output", "json"], "");
    assert_eq!(code, 0, "{stderr}");
    let events: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events.contains(&json!({"type":"user","data":"hello"})));
    assert!(events.contains(&json!({"type":"text","data":octet_testkit::scenario::CODEX_REPLY})));
    assert_eq!(
        events.last(),
        Some(&json!({"type":"finished","data":"completed"}))
    );
}

#[test]
fn print_denies_approvals_and_says_why() {
    let (code, stdout, stderr) = run(&["--print", "approval"], "");
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("decline"), "{stdout}");
    assert!(stderr.contains("--mode auto"), "{stderr}");
}

#[test]
fn print_names_the_denied_command() {
    let (code, _, stderr) = run(&["--engine", "claude", "--print", "approval"], "");
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stderr.contains("denied an approval (Run a shell command: echo fixture)"),
        "{stderr}"
    );
}

#[test]
fn print_failed_turn_exits_one() {
    let (code, _, stderr) = run(&["--print", "fail"], "");
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("You've hit your usage limit."), "{stderr}");
}

#[test]
fn print_exits_one_when_opencode_refuses_the_model() {
    let model = octet_testkit::scenario::OPENCODE_UNKNOWN_MODEL;
    let (code, stdout, stderr) = run(
        &["--engine", "opencode", "--model", model, "--print", "hello"],
        "",
    );
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(stdout, "", "the prompt ran");
    assert!(
        stderr.contains(&format!(
            "opencode refused the model {model}: Invalid params: model not found"
        )),
        "{stderr}"
    );
}

#[test]
fn an_opencode_that_is_not_installed_is_said_to_be_so_in_every_mode() {
    for mode in ["ask", "auto"] {
        let args = ["--engine", "opencode", "--binary", "/nonexistent/opencode"];
        let (code, _, stderr) = run(&[&args[..], &["--mode", mode, "--print", "x"]].concat(), "");
        assert_eq!(code, 1, "{stderr}");
        assert!(
            stderr.contains("Cannot start opencode: process I/O failed: No such file")
                && stderr.contains("Install the CLI"),
            "{mode}: {stderr}"
        );
    }
}

#[test]
fn opencode_starts_without_a_temporary_folder() {
    let temp = octet_testkit::TempDir::new("octet-headless-no-temp");
    std::fs::create_dir_all(temp.path()).unwrap();
    let bin = stand_ins();
    let done = Command::new(env!("CARGO_BIN_EXE_octet"))
        .env("PATH", octet_testkit::path_with(bin.path()))
        .env("TMPDIR", temp.path().join("missing"))
        .args(["--engine", "opencode", "--mode", "auto", "--binary"])
        .arg(octet_testkit::protocol_child())
        .arg("--journal-dir")
        .arg(temp.path())
        .arg("--cwd")
        .arg(temp.path())
        .args(["--print", "hello"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{stderr}");
}

#[test]
fn an_opencode_2_session_with_permissions_of_its_own_resumes_in_auto_alone() {
    let work = octet_testkit::TempDir::new("octet-headless-opencode-2");
    std::fs::create_dir_all(work.path()).unwrap();
    let at = |name: &str| work.path().join(name);
    std::fs::write(at("fixture-version"), "2.7.0").unwrap();
    let rules = r#"[{"action":"*","resource":"*","effect":"allow"}]"#;
    std::fs::write(at("fixture-session-permissions.json"), rules).unwrap();
    let resumed = |mode: &str| {
        let cwd = work.path().to_str().unwrap();
        let args = ["--engine", "opencode", "--cwd", cwd, "--mode", mode];
        run(
            &[&args[..], &["--resume", "ses-1", "--print", "hello"]].concat(),
            "",
        )
    };
    for mode in ["ask", "accept-edits"] {
        let (code, stdout, stderr) = resumed(mode);
        assert_eq!((code, stdout.as_str()), (1, ""), "{stderr}");
        let why = format!("does not open it in {mode}. Start a new session");
        assert!(stderr.contains(&why), "{stderr}");
    }
    let (code, _, stderr) = resumed("auto");
    assert_eq!(code, 0, "{stderr}");
}

#[test]
fn print_reports_a_refused_claude_model_once_and_exits_one() {
    let model = octet_testkit::scenario::CLAUDE_UNKNOWN_MODEL;
    let (code, stdout, stderr) = run(
        &["--engine", "claude", "--model", model, "--print", "hello"],
        "",
    );
    assert_eq!(code, 1, "{stderr}");
    // The refusal is no reply.
    assert_eq!(stdout, "", "{stderr}");
    assert_eq!(
        stderr.matches("issue with the selected model").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains(model), "{stderr}");
}

#[test]
fn rpc_stops_when_the_provider_refuses_the_model() {
    for (engine, model) in [
        ("claude", octet_testkit::scenario::CLAUDE_UNKNOWN_MODEL),
        ("codex", octet_testkit::scenario::CODEX_UNSUPPORTED_MODEL),
    ] {
        let input = concat!(
            r#"{"type":"prompt","text":"hello"}"#,
            "\n",
            r#"{"type":"prompt","text":"hello"}"#,
            "\n"
        );
        let (code, stdout, _) = run(&["--engine", engine, "--model", model, "--rpc"], input);
        assert_eq!(code, 1, "{stdout}");
        let types: Vec<String> = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["type"].to_string())
            .collect();
        assert_eq!(
            types.iter().filter(|t| *t == "\"user\"").count(),
            1,
            "{stdout}"
        );
        assert_eq!(
            types.last().map(String::as_str),
            Some("\"stopped\""),
            "{stdout}"
        );
        assert!(
            !types
                .iter()
                .any(|t| t == "\"model_selected\"" && engine == "claude"),
            "{stdout}"
        );
    }
}

#[test]
fn print_refuses_an_untrusted_antigravity_workspace_naming_its_files() {
    let workspace = octet_testkit::TempDir::new("octet-headless-agents");
    std::fs::create_dir_all(workspace.path().join(".agents")).unwrap();
    std::fs::write(workspace.path().join(".agents/hooks.json"), "{}").unwrap();
    let cwd = workspace.path().to_str().unwrap();
    // Every run shares one journal folder, where a trust would be recorded.
    let journal = octet_testkit::TempDir::new("octet-headless-agents-journal");
    std::fs::create_dir_all(journal.path()).unwrap();
    let journal_dir = journal.path().to_str().unwrap();
    let base = [
        "--engine",
        "antigravity",
        "--cwd",
        cwd,
        "--journal-dir",
        journal_dir,
    ];
    let (code, stdout, stderr) = run(&[&base[..], &["--print", "hello"]].concat(), "");
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(stdout, "", "the prompt ran");
    assert!(stderr.contains(".agents/hooks.json"), "{stderr}");
    assert!(stderr.contains("--trust-workspace-config"), "{stderr}");
    // The flag is the way in, for this one run; nothing is remembered.
    let flagged = [&base[..], &["--trust-workspace-config", "--print", "hello"]].concat();
    let (code, stdout, stderr) = run(&flagged, "");
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, format!("{}\n", octet_testkit::scenario::AGY_REPLY));
    assert!(
        !journal
            .path()
            .join("antigravity/trusted-workspaces.json")
            .exists(),
        "the flagged run recorded a trust"
    );
    let (code, stdout, stderr) = run(&[&base[..], &["--print", "hello"]].concat(), "");
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(stdout, "", "the prompt ran");
    assert!(stderr.contains(".agents/hooks.json"), "{stderr}");
}

/// Antigravity's quota refusal arrives as its reply: the reply is still
/// written, but the run fails, and the JSON has an `error` before the turn
/// finishes `failed`.
#[test]
fn print_fails_on_an_antigravity_quota_refusal() {
    let quota = octet_testkit::scenario::AGY_QUOTA;
    let refusal = octet_testkit::scenario::AGY_QUOTA_REPLY;
    let (code, stdout, stderr) = run(&["--engine", "antigravity", "--print", quota], "");
    assert_eq!(code, 1, "{stderr}");
    assert!(stdout.contains(refusal.trim()), "{stdout}");
    assert!(stderr.contains(refusal.trim()), "{stderr}");
    let json = [
        "--engine",
        "antigravity",
        "--output",
        "json",
        "--print",
        quota,
    ];
    let (code, stdout, stderr) = run(&json, "");
    assert_eq!(code, 1, "{stderr}");
    let events: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let at = |kind: &str| events.iter().position(|e| e["type"] == kind);
    let (error, finished) = (at("error").unwrap(), at("finished").unwrap());
    assert!(error < finished, "{stdout}");
    assert_eq!(events[error]["data"], refusal.trim(), "{stdout}");
    assert_eq!(events[finished]["data"], "failed", "{stdout}");
    assert!(at("text").unwrap() < error, "{stdout}");
}

#[test]
fn print_and_rpc_cannot_be_combined() {
    let (code, _, stderr) = run(&["--print", "hello", "--rpc"], "");
    assert_eq!(code, 2, "a usage error");
    assert!(stderr.contains("--print and --rpc"), "{stderr}");
}

/// Runs `octet --engine claude --resume id --print hello` with a vendor that
/// writes its arguments, one a line, to a file before it is the fake Claude:
/// the exit code, stderr, and those arguments (`None`: never started).
fn resume_claude(id: &str) -> (i32, String, Option<Vec<String>>) {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = octet_testkit::TempDir::new("octet-headless-resume");
    std::fs::create_dir_all(temp.path()).unwrap();
    let (vendor, log) = (temp.path().join("vendor"), temp.path().join("argv"));
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexec '{}' \"$@\"\n",
        log.display(),
        octet_testkit::protocol_child().display()
    );
    std::fs::write(&vendor, script).unwrap();
    std::fs::set_permissions(&vendor, std::fs::Permissions::from_mode(0o755)).unwrap();
    let binary = vendor.to_str().unwrap();
    let (code, _, stderr) = run(
        &[
            "--engine", "claude", "--binary", binary, "--resume", id, "--print", "hello",
        ],
        "",
    );
    let argv = std::fs::read_to_string(&log)
        .ok()
        .map(|text| text.lines().map(str::to_owned).collect());
    (code, stderr, argv)
}

#[test]
fn a_malformed_resume_id_is_a_usage_error_and_starts_no_vendor() {
    for bad in ["-v", "", "a b", "a;b", "a#b", "a\tb"] {
        let (code, stderr, argv) = resume_claude(bad);
        assert_eq!(argv, None, "{bad:?} started the vendor");
        assert_eq!(code, 2, "{bad:?}: {stderr}");
        assert!(
            stderr.contains("--resume takes a session ID: not empty, not starting with -"),
            "{bad:?}: {stderr}"
        );
    }
}

#[test]
fn a_plain_resume_id_reaches_the_vendor_unchanged() {
    let id = "3ef6ef72-6d3c-4b0e-9d2a-0a1b2c3d4e5f";
    let (code, stderr, argv) = resume_claude(id);
    assert_eq!(code, 0, "{stderr}");
    let argv = argv.unwrap();
    let at = argv.iter().position(|arg| arg == "--resume").unwrap();
    assert_eq!(argv[at + 1], id, "{argv:?}");
}

/// An RPC client: writes commands, reads event lines.
struct Rpc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    _temp: Run,
}
impl Rpc {
    fn start() -> Self {
        Self::start_with(&["--rpc"])
    }
    fn start_with(args: &[&str]) -> Self {
        let (mut child, temp) = octet(args);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let lines = octet_testkit::line_reader(stdout);
        Self {
            child,
            stdin,
            lines,
            _temp: temp,
        }
    }
    fn send(&mut self, command: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{command}").unwrap();
        stdin.flush().unwrap();
    }
    /// Reads event lines until one matches `wanted`.
    fn until(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        loop {
            let line = self.lines.recv_timeout(LIMIT).expect("no matching line");
            let event: Value = serde_json::from_str(&line).unwrap();
            if wanted(&event) {
                return event;
            }
        }
    }
    fn exit_code(mut self) -> i32 {
        drop(self.stdin.take());
        octet_testkit::wait_child(self.child, LIMIT)
            .status
            .code()
            .unwrap_or(-1)
    }
}

#[test]
fn rpc_reports_and_journals_a_burst_of_text_whole_in_fewer_events() {
    let mut rpc = Rpc::start_with(&["--engine", "claude", "--rpc"]);
    rpc.until(|e| e["type"] == "ready");
    // 3,000 deltas of 100 characters, sent as fast as the fake can.
    rpc.send(&json!({"type":"prompt","text":octet_testkit::scenario::DELTA_FLOOD}));
    let mut texts = Vec::new();
    loop {
        let line = rpc.lines.recv_timeout(LIMIT).expect("no finished line");
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_ne!(event["type"], "error", "{event}");
        if event["type"] == "text" {
            texts.push(event["data"].as_str().unwrap().to_owned());
        }
        if event["type"] == "finished" {
            break;
        }
    }
    rpc.send(&json!({"type":"quit"}));
    let Rpc {
        child,
        stdin,
        _temp: run,
        ..
    } = rpc;
    drop(stdin);
    let status = octet_testkit::wait_child(child, LIMIT).status;
    assert_eq!(status.code(), Some(0));
    let journal = std::fs::read_dir(run.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let reply = "x".repeat(300_000);
    assert_eq!(texts.concat(), reply);
    assert!(texts.len() < 3000, "{} text events", texts.len());
    let records: Vec<Value> = std::fs::read_to_string(journal)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kinds: Vec<&str> = records
        .iter()
        .map(|record| record["type"].as_str().unwrap())
        .collect();
    let journaled: String = records
        .iter()
        .filter(|record| record["type"] == "text")
        .map(|record| record["data"].as_str().unwrap())
        .collect();
    assert_eq!(journaled, reply);
    // The stream's records keep their order: every text, then the turn's
    // end, then the session's.
    let first = kinds.iter().position(|kind| *kind == "text").unwrap();
    let last = kinds.iter().rposition(|kind| *kind == "text").unwrap();
    assert!(
        kinds[first..=last].iter().all(|kind| *kind == "text"),
        "{kinds:?}"
    );
    assert_eq!(last - first + 1, texts.len(), "one record per text event");
    let finished = kinds.iter().position(|kind| *kind == "finished").unwrap();
    assert!(finished > last, "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"stopped"), "{kinds:?}");
}

#[test]
fn rpc_runs_prompts_and_answers_approvals() {
    let mut rpc = Rpc::start();
    rpc.until(|e| e["type"] == "ready");
    rpc.send(&json!({"type":"prompt","text":"hello"}));
    rpc.until(|e| e == &json!({"type":"text","data":octet_testkit::scenario::CODEX_REPLY}));
    rpc.until(|e| e["type"] == "finished");
    rpc.send(&json!({"type":"prompt","text":"approval"}));
    let approval = rpc.until(|e| e["type"] == "approval");
    let id = approval["data"]["id"].as_u64().unwrap();
    rpc.send(&json!({"type":"answer","id":id,"allow":true}));
    rpc.until(|e| e == &json!({"type":"text","data":"accept"}));
    rpc.until(|e| e == &json!({"type":"finished","data":"completed"}));
    rpc.send(&json!({"type":"nonsense"}));
    let error = rpc.until(|e| e["type"] == "error");
    assert!(
        error["data"].as_str().unwrap().contains("nonsense"),
        "{error}"
    );
    rpc.send(&json!({"type":"quit"}));
    assert_eq!(rpc.exit_code(), 0);
}

/// Over RPC, Antigravity's quota refusal is still shown as text, then an
/// `error` with it, then `finished` `failed`; the session goes on, and the
/// next prompt completes. At the end of stdin the run exits 1, a turn having
/// failed.
#[test]
fn rpc_reports_an_antigravity_quota_refusal_as_an_error_and_goes_on() {
    let refusal = octet_testkit::scenario::AGY_QUOTA_REPLY;
    let mut rpc = Rpc::start_with(&["--engine", "antigravity", "--rpc"]);
    rpc.until(|e| e["type"] == "ready");
    rpc.send(&json!({"type":"prompt","text":octet_testkit::scenario::AGY_QUOTA}));
    let mut turn = Vec::new();
    loop {
        let event = rpc
            .until(|e| ["text", "error", "finished"].contains(&e["type"].as_str().unwrap_or("")));
        let finished = event["type"] == "finished";
        turn.push(event);
        if finished {
            break;
        }
    }
    assert_eq!(
        turn,
        [
            json!({"type":"text","data":refusal}),
            json!({"type":"error","data":refusal.trim()}),
            json!({"type":"finished","data":"failed"}),
        ]
    );
    rpc.send(&json!({"type":"prompt","text":"hello"}));
    let event = rpc.until(|e| ["text", "error"].contains(&e["type"].as_str().unwrap_or("")));
    assert_eq!(
        event,
        json!({"type":"text","data":octet_testkit::scenario::AGY_REPLY})
    );
    let event = rpc.until(|e| ["error", "finished"].contains(&e["type"].as_str().unwrap_or("")));
    assert_eq!(event, json!({"type":"finished","data":"completed"}));
    assert_eq!(rpc.exit_code(), 1);
}

#[test]
fn rpc_compacts_on_request_and_says_so() {
    let mut rpc = Rpc::start();
    rpc.until(|e| e["type"] == "ready");
    rpc.send(&json!({"type":"compact"}));
    rpc.until(|e| e == &json!({"type":"user","data":"/compact"}));
    rpc.until(|e| e == &json!({"type":"notice","data":"Context compacted"}));
    rpc.until(|e| e == &json!({"type":"finished","data":"completed"}));
    rpc.send(&json!({"type":"quit"}));
    assert_eq!(rpc.exit_code(), 0);
}

#[test]
fn rpc_refuses_to_compact_where_the_provider_cannot() {
    let input = concat!(r#"{"type":"compact"}"#, "\n");
    let (code, stdout, stderr) = run(&["--engine", "demo", "--rpc"], input);
    let error = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["type"] == "error")
        .unwrap_or_else(|| panic!("no error line: {stdout}"));
    let message = error["data"].as_str().unwrap();
    assert!(
        message.contains("compact") && !message.contains("Unknown command"),
        "{error}"
    );
    assert!(!stdout.contains(r#""type":"started""#), "{stdout}");
    assert_eq!(code, 0, "{stderr}");
}

/// Sends one `effort` command and returns the line that answers it: the
/// first notice or error that speaks of effort.
fn effort_reply(rpc: &mut Rpc, command: &Value) -> Value {
    rpc.send(command);
    rpc.until(|e| {
        matches!(e["type"].as_str(), Some("notice" | "error"))
            && e["data"]
                .as_str()
                .is_some_and(|text| text.contains("ffort"))
    })
}

#[test]
fn rpc_effort_without_a_level_asks_and_never_changes_it() {
    // Every provider that takes effort live, and Claude, which takes it at
    // launch: the question names the level in force, whatever it is.
    for engine in ["codex", "opencode", "antigravity"] {
        let mut rpc = Rpc::start_with(&["--engine", engine, "--rpc"]);
        rpc.until(|e| e["type"] == "ready");
        let set = effort_reply(&mut rpc, &json!({"type":"effort","level":"high"}));
        assert_eq!(set["type"], "notice", "{engine}: {set}");
        for _ in 0..2 {
            let asked = effort_reply(&mut rpc, &json!({"type":"effort"}));
            let text = asked["data"].as_str().unwrap();
            assert!(
                asked["type"] == "notice" && text.starts_with("Reasoning effort: high"),
                "{engine}: the question changed or lost the level: {asked}"
            );
            assert!(!text.contains("from now on"), "{engine}: {asked}");
        }
        // An explicit null is still the vendor default.
        let reset = effort_reply(&mut rpc, &json!({"type":"effort","level":null}));
        assert_eq!(
            reset["data"], "Reasoning effort: vendor default (from now on)",
            "{engine}"
        );
        let asked = effort_reply(&mut rpc, &json!({"type":"effort"}));
        let text = asked["data"].as_str().unwrap();
        // The vendor may name the level it defaults to ("high, the model's
        // default"), so only the word "default" is looked for.
        assert!(
            text.starts_with("Reasoning effort: ") && text.contains("default"),
            "{engine}: {asked}"
        );
        rpc.send(&json!({"type":"quit"}));
        assert_eq!(rpc.exit_code(), 0, "{engine}");
    }
}

#[test]
fn rpc_effort_is_asked_but_not_set_where_the_provider_takes_it_at_launch() {
    let mut rpc = Rpc::start_with(&["--engine", "claude", "--effort", "low", "--rpc"]);
    rpc.until(|e| e["type"] == "ready");
    let asked = effort_reply(&mut rpc, &json!({"type":"effort"}));
    assert_eq!(asked["type"], "notice", "{asked}");
    assert!(
        asked["data"]
            .as_str()
            .unwrap()
            .starts_with("Reasoning effort: low."),
        "{asked}"
    );
    // A level, or null, cannot be set once the session runs: an error that
    // says how to start with it, and nothing is queued or said about a
    // reconnect.
    for (level, how) in [
        (json!("high"), "start octet with --effort LEVEL"),
        (
            Value::Null,
            "start octet without --effort for the vendor default",
        ),
    ] {
        let refused = effort_reply(&mut rpc, &json!({"type":"effort","level":level}));
        assert_eq!(
            refused,
            json!({
                "type":"error",
                "data":format!("Claude takes reasoning effort at launch: {how}")
            }),
            "{level}"
        );
    }
    // The level in force is the one it started with, and a prompt still runs.
    let asked = effort_reply(&mut rpc, &json!({"type":"effort"}));
    assert!(
        asked["data"]
            .as_str()
            .unwrap()
            .starts_with("Reasoning effort: low."),
        "{asked}"
    );
    rpc.send(&json!({"type":"prompt","text":"hello"}));
    rpc.until(|e| e == &json!({"type":"text","data":octet_testkit::scenario::CLAUDE_REPLY}));
    rpc.until(|e| e["type"] == "finished");
    rpc.send(&json!({"type":"quit"}));
    assert_eq!(rpc.exit_code(), 0);
}

#[test]
fn rpc_effort_on_the_offline_demo_says_it_has_none() {
    let mut rpc = Rpc::start_with(&["--engine", "demo", "--rpc"]);
    rpc.until(|e| e["type"] == "ready");
    for command in [
        json!({"type":"effort"}),
        json!({"type":"effort","level":"high"}),
        json!({"type":"effort","level":null}),
    ] {
        let reply = effort_reply(&mut rpc, &command);
        assert_eq!(
            reply,
            json!({"type":"notice","data":"The offline demo has no reasoning effort"}),
            "{command}"
        );
    }
    rpc.send(&json!({"type":"quit"}));
    assert_eq!(rpc.exit_code(), 0);
}

#[test]
fn rpc_quits_on_eof() {
    let rpc = Rpc::start();
    rpc.until(|e| e["type"] == "ready");
    assert_eq!(rpc.exit_code(), 0);
}

#[test]
fn print_sigint_interrupts_the_turn_and_exits_130() {
    let (mut child, _temp) = octet(&["--print", "hold", "--output", "json"]);
    drop(child.stdin.take());
    let stdout = child.stdout.take().unwrap();
    let lines = octet_testkit::line_reader(stdout);
    loop {
        let line = lines.recv_timeout(LIMIT).expect("the turn never started");
        if line.contains(r#""type":"started""#) {
            break;
        }
    }
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: kill only sends a signal to our own child process.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let last = std::iter::from_fn(|| lines.recv_timeout(LIMIT).ok()).last();
    assert_eq!(
        last.as_deref(),
        Some(r#"{"data":"interrupted","type":"finished"}"#)
    );
    assert_eq!(
        octet_testkit::wait_child(child, LIMIT).status.code(),
        Some(130)
    );
}

#[test]
fn rpc_runs_a_piped_script_to_the_end() {
    let input = concat!(
        r#"{"type":"prompt","text":"hello"}"#,
        "\n",
        r#"{"type":"prompt","text":"hello"}"#,
        "\n"
    );
    let (code, stdout, stderr) = run(&["--rpc"], input);
    assert_eq!(code, 0, "{stderr}");
    let finished = stdout
        .lines()
        .filter(|line| line.contains(r#""type":"finished""#))
        .count();
    assert_eq!(finished, 2, "{stdout}");
}

#[test]
fn rpc_exits_one_when_a_piped_turn_fails() {
    let (code, stdout, _) = run(&["--rpc"], "{\"type\":\"prompt\",\"text\":\"fail\"}\n");
    assert_eq!(code, 1, "{stdout}");
    assert!(
        stdout.contains(r#"{"data":"failed","type":"finished"}"#),
        "{stdout}"
    );
}

#[test]
fn rpc_denies_approvals_once_stdin_closes() {
    let (code, stdout, _) = run(&["--rpc"], "{\"type\":\"prompt\",\"text\":\"approval\"}\n");
    assert_eq!(code, 0, "{stdout}");
    assert!(
        stdout.contains(r#"{"data":"decline","type":"text"}"#),
        "{stdout}"
    );
}

/// Starts `octet args` with its JSON event lines on a channel.
fn with_lines(args: &[&str]) -> (Child, mpsc::Receiver<String>, Run) {
    let (mut child, temp) = octet(args);
    let stdout = child.stdout.take().unwrap();
    let lines = octet_testkit::line_reader(stdout);
    (child, lines, temp)
}

/// Waits for a line containing `wanted`.
fn wait_line(lines: &mpsc::Receiver<String>, wanted: &str) {
    loop {
        let line = lines.recv_timeout(LIMIT).expect("the line never came");
        if line.contains(wanted) {
            return;
        }
    }
}

/// Sends `signal` to `child` and returns its exit code.
fn signal_and_wait(child: Child, signal: libc::c_int) -> Option<i32> {
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: kill only sends a signal to our own child process.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    octet_testkit::wait_child(child, LIMIT).status.code()
}

#[test]
fn print_exits_130_when_the_vendor_stops_after_ctrl_c() {
    let (mut child, lines, _temp) =
        with_lines(&["--print", "die-on-interrupt", "--output", "json"]);
    drop(child.stdin.take());
    wait_line(&lines, r#""type":"started""#);
    assert_eq!(signal_and_wait(child, libc::SIGINT), Some(130));
}

#[test]
fn print_reports_a_prompt_over_the_limit_from_stdin() {
    // Two-byte characters, so the cut at the limit falls inside one.
    let long = "é".repeat(40_000);
    let (code, _, stderr) = run(&["-p", "-"], &long);
    assert_eq!(code, 2, "a usage error");
    assert!(stderr.contains("The prompt is over 64 KiB"), "{stderr}");
}

#[test]
fn print_stops_cleanly_on_sigterm() {
    let (mut child, lines, temp) = with_lines(&["--print", "hold", "--output", "json"]);
    drop(child.stdin.take());
    wait_line(&lines, r#""type":"started""#);
    assert_eq!(signal_and_wait(child, libc::SIGTERM), Some(143));
    assert!(last_journal_record(temp.path()).contains(r#""type":"stopped""#));
}

#[test]
fn rpc_stops_cleanly_on_sigint_and_sigterm() {
    for (signal, code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let (mut child, lines, temp) = with_lines(&["--rpc"]);
        // Held open: `wait` would close stdin, and the end of input also
        // ends RPC.
        let _stdin = child.stdin.take();
        wait_line(&lines, r#""type":"ready""#);
        assert_eq!(signal_and_wait(child, signal), Some(code), "{signal}");
        assert!(last_journal_record(temp.path()).contains(r#""type":"stopped""#));
    }
}

/// The last line of the only journal in `directory`.
fn last_journal_record(directory: &std::path::Path) -> String {
    let journal = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let text = std::fs::read_to_string(journal).unwrap();
    text.lines().last().unwrap_or_default().to_owned()
}

/// Waits, up to [`LIMIT`], for a journal in `directory` to hold `text`.
fn wait_for_journal(directory: &std::path::Path, text: &str) {
    let deadline = std::time::Instant::now() + LIMIT;
    loop {
        let found = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "jsonl"))
            .any(|path| std::fs::read_to_string(path).is_ok_and(|journal| journal.contains(text)));
        if found {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no journal says {text:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn print_shuts_down_when_stdout_closes() {
    let (mut child, temp) = octet(&["--print", "hello", "--output", "json"]);
    drop(child.stdin.take());
    // Nobody reads the replies: the first write fails.
    drop(child.stdout.take());
    assert_eq!(
        octet_testkit::wait_child(child, LIMIT).status.code(),
        Some(1)
    );
    assert!(last_journal_record(temp.path()).contains(r#""type":"stopped""#));
}

#[test]
fn an_argument_prompt_over_the_limit_is_refused_before_opening() {
    let long = "x".repeat(70 * 1024);
    let (mut child, temp) = octet(&["--print", &long]);
    drop(child.stdin.take());
    let output = octet_testkit::wait_child(child, LIMIT);
    assert_eq!(output.status.code(), Some(2), "a usage error");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("The prompt is over 64 KiB"), "{stderr}");
    let journals = std::fs::read_dir(temp.path()).unwrap().count();
    assert_eq!(journals, 0, "no session should have opened");
}

#[test]
fn print_survives_a_closed_stderr() {
    let (mut child, temp) = octet(&["--print", "approval"]);
    drop(child.stdin.take());
    // Nobody reads the notices: writing the denial to stderr fails.
    drop(child.stderr.take());
    let output = octet_testkit::wait_child(child, LIMIT);
    assert_eq!(output.status.code(), Some(0), "not a panic");
    assert!(last_journal_record(temp.path()).contains(r#""type":"stopped""#));
}

#[test]
fn a_prompt_that_cannot_be_read_is_a_run_failure() {
    let temp = octet_testkit::TempDir::new("octet-headless");
    std::fs::create_dir_all(temp.path()).unwrap();
    // A directory opens, but reading it fails.
    let directory = std::fs::File::open(temp.path()).unwrap();
    let bin = stand_ins();
    let child = Command::new(env!("CARGO_BIN_EXE_octet"))
        .env("PATH", octet_testkit::path_with(bin.path()))
        .args(["--binary"])
        .arg(octet_testkit::protocol_child())
        .arg("--journal-dir")
        .arg(temp.path())
        .args(["-p", "-"])
        .stdin(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = octet_testkit::wait_child(child, LIMIT);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Cannot read the prompt"), "{stderr}");
    assert_eq!(output.status.code(), Some(1), "not a usage error");
}

#[test]
fn rpc_answers_go_ahead_of_queued_prompts() {
    let mut rpc = Rpc::start();
    rpc.until(|e| e["type"] == "ready");
    rpc.send(&json!({"type":"prompt","text":"approval"}));
    let approval = rpc.until(|e| e["type"] == "approval");
    let id = approval["data"]["id"].as_u64().unwrap();
    // A pipelining client queues its next prompt before answering.
    rpc.send(&json!({"type":"prompt","text":"hello"}));
    let asked = std::time::Instant::now();
    rpc.send(&json!({"type":"answer","id":id,"allow":true}));
    rpc.until(|e| e == &json!({"type":"text","data":"accept"}));
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "the answer waited"
    );
    rpc.until(|e| e == &json!({"type":"text","data":octet_testkit::scenario::CODEX_REPLY}));
    rpc.send(&json!({"type":"quit"}));
    assert_eq!(rpc.exit_code(), 0);
}

#[test]
fn rpc_quits_while_stdin_stays_open() {
    let mut rpc = Rpc::start();
    rpc.until(|e| e["type"] == "ready");
    rpc.send(&json!({"type":"quit"}));
    // The client keeps its end of stdin open.
    let Rpc { child, stdin, .. } = rpc;
    let output = octet_testkit::wait_child(child, Duration::from_secs(5));
    drop(stdin);
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn print_says_when_the_session_ends_unfinished() {
    let (mut child, temp) = octet(&[
        "--engine",
        "claude",
        "--print",
        octet_testkit::scenario::TOOL_FLOOD,
        "--output",
        "json",
    ]);
    drop(child.stdin.take());
    // Nobody reads the replies until the session gives up on us. Its 2 s limit
    // runs from when the flood fills the pipes, not from launch, so a fixed wait
    // can end before it does on a slow machine: wait for the journal to say so.
    let stdout = child.stdout.take().unwrap();
    wait_for_journal(temp.path(), "did not keep up");
    let drain = std::thread::spawn(move || std::io::read_to_string(stdout).unwrap_or_default());
    let output = octet_testkit::wait_child(child, LIMIT);
    let _ = drain.join();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("ended without finishing"), "{stderr}");
}

#[test]
fn a_relative_home_is_ignored() {
    let temp = octet_testkit::TempDir::new("octet-relative-home");
    std::fs::create_dir_all(temp.path()).unwrap();
    let bin = stand_ins();
    let output = Command::new(env!("CARGO_BIN_EXE_octet"))
        .env("PATH", octet_testkit::path_with(bin.path()))
        .arg("--binary")
        .arg(octet_testkit::protocol_child())
        .args(["--print", "hello"])
        .current_dir(temp.path())
        .env("HOME", "relative-home")
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "a usage error");
    assert!(!temp.path().join("relative-home").exists());
}

#[test]
fn print_waits_for_the_turn_claude_starts_when_its_background_task_ends() {
    let (code, stdout, stderr) = run(
        &[
            "--engine",
            "claude",
            "--print",
            octet_testkit::scenario::BACKGROUND,
        ],
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("waiting"), "{stdout}");
    assert!(
        stdout.contains(octet_testkit::scenario::BACKGROUND_REPLY),
        "the run ended before Claude's own turn: {stdout}"
    );
}

#[test]
fn print_exits_when_no_turn_follows_a_background_task() {
    let (code, stdout, stderr) = run(
        &[
            "--engine",
            "claude",
            "--print",
            octet_testkit::scenario::BACKGROUND_QUIET,
        ],
        "",
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, "waiting\n");
}

#[test]
fn rpc_waits_at_the_end_of_stdin_for_the_turn_after_a_background_task() {
    let (code, stdout, stderr) = run(
        &["--engine", "claude", "--rpc"],
        "{\"type\":\"prompt\",\"text\":\"background\"}\n",
    );
    assert_eq!(code, 0, "{stderr}");
    let finished = stdout
        .lines()
        .filter(|line| line.contains(r#""type":"finished""#))
        .count();
    assert_eq!(finished, 2, "{stdout}");
}

/// A key-mode run whose own environment holds every credential and routing
/// variable a shell could export: the fake Claude it starts reports what it
/// saw. Set on the `octet` process only, never in this one.
#[test]
fn key_mode_removes_the_parents_credentials_and_routing_from_claude() {
    use octet_core::claude_vars::{API_KEY_VAR, BASE_URL_VAR, BEDROCK_VAR, OAUTH_VAR, TOKEN_VAR};
    use std::os::unix::fs::PermissionsExt as _;
    const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
    let temp = octet_testkit::TempDir::new("octet-headless-key-env");
    std::fs::create_dir_all(temp.path()).unwrap();
    // Key mode on the file store: no keychain is ever asked.
    std::fs::write(
        temp.path().join("settings.json"),
        r#"{"claude_auth":"key","key_store":"file"}"#,
    )
    .unwrap();
    let key_file = temp.path().join("claude.key");
    std::fs::write(&key_file, KEY).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let bin = stand_ins();
    let removed = [
        (API_KEY_VAR, "parent-api-key"),
        (OAUTH_VAR, "parent-oauth-token"),
        (BASE_URL_VAR, "https://parent.invalid"),
        (BEDROCK_VAR, "parent-bedrock-switch"),
    ];
    let child = Command::new(env!("CARGO_BIN_EXE_octet"))
        .env("PATH", octet_testkit::path_with(bin.path()))
        .envs(removed)
        .args(["--engine", "claude", "--auth", "key", "--binary"])
        .arg(octet_testkit::protocol_child())
        .arg("--journal-dir")
        .arg(temp.path())
        .arg("--cwd")
        .arg(temp.path())
        .args(["--print", octet_testkit::scenario::ENV_ECHO])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = octet_testkit::wait_child(child, LIMIT);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    // The child's variables, as it echoed them (the key masked). A failure
    // names variables only: the child also inherits the developer's own.
    let seen: Vec<&str> = stdout.lines().filter(|line| line.contains('=')).collect();
    let names: Vec<&str> = seen
        .iter()
        .filter_map(|line| line.split('=').next())
        .collect();
    assert!(
        seen.contains(&format!("{TOKEN_VAR}=sk-ant-usr\u{2026}wxyz").as_str()),
        "the token, masked, among {names:?}"
    );
    for (name, value) in removed {
        assert!(!names.contains(&name), "{name} reached the child");
        assert!(!stdout.contains(value), "{name}'s value was shown");
    }
    assert!(!stdout.contains(&KEY[12..]), "the key unmasked");
    assert!(!stderr.contains(&KEY[12..]), "the key unmasked");
}
