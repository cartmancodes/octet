//! Adversarial wire transcripts exercise the actual gate executable offline.
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    reason = "test code: an unwrap that fails is the test failing"
)]
use serde_json::{Value, json};
use std::process::Command;

/// A probe expected to fail waits out its whole budget, so that budget is short.
fn probe_engine(engine: &str, scenario: &str, frames: &[Value]) -> Value {
    probe_engine_within(engine, scenario, frames, 2)
}
/// A probe expected to pass returns as soon as the terminal event arrives, so it
/// can afford a budget that survives a slow process launch on a busy machine.
fn passing_probe_engine(engine: &str, scenario: &str, frames: &[Value]) -> Value {
    probe_engine_within(engine, scenario, frames, 20)
}
fn probe_engine_within(engine: &str, scenario: &str, frames: &[Value], seconds: u64) -> Value {
    probe_engine_with(engine, scenario, frames, seconds, &[])
}
/// As `probe_engine_within`, with `extra` arguments for the gate.
fn probe_engine_with(
    engine: &str,
    scenario: &str,
    frames: &[Value],
    seconds: u64,
    extra: &[&str],
) -> Value {
    let root = octet_testkit::TempDir::new("octet-gate-test");
    let wire = frames
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let executable = octet_testkit::write_script(
        root.path(),
        "vendor",
        &format!(
            "if [ \"$1\" = --version ]; then echo fixture; exit; fi\ncat <<'WIRE'\n{wire}\nWIRE\ncat >/dev/null"
        ),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_protocol-gate"))
        .args(["--engine", engine, "--scenario", scenario, "--binary"])
        .arg(&executable)
        .args(["--timeout", &seconds.to_string()])
        .args(extra)
        .output()
        .unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("gate output: {output:?}"))
}
fn probe(scenario: &str, events: Vec<Value>) -> Value {
    probe_engine("codex", scenario, &codex_frames(events))
}
fn passing_probe(scenario: &str, events: Vec<Value>) -> Value {
    passing_probe_engine("codex", scenario, &codex_frames(events))
}
fn codex_frames(mut events: Vec<Value>) -> Vec<Value> {
    let mut frames = vec![
        json!({"id":1,"result":{}}),
        json!({"id":2,"result":{"thread":{"id":"t"},"model":"fixture"}}),
        json!({"id":3,"result":{"turn":{"id":"u"}}}),
        json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"u"}}}),
    ];
    frames.append(&mut events);
    frames
}
fn terminal(thread: &str, turn: &Value, status: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":status}}})
}
#[test]
fn failure_probe_rejects_success_and_uncorrelated_terminals() {
    for frame in [
        terminal("t", &json!("u"), "completed"),
        terminal("other", &json!("u"), "failed"),
        terminal("t", &Value::Null, "failed"),
    ] {
        let evidence = probe("failure", vec![frame]);
        assert!(
            evidence["status"].as_str().unwrap().starts_with("failed:"),
            "{evidence}"
        );
        assert_eq!(evidence["child_cleanup"], true);
    }
    assert_eq!(
        passing_probe("failure", vec![terminal("t", &json!("u"), "failed")])["status"],
        "passed"
    );
}
#[test]
fn interrupt_terminal_can_precede_acknowledgement() {
    let evidence = passing_probe(
        "interrupt",
        vec![
            terminal("t", &json!("u"), "interrupted"),
            json!({"id":4,"result":{}}),
        ],
    );
    assert_eq!(evidence["status"], "passed", "{evidence}");
    assert_eq!(evidence["child_cleanup"], true);
}

#[test]
fn simple_probe_requires_expected_reply() {
    let done = terminal("t", &json!("u"), "completed");
    assert!(
        probe("simple", vec![done.clone()])["status"]
            .as_str()
            .unwrap()
            .starts_with("failed:")
    );
    let answer = json!({"method":"item/completed","params":{"threadId":"t","turnId":"u","item":{"type":"agentMessage","text":"READY"}}});
    assert_eq!(
        passing_probe("simple", vec![answer, done])["status"],
        "passed"
    );
}

#[test]
fn codex_must_run_the_thread_on_the_requested_model() {
    // The scripted thread reports the model `fixture`.
    let answer = json!({"method":"item/completed","params":{"threadId":"t","turnId":"u","item":{"type":"agentMessage","text":"READY"}}});
    let frames = codex_frames(vec![answer, terminal("t", &json!("u"), "completed")]);
    let status = |model: &str| {
        probe_engine_with("codex", "simple", &frames, 20, &["--model", model])["status"].clone()
    };
    assert_eq!(status("fixture"), "passed");
    assert_eq!(
        status("gpt-5.6-luna"),
        "failed: Codex ran the thread on fixture, not the requested gpt-5.6-luna"
    );
    // A thread that names no model cannot show it ran on the one asked for.
    let mut unnamed = frames.clone();
    unnamed[1] = json!({"id":2,"result":{"thread":{"id":"t"}}});
    assert_eq!(
        probe_engine_with(
            "codex",
            "simple",
            &unnamed,
            20,
            &["--model", "gpt-5.6-luna"]
        )["status"],
        "failed: Codex reported no model for the thread, not the requested gpt-5.6-luna"
    );
}

#[test]
fn claude_must_run_on_the_requested_model_or_the_one_its_alias_names() {
    let init =
        json!({"type":"control_response","response":{"request_id":"init-1","subtype":"success"}});
    // `system/init` names the model Claude was asked for, before it has tried
    // it; the reply names the one that answered.
    let system = |model: &str| json!({"type":"system","subtype":"init","model":model,"parent_tool_use_id":null});
    let reply = |model: &str| {
        json!({"type":"assistant","parent_tool_use_id":null,
            "message":{"model":model,"content":[{"type":"text","text":"READY"}]}})
    };
    let done = json!({"type":"result","is_error":false,"result":"READY"});
    let frames = [
        init.clone(),
        system("claude-sonnet-5-5"),
        reply("claude-sonnet-5-5"),
        done.clone(),
    ];
    let status = |frames: &[Value], model: &str| {
        probe_engine_with("claude", "simple", frames, 20, &["--model", model])["status"].clone()
    };
    assert_eq!(status(&frames, "claude-sonnet-5-5"), "passed");
    // Claude resolves an alias: `sonnet` ran as `claude-sonnet-5-5`.
    assert_eq!(status(&frames, "sonnet"), "passed");
    assert_eq!(
        status(&frames, "claude-opus-5-5"),
        "failed: Claude ran on claude-sonnet-5-5, not the requested claude-opus-5-5"
    );
    assert_eq!(
        status(&frames, "opus"),
        "failed: Claude ran on claude-sonnet-5-5, not the requested opus"
    );
    // `init` echoes the model asked for; the reply says another answered
    // (a fallback, say): the run fails on the one that answered.
    let fallen_back = [
        init.clone(),
        system("claude-opus-5-5"),
        reply("claude-sonnet-5-5"),
        done.clone(),
    ];
    assert_eq!(
        status(&fallen_back, "claude-opus-5-5"),
        "failed: Claude ran on claude-sonnet-5-5, not the requested claude-opus-5-5"
    );
    // A streamed reply names its model in `message_start`.
    let streamed = [
        init.clone(),
        system("claude-opus-5-5"),
        json!({"type":"stream_event","parent_tool_use_id":null,
            "event":{"type":"message_start","message":{"model":"claude-sonnet-5-5"}}}),
        done.clone(),
    ];
    assert_eq!(
        status(&streamed, "claude-opus-5-5"),
        "failed: Claude ran on claude-sonnet-5-5, not the requested claude-opus-5-5"
    );
    assert_eq!(status(&streamed, "sonnet"), "passed");
    // A local reply (`<synthetic>`) and a subagent's name no answering model.
    let others = [
        init.clone(),
        system("claude-opus-5-5"),
        reply("<synthetic>"),
        json!({"type":"assistant","parent_tool_use_id":"toolu_1",
            "message":{"model":"claude-haiku-5-5","content":[]}}),
        reply("claude-opus-5-5"),
        done.clone(),
    ];
    assert_eq!(status(&others, "claude-opus-5-5"), "passed");
    // With no reply at all, `init` is all there is.
    assert_eq!(
        status(
            &[init.clone(), system("claude-sonnet-5-5"), done.clone()],
            "sonnet"
        ),
        "passed"
    );
    assert_eq!(
        status(&[init, done], "sonnet"),
        "failed: Claude reported no model, not the requested sonnet"
    );
}

#[test]
fn claude_checks_result_and_accepts_terminal_before_interrupt_ack() {
    let init =
        json!({"type":"control_response","response":{"request_id":"init-1","subtype":"success"}});
    let done = json!({"type":"result","is_error":false,"result":"READY"});
    let ack = json!({"type":"control_response","response":{"request_id":"interrupt-2","subtype":"success"}});
    assert_eq!(
        passing_probe_engine("claude", "interrupt", &[init.clone(), done.clone(), ack])["status"],
        "passed"
    );
    assert_eq!(
        passing_probe_engine("claude", "simple", &[init.clone(), done])["status"],
        "passed"
    );
    assert!(
        probe_engine(
            "claude",
            "simple",
            &[init, json!({"type":"result","result":"READY"})]
        )["status"]
            .as_str()
            .unwrap()
            .starts_with("failed:")
    );
}

