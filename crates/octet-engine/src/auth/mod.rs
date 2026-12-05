//! How Octet signs in to Claude: with the subscription Claude Code already
//! has, or with an Anthropic key the user gives Octet. This module holds the
//! types for that choice, the shape checks a key and a workspace ID must
//! pass, and the settings file that remembers the choice.
pub mod settings;
pub mod store;

use serde::{Deserialize, Serialize};
use std::{
    fmt,
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// Numbers temporary file names, so two writes in one process never share one.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Most bytes a key may have.
const KEY_MAX: usize = 256;
/// Fewest bytes a key may have.
const KEY_MIN: usize = 40;
/// What a key starts with.
const KEY_PREFIXES: [&str; 2] = ["sk-ant-api", "sk-ant-usr"];
/// What a workspace ID starts with.
const WORKSPACE_PREFIX: &str = "wrkspc_";
/// Most characters a workspace ID has after its prefix.
const WORKSPACE_MAX: usize = 64;
/// How many characters of a key its redacted form shows first.
const SHOWN_HEAD: usize = 10;
/// How many characters of a key its redacted form shows last.
const SHOWN_TAIL: usize = 4;

/// The text when key mode has no key to use: the session's error, and the
/// command line's usage error before a session starts.
pub const NO_KEY: &str = "No key stored: run octet auth set-key, or use --auth subscription";

/// How Claude is signed in to.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// The subscription Claude Code is signed in with.
    #[default]
    Subscription,
    /// An Anthropic key Octet keeps.
    Key,
}

impl Auth {
    /// The word for it in settings and on the command line.
    pub fn label(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::Key => "key",
        }
    }

    /// The sign-in a label names; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Subscription, Self::Key]
            .into_iter()
            .find(|auth| auth.label() == text)
    }
}

/// Where the key is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoreKind {
    /// The operating system's keychain.
    Keychain,
    /// A private file in Octet's data folder.
    File,
}

