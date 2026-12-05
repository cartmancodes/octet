//! Each provider's model list as its CLI last reported it, cached on disk so
//! `/model` can offer every provider's models. Nothing here names a vendor:
//! the lists come from the providers, and their prefixes are learned from them.
use crate::{Auth, Engine, ModelInfo};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::{self, Write as _},
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The cache file's name, in Octet's data directory.
pub const FILE: &str = "models.json";
/// A list this old is fetched again when next needed.
pub const STALE_AFTER: Duration = Duration::from_hours(24);
/// The most models kept per provider, as the drivers cap a live list.
const MAX_MODELS: usize = 256;
/// Saves made by this process, so each writes its own temporary file.
static SAVES: AtomicU64 = AtomicU64::new(0);

/// One provider's list and when it was fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The models, in the provider's order.
    pub models: Vec<ModelInfo>,
    /// When the provider reported them.
    pub fetched: SystemTime,
}

/// Every provider's last list. Claude keeps one per sign-in, since a key and
/// a subscription may see different models; every other provider has one.
/// The file names Claude's subscription list `claude` (as it always has) and
/// its key list `claude:key`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalogs {
    lists: HashMap<(Engine, Auth), Listed>,
}

/// The cache key of `engine`'s list for the sign-in `auth`: only Claude has
/// a list per sign-in, so any other provider's is the subscription's.
fn slot(engine: Engine, auth: Auth) -> (Engine, Auth) {
    if engine == Engine::CLAUDE {
        (engine, auth)
    } else {
        (engine, Auth::Subscription)
    }
}

/// The name of a list in the file: the provider's, then `:key` for Claude's
/// list for a key.
fn entry_name(engine: Engine, auth: Auth) -> String {
    match auth {
        Auth::Subscription => engine.as_str().to_owned(),
        Auth::Key => format!("{}:{}", engine.as_str(), Auth::Key.label()),
    }
}

/// The provider and sign-in a file's entry name stands for; `None` for a
/// provider that does not exist, an unknown suffix, or a sign-in on a
/// provider that has only one.
fn parse_entry_name(name: &str) -> Option<(Engine, Auth)> {
    let (provider, suffix) = match name.split_once(':') {
        Some((provider, suffix)) => (provider, Some(suffix)),
        None => (name, None),
    };
    let engine = Engine::parse(provider).filter(|engine| engine.is_vendor())?;
    match suffix {
        None => Some((engine, Auth::Subscription)),
        Some(suffix) if suffix == Auth::Key.label() && engine == Engine::CLAUDE => {
            Some((engine, Auth::Key))
        }
        Some(_) => None,
    }
}

impl Catalogs {
    /// The lists cached at `path`. A missing or malformed file, or a bad
    /// entry in it, is skipped: the cache only ever saves a fetch.
    pub fn load(path: &Path) -> Self {
        let Some(root) = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            return Self::default();
        };
        let mut lists = HashMap::new();
        for (name, entry) in root.as_object().into_iter().flatten() {
            let Some(key) = parse_entry_name(name) else {
                continue;
            };
            // A time the clock cannot hold is a bad entry, not a crash.
            let Some(fetched) = fetched_at(&entry["fetched"]) else {
                continue;
            };
            let models = entry["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(model_from_json)
                .take(MAX_MODELS)
                .collect();
            lists.insert(key, Listed { models, fetched });
        }
        Self { lists }
    }