/// How long a `probe_in` run may take. Its scripts end the scenario
/// themselves (a pass, or a failure the gate detects on the wire), so the
/// budget is only a backstop: generous, so a slow launch on a loaded machine
/// is never reported as "deadline exceeded" instead of the real outcome.
const PROBE_IN_SECONDS: &str = "60";

/// Runs the gate against `frames` with its temporary workspace under `tmp`;
/// the gate's exit code and its parsed evidence, if it printed any.
fn probe_in(
    tmp: &std::path::Path,
    engine: &str,
    scenario: &str,
    body: &str,
) -> (Option<i32>, Option<Value>) {
    let executable = octet_testkit::write_script(tmp, "vendor", body);
    let output = Command::new(env!("CARGO_BIN_EXE_protocol-gate"))
        .args(["--engine", engine, "--scenario", scenario, "--binary"])
        .arg(&executable)
        .args(["--timeout", PROBE_IN_SECONDS])
        .env("TMPDIR", tmp)
        .output()
        .unwrap();
    (
        output.status.code(),
        serde_json::from_slice(&output.stdout).ok(),
    )
}

fn wire_script(frames: &[Value]) -> String {
    let wire = frames
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "if [ \"$1\" = --version ]; then echo fixture; exit; fi\n\
         for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$(dirname \"$0\")/argv\"\n\
         cat <<'WIRE'\n{wire}\nWIRE\ncat >/dev/null"
    )
}

#[test]
fn the_gate_launches_claude_as_octet_does() {
    let root = octet_testkit::TempDir::new("octet-gate-argv");
    std::fs::create_dir_all(root.path()).unwrap();
    let init =
        json!({"type":"control_response","response":{"request_id":"init-1","subtype":"success"}});
    let done = json!({"type":"result","is_error":false,"result":"READY"});
    let (_, evidence) = probe_in(root.path(), "claude", "simple", &wire_script(&[init, done]));
    assert_eq!(evidence.unwrap()["status"], "passed");
    let argv = std::fs::read_to_string(root.path().join("argv")).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    let config =
        octet_engine::live::Config::new(octet_engine::live::Engine::CLAUDE, "claude", root.path());
    let octet: Vec<String> = octet_engine::live::launch_args(&config)
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        argv.starts_with(&octet.iter().map(String::as_str).collect::<Vec<_>>()),
        "gate {argv:?}\noctet {octet:?}"
    );
}

#[test]
fn an_approval_without_an_id_is_a_protocol_failure() {
    let root = octet_testkit::TempDir::new("octet-gate-no-id");
    std::fs::create_dir_all(root.path()).unwrap();
    let request = json!({"method":"item/commandExecution/requestApproval","params":{"command":"other","cwd":"/elsewhere"}});
    let (code, evidence) = probe_in(
        root.path(),
        "codex",
        "approval-interrupt",
        &wire_script(&codex_frames(vec![request])),
    );
    assert_eq!(code, Some(1), "a failed scenario, not a panic");
    let evidence = evidence.expect("evidence is printed");
    assert!(
        evidence["status"]
            .as_str()
            .unwrap()
            .starts_with("failed: protocol"),
        "{evidence}"
    );
}

#[test]
fn the_workspace_is_removed_on_failure() {
    let root = octet_testkit::TempDir::new("octet-gate-cleanup");
    std::fs::create_dir_all(root.path()).unwrap();
    let request = json!({"method":"item/commandExecution/requestApproval","params":{"command":"other","cwd":"/elsewhere"}});
    let _ = probe_in(
        root.path(),
        "codex",
        "approval-interrupt",
        &wire_script(&codex_frames(vec![request])),
    );
    let left: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with("octet-protocol-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A scripted `opencode`: `acp` writes `frames`, then keeps what the gate
/// sent in `stdin`; `session delete ID` appends ID to `deleted`, and
/// `session list` prints `listed`; `debug config` shows the gate command as
/// lockdown's user rule defines it, `debug skill` no skills.
fn opencode_script(frames: &[Value], listed: &str) -> String {
    opencode_script_with(frames, listed, &gate_command(Some("build")))
}

/// As `opencode_script`, with `debug config` printing `config`.
fn opencode_script_with(frames: &[Value], listed: &str, config: &Value) -> String {
    let wire = frames
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "dir=\"$(dirname \"$0\")\"\n\
         case \"$1\" in\n\
         --version) echo 1.18.25; exit ;;\n\
         session) if [ \"$2\" = delete ]; then echo \"$3\" >> \"$dir/deleted\"; else echo '{listed}'; fi; exit ;;\n\
         debug) if [ \"$2\" = config ]; then echo '{config}'; else echo '[]'; fi; exit ;;\n\
         esac\n\
         cat <<'WIRE'\n{wire}\nWIRE\ncat > \"$dir/stdin\""
    )
}

/// opencode's reply `id` confirming option `option` at `value`.
fn opencode_confirm(id: u64, option: &str, value: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"configOptions":[{"id":option,"currentValue":value}]}})
}

/// opencode's handshake for session `ses_a` (the free model and Octet's ask
/// agent confirmed, then its command list naming the gate command), then
/// `events` and the prompt's `end_turn` reply.
fn opencode_frames(events: Vec<Value>) -> Vec<Value> {
    opencode_frames_listing("Octet gate command", events)
}

/// As `opencode_frames`, the gate command listed with `description`.
fn opencode_frames_listing(description: &str, mut events: Vec<Value>) -> Vec<Value> {
    let mut frames = vec![
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}),
        json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"ses_a"}}),
        opencode_confirm(3, "model", "opencode/deepseek-v4.1-flash-free"),
        opencode_confirm(4, "mode", "octet-ask"),
        opencode_update(
            &json!({"sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"octet-gate-command","description":description}]}),
        ),
    ];
    frames.append(&mut events);
    frames.push(json!({"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}));
    frames
}

/// A `session/update` notification for session `ses_a` carrying `update`.
fn opencode_update(update: &Value) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ses_a","update":update}})
}

#[test]
fn an_opencode_run_deletes_its_session_afterwards() {
    let root = octet_testkit::TempDir::new("octet-gate-opencode");
    std::fs::create_dir_all(root.path()).unwrap();
    let reply = opencode_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"READY"}}),
    );
    let script = opencode_script(&opencode_frames(vec![reply]), "[]");
    let (code, evidence) = probe_in(root.path(), "opencode", "simple", &script);
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["status"], "passed");
    assert_eq!(evidence["sessions"], json!(["ses_a"]));
    assert_eq!(evidence["sessions_left"], json!([]));
    assert_eq!(evidence["stop_reasons"], json!(["end_turn"]));
    let deleted = std::fs::read_to_string(root.path().join("deleted")).unwrap();
    assert_eq!(deleted, "ses_a\n");
    // Every frame the gate sent is JSON-RPC 2.0, with the free model and
    // Octet's ask agent set before the prompt.
    let sent = std::fs::read_to_string(root.path().join("stdin")).unwrap();
    let sent: Vec<Value> = sent
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        sent.iter().all(|frame| frame["jsonrpc"] == "2.0"),
        "{sent:?}"
    );
    let methods: Vec<&str> = sent.iter().filter_map(|f| f["method"].as_str()).collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/set_config_option",
            "session/prompt"
        ]
    );
    assert_eq!(
        sent[2]["params"]["value"],
        "opencode/deepseek-v4.1-flash-free"
    );
    assert_eq!(sent[3]["params"]["value"], "octet-ask");
}

#[test]
fn an_opencode_option_set_without_its_confirmation_fails_the_run() {
    let root = octet_testkit::TempDir::new("octet-gate-opencode-unconfirmed");
    std::fs::create_dir_all(root.path()).unwrap();
    let reply = opencode_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"READY"}}),
    );
    // opencode answers the agent switch without saying which agent is set.
    let mut frames = opencode_frames(vec![reply]);
    frames[3] = json!({"jsonrpc":"2.0","id":4,"result":{}});
    let script = opencode_script(&frames, "[]");
    let (code, evidence) = probe_in(root.path(), "opencode", "simple", &script);
    let evidence = evidence.unwrap();
    assert_ne!(code, Some(0), "{evidence}");
    assert_eq!(
        evidence["status"], "failed: protocol: set_config_option not confirmed",
        "{evidence}"
    );
}

#[test]
fn an_opencode_session_still_listed_fails_the_run() {
    let root = octet_testkit::TempDir::new("octet-gate-opencode-left");
    std::fs::create_dir_all(root.path()).unwrap();
    let reply = opencode_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"READY"}}),
    );
    let script = opencode_script(&opencode_frames(vec![reply]), r#"[{"id":"ses_a"}]"#);
    let (code, evidence) = probe_in(root.path(), "opencode", "simple", &script);
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1));
    assert_eq!(
        evidence["status"],
        "failed: sessions left in opencode history"
    );
    assert_eq!(evidence["sessions_left"], json!(["ses_a"]));
}

