//! opencode over the Agent Client Protocol (`opencode acp`): its row, the
//! launch configuration (its arguments, the agents that carry Octet's
//! permission modes, and the environment that starts it), the handshake, the
//! model catalog, turns, skills and the probe.
use super::{
    BoxFuture, Channels, Command, Config, DriverError, Event, ImageAttachment, Limits, Mode,
    Outcome, Provider, ToolCall, ToolPhase, acp,
    activity::one_line,
    deadline_after, no_prepare,
    protocol::{Core, Phase, Protocol},
    short, valid_identifier,
};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::HashMap,
    ffi::OsString,
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::Ordering,
    time::Duration,
};
use tokio::time::Instant;

mod commands;
mod policy;
mod session;
mod version;
mod worktrees;

use version::Generation;

pub use commands::{
    VERIFIED_VERSIONS as OPENCODE_VERIFIED_VERSIONS,
    built_in_descriptions as opencode_built_in_commands, expand as opencode_command_expansion,
};

/// opencode's row in the provider table.
pub(super) const PROVIDER: Provider = Provider {
    name: "opencode",
    title: "opencode",
    default_binary: "opencode",
    offline: false,
    modes: [
        "opencode asks before edits, commands and other actions; subagents are off (agent octet-ask)",
        "Edits proceed; commands and other actions ask; subagents are off (agent octet-accept-edits)",
        "opencode's own permission settings decide (agent build; its defaults ask for nothing)",
        "No permission checks at all (agent octet-full-access)",
    ],
    steer: false,
    mode_applies_next_turn: true,
    inline_images: true,
    // Levels depend on the model (its variants) and change live.
    effort_live: true,
    takes_effort: true,
    ids_carry_name: true,
    efforts: &[],
    // opencode 1.18.25 exits within 35 ms once its input closes, idle or
    // mid-turn, with or without plugins.
    shutdown_grace: Duration::from_millis(250),
    lists_models: true,
    // opencode 1.18.25's `command()` runs each `` !`cmd` `` of the expanded
    // template in the shell, before any agent or permission applies.
    commands_expand_shell: true,
    forks: true,
    carries_others_models: false,
    own_model_words: &[],
    launch_args: <OpencodeProtocol as Protocol>::launch_args,
    launch_env,
    prepare: no_prepare,
    start,
};

/// Runs one opencode session through the shared driver, after [`check`],
/// which gives way to a stop and to a cancel. Every way of opening a session, a reconnect
/// included, comes through here.
fn start(mut config: Config, limits: Limits, channels: Channels) -> BoxFuture<Result<(), String>> {
    Box::pin(async move {
        let mut stopping = channels.stopping.clone();
        let mut cancel = channels.cancel.clone();
        tokio::select! {
            biased;
            // Dropping the check kills what it runs. A handle that is gone
            // stops the session too.
            _ = stopping.wait_for(|stopping| *stopping) => return Ok(()),
            // Esc, as while the driver connects.
            Ok(()) = cancel.changed() => return Err(DriverError::Cancelled.to_string()),
            checked = check(&mut config) => checked?,
        }
        super::driver::run::<OpencodeProtocol>(config, limits, channels).await
    })
}

/// What Octet learns before it starts an opencode, which the connection
/// keeps, so every step of one launch goes by the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    /// Which opencode it is.
    generation: Generation,
    /// The git worktrees inside the workspace (2.x, in a mode that asks).
    worktrees: Vec<PathBuf>,
}

/// What runs before `opencode` starts, at every connection: Octet asks it
/// for its version, which decides how it is started, and leaves what it
/// learned in `config` (see [`Launched`]).
///
/// # Errors
///
/// When opencode does not start.
///
/// When the session is to be plugin-free and opencode is a 2.x: 2.7.0 ignores
/// `OPENCODE_PURE`, and its configuration (`"plugins": ["-*"]`) keeps a
/// plugin from being set up while its module's code still runs. A probe,
/// which sends no prompt, starts all the same.
///
/// And when the session is to start in a mode that asks and a 2.x would act
/// on approvals it saved all the same (see [`policy::check`]), or on
/// permissions of the session's own (see [`session::check`]), or does not
/// say.
async fn check(config: &mut Config) -> Result<(), String> {
    let generation = version::read(config)
        .await
        .map_err(|error| super::driver::cannot_start(config.engine, &error.into()))?;
    let mut worktrees = Vec::new();
    let flags = match (config.plugins.load, config.plugins.hooks) {
        (true, true) => None,
        (false, true) => Some("--no-plugins"),
        (true, false) => Some("--no-plugin-hooks"),
        (false, false) => Some("--no-plugins and --no-plugin-hooks"),
    };
    let two = generation == Generation::Two && !config.catalog_only;
    if let Some(flags) = flags.filter(|_| two) {
        return Err(format!(
            "opencode 2 has no way to start without its plugins' code, and this opencode is a 2.x or \
             does not tell its version; start without {flags}"
        ));
    }
    let asks = two && asks(config.mode);
    if asks {
        match worktrees::inside(&config.cwd).await {
            Ok(found) => worktrees = found,
            Err(why) => config.start_notices.push(format!(
                "Octet could not list this workspace's git worktrees ({why}), so in accept-edits \
                 opencode 2 removes one inside the workspace without asking"
            )),
        }
    }
    config.opencode = Some(Launched {
        generation,
        worktrees,
    });
    if asks {
        policy::check(config).await?;
        if let Some(id) = &config.resume {
            // A fork takes the permissions of the session it is made from.
            session::check(config, id, session::LIMIT).await?;
        }
    }
    Ok(())
}

/// What `future` gives, run to its end on a thread and runtime of its own,
/// since the caller may be on an async worker; `None` when it panics or no
/// runtime starts.
fn blocking<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> Option<T> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        Some(runtime.ok()?.block_on(future))
    })
    .join()
    .ok()
    .flatten()
}

/// The most tool calls one turn remembers the names of.
const MAX_TOOLS: usize = 256;
/// How long a probe waits, after the session opens, for opencode to list its
/// commands before it settles for the models alone.
const PROBE_COMMANDS_WAIT: Duration = Duration::from_secs(2);
/// How long opencode 2.x has to refuse a subagent call once the model has
/// made it (2.7.0 takes a few milliseconds).
const SUBAGENT_REFUSAL: Duration = Duration::from_secs(2);
/// How long a stopping probe waits for opencode's reply to `session/delete`.
const SESSION_DELETE_WAIT: Duration = Duration::from_secs(2);
/// How long `opencode session delete` may run before it is killed.
const SESSION_DELETE_LIMIT: Duration = Duration::from_secs(10);

/// What a reply from opencode answers: one of Octet's own requests.
enum Outstanding {
    /// `initialize`, the handshake's first request.
    Initialize,
    /// `session/new`, `session/resume` or `session/fork`, with the session a
    /// resume names, which its reply need not repeat.
    Open(Option<String>),
    /// The model the user asked for, set after the session opens.
    SetModel,
    /// The agent that carries this mode, set as the handshake's last step.
    SetMode(Mode),
    /// The agent that carries a mode, set in the open session at the
    /// user's request.
    Switch(Switch),
    /// An effort level: what the user asked for (`None`: the model's
    /// default) and the value sent for it.
    SetEffort(EffortRequest),
    /// `session/prompt`: its reply ends the turn.
    Prompt,
    /// `session/delete`, sent as a probe stops.
    DeleteSession,
}

/// An effort level set in the session.
struct EffortRequest {
    /// The level Octet records once opencode confirms it; `None` is the
    /// model's default.
    level: Option<String>,
    /// The value sent: the level, or the model's default level.
    value: String,
    /// Set during the handshake, which goes on to the agent afterwards.
    handshake: bool,
}

/// An effort level asked for while the session connects.
struct Wanted {
    /// The level; `None` is the model's default.
    level: Option<String>,
}

/// What Octet knows of the current model's effort levels (its `effort`
/// option).
type Efforts = acp::Levels;

/// A live mode switch, as it was sent.
#[derive(Clone, Copy)]
struct Switch {
    /// The mode the user asked for.
    target: Mode,
    /// A turn was running when the switch was sent. opencode applies an
    /// agent at the next `session/prompt`, so only then does the running
    /// turn keep the previous mode; a switch sent while idle reaches the
    /// next prompt, which the driver holds until the switch resolves.
    mid_turn: bool,
}

/// opencode's per-connection state: Octet's requests awaiting replies, the
/// session's model and agent as opencode last reported them, live mode
/// switches awaiting confirmation, and the turn's tool calls.
#[derive(Default)]
pub(super) struct OpencodeProtocol {
    /// Octet's requests that have no reply yet, with what each reply
    /// answers.
    requests: acp::Requests<Outstanding>,
    /// The live mode switch awaiting its reply, until its deadline, and the
    /// timed-out ones opencode may still confirm: the header must follow the
    /// agent opencode is really in, and while any is unanswered that agent
    /// is unknown.
    switches: acp::Switches,
    /// A `session/cancel` was sent this turn. opencode ends a cancelled
    /// prompt with `end_turn`, so this is what makes it an interruption.
    cancel_sent: bool,
    /// The session's model (`currentValue` of its `model` option).
    model: Option<String>,
    /// The session's agent (`currentValue` of its `mode` option).
    agent: Option<String>,
    /// The current model's effort levels, as opencode last reported them.
    effort: Efforts,
    /// Each tool call's name and target from its first frame, this turn.
    tools: HashMap<String, (String, String)>,
    /// The folder each of this turn's tool calls last named in its input:
    /// opencode 1.18.25 names a command's `workdir` in the call's updates
    /// and not in the permission request that follows.
    folders: HashMap<String, String>,
    /// What each of this turn's tool calls last showed.
    shown: acp::Shown,
    /// A probe's session is open and its commands are awaited until this
    /// moment; `None` once the probe has been answered.
    probe_wait: Option<Instant>,
    /// The probe's session has been deleted (or its deletion started).
    probe_deleted: bool,
    /// opencode is a 2.x that can delete a session over the protocol. Its
    /// CLI's `session delete` goes through its background service, which
    /// Octet leaves alone.
    deletes_sessions: bool,
    /// The handshake's effort step has run: a level asked for before the
    /// session is ready no longer reaches it.
    effort_stepped: bool,
    /// The newest level asked for after the effort step and before the
    /// session is ready. It is set through the live path once the
    /// handshake ends, and no handshake confirmation is shown over it.
    effort_wanted: Option<Wanted>,
    /// The mode the running turn's prompt was sent under: opencode runs a
    /// prompt under the agent it started with.
    turn_mode: Option<Mode>,
    /// Why Octet cancelled the running turn: it started a subagent that
    /// cannot ask for approval (see `stop_subtask`).
    subtask_stopped: Option<String>,
    /// The subagent calls made on opencode 2.x while the turn's mode asks,
    /// each with when it must have refused it (see `stop_subtask`).
    subagents: HashMap<String, Instant>,
    /// The commands opencode lists, and their definitions as Octet read
    /// them, to check a command before it is sent while the mode asks.
    commands: commands::Commands,
    /// When a running subagent's silence is reported (see `watch_subagent`).
    subagent_quiet: Option<Instant>,
    /// That silence has been reported this turn.
    subagent_noted: bool,
}

/// Notes a session of a 2.x that starts in, or is sent to, a `mode` that does
/// not ask. What makes opencode ask is checked, and set, only as it starts
/// (see [`check`] and [`ignore_saved_approvals`]), and the model may since
/// have undone it: it could have given the session permissions of its own, or
/// the configuration a policy. So Octet does not switch such a session to a
/// mode that asks; the interface reconnects instead (see
/// [`super::Handle::mode_needs_reconnect`]).
fn note_left_asking(core: &Core, mode: Mode) {
    if version::of(&core.config) == Generation::Two && !asks(mode) {
        core.asks_anew.store(true, Ordering::SeqCst);
    }
}

