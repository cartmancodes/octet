//! A Claude session in key mode against the fake Claude: the child gets the
//! key, and nothing the session says shows it.
#![expect(
    clippy::unwrap_used,
    reason = "test code: an unwrap that fails is the test failing"
)]
use octet_engine::{
    auth::{Auth, StoreKind, check_key, store},
    live::{
        Command, Config, Engine, Event, ToolPhase,
        claude_vars::{API_KEY_VAR, OAUTH_VAR, TOKEN_VAR},
        spawn,
    },
};
use octet_testkit::{TempDir, scenario};
use std::time::Duration;
use tokio::{sync::mpsc, time::timeout};

/// A dummy key; never a real one.
const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
/// Its redacted form.
const SHOWN: &str = "sk-ant-usr…wxyz";
/// The line key mode adds once when something fails.
const HINT: &str = "Signed in to Claude with your key (sk-ant-usr…wxyz). \
                    To use the subscription: /auth subscription, or --auth subscription";

/// A data folder whose settings choose key mode, with the key in its file
/// store (no keychain).
fn key_data() -> TempDir {
    let dir = TempDir::new("octet-key-mode");
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"claude_auth":"key","key_store":"file"}"#,
    )
    .unwrap();
    store::open(StoreKind::File, dir.path())
        .write(&check_key(KEY).unwrap())
        .unwrap();
    dir
}

/// The fake Claude, in key mode on `data` when it is given.
fn claude(data: Option<&TempDir>) -> Config {
    let mut config = Config::new(
        Engine::CLAUDE,
        octet_testkit::protocol_child(),
        std::env::temp_dir(),
    );
    if let Some(data) = data {
        config.auth = Auth::Key;
        config.data_dir = Some(data.path().to_path_buf());
    }
    config
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Event {
    timeout(Duration::from_secs(10), events.recv())
        .await
        .expect("no event in time")
        .expect("the session ended without Stopped")
}

/// Every event of a session on `config` that runs `prompts`, each to its
/// turn's end, and then stops.
async fn session(config: Config, prompts: &[&str]) -> Vec<Event> {
    let (handle, mut events, task) = spawn(config);
    let mut seen = Vec::new();
    loop {
        let event = next(&mut events).await;
        let ready = matches!(event, Event::Ready { .. });
        assert!(!matches!(event, Event::Stopped), "stopped: {seen:?}");
        seen.push(event);
        if ready {
            break;
        }
    }
    for prompt in prompts {
        handle.send(Command::Prompt((*prompt).into())).unwrap();
        loop {
            let event = next(&mut events).await;
            let finished = matches!(event, Event::Finished { .. });
            seen.push(event);
            if finished {
                break;
            }
        }
    }
    handle.shutdown();
    loop {
        let event = next(&mut events).await;
        let stopped = matches!(event, Event::Stopped);
        seen.push(event);
        if stopped {
            break;
        }
    }
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    seen
}

/// The `NAME=value` lines of the env-echo tool result.
fn echoed(events: &[Event]) -> Vec<String> {
    let detail = events
        .iter()
        .find_map(|event| match event {
            Event::Tool(call) if call.id == "toolu_env" && call.phase == ToolPhase::Done => {
                Some(call.detail.clone())
            }
            _ => None,
        })
        .expect("the env-echo tool result");
    detail.lines().map(str::to_owned).collect()
}

/// The streamed reply text, joined.
fn text(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Whether any event shows any 8 characters of the key's hidden part.
fn leaks(events: &[Event]) -> bool {
    let shown = format!("{events:?}");
    let hidden = &KEY[10..];
    (0..=hidden.len() - 8).any(|start| shown.contains(&hidden[start..start + 8]))
}

fn hints(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::Notice(notice) if notice == HINT))
        .count()
}

#[tokio::test]
async fn the_child_sees_the_token_and_no_api_key_variable() {
    let data = key_data();
    let events = session(claude(Some(&data)), &[scenario::ENV_ECHO]).await;
    let lines = echoed(&events);
    let token = format!("{TOKEN_VAR}={SHOWN}");
    assert!(lines.contains(&token), "{lines:?}");
    for removed in [API_KEY_VAR, OAUTH_VAR] {
        let prefix = format!("{removed}=");
        assert!(
            lines.iter().all(|line| !line.starts_with(&prefix)),
            "{lines:?}"
        );
    }
    // The reply streamed the key cut in three: the delta that ended with
    // its start was held back there, and it shows masked, whole.
    let name = format!("{TOKEN_VAR}=");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Text(text) if text.ends_with(&name))),
        "{events:?}"
    );
    let reply = text(&events);
    assert!(reply.lines().any(|line| line == token), "{reply}");
    assert!(!leaks(&events), "{events:?}");
    assert_eq!(hints(&events), 0);
}

#[tokio::test]
async fn subscription_mode_child_sees_no_token() {
    let events = session(claude(None), &[scenario::ENV_ECHO]).await;
    let prefix = format!("{TOKEN_VAR}=");
    let seen: Vec<String> = echoed(&events)
        .into_iter()
        .filter(|line| line.starts_with(&prefix))
        .collect();
    // Subscription mode changes nothing: the child has the variable only if
    // the test itself was started with it. Only its presence is compared,
    // so a failure never prints a developer's own value.
    let inherited = std::env::var_os(TOKEN_VAR).is_some();
    assert_eq!(
        seen.len(),
        usize::from(inherited),
        "token lines in the child"
    );
    assert!(!format!("{events:?}").contains(SHOWN));
    assert_eq!(hints(&events), 0);
}

#[tokio::test]
async fn a_failed_turn_in_key_mode_adds_one_hint() {
    let data = key_data();
    let prompts = [scenario::ERRORS, scenario::ERRORS];
    let events = session(claude(Some(&data)), &prompts).await;
    assert_eq!(hints(&events), 1, "{events:?}");
    // It follows the first turn's error.
    let error = events
        .iter()
        .position(|event| matches!(event, Event::Error(_)))
        .unwrap();
    assert!(matches!(&events[error + 1], Event::Notice(notice) if notice == HINT));
    // Subscription mode has no hint.
    let events = session(claude(None), &prompts).await;
    assert_eq!(hints(&events), 0, "{events:?}");
}

#[tokio::test]
async fn the_stderr_tail_in_the_final_error_is_masked() {
    let data = key_data();
    let dir = TempDir::new("octet-key-mode-stderr");
    // Prints the Anthropic variables on stderr and exits, as a CLI that
    // fails at start.
    let vendor = octet_testkit::write_script(
        dir.path(),
        "claude",
        "read line\nenv | grep '^ANTHROPIC_' >&2\nexit 1",
    );
    let mut config = claude(Some(&data));
    config.binary = vendor;
    let (_handle, mut events, task) = spawn(config);
    let mut seen = Vec::new();
    loop {
        let event = next(&mut events).await;
        let stopped = matches!(event, Event::Stopped);
        seen.push(event);
        if stopped {
            break;
        }
    }
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    let error = seen
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Error(error) => Some(error.clone()),
            _ => None,
        })
        .unwrap();
    assert!(error.contains(&format!("{TOKEN_VAR}={SHOWN}")), "{error}");
    assert!(!leaks(&seen), "{seen:?}");
    assert_eq!(hints(&seen), 1, "{seen:?}");
}
