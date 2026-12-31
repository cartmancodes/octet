//! What the next connection looks like after a session ends: the
//! configuration, whether the interface is kept, and what it says. Pure, so
//! each kind of exit is tested without a terminal.
use crate::Exit;
use octet_core::{Config, Engine, Mode};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// What the interface knew about the session that just ended.
pub(crate) struct Ended<'a> {
    /// The vendor session ID; empty if the vendor never named one.
    pub(crate) session: &'a str,
    pub(crate) journal: &'a Path,
    /// The last mode the vendor confirmed.
    pub(crate) mode: Mode,
    /// The mode the user last chose, which a vendor may not have taken.
    pub(crate) chosen: Mode,
    pub(crate) effort: Option<String>,
}

/// The next connection.
pub(crate) struct Plan {
    pub(crate) config: Config,
    /// Keep the interface (transcript, history); false opens a fresh one.
    pub(crate) keep_app: bool,
    /// Pause an active goal first, naming why: a new connection never
    /// continues a goal by itself.
    pub(crate) pause: Option<&'static str>,
    /// Notes for the kept interface.
    pub(crate) notes: Vec<String>,
    /// A note to open a fresh interface with.
    pub(crate) opening: Option<String>,
    /// A warning for the next interface, kept or fresh: full access carried
    /// to another provider.
    pub(crate) warning: Option<String>,
    /// Another provider takes over: the conversation goes with the next
    /// prompt, as a rendered transcript.
    pub(crate) carry_conversation: bool,
}

impl Plan {
    /// The ended session's CLI may stop while the next one starts: the next
    /// resumes no vendor session, so the two never share one.
    pub(crate) fn stop_in_background(&self) -> bool {
        self.config.resume.is_none()
    }
}

