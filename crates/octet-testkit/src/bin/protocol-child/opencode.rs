//! The fake opencode agent (`opencode acp`): the Agent Client Protocol's
//! `initialize`, `session/*` requests, with the scripts in `scenario` chosen by
//! the prompt's text or the model the session was given.
use crate::fleet;
use crate::wire::{acp_error, acp_result, acp_text, acp_update, emit};
use octet_testkit::scenario;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, Write as _},
    process, thread,
    time::Duration,
};

/// The model a session starts with.
const MODEL_FREE: &str = "opencode/fixture-free";
/// The agent (Octet calls it the mode) a session starts with.
const MODE_BUILD: &str = "build";
/// The effort levels `MODEL_FREE` offers, as opencode lists a model's
/// variants; the first is its default. Other models offer none.
const FREE_EFFORTS: [&str; 3] = ["low", "high", "max"];

/// The effort levels the fake lists for a model that has some: 2.7.0 adds
/// `default`, last, and a session starts at it.
fn free_efforts() -> Vec<&'static str> {
    let mut efforts = FREE_EFFORTS.to_vec();
    if two() {
        efforts.push("default");
    }
    efforts
}

/// The level a model that has some starts at.
fn first_effort() -> String {
    if two() { "default" } else { FREE_EFFORTS[0] }.to_owned()
}

/// One opencode session's state; the fake serves one session per process.
struct OpencodeFixture {
    /// The session ID every notification names.
    session: String,
    /// Which request opened the session (`session/new`, `/resume` or `/fork`), for `PARAMS`.
    opened: String,
    /// The current model.
    model: String,
    /// The session's mode (opencode's `modeId`): the agent the next prompt
    /// runs under. As in opencode 1.18.25, a switch does not reach a prompt
    /// already running.
    mode: String,
    /// Every mode accepted so far, for `PARAMS`.
    modes: Vec<String>,
    /// The agent each prompt ran under, in order, for `PARAMS`.
    agents: Vec<String>,
    /// The current effort level; `None` for a model without levels.
    effort: Option<String>,
    /// Every effort level asked for so far, accepted or not, for `PARAMS`.
    efforts: Vec<String>,
    /// The model was set to `OPENCODE_REJECT_MODE`: mode switches are refused.
    rejects_modes: bool,
    /// The one mode switch (the handshake's) accepted after the model.
    free_mode_switch: bool,
    /// The ID of the prompt still running: held, or waiting for approvals.
    held: Option<Value>,
    /// Permission requests not yet answered.
    awaiting: usize,
    /// The pending permission requests are `APPROVALS_9`'s.
    approvals_9: bool,
    /// The call that ends as completed once its permission request is
    /// answered, even rejected (`GOAL_STALL_REJECTED`, `OPENCODE_TOOL_ASKS`).
    completes_rejected: Option<&'static str>,
    /// A cancel asks for a permission before it ends the held prompt
    /// (`OPENCODE_PERMISSION_ON_CANCEL`).
    asks_on_cancel: bool,
    /// An allowed edit is followed by `fs/write_text_file` (`OPENCODE_EDIT`).
    writes_on_allow: bool,
    /// The `fs/write_text_file` request waits for Octet's reply.
    fs_pending: bool,
}

/// The version the fake reports: 1.18.25, or the one `fixture-version` in
/// the working directory holds.
fn version() -> String {
    fs::read_to_string("fixture-version")
        .map_or_else(|_| "1.18.25".to_owned(), |text| text.trim().to_owned())
}

/// Whether the fake is to behave as opencode 2.7.0 does (`fixture-version`
/// names a 2.x).
fn two() -> bool {
    version().starts_with("2.")
}

/// `protocol-child --version`: 1.18.25 prints the version alone, 2.7.0 with
/// its name. `none` hides the version from `initialize` alone.
/// `fixture-cli-version` holds what to print instead; with `version-hangs`
/// it waits a minute first.
pub(crate) fn version_command() {
    if fs::exists("version-hangs").unwrap_or(false) {
        thread::sleep(Duration::from_secs(60));
    }
    let version = version();
    if let Ok(text) = fs::read_to_string("fixture-cli-version") {
        print!("{text}");
    } else if two() {
        println!("opencode v{version}");
    } else if version == "none" {
        println!("1.18.25");
    } else {
        println!("{version}");
    }
}

