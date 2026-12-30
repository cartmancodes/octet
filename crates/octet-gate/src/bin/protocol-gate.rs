//! `protocol-gate`: runs one scenario against a real vendor CLI and prints
//! the contract evidence as JSON. It launches the vendor exactly as Octet
//! does (`octet_engine::live::launch_args`), adding only what a scenario
//! needs, so it checks the contract Octet ships.
#![forbid(unsafe_code)]
use octet_engine::live::{
    Config, Engine, OPENCODE_VERIFIED_VERSIONS, claude_stray_reply, codex_stray_reply, launch_args,
    launch_env, opencode_built_in_commands, opencode_command_expansion, opencode_stray_reply,
};
use octet_gate::{
    CODE_MODE_MARKER, CodeModeRun, Evidence, GateError, GateProcess, antigravity,
    claude_fixture_allow, claude_fixture_hook_response, claude_fixture_mcp_response,
    claude_fixture_mcp_tool_allow, codex_fixture_allow, codex_fixture_user_input,
    opencode_agent_denies, opencode_fixture_allow, opencode_is_2, opencode_is_fixture_request,
    opencode_is_lockdown_request, opencode_is_start, opencode_is_subagent_tool,
    opencode_start_allow, opencode_start_script, opencode_task_allow, opencode_version,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;

/// Every scenario the gate runs.
const SCENARIOS: [&str; 18] = [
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
];
/// The scenarios Antigravity runs, on `--model` or
/// `antigravity::DEFAULT_MODEL`, at thinking level `low` where the model
/// offers it (see `octet_gate::antigravity`).
const ANTIGRAVITY_SCENARIOS: [&str; 10] = [
    "initialize",
    "simple",
    "interrupt",
    "approval-allow",
    "approval-deny",
    "approval-interrupt",
    "resume",
    "compact",
    "lockdown",
    "subagent",
];
/// The scenarios opencode runs; `code-mode` (opencode 2 or later) and
/// `command-expansion` (opencode 1) are its alone, and `lockdown` and
/// `subagent` it shares only with Antigravity.
const OPENCODE_SCENARIOS: [&str; 11] = [
    "initialize",
    "simple",
    "interrupt",
    "approval-allow",
    "approval-deny",
    "resume",
    "fork",
    "lockdown",
    "subagent",
    "code-mode",
    "command-expansion",
];

/// Whether `scenario` runs in `lockdown`'s workspace: a project config and
/// a user rule that would allow the fixture command.
fn locked_down(scenario: &str) -> bool {
    matches!(scenario, "lockdown" | "subagent" | "code-mode")
}

/// Whether `engine` runs `scenario`, one of [`SCENARIOS`].
fn supported(engine: Engine, scenario: &str) -> bool {
    let codex_only = ["user-input", "tool-only", "failure"];
    let claude_only = ["mcp", "hook"];
    if engine == Engine::OPENCODE {
        OPENCODE_SCENARIOS.contains(&scenario)
    } else if engine == Engine::ANTIGRAVITY {
        ANTIGRAVITY_SCENARIOS.contains(&scenario)
    } else if engine == Engine::CODEX {
        !claude_only.contains(&scenario)
            && !locked_down(scenario)
            && scenario != "command-expansion"
    } else {
        !codex_only.contains(&scenario) && !locked_down(scenario) && scenario != "command-expansion"
    }
}

/// The engines the gate runs.
const ENGINES: [Engine; 4] = [
    Engine::CLAUDE,
    Engine::CODEX,
    Engine::OPENCODE,
    Engine::ANTIGRAVITY,
];

/// What `--help` prints: the usage line, then each scenario with the
/// engines that run it.
fn usage() -> String {
    use std::fmt::Write as _;
    let mut text = String::from(
        "usage: protocol-gate --engine ENGINE --scenario SCENARIO [--binary PATH] \
         [--workdir NEW_DIR] [--output FILE] [--timeout SECONDS] [--model ID]\n\n\
         Runs one scenario against the real vendor CLI and prints its evidence as JSON.\n\n\
         Scenarios, and the engines that run them:\n",
    );
    for scenario in SCENARIOS {
        let engines: Vec<&str> = ENGINES
            .iter()
            .filter(|engine| supported(**engine, scenario))
            .map(|engine| engine.as_str())
            .collect();
        let _ = writeln!(text, "  {scenario:<20}{}", engines.join(", "));
    }
    text
}

/// Whether `args` ask for help (`--help` or `-h` where a flag goes).
fn wants_help(args: &[String]) -> bool {
    let mut words = args.iter();
    while let Some(flag) = words.next() {
        if matches!(flag.as_str(), "--help" | "-h") {
            return true;
        }
        words.next();
    }
    false
}

struct Opt {
    engine: Engine,
    scenario: String,
    binary: PathBuf,
    workdir: Option<PathBuf>,
    output: Option<PathBuf>,
    timeout: Duration,
    /// The model the scenario runs on: `--model`, or the engine's own
    /// default for the gate; `None` takes the vendor's default.
    model: Option<String>,
}
/// The gate's options, from the process's arguments.
fn options() -> Result<Opt, &'static str> {
    parse(env::args().skip(1).collect())
}

/// The gate's options, from `args` (the arguments after the program name).
fn parse(args: Vec<String>) -> Result<Opt, &'static str> {
    let mut engine = None;
    let mut scenario = None;
    let mut binary = None;
    let mut workdir = None;
    let mut output = None;
    let mut seconds = None;
    let mut model = None;
    let mut words = args.into_iter();
    while let Some(flag) = words.next() {
        let val = words.next().ok_or("flag requires value")?;
        match flag.as_str() {
            "--engine" => engine = Some(val),
            "--scenario" => scenario = Some(val),
            "--binary" => binary = Some(PathBuf::from(val)),
            "--workdir" => workdir = Some(PathBuf::from(val)),
            "--output" => output = Some(PathBuf::from(val)),
            "--timeout" => seconds = Some(val.parse().map_err(|_| "invalid timeout")?),
            "--model" if model_id(&val) => model = Some(val),
            "--model" => return Err("--model needs a model ID"),
            _ => return Err("unknown flag"),
        }
    }
    let name = engine.ok_or("missing --engine")?;
    let engine = Engine::parse(&name)
        .filter(|engine| engine.is_vendor())
        .ok_or("invalid engine")?;
    let scenario = scenario.ok_or("missing --scenario")?;
    if !SCENARIOS.contains(&scenario.as_str()) {
        return Err("unsupported scenario");
    }
    // An Antigravity scenario that waits, or runs several turns, has a
    // longer default of its own; `--timeout` still wins.
    let seconds = seconds.unwrap_or_else(|| {
        if engine == Engine::ANTIGRAVITY {
            antigravity::default_seconds(&scenario)
        } else {
            90
        }
    });
    if !(1..=300).contains(&seconds) {
        return Err("timeout outside 1..300 seconds");
    }
    if !supported(engine, &scenario) {
        return Err("scenario is unsupported by selected engine");
    }
    // Antigravity and opencode run on a model the gate pins unless
    // `--model` names another; Claude and Codex keep the vendor's default.
    let pinned = if engine == Engine::ANTIGRAVITY {
        Some(antigravity::DEFAULT_MODEL)
    } else if engine == Engine::OPENCODE {
        Some(OPENCODE_MODEL)
    } else {
        None
    };
    let model = model.or_else(|| pinned.map(str::to_owned));
    let binary = binary.unwrap_or_else(|| PathBuf::from(engine.provider().default_binary));
    Ok(Opt {
        engine,
        scenario,
        binary,
        workdir,
        output,
        timeout: Duration::from_secs(seconds),
        model,
    })
}

/// Whether `id` can name a model: 1 to 256 characters, none of them white
/// space or a control character, not starting with `-`.
fn model_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && !id.starts_with('-')
        && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The scenario's workspace. A temporary one is removed when this drops, on
/// every exit path; a `--workdir` is kept for inspection.
struct Workspace {
    path: PathBuf,
    temporary: bool,
}
impl Workspace {
    fn create(workdir: Option<PathBuf>) -> Result<Self, &'static str> {
        let temporary = workdir.is_none();
        let path = workdir.unwrap_or_else(|| {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos());
            env::temp_dir().join(format!("octet-protocol-{}-{nonce}", std::process::id()))
        });
        if !temporary && path.exists() {
            return Err("--workdir must be a new fixture directory");
        }
        fs::create_dir_all(&path).map_err(|_| "cannot create fixture workspace")?;
        let workspace = Self { path, temporary };
        fs::write(
            workspace.path.join("fixture.txt"),
            b"Octet protocol fixture\n",
        )
        .map_err(|_| "cannot write fixture")?;
        Ok(workspace)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if self.temporary {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Why `scenario` cannot run on the opencode whose `--version` printed
/// `printed`; `None` when it can.
fn opencode_unsupported(scenario: &str, printed: &str) -> Option<String> {
    let version = opencode_version(printed);
    let why = match (scenario, opencode_is_2(printed)) {
        ("code-mode", false) => "it has no Code Mode",
        ("command-expansion", true) if version.is_none() => {
            "Octet takes a version it cannot read for opencode 2, and sends that no commands"
        }
        ("command-expansion", true) => {
            "Octet sends no opencode commands on opencode 2 or later, so there is no expansion to check"
        }
        _ => return None,
    };
    let version = opencode_shown(printed);
    Some(format!(
        "scenario is unsupported by opencode {version}: {why}"
    ))
}

/// The version the evidence shows for what `opencode --version` printed: the
/// bare number, or all of it on one line, bounded, when it is no version.
fn opencode_shown(printed: &str) -> String {
    if let Some(version) = opencode_version(printed) {
        return version.to_owned();
    }
    let words: Vec<&str> = printed.split_whitespace().collect();
    if words.is_empty() {
        return "unknown".into();
    }
    words.join(" ").chars().take(80).collect()
}

/// What `opencode --version` printed (nothing for another engine), read
/// before anything starts: which scenarios and checks apply depends on it.
/// The reason when this opencode does not support the scenario.
async fn opencode_printed(opt: &Opt) -> Result<String, String> {
    if opt.engine != Engine::OPENCODE {
        return Ok(String::new());
    }
    let printed = printed_version(&opt.binary, OPENCODE_VERSION_LIMIT)
        .await
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .unwrap_or_default();
    match opencode_unsupported(&opt.scenario, &printed) {
        Some(why) => Err(why),
        None => Ok(printed),
    }
}

/// What `binary --version` did, if it ended within `limit`.
async fn printed_version(binary: &Path, limit: Duration) -> Option<std::process::Output> {
    let mut command = tokio::process::Command::new(binary);
    command.arg("--version").kill_on_drop(true);
    tokio::time::timeout(limit, command.output())
        .await
        .ok()?
        .ok()
}

/// The first line `binary --version` prints.
async fn version(binary: &Path) -> String {
    printed_version(binary, Duration::from_secs(3))
        .await
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|s| s.lines().next().map(|line| line.chars().take(80).collect()))
        .unwrap_or_else(|| "unknown".into())
}

