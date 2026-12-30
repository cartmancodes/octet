//! What the Agent Client Protocol providers share: the JSON-RPC frames
//! Octet sends, the replies to permission and stray requests, the live mode
//! switches awaiting a reply, the reading of a session's options and a tool
//! call, the permission dialog's contents, and the inline image blocks of a
//! prompt.
use super::{
    ApprovalSummary, DriverError, EVENT_BYTES, Event, ImageAttachment, Mode, ModelInfo, Outcome,
    SkillInfo, ToolCall, ToolPhase,
    activity::one_line,
    check_inline, limited,
    protocol::{Core, Phase},
    short, valid_identifier,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
};
use tokio::time::Instant;

/// The most models one catalog keeps.
const MAX_MODELS: usize = 256;
/// The most levels one model's level option keeps.
const MAX_LEVELS: usize = 32;
/// The most timed-out mode switches kept in case the vendor confirms them
/// late; while that many wait, another switch is refused.
const MAX_LATE_SWITCHES: usize = 8;

/// A JSON-RPC request: `method` with `params`, answered under `id`.
pub(super) fn request(id: u64, method: &str, params: Value) -> Value {
    let mut frame = json!({"jsonrpc": "2.0", "id": id, "method": method});
    frame["params"] = params;
    frame
}

/// Octet's own requests that have no reply yet, numbered from 1 on the wire,
/// each with what its reply answers (`K`).
pub(super) struct Requests<K> {
    /// The wire ID of the last request sent.
    last: u64,
    /// The requests awaiting a reply, by wire ID.
    waiting: HashMap<u64, K>,
}

impl<K> Default for Requests<K> {
    fn default() -> Self {
        Self {
            last: 0,
            waiting: HashMap::new(),
        }
    }
}

impl<K: Send> Requests<K> {
    /// Sends `method` with `params` as the next request, remembering that its
    /// reply answers `kind`.
    pub(super) async fn send(
        &mut self,
        core: &Core,
        kind: K,
        method: &str,
        params: Value,
    ) -> Result<(), DriverError> {
        self.last += 1;
        self.waiting.insert(self.last, kind);
        core.send(request(self.last, method, params)).await
    }

    /// The wire ID of the last request sent.
    pub(super) fn last_id(&self) -> u64 {
        self.last
    }

    /// What the reply `v` answers, no longer waiting; `None` for a reply
    /// nothing waits for (a repeated one), which is ignored.
    ///
    /// # Errors
    ///
    /// While `connecting`, a reply to a request not yet sent: the handshake
    /// is out of order.
    pub(super) fn answered(
        &mut self,
        v: &Value,
        connecting: bool,
    ) -> Result<Option<K>, DriverError> {
        let id = v["id"].as_u64();
        let kind = id.and_then(|id| self.waiting.remove(&id));
        if kind.is_none() && connecting && id.is_some_and(|id| id > self.last) {
            return Err("Unexpected protocol initialization order".into());
        }
        Ok(kind)
    }
}

/// Whether `frame` is for `session`, or names no session: only such frames
/// show the turn is alive.
pub(super) fn for_session(frame: &Value, session: &str) -> bool {
    frame
        .pointer("/params/sessionId")
        .and_then(Value::as_str)
        .is_none_or(|id| id == session)
}

/// Whether `frame` names `session`, the one Octet opened (none yet when it is
/// empty).
pub(super) fn names_session(frame: &Value, session: &str) -> bool {
    !session.is_empty()
        && frame.pointer("/params/sessionId").and_then(Value::as_str) == Some(session)
}

/// The most tool calls a turn's [`Shown`] remembers; past it, a call not
/// remembered is shown whatever it repeats.
const MAX_SHOWN: usize = 256;

/// What each tool call of the turn last showed, so a frame that changes
/// nothing shown is not shown again: Antigravity repeats a call's running
/// state when it is announced, when it waits for permission and when it
/// starts. Only a digest of each call is kept.
#[derive(Default)]
pub(super) struct Shown(HashMap<String, u64>);

impl Shown {
    /// Whether `call` shows something its ID's last call did not (always,
    /// for a call without an ID); it is then remembered as shown. Only the
    /// detail's preview is shown, so only it counts: what it shows, and
    /// whether it is cut.
    pub(super) fn changed(&mut self, call: &ToolCall) -> bool {
        use std::hash::{Hash, Hasher};
        if call.id.is_empty() {
            return true;
        }
        let preview = &call.detail[..call.detail.floor_char_boundary(EVENT_BYTES)];
        let cut = preview.len() < call.detail.len();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (&call.name, &call.target, call.phase.as_str(), preview, cut).hash(&mut hasher);
        let digest = hasher.finish();
        match self.0.get_mut(&call.id) {
            Some(last) if *last == digest => false,
            Some(last) => {
                *last = digest;
                true
            }
            None => {
                if self.0.len() < MAX_SHOWN {
                    self.0.insert(call.id.clone(), digest);
                }
                true
            }
        }
    }

