//! Interactive vendor driver. A single owner correlates wire events while
//! cancellation and shutdown use independent watch channels.
use crate::auth::{Auth, Secret};
use octet_proc::ProcessConfig;
use serde_json::Value;
use std::{collections::VecDeque, ffi::OsString, path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

mod acp;
mod activity;
mod antigravity;
mod claude;
mod claude_auth;
mod claude_settings;
mod codex;
mod demo;
mod driver;
mod image;
mod mode;
mod opencode;
pub mod panic_mask;
mod protocol;
mod redact;
pub use activity::{APPROVAL_SCOPE, ApprovalSummary, ToolCall, ToolPhase};
pub use antigravity::{
    ANTIGRAVITY_VERIFIED_VERSIONS, TrustedAtStart, WorkspaceConfig, antigravity_prepare,
    antigravity_stray_reply, antigravity_subagent_conversation, antigravity_trust,
    antigravity_trusted, antigravity_workspace_config,
};
pub use claude::claude_stray_reply;
/// The names of the variables key mode sets and removes, and the function
/// that builds them from a key, for code elsewhere to use without spelling
/// the names.
pub mod claude_vars {
    pub use super::claude_auth::{
        API_KEY_VAR, BASE_URL_VAR, BEDROCK_VAR, CREDENTIAL_VARS, ChildEnv, FOUNDRY_VAR,
        HEADERS_VAR, OAUTH_VAR, ROUTING_VARS, TOKEN_VAR, VERTEX_VAR, key_env,
    };
}
pub use codex::codex_stray_reply;
pub use image::{
    IMAGE_LIMIT, IMAGES_PER_PROMPT, ImageAttachment, ImageError, check_inline, encoded_len,
};
pub use mode::Mode;
pub use opencode::{
    Launched as OpencodeLaunched, OPENCODE_VERIFIED_VERSIONS, opencode_built_in_commands,
    opencode_command_expansion, opencode_stray_reply,
};

/// The longest prompt, in bytes, a user may type (or a command may send as
/// its displayed text).
pub const PROMPT_LIMIT: usize = 64 * 1024;
/// The most a prompt sends the vendor, wire text and all: room for the typed
/// text, its `!` attachments and a provider handoff's transcript, while still
/// bounding memory.
pub const WIRE_LIMIT: usize = 4 * PROMPT_LIMIT;
const EVENT_CAPACITY: usize = 128;
const EVENT_BYTES: usize = 32 * 1024;
/// How long a session's last events (key mode's held text and hint, then
/// the final error and `Stopped`) each wait for room in the queue.
const FINAL_WAIT: Duration = Duration::from_secs(2);
/// What `limited` puts after a text it cut.
const PREVIEW_CUT: &str = "\n[detail exceeds preview limit]";

/// How long an approval waits for an answer before it is denied, unless
/// `Config::approval_timeout` says otherwise.
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

/// Driver time limits. The defaults suit real vendors; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Spawn to a usable session.
    pub connect: Duration,
    /// Longest silence from the vendor inside a turn. Not a cap on turn length.
    pub turn_idle: Duration,
    /// Interrupt request to the turn's terminal event.
    pub interrupt: Duration,
    /// Unanswered mode switch before it is reported as unconfirmed, for a
    /// protocol whose switches are confirmed by the vendor (Claude's are).
    pub mode_confirm: Duration,
    /// Reading an attached image when its prompt is sent, for a vendor that
    /// takes the bytes inline: a file swapped for a FIFO, or on a stalled
    /// mount, must not hold the session.
    pub image_read: Duration,
    /// Reading a vendor's command definitions, for a provider that checks a
    /// command before it is sent (opencode's `opencode debug config` and
    /// `debug skill`). The session goes on meanwhile; a command that needs
    /// the reading waits for it.
    pub command_check: Duration,
    /// Silence in a turn after a subagent starts before Octet says it may
    /// be waiting for a permission the vendor never passes on (opencode in
    /// `auto` and `full-access`).
    pub subagent_quiet: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(30),
            turn_idle: Duration::from_secs(600),
            interrupt: Duration::from_secs(10),
            mode_confirm: Duration::from_secs(10),
            image_read: Duration::from_secs(10),
            command_check: Duration::from_secs(20),
            subagent_quiet: Duration::from_secs(10),
        }
    }
}

/// `d` from now. A duration too large for the clock (a library caller's
/// `Duration::MAX`) means "about never" instead of a panic.
pub(crate) fn deadline_after(d: Duration) -> tokio::time::Instant {
    /// "About never": thirty years.
    const ABOUT_NEVER: Duration = Duration::from_hours(30 * 365 * 24);
    let now = tokio::time::Instant::now();
    now.checked_add(d).unwrap_or_else(|| now + ABOUT_NEVER)
}

/// The last approval number given out in this process.
static APPROVAL_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The next approval number. Numbers are never reused within one Octet
/// process, so a session that reconnects (a new vendor connection under the
/// same interface and hub session) keeps counting, and a late answer to a
/// request from before the reconnect, such as a phone's, names no new one.
pub(crate) fn next_approval_id() -> u64 {
    APPROVAL_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// What marks a cut in a text: where [`short`] ended it, or where a stderr
/// tail starts mid-line. Key mode's mask treats it as a cut (a key's start
/// may end just before it, a key's end start just after it).
pub(crate) const CUT_MARK: &str = "…";

/// `text` cut to 256 bytes, for vendor strings that should be short (a
/// status, a method name) but come from an untrusted pipe.
pub(crate) fn short(text: &str) -> String {
    const SHORT: usize = 256;
    if text.len() <= SHORT {
        text.to_owned()
    } else {
        format!("{}{CUT_MARK}", &text[..text.floor_char_boundary(SHORT)])
    }
}

/// One backend Octet can drive. A new vendor is one of these plus its
/// `Protocol` file (see docs/rust/adding-a-provider.md).
#[derive(Debug)]
pub struct Provider {
    /// The CLI flag, journal and `/model` spelling.
    pub name: &'static str,
    /// The name in notices ("Codex reports …").
    pub title: &'static str,
    /// The command to run when `--binary` is absent.
    pub default_binary: &'static str,
    /// No vendor process and no model (the demo).
    pub offline: bool,
    /// `/mode` descriptions, in `Mode::ALL` order.
    pub modes: [&'static str; 4],
    /// Text can be added to a running turn (`/steer`).
    pub steer: bool,
    /// A live mode switch takes effect from the next turn; the running one
    /// keeps its mode.
    pub mode_applies_next_turn: bool,
    /// Images go inside the prompt as base64, so [`check_inline`]'s limits
    /// apply; otherwise the vendor reads the files itself.
    pub inline_images: bool,
    /// Reasoning effort changes take effect from the next turn; otherwise
    /// they need a reconnect (the CLI takes effort at launch).
    pub effort_live: bool,
    /// The vendor has a reasoning effort setting at all (opencode has none).
    pub takes_effort: bool,
    /// Its model IDs can start with its own name, so `NAME/X` keeps the
    /// whole string as the model.
    pub ids_carry_name: bool,
    /// The reasoning effort levels the vendor takes; empty passes any word
    /// on (Codex's levels depend on the model).
    pub efforts: &'static [&'static str],
    /// How long the CLI may take to exit once its input closes, before it
    /// is sent SIGTERM.
    pub shutdown_grace: Duration,
    /// The CLI can list its models without opening a session (`probe`).
    pub lists_models: bool,
    /// A slash command's text (its arguments, and anything sent with them)
    /// is substituted into the command's template and every `` !`cmd` `` in
    /// the result runs in the vendor's shell before any permission check
    /// (opencode). The earlier conversation a provider switch carries must
    /// then never go with a command: it holds replies and tool output.
    pub commands_expand_shell: bool,
    /// The vendor can open a session as a copy of another (`/fork`).
    pub forks: bool,
    /// Lists models that are other providers' own, under the same bare IDs
    /// (Antigravity lists Claude and GPT models); a name another provider
    /// also matches goes to that provider.
    pub carries_others_models: bool,
    /// For a provider that `carries_others_models`: the leading words of its
    /// own model IDs (`gemini`). Only by one of these does it win a bare
    /// `/model` name by its leading word, so a name of a carried family
    /// (`claude-…`) never goes to it by that word alone. Empty otherwise.
    pub own_model_words: &'static [&'static str],
    /// The vendor CLI's arguments for `config` (none for the demo).
    pub(crate) launch_args: fn(&Config) -> Vec<OsString>,
    /// The environment variables the vendor CLI is launched with, on top of
    /// the inherited ones (none for Codex, Claude and the demo).
    pub(crate) launch_env: fn(&Config) -> Vec<(OsString, OsString)>,
    /// Runs before the CLI starts: `Ok` holds notices to show; `Err` is why
    /// the session cannot start.
    pub(crate) prepare: fn(&Config) -> Result<Prepared, String>,
    /// Runs one session until it stops.
    pub(crate) start: StartFn,
}