    /// Writes the lists to `path`: a private temporary file renamed over it,
    /// so a reader or another window never sees half a file. A list another
    /// window saved there more recently is kept, and adopted here too.
    ///
    /// # Errors
    ///
    /// The file could not be written or renamed.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        for (key, theirs) in Self::load(path).lists {
            if self
                .lists
                .get(&key)
                .is_none_or(|mine| mine.fetched < theirs.fetched)
            {
                self.lists.insert(key, theirs);
            }
        }
        let mut root = Map::new();
        for ((engine, auth), listed) in &self.lists {
            let seconds = seconds(listed.fetched);
            let models: Vec<Value> = listed.models.iter().map(model_to_json).collect();
            root.insert(
                entry_name(*engine, *auth),
                json!({"fetched": seconds, "models": models}),
            );
        }
        let bytes = serde_json::to_vec(&Value::Object(root)).map_err(io::Error::other)?;
        write_private(path, &bytes)
    }

    /// Replaces `engine`'s list for `auth` (Claude's sign-in; any other
    /// provider's list is the same whatever `auth` is).
    pub fn set(&mut self, engine: Engine, auth: Auth, mut models: Vec<ModelInfo>, at: SystemTime) {
        models.truncate(MAX_MODELS);
        self.lists.insert(
            slot(engine, auth),
            Listed {
                models,
                fetched: at,
            },
        );
    }

    /// `engine`'s list for `auth`, if one was ever fetched.
    pub fn get(&self, engine: Engine, auth: Auth) -> Option<&Listed> {
        self.lists.get(&slot(engine, auth))
    }

    /// Whether `engine`'s list is missing or older than `STALE_AFTER` (a
    /// time in the future, from a changed clock, counts as stale).
    pub fn stale(&self, engine: Engine, auth: Auth, now: SystemTime) -> bool {
        is_stale(self.get(engine, auth).map(|listed| listed.fetched), now)
    }

    /// The providers whose list has `name` as a selection or full ID, with
    /// Claude's list for `auth`.
    pub fn owners(&self, name: &str, auth: Auth) -> Vec<Engine> {
        vendors()
            .filter(|engine| {
                self.get(*engine, auth).is_some_and(|listed| {
                    listed
                        .models
                        .iter()
                        .any(|m| m.selection == name || m.id.as_deref() == Some(name))
                })
            })
            .collect()
    }

    /// The providers listing an ID of the form `sub/<name>`, with that full
    /// ID: `opencode/glm-5.3-flash-free` for `glm-5.3-flash-free`. The match
    /// is exact and case-sensitive, on what follows the ID's last `/`. Claude's
    /// list is the one for `auth`.
    pub fn suffix_owners(&self, name: &str, auth: Auth) -> Vec<(Engine, String)> {
        vendors()
            .flat_map(|engine| {
                self.get(engine, auth).into_iter().flat_map(move |listed| {
                    listed.models.iter().filter_map(move |m| {
                        let id = m.id.as_deref().unwrap_or(&m.selection);
                        let (_, suffix) = id.rsplit_once('/')?;
                        (!name.is_empty() && suffix == name).then(|| (engine, id.to_owned()))
                    })
                })
            })
            .collect()
    }

    /// The providers whose listed IDs share `name`'s leading word (up to its
    /// first `-`): `gpt` for `gpt-5.5` when a provider lists `gpt-6-astra`.
    pub fn prefix_owners(&self, name: &str, auth: Auth) -> Vec<Engine> {
        let Some((word, _)) = name.split_once('-') else {
            return Vec::new();
        };
        vendors()
            .filter(|engine| {
                self.get(*engine, auth).is_some_and(|listed| {
                    listed.models.iter().any(|m| {
                        m.id.as_deref()
                            .unwrap_or(&m.selection)
                            .split_once('-')
                            .is_some_and(|(lead, _)| !lead.is_empty() && lead == word)
                    })
                })
            })
            .collect()
    }
}

/// Whether a list fetched at `fetched` (`None`: never) should be fetched
/// again: missing, older than [`STALE_AFTER`], or from a time ahead of the
/// clock (a changed clock).
pub fn is_stale(fetched: Option<SystemTime>, now: SystemTime) -> bool {
    fetched.is_none_or(|fetched| {
        now.duration_since(fetched)
            .map_or(true, |age| age >= STALE_AFTER)
    })
}