    /// Forgets every call: a turn starts or ends.
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// A tool call's `status` as its phase: `completed` is done, `failed`
/// failed, anything else running.
pub(super) fn tool_phase(status: &Value) -> ToolPhase {
    match status.as_str() {
        Some("completed") => ToolPhase::Done,
        Some("failed") => ToolPhase::Failed,
        _ => ToolPhase::Running,
    }
}

/// Ends the running turn with the prompt's reply `v`: an error reply fails
/// it with its message; otherwise its token count is reported, then its stop
/// reason ends it (`end_turn` is interrupted when `cancel_sent`, since the
/// vendor ends a cancelled prompt with it too). A turn that would complete
/// fails instead with `refusal`, the vendor's refusal sent as its reply.
pub(super) fn end_prompt(
    core: &mut Core,
    v: &Value,
    cancel_sent: bool,
    refusal: Option<String>,
) -> Result<(), DriverError> {
    if let Some(error) = v.get("error") {
        return core.finish_turn(Outcome::Failed, Some(error_text(error)));
    }
    let result = &v["result"];
    if let Some(total) = result.pointer("/usage/totalTokens").and_then(Value::as_u64) {
        core.emit(Event::Usage(format!("{total} tokens")))?;
    }
    let (outcome, reason) = match result["stopReason"].as_str().unwrap_or("unknown") {
        "end_turn" if cancel_sent => (Outcome::Interrupted, None),
        "end_turn" if refusal.is_some() => (Outcome::Failed, refusal),
        "end_turn" => (Outcome::Completed, None),
        "cancelled" => (Outcome::Interrupted, None),
        other => (Outcome::Other(short(other)), None),
    };
    core.finish_turn(outcome, reason)
}

/// Whether the moment `wait` holds has come; it is cleared then.
pub(super) fn passed(wait: &mut Option<Instant>) -> bool {
    wait.take_if(|at| *at <= Instant::now()).is_some()
}

/// What Octet knows of the current model's levels (opencode's `effort`
/// option, Antigravity's `thought_level`).
#[derive(Default)]
pub(super) enum Levels {
    /// Nothing yet: no options reported since the model changed.
    #[default]
    Unknown,
    /// The vendor reported options without the level one: the model has no
    /// levels.
    Absent,
    /// The model's level option.
    Listed(LevelOption),
}

/// The current model's level option, as the vendor last reported it.
pub(super) struct LevelOption {
    /// The model's levels, in the vendor's order, bounded.
    pub(super) values: Vec<String>,
    /// The level in force.
    pub(super) current: Option<String>,
    /// The level the model had when it was first reported in this session:
    /// what `/effort default` goes back to.
    pub(super) default: Option<String>,
}

impl Levels {
    /// What `/effort` alone says: the level in force and the levels on offer
    /// for `model` (as the provider names it, `Antigravity's model X`), with
    /// `set` the level Octet asked for. `None` until the vendor reports its
    /// options.
    pub(super) fn summary(&self, model: &str, set: Option<&str>) -> Option<String> {
        let option = match self {
            Levels::Unknown => return None,
            Levels::Absent => None,
            Levels::Listed(option) => Some(option),
        };
        let Some((option, (last, rest))) =
            option.and_then(|option| Some((option, option.values.split_last()?)))
        else {
            return Some(format!("{model} has no effort levels"));
        };
        let current = match (option.current.as_deref(), set) {
            // The vendor's own name for the default (opencode 2.x).
            (Some(current), _)
                if current == "default"
                    && option.current == option.default
                    && !option.values.iter().any(|value| value == current) =>
            {
                "the model's default".to_owned()
            }
            (Some(current), None) if option.current == option.default => {
                format!("{current}, the model's default")
            }
            (Some(current), _) => current.to_owned(),
            (None, Some(set)) => set.to_owned(),
            (None, None) => "the vendor default".to_owned(),
        };
        let levels = if rest.is_empty() {
            last.clone()
        } else {
            format!("{} or {last}", rest.join(", "))
        };
        Some(format!(
            "Reasoning effort: {current}. {model} takes {levels}. \
             Use /effort <level> or /effort default."
        ))
    }

    /// The model's level option, when it has one.
    pub(super) fn listed(&self) -> Option<&LevelOption> {
        match self {
            Levels::Listed(option) => Some(option),
            Levels::Unknown | Levels::Absent => None,
        }
    }

    /// Reads the level option `id` from the session's `options`. None there
    /// means the model has no levels; a model's first report of its level
    /// (`model_changed`, or nothing listed before) is its default.
    pub(super) fn note(&mut self, options: &[Value], id: &str, model_changed: bool) {
        let Some(option) = options.iter().find(|option| option["id"] == id) else {
            *self = Levels::Absent;
            return;
        };
        let values: Vec<String> = option["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|choice| choice["value"].as_str())
            .filter(|value| valid_identifier(value))
            .take(MAX_LEVELS)
            .map(str::to_owned)
            .collect();
        let current = option["currentValue"]
            .as_str()
            .filter(|value| valid_identifier(value))
            .map(str::to_owned);
        let default = match std::mem::take(self) {
            Levels::Listed(known) if !model_changed => known.default,
            _ => current.clone(),
        };
        *self = Levels::Listed(LevelOption {
            values,
            current,
            default,
        });
    }
}

/// A live mode switch awaiting the vendor's reply.
struct SwitchRequest {
    /// The wire ID of the `session/set_config_option` request.
    id: u64,
    /// The mode the user asked for.
    target: Mode,
    /// When Octet stops waiting and says the switch is unconfirmed.
    deadline: Instant,
}

/// A provider's live mode switches: the one awaiting its reply, until its
/// deadline, and the timed-out ones the vendor may still confirm, oldest
/// first. The header must follow the mode the vendor is really in, and
/// while any timed-out switch is unanswered that mode is unknown.
#[derive(Default)]
pub(super) struct Switches {
    /// The switch awaiting its reply, until its deadline.
    pending: Option<SwitchRequest>,
    /// The wire IDs and targets of timed-out switches, oldest first, at most
    /// [`MAX_LATE_SWITCHES`].
    late: VecDeque<(u64, Mode)>,
    /// The last switch was reported unconfirmed and the driver has not
    /// asked yet (see `Protocol::take_switch_timed_out`).
    timed_out: bool,
}

impl Switches {
    /// Refuses another switch while [`MAX_LATE_SWITCHES`] earlier ones wait
    /// unconfirmed: a late reply to it could not be matched, and the header
    /// must follow the mode `vendor` is in. It says so and puts the header
    /// back; whether it refused.
    pub(super) fn refuse_when_full(&self, core: &Core, vendor: &str) -> Result<bool, DriverError> {
        if self.late.len() < MAX_LATE_SWITCHES {
            return Ok(false);
        }
        core.emit(Event::Notice(format!(
            "{vendor} has not confirmed {MAX_LATE_SWITCHES} earlier mode switches; wait or reconnect"
        )))?;
        core.emit(Event::ModeChanged(core.mode))?;
        Ok(true)
    }

