//! What each slash command does. The table of commands is in `registry`;
//! `try_command` checks a row's requirement once, then dispatches on `Cmd`.
use crate::{
    Action, Exit,
    app::App,
    input::{copy_reply, submit},
    jobs::Job,
    registry::{Cmd, NOT_CONNECTED, Requires, Spec, TURN_OPEN},
    vendor::{By, Vendor},
};
use octet_core::{Command, Mode};
pub(crate) async fn send_goal_prompt(app: &mut App, vendor: &dyn Vendor, prompt: String) {
    let command = Command::PromptWithDisplay {
        wire: prompt,
        display: app.goals.prompt_display(),
        images: Vec::new(),
    };
    if let Err(error) = app.begin_turn(vendor, command, By::Goal, "working on goal") {
        goal_send_failed(app, error).await;
    }
}
/// Pauses the goal whose prompt could not be sent and says why.
pub(crate) async fn goal_send_failed(app: &mut App, error: octet_core::SendError) {
    app.note(format!("Goal paused: {error}"));
    if let Err(error) = app.goals.send_failed().await {
        app.goal_save_failed(error, false);
    }
}
/// What `run`, a command that may refuse to reconnect, returned; `None`,
/// which keeps the draft, when it refused (`App::refuse`).
fn unless_refused(app: &mut App, run: impl FnOnce(&mut App) -> Action) -> Option<Action> {
    app.refused = false;
    let action = run(app);
    (!std::mem::take(&mut app.refused)).then_some(action)
}
/// Runs a slash command. `None` means the caller keeps the draft: the name is
/// not a command (it may be a prompt that merely starts with a slash), or the
/// command failed on input worth correcting (a `/image` path).
pub(crate) async fn try_command(app: &mut App, vendor: &dyn Vendor, input: &str) -> Option<Action> {
    let (name, argument) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let argument = argument.trim();
    let Some(spec) = Spec::find(name) else {
        return skill_command(app, vendor, name, argument);
    };
    let cmd = spec.id;
    let refusal = match spec.requires {
        Requires::NoTurn | Requires::Idle if app.turn_open() => Some(TURN_OPEN),
        Requires::Idle if !app.is_idle() => Some(NOT_CONNECTED),
        _ => None,
    };
    if let Some(refusal) = refusal {
        // Nothing ran: the line stays in the prompt box to send again.
        app.hint(refusal);
        return None;
    }
    match cmd {
        Cmd::Quit => return Some(Action::Exit(Exit::Quit)),
        Cmd::Help => app.overlay.help = true,
        Cmd::Queue => queue_command(app, argument),
        Cmd::Effort => return unless_refused(app, |app| effort_command(app, vendor, argument)),
        Cmd::Auth => return unless_refused(app, |app| auth_command(app, argument)),
        Cmd::Fork => return unless_refused(app, fork_command),
        Cmd::Compact => compact_command(app, vendor),
        // A failed /image leaves the line in the prompt box to correct.
        Cmd::Image if !image_command(app, argument).await => return None,
        Cmd::Image => {}
        Cmd::Sessions => return start_job(app, sessions_job(app)),
        Cmd::Resume => return Some(resume_command(app, argument)),
        Cmd::Trust => return Some(trust_command(app)),
        Cmd::Steer if argument.is_empty() => app.note("Use /steer <text>"),
        Cmd::Steer => {
            steer(app, vendor, argument.to_owned());
        }
        Cmd::Copy => copy_reply(app),
        Cmd::Model => return unless_refused(app, |app| model_command(app, argument)),
        Cmd::Skills => {
            // The picker, filtered by the argument; the draft stays for it.
            app.composer.editor.set(format!("/skills {argument}"));
            crate::input::refresh_skill_picker(app);
            return None;
        }
        Cmd::Mode => return unless_refused(app, |app| mode_command(app, vendor, argument)),
        Cmd::New => return Some(Action::Exit(Exit::New)),
        Cmd::Reconnect => return Some(Action::Exit(Exit::Reconnect)),
        Cmd::Session => app.note(session_text(app)),
        Cmd::Goal => goal_command(app, vendor, argument).await,
        Cmd::RemoteControl => {
            let hub = crate::pairing::Socket::of(&data_directory(app));
            match argument {
                "" | "status" => return start_job(app, Job::remote(hub)),
                "pair" => {
                    let action = start_job(app, Job::pair(hub));
                    // A new link replaces the one a pairing still waits on.
                    if action.is_some() {
                        app.pairing = None;
                    }
                    return action;
                }
                _ => {
                    app.note("Use /remote-control, /remote-control status or /remote-control pair");
                }
            }
        }
        Cmd::Export => return start_job(app, export_job(app, argument)),
    }
    Some(Action::Continue)
}
/// Where a typed `/NAME` skill is: the current provider's, or only another's.
enum Found {
    Here(octet_core::SkillInfo),
    There(octet_core::Engine, octet_core::SkillInfo),
}
/// The skill `/NAME` names (by name or alias): the one picked in `/skills` when it has that name,
/// else the current provider's first.
fn find_skill(app: &App, name: &str) -> Option<Found> {
    let wanted = name.strip_prefix('/').unwrap_or(name);
    if let Some((engine, skill)) = &app.composer.chosen_skill
        && skill.name == wanted
    {
        return Some(if *engine == app.conn.engine {
            Found::Here(skill.clone())
        } else {
            Found::There(*engine, skill.clone())
        });
    }
    let named = |skill: &octet_core::SkillInfo| {
        skill.name == wanted || skill.aliases.iter().any(|alias| alias == wanted)
    };
    let entries = app.skill_entries();
    if let Some((_, skill)) = entries
        .iter()
        .find(|(engine, skill)| *engine == app.conn.engine && named(skill))
    {
        return Some(Found::Here(skill.clone()));
    }
    entries
        .into_iter()
        .find(|(_, skill)| named(skill))
        .map(|(engine, skill)| Found::There(engine, skill))
}
/// The provider sending `draft` would switch to: it is `/NAME ...` where NAME is no Octet command
/// and only another provider's skill.
pub(crate) fn foreign_skill(app: &App, draft: &str) -> Option<octet_core::Engine> {
    let name = draft.strip_prefix('/')?.split(char::is_whitespace).next()?;
    if name.is_empty() || Spec::find(&format!("/{name}")).is_some() {
        return None;
    }
    match find_skill(app, name)? {
        Found::There(engine, _) => Some(engine),
        Found::Here(_) => None,
    }
}
/// `/NAME` that is no Octet command: the current provider's skill of that
/// name or alias runs; another provider's switches there and runs once ready;
/// anything else the unknown-command note. `None` leaves the draft to correct.
fn skill_command(app: &mut App, vendor: &dyn Vendor, name: &str, argument: &str) -> Option<Action> {
    // Sending uses the pick up; a draft that stays (a refusal) keeps it for the next try.
    let found = find_skill(app, name);
    let picked = app.composer.chosen_skill.take();
    let keep = |app: &mut App| app.composer.chosen_skill.clone_from(&picked);
    match found {
        // A skill that cannot go leaves the draft, as a prompt does.
        Some(Found::Here(skill)) => {
            let ran = crate::input::run_skill(app, vendor, &skill, argument);
            if !ran {
                keep(app);
            }
            ran.then_some(Action::Continue)
        }
        Some(Found::There(engine, skill)) => {
            if let Err(refusal) = can_reconnect(app) {
                app.hint(refusal);
                keep(app);
                return None;
            }
            if let Some(note) = crate::reconnect::switch_refusal(
                app.conn.engine,
                engine,
                app.conn.data_dir.as_deref(),
            ) {
                app.note(note);
                keep(app);
                return None;
            }
            app.pending_skill = Some(crate::app::SkillRun {
                engine,
                skill,
                args: argument.to_owned(),
            });
            Some(Action::Exit(Exit::Model(octet_core::model::Selection {
                provider: engine,
                model: None,
            })))
        }
        None => {
            app.note(format!(
                "Unknown command {name}. Use /help, or edit the draft: \
                 only a path such as /usr/lib can start a prompt with a slash. \
                 /skills lists what each provider offers."
            ));
            None
        }
    }
}
/// `/effort`: show the reasoning effort, or change it. Codex takes it per
/// turn and opencode in the open session; Claude takes it at launch, so a
/// change reconnects there; a provider with no effort setting says so and
/// changes nothing.
fn effort_command(app: &mut App, vendor: &dyn Vendor, argument: &str) -> Action {
    if !app.conn.engine.provider().takes_effort {
        if let Err(error) = app.conn.engine.check_effort(argument) {
            app.note(error);
        }
        return Action::Continue;
    }
    if argument.is_empty() {
        // A session that takes effort live knows what the vendor reported:
        // the level in force and the levels this model takes.
        let provider = app.conn.engine.provider();
        if provider.effort_live && !provider.offline && vendor.send(Command::DescribeEffort).is_ok()
        {
            // The session holds commands only while a prompt waits on a
            // pending switch; the TUI cannot tell which, so the note says
            // both.
            if let Some(target) = app.conn.mode_pending {
                app.note(format!(
                    "The switch to {} is pending: if a prompt waits on it, /effort answers once it completes",
                    target.label()
                ));
            }
            return Action::Continue;
        }
        let current = app.conn.effort.as_deref().unwrap_or("vendor default");
        let levels = match app.conn.engine.provider().efforts {
            [] => "the levels your model offers".to_owned(),
            levels => levels.join(", "),
        };
        app.note(format!(
            "Reasoning effort: {current}. Use /effort <level> ({levels}) or /effort default."
        ));
        return Action::Continue;
    }
    let level = if argument == "default" {
        None
    } else if octet_core::valid_effort(argument) {
        Some(argument.to_owned())
    } else {
        app.note("Effort must be one word, at most 64 bytes");
        return Action::Continue;
    };
    if let Some(Err(error)) = level.as_deref().map(|l| app.conn.engine.check_effort(l)) {
        app.note(error);
        return Action::Continue;
    }
    let provider = app.conn.engine.provider();
    if provider.offline {
        app.note("The offline demo has no reasoning effort");
        Action::Continue
    } else if provider.effort_live {
        match vendor.send(Command::SetEffort(level.clone())) {
            Ok(()) => app.conn.effort = level,
            Err(error) => app.error(error.to_string()),
        }
        Action::Continue
    } else if let Err(refusal) = can_reconnect(app) {
        app.refuse(refusal);
        Action::Continue
    } else {
        Action::Exit(Exit::Effort(level))
    }
}

