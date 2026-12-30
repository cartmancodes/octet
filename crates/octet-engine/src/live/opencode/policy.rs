//! Whether opencode 2.x really ignores the approvals it saved, as Octet's
//! asking modes need. Octet's own policy says so (`ignore_saved_approvals`),
//! but one in a configuration opencode loads earlier wins over it, such as
//! the user's own file. Octet does not read those files: opencode prints
//! what it loaded.
use super::commands::{Launch, debug_json};
use crate::live::{Config, short};
use serde_json::Value;
use std::time::Duration;

/// How long `opencode debug config` may run before it is killed (2.7.0 takes
/// 0.2 s).
const LIMIT: Duration = Duration::from_secs(20);
/// What a policy decides that lets a saved approval apply, or not.
const SAVED: &str = "experimental.permission.save";

/// Checks that opencode, started as `config`'s session starts it, ignores
/// the approvals it saved. `--standalone` keeps the question away from the
/// user's background service, which was not started with Octet's policy. It
/// blocks, for at most [`LIMIT`].
///
/// # Errors
///
/// When it applies them, or gives no answer Octet can read.
pub(super) fn check(config: &Config) -> Result<(), String> {
    let launch = Launch::of(config);
    let mode = config.mode.label();
    let sources = super::blocking(async move {
        tokio::time::timeout(LIMIT, debug_json(&launch, "config --standalone"))
            .await
            .unwrap_or_else(|_| Err("opencode debug config took too long".to_owned()))
    })
    .unwrap_or_else(|| Err("the check stopped".to_owned()))
    .and_then(|sources| winner(&sources));
    match sources {
        Ok(None) => Ok(()),
        Ok(Some((place, resource))) => Err(format!(
            "opencode 2 would act unasked on approvals it once saved, so Octet does not start it in \
             {mode}: {place} has a policy that allows {SAVED} for {resource}, which wins over \
             Octet's. Remove that policy, or start with --mode auto, which runs under opencode's own \
             settings"
        )),
        Err(why) => Err(format!(
            "Octet could not check that opencode 2 ignores the approvals it once saved ({why}), so it \
             does not start it in {mode}; --mode auto runs under opencode's own settings"
        )),
    }
}

/// The policy that lets a saved approval apply although Octet's says none
/// does: where it is and the resource it names. `sources` is what `opencode
/// debug config` prints, in the order opencode loads it. The last policy
/// that matches decides, over the configurations in reverse (so the first
/// loaded wins), each with its own policies in order.
///
/// # Errors
///
/// When no policy there says that no saved approval applies: Octet's own
/// does, so opencode then prints something else than it did.
fn winner(sources: &Value) -> Result<Option<(String, String)>, String> {
    let documents = sources
        .as_array()
        .ok_or("opencode debug config printed something else")?;
    let mut found = Err("opencode does not list Octet's policy".to_owned());
    for document in documents.iter().rev() {
        let policies = document["info"]["policies"].as_array();
        for policy in policies.into_iter().flatten() {
            if policy["action"] != SAVED {
                continue;
            }
            if policy["effect"] == "deny" {
                if policy["resource"] == "*" {
                    found = Ok(None);
                }
            } else if let Ok(found) = &mut found {
                *found = Some((
                    document["path"].as_str().map_or_else(
                        || "a configuration opencode names no file for".to_owned(),
                        short,
                    ),
                    short(policy["resource"].as_str().unwrap_or("something")),
                ));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A policy on saved approvals.
    fn saved(resource: &str, effect: &str) -> Value {
        json!({"action": SAVED, "resource": resource, "effect": effect})
    }

    /// A configuration as `opencode debug config` lists it.
    fn document(path: Option<&str>, policies: &[Value]) -> Value {
        json!({"type": "document", "path": path, "info": {"policies": policies}})
    }

    #[test]
    fn the_first_configuration_loaded_decides_and_in_it_the_last_policy() {
        let octets = document(None, &[saved("*", "allow"), saved("*", "deny")]);
        let folder = json!({"type": "directory", "path": "/c"});
        let of = |first: &[Value]| {
            winner(&json!([
                document(Some("/c/opencode.json"), first),
                folder,
                octets
            ]))
        };
        let wins = |resource: &str| Ok(Some(("/c/opencode.json".to_owned(), resource.to_owned())));
        assert_eq!(winner(&json!([octets])), Ok(None));
        assert_eq!(of(&[]), Ok(None));
        assert_eq!(of(&[saved("*", "deny")]), Ok(None));
        assert_eq!(of(&[saved("shell:*", "deny")]), Ok(None));
        assert_eq!(of(&[saved("*", "allow"), saved("*", "deny")]), Ok(None));
        let other = json!({"action": "tool.use", "resource": "*", "effect": "allow"});
        assert_eq!(of(&[other]), Ok(None));
        assert_eq!(of(&[saved("*", "allow")]), wins("*"));
        assert_eq!(
            of(&[saved("*", "deny"), saved("edit:*", "allow")]),
            wins("edit:*")
        );
        // An effect Octet does not know counts as an allow.
        assert_eq!(of(&[saved("*", "ask")]), wins("*"));
        // One loaded after Octet's does not win over it.
        let later = document(Some("/later.json"), &[saved("*", "allow")]);
        assert_eq!(winner(&json!([octets, later])), Ok(None));
        // One without a file.
        let (place, _) = winner(&json!([document(None, &[saved("*", "allow")]), octets]))
            .unwrap()
            .unwrap();
        assert_eq!(place, "a configuration opencode names no file for");
    }

    #[test]
    fn output_without_octets_policy_is_no_answer() {
        for odd in [
            json!([]),
            json!({"policies": [saved("*", "deny")]}),
            json!([document(None, &[saved("shell:*", "deny")])]),
            json!([{"type": "document", "info": {}}]),
            json!("x"),
        ] {
            assert!(winner(&odd).is_err(), "{odd}");
        }
    }
}