/// An Anthropic key. It prints only its redacted form, and cannot be
/// serialized; [`Secret::expose`] is the one way to its text.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// The key itself, for the places that must have it: the keychain, the
    /// key file, and the child's environment.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The first ten characters, then `…`, then the last four.
    pub fn redacted(&self) -> String {
        let count = self.0.chars().count();
        let head: String = self.0.chars().take(SHOWN_HEAD).collect();
        let tail: String = self
            .0
            .chars()
            .skip(count.saturating_sub(SHOWN_TAIL))
            .collect();
        format!("{head}…{tail}")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

/// Writes `bytes` to `dir/name` so that no one else can read them: to a
/// temporary file in `dir` at mode 0600, which is then renamed over any old
/// file. A failed write leaves no temporary file behind.
///
/// # Errors
///
/// When the file cannot be written.
pub(crate) fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = dir.join(name);
    let temp = dir.join(format!(
        "{name}.{}.{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&temp, &path))
        .inspect_err(|_| {
            // Removing a temporary file this call may not even have made.
            let _ = std::fs::remove_file(&temp);
        })
}

/// Checks the shape of a key, after dropping one trailing newline. A key
/// starts with `sk-ant-api` or `sk-ant-usr`, is 40 to 256 bytes long, and
/// has only letters, digits, `_` and `-`.
///
/// # Errors
///
/// A sentence for the user; it never contains the text checked.
pub fn check_key(text: &str) -> Result<Secret, String> {
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if !KEY_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
        return Err(
            "That doesn't look like an Anthropic key: it should start with sk-ant-api or sk-ant-usr"
                .to_owned(),
        );
    }
    let plain = text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !plain || !(KEY_MIN..=KEY_MAX).contains(&text.len()) {
        return Err("That key has characters or a length an Anthropic key doesn't".to_owned());
    }
    Ok(Secret(text.to_owned()))
}

/// Checks the shape of a workspace ID: `wrkspc_` and then 1 to 64 letters
/// or digits.
///
/// # Errors
///
/// A sentence for the user.
pub fn check_workspace(text: &str) -> Result<String, String> {
    let well_formed = text.strip_prefix(WORKSPACE_PREFIX).is_some_and(|rest| {
        (1..=WORKSPACE_MAX).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    if well_formed {
        Ok(text.to_owned())
    } else {
        Err(format!(
            "That doesn't look like a workspace ID: it should be {WORKSPACE_PREFIX} and then up to {WORKSPACE_MAX} letters or digits"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up key of the user kind.
    const USER_KIND: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
    /// A made-up key of the API kind.
    const API_KIND: &str = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz";

    #[test]
    fn auth_labels_round_trip() {
        for auth in [Auth::Subscription, Auth::Key] {
            assert_eq!(Auth::parse(auth.label()), Some(auth));
        }
        assert_eq!(Auth::parse("Key"), None);
        assert_eq!(Auth::default(), Auth::Subscription);
    }

    #[test]
    fn secret_never_prints_itself() {
        let secret = check_key(USER_KIND).unwrap();
        assert_eq!(format!("{secret:?}"), "sk-ant-usr…wxyz");
        assert_eq!(format!("{secret}"), "sk-ant-usr…wxyz");
        assert_eq!(secret.expose(), USER_KIND);
    }

    #[test]
    fn check_key_accepts_both_kinds_and_rejects_others() {
        assert!(check_key(USER_KIND).is_ok());
        assert!(check_key(API_KIND).is_ok());
        let with_newline = format!("{USER_KIND}\n");
        assert_eq!(check_key(&with_newline).unwrap().expose(), USER_KIND);
        let with_crlf = format!("{API_KIND}\r\n");
        assert_eq!(check_key(&with_crlf).unwrap().expose(), API_KIND);

        let prefix = check_key("sk-proj-0123456789abcdefghijklmnopqrstuvwxyz").unwrap_err();
        assert!(prefix.contains("sk-ant-api or sk-ant-usr"), "{prefix}");
        let short = &USER_KIND[..39];
        assert_eq!(short.len(), 39);
        let shape = check_key(short).unwrap_err();
        assert!(shape.contains("characters or a length"), "{shape}");
        assert!(check_key(&USER_KIND.replace("45", "4 5")).is_err());
        assert!(check_key(&USER_KIND.replace("45", "4$5")).is_err());
        assert!(check_key(&format!("{USER_KIND}\n\n")).is_err());
        let long = format!("sk-ant-usr-{}", "a".repeat(246));
        assert_eq!(long.len(), 257);
        assert!(check_key(&long).is_err());
        assert!(check_key(&long[..256]).is_ok());
    }

    #[test]
    fn a_rejection_never_repeats_the_text() {
        let text = "sk-ant-usr-0123 has a space and more";
        let error = check_key(text).unwrap_err();
        assert!(!error.contains("0123"), "{error}");
    }

    #[test]
    fn check_workspace_rejects_bad_ids() {
        let id = "wrkspc_01GpUkrzzqwEzhDNC4kqVigJ";
        assert_eq!(check_workspace(id).as_deref(), Ok(id));
        assert!(check_workspace("wrkspc_").is_err());
        assert!(check_workspace("ws_1").is_err());
        assert!(check_workspace("wrkspc_a b").is_err());
        assert!(check_workspace(&format!("wrkspc_{}", "a".repeat(64))).is_ok());
        assert!(check_workspace(&format!("wrkspc_{}", "a".repeat(65))).is_err());
    }

    #[test]
    fn the_kinds_are_written_in_lowercase() {
        assert_eq!(serde_json::to_string(&Auth::Key).unwrap(), "\"key\"");
        assert_eq!(
            serde_json::to_string(&StoreKind::Keychain).unwrap(),
            "\"keychain\""
        );
        assert_eq!(
            serde_json::from_str::<StoreKind>("\"file\"").unwrap(),
            StoreKind::File
        );
    }
}