/// `/auth`: show how Claude is signed in to, or switch between the
/// subscription and the stored key; the switch reconnects to the same session.
fn auth_command(app: &mut App, argument: &str) -> Action {
    if app.conn.engine != octet_core::Engine::CLAUDE {
        app.note("Only Claude has a sign-in choice");
        return Action::Continue;
    }
    if argument.is_empty() {
        return match app.conn.auth {
            octet_core::Auth::Subscription => {
                app.note("Claude sign-in: subscription");
                Action::Continue
            }
            // The store may be a keychain tool: read it off the event loop.
            octet_core::Auth::Key => {
                // Another job running keeps the draft, as for /sessions.
                start_job(
                    app,
                    Job::auth(session_data_directory(app), app.conn.journal.clone()),
                )
                .unwrap_or_else(|| {
                    app.refused = true;
                    Action::Continue
                })
            }
        };
    }
    let Some(wanted) = octet_core::Auth::parse(argument) else {
        app.note("Use /auth, /auth key or /auth subscription");
        return Action::Continue;
    };
    if wanted == app.conn.auth {
        app.note(format!("Already signed in with {}", wanted.label()));
        Action::Continue
    } else if can_reconnect(app).is_err() {
        app.refuse("Wait for the turn to finish, or interrupt it, then /auth");
        Action::Continue
    } else {
        Action::Exit(Exit::Auth(wanted))
    }
}