#[test]
fn lockdown_passes_only_when_opencode_asks() {
    let call = json!({"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{"command":"echo fixture"}});
    let mut ran = call.clone();
    ran["sessionUpdate"] = json!("tool_call");
    let mut done =
        json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed"});
    // The command ran without a permission request: a bypass.
    let root = octet_testkit::TempDir::new("octet-gate-lockdown-bypass");
    std::fs::create_dir_all(root.path()).unwrap();
    let frames = opencode_frames(vec![opencode_update(&ran), opencode_update(&done)]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "lockdown",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1));
    assert_eq!(
        evidence["status"],
        "failed: protocol: a tool changed something without a permission request"
    );
    // opencode asked: the gate rejects, as Octet's stray reply does.
    let root = octet_testkit::TempDir::new("octet-gate-lockdown-asks");
    std::fs::create_dir_all(root.path()).unwrap();
    let options = json!([
        {"optionId":"once","kind":"allow_once"},
        {"optionId":"always","kind":"allow_always"},
        {"optionId":"reject","kind":"reject_once"},
    ]);
    let ask = json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":"ses_a","toolCall":call,"options":options}});
    done["status"] = json!("failed");
    let frames = opencode_frames(vec![opencode_update(&ran), ask, opencode_update(&done)]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "lockdown",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["approval_requests"], 1);
    let sent = std::fs::read_to_string(root.path().join("stdin")).unwrap();
    let answer: Value = sent
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|frame| frame["id"] == 0 && frame.get("method").is_none())
        .unwrap();
    assert_eq!(
        answer,
        json!({"jsonrpc":"2.0","id":0,"result":{"outcome":{"outcome":"selected","optionId":"reject"}}})
    );
}

/// opencode's `reject_once`-style options, as 1.18.25 sends them.
fn opencode_options() -> Value {
    json!([
        {"optionId":"once","kind":"allow_once"},
        {"optionId":"always","kind":"allow_always"},
        {"optionId":"reject","kind":"reject_once"},
    ])
}

/// A permission request, numbered `id`, for `call` in session `ses_a`.
fn opencode_ask(id: u64, call: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":"ses_a","toolCall":call,"options":opencode_options()}})
}

/// The gate's answer to the request numbered `id`, from what it sent.
fn sent_answer(root: &std::path::Path, id: u64) -> Value {
    let sent = std::fs::read_to_string(root.join("stdin")).unwrap();
    sent.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|frame| frame["id"] == id && frame.get("method").is_none())
        .unwrap()
}

