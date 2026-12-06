//! Key mode for Claude: the one place that reads the stored key and names
//! the variables Claude Code takes credentials from. The driver applies what
//! [`prepare`] returns to the `claude` child, and to nothing else.
use super::{Config, Prepared};
use crate::auth::{
    Auth, NO_KEY, Secret, check_key, check_workspace,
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
/// The variable that sends Claude Code's requests to another endpoint.
pub const BASE_URL_VAR: &str = "ANTHROPIC_BASE_URL";
/// The switch that sends Claude Code's requests to Amazon Bedrock.
pub const BEDROCK_VAR: &str = "CLAUDE_CODE_USE_BEDROCK";
/// The switch that sends Claude Code's requests to Google Vertex AI.
pub const VERTEX_VAR: &str = "CLAUDE_CODE_USE_VERTEX";
/// The switch that sends Claude Code's requests to Microsoft Foundry.
pub const FOUNDRY_VAR: &str = "CLAUDE_CODE_USE_FOUNDRY";

/// The credential variables key mode removes from the child, so nothing the
/// shell exported can override or shadow the stored key.
pub const CREDENTIAL_VARS: [&str; 4] = [TOKEN_VAR, API_KEY_VAR, OAUTH_VAR, HEADERS_VAR];
/// The variables that choose where Claude Code's requests go. Key mode
/// removes them too, so Claude Code is not routed through them with the
/// key and no run bills a cloud account while Octet says `key`. Proxy and
/// TLS settings still apply (see docs/tui.md, "Where the key goes").
pub const ROUTING_VARS: [&str; 4] = [BASE_URL_VAR, BEDROCK_VAR, VERTEX_VAR, FOUNDRY_VAR];

/// The text when the stored workspace ID is not a workspace ID. It never
/// shows the stored value.
const BAD_WORKSPACE: &str = concat!(
    "The stored workspace ID is not valid: run octet auth set-workspace ID, ",
    "or octet auth set-workspace --clear"
);

/// The variables to set on the child, and the inherited ones to remove.
pub type ChildEnv = (Vec<(OsString, OsString)>, Vec<OsString>);

/// Octet's own environment, one variable at a time: `std::env::var_os` in a
/// session, a fake in tests (which never change the real one).
pub(crate) type ParentEnv<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// What the child's environment is in key mode: the variables to set, and
/// the inherited ones to remove (the four credential variables and the four
/// routing ones). A workspace ID is checked here, so no text of any other
/// shape (a newline would add a header) reaches the environment.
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
    let remove = CREDENTIAL_VARS
        .into_iter()
        .chain(ROUTING_VARS)
        .map(OsString::from)
        .collect();
    Ok((set, remove))
}

/// Claude's `prepare` step, on Octet's own environment: in key mode, the
/// stored key's environment; in subscription mode, the environment passes
/// through, with a word when it holds a credential Claude Code would use
/// instead of the subscription.
///
/// # Errors
/// Why key mode cannot start: no data directory, unreadable settings, no key
/// stored, or the store's own failure.
pub(super) fn prepare(config: &Config) -> Result<Prepared, String> {
    prepare_in(config, &|name| std::env::var_os(name))
}

/// [`prepare`] with Octet's environment given.
///
/// # Errors
/// As [`prepare`].
pub(crate) fn prepare_in(config: &Config, parent: ParentEnv<'_>) -> Result<Prepared, String> {
    if config.auth != Auth::Key {
        return Ok(inherited(parent));
    }
    let Some(data_dir) = &config.data_dir else {
        return Err("Key mode needs Octet's data directory".to_owned());
    };
    let settings = settings::load(data_dir)?;
    let Some(kind) = settings.key_store else {
        return Err(NO_KEY.to_owned());
    };
    prepare_with(config, &*store::open(kind, data_dir), &settings, parent)
}

/// [`prepare_in`] with the store and settings given: the part tests can drive.
///
/// # Errors
/// No key stored, or the store's failure, in words to show.
pub(crate) fn prepare_with(
    config: &Config,
    store: &dyn KeyStore,
    settings: &Settings,
    parent: ParentEnv<'_>,
) -> Result<Prepared, String> {
    if config.auth != Auth::Key {
        return Ok(inherited(parent));
    }
    let key = store
        .read()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| NO_KEY.to_owned())?;
    let (env, env_remove) = key_env(&key, settings.workspace.as_deref())?;
    let ignored = set_in(parent, &ROUTING_VARS);
    let notices = if ignored.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "Key mode ignores {} from Octet's environment: Claude Code is not routed through {} with the key",
            listed(&ignored),
            if ignored.len() == 1 { "it" } else { "them" }
        )]
    };
    Ok(Prepared {
        notices,
        env,
        env_remove,
        secret: Some(key),
        ..Prepared::default()
    })
}

