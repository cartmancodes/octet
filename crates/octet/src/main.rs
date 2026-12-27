//! `octet`: parses the command line and starts the terminal interface, or
//! runs headless (`--print`, `--rpc`).
#![forbid(unsafe_code)]
use args::{CliError, HubAction, Parsed, Prompt, Run};
use octet_core::{Auth, Engine};
use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
};
mod args;
mod auth;
mod fleet;
mod headless;
mod hub;
mod pair;
mod service;

/// Where journals and goals go under the data directory. Named when the Rust
/// port was a preview; kept so existing journals and goals are still found.
const JOURNAL_DIR: &str = "octet/rust-preview";

/// `octet hub --help`.
fn hub_help() -> &'static str {
    "Octet hub — your terminal sessions on your phone, through a relay, end-to-end encrypted\n\
\n\
Usage: octet hub [ACTION] [--journal-dir PATH] [--print]\n\
\n\
Actions:\n\
  serve          Run the hub until interrupted (the default)\n\
  devices        List the paired phones\n\
  revoke NAME    Unpair the phone called NAME (a running hub drops it within 2 s)\n\
  watch          Print what every session is doing until Ctrl+C\n\
  install        Keep the hub running: a launchd agent (macOS) or systemd user unit (Linux)\n\
  uninstall      Stop that service and remove it\n\
\n\
Options:\n\
  --print        install: show the service file without installing it\n\
  --journal-dir PATH  Where journals and the hub's files live (install keeps it)\n"
}

/// `octet pair --help`.
fn pair_help() -> &'static str {
    "Octet pair — pair a phone with this Mac, starting the hub first if it is not running\n\
\n\
Usage: octet pair [--journal-dir PATH]\n\
\n\
Shows a QR code and a link, valid once and for 10 minutes. Scan it with the Octet app; when\n\
the phone shows a code, check it matches and answer y to pair it. If the hub is not running\n\
it is installed as a per-user service first, as octet hub install does.\n\
\n\
Options:\n\
  --journal-dir PATH  Where journals and the hub's files live\n"
}