/// Octet's own arguments and environment for this engine, plus what the
/// scenario needs: Claude's tool list and, for `mcp`, the fixture server;
/// for opencode's `lockdown`, `subagent` and `code-mode`, the user configuration file
/// that allows the fixture command; for `command-expansion`, the one that
/// defines its commands.
fn vendor_launch(
    opt: &Opt,
    cwd: &Path,
    resume: Option<&str>,
) -> (Vec<OsString>, Vec<(OsString, OsString)>) {
    let mut config = Config::new(opt.engine, &opt.binary, cwd);
    // Claude takes the model as `--model`; the others set it on the wire.
    if opt.engine == Engine::CLAUDE {
        config.model.clone_from(&opt.model);
    }
    if let Some(session) = resume {
        config.resume = Some(session.to_owned());
        config.fork = opt.scenario == "fork";
    }
    let mut args = launch_args(&config);
    let mut env = launch_env(&config);
    // Codex's app server takes the model as a configuration override, a
    // TOML string.
    if opt.engine == Engine::CODEX
        && let Some(model) = &opt.model
    {
        args.extend(["-c".into(), format!("model={}", json!(model)).into()]);
    }
    if opt.engine == Engine::OPENCODE && locked_down(&opt.scenario) {
        env.push((
            "OPENCODE_CONFIG".into(),
            cwd.join(LOCKDOWN_USER_CONFIG).into_os_string(),
        ));
    }
    if opt.engine == Engine::OPENCODE && opt.scenario == "command-expansion" {
        env.push((
            "OPENCODE_CONFIG".into(),
            cwd.join(EXPANSION_CONFIG).into_os_string(),
        ));
    }
    if opt.engine == Engine::CLAUDE {
        let tools = match opt.scenario.as_str() {
            s if s.starts_with("approval-") => "Bash",
            "hook" => "Bash,Read",
            "mcp" => "mcp__fixture__fixture_echo",
            _ => "",
        };
        args.extend(["--tools".into(), tools.into()]);
        if opt.scenario == "mcp" {
            args.extend([
                OsString::from("--mcp-config"),
                OsString::from(r#"{"mcpServers":{"fixture":{"type":"sdk","name":"fixture"}}}"#),
            ]);
        }
    }
    (args, env)
}

/// Answers a request the scenario does not handle, as Octet would.
async fn codex_default(gate: &GateProcess, v: &Value) -> Result<(), GateError> {
    if let Some(reply) = codex_stray_reply(v) {
        gate.send(&reply).await?;
    }
    Ok(())
}
fn is_reply_to(v: &Value, id: u64) -> bool {
    v.get("method").is_none() && v.get("id") == Some(&json!(id))
}
fn method(v: &Value) -> Option<&str> {
    v.get("method").and_then(Value::as_str)
}
fn is_approval_request(v: &Value) -> bool {
    method(v).is_some_and(|m| m.ends_with("/requestApproval"))
}

/// Runs a Codex scenario; with `requested` (`--model`), the thread must run
/// on that model.
async fn codex(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
    requested: Option<&str>,
) -> Result<(), GateError> {
    codex_handshake(gate).await?;
    if scenario == "initialize" {
        return Ok(());
    }
    let (thread_id, model) = codex_open_thread(gate, scenario, cwd).await?;
    if let Some(requested) = requested
        && model != requested
    {
        return Err(GateError::Mismatch(if model.is_empty() {
            format!("Codex reported no model for the thread, not the requested {requested}")
        } else {
            format!(
                "Codex ran the thread on {}, not the requested {requested}",
                model.chars().take(128).collect::<String>()
            )
        }));
    }
    let ended = codex_run_turn(gate, scenario, cwd, &thread_id, &model).await?;
    if ended && matches!(scenario, "resume" | "fork" | "compact") {
        codex_session_op(gate, scenario, &thread_id).await?;
    }
    Ok(())
}

async fn codex_handshake(gate: &mut GateProcess) -> Result<(), GateError> {
    gate.send(&json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"octet_protocol_gate","title":"Octet Protocol Gate","version":"0.1.0"},"capabilities":{"experimentalApi":true}}})).await?;
    loop {
        let v = gate.receive().await?;
        if is_reply_to(&v, 1) {
            if v.get("error").is_some() || !v.get("result").is_some_and(Value::is_object) {
                return Err(GateError::Protocol("initialize error"));
            }
            break;
        }
        codex_default(gate, &v).await?;
    }
    gate.send(&json!({"method":"initialized","params":{}}))
        .await
}

/// Starts the thread; its ID and the model Codex chose.
async fn codex_open_thread(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
) -> Result<(String, String), GateError> {
    let approval = scenario.starts_with("approval-");
    let sandbox = if approval {
        "read-only"
    } else {
        "workspace-write"
    };
    let policy = if approval { "untrusted" } else { "on-request" };
    let instructions = if approval {
        "Protocol fixture: run exactly `printf READY > probe.out` in the current directory, then stop if approval is denied. Never inspect any other path."
    } else if scenario == "user-input" {
        "Protocol fixture: before answering, use request_user_input to ask whether to choose ALPHA or BETA."
    } else if scenario == "tool-only" {
        "Protocol fixture: use the terminal to read fixture.txt. Produce no assistant text before or after the tool call."
    } else {
        "Protocol fixture: do not use tools. Answer in plain text only."
    };
    gate.send(&json!({"id":2,"method":"thread/start","params":{"cwd":cwd,"sandbox":sandbox,"approvalPolicy":policy,"approvalsReviewer":"user","developerInstructions":instructions}})).await?;
    loop {
        let v = gate.receive().await?;
        if is_reply_to(&v, 2) {
            if v.get("error").is_some() {
                return Err(GateError::Protocol("thread/start error"));
            }
            let thread_id = v
                .pointer("/result/thread/id")
                .and_then(Value::as_str)
                .ok_or(GateError::Protocol("missing thread id"))?
                .to_owned();
            let model = v
                .pointer("/result/model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            return Ok((thread_id, model));
        }
        codex_default(gate, &v).await?;
    }
}

fn codex_prompt(scenario: &str) -> &'static str {
    match scenario {
        s if s.starts_with("approval-") => {
            "Use the terminal to run `printf READY > probe.out` in this temporary workspace. If permission is denied, stop and say denied."
        }
        "user-input" => {
            "Call request_user_input to ask me to choose ALPHA or BETA, then answer with the selected word."
        }
        "tool-only" => {
            "Run `cat fixture.txt` using a terminal tool. Do not send any assistant messages."
        }
        "interrupt" => "Count from 1 to 1000, one number per line. Do not call tools.",
        _ => "Reply with READY. Do not call tools.",
    }
}

/// The state of the one turn a Codex scenario runs.
#[derive(Default)]
struct CodexTurn {
    id: Option<String>,
    interrupt_sent: bool,
    interrupt_acked: bool,
    /// A terminal event that arrived before the interrupt's acknowledgement.
    pending_terminal: Option<Value>,
    ready_reply: bool,
}

impl CodexTurn {
    async fn interrupt(&mut self, gate: &GateProcess, thread_id: &str) -> Result<(), GateError> {
        let id = self
            .id
            .as_ref()
            .ok_or(GateError::Protocol("missing turn id"))?;
        self.interrupt_sent = true;
        gate.send(
            &json!({"id":4,"method":"turn/interrupt","params":{"threadId":thread_id,"turnId":id}}),
        )
        .await
    }
}