/// The plan after `exit`, or `None` to quit. `binaries` remembers each
/// provider's CLI for this run.
#[expect(
    clippy::too_many_lines,
    reason = "one short arm per kind of exit, read top to bottom"
)]
pub(crate) fn plan(
    exit: Exit,
    config: &Config,
    ended: &Ended,
    binaries: &mut HashMap<Engine, PathBuf>,
) -> Option<Plan> {
    let mut config = config.clone();
    // What the first start said about itself is not said again.
    config.start_notices.clear();
    // Carry the last vendor-confirmed mode, never an unconfirmed pending one.
    config.mode = ended.mode;
    config.effort.clone_from(&ended.effort);
    settle_fork(&mut config, ended.session);
    let kept = |config: Config, pause: Option<&'static str>, notes: Vec<String>| Plan {
        config,
        keep_app: true,
        pause,
        notes,
        opening: None,
        warning: None,
        carry_conversation: false,
    };
    let resume = resume_id(ended.session, config.engine);
    Some(match exit {
        Exit::Quit => return None,
        Exit::Model(selection) => {
            let cross_provider = selection.provider != config.engine;
            let binary = binaries.get(&selection.provider).cloned();
            let mut next = selection.configure(&config, ended.session, binary);
            if cross_provider && next.engine == Engine::CLAUDE {
                // Coming to Claude from another provider takes the default the
                // user stored; a switch within Claude keeps the session's own.
                // An unknown default is never a quiet subscription: the switch
                // is refused (the command checked first; this is the settings
                // breaking since), and the session reconnects where it was.
                match stored_sign_in(config.data_dir.as_deref()) {
                    Ok(auth) => next.auth = auth,
                    Err(note) => {
                        if resume.is_some() {
                            config.resume = resume;
                        }
                        return Some(kept(config, Some("model switch"), vec![note]));
                    }
                }
            }
            binaries.insert(next.engine, next.binary.clone());
            let mut notes: Vec<String> = dropped_effort(
                config.effort.as_deref(),
                next.engine,
                next.effort.as_deref(),
            )
            .into_iter()
            .collect();
            notes.push(format!(
                "Model → {} / {}. {} Previous journal: {}",
                next.engine,
                next.model.as_deref().unwrap_or("vendor default"),
                if cross_provider {
                    "New provider context."
                } else {
                    "Resuming the same vendor context."
                },
                ended.journal.display()
            ));
            let mut warning = None;
            if cross_provider {
                match provider_mode(next.engine, next.mode, ended.chosen) {
                    StartMode::Warning(text) => warning = Some(text),
                    StartMode::Note(text) => notes.push(text),
                }
            }
            Plan {
                carry_conversation: cross_provider,
                warning,
                ..kept(next, Some("model switch"), notes)
            }
        }
        Exit::Mode(mode) => {
            if resume.is_some() {
                config.resume = resume;
            }
            let note = mode_notice(ended.mode, mode, config.engine, config.resume.is_some());
            config.mode = mode;
            kept(config, Some("mode switch"), vec![note])
        }
        Exit::Effort(level) => {
            let note = format!(
                "Reasoning effort → {}. Reconnecting to the same session…",
                level.as_deref().unwrap_or("vendor default")
            );
            config.effort = level;
            if resume.is_some() {
                config.resume = resume;
            }
            kept(config, Some("effort change"), vec![note])
        }
        Exit::Auth(auth) => {
            let note = format!(
                "Claude sign-in → {}. Reconnecting to the same session…",
                auth.label()
            );
            config.auth = auth;
            if resume.is_some() {
                config.resume = resume;
            }
            kept(config, Some("sign-in change"), vec![note])
        }
        Exit::Fork => {
            let note = format!("Forking from {}…", ended.session);
            config.resume = Some(ended.session.to_owned());
            config.fork = true;
            kept(config, Some("fork"), vec![note])
        }
        Exit::Resume {
            engine,
            session,
            model,
            auth,
        } => {
            let binary = binaries
                .get(&engine)
                .cloned()
                .unwrap_or_else(|| PathBuf::from(engine.provider().default_binary));
            binaries.insert(engine, binary.clone());
            let mut opening = format!(
                "Resumed {engine} session {session}. Previous journal: {}",
                ended.journal.display()
            );
            let mut warning = None;
            if engine != config.engine {
                match provider_mode(engine, config.mode, ended.chosen) {
                    StartMode::Warning(text) => warning = Some(text),
                    StartMode::Note(text) => {
                        opening.push('\n');
                        opening.push_str(&text);
                    }
                }
            }
            // The session's own sign-in; one that did not record it, or is not
            // Claude's, signs in the way that sends no key.
            config.auth = if engine == Engine::CLAUDE {
                auth.unwrap_or_default()
            } else {
                octet_core::Auth::default()
            };
            if let Some(effort) = resume_into(&mut config, engine, session, model, binary) {
                opening.push('\n');
                opening.push_str(&effort);
            }
            Plan {
                config,
                keep_app: false,
                pause: Some("resume"),
                notes: Vec::new(),
                opening: Some(opening),
                warning,
                carry_conversation: false,
            }
        }
        Exit::New => {
            config.resume = None;
            config.fork = false;
            Plan {
                config,
                keep_app: false,
                pause: None,
                notes: Vec::new(),
                opening: None,
                warning: None,
                carry_conversation: false,
            }
        }
        Exit::Reconnect => {
            if resume.is_some() {
                config.resume = resume;
            }
            let note = reconnect_notice(config.resume.is_some(), ended.journal);
            kept(config, Some("reconnect"), vec![note])
        }
    })
}

/// The sign-in the user stored as Claude's default: a subscription when
/// there is no data directory.
///
/// # Errors
///
/// When the settings cannot be read or are not valid: a note naming the
/// file's path, never its contents. That is never a quiet subscription.
pub(crate) fn stored_sign_in(data_dir: Option<&Path>) -> Result<octet_core::Auth, String> {
    let Some(dir) = data_dir else {
        return Ok(octet_core::Auth::default());
    };
    octet_core::auth::settings::load(dir)
        .map(|settings| settings.claude_auth)
        .map_err(|_| unknown_sign_in(dir))
}

/// What is said when Claude's stored default cannot be read from `data_dir`.
pub(crate) fn unknown_sign_in(data_dir: &Path) -> String {
    format!(
        "Claude's default sign-in is unknown: {} cannot be read or is not valid. \
         Fix or remove it to use Claude",
        data_dir.join(octet_core::auth::settings::FILE).display()
    )
}

