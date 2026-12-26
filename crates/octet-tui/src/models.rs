//! Every provider's model list for `/model`: the cache, the probes that
//! refresh it, and how fresh each list is. Nothing here names a vendor.
use octet_core::{
    Engine, ModelInfo, SkillInfo,
    catalog::{self, Catalogs},
    skills::{self, SkillCatalogs},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tokio::sync::mpsc;

/// A probe's result.
#[derive(Debug)]
pub(crate) struct Probed {
    pub(crate) engine: Engine,
    /// The sign-in the probe ran with: the list it found is that sign-in's.
    pub(crate) auth: octet_core::Auth,
    pub(crate) result: Result<octet_core::Listing, String>,
}

/// Where probes run and which CLI each provider's starts.
#[derive(Debug, Clone)]
pub(crate) struct Prober {
    pub(crate) cwd: PathBuf,
    /// The CLI a provider runs when it is not its default (`--binary`).
    pub(crate) binaries: HashMap<Engine, PathBuf>,
    pub(crate) limit: Duration,
    /// The run's plugin switches, so a probe loads what a session would.
    pub(crate) plugins: octet_core::Plugins,
    /// The session's data directory, for a provider that keeps files there.
    pub(crate) data_dir: Option<PathBuf>,
    /// The session's trust flag (what it trusted at the start), so a probe
    /// may run wherever the session may.
    pub(crate) trust_workspace: Option<octet_core::TrustedAtStart>,
    /// How a probe signs in to Claude, and so whose Claude list the cache
    /// serves: the session's when it is on Claude, else the stored default,
    /// which is what a switch to Claude would use ([`sign_in_for_probes`]).
    pub(crate) auth: octet_core::Auth,
    /// Why Claude is not probed: its stored default sign-in cannot be read
    /// (a note naming the settings file). `None` probes it with `auth`.
    pub(crate) claude_unknown: Option<String>,
}

/// The sign-in probes of Claude use for the session `config` starts: its
/// own when it is a Claude session, else the stored default (the carried
/// `config.auth` belongs to the other provider's session and means nothing
/// to Claude).
///
/// # Errors
///
/// The stored default cannot be read: the note to show, and Claude is not
/// probed.
pub(crate) fn sign_in_for_probes(config: &octet_core::Config) -> Result<octet_core::Auth, String> {
    if config.engine == Engine::CLAUDE {
        Ok(config.auth)
    } else {
        crate::reconnect::stored_sign_in(config.data_dir.as_deref())
    }
}

impl Prober {
    /// The configuration of a probe of `engine`.
    fn config(&self, engine: Engine) -> octet_core::Config {
        octet_core::Config {
            plugins: self.plugins,
            data_dir: self.data_dir.clone(),
            trust_workspace: self.trust_workspace.clone(),
            auth: self.auth,
            ..octet_core::Config::new(engine, self.binary(engine), self.cwd.clone())
        }
    }

    /// The CLI to start for `engine`.
    fn binary(&self, engine: Engine) -> PathBuf {
        self.binaries
            .get(&engine)
            .cloned()
            .unwrap_or_else(|| PathBuf::from(engine.provider().default_binary))
    }
}

/// What `/model refresh` did: the probes it started, and those already
/// running.
#[derive(Debug, Default)]
pub(crate) struct Refreshed {
    pub(crate) started: Vec<Engine>,
    pub(crate) running: Vec<Engine>,
    /// Why a provider was skipped, as notes.
    pub(crate) skipped: Vec<String>,
}

/// The lists, their cache file and the probes in flight.
#[derive(Debug)]
pub(crate) struct Models {
    pub(crate) catalogs: Catalogs,
    /// The cache file; `None` keeps the lists in memory only.
    path: Option<PathBuf>,
    /// Each provider's skills, per workspace.
    pub(crate) skill_catalogs: SkillCatalogs,
    /// Their cache file, beside `path`.
    skill_path: Option<PathBuf>,
    /// Set once the interface may start probes.
    prober: Option<Prober>,
    pub(crate) probing: HashSet<Engine>,
    /// Probes `/model refresh` asked for: their end is noted.
    reporting: HashSet<Engine>,
    /// Probes that failed this run: not retried until `/model refresh`.
    pub(crate) failed: HashMap<Engine, String>,
    /// Providers whose last probe listed their models but not their skills
    /// (opencode's commands not in time): unknown, not "none", and, like a
    /// failed one, not probed again until `/model refresh`.
    pub(crate) unlisted: HashSet<Engine>,
    /// The last skip note [`Models::probe_stale`] gave, so it is given once.
    told: Option<String>,
    tx: mpsc::UnboundedSender<Probed>,
    rx: mpsc::UnboundedReceiver<Probed>,
}

impl Default for Models {
    fn default() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            catalogs: Catalogs::default(),
            path: None,
            skill_catalogs: SkillCatalogs::default(),
            skill_path: None,
            prober: None,
            probing: HashSet::new(),
            reporting: HashSet::new(),
            failed: HashMap::new(),
            unlisted: HashSet::new(),
            told: None,
            tx,
            rx,
        }
    }
}

