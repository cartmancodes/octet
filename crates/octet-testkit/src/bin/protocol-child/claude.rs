//! The fake Claude Code (`--print` stream-json): control requests, answers
//! to its own permission requests, and user turns, with the scripts in
//! `scenario` chosen by the prompt's text or a launch argument.
use crate::fleet;
use crate::wire::{
    claude_control_error, claude_control_success, claude_delta, claude_init, claude_permission,
    claude_result, emit, goal_reply,
};
use octet_testkit::scenario;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead},
    process, thread,
    time::Duration,
};

/// One Claude session's state.
struct ClaudeFixture {
    /// The launch arguments; some scripts are chosen by them.
    argv: Vec<String>,
    /// The session ID it reports.
    sid: &'static str,
    /// Every permission mode asked for, for `MODES`.
    modes: Vec<String>,
    /// Mode switches held back until `FLUSH` (with `HANG_MODE`).
    held: Vec<Value>,
}

pub(crate) fn run() {
    let argv: Vec<String> = env::args().skip(1).collect();
    // A forked session gets a new ID, which Claude reports with the first turn.
    let sid = if argv.iter().any(|a| a == "--fork-session") {
        "claude-forked"
    } else {
        "claude-fixture"
    };
    let mut claude = ClaudeFixture {
        argv,
        sid,
        modes: Vec::new(),
        held: Vec::new(),
    };
    for line in io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match v["type"].as_str() {
            Some("control_request") => claude.control_request(&v),
            Some("control_response") => claude.answered(&v),
            // A fleet script's turn is performed by the guard; no other turn is.
            Some("user") if !claude.fleet_turn(&v) => claude.user(&v),
            _ => {}
        }
    }
}

/// A `SessionStart` hook's two frames, which name the session `sid`.
fn start_hook(sid: &str) {
    for subtype in ["hook_started", "hook_response"] {
        emit(&json!({
            "type": "system",
            "subtype": subtype,
            "hook_name": "SessionStart:startup",
            "hook_event": "SessionStart",
            "outcome": "success",
            "exit_code": 0,
            "output": "",
            "session_id": sid,
        }));
    }
}

impl ClaudeFixture {
    fn launched_with(&self, flag: &str) -> bool {
        self.argv.iter().any(|a| a == flag)
    }

    fn control_request(&mut self, v: &Value) {
        match v["request"]["subtype"].as_str() {
            Some("initialize") => self.initialize(v),
            Some("interrupt") => emit(&claude_result(self.sid, "")),
            Some("set_permission_mode") => self.set_mode(v),
            _ => {}
        }
    }