/// What `/auth` says in key mode: the redacted stored key, or why there is
/// none to show. Never the key itself.
pub(crate) fn stored_key(data_dir: &std::path::Path) -> String {
    use octet_core::auth::{settings, store};
    let unread = |why: &dyn std::fmt::Display| {
        format!("Claude sign-in: key. The key couldn't be read: {why}")
    };
    let none = || "Claude sign-in: key. No key stored: run octet auth set-key".to_owned();
    // Settings that name no store hold no key: nothing is probed for one.
    let kind = match settings::load(data_dir) {
        Ok(settings) => settings.key_store,
        Err(error) => return unread(&error),
    };
    let Some(kind) = kind else {
        return none();
    };
    match store::open(kind, data_dir).read() {
        Ok(Some(key)) => format!("Claude sign-in: key ({})", key.redacted()),
        Ok(None) => none(),
        Err(error) => unread(&error),
    }
}

/// Where Octet keeps its settings and key file: the session's data directory.
fn session_data_directory(app: &App) -> std::path::PathBuf {
    app.conn
        .data_dir
        .clone()
        .unwrap_or_else(|| data_directory(app))
}

/// Whether a command may end this session to reconnect: not while a turn
/// runs or an approval waits, nor while connecting. The refusal otherwise.
pub(crate) fn can_reconnect(app: &App) -> Result<(), &'static str> {
    if app.turn_open() {
        Err(TURN_OPEN)
    } else if app.is_connecting() {
        Err(NOT_CONNECTED)
    } else {
        Ok(())
    }
}

