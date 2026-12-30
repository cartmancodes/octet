//! The models a new session may be started with, as the `models` frame lists them: every
//! provider's last list from the desk's cache (`models.json`), then what the running sessions'
//! catalogs add. The hub only reads the cache; it never starts a vendor to fetch a list.
use crate::{launch, store};
use octet_core::{
    Engine,
    auth::settings,
    catalog::{self, Catalogs},
    remote::protocol::{MAX_MESSAGE, models_frame},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The most models listed for one provider, as the cache keeps them.
const PER_PROVIDER: usize = 256;

/// The cached lists, read again when a file they come from changes.
#[derive(Debug)]
pub(crate) struct Models {
    /// The data directory.
    directory: PathBuf,
    /// The cache's and the settings' stamps when they were last read.
    read: [Option<store::Stamp>; 2],
    /// The cached models as `ModelInfo` values.
    cached: Vec<Value>,
    /// The last frame [`offer`](Self::offer) made.
    offered: String,
}

impl Models {
    /// No lists yet; [`refresh`](Self::refresh) reads them.
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            read: [None, None],
            cached: Vec::new(),
            offered: String::new(),
        }
    }

    /// Reads the cached lists again if the cache or the stored sign-in changed; true if it did. A
    /// missing or damaged cache holds none.
    pub(crate) async fn refresh(&mut self) -> bool {
        // Before the read, so a write during it is seen next time.
        let now = [
            store::file_stamp(&self.directory.join(catalog::FILE)).await,
            store::file_stamp(&self.directory.join(settings::FILE)).await,
        ];
        if now == self.read {
            return false;
        }
        let directory = self.directory.clone();
        // Off the loop: the file is read and parsed whole.
        let Ok(cached) = tokio::task::spawn_blocking(move || cached(&directory)).await else {
            return false;
        };
        self.cached = cached;
        self.read = now;
        true
    }

    /// The [`frame`](Self::frame) now, and whether it differs from the last one made here.
    pub(crate) fn offer<'a>(
        &mut self,
        catalogs: impl Iterator<Item = &'a Value>,
    ) -> (String, bool) {
        let frame = self.frame(catalogs);
        let changed = frame != self.offered;
        if changed {
            self.offered.clone_from(&frame);
        }
        (frame, changed)
    }

    /// The `models` frame's text: the cached models, then those only the sessions' `catalogs`
    /// list.
    fn frame<'a>(&self, catalogs: impl Iterator<Item = &'a Value>) -> String {
        let live = catalogs
            .filter_map(|catalog| catalog.get("models")?.as_array())
            .flatten();
        bounded(merged(self.cached.iter().chain(live)))
    }
}

/// Every provider's list cached in `directory`. Claude has one for each sign-in: the one for the
/// stored default counts, which a session a phone starts signs in with, and none when that
/// cannot be read.
fn cached(directory: &Path) -> Vec<Value> {
    let lists = Catalogs::load(&directory.join(catalog::FILE));
    let auth = settings::load(directory).map(|settings| settings.claude_auth);
    Engine::ALL
        .iter()
        .copied()
        .filter_map(|engine| {
            let auth = match &auth {
                Ok(auth) => *auth,
                Err(_) if engine == Engine::CLAUDE => return None,
                Err(_) => octet_core::Auth::default(),
            };
            Some((engine, lists.get(engine, auth)?))
        })
        .flat_map(|(engine, listed)| {
            listed.models.iter().map(move |model| {
                json!({"engine": engine.as_str(), "selection": model.selection,
                    "name": model.name, "id": model.id.as_deref().unwrap_or_default()})
            })
        })
        .collect()
}

