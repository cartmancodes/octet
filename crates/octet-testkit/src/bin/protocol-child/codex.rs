//! The fake Codex app server: `thread/*`, `turn/*`, `model/list` and `skills/list`, with
//! the scripts in `scenario` chosen by the turn's text or the thread's model.
use crate::fleet;
use crate::wire::{codex_delta, codex_turn_completed, emit, goal_reply};
use octet_testkit::scenario;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead},
    process,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// One Codex session's state.
#[derive(Default)]
struct CodexFixture {
    /// Turns started so far, naming each `turn-N`.
    turn: u64,
    /// The running (or last) turn.
    active: String,
    /// `DIE_ON_INTERRUPT`: exit when asked to stop the turn, as a vendor
    /// that ignores the interrupt is eventually stopped.
    dies_on_interrupt: bool,
    /// `IGNORE_INTERRUPT`: acknowledge interrupts but never end the turn.
    ignores_interrupt: bool,
    /// What the last `thread/*` request asked for, for `PARAMS`.
    thread_params: Value,
    /// The thread was opened with `thread/resume`, which fleet turns log.
    resumed: bool,
    /// The effort the thread runs at: a turn's `effort` or a settings
    /// update's, kept for the turns and compactions after it.
    effort: Value,
    /// A settings update is not answered yet: a compaction sent before its
    /// reply is refused, so a test sees the order Octet sends them in.
    settings_pending: Arc<AtomicBool>,
    /// The goal's turns so far, for the `GOAL_STALL_*` scripts.
    stall_turns: u32,
}

pub(crate) fn run() {
    let mut codex = CodexFixture::default();
    for line in io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match v["method"].as_str() {
            Some("model/list") => model_list(&v),
            Some("skills/list") => emit(
                &json!({"id":v["id"],"result":{"data":[{"cwd":".","errors":[],"skills":[{"name":"fixture-codex-skill","description":"A Codex fixture skill","enabled":true,"path":"/tmp/fixture-codex-skill/SKILL.md","scope":"user"}]}]}}),
            ),
            Some("initialize") => emit(&json!({"id":v["id"],"result":{}})),
            Some("config/read") => {
                let effort = configured_effort(&v["params"]["cwd"]);
                if workspace_has(&v["params"]["cwd"], "config-slow") {
                    // The answer comes after a prompt sent at ready would.
                    thread::sleep(Duration::from_millis(300));
                }
                emit(&json!({"id":v["id"],"result":{"config":{"model_reasoning_effort":effort}}}));
            }
            Some("thread/start" | "thread/resume" | "thread/fork") => codex.open_thread(&v),
            Some("thread/compact/start") => codex.compact(&v),
            Some("thread/settings/update") => codex.update_settings(&v),
            Some("turn/start") => codex.start_turn(&v),
            Some("turn/steer") => codex.steer(&v),
            Some("turn/interrupt") => codex.interrupt(&v),
            None => codex.answer(&v),
            _ => {}
        }
    }
}

/// The `model_reasoning_effort` of the fake's config: the text of
/// `config-effort` in the working directory `cwd`, or none.
fn configured_effort(cwd: &Value) -> Value {
    workspace_file(cwd, "config-effort").map_or(Value::Null, |effort| json!(effort))
}

/// The trimmed text of the file `name` in the working directory `cwd`.
fn workspace_file(cwd: &Value, name: &str) -> Option<String> {
    let cwd = cwd.as_str()?;
    let text = std::fs::read_to_string(std::path::Path::new(cwd).join(name)).ok()?;
    Some(text.trim().to_owned())
}

/// Whether the working directory `cwd` holds a file `name`.
fn workspace_has(cwd: &Value, name: &str) -> bool {
    cwd.as_str()
        .is_some_and(|cwd| std::path::Path::new(cwd).join(name).exists())
}

