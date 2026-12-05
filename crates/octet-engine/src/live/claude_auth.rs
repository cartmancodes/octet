//! Key mode for Claude: the one place that reads the stored key and names
//! the variables Claude Code takes credentials from. The driver applies what
//! [`prepare`] returns to the `claude` child, and to nothing else.
use super::{Config, Prepared};
use crate::auth::{
    Auth, Secret, check_workspace,
    settings::{self, Settings},
    store::{self, KeyStore},
};
use std::ffi::OsString;

/// The variable Claude Code reads a key from, whichever kind of key it is.
pub const TOKEN_VAR: &str = "ANTHROPIC_AUTH_TOKEN";
/// The variable for a key meant for the plain API; key mode never sets it,
/// and removes it from the child.
pub const API_KEY_VAR: &str = "ANTHROPIC_API_KEY";
/// The variable holding a subscription login token; removed in key mode.
pub const OAUTH_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// The variable for extra request headers, which carries the workspace.
pub const HEADERS_VAR: &str = "ANTHROPIC_CUSTOM_HEADERS";

/// The text when the stored workspace ID is not a workspace ID. It never
/// shows the stored value.
const BAD_WORKSPACE: &str = concat!(
    "The stored workspace ID is not valid: run octet auth set-workspace ID, ",
    "or octet auth set-workspace --clear"
);

/// The text when key mode has no key to use.
const NO_KEY: &str = "No key stored: run octet auth set-key, or use --auth subscription";

/// The variables to set on the child, and the inherited ones to remove.
pub type ChildEnv = (Vec<(OsString, OsString)>, Vec<OsString>);

/// What the child's environment is in key mode: the variables to set, and
/// the inherited ones to remove (all four credential variables, so nothing
/// the shell exported can override or shadow the stored key). A workspace ID
/// is checked here, so no text of any other shape (a newline would add a
/// header) reaches the environment.
///
/// # Errors
/// The workspace ID is not of the right shape; the text does not repeat it.
pub fn key_env(key: &Secret, workspace: Option<&str>) -> Result<ChildEnv, String> {
    let mut set = vec![(OsString::from(TOKEN_VAR), OsString::from(key.expose()))];
    if let Some(id) = workspace {
        let id = check_workspace(id).map_err(|_| BAD_WORKSPACE.to_owned())?;
        set.push((
            OsString::from(HEADERS_VAR),
            OsString::from(format!("anthropic-workspace-id: {id}")),
        ));
    }
    let remove = [TOKEN_VAR, API_KEY_VAR, OAUTH_VAR, HEADERS_VAR]
        .into_iter()
        .map(OsString::from)
        .collect();
    Ok((set, remove))
}

/// Claude's `prepare` step: nothing in subscription mode; in key mode, the
/// stored key's environment.
///
/// # Errors
/// Why key mode cannot start: no data directory, unreadable settings, no key
/// stored, or the store's own failure.
pub(super) fn prepare(config: &Config) -> Result<Prepared, String> {
    if config.auth != Auth::Key {
        return Ok(Prepared::default());
    }
    let Some(data_dir) = &config.data_dir else {
        return Err("Key mode needs Octet's data directory".to_owned());
    };
    let settings = settings::load(data_dir)?;
    let Some(kind) = settings.key_store else {
        return Err(NO_KEY.to_owned());
    };
    prepare_with(config, &*store::open(kind, data_dir), &settings)
}

