//! The interface state: connection, transcript, composer and dialogs, and how
//! vendor events change it. Drawing is in `view`.
use crate::{
    editor::Editor,
    mascot::State,
    text::{Sanitizer, clean, strip},
};
use octet_core::Event;
use ratatui::prelude::*;
use std::fmt::Write as _;
use std::{collections::VecDeque, path::PathBuf};

const MAX_BYTES: usize = 512 * 1024;
/// Prompts that can wait for the running turn.
pub(crate) const QUEUE_LIMIT: usize = 8;
/// Prompts kept for Up/Down.
const HISTORY_LIMIT: usize = 50;
/// Shown when an edit would push the draft past the prompt limit.
pub(crate) const PROMPT_FULL: &str = "Prompt limit reached";
const BLOCK_BYTES: usize = 64 * 1024;
/// How far a streaming reply may outgrow `BLOCK_BYTES` before its start is
/// dropped: each drop re-wraps the whole reply, so it happens in steps.
const BLOCK_SLACK: usize = 16 * 1024;
/// Transcript entries kept on screen; older ones are in the journal.
const MAX_ENTRIES: usize = 160;
/// Models listed per `/model` page.
pub(crate) const CATALOG_PAGE: usize = 20;
/// The farthest the conversation scrolls back, in rows.
pub(crate) const MAX_SCROLL: usize = 65_536;
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Role {
    User,
    Assistant,
    Tool,
    Notice,
    /// A notice the user must not miss, shown like an error.
    Warning,
    Error,
    Shell,
    ShellFailed,
}
pub(crate) struct Entry {
    pub(crate) role: Role,
    /// The provider connected when it was added, so a handoff can say who
    /// wrote each reply.
    pub(crate) engine: octet_core::Engine,
    pub(crate) text: String,
    /// The width `cache` was wrapped at; `None` until it is.
    pub(crate) width: Option<u16>,
    pub(crate) cache: Vec<Line<'static>>,
    /// Where appended text starts re-wrapping.
    pub(crate) tail: crate::view::transcript::Tail,
    /// The calls of a tools entry, in order.
    pub(crate) tools: Vec<octet_core::ToolCall>,
    /// Its calls are drawn in full.
    pub(crate) expanded: bool,
    /// Its turn ended: calls still running were stopped.
    pub(crate) turn_over: bool,
    /// Its place in the conversation, newest highest.
    pub(crate) seq: u64,
}
impl Entry {
    pub(crate) fn new(role: Role, engine: octet_core::Engine, text: String) -> Self {
        Self {
            role,
            engine,
            text,
            width: None,
            cache: Vec::new(),
            tail: crate::view::transcript::Tail::default(),
            tools: Vec::new(),
            expanded: false,
            turn_over: false,
            seq: 0,
        }
    }
    /// An empty tools entry, drawn in full when `expanded`.
    pub(crate) fn tools(engine: octet_core::Engine, expanded: bool) -> Self {
        Self {
            expanded,
            ..Self::new(Role::Tool, engine, String::new())
        }
    }
    /// Bytes it holds, for the transcript's limit.
    pub(crate) fn size(&self) -> usize {
        self.text.len()
            + self
                .tools
                .iter()
                .map(|c| c.name.len() + c.target.len() + c.detail.len())
                .sum::<usize>()
    }
    /// A call's start or end: an end replaces the call with its ID (keeping the start's target
    /// when it has none); anything else is added. Its rows are drawn again.
    pub(crate) fn record(&mut self, mut call: octet_core::ToolCall) {
        let same = self
            .tools
            .iter_mut()
            .find(|c| !call.id.is_empty() && c.id == call.id);
        match same {
            Some(existing) => {
                if call.target.is_empty() {
                    call.target = std::mem::take(&mut existing.target);
                }
                *existing = call;
            }
            None => self.tools.push(call),
        }
        self.invalidate();
    }
    /// Its text changed other than at the end: wrap it whole next time.
    pub(crate) fn invalidate(&mut self) {
        self.width = None;
    }
    /// Adds streamed text to the end.
    pub(crate) fn append(&mut self, text: &str) {
        self.text.push_str(text);
        self.tail.grown = true;
    }
}
/// The vendor connection and what it reported.
pub(crate) struct Connection {
    pub(crate) engine: octet_core::Engine,
    pub(crate) mode: octet_core::Mode,
    pub(crate) mode_pending: Option<octet_core::Mode>,
    /// Codex keeps the running turn's permissions when the next mode changes.
    pub(crate) mode_for_turn: Option<octet_core::Mode>,
    /// Whether a turn was running when this interface last sent a mode
    /// switch, until the next mode report (a confirmation, a refusal or a
    /// timeout all report one). Where a mode applies from the next turn,
    /// that, not the turn running when the vendor confirms, decides whether
    /// the running turn keeps its mode: the driver holds a prompt sent
    /// behind an idle switch until the switch resolves.
    pub(crate) mode_sent_mid_turn: Option<bool>,
    pub(crate) workspace: String,
    /// The workspace as the session's configuration names it (`workspace` is the text shown).
    pub(crate) cwd: PathBuf,
    /// Where the session's configuration keeps Octet's files: what `/trust` records into.
    pub(crate) data_dir: Option<PathBuf>,
    pub(crate) model: String,
    pub(crate) requested_model: Option<String>,
    /// The connection resumes (or forks) a vendor session. Asked for no
    /// model, it runs on that session's own, not the provider's default.
    pub(crate) resumes: bool,
    pub(crate) resolved_model: Option<String>,
    pub(crate) models: Vec<octet_core::ModelInfo>,
    /// The active provider's skills, as it last listed them.
    pub(crate) skills: Vec<octet_core::SkillInfo>,
    pub(crate) session: String,
    pub(crate) journal: PathBuf,
    pub(crate) phase: ConnPhase,
    /// The reasoning effort requested; `None` is the vendor default.
    pub(crate) effort: Option<String>,
    /// How Claude is signed in to; only Claude's sessions use it.
    pub(crate) auth: octet_core::Auth,
    /// The session a `/fork` started from, until the vendor names the fork.
    pub(crate) forking_from: Option<String>,
    /// What `/sessions` last listed, for `/resume N`.
    pub(crate) listed: Vec<octet_core::RecentSession>,
    pub(crate) status: String,
    pub(crate) usage: String,
    pub(crate) activity: State,
}
/// Where the vendor connection is, as the interface sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnPhase {
    /// Starting or reconnecting; not ready for prompts.
    Connecting,
    /// Ready, with no turn running.
    Idle,
    /// A turn is running; `cancelling` once the user cancelled it and it
    /// has not ended yet.
    Running { cancelling: bool },
    /// The session ended; only a reconnect leaves this.
    Stopped,
}

impl Connection {
    /// A connection being opened for `config`, journaling to `journal`.
    pub(crate) fn new(config: &octet_core::Config, journal: PathBuf) -> Self {
        Self {
            engine: config.engine,
            mode: config.mode,
            mode_pending: None,
            mode_for_turn: None,
            mode_sent_mid_turn: None,
            workspace: clean(&config.cwd.display().to_string()),
            cwd: config.cwd.clone(),
            data_dir: config.data_dir.clone(),
            model: "awaiting model metadata".into(),
            requested_model: config.model.clone(),
            resumes: config.resume.is_some(),
            resolved_model: None,
            models: Vec::new(),
            skills: Vec::new(),
            session: String::new(),
            journal,
            phase: ConnPhase::Connecting,
            effort: config.effort.clone(),
            auth: config.auth,
            // Announced when the vendor names the fork, which for Claude is
            // after its first turn, possibly several reconnects later.
            forking_from: config.resume.clone().filter(|_| config.fork),
            listed: Vec::new(),
            status: "connecting".into(),
            usage: String::new(),
            activity: State::Thinking,
        }
    }
    /// The session is open (idle or in a turn).
    pub(crate) fn is_ready(&self) -> bool {
        matches!(self.phase, ConnPhase::Idle | ConnPhase::Running { .. })
    }
    /// A turn is running.
    pub(crate) fn is_running(&self) -> bool {
        matches!(self.phase, ConnPhase::Running { .. })
    }
    /// The user cancelled the running turn, which has not ended yet.
    pub(crate) fn is_cancelling(&self) -> bool {
        self.phase == ConnPhase::Running { cancelling: true }
    }
    /// The user cancelled the running turn.
    pub(crate) fn cancel(&mut self) {
        if self.is_running() {
            self.phase = ConnPhase::Running { cancelling: true };
        }
    }
    /// The session has ended.
    pub(crate) fn is_stopped(&self) -> bool {
        self.phase == ConnPhase::Stopped
    }
    /// A turn started or a prompt was sent; a stopped session stays stopped.
    pub(crate) fn start_turn(&mut self) {
        if self.phase != ConnPhase::Stopped {
            self.phase = ConnPhase::Running { cancelling: false };
        }
    }
    /// The running turn ended.
    pub(crate) fn end_turn(&mut self) {
        self.mode_for_turn = None;
        if self.is_running() {
            self.phase = ConnPhase::Idle;
        }
    }
}