    /// Records the switch to `target` just sent as request `id`, awaited
    /// until `deadline`.
    pub(super) fn sent(&mut self, id: u64, target: Mode, deadline: Instant) {
        self.timed_out = false;
        self.pending = Some(SwitchRequest {
            id,
            target,
            deadline,
        });
    }

    /// A switch awaits its reply, and its deadline has not passed.
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The target of the latest timed-out switch still unanswered.
    pub(super) fn unsettled(&self) -> Option<Mode> {
        self.late.back().map(|(_, target)| *target)
    }

    /// Whether the last switch was reported unconfirmed since it was sent;
    /// reading it clears it.
    pub(super) fn take_timed_out(&mut self) -> bool {
        std::mem::take(&mut self.timed_out)
    }

    /// When the pending switch stops being awaited.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|request| request.deadline)
    }

    /// The reply `v` to a switch has come, and its switch no longer waits:
    /// whether it came late, after the switch timed out.
    pub(super) fn answered(&mut self, v: &Value) -> bool {
        let id = v["id"].as_u64();
        let late = self
            .pending
            .take_if(|request| Some(request.id) == id)
            .is_none();
        if late {
            self.late.retain(|(late, _)| Some(*late) != id);
        }
        late
    }

    /// The pending switch, once its deadline has passed at `now`: it is kept
    /// as late, in case the vendor confirms it after all; its target.
    fn expire(&mut self, now: Instant) -> Option<Mode> {
        let request = self.pending.take_if(|request| request.deadline <= now)?;
        // Kept bounded: `refuse_when_full` refuses a switch while the list
        // is full, so a vendor that never answers cannot grow it, or the
        // provider's requests awaiting a reply.
        self.late.push_back((request.id, request.target));
        self.timed_out = true;
        Some(request.target)
    }

    /// Reports a switch `vendor` did not confirm in time; the header keeps
    /// the current mode until it does.
    pub(super) fn report_expired(&mut self, core: &Core, vendor: &str) -> Result<(), DriverError> {
        let Some(target) = self.expire(Instant::now()) else {
            return Ok(());
        };
        core.emit(Event::Notice(format!(
            "{vendor} has not confirmed the switch to {}",
            target.label()
        )))?;
        core.emit(Event::ModeChanged(core.mode))
    }
}

/// The `session/cancel` notification for `session`.
pub(super) fn cancel(session: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {"sessionId": session},
    })
}

/// The options a `session/request_permission` lists; `None` when it lists
/// none (no `options`, or an empty list).
fn listed_options(wire: &Value) -> Option<&Vec<Value>> {
    wire.pointer("/params/options")
        .and_then(Value::as_array)
        .filter(|options| !options.is_empty())
}

/// Whether allowing `wire` cannot be sent as an allow: it lists options,
/// none of them `allow_once`, so [`permission_reply`] refuses it instead.
pub(super) fn allow_withheld(wire: &Value) -> bool {
    listed_options(wire)
        .is_some_and(|options| !options.iter().any(|option| option["kind"] == "allow_once"))
}

/// The reply to a `session/request_permission`: the request's own
/// `allow_once` or `reject_once` option, never one that allows for longer.
/// `fallback` is the option ID (allow, reject) used only when the request
/// lists no options. When it lists some but not the wanted kind, an allow
/// is answered with its `reject_once` option, and otherwise the request is
/// cancelled: an ID the request does not list as that kind could allow for
/// longer.
pub(super) fn permission_reply(wire: &Value, allow: bool, fallback: (&str, &str)) -> Value {
    let outcome = match listed_options(wire) {
        None => {
            let id = if allow { fallback.0 } else { fallback.1 };
            json!({"outcome": "selected", "optionId": id})
        }
        Some(options) => {
            let of_kind = |kind: &str| {
                options
                    .iter()
                    .find(|option| option["kind"] == kind)
                    .and_then(|option| option["optionId"].as_str())
            };
            let chosen = if allow {
                of_kind("allow_once").or_else(|| of_kind("reject_once"))
            } else {
                of_kind("reject_once")
            };
            match chosen {
                Some(id) => json!({"outcome": "selected", "optionId": id}),
                None => json!({"outcome": "cancelled"}),
            }
        }
    };
    json!({"jsonrpc": "2.0", "id": wire["id"], "result": {"outcome": outcome}})
}

/// The reply to a request Octet will not put in front of the user. A
/// permission request is rejected with its `reject_once` option (`fallback`
/// as in [`permission_reply`]); anything else (`fs/*` and `terminal/*`
/// included, which Octet does not offer) is an unsupported method. A frame
/// that is not a request gets none.
pub(super) fn stray_reply(value: &Value, fallback: (&str, &str)) -> Option<Value> {
    let id = value.get("id")?;
    let method = value.get("method")?.as_str()?;
    Some(if method == "session/request_permission" {
        permission_reply(value, false, fallback)
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("Octet does not support {}", short(method))},
        })
    })
}