/// [`prepare`] with the store and settings given: the part tests can drive.
///
/// # Errors
/// No key stored, or the store's failure, in words to show.
pub(crate) fn prepare_with(
    config: &Config,
    store: &dyn KeyStore,
    settings: &Settings,
) -> Result<Prepared, String> {
    if config.auth != Auth::Key {
        return Ok(Prepared::default());
    }
    let key = store
        .read()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| NO_KEY.to_owned())?;
    let (env, env_remove) = key_env(&key, settings.workspace.as_deref())?;
    Ok(Prepared {
        env,
        env_remove,
        secret: Some(key),
        ..Prepared::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::StoreKind, live::Engine};

    const USER_KIND: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
    const API_KIND: &str = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz";
    const ALL: [&str; 4] = [TOKEN_VAR, API_KEY_VAR, OAUTH_VAR, HEADERS_VAR];

    struct MemStore(Option<Secret>);
    impl KeyStore for MemStore {
        fn kind(&self) -> StoreKind {
            StoreKind::File
        }
        fn read(&self) -> Result<Option<Secret>, store::StoreError> {
            Ok(self.0.clone())
        }
        fn write(&self, _: &Secret) -> Result<(), store::StoreError> {
            Ok(())
        }
        fn clear(&self) -> Result<(), store::StoreError> {
            Ok(())
        }
    }

    fn key(text: &str) -> Secret {
        crate::auth::check_key(text).unwrap()
    }

    fn key_config() -> Config {
        let mut config = Config::new(Engine::CLAUDE, "claude", "/w");
        config.auth = Auth::Key;
        config
    }

    fn os(text: &str) -> OsString {
        OsString::from(text)
    }

    #[test]
    fn both_key_kinds_use_the_token_variable() {
        for text in [USER_KIND, API_KIND] {
            let (set, _) = key_env(&key(text), None).unwrap();
            assert_eq!(set, vec![(os(TOKEN_VAR), os(text))]);
            assert!(set.iter().all(|(name, _)| name != API_KEY_VAR));
        }
    }

    #[test]
    fn key_mode_removes_inherited_credentials() {
        let (_, remove) = key_env(&key(USER_KIND), Some("wrkspc_abc")).unwrap();
        assert_eq!(remove, ALL.map(os).to_vec());
        let prepared = prepare_with(
            &key_config(),
            &MemStore(Some(key(API_KIND))),
            &Settings::default(),
        )
        .unwrap();
        assert_eq!(prepared.env_remove, ALL.map(os).to_vec());
        assert_eq!(prepared.env, vec![(os(TOKEN_VAR), os(API_KIND))]);
        assert_eq!(prepared.secret, Some(key(API_KIND)));
    }

    #[test]
    fn a_workspace_adds_the_header() {
        let (set, _) = key_env(&key(USER_KIND), Some("wrkspc_abc")).unwrap();
        assert_eq!(
            set,
            vec![
                (os(TOKEN_VAR), os(USER_KIND)),
                (os(HEADERS_VAR), os("anthropic-workspace-id: wrkspc_abc")),
            ]
        );
        let (set, _) = key_env(&key(USER_KIND), None).unwrap();
        assert!(set.iter().all(|(name, _)| name != HEADERS_VAR));
    }

    #[test]
    fn a_bad_workspace_never_reaches_the_environment() {
        for bad in [
            "wrkspc_a\nX-Evil: 1",
            "wrkspc_a\0b",
            "wrkspc_",
            "abc",
            "",
            " wrkspc_abc",
        ] {
            let error = key_env(&key(USER_KIND), Some(bad)).unwrap_err();
            assert!(
                error.contains("octet auth set-workspace --clear"),
                "{error}"
            );
            assert!(!error.contains("Evil"), "{error}");
            let mut settings = Settings::default();
            settings.workspace = Some(bad.to_owned());
            let prepared = prepare_with(&key_config(), &MemStore(Some(key(USER_KIND))), &settings);
            assert_eq!(prepared.unwrap_err(), error);
        }
    }

    #[test]
    fn subscription_mode_prepares_nothing() {
        let config = Config::new(Engine::CLAUDE, "claude", "/w");
        assert_eq!(config.auth, Auth::Subscription);
        let store = MemStore(Some(key(USER_KIND)));
        assert_eq!(
            prepare_with(&config, &store, &Settings::default()),
            Ok(Prepared::default())
        );
        assert_eq!(prepare(&config), Ok(Prepared::default()));
    }

    #[test]
    fn no_key_stored_says_what_to_run() {
        let text = "No key stored: run octet auth set-key, or use --auth subscription";
        assert_eq!(
            prepare_with(&key_config(), &MemStore(None), &Settings::default()).unwrap_err(),
            text
        );
        // No store recorded in the settings at all.
        let dir = octet_testkit::TempDir::new("octet-claude-auth-none");
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut config = key_config();
        config.data_dir = Some(dir.path().to_path_buf());
        assert_eq!(prepare(&config).unwrap_err(), text);
    }

    #[test]
    fn missing_data_dir_is_an_error() {
        assert_eq!(
            prepare(&key_config()).unwrap_err(),
            "Key mode needs Octet's data directory"
        );
    }

    #[test]
    fn prepare_reads_the_file_store_named_in_the_settings() {
        let dir = octet_testkit::TempDir::new("octet-claude-auth-file");
        std::fs::create_dir_all(dir.path()).unwrap();
        let store = store::open(StoreKind::File, dir.path());
        store.write(&key(USER_KIND)).unwrap();
        let mut settings = Settings::default();
        settings.claude_auth = Auth::Key;
        settings.workspace = Some("wrkspc_abc".to_owned());
        settings.key_store = Some(StoreKind::File);
        settings::save(dir.path(), &settings).unwrap();
        let mut config = key_config();
        config.data_dir = Some(dir.path().to_path_buf());
        let prepared = prepare(&config).unwrap();
        assert_eq!(prepared.env.len(), 2);
        assert_eq!(prepared.secret, Some(key(USER_KIND)));
        assert!(!format!("{prepared:?}").contains(USER_KIND));
    }
}