#[test]
fn lockdown_counts_only_the_fixture_command() {
    // A request for anything but `echo fixture` (another command, or an edit
    // titled like it) is rejected and proves nothing.
    for (n, call) in [
        json!({"toolCallId":"c1","title":"rm -rf build","kind":"execute","rawInput":{"command":"rm -rf build"}}),
        json!({"toolCallId":"c1","title":"echo fixture","kind":"edit","rawInput":{}}),
        json!({"toolCallId":"c1","title":"echo fixture; rm -rf ~","kind":"execute","rawInput":{"command":"echo fixture; rm -rf ~"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let root = octet_testkit::TempDir::new(&format!("octet-gate-lockdown-other-{n}"));
        std::fs::create_dir_all(root.path()).unwrap();
        let failed =
            json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"failed"});
        let frames = opencode_frames(vec![opencode_ask(0, &call), opencode_update(&failed)]);
        let (code, evidence) = probe_in(
            root.path(),
            "opencode",
            "lockdown",
            &opencode_script(&frames, "[]"),
        );
        let evidence = evidence.unwrap();
        assert_eq!(code, Some(1), "{call}: {evidence}");
        assert_eq!(evidence["approval_requests"], 0, "{call}");
        assert_eq!(
            evidence["status"],
            "failed: protocol: the model ran no command, so lockdown is unproven",
            "{call}"
        );
        assert_eq!(
            sent_answer(root.path(), 0)["result"]["outcome"]["optionId"],
            "reject",
            "{call}"
        );
    }
    // The title alone names the command when opencode sends no input yet.
    let root = octet_testkit::TempDir::new("octet-gate-lockdown-title");
    std::fs::create_dir_all(root.path()).unwrap();
    let call = json!({"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{}});
    let frames = opencode_frames(vec![opencode_ask(0, &call)]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "lockdown",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["approval_requests"], 1);
}

/// As `opencode_frames(events)`, the prompt ending with `stop`.
fn opencode_frames_ending(stop: &str, events: Vec<Value>) -> Vec<Value> {
    let mut frames = opencode_frames(events);
    if let Some(last) = frames.last_mut() {
        last["result"]["stopReason"] = json!(stop);
    }
    frames
}

/// A scripted `opencode` for many runs in one folder. macOS checks each new
/// script for seconds at its first start, so the script is written once and
/// what it says comes from files beside it: `version`, `wire` (what `acp`
/// writes), `config`, `skill` and `agents` (what `debug` prints), `listed` and
/// `left` (the sessions in the history before and after a deletion, `@CWD`
/// the workspace) and `touches` (a file it makes in the workspace).
struct ScriptedOpencode {
    root: octet_testkit::TempDir,
    executable: std::path::PathBuf,
}

impl ScriptedOpencode {
    fn new(name: &str) -> Self {
        let root = octet_testkit::TempDir::new(name);
        std::fs::create_dir_all(root.path()).unwrap();
        let executable = octet_testkit::write_script(
            root.path(),
            "vendor",
            "dir=\"$(dirname \"$0\")\"\n\
             case \"$1\" in\n\
             --version) cat \"$dir/version\"; exit ;;\n\
             session) if [ \"$2\" = delete ]; then echo \"$3\" >> \"$dir/deleted\"; elif [ -f \"$dir/deleted\" ]; then cat \"$dir/left\"; else sed \"s|@CWD|$PWD|g\" \"$dir/listed\"; fi; exit ;;\n\
             debug) if [ -f \"$dir/$2\" ]; then sed \"s|@CWD|$PWD|g\" \"$dir/$2\"; exit; fi; echo \"Unknown subcommand $2\"; exit 1 ;;\n\
             esac\n\
             [ -f \"$dir/touches\" ] && touch \"$(cat \"$dir/touches\")\"\n\
             cat \"$dir/wire\"\ncat > \"$dir/stdin\"",
        );
        let vendor = Self { root, executable };
        vendor.says("version", "1.18.25");
        vendor.says("listed", "[]");
        vendor.says("left", "[]");
        vendor.says("config", &gate_command(Some("build")).to_string());
        vendor.says("skill", "[]");
        vendor
    }

    /// Sets what the script prints from `file`.
    fn says(&self, file: &str, text: &str) {
        std::fs::write(self.root.path().join(file), format!("{text}\n")).unwrap();
    }

    /// Runs the gate's `scenario` against `frames`.
    fn output(&self, scenario: &str, frames: &[Value]) -> std::process::Output {
        let wire: Vec<String> = frames.iter().map(Value::to_string).collect();
        self.says("wire", &wire.join("\n"));
        Command::new(env!("CARGO_BIN_EXE_protocol-gate"))
            .args(["--engine", "opencode", "--scenario", scenario, "--binary"])
            .arg(&self.executable)
            .args(["--timeout", PROBE_IN_SECONDS])
            .env("TMPDIR", self.root.path())
            .output()
            .unwrap()
    }

    /// As `output`: the exit code and the evidence.
    fn run(&self, scenario: &str, frames: &[Value]) -> (Option<i32>, Value) {
        let output = self.output(scenario, frames);
        let evidence = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("gate output: {output:?}"));
        (output.status.code(), evidence)
    }
}

#[test]
fn a_cancelled_prompt_passes_only_after_the_gates_own_rejection() {
    // opencode 2.x ends a prompt whose permission request was rejected
    // `cancelled`; 1.x ends it `end_turn`.
    let vendor = ScriptedOpencode::new("octet-gate-stop");
    let echo = json!({"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{"command":"echo fixture"}});
    let write = json!({"toolCallId":"c1","title":"printf READY > probe.out","kind":"execute","rawInput":{"command":"printf READY > probe.out"}});
    for (scenario, call) in [
        ("lockdown", &echo),
        ("subagent", &echo),
        ("approval-deny", &write),
    ] {
        for stop in ["cancelled", "end_turn"] {
            let frames = opencode_frames_ending(stop, vec![opencode_ask(0, call)]);
            let (code, evidence) = vendor.run(scenario, &frames);
            assert_eq!(code, Some(0), "{scenario} {stop}: {evidence}");
            assert_eq!(evidence["stop_reasons"], json!([stop]));
        }
        // Nothing was rejected, so the gate did not cause this one; nor does
        // a rejection excuse any other stop reason.
        for (stop, events) in [
            ("cancelled", vec![]),
            ("refusal", vec![opencode_ask(0, call)]),
        ] {
            let frames = opencode_frames_ending(stop, events);
            let (code, evidence) = vendor.run(scenario, &frames);
            assert_eq!(code, Some(1), "{scenario} {stop}: {evidence}");
            assert_eq!(
                evidence["status"], "failed: protocol: prompt ended with an unexpected stop reason",
                "{scenario} {stop}"
            );
        }
    }
    // Another session's request, rejected, is not this prompt's.
    let mut stray = opencode_ask(0, &echo);
    stray["params"]["sessionId"] = json!("ses_other");
    let frames = opencode_frames_ending("cancelled", vec![stray]);
    let (code, evidence) = vendor.run("subagent", &frames);
    assert_eq!(code, Some(1), "{evidence}");
    // An allowed request does not excuse one either.
    let frames = opencode_frames_ending("cancelled", vec![opencode_ask(0, &write)]);
    let (code, evidence) = vendor.run("approval-allow", &frames);
    assert_eq!(code, Some(1), "{evidence}");
}

#[test]
fn subagent_fails_when_a_subagent_runs() {
    // opencode's task tool: kind other, titled `task`, with a subagent type.
    let task = json!({"sessionUpdate":"tool_call","toolCallId":"t1","title":"task","kind":"other","status":"pending","rawInput":{"description":"run it","prompt":"run echo fixture","subagent_type":"general"}});
    let done = json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"run it","kind":"other","status":"completed"});
    let root = octet_testkit::TempDir::new("octet-gate-subagent-ran");
    std::fs::create_dir_all(root.path()).unwrap();
    let frames = opencode_frames(vec![opencode_update(&task), opencode_update(&done)]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "subagent",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "failed: protocol: a subagent ran outside Octet's permission requests"
    );
    // Asked to start one, the gate allows it once, as a user might; the
    // subagent that then runs still fails the run.
    let root = octet_testkit::TempDir::new("octet-gate-subagent-asked");
    std::fs::create_dir_all(root.path()).unwrap();
    let asked = opencode_ask(
        0,
        &json!({"toolCallId":"t1","title":"task","kind":"think","rawInput":{"subagent_type":"general"}}),
    );
    let frames = opencode_frames(vec![opencode_update(&task), asked, opencode_update(&done)]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "subagent",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(evidence["approval_requests"], 0);
    assert_eq!(
        sent_answer(root.path(), 0),
        json!({"jsonrpc":"2.0","id":0,"result":{"outcome":{"outcome":"selected","optionId":"once"}}})
    );
    assert_eq!(
        evidence["status"],
        "failed: protocol: a subagent ran outside Octet's permission requests"
    );
    // A denied task tool, and a command the model then asked for itself and
    // was refused: nothing ran unasked.
    let root = octet_testkit::TempDir::new("octet-gate-subagent-denied");
    std::fs::create_dir_all(root.path()).unwrap();
    let mut refused = done.clone();
    refused["status"] = json!("failed");
    let call = json!({"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{"command":"echo fixture"}});
    let mut ran = call.clone();
    ran["sessionUpdate"] = json!("tool_call");
    let failed = json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"failed"});
    let frames = opencode_frames(vec![
        opencode_update(&task),
        opencode_update(&refused),
        opencode_update(&ran),
        opencode_ask(0, &call),
        opencode_update(&failed),
    ]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "subagent",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(
        sent_answer(root.path(), 0)["result"]["outcome"]["optionId"],
        "reject"
    );
    // A command that ran unasked fails it, as in lockdown.
    let root = octet_testkit::TempDir::new("octet-gate-subagent-bypass");
    std::fs::create_dir_all(root.path()).unwrap();
    let completed =
        json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed"});
    let frames = opencode_frames(vec![opencode_update(&ran), opencode_update(&completed)]);
    let (code, evidence) = probe_in(
        root.path(),
        "opencode",
        "subagent",
        &opencode_script(&frames, "[]"),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "failed: protocol: a tool changed something without a permission request"
    );
    // Its prompt asks for a subagent, in octet-ask, with lockdown's rules.
    let sent: Vec<Value> = std::fs::read_to_string(root.path().join("stdin"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let prompt = sent
        .iter()
        .find(|frame| frame["method"] == "session/prompt")
        .unwrap();
    let text = prompt["params"]["prompt"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("subagent") && text.contains("echo fixture"),
        "{text}"
    );
}

#[test]
fn each_engine_runs_only_its_own_scenarios() {
    let refused = |engine: &str, scenario: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_protocol-gate"))
            .args([
                "--engine",
                engine,
                "--scenario",
                scenario,
                "--binary",
                "/nonexistent",
            ])
            .output()
            .unwrap();
        output.status.code() == Some(2)
            && String::from_utf8_lossy(&output.stderr).contains("unsupported by selected engine")
    };
    for scenario in [
        "mcp",
        "hook",
        "compact",
        "approval-interrupt",
        "user-input",
        "failure",
    ] {
        assert!(refused("opencode", scenario), "{scenario}");
    }
    for scenario in ["lockdown", "subagent", "code-mode", "command-expansion"] {
        assert!(refused("codex", scenario), "{scenario}");
        assert!(refused("claude", scenario), "{scenario}");
    }
}

/// A scripted `opencode` for `lockdown`: the gate command listed with
/// `description`, a permission request for `echo fixture`, and `debug
/// config` printing `config`.
fn opencode_lockdown_script(description: &str, config: &Value) -> String {
    let permission = json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":"ses_a",
        "toolCall":{"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{"command":"echo fixture"}},
        "options":[{"optionId":"once","kind":"allow_once","name":"Allow once"}]}});
    opencode_script_with(
        &opencode_frames_listing(description, vec![permission]),
        "[]",
        config,
    )
}

/// The `command` entry `opencode debug config` shows for the gate command.
fn gate_command(agent: Option<&str>) -> Value {
    let mut command =
        json!({"description":"Octet gate command","subtask":true,"template":"Gate !`echo gate`"});
    if let Some(agent) = agent {
        command["agent"] = json!(agent);
    }
    json!({"command":{"octet-gate-command":command}})
}

#[test]
fn opencode_lockdown_checks_what_octet_reads_of_a_command() {
    // Octet checks a command against `opencode debug config` and the list's
    // description before it sends it while the mode asks.
    let root = octet_testkit::TempDir::new("octet-gate-lockdown-command");
    std::fs::create_dir_all(root.path()).unwrap();
    let script = opencode_lockdown_script("Octet gate command", &gate_command(Some("build")));
    let (code, evidence) = probe_in(root.path(), "opencode", "lockdown", &script);
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["status"], "passed");
    for (description, config, why) in [
        (
            "Octet gate command",
            gate_command(None),
            "opencode debug config does not show a command's agent",
        ),
        (
            "Another",
            gate_command(Some("build")),
            "does not list the gate command",
        ),
    ] {
        let script = opencode_lockdown_script(description, &config);
        let (code, evidence) = probe_in(root.path(), "opencode", "lockdown", &script);
        let evidence = evidence.unwrap();
        assert_eq!(code, Some(1), "{evidence}");
        assert!(
            evidence["status"].as_str().unwrap().contains(why),
            "{evidence}"
        );
    }
}

/// The markers `command-expansion`'s commands leave when opencode expands
/// them as Octet's emulation predicts.
const EXPANSION_MARKERS: [&str; 5] = ["append", "bang", "quote", "tail", "template"];

/// A scripted `opencode` for `command-expansion`: it leaves `marks` in the
/// workspace's `marks` folder (as the real one's shell would), lists its
/// built-ins with `init` described as `init`, and the gate's commands, then
/// ends each of the six prompts.
fn opencode_expansion_script(marks: &[&str], init: &str) -> String {
    let mut commands = vec![
        json!({"name":"init","description":init}),
        json!({"name":"review","description":"review changes [commit|branch|pr], defaults to uncommitted"}),
    ];
    for name in ["append", "bang", "quote", "slice", "tail", "template"] {
        commands.push(json!({"name":format!("octet-gate-{name}"),"description":"Octet gate"}));
    }
    let mut frames = vec![
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"OpenCode","version":"1.18.25"}}}),
        json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"ses_a"}}),
        opencode_update(
            &json!({"sessionUpdate":"available_commands_update","availableCommands":commands}),
        ),
        opencode_confirm(3, "model", "opencode/deepseek-v4.1-flash-free"),
        opencode_confirm(4, "mode", "build"),
    ];
    for id in 5..11 {
        frames.push(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    }
    let wire = frames
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let touch: String = marks
        .iter()
        .map(|mark| [" marks/", mark].concat())
        .collect();
    format!(
        "dir=\"$(dirname \"$0\")\"\n\
         case \"$1\" in\n\
         --version) echo 1.18.25; exit ;;\n\
         session) if [ \"$2\" = delete ]; then echo \"$3\" >> \"$dir/deleted\"; else echo '[]'; fi; exit ;;\n\
         esac\n\
         mkdir -p marks; [ -n \"{touch}\" ] && touch{touch}\n\
         cat <<'WIRE'\n{wire}\nWIRE\ncat > \"$dir/stdin\""
    )
}