/// Whether `method` is one of the client capabilities (`fs/*`, `terminal/*`)
/// Octet does not offer in `initialize`: such a request is refused without
/// a notice.
pub(super) fn client_capability(method: &str) -> bool {
    method.starts_with("fs/") || method.starts_with("terminal/")
}

/// Answers `v`, a request from `vendor` that Octet will not put in front of
/// the user, with the stray reply (`fallback` as in [`permission_reply`]):
/// never an allow, and never left unanswered. A client capability's is
/// refused quietly; a permission request says when it came (while this
/// session's turn is being cancelled, or outside its running turn); any
/// other request is declined by name.
pub(super) async fn refuse_request(
    core: &Core,
    v: &Value,
    fallback: (&str, &str),
    vendor: &str,
) -> Result<(), DriverError> {
    let Some(reply) = stray_reply(v, fallback) else {
        return Ok(());
    };
    let method = v["method"].as_str().unwrap_or_default();
    core.send(reply).await?;
    if client_capability(method) {
        return Ok(());
    }
    let notice = if method == "session/request_permission" {
        let when = if names_session(v, &core.session) && core.phase == Phase::Interrupting {
            "while its turn is being cancelled"
        } else {
            "outside this session's running turn"
        };
        format!("{vendor} asked for a permission {when}; Octet rejected it")
    } else {
        format!("Request declined: {}", short(method))
    };
    core.emit(Event::Notice(notice))
}

/// An ACP error as a person should read it: its message, else the error
/// itself, bounded.
pub(super) fn error_text(error: &Value) -> String {
    match error["message"].as_str() {
        Some(message) => limited(message),
        None => limited(&error.to_string()),
    }
}

/// The session option `id` in `config_options`, or `Null`.
pub(super) fn option<'a>(config_options: &'a Value, id: &str) -> &'a Value {
    config_options
        .as_array()
        .into_iter()
        .flatten()
        .find(|option| option["id"] == id)
        .unwrap_or(&Value::Null)
}

/// The current value of the option `id`, when it is one Octet can use.
pub(super) fn current<'a>(config_options: &'a Value, id: &str) -> Option<&'a str> {
    option(config_options, id)["currentValue"]
        .as_str()
        .filter(|value| valid_identifier(value))
}

/// The `model` option's choices as the catalog: each `value` is both what
/// selects the model and its ID, and `name` is the vendor's display name.
/// Values Octet cannot use are dropped, and the list is bounded.
pub(super) fn catalog(config_options: &Value) -> Vec<ModelInfo> {
    option(config_options, "model")["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|choice| {
            let value = choice["value"].as_str().filter(|v| valid_identifier(v))?;
            let name = choice["name"]
                .as_str()
                .filter(|name| !name.is_empty() && name.len() <= 512)
                .unwrap_or(value);
            Some(ModelInfo {
                selection: value.to_owned(),
                id: Some(value.to_owned()),
                name: name.to_owned(),
                description: String::new(),
            })
        })
        .take(MAX_MODELS)
        .collect()
}

/// `availableCommands` as skills: each with a usable name and its
/// description, bounded.
pub(super) fn commands(list: &Value) -> Vec<SkillInfo> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|command| {
            SkillInfo::from_json(
                &json!({"name": command["name"], "description": command["description"]}),
            )
        })
        .take(super::MAX_SKILLS)
        .collect()
}

/// A tool call's `content` as text: the text of each of its blocks, one
/// line apart, as far as the preview shows it. Past [`EVENT_BYTES`] only
/// the next character is kept, so the event's preview is cut where the
/// whole text's would be, and says so, without the rest being copied.
pub(super) fn content_text(content: &Value) -> String {
    let mut text = String::new();
    let blocks = content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block.pointer("/content/text").and_then(Value::as_str));
    for (n, block) in blocks.enumerate() {
        if text.len() > EVENT_BYTES {
            break;
        }
        if n > 0 {
            text.push('\n');
        }
        let room = (EVENT_BYTES + 1).saturating_sub(text.len());
        text.push_str(&block[..block.ceil_char_boundary(room.min(block.len()))]);
    }
    text
}

/// What a tool call's frame says the call acts on, in one line: a command's
/// command (its location is only the folder it runs in), else the first path
/// it touches, else its command; `None` when the frame names none of them.
/// The command is `rawInput.command` (opencode) or `rawInput.CommandLine`
/// (Antigravity's `run_command`); a path is the first location, else
/// `rawInput.Path` (Antigravity's `write_file`).
pub(super) fn frame_target(update: &Value) -> Option<String> {
    let input = &update["rawInput"];
    let command = input["command"]
        .as_str()
        .or_else(|| input["CommandLine"].as_str());
    let target = if update["kind"] == "execute" {
        command
    } else {
        update
            .pointer("/locations/0/path")
            .and_then(Value::as_str)
            .or_else(|| input["Path"].as_str())
            .or(command)
    };
    target.map(one_line).filter(|target| !target.is_empty())
}