/// `--help`: fixed usage and keys, then every command from the registry.
fn help() -> String {
    const HEAD: &[&str] = &[
        "                 [--model MODEL] [--mode MODE] [--resume VENDOR_SESSION_ID]",
        "                 [--binary PATH] [--journal-dir PATH]",
        "                 [--approval-timeout SECONDS] [--effort LEVEL]",
        "                 [--no-plugins] [--no-plugin-hooks] [--trust-workspace-config]",
        "                 [--no-remote]",
        "                 [--print PROMPT|- [--output text|json] | --rpc]",
        "       octet hub [serve|devices|revoke NAME|watch|install|uninstall] (the phone hub; octet hub --help)",
        "       octet pair [--journal-dir PATH] (pair a phone; octet pair --help)",
        "       octet auth status|use|set-key|clear-key|set-workspace (Claude sign-in; octet auth --help)",
        "       octet fleet run|resume|stop|status|validate (workflows; octet fleet --help)",
        "       octet --version | --help",
        "",
        "Headless: --print (-p) runs one prompt and writes the reply; - reads it",
        "from stdin. --output json writes every event as a JSON line. --rpc reads",
        "JSON-line commands (prompt, answer, interrupt, mode, effort, compact,",
        "quit) from stdin and writes events. Print mode denies approvals. Exit",
        "codes: 0 done, 1 failed, 2 usage error, 130 interrupted (SIGINT), 143",
        "stopped (SIGTERM).",
        "",
        "Defaults: Codex, current directory. Vendor CLI installation and login required.",
        "Modes: ask (default) · accept-edits · auto (vendor auto-review) · full-access",
        "Use --engine demo for an offline interactive preview.",
        "Remote: the interface shares its session with `octet hub` over a private socket;",
        "--no-remote turns that off.",
        "Plugins: the vendor's enabled plugins load (Claude's from your settings'",
        "enabledPlugins; a workspace's settings can only turn them off); --no-plugins",
        "turns them off, --no-plugin-hooks only their hooks.",
        "Antigravity: a workspace's .agents configuration (hooks, MCP servers, plugins)",
        "loads only once you trust it: /trust in the interface, or",
        "--trust-workspace-config for one run (as it is when Octet starts).",
        "",
        "Keys: Enter send · Alt+Enter / Ctrl+J newline · Esc cancel · Ctrl+C twice quit",
        "      PageUp/PageDown scroll · Ctrl+P commands · F1 help · Shift+Tab mode",
        "      @ mention a file · Tab complete · !cmd run (attach) · !!cmd run only",
        "      Ctrl+G edit in $EDITOR · Ctrl+X copy the last reply",
        "",
    ];
    let engines: Vec<&str> = octet_core::Engine::ALL
        .iter()
        .map(|engine| engine.as_str())
        .collect();
    let mut text = format!(
        "Octet — terminal coding workspace (preview)\n\nUsage: octet [--engine {}] [--auth key|subscription] [--cwd PATH]\n",
        engines.join("|")
    );
    text.push_str(&HEAD.join("\n"));
    // "Commands: " then the names, wrapped at 76 columns under the first.
    let mut line = String::from("\nCommands: ");
    for (i, name) in octet_tui::command_names().enumerate() {
        let item = if i == 0 {
            name.to_owned()
        } else {
            format!(", {name}")
        };
        if line.chars().count() + item.chars().count() > 77 {
            text.push_str(line.trim_end());
            text.push(',');
            line = format!("\n          {}", &item[2..]);
        } else {
            line.push_str(&item);
        }
    }
    text.push_str(&line);
    text.push_str("\nJournals are separate JSONL files; see --journal-dir.\n");
    text
}
/// Returns the exit code rather than calling `process::exit`: the runtime is
/// dropped first, so every task's vendor process (a session, a model-list
/// probe) is stopped by its drop guard instead of outliving Octet.
#[tokio::main]
async fn main() -> std::process::ExitCode {
    // Before the interface's hook, which wraps it and restores the terminal first.
    octet_core::panic_mask::install();
    let code = match run().await {
        Ok(code) => code,
        Err(error) => {
            headless::warn(&error.to_string());
            error.code()
        }
    };
    std::process::ExitCode::from(u8::try_from(code).unwrap_or(1))
}
/// Where journals and the hub's files go: `journal_dir`, else `$XDG_DATA_HOME`, else
/// `~/.local/share`. It is made (owner-only) if missing and resolved to its canonical absolute
/// path, so a terminal UI, the hub and the sessions a phone starts, each with its own working
/// directory, all name the same place.
fn data_dir(journal_dir: Option<PathBuf>) -> Result<PathBuf, CliError> {
    make_data_dir(&data_dir_path(journal_dir)?)
}

/// The data directory [`data_dir`] makes, not made yet and as given.
fn data_dir_path(journal_dir: Option<PathBuf>) -> Result<PathBuf, CliError> {
    journal_dir
        .or_else(|| {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(JOURNAL_DIR))
        })
        .or_else(|| octet_core::home_dir().map(|p| p.join(".local/share").join(JOURNAL_DIR)))
        .ok_or_else(|| {
            CliError::Usage("Set --journal-dir or HOME to choose transcript storage".into())
        })
}

/// Makes the data directory `directory` (owner-only) if missing; its canonical absolute path.
pub(crate) fn make_data_dir(directory: &Path) -> Result<PathBuf, CliError> {
    let resolve = || {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        std::fs::canonicalize(directory)
    };
    resolve().map_err(|e| CliError::Run(format!("Couldn't use {}: {e}", directory.display())))
}

