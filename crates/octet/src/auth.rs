//! `octet auth`: the Claude sign-in. The default sign-in and the workspace ID
//! live in `settings.json`; the key lives in the store recorded there (the OS
//! keychain, or an owner-only file when the machine has no keychain service).
//! Nothing here prints a key, only its redacted form.
use crate::args::{AuthAction, CliError};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    terminal,
};
use octet_core::auth::{
    Auth, Secret, StoreKind, check_key,
    settings::{self, Settings},
    store::{self, StoreError},
};
use std::{
    io::{BufRead as _, IsTerminal as _, Read as _, Write},
    path::Path,
};

/// What the hidden prompt says.
const PROMPT: &str = "Anthropic API key (input hidden): ";
/// Most bytes read from a piped key; a real key is far shorter.
const LINE_MAX: u64 = 4096;
/// The exit code of a prompt abandoned with Ctrl+C.
const INTERRUPTED: i32 = 130;

/// `octet auth --help`.
pub(crate) fn help() -> &'static str {
    "Octet auth — how Claude signs in: your subscription, or an Anthropic key Octet keeps\n\
\n\
Usage: octet auth [ACTION] [--journal-dir PATH]\n\
\n\
Actions:\n\
  status                 Show the default sign-in, the key (redacted) and the workspace (the default)\n\
  use key|subscription   Choose how new Claude sessions sign in\n\
  set-key                Ask for a key (input hidden), or read one line from stdin, and store it\n\
  clear-key              Remove the stored key\n\
  set-workspace ID       Bill the key's usage to this workspace (wrkspc_…)\n\
  set-workspace --clear  Use the key's default workspace again\n\
\n\
The key goes in the OS keychain (macOS keychain, or the Linux Secret Service). Where a\n\
machine has no keychain service, it goes in an owner-only file in the data folder.\n\
A session can choose for itself with octet --auth key|subscription.\n\
\n\
Options:\n\
  --journal-dir PATH  Where journals and the settings live\n"
}

/// Runs one action against the data folder `dir`, writing its report to `out`;
/// the process's exit code.
///
/// # Errors
///
/// A run error naming what failed; it never holds a key.
pub(crate) fn run(action: AuthAction, dir: &Path, out: &mut impl Write) -> Result<i32, CliError> {
    match action {
        AuthAction::Status => status(dir, out),
        AuthAction::Use(auth) => use_auth(auth, dir, out),
        AuthAction::SetKey => set_key(dir, out),
        AuthAction::ClearKey => clear_key(dir, out),
        AuthAction::SetWorkspace(id) => set_workspace(id, dir, out),
    }
}

fn say(out: &mut impl Write, text: &str) -> Result<(), CliError> {
    writeln!(out, "{text}").map_err(|error| CliError::Run(format!("Couldn't write: {error}")))
}

fn load(dir: &Path) -> Result<Settings, CliError> {
    settings::load(dir).map_err(CliError::Run)
}

fn save(dir: &Path, settings: &Settings) -> Result<(), CliError> {
    settings::save(dir, settings).map_err(CliError::Run)
}

fn failed(error: &StoreError) -> CliError {
    CliError::Run(error.to_string())
}

/// Where a store of this kind keeps the key, as the end of a sentence.
fn place(kind: StoreKind, dir: &Path) -> String {
    match kind {
        StoreKind::Keychain if cfg!(target_os = "macos") => "the macOS keychain".to_owned(),
        StoreKind::Keychain if cfg!(target_os = "linux") => "the Secret Service keyring".to_owned(),
        StoreKind::Keychain => "the keychain".to_owned(),
        StoreKind::File => format!("{}, owner-only", store::key_file(dir).display()),
    }
}

/// The stored key, from the store the settings record; `None` when no store
/// is recorded or it holds nothing.
fn stored(settings: &Settings, dir: &Path) -> Result<Option<(Secret, StoreKind)>, StoreError> {
    let Some(kind) = settings.key_store else {
        return Ok(None);
    };
    Ok(store::open(kind, dir).read()?.map(|key| (key, kind)))
}

fn status(dir: &Path, out: &mut impl Write) -> Result<i32, CliError> {
    let settings = load(dir)?;
    say(
        out,
        &format!(
            "Claude sign-in: {} (default for new sessions)",
            settings.claude_auth.label()
        ),
    )?;
    let mut code = 0;
    let key = match stored(&settings, dir) {
        Ok(Some((key, kind))) => format!("{} (in {})", key.redacted(), place(kind, dir)),
        Ok(None) => "none".to_owned(),
        Err(error) => {
            code = 1;
            format!("could not be read: {error}")
        }
    };
    say(out, &format!("Key: {key}"))?;
    let workspace = settings.workspace.as_deref().unwrap_or("none");
    say(out, &format!("Workspace: {workspace}"))?;
    Ok(code)
}

fn use_auth(auth: Auth, dir: &Path, out: &mut impl Write) -> Result<i32, CliError> {
    let mut settings = load(dir)?;
    settings.claude_auth = auth;
    save(dir, &settings)?;
    match auth {
        Auth::Key => say(out, "New Claude sessions will use your key")?,
        Auth::Subscription => say(out, "New Claude sessions will use the subscription")?,
    }
    if auth == Auth::Key {
        match stored(&settings, dir) {
            Ok(Some(_)) => {}
            Ok(None) => say(out, "No key stored yet: run octet auth set-key")?,
            Err(error) => say(
                out,
                &format!("The stored key could not be checked: {error}"),
            )?,
        }
    }
    Ok(0)
}

/// What editing the typed key did.
#[derive(Debug, PartialEq, Eq)]
enum Edit {
    /// Keep reading.
    More,
    /// Enter: the line is done.
    Done,
    /// Ctrl+C: give up.
    Abort,
}