/// What a permission request's `toolCall` would do: the dialog's detail
/// (`kind · title`, then its `rawInput` in full) and its summary. `known` is
/// the target its tool call named earlier: opencode 1.18.25 asks to read a
/// file without naming it. `vendor` names the CLI where a read names no
/// file. `cwd` is the session's folder: the request runs there unless its
/// input names another (ACP itself names none, and the dialog says where).
pub(super) fn approval(
    tool_call: &Value,
    known: Option<&str>,
    vendor: &str,
    cwd: &Path,
) -> (String, ApprovalSummary) {
    let kind = tool_call["kind"].as_str().unwrap_or("other");
    let title = tool_call["title"].as_str().unwrap_or("tool");
    let mut detail = format!("{kind} · {title}");
    let input = &tool_call["rawInput"];
    if !input.is_null() {
        detail.push('\n');
        detail.push_str(&serde_json::to_string_pretty(input).unwrap_or_default());
    }
    let locations: Vec<String> = tool_call["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|location| location["path"].as_str())
        .map(str::to_owned)
        .collect();
    let command = input["command"].as_str().map(str::to_owned);
    let summary = match kind {
        "execute" => ApprovalSummary {
            command: Some(title.to_owned()),
            ..ApprovalSummary::new("Run a shell command")
        },
        "edit" => ApprovalSummary {
            files: locations,
            ..ApprovalSummary::new("Edit files")
        },
        "read" => {
            let files = if locations.is_empty() {
                known.map(str::to_owned).into_iter().collect()
            } else {
                locations
            };
            let action = match files.as_slice() {
                [] => format!("Read a file {vendor} did not name"),
                [file] => format!("Read {}", file_name(file)),
                many => format!("Read {} files", many.len()),
            };
            ApprovalSummary {
                files,
                ..ApprovalSummary::new(action)
            }
        }
        "fetch" => {
            let address = input["url"].as_str().unwrap_or(title);
            ApprovalSummary::new(format!("Fetch {}", one_line(address)))
        }
        // A path outside the workspace, for a read or edit, or for a
        // command (opencode's `external_directory` permission is one).
        "other"
            if ["filepath", "parentDir", "directories"]
                .iter()
                .any(|key| !input[key].is_null()) =>
        {
            let path = input["filepath"]
                .as_str()
                .or_else(|| input.pointer("/directories/0").and_then(Value::as_str))
                .or_else(|| input["parentDir"].as_str())
                .or(known)
                .unwrap_or(title);
            ApprovalSummary {
                command,
                files: locations,
                ..ApprovalSummary::new(format!("Reach {}, outside the workspace", one_line(path)))
            }
        }
        _ => ApprovalSummary::new("Use a tool"),
    };
    let summary = ApprovalSummary {
        cwd: Some(folder_in(cwd, input_folder(input))),
        ..summary
    };
    (detail, summary)
}

/// The folder a tool's input names: opencode's bash tool says `workdir`,
/// Antigravity's `run_command` `Cwd`. `None` when it names none.
pub(super) fn input_folder(input: &Value) -> Option<&str> {
    ["cwd", "workdir", "Cwd"]
        .iter()
        .filter_map(|key| input[key].as_str())
        .find(|folder| !folder.is_empty())
}

/// `folder` taken from the session's folder `cwd` when relative, or `cwd`
/// itself when there is none.
pub(super) fn folder_in(cwd: &Path, folder: Option<&str>) -> String {
    folder.map_or_else(
        || cwd.display().to_string(),
        |folder| {
            // `.` parts dropped: opencode's `workdir` may be `.`.
            let folder: std::path::PathBuf = cwd.join(folder).components().collect();
            folder.display().to_string()
        },
    )
}

/// The last part of `path` in one short line, or the path itself when it
/// has none.
fn file_name(path: &str) -> String {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    one_line(name)
}

/// `images` as inline base64 blocks (`{"type":"image","mimeType","data"}`),
/// read now and checked against what `vendor` accepts inline. An image that
/// cannot be read, or that is too big, fails the turn and gives `Ok(None)`:
/// nothing is to be sent then.
pub(super) async fn image_blocks(
    core: &mut Core,
    vendor: &str,
    images: &[ImageAttachment],
) -> Result<Option<Vec<Value>>, DriverError> {
    let mut encoded = Vec::with_capacity(images.len());
    for image in images {
        // A file swapped for a FIFO, or on a stalled mount, must not hold
        // the session: cancel and stop wait while this runs.
        match tokio::time::timeout(core.limits.image_read, image.read_base64()).await {
            Ok(Ok(data)) => encoded.push((image, data)),
            Ok(Err(error)) => {
                core.finish_turn(Outcome::Failed, Some(error.to_string()))?;
                return Ok(None);
            }
            Err(_) => {
                let message = format!(
                    "Reading {} took longer than {}; the prompt was not sent",
                    image.name,
                    super::driver::seconds(core.limits.image_read)
                );
                core.finish_turn(Outcome::Failed, Some(message))?;
                return Ok(None);
            }
        }
    }
    // Files can change after they were attached; check what is sent.
    let sizes = encoded
        .iter()
        .map(|(image, data)| (image.name.as_str(), data.len() as u64));
    if let Err(error) = check_inline(vendor, sizes) {
        core.finish_turn(Outcome::Failed, Some(error.to_string()))?;
        return Ok(None);
    }
    Ok(Some(
        encoded
            .into_iter()
            .map(|(image, data)| json!({"type": "image", "mimeType": image.media_type, "data": data}))
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_is_shown_again_only_when_it_changes() {
        let call = |id: &str, phase, detail: &str| ToolCall {
            id: id.into(),
            name: "run_command".into(),
            target: "ls".into(),
            phase,
            detail: detail.into(),
        };
        let mut shown = Shown::default();
        assert!(shown.changed(&call("a", ToolPhase::Running, "")));
        assert!(!shown.changed(&call("a", ToolPhase::Running, "")));
        assert!(shown.changed(&call("b", ToolPhase::Running, "")));
        assert!(shown.changed(&call("a", ToolPhase::Running, "output")));
        assert!(shown.changed(&call("a", ToolPhase::Done, "output")));
        assert!(!shown.changed(&call("a", ToolPhase::Done, "output")));
        // A call without an ID cannot be told from another.
        assert!(shown.changed(&call("", ToolPhase::Running, "")));
        assert!(shown.changed(&call("", ToolPhase::Running, "")));
        shown.clear();
        assert!(shown.changed(&call("a", ToolPhase::Done, "output")));
    }

    /// The text of `blocks` as a tool call's `content`.
    fn tool_content(blocks: &[String]) -> Value {
        blocks
            .iter()
            .map(|text| json!({"type": "content", "content": {"type": "text", "text": text}}))
            .collect()
    }

    #[test]
    fn a_long_tool_output_is_cut_before_it_is_joined_and_still_shows_the_same() {
        // 6 MiB in 96 blocks, with a character of two bytes across the
        // preview's limit.
        let mut blocks = vec!["a".repeat(EVENT_BYTES - 1) + "é" + &"b".repeat(64 * 1024)];
        let letters = "abcdefghijklmnopqrstuvwxyz";
        blocks.extend((1..96).map(|n| letters[n % 26..=n % 26].repeat(64 * 1024)));
        let content = tool_content(&blocks);
        let started = std::time::Instant::now();
        let whole = blocks.join("\n");
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&whole, &mut hasher);
        let _ = std::hash::Hasher::finish(&hasher);
        let before = started.elapsed();
        let started = std::time::Instant::now();
        let detail = content_text(&content);
        let call = |detail: String| ToolCall {
            id: "a".into(),
            name: "run_command".into(),
            target: "cat big".into(),
            phase: ToolPhase::Done,
            detail,
        };
        let mut shown = Shown::default();
        assert!(shown.changed(&call(detail.clone())));
        let after = started.elapsed();
        println!(
            "a {} MiB update: joined and hashed whole {before:?}, cut first {after:?}",
            whole.len() >> 20
        );
        assert!(detail.len() <= EVENT_BYTES + 4, "{} bytes", detail.len());
        // The same preview, cut at the same place, with the same marker.
        assert_eq!(limited(&detail), limited(&whole));
        assert!(limited(&detail).ends_with(super::super::PREVIEW_CUT));
        // The same update again is not shown again; another preview is.
        assert!(!shown.changed(&call(content_text(&content))));
        blocks[0].replace_range(..1, "z");
        assert!(shown.changed(&call(content_text(&tool_content(&blocks)))));
    }

    #[test]
    fn a_short_tool_output_is_joined_whole() {
        let blocks = ["one".to_owned(), String::new(), "three".to_owned()];
        assert_eq!(content_text(&tool_content(&blocks)), "one\n\nthree");
        assert_eq!(content_text(&json!(null)), "");
        // Exactly at the limit, then one line more: the marker shows only
        // for the second.
        let full = ["x".repeat(EVENT_BYTES)];
        assert_eq!(limited(&content_text(&tool_content(&full))), full[0]);
        let over = [full[0].clone(), String::new()];
        let detail = content_text(&tool_content(&over));
        assert_eq!(limited(&detail), limited(&over.join("\n")));
        assert_ne!(limited(&detail), full[0]);
    }

    /// `configOptions` whose `model` option offers `choices`.
    fn model_options(choices: &Value) -> Value {
        json!([
            {"id": "mode", "currentValue": "build", "options": [{"value": "build", "name": "build"}]},
            {"id": "model", "currentValue": "a/b", "options": choices},
        ])
    }

    #[test]
    fn the_catalog_is_the_model_options_values_and_names() {
        let models = catalog(&model_options(&json!([
            {"value": "opencode/free", "name": "OpenCode/Free"},
            {"value": "bad\u{1b}id", "name": "Bad"},
            {"value": "x".repeat(257), "name": "Long"},
            {"value": "openai/gpt", "name": ""},
            {"name": "No value"},
        ])));
        assert_eq!(
            models,
            [
                ModelInfo {
                    selection: "opencode/free".into(),
                    id: Some("opencode/free".into()),
                    name: "OpenCode/Free".into(),
                    description: String::new(),
                },
                ModelInfo {
                    selection: "openai/gpt".into(),
                    id: Some("openai/gpt".into()),
                    name: "openai/gpt".into(),
                    description: String::new(),
                },
            ]
        );
        let many: Vec<Value> = (0..300)
            .map(|n| json!({"value": format!("p/m{n}"), "name": "M"}))
            .collect();
        assert_eq!(catalog(&model_options(&Value::Array(many))).len(), 256);
        assert!(catalog(&json!([{"id": "mode", "options": []}])).is_empty());
        assert!(catalog(&Value::Null).is_empty());
    }

    #[test]
    fn a_switch_is_awaited_until_answered_or_late_until_its_late_reply() {
        let now = Instant::now();
        let reply = |id: u64| json!({"jsonrpc": "2.0", "id": id, "result": {}});
        let mut switches = Switches::default();
        switches.sent(1, Mode::AcceptEdits, now);
        assert!(switches.pending());
        assert_eq!(switches.deadline(), Some(now));
        // Answered in time: not late, and nothing is left.
        assert!(!switches.answered(&reply(1)));
        assert!(!switches.pending());
        assert_eq!(switches.expire(now), None);
        // Unanswered: kept as late, reported once, unsettled until answered.
        switches.sent(2, Mode::Auto, now);
        assert_eq!(switches.expire(now), Some(Mode::Auto));
        assert!(!switches.pending());
        assert_eq!(switches.unsettled(), Some(Mode::Auto));
        assert!(switches.take_timed_out());
        assert!(!switches.take_timed_out());
        assert!(switches.answered(&reply(2)));
        assert_eq!(switches.unsettled(), None);
        // Not yet due.
        switches.sent(3, Mode::Ask, now + std::time::Duration::from_secs(60));
        assert_eq!(switches.expire(now), None);
        assert!(switches.pending());
    }

    #[test]
    fn the_late_switches_are_kept_in_order_and_bounded_by_the_refusal() {
        let now = Instant::now();
        let mut switches = Switches::default();
        for id in 1..=MAX_LATE_SWITCHES as u64 {
            let target = if id % 2 == 0 {
                Mode::Auto
            } else {
                Mode::AcceptEdits
            };
            switches.sent(id, target, now);
            switches.expire(now);
        }
        assert_eq!(switches.late.len(), MAX_LATE_SWITCHES);
        // The newest one is the unsettled mode; an older late reply leaves it.
        assert_eq!(switches.unsettled(), Some(Mode::Auto));
        assert!(switches.answered(&json!({"id": 1})));
        assert_eq!(switches.late.len(), MAX_LATE_SWITCHES - 1);
        assert_eq!(switches.unsettled(), Some(Mode::Auto));
        // A reply nothing waits for changes nothing.
        assert!(switches.answered(&json!({"id": 99})));
        assert_eq!(switches.late.len(), MAX_LATE_SWITCHES - 1);
    }

    #[test]
    fn current_values_are_read_from_their_option() {
        let options = model_options(&json!([]));
        assert_eq!(current(&options, "model"), Some("a/b"));
        assert_eq!(current(&options, "mode"), Some("build"));
        assert_eq!(current(&options, "effort"), None);
    }

    #[test]
    fn an_answer_picks_the_requests_once_option_never_always() {
        let options = json!([
            {"optionId": "ever", "kind": "allow_always"},
            {"optionId": "yes", "kind": "allow_once"},
            {"optionId": "no", "kind": "reject_once"},
        ]);
        let wire = json!({"id": 9, "params": {"options": options}});
        let chosen = |allow| {
            permission_reply(&wire, allow, ("once", "reject"))["result"]["outcome"]["optionId"]
                .clone()
        };
        assert_eq!(chosen(true), "yes");
        assert_eq!(chosen(false), "no");
        // A request without options gets opencode's usual IDs.
        let bare = json!({"id": 9, "params": {}});
        assert_eq!(
            permission_reply(&bare, true, ("once", "reject"))["result"]["outcome"]["optionId"],
            "once"
        );
        assert_eq!(
            permission_reply(&bare, false, ("once", "reject"))["result"]["outcome"]["optionId"],
            "reject"
        );
    }

    #[test]
    fn listed_options_without_the_wanted_kind_never_get_the_fallback_id() {
        let outcome = |options: Value, allow: bool| {
            let wire = json!({"id": 9, "params": {"options": options}});
            permission_reply(&wire, allow, ("once", "reject"))["result"]["outcome"].clone()
        };
        // No `allow_once`: the reject option answers an allow.
        let always = json!([
            {"optionId": "once", "kind": "allow_always"},
            {"optionId": "no", "kind": "reject_once"},
        ]);
        assert_eq!(
            outcome(always, true),
            json!({"outcome": "selected", "optionId": "no"})
        );
        // Neither wanted kind: the request is cancelled, whatever its IDs.
        let only_always = json!([{"optionId": "once", "kind": "allow_always"}]);
        for allow in [true, false] {
            assert_eq!(
                outcome(only_always.clone(), allow),
                json!({"outcome": "cancelled"})
            );
        }
        // An empty list is no list: the fallback IDs.
        assert_eq!(
            outcome(json!([]), true),
            json!({"outcome": "selected", "optionId": "once"})
        );
        assert!(allow_withheld(&json!({"params": {"options": [
            {"optionId": "once", "kind": "allow_always"}]}})));
        for wire in [
            json!({"params": {}}),
            json!({"params": {"options": []}}),
            json!({"params": {"options": [{"optionId": "y", "kind": "allow_once"}]}}),
        ] {
            assert!(!allow_withheld(&wire), "{wire}");
        }
    }

    #[test]
    fn a_frames_target_comes_from_either_vendors_input_keys() {
        // opencode's keys.
        let opencode = json!({"kind": "execute", "rawInput": {"command": "ls"}});
        assert_eq!(frame_target(&opencode).as_deref(), Some("ls"));
        // Antigravity 1.5.5's: `CommandLine` for `run_command`, `Path` for
        // `write_file`; no title needed.
        let command = json!({"kind": "execute",
            "rawInput": {"CommandLine": "rm -rf build", "WaitMsBeforeAsync": 500, "toolSummary": "Clean"}});
        assert_eq!(frame_target(&command).as_deref(), Some("rm -rf build"));
        let write = json!({"kind": "edit", "rawInput": {"Path": "/w/a.txt", "Content": "x"}});
        assert_eq!(frame_target(&write).as_deref(), Some("/w/a.txt"));
        // A location still comes first for anything but a command.
        let located = json!({"kind": "edit", "locations": [{"path": "/w/b.txt"}],
            "rawInput": {"Path": "/w/a.txt"}});
        assert_eq!(frame_target(&located).as_deref(), Some("/w/b.txt"));
    }

    #[test]
    fn an_approval_shows_the_tool_call_and_what_it_would_do() {
        let (detail, summary) = approval(
            &json!({
                "kind": "execute", "title": "rm -rf build",
                "rawInput": {"command": "rm -rf build"}, "locations": [],
            }),
            None,
            "opencode",
            Path::new("/w"),
        );
        assert_eq!(
            detail,
            "execute · rm -rf build\n{\n  \"command\": \"rm -rf build\"\n}"
        );
        assert_eq!(summary.action, "Run a shell command");
        assert_eq!(summary.command.as_deref(), Some("rm -rf build"));
        assert!(summary.files.is_empty());
        // ACP names no folder: the request runs in the session's, unless
        // its input names another.
        assert_eq!(summary.cwd.as_deref(), Some("/w"));
        let (_, summary) = approval(
            &json!({"kind": "execute", "title": "ls", "rawInput": {"cwd": "/tmp"}}),
            None,
            "opencode",
            Path::new("/w"),
        );
        assert_eq!(summary.cwd.as_deref(), Some("/tmp"));
        // opencode's bash tool names its folder `workdir`, Antigravity's
        // `run_command` names it `Cwd`; a relative one is the session's
        // folder's.
        for (input, folder) in [
            (
                json!({"command": "rm -rf build", "workdir": "/x/other"}),
                "/x/other",
            ),
            (json!({"command": "ls", "workdir": "sub/dir"}), "/w/sub/dir"),
            (json!({"command": "ls", "workdir": "."}), "/w"),
            (json!({"command": "ls", "workdir": ""}), "/w"),
            (json!({"CommandLine": "ls", "Cwd": "/x/other"}), "/x/other"),
        ] {
            let (_, summary) = approval(
                &json!({"kind": "execute", "title": "ls", "rawInput": input}),
                None,
                "opencode",
                Path::new("/w"),
            );
            assert_eq!(summary.cwd.as_deref(), Some(folder), "{input}");
        }

        let (detail, summary) = approval(
            &json!({
                "kind": "edit", "title": "src/a.rs",
                "locations": [{"path": "/w/src/a.rs"}, {"path": "/w/src/b.rs"}, {"line": 3}],
            }),
            None,
            "opencode",
            Path::new("/w"),
        );
        assert_eq!(detail, "edit · src/a.rs");
        assert_eq!(summary.action, "Edit files");
        assert_eq!(summary.files, ["/w/src/a.rs", "/w/src/b.rs"]);
        assert_eq!(summary.command, None);

        let (_, summary) = approval(&json!({}), None, "opencode", Path::new("/w"));
        assert_eq!(summary.action, "Use a tool");
        assert_eq!(summary.command, None);
        assert_eq!(
            approval(&json!({}), None, "opencode", Path::new("/w")).0,
            "other · tool"
        );
    }

    #[test]
    fn a_read_approval_names_its_file_even_when_the_request_does_not() {
        // opencode 1.18.25 sends a read's request with no path at all; the
        // path is the one its tool call named.
        let request = json!({"kind": "read", "title": "read", "locations": [], "rawInput": {}});
        let (detail, summary) = approval(&request, Some("/w/.env"), "opencode", Path::new("/w"));
        assert_eq!(detail, "read · read\n{}");
        assert_eq!(summary.action, "Read .env");
        assert_eq!(summary.files, ["/w/.env"]);
        let (_, summary) = approval(&request, None, "opencode", Path::new("/w"));
        assert_eq!(summary.action, "Read a file opencode did not name");
        assert!(summary.files.is_empty());
        // A path the request names wins.
        let named = json!({"kind": "read", "title": "a.rs", "locations": [{"path": "/w/a.rs"}]});
        let (_, summary) = approval(&named, Some("/w/.env"), "opencode", Path::new("/w"));
        assert_eq!(summary.action, "Read a.rs");
        assert_eq!(summary.files, ["/w/a.rs"]);
    }

    #[test]
    fn a_fetch_approval_names_its_address() {
        let request = json!({"kind": "fetch", "title": "https://example.com", "locations": [],
            "rawInput": {"url": "https://example.com/a", "format": "text"}});
        let (_, summary) = approval(&request, None, "opencode", Path::new("/w"));
        assert_eq!(summary.action, "Fetch https://example.com/a");
        assert!(summary.files.is_empty());
        let (_, summary) = approval(
            &json!({"kind": "fetch", "title": "https://b.example"}),
            None,
            "opencode",
            Path::new("/w"),
        );
        assert_eq!(summary.action, "Fetch https://b.example");
    }

    #[test]
    fn an_outside_the_workspace_approval_names_the_path_and_any_command() {
        // A read outside the workspace, as opencode 1.18.25 asks for it.
        let read = json!({"kind": "other", "title": "/etc",
            "locations": [{"path": "/etc/hosts"}, {"path": "/etc"}],
            "rawInput": {"filepath": "/etc/hosts", "parentDir": "/etc"}});
        let (_, summary) = approval(&read, Some("/etc/hosts"), "opencode", Path::new("/w"));
        assert_eq!(summary.action, "Reach /etc/hosts, outside the workspace");
        assert_eq!(summary.files, ["/etc/hosts", "/etc"]);
        assert_eq!(summary.command, None);
        // A command that touches another folder.
        let command = json!({"kind": "other", "title": "touch /h/x.txt",
            "locations": [{"path": "/h"}],
            "rawInput": {"command": "touch /h/x.txt", "directories": ["/h"], "patterns": ["/h/*"]}});
        let (_, summary) = approval(&command, None, "opencode", Path::new("/w"));
        assert_eq!(summary.action, "Reach /h, outside the workspace");
        assert_eq!(summary.command.as_deref(), Some("touch /h/x.txt"));
        assert_eq!(summary.files, ["/h"]);
    }
}