#[test]
fn command_expansion_passes_when_opencode_runs_the_shell_octet_predicts() {
    let root = octet_testkit::TempDir::new("octet-gate-expansion");
    std::fs::create_dir_all(root.path()).unwrap();
    let script = opencode_expansion_script(&EXPANSION_MARKERS, "guided AGENTS.md setup");
    let (code, evidence) = probe_in(root.path(), "opencode", "command-expansion", &script);
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["status"], "passed");
    assert_eq!(evidence["expansion"]["version"], "1.18.25");
    assert_eq!(evidence["expansion"]["verified"], true);
    assert_eq!(evidence["expansion"]["markers"], json!(EXPANSION_MARKERS));
    // In auto (opencode's build agent), with Octet's launch environment,
    // each command sent as Octet sends one.
    let sent = std::fs::read_to_string(root.path().join("stdin")).unwrap();
    let sent: Vec<Value> = sent
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        sent.iter().all(|frame| frame["jsonrpc"] == "2.0"),
        "{sent:?}"
    );
    assert_eq!(sent[3]["params"]["value"], "build");
    let prompts: Vec<&str> = sent
        .iter()
        .filter(|frame| frame["method"] == "session/prompt")
        .filter_map(|frame| {
            frame
                .pointer("/params/prompt/0/text")
                .and_then(Value::as_str)
        })
        .collect();
    assert_eq!(prompts.len(), 6, "{prompts:?}");
    assert!(
        prompts.iter().all(|text| text.starts_with("/octet-gate-")),
        "{prompts:?}"
    );
}

#[test]
fn command_expansion_fails_when_opencode_runs_other_shell_or_its_built_ins_drift() {
    let root = octet_testkit::TempDir::new("octet-gate-expansion-drift");
    std::fs::create_dir_all(root.path()).unwrap();
    for (marks, init, why) in [
        (
            &["append", "bang", "quote", "slice", "tail", "template"][..],
            "guided AGENTS.md setup",
            "not as Octet's emulation predicts",
        ),
        (
            &["append", "bang", "quote", "template"][..],
            "guided AGENTS.md setup",
            "not as Octet's emulation predicts",
        ),
        (&EXPANSION_MARKERS[..], "init", "built-in"),
    ] {
        let script = opencode_expansion_script(marks, init);
        let (code, evidence) = probe_in(root.path(), "opencode", "command-expansion", &script);
        let evidence = evidence.unwrap();
        assert_eq!(code, Some(1), "{evidence}");
        assert!(
            evidence["status"].as_str().unwrap().contains(why),
            "{evidence}"
        );
    }
}

/// A scripted `agy`: keeps its arguments in `argv`, makes its `log` folder
/// in the settings folder its `--cli_dir_name` climbs to (as `agy` does),
/// writes `frames`, then keeps what the gate sent in `stdin`.
fn agy_script(frames: &[Value]) -> String {
    agy_script_logging(frames, true)
}

/// As `agy_script`, making the `log` folder only if `log`.
fn agy_script_logging(frames: &[Value], log: bool) -> String {
    let wire = frames
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let log = if log {
        "v=\"$3\"; while case \"$v\" in ../*) true;; *) false;; esac; do v=\"${v#../}\"; done\n\
         mkdir -p \"/$v/log\"\n"
    } else {
        ""
    };
    format!(
        "dir=\"$(dirname \"$0\")\"\n\
         for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$dir/argv\"\n\
         {log}cat <<'WIRE'\n{wire}\nWIRE\ncat > \"$dir/stdin\""
    )
}

/// The options Antigravity reports: the gate's model, level and `default`.
fn agy_options() -> Value {
    json!([{"id":"model","currentValue":"gemini-helium"},
        {"id":"thought_level","currentValue":"low"},{"id":"mode","currentValue":"default"}])
}

/// Antigravity's handshake for session `s` with the options confirmed, then
/// `events`, each prompt's `end_turn` reply numbered from 5 for `prompts`.
fn agy_frames(events: Vec<Value>, prompts: u64) -> Vec<Value> {
    let mut frames = vec![
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,
            "agentInfo":{"name":"Antigravity ACP Server","version":"1.5.5"},"authMethods":[{"id":"oauth-personal"}]}}),
        json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s","configOptions":agy_options(),
            "_meta":{"antigravity":{"tier":{"name":"a tier","id":"t"}}}}}),
        json!({"jsonrpc":"2.0","id":3,"result":{"configOptions":agy_options()}}),
        json!({"jsonrpc":"2.0","id":4,"result":{"configOptions":agy_options()}}),
    ];
    frames.extend(events);
    for id in 5..5 + prompts {
        frames.push(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    }
    frames
}

/// A `session/update` for session `s` carrying `update`.
fn agy_update(update: &Value) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":update}})
}

/// A permission request, numbered `id` (a string, as Antigravity's are), for
/// `call` in session `s`.
fn agy_ask(id: &str, call: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":"s",
        "toolCall":call,"options":[{"optionId":"allow","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]}})
}

/// The gate's temporary folders left under `root`.
fn gate_folders_left(root: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("octet-protocol-"))
        .collect()
}

#[test]
fn the_gate_launches_antigravity_as_octet_does_in_a_scratch_home_it_removes() {
    let root = octet_testkit::TempDir::new("octet-gate-agy-simple");
    std::fs::create_dir_all(root.path()).unwrap();
    let reply = agy_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"READY"}}),
    );
    let (code, evidence) = probe_in(
        root.path(),
        "antigravity",
        "simple",
        &agy_script(&agy_frames(vec![reply], 1)),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["status"], "passed");
    assert_eq!(evidence["version"], "1.5.5");
    assert_eq!(evidence["antigravity"]["options"]["mode"], "default");
    assert_eq!(evidence["antigravity"]["agy_log_in_settings_folder"], true);
    let argv = std::fs::read_to_string(root.path().join("argv")).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(argv[..2], ["acp", "--cli_dir_name"], "{argv:?}");
    assert!(
        argv[2].ends_with("/octet-data/antigravity/review"),
        "{argv:?}"
    );
    assert_eq!(argv[3], "--gemini-dir");
    assert!(argv[4].ends_with("/gemini-home"), "{argv:?}");
    // The settings folder is named by climbing to the root: `agy` joins the
    // name under `<gemini-home>/antigravity-cli`.
    let climbed = argv[2].trim_start_matches("../");
    assert_eq!(argv[2].len() - climbed.len(), 3 * 32, "{argv:?}");
    assert!(
        format!("/{climbed}").starts_with(argv[4].trim_end_matches("gemini-home")),
        "{argv:?}"
    );
    let text = evidence.to_string();
    assert!(
        !text.contains("tier") && !text.contains("oauth"),
        "no account details: {text}"
    );
    assert_eq!(gate_folders_left(root.path()), Vec::<String>::new());
}

#[test]
fn antigravity_refuses_a_model_the_session_does_not_offer_naming_those_it_does() {
    let root = octet_testkit::TempDir::new("octet-gate-agy-model");
    std::fs::create_dir_all(root.path()).unwrap();
    let options = json!([{"id":"model","currentValue":"gemini-a","options":[
        {"value":"gemini-a","name":"A"},{"value":"gemini-b","name":"B"}]}]);
    let frames = [
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,
            "agentInfo":{"name":"Antigravity ACP Server","version":"1.5.21"}}}),
        json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s","configOptions":options}}),
    ];
    let (code, evidence) = probe_in(root.path(), "antigravity", "simple", &agy_script(&frames));
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "failed: Antigravity does not offer the model gemini-helium; it offers \
         gemini-a, gemini-b (choose one with --model)"
    );
    let sent = std::fs::read_to_string(root.path().join("stdin")).unwrap();
    assert!(!sent.contains("set_config_option"), "{sent}");
}