/// Why a switch from `current` to `target` cannot happen now: going to
/// Claude from another provider takes the stored default, which must be
/// readable. `None` when nothing stands in the way.
pub(crate) fn switch_refusal(
    current: Engine,
    target: Engine,
    data_dir: Option<&Path>,
) -> Option<String> {
    (target == Engine::CLAUDE && current != Engine::CLAUDE)
        .then(|| stored_sign_in(data_dir).err())
        .flatten()
}

/// What a switch to another provider says about the mode it asks for, which
/// the provider confirms (or not) once it is ready.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartMode {
    /// Full access: shown as a warning, since nothing asks any more.
    Warning(String),
    /// Any other mode, and whether it is not the one the user last chose.
    Note(String),
}

/// How `engine`, starting in `mode` (carried from the last provider), says
/// so; `chosen` is the mode the user last chose, which the last provider
/// may have refused.
pub(crate) fn provider_mode(engine: Engine, mode: Mode, chosen: Mode) -> StartMode {
    let title = engine.title();
    if mode == Mode::FullAccess {
        return StartMode::Warning(format!(
            "Full access carried to {title}: no permission checks. /mode ask to turn them on"
        ));
    }
    // A request: the provider confirms the mode it takes once it is ready.
    let mode = mode.label();
    StartMode::Note(if chosen.label() == mode {
        format!("Asking {title} for {mode}")
    } else {
        let chosen = chosen.label();
        format!(
            "Asking {title} for {mode}, not {chosen} as you last chose. /mode {chosen} to ask for it again"
        )
    })
}

/// Points `config` at vendor session `session` of `engine` for `/resume`:
/// a resume, never a fork, with an effort the provider takes. The notice
/// when the effort was dropped.
pub(crate) fn resume_into(
    config: &mut Config,
    engine: Engine,
    session: String,
    model: Option<String>,
    binary: PathBuf,
) -> Option<String> {
    let before = config.effort.take();
    config.effort = before
        .clone()
        .filter(|level| engine.check_effort(level).is_ok());
    let notice = dropped_effort(before.as_deref(), engine, config.effort.as_deref());
    config.engine = engine;
    config.binary = binary;
    config.model = model;
    config.resume = Some(session);
    config.fork = false;
    notice
}

/// The notice when a switch to `engine` dropped effort `before`.
pub(crate) fn dropped_effort(
    before: Option<&str>,
    engine: Engine,
    after: Option<&str>,
) -> Option<String> {
    match (before, after) {
        (Some(level), None) => Some(format!(
            "{} does not take effort {level}; using its default",
            engine.title()
        )),
        _ => None,
    }
}

/// A fork happens once: when the vendor has named the new session, later
/// reconnects resume it. Until then (Claude names a fork with its first
/// turn) the next connection forks again, so the original stays untouched.
pub(crate) fn settle_fork(config: &mut Config, session: &str) {
    if !session.is_empty() && config.resume.as_deref() != Some(session) {
        config.fork = false;
    }
}

/// The vendor session a reconnect resumes, once there is one.
fn resume_id(session: &str, engine: Engine) -> Option<String> {
    (!session.is_empty() && engine.is_vendor()).then(|| session.to_owned())
}

/// The retained screen spans two journals after a reconnect; say where the
/// earlier part is, because /export and /session cover only the new one.
pub(crate) fn reconnect_notice(resumed: bool, previous: &Path) -> String {
    format!(
        "{} Earlier messages stay visible. Previous journal: {}",
        if resumed {
            "Reconnecting to the same vendor session."
        } else {
            "Reconnecting. No vendor session ID yet, so the vendor starts fresh."
        },
        previous.display()
    )
}