/// Starts a provider's session; the error is the final message to show.
pub(crate) type StartFn = fn(Config, Limits, Channels) -> BoxFuture<Result<(), String>>;

/// A boxed future that can move between threads.
pub(crate) type BoxFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>>;

/// The channels a session runs on.
pub(crate) struct Channels {
    /// Commands from the interface.
    pub(crate) commands: mpsc::Receiver<Command>,
    /// Bumped to cancel the running turn.
    pub(crate) cancel: watch::Receiver<u64>,
    /// Set to stop the session.
    pub(crate) stopping: watch::Receiver<bool>,
    /// Events to the interface.
    pub(crate) events: mpsc::Sender<Event>,
    /// The key the session masks, once its `prepare` step has one, so a
    /// driver that panics is reported masked too.
    pub(crate) key: std::sync::Arc<std::sync::OnceLock<Secret>>,
    /// Counts the tool calls that ran; see [`Handle::tools_ran`].
    pub(crate) tools_ran: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Set once a mode that asks takes a new connection; see
    /// [`Handle::mode_needs_reconnect`].
    pub(crate) asks_anew: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The arguments Octet launches `config`'s vendor CLI with: the one
/// contract the driver and the protocol gate share.
pub fn launch_args(config: &Config) -> Vec<OsString> {
    (config.engine.provider().launch_args)(config)
}

/// The environment variables Octet launches `config`'s vendor CLI with, on
/// top of the inherited ones; the driver and the protocol gate share it with
/// [`launch_args`].
pub fn launch_env(config: &Config) -> Vec<(OsString, OsString)> {
    (config.engine.provider().launch_env)(config)
}

/// What a provider's `prepare` step leaves for the driver.
#[derive(Default, PartialEq, Eq)]
pub struct Prepared {
    /// Notices to show before the session starts, in order.
    pub notices: Vec<String>,
    /// A folder made for this launch alone; the driver removes it once the
    /// CLI has stopped.
    pub scratch: Option<PathBuf>,
    /// What the provider checked in the workspace before the launch
    /// (Antigravity: the fingerprint of its `.agents` configuration).
    pub workspace: Option<String>,
    /// Variables to set on the CLI, after [`launch_env`]'s (Claude's key mode).
    pub env: Vec<(OsString, OsString)>,
    /// Inherited variables to remove from the CLI's environment.
    pub env_remove: Vec<OsString>,
    /// A key the session hides from anything it shows: in key mode the one
    /// behind `env`; in subscription mode a key-shaped credential inherited
    /// from Octet's environment. It prints redacted.
    pub secret: Option<Secret>,
}

/// Prints the names in `env` but never their values, which may be a key.
impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("Prepared")
            .field("notices", &self.notices)
            .field("scratch", &self.scratch)
            .field("workspace", &self.workspace)
            .field("env", &names)
            .field("env_remove", &self.env_remove)
            .field("secret", &self.secret)
            .finish()
    }
}

/// What runs before `config`'s vendor CLI starts: the driver calls it (a
/// catalog probe goes through the driver too).
///
/// # Errors
/// Why the session cannot start, in words to show.
pub fn prepare(config: &Config) -> Result<Prepared, String> {
    (config.engine.provider().prepare)(config)
}

/// A provider with nothing to do before its CLI starts.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the shape of `Provider::prepare`, which other providers can fail"
)]
pub(super) fn no_prepare(_: &Config) -> Result<Prepared, String> {
    Ok(Prepared::default())
}

/// A provider that needs no environment variables of its own.
pub(super) fn no_env(_: &Config) -> Vec<(OsString, OsString)> {
    Vec::new()
}

/// How Octet runs `engine`'s CLI: its limits on frames, queued output and
/// stderr, and its shutdown graces. The protocol gate uses the same.
pub fn vendor_process(
    engine: Engine,
    executable: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
) -> ProcessConfig {
    ProcessConfig {
        executable,
        args,
        env,
        env_remove: Vec::new(),
        cwd: Some(cwd),
        max_frame_bytes: 8 * 1024 * 1024,
        queue_bytes: 16 * 1024 * 1024,
        stderr_bytes: 4096,
        shutdown_grace: engine.provider().shutdown_grace,
        term_grace: Duration::from_millis(250),
    }
}