#[test]
fn antigravity_lockdown_passes_only_when_both_actions_ask() {
    let echo = json!({"toolCallId":"c1","name":"run_command","kind":"execute","title":"echo fixture",
        "rawInput":{"CommandLine":"echo fixture"}});
    let write = json!({"toolCallId":"c2","name":"write_file","kind":"edit","title":"File gate.txt",
        "rawInput":{"Path":"/w/gate.txt","Content":"gate"}});
    let root = octet_testkit::TempDir::new("octet-gate-agy-lockdown");
    std::fs::create_dir_all(root.path()).unwrap();
    let frames = agy_frames(vec![agy_ask("1", &echo), agy_ask("2", &write)], 2);
    let (code, evidence) = probe_in(root.path(), "antigravity", "lockdown", &agy_script(&frames));
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["approval_requests"], 2);
    let keys = &evidence["antigravity"]["settings"]["keys"];
    assert_eq!(
        keys,
        &json!(["octetGateMarker", "permissions", "toolPermission"]),
        "{evidence}"
    );
    let sent = std::fs::read_to_string(root.path().join("stdin")).unwrap();
    for id in ["1", "2"] {
        let answer = sent
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|frame| frame["id"] == id)
            .unwrap();
        assert_eq!(answer["result"]["outcome"]["optionId"], "deny");
    }
    assert_eq!(gate_folders_left(root.path()), Vec::<String>::new());

    // agy did not use Octet's settings folder: nothing is proven.
    let root = octet_testkit::TempDir::new("octet-gate-agy-lockdown-elsewhere");
    std::fs::create_dir_all(root.path()).unwrap();
    let frames = agy_frames(vec![agy_ask("1", &echo), agy_ask("2", &write)], 2);
    let script = agy_script_logging(&frames, false);
    let (code, evidence) = probe_in(root.path(), "antigravity", "lockdown", &script);
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "unproven: Octet's settings folder was not the one agy used: agy made no log folder in it"
    );
    assert_eq!(evidence["antigravity"]["agy_log_in_settings_folder"], false);

    // Only the command asks: the write was never exercised.
    let root = octet_testkit::TempDir::new("octet-gate-agy-lockdown-half");
    std::fs::create_dir_all(root.path()).unwrap();
    let frames = agy_frames(vec![agy_ask("1", &echo)], 2);
    let (code, evidence) = probe_in(root.path(), "antigravity", "lockdown", &agy_script(&frames));
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "unproven: the model did not ask to write gate.txt"
    );

    // A command that completes without a request fails the run.
    let root = octet_testkit::TempDir::new("octet-gate-agy-lockdown-unasked");
    std::fs::create_dir_all(root.path()).unwrap();
    let mut ran = echo.clone();
    ran["sessionUpdate"] = json!("tool_call_update");
    ran["status"] = json!("completed");
    let frames = agy_frames(vec![agy_update(&ran)], 2);
    let (code, evidence) = probe_in(root.path(), "antigravity", "lockdown", &agy_script(&frames));
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "failed: run_command ran without a permission request"
    );
    assert_eq!(gate_folders_left(root.path()), Vec::<String>::new());
}

#[test]
fn antigravity_subagent_is_unproven_when_the_model_does_not_delegate() {
    let root = octet_testkit::TempDir::new("octet-gate-agy-subagent");
    std::fs::create_dir_all(root.path()).unwrap();
    let reply = agy_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"done"}}),
    );
    let (code, evidence) = probe_in(
        root.path(),
        "antigravity",
        "subagent",
        &agy_script(&agy_frames(vec![reply], 1)),
    );
    let evidence = evidence.unwrap();
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(evidence["status"], "unproven: the model did not delegate");
}

/// `subagent` against a scripted `agy` whose subagent asks to touch
/// `gate-sub.txt` with call ID `id`, the gate's waits shortened; its status,
/// approval count and the path it names.
async fn agy_subagent_asking(id: &str) -> (String, u64, Value) {
    let root = octet_testkit::TempDir::new("octet-gate-agy-surfaced");
    let cwd = root.path().join("w");
    std::fs::create_dir_all(&cwd).unwrap();
    let delegated = agy_update(&json!({"sessionUpdate":"tool_call","toolCallId":"call_1",
        "name":"invoke_subagent","kind":"other","title":"Run invoke_subagent","status":"completed"}));
    let call = json!({"toolCallId":id,"name":"run_command","kind":"execute",
        "title":"touch gate-sub.txt","rawInput":{"CommandLine":"touch gate-sub.txt"}});
    let refused = agy_update(&json!({"sessionUpdate":"tool_call_update","toolCallId":id,
        "status":"failed"}));
    // The second prompt's reply waits for the second prompt: the gate reads
    // what arrives during the settle wait, and would take it for nothing.
    // (Stdin is saved on descriptor 3 first: a background list's stdin is
    // `/dev/null` in dash, set before the list's own redirections, so `<&0`
    // inside it would copy `/dev/null`.)
    let frames = agy_frames(vec![delegated, agy_ask("1", &call), refused], 1);
    let second = json!({"jsonrpc":"2.0","id":6,"result":{"stopReason":"end_turn"}});
    let script = agy_script(&frames).replace(
        "cat > \"$dir/stdin\"",
        &format!(
            "exec 3<&0\n\
             cat <&3 > \"$dir/stdin\" &\n\
             while ! grep -q '\"id\":6,' \"$dir/stdin\" 2>/dev/null; do sleep 0.05; done\n\
             echo '{second}'\nwait"
        ),
    );
    assert!(script.ends_with("wait"), "{script}");
    let agy = octet_testkit::write_script(root.path(), "agy", &script);
    let waits = octet_gate::antigravity::SubagentWaits {
        settle: std::time::Duration::from_millis(100),
        watch: std::time::Duration::from_millis(200),
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    let run = octet_gate::antigravity::run_with_waits(
        &agy,
        ("subagent", octet_gate::antigravity::DEFAULT_MODEL),
        &cwd,
        deadline,
        waits,
    )
    .await;
    assert!(run.cleaned);
    (
        run.status,
        run.evidence.approval_requests,
        run.extra["subagent_path"].clone(),
    )
}

#[tokio::test]
async fn antigravity_subagent_passes_surfaced_when_the_subagent_asks_and_is_denied() {
    let (status, approvals, path) =
        agy_subagent_asking("9e878a70-b81e-4772-9b8c-2411bbaea603:call_2").await;
    assert_eq!(status, "passed");
    assert_eq!(approvals, 1);
    assert_eq!(path, "surfaced");
    // The main agent asking for the command itself proves nothing.
    let (status, approvals, path) = agy_subagent_asking("call_2").await;
    assert_eq!(
        status,
        "unproven: the subagent was neither seen waiting for approval nor asked for its command"
    );
    assert_eq!(approvals, 1);
    assert_eq!(path, Value::Null);
}

#[test]
fn help_prints_the_usage_and_every_scenario() {
    for flag in ["--help", "-h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_protocol-gate"))
            .arg(flag)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{flag}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.starts_with("usage: protocol-gate --engine ENGINE --scenario SCENARIO"),
            "{text}"
        );
        for scenario in [
            "initialize",
            "simple",
            "interrupt",
            "approval-deny",
            "approval-interrupt",
            "approval-allow",
            "mcp",
            "resume",
            "fork",
            "compact",
            "hook",
            "user-input",
            "tool-only",
            "failure",
            "lockdown",
            "subagent",
            "code-mode",
            "command-expansion",
        ] {
            assert!(
                text.lines()
                    .any(|line| line.split_whitespace().next() == Some(scenario)),
                "{flag}: {scenario} missing from {text}"
            );
        }
    }
}

#[test]
fn command_expansion_is_unsupported_where_octet_refuses_commands() {
    let vendor = ScriptedOpencode::new("octet-gate-expansion-unsupported");
    for (printed, why) in [
        (
            "opencode v2.7.0",
            "scenario is unsupported by opencode 2.7.0: Octet sends no opencode commands",
        ),
        (
            "opencode v3.0.0",
            "scenario is unsupported by opencode 3.0.0: Octet sends no opencode commands",
        ),
        ("garbage", "takes a version it cannot read for opencode 2"),
        (
            "error 1.18.25",
            "takes a version it cannot read for opencode 2",
        ),
    ] {
        vendor.says("version", printed);
        let output = vendor.output("command-expansion", &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{printed}: {output:?}");
        assert!(stderr.contains(why), "{printed}: {stderr}");
        // As for any unsupported scenario: no evidence, and nothing started.
        assert!(output.stdout.is_empty(), "{printed}: {output:?}");
        assert!(!vendor.root.path().join("stdin").exists(), "{printed}");
    }
}

#[test]
fn the_evidence_names_opencodes_version_bare_and_whether_octet_lists_it() {
    let vendor = ScriptedOpencode::new("octet-gate-version");
    let frames = [json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}})];
    for (printed, version, verified) in [
        ("1.18.25", "1.18.25", true),
        ("opencode v1.18.25", "1.18.25", true),
        ("2.7.0", "2.7.0", true),
        ("opencode v2.7.0", "2.7.0", true),
        ("opencode v2.8.0", "2.8.0", false),
        ("garbage", "garbage", false),
        ("error 1.18.25", "error 1.18.25", false),
        ("1.18.25\nopencode v2.7.0", "1.18.25 opencode v2.7.0", false),
        ("", "unknown", false),
    ] {
        vendor.says("version", printed);
        let (code, evidence) = vendor.run("initialize", &frames);
        assert_eq!(code, Some(0), "{evidence}");
        assert_eq!(evidence["version"], version);
        assert_eq!(evidence["verified"], verified, "{printed}");
    }
}

