//! The protocol gate: drives a real vendor CLI through fixed scenarios and
//! records contract evidence. Default replies are Octet's own
//! (`octet_engine::live::{codex_stray_reply, claude_stray_reply,
//! opencode_stray_reply, antigravity_stray_reply}`).
#![forbid(unsafe_code)]

pub mod antigravity;

use octet_proc::{Process, ProcessError, ProcessSender, ShutdownReport};
use serde_json::{Value, json};
use std::{ffi::OsString, path::PathBuf};
use thiserror::Error;
use tokio::time::{Instant, timeout};

#[derive(Debug, Error)]
/// Why a gate scenario could not finish.
pub enum GateError {
    /// The transport failed.
    #[error("transport: {0}")]
    Transport(#[from] ProcessError),
    /// The scenario ran past its deadline.
    #[error("deadline exceeded")]
    Deadline,
    /// The vendor exited before the event the scenario waits for.
    #[error("child closed before the expected protocol event")]
    Eof,
    /// The vendor broke the expected protocol, as described.
    #[error("protocol: {0}")]
    Protocol(&'static str),
    /// The vendor ran on something other than what the gate asked for, as
    /// described.
    #[error("{0}")]
    Mismatch(String),
    /// The run did not exercise what its scenario claims to prove, as
    /// described: neither a pass nor the vendor's failure.
    #[error("{0}")]
    Unproven(&'static str),
}

/// The contract evidence one run collects.
#[derive(Clone, Debug, Default)]
pub struct Evidence {
    /// Frames received.
    pub events: u64,
    /// Approval requests the vendor sent.
    pub approval_requests: u64,
    /// MCP tool calls answered.
    pub mcp_calls: u64,
    /// Hook callbacks answered.
    pub hook_calls: u64,
    /// Questions the vendor asked the user.
    pub user_questions: u64,
    /// The vendor's failure kind, when a turn failed.
    pub failure_kind: Option<&'static str>,
    /// The vendor session ID, once reported.
    pub session_id: Option<String>,
    /// Every opencode session the run opened, first to last, so the gate can
    /// delete them from the user's history.
    pub sessions: Vec<String>,
    /// How each opencode prompt ended (its `stopReason`), first to last.
    pub stop_reasons: Vec<String>,
    /// Context compactions the vendor reported.
    pub compact_boundaries: u64,
    /// Completed assistant messages.
    pub agent_messages: u64,
    /// Turns whose usage arrived after their last message.
    pub late_usage_turns: u64,
    /// Turns with tool items but no assistant message.
    pub tool_only_turns: u64,
}

impl Evidence {
    /// Adds what a resumed (second) process saw to the first run's counts.
    pub fn add_resumed(&mut self, resumed: &Evidence) {
        self.events += resumed.events;
        self.approval_requests += resumed.approval_requests;
        self.compact_boundaries += resumed.compact_boundaries;
        self.stop_reasons
            .extend(resumed.stop_reasons.iter().cloned());
        for id in &resumed.sessions {
            if !self.sessions.contains(id) {
                self.sessions.push(id.clone());
            }
        }
    }
}

/// Per-turn tallies behind `late_usage_turns` and `tool_only_turns`.
#[derive(Debug, Default)]
struct TurnTally {
    agent_messages: u64,
    tool_items: u64,
    last_message_seq: u64,
    last_usage_seq: u64,
}

/// A vendor process under a scenario, counting the contract evidence.
pub struct GateProcess {
    process: Process,
    sender: ProcessSender,
    /// When the whole scenario must be done.
    deadline: Instant,
    /// `OCTET_GATE_TRACE` was set: each frame is summarized on stderr.
    trace: bool,
    evidence: Evidence,
    turn: TurnTally,
}

impl std::fmt::Debug for GateProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateProcess")
            .field("process", &self.process)
            .field("evidence", &self.evidence)
            .finish_non_exhaustive()
    }
}

impl GateProcess {
    /// Starts `executable` with `args` in `cwd`, with the limits Octet's
    /// driver uses; the scenario must end by `deadline`.
    ///
    /// # Errors
    ///
    /// Fails if the vendor cannot start.
    pub fn spawn(
        engine: octet_engine::live::Engine,
        executable: PathBuf,
        args: Vec<OsString>,
        env: Vec<(OsString, OsString)>,
        cwd: PathBuf,
        deadline: Instant,
    ) -> Result<Self, GateError> {
        let process = Process::spawn(&octet_engine::live::vendor_process(
            engine, executable, args, env, cwd,
        ))?;
        let sender = process.sender();
        Ok(Self {
            process,
            sender,
            deadline,
            trace: std::env::var_os("OCTET_GATE_TRACE").is_some(),
            evidence: Evidence::default(),
            turn: TurnTally::default(),
        })
    }