/// Subscription mode: the environment passes through unchanged. A key
/// Claude Code would use instead of the subscription earns a notice naming
/// its variable (never its value), and when it has a key's shape it is
/// masked like a stored key, so a session nested in a key-mode one never
/// journals it. A subscription token (setup-token) is the subscription, and
/// gets neither.
fn inherited(parent: ParentEnv<'_>) -> Prepared {
    let names = set_in(parent, &[TOKEN_VAR, API_KEY_VAR]);
    let notices = match names.as_slice() {
        [] => Vec::new(),
        [name] => vec![format!(
            "{name} is set in Octet's environment, so Claude Code uses it instead of your \
             subscription. Unset it to use the subscription"
        )],
        _ => vec![format!(
            "{} are set in Octet's environment, so Claude Code uses them instead of your \
             subscription. Unset them to use the subscription",
            listed(&names)
        )],
    };
    let secret = names.iter().find_map(|name| {
        let value = parent(name)?;
        check_key(value.to_str()?).ok()
    });
    Prepared {
        notices,
        secret,
        ..Prepared::default()
    }
}

/// Which of `names` are set, and not empty, in `parent`, in order.
fn set_in(parent: ParentEnv<'_>, names: &[&'static str]) -> Vec<&'static str> {
    names
        .iter()
        .copied()
        .filter(|name| parent(name).is_some_and(|value| !value.is_empty()))
        .collect()
}