/// Where the reader's view ends, so the rows below it can be counted again each frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Anchor {
    /// The entry holding the view's bottom row.
    pub(crate) seq: u64,
    /// The width its rows were counted at.
    pub(crate) width: u16,
    /// Its rows at or above the view's bottom edge; the rest, and every newer entry, are below.
    pub(crate) above: usize,
    /// The scroll it last gave: any other scroll means the reader moved.
    pub(crate) scroll: usize,
}
/// The conversation: entries, scroll and the copyable reply.
pub(crate) struct Transcript {
    pub(crate) entries: VecDeque<Entry>,
    pub(crate) bytes: usize,
    pub(crate) sanitizer: Sanitizer,
    /// Hides the goal completion marker from the reply as shown and copied.
    pub(crate) marker: crate::text::MarkerFilter,
    pub(crate) scroll: usize,
    pub(crate) catalog_focus: Option<usize>,
    /// The current turn's reply as sent, tabs and all, for `/copy`.
    pub(crate) reply: String,
    pub(crate) reply_sanitizer: Sanitizer,
    /// A tool ran since the last text; the next text starts a new paragraph.
    pub(crate) reply_break: bool,
    /// A new turn started; the last reply stays copyable until its first text.
    pub(crate) reply_stale: bool,
    /// Tool calls are drawn in full (Ctrl+O).
    pub(crate) tools_expanded: bool,
    /// The sequence number the next entry takes.
    pub(crate) next_seq: u64,
    /// Where the scrolled-up reader is, so rows added below do not move the view.
    pub(crate) anchor: Option<Anchor>,
    /// Output arrived below the scrolled-up view.
    pub(crate) unseen: bool,
}
/// A prompt as history keeps it: its text and the images sent with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sent {
    pub(crate) text: String,
    pub(crate) images: Vec<octet_core::ImageAttachment>,
}
/// The prompt box: the draft, history, attachments and popups.
pub(crate) struct Composer {
    pub(crate) editor: Editor,
    pub(crate) history: VecDeque<Sent>,
    pub(crate) history_index: Option<usize>,
    /// The draft being written when history browsing began.
    pub(crate) saved_draft: Sent,
    /// Browsing brings back each prompt's images: the draft had none of its
    /// own when browsing began, so none can be lost.
    pub(crate) recall_images: bool,
    /// The workspace, where `!` commands run and `@` looks for files.
    pub(crate) root: PathBuf,
    /// `!` outputs waiting to go with the next prompt.
    pub(crate) attachments: Vec<crate::shell::Ran>,
    /// Images waiting to go with the next prompt (`/image`).
    pub(crate) images: Vec<octet_core::ImageAttachment>,
    /// The suggestion popup, when open.
    pub(crate) completion: Option<crate::composer::Completion>,
    /// The workspace file index for `@`.
    pub(crate) files: crate::files::Files,
    /// A Tab folder listing is still running (perhaps stuck on a slow
    /// mount); the next Tab waits for it instead of starting another.
    pub(crate) listing: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Prompts sent while a turn ran, sent in order as turns finish.
    pub(crate) queue: VecDeque<crate::vendor::Prompt>,
    /// The skill picked in `/skills`, with its provider, while the draft still starts with its
    /// `/name`: sending runs that provider's, even when the other lists the same name.
    pub(crate) chosen_skill: Option<(octet_core::Engine, octet_core::SkillInfo)>,
}
/// An approval waiting for the user.
pub(crate) struct Asked {
    pub(crate) id: u64,
    pub(crate) detail: String,
    pub(crate) summary: octet_core::ApprovalSummary,
    /// When it arrived. A remote answer waits `APPROVAL_ARM` from here, as the desk waits from
    /// when the dialog is drawn.
    pub(crate) arrived: tokio::time::Instant,
}
/// Dialogs over the screen: help, the palette and approvals.
pub(crate) struct Overlays {
    pub(crate) approvals: VecDeque<Asked>,
    pub(crate) approval_scroll: u16,
    /// The front approval's answer keys: they count once the keyboard has been quiet for
    /// `APPROVAL_ARM` since the dialog was drawn (again, after help or the editor covered it).
    pub(crate) approval_guard: Guard,
    /// The end of the front approval's full request has been on screen: until then `A` does
    /// not allow it.
    pub(crate) approval_read: bool,
    /// How many rows of the full request the dialog last showed: PgUp/PgDn move by that many
    /// (eight at most), so no row is skipped.
    pub(crate) approval_page: u16,
    pub(crate) help: bool,
    /// Lines scrolled past at the top of the help screen.
    pub(crate) help_scroll: u16,
    pub(crate) palette: bool,
    /// What the palette is filtered by.
    pub(crate) palette_query: String,
    pub(crate) selection: usize,
}
/// The most rows PgUp/PgDn move the approval's full request, and the fewest it shows when the
/// request has that many and the screen has room.
pub(crate) const APPROVAL_PAGE: u16 = 8;
/// How long the keyboard must be quiet, with a dialog on screen, before its answer keys count.
pub(crate) const APPROVAL_ARM: std::time::Duration = std::time::Duration::from_millis(400);
/// How long typing stays evidence against a dialog: a key this soon before a dialog's first draw,
/// or typing at the approval it replaces this recently, marks it typed-into.
pub(crate) const TYPED_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
/// What a key is to a dialog's answer guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    /// Allow (an approval's `A`, the pairing question's `Y`).
    Allow,
    /// Deny (`D`, Esc; the pairing question's `N`, Enter, Esc, Ctrl+C).
    Deny,
    /// A key the dialog uses that is not typing: a scroll key, Ctrl+C.
    Neutral,
    /// Any other key: typing that reached the dialog.
    Stray,
}
/// What a dialog's answer guard makes of a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Guarded {
    Allow,
    Deny,
    /// An answer key while the keyboard was not quiet, or before the dialog was seen.
    TooSoon,
    /// The first `A` after typing reached the dialog: a second, straight after, allows.
    AgainToAllow,
    /// Not an answer.
    Nothing,
}
/// Guards a dialog's answer keys (an approval, the pairing question) against typing that was
/// meant for the prompt: an answer key counts only once the keyboard has been quiet for
/// [`APPROVAL_ARM`] since the dialog was first drawn and since the last key that reached it,
/// and once typing has reached the dialog, Allow needs its key twice in a row.
#[derive(Debug, Default)]
pub(crate) struct Guard {
    /// The dialog's draw since it was last shown (first, or again after it was hidden), or the
    /// last key that reached it since, whichever is later; `None` while unseen.
    quiet_from: Option<std::time::Instant>,
    /// Typing reached the dialog: a key other than an answer, scroll or Ctrl+C, or an answer
    /// key refused as too soon.
    stray: bool,
    /// The last key was an `A` that counted after stray typing.
    primed: bool,
    /// When typing last reached the dialog.
    typed_at: Option<std::time::Instant>,
    /// The dialog was drawn while the terminal window was out of focus.
    drawn_away: bool,
    /// When the terminal window last regained focus.
    focus_at: Option<std::time::Instant>,
}
impl Guard {
    /// A guard for the dialog that replaces the one `previous` guarded: typed-into when that one
    /// was typed into within [`TYPED_WINDOW`].
    pub(crate) fn after(previous: &Self) -> Self {
        let now = crate::clock::now();
        let recent = previous
            .typed_at
            .is_some_and(|at| now.saturating_duration_since(at) < TYPED_WINDOW);
        Self {
            stray: recent,
            typed_at: previous.typed_at.filter(|_| recent),
            ..Self::default()
        }
    }
    /// The dialog was drawn: the quiet period runs from now, unless it was already on screen.
    /// Each time it is shown (first drawn, or drawn again after it was covered or hidden), a key
    /// within [`TYPED_WINDOW`] before it (`last_key`, any key at all) marks it typed-into:
    /// typing meant for the prompt, or for whatever covered it, may run on into it.
    pub(crate) fn drawn(&mut self, last_key: Option<std::time::Instant>) {
        if self.quiet_from.is_some() {
            return;
        }
        let now = crate::clock::now();
        self.quiet_from = Some(now);
        if last_key.is_some_and(|at| now.saturating_duration_since(at) < TYPED_WINDOW) {
            self.typed(now);
        }
    }
    /// The dialog was drawn while the terminal window was out of focus: not seen.
    pub(crate) fn drawn_away(&mut self) {
        self.hidden();
        self.drawn_away = true;
    }
    /// The terminal window regained focus: the next draw is a fresh first view, typed-into when
    /// the dialog was drawn while away; a key within [`APPROVAL_ARM`] of now is typing too.
    pub(crate) fn focus_gained(&mut self) {
        let now = crate::clock::now();
        self.hidden();
        self.focus_at = Some(now);
        if std::mem::take(&mut self.drawn_away) {
            self.typed(now);
        }
    }
    /// Typing reached the dialog at `now`.
    fn typed(&mut self, now: std::time::Instant) {
        self.stray = true;
        self.typed_at = Some(now);
    }
    /// Something covers the dialog: it must be seen again before a key answers it.
    pub(crate) fn hidden(&mut self) {
        self.quiet_from = None;
        self.primed = false;
    }
    /// The dialog is on screen and the keyboard has been quiet for [`APPROVAL_ARM`].
    pub(crate) fn armed(&self) -> bool {
        self.quiet_from.is_some_and(|quiet| {
            crate::clock::now().saturating_duration_since(quiet) >= APPROVAL_ARM
        })
    }
    /// Typing reached the dialog: Allow needs its key twice.
    pub(crate) fn typed_into(&self) -> bool {
        self.stray
    }
    /// A key reached the dialog: what it does. Every key restarts the quiet period.
    pub(crate) fn press(&mut self, press: Press) -> Guarded {
        let armed = self.armed();
        let primed = std::mem::take(&mut self.primed);
        let now = crate::clock::now();
        if self.quiet_from.is_some() {
            self.quiet_from = Some(now);
        }
        // A key straight after the window regained focus was typed before the dialog was seen.
        if self
            .focus_at
            .is_some_and(|at| now.saturating_duration_since(at) < APPROVAL_ARM)
        {
            self.typed(now);
        }
        match press {
            Press::Stray => {
                self.typed(now);
                Guarded::Nothing
            }
            Press::Neutral => Guarded::Nothing,
            // An answer key while the keyboard was busy is typing, as any other key is.
            Press::Allow | Press::Deny if !armed => {
                self.typed(now);
                Guarded::TooSoon
            }
            Press::Deny => Guarded::Deny,
            Press::Allow if !self.stray || primed => Guarded::Allow,
            Press::Allow => {
                self.primed = true;
                Guarded::AgainToAllow
            }
        }
    }
    /// Ages the quiet period past [`APPROVAL_ARM`], as if the dialog had been on screen that
    /// long with no key.
    #[cfg(test)]
    pub(crate) fn age(&mut self) {
        self.quiet_from = crate::clock::now().checked_sub(APPROVAL_ARM);
    }
}
impl Overlays {
    /// A different approval is now in front: it starts unscrolled and unseen, and typed-into
    /// only when the one before it was typed into within `TYPED_WINDOW`.
    pub(crate) fn front_changed(&mut self) {
        self.approval_scroll = 0;
        self.approval_guard = Guard::after(&self.approval_guard);
        self.approval_read = false;
        self.approval_page = APPROVAL_PAGE;
    }
    /// Something covers the dialog (help, the palette, the editor): it must
    /// be seen again before a key answers it.
    pub(crate) fn approval_hidden(&mut self) {
        self.approval_guard.hidden();
    }
    /// The front approval is on screen and the keyboard has been quiet for `APPROVAL_ARM`.
    #[cfg(test)]
    pub(crate) fn approval_armed(&self) -> bool {
        self.approval_guard.armed()
    }
}
pub(crate) struct App {
    pub(crate) conn: Connection,
    pub(crate) chat: Transcript,
    pub(crate) composer: Composer,
    pub(crate) overlay: Overlays,
    pub(crate) monochrome: bool,
    /// The status bar's message: the latest note, hint or error.
    pub(crate) status_line: String,
    /// What the status line holds, so a passing state (the quit hint,
    /// "Cancelling…") is cleared by kind, never by comparing text.
    pub(crate) status_kind: StatusKind,
    /// Until when a second Ctrl+C quits; set by the first press on an idle,
    /// empty prompt.
    pub(crate) quit_armed: Option<tokio::time::Instant>,
    /// When the latest key press of any kind reached the interface (the prompt's included), on
    /// the guards' clock: typing just before a dialog appears counts as typing at it.
    pub(crate) last_key: Option<std::time::Instant>,
    /// The terminal window has focus, as far as the terminal says: true until it reports
    /// otherwise (a terminal that sends no focus events always looks focused).
    pub(crate) focused: bool,
    pub(crate) goals: octet_core::goal::GoalRunner,
    /// The one job running off the loop.
    pub(crate) job: Option<crate::jobs::Running>,
    /// The running `!` command, if any.
    pub(crate) shell: Option<crate::shell::Running>,
    /// Every provider's model list, its cache and the probes refreshing it.
    pub(crate) models: crate::models::Models,
    /// The conversation so far, waiting to go with the next prompt to a
    /// provider that took over from another.
    pub(crate) pending_handoff: Option<crate::handoff::Handoff>,
    /// Another provider's skill, picked in `/skills`: it runs once the
    /// switch to that provider is ready.
    pub(crate) pending_skill: Option<SkillRun>,
    /// The turn ending now was never sent (its error starts with
    /// `NOT_SENT`): the queue waits instead of draining into refusals.
    pub(crate) turn_not_sent: bool,
    /// Why the bridge to a hub is off, when it could not start or broke; `/remote-control` says it.
    pub(crate) remote_off: Option<String>,
    /// The pairing `/remote-control pair` opened, while it waits for a phone or the owner's answer.
    pub(crate) pairing: Option<crate::remote::PairWait>,
    /// Whether the Task sidebar shows on wide terminals; F2 flips it.
    pub(crate) sidebar: bool,
    /// The terminal's width at the last frame, for F2 to say when the sidebar can show.
    pub(crate) last_width: u16,
    /// The permission mode the user last chose (at launch, Shift+Tab or
    /// `/mode`), which a vendor may have refused: a switch to another
    /// provider says when it asks that one for another.
    pub(crate) mode_chosen: octet_core::Mode,
    /// The command running now was refused (`App::refuse`), so its typed
    /// line stays; reset before each command.
    pub(crate) refused: bool,
    /// The journals of this interface's earlier connections, oldest first:
    /// the conversation it shows began in them (`/export` takes them too).
    pub(crate) earlier_journals: Vec<PathBuf>,
}
/// A skill to run on a provider the interface is switching to.
#[derive(Debug, Clone)]
pub(crate) struct SkillRun {
    pub(crate) engine: octet_core::Engine,
    pub(crate) skill: octet_core::SkillInfo,
    pub(crate) args: String,
}
impl App {
    pub(crate) fn new(config: &octet_core::Config, journal: PathBuf) -> Self {
        Self {
            conn: Connection::new(config, journal),
            chat: Transcript {
                entries: VecDeque::new(),
                bytes: 0,
                sanitizer: Sanitizer::default(),
                marker: crate::text::MarkerFilter::default(),
                scroll: 0,
                catalog_focus: None,
                reply: String::new(),
                reply_sanitizer: Sanitizer::keeping_tabs(),
                reply_break: false,
                reply_stale: false,
                tools_expanded: false,
                next_seq: 0,
                anchor: None,
                unseen: false,
            },
            composer: Composer {
                editor: Editor::default(),
                history: VecDeque::new(),
                history_index: None,
                saved_draft: Sent::default(),
                recall_images: true,
                root: config.cwd.clone(),
                attachments: Vec::new(),
                images: Vec::new(),
                listing: std::sync::Arc::default(),
                completion: None,
                files: crate::files::Files::Unbuilt,
                queue: VecDeque::new(),
                chosen_skill: None,
            },
            overlay: Overlays {
                approvals: VecDeque::new(),
                approval_scroll: 0,
                approval_guard: Guard::default(),
                approval_read: false,
                approval_page: APPROVAL_PAGE,
                help: false,
                help_scroll: 0,
                palette: false,
                palette_query: String::new(),
                selection: 0,
            },
            monochrome: std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()),
            status_line: String::new(),
            status_kind: StatusKind::Plain,
            quit_armed: None,
            last_key: None,
            focused: true,
            goals: octet_core::goal::GoalRunner::default(),
            job: None,
            shell: None,
            models: crate::models::Models::default(),
            pending_handoff: None,
            pending_skill: None,
            turn_not_sent: false,
            remote_off: None,
            pairing: None,
            sidebar: true,
            last_width: 0,
            mode_chosen: config.mode,
            refused: false,
            earlier_journals: Vec::new(),
        }
    }
    pub(crate) fn connection(&mut self, config: &octet_core::Config, journal: PathBuf) {
        self.composer.completion = None;
        // A `!` command belongs to its session: dropping it kills its group.
        if self.shell.take().is_some() {
            self.note("The running command stopped when the session changed");
        }
        if self.conn.journal != journal {
            self.earlier_journals
                .push(std::mem::take(&mut self.conn.journal));
        }
        // Only the last /sessions listing outlives a connection.
        let listed = std::mem::take(&mut self.conn.listed);
        self.conn = Connection {
            listed,
            ..Connection::new(config, journal)
        };
        self.chat.catalog_focus = None;
        self.calls_over();
        self.drop_approvals();
        self.goals.reset_turn();
    }
    /// The turn ended, finished or not: its calls still running were stopped.
    fn calls_over(&mut self) {
        for entry in self
            .chat
            .entries
            .iter_mut()
            .filter(|e| e.role == Role::Tool && !e.turn_over)
        {
            entry.turn_over = true;
            entry.invalidate();
        }
    }
    /// Another provider takes over: renders the conversation so far to go
    /// with the next prompt. Whether there was anything to carry.
    pub(crate) fn carry_conversation(&mut self) -> bool {
        self.pending_handoff =
            crate::handoff::render(&self.chat.entries, crate::handoff::HANDOFF_BUDGET);
        self.pending_handoff.is_some()
    }
    /// Every journal of the conversation this interface shows, oldest first.
    pub(crate) fn journals(&self) -> Vec<PathBuf> {
        let mut journals = self.earlier_journals.clone();
        journals.push(self.conn.journal.clone());
        journals
    }
    /// A `!` command is running.
    pub(crate) fn shell_running(&self) -> bool {
        self.shell.is_some()
    }
    /// Neither connected nor stopped: the vendor is still starting.
    pub(crate) fn is_connecting(&self) -> bool {
        self.conn.phase == ConnPhase::Connecting
    }
    /// Ready for a prompt: connected, no turn running.
    pub(crate) fn is_idle(&self) -> bool {
        self.conn.phase == ConnPhase::Idle
    }
    /// A turn is running or the connection is still being made; Esc cancels.
    pub(crate) fn is_busy(&self) -> bool {
        self.conn.is_running() || self.is_connecting()
    }
    fn refresh_model_label(&mut self) {
        self.conn.model = match &self.conn.resolved_model {
            Some(id) => self
                .entry_for(id)
                .map_or_else(|| id.clone(), |m| format!("{} · {}", clean(&m.name), id)),
            None if self.conn.engine.offline() => "offline · no model".into(),
            None => self.catalog_selection().map_or_else(
                || {
                    format!(
                        "{} · unconfirmed",
                        self.conn
                            .requested_model
                            .as_deref()
                            .unwrap_or(if self.conn.resumes {
                                "the resumed session's model"
                            } else {
                                "provider default"
                            })
                    )
                },
                |m| {
                    format!(
                        "{} · {} · unconfirmed",
                        clean(&m.name),
                        m.id.as_deref().unwrap_or(&m.selection)
                    )
                },
            ),
        };
    }
    /// The model in use, as its provider and list selection, when its list has it.
    pub(crate) fn current_model(&self) -> Option<(octet_core::Engine, String)> {
        self.catalog_selection()
            .map(|m| (self.conn.engine, m.selection.clone()))
    }
    /// The catalog entry for the confirmed model `id`. Where several share it
    /// (Claude's default and `opus`), the one the user chose; else, when they
    /// chose something, not the default alias.
    fn entry_for(&self, id: &str) -> Option<&octet_core::ModelInfo> {
        let requested = self.conn.requested_model.as_deref();
        let sharing = || {
            self.conn
                .models
                .iter()
                .filter(move |m| m.id.as_deref() == Some(id))
        };
        sharing()
            .find(|m| Some(m.selection.as_str()) == requested)
            .or_else(|| requested.and_then(|_| sharing().find(|m| m.selection != "default")))
            .or_else(|| sharing().next())
    }
    fn catalog_selection(&self) -> Option<&octet_core::ModelInfo> {
        if let Some(id) = &self.conn.resolved_model {
            self.entry_for(id)
        } else if self.conn.requested_model.is_none() && self.conn.resumes {
            // A resumed session keeps its own model, which the vendor names
            // only with its first turn (Claude); the default is not it.
            None
        } else {
            self.conn
                .models
                .iter()
                .find(|m| m.selection == self.conn.requested_model.as_deref().unwrap_or("default"))
        }
    }
    pub(crate) fn mode_details(&self) -> String {
        let mut text = format!("Permission mode: {}", self.conn.mode.label());
        if let Some(active) = self
            .conn
            .mode_for_turn
            .filter(|mode| *mode != self.conn.mode)
        {
            let _ = write!(
                text,
                " (next turn; running turn still uses {})",
                active.label()
            );
            // Only a provider that steers adds to the running turn; elsewhere
            // `/steer` is the next prompt, which takes the new mode.
            if self.conn.engine.provider().steer {
                text.push_str(". Steering does not start a new turn");
            }
        }
        if let Some(pending) = self.conn.mode_pending {
            let _ = write!(text, " (switching to {})", pending.label());
        }
        let _ = write!(text, "\n\n{} mapping:\n", self.conn.engine);
        for mode in octet_core::Mode::ALL {
            let marker = if mode == self.conn.mode { "●" } else { " " };
            let _ = writeln!(
                text,
                "{marker} {:<13} {}",
                mode.label(),
                mode.describe(self.conn.engine)
            );
        }
        text.push_str(
            "\nShift+Tab cycles ask → accept-edits → auto. /mode full-access reconnects with every check off.",
        );
        text
    }
    pub(crate) fn model_details(&self) -> String {
        let selected = self.catalog_selection();
        format!(
            "Provider: {}\nRequested selection: {}\nConfirmed model ID: {}\nCatalog model ID: {}\nModel name: {}\n{}",
            self.conn.engine,
            self.conn
                .requested_model
                .as_deref()
                .unwrap_or("provider default"),
            self.conn
                .resolved_model
                .as_deref()
                .unwrap_or(if self.conn.engine.offline() {
                    "none (offline demo)"
                } else {
                    "not yet reported by provider"
                }),
            selected
                .and_then(|m| m.id.as_deref())
                .unwrap_or("not reported"),
            selected.map_or("not reported", |m| m.name.as_str()),
            selected.map_or("", |m| m.description.as_str())
        )
    }
    /// The current provider's models first (its live list, else its cache),
    /// then every other provider's cached list, in table order.
    /// Every provider's skills for `/skills`: the current provider's as it
    /// listed them (else as cached), then each other's cached for this
    /// workspace.
    pub(crate) fn skill_entries(&self) -> Vec<(octet_core::Engine, octet_core::SkillInfo)> {
        let workspace = self.workspace();
        self.by_provider(&self.conn.skills, |engine| {
            self.models.skills(engine, workspace).to_vec()
        })
    }
    /// For `/skills`, one line for each other provider whose skills for this
    /// workspace are not known: still being listed, or why they could not
    /// be, so a list that is missing is never shown as "none".
    pub(crate) fn skill_gaps(&self) -> Vec<String> {
        let workspace = self.workspace();
        octet_core::Engine::ALL
            .iter()
            .filter(|engine| engine.is_vendor() && **engine != self.conn.engine)
            .filter(|engine| {
                self.models
                    .skill_catalogs
                    .get(**engine, workspace)
                    .is_none()
            })
            .filter_map(|engine| {
                if self.models.probing.contains(engine) {
                    return Some(format!("{engine}: still listing its skills…"));
                }
                // A CLI that could not start at all (not installed) gets no
                // line: `/model list` names it, and a Mac with one vendor
                // would see one for each of the others.
                let reason = match self.models.failed.get(engine) {
                    Some(error) if error.starts_with(octet_core::CANNOT_START) => return None,
                    Some(error) => error.lines().next().unwrap_or_default(),
                    None if self.models.unlisted.contains(engine) => {
                        "it listed its models but not its skills"
                    }
                    None => return None,
                };
                // The way out first: a long reason is cut at the edge.
                Some(format!(
                    "{engine}: skills not listed · /model refresh tries again · {reason}"
                ))
            })
            .collect()
    }
    /// Every provider's models for `/model`, ordered as `skill_entries`.
    pub(crate) fn model_entries(&self) -> Vec<(octet_core::Engine, octet_core::ModelInfo)> {
        self.by_provider(&self.conn.models, |engine| {
            self.models
                .cached(engine)
                .map(|listed| listed.models.clone())
                .unwrap_or_default()
        })
    }
    /// The current provider's `live` list (its `cached` one while that is
    /// empty), then each other vendor provider's `cached` list, in table
    /// order; each item with its provider.
    fn by_provider<T: Clone>(
        &self,
        live: &[T],
        cached: impl Fn(octet_core::Engine) -> Vec<T>,
    ) -> Vec<(octet_core::Engine, T)> {
        let active = self.conn.engine;
        let first = if live.is_empty() {
            cached(active)
        } else {
            live.to_vec()
        };
        let others = octet_core::Engine::ALL
            .iter()
            .copied()
            .filter(|engine| engine.is_vendor() && *engine != active)
            .flat_map(|engine| cached(engine).into_iter().map(move |item| (engine, item)));
        first
            .into_iter()
            .map(|item| (active, item))
            .chain(others)
            .collect()
    }
    /// `/model <selection>` when that resolves to `engine`, else the
    /// explicit form.
    fn select_line(&self, engine: octet_core::Engine, selection: &str) -> String {
        // `/model list` and `/model refresh` are subcommands, not these models.
        let plain = !matches!(selection, "list" | "refresh")
            && octet_core::model::Selection::resolve(
                selection,
                self.conn.engine,
                &self.models.catalogs,
                self.models.auth(),
            )
            .is_ok_and(|resolved| resolved.selection.provider == engine);
        if plain {
            format!("/model {selection}")
        } else {
            format!("/model {engine} {selection}")
        }
    }
    pub(crate) fn show_models(&mut self, page: usize) {
        let entries = self.model_entries();
        let pages = entries.len().div_ceil(CATALOG_PAGE).max(1);
        if page == 0 || page > pages {
            self.note(format!(
                "Choose a catalog page from 1 to {pages}: /model list <page>"
            ));
            return;
        }
        self.note(self.model_details());
        if entries.is_empty() {
            self.note(
                "No model list yet. Explicit model IDs remain supported; /model refresh fetches the lists.",
            );
        } else {
            let active = self.conn.engine;
            let now = std::time::SystemTime::now();
            let counts: Vec<String> = std::iter::once(active)
                .filter(|engine| engine.is_vendor())
                .chain(
                    octet_core::Engine::ALL
                        .iter()
                        .copied()
                        .filter(|engine| engine.is_vendor() && *engine != active),
                )
                .map(|engine| {
                    let count = entries.iter().filter(|(e, _)| *e == engine).count();
                    let live = engine == active && !self.conn.models.is_empty();
                    let fresh = self.models.freshness(engine, live, now);
                    format!("{engine} {count} ({fresh})")
                })
                .collect();
            self.note(format!(
                "{} · page {page}/{pages}. PgUp/PgDn scroll; /model list <page>. Account access may vary.",
                counts.join(" · ")
            ));
            // Page the list so large lists do not evict current details from scrollback.
            let labels = crate::clash::labels(&entries);
            let shown: Vec<String> = entries
                .iter()
                .zip(&labels)
                .skip((page - 1) * CATALOG_PAGE)
                .take(CATALOG_PAGE)
                .map(|((engine, model), label)| {
                    // A model another provider also lists is named with its provider in brackets.
                    let title = label.clone().unwrap_or_else(|| {
                        format!("{} · {engine}", crate::text::clean(&model.name))
                    });
                    format!(
                        "{title}\nModel ID: {}\n{}\nSelect: {}",
                        model.id.as_deref().unwrap_or("unresolved alias"),
                        model.description,
                        self.select_line(*engine, &model.selection)
                    )
                })
                .collect();
            for entry in shown {
                self.note(entry);
            }
        }
        let vendors = octet_core::model::vendor_names();
        self.note(format!(
            "{}\n/model <name> switches provider when needed; the conversation goes with you. \
             /model refresh fetches the lists again.",
            catalog_hint(&vendors)
        ));
        if !entries.is_empty() {
            self.chat.catalog_focus =
                Some((entries.len() - (page - 1) * CATALOG_PAGE).min(CATALOG_PAGE) + 2);
        }
    }
    fn add(&mut self, role: Role, text: &str) {
        let mut text = clean(text);
        if text.len() > BLOCK_BYTES {
            let start = text.ceil_char_boundary(text.len() - BLOCK_BYTES);
            text = format!("[Earlier output is in the journal]\n{}", &text[start..]);
        }
        self.chat.bytes += text.len();
        let mut entry = Entry::new(role, self.conn.engine, text);
        self.chat.next_seq += 1;
        entry.seq = self.chat.next_seq;
        self.chat.entries.push_back(entry);
        self.trim();
    }
    /// An end goes to the current turn's call with its ID, wherever other entries put it; any other
    /// call joins the newest entry when that is an open tools entry under `BLOCK_BYTES`, else
    /// starts one.
    fn tool(&mut self, mut call: octet_core::ToolCall) {
        call.name = clean(&call.name);
        call.target = clean(&call.target);
        call.detail = clean(&call.detail);
        if call.detail.len() > BLOCK_BYTES {
            let start = call
                .detail
                .ceil_char_boundary(call.detail.len() - BLOCK_BYTES);
            call.detail = format!(
                "[Earlier output is in the journal]\n{}",
                &call.detail[start..]
            );
        }
        let paired = (call.phase != octet_core::ToolPhase::Running && !call.id.is_empty())
            .then(|| {
                self.chat.entries.iter().rposition(|e| {
                    e.role == Role::Tool && !e.turn_over && e.tools.iter().any(|c| c.id == call.id)
                })
            })
            .flatten();
        let index = if let Some(index) = paired {
            index
        } else {
            if self
                .chat
                .entries
                .back()
                .is_none_or(|e| e.role != Role::Tool || e.turn_over || e.size() > BLOCK_BYTES)
            {
                let mut entry = Entry::tools(self.conn.engine, self.chat.tools_expanded);
                self.chat.next_seq += 1;
                entry.seq = self.chat.next_seq;
                self.chat.entries.push_back(entry);
            }
            self.chat.entries.len() - 1
        };
        let entry = &mut self.chat.entries[index];
        let before = entry.size();
        entry.record(call);
        self.chat.bytes = self.chat.bytes - before + entry.size();
        self.trim();
    }
    /// The newest call still running, in a turn that has not ended.
    pub(crate) fn running_tool(&self) -> Option<&octet_core::ToolCall> {
        self.chat
            .entries
            .iter()
            .rev()
            .filter(|e| e.role == Role::Tool && !e.turn_over)
            .flat_map(|e| e.tools.iter().rev())
            .find(|c| c.phase == octet_core::ToolPhase::Running)
    }
    /// What is happening now, for the sidebar.
    pub(crate) fn now_line(&self) -> String {
        if !self.overlay.approvals.is_empty() {
            return "Waiting for approval".into();
        }
        match self.conn.phase {
            ConnPhase::Connecting => "Connecting".into(),
            ConnPhase::Stopped => "Stopped".into(),
            ConnPhase::Idle => "Idle".into(),
            ConnPhase::Running { .. } => match self.running_tool() {
                Some(call) => format!(
                    "Running {} {}",
                    crate::view::transcript::label(&call.name),
                    call.target
                )
                .trim_end()
                .to_owned(),
                None if self
                    .chat
                    .entries
                    .back()
                    .is_some_and(|e| e.role == Role::Assistant) =>
                {
                    "Writing reply".into()
                }
                None => "Thinking".into(),
            },
        }
    }
    fn trim(&mut self) {
        while self.chat.bytes > MAX_BYTES || self.chat.entries.len() > MAX_ENTRIES {
            if let Some(old) = self.chat.entries.pop_front() {
                self.chat.bytes -= old.size();
            } else {
                break;
            }
        }
    }
    /// Something that failed, as an `ERROR` entry and on the status line.
    pub(crate) fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status(StatusKind::Plain, &text);
        self.add(Role::Error, &text);
    }
    #[cfg(test)]
    pub(crate) fn last_role(&self) -> Option<Role> {
        self.chat.entries.back().map(|entry| entry.role)
    }
    /// Something the user must not miss, such as permission checks being
    /// off: a transcript warning and the status line.
    pub(crate) fn warn(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status(StatusKind::Plain, &text);
        self.add(Role::Warning, &text);
    }
    /// Information, as a transcript note and on the status line.
    pub(crate) fn note(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status(StatusKind::Plain, &text);
        self.add(Role::Notice, &text);
    }
    /// The sequence number of the latest transcript entry, to tell later ones apart.
    pub(crate) fn last_seq(&self) -> u64 {
        self.chat.next_seq
    }
    /// Puts `prefix` before the text of every entry added after `seq`.
    pub(crate) fn prefix_since(&mut self, seq: u64, prefix: &str) {
        for entry in self.chat.entries.iter_mut().filter(|e| e.seq > seq) {
            entry.text.insert_str(0, prefix);
            entry.invalidate();
            self.chat.bytes += prefix.len();
        }
        self.trim();
    }
    /// Adds a notice to the transcript without touching the status line, for text like a pairing secret.
    pub(crate) fn note_apart(&mut self, text: impl Into<String>) {
        self.add(Role::Notice, &text.into());
    }
    /// The goal file could not be saved; `paused` when the goal was paused
    /// because of it.
    pub(crate) fn goal_save_failed(&mut self, error: impl std::fmt::Display, paused: bool) {
        let paused = if paused { "; paused" } else { "" };
        self.error(format!("Goal persistence failed{paused}: {error}"));
    }
    /// Nothing of the interface can be seen (the terminal is too small, or an editor or the
    /// shell has it): every dialog must be shown again before a key answers it.
    pub(crate) fn dialogs_hidden(&mut self) {
        self.overlay.approval_hidden();
        if let Some(wait) = self.pairing.as_mut() {
            wait.hidden();
        }
    }
    /// The interface has the terminal back from an editor or the shell. The keys typed there
    /// count as a key just now, so a dialog shown again straight after is typed into.
    pub(crate) fn terminal_back(&mut self) {
        self.dialogs_hidden();
        self.last_key = Some(crate::clock::now());
    }
    /// The pairing question waits for the owner's answer.
    pub(crate) fn pairing_asked(&self) -> bool {
        self.pairing
            .as_ref()
            .is_some_and(|wait| wait.question.is_some())
    }
    /// A turn is running or an approval waits: the session is busy.
    pub(crate) fn turn_open(&self) -> bool {
        self.conn.is_running() || !self.overlay.approvals.is_empty()
    }
    /// Ctrl+O: every tools entry is drawn in full, or collapsed again.
    pub(crate) fn toggle_tool_details(&mut self) {
        let expanded = !self.chat.tools_expanded;
        self.chat.tools_expanded = expanded;
        self.chat.anchor = None;
        for entry in self
            .chat
            .entries
            .iter_mut()
            .filter(|e| e.role == Role::Tool)
        {
            entry.expanded = expanded;
            entry.invalidate();
        }
        self.hint(if expanded {
            "Tool details shown"
        } else {
            "Tool details hidden"
        });
    }
    /// A different approval is now in front, or none: a hint about the one
    /// that was goes with it. Every path that closes the front one ends here.
    pub(crate) fn front_approval_changed(&mut self) {
        self.overlay.front_changed();
        self.clear_status(StatusKind::ApprovalGuard);
    }
    /// The session is over, and every waiting approval with it.
    fn drop_approvals(&mut self) {
        self.overlay.approvals.clear();
        self.front_approval_changed();
    }
    /// Why a key did not answer the approval in front, on the status line.
    pub(crate) fn approval_hint(&mut self, text: &str) {
        self.status(StatusKind::ApprovalGuard, text);
    }
    /// A refusal or a passing hint, on the status line only.
    pub(crate) fn hint(&mut self, text: impl Into<String>) {
        self.status(StatusKind::Plain, &text.into());
    }
    /// A command that would reconnect cannot now (`TURN_OPEN`,
    /// `NOT_CONNECTED`): says why, and keeps a typed line in the prompt box.
    pub(crate) fn refuse(&mut self, refusal: &'static str) {
        self.hint(refusal);
        self.refused = true;
    }
    /// Refuses a command with a notice saying why; its line stays in the prompt box.
    pub(crate) fn refuse_with_note(&mut self, why: impl Into<String>) {
        self.note(why);
        self.refused = true;
    }
    /// Shows `text` on the status line as a `kind` of message.
    pub(crate) fn status(&mut self, kind: StatusKind, text: &str) {
        self.status_line = clean(text);
        self.status_kind = kind;
    }
    /// Clears the status line if it still shows a `kind` message.
    pub(crate) fn clear_status(&mut self, kind: StatusKind) {
        if self.status_kind == kind {
            self.status_line.clear();
            self.status_kind = StatusKind::Plain;
        }
    }
    #[expect(
        clippy::too_many_lines,
        reason = "one short arm per event; a fuller state machine is out of scope (spec)"
    )]
    pub(crate) fn event(&mut self, event: Event) {
        match event {
            Event::Models(models) => {
                let now = std::time::SystemTime::now();
                if let Some(note) = self.models.live(self.conn.engine, models.clone(), now) {
                    self.note(note);
                }
                self.conn.models = models;
                self.refresh_model_label();
            }
            Event::ModelSelected(id) => {
                self.conn.resolved_model = Some(id);
                self.refresh_model_label();
            }
            // opencode confirms a level, or puts back the one in force after
            // refusing another: what a reconnect asks for follows it.
            Event::Effort(level) => self.conn.effort = level,
            Event::ModeChanged(mode) => {
                // Every mode report answers the last switch sent (confirmed,
                // refused or timed out), so it is spent here. A report with
                // no switch outstanding (Codex's own, or a late confirmation
                // after a timeout) goes by the turn running now.
                let mid_turn = self
                    .conn
                    .mode_sent_mid_turn
                    .take()
                    .unwrap_or_else(|| self.conn.is_running());
                if self.conn.engine.provider().mode_applies_next_turn
                    && mid_turn
                    && self.conn.is_running()
                {
                    self.conn.mode_for_turn.get_or_insert(self.conn.mode);
                }
                self.conn.mode = mode;
                self.conn.mode_pending = None;
            }
            Event::Ready { session } => {
                self.refresh_model_label();
                // Claude can report its session ID mid-turn: a running or
                // stopped connection keeps its phase.
                if self.conn.phase == ConnPhase::Connecting {
                    self.conn.phase = ConnPhase::Idle;
                }
                self.conn.session = clean(&session);
                if !session.is_empty()
                    && self
                        .conn
                        .forking_from
                        .as_ref()
                        .is_some_and(|from| *from != session)
                    && let Some(from) = self.conn.forking_from.take()
                {
                    self.note(format!("Forked from {from} into {session}"));
                }
                if !self.conn.is_running() {
                    self.conn.status = "ready".into();
                    self.conn.activity = State::Idle;
                }
            }
            Event::User(text) => {
                self.add(Role::User, &text);
                self.chat.scroll = 0;
                self.chat.anchor = None;
                self.chat.unseen = false;
            }
            Event::Started => {
                // This is the driver's turn boundary, unlike the optimistic
                // start when a prompt is queued locally. Earlier mode events
                // already apply to this new turn.
                self.conn.mode_for_turn = None;
                self.conn.start_turn();
                self.conn.activity = State::Thinking;
                self.conn.status = "working".into();
                self.status(StatusKind::Plain, "");
                self.chat.sanitizer = Sanitizer::default();
                self.chat.reply_stale = true;
            }
            Event::Text(text) => {
                self.conn.activity = State::Thinking;
                let shown = self.chat.marker.push(&text);
                // All of it held (a possible start of the goal marker): nothing yet.
                if !shown.is_empty() || text.is_empty() {
                    self.reply_text(&shown);
                }
            }
            Event::Tool(call) => {
                self.flush_marker();
                self.chat.reply_break = true;
                self.conn.activity = State::tool(&call);
                self.tool(call);
            }
            Event::Approval {
                id,
                detail,
                summary,
            } => {
                self.flush_marker();
                let first = self.overlay.approvals.is_empty();
                // What the user consents to drops no character: each hidden one is a token.
                let summary = octet_core::ApprovalSummary {
                    action: octet_core::text::visible(&summary.action),
                    command: summary
                        .command
                        .as_deref()
                        .map(octet_core::text::visible_lines),
                    files: summary
                        .files
                        .iter()
                        .map(|f| octet_core::text::visible(f))
                        .collect(),
                    cwd: summary.cwd.as_deref().map(octet_core::text::visible),
                    scope: octet_core::text::visible(&summary.scope),
                };
                self.overlay.approvals.push_back(Asked {
                    id,
                    detail: octet_core::text::visible_lines(&detail),
                    summary,
                    arrived: tokio::time::Instant::now(),
                });
                if first {
                    self.front_approval_changed();
                }
                // Keys reach an approval before the palette, so it must not wait under one: the
                // palette closes, and (taking no keys while an approval is open) stays closed.
                self.overlay.palette = false;
                // Keys reach it before the pairing question too, from now on, frame or no frame:
                // the question is covered now, not only once a frame draws the approval over it.
                if let Some(wait) = self.pairing.as_mut() {
                    wait.hidden();
                }
            }
            Event::ApprovalClosed(id) => {
                let front = self.overlay.approvals.front().map(|asked| asked.id);
                self.overlay.approvals.retain(|asked| asked.id != id);
                if front == Some(id) {
                    self.front_approval_changed();
                }
            }
            Event::Usage(text) => self.conn.usage = clean(&text),
            Event::Finished { outcome } => {
                self.flush_marker();
                self.calls_over();
                self.conn.end_turn();
                self.clear_status(StatusKind::Cancelling);
                self.conn.status = clean(outcome.as_str());
                self.conn.activity = match outcome {
                    octet_core::Outcome::Completed => State::Success,
                    octet_core::Outcome::Interrupted => State::Sleeping,
                    _ => State::Error,
                };
            }
            Event::Skills(skills) => {
                let now = std::time::SystemTime::now();
                let workspace = self.workspace().to_path_buf();
                let note =
                    self.models
                        .live_skills(self.conn.engine, &workspace, skills.clone(), now);
                self.conn.skills = skills;
                if let Some(note) = note {
                    self.note(note);
                }
            }
            Event::Hook {
                name,
                outcome,
                detail,
                ..
            } => {
                let what = match &outcome {
                    octet_core::HookOutcome::Ran => return,
                    octet_core::HookOutcome::Failed if detail.is_empty() => {
                        format!("Hook {name} failed")
                    }
                    octet_core::HookOutcome::Failed => format!("Hook {name} failed: {detail}"),
                    octet_core::HookOutcome::Blocked => format!("Hook {name} blocked the action"),
                    octet_core::HookOutcome::Decided(d) if d == "allow" => {
                        format!("Hook {name} allowed the tool (Octet was not asked)")
                    }
                    octet_core::HookOutcome::Decided(d) => {
                        format!("Hook {name} answered the approval: {d}")
                    }
                };
                self.note(what);
            }
            // The turn Claude starts when a task ends announces itself.
            Event::Background(_) => {}
            Event::Notice(text) => self.note(text),
            Event::Error(text) => {
                self.add(Role::Error, &text);
                self.conn.status = "error".into();
                self.conn.activity = State::Error;
            }
            Event::Stopped => {
                // A resumed session that stops with an error before it opens
                // may have been refused its model (`/resume N` asks for the
                // journal's, which opencode's rotating free models may drop);
                // /model keeps the session, so it can open with another.
                if self.conn.phase == ConnPhase::Connecting
                    && self.conn.activity == State::Error
                    && self.conn.resumes
                    && self.conn.requested_model.is_some()
                {
                    self.note(format!(
                        "/model {} <model> resumes the same session with another model",
                        self.conn.engine
                    ));
                }
                // A cancelled connection stops without finishing a turn.
                self.calls_over();
                self.clear_status(StatusKind::Cancelling);
                if self.conn.activity != State::Error {
                    self.conn.activity = State::Sleeping;
                }
                self.conn.mode_pending = None;
                self.conn.phase = ConnPhase::Stopped;
                self.conn.mode_for_turn = None;
                if let Some(from) = self.conn.forking_from.take() {
                    self.note(format!(
                        "The fork from {from} did not open; /reconnect tries again"
                    ));
                }
                self.drop_approvals();
                // Nothing would send them, and after a reconnect they would
                // follow newer prompts.
                let dropped = std::mem::take(&mut self.composer.queue).len();
                if dropped > 0 {
                    self.note(format!(
                        "Dropped {}: the session stopped",
                        queued_prompts(dropped)
                    ));
                }
                self.conn.status = "disconnected".into();
            }
        }
    }
    /// The workspace: where the session runs, and what its skills belong to.
    pub(crate) fn workspace(&self) -> &std::path::Path {
        &self.composer.root
    }
    pub(crate) fn mascot_state(&self) -> State {
        if self.overlay.approvals.is_empty() {
            self.conn.activity
        } else {
            State::Approval
        }
    }
    /// A finished `!` command in the transcript.
    pub(crate) fn shell_output(&mut self, ran: &crate::shell::Ran) {
        let output = clean(&ran.output);
        let newline = if output.is_empty() || output.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let role = if ran.ok() {
            Role::Shell
        } else {
            Role::ShellFailed
        };
        self.add(
            role,
            &format!("$ {}\n{output}{newline}{}", ran.command, ran.summary()),
        );
    }
    /// Keeps `ran` for the next prompt, dropping the oldest attachments
    /// beyond 32 KiB of output.
    pub(crate) fn attach(&mut self, mut ran: crate::shell::Ran) {
        ran.output = strip(&ran.output);
        self.composer.attachments.push(ran);
        let total = |all: &[crate::shell::Ran]| all.iter().map(|a| a.output.len()).sum::<usize>();
        let mut dropped = false;
        while self.composer.attachments.len() > 1
            && total(&self.composer.attachments) > crate::shell::OUTPUT_LIMIT
        {
            self.composer.attachments.remove(0);
            dropped = true;
        }
        if dropped {
            self.hint(format!(
                "Dropped the oldest attachment to stay within {} KiB",
                crate::shell::OUTPUT_LIMIT / 1024
            ));
        }
    }
    /// Back to the newest output, cancelling a catalog scroll that the next
    /// frame would otherwise still apply.
    pub(crate) fn follow_latest(&mut self) {
        self.chat.scroll = 0;
        self.chat.catalog_focus = None;
        self.chat.anchor = None;
        self.chat.unseen = false;
    }
    /// Scrolls the conversation by `rows`, up when positive.
    pub(crate) fn scroll_by(&mut self, rows: isize) {
        self.chat.catalog_focus = None;
        self.chat.scroll = self.chat.scroll.saturating_add_signed(rows).min(MAX_SCROLL);
    }
    /// The most recent reply as the vendor sent it, every segment of the
    /// turn, for `/copy`.
    pub(crate) fn last_reply(&self) -> Option<&str> {
        (!self.chat.reply.is_empty()).then_some(self.chat.reply.as_str())
    }
    /// Shows a tail held as a possible start of the goal marker: the turn's
    /// end, a tool call or an approval shows it was none, and it belongs to
    /// the reply before them.
    fn flush_marker(&mut self) {
        let held = self.chat.marker.flush();
        if !held.is_empty() {
            self.reply_text(&held);
        }
    }
    /// Streamed reply text, the goal marker already out: kept for `/copy`
    /// and appended to the reply on screen.
    fn reply_text(&mut self, text: &str) {
        self.keep_reply(text);
        let text = self.chat.sanitizer.push(text);
        if self
            .chat
            .entries
            .back()
            .is_none_or(|e| e.role != Role::Assistant)
        {
            self.add(Role::Assistant, "");
        }
        let e = self
            .chat
            .entries
            .back_mut()
            .expect("an assistant entry was just ensured");
        e.append(&text);
        self.chat.bytes += text.len();
        if e.text.len() > BLOCK_BYTES + BLOCK_SLACK {
            let remove = e.text.ceil_char_boundary(e.text.len() - BLOCK_BYTES);
            e.text.drain(..remove);
            self.chat.bytes -= remove;
            // Its start moved: the next paint wraps it whole, and a
            // scrolled-up reader re-anchors there without moving.
            e.invalidate();
            self.chat.anchor = None;
        }
        self.trim();
    }
    /// Adds streamed text to the reply `/copy` takes, up to just over the
    /// clipboard limit so a cut can still be reported.
    fn keep_reply(&mut self, text: &str) {
        if std::mem::take(&mut self.chat.reply_stale) {
            self.chat.reply.clear();
            self.chat.reply_sanitizer = Sanitizer::keeping_tabs();
            self.chat.reply_break = false;
        }
        let text = self.chat.reply_sanitizer.push(text);
        if text.is_empty() || self.chat.reply.len() > crate::clipboard::LIMIT {
            return;
        }
        if std::mem::take(&mut self.chat.reply_break) && !self.chat.reply.is_empty() {
            self.chat.reply.push_str("\n\n");
        }
        self.chat.reply.push_str(&text);
        if self.chat.reply.len() > crate::clipboard::LIMIT + 1 {
            let end = self
                .chat
                .reply
                .floor_char_boundary(crate::clipboard::LIMIT + 1);
            self.chat.reply.truncate(end);
        }
    }
    #[cfg(test)]
    pub(crate) fn entries_text(&self) -> String {
        self.chat
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
    /// A sent draft joins the history unless it repeats the last one.
    pub(crate) fn remember(&mut self, draft: String) {
        self.remember_with(draft, Vec::new());
    }
    /// A sent draft and the images sent with it, recalled together.
    pub(crate) fn remember_with(&mut self, text: String, images: Vec<octet_core::ImageAttachment>) {
        self.composer.history_index = None;
        let sent = Sent { text, images };
        if self.composer.history.back() != Some(&sent) {
            self.composer.history.push_back(sent);
            if self.composer.history.len() > HISTORY_LIMIT {
                self.composer.history.pop_front();
            }
        }
    }
    /// Inserts at the cursor, or says the prompt is full.
    pub(crate) fn insert_or_warn(&mut self, text: &str) -> bool {
        let fits = self.composer.editor.insert(text);
        if !fits {
            self.hint(PROMPT_FULL);
        }
        fits
    }
    /// Replaces the word before the cursor, or says the prompt is full.
    pub(crate) fn replace_or_warn(&mut self, start: usize, text: &str) -> bool {
        let fits = self.composer.editor.replace(start, text);
        if !fits {
            self.hint(PROMPT_FULL);
        }
        fits
    }
    pub(crate) fn recall(&mut self, older: bool) {
        if self.composer.history.is_empty() {
            return;
        }
        if older {
            let index = self.composer.history_index.map_or_else(
                || {
                    self.composer.recall_images = self.composer.images.is_empty();
                    self.composer.saved_draft = Sent {
                        text: self.composer.editor.text().to_owned(),
                        images: Vec::new(),
                    };
                    self.composer.history.len() - 1
                },
                |i| i.saturating_sub(1),
            );
            self.composer.history_index = Some(index);
            self.show(self.composer.history[index].clone());
        } else if let Some(i) = self.composer.history_index {
            if i + 1 < self.composer.history.len() {
                self.composer.history_index = Some(i + 1);
                self.show(self.composer.history[i + 1].clone());
            } else {
                self.composer.history_index = None;
                let saved = std::mem::take(&mut self.composer.saved_draft);
                self.show(saved);
            }
        }
    }
    /// Puts a sent (or saved) draft back in the prompt box, with its images
    /// unless the draft being written has images of its own.
    fn show(&mut self, sent: Sent) {
        self.composer.editor.set(sent.text);
        if self.composer.recall_images {
            self.composer.images = sent.images;
        }
    }
}
/// The `/model` catalog footer's first line.
fn catalog_hint(vendors: &[&str]) -> String {
    std::iter::once("/model <ID or alias>".to_owned())
        .chain(vendors.iter().map(|v| format!("/model {v} <ID>")))
        .collect::<Vec<_>>()
        .join(" · ")
}
/// "1 queued prompt", "3 queued prompts".
pub(crate) fn queued_prompts(count: usize) -> String {
    format!("{count} queued prompt{}", if count == 1 { "" } else { "s" })
}
/// The bottom-line notice while a cancelled turn winds down.
pub(crate) const CANCELLING: &str = "Cancelling…";

/// What the status line holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StatusKind {
    /// A note, hint or error.
    #[default]
    Plain,
    /// "Press Ctrl+C again to quit", until it expires.
    QuitHint,
    /// "Cancelling…", until the turn (or connection) ends.
    Cancelling,
    /// Why a key did not answer the approval in front, until it closes.
    ApprovalGuard,
}

#[cfg(test)]
mod tests;
