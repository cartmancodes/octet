//! One session's event loop. `wake` is the only `select!`: each arm only
//! returns what woke the loop, so every arm is plainly cancel-safe, and the
//! work is done by named handlers afterwards.
use crate::{
    Action, Exit, Signals,
    app::{App, StatusKind},
    bridge::{Bridge, Remote, answer_job, handle_remote},
    external, files,
    input::{key_action, paste, refresh_completion},
    jobs, session_event, shell, shell_finished,
    terminal::{InputReader, TerminalGuard, fit, regain_terminal},
    vendor::Vendor,
    view,
};
use crossterm::event::{Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use octet_core::{Command, Event, SendError, Session};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::{
    collections::VecDeque,
    future::Future,
    io::{self, Stdout},
    process::ExitStatus,
    time::Duration,
};
use tokio::time::Instant;

/// How often the screen may repaint (about 30 Hz).
const FRAME_TIME: Duration = Duration::from_millis(33);

/// What woke the loop.
enum Wake {
    /// A frame is due.
    Paint,
    /// The "Press Ctrl+C again" window closed.
    QuitHintExpired,
    /// The vendor sent an event; `None` once the session has stopped.
    Vendor(Option<Event>),
    /// The background job ended.
    Job(jobs::Ended),
    /// A model-list probe ended.
    Probed(crate::models::Probed),
    /// The `@` index was built, or its thread went away.
    Index(Option<files::Index>),
    /// The `!` command ended.
    Shell(Result<shell::Ran, shell::ShellError>),
    /// A hub sent a command.
    Remote(Remote),
    /// The pairing `/remote-control pair` opened told something; `None` once it stopped.
    Pairing(Option<crate::remote::Told>),
    /// The external editor exited.
    Editor(io::Result<ExitStatus>),
    /// A key, paste or resize; `None` once the terminal closed.
    Input(Option<io::Result<Input>>),
    /// SIGINT.
    Interrupt,
    /// SIGTERM or SIGHUP: stop now.
    Terminate,
    /// SIGTSTP.
    Suspend,
}

/// Awaits `future` if there is one; otherwise waits forever, so a `select!`
/// arm with nothing to wait for never fires.
async fn maybe<F: Future + Unpin>(future: Option<&mut F>) -> F::Output {
    match future {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

/// The terminal side of one session: what the loop owns besides the app.
struct Loop<'t> {
    terminal: &'t mut Terminal<CrosstermBackend<Stdout>>,
    guard: &'t TerminalGuard,
    /// Shares the session with hubs.
    bridge: &'t mut Bridge,
    /// Keys, which outlive the session: those read as it ends go to the next one.
    keys: &'t mut Keys,
    /// The external editor, while it has the terminal.
    editing: Option<(tokio::process::Child, external::Edit)>,
    dirty: bool,
    last_paint: Instant,
    /// The session's events can still arrive.
    events_open: bool,
}

/// The keys every session reads: one reader, and the keys held for the next
/// session while none ran.
pub(crate) struct Keys {
    /// `None` while the external editor has the terminal.
    reader: Option<InputReader>,
    /// Read while an ended session's CLI exited; the next session takes them first, in order.
    held: VecDeque<io::Result<Input>>,
}

impl Keys {
    pub(crate) fn new() -> Self {
        Self {
            reader: Some(InputReader::new()),
            held: VecDeque::new(),
        }
    }

    /// The reader, started again if the external editor had the terminal when a session ended.
    fn reader(&mut self) -> &mut InputReader {
        self.reader.get_or_insert_with(InputReader::new)
    }
}

/// Runs one session until the user quits or asks for a reconnect. Keys come
/// from `keys`, held ones first.
pub(crate) async fn run_session(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    guard: &TerminalGuard,
    app: &mut App,
    session: &mut Session,
    signals: &mut Signals,
    bridge: &mut Bridge,
    keys: &mut Keys,
) -> io::Result<Exit> {
    keys.reader();
    let mut lp = Loop {
        terminal,
        guard,
        bridge,
        keys,
        editing: None,
        dirty: true,
        last_paint: Instant::now() - Duration::from_secs(1),
        events_open: true,
    };
    loop {
        lp.paint(app)?;
        let wake = lp.wake(app, session, signals).await;
        if let Some(exit) = lp.handle(wake, app, session).await? {
            return Ok(exit);
        }
    }
}

impl Loop<'_> {
    /// Draws a frame if one is due and nothing else has the terminal.
    fn paint(&mut self, app: &mut App) -> io::Result<()> {
        if self.dirty && self.editing.is_none() && frame_due(self.last_paint) {
            self.terminal.draw(|f| view::draw(f, app))?;
            self.last_paint = Instant::now();
            self.dirty = false;
        }
        Ok(())
    }

    /// Waits for the next thing to handle. Each arm only says what woke it.
    async fn wake(&mut self, app: &mut App, session: &mut Session, signals: &mut Signals) -> Wake {
        // Keys held while the last session's CLI exited come first, unless the editor has the terminal.
        if self.editing.is_none()
            && let Some(held) = self.keys.held.pop_front()
        {
            return Wake::Input(Some(held));
        }
        let next_frame = self.last_paint + FRAME_TIME;
        let paint_pending = self.dirty && self.editing.is_none();
        let quit_deadline = app.quit_armed;
        // Disjoint borrows, one per arm.
        let job = &mut app.job;
        let shell = &mut app.shell;
        let index = match &mut app.composer.files {
            files::Files::Building(index) => Some(index),
            _ => None,
        };
        let models = &mut app.models;
        let pairing = &mut app.pairing;
        let editing = &mut self.editing;
        let input = &mut self.keys.reader;
        let bridge = &mut *self.bridge;
        tokio::select! {
            () = tokio::time::sleep_until(next_frame), if paint_pending => Wake::Paint,
            () = tokio::time::sleep_until(quit_deadline.unwrap_or(next_frame)),
                if quit_deadline.is_some() => Wake::QuitHintExpired,
            event = session.events.recv(), if self.events_open => Wake::Vendor(event),
            ended = async {
                match job.as_mut() {
                    Some(running) => running.wait().await,
                    None => std::future::pending().await,
                }
            } => Wake::Job(ended),
            built = maybe(index) => Wake::Index(built.ok()),
            probed = models.next() => Wake::Probed(probed),
            ran = async {
                match shell.as_mut() {
                    Some(running) => running.wait().await,
                    None => std::future::pending().await,
                }
            } => Wake::Shell(ran),
            told = async {
                match pairing.as_mut() {
                    Some(wait) => wait.next().await,
                    None => std::future::pending().await,
                }
            } => Wake::Pairing(told),
            status = async {
                match editing.as_mut() {
                    Some((child, _)) => child.wait().await,
                    None => std::future::pending().await,
                }
            } => Wake::Editor(status),
            key = async {
                match input.as_mut() {
                    Some(reader) => reader.events.recv().await,
                    None => std::future::pending().await,
                }
            } => Wake::Input(key),
            remote = bridge.next_command() => Wake::Remote(remote),
            _ = signals.interrupt.recv() => Wake::Interrupt,
            _ = signals.term.recv() => Wake::Terminate,
            _ = signals.hup.recv() => Wake::Terminate,
            _ = signals.suspend.recv() => Wake::Suspend,
        }
    }

    /// Acts on what woke the loop; `Some` ends the session.
    async fn handle(
        &mut self,
        wake: Wake,
        app: &mut App,
        session: &Session,
    ) -> io::Result<Option<Exit>> {
        match wake {
            Wake::Paint => return Ok(None),
            Wake::QuitHintExpired => {
                app.quit_armed = None;
                app.clear_status(StatusKind::QuitHint);
            }
            Wake::Vendor(Some(event)) => {
                // Turn ends paint at once rather than waiting for the frame timer.
                if matches!(event, Event::Finished { .. } | Event::Error(_)) {
                    self.last_paint = Instant::now() - FRAME_TIME;
                }
                session_event(app, &session.handle, event).await;
                // The session journals each event before handing it over: hubs may read it now.
                self.bridge.wrote();
            }
            Wake::Vendor(None) => {
                self.events_open = false;
                app.event(Event::Stopped);
            }
            Wake::Job(ended) => {
                // A job a phone asked for (its `/export`) is answered now that it is done.
                match app.job.take().and_then(jobs::Running::into_asker) {
                    Some(asker) => {
                        let reply = answer_job(app, ended, &asker);
                        self.bridge.reply(asker.peer, asker.req, reply);
                    }
                    None => jobs::apply(app, ended),
                }
            }
            Wake::Probed(probed) => {
                for note in app.models.probed(probed, std::time::SystemTime::now()) {
                    app.note(note);
                }
            }
            Wake::Index(built) => {
                app.composer.files = built.map_or(files::Files::Unbuilt, files::Files::Ready);
                refresh_completion(app);
            }
            Wake::Shell(ran) => shell_finished(app, ran),
            Wake::Pairing(told) => crate::remote::apply(app, told),
            Wake::Remote(remote) => {
                let (peer, req) = (remote.peer, remote.req);
                let (result, action) =
                    handle_remote(app, &session.handle, remote, self.editing.is_some()).await;
                // A command that started a job is answered when the job ends.
                if let Some(result) = result {
                    self.bridge.reply(peer, req, result);
                }
                if let Some(exit) = self.apply(action, app)? {
                    return Ok(Some(exit));
                }
            }
            Wake::Editor(status) => self.finish_editor(app, &status)?,
            Wake::Input(Some(input)) => return self.input(app, session, input?).await,
            // While an editor waits in cooked mode, Ctrl+C is meant for it.
            Wake::Interrupt if self.editing.is_some() => {}
            Wake::Input(None) | Wake::Interrupt => return Ok(Some(Exit::Quit)),
            Wake::Terminate => {
                self.stop_editor().await;
                return Ok(Some(Exit::Quit));
            }
            Wake::Suspend => self.suspend(app)?,
        }
        self.dirty = true;
        self.share(app).await;
        Ok(None)
    }

    /// Tells the bridge what changed: the registration, then the state and catalog frames.
    async fn share(&mut self, app: &mut App) {
        self.bridge.refresh(app).await;
        self.bridge.publish(app);
        self.bridge.tell(app);
    }

    /// A key, paste or resize.
    async fn input(
        &mut self,
        app: &mut App,
        session: &Session,
        input: Input,
    ) -> io::Result<Option<Exit>> {
        let waiting = !self.keys.held.is_empty()
            || self
                .keys
                .reader
                .as_ref()
                .is_some_and(|reader| !reader.events.is_empty());
        self.last_paint = after_input(self.last_paint, &input, waiting);
        let action = match input {
            Input::Key(key) if key.kind != KeyEventKind::Release => {
                key_action(app, &session.handle, key).await
            }
            Input::Paste(value) => {
                paste(app, &value);
                Action::Continue
            }
            Input::Resize(_, _) => {
                fit(self.terminal)?;
                Action::Continue
            }
            Input::FocusGained | Input::FocusLost => {
                crate::input::focus(app, matches!(input, Input::FocusGained));
                Action::Continue
            }
            _ => Action::Continue,
        };
        let exit = self.apply(action, app)?;
        // A key that asked for the `@` index starts its build.
        if matches!(app.composer.files, files::Files::Wanted) {
            app.composer.files = files::Files::build(app.composer.root.clone());
        }
        self.dirty = true;
        self.share(app).await;
        Ok(exit)
    }

    /// Carries out what a key or command asked for.
    fn apply(&mut self, action: Action, app: &mut App) -> io::Result<Option<Exit>> {
        match action {
            Action::Continue => {}
            // The command checked that no job is running.
            Action::Job(next) => {
                app.hint(next.label);
                app.job = Some(jobs::Running::spawn(next));
            }
            Action::ExternalEditor => self.start_editor(app)?,
            Action::RunShell { command, attach } => {
                app.hint(format!("Running {command} · Esc to stop"));
                app.shell = Some(shell::Running::spawn(
                    command,
                    app.composer.root.clone(),
                    attach,
                ));
            }
            Action::CancelShell => {
                if let Some(running) = app.shell.as_mut() {
                    running.cancel();
                }
            }
            Action::Suspend => self.suspend(app)?,
            Action::Exit(exit) => return Ok(Some(exit)),
        }
        Ok(None)
    }

    /// Hands the terminal to the user's editor for the draft.
    fn start_editor(&mut self, app: &mut App) -> io::Result<()> {
        let edit = match external::prepare(app.composer.editor.text(), &external::editor_command())
        {
            Ok(edit) => edit,
            Err(error) => {
                app.error(error.to_string());
                return Ok(());
            }
        };
        // Stop reading keys so the editor gets them all. A waiting dialog
        // is hidden behind it, and must be seen again before a key answers.
        self.keys.reader = None;
        app.dialogs_hidden();
        TerminalGuard::restore();
        let (program, args) = edit.command();
        match tokio::process::Command::new(program)
            .args(args)
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => self.editing = Some((child, edit)),
            Err(error) => {
                regain_terminal(self.guard, self.terminal, &mut self.keys.reader)?;
                app.terminal_back();
                app.note(format!("Cannot start {}: {error}", edit.editor));
            }
        }
        Ok(())
    }

    /// The editor exited: takes the terminal back, and the edited draft.
    fn finish_editor(&mut self, app: &mut App, status: &io::Result<ExitStatus>) -> io::Result<()> {
        let Some((_, edit)) = self.editing.take() else {
            return Ok(());
        };
        // The editor may have changed the terminal behind crossterm's record
        // of it; clear the record first.
        let _ = crossterm::terminal::disable_raw_mode();
        regain_terminal(self.guard, self.terminal, &mut self.keys.reader)?;
        app.terminal_back();
        let code = status.as_ref().ok().and_then(ExitStatus::code);
        match edit.finish(code) {
            Ok(text) => app.composer.editor.set(text),
            Err(error) => app.error(error.to_string()),
        }
        Ok(())
    }

    /// Ctrl+Z or SIGTSTP: suspends to the shell. While the editor has the
    /// terminal it restores it on `fg`; Octet only stops alongside it.
    fn suspend(&mut self, app: &mut App) -> io::Result<()> {
        if self.editing.is_some() {
            // SAFETY: raise only delivers SIGSTOP to this process.
            unsafe {
                libc::raise(libc::SIGSTOP);
            }
            return Ok(());
        }
        let guard = self.guard;
        to_the_shell(app, || guard.suspend())?;
        fit(self.terminal)
    }

    /// Asks a running editor to quit, so it can put the terminal back, and
    /// kills it if it has not within a second.
    async fn stop_editor(&mut self) {
        let Some((child, _)) = self.editing.as_mut() else {
            return;
        };
        if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
            // SAFETY: signals only the editor this session started.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
        if tokio::time::timeout(Duration::from_secs(1), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

/// Hands the terminal to the shell with `stop` (Ctrl+Z or SIGTSTP) until `fg`. A waiting dialog
/// must be seen again after, and the terminal counts as back even when `stop` fails.
fn to_the_shell(app: &mut App, stop: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    app.dialogs_hidden();
    let stopped = stop();
    app.terminal_back();
    stopped
}

/// Whether the frame cap lets a frame be painted now, `last_paint` being when the last one was.
fn frame_due(last_paint: Instant) -> bool {
    last_paint.elapsed() >= FRAME_TIME
}

/// When the last frame counts as painted once `input` is handled. The
/// user's own typing (a key press or a paste) makes the next frame due at
/// once, as a turn's end does, unless more input already waits: that is
/// handled first, so a burst of keys or a held key paints once per batch.
/// Anything else keeps the frame cap.
fn after_input(last_paint: Instant, input: &Input, waiting: bool) -> Instant {
    let typed = match input {
        Input::Key(key) => key.kind != KeyEventKind::Release,
        Input::Paste(_) => true,
        _ => false,
    };
    if typed && !waiting {
        Instant::now() - FRAME_TIME
    } else {
        last_paint
    }
}

/// A session that has ended: it takes nothing.
struct Stopped;

impl Vendor for Stopped {
    fn send(&self, _: Command) -> Result<(), SendError> {
        Err(SendError::Busy)
    }
    fn interrupt(&self) {}
    fn tools_ran(&self) -> u64 {
        0
    }
    fn mode_needs_reconnect(&self, _: octet_core::Mode) -> bool {
        false
    }
}

/// Keeps the screen and keys alive while an ended session's CLI exits, until
/// `stop` is done. With `editable` (the interface stays for the next session),
/// keys that only edit the draft apply at once; every other key, and every key
/// after it, is held for the next session. Without it, every key is held.
/// Ctrl+C is taken here: a second press within the window asks to quit, which
/// is `Ok(true)`. Esc is dropped: there is nothing here for it to stop. Either
/// way it returns only once `stop` is done.
pub(crate) async fn while_stopping(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    keys: &mut Keys,
    editable: bool,
    mut stop: tokio::task::JoinHandle<()>,
) -> io::Result<bool> {
    let result = stopping_screen(terminal, app, keys, editable, &mut stop).await;
    if !stop.is_finished() {
        let _ = stop.await;
    }
    result
}

async fn stopping_screen(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    keys: &mut Keys,
    editable: bool,
    stop: &mut tokio::task::JoinHandle<()>,
) -> io::Result<bool> {
    let mut dirty = true;
    let mut last_paint = Instant::now() - FRAME_TIME;
    let mut reading = true;
    loop {
        if dirty && last_paint.elapsed() >= FRAME_TIME {
            terminal.draw(|f| view::draw(f, app))?;
            last_paint = Instant::now();
            dirty = false;
        }
        let reader = keys.reader();
        let quit_deadline = app.quit_armed;
        tokio::select! {
            _ = &mut *stop => return Ok(false),
            () = tokio::time::sleep_until(last_paint + FRAME_TIME), if dirty => {}
            () = tokio::time::sleep_until(quit_deadline.unwrap_or(last_paint)),
                if quit_deadline.is_some() =>
            {
                app.quit_armed = None;
                app.clear_status(StatusKind::QuitHint);
                dirty = true;
            }
            key = reader.events.recv(), if reading => match key {
                Some(Ok(Input::Resize(_, _))) => {
                    fit(terminal)?;
                    dirty = true;
                }
                Some(Ok(Input::Key(key))) if key.kind == KeyEventKind::Release => {}
                Some(Ok(Input::Key(key))) if key.code == KeyCode::Esc => {}
                Some(Ok(Input::Key(key)))
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c') =>
                {
                    if app.quit_armed.take().is_some_and(|deadline| Instant::now() < deadline) {
                        return Ok(true);
                    }
                    app.quit_armed = Some(Instant::now() + crate::QUIT_WINDOW);
                    app.status(StatusKind::QuitHint, crate::QUIT_HINT);
                    dirty = true;
                }
                Some(Ok(Input::Key(key)))
                    if editable && keys.held.is_empty() && edits_draft(app, key) =>
                {
                    // Plain editing: it never reaches the vendor or ends the session.
                    let _ = key_action(app, &Stopped, key).await;
                    if matches!(app.composer.files, files::Files::Wanted) {
                        app.composer.files = files::Files::build(app.composer.root.clone());
                    }
                    dirty = true;
                }
                Some(Ok(Input::Paste(text)))
                    if editable && keys.held.is_empty() && !overlay_open(app) =>
                {
                    paste(app, &text);
                    dirty = true;
                }
                Some(other) => keys.held.push_back(other),
                // The terminal closed: the next session sees it at once.
                None => reading = false,
            },
        }
    }
}

/// Something that takes keys before the draft does is open.
fn overlay_open(app: &App) -> bool {
    app.overlay.help
        || app.overlay.palette
        || !app.overlay.approvals.is_empty()
        || app.pairing_asked()
}

/// `key` only types into the draft or moves in it.
fn edits_draft(app: &App, key: KeyEvent) -> bool {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    plain
        && !overlay_open(app)
        && matches!(
            key.code,
            KeyCode::Char(_)
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Home
                | KeyCode::End
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_failed_suspend_still_counts_as_coming_back() {
        let mut app = crate::test_support::app_for(octet_core::Engine::DEMO);
        app.event(crate::test_support::approval(7, "rm -rf build"));
        crate::clock::advance(Duration::from_secs(5));
        let before = crate::clock::now();
        let failed = to_the_shell(&mut app, || Err(io::Error::other("no tty")));
        assert!(failed.is_err());
        assert!(
            app.last_key.is_some_and(|at| at >= before),
            "a failed suspend did not count as coming back"
        );
        assert!(!app.overlay.approval_armed());
    }
    #[test]
    fn only_plain_editing_keys_apply_while_a_session_stops() {
        let mut app = crate::test_support::app_for(octet_core::Engine::DEMO);
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        for code in [KeyCode::Char('a'), KeyCode::Backspace, KeyCode::Left] {
            assert!(edits_draft(&app, key(code, KeyModifiers::NONE)));
        }
        assert!(edits_draft(
            &app,
            key(KeyCode::Char('A'), KeyModifiers::SHIFT)
        ));
        for (code, modifiers) in [
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Up, KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::Char('u'), KeyModifiers::CONTROL),
            (KeyCode::Char('b'), KeyModifiers::ALT),
        ] {
            assert!(!edits_draft(&app, key(code, modifiers)), "{code:?}");
        }
        // Help takes keys before the draft does.
        app.overlay.help = true;
        assert!(!edits_draft(
            &app,
            key(KeyCode::Char('a'), KeyModifiers::NONE)
        ));
    }
    #[tokio::test(start_paused = true)]
    async fn a_typed_key_paints_at_once_and_vendor_text_waits_for_the_frame() {
        let key = |kind| {
            Input::Key(KeyEvent::new_with_kind(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
                kind,
            ))
        };
        let painted = Instant::now();
        tokio::time::advance(Duration::from_millis(5)).await;
        // Vendor text only marks the screen dirty: its frame waits for the cap.
        assert!(!frame_due(painted), "a frame 5 ms after the last is early");
        // A key press and a paste paint at once.
        for typed in [key(KeyEventKind::Press), Input::Paste("pasted".into())] {
            assert!(frame_due(after_input(painted, &typed, false)), "{typed:?}");
        }
        // A key release, a resize, and a key with more input waiting behind it do not.
        for (other, waiting) in [
            (key(KeyEventKind::Release), false),
            (Input::Resize(80, 24), false),
            (key(KeyEventKind::Press), true),
            (Input::Paste("pasted".into()), true),
        ] {
            assert!(
                !frame_due(after_input(painted, &other, waiting)),
                "{other:?}, waiting {waiting}"
            );
        }
        tokio::time::advance(FRAME_TIME).await;
        assert!(frame_due(painted), "the frame comes when the cap allows");
    }
    #[tokio::test]
    async fn maybe_waits_forever_on_none() {
        let none: Option<&mut std::future::Ready<u8>> = None;
        let waited = tokio::time::timeout(Duration::from_millis(50), maybe(none)).await;
        assert!(waited.is_err(), "nothing to wait for must never finish");
        let mut ready = std::future::ready(7);
        assert_eq!(maybe(Some(&mut ready)).await, 7);
    }
}