impl Models {
    /// Loads the cache from `directory` and allows probes.
    pub(crate) fn attach(&mut self, directory: &Path, prober: Prober) {
        let path = directory.join(catalog::FILE);
        self.catalogs = Catalogs::load(&path);
        self.path = Some(path);
        let skill_path = directory.join(skills::FILE);
        self.skill_catalogs = SkillCatalogs::load(&skill_path);
        self.skill_path = Some(skill_path);
        self.prober = Some(prober);
    }

    /// Probes from now on sign in to Claude with `auth`.
    #[cfg(test)]
    pub(crate) fn use_auth(&mut self, auth: octet_core::Auth) {
        self.use_sign_in(Ok(auth));
    }

    /// Probes from now on sign in to Claude as [`sign_in_for_probes`] found:
    /// with the sign-in, or, when the stored default cannot be read, not at
    /// all (the note says why; the last sign-in's list stays in use).
    pub(crate) fn use_sign_in(&mut self, sign_in: Result<octet_core::Auth, String>) {
        if let Some(prober) = &mut self.prober {
            match sign_in {
                Ok(auth) => {
                    prober.auth = auth;
                    prober.claude_unknown = None;
                }
                Err(note) => prober.claude_unknown = Some(note),
            }
        }
    }

    /// The note when Claude is not probed for want of its sign-in.
    fn claude_skipped(&self, engine: Engine) -> Option<&String> {
        let prober = self.prober.as_ref()?;
        (engine == Engine::CLAUDE)
            .then_some(prober.claude_unknown.as_ref())
            .flatten()
    }

    /// The sign-in whose Claude list is the one in use: probes run with it,
    /// and lookups of Claude's models read it.
    pub(crate) fn auth(&self) -> octet_core::Auth {
        self.prober
            .as_ref()
            .map(|prober| prober.auth)
            .unwrap_or_default()
    }

    /// `engine`'s cached list for the sign-in in use.
    pub(crate) fn cached(&self, engine: Engine) -> Option<&catalog::Listed> {
        self.catalogs.get(engine, self.auth())
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.path.is_some()
    }

    /// Probes every other provider whose list is missing or stale, unless a
    /// probe of it failed this run or did not list its skills. The offline demo starts no CLI: there,
    /// only `/model refresh` fetches.
    /// Claude is skipped while its stored default cannot be read; the note
    /// saying so is returned once for each reason.
    pub(crate) fn probe_stale(&mut self, active: Engine, now: SystemTime) -> Vec<String> {
        let mut notes = Vec::new();
        if !active.is_vendor() {
            return notes;
        }
        for engine in others(active) {
            if (self.catalogs.stale(engine, self.auth(), now) || self.skills_stale(engine, now))
                && !self.failed.contains_key(&engine)
                && !self.unlisted.contains(&engine)
            {
                if let Some(note) = self.claude_skipped(engine).cloned() {
                    if self.told.as_ref() != Some(&note) {
                        self.told = Some(note.clone());
                        notes.push(note);
                    }
                    continue;
                }
                self.probe(engine);
            }
        }
        notes
    }

    /// Whether `engine`'s skills for the probes' workspace are missing or as
    /// old as a stale model list: skills differ by folder, the models do not.
    fn skills_stale(&self, engine: Engine, now: SystemTime) -> bool {
        let Some(prober) = &self.prober else {
            return false;
        };
        catalog::is_stale(self.skill_catalogs.fetched(engine, &prober.cwd), now)
    }

    /// `/model refresh`: probes every other provider now, forgetting any
    /// earlier failure. How each probe it started or found running ends is
    /// noted.
    pub(crate) fn refresh(&mut self, active: Engine) -> Refreshed {
        let mut refreshed = Refreshed::default();
        for engine in others(active) {
            if let Some(note) = self.claude_skipped(engine) {
                refreshed.skipped.push(note.clone());
                continue;
            }
            self.failed.remove(&engine);
            if self.probing.contains(&engine) {
                refreshed.running.push(engine);
            } else if self.probe(engine) {
                refreshed.started.push(engine);
            } else {
                continue;
            }
            self.reporting.insert(engine);
        }
        refreshed
    }