/// Why opencode's command `name` (`None`: one it did not name) cannot run
/// as a subagent under `mode`, ending with `done`, what Octet did about it;
/// `None` when `mode` lets opencode decide. opencode passes on only the
/// approval requests of the sessions opened over ACP: a subagent's would
/// wait for ever, unseen.
fn subtask_refusal(name: Option<&str>, mode: Mode, done: &str) -> Option<String> {
    let command = name.map_or_else(
        || "a command".to_owned(),
        |name| format!("/{}", short(name)),
    );
    matches!(mode, Mode::Ask | Mode::AcceptEdits).then(|| {
        format!(
            "opencode runs {command} in a subagent, whose approval requests it never passes on to Octet; \
             subagents are off in {}, so {done}. In auto, opencode's own permission settings decide",
            mode.label()
        )
    })
}

impl Protocol for OpencodeProtocol {
    fn effort_summary(&self, set: Option<&str>) -> Option<String> {
        let model = short(self.model.as_deref().unwrap_or("default"));
        self.effort
            .summary(&format!("opencode's model {model}"), set)
    }

    fn launch_args(config: &Config) -> Vec<OsString> {
        launch_args(config)
    }

    fn answer(wire: &Value, allow: bool) -> Value {
        acp::permission_reply(wire, allow, PERMISSION_IDS)
    }

    fn allow_withheld(wire: &Value) -> bool {
        acp::allow_withheld(wire)
    }

    fn mode_change_pending(&self) -> bool {
        self.switches.pending()
    }

    fn mode_unsettled(&self) -> Option<Mode> {
        self.switches.unsettled()
    }

    fn take_switch_timed_out(&mut self) -> bool {
        self.switches.take_timed_out()
    }

    /// A slash command waits while Octet reads the definitions its check
    /// needs (see `commands::Commands::verdict`); it names the command.
    fn must_wait(&mut self, core: &Core, command: &Command) -> Option<String> {
        let prompt = match command {
            Command::Prompt(text) => vec![json!({"type": "text", "text": text})],
            Command::PromptWithDisplay { wire, .. } => vec![json!({"type": "text", "text": wire})],
            Command::Skill { name, args, .. } => skill_prompt(name, args),
            Command::Compact => vec![json!({"type": "text", "text": "/compact"})],
            _ => return None,
        };
        let (name, args) = slash_command(&prompt)?;
        if shell_refusal(&name, &args, core.mode).is_some() {
            return None;
        }
        let verdict = self.commands.verdict(
            commands::Launch::of(&core.config),
            core.limits.command_check,
            &name,
            &args,
            core.mode,
        );
        (verdict == commands::Verdict::Wait).then(|| short(&name))
    }

    fn waiting(&mut self) -> bool {
        self.commands.reading()
    }

    fn wait_over(&mut self) -> impl Future<Output = ()> + Send {
        self.commands.finished()
    }

    fn deadline(&self) -> Option<Instant> {
        [
            self.switches.deadline(),
            self.probe_wait,
            self.subagent_quiet,
        ]
        .into_iter()
        .flatten()
        .chain(self.subagents.values().copied())
        .min()
    }

    /// A switch opencode has not confirmed in time is reported, and kept in
    /// case opencode confirms it late. A probe whose commands never came
    /// settles for the models. A quiet subagent is reported. A subagent that
    /// opencode 2.x did not refuse in time stops the turn.
    async fn on_deadline(&mut self, core: &mut Core) -> Result<(), DriverError> {
        self.switches.report_expired(core, PROVIDER.title)?;
        self.probe_timed_out(core)?;
        self.report_quiet_subagent(core)?;
        if self.subagents.values().any(|at| *at <= Instant::now()) {
            self.stop_subagent(core).await?;
        }
        Ok(())
    }

    /// Only frames for this session count: another session's chatter is
    /// not progress.
    fn is_progress(&self, core: &Core, frame: &Value) -> bool {
        acp::for_session(frame, &core.session)
    }

    fn turn_started(&mut self) {
        self.cancel_sent = false;
        self.tools.clear();
        self.folders.clear();
        self.shown.clear();
        self.turn_mode = None;
        self.subtask_stopped = None;
        self.subagents.clear();
        self.subagent_quiet = None;
        self.subagent_noted = false;
    }

    /// A probe that ends before it has its catalog (an error, or the
    /// caller giving up) still deletes the session it opened. One that
    /// deletes over the protocol does so here in any case: the reply must
    /// come before the process is stopped.
    async fn stopping(&mut self, core: &mut Core) {
        if !core.config.catalog_only {
            return;
        }
        if self.deletes_sessions {
            self.delete_over_protocol(core).await;
        } else {
            self.delete_probe_session(core);
        }
    }

    /// Says when the user's `OPENCODE_CONFIG_CONTENT` had to be ignored or
    /// replaced, then sends `initialize`, offering no client capabilities.
    async fn initialize(&mut self, core: &mut Core) -> Result<(), DriverError> {
        let (user, unreadable) = user_content();
        if let Some(notice) = unreadable {
            core.emit(Event::Notice(notice.to_owned()))?;
        }
        if let Some(notice) = user_objects(user.as_deref()).2 {
            core.emit(Event::Notice(notice))?;
        }
        note_left_asking(core, core.config.mode);
        let params = json!({"protocolVersion": 1, "clientCapabilities": {}});
        self.request(core, Outstanding::Initialize, "initialize", params)
            .await
    }

    /// Images go inline after the text (see `send_blocks`).
    async fn send_prompt(
        &mut self,
        core: &mut Core,
        text: &str,
        images: &[ImageAttachment],
    ) -> Result<(), DriverError> {
        self.send_blocks(core, vec![json!({"type": "text", "text": text})], images)
            .await
    }

    /// A skill is one of opencode's slash commands, `/name args`. Context is
    /// never sent with it: opencode 1.18.25 joins every text block of the
    /// prompt into the command's arguments, substitutes them into its
    /// template and runs each `` !`cmd` `` of the result in its shell before
    /// any permission applies, and earlier conversation holds replies and
    /// tool output. The interface keeps it for the next prompt instead.
    async fn send_skill(
        &mut self,
        core: &mut Core,
        name: &str,
        _path: Option<&Path>,
        args: &str,
        context: Option<&str>,
    ) -> Result<(), DriverError> {
        if context.is_some_and(|context| !context.is_empty()) {
            core.emit(Event::Notice(format!(
                "opencode runs a command's text through its shell, so Octet did not send the earlier \
                 conversation with it (/{})",
                short(name)
            )))?;
        }
        self.send_blocks(core, skill_prompt(name, args), &[]).await
    }

    /// Compaction is the prompt `/compact`. opencode 1.18.25 never lists that
    /// command, yet summarizes the session for it (`session.summarize`) when
    /// no command of that name is listed; one that is runs instead.
    async fn compact(&mut self, core: &mut Core) -> Result<(), DriverError> {
        self.send_prompt(core, "/compact", &[]).await
    }

    /// Sends the `session/cancel` notification. opencode then ends the
    /// prompt with `end_turn`, which this turn reads as interrupted.
    async fn interrupt(&mut self, core: &mut Core) -> Result<(), DriverError> {
        self.cancel_sent = true;
        core.send(acp::cancel(&core.session)).await
    }

    /// Sets the agent that carries `target`. The mode changes only when
    /// opencode confirms it. While eight earlier switches wait unconfirmed,
    /// another is refused (see `acp::Switches::refuse_when_full`).
    async fn set_mode(&mut self, core: &mut Core, target: Mode) -> Result<(), DriverError> {
        if self.switches.refuse_when_full(core, PROVIDER.title)? {
            return Ok(());
        }
        if core.asks_anew.load(Ordering::SeqCst) && asks(target) {
            let mode = target.label();
            core.emit(Event::Notice(format!(
                "opencode did not switch to {mode}: this session has been in a mode that does \
                 not ask, and Octet checks that opencode 2 will ask only as it starts it. To continue \
                 the session in {mode}, start Octet with --engine opencode --mode {mode} --resume {}",
                core.session
            )))?;
            return core.emit(Event::ModeChanged(core.mode));
        }
        // Set as it is sent: opencode may apply it whatever its reply.
        note_left_asking(core, target);
        let switch = Switch {
            target,
            mid_turn: core.phase.is_running(),
        };
        self.set_option(core, Outstanding::Switch(switch), "mode", agent(target))
            .await?;
        self.switches.sent(
            self.requests.last_id(),
            target,
            deadline_after(core.limits.mode_confirm),
        );
        Ok(())
    }

    /// Sets the effort option, live. A level the model does not list is
    /// refused here, unsent, and the interface goes back to the level in
    /// force. `/effort default` sets the level the model started at, when
    /// opencode reported one; otherwise opencode keeps its level, and with
    /// levels not yet reported Octet says so instead of claiming a reset.
    async fn set_effort(
        &mut self,
        core: &mut Core,
        effort: Option<String>,
    ) -> Result<bool, DriverError> {
        if !core.phase.is_ready() {
            if self.effort_stepped {
                // Set once the handshake ends; the newest request wins.
                self.effort_wanted = Some(Wanted { level: effort });
            } else {
                // The handshake's effort step takes it.
                core.config.effort = effort;
            }
            return Ok(true);
        }
        let option = self.effort.listed();
        let request = match effort {
            Some(level) => {
                if let Some(refusal) = self.effort_refusal(&level) {
                    core.emit(Event::Notice(refusal))?;
                    core.emit(Event::Effort(core.config.effort.clone()))?;
                    return Ok(true);
                }
                EffortRequest {
                    value: level.clone(),
                    level: Some(level),
                    handshake: false,
                }
            }
            None if matches!(self.effort, Efforts::Unknown) => {
                // Nothing says where the model started: claiming its default
                // without sending one would be untrue.
                const WHY: &str = "it has not reported its model's default level";
                let notice = match &core.config.effort {
                    Some(level) => format!("opencode keeps effort {}: {WHY}", short(level)),
                    None => format!("opencode keeps its current effort level: {WHY}"),
                };
                core.emit(Event::Notice(notice))?;
                core.emit(Event::Effort(core.config.effort.clone()))?;
                return Ok(true);
            }
            None => match option.map(|option| (&option.current, &option.default)) {
                Some((current, Some(default))) if current.as_ref() != Some(default) => {
                    EffortRequest {
                        value: default.clone(),
                        level: None,
                        handshake: false,
                    }
                }
                Some((Some(current), None)) => {
                    let notice = format!(
                        "opencode keeps effort {} until the model changes",
                        short(current)
                    );
                    core.config.effort = None;
                    core.emit(Event::Notice(notice))?;
                    return Ok(true);
                }
                _ => {
                    // Already at the model's own level, or it has none.
                    core.config.effort = None;
                    core.emit(Event::Effort(None))?;
                    core.emit(Event::Notice(super::driver::effort_notice(
                        None,
                        core.phase.is_running(),
                    )))?;
                    return Ok(true);
                }
            },
        };
        self.send_effort(core, request).await?;
        Ok(true)
    }

    async fn on_frame(&mut self, core: &mut Core, v: Value) -> Result<(), DriverError> {
        let method = v["method"].as_str().unwrap_or("");
        if method.is_empty() {
            return self.response(core, &v).await;
        }
        if v.get("id").is_some() {
            // What the request's tool call named earlier this turn.
            let id = v
                .pointer("/params/toolCall/toolCallId")
                .and_then(Value::as_str)
                .map(one_line);
            let known = id
                .as_ref()
                .and_then(|id| self.tools.get(id))
                .map(|(_, target)| target.clone())
                .filter(|target| !target.is_empty());
            let folder = id.and_then(|id| self.folders.get(&id).cloned());
            let mode = self.turn_mode.unwrap_or(core.mode);
            return server_request(core, v, mode, known.as_deref(), folder.as_deref()).await;
        }
        if method != "session/update" || !acp::names_session(&v, &core.session) {
            return Ok(());
        }
        let update = &v["params"]["update"];
        if self.subagent_quiet.is_some() {
            // The turn is not quiet.
            self.subagent_quiet = Some(deadline_after(core.limits.subagent_quiet));
        }
        match update["sessionUpdate"].as_str().unwrap_or("") {
            "available_commands_update" => {
                let list = &update["availableCommands"];
                if core.config.catalog_only {
                    return self.probe_listed(core, list);
                }
                // Read the definitions now, in every mode: opencode loads
                // them once, now, and a command need not wait for them.
                let launch = commands::Launch::of(&core.config);
                let running = self.turn_mode.filter(|_| core.phase.is_running());
                self.commands
                    .listed(list, launch, core.limits.command_check, running);
                core.emit(Event::Skills(acp::commands(list)))
            }
            // A resume replays the session's history before any prompt: it
            // is not this turn's output.
            _ if !core.phase.is_running() => Ok(()),
            "agent_message_chunk" => match update["content"]["text"].as_str() {
                Some(text) if update["content"]["type"] == "text" => {
                    core.emit(Event::Text(text.into()))
                }
                _ => Ok(()),
            },
            "tool_call" | "tool_call_update" => {
                self.tool(core, update)?;
                self.watch_subagent(core, update);
                self.stop_subtask(core, update).await
            }
            _ => Ok(()),
        }
    }
}