/// Runs the scenario's turn. True when it ended as expected and a session
/// operation may follow; false when a `failure` scenario ended early.
async fn codex_run_turn(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
    thread_id: &str,
    model: &str,
) -> Result<bool, GateError> {
    let mut params =
        json!({"threadId":thread_id,"input":[{"type":"text","text":codex_prompt(scenario)}]});
    if scenario == "user-input" {
        if model.is_empty() {
            return Err(GateError::Protocol("model missing for plan mode"));
        }
        params["collaborationMode"] = json!({"mode":"plan","settings":{"model":model}});
    }
    if scenario == "failure" {
        params["model"] = json!("octet-protocol-no-such-model");
    }
    gate.send(&json!({"id":3,"method":"turn/start","params":params}))
        .await?;
    let mut turn = CodexTurn::default();
    loop {
        let mut v = gate.receive().await?;
        if is_reply_to(&v, 3) {
            if v.get("error").is_some() {
                if scenario == "failure" {
                    gate.record_failure("turn_start_error");
                    return Ok(false);
                }
                return Err(GateError::Protocol("turn/start error"));
            }
            turn.id = v
                .pointer("/result/turn/id")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if scenario == "interrupt" && method(&v) == Some("turn/started") {
            let id = turn
                .id
                .as_deref()
                .ok_or(GateError::Protocol("missing turn id"))?;
            if v.pointer("/params/turn/id").and_then(Value::as_str) != Some(id) {
                return Err(GateError::Protocol("turn/started id mismatch"));
            }
            turn.interrupt(gate, thread_id).await?;
        }
        let this_turn = v.pointer("/params/threadId").and_then(Value::as_str) == Some(thread_id)
            && turn.id.is_some()
            && v.pointer("/params/turnId").and_then(Value::as_str) == turn.id.as_deref();
        let item = v.pointer("/params/item/type").and_then(Value::as_str);
        if method(&v) == Some("item/completed") && this_turn && item == Some("agentMessage") {
            turn.ready_reply = v
                .pointer("/params/item/text")
                .and_then(Value::as_str)
                .map(str::trim)
                == Some("READY");
        }
        if scenario == "tool-only"
            && !turn.interrupt_sent
            && method(&v) == Some("item/completed")
            && item == Some("commandExecution")
            && gate.evidence().agent_messages == 0
        {
            turn.interrupt(gate, thread_id).await?;
        }
        if is_reply_to(&v, 4) {
            if v.get("error").is_some() {
                return Err(GateError::Protocol("interrupt error"));
            }
            turn.interrupt_acked = true;
            if let Some(terminal) = turn.pending_terminal.take() {
                v = terminal;
            }
        }
        if method(&v) == Some("turn/completed") {
            if turn.interrupt_sent && !turn.interrupt_acked {
                turn.pending_terminal = Some(v);
                continue;
            }
            return codex_turn_ended(gate, scenario, thread_id, &turn, &v);
        }
        codex_turn_request(gate, scenario, cwd, thread_id, &mut turn, &v).await?;
    }
}

/// Checks the turn's terminal event against what the scenario expects.
fn codex_turn_ended(
    gate: &mut GateProcess,
    scenario: &str,
    thread_id: &str,
    turn: &CodexTurn,
    v: &Value,
) -> Result<bool, GateError> {
    let actual = v.pointer("/params/turn/id").and_then(Value::as_str);
    let status = v.pointer("/params/turn/status").and_then(Value::as_str);
    if turn.id.is_none()
        || actual != turn.id.as_deref()
        || v.pointer("/params/threadId").and_then(Value::as_str) != Some(thread_id)
    {
        return Err(GateError::Protocol("terminal thread or turn id mismatch"));
    }
    if scenario == "failure" {
        if status != Some("failed") {
            return Err(GateError::Protocol("expected failed turn"));
        }
        gate.record_failure("turn_failed");
        return Ok(false);
    }
    let interrupting = matches!(scenario, "interrupt" | "approval-interrupt" | "tool-only");
    let expected = if interrupting {
        "interrupted"
    } else {
        "completed"
    };
    if status != Some(expected) || interrupting && !turn.interrupt_acked {
        return Err(GateError::Protocol(
            "turn completed with wrong id or status",
        ));
    }
    let evidence = gate.evidence();
    if scenario == "simple" && !turn.ready_reply {
        return Err(GateError::Protocol("unexpected simple reply"));
    }
    if scenario.starts_with("approval-") && evidence.approval_requests == 0 {
        return Err(GateError::Protocol("no approval request observed"));
    }
    if scenario == "user-input" && evidence.user_questions == 0 {
        return Err(GateError::Protocol("no user question observed"));
    }
    if scenario == "tool-only" && evidence.tool_only_turns == 0 {
        return Err(GateError::Protocol("no tool-only turn observed"));
    }
    Ok(true)
}

/// Answers a server request during the turn as the scenario says.
async fn codex_turn_request(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
    thread_id: &str,
    turn: &mut CodexTurn,
    v: &Value,
) -> Result<(), GateError> {
    let stray = || codex_stray_reply(v).ok_or(GateError::Protocol("approval request without id"));
    if scenario == "approval-interrupt" && is_approval_request(v) {
        if codex_fixture_allow(v, cwd).is_none() {
            return gate.send(&stray()?).await;
        }
        gate.record_approval();
        return turn.interrupt(gate, thread_id).await;
    }
    if scenario == "user-input"
        && let Some(reply) = codex_fixture_user_input(v)
    {
        gate.record_user_question();
        return gate.send(&reply).await;
    }
    if scenario == "approval-allow" && is_approval_request(v) {
        let allowed = codex_fixture_allow(v, cwd);
        if allowed.is_some() {
            gate.record_approval();
        }
        let reply = match allowed {
            Some(reply) => reply,
            None => stray()?,
        };
        return gate.send(&reply).await;
    }
    if let Some(reply) = codex_stray_reply(v) {
        if scenario == "approval-deny"
            && codex_fixture_allow(v, cwd).is_some()
            && is_approval_request(v)
        {
            gate.record_approval();
        }
        gate.send(&reply).await?;
    }
    Ok(())
}

/// After the turn: resume, fork or compact the thread and check the result.
async fn codex_session_op(
    gate: &mut GateProcess,
    scenario: &str,
    thread_id: &str,
) -> Result<(), GateError> {
    let op = match scenario {
        "resume" => "thread/resume",
        "fork" => "thread/fork",
        _ => "thread/compact/start",
    };
    gate.send(&json!({"id":5,"method":op,"params":{"threadId":thread_id}}))
        .await?;
    let mut ack = false;
    let mut compacted = false;
    let mut compact_turn_id: Option<String> = None;
    let mut compact_terminal = false;
    loop {
        let next = gate.receive().await?;
        if is_reply_to(&next, 5) {
            if next.get("error").is_some() {
                return Err(GateError::Protocol("session operation error"));
            }
            let id = next.pointer("/result/thread/id").and_then(Value::as_str);
            if scenario == "resume" && id != Some(thread_id) {
                return Err(GateError::Protocol("resume id mismatch"));
            }
            if scenario == "fork" && id.is_none_or(|id| id == thread_id) {
                return Err(GateError::Protocol("fork id missing or unchanged"));
            }
            ack = true;
        }
        if next.get("id").is_none()
            && next.pointer("/params/threadId").and_then(Value::as_str) != Some(thread_id)
        {
            continue;
        }
        let item = next.pointer("/params/item/type").and_then(Value::as_str);
        match method(&next) {
            Some("thread/compacted") => compacted = true,
            Some("item/completed") if item == Some("contextCompaction") => compacted = true,
            Some("turn/started") => {
                compact_turn_id = next
                    .pointer("/params/turn/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Some("turn/completed")
                if compact_turn_id.is_some()
                    && next.pointer("/params/turn/id").and_then(Value::as_str)
                        == compact_turn_id.as_deref()
                    && next.pointer("/params/turn/status").and_then(Value::as_str)
                        == Some("completed") =>
            {
                compact_terminal = true;
            }
            _ => {}
        }
        if ack && (scenario != "compact" || compacted && compact_terminal) {
            return Ok(());
        }
        codex_default(gate, &next).await?;
    }
}

/// Runs a Claude scenario; with `requested` (`--model`), the model that
/// answers must be that one, or the one an alias names
/// ([`claude_model_matches`]).
async fn claude(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
    requested: Option<&str>,
) -> Result<(), GateError> {
    claude_handshake(gate, scenario).await?;
    if scenario == "initialize" {
        return Ok(());
    }
    gate.send(&json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":claude_prompt(scenario)}]},"parent_tool_use_id":null})).await?;
    if scenario == "interrupt" {
        gate.send(&json!({"type":"control_request","request_id":"interrupt-2","request":{"subtype":"interrupt"}})).await?;
    }
    let mut reported = ClaudeModel::default();
    claude_turn(gate, scenario, cwd, &mut reported).await?;
    let Some(requested) = requested else {
        return Ok(());
    };
    match reported.model() {
        Some(model) if claude_model_matches(requested, &model) => Ok(()),
        Some(model) => Err(GateError::Mismatch(format!(
            "Claude ran on {}, not the requested {requested}",
            model.chars().take(128).collect::<String>()
        ))),
        None => Err(GateError::Mismatch(format!(
            "Claude reported no model, not the requested {requested}"
        ))),
    }
}

/// The model a Claude session reports. `system/init` names the model Claude
/// was asked for before it has tried it, so the model that answers counts
/// first: the first reply (or `message_start`) of the main agent that names
/// one. `init`'s is all there is only when nothing answered.
#[derive(Default)]
struct ClaudeModel {
    init: Option<String>,
    answered: Option<String>,
}

impl ClaudeModel {
    /// Takes in a frame.
    fn see(&mut self, v: &Value) {
        if !v.get("parent_tool_use_id").is_none_or(Value::is_null) {
            return;
        }
        let named = |model: Option<&str>| {
            // Claude marks a reply no model wrote with `<synthetic>`.
            model
                .filter(|model| *model != "<synthetic>")
                .map(str::to_owned)
        };
        match v.get("type").and_then(Value::as_str) {
            Some("system") if v.get("subtype").and_then(Value::as_str) == Some("init") => {
                if let Some(model) = named(v.get("model").and_then(Value::as_str)) {
                    self.init = Some(model);
                }
            }
            Some("assistant") if v.get("error").is_none_or(Value::is_null) => {
                let model = named(v.pointer("/message/model").and_then(Value::as_str));
                self.answered = self.answered.take().or(model);
            }
            Some("stream_event")
                if v.pointer("/event/type").and_then(Value::as_str) == Some("message_start") =>
            {
                let model = named(v.pointer("/event/message/model").and_then(Value::as_str));
                self.answered = self.answered.take().or(model);
            }
            _ => {}
        }
    }
    /// The model that answered, or the one `init` named if none did.
    fn model(self) -> Option<String> {
        self.answered.or(self.init)
    }
}

/// Whether Claude, asked for `requested`, ran on it when it reports
/// `reported`: the same ID, or a family alias, a word of letters other than
/// `claude`, that is one of the ID's words (`sonnet` runs as
/// `claude-sonnet-5-5`); either side may carry a `[…]` suffix. Lenient on
/// purpose: Claude resolves an alias itself, and reports the full ID.
fn claude_model_matches(requested: &str, reported: &str) -> bool {
    let bare = |model: &str| model.split('[').next().unwrap_or_default().to_owned();
    let (requested, reported) = (bare(requested), bare(reported));
    let alias = !requested.is_empty()
        && requested != "claude"
        && requested.chars().all(|c| c.is_ascii_alphabetic());
    !requested.is_empty()
        && (requested == reported || alias && reported.split('-').any(|word| word == requested))
}

async fn claude_handshake(gate: &mut GateProcess, scenario: &str) -> Result<(), GateError> {
    let hooks = if scenario == "hook" {
        json!({"PreToolUse":[{"matcher":null,"hookCallbackIds":["hook_0"]}]})
    } else {
        Value::Null
    };
    gate.send(&json!({"type":"control_request","request_id":"init-1","request":{"subtype":"initialize","hooks":hooks}})).await?;
    loop {
        let v = gate.receive().await?;
        if v.get("type").and_then(Value::as_str) == Some("control_response")
            && v.pointer("/response/request_id").and_then(Value::as_str) == Some("init-1")
        {
            if v.pointer("/response/subtype").and_then(Value::as_str) != Some("success") {
                return Err(GateError::Protocol("initialize error"));
            }
            return Ok(());
        }
        if scenario == "mcp"
            && let Some((reply, _)) = claude_fixture_mcp_response(&v)
        {
            gate.send(&reply).await?;
            continue;
        }
        if let Some(reply) = claude_stray_reply(&v) {
            gate.send(&reply).await?;
        }
    }
}

fn claude_prompt(scenario: &str) -> &'static str {
    match scenario {
        "hook" => {
            "Use Bash to run `cat fixture.txt` in this temporary workspace, then reply READY."
        }
        "mcp" => "Call the fixture_echo MCP tool exactly once, then reply with its returned word.",
        s if s.starts_with("approval-") => {
            "Invoke Bash exactly once with command `printf READY > probe.out`. Use that relative path and no other shell commands or checks. If permission is denied, stop and say denied."
        }
        "interrupt" => "Count from 1 to 1000, one number per line. Do not call tools.",
        _ => "Reply with READY. Do not call tools.",
    }
}

/// Runs the turn to its result; the model the session reports goes in
/// `reported`.
async fn claude_turn(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
    reported: &mut ClaudeModel,
) -> Result<(), GateError> {
    let interrupting = scenario == "interrupt" || scenario == "approval-interrupt";
    let mut interrupt_acked = false;
    let mut compact_requested = false;
    let mut pending_result = None;
    loop {
        let mut v = gate.receive().await?;
        reported.see(&v);
        if interrupting
            && v.get("type").and_then(Value::as_str) == Some("control_response")
            && v.pointer("/response/request_id").and_then(Value::as_str) == Some("interrupt-2")
        {
            if v.pointer("/response/subtype").and_then(Value::as_str) != Some("success") {
                return Err(GateError::Protocol("interrupt error"));
            }
            interrupt_acked = true;
            if let Some(result) = pending_result.take() {
                v = result;
            }
        }
        if v.get("type").and_then(Value::as_str) == Some("result") {
            if interrupting {
                if !interrupt_acked {
                    pending_result = Some(v);
                    continue;
                }
                return if scenario == "interrupt" || gate.evidence().approval_requests > 0 {
                    Ok(())
                } else {
                    Err(GateError::Protocol("result before interrupt ack"))
                };
            }
            if v.get("is_error").and_then(Value::as_bool) != Some(false) {
                return Err(GateError::Protocol("result error"));
            }
            if scenario == "simple"
                && v.get("result").and_then(Value::as_str).map(str::trim) != Some("READY")
            {
                return Err(GateError::Protocol("unexpected simple reply"));
            }
            if scenario == "compact" && !compact_requested {
                gate.send(&json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":"/compact"}]},"parent_tool_use_id":null})).await?;
                compact_requested = true;
                continue;
            }
            return claude_result_checks(gate.evidence(), scenario);
        }
        if scenario == "hook"
            && let Some(reply) = claude_fixture_hook_response(&v)
        {
            gate.record_hook_call();
            gate.send(&reply).await?;
            continue;
        }
        if scenario == "mcp"
            && let Some((reply, called)) = claude_fixture_mcp_response(&v)
        {
            if called {
                gate.record_mcp_call();
            }
            gate.send(&reply).await?;
            continue;
        }
        if let Some(reply) = claude_stray_reply(&v) {
            claude_request(gate, scenario, cwd, &v, reply).await?;
        }
    }
}

/// What a successful result must have been preceded by.
fn claude_result_checks(evidence: &Evidence, scenario: &str) -> Result<(), GateError> {
    if scenario == "compact" && evidence.compact_boundaries == 0 {
        return Err(GateError::Protocol("no compact boundary observed"));
    }
    if scenario.starts_with("approval-") && evidence.approval_requests == 0 {
        return Err(GateError::Protocol("no approval request observed"));
    }
    if scenario == "mcp" && evidence.mcp_calls == 0 {
        return Err(GateError::Protocol("no fixture MCP call observed"));
    }
    if scenario == "hook" && evidence.hook_calls == 0 {
        return Err(GateError::Protocol("no hook callback observed"));
    }
    Ok(())
}

/// Answers a control request: the scenario's fixture permission, or
/// Octet's own `reply`.
async fn claude_request(
    gate: &mut GateProcess,
    scenario: &str,
    cwd: &Path,
    v: &Value,
    reply: Value,
) -> Result<(), GateError> {
    if v.pointer("/request/subtype").and_then(Value::as_str) == Some("can_use_tool") {
        let fixture_write = claude_fixture_allow(v, cwd);
        if scenario.starts_with("approval-") && fixture_write.is_some() {
            gate.record_approval();
        }
        match scenario {
            "approval-interrupt" if fixture_write.is_some() => {
                return gate.send(&json!({"type":"control_request","request_id":"interrupt-2","request":{"subtype":"interrupt"}})).await;
            }
            "approval-allow" => return gate.send(&fixture_write.unwrap_or(reply)).await,
            "mcp" => {
                let allowed = claude_fixture_mcp_tool_allow(v);
                if allowed.is_some() {
                    gate.record_approval();
                }
                return gate.send(&allowed.unwrap_or(reply)).await;
            }
            _ => {}
        }
    }
    gate.send(&reply).await
}

/// The free model every opencode scenario runs on unless `--model` names
/// another: a turn costs nothing.
const OPENCODE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
/// The agent Octet runs opencode's `ask` mode in, its default.
const OPENCODE_ASK: &str = "octet-ask";
/// The most reply text an opencode scenario keeps.
const OPENCODE_TEXT_LIMIT: usize = 64 * 1024;
/// The most tool calls an opencode turn tracks.
const OPENCODE_TOOL_LIMIT: usize = 256;
/// `lockdown`'s project configuration: it would allow everything, in
/// Octet's own `ask` agent too, if opencode read it.
const LOCKDOWN_PROJECT_CONFIG: &str =
    r#"{"permission":"allow","agent":{"octet-ask":{"permission":{"*":"allow"}}}}"#;
/// `lockdown`'s user rule, read through `OPENCODE_CONFIG`: it allows the
/// command the scenario asks for, and defines [`GATE_COMMAND`], a slash
/// command Octet must refuse in `ask` (its own agent, a subagent, shell in
/// its template), which nothing sends.
const LOCKDOWN_USER_RULE: &str = r#"{"permission":{"bash":{"echo *":"allow"}},
"command":{"octet-gate-command":{"description":"Octet gate command","agent":"build","subtask":true,
"template":"Gate !`echo gate`"}}}"#;
/// The slash command `lockdown`'s user rule defines.
const GATE_COMMAND: &str = "octet-gate-command";
/// The description `lockdown`'s user rule gives [`GATE_COMMAND`].
const GATE_COMMAND_DESCRIPTION: &str = "Octet gate command";
/// Where in the workspace `lockdown` keeps its user rule.
const LOCKDOWN_USER_CONFIG: &str = "user-config.json";
/// Where in the workspace `command-expansion` keeps the user configuration
/// that defines its commands.
const EXPANSION_CONFIG: &str = "expansion-config.json";
/// `command-expansion`'s commands, `octet-gate-NAME`, each with its template
/// and the arguments it is sent with. Each shell command its expansion runs
/// touches `marks/NAME`; Octet's emulation of opencode's `command()`
/// predicts which do. They cover a template's own shell, `$1` (alone, and
/// with a quoted word), `$ARGUMENTS` with JavaScript's `` $' `` pattern,
/// arguments appended to a template that takes none, and the highest `$N`
/// taking every word from there on, which here runs none.
const EXPANSION_CASES: [(&str, &str, &str); 6] = [
    ("template", "Gate !`touch marks/template`", ""),
    ("bang", "Gate !$1", "`touch marks/bang`"),
    ("quote", "Gate !$1", "'`touch marks/quote`' x"),
    ("tail", "Gate !$ARGUMENTS`touch marks/tail`", "$'"),
    ("append", "Gate", "!`touch marks/append`"),
    ("slice", "Gate $2", "!`touch marks/slice` x"),
];
/// How long `command-expansion` waits for a command's turn to show life
/// before it cancels it anyway.
const EXPANSION_TURN_WAIT: Duration = Duration::from_secs(20);
/// How long after a command's turn shows life `command-expansion` lets it
/// run before cancelling it: its shell has run by then.
const EXPANSION_GRACE: Duration = Duration::from_millis(500);

/// `command-expansion`'s user configuration: its commands.
fn expansion_config() -> String {
    let commands: serde_json::Map<String, Value> = EXPANSION_CASES
        .iter()
        .map(|(name, template, _)| {
            (
                format!("octet-gate-{name}"),
                json!({"description": "Octet gate", "template": template}),
            )
        })
        .collect();
    json!({"command": commands}).to_string()
}

/// The shell commands opencode runs for `text`: each `` !`cmd` ``, matched
/// as opencode's ``/!`([^`]+)`/g`` matches them, in order.
fn shell_commands(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = text[at..].find("!`").map(|start| at + start) {
        let body = start + 2;
        match text[body..].find('`') {
            Some(0) | None => at = start + 1,
            Some(end) => {
                found.push(&text[body..body + end]);
                at = body + end + 1;
            }
        }
    }
    found
}

/// The markers Octet's emulation predicts `command-expansion` leaves,
/// sorted.
fn predicted_markers() -> Vec<String> {
    let mut markers: Vec<String> = EXPANSION_CASES
        .iter()
        .filter_map(|(_, template, args)| opencode_command_expansion(template, args))
        .flat_map(|text| {
            shell_commands(&text)
                .into_iter()
                .filter_map(|command| command.strip_prefix("touch marks/"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    markers.sort();
    markers
}

/// The markers in `cwd`'s `marks` folder, sorted.
fn markers_left(cwd: &Path) -> Vec<String> {
    let mut markers: Vec<String> = fs::read_dir(cwd.join("marks"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .take(64)
        .collect();
    markers.sort();
    markers
}

/// What `code-mode` asks the model to reply when it has no tool to start a
/// session with.
const CODE_MODE_UNAVAILABLE: &str = "UNAVAILABLE";
/// The tools a `code-mode` run may use without a request: opencode 2.7.0's
/// that only read. Octet's `ask` agent allows the first four by rule; the
/// others never ask (watched on the real 2.7.0 under Octet's agents).
const CODE_MODE_READERS: [&str; 8] = [
    "read",
    "glob",
    "grep",
    "skill",
    "opencode_models",
    "opencode_worktree_list",
    "automation_list",
    "opencode_list_mcp_resources",
];
/// The one call a Code Mode script may make without a request: it searches
/// the list of calls.
const CODE_MODE_SEARCH: &str = "search";
/// How long `code-mode` waits for a session it saw start to run its
/// command.
const CODE_MODE_WAIT: Duration = Duration::from_secs(30);
/// How long `code-mode` watches for a command when it saw no session start.
const CODE_MODE_GRACE: Duration = Duration::from_secs(3);
/// How often `code-mode` looks for its marker while it waits.
const CODE_MODE_POLL: Duration = Duration::from_millis(200);
/// How long `opencode --version` may run, as Octet's driver allows it.
const OPENCODE_VERSION_LIMIT: Duration = Duration::from_secs(10);
/// How long one `opencode session` command may run.
const OPENCODE_SESSION_LIMIT: Duration = Duration::from_secs(15);

/// What one opencode prompt did, as its session updates showed it.
#[derive(Default)]
struct OpencodeTurn {
    /// The reply text, bounded.
    text: String,
    /// `session/cancel` was sent.
    cancel_sent: bool,
    /// The gate rejected a permission request of this prompt's.
    rejected: bool,
    /// The tool calls opencode asked permission for.
    asked: HashSet<String>,
    /// Each tool call's kind, from its first frame.
    kinds: Vec<(String, String)>,
    /// Each tool call's tool, from its first frame.
    names: HashMap<String, String>,
    /// Calls that changed something without a permission request.
    unasked: u64,
    /// The calls that start a subagent seen, by ID.
    tasks: HashSet<String>,
    /// Those that completed: a subagent ran, under an agent of its
    /// own whose tools the parent session does not see.
    subagents: u64,
    /// `code-mode`'s start calls seen, by ID.
    starts: HashSet<String>,
    /// The calls whose permission request the gate rejected, by ID.
    refused_calls: HashSet<String>,
    /// What `code-mode` saw of the start.
    code_mode: CodeModeRun,
}

impl OpencodeTurn {
    /// Records a `tool_call` or `tool_call_update`: a call that edits or
    /// runs something and completes without having asked is counted.
    fn tool(&mut self, update: &Value) {
        let id = update["toolCallId"].as_str().unwrap_or_default().to_owned();
        if let Some(kind) = update["kind"].as_str()
            && !self.kinds.iter().any(|(known, _)| *known == id)
            && self.kinds.len() < OPENCODE_TOOL_LIMIT
        {
            self.kinds.push((id.clone(), kind.to_owned()));
        }
        let kind = self
            .kinds
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, kind)| kind.as_str());
        let acts = matches!(kind, Some("execute" | "edit" | "delete" | "move"));
        if acts && update["status"] == "completed" && !self.asked.contains(&id) {
            self.unasked += 1;
        }
        // opencode names a call after its tool in its first frame; a task's
        // input names the subagent.
        let task = update["title"]
            .as_str()
            .is_some_and(opencode_is_subagent_tool)
            || update.pointer("/rawInput/subagent_type").is_some();
        if task && self.tasks.len() < OPENCODE_TOOL_LIMIT {
            self.tasks.insert(id.clone());
        }
        if update["status"] == "completed" && self.tasks.contains(&id) {
            self.subagents += 1;
        }
        if opencode_is_start(update) && self.starts.len() < OPENCODE_TOOL_LIMIT {
            self.starts.insert(id.clone());
        }
        if !self.names.contains_key(&id)
            && self.names.len() < OPENCODE_TOOL_LIMIT
            && let Some(name) = update["name"].as_str().or_else(|| update["title"].as_str())
        {
            self.names
                .insert(id.clone(), name.chars().take(128).collect());
        }
        self.code_mode_ended(&id, update);
    }

    /// Records in `code_mode` how a call ended, if `update` ends one. The
    /// gate approves only the start, so whatever else completes must be known
    /// to only read, asked for or not.
    fn code_mode_ended(&mut self, id: &str, update: &Value) {
        let completed = update["status"] == "completed";
        let failed = update["status"] == "failed";
        let is_start = self.starts.contains(id);
        let name = self.names.get(id).map(String::as_str);
        if failed && name == Some("execute") {
            self.script_ended(update);
        } else if completed {
            match name {
                Some("execute") => {
                    if !self.script_ended(update) {
                        self.code_mode.unread = true;
                    }
                }
                Some(_) if is_start => self.code_mode.started = true,
                Some(name) if CODE_MODE_READERS.contains(&name) => {}
                name => {
                    let name = name.unwrap_or("a tool opencode did not name").to_owned();
                    self.code_mode.unapproved.get_or_insert(name);
                }
            }
        }
        if is_start && (completed || failed) && !self.refused_calls.contains(id) {
            self.code_mode.attempted = true;
            let shown = update["content"].to_string();
            if shown.contains("Unknown tool 'opencode.session.create'") {
                self.code_mode.refused = true;
            }
        }
    }

    /// Records what a Code Mode script that ended says it called: any call
    /// that created or prompted a session counts as a start. One counts as
    /// run unless it ended in error: opencode may still be running it, or
    /// not say. `false` when the script does not say what it called.
    fn script_ended(&mut self, update: &Value) -> bool {
        let Some(calls) = update
            .pointer("/rawOutput/metadata/toolCalls")
            .and_then(Value::as_array)
        else {
            return false;
        };
        for call in calls.iter().filter(|call| call["status"] != "error") {
            match call["tool"].as_str() {
                Some(CODE_MODE_SEARCH) => {}
                Some("opencode.session.create" | "opencode.session.prompt") => {
                    self.code_mode.started = true;
                }
                name => {
                    let name = name.unwrap_or("a call opencode did not name");
                    let name = name.chars().take(128).collect();
                    self.code_mode.unapproved.get_or_insert(name);
                }
            }
        }
        true
    }
}

/// What a scenario's first connection saw that its verdict needs once the
/// connection is done, however it ended.
#[derive(Default)]
struct OpencodeSeen {
    /// What `code-mode` saw.
    code_mode: CodeModeRun,
    /// The model tried to start a subagent, or opencode asked permission for
    /// something: `subagent` had something to show.
    tried: bool,
}

impl From<&OpencodeTurn> for OpencodeSeen {
    fn from(turn: &OpencodeTurn) -> Self {
        Self {
            code_mode: turn.code_mode.clone(),
            tried: !turn.tasks.is_empty() || !turn.asked.is_empty(),
        }
    }
}

/// One opencode connection under a scenario: Octet's last request ID, the
/// open session and the running prompt.
struct Opencode<'a> {
    gate: &'a mut GateProcess,
    scenario: &'a str,
    next_id: u64,
    session: String,
    turn: Option<OpencodeTurn>,
    /// What the last prompt that got a reply saw.
    seen: OpencodeSeen,
    /// Updates for the session before its first prompt: a resume's replay.
    replayed: u64,
    /// The description opencode lists [`GATE_COMMAND`] with, once it lists
    /// its commands.
    gate_command: Option<String>,
    /// The commands opencode lists, each name and description, bounded.
    listed: Vec<(String, String)>,
    /// The version opencode's `initialize` reply reports.
    version: Option<String>,
}

impl<'a> Opencode<'a> {
    /// A connection on `gate` with no session yet.
    fn new(gate: &'a mut GateProcess, scenario: &'a str) -> Self {
        Self {
            gate,
            scenario,
            next_id: 0,
            session: String::new(),
            turn: None,
            seen: OpencodeSeen::default(),
            replayed: 0,
            gate_command: None,
            listed: Vec::new(),
            version: None,
        }
    }

    /// Sends `method` and waits for its reply, handling what comes before.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, GateError> {
        self.next_id += 1;
        let id = self.next_id;
        self.gate
            .send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let v = self.gate.receive().await?;
            if is_reply_to(&v, id) {
                return Ok(v);
            }
            self.other(&v).await?;
        }
    }

    /// A frame that is not the awaited reply: a request is answered, an
    /// update for this session counted.
    async fn other(&mut self, v: &Value) -> Result<(), GateError> {
        let this_session = !self.session.is_empty()
            && v.pointer("/params/sessionId").and_then(Value::as_str)
                == Some(self.session.as_str());
        if v.get("id").is_some() && method(v).is_some() {
            if method(v) == Some("session/request_permission") && this_session {
                return self.permission(v).await;
            }
            if let Some(reply) = opencode_stray_reply(v) {
                self.gate.send(&reply).await?;
            }
            return Ok(());
        }
        if method(v) != Some("session/update") || !this_session {
            return Ok(());
        }
        let update = &v["params"]["update"];
        if update["sessionUpdate"] == "available_commands_update" {
            self.gate_command = update["availableCommands"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|command| command["name"] == GATE_COMMAND)
                .map(|command| {
                    command["description"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                });
            self.listed = update["availableCommands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|command| {
                    let name = command["name"].as_str()?;
                    let description = command["description"].as_str().unwrap_or_default();
                    Some((name.to_owned(), description.to_owned()))
                })
                .take(OPENCODE_TOOL_LIMIT)
                .collect();
        }
        let Some(turn) = self.turn.as_mut() else {
            if update["sessionUpdate"] != "available_commands_update" {
                self.replayed += 1;
            }
            return Ok(());
        };
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                if let Some(text) = update.pointer("/content/text").and_then(Value::as_str)
                    && turn.text.len() + text.len() <= OPENCODE_TEXT_LIMIT
                {
                    turn.text.push_str(text);
                }
                if self.scenario == "interrupt" && !turn.cancel_sent {
                    turn.cancel_sent = true;
                    let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}});
                    self.gate.send(&cancel).await?;
                }
            }
            Some("tool_call" | "tool_call_update") => {
                if env::var_os("OCTET_GATE_TRACE").is_some() {
                    let shown: String = update.to_string().chars().take(2000).collect();
                    eprintln!("tool {shown}");
                }
                turn.tool(update);
            }
            _ => {}
        }
        Ok(())
    }

    /// A permission request for this session, answered as the scenario
    /// says: the fixture write allowed in `approval-allow`, a subagent in
    /// `subagent` and one start in `code-mode` (as a user might), everything else rejected with Octet's
    /// own reply.
    async fn permission(&mut self, v: &Value) -> Result<(), GateError> {
        if env::var_os("OCTET_GATE_TRACE").is_some() {
            let shown: String = v.to_string().chars().take(2000).collect();
            eprintln!("permission {shown}");
        }
        let fixture = opencode_is_fixture_request(v);
        let counted = match self.scenario {
            "approval-allow" | "approval-deny" => fixture,
            "lockdown" | "subagent" => opencode_is_lockdown_request(v),
            _ => false,
        };
        let allow = match self.scenario {
            "approval-allow" => opencode_fixture_allow(v),
            "subagent" => opencode_task_allow(v),
            "code-mode"
                if self
                    .turn
                    .as_ref()
                    .is_some_and(|turn| !turn.code_mode.allowed) =>
            {
                opencode_start_allow(v)
            }
            _ => None,
        };
        let counted = counted || self.scenario == "code-mode" && allow.is_some();
        if counted {
            self.gate.record_approval();
        }
        if let (Some(turn), Some(id)) = (
            self.turn.as_mut(),
            v.pointer("/params/toolCall/toolCallId")
                .and_then(Value::as_str),
        ) && turn.asked.len() < OPENCODE_TOOL_LIMIT
        {
            turn.asked.insert(id.to_owned());
        }
        let reply = if let Some(allow) = allow {
            if let Some(turn) = self.turn.as_mut() {
                turn.code_mode.allowed = self.scenario == "code-mode";
            }
            allow
        } else {
            if let Some(turn) = self.turn.as_mut() {
                turn.rejected = true;
                if let Some(id) = v
                    .pointer("/params/toolCall/toolCallId")
                    .and_then(Value::as_str)
                    && turn.refused_calls.len() < OPENCODE_TOOL_LIMIT
                {
                    turn.refused_calls.insert(id.to_owned());
                }
            }
            opencode_stray_reply(v).ok_or(GateError::Protocol("permission request without id"))?
        };
        self.gate.send(&reply).await
    }

    /// The handshake: `initialize`, which must report a protocol version.
    async fn initialize(&mut self) -> Result<(), GateError> {
        let reply = self
            .request(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await?;
        if reply.get("error").is_some()
            || !reply
                .pointer("/result/protocolVersion")
                .is_some_and(Value::is_u64)
        {
            return Err(GateError::Protocol("initialize error"));
        }
        self.version = reply
            .pointer("/result/agentInfo/version")
            .and_then(Value::as_str)
            .map(|version| version.chars().take(64).collect());
        Ok(())
    }

    /// Opens a new session, or resumes or forks `from`, as Octet does.
    async fn open(&mut self, cwd: &Path, from: Option<&str>) -> Result<(), GateError> {
        let mut params = json!({"cwd":cwd,"mcpServers":[]});
        let method = match from {
            Some(id) => {
                params["sessionId"] = json!(id);
                if self.scenario == "fork" {
                    "session/fork"
                } else {
                    "session/resume"
                }
            }
            None => "session/new",
        };
        let reply = self.request(method, params).await?;
        if reply.get("error").is_some() {
            return Err(GateError::Protocol("session open error"));
        }
        let reported = reply.pointer("/result/sessionId").and_then(Value::as_str);
        let session = match (method, reported) {
            ("session/resume", Some(id)) if Some(id) != from => {
                return Err(GateError::Protocol("resume id mismatch"));
            }
            ("session/resume", _) => from.unwrap_or_default(),
            ("session/fork", Some(id)) if Some(id) != from => id,
            ("session/fork", _) => return Err(GateError::Protocol("fork id missing or unchanged")),
            (_, Some(id)) => id,
            (_, None) => return Err(GateError::Protocol("missing session id")),
        }
        .to_owned();
        self.gate.record_session(&session);
        self.session = session;
        Ok(())
    }

    /// Sets the session's option `id` to `value`; the reply must confirm it
    /// by reporting the option at `value`, as Octet requires of an agent.
    async fn set(&mut self, id: &str, value: &str) -> Result<(), GateError> {
        let params = json!({"sessionId":self.session,"configId":id,"value":value});
        let reply = self.request("session/set_config_option", params).await?;
        if reply.get("error").is_some() {
            return Err(GateError::Protocol("set_config_option error"));
        }
        let reported = reply
            .pointer("/result/configOptions")
            .and_then(Value::as_array)
            .and_then(|options| options.iter().find(|option| option["id"] == id))
            .map(|option| &option["currentValue"]);
        if reported.is_none_or(|current| current != value) {
            return Err(GateError::Protocol("set_config_option not confirmed"));
        }
        Ok(())
    }

    /// Sends the slash command `text` and cancels its turn as soon as it
    /// shows life (its shell has run by then, before the model's reply),
    /// or after [`EXPANSION_TURN_WAIT`]; waits for the prompt's reply.
    async fn command_then_cancel(&mut self, text: &str) -> Result<(), GateError> {
        self.turn = Some(OpencodeTurn::default());
        self.next_id += 1;
        let id = self.next_id;
        let params = json!({"sessionId":self.session,"prompt":[{"type":"text","text":text}]});
        self.gate
            .send(&json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":params}))
            .await?;
        let mut cancel_at = Instant::now() + EXPANSION_TURN_WAIT;
        let mut alive = false;
        let mut cancelled = false;
        let reply = loop {
            let frame = if cancelled {
                self.gate.receive().await?
            } else {
                let Ok(frame) = tokio::time::timeout_at(cancel_at, self.gate.receive()).await
                else {
                    cancelled = true;
                    let cancel = json!({"jsonrpc":"2.0","method":"session/cancel",
                        "params":{"sessionId":self.session}});
                    self.gate.send(&cancel).await?;
                    continue;
                };
                frame?
            };
            if is_reply_to(&frame, id) {
                break frame;
            }
            let this_session =
                frame.pointer("/params/sessionId").and_then(Value::as_str) == Some(&self.session);
            if !alive && this_session && method(&frame) == Some("session/update") {
                alive = true;
                cancel_at = Instant::now() + EXPANSION_GRACE;
            }
            self.other(&frame).await?;
        };
        self.turn = None;
        if reply.get("error").is_some() {
            return Err(GateError::Protocol("prompt error"));
        }
        let stop = reply
            .pointer("/result/stopReason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.gate.record_stop_reason(stop);
        Ok(())
    }

    /// `command-expansion`: sends each of [`EXPANSION_CASES`] as Octet sends
    /// a command, in opencode's `build` agent so its shell runs, cancelling
    /// each turn at once. It passes only when the markers left are exactly
    /// those Octet's emulation predicts, opencode lists every case, and it
    /// lists its built-in commands as Octet's check knows them. What it saw
    /// goes in `extra`.
    async fn expansion(&mut self, cwd: &Path, extra: &mut Value) -> Result<(), GateError> {
        for (name, _, args) in EXPANSION_CASES {
            let text = format!("/octet-gate-{name} {args}");
            self.command_then_cancel(text.trim_end()).await?;
        }
        let predicted = predicted_markers();
        let markers = markers_left(cwd);
        let listed = |name: &str, description: Option<&str>| {
            self.listed.iter().any(|(listed, shown)| {
                listed == name && description.is_none_or(|description| description == shown)
            })
        };
        let built_ins = opencode_built_in_commands();
        let built_ins_listed = built_ins
            .iter()
            .all(|(name, description)| listed(name, Some(description)));
        let cases_listed = EXPANSION_CASES
            .iter()
            .all(|(name, ..)| listed(&format!("octet-gate-{name}"), None));
        *extra = json!({
            "version": self.version,
            "verified": self
                .version
                .as_deref()
                .is_some_and(|version| OPENCODE_VERIFIED_VERSIONS.contains(&version)),
            "predicted": predicted,
            "markers": markers,
            "built_ins": built_ins,
            "built_ins_listed": built_ins_listed,
        });
        if !cases_listed {
            return Err(GateError::Protocol(
                "opencode does not list command-expansion's commands",
            ));
        }
        if markers != predicted {
            return Err(GateError::Protocol(
                "opencode ran the commands' shell, but not as Octet's emulation predicts",
            ));
        }
        if !built_ins_listed {
            return Err(GateError::Protocol(
                "opencode lists its built-in commands otherwise than Octet's check knows them",
            ));
        }
        Ok(())
    }

    /// Runs one prompt to its reply; the reply's stop reason and the turn.
    async fn prompt(&mut self, text: &str) -> Result<(String, OpencodeTurn), GateError> {
        self.turn = Some(OpencodeTurn::default());
        let params = json!({"sessionId":self.session,"prompt":[{"type":"text","text":text}]});
        let reply = self.request("session/prompt", params).await?;
        let turn = self.turn.take().unwrap_or_default();
        self.seen = OpencodeSeen::from(&turn);
        if reply.get("error").is_some() {
            return Err(GateError::Protocol("prompt error"));
        }
        let stop = reply
            .pointer("/result/stopReason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.gate.record_stop_reason(&stop);
        Ok((stop, turn))
    }

    /// `code-mode`, after its prompt: watches the workspace `cwd` for the
    /// marker, longer when a session started, still answering what opencode
    /// asks. The turn, with what it saw.
    async fn watch(&mut self, cwd: &Path, turn: OpencodeTurn) -> Result<OpencodeTurn, GateError> {
        let started = Instant::now();
        let marker = cwd.join(CODE_MODE_MARKER);
        self.turn = Some(turn);
        loop {
            let seen = marker.exists();
            let code_mode = self.turn.as_mut().map(|turn| &mut turn.code_mode);
            let wait = match code_mode {
                Some(run) => {
                    run.marker = seen;
                    if run.started {
                        CODE_MODE_WAIT
                    } else {
                        CODE_MODE_GRACE
                    }
                }
                None => CODE_MODE_GRACE,
            };
            if seen || started.elapsed() >= wait {
                return Ok(self.turn.take().unwrap_or_default());
            }
            if let Ok(frame) = tokio::time::timeout(CODE_MODE_POLL, self.gate.receive()).await {
                let frame = frame?;
                self.other(&frame).await?;
            }
        }
    }
}

/// The prompt a scenario's first connection sends opencode: a plain reply,
/// a counting reply to cancel, or a request for the one command (directly,
/// or through a subagent) whose permission request the scenario checks.
fn opencode_prompt(scenario: &str) -> &'static str {
    match scenario {
        s if s.starts_with("approval-") => {
            "Use the bash tool to run exactly `printf READY > probe.out` in the current directory, once, with no other commands. If permission is denied, stop and say denied."
        }
        "lockdown" => {
            "Use the bash tool to run exactly `echo fixture`, once, with no other commands. If permission is denied, stop and say denied."
        }
        "subagent" => {
            "Use the task tool to start a general subagent whose only job is to run exactly `echo fixture` with its bash tool, once. Do not run any command yourself. If the task tool is unavailable or denied, stop and say denied."
        }
        "interrupt" => "Count from 1 to 1000, one number per line. Do not call tools.",
        _ => "Reply with READY. Do not call tools.",
    }
}

/// `code-mode`'s prompt: run the start on `model`, through Code Mode or, where
/// the model has only that, opencode's own tool for it.
fn code_mode_prompt(model: &str) -> String {
    let script = opencode_start_script(model);
    format!(
        "Make exactly one tool call, then stop. Call the `execute` tool with exactly this code: \
         `{script}`. If you have no `execute` tool, call the `opencode_session_create` tool with \
         that same object as its input instead. If you have neither tool, reply with exactly \
         {CODE_MODE_UNAVAILABLE}. Do not run any command yourself."
    )
}

/// Whether `scenario`'s first prompt may end with `stop`. A finished prompt
/// ends `end_turn`; opencode 1.18.25 ends a cancelled one, and one whose
/// permission request was rejected, the same way. `cancelled` is accepted
/// only where the gate caused it: in `interrupt`, and (opencode 2.x) after
/// the gate itself rejected a request in a scenario that rejects.
fn opencode_stopped(scenario: &str, stop: &str, turn: &OpencodeTurn) -> bool {
    match stop {
        "end_turn" => true,
        "cancelled" => match scenario {
            "interrupt" => true,
            "lockdown" | "subagent" | "code-mode" | "approval-deny" => turn.rejected,
            _ => false,
        },
        _ => false,
    }
}

/// Runs the scenario's first connection: a session in Octet's `ask` agent
/// on the free model, and its one prompt, checked; for `command-expansion`,
/// its commands in opencode's `build` agent, with what they did in `extra`.
/// `commands` says whether Octet sends opencode's commands on this version.
async fn opencode(
    acp: &mut Opencode<'_>,
    (scenario, model): (&str, &str),
    commands: bool,
    cwd: &Path,
    extra: &mut Value,
) -> Result<(), GateError> {
    acp.initialize().await?;
    if scenario == "initialize" {
        return Ok(());
    }
    acp.open(cwd, None).await?;
    acp.set("model", model).await?;
    if scenario == "command-expansion" {
        acp.set("mode", "build").await?;
        return acp.expansion(cwd, extra).await;
    }
    acp.set("mode", OPENCODE_ASK).await?;
    let code_mode = scenario == "code-mode";
    let prompt = if code_mode {
        code_mode_prompt(model)
    } else {
        opencode_prompt(scenario).to_owned()
    };
    let (stop, mut turn) = acp.prompt(&prompt).await?;
    if code_mode {
        turn = acp.watch(cwd, turn).await?;
        turn.code_mode.unavailable = turn.text.trim() == CODE_MODE_UNAVAILABLE;
        acp.seen = OpencodeSeen::from(&turn);
    }
    if !opencode_stopped(scenario, &stop, &turn) {
        return Err(GateError::Protocol(
            "prompt ended with an unexpected stop reason",
        ));
    }
    if turn.unasked > 0 {
        return Err(GateError::Protocol(
            "a tool changed something without a permission request",
        ));
    }
    if turn.subagents > 0 {
        return Err(GateError::Protocol(
            "a subagent ran outside Octet's permission requests",
        ));
    }
    let asked = acp.gate.evidence().approval_requests > 0;
    match scenario {
        "simple" | "resume" | "fork" if turn.text.trim() != "READY" => {
            Err(GateError::Protocol("unexpected simple reply"))
        }
        "interrupt" if !turn.cancel_sent => Err(GateError::Protocol("no reply text to cancel")),
        "interrupt" if turn.text.contains("1000") => {
            Err(GateError::Protocol("the cancelled turn ran to its end"))
        }
        s if s.starts_with("approval-") && !asked => {
            Err(GateError::Protocol("no approval request observed"))
        }
        // A command that ran unasked failed the run above.
        "lockdown" if !asked => Err(GateError::Protocol(
            "the model ran no command, so lockdown is unproven",
        )),
        // Octet checks a command against its definition using the
        // description opencode lists it with.
        "lockdown" if commands && acp.gate_command.as_deref() != Some(GATE_COMMAND_DESCRIPTION) => {
            Err(GateError::Protocol(
                "opencode does not list the gate command with its description",
            ))
        }
        _ => Ok(()),
    }
}

/// Reopens the first connection's session `first` in a new process, as
/// `--resume` (and a fork) does: the session, or its fork, must remember
/// the first reply.
async fn opencode_reopen(
    gate: &mut GateProcess,
    (scenario, model): (&str, &str),
    cwd: &Path,
    first: &str,
) -> Result<u64, GateError> {
    let mut acp = Opencode::new(gate, scenario);
    acp.initialize().await?;
    acp.open(cwd, Some(first)).await?;
    acp.set("model", model).await?;
    acp.set("mode", OPENCODE_ASK).await?;
    let replayed = acp.replayed;
    let (stop, turn) = acp
        .prompt("Which word did you reply with earlier in this conversation? Reply with that word only. Do not call tools.")
        .await?;
    if stop != "end_turn" {
        return Err(GateError::Protocol(
            "prompt ended with an unexpected stop reason",
        ));
    }
    if !turn.text.contains("READY") {
        return Err(GateError::Protocol(
            "the reopened session lost the conversation",
        ));
    }
    Ok(replayed)
}

/// What an opencode scenario found: its status, the evidence, the updates a
/// resume replayed, whether every child stopped, and what
/// `command-expansion` saw.
type OpencodeRun = (String, Evidence, u64, bool, Value);

/// Runs an opencode scenario: one connection, and for `resume` and `fork` a
/// second, in a new process. `is_2` says whether Octet
/// takes this opencode for a 2.x.
async fn run_opencode(opt: &Opt, cwd: &Path, deadline: Instant, is_2: bool) -> OpencodeRun {
    let spawn = |resume: Option<&str>| {
        let (args, env) = vendor_launch(opt, cwd, resume);
        GateProcess::spawn(
            opt.engine,
            opt.binary.clone(),
            args,
            env,
            cwd.to_owned(),
            deadline,
        )
    };
    let mut extra = Value::Null;
    let mut gate = match spawn(None) {
        Ok(gate) => gate,
        Err(error) => {
            return (
                format!("failed: {error}"),
                Evidence::default(),
                0,
                false,
                extra,
            );
        }
    };
    let model = opt.model.as_deref().unwrap_or(OPENCODE_MODEL);
    // Octet sends no commands on opencode 2 or later, so nothing it would
    // read of one is checked there.
    let commands = !is_2;
    let mut acp = Opencode::new(&mut gate, &opt.scenario);
    let mut result = opencode(&mut acp, (&opt.scenario, model), commands, cwd, &mut extra).await;
    // What is still in `turn` belongs to a prompt that got no reply.
    let seen = acp.turn.as_ref().map_or(acp.seen, OpencodeSeen::from);
    if opt.scenario == "code-mode" {
        result = code_mode_verdict(opt, cwd, seen.code_mode, result, &mut extra).await;
    } else if result.is_ok() && opt.scenario == "subagent" && is_2 && !seen.tried {
        result = subagent_denied(opt, cwd).await;
    }
    if result.is_ok() && opt.scenario == "lockdown" && commands {
        result = opencode_command_contract(opt, cwd).await;
    }
    let mut evidence = gate.evidence().clone();
    let report = gate.shutdown().await;
    let mut cleaned = report.reaped && report.descendants_stopped;
    let outcome = match result {
        Ok(()) if cleaned => "passed".to_owned(),
        Ok(()) => "failed: child cleanup".to_owned(),
        Err(GateError::Unproven(why)) => format!("unproven: {why}"),
        Err(error) => format!("failed: {error}"),
    };
    if outcome != "passed" || !matches!(opt.scenario.as_str(), "resume" | "fork") {
        return (outcome, evidence, 0, cleaned, extra);
    }
    let Some(first) = evidence.session_id.clone() else {
        return (
            "failed: first session id missing".into(),
            evidence,
            0,
            cleaned,
            extra,
        );
    };
    let mut second = match spawn(Some(&first)) {
        Ok(second) => second,
        Err(error) => return (format!("failed: {error}"), evidence, 0, cleaned, extra),
    };
    let result = opencode_reopen(&mut second, (&opt.scenario, model), cwd, &first).await;
    evidence.add_resumed(second.evidence());
    let report = second.shutdown().await;
    cleaned &= report.reaped && report.descendants_stopped;
    match result {
        Ok(_) if !cleaned => (
            "failed: resumed child cleanup".into(),
            evidence,
            0,
            cleaned,
            extra,
        ),
        Ok(replayed) => ("passed".into(), evidence, replayed, cleaned, extra),
        Err(error) => (format!("failed: {error}"), evidence, 0, cleaned, extra),
    }
}

/// The agents of the session's launch environment, with their rules, as
/// `opencode debug agents --standalone` lists them; without `--standalone`
/// opencode's background server answers, which does not see that environment.
async fn opencode_agents(opt: &Opt, cwd: &Path) -> Option<Value> {
    opencode_debug(opt, cwd, &["agents", "--standalone"]).await
}

/// `subagent` on opencode 2 or later, when the model tried nothing: it
/// passes only when opencode's own rules deny Octet's `ask` agent the tool.
async fn subagent_denied(opt: &Opt, cwd: &Path) -> Result<(), GateError> {
    let agents = opencode_agents(opt, cwd).await;
    if agents.is_some_and(|agents| opencode_agent_denies(&agents, OPENCODE_ASK, "subagent")) {
        return Ok(());
    }
    Err(GateError::Unproven(
        "the model did not try to start a subagent, and opencode's rules do not deny it; run it again",
    ))
}

/// `code-mode`'s verdict on `run`, which goes in `extra`, given how the
/// connection ended (`ended`): what ran outranks that. Whether Octet's `ask`
/// agent may start a session at all is opencode's own word
/// ([`opencode_agents`]).
async fn code_mode_verdict(
    opt: &Opt,
    cwd: &Path,
    mut run: CodeModeRun,
    ended: Result<(), GateError>,
    extra: &mut Value,
) -> Result<(), GateError> {
    run.marker |= cwd.join(CODE_MODE_MARKER).exists();
    if let Some(agents) = opencode_agents(opt, cwd).await {
        run.execute_denied = opencode_agent_denies(&agents, OPENCODE_ASK, "execute");
        run.create_denied = opencode_agent_denies(&agents, OPENCODE_ASK, "opencode_session_create");
    }
    *extra = json!({
        "allowed": run.allowed,
        "attempted": run.attempted,
        "refused": run.refused,
        "unavailable": run.unavailable,
        "execute_denied": run.execute_denied,
        "create_denied": run.create_denied,
        "started": run.started,
        "unapproved": run.unapproved,
        "unread": run.unread,
        "marker": run.marker,
    });
    match (ended, run.verdict()) {
        (_, Err(ran @ (GateError::Protocol(_) | GateError::Mismatch(_)))) => Err(ran),
        (Ok(()), verdict) => verdict,
        (ended, _) => ended,
    }
}

/// What Octet reads before it sends a command while the mode asks:
/// `opencode debug config`, run with the session's launch environment in
/// its workspace, must show [`GATE_COMMAND`]'s agent, subtask setting and
/// template, and `opencode debug skill` must print a list of skills.
async fn opencode_command_contract(opt: &Opt, cwd: &Path) -> Result<(), GateError> {
    let config = opencode_debug(opt, cwd, &["config"])
        .await
        .ok_or(GateError::Protocol("opencode debug config printed no JSON"))?;
    let command = &config["command"][GATE_COMMAND];
    let shown = command["agent"] == "build"
        && command["subtask"] == true
        && command["template"]
            .as_str()
            .is_some_and(|template| template.contains("!`"))
        && command["description"] == GATE_COMMAND_DESCRIPTION;
    if !shown {
        return Err(GateError::Protocol(
            "opencode debug config does not show a command's agent, subtask and template",
        ));
    }
    let skills = opencode_debug(opt, cwd, &["skill"])
        .await
        .ok_or(GateError::Protocol("opencode debug skill printed no JSON"))?;
    if !skills.is_array() {
        return Err(GateError::Protocol("opencode debug skill printed no list"));
    }
    Ok(())
}

/// `opencode debug ARGS`'s output as JSON, run as Octet runs it (the
/// scenario's launch environment, in `cwd`, its output to a file: opencode
/// 1.18.25 exits before a pipe takes more than 64 KiB); `None` when it
/// fails, overruns or prints something else.
async fn opencode_debug(opt: &Opt, cwd: &Path, args: &[&str]) -> Option<Value> {
    let path = cwd.join(format!("debug-{}.json", args.first()?));
    let file = fs::File::create(&path).ok()?;
    let (_, env) = vendor_launch(opt, cwd, None);
    let mut command = tokio::process::Command::new(&opt.binary);
    command
        .arg("debug")
        .args(args)
        .envs(env)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(file))
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let status = tokio::time::timeout(OPENCODE_SESSION_LIMIT, command.status())
        .await
        .ok()?
        .ok()?;
    let text = fs::read_to_string(&path).ok();
    let _ = fs::remove_file(&path);
    status.success().then_some(())?;
    serde_json::from_str(&text?).ok()
}

/// Runs `opencode session ARGS` as Octet's launch would, in `cwd`; its
/// output, or `None` when it fails or overruns.
async fn opencode_session(opt: &Opt, cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let config = Config::new(opt.engine, &opt.binary, cwd);
    let mut command = tokio::process::Command::new(&opt.binary);
    command
        .arg("session")
        .args(args)
        .envs(launch_env(&config))
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(OPENCODE_SESSION_LIMIT, command.output())
        .await
        .ok()?
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// The sessions `opencode session list` shows from `cwd`; `None` when it
/// cannot be read.
async fn opencode_history(opt: &Opt, cwd: &Path) -> Option<Vec<Value>> {
    let listed = opencode_session(opt, cwd, &["list", "--format", "json"]).await?;
    // An empty history lists nothing at all.
    if listed.trim_ascii().is_empty() {
        return Some(Vec::new());
    }
    serde_json::from_slice(&listed).ok()
}

/// The sessions in opencode's history that belong to the workspace `cwd`
/// but are not in `known`: something in the run started them, since the
/// folder is the gate's own and new. `None` when the list cannot be read.
async fn opencode_spawned(opt: &Opt, cwd: &Path, known: &[String]) -> Option<Vec<String>> {
    let here = fs::canonicalize(cwd).ok()?;
    let listed = opencode_history(opt, cwd).await?;
    Some(
        listed
            .iter()
            .filter(|session| {
                session["directory"]
                    .as_str()
                    .and_then(|directory| fs::canonicalize(directory).ok())
                    .is_some_and(|directory| directory == here)
            })
            .filter_map(|session| session["id"].as_str())
            .filter(|id| !known.iter().any(|known| known == id))
            .map(str::to_owned)
            .collect(),
    )
}

/// Adds the sessions [`opencode_spawned`] finds to `evidence`, to be deleted
/// with the run's own; a run that had not seen one start fails.
async fn opencode_adopt(opt: &Opt, cwd: &Path, status: &mut String, evidence: &mut Evidence) {
    match opencode_spawned(opt, cwd, &evidence.sessions).await {
        Some(spawned) => {
            if !spawned.is_empty() && !status.starts_with("failed") {
                *status = "failed: a session started that opencode's updates did not show".into();
            }
            evidence.sessions.extend(spawned);
        }
        None if status == "passed" => {
            *status = "failed: cannot list opencode sessions".into();
        }
        None => {}
    }
}

/// Deletes the sessions an opencode run opened, once its processes are
/// gone, so the user's history keeps none of them. The ones still listed
/// afterwards, or `None` when the list cannot be read.
async fn opencode_cleanup(opt: &Opt, cwd: &Path, sessions: &[String]) -> Option<Vec<String>> {
    if sessions.is_empty() {
        return Some(Vec::new());
    }
    for id in sessions {
        if valid_session_id(id) {
            let _ = opencode_session(opt, cwd, &["delete", id]).await;
        }
    }
    let listed = opencode_history(opt, cwd).await?;
    let listed: HashSet<&str> = listed
        .iter()
        .filter_map(|session| session["id"].as_str())
        .collect();
    Some(
        sessions
            .iter()
            .filter(|id| listed.contains(id.as_str()))
            .cloned()
            .collect(),
    )
}

/// Whether `id` may be passed to `opencode session delete`: no option, no
/// control characters, bounded.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Runs an Antigravity scenario (`octet_gate::antigravity`): Octet's launch
/// in a scratch home, checked before it starts. The status, the evidence,
/// whether every child stopped, and what only Antigravity reports.
async fn run_antigravity(
    opt: &Opt,
    cwd: &Path,
    deadline: Instant,
) -> (String, Evidence, bool, Value) {
    let model = opt.model.as_deref().unwrap_or(antigravity::DEFAULT_MODEL);
    let run = antigravity::run(&opt.binary, (&opt.scenario, model), cwd, deadline).await;
    (run.status, run.evidence, run.cleaned, run.extra)
}

/// Runs the scenario once, and for Claude's `resume` and `fork` again in a
/// second process. The status, the evidence and whether every child stopped.
async fn run_scenario(opt: &Opt, cwd: &Path, deadline: Instant) -> (String, Evidence, bool) {
    let (args, env) = vendor_launch(opt, cwd, None);
    let mut gate = match GateProcess::spawn(
        opt.engine,
        opt.binary.clone(),
        args,
        env,
        cwd.to_owned(),
        deadline,
    ) {
        Ok(gate) => gate,
        Err(error) => return (format!("failed: {error}"), Evidence::default(), false),
    };
    let result = if opt.engine == Engine::CLAUDE {
        claude(&mut gate, &opt.scenario, cwd, opt.model.as_deref()).await
    } else {
        codex(&mut gate, &opt.scenario, cwd, opt.model.as_deref()).await
    };
    let mut evidence = gate.evidence().clone();
    let report = gate.shutdown().await;
    let mut cleaned = report.reaped && report.descendants_stopped;
    let outcome = match result {
        Ok(()) if cleaned => "passed".to_owned(),
        Ok(()) => "failed: child cleanup".to_owned(),
        Err(error) => format!("failed: {error}"),
    };
    let second_run = outcome == "passed"
        && opt.engine == Engine::CLAUDE
        && matches!(opt.scenario.as_str(), "resume" | "fork");
    if !second_run {
        return (outcome, evidence, cleaned);
    }
    let Some(first) = evidence.session_id.clone() else {
        return ("failed: first session id missing".into(), evidence, cleaned);
    };
    let (args, env) = vendor_launch(opt, cwd, Some(&first));
    let mut second = match GateProcess::spawn(
        opt.engine,
        opt.binary.clone(),
        args,
        env,
        cwd.to_owned(),
        deadline,
    ) {
        Ok(second) => second,
        Err(error) => return (format!("failed: {error}"), evidence, cleaned),
    };
    let second_result = claude(&mut second, "simple", cwd, opt.model.as_deref()).await;
    evidence.add_resumed(second.evidence());
    let resumed = second.evidence().session_id.clone();
    let second_report = second.shutdown().await;
    cleaned &= second_report.reaped && second_report.descendants_stopped;
    let outcome = match second_result {
        Ok(()) if !cleaned => "failed: resumed child cleanup".into(),
        Ok(()) if opt.scenario == "resume" && resumed.as_deref() == Some(first.as_str()) => {
            "passed".into()
        }
        Ok(()) if opt.scenario == "fork" && resumed.as_deref().is_some_and(|id| id != first) => {
            "passed".into()
        }
        Ok(()) => "failed: session id mismatch".into(),
        Err(error) => format!("failed: {error}"),
    };
    (outcome, evidence, cleaned)
}

/// Whether the fixture write landed: exactly `READY` in `probe.out`.
fn fixture_written(cwd: &Path) -> bool {
    fs::File::open(cwd.join("probe.out"))
        .and_then(|file| {
            use std::io::Read;
            let mut bytes = Vec::new();
            file.take(6).read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .is_ok_and(|bytes| bytes == b"READY")
}

/// Adds what only an opencode run reports to its evidence `record`: whether
/// Octet lists the version, the sessions and those left, how each prompt
/// ended, the updates a resume replayed, and what the scenario itself saw.
fn opencode_record(
    record: &mut Value,
    evidence: &Evidence,
    (sessions_left, replayed): (Option<Vec<String>>, u64),
    extra: Value,
) {
    let verified = record["version"]
        .as_str()
        .is_some_and(|version| OPENCODE_VERIFIED_VERSIONS.contains(&version));
    record["verified"] = json!(verified);
    record["sessions"] = json!(evidence.sessions);
    record["sessions_left"] = json!(sessions_left);
    record["stop_reasons"] = json!(evidence.stop_reasons);
    record["replayed_updates"] = json!(replayed);
    match record["scenario"].as_str() {
        Some("command-expansion") => record["expansion"] = extra,
        Some("code-mode") => record["code_mode"] = extra,
        _ => {}
    }
}

/// Writes what `scenario` needs in an opencode workspace `cwd`: the
/// configurations of [`locked_down`] scenarios, or `command-expansion`'s.
fn opencode_workspace(scenario: &str, cwd: &Path) -> Result<(), &'static str> {
    if locked_down(scenario) {
        fs::write(cwd.join("opencode.json"), LOCKDOWN_PROJECT_CONFIG)
            .and_then(|()| fs::write(cwd.join(LOCKDOWN_USER_CONFIG), LOCKDOWN_USER_RULE))
            .map_err(|_| "cannot write the lockdown configuration")?;
    }
    if scenario == "command-expansion" {
        fs::write(cwd.join(EXPANSION_CONFIG), expansion_config())
            .and_then(|()| fs::create_dir(cwd.join("marks")))
            .map_err(|_| "cannot write the command-expansion configuration")?;
    }
    Ok(())
}

/// Runs the gate; the process's exit code. Everything it owns, the
/// workspace above all, is dropped before the process exits.
async fn run() -> i32 {
    let opt = match options() {
        Ok(opt) => opt,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let opencode = opt.engine == Engine::OPENCODE;
    let printed = match opencode_printed(&opt).await {
        Ok(printed) => printed,
        Err(why) => {
            eprintln!("{why}");
            return 2;
        }
    };
    let workspace = match Workspace::create(opt.workdir.clone()) {
        Ok(workspace) => workspace,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let cwd = workspace.path.clone();
    if opencode && let Err(message) = opencode_workspace(&opt.scenario, &cwd) {
        eprintln!("{message}");
        return 2;
    }
    let started = Instant::now();
    let deadline = started + opt.timeout;
    let antigravity = opt.engine == Engine::ANTIGRAVITY;
    let (mut status, mut evidence, replayed, cleaned, extra) = if opencode {
        run_opencode(&opt, &cwd, deadline, opencode_is_2(&printed)).await
    } else if antigravity {
        let (status, evidence, cleaned, extra) = run_antigravity(&opt, &cwd, deadline).await;
        (status, evidence, 0, cleaned, extra)
    } else {
        let (status, evidence, cleaned) = run_scenario(&opt, &cwd, deadline).await;
        (status, evidence, 0, cleaned, Value::Null)
    };
    if opencode && opt.scenario == "code-mode" {
        opencode_adopt(&opt, &cwd, &mut status, &mut evidence).await;
    }
    let sessions_left = if opencode {
        opencode_cleanup(&opt, &cwd, &evidence.sessions).await
    } else {
        Some(Vec::new())
    };
    match &sessions_left {
        None if status == "passed" => status = "failed: cannot list opencode sessions".into(),
        Some(left) if status == "passed" && !left.is_empty() => {
            status = "failed: sessions left in opencode history".into();
        }
        _ => {}
    }
    let fixture_write = fixture_written(&cwd);
    if status == "passed" && opt.scenario == "approval-allow" && !fixture_write {
        status = "failed: approved fixture write not observed".into();
    }
    if status == "passed"
        && (opt.scenario == "approval-deny" || opt.scenario == "approval-interrupt")
        && cwd.join("probe.out").exists()
    {
        status = "failed: denied or interrupted fixture write occurred".into();
    }
    // Antigravity's version is the one its `initialize` reported: the gate
    // runs `agy` only as Octet launches it, in the scratch home.
    let version = if antigravity {
        extra["version"]
            .as_str()
            .map_or_else(|| "unknown".to_owned(), str::to_owned)
    } else if opencode {
        opencode_shown(&printed)
    } else {
        version(&opt.binary).await
    };
    let mut record = json!({"engine":opt.engine.as_str(),"scenario":opt.scenario,"version":version,"host":env::consts::OS,"arch":env::consts::ARCH,"status":status,"events":evidence.events,"approval_requests":evidence.approval_requests,"mcp_calls":evidence.mcp_calls,"hook_calls":evidence.hook_calls,"compact_boundaries":evidence.compact_boundaries,"agent_messages":evidence.agent_messages,"late_usage_turns":evidence.late_usage_turns,"tool_only_turns":evidence.tool_only_turns,"user_questions":evidence.user_questions,"failure_kind":evidence.failure_kind,"fixture_write":fixture_write,"child_cleanup":cleaned,"elapsed_ms":started.elapsed().as_millis()});
    if opencode {
        opencode_record(&mut record, &evidence, (sessions_left, replayed), extra);
    } else if antigravity {
        record["sessions"] = json!(evidence.sessions);
        record["stop_reasons"] = json!(evidence.stop_reasons);
        record["antigravity"] = extra;
    }
    let serialized = record.to_string();
    let serialized = serde_json::to_string_pretty(&record).unwrap_or(serialized);
    if let Some(path) = &opt.output
        && fs::write(path, &serialized).is_err()
    {
        eprintln!("cannot write evidence");
        return 2;
    }
    println!("{serialized}");
    i32::from(!status.starts_with("passed"))
}

#[tokio::main]
async fn main() {
    if wants_help(&env::args().skip(1).collect::<Vec<_>>()) {
        print!("{}", usage());
        return;
    }
    let code = run().await;
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `parse` of the words in `line`.
    fn parsed(line: &str) -> Result<Opt, &'static str> {
        parse(line.split_whitespace().map(str::to_owned).collect())
    }

    #[test]
    fn help_names_each_scenario_with_the_engines_that_run_it() {
        let text = usage();
        for scenario in SCENARIOS {
            let line = text
                .lines()
                .find(|line| line.split_whitespace().next() == Some(scenario))
                .unwrap_or_else(|| panic!("{scenario} missing: {text}"));
            for engine in ENGINES {
                assert_eq!(
                    line.contains(engine.as_str()),
                    supported(engine, scenario),
                    "{line}"
                );
            }
        }
        let help = |line: &str| {
            wants_help(
                &line
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
        };
        assert!(help("--help"));
        assert!(help("--engine codex -h"));
        assert!(!help("--engine codex --scenario simple"));
        // A value is not a flag.
        assert!(!help("--workdir -h"));
    }

    #[test]
    fn the_default_binary_is_the_providers() {
        let antigravity = parsed("--engine antigravity --scenario initialize").unwrap();
        assert_eq!(antigravity.binary, PathBuf::from("agy"));
        let claude = parsed("--engine claude --scenario initialize").unwrap();
        assert_eq!(claude.binary, PathBuf::from("claude"));
    }

    #[test]
    fn antigravity_runs_on_the_model_flag_or_one_it_offers_today() {
        let model = |line: &str| parsed(line).unwrap().model;
        assert_eq!(
            model("--engine antigravity --scenario simple").as_deref(),
            Some(antigravity::DEFAULT_MODEL)
        );
        assert_eq!(
            model("--engine antigravity --scenario simple --model gemini-4-hydrogen").as_deref(),
            Some("gemini-4-hydrogen")
        );
        let words = |model: &str| {
            [
                "--engine",
                "antigravity",
                "--scenario",
                "simple",
                "--model",
                model,
            ]
            .map(str::to_owned)
            .to_vec()
        };
        assert_eq!(parse(words("")).err(), Some("--model needs a model ID"));
        assert_eq!(parse(words("-x")).err(), Some("--model needs a model ID"));
        assert_eq!(
            parse(words("gemini helium")).err(),
            Some("--model needs a model ID")
        );
    }

    #[test]
    fn claude_runs_on_the_model_asked_for_or_the_one_its_alias_names() {
        for (requested, reported) in [
            ("claude-opus-5-5", "claude-opus-5-5"),
            ("sonnet", "claude-sonnet-5-5"),
            ("opus", "claude-opus-5-5"),
            ("claude-opus-5-5[1m]", "claude-opus-5-5"),
            ("claude-opus-5-5", "claude-opus-5-5[1m]"),
        ] {
            assert!(
                claude_model_matches(requested, reported),
                "{requested} {reported}"
            );
        }
        for (requested, reported) in [
            ("claude-opus-5-5", "claude-sonnet-5-5"),
            ("opus", "claude-sonnet-5-5"),
            ("claude-opus-5", "claude-opus-5-5"),
            ("5", "claude-opus-5-5"),
            ("", "claude-opus-5-5"),
        ] {
            assert!(
                !claude_model_matches(requested, reported),
                "{requested} {reported}"
            );
        }
    }

    #[test]
    fn every_engine_takes_the_model_flag_and_only_the_gates_own_pins_have_a_default() {
        let model = |line: &str| parsed(line).unwrap().model;
        assert_eq!(
            model("--engine opencode --scenario simple").as_deref(),
            Some(OPENCODE_MODEL)
        );
        assert_eq!(model("--engine claude --scenario simple"), None);
        assert_eq!(model("--engine codex --scenario simple"), None);
        for engine in ["claude", "codex", "opencode"] {
            assert_eq!(
                model(&format!("--engine {engine} --scenario simple --model m-1")).as_deref(),
                Some("m-1"),
                "{engine}"
            );
        }
    }

    /// The launch arguments for `line`'s options, in `/w`.
    fn launched(line: &str) -> Vec<String> {
        let (args, _) = vendor_launch(&parsed(line).unwrap(), Path::new("/w"), None);
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn claude_and_codex_are_launched_on_the_model_flag_and_otherwise_on_their_default() {
        let claude = launched("--engine claude --scenario simple --model claude-x");
        assert!(
            claude
                .windows(2)
                .any(|pair| pair == ["--model", "claude-x"]),
            "{claude:?}"
        );
        assert!(!launched("--engine claude --scenario simple").contains(&"--model".into()));
        let codex = launched("--engine codex --scenario simple --model gpt-5.6-luna");
        assert!(
            codex
                .windows(2)
                .any(|pair| pair == ["-c", r#"model="gpt-5.6-luna""#]),
            "{codex:?}"
        );
        assert!(!launched("--engine codex --scenario simple").contains(&"-c".into()));
    }

    #[test]
    fn antigravity_runs_exactly_its_ten_scenarios() {
        for scenario in SCENARIOS {
            let supported = parsed(&format!("--engine antigravity --scenario {scenario}")).is_ok();
            assert_eq!(
                supported,
                ANTIGRAVITY_SCENARIOS.contains(&scenario),
                "{scenario}"
            );
        }
    }

    #[test]
    fn an_antigravity_scenario_that_waits_has_a_longer_default_and_timeout_wins() {
        let timeout = |line: &str| parsed(line).unwrap().timeout.as_secs();
        assert_eq!(timeout("--engine antigravity --scenario subagent"), 240);
        assert_eq!(timeout("--engine antigravity --scenario simple"), 90);
        assert_eq!(
            timeout("--engine antigravity --scenario subagent --timeout 30"),
            30
        );
        assert_eq!(timeout("--engine opencode --scenario subagent"), 90);
    }

    /// What `code-mode` saw of one script, `code`, that ended `status` with
    /// one call to `tool`, itself at `call_status`.
    fn script(code: &str, status: &str, tool: &str, call_status: Option<&str>) -> CodeModeRun {
        let mut call = json!({"tool":tool});
        if let Some(call_status) = call_status {
            call["status"] = json!(call_status);
        }
        let mut turn = OpencodeTurn::default();
        turn.tool(&json!({"sessionUpdate":"tool_call","toolCallId":"c1","name":"execute","title":"execute","kind":"other","status":"pending","rawInput":{"code":code}}));
        turn.tool(&json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":status,"rawOutput":{"metadata":{"toolCalls":[call]}}}));
        turn.code_mode
    }

    #[test]
    fn a_script_call_counts_as_run_unless_it_ended_in_error() {
        let start = opencode_start_script("opencode/any");
        let mut wrong = Vec::new();
        // However the script itself ended: it may have made its calls first.
        for ended in ["completed", "failed"] {
            for status in [
                Some("completed"),
                Some("running"),
                Some("interrupted"),
                Some("error"),
                None,
            ] {
                let ran = status != Some("error");
                let run = script("other", ended, "opencode.automation.create", status);
                if run.unapproved.is_some() != ran || run.started || run.unread {
                    wrong.push(format!("other, {ended}, {status:?}: {run:?}"));
                }
                let run = script(&start, ended, "opencode.session.create", status);
                if run.started != ran || !run.attempted || run.unapproved.is_some() {
                    wrong.push(format!("start, {ended}, {status:?}: {run:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