/// `models` by provider, the first of a selection kept: those of a provider a session can be
/// started with, whose name `start` would take.
fn merged<'a>(models: impl Iterator<Item = &'a Value>) -> Vec<Vec<Value>> {
    let vendors: Vec<Engine> = Engine::ALL
        .iter()
        .copied()
        .filter(|engine| engine.is_vendor())
        .collect();
    let mut lists: Vec<Vec<Value>> = vec![Vec::new(); vendors.len()];
    for model in models {
        let text = |key: &str| model.get(key).and_then(Value::as_str);
        let (Some(engine), Some(selection)) = (text("engine"), text("selection")) else {
            continue;
        };
        let Some(at) = vendors.iter().position(|vendor| vendor.as_str() == engine) else {
            continue;
        };
        let list = &mut lists[at];
        if list.len() < PER_PROVIDER
            && launch::startable_model(selection)
            && !list.iter().any(|had| had["selection"] == selection)
        {
            list.push(json!({"engine": engine, "selection": selection,
                "name": text("name").unwrap_or(selection), "id": text("id").unwrap_or_default()}));
        }
    }
    lists
}

/// The frame of `lists`, at most [`MAX_MESSAGE`] bytes: past that, the longest list loses its last
/// model until it fits, so no provider is crowded out by another's.
fn bounded(mut lists: Vec<Vec<Value>>) -> String {
    let text = |lists: &[Vec<Value>]| models_frame(&lists.concat()).to_string();
    let mut frame = text(&lists);
    let mut over = frame.len().saturating_sub(MAX_MESSAGE);
    while over > 0 {
        let Some(model) = lists
            .iter_mut()
            .max_by_key(|list| list.len())
            .and_then(Vec::pop)
        else {
            break;
        };
        over = over.saturating_sub(model.to_string().len());
        if over == 0 {
            frame = text(&lists);
            over = frame.len().saturating_sub(MAX_MESSAGE);
        }
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(engine: &str, count: usize, name: usize) -> Value {
        let models: Vec<Value> = (0..count)
            .map(|n| {
                json!({"engine": engine, "selection": format!("{engine}-{n}"),
                    "name": "n".repeat(name), "id": ""})
            })
            .collect();
        json!({ "models": models })
    }

    fn counts(frame: &str) -> [usize; 2] {
        let frame: Value = serde_json::from_str(frame).unwrap();
        let models = frame["models"].as_array().unwrap();
        ["claude", "opencode"].map(|engine| models.iter().filter(|m| m["engine"] == engine).count())
    }

    #[test]
    fn a_long_list_is_cut_to_the_message_limit_and_crowds_no_other_out() {
        let models = Models::new(PathBuf::new());
        let few = listing("claude", 15, 400);
        let many = listing("opencode", 300, 500);
        let frame = models.frame([&many, &few].into_iter());
        assert!(frame.len() <= MAX_MESSAGE, "{}", frame.len());
        assert!(frame.len() > MAX_MESSAGE - 1024, "{}", frame.len());
        let [claude, opencode] = counts(&frame);
        assert_eq!(claude, 15);
        assert!(opencode > 100 && opencode < PER_PROVIDER, "{opencode}");
        // Short names fit, up to the limit for one provider.
        let short = listing("opencode", 300, 4);
        assert_eq!(
            counts(&models.frame([&short].into_iter())),
            [0, PER_PROVIDER]
        );
    }

    #[test]
    fn with_an_unreadable_sign_in_only_claudes_cached_list_is_left_out() {
        let dir = octet_testkit::TempDir::new("hub-models");
        std::fs::create_dir_all(dir.path()).unwrap();
        let lists = r#"{"claude":{"fetched":5,"models":[{"selection":"opus"}]},
            "codex":{"fetched":5,"models":[{"selection":"gpt"}]}}"#;
        std::fs::write(dir.path().join(catalog::FILE), lists).unwrap();
        let engines = || -> Vec<Value> {
            let models = cached(dir.path());
            models.iter().map(|m| m["engine"].clone()).collect()
        };
        assert_eq!(engines(), ["codex", "claude"]);
        std::fs::write(dir.path().join(settings::FILE), "{not json").unwrap();
        assert_eq!(engines(), ["codex"]);
    }
}