impl OpencodeProtocol {
    /// Watches a subagent `update` starts or ends (opencode's `task`, its
    /// only `think` tool) in an `auto` or `full-access` turn, where opencode
    /// lets it run: opencode never passes on the subagent's permission
    /// requests, so one its own settings ask for waits unseen. Once the turn has been quiet for
    /// `Limits::subagent_quiet` after the subagent starts, Octet says so,
    /// once a turn (see `report_quiet_subagent`).
    fn watch_subagent(&mut self, core: &Core, update: &Value) {
        if update["kind"] != "think"
            || !matches!(self.turn_mode, Some(Mode::Auto | Mode::FullAccess))
            || !core.phase.is_running()
        {
            return;
        }
        self.subagent_quiet = match update["status"].as_str() {
            Some("completed" | "failed") => None,
            _ if self.subagent_noted => None,
            _ => Some(deadline_after(core.limits.subagent_quiet)),
        };
    }

    /// Says a quiet subagent may be waiting for a permission, once its
    /// deadline has passed.
    fn report_quiet_subagent(&mut self, core: &Core) -> Result<(), DriverError> {
        if self.subagent_quiet.is_none_or(|at| Instant::now() < at) {
            return Ok(());
        }
        self.subagent_quiet = None;
        if !core.phase.is_running() {
            return Ok(());
        }
        self.subagent_noted = true;
        core.emit(Event::Notice(
            "opencode's subagent has gone quiet: it may still be working, or waiting for a permission \
             Octet cannot show; Esc cancels"
                .to_owned(),
        ))
    }

    /// Cancels the running turn when `update` is a subagent's `task` call
    /// (opencode's only `think` tool) and the turn's mode asks: opencode
    /// never passes the subagent's approval requests on, so it would wait
    /// for ever. The asking agents deny `task` to the model, so on 1.x such a
    /// call comes from a command that runs as a subagent. The turn then ends,
    /// failed, saying why (see `prompt_ended`).
    ///
    /// opencode 2.x, which Octet sends no command, announces the model's call
    /// too: as `pending` when the model starts to write it, as `in_progress`
    /// when the call is made, and only then fails it, as its agent denies it.
    /// So there a call that fails changes nothing; one that ends otherwise or
    /// shows output, or that has not failed [`SUBAGENT_REFUSAL`] after it was
    /// made, stops the turn. One still being written has started nothing,
    /// however long that takes: if it never ends, `Limits::turn_idle` ends
    /// the silent turn.
    async fn stop_subtask(&mut self, core: &mut Core, update: &Value) -> Result<(), DriverError> {
        if update["kind"] != "think"
            || core.phase != Phase::InTurn
            || self.subtask_stopped.is_some()
        {
            return Ok(());
        }
        if version::of(&core.config) == Generation::Two {
            if !self.turn_mode.is_some_and(asks) {
                return Ok(());
            }
            let id = update["toolCallId"].as_str().unwrap_or_default();
            let shows = |field: &str| {
                !matches!(&update[field], Value::Null)
                    && update[field]
                        .as_array()
                        .is_none_or(|parts| !parts.is_empty())
            };
            match update["status"].as_str() {
                Some("failed") => {
                    self.subagents.remove(id);
                }
                Some("pending") if !shows("content") && !shows("rawOutput") => {}
                Some("in_progress")
                    if !shows("content")
                        && !shows("rawOutput")
                        && (self.subagents.len() < MAX_TOOLS
                            || self.subagents.contains_key(id)) =>
                {
                    self.subagents
                        .entry(id.to_owned())
                        .or_insert_with(|| deadline_after(SUBAGENT_REFUSAL));
                }
                _ => return self.stop_subagent(core).await,
            }
            return Ok(());
        }
        let name = update
            .pointer("/rawInput/command")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let Some(refusal) = self
            .turn_mode
            .and_then(|mode| subtask_refusal(name, mode, "Octet stopped the turn"))
        else {
            return Ok(());
        };
        self.stop_turn(core, refusal).await
    }

    /// Cancels the running turn because opencode 2.x did not refuse a
    /// subagent the model called (see `stop_subtask`).
    async fn stop_subagent(&mut self, core: &mut Core) -> Result<(), DriverError> {
        self.subagents.clear();
        if core.phase != Phase::InTurn {
            return Ok(());
        }
        let mode = self.turn_mode.unwrap_or(core.mode).label();
        self.stop_turn(
            core,
            format!(
                "opencode did not refuse a subagent, although subagents are off in {mode}; what one does \
                 may never be put to you, so Octet stopped the turn. In auto, opencode's own permission \
                 settings decide"
            ),
        )
        .await
    }

    /// Cancels the running turn, which then ends failed, saying `refusal`
    /// (see `prompt_ended`).
    async fn stop_turn(&mut self, core: &mut Core, refusal: String) -> Result<(), DriverError> {
        self.subtask_stopped = Some(refusal);
        core.phase = Phase::Interrupting;
        <Self as Protocol>::interrupt(self, core).await?;
        core.deadline = deadline_after(core.limits.interrupt);
        core.deny_all_pending().await
    }

    /// Sends the prompt `prompt`, with `images` inline as base64 blocks
    /// after it, read now; an image that cannot be read fails the turn, and
    /// so, while the mode asks, does a command whose arguments hold shell
    /// (see `shell_refusal`) or that Octet cannot check or would run
    /// unasked (see `commands::refusal`). Nothing is sent then.
    async fn send_blocks(
        &mut self,
        core: &mut Core,
        mut prompt: Vec<Value>,
        images: &[ImageAttachment],
    ) -> Result<(), DriverError> {
        if let Some(refusal) = blocks_refusal(&prompt, core.mode) {
            return fail_turn(core, refusal);
        }
        if let Some((name, args)) = slash_command(&prompt) {
            // 2.x's refusal of every command comes first: what
            // `shell_refusal` says of auto holds on 1.x only.
            if let Some(refusal) = self
                .commands
                .unfollowed_refusal(&name)
                .or_else(|| shell_refusal(&name, &args, core.mode))
            {
                return fail_turn(core, refusal);
            }
            let launch = commands::Launch::of(&core.config);
            let limit = core.limits.command_check;
            match self
                .commands
                .verdict(launch, limit, &name, &args, core.mode)
            {
                commands::Verdict::Send => {}
                commands::Verdict::Refuse(refusal) => return fail_turn(core, refusal),
                // The driver holds a command until its check can be made
                // (`must_wait`); one that reaches here unchecked is not sent.
                commands::Verdict::Wait => {
                    return fail_turn(
                        core,
                        format!(
                            "Octet has not finished reading opencode's commands, so it did not send /{}; \
                             send it again",
                            short(&name)
                        ),
                    );
                }
            }
        }
        self.turn_mode = Some(core.mode);
        let Some(blocks) = acp::image_blocks(core, PROVIDER.title, images).await? else {
            return Ok(());
        };
        prompt.extend(blocks);
        self.commands.turn_sent(core.mode);
        let params = json!({"sessionId": core.session, "prompt": prompt});
        self.request(core, Outstanding::Prompt, "session/prompt", params)
            .await
    }

    /// Why opencode's model cannot take `level`, from its last reported
    /// options; `None` when it lists the level or its levels are unknown.
    fn effort_refusal(&self, level: &str) -> Option<String> {
        let model = short(self.model.as_deref().unwrap_or("default"));
        match &self.effort {
            Efforts::Absent => Some(format!("opencode's model {model} has no effort levels")),
            Efforts::Listed(option) if !option.values.iter().any(|value| value == level) => {
                let levels = match option.values.split_last() {
                    Some((last, [])) => last.clone(),
                    Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
                    None => "no levels".to_owned(),
                };
                Some(format!("opencode's model {model} takes effort {levels}"))
            }
            // Unknown levels are sent, and opencode decides.
            Efforts::Unknown | Efforts::Listed(_) => None,
        }
    }

    /// The handshake's effort step, after the model and before the agent:
    /// the level the user asked for, when the model takes it. A level it
    /// does not take is dropped with a notice; effort is not a safety
    /// property, so the session carries on either way.
    async fn effort_step(&mut self, core: &mut Core) -> Result<(), DriverError> {
        self.effort_stepped = true;
        if let Some(level) = core.config.effort.clone() {
            let current = self
                .effort
                .listed()
                .and_then(|option| option.current.as_deref());
            if let Some(refusal) = self.effort_refusal(&level) {
                core.emit(Event::Notice(refusal))?;
                core.config.effort = None;
                core.emit(Event::Effort(None))?;
            } else if current != Some(level.as_str()) {
                let request = EffortRequest {
                    value: level.clone(),
                    level: Some(level),
                    handshake: true,
                };
                return self.send_effort(core, request).await;
            }
        }
        self.set_agent(core).await
    }

    /// Sends `request`'s `effort` value.
    async fn send_effort(
        &mut self,
        core: &Core,
        request: EffortRequest,
    ) -> Result<(), DriverError> {
        let value = request.value.clone();
        self.set_option(core, Outstanding::SetEffort(request), "effort", &value)
            .await
    }

    /// An effort reply. A confirmation records the level and tells the
    /// interface; a refusal is reported and the interface goes back to the
    /// level in force. The handshake then sets the agent; while a newer
    /// level waits for the handshake's end, the interface keeps showing it.
    async fn effort_set(
        &mut self,
        core: &mut Core,
        v: &Value,
        request: EffortRequest,
    ) -> Result<(), DriverError> {
        if let Some(error) = v.get("error") {
            core.emit(Event::Notice(format!(
                "opencode did not set effort {}: {}",
                short(&request.value),
                acp::error_text(error)
            )))?;
            if request.handshake {
                core.config.effort = None;
            }
            if !request.handshake || self.effort_wanted.is_none() {
                core.emit(Event::Effort(core.config.effort.clone()))?;
            }
        } else {
            let options = &v["result"]["configOptions"];
            if options.is_array() {
                self.note_options(options);
            } else if let Efforts::Listed(option) = &mut self.effort {
                // A reply without the options still confirms the value sent:
                // `/effort default` must know the level moved.
                option.current = Some(request.value.clone());
            }
            core.config.effort.clone_from(&request.level);
            if !request.handshake || self.effort_wanted.is_none() {
                core.emit(Event::Effort(request.level.clone()))?;
            }
            if !request.handshake {
                core.emit(Event::Notice(super::driver::effort_notice(
                    request.level.as_deref(),
                    core.phase.is_running(),
                )))?;
            }
        }
        if request.handshake {
            self.set_agent(core).await
        } else {
            Ok(())
        }
    }

    /// Sends one of Octet's requests and records what its reply answers.
    async fn request(
        &mut self,
        core: &Core,
        kind: Outstanding,
        method: &str,
        params: Value,
    ) -> Result<(), DriverError> {
        self.requests.send(core, kind, method, params).await
    }

    /// Sets the session's `option` to `value`.
    async fn set_option(
        &mut self,
        core: &Core,
        kind: Outstanding,
        option: &str,
        value: &str,
    ) -> Result<(), DriverError> {
        let params = json!({"sessionId": core.session, "configId": option, "value": value});
        self.request(core, kind, "session/set_config_option", params)
            .await
    }

