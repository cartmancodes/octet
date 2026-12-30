//! Model names remain vendor-owned; no stale hard-coded model catalog.
use crate::{Auth, Config, Engine, SelectionError, catalog::Catalogs};
use std::path::PathBuf;
#[derive(Debug, Clone, PartialEq, Eq)]
/// A `/model` choice: which provider, and which of its models.
pub struct Selection {
    /// A vendor (Claude, Codex or opencode); `parse` never yields `Demo`.
    pub provider: Engine,
    /// The model name; `None` uses the provider's default.
    pub model: Option<String>,
}
impl Selection {
    /// Parses a `/model` argument; a bare model name keeps the `current`
    /// provider. `PROVIDER/NAME` is the provider and `NAME`, except for a
    /// provider whose IDs carry its own name (opencode's
    /// `opencode/glm-5.3-flash-free`), which keeps the whole string.
    ///
    /// ```
    /// use octet_core::{model::Selection, Engine};
    ///
    /// let both = Selection::parse("claude sonnet", Engine::CODEX).unwrap();
    /// assert_eq!(both, Selection::parse("claude/sonnet", Engine::CODEX).unwrap());
    /// assert_eq!(Selection::parse("codex", Engine::CLAUDE).unwrap().model, None);
    /// ```
    /// # Errors
    ///
    /// Fails for empty or malformed input, the demo engine, or an invalid
    /// model name.
    pub fn parse(input: &str, current: Engine) -> Result<Self, SelectionError> {
        let vendor = |name: &str| Engine::parse(name).filter(|engine| engine.is_vendor());
        let parts: Vec<_> = input.split_whitespace().collect();
        let (provider, model) = match parts.as_slice() {
            [] => return Err(SelectionError::Empty),
            [name] => match vendor(name) {
                Some(engine) => (engine, "default"),
                None => name
                    .split_once('/')
                    .and_then(|(prefix, model)| {
                        let engine = vendor(prefix)?;
                        // A provider whose IDs start with its own name keeps
                        // the whole string (an empty model still fails below).
                        let keeps = engine.provider().ids_carry_name && !model.is_empty();
                        Some((engine, if keeps { *name } else { model }))
                    })
                    .unwrap_or((current, *name)),
            },
            [name, model] => match vendor(name) {
                Some(engine) => (engine, *model),
                None => return Err(SelectionError::Syntax),
            },
            _ => return Err(SelectionError::Syntax),
        };
        if !provider.is_vendor() {
            return Err(SelectionError::Demo);
        }
        if !valid_model(model) {
            return Err(SelectionError::InvalidModel);
        }
        Ok(Self {
            provider,
            model: (model != "default").then(|| model.into()),
        })
    }
    /// The configuration for the next connection: the same provider resumes
    /// `session` and keeps its binary; another provider starts fresh.
    pub fn configure(&self, current: &Config, session: &str, binary: Option<PathBuf>) -> Config {
        let same = self.provider == current.engine;
        Config {
            mode: current.mode,
            approval_timeout: current.approval_timeout,
            // A level the new provider does not take falls back to its default.
            effort: current
                .effort
                .clone()
                .filter(|level| self.provider.check_effort(level).is_ok()),
            // A fork the vendor has not named yet stays a fork; resuming
            // the original instead would write into it.
            fork: same && session.is_empty() && current.fork,
            catalog_only: false,
            plugins: current.plugins,
            data_dir: current.data_dir.clone(),
            trust_workspace: current.trust_workspace.clone(),
            auth: current.auth,
            start_notices: Vec::new(),
            // The next connection reads it again.
            opencode: None,
            engine: self.provider,
            model: self.model.clone(),
            cwd: current.cwd.clone(),
            binary: binary.unwrap_or_else(|| {
                if same {
                    current.binary.clone()
                } else {
                    PathBuf::from(self.provider.provider().default_binary)
                }
            }),
            resume: if same {
                if session.is_empty() {
                    current.resume.clone()
                } else {
                    Some(session.into())
                }
            } else {
                None
            },
        }
    }
}
/// Whether `name` can be a model ID, for `/model` and `--model` alike: a
/// vendor identifier (not empty, at most 256 bytes, no control characters)
/// with no whitespace, and not starting with `/`, which is a mistyped
/// command (`/model /bogus-id`), or `-`, which would be an option on
/// Claude's command line. A name outside the vendor's list passes.
#[must_use]
pub fn valid_model(name: &str) -> bool {
    octet_engine::live::valid_identifier(name)
        && !name.starts_with(['/', '-'])
        && !name.chars().any(char::is_whitespace)
}
/// Whether `value` is one plain command-line word: not empty, not starting
/// with `-` (an option to the program given it), and with no whitespace,
/// control character, `;` or `#` (tmux's separator and format character).
/// `--resume` takes only such an ID, and the hub's launcher takes a phone's
/// choices by the same rule.
///
/// ```
/// use octet_core::model::plain_word;
///
/// assert!(plain_word("3ef6ef72-6d3c-4b0e-9d2a-0a1b2c3d4e5f"));
/// assert!(!plain_word("-v"));
/// assert!(!plain_word("a;b"));
/// ```
#[must_use]
pub fn plain_word(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ';' || c == '#')
}
/// Where `/model`'s name was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The provider was named: `/model codex X`, `codex/X`, `/model claude`.
    Named,
    /// In the chosen provider's list.
    Listed,
    /// By a leading word its listed IDs share (`gpt` for `gpt-5.5`).
    Prefix(String),
    /// Nowhere else: the current provider (and always for `default`).
    Current,
}