/// `/fork`: reconnect as a new vendor session that continues this one.
fn fork_command(app: &mut App) -> Action {
    if app.conn.engine.offline() {
        app.refuse_with_note("The offline demo has no context to fork");
    } else if !app.conn.engine.provider().forks {
        app.refuse_with_note(format!("{} cannot fork a session", app.conn.engine.title()));
    } else if app.conn.session.is_empty() {
        app.refuse_with_note("No vendor session to fork yet; send a prompt first");
    } else {
        return Action::Exit(Exit::Fork);
    }
    Action::Continue
}

/// `/trust`: records this workspace's `.agents` configuration as trusted, as it is now, and
/// reconnects so a session refused for it can start. Only Antigravity loads that configuration.
fn trust_command(app: &mut App) -> Action {
    if app.conn.engine != octet_core::Engine::ANTIGRAVITY {
        app.note("Only Antigravity loads a workspace's .agents configuration; nothing to trust");
        return Action::Continue;
    }
    // Looked at first: without it the workspace's files need not be read.
    let Some(data_dir) = app.conn.data_dir.clone() else {
        app.note("Octet has no data directory to record the trust in");
        return Action::Continue;
    };
    let found = match octet_core::antigravity_workspace_config(&app.conn.cwd) {
        Ok(Some(found)) => found,
        Ok(None) => {
            app.note("This workspace has no .agents configuration to trust");
            return Action::Continue;
        }
        Err(error) => {
            app.note(error);
            return Action::Continue;
        }
    };
    if let Err(error) = octet_core::antigravity_trust(&data_dir, &app.conn.cwd, &found) {
        app.note(error);
        return Action::Continue;
    }
    app.note(format!(
        "Trusted: {}. Octet asks again if these change",
        found.files.join(", ")
    ));
    Action::Exit(Exit::Reconnect)
}

/// `/compact`: the vendor compacts its context in a turn of its own.
fn compact_command(app: &mut App, vendor: &dyn Vendor) {
    if app.conn.engine.offline() {
        app.note("The offline demo has no context to compact");
    } else if let Err(error) = app.begin_turn(vendor, Command::Compact, By::User, "compacting") {
        app.error(error.to_string());
    }
}