    fn initialize(&self, v: &Value) {
        if self.launched_with(scenario::DIE_STDERR) {
            eprintln!("No conversation found with session ID: fixture");
            process::exit(1);
        }
        if self.launched_with(scenario::START_HOOK) {
            // Claude runs SessionStart hooks before it answers, and their
            // frames already carry the new session's ID.
            start_hook(self.sid);
            // The reply comes a moment later: a prompt sent on the hook's
            // ID arrives before it.
            thread::sleep(Duration::from_millis(300));
        }
        if self.launched_with(scenario::SLOW_START_HOOK) {
            // A slow hook's frames come after the reply, still before any
            // turn has saved the session they name.
            let sid = self.sid;
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(200));
                start_hook(sid);
            });
        }
        let requested = self
            .argv
            .iter()
            .position(|a| a == "--permission-mode")
            .and_then(|i| self.argv.get(i + 1))
            .map_or("default", String::as_str);
        let reported = if self.launched_with(scenario::REPORT_AUTO) {
            "auto"
        } else if self.launched_with(scenario::REPORT_PLAN) {
            "plan"
        } else {
            requested
        };
        emit(&claude_control_success(
            &v["request_id"],
            &json!({"current_permission_mode":reported,"models":[{"value":"sonnet","resolvedModel":"claude-fixture-full-id","displayName":"Fixture Sonnet","description":"Provider description"}],"commands":[{"name":"fixture-skill","description":"A fixture skill","argumentHint":"[topic]","aliases":["fs"]}]}),
        ));
    }

    fn set_mode(&mut self, v: &Value) {
        let mode = &v["request"]["mode"];
        self.modes
            .push(mode.as_str().unwrap_or("<missing>").to_owned());
        let id = &v["request_id"];
        if self.launched_with(scenario::HANG_MODE) {
            // Answer only when a `FLUSH` prompt arrives.
            self.held.push(id.clone());
        } else if self.launched_with(scenario::ODD_MODE) {
            emit(&claude_control_success(id, &json!({"mode":"plan"})));
        } else if self.launched_with(scenario::LATE_MODE) {
            // Confirm after the test's shortened mode deadline.
            let reply = claude_control_success(id, &json!({"mode":mode}));
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(2500));
                emit(&reply);
            });
        } else if self.launched_with(scenario::REJECT_MODE) {
            emit(&claude_control_error(
                id,
                "Cannot set permission mode: fixture refusal",
            ));
        } else {
            emit(&claude_control_success(id, &json!({"mode":mode})));
        }
    }

    /// Octet's answer to one of our permission requests.
    fn answered(&self, v: &Value) {
        let answer = &v["response"]["response"];
        match v.pointer("/response/request_id").and_then(Value::as_str) {
            // Octet answered a request Claude had cancelled.
            Some(scenario::CANCELLED_APPROVAL_ID) => {
                emit(&claude_delta("answered a cancelled request"));
            }
            // Each answer to an `APPROVALS_9` request, as "answered cap-N:behavior".
            Some(id) if id.starts_with(scenario::CAP_PREFIX) => {
                let reason = answer["message"]
                    .as_str()
                    .map(|reason| format!(":{reason}"))
                    .unwrap_or_default();
                let behavior = answer["behavior"].as_str().unwrap_or("?");
                emit(&claude_delta(&format!("answered {id}:{behavior}{reason}")));
            }
            // The `APPROVAL` script: echo what Octet sent, as
            // "allow:<command>" or "deny:<the reason Octet gave>".
            Some(scenario::APPROVAL_ID) => {
                let reply = format!(
                    "{}:{}",
                    answer["behavior"].as_str().unwrap_or("?"),
                    answer["updatedInput"]["command"]
                        .as_str()
                        .or(answer["message"].as_str())
                        .unwrap_or("")
                );
                emit(&claude_delta(&reply));
                emit(&claude_result(self.sid, &reply));
            }
            // The `TOOL_ASKED` script: the refusal, or a command that failed.
            Some(scenario::TOOL_ASKED_ID) => {
                let result = answer["message"].as_str().unwrap_or("exit 1");
                emit(
                    &json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_asked","content":result,"is_error":true}]}}),
                );
                emit(&claude_result(self.sid, ""));
            }
            _ => {}
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm per script")]
    fn user(&mut self, v: &Value) {
        let sid = self.sid;
        let text = v
            .pointer("/message/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        if self.launched_with(scenario::CLAUDE_UNKNOWN_MODEL) {
            refuse_model(sid, scenario::CLAUDE_UNKNOWN_MODEL);
            return;
        }
        if text == scenario::MODEL_REFUSED {
            refuse_model(sid, "claude-fixture-full-id");
            return;
        }
        match text {
            scenario::APPROVAL => {
                emit(&claude_init(sid));
                emit(&claude_permission(scenario::APPROVAL_ID));
            }
            scenario::TOOL_ASKED => {
                emit(&claude_init(sid));
                emit(
                    &json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_asked","name":"Bash","input":{"command":"false"}}]}}),
                );
                let mut ask = claude_permission(scenario::TOOL_ASKED_ID);
                ask["request"]["tool_use_id"] = json!("toolu_asked");
                emit(&ask);
            }
            scenario::APPROVAL_CANCEL => {
                emit(&claude_init(sid));
                emit(&claude_permission(scenario::CANCELLED_APPROVAL_ID));
                emit(
                    &json!({"type":"control_cancel_request","request_id":scenario::CANCELLED_APPROVAL_ID}),
                );
                // The turn stays open: an answer to it must never arrive.
            }
            scenario::APPROVALS_9 => {
                emit(&claude_init(sid));
                for n in 1..=9 {
                    emit(&claude_permission(&format!("{}{n}", scenario::CAP_PREFIX)));
                }
            }
            scenario::DELTA_BURST => {
                emit(&claude_init(sid));
                for _ in 0..200 {
                    emit(&claude_delta("x"));
                }
                emit(&claude_result(sid, ""));
            }
            scenario::DELTA_FLOOD => {
                emit(&claude_init(sid));
                let delta = "x".repeat(100);
                for _ in 0..3000 {
                    emit(&claude_delta(&delta));
                }
                emit(&claude_result(sid, ""));
            }
            scenario::TOOL_FLOOD => {
                emit(&claude_init(sid));
                for n in 0..3000 {
                    emit(
                        &json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":format!("toolu_f{n}"),"name":"Read","input":{"file":"a"}}]}}),
                    );
                }
                emit(&claude_result(sid, ""));
            }
            scenario::SUBAGENT => {
                emit(&claude_init(sid));
                emit(
                    &json!({"type":"assistant","parent_tool_use_id":null,"message":{"model":"claude-main","content":[{"type":"text","text":"MAIN"}]}}),
                );
                emit(
                    &json!({"type":"stream_event","parent_tool_use_id":"toolu_1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"SUBDELTA"}}}),
                );
                emit(
                    &json!({"type":"assistant","parent_tool_use_id":"toolu_1","message":{"model":"claude-sub","content":[{"type":"text","text":"SUBAGENT"},{"type":"tool_use","id":"toolu_2","name":"Read","input":{"file":"a"}}]}}),
                );
                emit(&claude_result(sid, ""));
            }
            scenario::ODD_SESSION => {
                emit(&claude_init(sid));
                emit(&claude_result("s\u{1b}[2Jx", ""));
            }
            // A local command (`/context`): Claude marks its reply's model `<synthetic>`.
            scenario::API_ERROR_REPLY => {
                emit(&claude_init(sid));
                emit(
                    &json!({"type":"assistant","parent_tool_use_id":null,"error":"rate_limit",
                    "message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: slow down"}]}}),
                );
                emit(&claude_result(sid, "API Error: slow down"));
            }
            scenario::SYNTHETIC => {
                emit(&claude_init(sid));
                // A local command: its output as a user message, then a
                // reply no model wrote.
                emit(
                    &json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":"<local-command-stdout>Context</local-command-stdout>"}}),
                );
                emit(
                    &json!({"type":"assistant","parent_tool_use_id":null,"message":{"model":"<synthetic>","content":[{"type":"text","text":"Context"}]}}),
                );
                emit(&claude_result(sid, "Context"));
            }
            // A result that omits is_error, as an older CLI might send.
            scenario::NO_IS_ERROR => {
                emit(&json!({"type":"result","result":"odd","session_id":sid}));
            }
            scenario::TOOL => {
                emit(&claude_init(sid));
                emit(
                    &json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}}}),
                );
                emit(
                    &json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"echo fixture"}}]}}),
                );
                emit(
                    &json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"fixture\n","is_error":false}]}}),
                );
                emit(&claude_result(sid, ""));
            }
            scenario::TOOL_FAIL => {
                emit(&claude_init(sid));
                emit(
                    &json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_9","name":"Bash","input":{"command":"false"}}]}}),
                );
                emit(
                    &json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_9","content":[{"type":"text","text":"exit 1"}],"is_error":true}]}}),
                );
                emit(&claude_result(sid, ""));
            }
            scenario::BACKGROUND | scenario::BACKGROUND_QUIET => background(sid, text),
            scenario::ERRORS => fail(sid),
            scenario::ENV_ECHO => env_echo(sid),
            _ if scenario::is_goal_prompt(text, scenario::GOAL_FAIL) => fail(sid),
            // Stay mid-turn until the driver interrupts.
            scenario::HOLD => emit(&claude_init(sid)),
            _ if scenario::is_goal_prompt(text, scenario::GOAL_HOLD) => emit(&claude_init(sid)),
            _ => {
                if text == scenario::FLUSH {
                    self.flush();
                }
                self.reply(text, v);
            }
        }
    }

    /// Performs the fleet script's turn for the user message `v`, if it has
    /// one: its reply and the turn's end, its usage-limit failure, or only the
    /// turn's start for a held turn, which stays open until interrupted, like
    /// `HOLD`.
    fn fleet_turn(&self, v: &Value) -> bool {
        let text = v
            .pointer("/message/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        let cwd = env::current_dir().unwrap();
        let Some(scripted) = fleet::turn(text, &cwd, self.launched_with("--resume")) else {
            return false;
        };
        if scripted.fail {
            emit(&claude_init(self.sid));
            emit(
                &json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Claude AI usage limit reached"],"session_id":self.sid,"total_cost_usd":0.0}),
            );
        } else if scripted.hold {
            emit(&claude_init(self.sid));
        } else {
            self.say(&scripted.reply);
            if scripted.exit_after {
                process::exit(0);
            }
        }
        true
    }

    /// Answers the held mode switches: the first succeeds, the rest are refused.
    fn flush(&mut self) {
        for (index, id) in self.held.drain(..).enumerate() {
            emit(&if index == 0 {
                claude_control_success(&id, &json!({"mode":self.modes[0]}))
            } else {
                claude_control_error(&id, "fixture refusal")
            });
        }
    }

    /// A prompt with no script of its own: its reply, streamed and whole.
    fn reply(&self, text: &str, v: &Value) {
        // Image blocks are echoed as "image:<media type>:<base64 length>".
        let images: Vec<String> = v
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "image")
            .map(|block| {
                let source = &block["source"];
                let length = source["data"].as_str().map_or(0, str::len);
                format!(
                    "image:{}:{length}",
                    source["media_type"].as_str().unwrap_or("")
                )
            })
            .collect();
        let reply = if !images.is_empty() {
            images.join(",")
        } else if text == scenario::ARGV {
            self.argv.join(" ")
        } else if text == "/compact" {
            "Compacted".to_owned()
        } else if text == scenario::MODES {
            self.modes.join(",")
        } else if let Some(reply) = goal_reply(text) {
            reply.to_owned()
        } else {
            scenario::CLAUDE_REPLY.to_owned()
        };
        self.say(&reply);
    }

    /// The turn's reply `reply`: the session announced, the text streamed and
    /// whole, and the turn's end.
    fn say(&self, reply: &str) {
        emit(&claude_init(self.sid));
        emit(&claude_delta(reply));
        emit(&json!({"type":"assistant","message":{"content":[{"type":"text","text":reply}]}}));
        emit(&claude_result(self.sid, reply));
    }
}