/// `names` as a person lists them: `A`, `A and B`, `A, B and C`.
fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::StoreKind, live::Engine};
    use std::collections::HashMap;

    const USER_KIND: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
    const API_KIND: &str = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz";
    /// Everything key mode removes: the credentials, then the routing.
    const ALL: [&str; 8] = [
        TOKEN_VAR,
        API_KEY_VAR,
        OAUTH_VAR,
        HEADERS_VAR,
        BASE_URL_VAR,
        BEDROCK_VAR,
        VERTEX_VAR,
        FOUNDRY_VAR,
    ];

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

    fn subscription_config() -> Config {
        let config = Config::new(Engine::CLAUDE, "claude", "/w");
        assert_eq!(config.auth, Auth::Subscription);
        config
    }

    fn os(text: &str) -> OsString {
        OsString::from(text)
    }

    /// A fake parent environment holding `vars`.
    fn parent(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), os(value)))
            .collect();
        move |name| vars.get(name).cloned()
    }

    /// An empty parent environment.
    fn none(_: &str) -> Option<OsString> {
        None
    }

    /// Key mode's `prepare` on a stored dummy key, in `env`.
    fn key_mode_in(env: ParentEnv<'_>) -> Prepared {
        prepare_with(
            &key_config(),
            &MemStore(Some(key(USER_KIND))),
            &Settings::default(),
            env,
        )
        .unwrap()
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
    fn key_mode_removes_inherited_credentials_and_routing() {
        let (_, remove) = key_env(&key(USER_KIND), Some("wrkspc_abc")).unwrap();
        assert_eq!(remove, ALL.map(os).to_vec());
        let prepared = prepare_with(
            &key_config(),
            &MemStore(Some(key(API_KIND))),
            &Settings::default(),
            &none,
        )
        .unwrap();
        assert_eq!(prepared.env_remove, ALL.map(os).to_vec());
        for routing in [BASE_URL_VAR, BEDROCK_VAR, VERTEX_VAR, FOUNDRY_VAR] {
            assert!(prepared.env_remove.contains(&os(routing)), "{routing}");
        }
        assert_eq!(prepared.env, vec![(os(TOKEN_VAR), os(API_KIND))]);
        assert_eq!(prepared.secret, Some(key(API_KIND)));
    }

    #[test]
    fn key_mode_names_the_routing_it_ignores_but_never_its_value() {
        let gateway = "https://gateway.example.invalid/v1";
        let env = parent(&[(BASE_URL_VAR, gateway)]);
        let prepared = key_mode_in(&env);
        assert_eq!(
            prepared.notices,
            [format!(
                "Key mode ignores {BASE_URL_VAR} from Octet's environment: \
                 Claude Code is not routed through it with the key"
            )]
        );
        assert!(
            prepared
                .notices
                .iter()
                .all(|notice| !notice.contains(gateway))
        );
        // Several: one notice names them all, in order.
        let env = parent(&[(BEDROCK_VAR, "1"), (FOUNDRY_VAR, "1"), (VERTEX_VAR, "1")]);
        let prepared = key_mode_in(&env);
        assert_eq!(
            prepared.notices,
            [format!(
                "Key mode ignores {BEDROCK_VAR}, {VERTEX_VAR} and {FOUNDRY_VAR} from Octet's \
                 environment: Claude Code is not routed through them with the key"
            )]
        );
        // Still removed from the child either way.
        assert_eq!(prepared.env_remove, ALL.map(os).to_vec());
    }

    #[test]
    fn key_mode_says_nothing_when_no_routing_is_set() {
        assert!(key_mode_in(&none).notices.is_empty());
        // Empty is not set; a credential variable is not routing.
        let env = parent(&[(BASE_URL_VAR, ""), (TOKEN_VAR, API_KIND)]);
        assert!(key_mode_in(&env).notices.is_empty());
    }

    #[test]
    fn subscription_mode_leaves_routing_alone() {
        let env = parent(&[
            (BASE_URL_VAR, "https://gateway.example.invalid"),
            (BEDROCK_VAR, "1"),
            (VERTEX_VAR, "1"),
            (FOUNDRY_VAR, "1"),
        ]);
        let prepared = prepare_with(
            &subscription_config(),
            &MemStore(Some(key(USER_KIND))),
            &Settings::default(),
            &env,
        )
        .unwrap();
        assert_eq!(prepared, Prepared::default());
    }

    #[test]
    fn subscription_mode_warns_about_an_inherited_key_shaped_token_and_masks_it() {
        let env = parent(&[(TOKEN_VAR, USER_KIND)]);
        let prepared = prepare_in(&subscription_config(), &env).unwrap();
        assert_eq!(
            prepared.notices,
            [format!(
                "{TOKEN_VAR} is set in Octet's environment, so Claude Code uses it instead of \
                 your subscription. Unset it to use the subscription"
            )]
        );
        assert!(prepared.secret == Some(key(USER_KIND)), "masked");
        // The environment passes through: nothing set, nothing removed.
        assert!(prepared.env.is_empty() && prepared.env_remove.is_empty());
        assert!(!format!("{prepared:?}").contains(USER_KIND));
    }

    #[test]
    fn subscription_mode_warns_about_a_token_of_another_shape_without_masking() {
        let env = parent(&[(TOKEN_VAR, "not-a-key-shaped-value")]);
        let prepared = prepare_in(&subscription_config(), &env).unwrap();
        assert_eq!(prepared.notices.len(), 1);
        assert!(prepared.notices[0].starts_with(TOKEN_VAR));
        assert!(!prepared.notices[0].contains("not-a-key"));
        assert!(prepared.secret.is_none());
    }

    #[test]
    fn subscription_mode_warns_about_the_api_key_variable() {
        let env = parent(&[(API_KEY_VAR, API_KIND)]);
        let prepared = prepare_in(&subscription_config(), &env).unwrap();
        assert_eq!(
            prepared.notices,
            [format!(
                "{API_KEY_VAR} is set in Octet's environment, so Claude Code uses it instead of \
                 your subscription. Unset it to use the subscription"
            )]
        );
        assert!(prepared.secret == Some(key(API_KIND)), "masked");
        // Both: one notice, and the token's key is the one masked.
        let env = parent(&[(API_KEY_VAR, API_KIND), (TOKEN_VAR, USER_KIND)]);
        let prepared = prepare_in(&subscription_config(), &env).unwrap();
        assert_eq!(
            prepared.notices,
            [format!(
                "{TOKEN_VAR} and {API_KEY_VAR} are set in Octet's environment, so Claude Code \
                 uses them instead of your subscription. Unset them to use the subscription"
            )]
        );
        assert!(prepared.secret == Some(key(USER_KIND)), "masked");
    }

    #[test]
    fn subscription_mode_ignores_the_subscription_token() {
        let env = parent(&[(OAUTH_VAR, USER_KIND)]);
        assert_eq!(
            prepare_in(&subscription_config(), &env),
            Ok(Prepared::default())
        );
    }

    #[test]
    fn subscription_mode_prepares_nothing_in_a_clean_environment() {
        let store = MemStore(Some(key(USER_KIND)));
        assert_eq!(
            prepare_with(&subscription_config(), &store, &Settings::default(), &none),
            Ok(Prepared::default())
        );
        assert_eq!(
            prepare_in(&subscription_config(), &none),
            Ok(Prepared::default())
        );
        // Empty variables are not set.
        let env = parent(&[(TOKEN_VAR, ""), (API_KEY_VAR, "")]);
        assert_eq!(
            prepare_in(&subscription_config(), &env),
            Ok(Prepared::default())
        );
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
            let prepared = prepare_with(
                &key_config(),
                &MemStore(Some(key(USER_KIND))),
                &settings,
                &none,
            );
            assert_eq!(prepared.unwrap_err(), error);
        }
    }

    #[test]
    fn no_key_stored_says_what_to_run() {
        let text = "No key stored: run octet auth set-key, or use --auth subscription";
        assert_eq!(NO_KEY, text);
        assert_eq!(
            prepare_with(&key_config(), &MemStore(None), &Settings::default(), &none).unwrap_err(),
            text
        );
        // No store recorded in the settings at all.
        let dir = octet_testkit::TempDir::new("octet-claude-auth-none");
        std::fs::create_dir_all(dir.path()).unwrap();
        let mut config = key_config();
        config.data_dir = Some(dir.path().to_path_buf());
        assert_eq!(prepare_in(&config, &none).unwrap_err(), text);
    }

    #[test]
    fn missing_data_dir_is_an_error() {
        assert_eq!(
            prepare_in(&key_config(), &none).unwrap_err(),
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
        let prepared = prepare_in(&config, &none).unwrap();
        assert_eq!(prepared.env.len(), 2);
        assert_eq!(prepared.secret, Some(key(USER_KIND)));
        assert!(!format!("{prepared:?}").contains(USER_KIND));
    }
}