/// Applies one key press to the line being typed.
fn edit(line: &mut String, key: KeyEvent) -> Edit {
    if key.kind == KeyEventKind::Release {
        return Edit::More;
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('c') if control => return Edit::Abort,
        KeyCode::Char('u') if control => line.clear(),
        KeyCode::Char(c) if !control => line.push(c),
        KeyCode::Backspace => {
            line.pop();
        }
        KeyCode::Enter => return Edit::Done,
        _ => {}
    }
    Edit::More
}

/// Puts the terminal back as it was, however reading the key ends.
struct RawMode;

impl RawMode {
    fn enter() -> std::io::Result<Self> {
        terminal::enable_raw_mode().map(|()| Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

/// The line typed at a prompt that shows nothing; `None` when abandoned.
fn read_hidden() -> std::io::Result<Option<String>> {
    let mut stderr = std::io::stderr();
    write!(stderr, "{PROMPT}")?;
    stderr.flush()?;
    let mut line = String::new();
    let outcome = {
        let _raw = RawMode::enter()?;
        loop {
            if let Event::Key(key) = event::read()? {
                match edit(&mut line, key) {
                    Edit::More => {}
                    outcome => break outcome,
                }
            }
        }
    };
    writeln!(stderr)?;
    Ok((outcome == Edit::Done).then_some(line))
}

/// The one line of a piped key.
fn read_piped() -> std::io::Result<String> {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .take(LINE_MAX)
        .read_line(&mut line)?;
    Ok(line)
}

fn set_key(dir: &Path, out: &mut impl Write) -> Result<i32, CliError> {
    let read = if std::io::stdin().is_terminal() {
        read_hidden()
    } else {
        read_piped().map(Some)
    };
    let line = match read {
        Ok(Some(line)) => line,
        Ok(None) => return Ok(INTERRUPTED),
        Err(error) => return Err(CliError::Run(format!("Couldn't read the key: {error}"))),
    };
    let key = check_key(&line).map_err(CliError::Run)?;
    drop(line);
    let mut settings = load(dir)?;
    let (keys, chosen_now) = match settings.key_store {
        Some(kind) => (store::open(kind, dir), false),
        None => (store::pick(dir).map_err(|error| failed(&error))?, true),
    };
    keys.write(&key).map_err(|error| failed(&error))?;
    let kind = keys.kind();
    if chosen_now {
        settings.key_store = Some(kind);
        save(dir, &settings)?;
    }
    say(
        out,
        &format!("Saved {} in {}", key.redacted(), place(kind, dir)),
    )?;
    if kind == StoreKind::File {
        let path = store::key_file(dir);
        say(
            out,
            &format!(
                "No keychain service was found, so the key is in {} (owner-only)",
                path.display()
            ),
        )?;
    }
    Ok(0)
}

fn clear_key(dir: &Path, out: &mut impl Write) -> Result<i32, CliError> {
    let mut settings = load(dir)?;
    let Some(kind) = settings.key_store else {
        say(out, "No key was stored")?;
        return Ok(0);
    };
    let keys = store::open(kind, dir);
    // A store that cannot be read may still hold something to remove.
    let held = keys.read().map_or(true, |key| key.is_some());
    keys.clear().map_err(|error| failed(&error))?;
    settings.key_store = None;
    save(dir, &settings)?;
    say(
        out,
        if held {
            "Removed the key"
        } else {
            "No key was stored"
        },
    )?;
    Ok(0)
}

fn set_workspace(id: Option<String>, dir: &Path, out: &mut impl Write) -> Result<i32, CliError> {
    let mut settings = load(dir)?;
    settings.workspace.clone_from(&id);
    save(dir, &settings)?;
    match id {
        Some(id) => say(out, &format!("Workspace set to {id}"))?,
        None => say(out, "Workspace cleared: the key's default is used")?,
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn type_in(line: &mut String, keys: &[KeyEvent]) -> Edit {
        keys.iter()
            .map(|key| edit(line, *key))
            .find(|outcome| *outcome != Edit::More)
            .unwrap_or(Edit::More)
    }

    #[test]
    fn typing_builds_the_line_and_backspace_deletes() {
        let none = KeyModifiers::NONE;
        let mut line = String::new();
        let keys = [
            press(KeyCode::Char('a'), none),
            press(KeyCode::Char('b'), KeyModifiers::SHIFT),
            press(KeyCode::Char('x'), none),
            press(KeyCode::Backspace, none),
            press(KeyCode::Char('c'), none),
            press(KeyCode::Left, none),
            press(KeyCode::Enter, none),
        ];
        assert_eq!(type_in(&mut line, &keys), Edit::Done);
        assert_eq!(line, "abc");
        // Backspace on nothing is harmless.
        let mut empty = String::new();
        edit(&mut empty, press(KeyCode::Backspace, none));
        assert_eq!(empty, "");
    }

    #[test]
    fn ctrl_c_abandons_the_prompt_and_ctrl_u_wipes_the_line() {
        let ctrl = KeyModifiers::CONTROL;
        let mut line = "secret".to_owned();
        assert_eq!(edit(&mut line, press(KeyCode::Char('u'), ctrl)), Edit::More);
        assert_eq!(line, "");
        assert_eq!(
            edit(&mut line, press(KeyCode::Char('c'), ctrl)),
            Edit::Abort
        );
        // A control chord never types its letter.
        assert_eq!(edit(&mut line, press(KeyCode::Char('z'), ctrl)), Edit::More);
        assert_eq!(line, "");
    }

    #[test]
    fn a_key_release_changes_nothing() {
        let mut line = String::new();
        let mut release = press(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(edit(&mut line, release), Edit::More);
        assert_eq!(line, "");
    }
}