/// Two catalog pages: `picker-fixture` (default effort `medium`), then `picker-other`, and
/// on the second the hidden `CODEX_HIDDEN_MODEL` when hidden models are asked for.
fn model_list(v: &Value) {
    if v["params"]["cursor"].as_str() == Some("page-two") {
        let mut data = vec![
            json!({"id":"picker-other","model":"other-full-id","displayName":"Other Model","description":"Second page","hidden":false}),
        ];
        if v["params"]["includeHidden"] == true {
            data.push(json!({"id":scenario::CODEX_HIDDEN_MODEL,"model":scenario::CODEX_HIDDEN_MODEL,"displayName":"Hidden Model","description":"Not in the picker","hidden":true,"defaultReasoningEffort":"low"}));
        }
        emit(&json!({"id":v["id"],"result":{"data":data,"nextCursor":null}}));
    } else {
        emit(
            &json!({"id":v["id"],"result":{"data":[{"id":"picker-fixture","model":"fixture","displayName":"Fixture Model","description":"Runtime metadata","defaultReasoningEffort":"medium","hidden":false}],"nextCursor":"page-two"}}),
        );
    }
}

impl CodexFixture {
    /// Opens, resumes or forks the thread, echoing the policy as Codex does.
    fn open_thread(&mut self, v: &Value) {
        let p = &v["params"];
        if p["model"] == scenario::REFUSE_THREAD {
            emit(
                &json!({"id":v["id"],"error":{"code":-32600,"message":"no rollout found for thread id fixture"}}),
            );
            return;
        }
        self.resumed = v["method"] == "thread/resume";
        self.thread_params = p.clone();
        self.thread_params["method"] = v["method"].clone();
        // "report-stricter" simulates a managed requirement that overrides
        // what the client asked for.
        let (sandbox, policy, reviewer) = if p["model"] == scenario::REPORT_STRICTER {
            (json!("workspace-write"), json!("untrusted"), json!("user"))
        } else {
            (
                p["sandbox"].clone(),
                p["approvalPolicy"].clone(),
                p["approvalsReviewer"].clone(),
            )
        };
        let sandbox = match sandbox.as_str() {
            Some("workspace-write") => json!({"type":"workspaceWrite"}),
            Some("danger-full-access") => json!({"type":"dangerFullAccess"}),
            Some("read-only") => json!({"type":"readOnly"}),
            _ => sandbox,
        };
        // A fork opens a new thread; the turns that follow still run on the
        // fixture thread, which is all the fork tests need.
        let thread = if v["method"] == "thread/fork" {
            "forked-thread"
        } else {
            "fixture-thread"
        };
        // A new thread takes the configured effort, and Codex reports it.
        let effort = configured_effort(&p["cwd"]);
        self.effort = effort.clone();
        // Codex opens a thread on a model it cannot use, and names it.
        // With no model asked for, a `config-model` file in the workspace is
        // the model Codex's config names.
        let configured = p["model"]
            .is_null()
            .then(|| workspace_file(&p["cwd"], "config-model"))
            .flatten();
        let model = if p["model"] == scenario::CODEX_UNSUPPORTED_MODEL {
            scenario::CODEX_UNSUPPORTED_MODEL.to_owned()
        } else {
            configured.unwrap_or_else(|| "fixture".to_owned())
        };
        emit(
            &json!({"id":v["id"],"result":{"thread":{"id":thread},"model":model,"sandbox":sandbox,"approvalPolicy":policy,"approvalsReviewer":reviewer,"reasoningEffort":effort}}),
        );
    }

    fn next_turn(&mut self) {
        self.turn += 1;
        self.active = format!("turn-{}", self.turn);
    }

