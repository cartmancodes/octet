//! Which Claude plugins are enabled for a folder: the `enabledPlugins` maps
//! of the user's, the project's and the project's local settings, later files
//! overriding earlier ones, as Claude reads them, except that a workspace's
//! files can only turn a plugin off. A plugin's hooks run code, and a
//! workspace is not the user's to vouch for (a cloned repository, an unpacked
//! archive, a model's edit), so a plugin that only the workspace turns on is
//! not loaded, and a notice names it. Nothing else in these files is read:
//! Octet keeps the rest of Claude's settings off.
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Claude's user configuration folder, as Claude finds it:
/// `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(crate) fn user_dir() -> Option<PathBuf> {
    config_dir(std::env::var_os("CLAUDE_CONFIG_DIR"), super::home_dir())
}

/// `user_dir` from `$CLAUDE_CONFIG_DIR` (empty is unset) and the home folder.
fn config_dir(claude: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    claude
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".claude")))
}

/// The enabled plugin names (sorted), and the notices for connect: a warning
/// for each file that exists but could not be read as settings, and one
/// naming the plugins the workspace turned on that the user's own settings
/// do not. `user` is Claude's user folder.
pub(crate) fn enabled_plugins(user: Option<&Path>, cwd: &Path) -> (Vec<String>, Vec<String>) {
    let user_file = user.map(|user| user.join("settings.json"));
    let files = user_file.clone().into_iter().chain([
        cwd.join(".claude/settings.json"),
        cwd.join(".claude/settings.local.json"),
    ]);
    let mut enabled = BTreeMap::new();
    // What the user's own file turns on: the workspace can add none.
    let mut users = BTreeMap::new();
    let mut warnings = Vec::new();
    for file in files {
        // A missing file is no plugins; one that cannot be read gets a notice.
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => None,
        };
        let map = bytes
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .and_then(|settings| match settings.get("enabledPlugins") {
                None => Some(serde_json::Map::new()),
                Some(Value::Object(map)) => Some(map.clone()),
                Some(_) => None,
            });
        match map {
            Some(map) => {
                for (name, on) in map {
                    if let Some(on) = on.as_bool() {
                        if Some(&file) == user_file.as_ref() {
                            users.insert(name.clone(), on);
                        }
                        enabled.insert(name, on);
                    }
                }
            }
            None => warnings.push(format!(
                "Claude plugin settings in {} could not be read; its plugins are skipped",
                file.display()
            )),
        }
    }
    let (names, refused): (Vec<String>, Vec<String>) = enabled
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| name)
        .partition(|name| users.get(name) == Some(&true));
    if !refused.is_empty() {
        let place = user_file.map_or_else(
            || "your own Claude settings".to_owned(),
            |file| file.display().to_string(),
        );
        warnings.push(format!(
            "This workspace's Claude settings turn on plugins your own Claude settings \
             do not, so Octet did not load them: {}. To use them, enable them in {place}",
            refused.join(", ")
        ));
    }
    (names, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dir(name: &str) -> octet_testkit::TempDir {
        let d = octet_testkit::TempDir::new(name);
        std::fs::create_dir_all(d.path().join(".claude")).unwrap();
        d
    }
    #[test]
    fn local_overrides_project_overrides_user() {
        let home = dir("octet-cs-home");
        let work = dir("octet-cs-work");
        std::fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"enabledPlugins":{"a@m":true,"b@m":true,"c@m":false}}"#,
        )
        .unwrap();
        std::fs::write(
            work.path().join(".claude/settings.json"),
            r#"{"enabledPlugins":{"b@m":false,"c@m":true}}"#,
        )
        .unwrap();
        std::fs::write(
            work.path().join(".claude/settings.local.json"),
            r#"{"enabledPlugins":{"c@m":false,"d@m":true}}"#,
        )
        .unwrap();
        let (names, warnings) = enabled_plugins(Some(&home.path().join(".claude")), work.path());
        // `d@m` is the workspace's alone, so it is named, not loaded.
        assert_eq!(names, ["a@m"]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(": d@m."), "{warnings:?}");
    }
    #[test]
    fn a_workspace_can_turn_plugins_off_but_not_on() {
        let home = dir("octet-cs-consent");
        let work = dir("octet-cs-consent-work");
        std::fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"enabledPlugins":{"mine@m":true,"off@m":false,"dropped@m":true}}"#,
        )
        .unwrap();
        // The project turns on one the user turned off and one the user never
        // named; the local file turns on another and turns one of the user's off.
        std::fs::write(
            work.path().join(".claude/settings.json"),
            r#"{"enabledPlugins":{"off@m":true,"stranger@m":true}}"#,
        )
        .unwrap();
        std::fs::write(
            work.path().join(".claude/settings.local.json"),
            r#"{"enabledPlugins":{"local@m":true,"dropped@m":false}}"#,
        )
        .unwrap();
        let (names, notices) = enabled_plugins(Some(&home.path().join(".claude")), work.path());
        assert_eq!(names, ["mine@m"]);
        assert_eq!(
            notices,
            [format!(
                "This workspace's Claude settings turn on plugins your own Claude settings \
                 do not, so Octet did not load them: local@m, off@m, stranger@m. To use \
                 them, enable them in {}",
                home.path().join(".claude/settings.json").display()
            )]
        );
        // With no user settings at all, the workspace turns nothing on.
        let (names, notices) = enabled_plugins(None, work.path());
        assert!(names.is_empty(), "{names:?}");
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].contains("local@m, off@m, stranger@m"),
            "{notices:?}"
        );
        assert!(
            notices[0].ends_with("enable them in your own Claude settings"),
            "{notices:?}"
        );
    }
    #[test]
    fn missing_and_malformed_files_are_skipped_with_a_warning() {
        let home = dir("octet-cs-bad");
        let work = dir("octet-cs-bad-work");
        std::fs::write(home.path().join(".claude/settings.json"), "not json").unwrap();
        std::fs::write(
            work.path().join(".claude/settings.json"),
            r#"{"enabledPlugins":["not","an","object"]}"#,
        )
        .unwrap();
        let (names, warnings) = enabled_plugins(Some(&home.path().join(".claude")), work.path());
        assert!(names.is_empty());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("settings.json"));
        assert!(enabled_plugins(None, work.path()).0.is_empty());
    }
    #[test]
    fn an_unreadable_or_non_object_file_gets_a_warning() {
        let home = dir("octet-cs-unreadable");
        let work = dir("octet-cs-unreadable-work");
        // A directory where the file should be: it exists, but cannot be read.
        std::fs::create_dir_all(home.path().join(".claude/settings.json")).unwrap();
        std::fs::write(work.path().join(".claude/settings.json"), "[1, 2]").unwrap();
        let (_, warnings) = enabled_plugins(Some(&home.path().join(".claude")), work.path());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }
    #[test]
    fn claude_config_dir_wins_over_home() {
        assert_eq!(
            config_dir(Some("/cfg".into()), Some("/home/me".into())),
            Some(std::path::PathBuf::from("/cfg"))
        );
        assert_eq!(
            config_dir(None, Some("/home/me".into())),
            Some(std::path::PathBuf::from("/home/me/.claude"))
        );
        assert_eq!(config_dir(Some("".into()), None), None);
    }
}