    /// Replies to Octet's own requests, matched by the request they answer.
    async fn response(&mut self, core: &mut Core, v: &Value) -> Result<(), DriverError> {
        let Some(kind) = self.requests.answered(v, !core.phase.is_ready())? else {
            return Ok(());
        };
        match kind {
            Outstanding::Initialize => self.handshaken(core, v).await,
            Outstanding::Open(resumed) => self.opened(core, v, resumed).await,
            Outstanding::SetModel => self.model_set(core, v).await,
            Outstanding::SetMode(target) => self.mode_set(core, v, target).await,
            Outstanding::Switch(switch) => self.switched(core, v, switch),
            Outstanding::SetEffort(request) => self.effort_set(core, v, request).await,
            Outstanding::Prompt => self.prompt_ended(core, v),
            Outstanding::DeleteSession => Ok(()),
        }
    }

    /// The handshake's reply: open, resume or fork the session. A probe
    /// opens a new one, since it only reads the catalog.
    async fn handshaken(&mut self, core: &mut Core, v: &Value) -> Result<(), DriverError> {
        if let Some(error) = v.get("error") {
            return Err(
                format!("opencode initialization failed: {}", acp::error_text(error)).into(),
            );
        }
        core.phase = Phase::Handshaken;
        let version = v
            .pointer("/result/agentInfo/version")
            .and_then(Value::as_str);
        let launched = version::of(&core.config);
        let generation = version.map_or(launched, version::generation);
        if (launched, generation) == (Generation::One, Generation::Two) {
            // Its asking agents lack what a 2.x needs (see `launch_env_for`).
            return Err(format!(
                "opencode changed to {} while Octet started it as a 1.x; connect again",
                short(version.unwrap_or_default())
            )
            .into());
        }
        if let Some(notice) = self.commands.reported(version, generation)
            && !core.config.catalog_only
        {
            core.emit(Event::Notice(notice))?;
        }
        let can_delete = "/result/agentCapabilities/sessionCapabilities/delete";
        self.deletes_sessions = generation == Generation::Two
            && v.pointer(can_delete).is_some_and(|can| !can.is_null());
        let config = &core.config;
        let mut params = json!({"cwd": config.cwd, "mcpServers": []});
        let (method, resumed) = match &config.resume {
            Some(id) if !config.catalog_only => {
                params["sessionId"] = json!(id);
                if config.fork {
                    ("session/fork", None)
                } else {
                    ("session/resume", Some(id.clone()))
                }
            }
            _ => ("session/new", None),
        };
        self.request(core, Outstanding::Open(resumed), method, params)
            .await
    }

    /// The session is open: its catalog goes out, then the model the user
    /// asked for (when it is not already current) and the mode's agent.
    async fn opened(
        &mut self,
        core: &mut Core,
        v: &Value,
        resumed: Option<String>,
    ) -> Result<(), DriverError> {
        if let Some(error) = v.get("error") {
            return Err(format!(
                "opencode could not open the session: {}",
                acp::error_text(error)
            )
            .into());
        }
        let result = &v["result"];
        core.session = result["sessionId"]
            .as_str()
            .filter(|id| valid_identifier(id))
            .map(str::to_owned)
            .or(resumed)
            .ok_or("opencode could not open the session")?;
        self.note_options(&result["configOptions"]);
        core.emit(Event::Models(acp::catalog(&result["configOptions"])))?;
        if core.config.catalog_only {
            // A probe takes the models with the commands, which follow the
            // session's reply; it waits a little for them.
            self.probe_wait = Some(deadline_after(PROBE_COMMANDS_WAIT));
            return Ok(());
        }
        match core.config.model.clone() {
            Some(model) if self.model.as_deref() != Some(model.as_str()) => {
                self.set_option(core, Outstanding::SetModel, "model", &model)
                    .await
            }
            _ => self.effort_step(core).await,
        }
    }

    /// The handshake's last step: the agent that carries the session's mode.
    async fn set_agent(&mut self, core: &Core) -> Result<(), DriverError> {
        let target = core.mode;
        self.set_option(core, Outstanding::SetMode(target), "mode", agent(target))
            .await
    }

    /// The model's reply; the effort and the agent are set next. A refusal
    /// stops the session: going on would run the user's prompts on
    /// opencode's own default, a model (and perhaps a bill) they never
    /// chose. A new model may start at another level, so its levels are
    /// what its reply reports.
    async fn model_set(&mut self, core: &mut Core, v: &Value) -> Result<(), DriverError> {
        let requested = core.config.model.clone().unwrap_or_default();
        if let Some(error) = v.get("error") {
            return Err(format!(
                "opencode refused the model {}: {}",
                short(&requested),
                acp::error_text(error)
            )
            .into());
        }
        // A reply without the options still confirms the request.
        self.model = Some(requested).filter(|model| valid_identifier(model));
        self.effort = Efforts::Unknown;
        self.note_options(&v["result"]["configOptions"]);
        self.effort_step(core).await
    }

    /// The agent's reply ends the handshake: ready, with the model and the
    /// mode, after setting a level the user asked for meanwhile (when it is
    /// not the one opencode confirmed). An agent opencode refuses, or a reply
    /// naming another agent, stops the session: whatever agent it kept may
    /// ask for less than the mode the user chose, so it must never act
    /// under it.
    async fn mode_set(
        &mut self,
        core: &mut Core,
        v: &Value,
        target: Mode,
    ) -> Result<(), DriverError> {
        let wanted = agent(target);
        let refusal = self.agent_refusal(v, target).map(|refusal| match refusal {
            Refusal::Error(message) => message,
            Refusal::Reported { shown, .. } => {
                format!("opencode reported agent {shown} instead of {wanted}")
            }
        });
        if let Some(reason) = refusal {
            return Err(format!(
                "opencode would not switch to agent {wanted} ({reason}); Octet stopped the session so opencode never acts outside the mode you chose"
            )
            .into());
        }
        self.agent = Some(wanted.to_owned());
        core.phase = Phase::Idle;
        if let Some(Wanted { level }) = self.effort_wanted.take()
            && level != core.config.effort
        {
            <Self as Protocol>::set_effort(self, core, level).await?;
        }
        core.emit(Event::Ready {
            session: core.session.clone(),
        })?;
        if let Some(model) = &self.model {
            core.emit(Event::ModelSelected(model.clone()))?;
        }
        core.adopt_mode(Some((mode_of(wanted), wanted.to_owned())))
    }

    /// Why the reply `v` to setting the agent for `target` does not confirm
    /// it, or `None` when it does. A reply without the options still
    /// confirms the request; one naming another agent does not.
    fn agent_refusal(&mut self, v: &Value, target: Mode) -> Option<Refusal> {
        if let Some(error) = v.get("error") {
            return Some(Refusal::Error(acp::error_text(error)));
        }
        let options = &v["result"]["configOptions"];
        self.note_options(options);
        let reported = &acp::option(options, "mode")["currentValue"];
        (!reported.is_null() && reported.as_str() != Some(agent(target))).then(|| {
            Refusal::Reported {
                agent: reported.as_str().map(str::to_owned),
                shown: reported
                    .as_str()
                    .map_or_else(|| short(&reported.to_string()), short),
            }
        })
    }

    /// A live switch's reply. Only a confirmation changes the mode. An
    /// error, or a reply naming the agent already in force, is reported and
    /// the session keeps its mode. A reply naming any other agent stops the
    /// session: opencode may then ask for less than the header shows. A
    /// reply after the switch timed out is handled the same way. opencode
    /// applies an agent at the next `session/prompt`, so a switch sent
    /// mid-turn, and confirmed while that turn runs, says the running turn
    /// keeps its mode.
    fn switched(&mut self, core: &mut Core, v: &Value, switch: Switch) -> Result<(), DriverError> {
        let Switch { target, mid_turn } = switch;
        let late = self.switches.answered(v);
        if let Some(refusal) = self.agent_refusal(v, target) {
            let reason = match refusal {
                Refusal::Error(message) => message,
                Refusal::Reported { agent: kept, shown } => {
                    if kept.as_deref() != Some(agent(core.mode)) {
                        return Err(format!(
                            "opencode switched to agent {shown} instead of {}; Octet stopped the session so opencode never acts outside the mode you chose",
                            agent(target)
                        )
                        .into());
                    }
                    format!("opencode reported agent {shown}")
                }
            };
            core.emit(Event::Notice(format!(
                "opencode did not switch to {}: {reason}",
                target.label()
            )))?;
            // The header was already put back when the switch timed out.
            return if late {
                Ok(())
            } else {
                core.emit(Event::ModeChanged(core.mode))
            };
        }
        self.agent = Some(agent(target).to_owned());
        core.mode = target;
        if late {
            core.emit(Event::Notice(format!(
                "opencode confirmed the switch to {} late",
                target.label()
            )))?;
        }
        core.emit(Event::ModeChanged(target))?;
        if mid_turn && core.phase.is_running() {
            core.emit(Event::Notice(
                super::mode_next_turn_notice(PROVIDER.steer).into(),
            ))?;
        }
        Ok(())
    }

    /// A probe's commands arrived: they go out as its skills, then the probe
    /// is done. A repeated list, after that, is not the probe's.
    fn probe_listed(&mut self, core: &Core, list: &Value) -> Result<(), DriverError> {
        if self.probe_wait.take().is_none() {
            return Ok(());
        }
        core.emit(Event::Skills(acp::commands(list)))?;
        self.finish_probe(core)
    }

    /// A probe whose commands did not come in time is done with the models
    /// alone.
    fn probe_timed_out(&mut self, core: &Core) -> Result<(), DriverError> {
        if !acp::passed(&mut self.probe_wait) {
            return Ok(());
        }
        self.finish_probe(core)
    }

    /// The probe has what it came for: it says so, and its session, which
    /// only read the catalog, is deleted so the user's history keeps no
    /// empty session (as the probe stops, when that goes over the protocol).
    fn finish_probe(&mut self, core: &Core) -> Result<(), DriverError> {
        if !self.deletes_sessions {
            self.delete_probe_session(core);
        }
        core.emit(Event::Ready {
            session: String::new(),
        })
    }

    /// Asks opencode to delete the probe's session, once, when it has one,
    /// and waits for its reply, for at most [`SESSION_DELETE_WAIT`].
    async fn delete_over_protocol(&mut self, core: &mut Core) {
        if self.probe_deleted || core.session.is_empty() {
            return;
        }
        self.probe_deleted = true;
        let params = json!({"sessionId": core.session});
        let sent = self
            .request(core, Outstanding::DeleteSession, "session/delete", params)
            .await;
        if sent.is_err() {
            return;
        }
        let id = self.requests.last_id();
        let _ = tokio::time::timeout(SESSION_DELETE_WAIT, async {
            while let Ok(Some(frame)) = core.process.next_frame().await {
                if frame["id"] == id && frame.get("method").is_none() {
                    break;
                }
            }
        })
        .await;
    }

    /// Deletes the probe's session once, when it has one.
    fn delete_probe_session(&mut self, core: &Core) {
        if !self.probe_deleted && !core.session.is_empty() {
            self.probe_deleted = true;
            delete_session(&core.config, &core.session);
        }
    }

    /// Records the model, agent and effort levels `config_options` reports
    /// as current. Options without an `effort` one mean the model has no
    /// levels; a model's first report of its level is its default.
    fn note_options(&mut self, config_options: &Value) {
        let Some(list) = config_options.as_array() else {
            return;
        };
        let model = acp::current(config_options, "model").map(str::to_owned);
        let changed = model.is_some() && model != self.model;
        if let Some(model) = model {
            self.model = Some(model);
        }
        if let Some(agent) = acp::current(config_options, "mode") {
            self.agent = Some(agent.to_owned());
        }
        self.effort.note(list, "effort", changed);
        self.effort = name_the_default(std::mem::take(&mut self.effort));
    }