pub(crate) fn run() {
    if two() && env::args().any(|arg| arg == "--cwd") {
        eprintln!("Unrecognized flag: --cwd in command opencode acp");
        process::exit(1);
    }
    let mut fixture = OpencodeFixture {
        session: String::new(),
        opened: String::new(),
        model: MODEL_FREE.to_owned(),
        mode: MODE_BUILD.to_owned(),
        modes: Vec::new(),
        agents: Vec::new(),
        effort: Some(first_effort()),
        efforts: Vec::new(),
        rejects_modes: false,
        free_mode_switch: false,
        held: None,
        awaiting: 0,
        approvals_9: false,
        completes_rejected: None,
        asks_on_cancel: false,
        writes_on_allow: false,
        fs_pending: false,
    };
    for line in io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match v["method"].as_str() {
            Some("initialize") => emit(&acp_result(&v["id"], &initialized())),
            Some(method @ ("session/new" | "session/resume" | "session/fork")) => {
                fixture.open(method, &v);
            }
            Some("session/set_config_option") => fixture.set_config_option(&v),
            Some("session/prompt") => fixture.prompt(&v),
            Some("session/cancel") => fixture.cancel(),
            Some("session/delete") if two() => {
                let id = v["params"]["sessionId"].as_str().unwrap();
                fs::write(format!("acp-deleted-{id}"), "").unwrap();
                emit(&acp_result(&v["id"], &json!({})));
            }
            Some("session/close") => emit(&acp_result(&v["id"], &json!({}))),
            Some(_) if v.get("id").is_some() => {
                emit(&acp_error(&v["id"], -32601, "Method not found"));
            }
            Some(_) => {}
            None => fixture.answer(&v),
        }
    }
}

/// The reply to `initialize`, as opencode 1.18.25 gives it, naming that
/// version, or the one `fixture-version` in the working directory holds
/// (`none`: no `agentInfo` at all). A 2.x can delete a session over the
/// protocol, unless `no-session-delete` is there.
fn initialized() -> Value {
    let version = version();
    let mut reply = json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true},"sessionCapabilities":{"resume":{},"fork":{},"close":{}}}});
    if two() && !fs::exists("no-session-delete").unwrap_or(false) {
        reply["agentCapabilities"]["sessionCapabilities"]["delete"] = json!({});
    }
    if version != "none" {
        reply["agentInfo"] = json!({"name":"OpenCode","version":version});
    }
    reply
}

/// `protocol-child session delete <id>`: the stand-in for `opencode session
/// delete <id>`, leaving an empty `deleted-<id>` file in the working directory.
pub(crate) fn session_command() {
    let mut args = env::args().skip(2);
    match (args.next().as_deref(), args.next()) {
        (Some("delete"), Some(id)) => fs::write(format!("deleted-{id}"), "").unwrap(),
        _ => process::exit(2),
    }
}

/// `protocol-child api --standalone session.get --param sessionID=<id>`: what
/// 2.7.0 answers for a session, with the rules of its own that
/// `fixture-session-permissions.json` in the working directory holds, or
/// none. `fixture-session.json` there is printed instead of an answer. Each
/// run appends the ID to `api-calls`. With `api-fails` it exits 1, and with
/// `api-hangs` it waits a minute first.
pub(crate) fn api_command() {
    let args: Vec<String> = env::args().skip(2).collect();
    let id = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--standalone", "session.get", "--param", param] => param.strip_prefix("sessionID="),
        _ => None,
    };
    let Some(id) = id else { process::exit(2) };
    let mut calls = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("api-calls")
        .unwrap();
    writeln!(calls, "{id}").unwrap();
    if fs::exists("api-hangs").unwrap_or(false) {
        thread::sleep(Duration::from_secs(60));
    }
    if fs::exists("api-fails").unwrap_or(false) {
        process::exit(1);
    }
    if let Ok(text) = fs::read_to_string("fixture-session.json") {
        return print!("{text}");
    }
    let mut session = json!({"id":id,"title":"fixture"});
    if let Ok(text) = fs::read_to_string("fixture-session-permissions.json") {
        session["permissions"] = serde_json::from_str(&text).unwrap();
    }
    print!("{}", json!({"data":session}));
}