/// Writes `bytes` to `path` through a private (0600) temporary file renamed
/// over it, so a reader or another window never sees half a file.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // One temporary name per save: parallel savers never share it.
    let temporary = path.with_extension(format!(
        "json.{}.{}.tmp",
        std::process::id(),
        SAVES.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Cached text as the drivers keep a live list's: control characters become
/// spaces, and over-long text is cut rather than lost.
pub(crate) fn cached_text(value: &Value, limit: usize) -> String {
    let mut text: String = value
        .as_str()
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    text.truncate(text.floor_char_boundary(limit));
    text
}

/// When an entry was fetched, if the clock can hold it.
pub(crate) fn fetched_at(value: &Value) -> Option<SystemTime> {
    value
        .as_u64()
        .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
}

/// `at` as whole seconds since the epoch, for the file.
pub(crate) fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Every vendor provider, in table order.
fn vendors() -> impl Iterator<Item = Engine> {
    Engine::ALL
        .iter()
        .copied()
        .filter(|engine| engine.is_vendor())
}

/// A cached model, if it is a usable one.
fn model_from_json(value: &Value) -> Option<ModelInfo> {
    let valid = |s: &&str| octet_engine::live::valid_identifier(s);
    let selection = value["selection"].as_str().filter(valid)?;
    let text = |key: &str, limit: usize| cached_text(&value[key], limit);
    Some(ModelInfo {
        selection: selection.to_owned(),
        id: value["id"].as_str().filter(valid).map(str::to_owned),
        name: text("name", 512),
        description: text("description", 2048),
    })
}

fn model_to_json(model: &ModelInfo) -> Value {
    json!({
        "selection": model.selection,
        "id": model.id,
        "name": model.name,
        "description": model.description,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn model(selection: &str, id: Option<&str>) -> ModelInfo {
        ModelInfo {
            selection: selection.into(),
            id: id.map(Into::into),
            name: selection.to_uppercase(),
            description: String::new(),
        }
    }
    fn sample() -> Catalogs {
        let mut c = Catalogs::default();
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000);
        c.set(
            Engine::CLAUDE,
            Auth::Subscription,
            vec![
                model("default", Some("claude-fable-5-1")),
                model("opus", Some("claude-opus-5-5")),
            ],
            at,
        );
        c.set(
            Engine::CODEX,
            Auth::Subscription,
            vec![
                model("gpt-6-astra", Some("gpt-6-astra")),
                model("gpt-5.6-sol", Some("gpt-5.6-sol")),
            ],
            at,
        );
        c
    }

    #[test]
    fn owners_are_found_by_selection_or_id() {
        let c = sample();
        assert_eq!(c.owners("opus", Auth::Subscription), [Engine::CLAUDE]);
        assert_eq!(
            c.owners("claude-opus-5-5", Auth::Subscription),
            [Engine::CLAUDE]
        );
        assert_eq!(c.owners("gpt-6-astra", Auth::Subscription), [Engine::CODEX]);
        assert!(c.owners("gpt-5.5", Auth::Subscription).is_empty());
    }

    #[test]
    fn prefixes_are_learned_from_listed_ids() {
        let c = sample();
        assert_eq!(
            c.prefix_owners("gpt-5.5", Auth::Subscription),
            [Engine::CODEX]
        );
        assert_eq!(
            c.prefix_owners("claude-opus-9", Auth::Subscription),
            [Engine::CLAUDE]
        );
        assert!(
            c.prefix_owners("mistral-large", Auth::Subscription)
                .is_empty()
        );
        assert!(
            c.prefix_owners("opus", Auth::Subscription).is_empty(),
            "a name without a leading word"
        );
    }

    #[test]
    fn suffixes_are_matched_after_the_last_slash() {
        let mut c = sample();
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000);
        c.set(
            Engine::OPENCODE,
            Auth::Subscription,
            vec![
                model("opencode/glm-fixture", None),
                model("openai/gpt-fixture", Some("openai/gpt-fixture")),
                model("a/b/deep", None),
            ],
            at,
        );
        assert_eq!(
            c.suffix_owners("glm-fixture", Auth::Subscription),
            [(Engine::OPENCODE, "opencode/glm-fixture".to_owned())]
        );
        assert_eq!(
            c.suffix_owners("gpt-fixture", Auth::Subscription),
            [(Engine::OPENCODE, "openai/gpt-fixture".to_owned())]
        );
        assert_eq!(
            c.suffix_owners("deep", Auth::Subscription),
            [(Engine::OPENCODE, "a/b/deep".to_owned())]
        );
        assert!(
            c.suffix_owners("GLM-fixture", Auth::Subscription)
                .is_empty(),
            "case matters"
        );
        assert!(
            c.suffix_owners("glm", Auth::Subscription).is_empty(),
            "the whole suffix only"
        );
        assert!(
            c.suffix_owners("opus", Auth::Subscription).is_empty(),
            "an ID without a slash"
        );
        assert!(c.suffix_owners("", Auth::Subscription).is_empty());
    }

    #[test]
    fn a_list_is_stale_when_missing_or_a_day_old() {
        let c = sample();
        let fetched = c.get(Engine::CODEX, Auth::Subscription).unwrap().fetched;
        assert!(!c.stale(
            Engine::CODEX,
            Auth::Subscription,
            fetched + Duration::from_secs(60)
        ));
        assert!(c.stale(Engine::CODEX, Auth::Subscription, fetched + STALE_AFTER));
        assert!(Catalogs::default().stale(Engine::CODEX, Auth::Subscription, fetched));
    }

    #[test]
    fn the_cache_round_trips_privately() {
        use std::os::unix::fs::PermissionsExt;
        let dir = octet_testkit::TempDir::new("octet-catalog");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        sample().save(&path).unwrap();
        assert_eq!(Catalogs::load(&path), sample());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_bad_cache_is_skipped_entry_by_entry() {
        let dir = octet_testkit::TempDir::new("octet-catalog-bad");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Catalogs::load(&path), Catalogs::default());
        std::fs::write(
            &path,
            r#"{"codex":{"fetched":5,"models":[{"selection":"gpt-ok","name":"ok"},{"selection":"bad\u0007"},{"selection":7}]},
                "demo":{"fetched":5,"models":[{"selection":"x"}]},
                "nobody":{"fetched":5,"models":[]},
                "claude":{"fetched":"soon","models":[]}}"#,
        )
        .unwrap();
        let loaded = Catalogs::load(&path);
        let codex = loaded.get(Engine::CODEX, Auth::Subscription).unwrap();
        assert_eq!(codex.models.len(), 1);
        assert_eq!(codex.models[0].selection, "gpt-ok");
        assert!(loaded.get(Engine::CLAUDE, Auth::Subscription).is_none());
        assert!(loaded.get(Engine::DEMO, Auth::Subscription).is_none());
    }

    #[test]
    fn key_and_subscription_lists_are_kept_apart() {
        let dir = octet_testkit::TempDir::new("octet-catalog-auth");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut c = sample();
        c.set(
            Engine::CLAUDE,
            Auth::Key,
            vec![model("sonnet", Some("claude-sonnet-5-5"))],
            at,
        );
        let claude = |c: &Catalogs, auth| {
            c.get(Engine::CLAUDE, auth)
                .map(|listed| listed.models[0].selection.clone())
        };
        assert_eq!(claude(&c, Auth::Subscription).as_deref(), Some("default"));
        assert_eq!(claude(&c, Auth::Key).as_deref(), Some("sonnet"));
        // Lookups by name see the list of the sign-in asked about.
        assert_eq!(c.owners("sonnet", Auth::Key), [Engine::CLAUDE]);
        assert!(c.owners("sonnet", Auth::Subscription).is_empty());
        assert_eq!(c.owners("opus", Auth::Subscription), [Engine::CLAUDE]);
        assert!(c.owners("opus", Auth::Key).is_empty());
        assert_eq!(
            c.prefix_owners("claude-opus-9", Auth::Subscription),
            [Engine::CLAUDE]
        );
        assert!(c.suffix_owners("sonnet", Auth::Key).is_empty());
        // One list going stale does not stale the other.
        let now = at + Duration::from_secs(60);
        assert!(c.stale(Engine::CLAUDE, Auth::Key, at + STALE_AFTER));
        assert!(!c.stale(Engine::CLAUDE, Auth::Key, now));
        let mut only_subscription = sample();
        assert!(only_subscription.stale(Engine::CLAUDE, Auth::Key, now));
        only_subscription.set(Engine::CLAUDE, Auth::Key, Vec::new(), at);
        assert!(!only_subscription.stale(Engine::CLAUDE, Auth::Key, now));
        // Another provider has one list, whatever sign-in asks for it.
        assert_eq!(
            c.get(Engine::CODEX, Auth::Key),
            c.get(Engine::CODEX, Auth::Subscription)
        );
        assert!(c.get(Engine::CODEX, Auth::Key).is_some());
        c.set(Engine::CODEX, Auth::Key, vec![model("gpt-new", None)], at);
        assert_eq!(
            c.get(Engine::CODEX, Auth::Subscription).unwrap().models[0].selection,
            "gpt-new"
        );
        // The file names them apart, and both come back.
        c.save(&path).unwrap();
        let root: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut names: Vec<&str> = root
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["claude", "claude:key", "codex"]);
        assert_eq!(Catalogs::load(&path), c);
    }

    #[test]
    fn an_old_cache_loads_as_subscription() {
        let dir = octet_testkit::TempDir::new("octet-catalog-old");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"claude":{"fetched":5,"models":[{"selection":"opus"}]},
                "codex":{"fetched":5,"models":[{"selection":"gpt-ok"}]}}"#,
        )
        .unwrap();
        let loaded = Catalogs::load(&path);
        let listed = loaded.get(Engine::CLAUDE, Auth::Subscription).unwrap();
        assert_eq!(listed.models[0].selection, "opus");
        assert!(loaded.get(Engine::CLAUDE, Auth::Key).is_none());
        assert!(loaded.get(Engine::CODEX, Auth::Subscription).is_some());
        // Saved again, the names are the same.
        let mut loaded = loaded;
        loaded.save(&path).unwrap();
        let root: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(root.get("claude").is_some() && root.get("claude:key").is_none());
    }

    #[test]
    fn an_unknown_suffix_is_skipped() {
        let dir = octet_testkit::TempDir::new("octet-catalog-suffix");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"claude:foo":{"fetched":5,"models":[{"selection":"a"}]},
                "claude:":{"fetched":5,"models":[{"selection":"b"}]},
                "claude:subscription":{"fetched":5,"models":[{"selection":"c"}]},
                "claude:key:key":{"fetched":5,"models":[{"selection":"d"}]},
                "codex:key":{"fetched":5,"models":[{"selection":"e"}]},
                "nobody:key":{"fetched":5,"models":[{"selection":"f"}]},
                "demo:key":{"fetched":5,"models":[{"selection":"g"}]},
                "claude:key":{"fetched":5,"models":[{"selection":"ok"}]}}"#,
        )
        .unwrap();
        let loaded = Catalogs::load(&path);
        assert_eq!(loaded.lists.len(), 1, "{loaded:?}");
        assert_eq!(
            loaded.get(Engine::CLAUDE, Auth::Key).unwrap().models[0].selection,
            "ok"
        );
    }

    #[test]
    fn a_save_keeps_a_newer_list_from_another_window() {
        let dir = octet_testkit::TempDir::new("octet-catalog-merge");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        let old = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let newer = old + Duration::from_secs(100);
        // Another window saved a newer Codex list.
        let mut other = Catalogs::default();
        other.set(
            Engine::CODEX,
            Auth::Subscription,
            vec![model("gpt-new", None)],
            newer,
        );
        other.save(&path).unwrap();
        // This window still holds the older one, and a Claude list.
        let mut mine = sample();
        mine.save(&path).unwrap();
        let saved = Catalogs::load(&path);
        assert_eq!(
            saved.get(Engine::CODEX, Auth::Subscription).unwrap().models[0].selection,
            "gpt-new"
        );
        assert!(saved.get(Engine::CLAUDE, Auth::Subscription).is_some());
        assert_eq!(
            mine.get(Engine::CODEX, Auth::Subscription).unwrap().fetched,
            newer,
            "and this window learns it"
        );
    }

    #[test]
    fn long_and_multiline_text_is_kept_cleaned() {
        let dir = octet_testkit::TempDir::new("octet-catalog-long");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        let name = format!("{}\nsecond line", "n".repeat(400));
        let description = "d".repeat(1500);
        let mut c = Catalogs::default();
        c.set(
            Engine::CODEX,
            Auth::Subscription,
            vec![ModelInfo {
                selection: "gpt-x".into(),
                id: None,
                name: name.clone(),
                description: description.clone(),
            }],
            UNIX_EPOCH + Duration::from_secs(5),
        );
        c.save(&path).unwrap();
        let loaded = Catalogs::load(&path);
        let m = &loaded
            .get(Engine::CODEX, Auth::Subscription)
            .unwrap()
            .models[0];
        assert_eq!(m.name, name.replace('\n', " "));
        assert_eq!(m.description, description);
    }

    #[test]
    fn a_time_past_the_clock_is_skipped() {
        let dir = octet_testkit::TempDir::new("octet-catalog-far");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"codex":{"fetched":18446744073709551615,"models":[{"selection":"gpt-ok"}]}}"#,
        )
        .unwrap();
        assert!(
            Catalogs::load(&path)
                .get(Engine::CODEX, Auth::Subscription)
                .is_none()
        );
    }

    #[test]
    fn parallel_saves_leave_a_whole_file() {
        let dir = octet_testkit::TempDir::new("octet-catalog-race");
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join(FILE);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..20 {
                        sample().save(&path).unwrap();
                    }
                });
            }
        });
        assert_eq!(Catalogs::load(&path), sample());
    }
}