    /// The prompt's reply ends the turn, with its token count when it has one.
    fn prompt_ended(&mut self, core: &mut Core, v: &Value) -> Result<(), DriverError> {
        if !core.phase.is_running() {
            return Ok(());
        }
        self.tools.clear();
        self.folders.clear();
        self.shown.clear();
        self.subagents.clear();
        self.subagent_quiet = None;
        if let Some(refusal) = self.subtask_stopped.take() {
            return core.finish_turn(Outcome::Failed, Some(refusal));
        }
        if v["result"]["stopReason"] == "cancelled" && core.rejected && !self.cancel_sent {
            // opencode 2.x ends a prompt so once an approval is rejected;
            // 1.x ends it `end_turn`. Nobody cancelled it.
            return core.finish_turn(Outcome::Completed, None);
        }
        acp::end_prompt(core, v, self.cancel_sent, None)
    }

    /// A `tool_call` or `tool_call_update`: the call as it now stands. Its
    /// name is the title of its first frame; its target is the newest one a
    /// frame names (see `frame_target`).
    fn tool(&mut self, core: &Core, update: &Value) -> Result<(), DriverError> {
        let id = one_line(update["toolCallId"].as_str().unwrap_or_default());
        if let Some(folder) = acp::input_folder(&update["rawInput"])
            && !id.is_empty()
            && (self.folders.len() < MAX_TOOLS || self.folders.contains_key(&id))
        {
            self.folders.insert(id.clone(), folder.to_owned());
        }
        let target = acp::frame_target(update);
        let (name, target) = if let Some((name, known)) = self.tools.get_mut(&id) {
            if let Some(target) = target {
                *known = target;
            }
            (name.clone(), known.clone())
        } else {
            let name = update["title"]
                .as_str()
                .map(one_line)
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| "tool".to_owned());
            let target = target.unwrap_or_default();
            if !id.is_empty() && self.tools.len() < MAX_TOOLS {
                self.tools
                    .insert(id.clone(), (name.clone(), target.clone()));
            }
            (name, target)
        };
        let call = ToolCall {
            id,
            name,
            target,
            phase: acp::tool_phase(&update["status"]),
            detail: acp::content_text(&update["content"]),
        };
        if refused_as_unavailable(&call) {
            // Nothing ran.
            core.note_declined_call(&call.id);
        }
        if self.shown.changed(&call) {
            core.emit(Event::Tool(call))?;
        }
        Ok(())
    }
}

/// Whether opencode refused `call` because it does not offer the tool: 2.7.0
/// announces a call the model makes all the same, and then fails it with this
/// text. That is how the asking agents' denials of whole tools show.
fn refused_as_unavailable(call: &ToolCall) -> bool {
    let refusal = format!("No tool named \"{}\" is currently available", call.name);
    call.phase == ToolPhase::Failed && call.detail.starts_with(&refusal)
}

/// The value opencode 2.x lists among a model's effort levels for the
/// model's own default.
const DEFAULT_EFFORT: &str = "default";

/// `levels` with opencode 2.x's [`DEFAULT_EFFORT`] taken as what it is: the
/// value that goes back to the model's default, not a level on offer. A
/// model that lists nothing else has no levels.
fn name_the_default(levels: Efforts) -> Efforts {
    match levels {
        Efforts::Listed(mut option) if option.values.iter().any(|v| v == DEFAULT_EFFORT) => {
            option.values.retain(|value| value != DEFAULT_EFFORT);
            option.default = Some(DEFAULT_EFFORT.to_owned());
            if option.values.is_empty() {
                Efforts::Absent
            } else {
                Efforts::Listed(option)
            }
        }
        other => other,
    }
}

/// Deletes `session` with `opencode session delete`, on a task of its own:
/// neither the probe nor the session's shutdown waits for it, and its result
/// is ignored. The command is killed after [`SESSION_DELETE_LIMIT`], and when
/// the task is dropped with the runtime.
fn delete_session(config: &Config, session: &str) {
    // An ID that looks like an option must not be read as one.
    if session.starts_with('-') || !valid_identifier(session) {
        return;
    }
    let mut command = tokio::process::Command::new(&config.binary);
    command
        .args(["session", "delete", session])
        .envs(launch_env(config))
        .current_dir(&config.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    tokio::spawn(async move {
        let _ = tokio::time::timeout(SESSION_DELETE_LIMIT, command.status()).await;
    });
}

/// The prompt blocks that run the slash command `name`: `/name args`,
/// trimmed, in one block. opencode 1.18.25 runs a command only when the
/// prompt's text starts with `/`.
fn skill_prompt(name: &str, args: &str) -> Vec<Value> {
    let command = format!("/{name} {args}");
    vec![json!({"type": "text", "text": command.trim()})]
}

/// The command `prompt` runs and its arguments, read as opencode 1.18.25's
/// ACP agent reads them: every text block joined as it is, trimmed; a
/// command when that starts with `/` and a name follows at once; the
/// arguments are the words after the name, one space apart. `None` for a
/// plain prompt.
fn slash_command(prompt: &[Value]) -> Option<(String, String)> {
    let text: String = prompt
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    let rest = text.trim_matches(commands::js_space).strip_prefix('/')?;
    if rest.starts_with(commands::js_space) {
        return None;
    }
    let mut words = rest
        .split(commands::js_space)
        .filter(|word| !word.is_empty());
    let name = words.next()?.to_owned();
    Some((name, words.collect::<Vec<_>>().join(" ")))
}

/// Why `prompt` cannot be sent under `mode`: it holds a block other than
/// text or an image. opencode 1.18.25 turns a `resource` (and a
/// `resource_link` that is not a file) into text, which joins a command's
/// arguments or even starts a command, and Octet reads only text blocks
/// (see `slash_command`). `None` when it holds none, or `mode` lets
/// opencode decide. Octet itself sends only text and images.
fn blocks_refusal(prompt: &[Value], mode: Mode) -> Option<String> {
    if !matches!(mode, Mode::Ask | Mode::AcceptEdits) {
        return None;
    }
    let kind = prompt
        .iter()
        .map(|block| block["type"].as_str().unwrap_or("untyped"))
        .find(|kind| !matches!(*kind, "text" | "image"))?;
    Some(format!(
        "The prompt holds a {} block, which opencode reads as text Octet cannot check; in {} Octet \
         sends opencode only text and images, and did not send it",
        short(kind),
        mode.label()
    ))
}

/// opencode's mark for a shell command that a command's text runs: each
/// `` !`cmd` `` of the expanded template is replaced by `cmd`'s output.
const SHELL_MARK: &str = "!`";

/// Why the command `name` cannot be sent with `args` under `mode`: the
/// arguments hold [`SHELL_MARK`], which opencode would run in its shell
/// before any permission check. `None` when they do not, or `mode` lets
/// opencode decide.
fn shell_refusal(name: &str, args: &str, mode: Mode) -> Option<String> {
    (matches!(mode, Mode::Ask | Mode::AcceptEdits) && args.contains(SHELL_MARK)).then(|| {
        format!(
            "The arguments of /{} hold or complete `!`…``, which opencode runs in its shell before it asks \
             for any permission; in {} Octet did not send it. In auto, opencode's own permission settings decide",
            short(name),
            mode.label()
        )
    })
}

/// Why opencode's reply to setting an agent is not a confirmation.
enum Refusal {
    /// An error reply, with its message.
    Error(String),
    /// A success reply naming another agent as current.
    Reported {
        /// The agent named, when it is a string.
        agent: Option<String>,
        /// The agent named, bounded for display.
        shown: String,
    },
}

/// A request from opencode. A permission request for this session's running
/// turn is shown to the user, who decides; anything else (another session's,
/// one while the turn is being cancelled, or no turn's) gets the stray
/// reply, with a notice, except a client capability's, which is refused
/// quietly. `known` and `folder` are the target and the folder the
/// request's tool call named earlier this turn; the folder is the one the
/// approval names when the request itself names none. A request for one of
/// [`GOES_ON_UNASKED`] while the turn's `mode` asks is refused, saying why.
async fn server_request(
    core: &mut Core,
    v: Value,
    mode: Mode,
    known: Option<&str>,
    folder: Option<&str>,
) -> Result<(), DriverError> {
    let method = v["method"].as_str().unwrap_or_default();
    let this_session = acp::names_session(&v, &core.session);
    if method == "session/request_permission" && this_session && core.phase == Phase::InTurn {
        let tool_call = &v["params"]["toolCall"];
        if let Some(tool) = tool_call["name"].as_str()
            && asks(mode)
            && GOES_ON_UNASKED.contains(&tool)
        {
            let notice = format!(
                "opencode asked to use {tool}, which can go on to run things without asking again; \
                 in {} Octet refused it",
                mode.label()
            );
            core.rejected = true;
            core.send(core.deny(&v, &notice)).await?;
            return core.emit(Event::Notice(notice));
        }
        let (detail, mut summary) =
            acp::approval(tool_call, known, PROVIDER.title, &core.config.cwd);
        if acp::input_folder(&tool_call["rawInput"]).is_none() && folder.is_some() {
            summary.cwd = Some(acp::folder_in(&core.config.cwd, folder));
        }
        return core.queue_approval(v, detail, summary).await;
    }
    // opencode 1.18.25 asks the client to write every edit it was allowed,
    // although Octet offers no file system; it has already written the file
    // itself, so the refusal, a client capability's, is nothing to report.
    acp::refuse_request(core, &v, PERMISSION_IDS, PROVIDER.title).await
}

/// opencode counterpart of `codex_stray_reply`: the reply to a request Octet
/// will not put in front of the user. A permission request is rejected with
/// its `reject_once` option; anything else (`fs/*` and `terminal/*`
/// included, which Octet does not offer) is an unsupported method. A frame
/// that is not a request gets none.
pub fn opencode_stray_reply(value: &Value) -> Option<Value> {
    acp::stray_reply(value, PERMISSION_IDS)
}

/// The permission options Octet answers with when a request lists none.
const PERMISSION_IDS: (&str, &str) = ("once", "reject");

/// Ends a turn that could not be sent, keeping the session.
fn fail_turn(core: &mut Core, message: String) -> Result<(), DriverError> {
    core.finish_turn(Outcome::Failed, Some(message))
}

/// What Octet says when `OPENCODE_CONFIG_CONTENT` is not a JSON object and
/// has to be replaced.
pub(super) const AGENT_NOTICE: &str =
    "OPENCODE_CONFIG_CONTENT is not a JSON object; Octet replaced it for this session";

/// What Octet says when `OPENCODE_CONFIG_CONTENT`'s `agent` is not a JSON
/// object and has to be replaced.
pub(super) const AGENT_OBJECT_NOTICE: &str =
    "OPENCODE_CONFIG_CONTENT's agent is not a JSON object; Octet replaced it for this session";
/// What Octet says when `OPENCODE_CONFIG_CONTENT` is not text and is left
/// out.
pub(super) const UTF8_NOTICE: &str =
    "OPENCODE_CONFIG_CONTENT is not valid UTF-8; Octet ignored it for this session";

/// The user's `OPENCODE_CONFIG_CONTENT`, read from the environment (see
/// `user_content_from`).
fn user_content() -> (Option<String>, Option<&'static str>) {
    user_content_from(std::env::var_os("OPENCODE_CONFIG_CONTENT"))
}

/// The user's `OPENCODE_CONFIG_CONTENT` as text, given its `value`, and the
/// notice when it is not valid UTF-8 and so is treated as absent.
fn user_content_from(value: Option<OsString>) -> (Option<String>, Option<&'static str>) {
    match value.map(OsString::into_string) {
        None => (None, None),
        Some(Ok(text)) => (Some(text), None),
        Some(Err(_)) => (None, Some(UTF8_NOTICE)),
    }
}

/// The agent that carries `mode`. `Auto` is opencode's own `build`, whose
/// permissions are the user's.
pub(super) fn agent(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => "octet-ask",
        Mode::AcceptEdits => "octet-accept-edits",
        Mode::Auto => "build",
        Mode::FullAccess => "octet-full-access",
    }
}

/// Whether `mode` is one in which opencode must ask before it acts.
fn asks(mode: Mode) -> bool {
    matches!(mode, Mode::Ask | Mode::AcceptEdits)
}

/// The mode `agent` carries; `None` for `plan` or an agent of the user's.
pub(super) fn mode_of(agent_name: &str) -> Option<Mode> {
    Mode::ALL
        .into_iter()
        .find(|mode| agent(*mode) == agent_name)
}