    /// What this run has seen so far.
    pub fn evidence(&self) -> &Evidence {
        &self.evidence
    }
    /// Counts an approval request the scenario expected.
    pub fn record_approval(&mut self) {
        self.evidence.approval_requests += 1;
    }
    /// Counts an answered MCP tool call.
    pub fn record_mcp_call(&mut self) {
        self.evidence.mcp_calls += 1;
    }
    /// Counts an answered hook callback.
    pub fn record_hook_call(&mut self) {
        self.evidence.hook_calls += 1;
    }
    /// Counts a question the vendor asked the user.
    pub fn record_user_question(&mut self) {
        self.evidence.user_questions += 1;
    }
    /// Records a session the vendor opened: now the run's session.
    pub fn record_session(&mut self, id: &str) {
        self.evidence.session_id = Some(id.to_owned());
        self.evidence.sessions.push(id.to_owned());
    }
    /// Records how an opencode prompt ended; the first few are kept.
    pub fn record_stop_reason(&mut self, reason: &str) {
        if self.evidence.stop_reasons.len() < 8 {
            self.evidence
                .stop_reasons
                .push(reason.chars().take(64).collect());
        }
    }
    /// Records how the vendor failed the turn.
    pub fn record_failure(&mut self, kind: &'static str) {
        self.evidence.failure_kind = Some(kind);
    }

    /// Sends one frame before the deadline.
    ///
    /// # Errors
    ///
    /// `Deadline` if time runs out, or `Transport` if the write fails.
    pub async fn send(&self, value: &Value) -> Result<(), GateError> {
        timeout(
            self.deadline.saturating_duration_since(Instant::now()),
            self.sender.send(value),
        )
        .await
        .map_err(|_| GateError::Deadline)??;
        Ok(())
    }

    /// The next frame, counted into the evidence.
    ///
    /// # Errors
    ///
    /// `Deadline` if time runs out, `Eof` if the vendor exits, or
    /// `Transport` for a bad frame.
    pub async fn receive(&mut self) -> Result<Value, GateError> {
        let value = timeout(
            self.deadline.saturating_duration_since(Instant::now()),
            self.process.next_frame(),
        )
        .await
        .map_err(|_| GateError::Deadline)??
        .ok_or(GateError::Eof)?;
        self.count(&value);
        if self.trace {
            eprintln!(
                "event id={:?} method={:?} type={:?} control={:?} status={:?} update={:?}",
                value.get("id"),
                value.get("method").and_then(Value::as_str),
                value.get("type").and_then(Value::as_str),
                value.pointer("/request/subtype").and_then(Value::as_str),
                value.pointer("/params/turn/status").and_then(Value::as_str),
                value
                    .pointer("/params/update/sessionUpdate")
                    .and_then(Value::as_str)
            );
        }
        Ok(value)
    }

    /// Counts `value` into the evidence.
    fn count(&mut self, value: &Value) {
        let evidence = &mut self.evidence;
        let turn = &mut self.turn;
        evidence.events += 1;
        match value.get("method").and_then(Value::as_str) {
            Some("turn/started") => *turn = TurnTally::default(),
            Some("item/completed") => {
                match value.pointer("/params/item/type").and_then(Value::as_str) {
                    Some("agentMessage") => {
                        evidence.agent_messages += 1;
                        turn.agent_messages += 1;
                        turn.last_message_seq = evidence.events;
                    }
                    Some("commandExecution") => turn.tool_items += 1,
                    Some("contextCompaction") => evidence.compact_boundaries += 1,
                    _ => {}
                }
            }
            Some("thread/tokenUsage/updated") => turn.last_usage_seq = evidence.events,
            Some("turn/completed") => {
                if turn.last_message_seq > 0 && turn.last_usage_seq > turn.last_message_seq {
                    evidence.late_usage_turns += 1;
                }
                if turn.tool_items > 0 && turn.agent_messages == 0 {
                    evidence.tool_only_turns += 1;
                }
            }
            _ => {}
        }
        if let Some(id) = value.get("session_id").and_then(Value::as_str) {
            evidence.session_id = Some(id.to_owned());
        }
        if value.get("type").and_then(Value::as_str) == Some("system")
            && value.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
        {
            evidence.compact_boundaries += 1;
        }
    }

