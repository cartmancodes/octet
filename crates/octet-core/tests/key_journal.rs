//! A key-mode Claude session through the session boundary: the fake Claude
//! echoes its environment, key and all, and neither the events nor the
//! journal hold the key.
use octet_core::{Command, Config, Engine, Event, Session};
use octet_engine::auth::{Auth, StoreKind, check_key, store};
use octet_testkit::{TempDir, scenario};
use std::time::Duration;
use tokio::time::timeout;

/// A dummy key; never a real one.
const KEY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";
/// Its redacted form.
const SHOWN: &str = "sk-ant-usr…wxyz";

async fn next(session: &mut Session) -> Event {
    timeout(Duration::from_secs(10), session.events.recv())
        .await
        .expect("no event in time")
        .expect("the session ended")
}

/// Events up to and including the first that `last` accepts.
async fn until(session: &mut Session, last: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let event = next(session).await;
        assert!(!matches!(event, Event::Stopped), "stopped: {seen:?}");
        let done = last(&event);
        seen.push(event);
        if done {
            return seen;
        }
    }
}

#[tokio::test]
async fn no_event_or_journal_record_contains_the_key() {
    let temp = TempDir::new("octet-key-journal");
    let data = temp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("settings.json"),
        r#"{"claude_auth":"key","key_store":"file"}"#,
    )
    .unwrap();
    store::open(StoreKind::File, &data)
        .write(&check_key(KEY).unwrap())
        .unwrap();
    let mut config = Config::new(Engine::CLAUDE, octet_testkit::protocol_child(), temp.path());
    config.auth = Auth::Key;
    config.data_dir = Some(data);
    let mut session = Session::open(config, temp.path().join("journal"))
        .await
        .unwrap();
    let mut events = until(&mut session, |e| matches!(e, Event::Ready { .. })).await;
    // A turn that shows the key in a tool result and a streamed reply, then
    // one that fails.
    for prompt in [scenario::ENV_ECHO, scenario::ERRORS] {
        session.handle.send(Command::Prompt(prompt.into())).unwrap();
        events.extend(until(&mut session, |e| matches!(e, Event::Finished { .. })).await);
    }
    let journal = session.journal().to_path_buf();
    session.shutdown().await;

    let tail = &KEY[KEY.len() - 16..];
    let shown = format!("{events:?}");
    assert!(!shown.contains(tail), "{shown}");
    let text = std::fs::read_to_string(journal).unwrap();
    for line in text.lines() {
        assert!(!line.contains(tail), "{line}");
    }
    // The key was there to hide: the journal shows it redacted.
    assert!(text.contains(SHOWN), "{text}");
}