    /// Sets the effort for the thread's next turns, as Codex does.
    /// The reply comes after a pause, from another thread, so a request sent
    /// before it can be seen. With a `settings-hold` file in the workspace it
    /// waits instead until a `settings-go` file is there too.
    fn update_settings(&mut self, v: &Value) {
        if self.thread_params["model"] == scenario::REFUSE_SETTINGS {
            emit(&json!({"id":v["id"],"error":{"code":-32601,"message":"method not found"}}));
            return;
        }
        if let Some(effort) = v["params"].get("effort") {
            self.effort = effort.clone();
        }
        self.settings_pending.store(true, Ordering::SeqCst);
        let pending = Arc::clone(&self.settings_pending);
        let id = v["id"].clone();
        let cwd = self.thread_params["cwd"].clone();
        let hold = workspace_has(&cwd, "settings-hold");
        thread::spawn(move || {
            if hold {
                for _ in 0..1000 {
                    if workspace_has(&cwd, "settings-go") {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            } else {
                thread::sleep(Duration::from_millis(300));
            }
            pending.store(false, Ordering::SeqCst);
            emit(&json!({"id":id,"result":{}}));
        });
    }

    /// Whether the thread runs at the effort the model refuses.
    fn refused_effort(&self) -> bool {
        self.effort == scenario::CODEX_REFUSED_EFFORT
    }

    /// Codex runs compaction as a turn on the thread, at its effort.
    fn compact(&mut self, v: &Value) {
        if self.settings_pending.load(Ordering::SeqCst) {
            emit(
                &json!({"id":v["id"],"error":{"code":-32600,"message":"compaction sent before the settings reply"}}),
            );
            return;
        }
        if self.thread_params["model"] == scenario::REFUSE_COMPACT {
            emit(&json!({"id":v["id"],"error":{"code":-32600,"message":"compaction refused"}}));
            return;
        }
        self.next_turn();
        let active = &self.active;
        emit(&json!({"id":v["id"],"result":{}}));
        emit(
            &json!({"method":"turn/started","params":{"threadId":"fixture-thread","turn":{"id":active}}}),
        );
        if self.refused_effort() {
            refuse_effort(active, "Error running remote compact task: ");
            return;
        }
        emit(
            &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"compact","type":"contextCompaction"}}}),
        );
        emit(&codex_turn_completed(active, "completed"));
    }

    fn start_turn(&mut self, v: &Value) {
        self.next_turn();
        if let Some(effort) = v["params"].get("effort") {
            self.effort = effort.clone();
        }
        let text = v
            .pointer("/params/input/0/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        if text == scenario::REFUSE_START {
            // Refuse the turn after a pause, so Octet can hold a steer.
            thread::sleep(Duration::from_millis(400));
            emit(&json!({"id":v["id"],"error":{"code":-32600,"message":"turn refused"}}));
            return;
        }
        emit(&json!({"id":v["id"],"result":{"turn":{"id":self.active}}}));
        if text == scenario::LATE_START {
            // Name the turn late, so Octet holds steers and cancels.
            thread::sleep(Duration::from_millis(400));
        }
        emit(
            &json!({"method":"turn/started","params":{"threadId":"fixture-thread","turn":{"id":self.active}}}),
        );
        if self.thread_params["model"] == scenario::CODEX_UNSUPPORTED_MODEL {
            refuse_model(&self.active, scenario::CODEX_UNSUPPORTED_MODEL);
            return;
        }
        if self.refused_effort() {
            refuse_effort(&self.active, "");
            return;
        }
        if !self.fleet_turn(text) {
            self.stall_tools(text);
            self.turn_script(text, v);
        }
    }

    /// Performs the fleet script's turn for `text`, if it has one: its reply
    /// and the turn's end, its usage-limit failure, or no end at all for a
    /// held turn, which stays open until interrupted, like `HOLD`.
    fn fleet_turn(&self, text: &str) -> bool {
        let cwd = std::env::current_dir().unwrap();
        let Some(scripted) = fleet::turn(text, &cwd, self.resumed) else {
            return false;
        };
        if scripted.fail {
            fail(&self.active);
        } else if !scripted.hold {
            fleet_reply(&self.active, &scripted.reply);
            if scripted.exit_after {
                process::exit(0);
            }
        }
        true
    }

    /// The tool calls of a stalling goal's turn, before its reply.
    fn stall_tools(&mut self, text: &str) {
        let active = &self.active;
        let frame = |method: &str, item: Value| {
            emit(
                &json!({"method":method,"params":{"threadId":"fixture-thread","turnId":active,"item":item}}),
            );
        };
        // A goal's turns are counted from its first prompt.
        if text.contains("Begin the objective.") {
            self.stall_turns = 0;
        }
        self.stall_turns += 1;
        if scenario::is_goal_prompt(text, scenario::GOAL_STALL_TOOL) && self.stall_turns == 2 {
            frame(
                "item/completed",
                json!({"id":"cmd-s","type":"commandExecution","command":"false","status":"failed","exitCode":1}),
            );
        }
        if scenario::is_goal_prompt(text, scenario::GOAL_STALL_UNSHOWN) {
            let item = match self.stall_turns {
                2 => json!({"id":"i","type":"webSearch","query":"octet"}),
                3 => json!({"id":"i","type":"imageView","path":"/tmp/a.png"}),
                4 => {
                    json!({"id":"i","type":"dynamicToolCall","tool":"t","arguments":{},"status":"completed"})
                }
                5 => {
                    json!({"id":"i","type":"collabAgentToolCall","tool":"spawnAgent","status":"completed","senderThreadId":"fixture-thread","receiverThreadIds":[],"agentsStates":{}})
                }
                _ => Value::Null,
            };
            if !item.is_null() {
                frame("item/started", item.clone());
                frame("item/completed", item);
            }
        }
        if scenario::is_goal_prompt(text, scenario::GOAL_STALL_DECLINED) {
            // Two calls at once, as Codex 0.180.0 sends each: it fails the call
            // once Octet has declined its server's request, which names no item.
            let call = |n: u8, status: &str, error: Value| json!({"id":format!("mcp-{n}"),"type":"mcpToolCall","server":"cua_repl","tool":"js","status":status,"error":error});
            for n in 1..=2 {
                frame("item/started", call(n, "inProgress", Value::Null));
            }
            for n in 1..=2 {
                emit(
                    &json!({"id":format!("elicit-{n}"),"method":"mcpServer/elicitation/request","params":{"threadId":"fixture-thread","turnId":active,"serverName":"cua_repl","mode":"form","message":"Allow?","requestedSchema":{"type":"object","properties":{}}}}),
                );
            }
            for n in 1..=2 {
                let error = json!({"message":"user rejected MCP tool call"});
                frame("item/completed", call(n, "failed", error));
            }
            // And a command that Codex's own review declined.
            frame(
                "item/completed",
                json!({"id":"cmd-d","type":"commandExecution","command":"rm x","status":"declined"}),
            );
        }
    }

    /// An MCP call that completes though Octet declined its server's request;
    /// `then_failed` adds a call to that server that asks nothing and fails.
    fn mcp_declined_done(&self, then_failed: bool) {
        let active = &self.active;
        let call = |id: &str, status: &str| {
            let method = if status == "inProgress" {
                "item/started"
            } else {
                "item/completed"
            };
            emit(
                &json!({"method":method,"params":{"threadId":"fixture-thread","turnId":active,"item":{"id":id,"type":"mcpToolCall","server":"fx","tool":"js","arguments":{},"status":status}}}),
            );
        };
        call("mcp-1", "inProgress");
        emit(
            &json!({"id":"elicit-1","method":"mcpServer/elicitation/request","params":{"threadId":"fixture-thread","turnId":active,"serverName":"fx","mode":"form","message":"Allow?","requestedSchema":{"type":"object","properties":{}}}}),
        );
        call("mcp-1", "completed");
        if then_failed {
            call("mcp-2", "inProgress");
            call("mcp-2", "failed");
        }
        emit(&codex_turn_completed(active, "completed"));
    }

    /// What the turn does, chosen by its text.
    fn turn_script(&mut self, text: &str, v: &Value) {
        let active = self.active.clone();
        let done = || emit(&codex_turn_completed(&active, "completed"));
        match text {
            scenario::HOLD_MARKED => {
                emit(&codex_delta("fixture-thread", &active, "marker", "named"));
            }
            scenario::HOLD | scenario::LATE_START => {}
            _ if scenario::is_goal_prompt(text, scenario::GOAL_HOLD) => {}
            scenario::DIE_ON_INTERRUPT => self.dies_on_interrupt = true,
            scenario::IGNORE_INTERRUPT => self.ignores_interrupt = true,
            scenario::ODD_STRINGS => {
                let method = format!("x/{}", "y".repeat(100_000));
                emit(&json!({"id":"srv-1","method":method,"params":{}}));
                emit(&codex_turn_completed(&active, &"z".repeat(100_000)));
            }
            scenario::APPROVALS_9 => {
                for n in 1..=9 {
                    emit(
                        &json!({"id":format!("{}{n}", scenario::CAP_PREFIX),"method":"item/commandExecution/requestApproval","params":{"threadId":"fixture-thread","turnId":active,"command":"echo fixture"}}),
                    );
                }
            }
            scenario::APPROVAL => emit(
                &json!({"id":"permission","method":"item/commandExecution/requestApproval","params":{"threadId":"fixture-thread","turnId":active,"command":"echo fixture"}}),
            ),
            scenario::MESSAGES => {
                emit(&codex_delta("fixture-thread", &active, "m1", "Fir"));
                emit(&codex_delta("fixture-thread", &active, "m1", "st."));
                emit(
                    &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"m1","type":"agentMessage","text":"First."}}}),
                );
                emit(
                    &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"m2","type":"agentMessage","text":"Second."}}}),
                );
                emit(
                    &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"cmd-1","type":"commandExecution","command":"true","status":"completed","exitCode":0}}}),
                );
                emit(&codex_delta("fixture-thread", &active, "m3", "Third."));
                done();
            }
            scenario::TOOL_FAIL => {
                emit(
                    &json!({"method":"item/started","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"cmd-9","type":"commandExecution","command":"false","status":"inProgress"}}}),
                );
                emit(
                    &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"cmd-9","type":"commandExecution","command":"false","status":"failed","exitCode":1,"aggregatedOutput":"boom"}}}),
                );
                done();
            }
            scenario::FILE_APPROVAL => {
                emit(
                    &json!({"method":"item/started","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"fc-1","type":"fileChange","status":"inProgress","changes":[{"path":"a.rs","kind":"update","diff":""},{"path":"b.rs","kind":"add","diff":""}]}}}),
                );
                emit(
                    &json!({"id":"permission","method":"item/fileChange/requestApproval","params":{"threadId":"fixture-thread","turnId":active,"itemId":"fc-1"}}),
                );
            }
            scenario::BIGTOOL | scenario::BIGTOOL_ESCAPED => {
                // One completed command whose output is far larger than the event queue.
                let output = big_output(text == scenario::BIGTOOL_ESCAPED);
                emit(
                    &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"cmd","type":"commandExecution","command":"cat big","status":"completed","exitCode":0,"aggregatedOutput":output}}}),
                );
                done();
            }
            scenario::CHATTER => {
                // The turn goes silent while another thread keeps talking.
                for _ in 0..8 {
                    thread::sleep(Duration::from_millis(300));
                    emit(&codex_delta("other-thread", "other", "x", "."));
                }
            }
            scenario::MCP_DECLINED_DONE => self.mcp_declined_done(false),
            scenario::MCP_DECLINED_DONE_THEN_FAILED => self.mcp_declined_done(true),
            scenario::FAIL => fail(&active),
            scenario::MODEL_REFUSED => refuse_model(
                &active,
                self.thread_params["model"].as_str().unwrap_or("fixture"),
            ),
            _ if scenario::is_goal_prompt(text, scenario::GOAL_FAIL) => fail(&active),
            scenario::FAIL_NESTED => emit(
                &json!({"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":active,"status":"failed","error":{"codexErrorInfo":"other","message":"{\"type\":\"error\",\"status\":400,\"error\":{\"type\":\"invalid_request_error\",\"message\":\"The model is not supported.\"}}"}}}}),
            ),
            scenario::SLOW => {
                // Stays active longer than a short idle limit, never silent for long.
                for _ in 0..8 {
                    thread::sleep(Duration::from_millis(300));
                    emit(&codex_delta("fixture-thread", &active, "slow", "."));
                }
                done();
            }
            scenario::PARAMS => {
                let echo = json!({"thread":self.thread_params,"turn":v["params"]}).to_string();
                emit(&codex_delta("fixture-thread", &active, "params", &echo));
                done();
            }
            scenario::SKILLS_CHANGED => {
                emit(&json!({"method":"skills/changed","params":{}}));
                reply(&active, text, v);
            }
            _ => reply(&active, text, v),
        }
    }

    /// Steering adds to the running turn; a stale turn ID, or the text
    /// "reject", is refused.
    fn steer(&self, v: &Value) {
        let text = v
            .pointer("/params/input/0/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        if v["params"]["expectedTurnId"] == self.active.as_str() && text != "reject" {
            emit(&codex_delta(
                "fixture-thread",
                &self.active,
                "steer",
                &format!("steered:{text}"),
            ));
            emit(&json!({"id":v["id"],"result":{"turnId":self.active}}));
        } else {
            emit(
                &json!({"id":v["id"],"error":{"code":-32600,"message":"no active turn to steer"}}),
            );
        }
    }

    fn interrupt(&self, v: &Value) {
        if self.dies_on_interrupt {
            process::exit(3);
        }
        if !self.ignores_interrupt {
            emit(&codex_turn_completed(&self.active, "interrupted"));
        }
        emit(&json!({"id":v["id"],"result":{}}));
    }

    /// Octet's answer to one of our approval requests, echoed as text.
    fn answer(&self, v: &Value) {
        let decision = v["result"]["decision"].as_str();
        match v["id"].as_str() {
            // Each answer to an `APPROVALS_9` request, as "answered cap-N:decision".
            Some(id) if id.starts_with(scenario::CAP_PREFIX) => {
                let reply = format!("answered {id}:{}", decision.unwrap_or("?"));
                emit(&codex_delta("fixture-thread", &self.active, "cap", &reply));
            }
            Some("permission") => {
                let reply = decision.unwrap_or("bad response");
                emit(&codex_delta(
                    "fixture-thread",
                    &self.active,
                    "answer",
                    reply,
                ));
                emit(&codex_turn_completed(&self.active, "completed"));
            }
            _ => {}
        }
    }
}