/// A `/model` argument resolved against every provider's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The provider and model.
    pub selection: Selection,
    /// Where the name was found.
    pub found: Found,
}

impl Selection {
    /// Resolves a `/model` argument. A bare name goes to the provider whose
    /// list holds it (`current` first), else to the one whose listed IDs
    /// share its leading word, else to the one listing it as `sub/NAME`
    /// (with that full ID), else to `current`; a provider that lists other
    /// providers' own models (Antigravity, a carrier) yields to the one they
    /// belong to unless it is `current`; `default` and the explicit
    /// forms (`PROVIDER [NAME]`, `PROVIDER/NAME`) resolve as `parse` does.
    /// A carrier that is not `current` wins a name by its leading word only
    /// for a word of its own models (`gemini`, not `claude`), and never over
    /// a `sub/NAME` in `current`'s list. Claude's list is the one for `auth`:
    /// the sign-in a session on Claude would have.
    ///
    /// # Errors
    ///
    /// As `parse`; and a bare name in several providers' lists, none of
    /// them `current`, or the `sub/NAME` of several, is ambiguous.
    pub fn resolve(
        input: &str,
        current: Engine,
        catalogs: &Catalogs,
        auth: Auth,
    ) -> Result<Resolved, SelectionError> {
        let named = |word: &str| Engine::parse(word).is_some_and(Engine::is_vendor);
        let words: Vec<&str> = input.split_whitespace().collect();
        let bare = match words.as_slice() {
            [word]
                if !named(word)
                    && word
                        .split_once('/')
                        .is_none_or(|(prefix, _)| !named(prefix)) =>
            {
                *word
            }
            _ => {
                return Self::parse(input, current).map(|selection| Resolved {
                    selection,
                    found: Found::Named,
                });
            }
        };
        let owners = set_aside_carriers(catalogs.owners(bare, auth), current);
        let suffixed = catalogs.suffix_owners(bare, auth);
        let word = bare.split_once('-').map_or("", |(word, _)| word);
        // A carrier other than `current` does not win over `current`'s own
        // `sub/NAME` (`anthropic/claude-sonnet-4-6` on opencode).
        let current_suffix = suffixed
            .iter()
            .find(|(engine, _)| *engine == current)
            .map(|(_, id)| id.clone());
        let carried = |owner: Engine| owner != current && owner.carries_others_models();
        let (provider, found) = if bare == "default" {
            (current, Found::Current)
        } else if owners.contains(&current) {
            (current, Found::Listed)
        } else if let ([owner], Some(id)) = (owners.as_slice(), &current_suffix)
            && carried(*owner)
        {
            return Self::parse(&format!("{current} {id}"), current).map(|selection| Resolved {
                selection,
                found: Found::Listed,
            });
        } else if let [owner] = owners.as_slice() {
            (*owner, Found::Listed)
        } else if !owners.is_empty() {
            return Err(ambiguous(bare, &owners));
        } else if let [owner] =
            set_aside_carriers(catalogs.prefix_owners(bare, auth), current).as_slice()
            && !(carried(*owner)
                && (current_suffix.is_some() || !owner.own_model_words().contains(&word)))
        {
            (*owner, Found::Prefix(word.to_owned()))
        } else if let [(owner, id)] = suffixed.as_slice() {
            let selection = Self::parse(&format!("{owner} {id}"), current)?;
            return Ok(Resolved {
                selection,
                found: Found::Listed,
            });
        } else if let suffixed @ [_, ..] = suffixed.as_slice() {
            let mut owners: Vec<Engine> = suffixed.iter().map(|(engine, _)| *engine).collect();
            owners.dedup();
            // `/model <provider> NAME` cannot pick between two IDs in one
            // list: name the IDs to type instead.
            return Err(if owners.len() < suffixed.len() {
                ambiguous_ids(bare, suffixed)
            } else {
                ambiguous(bare, &owners)
            });
        } else {
            (current, Found::Current)
        };
        if !provider.is_vendor() {
            // The demo has no models of its own: point to a real provider.
            return Err(SelectionError::Demo);
        }
        let selection = Self::parse(&format!("{provider} {bare}"), current)?;
        Ok(Resolved { selection, found })
    }
}