/// `protocol-child debug config|skill`: the stand-in for `opencode debug
/// config` and `opencode debug skill`, run in the session's working
/// directory. Each run appends its subcommand to `debug-calls` there, when
/// the test made one, in one write, so runs side by side keep every line.
/// `config` prints a `command` map: `OPENCODE_SKILL` plain, and
/// `OPENCODE_SUBTASK` plain too, so only its `task` call shows it is a
/// subagent (a definition that changed after Octet read it); then the
/// commands in `fixture-commands.json`, when there is one. `skill` prints
/// `fixture-skills.json`, or no skills. With `debug-fails` present, both
/// exit 1; with `debug-grandchild`, each first starts a `sleep 30` (as a
/// plugin's process would be) and appends its pid to `debug-grandchildren`;
/// with `debug-hangs`, both wait a minute first, and with
/// `debug-delay-ms`, the milliseconds it holds. As 2.7.0, `config` prints
/// its sources instead (see [`sources`]), and without `--standalone`, which
/// would ask the user's background service, exits 2.
pub(crate) fn debug_command() {
    let what = env::args().nth(2).unwrap_or_default();
    if two() && env::args().nth(3).as_deref() != Some("--standalone") {
        process::exit(2);
    }
    // Appended in one write: runs side by side must not lose each other's.
    if let Ok(mut calls) = fs::OpenOptions::new().append(true).open("debug-calls") {
        calls.write_all(format!("{what}\n").as_bytes()).unwrap();
    }
    if fs::exists("debug-grandchild").unwrap_or(false) {
        #[expect(
            clippy::zombie_processes,
            reason = "the sleep is to outlive this run: the test checks that Octet kills it"
        )]
        let grandchild = process::Command::new("sleep").arg("30").spawn().unwrap();
        let mut pids = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open("debug-grandchildren")
            .unwrap();
        pids.write_all(format!("{}\n", grandchild.id()).as_bytes())
            .unwrap();
    }
    if fs::exists("debug-hangs").unwrap_or(false) {
        thread::sleep(Duration::from_secs(60));
    }
    if let Some(delay) = fs::read_to_string("debug-delay-ms")
        .ok()
        .and_then(|text| text.trim().parse().ok())
    {
        thread::sleep(Duration::from_millis(delay));
    }
    if fs::exists("debug-fails").unwrap_or(false) {
        process::exit(1);
    }
    let file = |name: &str| {
        fs::read_to_string(name)
            .ok()
            .map(|text| serde_json::from_str::<Value>(&text).unwrap())
    };
    let output = match what.as_str() {
        "config" if two() => sources(file("fixture-global.json")),
        "config" => {
            let mut commands = json!({
                scenario::OPENCODE_SKILL: {"description":"An opencode fixture skill","template":"Fixture: $ARGUMENTS"},
                scenario::OPENCODE_SUBTASK: {"description":"An opencode fixture subtask","template":"Fixture subtask"},
            });
            if let (Some(Value::Object(extra)), Some(map)) =
                (file("fixture-commands.json"), commands.as_object_mut())
            {
                map.extend(extra);
            }
            json!({"$schema":"https://opencode.ai/config.json","agent":{},"command":commands})
        }
        "skill" => file("fixture-skills.json").unwrap_or_else(|| json!([])),
        _ => process::exit(2),
    };
    println!("{output:#}");
}

/// What 2.7.0's `opencode debug config` prints: its configurations in the
/// order it loads them, `global` (when there is one) as the user's own file,
/// then `OPENCODE_CONFIG_CONTENT`, which has no path. The policies of
/// `experimental` come before the top-level ones, as one list.
fn sources(global: Option<Value>) -> Value {
    let document = |path: Option<&str>, config: &Value| {
        let mut policies = Vec::new();
        for list in [&config["experimental"]["policies"], &config["policies"]] {
            policies.extend(list.as_array().into_iter().flatten().cloned());
        }
        let mut document = json!({"type":"document","info":{"policies":policies}});
        if let Some(path) = path {
            document["path"] = json!(path);
        }
        document
    };
    let content = env::var("OPENCODE_CONFIG_CONTENT").unwrap_or_else(|_| "{}".to_owned());
    let mut sources = Vec::new();
    if let Some(global) = global {
        sources.push(document(Some("/fixture/opencode.json"), &global));
    }
    sources.push(json!({"type":"directory","path":"/fixture"}));
    sources.push(document(None, &serde_json::from_str(&content).unwrap()));
    Value::Array(sources)
}