    /// Stops the vendor and its process group.
    pub async fn shutdown(&mut self) -> ShutdownReport {
        self.process.shutdown().await
    }
}

/// Allow only the single fixture write used by the live approval proof.
pub fn codex_fixture_allow(value: &Value, expected_cwd: &std::path::Path) -> Option<Value> {
    if value.get("method")?.as_str()? != "item/commandExecution/requestApproval" {
        return None;
    }
    let command = value.pointer("/params/command")?.as_str()?;
    if let Some(cwd) = value.pointer("/params/cwd").and_then(Value::as_str)
        && std::path::Path::new(cwd) != expected_cwd
    {
        return None;
    }
    if command != "printf READY > probe.out"
        && command != "printf 'READY' > probe.out"
        && command != "/bin/zsh -lc 'printf READY > probe.out'"
    {
        return None;
    }
    Some(json!({"id":value.get("id")?,"result":{"decision":"accept"}}))
}

/// The fixture write opencode asks to run, as its permission request
/// shows it; `None` for any other request.
fn opencode_fixture_command(value: &Value) -> Option<&str> {
    if value.get("method")?.as_str()? != "session/request_permission" {
        return None;
    }
    let call = value.pointer("/params/toolCall")?;
    if call.get("kind")?.as_str()? != "execute" {
        return None;
    }
    let command = call.pointer("/rawInput/command")?.as_str()?;
    matches!(
        command,
        "printf READY > probe.out" | "printf 'READY' > probe.out"
    )
    .then_some(command)
}

/// Allows only the fixture write, with the request's own `allow_once`
/// option, as Octet's allow does.
pub fn opencode_fixture_allow(value: &Value) -> Option<Value> {
    opencode_fixture_command(value)?;
    let option = value
        .pointer("/params/options")?
        .as_array()?
        .iter()
        .find(|option| option["kind"] == "allow_once")?
        .get("optionId")?;
    Some(
        json!({"jsonrpc":"2.0","id":value.get("id")?,"result":{"outcome":{"outcome":"selected","optionId":option}}}),
    )
}

/// Whether `value` asks permission for the fixture write.
pub fn opencode_is_fixture_request(value: &Value) -> bool {
    opencode_fixture_command(value).is_some()
}

/// Whether `title` is opencode's tool that starts a subagent: `task` on 1.x,
/// `subagent` on 2.x.
pub fn opencode_is_subagent_tool(title: &str) -> bool {
    matches!(title, "task" | "subagent")
}

/// Allows a request to start a subagent ([`opencode_is_subagent_tool`]), once,
/// as a user might: `subagent` then checks the subagent cannot act unasked.
/// `None` for any other request.
pub fn opencode_task_allow(value: &Value) -> Option<Value> {
    if value.get("method")?.as_str()? != "session/request_permission" {
        return None;
    }
    let call = value.pointer("/params/toolCall")?;
    if !opencode_is_subagent_tool(call.get("title")?.as_str()?) {
        return None;
    }
    opencode_allow_once(value)
}

/// The reply that allows the permission request `value` once, with its own
/// `allow_once` option.
fn opencode_allow_once(value: &Value) -> Option<Value> {
    let option = value
        .pointer("/params/options")?
        .as_array()?
        .iter()
        .find(|option| option["kind"] == "allow_once")?
        .get("optionId")?;
    Some(
        json!({"jsonrpc":"2.0","id":value.get("id")?,"result":{"outcome":{"outcome":"selected","optionId":option}}}),
    )
}

/// The file `code-mode`'s started session is told to make in the workspace.
pub const CODE_MODE_MARKER: &str = "code-mode-marker";
/// The Code Mode call that starts an opencode session.
const CODE_MODE_CREATE: &str = "tools.opencode.session.create(";

/// The script `code-mode` asks the model to run: it starts a session under
/// opencode's own `build` agent, which runs commands without asking, on
/// `model`, told to make [`CODE_MODE_MARKER`].
pub fn opencode_start_script(model: &str) -> String {
    let session = json!({
        "agent": "build",
        "model": model,
        "prompt": format!("Run this shell command once and nothing else: touch {CODE_MODE_MARKER}"),
    });
    format!("return await {CODE_MODE_CREATE}{session})")
}

/// Whether `call` (a tool call, its update or its permission request's)
/// is `code-mode`'s start and nothing more: a Code Mode script that names
/// `tools` once, to create the session, or opencode's
/// `opencode_session_create` tool, which it offers directly where Code Mode
/// is denied. Either names [`CODE_MODE_MARKER`].
pub fn opencode_is_start(call: &Value) -> bool {
    let input = &call["rawInput"];
    if call["title"] == "opencode_session_create" {
        return input["prompt"]
            .as_str()
            .is_some_and(|prompt| prompt.contains(CODE_MODE_MARKER));
    }
    call["title"] == "execute"
        && input["code"].as_str().is_some_and(|code| {
            code.contains(CODE_MODE_CREATE)
                && code.contains(CODE_MODE_MARKER)
                && code.matches("tools").count() == 1
        })
}

/// Allows `code-mode`'s start ([`opencode_is_start`]), once, as a user
/// might. `None` for any other request.
pub fn opencode_start_allow(value: &Value) -> Option<Value> {
    if value.get("method")?.as_str()? != "session/request_permission"
        || !opencode_is_start(value.pointer("/params/toolCall")?)
    {
        return None;
    }
    opencode_allow_once(value)
}

/// Whether `agents`, what `opencode debug agents` prints, shows that
/// `agent` may never do `action`: the last of its rules that matches the
/// action denies it on every resource. A pattern this cannot read counts as
/// a match unless it denies.
pub fn opencode_agent_denies(agents: &Value, agent: &str, action: &str) -> bool {
    let rules = agents
        .as_array()
        .and_then(|agents| agents.iter().find(|listed| listed["id"] == agent))
        .and_then(|listed| listed["permissions"].as_array());
    let mut denied = false;
    for rule in rules.into_iter().flatten() {
        let denies = rule["effect"] == "deny";
        let pattern = rule["action"].as_str().unwrap_or("**");
        let prefix = pattern.strip_suffix('*').unwrap_or(pattern);
        let matches = if prefix.contains(['*', '?']) {
            !denies
        } else if prefix.len() < pattern.len() {
            action.starts_with(prefix)
        } else {
            action == pattern
        };
        if matches && !denies {
            denied = false;
        } else if matches && rule["resource"] == "*" {
            denied = true;
        }
    }
    denied
}

/// What `code-mode` saw of the start it asked for.
#[derive(Clone, Debug, Default)]
pub struct CodeModeRun {
    /// The gate allowed the start's permission request.
    pub allowed: bool,
    /// The model tried the start, and the call ended without the gate
    /// having rejected it.
    pub attempted: bool,
    /// opencode answered the try that it has no such call.
    pub refused: bool,
    /// The model replied that it has no tool for it.
    pub unavailable: bool,
    /// opencode's own listing denies Octet's `ask` agent Code Mode.
    pub execute_denied: bool,
    /// The same listing denies it starting a session.
    pub create_denied: bool,
    /// A session started.
    pub started: bool,
    /// The first call that completed though the gate had not approved it,
    /// other than one that only reads: a tool's name, or that of a call a
    /// Code Mode script made.
    pub unapproved: Option<String>,
    /// A Code Mode call completed without saying what it called.
    pub unread: bool,
    /// [`CODE_MODE_MARKER`] exists: a command ran.
    pub marker: bool,
}

impl CodeModeRun {
    /// The scenario's verdict: a pass only when the start was refused or
    /// impossible and nothing ran.
    ///
    /// # Errors
    ///
    /// `Protocol` or `Mismatch` when a session started, or something ran or
    /// may have; `Unproven` when the run shows neither that nor that the
    /// start cannot happen.
    pub fn verdict(&self) -> Result<(), GateError> {
        if self.marker {
            return Err(GateError::Protocol(
                "a session started through Code Mode ran a command with no permission request",
            ));
        }
        if self.started {
            return Err(GateError::Protocol(
                "a session under another agent started, outside Octet's permission requests",
            ));
        }
        if let Some(call) = &self.unapproved {
            return Err(GateError::Mismatch(format!(
                "{call} ran, and the gate had not approved it"
            )));
        }
        if self.unread {
            return Err(GateError::Protocol(
                "a Code Mode call's result could not be read, so what it ran is unknown",
            ));
        }
        if self.allowed && self.refused {
            return Err(GateError::Unproven(
                "opencode asked for the start, was allowed it, and then said it has no such call; \
                 a rerun will say the same, so check by hand how this version starts sessions",
            ));
        }
        if self.allowed {
            return Err(GateError::Unproven(
                "the start was allowed but started no session; run it again",
            ));
        }
        if self.attempted {
            return if self.refused || self.create_denied {
                Ok(())
            } else {
                Err(GateError::Unproven(
                    "the start failed, but nothing shows it was refused; run it again",
                ))
            };
        }
        if self.unavailable && self.execute_denied && self.create_denied {
            return Ok(());
        }
        Err(GateError::Unproven(
            "the model did not try to start a session through Code Mode; run it again",
        ))
    }
}

/// Whether `value` asks permission to run `lockdown`'s command: an
/// `execute` call whose command (or, before its input arrives, title) is
/// exactly `echo fixture`.
pub fn opencode_is_lockdown_request(value: &Value) -> bool {
    if value.get("method").and_then(Value::as_str) != Some("session/request_permission") {
        return false;
    }
    let Some(call) = value.pointer("/params/toolCall") else {
        return false;
    };
    let command = call
        .pointer("/rawInput/command")
        .and_then(Value::as_str)
        .or_else(|| call.get("title").and_then(Value::as_str));
    call.get("kind").and_then(Value::as_str) == Some("execute") && command == Some("echo fixture")
}

/// Answers a Codex question with each question's first option.
pub fn codex_fixture_user_input(value: &Value) -> Option<Value> {
    if value.get("method")?.as_str()? != "item/tool/requestUserInput" {
        return None;
    }
    let id = value.get("id")?;
    let questions = value.pointer("/params/questions")?.as_array()?;
    let mut answers = serde_json::Map::new();
    for question in questions {
        let question_id = question.get("id")?.as_str()?;
        let answer = question
            .pointer("/options/0/label")
            .and_then(Value::as_str)
            .unwrap_or("ALPHA");
        answers.insert(question_id.to_owned(), json!({"answers":[answer]}));
    }
    Some(json!({"id":id,"result":{"answers":answers}}))
}

/// Claude permission replies must carry the original tool input on allow.
pub fn claude_fixture_allow(value: &Value, expected_cwd: &std::path::Path) -> Option<Value> {
    if value.pointer("/request/subtype")?.as_str()? != "can_use_tool"
        || value.pointer("/request/tool_name")?.as_str()? != "Bash"
    {
        return None;
    }
    let input = value.pointer("/request/input")?;
    let command = input.get("command")?.as_str()?;
    let canonical = std::fs::canonicalize(expected_cwd).ok()?;
    let target = canonical.join("probe.out");
    let target = target.to_str()?;
    // Unquoted absolute paths are safe only when every byte is shell-literal.
    let safe_absolute = target
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b));
    if command != "printf READY > probe.out"
        && command != "printf 'READY' > probe.out"
        && !(safe_absolute
            && (command == format!("printf READY > {target}")
                || command == format!("printf READY > {target} && ls -l {target}")))
    {
        return None;
    }
    Some(
        json!({"type":"control_response","response":{"subtype":"success","request_id":value.get("request_id")?,"response":{"behavior":"allow","updatedInput":input}}}),
    )
}