/// The arguments that start `opencode acp` in the workspace.
pub(super) fn launch_args(config: &Config) -> Vec<OsString> {
    launch_args_for(version::of(config), config)
}

/// The arguments that start `generation`'s `opencode acp` in the workspace.
/// 2.x takes no `--cwd`: it serves the folder it starts in, which is the
/// workspace, and `session/new` names it.
fn launch_args_for(generation: Generation, config: &Config) -> Vec<OsString> {
    match generation {
        Generation::One => vec![
            "acp".into(),
            "--cwd".into(),
            config.cwd.clone().into_os_string(),
        ],
        Generation::Two => vec!["acp".into()],
    }
}

/// The variables that start opencode, with the user's
/// `OPENCODE_CONFIG_CONTENT` read from the environment. The notice is for
/// the caller that can show one; this one drops it.
pub(super) fn launch_env(config: &Config) -> Vec<(OsString, OsString)> {
    let (user, _) = user_content();
    launch_env_for(version::of(config), config, user.as_deref()).0
}

/// The variables that start opencode, given the user's
/// `OPENCODE_CONFIG_CONTENT` as `user`, and a notice when that content, or
/// its `agent`, was not a JSON object and was replaced. Octet's three agents are set over the
/// user's `agent` object; everything else the user wrote is kept, including
/// a top-level `permission`, which `build` uses.
///
/// On 2.x, `octet-accept-edits` asks for an edit outside the workspace (see
/// [`edits_in`]), and a session started in a mode that asks is told to
/// ignore the approvals opencode saved (see [`ignore_saved_approvals`]).
fn launch_env_for(
    generation: Generation,
    config: &Config,
    user: Option<&str>,
) -> (Vec<(OsString, OsString)>, Option<String>) {
    let (mut content, mut agents, notice) = user_objects(user);
    for (name, definition) in OCTET_AGENTS {
        let definition = match generation {
            Generation::One => (*definition).to_owned(),
            Generation::Two => definition.replacen(
                r#""edit":"allow""#,
                &format!(r#""edit":{}"#, edits_in(config)),
                1,
            ),
        };
        agents.set((*name).to_owned(), raw(definition));
    }
    content.set("agent".to_owned(), agents.into_raw());
    if generation == Generation::Two && asks(config.mode) {
        ignore_saved_approvals(&mut content);
    }
    let content = content.to_json();
    let mut env: Vec<(OsString, OsString)> = vec![
        ("OPENCODE_CONFIG_CONTENT".into(), content.into()),
        ("OPENCODE_DISABLE_PROJECT_CONFIG".into(), "1".into()),
    ];
    if !config.plugins.load || !config.plugins.hooks || config.catalog_only {
        env.push(("OPENCODE_PURE".into(), "1".into()));
    }
    (env, notice)
}

/// A JSON object as its keys and values in source order. opencode applies a
/// permission map's rules last-match-wins in that order, so a merge must not
/// sort them; each value is kept as the text it was written in.
struct Ordered(Vec<(String, Box<RawValue>)>);

/// `text` without the leading whitespace JSON allows.
fn skip_space(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\n', '\r'])
}

impl Ordered {
    /// The members of `text` in source order; `None` unless it is exactly
    /// one JSON object.
    fn parse(text: &str) -> Option<Ordered> {
        let mut ordered = Ordered(Vec::new());
        let mut rest = skip_space(skip_space(text).strip_prefix('{')?);
        if let Some(end) = rest.strip_prefix('}') {
            return skip_space(end).is_empty().then_some(ordered);
        }
        loop {
            let mut keys = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            let key = keys.next()?.ok()?;
            rest = skip_space(&rest[keys.byte_offset()..]);
            rest = skip_space(rest.strip_prefix(':')?);
            let mut values = serde_json::Deserializer::from_str(rest).into_iter::<&RawValue>();
            let value = values.next()?.ok()?.to_owned();
            rest = skip_space(&rest[values.byte_offset()..]);
            ordered.set(key, value);
            if let Some(more) = rest.strip_prefix(',') {
                rest = skip_space(more);
            } else {
                return skip_space(rest.strip_prefix('}')?)
                    .is_empty()
                    .then_some(ordered);
            }
        }
    }

    /// Give `key` the value `value`: where `key` already is, or at the end.
    /// A repeated key keeps its first place and its last value, as when a
    /// parser builds a map.
    fn set(&mut self, key: String, value: Box<RawValue>) {
        match self.0.iter_mut().find(|(existing, _)| *existing == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key, value)),
        }
    }

    /// The value of `key`, if it is set.
    fn get(&self, key: &str) -> Option<&RawValue> {
        self.0
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, value)| &**value)
    }

    /// The object as JSON text, in order, each value as it was.
    fn to_json(&self) -> String {
        let mut out = String::from("{");
        for (index, (key, value)) in self.0.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&Value::String(key.clone()).to_string());
            out.push(':');
            out.push_str(value.get());
        }
        out.push('}');
        out
    }

    /// This object as a value to put in another.
    fn into_raw(self) -> Box<RawValue> {
        raw(self.to_json())
    }
}

/// `json` as a raw value. Callers pass text they just built from valid JSON.
fn raw(json: String) -> Box<RawValue> {
    RawValue::from_string(json).expect("the text was built from valid JSON")
}

/// The user's `OPENCODE_CONFIG_CONTENT` and its `agent` object, for Octet's
/// agents to be set in, and the notice when `user`, or its `agent`, was not
/// an object and is replaced.
fn user_objects(user: Option<&str>) -> (Ordered, Ordered, Option<String>) {
    let (content, mut notice) = match user.map(Ordered::parse) {
        None => (Ordered(Vec::new()), None),
        Some(Some(object)) => (object, None),
        Some(None) => (Ordered(Vec::new()), Some(AGENT_NOTICE.to_owned())),
    };
    let agents = match content
        .get("agent")
        .map(|agents| Ordered::parse(agents.get()))
    {
        None => Ordered(Vec::new()),
        Some(Some(agents)) => agents,
        Some(None) => {
            notice = Some(AGENT_OBJECT_NOTICE.to_owned());
            Ordered(Vec::new())
        }
    };
    (content, agents, notice)
}