/// `owners` of a name, less the providers that list other providers' own
/// models (Antigravity) when `current` is not among them and one that does
/// not remains: such a name goes to the provider it belongs to.
fn set_aside_carriers(owners: Vec<Engine>, current: Engine) -> Vec<Engine> {
    if owners.len() < 2 || owners.contains(&current) {
        return owners;
    }
    let own: Vec<Engine> = owners
        .iter()
        .copied()
        .filter(|engine| !engine.carries_others_models())
        .collect();
    if own.is_empty() { owners } else { own }
}

/// The refusal for a name several other providers list.
fn ambiguous(name: &str, owners: &[Engine]) -> SelectionError {
    SelectionError::Ambiguous {
        name: name.to_owned(),
        providers: owners
            .iter()
            .map(|engine| engine.as_str())
            .collect::<Vec<_>>()
            .join(" and "),
    }
}

/// The refusal for a name that is the `sub/NAME` of several IDs, some in
/// the same provider's list: each list's IDs, grouped as `suffixed` is
/// (by provider), and the first ID as the one to type.
fn ambiguous_ids(name: &str, suffixed: &[(Engine, String)]) -> SelectionError {
    let mut groups: Vec<(Engine, Vec<&str>)> = Vec::new();
    for (engine, id) in suffixed {
        match groups.last_mut() {
            Some((last, ids)) if last == engine => ids.push(id),
            _ => groups.push((*engine, vec![id])),
        }
    }
    let listed = groups
        .iter()
        .map(|(engine, ids)| format!("{engine}'s list as {}", ids.join(" and ")))
        .collect::<Vec<_>>()
        .join(", and in ");
    SelectionError::AmbiguousIds {
        name: name.to_owned(),
        listed,
        first: suffixed
            .first()
            .map(|(_, id)| id.clone())
            .unwrap_or_default(),
    }
}

/// The providers `/model` can select, from the provider table: every vendor,
/// not the offline demo.
pub fn vendor_names() -> Vec<&'static str> {
    Engine::ALL
        .iter()
        .filter(|engine| engine.is_vendor())
        .map(|engine| engine.as_str())
        .collect()
}

/// Every engine's name, as "a, b or c", for the CLI's usage error.
pub fn engine_choices() -> String {
    let names: Vec<&str> = Engine::ALL.iter().map(|engine| engine.as_str()).collect();
    or_list(&names)
}

/// "a, b or c".
fn or_list<S: AsRef<str>>(items: &[S]) -> String {
    match items {
        [] => String::new(),
        [only] => only.as_ref().to_owned(),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(AsRef::as_ref).collect();
            format!("{} or {}", rest.join(", "), last.as_ref())
        }
    }
}

/// `/model` with no argument.
pub(crate) fn usage_empty(vendors: &[&str]) -> String {
    let forms: Vec<String> = vendors
        .iter()
        .map(|v| format!("/model {v} <name>"))
        .collect();
    format!(
        "Use /model <name>, {}, or /model <provider> default",
        forms.join(", ")
    )
}

/// `/model` with words that do not form a selection.
pub(crate) fn usage_syntax(vendors: &[&str]) -> String {
    format!("Use /model <name> or /model <{}> <name>", vendors.join("|"))
}