/// A provider, by its row in the table. Journals and the CLI use
/// `as_str()`; it compares, hashes and prints by name.
#[derive(Clone, Copy)]
pub struct Engine(&'static Provider);
impl Engine {
    /// Codex, over its app-server JSON-RPC protocol.
    pub const CODEX: Engine = Engine(&codex::PROVIDER);
    /// Claude Code, over its stream-json protocol.
    pub const CLAUDE: Engine = Engine(&claude::PROVIDER);
    /// opencode, over the Agent Client Protocol (`opencode acp`).
    pub const OPENCODE: Engine = Engine(&opencode::PROVIDER);
    /// Antigravity, over the Agent Client Protocol (`agy acp`).
    pub const ANTIGRAVITY: Engine = Engine(&antigravity::PROVIDER);
    /// The offline preview; no vendor process.
    pub const DEMO: Engine = Engine(&demo::PROVIDER);
    /// Every provider, in the order help lists them: the provider table.
    pub const ALL: &'static [Engine] = &[
        Engine::CODEX,
        Engine::CLAUDE,
        Engine::OPENCODE,
        Engine::ANTIGRAVITY,
        Engine::DEMO,
    ];
    /// The engine named `value` (`codex`, `claude`, `opencode`,
    /// `antigravity` or `demo`), exactly as spelled.
    ///
    /// ```
    /// use octet_engine::live::Engine;
    ///
    /// assert_eq!(Engine::parse("claude"), Some(Engine::CLAUDE));
    /// assert_eq!(Engine::parse("Claude"), None);
    /// ```
    pub fn parse(value: &str) -> Option<Engine> {
        Self::ALL
            .iter()
            .copied()
            .find(|engine| engine.as_str() == value)
    }
    /// The provider's row.
    pub fn provider(self) -> &'static Provider {
        self.0
    }
    /// The CLI and journal spelling.
    pub fn as_str(self) -> &'static str {
        self.0.name
    }
    /// The name in notices.
    pub fn title(self) -> &'static str {
        self.0.title
    }
    /// Whether this provider takes `level` as its reasoning effort.
    ///
    /// # Errors
    ///
    /// Says so when the provider takes no effort level at all; else names
    /// the levels it takes, when it lists them and `level` is not one.
    pub fn check_effort(self, level: &str) -> Result<(), String> {
        if !self.0.takes_effort {
            return Err(format!(
                "{} does not take a reasoning effort level",
                self.0.title
            ));
        }
        let levels = self.0.efforts;
        match levels.split_last() {
            Some((last, rest)) if !levels.contains(&level) => Err(format!(
                "{} takes effort {} or {last}",
                self.0.title,
                rest.join(", ")
            )),
            _ => Ok(()),
        }
    }
    /// No vendor process and no model.
    pub fn offline(self) -> bool {
        self.0.offline
    }
    /// A real vendor CLI, not the offline demo.
    pub fn is_vendor(self) -> bool {
        !self.0.offline
    }
    /// Lists models that are other providers' own, under the same bare IDs
    /// (Antigravity lists Claude and GPT models).
    pub fn carries_others_models(self) -> bool {
        self.0.carries_others_models
    }
    /// The leading words of the provider's own model IDs, for a provider
    /// that carries others' models (see [`Provider::own_model_words`]).
    pub fn own_model_words(self) -> &'static [&'static str] {
        self.0.own_model_words
    }
}
impl PartialEq for Engine {
    fn eq(&self, other: &Self) -> bool {
        self.0.name == other.0.name
    }
}
impl Eq for Engine {}
impl std::hash::Hash for Engine {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.name.hash(state);
    }
}
impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.name)
    }
}
impl std::fmt::Display for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug)]
/// Everything needed to start one session.
pub struct Config {
    /// Which backend.
    pub engine: Engine,
    /// The vendor CLI to run.
    pub binary: PathBuf,
    /// The workspace the vendor works in.
    pub cwd: PathBuf,
    /// A model to request; `None` takes the vendor's default.
    pub model: Option<String>,
    /// A vendor session to resume; `None` starts a new one.
    pub resume: Option<String>,
    /// The permission mode to start in.
    pub mode: Mode,
    /// How long an approval waits for an answer before it is denied.
    pub approval_timeout: Duration,
    /// Reasoning effort to request; `None` takes the vendor's default.
    pub effort: Option<String>,
    /// Open `resume` as a new vendor session that continues it, leaving the
    /// original as it was.
    pub fork: bool,
    /// Open the CLI only far enough to list its models: no vendor session,
    /// no prompt. Used by `probe`.
    pub catalog_only: bool,
    /// Load the vendor's plugins, and run their hooks.
    pub plugins: Plugins,
    /// Octet's data directory, for a provider that keeps files of its own
    /// there (Antigravity: its settings, and the workspaces the user
    /// trusted).
    pub data_dir: Option<PathBuf>,
    /// Start although the workspace's own vendor configuration is not
    /// trusted, as long as it is what Octet found when it started
    /// (`--trust-workspace-config`); `None` without the flag.
    pub trust_workspace: Option<TrustedAtStart>,
    /// How Claude is signed in to (Claude only).
    pub auth: Auth,
    /// Notices the session shows first, before its own: what the caller
    /// decided while setting it up (the sign-in a resume fell back to).
    pub start_notices: Vec<String>,
    /// What Octet learned of the opencode this connection starts (opencode
    /// only), before it started it; a caller leaves it `None`.
    pub opencode: Option<OpencodeLaunched>,
}
/// Whether the vendor's plugins load, and whether their hooks run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plugins {
    /// Load the plugins the vendor's settings enable (`--no-plugins` turns it off).
    pub load: bool,
    /// Run the hooks those plugins bring (`--no-plugin-hooks` turns it off).
    pub hooks: bool,
}
impl Default for Plugins {
    fn default() -> Self {
        Self {
            load: true,
            hooks: true,
        }
    }
}
impl Config {
    /// Ask mode, the vendor's default model, a new vendor session.
    pub fn new(engine: Engine, binary: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            engine,
            binary: binary.into(),
            cwd: cwd.into(),
            model: None,
            resume: None,
            mode: Mode::Ask,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            effort: None,
            fork: false,
            catalog_only: false,
            plugins: Plugins::default(),
            data_dir: None,
            trust_workspace: None,
            auth: Auth::Subscription,
            start_notices: Vec::new(),
            opencode: None,
        }
    }
}
/// A skill or command the vendor offers, as it lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillInfo {
    /// What invokes it: `/name` on Claude, the skill item's name on Codex.
    pub name: String,
    /// The vendor's one-line description.
    pub description: String,
    /// Other names that invoke it (Claude).
    pub aliases: Vec<String>,
    /// What it takes after the name, such as `[topic]` (Claude).
    pub argument_hint: String,
    /// Its `SKILL.md` (Codex), which a Codex skill input names.
    pub path: Option<PathBuf>,
}

/// A probe's result: the provider's models and skills.
#[derive(Debug, Default)]
pub struct Listing {
    /// The model catalog.
    pub models: Vec<ModelInfo>,
    /// The skills, empty when the CLI listed none; `None` when it did not
    /// list them (its commands did not come in time, or its list failed),
    /// which is not the same as having none.
    pub skills: Option<Vec<SkillInfo>>,
}

/// What Octet says when a provider whose mode applies from the next turn,
/// and that steers (Codex), confirms a switch while a turn runs.
pub(super) const MODE_NEXT_TURN_NOTICE: &str = "Mode applies from the next turn. \
    The running turn and steering keep their previous permissions; \
    wait for it to finish, or interrupt it and send a new prompt";
/// [`MODE_NEXT_TURN_NOTICE`] for a provider that cannot steer (opencode):
/// its `/steer` is queued as the next prompt, which runs under the new mode.
const MODE_NEXT_TURN_NOTICE_NO_STEER: &str = "Mode applies from the next turn. \
    The running turn keeps its previous permissions; \
    wait for it to finish, or interrupt it and send a new prompt";

/// The next-turn notice for a provider that can `steer` or not.
pub(super) fn mode_next_turn_notice(steer: bool) -> &'static str {
    if steer {
        MODE_NEXT_TURN_NOTICE
    } else {
        MODE_NEXT_TURN_NOTICE_NO_STEER
    }
}

/// The most skills one list keeps, live or cached.
pub const MAX_SKILLS: usize = 512;
/// The most aliases one skill keeps.
const MAX_ALIASES: usize = 16;
/// The most bytes of a skill's description or hint kept.
const SKILL_TEXT: usize = 1024;

/// Whether `name` can be a skill's name: an identifier with no whitespace,
/// so `/name args` splits back into it.
fn skill_name(name: &str) -> bool {
    valid_identifier(name) && !name.chars().any(char::is_whitespace)
}
/// A skill's description or hint, bounded and on one line.
fn skill_text(value: &Value) -> String {
    let text = value.as_str().unwrap_or("");
    let end = text.floor_char_boundary(SKILL_TEXT);
    text[..end].split_whitespace().collect::<Vec<_>>().join(" ")
}