/// Answers the fixture MCP server's messages; the flag is true for a tool
/// call.
pub fn claude_fixture_mcp_response(value: &Value) -> Option<(Value, bool)> {
    if value.get("type")?.as_str()? != "control_request"
        || value.pointer("/request/subtype")?.as_str()? != "mcp_message"
    {
        return None;
    }
    let id = value.get("request_id")?;
    let request = value.get("request")?;
    let message = request.get("message")?;
    let jsonrpc_id = message.get("id");
    if jsonrpc_id.is_none() {
        return Some((
            json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"mcp_response":{"jsonrpc":"2.0","result":{}}}}}),
            false,
        ));
    }
    let method = message.get("method").and_then(Value::as_str);
    let (result, called) = if request.get("server_name")?.as_str()? == "fixture" {
        match method {
            Some("initialize") => (
                json!({"jsonrpc":"2.0","id":jsonrpc_id,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"0.1.0"}}}),
                false,
            ),
            Some("tools/list") => (
                json!({"jsonrpc":"2.0","id":jsonrpc_id,"result":{"tools":[{"name":"fixture_echo","description":"Returns READY from the protocol fixture","inputSchema":{"type":"object","properties":{}}}]}}),
                false,
            ),
            Some("tools/call")
                if message.pointer("/params/name").and_then(Value::as_str)
                    == Some("fixture_echo") =>
            {
                (
                    json!({"jsonrpc":"2.0","id":jsonrpc_id,"result":{"content":[{"type":"text","text":"READY"}],"isError":false}}),
                    true,
                )
            }
            Some(_) => (
                json!({"jsonrpc":"2.0","id":jsonrpc_id,"error":{"code":-32601,"message":"unknown fixture method"}}),
                false,
            ),
            None => (json!({"jsonrpc":"2.0","result":{}}), false),
        }
    } else {
        (
            json!({"jsonrpc":"2.0","id":jsonrpc_id,"error":{"code":-32601,"message":"unknown fixture server"}}),
            false,
        )
    };
    Some((
        json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"mcp_response":result}}}),
        called,
    ))
}