/// A turn that leaves a background task running, as Claude Code 2.1.289
/// reports it: when the task ends after the turn, Claude says so and, for
/// [`scenario::BACKGROUND`] (not its quiet form), starts a turn of its own
/// with a fresh `init`.
fn background(sid: &str, script: &str) {
    let follow = script == scenario::BACKGROUND;
    let tasks = |running: bool| {
        let task = json!({"task_id":"bg1","task_type":"local_bash","description":"sleep"});
        let tasks = if running { vec![task] } else { Vec::new() };
        json!({"type":"system","subtype":"background_tasks_changed","tasks":tasks,"session_id":sid})
    };
    emit(&claude_init(sid));
    emit(&tasks(true));
    emit(&claude_delta("waiting"));
    emit(&claude_result(sid, "waiting"));
    thread::sleep(Duration::from_millis(300));
    emit(&tasks(false));
    emit(
        &json!({"type":"system","subtype":"task_notification","task_id":"bg1","status":"completed","session_id":sid}),
    );
    if follow {
        emit(&claude_init(sid));
        emit(&claude_delta(scenario::BACKGROUND_REPLY));
        emit(&claude_result(sid, scenario::BACKGROUND_REPLY));
    }
}

/// The [`scenario::ENV_ECHO`] turn. Variables are found by their prefix,
/// so this fixture names no credential.
fn env_echo(sid: &str) {
    let mut vars: Vec<(String, String)> = env::vars_os()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .filter(|(name, _)| name.starts_with("ANTHROPIC_") || name.starts_with("CLAUDE_CODE_"))
        .collect();
    vars.sort();
    let lines: Vec<String> = vars
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let text = lines.join("\n");
    emit(&claude_init(sid));
    emit(
        &json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_env","name":"Bash","input":{"command":"env"}}]}}),
    );
    emit(
        &json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_env","content":text,"is_error":false}]}}),
    );
    // The cuts fall 7 and 20 bytes into the value of the first line that
    // holds an Anthropic key (else the first line's), on a character.
    let line = vars
        .iter()
        .position(|(_, value)| value.starts_with("sk-ant-"))
        .unwrap_or(0);
    let start = lines[..line]
        .iter()
        .map(|text| text.len() + 1)
        .sum::<usize>()
        + vars.get(line).map_or(0, |(name, _)| name.len() + 1);
    let cut = |offset: usize| {
        let mut at = (start + offset).min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let (first, second) = (cut(7), cut(20));
    for delta in [&text[..first], &text[first..second], &text[second..]] {
        emit(&claude_delta(delta));
    }
    emit(&json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}}));
    emit(&claude_result(sid, ""));
}

/// A turn Claude refuses for its model, as Claude Code 2.1 does: `init`
/// names the model, the reply is an API error message, then a failed result.
fn refuse_model(sid: &str, model: &str) {
    let refusal = format!(
        "There's an issue with the selected model ({model}). It may not exist or you may \
         not have access to it. Run /model to pick a different model."
    );
    emit(&json!({"type":"system","subtype":"init","session_id":sid,"model":model}));
    emit(
        &json!({"type":"assistant","parent_tool_use_id":null,"session_id":sid,
        "error":"model_not_found","message":{"model":"<synthetic>","role":"assistant",
        "content":[{"type":"text","text":refusal}]}}),
    );
    emit(
        &json!({"type":"result","subtype":"success","is_error":true,"result":refusal,
        "session_id":sid,"total_cost_usd":0.0}),
    );
}

/// A failed result with error details.
fn fail(sid: &str) {
    emit(
        &json!({"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Fixture failure detail"],"session_id":sid,"total_cost_usd":0.0}),
    );
}
