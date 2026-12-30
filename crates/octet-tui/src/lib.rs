//! The terminal interface: the session loop that joins keys, vendor events,
//! `!` commands and the screen.
mod app;
mod bridge;
mod clash;
mod clipboard;
mod clock;
mod commands;
mod composer;
mod editor;
mod event_loop;
mod external;
mod files;
mod handoff;
mod input;
mod jobs;
mod mascot;
mod models;
pub mod pairing;
mod reconnect;
mod registry;
mod remote;
mod shell;
mod terminal;
mod text;
mod vendor;
mod view;
use app::App;
use bridge::Bridge;
use commands::goal_send_failed;
use octet_core::goal::Next;
use octet_core::{Command, Config, Session};
use ratatui::{Terminal, backend::CrosstermBackend};
use registry::COMMANDS;
use std::{io, path::PathBuf, time::Duration};
pub(crate) use terminal::write_terminal;
use terminal::{TerminalGuard, alert};
use vendor::{By, Vendor};
/// Shown after the first Ctrl+C on an idle, empty prompt, as in Claude Code.
pub(crate) const QUIT_HINT: &str = "Press Ctrl+C again to quit";
/// How long that first press stays armed.
pub(crate) const QUIT_WINDOW: Duration = Duration::from_millis(1500);
/// What a key or command asks the session loop to do. Dropping one loses
/// work (a job, an exit), so it must be used.
#[must_use]
pub(crate) enum Action {
    Continue,
    Suspend,
    /// Run a `!` line; `attach` keeps its output for the next prompt.
    RunShell {
        command: String,
        attach: bool,
    },
    /// Stop the running `!` command.
    CancelShell,
    /// Run disk or program work off the event loop.
    Job(jobs::Job),
    /// Hand the terminal to the user's editor for the draft.
    ExternalEditor,
    Exit(Exit),
}
/// Why a session ended; `run` decides whether to reconnect.
pub(crate) enum Exit {
    Quit,
    New,
    Reconnect,
    Model(octet_core::model::Selection),
    Mode(octet_core::Mode),
    /// Reconnect with a new reasoning effort (providers that take it at launch).
    Effort(Option<String>),
    /// Reconnect with another Claude sign-in (`/auth`).
    Auth(octet_core::Auth),
    /// Reconnect as a new vendor session continuing this one (`/fork`).
    Fork,
    /// Reconnect to a session `/sessions` listed (`/resume N`).
    Resume {
        engine: octet_core::Engine,
        session: String,
        model: Option<String>,
        /// How that session signed in to Claude; `None` for another provider's.
        auth: Option<octet_core::Auth>,
    },
}
/// Every slash command's name, for the CLI help.
pub fn command_names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().map(|spec| spec.name)
}
/// What the interface is started with, beyond the session's configuration.
#[derive(Clone, Debug)]
pub struct Options {
    /// Share the session with a hub over a private socket (off with `--no-remote`).
    pub remote: bool,
    /// The tmux session a hub's `start` launched this interface in, which its registration names.
    pub tmux: Option<String>,
    /// The device that asked the hub to start it.
    pub started_by: Option<String>,
}