/// `/model` asked of the offline demo.
pub(crate) fn usage_demo(vendors: &[&str]) -> String {
    let forms: Vec<String> = vendors.iter().map(|v| format!("/model {v}")).collect();
    format!(
        "Choose a real provider: {}. Demo has no model.",
        or_list(&forms)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configure_drops_an_effort_the_new_provider_does_not_take() {
        let mut current = Config::new(Engine::CODEX, "codex", "/tmp");
        current.effort = Some("minimal".into());
        let claude = Selection {
            provider: Engine::CLAUDE,
            model: None,
        };
        assert_eq!(claude.configure(&current, "t-1", None).effort, None);
        current.effort = Some("high".into());
        assert_eq!(
            claude.configure(&current, "t-1", None).effort.as_deref(),
            Some("high")
        );
    }
    #[test]
    fn configure_keeps_a_fork_the_vendor_has_not_named() {
        let mut current = Config::new(Engine::CLAUDE, "claude", "/tmp");
        current.resume = Some("original".into());
        current.fork = true;
        let selection = Selection {
            provider: Engine::CLAUDE,
            model: Some("opus".into()),
        };
        let next = selection.configure(&current, "", None);
        assert_eq!(next.resume.as_deref(), Some("original"));
        assert!(
            next.fork,
            "the fork must not turn into a resume of the original"
        );
        let named = selection.configure(&current, "forked", None);
        assert_eq!(named.resume.as_deref(), Some("forked"));
        assert!(!named.fork);
    }
    #[test]
    fn usage_text_names_every_vendor() {
        let three = ["codex", "claude", "gemini"];
        assert_eq!(or_list(&["a"]), "a");
        assert_eq!(or_list(&["a", "b", "c"]), "a, b or c");
        assert_eq!(
            usage_empty(&three),
            "Use /model <name>, /model codex <name>, /model claude <name>, /model gemini <name>, or /model <provider> default"
        );
        assert_eq!(
            usage_syntax(&three),
            "Use /model <name> or /model <codex|claude|gemini> <name>"
        );
        assert_eq!(
            usage_demo(&three),
            "Choose a real provider: /model codex, /model claude or /model gemini. Demo has no model."
        );
        assert_eq!(
            vendor_names(),
            ["codex", "claude", "opencode", "antigravity"]
        );
    }
    fn config() -> Config {
        Config {
            model: Some("old".into()),
            resume: Some("old-thread".into()),
            mode: crate::Mode::Auto,
            ..Config::new(Engine::CODEX, "/custom/codex", "/workspace")
        }
    }
    #[test]
    fn configure_carries_approval_timeout() {
        let current = Config {
            approval_timeout: std::time::Duration::from_secs(300),
            ..config()
        };
        let next = Selection::parse("claude example", Engine::CODEX)
            .unwrap()
            .configure(&current, "thread", None);
        assert_eq!(next.approval_timeout, std::time::Duration::from_secs(300));
    }
    #[test]
    fn configure_keeps_the_data_directory_and_the_trust_flag() {
        let current = Config {
            data_dir: Some("/d".into()),
            trust_workspace: Some(crate::TrustedAtStart::capture(std::path::Path::new(
                "/nonexistent",
            ))),
            ..config()
        };
        for selection in ["new-model", "claude example"] {
            let next = Selection::parse(selection, Engine::CODEX)
                .unwrap()
                .configure(&current, "thread", None);
            assert_eq!(next.data_dir, Some(PathBuf::from("/d")), "{selection}");
            assert_eq!(next.trust_workspace, current.trust_workspace, "{selection}");
        }
    }
    #[test]
    fn configure_carries_mode() {
        let selection = Selection::parse("claude example", Engine::CODEX).unwrap();
        assert_eq!(
            selection.configure(&config(), "thread", None).mode,
            crate::Mode::Auto
        );
    }
    #[test]
    fn parses_provider_model_forms_without_restricting_vendor_names() {
        assert_eq!(
            Selection::parse("claude example-model", Engine::CODEX).unwrap(),
            Selection::parse("claude/example-model", Engine::CODEX).unwrap()
        );
        assert_eq!(
            Selection::parse("codex", Engine::CLAUDE).unwrap().model,
            None
        );
        assert_eq!(
            Selection::parse("custom/name", Engine::CODEX)
                .unwrap()
                .model
                .as_deref(),
            Some("custom/name")
        );
        for bad in ["", "claude/", "other model", "claude model extra"] {
            assert!(Selection::parse(bad, Engine::CODEX).is_err());
        }
        assert!(Selection::parse("example", Engine::DEMO).is_err());
    }
    #[test]
    fn a_text_that_cannot_be_a_model_id_is_refused() {
        // A mistyped command, whitespace or a control character is never a
        // model ID, in any form `/model` takes and on the command line.
        for bad in [
            "/bogus-id",
            "claude /bogus-id",
            "codex//x",
            "claude bad\u{7}id",
        ] {
            assert_eq!(
                Selection::parse(bad, Engine::CODEX),
                Err(SelectionError::InvalidModel),
                "{bad:?}"
            );
            assert_eq!(
                Selection::resolve(bad, Engine::CODEX, &lists(), crate::Auth::Subscription),
                Err(SelectionError::InvalidModel),
                "{bad:?}"
            );
        }
        for bad in [
            "/bogus-id",
            "a b",
            "tab\tid",
            "",
            "bell\u{7}",
            "-",
            "-v",
            "--x",
        ] {
            assert!(!valid_model(bad), "{bad:?}");
        }
        for good in [
            "gpt-6-astra",
            "claude-opus-5-5",
            "opencode/glm-5.3-flash-free",
            "openai/gpt-5.5",
        ] {
            assert!(valid_model(good), "{good:?}");
        }
    }
    #[test]
    fn same_provider_retains_context_and_custom_binary() {
        let selected = Selection::parse("new-model", Engine::CODEX)
            .unwrap()
            .configure(&config(), "live-thread", None);
        assert_eq!(selected.resume.as_deref(), Some("live-thread"));
        assert_eq!(selected.binary, PathBuf::from("/custom/codex"));
        assert_eq!(selected.model.as_deref(), Some("new-model"));
    }
    #[test]
    fn changing_provider_cannot_reuse_foreign_session_or_binary() {
        let selected = Selection::parse("claude default", Engine::CODEX)
            .unwrap()
            .configure(&config(), "live-thread", None);
        assert_eq!(selected.resume, None);
        assert_eq!(selected.binary, PathBuf::from("claude"));
        assert_eq!(selected.cwd, PathBuf::from("/workspace"));
    }

    fn lists() -> crate::catalog::Catalogs {
        let mut c = crate::catalog::Catalogs::default();
        let model = |s: &str| crate::ModelInfo {
            selection: s.into(),
            id: Some(s.into()),
            name: s.into(),
            description: String::new(),
        };
        let now = std::time::SystemTime::now();
        c.set(
            Engine::CLAUDE,
            crate::Auth::Subscription,
            vec![
                model("default"),
                model("opus"),
                model("claude-opus-5-5"),
                model("shared"),
            ],
            now,
        );
        c.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            vec![model("gpt-6-astra"), model("gpt-5.6-sol"), model("shared")],
            now,
        );
        c
    }
    fn resolved(input: &str, current: Engine) -> (Engine, Option<String>, Found) {
        let r = Selection::resolve(input, current, &lists(), crate::Auth::Subscription).unwrap();
        (r.selection.provider, r.selection.model, r.found)
    }

    #[test]
    fn a_listed_name_picks_its_provider() {
        assert_eq!(
            resolved("opus", Engine::CODEX),
            (Engine::CLAUDE, Some("opus".into()), Found::Listed)
        );
        assert_eq!(
            resolved("gpt-6-astra", Engine::CLAUDE),
            (Engine::CODEX, Some("gpt-6-astra".into()), Found::Listed)
        );
    }

    #[test]
    fn default_and_unknown_names_stay_with_the_current_provider() {
        assert_eq!(
            resolved("default", Engine::CODEX),
            (Engine::CODEX, None, Found::Current)
        );
        assert_eq!(
            resolved("my-custom", Engine::CLAUDE),
            (Engine::CLAUDE, Some("my-custom".into()), Found::Current)
        );
    }

    #[test]
    fn an_unlisted_name_goes_by_its_learned_prefix() {
        assert_eq!(
            resolved("gpt-5.5", Engine::CLAUDE),
            (
                Engine::CODEX,
                Some("gpt-5.5".into()),
                Found::Prefix("gpt".into())
            )
        );
    }

    #[test]
    fn a_name_in_several_lists_stays_current_or_is_refused() {
        assert_eq!(resolved("shared", Engine::CODEX).0, Engine::CODEX);
        assert_eq!(resolved("shared", Engine::CLAUDE).0, Engine::CLAUDE);
        let mut only_others = lists();
        only_others.set(
            Engine::CLAUDE,
            crate::Auth::Subscription,
            Vec::new(),
            std::time::SystemTime::now(),
        );
        only_others.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            Vec::new(),
            std::time::SystemTime::now(),
        );
        // With no list holding it, it is the current provider's custom name.
        assert_eq!(
            Selection::resolve(
                "shared",
                Engine::CODEX,
                &only_others,
                crate::Auth::Subscription
            )
            .unwrap()
            .found,
            Found::Current
        );
    }

    #[test]
    fn explicit_forms_are_unchanged() {
        for (input, provider, model) in [
            ("codex opus", Engine::CODEX, Some("opus")),
            ("claude/gpt-6-astra", Engine::CLAUDE, Some("gpt-6-astra")),
            ("claude", Engine::CLAUDE, None),
        ] {
            let r = Selection::resolve(input, Engine::CODEX, &lists(), crate::Auth::Subscription)
                .unwrap();
            assert_eq!(
                (r.selection.provider, r.selection.model.as_deref(), r.found),
                (provider, model, Found::Named)
            );
        }
    }

    #[test]
    fn several_other_lists_are_refused_with_a_hint() {
        let error = ambiguous("shared", &[Engine::CLAUDE, Engine::CODEX]);
        assert_eq!(
            error.to_string(),
            "shared is in the claude and codex model lists; choose one: /model <provider> shared"
        );
    }

    #[test]
    fn the_demo_still_points_to_a_real_provider() {
        for name in ["default", "my-model"] {
            assert_eq!(
                Selection::resolve(name, Engine::DEMO, &lists(), crate::Auth::Subscription),
                Err(SelectionError::Demo),
                "{name}"
            );
        }
        // A model a provider lists is that provider's, from the demo too.
        assert_eq!(resolved("opus", Engine::DEMO).0, Engine::CLAUDE);
    }

    /// `lists()` plus an opencode list of `ids`.
    fn with_opencode(ids: &[&str]) -> crate::catalog::Catalogs {
        let mut c = lists();
        let models = ids
            .iter()
            .map(|s| crate::ModelInfo {
                selection: (*s).into(),
                id: Some((*s).into()),
                name: (*s).into(),
                description: String::new(),
            })
            .collect();
        c.set(
            Engine::OPENCODE,
            crate::Auth::Subscription,
            models,
            std::time::SystemTime::now(),
        );
        c
    }

    #[test]
    fn opencode_slash_form_keeps_the_whole_id() {
        for input in [
            "opencode/glm-5.3-flash-free",
            "opencode opencode/glm-5.3-flash-free",
        ] {
            let selection = Selection::parse(input, Engine::CLAUDE).unwrap();
            assert_eq!(selection.provider, Engine::OPENCODE, "{input}");
            assert_eq!(
                selection.model.as_deref(),
                Some("opencode/glm-5.3-flash-free"),
                "{input}"
            );
        }
        assert_eq!(
            Selection::parse("opencode/", Engine::CLAUDE),
            Err(SelectionError::InvalidModel)
        );
        assert_eq!(
            Selection::parse("opencode", Engine::CLAUDE).unwrap().model,
            None
        );
        assert_eq!(
            Selection::parse("opencode openai/gpt-5.5", Engine::CLAUDE)
                .unwrap()
                .model
                .as_deref(),
            Some("openai/gpt-5.5")
        );
    }

    #[test]
    fn claude_slash_form_is_unchanged() {
        let selection = Selection::parse("claude/sonnet", Engine::OPENCODE).unwrap();
        assert_eq!(selection.provider, Engine::CLAUDE);
        assert_eq!(selection.model.as_deref(), Some("sonnet"));
        let selection = Selection::parse("codex/gpt-x", Engine::CLAUDE).unwrap();
        assert_eq!(selection.model.as_deref(), Some("gpt-x"));
    }

    #[test]
    fn a_bare_sub_provider_id_goes_to_opencode() {
        let catalogs = with_opencode(&["openai/gpt-fixture"]);
        let r = Selection::resolve(
            "openai/gpt-fixture",
            Engine::CLAUDE,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::OPENCODE);
        assert_eq!(r.selection.model.as_deref(), Some("openai/gpt-fixture"));
        assert_eq!(r.found, Found::Listed);
    }

    #[test]
    fn an_exact_owner_beats_a_suffix_match() {
        let mut catalogs = with_opencode(&["openai/gpt-5.5"]);
        let model = crate::ModelInfo {
            selection: "gpt-5.5".into(),
            id: Some("gpt-5.5".into()),
            name: "gpt-5.5".into(),
            description: String::new(),
        };
        catalogs.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            vec![model],
            std::time::SystemTime::now(),
        );
        let r = Selection::resolve(
            "gpt-5.5",
            Engine::CLAUDE,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::CODEX);
        assert_eq!(r.selection.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(r.found, Found::Listed);
    }

    #[test]
    fn a_unique_suffix_resolves_to_the_full_id() {
        let catalogs = with_opencode(&["opencode/glm-5.3-flash-free", "openai/gpt-5.5"]);
        let r = Selection::resolve(
            "glm-5.3-flash-free",
            Engine::CLAUDE,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::OPENCODE);
        assert_eq!(
            r.selection.model.as_deref(),
            Some("opencode/glm-5.3-flash-free")
        );
        assert_eq!(r.found, Found::Listed);
    }

    #[test]
    fn a_learned_prefix_beats_a_suffix_match() {
        // Codex lists gpt-6-astra, so gpt-5.2 is a Codex name even though
        // opencode lists openai/gpt-5.2.
        let catalogs = with_opencode(&["openai/gpt-5.2"]);
        for current in [Engine::CODEX, Engine::CLAUDE] {
            let r = Selection::resolve("gpt-5.2", current, &catalogs, crate::Auth::Subscription)
                .unwrap();
            assert_eq!(r.selection.provider, Engine::CODEX, "from {current}");
            assert_eq!(r.selection.model.as_deref(), Some("gpt-5.2"));
            assert_eq!(r.found, Found::Prefix("gpt".into()));
        }
        // A name no list's leading word claims still goes by its suffix.
        let catalogs = with_opencode(&["openai/gpt-5.2", "opencode/glm-5.3-flash-free"]);
        let r = Selection::resolve(
            "glm-5.3-flash-free",
            Engine::CODEX,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::OPENCODE);
        assert_eq!(
            r.selection.model.as_deref(),
            Some("opencode/glm-5.3-flash-free")
        );
        assert_eq!(r.found, Found::Listed);
    }

    #[test]
    fn two_suffix_owners_are_ambiguous() {
        let mut catalogs = with_opencode(&["openai/shared-fixture"]);
        let model = crate::ModelInfo {
            selection: "vendor/shared-fixture".into(),
            id: None,
            name: String::new(),
            description: String::new(),
        };
        catalogs.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            vec![model],
            std::time::SystemTime::now(),
        );
        assert_eq!(
            Selection::resolve(
                "shared-fixture",
                Engine::CLAUDE,
                &catalogs,
                crate::Auth::Subscription
            ),
            Err(SelectionError::Ambiguous {
                name: "shared-fixture".into(),
                providers: "codex and opencode".into(),
            })
        );
    }

    #[test]
    fn several_ids_in_one_list_are_named_in_full() {
        let mut catalogs = with_opencode(&["opencode/gpt-5-nano", "openai/gpt-5-nano"]);
        // No Codex list to claim the `gpt` prefix.
        catalogs.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            Vec::new(),
            std::time::SystemTime::now(),
        );
        for current in [Engine::CLAUDE, Engine::OPENCODE] {
            let error =
                Selection::resolve("gpt-5-nano", current, &catalogs, crate::Auth::Subscription)
                    .unwrap_err();
            assert_eq!(
                error.to_string(),
                "gpt-5-nano is in opencode's list as opencode/gpt-5-nano and openai/gpt-5-nano; \
                 choose one: /model opencode/gpt-5-nano",
                "from {current}"
            );
        }
        // What the hint says to type resolves, and so does the other ID.
        for id in ["opencode/gpt-5-nano", "openai/gpt-5-nano"] {
            let r = Selection::resolve(id, Engine::CLAUDE, &catalogs, crate::Auth::Subscription)
                .unwrap();
            assert_eq!(r.selection.provider, Engine::OPENCODE, "{id}");
            assert_eq!(r.selection.model.as_deref(), Some(id));
        }
        // Across providers, each list's IDs are named.
        let model = crate::ModelInfo {
            selection: "vendor/gpt-5-nano".into(),
            id: None,
            name: String::new(),
            description: String::new(),
        };
        catalogs.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            vec![model],
            std::time::SystemTime::now(),
        );
        assert_eq!(
            Selection::resolve(
                "gpt-5-nano",
                Engine::CLAUDE,
                &catalogs,
                crate::Auth::Subscription
            )
            .unwrap_err()
            .to_string(),
            "gpt-5-nano is in codex's list as vendor/gpt-5-nano, and in opencode's list as \
             opencode/gpt-5-nano and openai/gpt-5-nano; choose one: /model vendor/gpt-5-nano"
        );
    }

    #[test]
    fn opencode_takes_the_effort_level_along() {
        // Its levels depend on the model, so any level is passed on.
        assert_eq!(Engine::OPENCODE.check_effort("high"), Ok(()));
        let mut current = Config::new(Engine::CODEX, "codex", "/tmp");
        current.effort = Some("high".into());
        let opencode = Selection {
            provider: Engine::OPENCODE,
            model: None,
        };
        assert_eq!(
            opencode.configure(&current, "t-1", None).effort.as_deref(),
            Some("high")
        );
    }

    /// Claude lists `claude-sonnet-4-6`, Codex `gpt-5.5`, and Antigravity its
    /// Gemini models plus a Claude and a GPT model under their own IDs.
    fn with_antigravity() -> crate::catalog::Catalogs {
        let mut c = crate::catalog::Catalogs::default();
        let listing = |ids: &[&str]| -> Vec<crate::ModelInfo> {
            ids.iter()
                .map(|s| crate::ModelInfo {
                    selection: (*s).into(),
                    id: Some((*s).into()),
                    name: (*s).into(),
                    description: String::new(),
                })
                .collect()
        };
        let now = std::time::SystemTime::now();
        c.set(
            Engine::CLAUDE,
            crate::Auth::Subscription,
            listing(&["claude-sonnet-4-6"]),
            now,
        );
        c.set(
            Engine::CODEX,
            crate::Auth::Subscription,
            listing(&["gpt-5.5"]),
            now,
        );
        c.set(
            Engine::ANTIGRAVITY,
            crate::Auth::Subscription,
            listing(&[
                "gemini-3.8-flash",
                "claude-sonnet-4-6",
                "gpt-oss-120b-medium",
            ]),
            now,
        );
        c
    }

    /// `input` resolved from `current` against [`with_antigravity`].
    fn resolved_with_antigravity(input: &str, current: Engine) -> (Engine, Option<String>, Found) {
        let r = Selection::resolve(
            input,
            current,
            &with_antigravity(),
            crate::Auth::Subscription,
        )
        .unwrap();
        (r.selection.provider, r.selection.model, r.found)
    }

    #[test]
    fn a_name_claude_and_antigravity_both_list_goes_to_claude() {
        assert_eq!(
            resolved_with_antigravity("claude-sonnet-4-6", Engine::CODEX),
            (
                Engine::CLAUDE,
                Some("claude-sonnet-4-6".into()),
                Found::Listed
            )
        );
    }

    #[test]
    fn on_antigravity_that_name_stays_on_antigravity() {
        assert_eq!(
            resolved_with_antigravity("claude-sonnet-4-6", Engine::ANTIGRAVITY),
            (
                Engine::ANTIGRAVITY,
                Some("claude-sonnet-4-6".into()),
                Found::Listed
            )
        );
    }

    #[test]
    fn a_gpt_name_still_reaches_codex_by_its_leading_word() {
        assert_eq!(
            resolved_with_antigravity("gpt-6-astra", Engine::CLAUDE),
            (
                Engine::CODEX,
                Some("gpt-6-astra".into()),
                Found::Prefix("gpt".into())
            )
        );
    }

    #[test]
    fn a_claude_name_still_reaches_claude_by_its_leading_word() {
        assert_eq!(
            resolved_with_antigravity("claude-opus-5-5", Engine::CODEX),
            (
                Engine::CLAUDE,
                Some("claude-opus-5-5".into()),
                Found::Prefix("claude".into())
            )
        );
    }

    #[test]
    fn antigravitys_own_models_resolve_to_it() {
        for (name, found) in [
            ("gemini-3.8-flash", Found::Listed),
            ("gemini-9", Found::Prefix("gemini".into())),
            ("gpt-oss-120b-medium", Found::Listed),
        ] {
            assert_eq!(
                resolved_with_antigravity(name, Engine::CODEX),
                (Engine::ANTIGRAVITY, Some(name.into()), found),
                "{name}"
            );
        }
    }

    #[test]
    fn naming_antigravity_picks_its_copy() {
        for input in [
            "antigravity/claude-sonnet-4-6",
            "antigravity claude-sonnet-4-6",
        ] {
            assert_eq!(
                resolved_with_antigravity(input, Engine::CODEX),
                (
                    Engine::ANTIGRAVITY,
                    Some("claude-sonnet-4-6".into()),
                    Found::Named
                ),
                "{input}"
            );
        }
    }

    /// [`with_antigravity`] without `without`'s list, plus an opencode list
    /// of `opencode` IDs.
    fn antigravity_lacking(without: Engine, opencode: &[&str]) -> crate::catalog::Catalogs {
        let full = with_antigravity();
        let mut c = crate::catalog::Catalogs::default();
        let now = std::time::SystemTime::now();
        for engine in [Engine::CLAUDE, Engine::CODEX, Engine::ANTIGRAVITY] {
            if engine != without
                && let Some(listed) = full.get(engine, crate::Auth::Subscription)
            {
                c.set(
                    engine,
                    crate::Auth::Subscription,
                    listed.models.clone(),
                    now,
                );
            }
        }
        if !opencode.is_empty() {
            let models = with_opencode(opencode)
                .get(Engine::OPENCODE, crate::Auth::Subscription)
                .unwrap()
                .models
                .clone();
            c.set(Engine::OPENCODE, crate::Auth::Subscription, models, now);
        }
        c
    }

    #[test]
    fn without_the_owners_list_a_name_does_not_go_to_antigravity_by_its_leading_word() {
        for (without, name, current) in [
            (Engine::CLAUDE, "claude-opus-5-5", Engine::CODEX),
            (Engine::CODEX, "gpt-6-astra", Engine::CLAUDE),
        ] {
            let r = Selection::resolve(
                name,
                current,
                &antigravity_lacking(without, &[]),
                crate::Auth::Subscription,
            )
            .unwrap();
            assert_eq!(
                (r.selection.provider, r.selection.model.as_deref(), r.found),
                (current, Some(name), Found::Current),
                "{name}"
            );
        }
        // Antigravity's own family still reaches it by its leading word.
        let r = Selection::resolve(
            "gemini-9",
            Engine::CODEX,
            &antigravity_lacking(Engine::CLAUDE, &[]),
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::ANTIGRAVITY);
        assert_eq!(r.found, Found::Prefix("gemini".into()));
    }

    #[test]
    fn antigravity_does_not_win_over_the_current_providers_sub_id() {
        let catalogs = antigravity_lacking(Engine::CLAUDE, &["anthropic/claude-sonnet-4-6"]);
        let r = Selection::resolve(
            "claude-sonnet-4-6",
            Engine::OPENCODE,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(
            (r.selection.provider, r.selection.model.as_deref(), r.found),
            (
                Engine::OPENCODE,
                Some("anthropic/claude-sonnet-4-6"),
                Found::Listed
            )
        );
        // From another provider, Antigravity's exact listing still counts.
        let r = Selection::resolve(
            "claude-sonnet-4-6",
            Engine::CODEX,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::ANTIGRAVITY);
        // And on Antigravity, a name it lists stays there.
        let r = Selection::resolve(
            "claude-sonnet-4-6",
            Engine::ANTIGRAVITY,
            &catalogs,
            crate::Auth::Subscription,
        )
        .unwrap();
        assert_eq!(r.selection.provider, Engine::ANTIGRAVITY);
    }
}