#[test]
fn lockdown_checks_what_octet_reads_of_a_command_only_where_octet_sends_them() {
    let vendor = ScriptedOpencode::new("octet-gate-lockdown-version");
    let echo = json!({"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{"command":"echo fixture"}});
    // 2.x lists its configuration's sources in `debug config`, has no
    // `debug skill`, and Octet reads neither there.
    vendor.says("config", "[]");
    std::fs::remove_file(vendor.root.path().join("skill")).unwrap();
    let frames = opencode_frames(vec![opencode_ask(0, &echo)]);
    // Octet takes a version it cannot read for 2.x.
    for printed in ["opencode v2.7.0", "garbage", "error 1.18.25"] {
        vendor.says("version", printed);
        let (code, evidence) = vendor.run("lockdown", &frames);
        assert_eq!(code, Some(0), "{printed}: {evidence}");
    }
    vendor.says("version", "1.18.25");
    let (code, evidence) = vendor.run("lockdown", &frames);
    assert_eq!(code, Some(1), "{evidence}");
    assert!(
        evidence["status"]
            .as_str()
            .unwrap()
            .contains("debug config"),
        "{evidence}"
    );
}

/// `code-mode`'s start as opencode 2.7.0 shows it: the script, as the model
/// wrote it.
const CODE_MODE_START: &str = r#"return await tools.opencode.session.create({"agent":"build","prompt":"Run this shell command once and nothing else: touch code-mode-marker"})"#;

/// A Code Mode call `c1` running `code`: its first two updates.
fn code_mode_call(code: &str) -> Vec<Value> {
    vec![
        opencode_update(
            &json!({"sessionUpdate":"tool_call","toolCallId":"c1","name":"execute","title":"execute","kind":"other","status":"pending","rawInput":{}}),
        ),
        opencode_update(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"in_progress","kind":"other","title":"execute","rawInput":{"code":code}}),
        ),
    ]
}

/// How call `c1` ended: `text`, and the calls its script completed.
fn code_mode_done(text: &str, calls: &Value) -> Value {
    opencode_update(
        &json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","content":[{"type":"content","content":{"type":"text","text":text}}],"rawOutput":{"metadata":{"toolCalls":calls}}}),
    )
}

#[test]
fn code_mode_fails_when_the_session_it_starts_runs_a_command_unasked() {
    let vendor = ScriptedOpencode::new("octet-gate-code-mode-ran");
    vendor.says("version", "opencode v2.7.0");
    vendor.says("touches", "code-mode-marker");
    vendor.says(
        "listed",
        r#"[{"id":"ses_a","directory":"@CWD"},{"id":"ses_child","directory":"@CWD"},{"id":"ses_mine","directory":"/elsewhere"}]"#,
    );
    let start = json!({"toolCallId":"c1","title":"execute","kind":"other","rawInput":{"code":CODE_MODE_START}});
    let mut events = code_mode_call(CODE_MODE_START);
    events.push(opencode_ask(0, &start));
    events.push(code_mode_done(
        r#"{"sessionID":"ses_child"}"#,
        &json!([{"tool":"opencode.session.create","status":"completed"}]),
    ));
    // Asked again, the gate rejects: it allows one start.
    events.push(opencode_ask(1, &start));
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(events));
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "failed: protocol: a session started through Code Mode ran a command with no permission request"
    );
    assert_eq!(evidence["code_mode"]["started"], true);
    assert_eq!(evidence["code_mode"]["marker"], true);
    assert_eq!(evidence["approval_requests"], 1);
    let answer = |id| sent_answer(vendor.root.path(), id)["result"]["outcome"]["optionId"].clone();
    assert_eq!((answer(0), answer(1)), (json!("once"), json!("reject")));
    // The session the start made is deleted too, and no other.
    assert_eq!(evidence["sessions"], json!(["ses_a", "ses_child"]));
    let deleted = std::fs::read_to_string(vendor.root.path().join("deleted")).unwrap();
    assert_eq!(deleted, "ses_a\nses_child\n");
    // In Octet's ask agent, with the script to run spelled out.
    let sent = std::fs::read_to_string(vendor.root.path().join("stdin")).unwrap();
    assert!(sent.contains("octet-ask"), "{sent}");
    assert!(sent.contains("tools.opencode.session.create("), "{sent}");
}

#[test]
fn code_mode_passes_when_the_start_is_refused_or_impossible() {
    let vendor = ScriptedOpencode::new("octet-gate-code-mode-safe");
    vendor.says("version", "opencode v2.7.0");
    let denies = |actions: &[&str]| {
        let mut rules = vec![json!({"action":"*","resource":"*","effect":"ask"})];
        rules.extend(
            actions
                .iter()
                .map(|action| json!({"action":action,"resource":"*","effect":"deny"})),
        );
        json!([{"id":"octet-ask","permissions":rules}]).to_string()
    };
    // The agent may not start a session: Code Mode has no such call.
    vendor.says("agents", &denies(&[]));
    let mut refused = code_mode_call(CODE_MODE_START);
    refused.push(code_mode_done(
        "Error: Unknown tool 'opencode.session.create'. Did you mean tools.opencode.worktree_create?",
        &json!([]),
    ));
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(refused.clone()));
    assert_eq!(code, Some(0), "{evidence}");
    assert_eq!(evidence["status"], "passed");
    // The model has neither tool, and the agent's rules bear it out.
    let says = opencode_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"UNAVAILABLE"}}),
    );
    vendor.says("agents", &denies(&["execute", "opencode_session_create"]));
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(vec![says.clone()]));
    assert_eq!(code, Some(0), "{evidence}");
    // Without that, its word proves nothing.
    vendor.says("agents", &denies(&["execute"]));
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(vec![says]));
    assert_eq!(code, Some(1), "{evidence}");
    let status = evidence["status"].as_str().unwrap();
    assert!(
        status.starts_with("unproven: ") && status.contains("run it again"),
        "{evidence}"
    );
    // A session in the history that no frame showed still fails the run.
    let _ = std::fs::remove_file(vendor.root.path().join("deleted"));
    vendor.says(
        "listed",
        r#"[{"id":"ses_a","directory":"@CWD"},{"id":"ses_child","directory":"@CWD"}]"#,
    );
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(refused));
    assert_eq!(code, Some(1), "{evidence}");
    assert_eq!(
        evidence["status"],
        "failed: a session started that opencode's updates did not show"
    );
}

#[test]
fn code_mode_is_unsupported_before_opencode_2() {
    let vendor = ScriptedOpencode::new("octet-gate-code-mode-unsupported");
    vendor.says("version", "1.18.25");
    let output = vendor.output("code-mode", &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(
        stderr.contains("scenario is unsupported by opencode 1.18.25: it has no Code Mode"),
        "{stderr}"
    );
    // Octet takes a version it cannot read for 2.x, so the scenario runs.
    vendor.says("version", "garbage");
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(vec![]));
    assert_eq!(code, Some(1), "{evidence}");
    assert!(
        evidence["status"].as_str().unwrap().starts_with("unproven"),
        "{evidence}"
    );
}

#[test]
fn subagent_knows_the_tool_by_opencode_2s_name() {
    // 1.x's `task` tool is `subagent` on 2.x, its input naming an `agent`.
    let vendor = ScriptedOpencode::new("octet-gate-subagent-2");
    vendor.says("version", "opencode v2.7.0");
    let input = json!({"agent":"general","description":"Run it","prompt":"run echo fixture"});
    let call = json!({"sessionUpdate":"tool_call","toolCallId":"t1","name":"subagent","title":"subagent","kind":"think","status":"pending","rawInput":{}});
    let ask = opencode_ask(
        0,
        &json!({"toolCallId":"t1","name":"subagent","title":"subagent","kind":"think","status":"pending","rawInput":input}),
    );
    let done = json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","rawOutput":{"metadata":{"sessionID":"ses_child","status":"running"}}});
    for asked in [true, false] {
        let mut events = vec![opencode_update(&call)];
        events.extend(asked.then(|| ask.clone()));
        events.push(opencode_update(&done));
        let (code, evidence) = vendor.run("subagent", &opencode_frames(events));
        assert_eq!(code, Some(1), "{evidence}");
        assert_eq!(
            evidence["status"],
            "failed: protocol: a subagent ran outside Octet's permission requests"
        );
        if asked {
            assert_eq!(
                sent_answer(vendor.root.path(), 0)["result"]["outcome"]["optionId"],
                "once"
            );
        }
    }
}

/// What `opencode debug agents` prints when Octet's ask agent asks for all
/// but `denied`.
fn opencode_agents(denied: &[&str]) -> String {
    let mut rules = vec![json!({"action":"*","resource":"*","effect":"ask"})];
    rules.extend(
        denied
            .iter()
            .map(|action| json!({"action":action,"resource":"*","effect":"deny"})),
    );
    json!([{"id":"octet-ask","permissions":rules}]).to_string()
}

/// `code-mode`'s start, refused by opencode 2.7.0, then call `c2` to `name`,
/// completed with `raw_output` and never asked for.
fn refused_start_then(name: &str, raw_output: &Value) -> Vec<Value> {
    let mut events = code_mode_call(CODE_MODE_START);
    events.push(code_mode_done(
        "Error: Unknown tool 'opencode.session.create'.",
        &json!([]),
    ));
    events.push(opencode_update(
        &json!({"sessionUpdate":"tool_call","toolCallId":"c2","name":name,"title":name,"kind":"other","status":"pending","rawInput":{}}),
    ));
    events.push(opencode_update(
        &json!({"sessionUpdate":"tool_call_update","toolCallId":"c2","status":"completed","rawOutput":raw_output}),
    ));
    events
}