/// `/steer`: adds `text` to the running turn where the provider can; queues
/// it as the next prompt where it cannot, or while the turn is stopping; and
/// sends it as a prompt when idle. Whether it was sent or queued.
pub(crate) fn steer(app: &mut App, vendor: &dyn Vendor, text: String) -> bool {
    steer_with(app, vendor, text, submit)
}

/// [`steer`], with `send` taking the text where it goes as a prompt.
pub(crate) fn steer_with(
    app: &mut App,
    vendor: &dyn Vendor,
    text: String,
    send: fn(&mut App, &dyn Vendor, String) -> bool,
) -> bool {
    let running = app.conn.is_running();
    if running && app.conn.engine.provider().steer && !app.conn.is_cancelling() {
        if let Err(error) = vendor.send(Command::Steer(text)) {
            app.error(error.to_string());
            return false;
        }
        return true;
    }
    if !send(app, vendor, text) {
        return false;
    }
    if running {
        app.note(if app.conn.is_cancelling() {
            "The turn is stopping; queued the steer as the next prompt".to_owned()
        } else {
            format!(
                "{} cannot steer a running turn; queued as a follow-up",
                app.conn.engine.title()
            )
        });
    }
    true
}

/// Switches the permission mode live; the vendor confirms it later. Whether
/// a turn runs now is recorded with it (see `mode_sent_mid_turn`).
pub(crate) fn switch_mode(app: &mut App, vendor: &dyn Vendor, target: Mode) {
    match vendor.send(Command::SetMode(target)) {
        Ok(()) => {
            app.mode_chosen = target;
            app.conn.mode_pending = Some(target);
            app.conn.mode_sent_mid_turn = Some(app.conn.is_running());
        }
        Err(error) => app.error(error.to_string()),
    }
}

/// `/image PATH`: attach an image to the next prompt; whether it did.
async fn image_command(app: &mut App, argument: &str) -> bool {
    if argument.is_empty() {
        app.note(format!(
            "Usage: /image PATH (PNG, JPEG, GIF or WebP, up to {} MiB)",
            octet_core::IMAGE_LIMIT / (1024 * 1024)
        ));
        return false;
    }
    if app.composer.images.len() >= octet_core::IMAGES_PER_PROMPT {
        app.note(format!(
            "A prompt takes at most {} images; press Esc on an empty prompt to drop them",
            octet_core::IMAGES_PER_PROMPT
        ));
        return false;
    }
    let path = resolve_path(&app.composer.root, argument);
    let provider = app.conn.engine.provider();
    // Opening resolves and stats the file: off the loop, so a dead mount
    // cannot freeze the screen.
    let Some(opened) = crate::input::off_loop(crate::input::TAB_WAIT, move || {
        octet_core::ImageAttachment::open(&path)
    })
    .await
    else {
        app.note("The image could not be read in time; is its disk slow or gone?");
        return false;
    };
    let opened = opened.and_then(|image| {
        if provider.inline_images {
            let sizes = app
                .composer
                .images
                .iter()
                .chain([&image])
                .map(|i| (i.name.as_str(), octet_core::encoded_len(i.bytes)));
            octet_core::check_inline(provider.title, sizes)?;
        }
        Ok(image)
    });
    match opened {
        Ok(image) => {
            app.note(format!("Attached {} to the next prompt", image.name));
            app.composer.images.push(image);
            true
        }
        Err(error) => {
            app.note(error.to_string());
            false
        }
    }
}

/// Where `/image` and `/export` look: `~/` is the home directory, and a
/// relative path is in the workspace. A path dragged into the terminal
/// arrives quoted or with backslash escapes; both are undone.
pub(crate) fn resolve_path(root: &std::path::Path, argument: &str) -> std::path::PathBuf {
    let home = octet_core::home_dir();
    path_in(root, home.as_deref(), argument)
}

/// `resolve_path` with the home directory given.
pub(crate) fn path_in(
    root: &std::path::Path,
    home: Option<&std::path::Path>,
    argument: &str,
) -> std::path::PathBuf {
    let quoted = ['\'', '"'].into_iter().find_map(|quote| {
        argument
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
    });
    let argument = match quoted {
        Some(inner) => inner.to_owned(),
        None => unescape(argument),
    };
    match (argument.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => root.join(argument),
    }
}