/// About 6 MiB of command output: one run of letters, or lines with quotes
/// in them, which the frame carries escaped.
fn big_output(lines: bool) -> String {
    if lines {
        // 32 bytes a line, 35 once escaped: about 6.6 MiB in the frame.
        "a line of \"quoted\" output here.\n".repeat(6 * 1024 * 1024 / 32)
    } else {
        "x".repeat(6 * 1024 * 1024)
    }
}

/// A failed turn: Codex cannot use `model`.
fn refuse_model(active: &str, model: &str) {
    let message =
        format!("The '{model}' model is not supported when using Codex with a ChatGPT account.");
    emit(
        &json!({"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":active,"status":"failed","error":{"additionalDetails":null,"codexErrorInfo":"other","message":message}}}}),
    );
}

/// A failed turn or compaction (its message after `prefix`): the model
/// refuses the thread's effort, which Codex keeps.
fn refuse_effort(active: &str, prefix: &str) {
    let level = scenario::CODEX_REFUSED_EFFORT;
    let message =
        format!("{prefix}Unsupported value: '{level}' is not supported with the 'fixture' model.");
    emit(
        &json!({"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":active,"status":"failed","error":{"additionalDetails":null,"codexErrorInfo":"other","message":message}}}}),
    );
}

/// A failed turn: the usage limit.
fn fail(active: &str) {
    emit(
        &json!({"method":"turn/completed","params":{"threadId":"fixture-thread","turn":{"id":active,"status":"failed","error":{"additionalDetails":null,"codexErrorInfo":"usageLimitExceeded","message":"You've hit your usage limit."}}}}),
    );
}