/// `OPENCODE_GATED`'s gate: says the request for `option` came, then waits
/// (at most ten seconds) for the test to release it.
fn gate(option: &str) {
    fs::write(format!("asked-{option}"), "").unwrap();
    let release = format!("release-{option}");
    for _ in 0..1000 {
        if fs::exists(&release).unwrap_or(false) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// A `tool_call` update for the pending `echo fixture` command `call`.
fn tool_call(sid: &str, call: &str) -> Value {
    acp_update(
        sid,
        &json!({"sessionUpdate":"tool_call","toolCallId":call,"title":"echo fixture","kind":"execute","status":"pending","locations":[],"rawInput":{}}),
    )
}

/// A `session/request_permission` request, numbered `id`, for the command `call`.
fn permission(sid: &str, id: usize, call: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":sid,"toolCall":{"toolCallId":call,"title":"echo fixture","kind":"execute","status":"pending","locations":[],"rawInput":{"command":"echo fixture"}},"options":[{"optionId":"once","kind":"allow_once","name":"Allow once"},{"optionId":"always","kind":"allow_always","name":"Always allow"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}})
}

/// The wire ID of the fake's `fs/write_text_file` request.
const FS_REQUEST_ID: u64 = 100;

/// The file `OPENCODE_EDIT` edits, in the working directory.
fn edit_path() -> String {
    env::current_dir()
        .unwrap()
        .join("fixture.txt")
        .display()
        .to_string()
}

/// A `session/request_permission` request, numbered 0, to edit `path` in
/// the tool call `call`, as opencode 1.18.25 sends it.
fn edit_permission(sid: &str, call: &str, path: &str) -> Value {
    json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":sid,"toolCall":{"toolCallId":call,"title":path,"kind":"edit","status":"pending","locations":[{"path":path}],"rawInput":{"filepath":path,"diff":"+hi"}},"options":[{"optionId":"once","kind":"allow_once","name":"Allow once"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}})
}

/// The `available_commands_update` for the session `sid`; `late` adds
/// `OPENCODE_LATE`. As in opencode 1.18.25, `/compact` is not listed, though
/// it runs.
fn list_commands(sid: &str, late: bool) {
    let mut commands = vec![
        json!({"name":scenario::OPENCODE_SKILL,"description":"An opencode fixture skill"}),
        json!({"name":scenario::OPENCODE_SUBTASK,"description":"An opencode fixture subtask"}),
        json!({"name":"review","description":"review changes [commit|branch|pr], defaults to uncommitted"}),
    ];
    if late {
        commands
            .push(json!({"name":scenario::OPENCODE_LATE,"description":"A late fixture command"}));
    }
    emit(&acp_update(
        sid,
        &json!({"sessionUpdate":"available_commands_update","availableCommands":commands}),
    ));
}

/// 2.7.0's `available_commands_update` for `sid`: `/compact` is listed.
fn list_commands_two(sid: &str) {
    emit(&acp_update(
        sid,
        &json!({"sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"compact","description":"Compact the session"},
            {"name":scenario::OPENCODE_SKILL,"description":"An opencode fixture skill"}]}),
    ));
}

/// Echoes the images of the prompt `id`, so tests can check what was sent,
/// and ends it; whether it had any.
fn echo_images(sid: &str, id: &Value, blocks: &[Value]) -> bool {
    let images: Vec<String> = blocks
        .iter()
        .filter(|block| block["type"] == "image")
        .map(|block| {
            let mime = block["mimeType"].as_str().unwrap_or("?");
            let length = block["data"].as_str().map_or(0, str::len);
            format!("image {mime} {length}")
        })
        .collect();
    if images.is_empty() {
        return false;
    }
    emit(&acp_text(sid, &images.join(",")));
    end_turn(id);
    true
}

/// A slash command, echoed as the reply as a skill's expansion would be:
/// every text block of the prompt `id`, joined as opencode 1.18.25 joins
/// them into the command's arguments.
fn echo_command(sid: &str, id: &Value, blocks: &[Value]) {
    let joined: String = blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect();
    emit(&acp_text(sid, &joined));
    end_turn(id);
}

/// The end of a turn.
fn end_turn(id: &Value) {
    emit(&acp_result(
        id,
        &json!({"stopReason":"end_turn","usage":{"totalTokens":42}}),
    ));
}

/// The kind opencode 2.7.0 gives a call of `tool`.
fn kind_of(tool: &str) -> &'static str {
    if tool == "subagent" { "think" } else { "other" }
}

/// The two frames with which opencode 2.7.0 announces a call of `tool` in
/// session `sid`, whether it then runs or not: the call as the model starts
/// to write it, then, `writing` later, its input as the call is made.
fn starts_unasked(sid: &str, tool: &str, writing: Duration) {
    let kind = kind_of(tool);
    begins_writing(sid, tool);
    thread::sleep(writing);
    emit(&acp_update(
        sid,
        &json!({"sessionUpdate":"tool_call_update","toolCallId":"call_1","status":"in_progress","kind":kind,"title":tool,"locations":[],"rawInput":{"description":"t"}}),
    ));
}

/// The frame opencode 2.7.0 sends as the model starts to write a call.
fn begins_writing(sid: &str, tool: &str) {
    emit(&acp_update(
        sid,
        &json!({"sessionUpdate":"tool_call","toolCallId":"call_1","name":tool,"title":tool,"kind":kind_of(tool),"status":"pending","locations":[],"rawInput":{}}),
    ));
}

/// The end of a turn that was cancelled, or, on opencode 2.7.0, one in which
/// an approval was rejected.
fn end_cancelled(id: &Value) {
    emit(&acp_result(
        id,
        &json!({"stopReason":"cancelled","usage":{"inputTokens":0,"outputTokens":0,"totalTokens":0},"_meta":{}}),
    ));
}

impl OpencodeFixture {
    /// The `model`, `mode` and (for a model with levels) `effort`
    /// selectors, with their current values.
    fn config_options(&self) -> Value {
        let mode = |value: &str, description: &str| json!({"value":value,"name":value,"description":description});
        let mut options = json!([
            {"id":"model","name":"Model","category":"model","type":"select","currentValue":self.model,"options":[
                {"value":MODEL_FREE,"name":"OpenCode/Fixture Free"},
                {"value":"openai/gpt-fixture","name":"OpenAI/GPT Fixture"}]},
            {"id":"mode","name":"Session Mode","category":"mode","type":"select","currentValue":self.mode,"options":[
                mode("build", "The default agent"),
                mode("plan", "Plan without editing"),
                mode("octet-ask", "Ask before each tool"),
                mode("octet-accept-edits", "Accept edits, ask for the rest"),
                mode("octet-full-access", "Allow every tool")]}
        ]);
        if let (Some(current), Some(list)) = (&self.effort, options.as_array_mut()) {
            let levels: Vec<Value> = free_efforts()
                .iter()
                .map(|level| json!({"value":level,"name":level}))
                .collect();
            list.push(json!({"id":"effort","name":"Effort","category":"thought_level","type":"select","currentValue":current,"options":levels}));
        }
        options
    }