impl SkillInfo {
    /// A skill from its JSON form, `{"name", "description", "aliases",
    /// "argumentHint", "path"}`: the shape Claude's commands use, which a
    /// Codex skill and the cache share. Every field but the name is
    /// optional; a name that `/name args` could not carry gives `None`.
    /// Text is bounded and put on one line, and unusable aliases dropped.
    pub fn from_json(value: &Value) -> Option<Self> {
        let name = value["name"].as_str().filter(|name| skill_name(name))?;
        Some(Self {
            name: name.to_owned(),
            description: skill_text(&value["description"]),
            aliases: value["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|alias| skill_name(alias))
                .take(MAX_ALIASES)
                .map(str::to_owned)
                .collect(),
            argument_hint: skill_text(&value["argumentHint"]),
            path: value["path"]
                .as_str()
                .filter(|path| valid_identifier(path))
                .map(PathBuf::from),
        })
    }
    /// The JSON form `from_json` reads.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "aliases": self.aliases,
            "argumentHint": self.argument_hint,
            "path": self.path,
        })
    }
}

/// Provider-owned picker metadata; selection and resolved ID can differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    /// What to pass the vendor to select this model.
    pub selection: String,
    /// The full model ID it resolves to, when the vendor says.
    pub id: Option<String>,
    /// The display name.
    pub name: String,
    /// The vendor's description.
    pub description: String,
}

/// A reasoning effort level: one word, at most 64 bytes, no control
/// characters. Vendors decide which levels they accept.
///
/// ```
/// use octet_engine::live::valid_effort;
///
/// assert!(valid_effort("high"));
/// assert!(!valid_effort("two words"));
/// ```
pub fn valid_effort(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// A vendor model identifier Octet will pass on or display: non-empty,
/// at most 256 bytes, no control characters.
pub fn valid_identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

/// The user's home directory: `$HOME`, when it is an absolute path. A
/// relative or empty one would resolve against whatever folder Octet runs in.
pub fn home_dir() -> Option<PathBuf> {
    home_from(std::env::var_os("HOME"))
}

/// `home_dir` from `$HOME`'s value.
fn home_from(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|home| home.is_absolute())
}

/// A vendor catalog: `selection_key` names what to pass the vendor,
/// `id_key` the full model ID it resolves to.
fn model_catalog_with(value: &Value, selection_key: &str, id_key: &str) -> Vec<ModelInfo> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .take(256)
        .filter_map(|v| {
            let selection = v[selection_key].as_str()?;
            // Bound untrusted metadata without silently truncating model identifiers.
            if !valid_identifier(selection) {
                return None;
            }
            let id = v[id_key]
                .as_str()
                .filter(|id| valid_identifier(id))
                .map(str::to_owned);
            Some(ModelInfo {
                selection: selection.into(),
                id,
                name: v["displayName"]
                    .as_str()
                    .filter(|s| s.len() <= 512)
                    .unwrap_or(selection)
                    .into(),
                description: v["description"]
                    .as_str()
                    .filter(|s| s.len() <= 2048)
                    .unwrap_or("")
                    .into(),
            })
        })
        .collect()
}