    /// Starts a probe of `engine`; false when one runs, the provider cannot
    /// list its models, or probes are not allowed.
    fn probe(&mut self, engine: Engine) -> bool {
        let Some(prober) = self.prober.clone() else {
            return false;
        };
        if !engine.provider().lists_models
            || self.claude_skipped(engine).is_some()
            || !self.probing.insert(engine)
        {
            return false;
        }
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let config = prober.config(engine);
            let auth = prober.auth;
            let result = octet_core::probe(config, prober.limit).await;
            let _ = tx.send(Probed {
                engine,
                auth,
                result,
            });
        });
        true
    }

    /// The next probe result. Waits forever while none runs; cancel-safe.
    pub(crate) async fn next(&mut self) -> Probed {
        match self.rx.recv().await {
            Some(probed) => probed,
            // Unreachable while `tx` lives, which it does as long as `self`.
            None => std::future::pending().await,
        }
    }

    /// A probe ended. Notes how, when `/model refresh` asked for it, and
    /// when the lists could not be saved.
    pub(crate) fn probed(&mut self, probed: Probed, now: SystemTime) -> Vec<String> {
        let engine = probed.engine;
        self.probing.remove(&engine);
        let reported = self.reporting.remove(&engine);
        let mut notes = Vec::new();
        match probed.result {
            Ok(listing) => {
                self.failed.remove(&engine);
                if reported {
                    let count = listing.models.len();
                    let models = if count == 1 { "model" } else { "models" };
                    notes.push(format!(
                        "Fetched {}'s model list ({count} {models})",
                        engine.as_str()
                    ));
                }
                self.catalogs.set(engine, probed.auth, listing.models, now);
                let saved = self.save();
                // The probe ran in the workspace, so its skills are that one's.
                // Skills it did not get stay unknown, not kept as none: the
                // next fetch (`/model refresh`, the next start) asks again.
                let skills_saved = if let Some(skills) = listing.skills {
                    self.unlisted.remove(&engine);
                    self.prober.as_ref().map(|p| p.cwd.clone()).and_then(|ws| {
                        self.skill_catalogs.set(engine, &ws, skills, now);
                        self.save_skills()
                    })
                } else {
                    self.unlisted.insert(engine);
                    None
                };
                notes.extend(saved.or(skills_saved));
            }
            Err(error) => {
                if reported {
                    let reason = error.lines().next().unwrap_or_default();
                    notes.push(format!(
                        "Could not fetch {}'s model list: {reason}",
                        engine.as_str()
                    ));
                }
                self.failed.insert(engine, error);
            }
        }
        notes
    }

    /// The active provider's live list. A note when it could not be saved.
    pub(crate) fn live(
        &mut self,
        engine: Engine,
        models: Vec<ModelInfo>,
        now: SystemTime,
    ) -> Option<String> {
        // The demo's list is no provider's, and an empty one is nothing.
        if models.is_empty() || !engine.is_vendor() {
            return None;
        }
        // The same list, cached not long ago: no need to write it again (a
        // Codex catalog arrives page by page, with every reconnect).
        let fresh = |listed: &catalog::Listed| {
            now.duration_since(listed.fetched)
                .is_ok_and(|age| age < catalog::STALE_AFTER / 2)
        };
        if self
            .cached(engine)
            .is_some_and(|listed| listed.models == models && fresh(listed))
        {
            return None;
        }
        let auth = self.auth();
        self.catalogs.set(engine, auth, models, now);
        self.save()
    }

    /// The active provider's live skills for `workspace`. A note when they
    /// could not be saved.
    pub(crate) fn live_skills(
        &mut self,
        engine: Engine,
        workspace: &Path,
        skills: Vec<SkillInfo>,
        now: SystemTime,
    ) -> Option<String> {
        // The same list is not written again (Codex re-lists on every change).
        if !engine.is_vendor() || self.skill_catalogs.get(engine, workspace) == Some(&skills[..]) {
            return None;
        }
        self.skill_catalogs.set(engine, workspace, skills, now);
        self.save_skills()
    }

    /// `engine`'s skills for `workspace`, as last listed; empty when never.
    pub(crate) fn skills(&self, engine: Engine, workspace: &Path) -> &[SkillInfo] {
        self.skill_catalogs
            .get(engine, workspace)
            .unwrap_or_default()
    }

    fn save_skills(&mut self) -> Option<String> {
        let path = self.skill_path.as_ref()?;
        self.skill_catalogs
            .save(path)
            .err()
            .map(|error| format!("The skill lists could not be cached: {error}"))
    }

    fn save(&mut self) -> Option<String> {
        let path = self.path.as_ref()?;
        self.catalogs
            .save(path)
            .err()
            .map(|error| format!("The model lists could not be cached: {error}"))
    }

    /// How fresh `engine`'s list is, for the `/model` header. `live`: the
    /// connected session reported it.
    pub(crate) fn freshness(&self, engine: Engine, live: bool, now: SystemTime) -> String {
        if live {
            return "live".into();
        }
        if self.probing.contains(&engine) {
            return "probing…".into();
        }
        match (self.cached(engine), self.failed.get(&engine)) {
            (None, Some(error)) => {
                format!("unavailable: {}", error.lines().next().unwrap_or_default())
            }
            (None, None) => "not fetched".into(),
            (Some(listed), _) => format!("cached {}", crate::text::ago(now, listed.fetched)),
        }
    }

    /// Model names for Tab: selections and full IDs once each, with their
    /// provider, the active provider's first.
    pub(crate) fn names(&self, active: Engine) -> Vec<(String, Engine)> {
        let mut seen = HashSet::new();
        std::iter::once(active)
            .chain(others(active))
            .flat_map(|engine| {
                self.cached(engine).into_iter().flat_map(move |listed| {
                    listed.models.iter().flat_map(move |m| {
                        std::iter::once(m.selection.clone())
                            .chain(m.id.clone())
                            .map(move |name| (name, engine))
                    })
                })
            })
            .filter(|(name, _)| seen.insert(name.clone()))
            .collect()
    }
}