/// Reads the options and runs; the process's exit code.
#[expect(
    clippy::too_many_lines,
    reason = "a flat match over the commands, one short arm each"
)]
async fn run() -> Result<i32, CliError> {
    let args = match args::parse_args(std::env::args_os().skip(1))? {
        Parsed::Help => {
            print!("{}", help());
            return Ok(0);
        }
        Parsed::Version => {
            println!("octet {}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        Parsed::HubHelp => {
            print!("{}", hub_help());
            return Ok(0);
        }
        Parsed::Hub(args) => {
            let directory = data_dir(args.journal_dir)?;
            return match args.action {
                HubAction::Serve => hub::serve(directory).await,
                HubAction::Devices => hub::devices(&directory).await,
                HubAction::Revoke(name) => hub::revoke(&directory, &name).await,
                HubAction::Watch => hub::watch(&directory).await,
                HubAction::Install { print } => hub::install(directory, print).await,
                HubAction::Uninstall => hub::uninstall(directory).await,
            };
        }
        Parsed::Fleet {
            action,
            journal_dir,
        } => {
            let explicit = journal_dir.is_some();
            // `--help` and `validate` touch no storage, so none is made for them;
            // `run` makes it once it has checked where it is. `validate` is
            // given the path, if there is one, to read Claude's stored default
            // sign-in; with none it assumes the subscription.
            let directory = if matches!(action, args::FleetAction::Run { .. }) {
                data_dir_path(journal_dir)?
            } else if matches!(action, args::FleetAction::Validate { .. }) {
                data_dir_path(journal_dir).unwrap_or_default()
            } else if action.stores() {
                data_dir(journal_dir)?
            } else {
                PathBuf::new()
            };
            return fleet::fleet(action, directory, explicit).await;
        }
        Parsed::AuthHelp => {
            print!("{}", auth::help());
            return Ok(0);
        }
        Parsed::Auth {
            action,
            journal_dir,
        } => {
            let directory = data_dir(journal_dir)?;
            return auth::run(action, &directory, &mut std::io::stdout());
        }
        Parsed::PairHelp => {
            print!("{}", pair_help());
            return Ok(0);
        }
        Parsed::Pair { journal_dir } => {
            let directory = data_dir(journal_dir)?;
            let input = pair::stdin_reader()
                .map_err(|e| CliError::Run(format!("Couldn't read the terminal: {e}")))?;
            return pair::pair(directory, input, std::io::stdout()).await;
        }
        Parsed::Run(args) => args,
    };
    let stdin_prompt = match &args.run {
        Run::Print {
            prompt: Prompt::Stdin,
            ..
        } => {
            let prompt = headless::read_prompt().await?;
            args::check_prompt(&prompt)?;
            Some(prompt)
        }
        _ => None,
    };
    if args.run == Run::Interface
        && (!std::io::stdin().is_terminal() || !std::io::stdout().is_terminal())
    {
        return Err(CliError::Usage(
            "The terminal UI requires an interactive terminal. Use --help for options.".into(),
        ));
    }
    let cwd = match &args.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir().map_err(|e| CliError::Run(e.to_string()))?,
    };
    let mut config = args.config(args::workspace(&cwd)?);
    let directory = data_dir(args.journal_dir.clone())?;
    let (auth, notice) =
        resolve_auth(args.auth, args.engine, args.resume.as_deref(), &directory).await?;
    config.auth = auth;
    config.start_notices.extend(notice);
    {
        // A keychain read can take up to its deadline: off the async workers.
        let (run, auth, directory) = (args.run.clone(), config.auth, directory.clone());
        tokio::task::spawn_blocking(move || check_key_stored(&run, auth, &directory))
            .await
            .map_err(|error| CliError::Run(error.to_string()))??;
    }
    config.data_dir = Some(directory.clone());
    let result = match args.run {
        Run::Interface => octet_tui::run(
            config,
            directory,
            octet_tui::Options {
                remote: args.remote,
                tmux: args.remote_started.clone(),
                started_by: args.remote_by.clone(),
            },
        )
        .await
        .map(|()| 0)
        .map_err(|e| e.to_string()),
        Run::Print { prompt, json } => {
            let prompt = match prompt {
                Prompt::Text(text) => text,
                Prompt::Stdin => stdin_prompt.unwrap_or_default(),
            };
            headless::print(config, directory, prompt, json).await
        }
        Run::Rpc => headless::rpc(config, directory).await,
    };
    result.map_err(CliError::Run)
}

/// How the session signs in, for every session the binary starts, the hub's included (it passes
/// `--resume`): another provider's is always `Subscription`; else `--auth`; else, on
/// a resume, how that session's journal signed in; else the stored default. The settings file is
/// read only when it is needed. A resume no journal records falls back to the stored default,
/// with a start notice naming the sign-in used.
///
/// # Errors
///
/// A run error naming the settings file when it cannot be read or is malformed.
async fn resolve_auth(
    explicit: Option<Auth>,
    engine: Engine,
    resume: Option<&str>,
    directory: &Path,
) -> Result<(Auth, Option<String>), CliError> {
    if engine != Engine::CLAUDE {
        return Ok((Auth::Subscription, None));
    }
    if let Some(auth) = explicit {
        return Ok((auth, None));
    }
    let resumed = match resume {
        Some(session) => {
            if let Some(auth) = octet_core::sessions::journaled_auth(directory, session).await {
                return Ok((auth, None));
            }
            true
        }
        None => false,
    };
    let auth = octet_core::auth::settings::load(directory)
        .map(|settings| settings.claude_auth)
        .map_err(CliError::Run)?;
    let notice = resumed.then(|| {
        format!(
            "No journal records this session's sign-in; using the default: {}",
            auth.label()
        )
    });
    Ok((auth, notice))
}