/// A prompt with no script: chatter for another thread (which must not
/// show), then the reply, its completion, usage and the turn's end.
fn reply(active: &str, text: &str, v: &Value) {
    emit(&codex_delta(
        "other-thread",
        active,
        "wrong",
        "MUST NOT DISPLAY",
    ));
    // Image inputs are echoed so tests can check what was sent.
    let images: Vec<&str> = v
        .pointer("/params/input")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item["type"] == "localImage")
        .filter_map(|item| item["path"].as_str())
        .collect();
    let reply = if images.is_empty() {
        goal_reply(text).unwrap_or(scenario::CODEX_REPLY).to_owned()
    } else {
        format!("images:{}", images.join(","))
    };
    emit(&codex_delta("fixture-thread", active, "msg", &reply));
    emit(
        &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"msg","type":"agentMessage","text":reply}}}),
    );
    emit(
        &json!({"method":"thread/tokenUsage/updated","params":{"threadId":"fixture-thread","tokenUsage":{"total":{"totalTokens":42}}}}),
    );
    emit(&codex_turn_completed(active, "completed"));
}

/// A fleet turn's reply, as the agent's message, and the turn's completion.
fn fleet_reply(active: &str, reply: &str) {
    emit(&codex_delta("fixture-thread", active, "msg", reply));
    emit(
        &json!({"method":"item/completed","params":{"threadId":"fixture-thread","turnId":active,"item":{"id":"msg","type":"agentMessage","text":reply}}}),
    );
    emit(&codex_turn_completed(active, "completed"));
}