/// Every vendor provider but `active`, in table order.
fn others(active: Engine) -> impl Iterator<Item = Engine> {
    Engine::ALL
        .iter()
        .copied()
        .filter(move |engine| engine.is_vendor() && *engine != active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use octet_core::Engine;
    use std::time::{Duration, SystemTime};

    fn model(s: &str) -> ModelInfo {
        ModelInfo {
            selection: s.into(),
            id: Some(s.into()),
            name: s.into(),
            description: String::new(),
        }
    }
    /// Probes run the fake vendor for every provider in the test's own
    /// folder `dir`, which is also where Octet keeps its files (Antigravity's
    /// settings): nothing another test leaves in a shared folder can reach
    /// them.
    fn fake_prober(dir: &Path) -> Prober {
        Prober {
            cwd: dir.to_owned(),
            binaries: Engine::ALL
                .iter()
                .map(|engine| (*engine, octet_testkit::protocol_child()))
                .collect(),
            limit: octet_core::PROBE_LIMIT,
            plugins: octet_core::Plugins::default(),
            data_dir: Some(dir.to_owned()),
            trust_workspace: None,
            auth: octet_core::Auth::default(),
            claude_unknown: None,
        }
    }
    #[test]
    fn a_probe_carries_the_data_directory_and_the_trust_flag() {
        let prober = Prober {
            data_dir: Some("/d".into()),
            trust_workspace: Some(octet_core::TrustedAtStart::capture(Path::new("/unused"))),
            ..fake_prober(Path::new("/unused"))
        };
        let config = prober.config(Engine::CLAUDE);
        assert_eq!(config.data_dir, Some(PathBuf::from("/d")));
        assert_eq!(config.trust_workspace, prober.trust_workspace);
        assert_eq!(config.cwd, prober.cwd);
    }
    #[test]
    fn a_probe_uses_the_sessions_sign_in() {
        let mut prober = fake_prober(Path::new("/unused"));
        assert_eq!(
            prober.config(Engine::CLAUDE).auth,
            octet_core::Auth::Subscription
        );
        prober.auth = octet_core::Auth::Key;
        assert_eq!(prober.config(Engine::CLAUDE).auth, octet_core::Auth::Key);
    }
    #[test]
    fn a_reconnect_hands_the_probes_the_new_sign_in() {
        let dir = temp("octet-models-auth");
        let mut models = attached(dir.path());
        models.use_auth(octet_core::Auth::Key);
        assert_eq!(
            models.prober.as_ref().map(|prober| prober.auth),
            Some(octet_core::Auth::Key)
        );
        // Without a prober there is nothing to hand it to.
        Models::default().use_auth(octet_core::Auth::Key);
    }
    #[test]
    fn a_claude_session_caches_its_lists_under_its_sign_in() {
        let dir = temp("octet-models-claude-auth");
        let file = dir.path().join(octet_core::catalog::FILE);
        let mut models = attached(dir.path());
        let now = SystemTime::now();
        assert!(
            models
                .live(Engine::CLAUDE, vec![model("opus")], now)
                .is_none()
        );
        // A reconnect to the key sign-in: the subscription's list is not its.
        models.use_auth(octet_core::Auth::Key);
        assert!(models.cached(Engine::CLAUDE).is_none());
        assert_eq!(models.freshness(Engine::CLAUDE, false, now), "not fetched");
        assert!(models.names(Engine::CODEX).is_empty());
        assert!(
            models
                .live(Engine::CLAUDE, vec![model("sonnet")], now)
                .is_none()
        );
        assert_eq!(
            models.cached(Engine::CLAUDE).unwrap().models[0].selection,
            "sonnet"
        );
        assert_eq!(models.names(Engine::CODEX)[0].0, "sonnet");
        // Both are kept, under their own names.
        let cached = Catalogs::load(&file);
        let first = |auth| {
            cached
                .get(Engine::CLAUDE, auth)
                .map(|listed| listed.models[0].selection.clone())
        };
        assert_eq!(
            first(octet_core::Auth::Subscription).as_deref(),
            Some("opus")
        );
        assert_eq!(first(octet_core::Auth::Key).as_deref(), Some("sonnet"));
        // And back: the subscription's list is there again.
        models.use_auth(octet_core::Auth::Subscription);
        assert_eq!(
            models.cached(Engine::CLAUDE).unwrap().models[0].selection,
            "opus"
        );
    }

    #[test]
    fn another_provider_never_gets_a_key_entry() {
        let dir = temp("octet-models-codex-key");
        let mut models = attached(dir.path());
        models.use_auth(octet_core::Auth::Key);
        let now = SystemTime::now();
        assert!(
            models
                .live(Engine::CODEX, vec![model("gpt-x")], now)
                .is_none()
        );
        let probed = Probed {
            engine: Engine::OPENCODE,
            auth: octet_core::Auth::Key,
            result: Ok(octet_core::Listing {
                models: vec![model("glm-x")],
                skills: Some(Vec::new()),
            }),
        };
        assert!(models.probed(probed, now).is_empty());
        let text = std::fs::read_to_string(dir.path().join(octet_core::catalog::FILE)).unwrap();
        assert!(
            text.contains("\"codex\"") && text.contains("\"opencode\""),
            "{text}"
        );
        assert!(!text.contains(":key"), "{text}");
        models.use_auth(octet_core::Auth::Subscription);
        assert!(models.cached(Engine::CODEX).is_some());
    }

    #[test]
    fn a_probe_of_claude_is_cached_under_the_sign_in_it_ran_with() {
        let dir = temp("octet-models-probed-auth");
        let mut models = attached(dir.path());
        let probed = Probed {
            engine: Engine::CLAUDE,
            auth: octet_core::Auth::Key,
            result: Ok(octet_core::Listing {
                models: vec![model("sonnet")],
                skills: Some(Vec::new()),
            }),
        };
        // The session's sign-in changed while the probe ran.
        models.use_auth(octet_core::Auth::Subscription);
        assert!(models.probed(probed, SystemTime::now()).is_empty());
        assert!(models.cached(Engine::CLAUDE).is_none());
        models.use_auth(octet_core::Auth::Key);
        assert_eq!(
            models.cached(Engine::CLAUDE).unwrap().models[0].selection,
            "sonnet"
        );
    }

    #[test]
    fn a_probe_from_another_provider_uses_the_stored_default_sign_in() {
        use octet_core::{Auth, Config, auth::settings};
        let dir = temp("octet-models-default-sign-in");
        let mut stored = settings::Settings::default();
        stored.claude_auth = Auth::Key;
        settings::save(dir.path(), &stored).unwrap();
        let session = |engine, auth| Config {
            auth,
            data_dir: Some(dir.path().to_owned()),
            ..Config::new(engine, PathBuf::from("unused"), dir.path().to_owned())
        };
        // Claude's own session: its sign-in, whatever is stored.
        assert_eq!(
            sign_in_for_probes(&session(Engine::CLAUDE, Auth::Subscription)),
            Ok(Auth::Subscription)
        );
        // Another provider's: the stored default, not the carried value.
        for engine in [Engine::CODEX, Engine::OPENCODE, Engine::ANTIGRAVITY] {
            assert_eq!(
                sign_in_for_probes(&session(engine, Auth::Subscription)),
                Ok(Auth::Key)
            );
        }
        // With no default to read, a subscription.
        let mut bare = session(Engine::CODEX, Auth::Key);
        bare.data_dir = None;
        assert_eq!(sign_in_for_probes(&bare), Ok(Auth::Subscription));
        // The probes it hands the sign-in to start from it.
        let mut models = Models::default();
        let mut prober = fake_prober(dir.path());
        prober.auth = sign_in_for_probes(&session(Engine::CODEX, Auth::Subscription)).unwrap();
        models.attach(dir.path(), prober);
        assert_eq!(models.auth(), Auth::Key);
        assert_eq!(
            models.prober.as_ref().unwrap().config(Engine::CLAUDE).auth,
            Auth::Key
        );
    }
    #[tokio::test]
    async fn unreadable_settings_skip_claude_probes_with_a_note_naming_the_file() {
        use octet_core::{Auth, Config};
        let dir = temp("octet-models-unreadable-settings");
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"claude_auth": "sk-ant-secret-looking"}"#).unwrap();
        let session = Config {
            data_dir: Some(dir.path().to_owned()),
            ..Config::new(
                Engine::CODEX,
                PathBuf::from("unused"),
                dir.path().to_owned(),
            )
        };
        let Err(note) = sign_in_for_probes(&session) else {
            panic!("never a quiet subscription");
        };
        assert!(note.contains(&path.display().to_string()), "{note}");
        assert!(!note.contains("sk-ant"), "never the contents: {note}");
        let mut models = attached(dir.path());
        models.use_sign_in(Err(note.clone()));
        assert_eq!(
            models.auth(),
            Auth::Subscription,
            "the list in use is unchanged"
        );
        // Stale lists everywhere: every provider but Claude is probed, and the
        // note is given once.
        let now = SystemTime::now();
        assert_eq!(models.probe_stale(Engine::CODEX, now), vec![note.clone()]);
        assert!(!models.probing.contains(&Engine::CLAUDE));
        assert!(models.probing.contains(&Engine::OPENCODE));
        assert!(models.probe_stale(Engine::CODEX, now).is_empty());
        // `/model refresh` says it each time.
        let refreshed = models.refresh(Engine::CODEX);
        assert_eq!(refreshed.skipped, vec![note]);
        assert!(!refreshed.started.contains(&Engine::CLAUDE));
        assert!(!refreshed.running.contains(&Engine::CLAUDE));
        // Readable again: Claude is probed.
        models.use_sign_in(Ok(Auth::Key));
        assert!(models.refresh(Engine::CODEX).skipped.is_empty());
        assert!(models.probing.contains(&Engine::CLAUDE));
    }

    fn attached(dir: &Path) -> Models {
        let mut models = Models::default();
        models.attach(dir, fake_prober(dir));
        models
    }
    fn temp(name: &str) -> octet_testkit::TempDir {
        let dir = octet_testkit::TempDir::new(name);
        std::fs::create_dir_all(dir.path()).unwrap();
        dir
    }

    fn skill(name: &str) -> octet_core::SkillInfo {
        octet_core::SkillInfo {
            name: name.into(),
            description: String::new(),
            aliases: Vec::new(),
            argument_hint: String::new(),
            path: None,
        }
    }

    #[tokio::test]
    async fn a_workspace_without_skills_is_probed_though_the_models_are_fresh() {
        let dir = temp("octet-models-skills-stale");
        let mut models = attached(dir.path());
        let now = SystemTime::now();
        models.catalogs.set(
            Engine::CODEX,
            octet_core::Auth::Subscription,
            vec![model("gpt-x")],
            now,
        );
        // `fake_prober` probes in the test's folder, which has no Codex
        // skills yet.
        models.probe_stale(Engine::CLAUDE, now);
        assert!(models.probing.contains(&Engine::CODEX));
        // opencode, with no list at all, is probed too. Nobody asked for
        // these, so they end quietly.
        while !models.probing.is_empty() {
            let probed = models.next().await;
            assert!(models.probed(probed, SystemTime::now()).is_empty());
        }
        // All fresh now: no probe.
        models.probe_stale(Engine::CLAUDE, SystemTime::now());
        assert!(models.probing.is_empty());
    }

    #[test]
    fn a_live_skills_list_is_cached_for_its_workspace() {
        let dir = temp("octet-models-live-skills");
        let mut models = attached(dir.path());
        let ws = Path::new("/work/a");
        assert!(
            models
                .live_skills(
                    Engine::CLAUDE,
                    ws,
                    vec![skill("brainstorm")],
                    SystemTime::now()
                )
                .is_none()
        );
        assert_eq!(models.skills(Engine::CLAUDE, ws)[0].name, "brainstorm");
        assert!(
            models
                .skills(Engine::CLAUDE, Path::new("/work/b"))
                .is_empty()
        );
        let cached =
            octet_core::skills::SkillCatalogs::load(&dir.path().join(octet_core::skills::FILE));
        assert_eq!(
            cached.get(Engine::CLAUDE, ws).unwrap()[0].name,
            "brainstorm"
        );
    }

    #[test]
    fn a_probes_skills_are_cached_for_the_probes_workspace() {
        let dir = temp("octet-models-probed-skills");
        let mut models = attached(dir.path());
        let listing = octet_core::Listing {
            models: vec![model("gpt-x")],
            skills: Some(vec![skill("pdf")]),
        };
        let probed = Probed {
            engine: Engine::CODEX,
            auth: octet_core::Auth::Subscription,
            result: Ok(listing),
        };
        assert!(models.probed(probed, SystemTime::now()).is_empty());
        // `fake_prober` probes in the test's folder.
        let ws = dir.path().to_owned();
        assert_eq!(models.skills(Engine::CODEX, &ws)[0].name, "pdf");
        let cached =
            octet_core::skills::SkillCatalogs::load(&dir.path().join(octet_core::skills::FILE));
        assert_eq!(cached.get(Engine::CODEX, &ws).unwrap()[0].name, "pdf");
    }

    #[tokio::test]
    async fn skills_a_probe_did_not_get_are_not_cached_as_none() {
        // opencode opens the session and lists its models, but its commands
        // do not come within the probe's wait (as under load): the probe
        // settles for the models alone.
        let dir = temp("octet-models-skills-unlisted");
        let options = serde_json::json!([
            {"id": "model", "currentValue": "a/b", "options": [{"value": "a/b", "name": "A B"}]},
            {"id": "mode", "currentValue": "build", "options": [{"value": "build", "name": "build"}]},
        ]);
        let frames = [
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"agentInfo": {"version": "1.18.25"}}}),
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s1", "configOptions": options}}),
            serde_json::json!({"jsonrpc": "2.0", "id": 3, "result": {}}),
        ];
        let mut body = String::from("if [ \"$1\" = session ]; then exit 0; fi\n");
        for frame in &frames {
            body.push_str("read line\necho '");
            body.push_str(&frame.to_string());
            body.push_str("'\n");
        }
        body.push_str("exec sleep 30\n");
        let vendor = octet_testkit::write_script(&dir.path().join("bin"), "opencode", &body);
        let mut prober = fake_prober(dir.path());
        prober.binaries.insert(Engine::OPENCODE, vendor);
        let mut models = Models::default();
        models.attach(dir.path(), prober);
        assert!(models.probe(Engine::OPENCODE));
        let probed = models.next().await;
        assert!(probed.result.is_ok(), "{:?}", probed.result);
        assert!(models.probed(probed, SystemTime::now()).is_empty());
        assert_eq!(models.cached(Engine::OPENCODE).unwrap().models.len(), 1);
        // Its skills are unknown, not "none": not cached, so the next fetch
        // (`/model refresh`, or the next start) asks for them again.
        assert_eq!(
            models.skill_catalogs.get(Engine::OPENCODE, dir.path()),
            None
        );
        assert!(models.skills_stale(Engine::OPENCODE, SystemTime::now()));
        let cached =
            octet_core::skills::SkillCatalogs::load(&dir.path().join(octet_core::skills::FILE));
        assert_eq!(cached.get(Engine::OPENCODE, dir.path()), None);
    }

    #[tokio::test]
    async fn a_provider_that_did_not_list_its_skills_waits_for_a_refresh() {
        // Each probe of opencode opens and deletes a session: one that did
        // not list its skills is not probed again at every `ready`.
        let dir = temp("octet-models-skills-unlisted-backoff");
        let mut models = attached(dir.path());
        let now = SystemTime::now();
        for engine in [Engine::CODEX, Engine::ANTIGRAVITY] {
            models.catalogs.set(
                engine,
                octet_core::Auth::Subscription,
                vec![model("m")],
                now,
            );
            models
                .skill_catalogs
                .set(engine, dir.path(), vec![skill("s")], now);
        }
        let unlisted = Probed {
            engine: Engine::OPENCODE,
            auth: octet_core::Auth::Subscription,
            result: Ok(octet_core::Listing {
                models: vec![model("a/b")],
                skills: None,
            }),
        };
        assert!(models.probed(unlisted, now).is_empty());
        // The next `ready`: nothing to probe.
        assert!(models.probe_stale(Engine::CLAUDE, now).is_empty());
        assert!(models.probing.is_empty(), "{:?}", models.probing);
        // `/model refresh` asks again.
        assert!(
            models
                .refresh(Engine::CLAUDE)
                .started
                .contains(&Engine::OPENCODE)
        );
        while !models.probing.is_empty() {
            let probed = models.next().await;
            models.probed(probed, SystemTime::now());
        }
    }

    #[tokio::test]
    async fn a_stale_provider_is_probed_once_and_cached() {
        let dir = octet_testkit::TempDir::new("octet-models-probe");
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut models = attached(dir.path());
        models.probe_stale(Engine::CLAUDE, SystemTime::now());
        // A second request while one runs starts nothing.
        assert!(models.refresh(Engine::CLAUDE).started.is_empty());
        // Every other vendor is probed once, in whichever order they finish.
        let mut engines = Vec::new();
        while !models.probing.is_empty() {
            let probed = models.next().await;
            engines.push(probed.engine.as_str());
            // Saved: the only note is the one the refresh asked for.
            let notes = models.probed(probed, SystemTime::now());
            assert!(notes.iter().all(|n| n.starts_with("Fetched")), "{notes:?}");
        }
        engines.sort_unstable();
        assert_eq!(engines, ["antigravity", "codex", "opencode"]);
        let cached = Catalogs::load(&dir.path().join(octet_core::catalog::FILE));
        assert!(
            cached
                .get(Engine::CODEX, octet_core::Auth::Subscription)
                .is_some_and(|l| !l.models.is_empty())
        );
        // Fresh now: no probe.
        models.probe_stale(Engine::CLAUDE, SystemTime::now());
        assert!(models.probing.is_empty());
    }

    #[tokio::test]
    async fn a_binary_override_is_the_cli_probed() {
        let dir = temp("octet-models-binary");
        let mut models = Models::default();
        // Only Codex has an override; Claude would run its default CLI.
        // opencode and Antigravity get one that cannot start, so the test
        // never runs the real CLI, which would open a session in the user's
        // history.
        let mut prober = fake_prober(dir.path());
        prober.binaries.retain(|engine, _| *engine == Engine::CODEX);
        prober
            .binaries
            .insert(Engine::OPENCODE, dir.path().join("no-such-opencode"));
        prober
            .binaries
            .insert(Engine::ANTIGRAVITY, dir.path().join("no-such-agy"));
        models.attach(dir.path(), prober);
        models.probe_stale(Engine::CLAUDE, SystemTime::now());
        // The probes finish in any order; opencode's and Antigravity's fail
        // at once.
        let probed = loop {
            let probed = models.next().await;
            if probed.engine == Engine::CODEX {
                break probed;
            }
        };
        assert_eq!(probed.result.unwrap().models[0].selection, "fixture");
    }

    #[tokio::test]
    async fn refresh_says_which_lists_are_already_on_their_way() {
        let dir = temp("octet-models-refresh");
        let mut models = attached(dir.path());
        models.probe_stale(Engine::CLAUDE, SystemTime::now());
        let refreshed = models.refresh(Engine::CLAUDE);
        assert!(refreshed.started.is_empty());
        assert_eq!(
            refreshed.running,
            [Engine::CODEX, Engine::OPENCODE, Engine::ANTIGRAVITY]
        );
        // Those were asked for again, so their end is reported too.
        let mut notes = Vec::new();
        while !models.probing.is_empty() {
            let probed = models.next().await;
            notes.extend(models.probed(probed, SystemTime::now()));
        }
        assert_eq!(notes.len(), 3, "{notes:?}");
    }

    #[tokio::test]
    async fn refresh_notes_each_list_as_it_comes_in_or_fails() {
        let dir = temp("octet-models-refresh-done");
        let mut prober = fake_prober(dir.path());
        // An opencode that cannot start: its probe fails at once.
        prober
            .binaries
            .insert(Engine::OPENCODE, dir.path().join("no-such-opencode"));
        let mut models = Models::default();
        models.attach(dir.path(), prober);
        let refreshed = models.refresh(Engine::CLAUDE);
        assert_eq!(
            refreshed.started,
            [Engine::CODEX, Engine::OPENCODE, Engine::ANTIGRAVITY]
        );
        let mut notes = Vec::new();
        while !models.probing.is_empty() {
            let probed = models.next().await;
            notes.extend(models.probed(probed, SystemTime::now()));
        }
        notes.sort();
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(
            notes[0].starts_with("Could not fetch opencode's model list: "),
            "{notes:?}"
        );
        assert_eq!(notes[1], "Fetched antigravity's model list (3 models)");
        assert_eq!(notes[2], "Fetched codex's model list (2 models)");
    }

    #[test]
    fn an_unchanged_live_list_is_not_saved_again() {
        let dir = temp("octet-models-unchanged");
        let mut models = attached(dir.path());
        let file = dir.path().join(octet_core::catalog::FILE);
        let now = SystemTime::now();
        assert!(
            models
                .live(Engine::CLAUDE, vec![model("opus")], now)
                .is_none()
        );
        assert!(file.exists());
        std::fs::remove_file(&file).unwrap();
        assert!(
            models
                .live(Engine::CLAUDE, vec![model("opus")], now)
                .is_none()
        );
        assert!(!file.exists(), "the same list was written again");
    }

    #[test]
    fn the_demo_list_is_not_cached() {
        let dir = temp("octet-models-demo-live");
        let mut models = attached(dir.path());
        assert!(
            models
                .live(Engine::DEMO, vec![model("demo")], SystemTime::now())
                .is_none()
        );
        assert!(
            models
                .catalogs
                .get(Engine::DEMO, octet_core::Auth::Subscription)
                .is_none()
        );
        assert!(!dir.path().join(octet_core::catalog::FILE).exists());
    }

    #[tokio::test]
    async fn the_offline_demo_probes_nothing() {
        let dir = octet_testkit::TempDir::new("octet-models-demo");
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut models = attached(dir.path());
        models.probe_stale(Engine::DEMO, SystemTime::now());
        assert!(models.probing.is_empty(), "{:?}", models.probing);
    }

    #[test]
    fn a_failed_provider_is_not_probed_again_until_refresh() {
        let mut models = Models::default();
        models.failed.insert(Engine::CODEX, "not signed in".into());
        assert!(
            models
                .freshness(Engine::CODEX, false, SystemTime::now())
                .starts_with("unavailable: not signed in")
        );
        models.probe_stale(Engine::CLAUDE, SystemTime::now());
        assert!(models.probing.is_empty());
    }

    #[test]
    fn freshness_says_where_a_list_came_from() {
        let mut models = Models::default();
        let now = SystemTime::now();
        assert_eq!(models.freshness(Engine::CODEX, false, now), "not fetched");
        models.catalogs.set(
            Engine::CODEX,
            octet_core::Auth::Subscription,
            vec![model("a-1")],
            now - Duration::from_hours(2),
        );
        assert_eq!(
            models.freshness(Engine::CODEX, false, now),
            "cached 2 h ago"
        );
        assert_eq!(models.freshness(Engine::CODEX, true, now), "live");
    }

    #[test]
    fn names_put_the_active_provider_first_once_each() {
        let mut models = Models::default();
        let now = SystemTime::now();
        models.catalogs.set(
            Engine::CODEX,
            octet_core::Auth::Subscription,
            vec![model("gpt-6-astra")],
            now,
        );
        models.catalogs.set(
            Engine::CLAUDE,
            octet_core::Auth::Subscription,
            vec![model("opus"), model("opus")],
            now,
        );
        let names = models.names(Engine::CLAUDE);
        assert_eq!(
            names,
            [
                ("opus".into(), Engine::CLAUDE),
                ("gpt-6-astra".into(), Engine::CODEX)
            ]
        );
    }
}