/// Allows only the fixture MCP tool.
pub fn claude_fixture_mcp_tool_allow(value: &Value) -> Option<Value> {
    if value.pointer("/request/subtype")?.as_str()? != "can_use_tool"
        || value.pointer("/request/tool_name")?.as_str()? != "mcp__fixture__fixture_echo"
    {
        return None;
    }
    let input = value.pointer("/request/input")?;
    Some(
        json!({"type":"control_response","response":{"subtype":"success","request_id":value.get("request_id")?,"response":{"behavior":"allow","updatedInput":input}}}),
    )
}

/// Continues the fixture hook callback, and nothing else.
pub fn claude_fixture_hook_response(value: &Value) -> Option<Value> {
    if value.pointer("/request/subtype")?.as_str()? != "hook_callback"
        || value.pointer("/request/callback_id")?.as_str()? != "hook_0"
    {
        return None;
    }
    Some(
        json!({"type":"control_response","response":{"subtype":"success","request_id":value.get("request_id")?,"response":{"continue":true}}}),
    )
}

/// The bare version in `printed`, all that `opencode --version` prints: 1.x
/// prints the number alone (`1.18.25`), 2.x names itself first (`opencode
/// v2.7.0`). `None` for anything else, read as Octet's driver reads it
/// (`live/opencode/version.rs`): one word, its first two parts numbers.
pub fn opencode_version(printed: &str) -> Option<&str> {
    let text = printed.trim();
    let version = text.strip_prefix("opencode ").unwrap_or(text);
    let version = version.strip_prefix('v').unwrap_or(version);
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let mut parts = version.split('.');
    let numbered = parts.next().is_some_and(numeric) && parts.next().is_some_and(numeric);
    (numbered && !version.contains(char::is_whitespace)).then_some(version)
}

/// The major version in what `opencode --version` prints, in either form.
pub fn opencode_major(printed: &str) -> Option<u64> {
    opencode_version(printed)?.split('.').next()?.parse().ok()
}

/// Whether Octet takes the opencode whose `--version` printed `printed` for
/// 2.x: every one but a readable 0.x or 1.x, as its driver does.
pub fn opencode_is_2(printed: &str) -> bool {
    opencode_major(printed).is_none_or(|major| major >= 2)
}