/// For a print or rpc run, key mode with no key to use is a usage error,
/// found before any session (or its journal) starts. The interface is never
/// refused here: it opens and shows the session's own error, where `/auth`
/// can switch, and the hub, which starts it detached, still reaches the
/// phone with it. The store is opened only as the session's own `prepare`
/// step would: the one the settings name, and none when they name none. A
/// store that fails is left to the session, which says why.
///
/// # Errors
///
/// [`CliError::Usage`] when no key is stored; a run error naming the
/// settings file when it cannot be read.
fn check_key_stored(run: &Run, auth: Auth, directory: &Path) -> Result<(), CliError> {
    use octet_core::auth::{NO_KEY, settings, store};
    if auth != Auth::Key || *run == Run::Interface {
        return Ok(());
    }
    let Some(kind) = settings::load(directory).map_err(CliError::Run)?.key_store else {
        return Err(CliError::Usage(NO_KEY.to_owned()));
    };
    match store::open(kind, directory).read() {
        Ok(None) => Err(CliError::Usage(NO_KEY.to_owned())),
        Ok(Some(_)) | Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mode_with_no_key_stored_is_a_usage_error() {
        use octet_core::auth::{NO_KEY, StoreKind, check_key, settings, store};
        let temp = octet_testkit::TempDir::new("octet-auth-no-key");
        std::fs::create_dir_all(temp.path()).unwrap();
        let no_key = || Err(CliError::Usage(NO_KEY.to_owned()));
        let print = Run::Print {
            prompt: Prompt::Text("hi".into()),
            json: false,
        };
        let headless = [print, Run::Rpc];
        // No settings: no store is named, so none is opened.
        for run in &headless {
            assert_eq!(check_key_stored(run, Auth::Key, temp.path()), no_key());
        }
        // The file store named, and empty.
        let mut stored = settings::Settings::default();
        stored.key_store = Some(StoreKind::File);
        settings::save(temp.path(), &stored).unwrap();
        for run in &headless {
            assert_eq!(check_key_stored(run, Auth::Key, temp.path()), no_key());
        }
        // A key there: the session may start.
        store::open(StoreKind::File, temp.path())
            .write(&check_key("sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz").unwrap())
            .unwrap();
        for run in &headless {
            assert_eq!(check_key_stored(run, Auth::Key, temp.path()), Ok(()));
        }
        // The subscription never looks.
        std::fs::write(temp.path().join(settings::FILE), "{").unwrap();
        assert_eq!(
            check_key_stored(&Run::Rpc, Auth::Subscription, temp.path()),
            Ok(())
        );
        assert!(matches!(
            check_key_stored(&Run::Rpc, Auth::Key, temp.path()),
            Err(CliError::Run(_))
        ));
    }

    #[test]
    fn the_interface_is_never_refused_for_a_missing_key() {
        use octet_core::auth::{StoreKind, settings};
        let temp = octet_testkit::TempDir::new("octet-auth-no-key-interface");
        std::fs::create_dir_all(temp.path()).unwrap();
        // No settings, so no store; then the file store named, and empty.
        // The interface opens either way and shows the session's error.
        assert_eq!(
            check_key_stored(&Run::Interface, Auth::Key, temp.path()),
            Ok(())
        );
        let mut stored = settings::Settings::default();
        stored.key_store = Some(StoreKind::File);
        settings::save(temp.path(), &stored).unwrap();
        assert_eq!(
            check_key_stored(&Run::Interface, Auth::Key, temp.path()),
            Ok(())
        );
        // The same data refuses an rpc run, so the interface is exempt
        // by its run mode alone.
        assert!(matches!(
            check_key_stored(&Run::Rpc, Auth::Key, temp.path()),
            Err(CliError::Usage(_))
        ));
    }

    /// A data directory holding settings whose default is `default`, and a Claude
    /// journal for session `s1` that signed in with `journaled`.
    fn data_with(prefix: &str, default: Auth, journaled: Option<Auth>) -> octet_testkit::TempDir {
        let temp = octet_testkit::TempDir::new(prefix);
        std::fs::create_dir_all(temp.path()).unwrap();
        let mut settings = octet_core::auth::settings::Settings::default();
        settings.claude_auth = default;
        octet_core::auth::settings::save(temp.path(), &settings).unwrap();
        if let Some(auth) = journaled {
            let header = serde_json::json!({
                "engine": "claude", "cwd": "/work", "resume": null,
                "model": null, "mode": "ask", "auth": auth.label(),
            });
            let records = [("session", header), ("ready", serde_json::json!("s1"))];
            octet_testkit::write_journal(temp.path(), 1, &records, "");
        }
        temp
    }

    #[tokio::test]
    async fn explicit_auth_wins() {
        let temp = data_with("octet-auth-explicit", Auth::Key, Some(Auth::Key));
        for explicit in [Auth::Subscription, Auth::Key] {
            let resolved =
                resolve_auth(Some(explicit), Engine::CLAUDE, Some("s1"), temp.path()).await;
            assert_eq!(resolved, Ok((explicit, None)));
        }
    }

    #[tokio::test]
    async fn a_resume_keeps_the_journaled_auth() {
        let temp = data_with("octet-auth-resume", Auth::Subscription, Some(Auth::Key));
        let resolved = resolve_auth(None, Engine::CLAUDE, Some("s1"), temp.path()).await;
        assert_eq!(resolved, Ok((Auth::Key, None)));
        // A session with no journal here falls back to the stored default,
        // and says so.
        let resolved = resolve_auth(None, Engine::CLAUDE, Some("other"), temp.path()).await;
        assert_eq!(
            resolved,
            Ok((
                Auth::Subscription,
                Some(
                    "No journal records this session's sign-in; using the default: subscription"
                        .to_owned()
                )
            ))
        );
        let keyed = data_with("octet-auth-resume-key", Auth::Key, None);
        let resolved = resolve_auth(None, Engine::CLAUDE, Some("other"), keyed.path()).await;
        assert_eq!(
            resolved,
            Ok((
                Auth::Key,
                Some(
                    "No journal records this session's sign-in; using the default: key".to_owned()
                )
            ))
        );
    }

    #[tokio::test]
    async fn a_new_session_takes_the_stored_default() {
        let temp = data_with("octet-auth-default", Auth::Key, Some(Auth::Subscription));
        let resolved = resolve_auth(None, Engine::CLAUDE, None, temp.path()).await;
        assert_eq!(resolved, Ok((Auth::Key, None)));
    }

    #[tokio::test]
    async fn other_engines_are_always_subscription() {
        let temp = data_with("octet-auth-others", Auth::Key, Some(Auth::Key));
        for engine in [Engine::CODEX, Engine::DEMO] {
            let resolved = resolve_auth(None, engine, Some("s1"), temp.path()).await;
            assert_eq!(resolved, Ok((Auth::Subscription, None)), "{engine:?}");
        }
        // Not even a malformed settings file matters to them.
        std::fs::write(temp.path().join("settings.json"), "{").unwrap();
        let resolved = resolve_auth(None, Engine::CODEX, None, temp.path()).await;
        assert_eq!(resolved, Ok((Auth::Subscription, None)));
    }

    #[tokio::test]
    async fn a_malformed_settings_file_is_a_run_error_naming_it() {
        let temp = data_with("octet-auth-malformed", Auth::Key, None);
        std::fs::write(temp.path().join("settings.json"), "{").unwrap();
        let Err(CliError::Run(message)) =
            resolve_auth(None, Engine::CLAUDE, None, temp.path()).await
        else {
            panic!("a run error");
        };
        assert!(message.contains("settings.json"), "{message}");
        // An explicit sign-in never reads it.
        let resolved = resolve_auth(Some(Auth::Key), Engine::CLAUDE, None, temp.path()).await;
        assert_eq!(resolved, Ok((Auth::Key, None)));
    }

    #[test]
    fn a_relative_data_directory_becomes_absolute_and_exists() {
        // Tests run in the crate's directory; `target` is scratch space there.
        let relative = PathBuf::from(format!(
            "target/../target/octet-data-dir-{}",
            std::process::id()
        ));
        let resolved = data_dir(Some(relative.clone())).expect("a data directory");
        let made = std::fs::canonicalize(&relative);
        let _ = std::fs::remove_dir_all(&relative);
        assert!(resolved.is_absolute(), "{}", resolved.display());
        assert_eq!(
            Some(resolved),
            made.ok(),
            "the same directory, made and resolved"
        );
    }
}
