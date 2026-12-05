//! `<data dir>/settings.json`: what Octet remembers about how Claude is
//! signed in to. Settings it does not know yet are kept, so a later version's
//! choices survive a save by this one.
use super::{Auth, StoreKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// The file's name inside the data folder.
pub const FILE: &str = "settings.json";

/// Numbers temporary file names, so two saves in one process never share one.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// What the settings file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// How Claude is signed in to.
    #[serde(default)]
    pub claude_auth: Auth,
    /// The Anthropic workspace a key's usage is billed to; `None` for the
    /// key's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Where the key is kept; `None` until one is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_store: Option<StoreKind>,
    /// Settings this version does not know, kept as they were.
    #[serde(flatten)]
    other: Map<String, Value>,
}

/// Reads the settings from `data_dir`. A missing file gives the defaults.
///
/// # Errors
///
/// When the file cannot be read or is not settings; the text names its path.
pub fn load(data_dir: &Path) -> Result<Settings, String> {
    let path = data_dir.join(FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default());
        }
        Err(error) => return Err(format!("Could not read {}: {error}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not valid settings: {error}", path.display()))
}

/// Writes the settings to `data_dir`: to a private temporary file in the same
/// folder, which is then renamed over the old settings.
///
/// # Errors
///
/// When the file cannot be written; the text names its path.
pub fn save(data_dir: &Path, settings: &Settings) -> Result<(), String> {
    let path = data_dir.join(FILE);
    let failed =
        |error: &dyn std::fmt::Display| format!("Could not write {}: {error}", path.display());
    let mut text = serde_json::to_string_pretty(settings).map_err(|error| failed(&error))?;
    text.push('\n');
    let temp = data_dir.join(format!(
        "{FILE}.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|error| {
            // Removing a temporary file this call may not even have made.
            let _ = std::fs::remove_file(&temp);
            failed(&error)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use octet_testkit::TempDir;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn settings_round_trip_and_keep_unknown_fields() {
        let dir = TempDir::new("octet-auth-settings");
        std::fs::create_dir_all(dir.path()).unwrap();
        let settings = Settings {
            claude_auth: Auth::Key,
            workspace: Some("wrkspc_01GpUkrzzqwEzhDNC4kqVigJ".to_owned()),
            key_store: Some(StoreKind::File),
            ..Settings::default()
        };
        save(dir.path(), &settings).unwrap();
        assert_eq!(load(dir.path()).unwrap(), settings);

        std::fs::write(dir.path().join(FILE), r#"{"other":1}"#).unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.claude_auth, Auth::Subscription);
        save(dir.path(), &loaded).unwrap();
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["other"], 1);
    }

    #[test]
    fn missing_settings_are_default() {
        let dir = TempDir::new("octet-auth-settings-missing");
        assert_eq!(load(dir.path()).unwrap(), Settings::default());
    }

    #[test]
    fn malformed_settings_name_their_path() {
        let dir = TempDir::new("octet-auth-settings-bad");
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(dir.path().join(FILE), "{not json").unwrap();
        let error = load(dir.path()).unwrap_err();
        assert!(error.contains(FILE), "{error}");
        assert!(error.contains(&dir.path().display().to_string()), "{error}");
    }

    #[test]
    fn settings_file_is_owner_only() {
        let dir = TempDir::new("octet-auth-settings-mode");
        std::fs::create_dir_all(dir.path()).unwrap();
        save(dir.path(), &Settings::default()).unwrap();
        let mode = std::fs::metadata(dir.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file is left behind");
    }
}