/// Runs the interface until the user quits. When a session ends for a
/// reconnect (`/new`, `/reconnect`, `/model`, `/mode`, `/effort`, `/auth`, `/fork`,
/// `/resume`), `reconnect::plan` decides the next one. Journals go in
/// `directory`, and so does the run directory the bridge listens in.
///
/// # Errors
///
/// Fails if the terminal cannot be set up or read, or a session cannot
/// start (for example, the journal directory is not writable).
pub async fn run(mut config: Config, directory: PathBuf, options: Options) -> io::Result<()> {
    restore_terminal_on_panic();
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut retained_app: Option<App> = None;
    let mut binaries = std::collections::HashMap::from([(config.engine, config.binary.clone())]);
    let goal_store = octet_core::goal::GoalStore::new(&directory, &config.cwd);
    // Registered once: a signal that arrives while one session ends and the
    // next opens is kept for the check below, not lost.
    let mut signals = Signals::new()?;
    // What a replaced interface hands the next one.
    let mut carried = Carried::default();
    // Ended sessions whose CLIs are still exiting while the next one runs.
    let mut stopping: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    // Lives across reconnects, and is stopped on every way out of the loop.
    // Shown once, in the first interface.
    let mut started = started_note(&options, &config);
    let mut bridge = Bridge::start(&directory, options.remote, options.tmux).await;
    // One key reader for all sessions: no key is lost to a reconnect.
    let mut keys = event_loop::Keys::new();
    // Shown in a fresh interface, after a switch that drops the transcript.
    let mut opening_notice: Option<String> = bridge.take_note();
    // Shown in the next interface, kept or fresh: full access carried on.
    let mut warning: Option<String> = None;
    loop {
        stopping.retain(|stop| !stop.is_finished());
        if signals.stop_pending().await {
            jobs::on_quit(carried.job.take()).await;
            break;
        }
        let mut session = match Session::open(config.clone(), directory.clone()).await {
            Ok(session) => session,
            Err(error) => {
                let job = carried
                    .job
                    .take()
                    .or_else(|| retained_app.take().and_then(|mut app| app.job.take()));
                bridge.stop().await;
                return Err(open_failed(stopping, job, error).await);
            }
        };
        let mut app = retained_app
            .take()
            .unwrap_or_else(|| App::new(&config, session.journal().to_path_buf()));
        let notices = opening_notice.take().into_iter().chain(started.take());
        greet(&mut app, notices, warning.take());
        carried.give(&mut app);
        attach_models(&mut app, &directory, &config, &binaries);
        if !app.goals.is_attached() {
            attach_goal_store(&mut app, goal_store.clone()).await;
        }
        connect(&mut app, &mut bridge, &config, session.journal()).await;
        let result = event_loop::run_session(
            &mut terminal,
            &guard,
            &mut app,
            &mut session,
            &mut signals,
            &mut bridge,
            &mut keys,
        )
        .await;
        let exit = match result {
            Ok(exit) => exit,
            Err(error) => {
                bridge.stop().await;
                session.shutdown().await;
                stopped(stopping).await;
                jobs::on_quit(app.job.take()).await;
                return Err(error);
            }
        };
        let ended = ended_session(&mut app, &exit);
        let Some(mut plan) = reconnect::plan(exit, &config, &ended, &mut binaries) else {
            session.shutdown().await;
            jobs::on_quit(app.job.take()).await;
            break;
        };
        let earlier = std::mem::take(&mut stopping);
        let ended = end_session(
            session,
            &mut plan,
            earlier,
            &mut terminal,
            &mut app,
            &mut keys,
        );
        match ended.await {
            // Ctrl+C twice while the old CLI exited: no new session opens.
            Ok(None) => break,
            Ok(Some(still)) => stopping = still,
            Err(error) => {
                bridge.stop().await;
                jobs::on_quit(app.job.take()).await;
                return Err(error);
            }
        }
        opening_notice = plan.opening;
        warning = plan.warning;
        config = plan.config;
        // A job and the model lists move with the interface: a fresh one
        // takes them over.
        if !plan.keep_app {
            carried.take(&mut app);
        }
        retained_app = plan.keep_app.then_some(app);
    }
    bridge.stop().await;
    stopped(stopping).await;
    // In this order: keys stop being read before the terminal is given back.
    drop((keys, terminal, guard));
    Ok(())
}
/// Ends `session` as `plan` says: its notices first, then its CLI is
/// stopped, given the earlier sessions still `stopping`; returns those still
/// stopping after, or `None` when the user quit meanwhile (its job ended). A plan that opens a
/// fresh session lets this CLI exit in the background. One that resumes the
/// vendor session waits for every CLI to exit, as no CLI may still be writing
/// it, and meanwhile keeps the screen and keys alive. Fails only if the screen
/// cannot be drawn, once every CLI has exited.
async fn end_session(
    session: Session,
    plan: &mut reconnect::Plan,
    mut stopping: Vec<tokio::task::JoinHandle<()>>,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    keys: &mut event_loop::Keys,
) -> io::Result<Option<Vec<tokio::task::JoinHandle<()>>>> {
    if let Some(why) = plan.pause {
        pause_active_goal(app, why).await;
    }
    for note in std::mem::take(&mut plan.notes) {
        app.note(note);
    }
    if plan.carry_conversation && app.carry_conversation() {
        app.note("The earlier conversation goes with your next prompt.");
    }
    if plan.stop_in_background() {
        stopping.push(tokio::spawn(session.shutdown()));
        return Ok(Some(stopping));
    }
    if !plan.keep_app {
        app.hint(format!("Waiting for {} to stop…", app.conn.engine));
    }
    let stop = tokio::spawn(async move {
        session.shutdown().await;
        stopped(stopping).await;
    });
    if event_loop::while_stopping(terminal, app, keys, plan.keep_app, stop).await? {
        jobs::on_quit(app.job.take()).await;
        return Ok(None);
    }
    Ok(Some(Vec::new()))
}
/// Shows a connection's opening `notices`, then its `warning`.
fn greet(app: &mut App, notices: impl Iterator<Item = String>, warning: Option<String>) {
    for notice in notices {
        app.note(notice);
    }
    if let Some(warning) = warning {
        app.warn(warning);
    }
}
/// What `app` knew about the session that `exit` ended. A mode that
/// reconnects (into or out of full access) is the user's choice too.
fn ended_session<'a>(app: &'a mut App, exit: &Exit) -> reconnect::Ended<'a> {
    if let Exit::Mode(mode) = exit {
        app.mode_chosen = *mode;
    }
    reconnect::Ended {
        session: &app.conn.session,
        journal: &app.conn.journal,
        mode: app.conn.mode,
        chosen: app.mode_chosen,
        effort: app.conn.effort.clone(),
    }
}
/// The desk note for an interface a phone started in full access, if this is one.
fn started_note(options: &Options, config: &Config) -> Option<String> {
    let (tmux, by) = (options.tmux.as_deref(), options.started_by.as_deref());
    bridge::started_note(tmux, by, config.mode)
}
/// Makes a panic on this thread, which runs the event loop, restore the terminal first.
fn restore_terminal_on_panic() {
    let old = std::panic::take_hook();
    let owner = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if panic_restores_terminal(owner) {
            TerminalGuard::restore();
        }
        old(info);
    }));
}
/// Points `app` at a new connection journaling to `journal`, and registers it with the bridge.
async fn connect(app: &mut App, bridge: &mut Bridge, config: &Config, journal: &std::path::Path) {
    app.connection(config, journal.to_path_buf());
    bridge.connected(app, config, journal).await;
    bridge.tell(app);
}
/// A session could not open. An earlier CLI may still be exiting: it is
/// waited for, and the running job ended, before the error is returned.
async fn open_failed(
    stopping: Vec<tokio::task::JoinHandle<()>>,
    job: Option<jobs::Running>,
    error: octet_core::SessionError,
) -> io::Error {
    stopped(stopping).await;
    jobs::on_quit(job).await;
    io::Error::other(error)
}
/// Waits until every ended session's CLI has exited.
async fn stopped(stopping: Vec<tokio::task::JoinHandle<()>>) {
    for stop in stopping {
        let _ = stop.await;
    }
}
/// What an interface that is replaced hands the next: its running job, its
/// pairing and its model lists.
#[derive(Default)]
struct Carried {
    job: Option<jobs::Running>,
    /// The pairing `/remote-control pair` opened, still waiting.
    pairing: Option<remote::PairWait>,
    models: Option<models::Models>,
    /// The mode the user last chose (`App::mode_chosen`).
    mode_chosen: Option<octet_core::Mode>,
}
impl Carried {
    /// Takes what moves on from `app`, which is about to be replaced.
    fn take(&mut self, app: &mut App) {
        self.job = app.job.take();
        self.pairing = app.pairing.take();
        self.models = Some(std::mem::take(&mut app.models));
        self.mode_chosen = Some(app.mode_chosen);
    }
    /// Hands it all to the new `app`.
    fn give(&mut self, app: &mut App) {
        if let Some(job) = self.job.take() {
            app.job = Some(job);
        }
        if let Some(pairing) = self.pairing.take() {
            app.pairing = Some(pairing);
        }
        if let Some(mode) = self.mode_chosen.take() {
            app.mode_chosen = mode;
        }
        if let Some(models) = self.models.take() {
            app.models = models;
        }
    }
}
/// Gives the interface its model lists from the cache in `directory`, with
/// probes started in the workspace, unless it already has them.
fn attach_models(
    app: &mut App,
    directory: &std::path::Path,
    config: &Config,
    binaries: &std::collections::HashMap<octet_core::Engine, PathBuf>,
) {
    if !app.models.is_attached() {
        app.models.attach(
            directory,
            models::Prober {
                cwd: config.cwd.clone(),
                // Each provider's CLI as Octet runs it: a `--binary` override, else its default.
                binaries: binaries.clone(),
                limit: octet_core::PROBE_LIMIT,
                plugins: config.plugins,
                data_dir: config.data_dir.clone(),
                trust_workspace: config.trust_workspace.clone(),
                auth: octet_core::Auth::default(),
                claude_unknown: None,
            },
        );
    }
    // A reconnect may have changed the sign-in the probes use.
    app.models.use_sign_in(models::sign_in_for_probes(config));
}
/// Whether a panic on this thread should restore the terminal: only one on
/// the event loop's thread (`owner`) ends the interface. A background job or
/// index thread that panics is reported and survived, so the terminal must
/// stay as the interface left it.
fn panic_restores_terminal(owner: std::thread::ThreadId) -> bool {
    std::thread::current().id() == owner
}
/// Loads the stored goal on the first connection. A load failure leaves chat
/// usable and the file in place.
async fn attach_goal_store(app: &mut App, store: octet_core::goal::GoalStore) {
    match app.goals.attach(store).await {
        Err(error) => app.note(format!(
            "Stored goal could not be loaded: {error}. Chat is available. Use /goal clear to remove the saved goal, or /goal <objective> to replace it."
        )),
        Ok(())
            if app
                .goals.goal()
                .is_some_and(|goal| goal.status() == octet_core::goal::Status::Paused) =>
        {
            // Rewrites a stored "active" as "paused".
            if let Err(error) = app.goals.save().await {
                app.goal_save_failed(error, false);
            }
            app.note("Stored goal loaded in paused state. Use /goal resume to continue.");
        }
        Ok(()) => {}
    }
}
/// The signals the interface handles, registered once for the whole run.
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    term: tokio::signal::unix::Signal,
    hup: tokio::signal::unix::Signal,
    suspend: tokio::signal::unix::Signal,
}
impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            term: signal(SignalKind::terminate())?,
            hup: signal(SignalKind::hangup())?,
            suspend: signal(SignalKind::from_raw(libc::SIGTSTP))?,
        })
    }
    /// Whether a signal that stops the interface arrived between sessions.
    async fn stop_pending(&mut self) -> bool {
        tokio::select! {
            biased;
            _ = self.interrupt.recv() => true,
            _ = self.term.recv() => true,
            _ = self.hup.recv() => true,
            () = std::future::ready(()) => false,
        }
    }
}
/// Applies a vendor event, then advances a goal whose turn just ended.
async fn session_event(app: &mut App, vendor: &dyn Vendor, event: octet_core::Event) {
    match &event {
        octet_core::Event::Text(text) => app.goals.observe_text(text),
        octet_core::Event::Tool(call) => app.goals.observe_tool(call.phase),
        _ => {}
    }
    let outcome = match &event {
        octet_core::Event::Finished { outcome } => Some(outcome.clone()),
        _ => None,
    };
    let failed = matches!(event, octet_core::Event::Error(_));
    if let octet_core::Event::Error(error) = &event
        && error.starts_with(octet_core::NOT_SENT)
    {
        app.turn_not_sent = true;
    }
    let ready = matches!(event, octet_core::Event::Ready { .. });
    let stopped = matches!(event, octet_core::Event::Stopped);
    if should_alert(app, &event) {
        alert();
    }
    app.event(event);
    if ready && app.is_idle() {
        // Fetch any other provider's model list that is missing or stale.
        for note in app
            .models
            .probe_stale(app.conn.engine, std::time::SystemTime::now())
        {
            app.note(note);
        }
        // A skill picked on the provider just switched to runs now.
        if let Some(run) = app
            .pending_skill
            .take_if(|run| run.engine == app.conn.engine)
            && !input::run_skill(app, vendor, &run.skill, &run.args)
        {
            app.note(format!("The skill /{} was not run", run.skill.name));
        }
    }
    if stopped && let Some(run) = app.pending_skill.take() {
        app.note(format!(
            "The skill /{} was not run: the switch to {} failed",
            run.skill.name, run.engine
        ));
    }
    if failed && let Err(error) = app.goals.turn_failed().await {
        app.goal_save_failed(error, true);
    }
    let Some(outcome) = outcome else {
        return;
    };
    let not_sent = std::mem::take(&mut app.turn_not_sent);
    match app.goals.turn_finished(&outcome).await {
        Ok(Next::Idle) => after_turn(app, vendor, not_sent),
        Ok(Next::Stopped(summary)) => {
            app.note(summary);
            after_turn(app, vendor, not_sent);
        }
        Ok(Next::Continue { prompt, display }) => {
            let command = Command::PromptWithDisplay {
                wire: prompt,
                display,
                images: Vec::new(),
            };
            if let Err(error) = app.begin_turn(vendor, command, By::Goal, "continuing goal") {
                goal_send_failed(app, error).await;
                after_turn(app, vendor, not_sent);
            }
        }
        Err(error) => {
            app.goal_save_failed(error, true);
            after_turn(app, vendor, not_sent);
        }
    }
}
/// After a turn ends: the next queued prompt goes out, unless the turn was
/// never sent (the vendor's mode is unknown), when the queue is kept, since
/// each prompt would only be refused too.
fn after_turn(app: &mut App, vendor: &dyn Vendor, not_sent: bool) {
    if !not_sent {
        send_queued(app, vendor);
        return;
    }
    let kept = app.composer.queue.len();
    if kept > 0 {
        app.note(format!(
            "Kept {kept} queued prompt{}; send them again once {} confirms its mode",
            if kept == 1 { "" } else { "s" },
            app.conn.engine.title()
        ));
    }
}
/// Sends the next prompt queued behind the turn that just ended.
fn send_queued(app: &mut App, vendor: &dyn Vendor) {
    if !app.is_idle() {
        return;
    }
    let Some(prompt) = app.composer.queue.pop_front() else {
        return;
    };
    // A failed send keeps the prompt at the front, to go with the next turn.
    if let Err(error) = app.begin_turn(vendor, prompt.clone().into_command(), By::User, "sending") {
        app.composer.queue.push_front(prompt);
        app.error(format!("A queued prompt could not be sent: {error}"));
    }
}
/// A `!` command's result: in the transcript, on the status line in place
/// of "Running …", and attached when asked.
fn shell_finished(app: &mut App, result: Result<shell::Ran, shell::ShellError>) {
    let attach = app.shell.take().is_some_and(|running| running.attach);
    match result {
        Ok(ran) => {
            app.shell_output(&ran);
            app.hint(format!("$ {} · {}", ran.command, ran.summary()));
            if attach {
                app.attach(ran);
            }
        }
        Err(error) => app.error(error.to_string()),
    }
}
/// Ring once when an approval starts waiting; a burst of requests behind it
/// rings no more.
fn should_alert(app: &App, event: &octet_core::Event) -> bool {
    matches!(event, octet_core::Event::Approval { .. }) && app.overlay.approvals.is_empty()
}
/// A new connection must never continue an autonomous goal by itself.
async fn pause_active_goal(app: &mut App, why: &str) {
    match app.goals.pause_active().await {
        Ok(true) => app.note(format!(
            "Goal paused for {why}. Use /goal resume to continue."
        )),
        Ok(false) => {}
        Err(error) => app.note(format!(
            "Goal paused for {why}, but saving it failed: {error}"
        )),
    }
}
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
