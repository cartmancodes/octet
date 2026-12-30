//! Whether an opencode 2.x session has permissions of its own. opencode puts
//! them after its agent's rules, and the last that matches decides, so one
//! that allows an action makes Octet's asking modes act unasked. Its API and
//! `opencode session import` can give a session some; Octet reads neither its
//! files nor its database: opencode prints the session.
use super::commands::{Launch, printed_json};
use crate::live::Config;
use serde_json::Value;
use std::time::Duration;

/// How long opencode may take to print the session before it is killed
/// (2.7.0 takes 0.5 s, also for one of 6,000 messages: it prints none).
pub(super) const LIMIT: Duration = Duration::from_secs(20);

/// Checks that session `id` has no permissions of its own, for a `config`
/// that opens it in a mode that asks. `--standalone` keeps the question away
/// from the user's background service. It takes at most
/// `limit`.
///
/// # Errors
///
/// When it has some, whatever they say, or opencode gives no answer Octet
/// can read.
pub(super) async fn check(config: &Config, id: &str, limit: Duration) -> Result<(), String> {
    let launch = Launch::of(config);
    let param = format!("sessionID={id}");
    let args = ["api", "--standalone", "session.get", "--param", &param];
    let answer = tokio::time::timeout(limit, printed_json(&launch, "api session.get", &args))
        .await
        .unwrap_or_else(|_| Err("opencode api session.get took too long".to_owned()))
        .and_then(|answer| has_permissions(&answer, id));
    let mode = config.mode.label();
    let instead = "Start a new session, or resume it with --mode auto, which runs under opencode's \
                   own settings";
    match answer {
        Ok(false) => Ok(()),
        Ok(true) => Err(format!(
            "This opencode session has permissions of its own, which opencode 2 puts above Octet's, so \
             Octet does not open it in {mode}. {instead}"
        )),
        Err(why) => Err(format!(
            "Octet could not check whether this opencode session has permissions of its own ({why}), so \
             it does not open it in {mode}. {instead}"
        )),
    }
}

/// Whether the session in `answer` has permissions of its own.
///
/// # Errors
///
/// When `answer` is not about session `id`.
fn has_permissions(answer: &Value, id: &str) -> Result<bool, String> {
    let session = &answer["data"];
    if session["id"] != id {
        return Err("opencode did not print the session".to_owned());
    }
    Ok(match &session["permissions"] {
        Value::Null => false,
        Value::Array(rules) => !rules.is_empty(),
        _ => true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::{Engine, opencode::Launched};

    #[tokio::test]
    async fn an_opencode_that_never_prints_the_session_refuses_at_the_limit() {
        let dir = octet_testkit::TempDir::new("octet-opencode-session-limit");
        let binary = octet_testkit::write_script(dir.path(), "opencode", "sleep 60");
        let mut config = Config::new(Engine::OPENCODE, binary, dir.path());
        config.opencode = Some(Launched {
            generation: super::super::Generation::Two,
            worktrees: Vec::new(),
        });
        let asked = std::time::Instant::now();
        let refused = check(&config, "ses-1", Duration::from_millis(200)).await;
        let refused = refused.unwrap_err();
        assert!(
            refused.contains("(opencode api session.get took too long)"),
            "{refused}"
        );
        assert!(asked.elapsed() < Duration::from_secs(10));
    }
}