/// Says that the mode goes from `from` to `mode` by a reconnect, and whether
/// that `resumes` the vendor session or starts over.
pub(crate) fn mode_notice(from: Mode, mode: Mode, engine: Engine, resumes: bool) -> String {
    let change = if mode == Mode::FullAccess {
        "Full access: the agent can run any command and edit any file without asking.".to_owned()
    } else if from == Mode::FullAccess {
        format!("Leaving full access for {}.", mode.label())
    } else {
        format!("Mode → {}.", mode.label())
    };
    let next = if engine.offline() {
        "Restarting the offline demo…"
    } else if resumes {
        "Reconnecting to the same session…"
    } else {
        "Starting a new session (no session ID yet)…"
    };
    format!("{change} {next}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use octet_core::model::Selection;

    fn codex() -> Config {
        let mut config = Config::new(Engine::CODEX, "codex", "/tmp");
        config.effort = Some("minimal".into());
        config
    }
    fn ended(session: &str) -> Ended<'_> {
        Ended {
            session,
            journal: Path::new("/j/old.jsonl"),
            mode: Mode::Auto,
            chosen: Mode::Auto,
            effort: Some("minimal".into()),
        }
    }
    fn plan_for(exit: Exit, config: &Config, session: &str) -> Plan {
        plan(exit, config, &ended(session), &mut HashMap::new()).unwrap()
    }
    /// The plan for a switch to `provider`'s default model after a session
    /// that ended in `mode`, the user having last chosen `chosen`.
    fn switch_in(provider: Engine, mode: Mode, chosen: Mode) -> Plan {
        let ended = Ended {
            mode,
            chosen,
            ..ended("t-1")
        };
        let exit = Exit::Model(Selection {
            provider,
            model: None,
        });
        plan(exit, &codex(), &ended, &mut HashMap::new()).unwrap()
    }

    #[test]
    fn another_model_after_a_resume_that_did_not_open_resumes_the_same_session() {
        // `/resume N` was refused its model before opencode named the
        // session: the hint's `/model opencode <model>` must resume it.
        let mut config = Config::new(Engine::OPENCODE, "opencode", "/tmp");
        config.resume = Some("ses-1".into());
        config.model = Some("opencode/gone-free".into());
        let exit = Exit::Model(Selection {
            provider: Engine::OPENCODE,
            model: Some("opencode/glm-5.3-flash-free".into()),
        });
        let next = plan_for(exit, &config, "").config;
        assert_eq!(next.resume.as_deref(), Some("ses-1"));
        assert_eq!(next.model.as_deref(), Some("opencode/glm-5.3-flash-free"));
    }

    #[test]
    fn another_mode_after_a_resume_that_did_not_open_says_it_resumes() {
        // An opencode 2.x session refused in `ask`, before it was named.
        let mut config = Config::new(Engine::OPENCODE, "opencode", "/tmp");
        config.resume = Some("ses-1".into());
        let plan = plan_for(Exit::Mode(Mode::Auto), &config, "");
        assert_eq!(plan.config.resume.as_deref(), Some("ses-1"));
        assert_eq!(
            plan.notes,
            ["Mode → auto. Reconnecting to the same session…"]
        );
        // With nothing to resume it does start over.
        config.resume = None;
        let plan = plan_for(Exit::Mode(Mode::Auto), &config, "");
        assert_eq!(plan.config.resume, None);
        assert_eq!(
            plan.notes,
            ["Mode → auto. Starting a new session (no session ID yet)…"]
        );
    }

    #[test]
    fn full_access_carried_to_another_provider_is_a_warning() {
        let plan = switch_in(Engine::CLAUDE, Mode::FullAccess, Mode::FullAccess);
        assert_eq!(plan.config.mode, Mode::FullAccess);
        assert_eq!(
            plan.warning.as_deref(),
            Some("Full access carried to Claude: no permission checks. /mode ask to turn them on")
        );
        // The same provider's model change is no provider switch.
        let same = switch_in(Engine::CODEX, Mode::FullAccess, Mode::FullAccess);
        assert_eq!(same.warning, None);
        assert!(
            !same.notes.iter().any(|n| n.starts_with("Asking")),
            "{:?}",
            same.notes
        );
    }

    #[test]
    fn another_provider_names_the_mode_it_is_asked_for() {
        // The provider has not confirmed it yet (Claude may report ask).
        let plan = switch_in(Engine::OPENCODE, Mode::Auto, Mode::Auto);
        assert_eq!(plan.warning, None);
        assert_eq!(
            plan.notes.last().map(String::as_str),
            Some("Asking opencode for auto")
        );
    }

    #[test]
    fn a_mode_the_last_provider_did_not_take_is_named_at_the_next_switch() {
        // The user chose auto; Claude reported ask, and ask carries on.
        let plan = switch_in(Engine::OPENCODE, Mode::Ask, Mode::Auto);
        assert_eq!(plan.config.mode, Mode::Ask);
        assert_eq!(
            plan.notes.last().map(String::as_str),
            Some(
                "Asking opencode for ask, not auto as you last chose. /mode auto to ask for it again"
            )
        );
    }

    #[test]
    fn resuming_another_providers_session_names_its_mode() {
        let ended = Ended {
            mode: Mode::FullAccess,
            chosen: Mode::FullAccess,
            ..ended("t-1")
        };
        let exit = Exit::Resume {
            engine: Engine::CLAUDE,
            session: "c-1".into(),
            model: None,
            auth: None,
        };
        let other = plan(exit, &codex(), &ended, &mut HashMap::new()).unwrap();
        let warning = other.warning.unwrap_or_default();
        assert!(
            warning.starts_with("Full access carried to Claude"),
            "{warning}"
        );
        let same = Exit::Resume {
            engine: Engine::CODEX,
            session: "t-0".into(),
            model: None,
            auth: None,
        };
        let same = plan(same, &codex(), &ended, &mut HashMap::new()).unwrap();
        assert_eq!(same.warning, None);
    }

    #[test]
    fn the_old_session_stops_in_the_background_only_when_nothing_resumes_it() {
        let to = |provider| {
            Exit::Model(Selection {
                provider,
                model: None,
            })
        };
        assert!(plan_for(to(Engine::CLAUDE), &codex(), "t-1").stop_in_background());
        assert!(plan_for(Exit::New, &codex(), "t-1").stop_in_background());
        let resume = Exit::Resume {
            engine: Engine::CLAUDE,
            session: "c-1".into(),
            model: None,
            auth: None,
        };
        // A fresh Claude session has no ID until its first turn: nothing to resume.
        assert!(plan_for(Exit::Reconnect, &codex(), "").stop_in_background());
        // A fork of a resumed session not yet named still opens the original.
        let mut resumed = codex();
        resumed.resume = Some("t-0".into());
        assert!(!plan_for(Exit::Fork, &resumed, "").stop_in_background());
        for exit in [
            to(Engine::CODEX),
            Exit::Reconnect,
            Exit::Fork,
            Exit::Mode(Mode::FullAccess),
            Exit::Effort(Some("high".into())),
            resume,
        ] {
            assert!(!plan_for(exit, &codex(), "t-1").stop_in_background());
        }
    }
    #[test]
    fn a_cross_provider_switch_carries_the_conversation() {
        let to = |provider| {
            Exit::Model(Selection {
                provider,
                model: None,
            })
        };
        let switched = plan_for(to(Engine::CLAUDE), &codex(), "t-1");
        assert!(switched.carry_conversation);
        assert!(
            !switched.notes.iter().any(|note| note.contains("not sent")),
            "{:?}",
            switched.notes
        );
        assert!(!plan_for(to(Engine::CODEX), &codex(), "t-1").carry_conversation);
        let resume = Exit::Resume {
            engine: Engine::CLAUDE,
            session: "c-1".into(),
            model: None,
            auth: None,
        };
        for exit in [
            Exit::New,
            Exit::Reconnect,
            Exit::Fork,
            Exit::Mode(Mode::FullAccess),
            Exit::Effort(Some("high".into())),
            resume,
        ] {
            assert!(!plan_for(exit, &codex(), "t-1").carry_conversation);
        }
    }
    #[test]
    fn quit_has_no_plan() {
        assert!(plan(Exit::Quit, &codex(), &ended("t-1"), &mut HashMap::new()).is_none());
    }

    #[test]
    fn reconnect_keeps_opencodes_model_and_takes_the_headers_mode() {
        // The way out of a mode opencode left unknown: `/reconnect` resumes
        // the session with its model, and its handshake sets the header's
        // mode.
        let mut opencode = Config::new(Engine::OPENCODE, "opencode", "/tmp");
        opencode.model = Some("opencode/deepseek-v4.1-flash-free".into());
        let plan = plan_for(Exit::Reconnect, &opencode, "ses-1");
        assert_eq!(plan.config.engine, Engine::OPENCODE);
        assert_eq!(
            plan.config.model.as_deref(),
            Some("opencode/deepseek-v4.1-flash-free")
        );
        assert_eq!(plan.config.mode, Mode::Auto);
        assert_eq!(plan.config.resume.as_deref(), Some("ses-1"));
    }

    #[test]
    fn model_opencode_reconnects_in_the_headers_mode() {
        // The way out of a mode opencode left unknown: `/model opencode`
        // resumes the session and its handshake sets the header's mode.
        let opencode = Config::new(Engine::OPENCODE, "opencode", "/tmp");
        let plan = plan_for(
            Exit::Model(Selection {
                provider: Engine::OPENCODE,
                model: None,
            }),
            &opencode,
            "ses-1",
        );
        assert_eq!(plan.config.engine, Engine::OPENCODE);
        assert_eq!(plan.config.mode, Mode::Auto);
        assert_eq!(plan.config.resume.as_deref(), Some("ses-1"));
    }

    #[test]
    fn every_plan_carries_the_confirmed_mode_and_effort() {
        let plan = plan_for(
            Exit::Reconnect,
            &Config::new(Engine::CODEX, "codex", "/tmp"),
            "t-1",
        );
        assert_eq!(plan.config.mode, Mode::Auto);
        assert_eq!(plan.config.effort.as_deref(), Some("minimal"));
    }

    #[test]
    fn reconnect_resumes_a_named_session_and_keeps_the_view() {
        let plan = plan_for(Exit::Reconnect, &codex(), "t-1");
        assert_eq!(plan.config.resume.as_deref(), Some("t-1"));
        assert!(plan.keep_app);
        assert_eq!(plan.pause, Some("reconnect"));
        assert!(plan.notes[0].starts_with("Reconnecting to the same vendor session."));
        let fresh = plan_for(Exit::Reconnect, &codex(), "");
        assert_eq!(fresh.config.resume, None);
    }

    #[test]
    fn new_starts_fresh_without_a_fork() {
        let mut config = codex();
        config.resume = Some("t-1".into());
        config.fork = true;
        let plan = plan_for(Exit::New, &config, "");
        assert_eq!(plan.config.resume, None);
        assert!(!plan.config.fork);
        assert!(!plan.keep_app);
        assert_eq!(plan.pause, None);
    }

    #[test]
    fn a_mode_change_resumes_the_session() {
        let plan = plan_for(Exit::Mode(Mode::FullAccess), &codex(), "t-1");
        assert_eq!(plan.config.mode, Mode::FullAccess);
        assert_eq!(plan.config.resume.as_deref(), Some("t-1"));
        assert!(plan.notes[0].starts_with("Full access:"));
    }

    #[test]
    fn an_effort_change_resumes_with_the_new_level() {
        let plan = plan_for(Exit::Effort(Some("max".into())), &codex(), "t-1");
        assert_eq!(plan.config.effort.as_deref(), Some("max"));
        assert_eq!(plan.config.resume.as_deref(), Some("t-1"));
    }

    fn claude(auth: octet_core::Auth) -> Config {
        let mut config = Config::new(Engine::CLAUDE, "claude", "/tmp");
        config.auth = auth;
        config
    }
    #[test]
    fn auth_switch_reconnects_the_same_session() {
        use octet_core::Auth;
        let plan = plan_for(Exit::Auth(Auth::Key), &claude(Auth::Subscription), "c-1");
        assert_eq!(plan.config.auth, Auth::Key);
        assert_eq!(plan.config.resume.as_deref(), Some("c-1"));
        assert!(plan.keep_app);
        assert_eq!(plan.pause, Some("sign-in change"));
        assert_eq!(
            plan.notes,
            ["Claude sign-in → key. Reconnecting to the same session…"]
        );
        // The vendor session is resumed, so no CLI may still be writing it.
        assert!(!plan.stop_in_background());
        // A session with no ID yet starts over.
        let fresh = plan_for(Exit::Auth(Auth::Subscription), &claude(Auth::Key), "");
        assert_eq!(fresh.config.auth, Auth::Subscription);
        assert_eq!(fresh.config.resume, None);
    }

    #[test]
    fn every_same_session_reconnect_keeps_the_sign_in() {
        use octet_core::Auth;
        let config = claude(Auth::Key);
        for exit in [
            Exit::Reconnect,
            Exit::Fork,
            Exit::New,
            Exit::Mode(Mode::FullAccess),
            Exit::Effort(Some("high".into())),
            Exit::Model(Selection {
                provider: Engine::CLAUDE,
                model: Some("opus".into()),
            }),
        ] {
            assert_eq!(plan_for(exit, &config, "c-1").config.auth, Auth::Key);
        }
    }

    #[test]
    fn resume_takes_the_journaled_auth() {
        use octet_core::Auth;
        let resume = |engine, auth| Exit::Resume {
            engine,
            session: "s-1".into(),
            model: None,
            auth,
        };
        let from = claude(Auth::Subscription);
        let key = plan_for(resume(Engine::CLAUDE, Some(Auth::Key)), &from, "c-0");
        assert_eq!(key.config.auth, Auth::Key);
        // A session whose sign-in is not known was a subscription's.
        let held = claude(Auth::Key);
        let unknown = plan_for(resume(Engine::CLAUDE, None), &held, "c-0");
        assert_eq!(unknown.config.auth, Auth::Subscription);
        // A session of another provider has no key to carry.
        let other = plan_for(resume(Engine::CODEX, Some(Auth::Key)), &held, "c-0");
        assert_eq!(other.config.auth, Auth::Subscription);
    }

    #[test]
    fn a_switch_to_claude_takes_the_stored_default_sign_in() {
        use octet_core::{Auth, auth::settings};
        let dir = octet_testkit::TempDir::new("octet-tui-switch-auth");
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut stored = settings::Settings::default();
        stored.claude_auth = Auth::Key;
        settings::save(dir.path(), &stored).unwrap();
        let to_claude = || {
            Exit::Model(Selection {
                provider: Engine::CLAUDE,
                model: None,
            })
        };
        // From another provider: the stored default, not the carried value.
        let mut from = codex();
        from.data_dir = Some(dir.path().to_owned());
        assert_eq!(from.auth, Auth::Subscription);
        assert_eq!(plan_for(to_claude(), &from, "t-1").config.auth, Auth::Key);
        // Within Claude: the session's own.
        let mut within = claude(Auth::Subscription);
        within.data_dir = Some(dir.path().to_owned());
        let plan = plan_for(to_claude(), &within, "c-1");
        assert_eq!(plan.config.auth, Auth::Subscription);
        // No settings file at all is the default: a subscription.
        let mut broken = codex();
        broken.auth = Auth::Key;
        broken.data_dir = Some(dir.path().join("missing"));
        assert_eq!(
            plan_for(to_claude(), &broken, "t-1").config.auth,
            Auth::Subscription
        );
        std::fs::write(dir.path().join(settings::FILE), "{ not json").unwrap();
        let mut garbled = codex();
        garbled.auth = Auth::Key;
        garbled.data_dir = Some(dir.path().to_owned());
        // Settings that cannot be read are never a quiet subscription: the
        // switch is refused and the session reconnects where it was.
        let refused = plan_for(to_claude(), &garbled, "t-1");
        assert_eq!(refused.config.engine, Engine::CODEX);
        assert_eq!(refused.config.resume.as_deref(), Some("t-1"));
        assert_eq!(
            refused.notes,
            [unknown_sign_in(dir.path())],
            "the note names the file"
        );
        assert!(refused.notes[0].contains(&dir.path().join("settings.json").display().to_string()));
        assert!(!refused.notes[0].contains("not json"), "never its contents");
        garbled.data_dir = None;
        assert_eq!(
            plan_for(to_claude(), &garbled, "t-1").config.auth,
            Auth::Subscription
        );
    }

    #[test]
    fn a_fork_opens_the_session_as_a_fork() {
        let plan = plan_for(Exit::Fork, &codex(), "t-1");
        assert_eq!(plan.config.resume.as_deref(), Some("t-1"));
        assert!(plan.config.fork);
        assert_eq!(plan.notes, ["Forking from t-1…"]);
    }

    #[test]
    fn a_model_switch_to_claude_drops_an_effort_it_does_not_take() {
        let selection = Selection {
            provider: Engine::CLAUDE,
            model: Some("opus".into()),
        };
        let mut binaries = HashMap::new();
        let plan = plan(
            Exit::Model(selection),
            &codex(),
            &ended("t-1"),
            &mut binaries,
        )
        .unwrap();
        assert_eq!(plan.config.engine, Engine::CLAUDE);
        assert_eq!(plan.config.effort, None);
        assert_eq!(
            plan.notes[0],
            "Claude does not take effort minimal; using its default"
        );
        assert!(plan.notes[1].starts_with("Model → claude / opus. New provider context"));
        assert!(binaries.contains_key(&Engine::CLAUDE));
    }

    #[test]
    fn resume_opens_a_fresh_view_and_never_forks() {
        let mut config = codex();
        config.resume = Some("original".into());
        config.fork = true;
        let exit = Exit::Resume {
            engine: Engine::CLAUDE,
            session: "c-1".into(),
            model: None,
            auth: None,
        };
        // The fork was never named, so it would otherwise stay pending.
        let plan = plan_for(exit, &config, "");
        assert_eq!(plan.config.resume.as_deref(), Some("c-1"));
        assert!(!plan.config.fork);
        assert!(!plan.keep_app);
        let opening = plan.opening.unwrap();
        assert!(
            opening.starts_with("Resumed claude session c-1."),
            "{opening}"
        );
        assert!(opening.ends_with("Claude does not take effort minimal; using its default"));
    }
    #[test]
    fn a_fork_stays_pending_until_the_vendor_names_it() {
        let mut config = Config::new(Engine::CLAUDE, "claude", "/tmp");
        config.resume = Some("original".into());
        config.fork = true;
        settle_fork(&mut config, "");
        assert!(config.fork);
        settle_fork(&mut config, "original");
        assert!(config.fork);
        settle_fork(&mut config, "forked");
        assert!(!config.fork);
    }
    #[test]
    fn resume_opens_the_session_without_forking_and_with_an_effort_it_takes() {
        let mut config = Config::new(Engine::CODEX, "codex", "/tmp");
        // A fork Codex had not named yet must not turn the resume into a fork.
        config.resume = Some("original".into());
        config.fork = true;
        config.effort = Some("minimal".into());
        let notice = resume_into(
            &mut config,
            Engine::CLAUDE,
            "c-1".into(),
            Some("m1".into()),
            "claude".into(),
        );
        assert_eq!(config.engine, Engine::CLAUDE);
        assert_eq!(config.resume.as_deref(), Some("c-1"));
        assert!(!config.fork);
        assert_eq!(config.model.as_deref(), Some("m1"));
        assert_eq!(config.effort, None);
        assert_eq!(
            notice.as_deref(),
            Some("Claude does not take effort minimal; using its default")
        );
        config.effort = Some("high".into());
        assert_eq!(
            resume_into(
                &mut config,
                Engine::CLAUDE,
                "c-2".into(),
                None,
                "claude".into()
            ),
            None
        );
        assert_eq!(config.effort.as_deref(), Some("high"));
    }
    #[test]
    fn a_dropped_effort_is_named() {
        assert_eq!(
            dropped_effort(Some("minimal"), Engine::CLAUDE, None).as_deref(),
            Some("Claude does not take effort minimal; using its default")
        );
        assert_eq!(
            dropped_effort(Some("high"), Engine::CLAUDE, Some("high")),
            None
        );
        assert_eq!(dropped_effort(None, Engine::CLAUDE, None), None);
    }
}