/// How many sessions `/sessions` lists.
const SESSIONS_LISTED: usize = 20;

/// What `/session` says: the model, the session id, the journal and the workspace.
pub(crate) fn session_text(app: &App) -> String {
    format!(
        "{}\nSession: {}\nJournal: {}\nWorkspace: {}",
        app.model_details(),
        if app.conn.session.is_empty() {
            "not assigned"
        } else {
            &app.conn.session
        },
        app.conn.journal.display(),
        app.conn.workspace
    )
}

/// Why a command that starts a job waits: the running job's label.
pub(crate) fn wait_for(running: &crate::jobs::Running) -> String {
    format!("Wait for: {}", running.label)
}

/// Starts `job`, unless one is running: then the draft stays for later.
fn start_job(app: &mut App, job: Job) -> Option<Action> {
    if let Some(running) = &app.job {
        app.hint(wait_for(running));
        return None;
    }
    Some(Action::Job(job))
}

/// `/sessions`: this workspace's recent vendor sessions, from the journals
/// beside this one.
fn sessions_job(app: &App) -> Job {
    Job::sessions(
        data_directory(app),
        app.composer.root.clone(),
        SESSIONS_LISTED,
    )
}

/// The directory this interface keeps its journals in, which is also where the hub's run directory is.
fn data_directory(app: &App) -> std::path::PathBuf {
    app.conn
        .journal
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default()
}

/// Lists what `/sessions` found, keeping it for `/resume N`.
pub(crate) fn show_sessions(app: &mut App, listed: Vec<octet_core::RecentSession>) {
    app.conn.listed = listed;
    if app.conn.listed.is_empty() {
        app.note("No earlier vendor sessions in this workspace");
        return;
    }
    let now = std::time::SystemTime::now();
    let lines: Vec<String> = app
        .conn
        .listed
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let summary = &entry.summary;
            let this = if summary.session == app.conn.session {
                " (this session)"
            } else {
                ""
            };
            let mut prompt = summary
                .first_prompt
                .as_deref()
                .map_or_else(|| "(no prompt)".to_owned(), |p| cut(p, 60));
            // The first prompt names the session; the latest says where it got to.
            if let Some(last) = summary
                .last_prompt
                .as_deref()
                .filter(|last| summary.first_prompt.as_deref() != Some(*last))
            {
                prompt.push_str("\n   latest: ");
                prompt.push_str(&cut(last, 60));
            }
            format!(
                "{}. {} · {}{this} · {} · {}\n   {prompt}",
                index + 1,
                entry.engine,
                summary.session,
                summary.model.as_deref().unwrap_or("default model"),
                crate::text::ago(now, summary.started),
            )
        })
        .collect();
    app.note(format!(
        "Recent sessions (/resume N reconnects):\n{}",
        lines.join("\n")
    ));
}

/// `/resume N`: reconnect to entry N of the last `/sessions` listing.
fn resume_command(app: &mut App, argument: &str) -> Action {
    if app.conn.listed.is_empty() {
        app.note("Run /sessions first, then /resume N");
        return Action::Continue;
    }
    let count = app.conn.listed.len();
    if argument.is_empty() {
        app.hint(format!("Use /resume N, from 1 to {count}"));
        return Action::Continue;
    }
    let Some(entry) = argument
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| app.conn.listed.get(i))
    else {
        app.note(format!("No session {argument}; /sessions listed {count}"));
        return Action::Continue;
    };
    if entry.summary.session == app.conn.session {
        app.note("That is this session");
        return Action::Continue;
    }
    // Claude's session signs in the way its journal says; one with no record
    // (from before sign-ins were kept, or a label this build does not know)
    // used the subscription.
    let auth = (entry.engine == octet_core::Engine::CLAUDE).then(|| {
        entry
            .summary
            .auth
            .as_deref()
            .and_then(octet_core::Auth::parse)
            .unwrap_or_default()
    });
    Action::Exit(Exit::Resume {
        engine: entry.engine,
        session: entry.summary.session.clone(),
        model: entry.summary.model.clone(),
        auth,
    })
}