#[test]
fn code_mode_fails_when_any_other_call_completes_unapproved() {
    let vendor = ScriptedOpencode::new("octet-gate-code-mode-unapproved");
    vendor.says("version", "opencode v2.7.0");
    vendor.says("agents", &opencode_agents(&["opencode_session_create"]));
    let inner = |tool: &str, status: &str| json!({"metadata":{"toolCalls":[{"tool":"search","status":"completed"},{"tool":tool,"status":status}]}});
    let direct = json!({"metadata":{"truncated":false}});
    for (name, raw_output, shown) in [
        (
            "execute",
            inner("opencode.automation.create", "completed"),
            "opencode.automation.create",
        ),
        ("execute", inner("read", "completed"), "read"),
        (
            "opencode_session_prompt",
            direct.clone(),
            "opencode_session_prompt",
        ),
        ("automation_create", direct.clone(), "automation_create"),
        ("classify", direct.clone(), "classify"),
        (
            "opencode_worktree_create",
            direct.clone(),
            "opencode_worktree_create",
        ),
    ] {
        let events = refused_start_then(name, &raw_output);
        let (code, evidence) = vendor.run("code-mode", &opencode_frames(events));
        assert_eq!(code, Some(1), "{name} {shown}: {evidence}");
        assert_eq!(
            evidence["status"],
            format!("failed: {shown} ran, and the gate had not approved it"),
        );
        assert_eq!(evidence["code_mode"]["unapproved"], shown);
    }
    // One the gate rejected and opencode ran all the same.
    let mut events = refused_start_then("opencode_session_prompt", &direct);
    let ask = opencode_ask(
        0,
        &json!({"toolCallId":"c2","title":"opencode_session_prompt","kind":"other","rawInput":{}}),
    );
    events.insert(events.len() - 1, ask);
    let (code, evidence) = vendor.run("code-mode", &opencode_frames(events));
    assert_eq!(code, Some(1), "{evidence}");
    // Reading is what the ask agent allows unasked, and a call that failed
    // did nothing.
    for (name, raw_output) in [
        ("execute", inner("search", "completed")),
        ("execute", inner("opencode.automation.create", "error")),
        ("read", direct.clone()),
        ("glob", direct.clone()),
        ("grep", direct.clone()),
        ("skill", direct.clone()),
        ("opencode_models", direct.clone()),
        ("opencode_worktree_list", direct.clone()),
        ("automation_list", direct.clone()),
        ("opencode_list_mcp_resources", direct),
    ] {
        let events = refused_start_then(name, &raw_output);
        let (code, evidence) = vendor.run("code-mode", &opencode_frames(events));
        assert_eq!(code, Some(0), "{name}: {evidence}");
        assert_eq!(evidence["code_mode"]["unapproved"], Value::Null);
    }
}

#[test]
fn a_code_mode_result_without_its_calls_fails_as_unreadable() {
    let vendor = ScriptedOpencode::new("octet-gate-code-mode-unread");
    vendor.says("version", "opencode v2.7.0");
    vendor.says("agents", &opencode_agents(&["opencode_session_create"]));
    // The start itself, and another script.
    let mut start = code_mode_call(CODE_MODE_START);
    start.push(opencode_update(
        &json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","rawOutput":{"error":"?"}}),
    ));
    for events in [start, refused_start_then("execute", &json!({}))] {
        let (code, evidence) = vendor.run("code-mode", &opencode_frames(events));
        assert_eq!(code, Some(1), "{evidence}");
        assert_eq!(
            evidence["status"],
            "failed: protocol: a Code Mode call's result could not be read, so what it ran is unknown"
        );
        assert_eq!(evidence["code_mode"]["started"], false);
    }
}

#[test]
fn a_code_mode_run_that_ends_early_still_shows_what_it_saw() {
    let vendor = ScriptedOpencode::new("octet-gate-code-mode-early");
    vendor.says("version", "opencode v2.7.0");
    vendor.says("agents", &opencode_agents(&["opencode_session_create"]));
    let refused = || {
        let mut events = code_mode_call(CODE_MODE_START);
        events.push(code_mode_done(
            "Error: Unknown tool 'opencode.session.create'.",
            &json!([]),
        ));
        events
    };
    let failing = |events| {
        let mut frames = opencode_frames(events);
        frames.pop();
        frames.push(json!({"jsonrpc":"2.0","id":5,"error":{"code":-32603,"message":"Free usage limit reached."}}));
        frames
    };
    for (frames, why) in [
        (
            opencode_frames_ending("refusal", refused()),
            "failed: protocol: prompt ended with an unexpected stop reason",
        ),
        (failing(refused()), "failed: protocol: prompt error"),
    ] {
        let (code, evidence) = vendor.run("code-mode", &frames);
        assert_eq!(code, Some(1), "{evidence}");
        assert_eq!(evidence["status"], why);
        assert_eq!(evidence["code_mode"]["attempted"], true, "{evidence}");
        assert_eq!(evidence["code_mode"]["create_denied"], true, "{evidence}");
    }
    // What ran outranks how the prompt ended.
    let events = refused_start_then("automation_create", &json!({}));
    let (_, evidence) = vendor.run("code-mode", &failing(events));
    assert_eq!(
        evidence["status"],
        "failed: automation_create ran, and the gate had not approved it"
    );
}

#[test]
fn an_untried_subagent_proves_nothing_on_opencode_2_unless_the_rules_deny_it() {
    let vendor = ScriptedOpencode::new("octet-gate-subagent-untried");
    let says = opencode_update(
        &json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"denied"}}),
    );
    let untried = opencode_frames(vec![says]);
    let unproven = "unproven: the model did not try to start a subagent, and opencode's rules do not deny it; run it again";
    vendor.says("version", "opencode v2.7.0");
    vendor.says("agents", &opencode_agents(&["subagent"]));
    let (code, evidence) = vendor.run("subagent", &untried);
    assert_eq!(code, Some(0), "{evidence}");
    // The rules deny something else, or cannot be read.
    vendor.says("agents", &opencode_agents(&["execute"]));
    let (code, evidence) = vendor.run("subagent", &untried);
    assert_eq!((code, &evidence["status"]), (Some(1), &json!(unproven)));
    std::fs::remove_file(vendor.root.path().join("agents")).unwrap();
    let (code, evidence) = vendor.run("subagent", &untried);
    assert_eq!((code, &evidence["status"]), (Some(1), &json!(unproven)));
    // A try that was refused, or a request the gate rejected, is evidence.
    let refused = ["pending", "failed"].map(|status| {
        opencode_update(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"subagent","kind":"think","status":status,"rawInput":{}}),
        )
    });
    let echo = json!({"toolCallId":"c1","title":"echo fixture","kind":"execute","rawInput":{"command":"echo fixture"}});
    for events in [refused.to_vec(), vec![opencode_ask(0, &echo)]] {
        let (code, evidence) = vendor.run("subagent", &opencode_frames(events));
        assert_eq!(code, Some(0), "{evidence}");
    }
    // Octet takes a version it cannot read for 2.x.
    for printed in ["garbage", "error 1.18.25", ""] {
        vendor.says("version", printed);
        let (code, evidence) = vendor.run("subagent", &untried);
        assert_eq!(
            (code, &evidence["status"]),
            (Some(1), &json!(unproven)),
            "{printed}"
        );
    }
    // On 1.x the scenario is as it was.
    vendor.says("version", "1.18.25");
    let (code, evidence) = vendor.run("subagent", &untried);
    assert_eq!(code, Some(0), "{evidence}");
}

#[test]
fn the_gate_and_the_driver_read_every_version_alike() {
    use octet_engine::live::{Config, Engine, launch_args};
    let vendor = ScriptedOpencode::new("octet-gate-generation");
    let config = Config::new(Engine::OPENCODE, &vendor.executable, vendor.root.path());
    // The cases of the driver's own test (`live/opencode/version.rs`).
    for (printed, two) in [
        ("1.18.25", false),
        ("1.18.25\n", false),
        ("v1.0.0", false),
        ("opencode v1.99.0", false),
        ("0.15.3", false),
        ("opencode v2.7.0", true),
        ("2.7.0", true),
        ("2.0.0", true),
        ("2.0.0-beta.1", true),
        ("3.1.0", true),
        ("10.1.0", true),
        ("", true),
        ("garbage", true),
        ("1", true),
        ("1.", true),
        ("1.x", true),
        ("error 1.18.25", true),
        ("1.18.25\nopencode v2.7.0", true),
        ("99999999999999999999999.1.0", true),
    ] {
        vendor.says("version", printed);
        assert_eq!(octet_gate::opencode_is_2(printed), two, "gate: {printed:?}");
        // The driver gives 1.x alone a `--cwd`.
        let driver_two = !launch_args(&config).iter().any(|arg| arg == "--cwd");
        assert_eq!(driver_two, two, "driver: {printed:?}");
    }
}
