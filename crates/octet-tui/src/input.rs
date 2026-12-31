//! Keys, paste and the prompt box's popups: what each key does in each state.
use crate::{
    Action, Exit, QUIT_HINT, QUIT_WINDOW,
    app::{App, CANCELLING, QUEUE_LIMIT, StatusKind},
    clipboard,
    commands::{command, try_command},
    composer, files,
    registry::COMMANDS,
    text, view, write_terminal,
};
use crate::{
    commands::switch_mode,
    vendor::{By, Prompt, Vendor},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use octet_core::Command;
use std::fmt::Write as _;
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

/// How long Tab waits for a folder listing.
pub(crate) const TAB_WAIT: Duration = Duration::from_millis(500);
/// Runs blocking `work` on its own thread, waiting at most `limit`. A plain
/// thread, not `spawn_blocking`, so work stuck on a dead mount cannot hold up
/// the runtime's shutdown.
pub(crate) async fn off_loop<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, result) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    tokio::time::timeout(limit, result).await.ok()?.ok()
}
/// Marks a Tab listing finished when dropped, however the listing ends.
struct Listing(Arc<AtomicBool>);
impl Drop for Listing {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
/// A key chosen from the palette.
pub(crate) fn palette_key(app: &mut App, key: &str) -> Action {
    match key {
        "Ctrl+G" => {
            app.composer.completion = None;
            return Action::ExternalEditor;
        }
        "Ctrl+O" => app.toggle_tool_details(),
        "@" => {
            let after_word = app.composer.editor.text()[..app.composer.editor.cursor()]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
            let mention = if after_word { " @" } else { "@" };
            if app.insert_or_warn(mention)
                && let Some((start, _)) =
                    composer::mention_at(app.composer.editor.text(), app.composer.editor.cursor())
            {
                open_mentions(app, start);
            }
        }
        _ if app.composer.editor.text().is_empty() => app.composer.editor.set("!".into()),
        _ => app.hint("Clear the prompt to start a ! command"),
    }
    Action::Continue
}
/// Opens the `@` popup for the mention starting at `start`, asking for the
/// index on first use.
pub(crate) fn open_mentions(app: &mut App, start: usize) {
    if matches!(app.composer.files, files::Files::Unbuilt) {
        app.composer.files = files::Files::Wanted;
    }
    app.composer.completion = Some(composer::Completion {
        kind: composer::Kind::File,
        items: Vec::new(),
        selected: 0,
        moved: false,
        start,
    });
    refresh_completion(app);
}
/// Re-ranks the `@` popup for the current draft, closing it when the cursor
/// has left the mention.
pub(crate) fn refresh_completion(app: &mut App) {
    let Some(completion) = app.composer.completion.as_mut() else {
        return;
    };
    if completion.kind != composer::Kind::File {
        return;
    }
    match composer::mention_at(app.composer.editor.text(), app.composer.editor.cursor()) {
        Some((start, query)) if start == completion.start => {
            completion.items = match &mut app.composer.files {
                files::Files::Ready(index) => {
                    index.rank(query).into_iter().map(str::to_owned).collect()
                }
                _ => Vec::new(),
            };
            completion.selected = completion
                .selected
                .min(completion.items.len().saturating_sub(1));
        }
        _ => app.composer.completion = None,
    }
}
/// Opens, refilters or closes the picker `kind` as the draft is, or stops
/// being, `command <word>`. `items` gives its lines for the word, and the
/// one to highlight when the list is new.
fn refresh_picker(
    app: &mut App,
    kind: composer::Kind,
    command: &str,
    items: impl FnOnce(&App, &str) -> (Vec<String>, usize),
) {
    let Some((start, query)) = composer::argument_query(
        app.composer.editor.text(),
        app.composer.editor.cursor(),
        command,
    ) else {
        // Tab's popup of one provider's names (`/model PROVIDER <word>`)
        // stays, narrowed as the word grows; any other draft closes it.
        let narrowed = kind == composer::Kind::Model && narrow_provider_popup(app);
        if !narrowed
            && app
                .composer
                .completion
                .as_ref()
                .is_some_and(|c| c.kind == kind)
        {
            app.composer.completion = None;
        }
        return;
    };
    let (items, mut selected) = items(app, query);
    let mut moved = false;
    // The same list: keep the highlight where the arrows left it.
    if let Some(open) = app
        .composer
        .completion
        .as_ref()
        .filter(|c| c.kind == kind && c.start == start && c.items == items)
    {
        selected = open.selected;
        moved = open.moved;
    }
    app.composer.completion = Some(composer::Completion {
        kind,
        items,
        selected,
        moved,
        start,
    });
}
/// Refills the open popup with the names that start with the word of
/// `/model PROVIDER <word>`, from that provider's whole list, so it narrows
/// as the word grows and widens again on Backspace; whether one is left.
fn narrow_provider_popup(app: &mut App) -> bool {
    let (text, cursor) = (app.composer.editor.text(), app.composer.editor.cursor());
    let open = app
        .composer
        .completion
        .as_ref()
        .filter(|popup| popup.kind == composer::Kind::Model)
        .map(|popup| popup.start);
    // Only Tab's own popup on this form is kept; checked before the lists
    // are built, since this runs after every key.
    if open.is_none()
        || composer::provider_argument_query(text, cursor, "/model").map(|q| q.0) != open
    {
        return false;
    }
    let (names, clashing) = tab_names(app);
    let Some((_, items)) = composer::provider_model_items(
        app.composer.editor.text(),
        app.composer.editor.cursor(),
        &names,
        &clashing,
    ) else {
        return false;
    };
    let Some(popup) = app.composer.completion.as_mut() else {
        return false;
    };
    popup.items = items;
    popup.selected = popup.selected.min(popup.items.len().saturating_sub(1));
    !popup.items.is_empty()
}
/// The model picker, as the draft is or stops being `/model <word>`.
pub(crate) fn refresh_model_picker(app: &mut App) {
    refresh_picker(app, composer::Kind::Model, "/model", |app, query| {
        let current = app.current_model();
        composer::picker_items(
            &app.model_entries(),
            current.as_ref().map(|(engine, s)| (*engine, s.as_str())),
            query,
        )
    });
}
/// The skills picker, as the draft is or stops being `/skills <word>`.
pub(crate) fn refresh_skill_picker(app: &mut App) {
    refresh_picker(app, composer::Kind::Skill, "/skills", |app, query| {
        (composer::skill_items(&app.skill_entries(), query), 0)
    });
}
/// The skill a picker line (`name · provider …`) names, and its provider.
fn picked_skill(app: &App, item: &str) -> Option<(octet_core::Engine, octet_core::SkillInfo)> {
    let mut parts = item.split(" · ");
    let name = parts.next()?;
    let provider = octet_core::Engine::parse(parts.next()?)?;
    app.skill_entries()
        .into_iter()
        .find(|(engine, skill)| *engine == provider && skill.name == name)
}
/// Enter or Tab on a skills picker line: the draft becomes `/name `, for its arguments.
/// Nothing runs until the draft is sent. A skill named like an Octet command could never run, so
/// the draft stays and a hint says why.
fn choose_skill(app: &mut App, item: Option<String>) {
    if let Some((engine, skill)) = item.and_then(|item| picked_skill(app, &item)) {
        if crate::registry::Spec::find(&format!("/{}", skill.name)).is_some() {
            app.hint(format!(
                "/{} is an Octet command; the {engine} skill of that name cannot run from Octet",
                skill.name
            ));
        } else {
            app.composer.editor.set(format!("/{} ", skill.name));
            app.composer.chosen_skill = Some((engine, skill));
        }
    }
    app.composer.completion = None;
}
/// The picked skill is forgotten once the draft no longer starts with its `/name`.
fn forget_stale_skill(app: &mut App) {
    let draft = app.composer.editor.text();
    let still = app
        .composer
        .chosen_skill
        .as_ref()
        .is_some_and(|(_, skill)| {
            draft
                .strip_prefix('/')
                .and_then(|rest| rest.split(char::is_whitespace).next())
                == Some(skill.name.as_str())
        });
    if !still {
        app.composer.chosen_skill = None;
    }
}
/// Runs `skill` with `args` as a turn, or queues it behind the running one,
/// as a typed prompt goes. False, with a notice, when it could not go.
pub(crate) fn run_skill(
    app: &mut App,
    vendor: &dyn Vendor,
    skill: &octet_core::SkillInfo,
    args: &str,
) -> bool {
    if !can_take_a_turn(app) {
        return false;
    }
    let prompt = Prompt::skill(skill, args);
    let display = prompt.display().to_owned();
    if !send_or_queue(app, vendor, prompt) {
        return false;
    }
    app.remember(display);
    true
}
/// Whether a new turn can go now or wait in the queue; a notice when not
/// (not connected, or the queue is full).
fn can_take_a_turn(app: &mut App) -> bool {
    if !app.is_idle() && !app.conn.is_running() {
        app.hint(crate::registry::NOT_CONNECTED);
        return false;
    }
    if app.conn.is_running() && app.composer.queue.len() >= QUEUE_LIMIT {
        app.status_line =
            format!("The queue is full ({QUEUE_LIMIT} prompts); wait for the turn or press Esc");
        return false;
    }
    true
}
/// Starts `prompt`'s turn, or queues it while one runs. False, with the
/// error, when the session refused it.
fn send_or_queue(app: &mut App, vendor: &dyn Vendor, prompt: Prompt) -> bool {
    if app.conn.is_running() {
        // The running turn keeps going; this one goes when it ends.
        app.composer.queue.push_back(prompt);
        app.hint(format!("Queued ({} waiting)", app.composer.queue.len()));
    } else if let Err(error) = app.begin_turn(vendor, prompt.into_command(), By::User, "sending") {
        app.error(error.to_string());
        return false;
    }
    true
}
/// The model picker is open on a draft that already names a model whole:
/// `default`, a name or full ID some provider lists, or what follows the
/// `sub/` of one (`gpt-5.5` for `openai/gpt-5.5`). Such a name is resolved
/// as typed, so a provider's leading word (Codex's `gpt-`) comes before
/// that `sub/` match, as `/model NAME` decides; the highlighted row would
/// skip that. Once the user has arrowed to a row, that row is the pick.
fn typed_a_model(app: &App) -> bool {
    if app
        .composer
        .completion
        .as_ref()
        .is_none_or(|c| c.kind != composer::Kind::Model || c.moved)
    {
        return false;
    }
    let Some((_, query)) = composer::argument_query(
        app.composer.editor.text(),
        app.composer.editor.cursor(),
        "/model",
    ) else {
        return false;
    };
    let after_sub = |id: &str| id.rsplit_once('/').is_some_and(|(_, name)| name == query);
    query == "default"
        || app.model_entries().iter().any(|(_, m)| {
            m.selection == query
                || m.id.as_deref() == Some(query)
                || after_sub(m.id.as_deref().unwrap_or(&m.selection))
        })
}
/// The command a picked model line sends: the explicit form, so the line's
/// provider is the one used.
fn picked(item: &str) -> Option<String> {
    let (selection, provider) = crate::clash::row_route(item);
    Some(format!("/model {} {selection}", provider?))
}
/// Puts the selected suggestion into the draft and closes the popup.
pub(crate) fn accept_completion(app: &mut App) {
    let Some(completion) = app.composer.completion.take() else {
        return;
    };
    let Some(item) = completion.items.get(completion.selected) else {
        return;
    };
    let text = match completion.kind {
        composer::Kind::File => composer::mention(item),
        composer::Kind::Path => item.clone(),
        composer::Kind::Command => format!("{item} "),
        composer::Kind::Model => model_text(app, item),
        composer::Kind::Skill => {
            let item = Some(item.clone());
            choose_skill(app, item);
            return;
        }
    };
    app.replace_or_warn(completion.start, &text);
}
/// What Tab puts in the draft for a model line (`name · provider …` or the
/// clash form `name (provider)`): the name, or `provider name` when the name
/// alone would go to another provider, unless the draft already names the
/// provider (`/model PROVIDER <word>`).
fn model_text(app: &App, item: &str) -> String {
    let (name, line_provider) = crate::clash::row_route(item);
    let named = composer::provider_argument_query(
        app.composer.editor.text(),
        app.composer.editor.cursor(),
        "/model",
    )
    .is_some();
    let line_provider = line_provider.filter(|engine| engine.is_vendor() && !named);
    let resolves_there = |provider| {
        octet_core::model::Selection::resolve(
            name,
            app.conn.engine,
            &app.models.catalogs,
            app.models.auth(),
        )
        .is_ok_and(|resolved| resolved.selection.provider == provider)
    };
    match line_provider {
        Some(provider) if !resolves_there(provider) => format!("{provider} {name} "),
        _ => format!("{name} "),
    }
}
/// `/copy` and Ctrl+X: the last reply to the clipboard.
pub(crate) fn copy_reply(app: &mut App) {
    let Some((bytes, cut, size)) = app.last_reply().and_then(|text| {
        clipboard::osc52(text).map(|(bytes, cut)| (bytes, cut, text.len().min(clipboard::LIMIT)))
    }) else {
        app.hint("Nothing to copy yet");
        return;
    };
    write_terminal(&bytes);
    app.hint(if cut {
        format!(
            "Copied the first {} KiB to the clipboard",
            clipboard::LIMIT / 1024
        )
    } else {
        format!("Copied {} to the clipboard", size_label(size))
    });
}
#[expect(
    clippy::cast_precision_loss,
    reason = "a label rounded to one decimal; sizes are far below 2^52"
)]
pub(crate) fn size_label(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}
/// Pasted text goes into the draft, tabs and all, unless a dialog has
/// focus; then it is dropped with a hint.
pub(crate) fn paste(app: &mut App, value: &str) {
    focus_back(app);
    // A paste is typing: at an approval or the pairing question it restarts the quiet period and
    // marks the dialog typed-into, as a stray key does.
    app.last_key = Some(crate::clock::now());
    if !app.overlay.approvals.is_empty() {
        app.overlay.approval_guard.press(crate::app::Press::Stray);
    } else if let Some(wait) = app.pairing.as_mut().filter(|wait| wait.question.is_some()) {
        wait.guard.press(crate::app::Press::Stray);
    }
    let dialog = !app.overlay.approvals.is_empty()
        || app.overlay.help
        || app.overlay.palette
        || app.pairing_asked();
    if dialog {
        app.hint("Close the dialog to paste into the prompt");
    } else if !app.composer.editor.insert(&text::strip(value)) {
        app.hint(format!(
            "Paste exceeds the {} KiB prompt limit; draft preserved",
            octet_core::PROMPT_LIMIT / 1024
        ));
    }
    // The file popup follows the pasted text; path and command popups close.
    if app
        .composer
        .completion
        .as_ref()
        .is_some_and(|completion| completion.kind != composer::Kind::File)
    {
        app.composer.completion = None;
    }
    refresh_completion(app);
}
/// A key or a paste while the terminal says the window is out of focus: the window has focus
/// after all (the report of its return was lost, or never sent), so it counts as regained.
fn focus_back(app: &mut App) {
    if !app.focused {
        focus(app, true);
    }
}
/// The terminal window lost (`gained` false) or regained focus.
/// Out of focus, a dialog counts as hidden; back in focus, its next draw is a fresh first view.
pub(crate) fn focus(app: &mut App, gained: bool) {
    app.focused = gained;
    let pairing = app.pairing.as_mut().map(|wait| &mut wait.guard);
    for guard in std::iter::once(&mut app.overlay.approval_guard).chain(pairing) {
        if gained {
            guard.focus_gained();
        } else {
            guard.hidden();
        }
    }
}
/// One key. Dialogs take keys first (help, an approval, the pairing question,
/// the palette, a popup); otherwise the key edits or sends the draft.
pub(crate) async fn key_action(app: &mut App, vendor: &dyn Vendor, key: KeyEvent) -> Action {
    focus_back(app);
    app.last_key = Some(crate::clock::now());
    // Any key ends a pending quit; only a second Ctrl+C in time completes it.
    let quit_armed = app.quit_armed.take();
    if quit_armed.is_some() {
        app.clear_status(StatusKind::QuitHint);
    }
    if ctrl(key, 'z') {
        return Action::Suspend;
    }
    if app.overlay.help {
        help_key(app, key);
        return Action::Continue;
    }
    // Approval keys never leak into the composer. A queued modal takes priority.
    if let Some(asked) = app.overlay.approvals.front() {
        let id = asked.id;
        approval_key(app, vendor, key, id).await;
        return Action::Continue;
    }
    // So do the pairing question's.
    if app.pairing_asked() {
        crate::remote::key(app, key);
        return Action::Continue;
    }
    if app.overlay.palette {
        return palette_press(app, vendor, key).await;
    }
    if let Some(action) = completion_key(app, key) {
        return action;
    }
    composer_key(app, vendor, key, quit_armed).await
}
/// Ctrl plus `c`.
fn ctrl(key: KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(c)
}
fn help_key(app: &mut App, key: KeyEvent) {
    let ctrl_c = ctrl(key, 'c');
    let help = &mut app.overlay;
    match key.code {
        KeyCode::PageDown | KeyCode::Down => help.help_scroll = help.help_scroll.saturating_add(8),
        KeyCode::PageUp | KeyCode::Up => help.help_scroll = help.help_scroll.saturating_sub(8),
        KeyCode::Esc | KeyCode::F(1) => help.help = false,
        _ if ctrl_c => help.help = false,
        _ => {}
    }
    if !help.help {
        help.help_scroll = 0;
    }
}
/// Answers approval `id` (any open one, not only the front); `Err` when none is open with that id.
pub(crate) fn answer_approval(
    app: &mut App,
    vendor: &dyn Vendor,
    id: u64,
    allow: bool,
) -> Result<(), String> {
    let Some(at) = app
        .overlay
        .approvals
        .iter()
        .position(|asked| asked.id == id)
    else {
        return Err(format!("No approval {id} is waiting"));
    };
    vendor
        .send(Command::Answer { id, allow })
        .map_err(|error| error.to_string())?;
    app.overlay.approvals.remove(at);
    if at == 0 {
        app.front_approval_changed();
    }
    Ok(())
}
async fn approval_key(app: &mut App, vendor: &dyn Vendor, key: KeyEvent, id: u64) {
    use crate::app::{Guarded, Press};
    let ctrl_c = ctrl(key, 'c');
    // An answer key carries no Control or Alt: Ctrl+A or Alt+A is typing, not an answer.
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    let press = match key.code {
        _ if ctrl_c => Press::Neutral,
        _ if !plain => Press::Stray,
        KeyCode::Char('a' | 'A') if app.overlay.approval_read => Press::Allow,
        // What Allow runs must have been on screen, to its last line: until then `A` only
        // restarts the quiet period, and while the keyboard is not quiet it is typing, as an
        // answer key refused as too soon is.
        KeyCode::Char('a' | 'A') => {
            app.approval_hint(
                "Read the whole request first: PgDn to its end (a larger window shows more), then A",
            );
            if app.overlay.approval_guard.armed() {
                Press::Neutral
            } else {
                Press::Stray
            }
        }
        KeyCode::Char('d' | 'D') | KeyCode::Esc => Press::Deny,
        KeyCode::PageDown | KeyCode::PageUp => Press::Neutral,
        _ => Press::Stray,
    };
    let page = app
        .overlay
        .approval_page
        .clamp(1, crate::app::APPROVAL_PAGE);
    match app.overlay.approval_guard.press(press) {
        Guarded::Allow | Guarded::Deny => {
            if let Err(error) = answer_approval(app, vendor, id, press == Press::Allow) {
                app.error(error);
            }
        }
        // Typed as the dialog opened, or while typing: never an answer.
        Guarded::TooSoon => {
            app.approval_hint(
                "Keys count once you stop typing: pause, then press A or D to answer",
            );
        }
        Guarded::AgainToAllow => {
            app.approval_hint("Keys were typed into this approval: press A again to allow");
        }
        Guarded::Nothing if key.code == KeyCode::PageDown => {
            app.overlay.approval_scroll = app.overlay.approval_scroll.saturating_add(page);
        }
        Guarded::Nothing if key.code == KeyCode::PageUp => {
            app.overlay.approval_scroll = app.overlay.approval_scroll.saturating_sub(page);
        }
        Guarded::Nothing if ctrl_c => cancel_turn(app, vendor).await,
        Guarded::Nothing => {}
    }
}
async fn palette_press(app: &mut App, vendor: &dyn Vendor, key: KeyEvent) -> Action {
    let ctrl_c = ctrl(key, 'c');
    let matches = view::palette_matches(&app.overlay.palette_query);
    match key.code {
        _ if ctrl_c => app.overlay.palette = false,
        KeyCode::Esc => app.overlay.palette = false,
        KeyCode::Up => app.overlay.selection = app.overlay.selection.saturating_sub(1),
        KeyCode::Down => {
            app.overlay.selection =
                (app.overlay.selection + 1).min(matches.len().saturating_sub(1));
        }
        KeyCode::Backspace => {
            app.overlay.palette_query.pop();
            app.overlay.selection = 0;
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.overlay.palette_query.push(c);
            app.overlay.selection = 0;
        }
        KeyCode::Enter => {
            let Some(&index) = matches.get(app.overlay.selection) else {
                return Action::Continue;
            };
            app.overlay.palette = false;
            if let Some(spec) = COMMANDS.get(index) {
                return command(app, vendor, spec.name).await;
            }
            return palette_key(app, view::PALETTE_KEYS[index - COMMANDS.len()].0);
        }
        _ => {}
    }
    Action::Continue
}
/// Keys an open popup takes; `None` lets the key reach the draft.
fn completion_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    if key.code == KeyCode::Enter && typed_a_model(app) {
        // An exact name, or `default`, means what typing it always meant:
        // the draft goes as typed, resolved like any `/model NAME`.
        app.composer.completion = None;
        return None;
    }
    let completion = app.composer.completion.as_mut()?;
    if key.code == KeyCode::Enter && completion.kind == composer::Kind::Skill {
        let item = completion.items.get(completion.selected).cloned();
        if item.is_none() {
            // Nothing to pick: say so, rather than take the key silently.
            let filter = composer::argument_query(
                app.composer.editor.text(),
                app.composer.editor.cursor(),
                "/skills",
            )
            .map_or_else(String::new, |(_, query)| query.to_owned());
            app.hint(format!("No skill matches {filter}; Esc clears the line"));
            return Some(Action::Continue);
        }
        choose_skill(app, item);
        return Some(Action::Continue);
    }
    if key.code == KeyCode::Esc && completion.kind == composer::Kind::Skill {
        // The `/skills …` line only drives the picker, so it goes with it:
        // what is typed next is a prompt again, not a filter.
        app.composer.completion = None;
        app.composer.editor.take();
        return Some(Action::Continue);
    }
    if key.code == KeyCode::Enter && completion.kind == composer::Kind::Model {
        // Enter on a model switches to it: the draft becomes its explicit
        // `/model` line and the key goes on to send it.
        let pick = completion
            .items
            .get(completion.selected)
            .and_then(|item| picked(item));
        if let Err(refusal) = crate::commands::can_reconnect(app) {
            app.hint(refusal);
            return Some(Action::Continue);
        }
        app.composer.completion = None;
        let line = pick?;
        app.composer.editor.set(line);
        return None;
    }
    match key.code {
        KeyCode::Up => {
            completion.selected = completion.selected.saturating_sub(1);
            completion.moved = true;
        }
        KeyCode::Down => {
            completion.selected =
                (completion.selected + 1).min(completion.items.len().saturating_sub(1));
            completion.moved = true;
        }
        KeyCode::Tab | KeyCode::Enter => accept_completion(app),
        KeyCode::Esc => app.composer.completion = None,
        // Path and command popups close on any other key; the file popup
        // and the model picker follow the edit below.
        _ => {
            if !matches!(
                completion.kind,
                composer::Kind::File | composer::Kind::Model | composer::Kind::Skill
            ) {
                app.composer.completion = None;
            }
            return None;
        }
    }
    Some(Action::Continue)
}
/// The draft: editing, history, sending, and the keys that act on the session.
/// Ctrl+C or Esc: what the press stops.
enum Stop {
    /// Ctrl+C, with when a second press would quit.
    CtrlC(Option<Instant>),
    Esc,
}
/// Like Claude Code: Ctrl+C and Esc stop what runs (a `!` command, then a
/// turn). Otherwise Ctrl+C clears the draft, else asks for a second press
/// within the window to quit; Esc drops attachments, else follows the latest
/// output.
async fn stop_key(app: &mut App, vendor: &dyn Vendor, stop: Stop) -> Action {
    if app.shell_running() {
        return Action::CancelShell;
    }
    if app.is_busy() {
        cancel_turn(app, vendor).await;
        app.status(StatusKind::Cancelling, CANCELLING);
        return Action::Continue;
    }
    match stop {
        Stop::CtrlC(_) if !app.composer.editor.text().is_empty() => {
            app.composer.editor.take();
        }
        Stop::CtrlC(armed) if armed.is_some_and(|deadline| Instant::now() < deadline) => {
            return Action::Exit(Exit::Quit);
        }
        Stop::CtrlC(_) => {
            app.quit_armed = Some(Instant::now() + QUIT_WINDOW);
            app.status(StatusKind::QuitHint, QUIT_HINT);
        }
        Stop::Esc
            if app.composer.editor.text().is_empty()
                && !(app.composer.attachments.is_empty() && app.composer.images.is_empty()) =>
        {
            app.composer.attachments.clear();
            app.composer.images.clear();
            app.hint("Attachments removed");
        }
        Stop::Esc => app.chat.scroll = 0,
    }
    refresh_completion(app);
    Action::Continue
}
/// Whether Enter runs `draft` (trimmed) as a slash command rather than sending it as a prompt.
/// "/usr/lib is broken" is a prompt: no command name contains a slash. A phone's text is judged
/// the same way.
pub(crate) fn is_command_line(draft: &str) -> bool {
    let path_like = draft
        .split_whitespace()
        .next()
        .and_then(|first| first.strip_prefix('/'))
        .is_some_and(|name| name.contains('/'));
    draft.starts_with('/') && draft != octet_core::APPROVAL_DEMO && !path_like
}
/// Enter: runs a `!` line, a `/command`, or sends the draft as a prompt.
async fn submit_draft(app: &mut App, vendor: &dyn Vendor) -> Action {
    let draft = app.composer.editor.text().trim().to_owned();
    if draft.is_empty() {
        return Action::Continue;
    }
    if let Some(rest) = draft.strip_prefix('!') {
        let (attach, command) = match rest.strip_prefix('!') {
            Some(command) => (false, command.trim()),
            None => (true, rest.trim()),
        };
        if command.is_empty() {
            app.hint("Type a command after !");
            return Action::Continue;
        }
        if app.shell_running() {
            app.hint("A command is already running");
            return Action::Continue;
        }
        let command = command.to_owned();
        app.composer.editor.take();
        app.remember(draft);
        return Action::RunShell { command, attach };
    }
    if draft == "/model" {
        // `/model` alone opens the picker.
        app.composer.editor.set("/model ".into());
        refresh_model_picker(app);
        return Action::Continue;
    }
    if draft == "/skills" {
        // So does `/skills`.
        app.composer.editor.set("/skills ".into());
        refresh_skill_picker(app);
        return Action::Continue;
    }
    if is_command_line(&draft) {
        return match try_command(app, vendor, &draft).await {
            Some(action) => {
                app.composer.editor.take();
                action
            }
            None => Action::Continue,
        };
    }
    if submit(app, vendor, draft) {
        app.composer.editor.take();
    }
    refresh_completion(app);
    Action::Continue
}
/// The model names Tab completes (the current provider's first), and the
/// selections and IDs another provider also lists.
fn tab_names(app: &App) -> (Vec<(String, octet_core::Engine)>, HashSet<String>) {
    let names = app.models.names(app.conn.engine);
    let entries = app.model_entries();
    let clashing: HashSet<String> = entries
        .iter()
        .zip(crate::clash::labels(&entries))
        .filter(|(_, label)| label.is_some())
        .flat_map(|((_, model), _)| [Some(model.selection.clone()), model.id.clone()])
        .flatten()
        .collect();
    (names, clashing)
}
/// Tab: completes a path or a command, off the loop.
async fn tab_key(app: &mut App) {
    let (names, clashing) = tab_names(app);
    if let Some(tab) = composer::model_tab(
        app.composer.editor.text(),
        app.composer.editor.cursor(),
        &names,
        app.conn.engine,
        &clashing,
    ) {
        apply_tab(app, tab);
        return;
    }
    let home = octet_core::home_dir();
    app.composer.listing.store(true, Ordering::SeqCst);
    let listing = Listing(Arc::clone(&app.composer.listing));
    let (text, cursor, root) = (
        app.composer.editor.text().to_owned(),
        app.composer.editor.cursor(),
        app.composer.root.clone(),
    );
    let tab = off_loop(TAB_WAIT, move || {
        // Released when the listing ends, even one Tab gave up on.
        let _listing = listing;
        composer::tab(&text, cursor, &root, home.as_deref())
    })
    .await;
    let tab = tab.unwrap_or_else(|| {
        app.hint("That folder is slow to read; Tab gave up");
        composer::Tab::Nothing
    });
    apply_tab(app, tab);
}
/// Puts what Tab found into the draft or the popup.
fn apply_tab(app: &mut App, tab: composer::Tab) {
    match tab {
        composer::Tab::Replace { start, text, popup } => {
            if app.replace_or_warn(start, &text) {
                app.composer.completion = popup;
            }
        }
        composer::Tab::Popup(completion) => app.composer.completion = Some(completion),
        composer::Tab::Mention(start) => open_mentions(app, start),
        composer::Tab::Nothing => {}
    }
}
async fn composer_key(
    app: &mut App,
    vendor: &dyn Vendor,
    key: KeyEvent,
    quit_armed: Option<Instant>,
) -> Action {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    // Alt+Enter, Shift+Enter or Ctrl+J: phone keyboards rarely send the first two.
    let newline = (key.code == KeyCode::Enter
        && (alt || key.modifiers.contains(KeyModifiers::SHIFT)))
        || (ctrl && key.code == KeyCode::Char('j'));
    match key.code {
        KeyCode::F(1) => app.overlay.help = true,
        KeyCode::F(2) => {
            app.sidebar = !app.sidebar;
            if app.last_width < crate::view::SIDEBAR_FROM {
                app.hint(format!(
                    "The Task sidebar shows from {} columns",
                    crate::view::SIDEBAR_FROM
                ));
            }
        }
        KeyCode::BackTab => return cycle_mode(app, vendor),
        KeyCode::Char('p') if ctrl => {
            app.overlay.palette = true;
            app.overlay.palette_query.clear();
            app.overlay.selection = 0;
        }
        KeyCode::Char('x') if ctrl => copy_reply(app),
        KeyCode::Char('o') if ctrl => app.toggle_tool_details(),
        KeyCode::Char('g') if ctrl => {
            // The edited draft must not meet a popup about the old one.
            app.composer.completion = None;
            return Action::ExternalEditor;
        }
        KeyCode::Char('u') if ctrl => {
            app.composer.editor.take();
        }
        KeyCode::Char('c') if ctrl => return stop_key(app, vendor, Stop::CtrlC(quit_armed)).await,
        KeyCode::Esc => return stop_key(app, vendor, Stop::Esc).await,
        KeyCode::PageUp => app.scroll_by(10),
        KeyCode::PageDown => app.scroll_by(-10),
        KeyCode::End if ctrl => app.follow_latest(),
        _ if newline => {
            app.insert_or_warn("\n");
        }
        KeyCode::Enter => return submit_draft(app, vendor).await,
        KeyCode::Up if app.composer.editor.text().contains('\n') => {
            app.composer.editor.vertical(false);
        }
        KeyCode::Down if app.composer.editor.text().contains('\n') => {
            app.composer.editor.vertical(true);
        }
        KeyCode::Up => app.recall(true),
        KeyCode::Down => app.recall(false),
        KeyCode::Left => app.composer.editor.left(),
        KeyCode::Right => app.composer.editor.right(),
        KeyCode::Home => app.composer.editor.home(),
        KeyCode::End => app.composer.editor.end(),
        KeyCode::Backspace => app.composer.editor.backspace(),
        KeyCode::Delete => app.composer.editor.delete(),
        KeyCode::Tab if app.composer.listing.load(Ordering::SeqCst) => {
            app.hint("Still reading the last folder; try Tab again in a moment");
        }
        KeyCode::Tab => tab_key(app).await,
        KeyCode::Char(c) if !ctrl && !alt => {
            app.insert_or_warn(&c.to_string());
        }
        _ => {}
    }
    if key.code == KeyCode::Char('@')
        && app.composer.completion.is_none()
        && let Some((start, "")) =
            composer::mention_at(app.composer.editor.text(), app.composer.editor.cursor())
    {
        open_mentions(app, start);
    }
    refresh_completion(app);
    refresh_model_picker(app);
    refresh_skill_picker(app);
    forget_stale_skill(app);
    Action::Continue
}
/// Interrupts the turn; a goal working on it is paused first, and prompts
/// queued behind it are dropped: stopping the agent stops what was lined up.
pub(crate) async fn cancel_turn(app: &mut App, vendor: &dyn Vendor) {
    // Interrupt first: saving the paused goal must not delay the cancel.
    app.conn.cancel();
    vendor.interrupt();
    let dropped = std::mem::take(&mut app.composer.queue).len();
    if dropped > 0 {
        app.note(format!("Dropped {}", crate::app::queued_prompts(dropped)));
    }
    if let Err(error) = app.goals.pause_running_turn().await {
        app.goal_save_failed(error, false);
    }
}
pub(crate) fn cycle_mode(app: &mut App, vendor: &dyn Vendor) -> Action {
    if app.conn.mode == octet_core::Mode::FullAccess {
        app.hint("Use /mode to leave full access");
    } else if app.conn.mode_pending.is_some() {
        app.hint("Mode change pending; wait for the vendor to confirm");
    } else {
        let next = app.conn.mode.cycle();
        if vendor.mode_needs_reconnect(next) {
            return crate::commands::mode_command(app, vendor, next.label());
        }
        switch_mode(app, vendor, next);
    }
    Action::Continue
}
/// The prompt for `draft`, with the waiting `!` output and images, or why it
/// cannot be sent.
pub(crate) fn compose(app: &App, draft: &str) -> Result<Prompt, String> {
    if app.composer.attachments.is_empty() && app.composer.images.is_empty() {
        return Ok(Prompt::plain(draft.to_owned()));
    }
    let (wire, mut display) =
        composer::with_attachments(draft, &app.composer.attachments, octet_core::PROMPT_LIMIT);
    for image in &app.composer.images {
        let _ = write!(display, "\n[+ image {}]", image.name);
    }
    if wire.len().max(display.len()) > octet_core::PROMPT_LIMIT {
        return Err(format!(
            "The prompt and its attachments are over {} KiB. \
             Shorten the prompt, or press Esc on an empty prompt to drop them",
            octet_core::PROMPT_LIMIT / 1024
        ));
    }
    Ok(Prompt::Text {
        wire,
        display,
        images: app.composer.images.clone(),
    })
}
/// Sends or queues a remote `text` as a plain prompt, leaving the desk's own attachments, images
/// and history alone; whether it was taken.
pub(crate) fn send_remote_prompt(app: &mut App, vendor: &dyn Vendor, text: String) -> bool {
    can_take_a_turn(app) && send_or_queue(app, vendor, Prompt::plain(text))
}
/// Sends `draft` as a prompt, or queues it behind the running turn. Its
/// attachments go with it, and it joins the history. False, with a notice,
/// when it could not go.
pub(crate) fn submit(app: &mut App, vendor: &dyn Vendor, draft: String) -> bool {
    if !can_take_a_turn(app) {
        return false;
    }
    let prompt = match compose(app, &draft) {
        Ok(prompt) => prompt,
        Err(reason) => {
            app.hint(reason);
            return false;
        }
    };
    if !send_or_queue(app, vendor, prompt) {
        return false;
    }
    app.composer.attachments.clear();
    let images = std::mem::take(&mut app.composer.images);
    app.remember_with(draft, images);
    true
}