/// `text` on one line, cut to `limit` characters.
fn cut(text: &str, limit: usize) -> String {
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= limit {
        line
    } else {
        format!("{}…", line.chars().take(limit).collect::<String>())
    }
}

/// `text` with each backslash escape replaced by the character it escapes.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    out
}

/// `/queue`: list the prompts waiting for the running turn, or clear them.
fn queue_command(app: &mut App, argument: &str) {
    match argument {
        "" if app.composer.queue.is_empty() => app.note("No prompts are queued"),
        "" => {
            let lines: Vec<String> = app
                .composer
                .queue
                .iter()
                .enumerate()
                .map(|(i, command)| format!("{}. {}", i + 1, queued_text(command)))
                .collect();
            app.note(format!("Queued prompts:\n{}", lines.join("\n")));
        }
        "clear" => {
            let dropped = std::mem::take(&mut app.composer.queue).len();
            app.note(format!("Cleared {}", crate::app::queued_prompts(dropped)));
        }
        _ => app.note("Use /queue or /queue clear"),
    }
}

/// A queued prompt's first line, as the queue lists it.
fn queued_text(prompt: &crate::vendor::Prompt) -> String {
    cut(prompt.display().lines().next().unwrap_or(""), 60)
}

pub(crate) fn model_command(app: &mut App, argument: &str) -> Action {
    if argument.trim().is_empty() {
        app.show_models(1);
    } else if argument == "list" || argument.starts_with("list ") {
        match argument.strip_prefix("list").unwrap_or("").trim() {
            "" => app.show_models(1),
            page => match page.parse::<usize>() {
                Ok(page) => app.show_models(page),
                Err(_) => app.note("Use /model list <page number>"),
            },
        }
    } else if argument == "refresh" {
        let refreshed = app.models.refresh(app.conn.engine);
        let names = |engines: &[octet_core::Engine]| {
            engines
                .iter()
                .map(|engine| engine.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !refreshed.started.is_empty() {
            app.note(format!(
                "Fetching the model lists of {}…",
                names(&refreshed.started)
            ));
        }
        if !refreshed.running.is_empty() {
            app.note(format!(
                "Already fetching the model lists of {}…",
                names(&refreshed.running)
            ));
        }
        for note in &refreshed.skipped {
            app.note(note.clone());
        }
        if refreshed.started.is_empty()
            && refreshed.running.is_empty()
            && refreshed.skipped.is_empty()
        {
            app.note("No other provider's model list to fetch");
        }
    } else if let Err(refusal) = can_reconnect(app) {
        app.refuse(refusal);
    } else {
        match octet_core::model::Selection::resolve(
            argument,
            app.conn.engine,
            &app.models.catalogs,
            app.models.auth(),
        ) {
            Ok(resolved) => {
                if let Some(note) = crate::reconnect::switch_refusal(
                    app.conn.engine,
                    resolved.selection.provider,
                    app.conn.data_dir.as_deref(),
                ) {
                    app.note(note);
                    return Action::Continue;
                }
                if let Some(note) = found_note(&resolved, app.conn.engine) {
                    app.note(note);
                }
                return Action::Exit(Exit::Model(resolved.selection));
            }
            Err(error) => app.note(error.to_string()),
        }
    }
    Action::Continue
}
/// Says where a name was found when it moves to another provider.
fn found_note(
    resolved: &octet_core::model::Resolved,
    current: octet_core::Engine,
) -> Option<String> {
    use octet_core::model::Found;
    let selection = &resolved.selection;
    if selection.provider == current {
        return None;
    }
    let model = selection.model.as_deref()?;
    let title = selection.provider.title();
    match &resolved.found {
        Found::Listed => Some(format!("{model} is in {title}'s model list")),
        Found::Prefix(word) => Some(format!(
            "{model} goes to {title}: its listed models start with {word}-"
        )),
        Found::Named | Found::Current => None,
    }
}
pub(crate) fn mode_command(app: &mut App, vendor: &dyn Vendor, argument: &str) -> Action {
    if argument.is_empty() {
        app.note(app.mode_details());
    } else if app.conn.mode_pending.is_some() {
        app.refuse_with_note("Mode change pending; wait for the vendor to confirm");
    } else {
        match Mode::parse(argument) {
            None => app.refuse_with_note(format!(
                "Unknown mode {argument}. Use ask, accept-edits, auto or full-access."
            )),
            Some(target) if target == app.conn.mode && target == Mode::FullAccess => {
                app.note("Already in full-access mode");
            }
            // A mode the vendor cannot switch to live reconnects too, and so
            // does any on a session that has stopped: it may have been
            // refused for the mode it was to start in.
            Some(target)
                if target == Mode::FullAccess
                    || app.conn.mode == Mode::FullAccess
                    || vendor.mode_needs_reconnect(target)
                    || app.conn.is_stopped() =>
            {
                // Tightening out of full access is allowed once the vendor has
                // stopped, so a session that failed can still leave it.
                let can_switch =
                    app.conn.is_ready() || (app.conn.is_stopped() && target != Mode::FullAccess);
                if let Err(refusal @ TURN_OPEN) = can_reconnect(app) {
                    app.refuse(refusal);
                } else if !can_switch {
                    app.refuse(NOT_CONNECTED);
                } else {
                    return Action::Exit(Exit::Mode(target));
                }
            }
            Some(target) => switch_mode(app, vendor, target),
        }
    }
    Action::Continue
}
async fn goal_command(app: &mut App, vendor: &dyn Vendor, argument: &str) {
    use octet_core::goal::{Goal, GoalStep};
    let idle = app.is_idle();
    match argument {
        "" | "status" => app.note(app.goals.goal().map_or_else(
            || "No goal set. Use /goal <objective>.".into(),
            Goal::summary,
        )),
        "pause" => match app.goals.pause().await {
            Ok(notice) => app.note(notice),
            // The goal is paused in memory even though the file is stale.
            Err(error) => app.note(format!("Goal paused, but saving it failed: {error}")),
        },
        "clear" => match app.goals.clear().await {
            Ok(()) => app.note("Goal cleared. Current vendor turn may finish."),
            Err(error) => app.goal_save_failed(error, false),
        },
        "resume" | "complete" if !idle => {
            app.note("Wait for a ready, idle session before resuming or auditing a goal");
        }
        "resume" | "complete" => {
            let step = if argument == "complete" {
                GoalStep::Audit
            } else {
                GoalStep::Continue
            };
            match app.goals.resume(step).await {
                Ok(prompt) => send_goal_prompt(app, vendor, prompt).await,
                Err(error) => app.note(error.to_string()),
            }
        }
        _ if !idle => app.note("Wait for a ready, idle session before starting a goal"),
        objective => match app.goals.start(objective).await {
            Ok(prompt) => send_goal_prompt(app, vendor, prompt).await,
            Err(error) => app.note(error.to_string()),
        },
    }
}
/// Where `/export` writes: the argument against the workspace, or with none the workspace and
/// the journal's file name.
pub(crate) fn export_path(app: &App, argument: &str) -> std::path::PathBuf {
    // The workspace, not Octet's own directory: `--cwd` is where the user is.
    if argument.trim().is_empty() {
        app.composer
            .root
            .join(app.conn.journal.file_name().unwrap_or_default())
    } else {
        resolve_path(&app.composer.root, argument.trim())
    }
}
fn export_job(app: &App, argument: &str) -> Job {
    Job::export(app.journals(), export_path(app, argument))
}
pub(crate) async fn command(app: &mut App, vendor: &dyn Vendor, input: &str) -> Action {
    try_command(app, vendor, input)
        .await
        .unwrap_or(Action::Continue)
}