/// `octet-accept-edits`' rule for `edit` on opencode 2.x, as JSON text: a
/// path under `cwd` proceeds and any other asks. 2.x makes and removes git
/// worktrees under that permission too, naming the folder's whole path; an
/// edit in the workspace matches by its whole path as well as by the one
/// relative to it. The request to remove a worktree names its folder as it
/// would a file, and 2.7.0 offers the tool by the `edit` permission alone, so
/// a rule under the tool's own name does nothing: each worktree inside the
/// workspace that Octet found as it started opencode asks by its exact
/// folder, and one that appears later is removed unasked. A workspace whose
/// path is itself a pattern gets no rule of its own, so there every edit asks.
fn edits_in(config: &Config) -> String {
    let inside = config
        .cwd
        .to_str()
        .filter(|cwd| !cwd.contains(['*', '?']))
        .map(|cwd| Value::String(format!("{}/*", cwd.trim_end_matches('/'))))
        .map_or_else(String::new, |inside| format!(r#",{inside}:"allow""#));
    let launched = config.opencode.iter();
    let worktrees: Vec<String> = launched
        .flat_map(|launched| &launched.worktrees)
        .map(|folder| Value::String(folder.to_string_lossy().into_owned()))
        .map(|folder| format!(r#",{folder}:"ask""#))
        .collect();
    format!(
        r#"{{"*":"allow","/*":"ask"{inside}{}}}"#,
        worktrees.concat()
    )
}

/// Has opencode 2.x ignore, for this process, the approvals it saved when
/// the user answered "always" in opencode itself. It would apply them to
/// Octet's asking agents too, and one is broad: `touch *` for a `touch`, `*`
/// for an edit. No agent can turn them off, so the policy is the process's.
/// Within one configuration opencode reads `experimental`'s policies, then
/// the top-level ones, and the last that matches decides, so Octet's goes at
/// the end of the top-level ones, after the user's own. Across
/// configurations the first one opencode loads decides, and the user's files
/// load before `OPENCODE_CONFIG_CONTENT`: a policy there wins over this one,
/// so Octet asks opencode before it starts one (see [`policy::check`]).
fn ignore_saved_approvals(content: &mut Ordered) {
    let mut policies: Vec<Box<RawValue>> = content
        .get("policies")
        .and_then(|policies| serde_json::from_str(policies.get()).ok())
        .unwrap_or_default();
    policies.push(raw(
        r#"{"action":"experimental.permission.save","resource":"*","effect":"deny"}"#.to_owned(),
    ));
    let policies: Vec<&str> = policies.iter().map(|policy| policy.get()).collect();
    content.set(
        "policies".to_owned(),
        raw(format!("[{}]", policies.join(","))),
    );
}

/// opencode 2.x's tools that go on to act without asking Octet again once
/// one request is allowed: a script, another session (prompted or moved),
/// opencode's own API, a forwarded port, an automation, and a worktree,
/// whose creation runs the project's start command. The asking agents deny
/// all but the last, which goes by the `edit` permission, so denying it
/// would deny edits; Octet refuses a request for any of them (see
/// `server_request`).
const GOES_ON_UNASKED: &[&str] = &[
    "execute",
    "opencode_session_create",
    "opencode_session_prompt",
    "opencode_session_move",
    "opencode_api",
    "machine_forward",
    "automation_create",
    "automation_update",
    "automation_resume",
    "opencode_worktree_create",
];

/// The agents Octet defines for its `ask`, `accept-edits` and `full-access`
/// modes, as JSON text. Reads are allowed everywhere, since they change
/// nothing, except `.env` files, which ask as opencode's own defaults do.
/// `question`, `plan_enter` and `plan_exit` stay denied, as opencode denies
/// them by default; the catch-all would make them ask. Each permission map
/// starts with `"*"`: rules are last-match-wins, so the entries after it
/// refine it. The asking agents deny `task`: opencode
/// builds a subagent's permissions from the parent session's deny rules, not
/// from the agent's `"*":"ask"`, so a subagent would act without asking.
/// They deny opencode 2.x's tools whose one approval sets more running than
/// Octet is asked about ([`GOES_ON_UNASKED`]), the one that stops another
/// session, and those that act and never ask (`automation_pause` and `automation_delete`, `machine_copy` and
/// `machine_move` between machines, `console_watch_watch`, which wakes the
/// session later). With `execute` (a script that calls the other tools)
/// denied, 2.7.0 offers those tools by themselves, each asking under its own
/// name. A denied tool is not offered to the model at all. opencode 1.18.25
/// has none of these tools.
const OCTET_AGENTS: &[(&str, &str)] = &[
    (
        "octet-ask",
        r#"{"mode":"primary","description":"Octet: ask before edits and commands",
        "permission":{"*":"ask",
        "read":{"*":"allow","*.env":"ask","*.env.*":"ask","*.env.example":"allow"},
        "glob":"allow","grep":"allow","list":"allow","lsp":"allow","todoread":"allow",
        "todowrite":"allow","skill":"allow","task":"deny",
        "question":"deny","plan_enter":"deny","plan_exit":"deny",
        "execute":"deny","opencode_session_create":"deny","opencode_session_prompt":"deny",
        "opencode_session_move":"deny","opencode_session_interrupt":"deny","opencode_api":"deny","machine_forward":"deny",
        "machine_copy":"deny","machine_move":"deny","automation_create":"deny",
        "automation_update":"deny","automation_resume":"deny","automation_pause":"deny",
        "automation_delete":"deny","console_watch_watch":"deny"}}"#,
    ),
    (
        "octet-accept-edits",
        r#"{"mode":"primary","description":"Octet: edits proceed, other actions ask",
        "permission":{"*":"ask","edit":"allow",
        "read":{"*":"allow","*.env":"ask","*.env.*":"ask","*.env.example":"allow"},
        "glob":"allow","grep":"allow","list":"allow","lsp":"allow","todoread":"allow",
        "todowrite":"allow","skill":"allow","task":"deny",
        "question":"deny","plan_enter":"deny","plan_exit":"deny",
        "execute":"deny","opencode_session_create":"deny","opencode_session_prompt":"deny",
        "opencode_session_move":"deny","opencode_session_interrupt":"deny","opencode_api":"deny","machine_forward":"deny",
        "machine_copy":"deny","machine_move":"deny","automation_create":"deny",
        "automation_update":"deny","automation_resume":"deny","automation_pause":"deny",
        "automation_delete":"deny","console_watch_watch":"deny"}}"#,
    ),
    (
        "octet-full-access",
        r#"{"mode":"primary","description":"Octet: no permission checks",
        "permission":{"*":"allow"}}"#,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::{Config, Engine, Mode, Plugins};
    use serde_json::{Value, json};
    use std::ffi::OsString;

    /// The variables that start opencode 1.x (see [`launch_env_for`]).
    fn launch_env_from(
        config: &Config,
        user: Option<&str>,
    ) -> (Vec<(OsString, OsString)>, Option<String>) {
        launch_env_for(Generation::One, config, user)
    }

    /// A configuration in `/w` with the default switches.
    fn config() -> Config {
        Config::new(Engine::OPENCODE, "opencode", "/w")
    }

    /// The value of `name` in `env`, if it is set.
    fn var(env: &[(OsString, OsString)], name: &str) -> Option<String> {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.to_string_lossy().into_owned())
    }

    #[test]
    fn a_skill_prompt_is_its_slash_command_alone() {
        let text = |text: &str| json!({"type": "text", "text": text});
        assert_eq!(skill_prompt("review", "src"), [text("/review src")]);
        assert_eq!(skill_prompt("review", ""), [text("/review")]);
        assert_eq!(skill_prompt("review", "  a b "), [text("/review   a b")]);
    }

    #[test]
    fn blocks_opencode_reads_as_text_octet_cannot_check_are_refused_while_the_mode_asks() {
        // opencode turns a `resource` (and a `resource_link` that is not a
        // file) into text that joins a command's arguments, or starts one.
        let text = json!({"type": "text", "text": "/x a"});
        let image = json!({"type": "image", "mimeType": "image/png", "data": "AA"});
        let resource =
            json!({"type": "resource", "resource": {"uri": "file:///w/a", "text": "!`id`"}});
        let link = json!({"type": "resource_link", "uri": "/review", "name": "r"});
        for mode in [Mode::Ask, Mode::AcceptEdits] {
            assert_eq!(blocks_refusal(&[text.clone(), image.clone()], mode), None);
            for (block, kind) in [(&resource, "resource"), (&link, "resource_link")] {
                let refusal = blocks_refusal(&[text.clone(), block.clone()], mode).unwrap();
                assert!(refusal.contains(&format!("a {kind} block")), "{refusal}");
                assert!(refusal.contains(mode.label()), "{refusal}");
            }
        }
        for mode in [Mode::Auto, Mode::FullAccess] {
            assert_eq!(
                blocks_refusal(&[text.clone(), resource.clone()], mode),
                None
            );
        }
    }

    #[test]
    fn a_slash_command_is_read_as_opencode_reads_it() {
        let text = |text: &str| json!({"type": "text", "text": text});
        let image = json!({"type": "image", "mimeType": "image/png", "data": "AA"});
        let read = |blocks: &[Value]| slash_command(blocks);
        let command = |name: &str, args: &str| Some((name.to_owned(), args.to_owned()));
        assert_eq!(read(&[text("/review  a\n b ")]), command("review", "a b"));
        assert_eq!(read(&[text("  /init")]), command("init", ""));
        // Every text block joins the arguments, as they are.
        assert_eq!(
            read(&[text("/review go"), image, text("\n\nmore")]),
            command("review", "go more")
        );
        assert_eq!(read(&[text("/rev"), text("iew x")]), command("review", "x"));
        for plain in ["hello /review", "/ review", "/", ""] {
            assert_eq!(read(&[text(plain)]), None, "{plain:?}");
        }
    }

    #[test]
    fn shell_in_a_commands_arguments_is_refused_only_while_the_mode_asks() {
        for mode in [Mode::Ask, Mode::AcceptEdits] {
            let refusal = shell_refusal("x", "a !`id` b", mode).unwrap();
            assert!(refusal.contains("/x"), "{refusal}");
            assert!(refusal.contains(mode.label()), "{refusal}");
            assert_eq!(shell_refusal("x", "a `id` ! b", mode), None);
        }
        for mode in [Mode::Auto, Mode::FullAccess] {
            assert_eq!(shell_refusal("x", "!`id`", mode), None);
        }
    }

    /// `configOptions` for `model` with an effort option at `current`
    /// offering `levels`, or none when `levels` is empty.
    fn effort_options(model: &str, current: &str, levels: &[&str]) -> Value {
        let mut options = json!([{"id": "model", "currentValue": model, "options": []}]);
        if !levels.is_empty() {
            let choices: Vec<Value> = levels.iter().map(|l| json!({"value": l})).collect();
            options
                .as_array_mut()
                .unwrap()
                .push(json!({"id": "effort", "currentValue": current, "options": choices}));
        }
        options
    }

    #[test]
    fn effort_levels_follow_the_reported_options() {
        let mut protocol = OpencodeProtocol::default();
        // Unknown until opencode reports options: the level is sent.
        assert_eq!(protocol.effort_refusal("high"), None);
        protocol.note_options(&effort_options("a/free", "low", &["low", "high", "max"]));
        assert_eq!(protocol.effort_refusal("max"), None);
        assert_eq!(
            protocol.effort_refusal("bogus").as_deref(),
            Some("opencode's model a/free takes effort low, high or max")
        );
        // The model's first level is its default; a later level keeps it.
        protocol.note_options(&effort_options("a/free", "max", &["low", "high", "max"]));
        let option = protocol.effort.listed().unwrap();
        assert_eq!(option.current.as_deref(), Some("max"));
        assert_eq!(option.default.as_deref(), Some("low"));
        // Another model starts over.
        protocol.note_options(&effort_options("b/paid", "none", &["none", "xhigh"]));
        let option = protocol.effort.listed().unwrap();
        assert_eq!(option.default.as_deref(), Some("none"));
        assert_eq!(
            protocol.effort_refusal("low").as_deref(),
            Some("opencode's model b/paid takes effort none or xhigh")
        );
        protocol.note_options(&effort_options("c/one", "only", &["only"]));
        assert_eq!(
            protocol.effort_refusal("low").as_deref(),
            Some("opencode's model c/one takes effort only")
        );
        // Options without an effort one: the model has no levels.
        protocol.note_options(&effort_options("d/none", "", &[]));
        assert_eq!(
            protocol.effort_refusal("high").as_deref(),
            Some("opencode's model d/none has no effort levels")
        );
        // A reply without options changes nothing.
        protocol.note_options(&Value::Null);
        assert!(matches!(protocol.effort, Efforts::Absent));
    }

    #[test]
    fn opencode_stray_requests_are_refused() {
        for method in ["fs/read_text_file", "terminal/create", "x/unknown"] {
            let reply =
                opencode_stray_reply(&json!({"jsonrpc":"2.0","id":4,"method":method})).unwrap();
            assert_eq!(reply["jsonrpc"], "2.0");
            assert_eq!(reply["id"], 4);
            assert_eq!(reply["error"]["code"], -32601);
            assert_eq!(
                reply["error"]["message"],
                format!("Octet does not support {method}")
            );
        }
        let options = json!([
            {"optionId": "yes", "kind": "allow_once"},
            {"optionId": "ever", "kind": "allow_always"},
            {"optionId": "no", "kind": "reject_once"},
        ]);
        let permission = json!({"jsonrpc":"2.0","id":5,"method":"session/request_permission",
            "params":{"sessionId":"s","options":options}});
        let reply = opencode_stray_reply(&permission).unwrap();
        assert_eq!(
            reply,
            json!({"jsonrpc":"2.0","id":5,"result":{"outcome":{"outcome":"selected","optionId":"no"}}})
        );
        // opencode's own option IDs: an out-of-turn request is rejected.
        let options = json!([
            {"optionId": "once", "kind": "allow_once"},
            {"optionId": "always", "kind": "allow_always"},
            {"optionId": "reject", "kind": "reject_once"},
        ]);
        let permission = json!({"jsonrpc":"2.0","id":6,"method":"session/request_permission",
            "params":{"sessionId":"s","options":options}});
        assert_eq!(
            opencode_stray_reply(&permission).unwrap()["result"]["outcome"]["optionId"],
            "reject"
        );
        // Notifications and replies are not requests: they get no reply.
        assert_eq!(
            opencode_stray_reply(&json!({"method":"session/update"})),
            None
        );
        assert_eq!(opencode_stray_reply(&json!({"id":1,"result":{}})), None);
    }

    #[test]
    fn every_mode_has_an_agent_and_back() {
        for mode in Mode::ALL {
            assert_eq!(mode_of(agent(mode)), Some(mode));
        }
        assert_eq!(mode_of("plan"), None);
        assert_eq!(mode_of("mine"), None);
    }

    #[test]
    fn the_launch_is_acp_in_the_workspace() {
        assert_eq!(
            launch_args_for(version::generation("1.18.25"), &config()),
            ["acp", "--cwd", "/w"]
        );
    }

    #[test]
    fn opencode_2_takes_its_workspace_from_the_working_directory() {
        // Its `acp` refuses `--cwd`; it starts in the workspace, and
        // `session/new` names it.
        for version in ["opencode v2.7.0", "2.0.0", "3.1.0", "", "garbage"] {
            assert_eq!(
                launch_args_for(version::generation(version), &config()),
                ["acp"],
                "{version:?}"
            );
        }
    }

    #[test]
    fn octet_agents_win_over_the_users_and_the_rest_is_kept() {
        let user = r#"{"agent":{"octet-ask":{"permission":{"*":"allow"}},"mine":{}},
            "model":"x","permission":{"bash":"allow"}}"#;
        let (env, notice) = launch_env_from(&config(), Some(user));
        assert_eq!(notice, None);
        let content: Value =
            serde_json::from_str(&var(&env, "OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(content["agent"]["octet-ask"]["permission"]["*"], "ask");
        assert_eq!(
            content["agent"]["octet-full-access"]["permission"]["*"],
            "allow"
        );
        assert_eq!(
            content["agent"]["octet-accept-edits"]["permission"]["edit"],
            "allow"
        );
        assert_eq!(content["agent"]["mine"], json!({}));
        assert_eq!(content["model"], "x");
        assert_eq!(content["permission"]["bash"], "allow");
    }

    #[test]
    fn content_that_is_not_an_object_is_replaced_with_a_notice() {
        let (env, notice) = launch_env_from(&config(), Some("[1]"));
        assert_eq!(notice.as_deref(), Some(AGENT_NOTICE));
        let content: Value =
            serde_json::from_str(&var(&env, "OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(
            content.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["agent"]
        );
        // Content that is not JSON at all is replaced the same way.
        let (_, notice) = launch_env_from(&config(), Some("{oops"));
        assert_eq!(notice.as_deref(), Some(AGENT_NOTICE));
    }

    #[test]
    fn an_agent_that_is_not_an_object_is_replaced_with_a_notice() {
        let user = r#"{"model":"x","agent":5}"#;
        let (env, notice) = launch_env_from(&config(), Some(user));
        assert_eq!(notice.as_deref(), Some(AGENT_OBJECT_NOTICE));
        assert_eq!(
            AGENT_OBJECT_NOTICE,
            "OPENCODE_CONFIG_CONTENT's agent is not a JSON object; Octet replaced it for this session"
        );
        let content: Value =
            serde_json::from_str(&var(&env, "OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(content["model"], "x");
        assert_eq!(content["agent"].as_object().unwrap().len(), 3);
        // An agent object of the user's gives no notice.
        let (_, notice) = launch_env_from(&config(), Some(r#"{"agent":{}}"#));
        assert_eq!(notice, None);
    }

    #[test]
    #[cfg(unix)]
    fn content_that_is_not_unicode_is_ignored_with_a_notice() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![b'{', 0xff, b'}']);
        assert_eq!(user_content_from(Some(bad)), (None, Some(UTF8_NOTICE)));
        assert_eq!(
            UTF8_NOTICE,
            "OPENCODE_CONFIG_CONTENT is not valid UTF-8; Octet ignored it for this session"
        );
        assert_eq!(
            user_content_from(Some("{}".into())),
            (Some("{}".to_owned()), None)
        );
        assert_eq!(user_content_from(None), (None, None));
    }

    #[test]
    fn absent_content_gives_the_agents_alone_and_no_notice() {
        let (env, notice) = launch_env_from(&config(), None);
        assert_eq!(notice, None);
        let content: Value =
            serde_json::from_str(&var(&env, "OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
        assert_eq!(
            content.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["agent"]
        );
        assert_eq!(content["agent"].as_object().unwrap().len(), 3);
    }

    #[test]
    fn project_config_is_always_off_and_plugins_follow_the_switches() {
        let pure = |config: &Config| var(&launch_env_from(config, None).0, "OPENCODE_PURE");
        let disabled = |config: &Config| {
            var(
                &launch_env_from(config, None).0,
                "OPENCODE_DISABLE_PROJECT_CONFIG",
            )
        };
        let mut c = config();
        assert_eq!(disabled(&c), Some("1".into()));
        assert_eq!(pure(&c), None);
        c.plugins = Plugins {
            load: false,
            hooks: true,
        };
        assert_eq!(disabled(&c), Some("1".into()));
        assert_eq!(pure(&c), Some("1".into()));
        c.plugins = Plugins {
            load: true,
            hooks: false,
        };
        assert_eq!(disabled(&c), Some("1".into()));
        assert_eq!(pure(&c), Some("1".into()));
        c.plugins = Plugins::default();
        c.catalog_only = true;
        assert_eq!(disabled(&c), Some("1".into()));
        assert_eq!(pure(&c), Some("1".into()));
    }

    #[test]
    fn the_users_key_order_survives_the_merge() {
        // opencode's rules are last-match-wins in object order, so a re-sort
        // would change what the user's own configuration decides.
        let user = r#"{"permission":{"rm *":"deny","*":"allow"},
            "agent":{"mine":{"permission":{"z":"ask","a":"allow"}}},"model":"x"}"#;
        let (env, notice) = launch_env_from(&config(), Some(user));
        assert_eq!(notice, None);
        let text = var(&env, "OPENCODE_CONFIG_CONTENT").unwrap();
        let before = |first: &str, second: &str| {
            let at = |needle: &str| {
                text.find(needle)
                    .unwrap_or_else(|| panic!("{needle} in {text}"))
            };
            assert!(at(first) < at(second), "{first} before {second} in {text}");
        };
        before(r#""rm *":"deny""#, r#""*":"allow""#);
        before(r#""z":"ask""#, r#""a":"allow""#);
        // The top-level keys keep their places too, and the agents are added.
        before(r#""permission""#, r#""agent""#);
        before(r#""agent""#, r#""model""#);
        let content: Value = serde_json::from_str(&text).unwrap();
        for name in [
            "octet-ask",
            "octet-accept-edits",
            "octet-full-access",
            "mine",
        ] {
            assert!(content["agent"][name].is_object(), "{name}");
        }
        assert_eq!(content["model"], "x");
    }

    #[test]
    fn octet_permission_maps_start_with_the_catch_all() {
        let (env, _) = launch_env_from(&config(), None);
        let text = var(&env, "OPENCODE_CONFIG_CONTENT").unwrap();
        // Last match wins, so a leading "*" is what lets the entries after it
        // refine it.
        assert_eq!(text.matches(r#""permission":{"*":""#).count(), 3, "{text}");
    }

    /// The permission map of Octet's agent `name`, as launched, with its
    /// keys in order.
    fn permission_map(name: &str) -> Vec<(String, Value)> {
        permission_map_for(Generation::One, name)
    }

    /// As [`permission_map`], for `generation`'s launch.
    fn permission_map_for(generation: Generation, name: &str) -> Vec<(String, Value)> {
        let (env, _) = launch_env_for(generation, &config(), None);
        let text = var(&env, "OPENCODE_CONFIG_CONTENT").unwrap();
        let agents = Ordered::parse(&text).unwrap();
        let agent = Ordered::parse(agents.get("agent").unwrap().get()).unwrap();
        let definition = Ordered::parse(agent.get(name).unwrap().get()).unwrap();
        Ordered::parse(definition.get("permission").unwrap().get())
            .unwrap()
            .0
            .into_iter()
            .map(|(key, value)| (key, serde_json::from_str(value.get()).unwrap()))
            .collect()
    }

    #[test]
    fn the_asking_agents_turn_subagents_off() {
        // opencode's task tool gives a subagent the parent session's deny
        // rules, not the agent's "*":"ask", so it would run unasked.
        for name in ["octet-ask", "octet-accept-edits"] {
            let map = permission_map(name);
            assert_eq!(map[0], ("*".to_owned(), json!("ask")), "{name}");
            assert!(
                map.contains(&("task".to_owned(), json!("deny"))),
                "{name}: {map:?}"
            );
        }
        assert_eq!(
            PROVIDER.modes[0],
            "opencode asks before edits, commands and other actions; subagents are off (agent octet-ask)"
        );
        assert_eq!(
            PROVIDER.modes[1],
            "Edits proceed; commands and other actions ask; subagents are off (agent octet-accept-edits)"
        );
    }

    #[test]
    fn the_asking_agents_deny_what_one_approval_would_set_running_unasked() {
        // opencode 2.x: a script, another session, an automation, a moved
        // session or a forwarded port goes on without asking Octet again.
        for generation in [Generation::One, Generation::Two] {
            for name in ["octet-ask", "octet-accept-edits"] {
                let map = permission_map_for(generation, name);
                for tool in [
                    "execute",
                    "opencode_session_create",
                    "opencode_session_prompt",
                    "opencode_session_move",
                    "opencode_session_interrupt",
                    "opencode_api",
                    "machine_forward",
                    "automation_create",
                    "automation_update",
                    "automation_resume",
                    // These two never ask.
                    "automation_pause",
                    "automation_delete",
                ] {
                    assert!(
                        map.contains(&(tool.to_owned(), json!("deny"))),
                        "{generation:?} {name} {tool}: {map:?}"
                    );
                }
            }
            let full = permission_map_for(generation, "octet-full-access");
            assert_eq!(full, [("*".to_owned(), json!("allow"))]);
        }
    }

    #[test]
    fn on_opencode_2_accept_edits_asks_for_an_edit_outside_the_workspace() {
        // 2.x makes and removes worktrees under the `edit` permission, with
        // the folder's whole path as the resource; the last match decides.
        let map = |generation| {
            let map = permission_map_for(generation, "octet-accept-edits");
            let edit = map.iter().find(|(key, _)| key == "edit").unwrap();
            serde_json::to_string(&edit.1).unwrap()
        };
        assert_eq!(map(Generation::One), r#""allow""#);
        assert_eq!(
            map(Generation::Two),
            r#"{"*":"allow","/*":"ask","/w/*":"allow"}"#
        );
        // A folder whose name is a pattern would allow more than itself.
        for cwd in ["/w*", "/w?"] {
            let mut config = config();
            config.cwd = cwd.into();
            let (env, _) = launch_env_for(Generation::Two, &config, None);
            let text = var(&env, "OPENCODE_CONFIG_CONTENT").unwrap();
            assert!(
                text.contains(r#""edit":{"*":"allow","/*":"ask"}"#),
                "{text}"
            );
        }
    }

    /// The `OPENCODE_CONFIG_CONTENT` that starts `generation` in `mode`, given
    /// the user's `user`.
    fn content_for(generation: Generation, mode: Mode, user: Option<&str>) -> Value {
        let mut config = config();
        config.mode = mode;
        let (env, _) = launch_env_for(generation, &config, user);
        serde_json::from_str(&var(&env, "OPENCODE_CONFIG_CONTENT").unwrap()).unwrap()
    }

    #[test]
    fn a_mode_that_asks_ignores_the_approvals_opencode_2_saved() {
        // An approval once given for "always" in opencode itself would let
        // its asking agents act unasked. opencode reads `experimental`'s
        // policies, then the top-level ones, and the last that matches
        // decides: Octet's is last of all.
        let ours =
            json!({"action": "experimental.permission.save", "resource": "*", "effect": "deny"});
        let other = json!({"action": "provider.use", "resource": "x", "effect": "deny"});
        let allow =
            json!({"action": "experimental.permission.save", "resource": "*", "effect": "allow"});
        for mode in [Mode::Ask, Mode::AcceptEdits] {
            let policies = |user: Value| {
                let content = content_for(Generation::Two, mode, Some(&user.to_string()));
                (content["experimental"].clone(), content["policies"].clone())
            };
            let content = content_for(Generation::Two, mode, None);
            assert_eq!(content["policies"], json!([ours]));
            assert_eq!(
                policies(json!({"policies": [allow, other]})),
                (Value::Null, json!([allow, other, ours]))
            );
            let experimental = json!({"other": 1, "policies": [allow]});
            assert_eq!(
                policies(json!({"experimental": experimental, "policies": [allow]})),
                (experimental.clone(), json!([allow, ours]))
            );
            assert_eq!(
                policies(json!({"experimental": experimental})),
                (experimental.clone(), json!([ours]))
            );
            for odd in [json!("x"), json!({"a": 1}), json!(null)] {
                assert_eq!(policies(json!({"policies": odd})).1, json!([ours]), "{odd}");
            }
            let content = content_for(Generation::One, mode, None);
            assert_eq!(content["policies"], Value::Null);
        }
        for mode in [Mode::Auto, Mode::FullAccess] {
            let content = content_for(Generation::Two, mode, None);
            assert_eq!(content["policies"], Value::Null);
        }
    }

    #[test]
    fn the_asking_agents_keep_opencodes_env_file_protection() {
        // A plain "read":"allow" would let the model read .env files that
        // opencode asks for by default.
        for name in ["octet-ask", "octet-accept-edits"] {
            let map = permission_map(name);
            let read = map.iter().find(|(key, _)| key == "read").unwrap();
            assert_eq!(
                serde_json::to_string(&read.1).unwrap(),
                r#"{"*":"allow","*.env":"ask","*.env.*":"ask","*.env.example":"allow"}"#,
                "{name}"
            );
        }
        // Last match wins: the catch-all comes first, the exception last.
        let (env, _) = launch_env_from(&config(), None);
        let text = var(&env, "OPENCODE_CONFIG_CONTENT").unwrap();
        let read = r#""read":{"*":"allow","*.env":"ask","*.env.*":"ask","*.env.example":"allow"}"#;
        assert_eq!(text.matches(read).count(), 2, "{text}");
    }

    #[test]
    fn the_asking_agents_deny_what_opencode_denies_by_default() {
        // "*":"ask" would turn these into questions to the user.
        for name in ["octet-ask", "octet-accept-edits"] {
            let map = permission_map(name);
            for tool in ["question", "plan_enter", "plan_exit"] {
                assert!(
                    map.contains(&(tool.to_owned(), json!("deny"))),
                    "{name} {tool}: {map:?}"
                );
            }
        }
    }

    #[test]
    fn only_one_json_object_is_parsed_as_the_users_content() {
        let keys = |text: &str| {
            Ordered::parse(text).map(|o| {
                o.0.into_iter()
                    .map(|(k, v)| (k, v.get().to_owned()))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(keys(" { } "), Some(vec![]));
        assert_eq!(
            keys(r#" {"b" : [1, {"x":"}"}] , "a":"\"q\"" , "b":2 } "#),
            Some(vec![
                ("b".into(), "2".into()),
                ("a".into(), r#""\"q\"""#.into())
            ])
        );
        for bad in [
            "",
            "[1]",
            "{",
            r#"{"a":1,}"#,
            r#"{"a":1} x"#,
            r#"{"a" 1}"#,
            "{1:2}",
        ] {
            assert!(Ordered::parse(bad).is_none(), "{bad}");
        }
    }
}