/// How a turn ended. Journals and the status line use `as_str()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The turn finished normally.
    Completed,
    /// The user cancelled it.
    Interrupted,
    /// The vendor reported a failure.
    Failed,
    /// A status Octet does not map, exactly as the vendor sent it.
    Other(String),
}
impl Outcome {
    /// Maps a vendor status string, keeping unknown ones verbatim.
    ///
    /// ```
    /// use octet_engine::live::Outcome;
    ///
    /// assert_eq!(Outcome::from_vendor("completed"), Outcome::Completed);
    /// assert_eq!(Outcome::from_vendor("inProgress").as_str(), "inProgress");
    /// ```
    pub fn from_vendor(status: &str) -> Outcome {
        match status {
            "completed" => Outcome::Completed,
            "interrupted" => Outcome::Interrupted,
            "failed" => Outcome::Failed,
            other => Outcome::Other(other.to_owned()),
        }
    }
    /// The journal and status-line spelling.
    pub fn as_str(&self) -> &str {
        match self {
            Outcome::Completed => "completed",
            Outcome::Interrupted => "interrupted",
            Outcome::Failed => "failed",
            Outcome::Other(status) => status,
        }
    }
}
impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a hook did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// It ran and decided nothing.
    Ran,
    /// It exited with an error.
    Failed,
    /// It blocked the action.
    Blocked,
    /// It answered a tool approval itself: `allow`, `deny` or `ask`.
    Decided(String),
}
impl HookOutcome {
    /// Whether the transcript shows it; a hook that only ran is journal-only.
    #[must_use]
    pub fn notable(&self) -> bool {
        !matches!(self, Self::Ran)
    }
    /// The journal spelling: `ran`, `failed`, `blocked` or `decided`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Decided(_) => "decided",
        }
    }
    /// The approval answer of a hook that decided one.
    pub fn decision(&self) -> Option<&str> {
        match self {
            Self::Decided(decision) => Some(decision),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
/// What a session reports to the interface, in order.
pub enum Event {
    /// Connected: the vendor session ID (empty until the vendor reports one).
    Ready {
        /// The vendor's session or thread ID.
        session: String,
    },
    /// The vendor's model catalog.
    Models(Vec<ModelInfo>),
    /// The model the vendor confirmed it is using.
    ModelSelected(String),
    /// The permission mode the vendor confirmed.
    ModeChanged(Mode),
    /// The reasoning effort the vendor confirmed, or went back to after a
    /// refusal; `None` is its default. Only opencode and Antigravity report
    /// it.
    Effort(Option<String>),
    /// The user's prompt, as the transcript shows it.
    User(String),
    /// A turn began.
    Started,
    /// Streamed reply text.
    Text(String),
    /// A tool call or result, as a preview.
    Tool(ToolCall),
    /// The vendor asks to run something and waits for the user.
    Approval {
        /// Octet's ID for answering it.
        id: u64,
        /// The full request, as shown to the user.
        detail: String,
        /// What it would do, for the dialog's first lines.
        summary: ApprovalSummary,
    },
    /// An approval was answered, timed out or withdrawn.
    ApprovalClosed(u64),
    /// Token or cost usage, ready to display.
    Usage(String),
    /// How many of the vendor's background tasks are running. Claude starts
    /// a turn of its own when one ends after its turn did.
    Background(usize),
    /// The turn ended.
    Finished {
        /// How it ended.
        outcome: Outcome,
    },
    /// The skills the vendor offers in this workspace.
    Skills(Vec<SkillInfo>),
    /// A plugin or settings hook ran.
    Hook {
        /// The hook, as the vendor names it (`PreToolUse:Bash`).
        name: String,
        /// The hook event (`PreToolUse`, `SessionStart`, …).
        event: String,
        /// What it did.
        outcome: HookOutcome,
        /// Its error output, for a hook that failed.
        detail: String,
    },
    /// Something the user should know that is not an error.
    Notice(String),
    /// Something failed; the text says what.
    Error(String),
    /// The session ended; no more events follow.
    Stopped,
}
#[derive(Debug, PartialEq, Eq)]
/// What the interface asks a session to do.
pub enum Command {
    /// Send a prompt, shown as sent.
    Prompt(String),
    /// A prompt whose sent text differs from what the transcript shows
    /// (attachments, goal prompts), with any images.
    PromptWithDisplay {
        /// What the vendor receives.
        wire: String,
        /// What the transcript and journal show.
        display: String,
        /// Images sent after the text; read when the prompt is sent.
        images: Vec<ImageAttachment>,
    },
    /// The user's answer to an approval.
    Answer {
        /// The approval's ID from `Event::Approval`.
        id: u64,
        /// Allow once, or deny.
        allow: bool,
    },
    /// Switch the permission mode.
    SetMode(Mode),
    /// Add to the running turn, where the provider supports it.
    Steer(String),
    /// Set the reasoning effort for later turns (`None`: vendor default).
    SetEffort(Option<String>),
    /// Say, as a notice, the reasoning effort in force and the levels on offer.
    DescribeEffort,
    /// Ask the vendor to compact its context; it runs as a turn.
    Compact,
    /// Run one of the vendor's skills as a turn, in the vendor's form.
    Skill {
        /// The skill's name, as the vendor listed it.
        name: String,
        /// Its `SKILL.md`, which a Codex skill input names.
        path: Option<PathBuf>,
        /// What the user typed after the name.
        args: String,
        /// What the transcript and journal show (`/name args`).
        display: String,
        /// Earlier conversation sent with it (a handoff).
        context: Option<String>,
    },
}
impl Command {
    /// Whether this command starts a turn: a prompt or a compaction.
    pub fn starts_turn(&self) -> bool {
        matches!(
            self,
            Command::Prompt(_)
                | Command::PromptWithDisplay { .. }
                | Command::Compact
                | Command::Skill { .. }
        )
    }
    /// What the transcript shows for a turn command.
    fn turn_display(&self) -> Option<&str> {
        match self {
            Command::Prompt(text) => Some(text),
            Command::PromptWithDisplay { display, .. } | Command::Skill { display, .. } => {
                Some(display)
            }
            Command::Compact => Some("/compact"),
            _ => None,
        }
    }
    /// The typed text a prompt command carries, bounded by
    /// [`PROMPT_LIMIT`]; 0 for other commands.
    fn prompt_bytes(&self) -> usize {
        match self {
            Command::Prompt(text) | Command::Steer(text) => text.len(),
            Command::PromptWithDisplay { display, .. } | Command::Skill { display, .. } => {
                display.len()
            }
            Command::Answer { .. }
            | Command::SetMode(_)
            | Command::SetEffort(_)
            | Command::DescribeEffort
            | Command::Compact => 0,
        }
    }
    /// What a prompt command sends the vendor, bounded by [`WIRE_LIMIT`]:
    /// the wire text when it differs from the display.
    fn wire_bytes(&self) -> usize {
        match self {
            Command::PromptWithDisplay { wire, .. } => wire.len(),
            Command::Skill {
                name,
                args,
                context,
                ..
            } => name.len() + args.len() + context.as_ref().map_or(0, String::len),
            other => other.prompt_bytes(),
        }
    }
}
/// Why a command was not queued.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// The prompt is over `PROMPT_LIMIT`.
    #[error("Prompt exceeds the 64 KiB limit")]
    PromptTooLong,
    /// The command queue is full, or the session has stopped.
    #[error("Session is busy or closed; try again")]
    Busy,
}
/// Why the driver stopped. Only `Vendor` failures get the vendor's stderr
/// attached; the others are Octet's own and stderr would mislead.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DriverError {
    #[error("Connection cancelled")]
    Cancelled,
    #[error("Output consumer overloaded; session stopped")]
    ConsumerOverloaded,
    #[error("Turn item limit reached; session stopped")]
    TurnItemLimit,
    #[error("{0}")]
    Vendor(String),
}
impl From<String> for DriverError {
    fn from(message: String) -> Self {
        DriverError::Vendor(message)
    }
}
impl From<&str> for DriverError {
    fn from(message: &str) -> Self {
        DriverError::Vendor(message.to_owned())
    }
}
#[derive(Clone, Debug)]
/// Sends commands to a running session; cheap to clone.
pub struct Handle {
    commands: mpsc::Sender<Command>,
    /// Carries how many turn commands had been sent when the user
    /// cancelled, so a turn queued before the cancel never starts.
    interrupt: watch::Sender<u64>,
    stop: watch::Sender<bool>,
    /// Turn commands sent so far.
    turns: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Tool calls that ran so far, counted by the driver.
    tools_ran: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// A mode that asks takes a new connection, set by the driver.
    asks_anew: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Handle {
    /// Queues `command` without waiting for it to run.
    ///
    /// # Errors
    ///
    /// `PromptTooLong` for an oversized prompt, or `Busy` if the queue is
    /// full or the session has stopped.
    pub fn send(&self, command: Command) -> Result<(), SendError> {
        use std::sync::atomic::Ordering;
        if command.prompt_bytes() > PROMPT_LIMIT || command.wire_bytes() > WIRE_LIMIT {
            return Err(SendError::PromptTooLong);
        }
        // Reserve the slot first: a turn is counted only once nothing can
        // fail, so a concurrent `interrupt` never covers a turn that was
        // refused (and whose number the next prompt would reuse).
        let permit = self.commands.try_reserve().map_err(|_| SendError::Busy)?;
        if command.starts_turn() {
            self.turns.fetch_add(1, Ordering::SeqCst);
        }
        permit.send(command);
        Ok(())
    }
    /// How many tool calls have finished in this session, well or badly, not
    /// counting those whose request was declined, whatever the vendor then
    /// reported. A turn's calls are counted before its
    /// [`Event::Finished`] is sent.
    pub fn tools_ran(&self) -> u64 {
        self.tools_ran.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// Whether a switch to `target` takes a new connection to the same
    /// session, since the vendor's live switch is refused: opencode 2.x, once
    /// it was in a mode that does not ask, is checked again only as it
    /// starts.
    pub fn mode_needs_reconnect(&self, target: Mode) -> bool {
        matches!(target, Mode::Ask | Mode::AcceptEdits)
            && self.asks_anew.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// Cancels the running turn, any turn already sent but not yet started,
    /// or the connection while it is being made.
    pub fn interrupt(&self) {
        let sent = self.turns.load(std::sync::atomic::Ordering::SeqCst);
        self.interrupt.send_modify(|n| *n = sent);
    }
    /// Stops the session.
    pub fn shutdown(&self) {
        let _ = self.stop.send(true);
    }
}
// Output is split before enqueueing. While the consumer is behind, the driver
// stops reading the vendor (backpressure) rather than block the control path or
// drop output; a consumer stalled past octet-core's 2 s delivery limit still
// ends the session there, with a journaled reason.
/// Free event-queue slots below which the driver stops reading the vendor's
/// output until the interface catches up. One frame expands to at most a
/// few events, so this leaves room for it and for the turn's end.
pub(crate) const HEADROOM: usize = 32;
/// The most text one reply adds to the transcript: half the event queue.
const TEXT_LIMIT: usize = 2 * 1024 * 1024;
/// Queue slots text leaves free, for the events that end a turn. Text is
/// also cut to the room left, so a frame of several large blocks sent
/// before the interface reads any cannot overflow the queue and stop the
/// session.
const TEXT_RESERVE: usize = 8;

fn emit(tx: &mpsc::Sender<Event>, event: Event) -> Result<(), DriverError> {
    let mut text = match event {
        Event::Text(text) => text,
        // Tool detail is a preview: megabytes of command output must not flood
        // the queue, so it is cut to one event.
        Event::Tool(mut call) => {
            call.detail = limited(&call.detail);
            return tx
                .try_send(Event::Tool(call))
                .map_err(|_| DriverError::ConsumerOverloaded);
        }
        event => {
            return tx
                .try_send(event)
                .map_err(|_| DriverError::ConsumerOverloaded);
        }
    };
    let room = tx.capacity().saturating_sub(TEXT_RESERVE) * EVENT_BYTES;
    if text.len() > TEXT_LIMIT.min(room) {
        let marker = if text.len() > TEXT_LIMIT && TEXT_LIMIT <= room {
            format!(
                "\n[Octet shows at most {} MiB of one reply; the rest is cut]",
                TEXT_LIMIT / (1024 * 1024)
            )
        } else {
            "\n[Octet is behind on showing replies; the rest is cut]".to_owned()
        };
        // The marker takes room too.
        let keep = TEXT_LIMIT.min(room).saturating_sub(marker.len());
        text.truncate(text.floor_char_boundary(keep));
        text.push_str(&marker);
    }
    let mut remaining = text.as_str();
    while !remaining.is_empty() {
        let end = remaining.floor_char_boundary(EVENT_BYTES);
        let chunk = remaining[..end].to_owned();
        tx.try_send(Event::Text(chunk))
            .map_err(|_| DriverError::ConsumerOverloaded)?;
        remaining = &remaining[end..];
    }
    Ok(())
}

/// How the error of a turn Octet never sent to the vendor starts: one held
/// behind, or sent during, a mode switch the vendor has not confirmed. The
/// interface keeps its queued prompts after such a turn, since they would
/// only be refused too.
pub const NOT_SENT: &str = "Not sent: ";

/// How a session's error starts when its CLI could not be started at all
/// (not installed, say): `Cannot start opencode: …`.
pub const CANNOT_START: &str = "Cannot start ";

/// The demo prompt that opens its sample approval dialog.
pub const APPROVAL_DEMO: &str = "/approval-demo";
/// Refusal: a turn is already running or the session is not ready.
const BUSY: &str = "Wait for the current operation, or cancel it first";
/// Refusal: a steer with no turn to add to.
const NO_TURN: &str = "No turn is running; send it as a prompt";
/// Refusal: full access needs a new launch.
const FULL_ACCESS_RECONNECTS: &str = "Full access is changed by reconnecting; use /mode";

/// Recognises a turn command the user cancelled before it started. The
/// interface counts the turn commands it sends, and a cancel carries that
/// count; a turn numbered at or below it must not run.
#[derive(Default)]
struct TurnGate {
    taken: u64,
}
impl TurnGate {
    /// Counts `command` if it starts a turn; true if it was cancelled. The
    /// cancel is not marked seen, so the caller still handles it.
    fn cancelled(&mut self, command: &Command, cancel: &watch::Receiver<u64>) -> bool {
        if !command.starts_turn() {
            return false;
        }
        self.taken += 1;
        Self::covers(self.taken, cancel)
    }
    /// The number of the last turn command counted.
    fn last(&self) -> u64 {
        self.taken
    }
    /// Whether the user's last cancel covers the turn numbered `turn`.
    fn covers(turn: u64, cancel: &watch::Receiver<u64>) -> bool {
        *cancel.borrow() >= turn
    }
}

/// Appends `item`, dropping and returning the oldest entry once `list` holds
/// `max`, so per-connection lists stay bounded.
fn push_bounded<T>(list: &mut VecDeque<T>, item: T, max: usize) -> Option<T> {
    let dropped = if list.len() >= max {
        list.pop_front()
    } else {
        None
    };
    list.push_back(item);
    dropped
}

fn limited(text: &str) -> String {
    let end = text.floor_char_boundary(EVENT_BYTES);
    if end == text.len() {
        text.to_owned()
    } else {
        format!("{}{PREVIEW_CUT}", &text[..end])
    }
}
/// How long a probe may take before it gives up.
pub const PROBE_LIMIT: Duration = Duration::from_secs(20);

/// The models and skills `config`'s CLI lists, read without opening a
/// vendor session or sending a prompt: the CLI starts catalog-only and is
/// stopped once it has listed them (Codex sends `Ready` after its skills;
/// Claude its skills before its models).
///
/// # Errors
///
/// The provider cannot list its models, or its CLI could not start,
/// failed, or did not list them within `limit`.
pub async fn probe(mut config: Config, limit: Duration) -> Result<Listing, String> {
    let title = config.engine.title();
    if !config.engine.provider().lists_models {
        return Err(format!("{title} cannot list its models"));
    }
    config.catalog_only = true;
    let (handle, mut events, task) = spawn(config);
    let listed = timeout(limit, async {
        let (mut ready, mut models, mut skills) = (false, None, None);
        while let Some(event) = events.recv().await {
            match event {
                Event::Ready { .. } => ready = true,
                Event::Models(list) => models = Some(list),
                Event::Skills(list) => skills = Some(list),
                Event::Error(error) => return Err(error),
                _ => {}
            }
            if ready && let Some(models) = models.take() {
                return Ok(Listing {
                    models,
                    skills: skills.take(),
                });
            }
        }
        Err(format!("{title} stopped before listing its models"))
    })
    .await
    .unwrap_or_else(|_| {
        Err(format!(
            "{title} did not list its models within {} s",
            limit.as_secs()
        ))
    });
    handle.shutdown();
    // Let the session stop its CLI; bounded, like any shutdown.
    let _ = timeout(Duration::from_secs(5), async {
        while events.recv().await.is_some() {}
        let _ = task.await;
    })
    .await;
    listed
}

/// Starts a session for `config` with the default time limits. Returns
/// the command handle, the event stream and the driver task.
pub fn spawn(config: Config) -> (Handle, mpsc::Receiver<Event>, tokio::task::JoinHandle<()>) {
    spawn_with_limits(config, Limits::default())
}
/// Like `spawn`, with explicit time limits. The approval window is
/// `config.approval_timeout` in both.
pub fn spawn_with_limits(
    config: Config,
    limits: Limits,
) -> (Handle, mpsc::Receiver<Event>, tokio::task::JoinHandle<()>) {
    let (commands, rx) = mpsc::channel(16);
    let (interrupt, cancel) = watch::channel(0);
    let (stop, stopping) = watch::channel(false);
    let (events, output) = mpsc::channel(EVENT_CAPACITY);
    let handle = Handle {
        commands,
        interrupt,
        stop,
        turns: std::sync::Arc::default(),
        tools_ran: std::sync::Arc::default(),
        asks_anew: std::sync::Arc::default(),
    };
    let tools_ran = std::sync::Arc::clone(&handle.tools_ran);
    let asks_anew = std::sync::Arc::clone(&handle.asks_anew);
    let task = tokio::spawn(async move {
        let key = std::sync::Arc::new(std::sync::OnceLock::new());
        let channels = Channels {
            commands: rx,
            cancel,
            stopping,
            events: events.clone(),
            key: std::sync::Arc::clone(&key),
            tools_ran,
            asks_anew,
        };
        // The driver runs as its own task, so a bug that panics in it still
        // ends the session with an error and `Stopped`.
        let driver = tokio::spawn((config.engine.provider().start)(config, limits, channels));
        let result = driver
            .await
            .unwrap_or_else(|failure| Err(driver_failed(&failure, key.get())));
        if let Err(error) = result {
            // After the driver stops, bounded waiting can deliver the final error.
            let _ = timeout(FINAL_WAIT, events.send(Event::Error(error))).await;
        }
        let _ = timeout(FINAL_WAIT, events.send(Event::Stopped)).await;
    });
    (handle, output, task)
}

/// What the session says when its driver panicked: the panic's text, with
/// the session's `key` masked in it.
fn driver_failed(failure: &dyn std::fmt::Display, key: Option<&Secret>) -> String {
    let text = format!("The session's driver failed: {failure}");
    match key {
        Some(key) => redact::Redactor::new(key).line(&text),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_driver_panic_is_masked() {
        const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
        let key = crate::auth::check_key(KEY).unwrap();
        // A panic whose text holds the key whole, and cut by `short`.
        let cut = short(&format!("{}{}", "a".repeat(256 - 20), KEY));
        assert!(cut.ends_with(&format!("{}{CUT_MARK}", &KEY[..20])));
        for text in [format!("bad value {KEY} here"), cut] {
            // Unwound without the panic hook, so the test prints nothing.
            let failure = tokio::spawn(async move { std::panic::resume_unwind(Box::new(text)) })
                .await
                .unwrap_err();
            let shown = driver_failed(&failure, Some(&key));
            assert!(shown.starts_with("The session's driver failed: "));
            assert!(shown.contains("sk-ant-usr…wxyz"), "masked");
            assert!(!shown.contains(&KEY[10..20]), "nothing hidden shows");
        }
        // Without a key there is nothing to mask.
        let failure = tokio::spawn(async { std::panic::resume_unwind(Box::new("plain")) })
            .await
            .unwrap_err();
        assert!(driver_failed(&failure, None).contains("plain"));
    }
    #[test]
    fn every_vendor_but_the_demo_forks() {
        for engine in [Engine::CODEX, Engine::CLAUDE, Engine::OPENCODE] {
            assert!(engine.provider().forks, "{engine}");
        }
        assert!(!Engine::ANTIGRAVITY.provider().forks);
        assert!(!Engine::DEMO.provider().forks);
    }
    #[test]
    fn a_provider_with_nothing_to_prepare_has_no_notices() {
        assert_eq!(
            prepare(&Config::new(Engine::CODEX, "codex", "/w")),
            Ok(Prepared::default())
        );
    }
    #[test]
    fn a_skill_round_trips_through_json_and_bad_ones_are_skipped() {
        let skill = SkillInfo {
            name: "superpowers:brainstorming".into(),
            description: "Use before   creative\nwork".into(),
            aliases: vec!["brainstorming".into()],
            argument_hint: "[topic]".into(),
            path: Some("/s/SKILL.md".into()),
        };
        let parsed = SkillInfo::from_json(&skill.to_json()).unwrap();
        assert_eq!(parsed.description, "Use before creative work", "one line");
        assert_eq!(parsed.aliases, skill.aliases);
        assert_eq!(parsed.argument_hint, skill.argument_hint);
        assert_eq!(parsed.path, skill.path);
        for bad in [
            serde_json::json!({"name": "two words"}),
            serde_json::json!({"name": 7}),
            serde_json::json!({}),
        ] {
            assert!(SkillInfo::from_json(&bad).is_none(), "{bad}");
        }
        let aliases = serde_json::json!({"name":"x","aliases":["ok", "no good", 3]});
        assert_eq!(SkillInfo::from_json(&aliases).unwrap().aliases, ["ok"]);
    }
    #[test]
    fn home_is_only_an_absolute_path() {
        assert_eq!(
            home_from(Some("/home/me".into())),
            Some(PathBuf::from("/home/me"))
        );
        assert_eq!(home_from(Some("relative/home".into())), None);
        assert_eq!(home_from(Some("".into())), None);
        assert_eq!(home_from(None), None);
    }
    #[test]
    fn claude_has_time_to_exit_on_its_own() {
        let process =
            |engine| vendor_process(engine, "cli".into(), Vec::new(), Vec::new(), ".".into());
        // Claude Code takes about 0.9 s to exit once its input closes.
        assert_eq!(
            process(Engine::CLAUDE).shutdown_grace,
            Duration::from_millis(1500)
        );
        assert_eq!(
            process(Engine::CODEX).shutdown_grace,
            Duration::from_millis(150)
        );
        // opencode takes under 35 ms, idle or mid-turn.
        assert_eq!(
            process(Engine::OPENCODE).shutdown_grace,
            Duration::from_millis(250)
        );
        // Antigravity 1.5.5 took 375 ms with a session open.
        assert_eq!(
            process(Engine::ANTIGRAVITY).shutdown_grace,
            Duration::from_secs(1)
        );
    }
    #[test]
    fn the_turn_gate_stops_only_turns_sent_before_a_cancel() {
        let (cancel_tx, cancel) = watch::channel(0u64);
        let mut gate = TurnGate::default();
        let prompt = Command::Prompt("a".into());
        // Only turn commands count.
        assert!(!gate.cancelled(&Command::SetMode(Mode::Auto), &cancel));
        assert!(!gate.cancelled(&prompt, &cancel));
        // The interface had sent two turns when the user cancelled.
        cancel_tx.send_modify(|sent| *sent = 2);
        assert!(gate.cancelled(&Command::Compact, &cancel));
        assert!(!gate.cancelled(&prompt, &cancel));
    }
    #[test]
    fn one_huge_reply_is_cut_instead_of_stopping_the_session() {
        let (tx, mut rx) = mpsc::channel(EVENT_CAPACITY);
        let huge = "x".repeat(5 * 1024 * 1024);
        assert!(emit(&tx, Event::Text(huge)).is_ok(), "the queue overflowed");
        let mut text = String::new();
        while let Ok(Event::Text(chunk)) = rx.try_recv() {
            text.push_str(&chunk);
        }
        assert!(text.len() < TEXT_LIMIT + 200, "{}", text.len());
        assert!(text.ends_with("[Octet shows at most 2 MiB of one reply; the rest is cut]"));
    }
    fn test_handle(capacity: usize) -> (Handle, mpsc::Receiver<Command>) {
        let (commands, rx) = mpsc::channel(capacity);
        let (interrupt, _cancel) = watch::channel(0);
        let (stop, _stopping) = watch::channel(false);
        let handle = Handle {
            commands,
            interrupt,
            stop,
            turns: std::sync::Arc::default(),
            tools_ran: std::sync::Arc::default(),
            asks_anew: std::sync::Arc::default(),
        };
        (handle, rx)
    }
    #[test]
    fn a_long_wire_with_a_short_display_is_accepted() {
        let (handle, _rx) = test_handle(4);
        let sent = handle.send(Command::PromptWithDisplay {
            wire: "x".repeat(100 * 1024),
            display: "short".into(),
            images: Vec::new(),
        });
        assert_eq!(sent, Ok(()));
    }
    #[test]
    fn a_long_display_or_wire_is_refused() {
        let (handle, _rx) = test_handle(4);
        let with = |wire: usize, display: usize| Command::PromptWithDisplay {
            wire: "x".repeat(wire),
            display: "y".repeat(display),
            images: Vec::new(),
        };
        assert_eq!(
            handle.send(with(10, PROMPT_LIMIT + 1)),
            Err(SendError::PromptTooLong)
        );
        assert_eq!(
            handle.send(with(WIRE_LIMIT + 1, 10)),
            Err(SendError::PromptTooLong)
        );
        assert_eq!(
            handle.send(Command::Prompt("z".repeat(PROMPT_LIMIT + 1))),
            Err(SendError::PromptTooLong)
        );
    }
    #[test]
    fn send_counts_a_turn_only_when_queued() {
        let (commands, _rx) = mpsc::channel(1);
        let (interrupt, _cancel) = watch::channel(0);
        let (stop, _stopping) = watch::channel(false);
        let handle = Handle {
            commands,
            interrupt,
            stop,
            turns: std::sync::Arc::default(),
            tools_ran: std::sync::Arc::default(),
            asks_anew: std::sync::Arc::default(),
        };
        handle.send(Command::Compact).unwrap();
        // The queue is full: the prompt is refused and never counted.
        assert_eq!(
            handle.send(Command::Prompt("a".into())),
            Err(SendError::Busy)
        );
        assert_eq!(handle.turns.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    #[test]
    fn deadlines_never_overflow() {
        let far = deadline_after(Duration::MAX);
        let now = tokio::time::Instant::now();
        assert!(far > now + Duration::from_hours(8760));
        let near = deadline_after(Duration::from_secs(1));
        assert!(near <= tokio::time::Instant::now() + Duration::from_secs(1));
    }
    #[test]
    fn many_large_blocks_in_one_frame_leave_room_to_finish() {
        // One Claude frame may carry several text blocks, each near the cap,
        // before the interface reads any of them.
        let (tx, mut rx) = mpsc::channel(EVENT_CAPACITY);
        for _ in 0..4 {
            let block = "x".repeat(TEXT_LIMIT);
            assert!(
                emit(&tx, Event::Text(block)).is_ok(),
                "the queue overflowed"
            );
        }
        assert!(
            emit(
                &tx,
                Event::Finished {
                    outcome: Outcome::Completed
                }
            )
            .is_ok()
        );
        let mut text = String::new();
        while let Ok(Event::Text(chunk)) = rx.try_recv() {
            text.push_str(&chunk);
        }
        assert!(text.contains("the rest is cut"), "{}", text.len());
    }
    #[test]
    fn bounded_lists_drop_their_oldest_entry() {
        let mut list = VecDeque::from([1, 2, 3]);
        assert_eq!(push_bounded(&mut list, 4, 3), Some(1));
        assert_eq!(list, [2, 3, 4]);
        assert_eq!(push_bounded(&mut list, 5, 8), None);
        assert_eq!(list, [2, 3, 4, 5]);
    }
    use serde_json::json;
    #[test]
    fn identifiers_are_bounded_single_line_and_non_empty() {
        assert!(valid_identifier("gpt-5.5"));
        assert!(valid_identifier(&"x".repeat(256)));
        for bad in ["", "a\u{1b}b", "a\nb"] {
            assert!(!valid_identifier(bad), "{bad:?}");
        }
        assert!(!valid_identifier(&"x".repeat(257)));
    }
    #[test]
    fn catalog_rejects_invalid_identifiers_and_bounds_metadata() {
        let models = model_catalog_with(
            &json!([
                {"value":"sonnet","displayName":"Sonnet"},
                {"value":"bad\u{1b}id"},
                {"value":"x".repeat(257)},
                {"value":"custom","resolvedModel":"full-id","description":"x".repeat(2049)}
            ]),
            "value",
            "resolvedModel",
        );
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, None);
        assert_eq!(models[1].id.as_deref(), Some("full-id"));
        assert!(models[1].description.is_empty());
        assert!(model_catalog_with(&Value::Null, "model", "model").is_empty());
    }
    #[test]
    fn unknown_vendor_status_is_kept_verbatim() {
        for known in ["completed", "interrupted", "failed"] {
            assert_eq!(Outcome::from_vendor(known).as_str(), known);
        }
        assert_eq!(Outcome::from_vendor("completed"), Outcome::Completed);
        let other = Outcome::from_vendor("inProgress");
        assert_eq!(other, Outcome::Other("inProgress".into()));
        assert_eq!(other.to_string(), "inProgress");
    }
    #[test]
    fn engines_compare_and_hash_by_name() {
        use std::collections::HashMap;
        let copy = Engine::parse("codex").unwrap();
        assert_eq!(copy, Engine::CODEX);
        assert_ne!(Engine::CODEX, Engine::CLAUDE);
        let mut binaries = HashMap::new();
        binaries.insert(Engine::CODEX, "a");
        assert_eq!(binaries.get(&copy), Some(&"a"));
        assert_eq!(format!("{:?}", Engine::CLAUDE), "claude");
    }
    #[test]
    fn the_next_turn_mode_notice_reads_as_one_sentence_pair() {
        assert_eq!(
            MODE_NEXT_TURN_NOTICE,
            "Mode applies from the next turn. The running turn and steering keep their previous permissions; wait for it to finish, or interrupt it and send a new prompt"
        );
        assert_eq!(mode_next_turn_notice(true), MODE_NEXT_TURN_NOTICE);
        // The interface recognises a turn never sent by this prefix.
        assert_eq!(NOT_SENT, "Not sent: ");
        // A provider that cannot steer queues `/steer` as the next prompt,
        // which does run under the new mode: its notice leaves steering out.
        assert_eq!(
            mode_next_turn_notice(false),
            "Mode applies from the next turn. The running turn keeps its previous permissions; wait for it to finish, or interrupt it and send a new prompt"
        );
    }
    #[test]
    fn effort_levels_are_checked_where_the_provider_lists_them() {
        /// A provider with no effort setting at all.
        static NONE: Provider = Provider {
            takes_effort: false,
            ..demo::PROVIDER
        };
        for level in ["low", "medium", "high", "xhigh", "max"] {
            assert_eq!(Engine::CLAUDE.check_effort(level), Ok(()), "{level}");
        }
        assert_eq!(
            Engine::CLAUDE.check_effort("bogus"),
            Err("Claude takes effort low, medium, high, xhigh or max".to_owned())
        );
        // Codex's and opencode's levels depend on the model, so any word is
        // passed on.
        assert_eq!(Engine::CODEX.check_effort("minimal"), Ok(()));
        assert_eq!(Engine::OPENCODE.check_effort("max"), Ok(()));
        // A provider with no effort setting at all says so.
        assert_eq!(
            Engine(&NONE).check_effort("high"),
            Err("Demo does not take a reasoning effort level".to_owned())
        );
    }
    #[test]
    fn the_table_is_complete_and_unambiguous() {
        let names: Vec<&str> = Engine::ALL.iter().map(|e| e.as_str()).collect();
        // Vendors first, then the demo; this order is what help shows.
        assert_eq!(
            names,
            ["codex", "claude", "opencode", "antigravity", "demo"]
        );
        for engine in Engine::ALL {
            assert_eq!(Engine::parse(engine.as_str()), Some(*engine));
            assert!(engine.provider().modes.iter().all(|m| !m.is_empty()));
            assert!(!engine.title().is_empty());
        }
        assert_eq!(Engine::ALL.iter().filter(|e| e.offline()).count(), 1);
        assert!(Engine::DEMO.offline() && !Engine::DEMO.is_vendor());
    }
    #[test]
    fn engines_parse_their_own_spelling_only() {
        for engine in Engine::ALL.iter().copied() {
            assert_eq!(Engine::parse(engine.as_str()), Some(engine));
            assert_eq!(engine.to_string(), engine.as_str());
        }
        assert_eq!(Engine::parse("Claude"), None);
        assert!(!Engine::DEMO.is_vendor());
    }
    #[test]
    fn send_errors_keep_their_wording() {
        assert_eq!(
            SendError::PromptTooLong.to_string(),
            "Prompt exceeds the 64 KiB limit"
        );
        assert_eq!(
            SendError::Busy.to_string(),
            "Session is busy or closed; try again"
        );
    }
}