    /// Opens, resumes or forks the session. A resume replays its history
    /// after its reply, before any prompt, as opencode 1.18.25 does. With
    /// `ticks` in the working directory, the commands are listed again
    /// every 100 ms; with `relist-burst`, four changed lists follow at once;
    /// with `relist-storm`, a changed list every 100 ms for thirty seconds.
    fn open(&mut self, method: &str, v: &Value) {
        method.clone_into(&mut self.opened);
        self.session = match method {
            "session/resume" => v["params"]["sessionId"]
                .as_str()
                .unwrap_or("fixture-ses")
                .to_owned(),
            "session/fork" => "fixture-fork".to_owned(),
            _ => "fixture-ses".to_owned(),
        };
        let sid = &self.session;
        emit(&acp_result(
            &v["id"],
            &json!({"sessionId":sid,"configOptions":self.config_options()}),
        ));
        if method == "session/resume" {
            emit(&acp_update(
                sid,
                &json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"earlier question"}}),
            ));
            emit(&acp_text(sid, "REPLAYED"));
            emit(&tool_call(sid, "replayed-call"));
        }
        if two() {
            list_commands_two(sid);
        } else {
            list_commands(sid, false);
        }
        if fs::exists("ticks").unwrap_or(false) {
            // Frames that keep coming whatever Octet does: the same list,
            // every 100 ms for ten seconds.
            let sid = sid.clone();
            thread::spawn(move || {
                for _ in 0..100 {
                    thread::sleep(Duration::from_millis(100));
                    list_commands(&sid, false);
                }
            });
        }
        if fs::exists("relist-storm").unwrap_or(false) {
            // Lists that never settle: a changed one every 100 ms for thirty
            // seconds.
            let sid = sid.clone();
            thread::spawn(move || {
                for n in 0..300 {
                    thread::sleep(Duration::from_millis(100));
                    list_commands(&sid, n % 2 == 0);
                }
            });
        }
        if fs::exists("relist-burst").unwrap_or(false) {
            // Lists that change four times within 120 ms, as opencode's
            // do while MCP servers connect one by one.
            let sid = sid.clone();
            thread::spawn(move || {
                for late in [true, false, true, false] {
                    thread::sleep(Duration::from_millis(30));
                    list_commands(&sid, late);
                }
            });
        }
    }

    /// Accepts any model; refuses modes once the model is `OPENCODE_REJECT_MODE`,
    /// except the one right after it.
    fn set_config_option(&mut self, v: &Value) {
        let value = v["params"]["value"].as_str().unwrap_or("");
        if let Some(option @ ("effort" | "mode")) = v["params"]["configId"].as_str()
            && self.model == scenario::OPENCODE_GATED
        {
            gate(option);
        }
        match v["params"]["configId"].as_str() {
            Some("model") if value == scenario::OPENCODE_UNKNOWN_MODEL => {
                emit(&acp_error(
                    &v["id"],
                    -32602,
                    "Invalid params: model not found",
                ));
                return;
            }
            Some("model") => {
                value.clone_into(&mut self.model);
                if two() {
                    // 2.7.0 starts the user's next session with it.
                    fs::write("next-default-model", value).unwrap();
                }
                // A model's effort starts at its default, as in opencode.
                self.effort =
                    (value == MODEL_FREE || value == scenario::OPENCODE_GATED).then(first_effort);
                if value == scenario::OPENCODE_REJECT_MODE && !self.rejects_modes {
                    self.rejects_modes = true;
                    self.free_mode_switch = true;
                }
            }
            Some("effort") => {
                self.efforts.push(value.to_owned());
                if self.effort.is_none() || !free_efforts().contains(&value) {
                    emit(&acp_error(
                        &v["id"],
                        -32602,
                        &format!("Invalid params: effort not found: {value}"),
                    ));
                    return;
                }
                self.effort = Some(value.to_owned());
            }
            Some("mode") => {
                if self.rejects_modes && !std::mem::take(&mut self.free_mode_switch) {
                    emit(&acp_error(&v["id"], -32602, "unknown agent"));
                    return;
                }
                value.clone_into(&mut self.mode);
                self.modes.push(value.to_owned());
            }
            _ => {
                emit(&acp_error(&v["id"], -32602, "unknown config option"));
                return;
            }
        }
        emit(&acp_result(
            &v["id"],
            &json!({"configOptions":self.config_options()}),
        ));
    }

    /// `OPENCODE_SUBTASK`: the subagent's tool call starts; its approval
    /// requests never reach the client, so the prompt `id` waits for a cancel.
    fn start_subtask(&mut self, id: &Value) {
        self.held = Some(id.clone());
        emit(&acp_update(
            &self.session,
            &json!({"sessionUpdate":"tool_call","toolCallId":"task-0","title":"task","kind":"think","status":"pending","locations":[],"rawInput":{"prompt":"Do the fixture subtask","description":"A fixture subtask","subagent_type":self.mode,"command":scenario::OPENCODE_SUBTASK}}),
        ));
    }

    /// `OPENCODE_READ_ENV`, for the prompt `id`: the read's tool call names
    /// the file, its permission request does not.
    fn read_env(&mut self, id: &Value) {
        self.held = Some(id.clone());
        self.awaiting = 1;
        self.approvals_9 = false;
        let sid = &self.session;
        emit(&acp_update(
            sid,
            &json!({"sessionUpdate":"tool_call","toolCallId":"read-0","title":"read","kind":"read","status":"pending","locations":[],"rawInput":{}}),
        ));
        emit(&acp_update(
            sid,
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"read-0","status":"in_progress","kind":"read","title":"read","locations":[{"path":"/w/.env"}],"rawInput":{"filePath":"/w/.env"}}),
        ));
        emit(
            &json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":sid,"toolCall":{"toolCallId":"read-0","title":"read","kind":"read","status":"pending","locations":[],"rawInput":{}},"options":[{"optionId":"once","kind":"allow_once","name":"Allow once"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}}),
        );
    }

    /// `OPENCODE_WORKDIR`, for the prompt `id`: as opencode 1.18.25 runs
    /// `bash`, the call starts in the working directory, its update names
    /// the command and its `workdir`, and the permission request names the
    /// command alone.
    fn workdir(&mut self, id: &Value) {
        self.held = Some(id.clone());
        self.awaiting = 1;
        self.approvals_9 = false;
        let sid = &self.session;
        emit(&acp_update(
            sid,
            &json!({"sessionUpdate":"tool_call","toolCallId":"ls-0","title":"bash","kind":"execute","status":"pending","locations":[],"rawInput":{"cwd":"/w"}}),
        ));
        emit(&acp_update(
            sid,
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"ls-0","status":"in_progress","kind":"execute","title":"ls","locations":[],"rawInput":{"command":"ls","workdir":"sub"}}),
        ));
        emit(
            &json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":sid,"toolCall":{"toolCallId":"ls-0","title":"ls","kind":"execute","status":"pending","locations":[],"rawInput":{"command":"ls"}},"options":[{"optionId":"once","kind":"allow_once","name":"Allow once"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}}),
        );
    }

    /// Runs the script of opencode 2.7.0's that the prompt `id`'s `text`
    /// names, if it names one.
    fn two_turn(&mut self, id: &Value, text: &str) -> bool {
        if let Some(tool) = text.strip_prefix(scenario::OPENCODE_TOOL_ASKS) {
            self.tool_asks(id, tool);
        } else if let Some(tool) = text.strip_prefix(scenario::OPENCODE_UNAVAILABLE) {
            self.unavailable(id, tool, Duration::ZERO);
        } else if let Some(ending) = text.strip_prefix(scenario::OPENCODE_SUBAGENT) {
            self.subagent(id, ending);
        } else if text == scenario::OPENCODE_ENDS_CANCELLED {
            end_cancelled(id);
        } else {
            return false;
        }
        true
    }

    /// `OPENCODE_UNAVAILABLE`, for the prompt `id`.
    fn unavailable(&self, id: &Value, tool: &str, writing: Duration) {
        let sid = &self.session;
        starts_unasked(sid, tool, writing);
        let why = format!(
            "No tool named \"{tool}\" is currently available. Please use a tool from the available tool list."
        );
        emit(&acp_update(
            sid,
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"call_1","status":"failed","kind":kind_of(tool),"title":tool,"locations":[],"rawInput":{"description":"t"},"content":[{"type":"content","content":{"type":"text","text":why}}],"rawOutput":{"metadata":{},"error":why}}),
        ));
        emit(&acp_text(sid, scenario::OPENCODE_REPLY));
        end_turn(id);
    }

    /// `OPENCODE_SUBAGENT`, for the prompt `id`.
    fn subagent(&mut self, id: &Value, ending: &str) {
        // Longer than Octet gives opencode to refuse the call.
        let writing = Duration::from_millis(2500);
        if ending == "refused-late" {
            return self.unavailable(id, "subagent", writing);
        }
        self.held = Some(id.clone());
        match ending {
            "unwritten" => return begins_writing(&self.session, "subagent"),
            "silent-late" => starts_unasked(&self.session, "subagent", writing),
            _ => starts_unasked(&self.session, "subagent", Duration::ZERO),
        }
        let status = match ending {
            "completes" => "completed",
            "reports" => "in_progress",
            _ => return,
        };
        emit(&acp_update(
            &self.session,
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"call_1","status":status,"kind":"think","title":"subagent","locations":[],"rawInput":{"description":"t"},"content":[{"type":"content","content":{"type":"text","text":"done"}}]}),
        ));
    }

    /// `OPENCODE_TOOL_ASKS`, for the prompt `id`: `tool`'s call and its
    /// permission request, as opencode 2.7.0 sends them.
    fn tool_asks(&mut self, id: &Value, tool: &str) {
        self.completes_rejected = Some("tool-0");
        self.held = Some(id.clone());
        self.awaiting = 1;
        self.approvals_9 = false;
        let sid = &self.session;
        emit(&acp_update(
            sid,
            &json!({"sessionUpdate":"tool_call","toolCallId":"tool-0","name":tool,"title":tool,"kind":"other","status":"pending","locations":[],"rawInput":{}}),
        ));
        emit(
            &json!({"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":sid,"toolCall":{"toolCallId":"tool-0","name":tool,"title":tool,"kind":"other","status":"pending","locations":[],"rawInput":{"name":"x"}},"options":[{"optionId":"once","kind":"allow_once","name":"Allow once"},{"optionId":"always","kind":"allow_always","name":"Always allow"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}}),
        );
    }

    /// `OPENCODE_EDIT`, for the prompt `id`: asks to edit `fixture.txt`.
    fn edit(&mut self, id: &Value) {
        self.held = Some(id.clone());
        self.awaiting = 1;
        self.approvals_9 = false;
        self.writes_on_allow = true;
        let path = edit_path();
        emit(&acp_update(
            &self.session,
            &json!({"sessionUpdate":"tool_call","toolCallId":"edit-0","title":"write","kind":"edit","status":"pending","locations":[{"path":path}],"rawInput":{"filePath":path,"content":"hi"}}),
        ));
        emit(&edit_permission(&self.session, "edit-0", &path));
    }

    /// Runs the script the prompt's first text block names, under the
    /// session's agent as it is now.
    fn prompt(&mut self, v: &Value) {
        let id = &v["id"];
        self.agents.push(self.mode.clone());
        let sid = self.session.clone();
        let blocks = v
            .pointer("/params/prompt")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let text = blocks
            .iter()
            .find(|block| block["type"] == "text")
            .and_then(|block| block["text"].as_str())
            .unwrap_or("");
        if self.fleet_turn(&sid, id, text) || echo_images(&sid, id, blocks) {
            return;
        }
        let subtask = format!("/{}", scenario::OPENCODE_SUBTASK);
        if text.split_whitespace().next() == Some(subtask.as_str()) {
            self.start_subtask(id);
            return;
        }
        if self.two_turn(id, text) {
            return;
        }
        if text.starts_with('/') {
            echo_command(&sid, id, blocks);
            return;
        }
        self.completes_rejected =
            scenario::is_goal_prompt(text, scenario::GOAL_STALL_REJECTED).then_some("call-0");
        match text {
            scenario::HOLD => self.held = Some(id.clone()),
            scenario::OPENCODE_OTHER_PERMISSION => {
                self.held = Some(id.clone());
                self.awaiting = 1;
                self.approvals_9 = false;
                emit(&permission("other-session", 0, "other-call"));
            }
            scenario::OPENCODE_PERMISSION_ON_CANCEL => {
                self.held = Some(id.clone());
                self.asks_on_cancel = true;
            }
            scenario::OPENCODE_READ_ENV => self.read_env(id),
            scenario::OPENCODE_WORKDIR => self.workdir(id),
            scenario::OPENCODE_RELIST => {
                list_commands(&sid, true);
                end_turn(id);
            }
            scenario::CHATTER => {
                // The turn goes silent while another session keeps talking.
                self.held = Some(id.clone());
                for _ in 0..8 {
                    thread::sleep(Duration::from_millis(300));
                    emit(&acp_text("other-session", "other"));
                    emit(&tool_call("other-session", "other-call"));
                }
            }
            _ if text == scenario::APPROVAL || self.completes_rejected.is_some() => {
                self.held = Some(id.clone());
                self.awaiting = 1;
                self.approvals_9 = false;
                emit(&tool_call(&sid, "call-0"));
                emit(&permission(&sid, 0, "call-0"));
            }
            scenario::OPENCODE_EDIT => self.edit(id),
            scenario::APPROVALS_9 => {
                self.held = Some(id.clone());
                self.awaiting = 9;
                self.approvals_9 = true;
                for n in 0..9 {
                    let call = format!("call-{n}");
                    emit(&tool_call(&sid, &call));
                    emit(&permission(&sid, n, &call));
                }
            }
            scenario::TOOL_FAIL => {
                // As opencode 1.18.25 starts a `bash` call: its location is
                // the working directory, and the command comes later.
                emit(&acp_update(
                    &sid,
                    &json!({"sessionUpdate":"tool_call","toolCallId":"call-9","title":"bash","kind":"execute","status":"pending","locations":[{"path":"/tmp"}],"rawInput":{"cwd":"/tmp"}}),
                ));
                emit(&acp_update(
                    &sid,
                    &json!({"sessionUpdate":"tool_call_update","toolCallId":"call-9","status":"failed","kind":"execute","title":"false","locations":[{"path":"/tmp"}],"rawInput":{"command":"false"},"content":[{"type":"content","content":{"type":"text","text":"boom"}}]}),
                ));
                end_turn(id);
            }
            scenario::FAIL => emit(&acp_error(id, -32603, "Internal error: fixture failure")),
            scenario::PARAMS => {
                emit(&acp_text(&sid, &self.params()));
                end_turn(id);
            }
            _ => {
                emit(&acp_text(&sid, scenario::OPENCODE_REPLY));
                emit(&acp_update(
                    &sid,
                    &json!({"sessionUpdate":"usage_update","used":42,"size":200_000,"cost":{"amount":0,"currency":"USD"}}),
                ));
                end_turn(id);
            }
        }
    }

    /// Performs the fleet script's turn for the prompt `id`, if it has one:
    /// its reply and the turn's end, its usage-limit failure, or nothing for
    /// a held turn, which a cancel ends, like `HOLD`.
    fn fleet_turn(&mut self, sid: &str, id: &Value, text: &str) -> bool {
        let cwd = env::current_dir().unwrap();
        let Some(scripted) = fleet::turn(text, &cwd, self.opened == "session/resume") else {
            return false;
        };
        if scripted.fail {
            emit(&acp_error(id, -32603, "You've hit your usage limit."));
        } else if scripted.hold {
            self.held = Some(id.clone());
        } else {
            emit(&acp_text(sid, &scripted.reply));
            end_turn(id);
            if scripted.exit_after {
                process::exit(0);
            }
        }
        true
    }

    /// `PARAMS`'s echo: the launch arguments and environment, and what the
    /// session was given so far.
    fn params(&self) -> String {
        let env_var = |name| env::var(name).ok();
        json!({
            "argv": env::args().skip(1).collect::<Vec<_>>(),
            "env": {
                "OPENCODE_CONFIG_CONTENT": env_var("OPENCODE_CONFIG_CONTENT"),
                "OPENCODE_PURE": env_var("OPENCODE_PURE"),
            },
            "modes": self.modes,
            "agents": self.agents,
            "effort": self.effort,
            "efforts": self.efforts,
            "model": self.model,
            "opened": self.opened,
        })
        .to_string()
    }

    /// Ends a held prompt, as opencode 1.18.25 does: with `end_turn` (2.7.0
    /// says `cancelled`); or,
    /// for `OPENCODE_PERMISSION_ON_CANCEL`, asks for a permission first and
    /// ends it once that is answered.
    fn cancel(&mut self) {
        if std::mem::take(&mut self.asks_on_cancel) {
            self.awaiting = 1;
            self.approvals_9 = false;
            emit(&permission(&self.session, 0, "late-call"));
            return;
        }
        self.awaiting = 0;
        if let Some(id) = self.held.take() {
            if two() {
                end_cancelled(&id);
            } else {
                end_turn(&id);
            }
        }
    }

    /// Octet's answer to one of our permission requests, echoed as text; the
    /// last answer ends the turn.
    fn answer(&mut self, v: &Value) {
        if self.fs_pending && v["id"] == FS_REQUEST_ID {
            self.fs_pending = false;
            emit(&acp_text(
                &self.session,
                &format!("fs {}", v["error"]["code"]),
            ));
            if let Some(id) = self.held.take() {
                end_turn(&id);
            }
            return;
        }
        if self.awaiting == 0 {
            return;
        }
        let outcome = &v["result"]["outcome"];
        let choice = outcome["optionId"]
            .as_str()
            .or_else(|| outcome["outcome"].as_str())
            .unwrap_or("bad response");
        if let Some(call) = self.completes_rejected.take() {
            emit(&acp_update(
                &self.session,
                &json!({"sessionUpdate":"tool_call_update","toolCallId":call,"status":"completed","content":[{"type":"content","content":{"type":"text","text":"Error: Permission.DeclinedError"}}]}),
            ));
        }
        if two() && choice == "reject" {
            // The prompt ends at once, with whatever else it asked for.
            self.awaiting = 0;
            if let Some(id) = self.held.take() {
                end_cancelled(&id);
            }
            return;
        }
        let reply = if self.approvals_9 {
            format!("answered {}:{choice}", v["id"])
        } else {
            choice.to_owned()
        };
        emit(&acp_text(&self.session, &reply));
        self.awaiting -= 1;
        if std::mem::take(&mut self.writes_on_allow) && choice == "once" {
            // opencode writes an allowed edit through the client as well.
            self.fs_pending = true;
            let params = json!({"sessionId":self.session,"path":edit_path(),"content":"hi\n"});
            emit(
                &json!({"jsonrpc":"2.0","id":FS_REQUEST_ID,"method":"fs/write_text_file","params":params}),
            );
            return;
        }
        if self.awaiting == 0
            && let Some(id) = self.held.take()
        {
            end_turn(&id);
        }
    }
}
