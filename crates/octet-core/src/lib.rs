//! Presentation-independent session boundary. Persist events before publishing;
//! disk and subscriber failures stop execution instead of losing output silently.
#![forbid(unsafe_code)]
pub use octet_engine::auth;
pub use octet_engine::auth::Auth;
pub use octet_engine::live::claude_vars;
pub use octet_engine::live::panic_mask;
pub use octet_engine::live::{
    APPROVAL_DEMO, APPROVAL_SCOPE, ApprovalSummary, CANNOT_START, Command, Config,
    DEFAULT_APPROVAL_TIMEOUT, Engine, Event, Handle, HookOutcome, IMAGE_LIMIT, IMAGES_PER_PROMPT,
    ImageAttachment, ImageError, Listing, Mode, NOT_SENT, Outcome, PROBE_LIMIT, PROMPT_LIMIT,
    Plugins, SendError, ToolCall, ToolPhase, TrustedAtStart, WIRE_LIMIT, WorkspaceConfig,
    antigravity_trust, antigravity_trusted, antigravity_workspace_config, check_inline,
    encoded_len, home_dir, probe, valid_effort,
};
use octet_store::{Journal, Record};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout, timeout_at},
};
/// The journal's first record: what the session is. Claude's also records
/// its sign-in (never the key), so a resume can sign in the same way.
fn header(config: &Config) -> Value {
    let mut header = json!({
        "engine": config.engine.as_str(),
        "cwd": config.cwd,
        "resume": config.resume,
        "model": config.model,
        "mode": config.mode.label(),
    });
    if config.engine == Engine::CLAUDE {
        header["auth"] = json!(config.auth.label());
    }
    header
}
/// A running session: commands go in through `handle`, journaled events
/// come out of `events`.
pub struct Session {
    /// Sends prompts, answers and mode changes.
    pub handle: Handle,
    /// Events, each already in the journal.
    pub events: mpsc::Receiver<Event>,
    journal: PathBuf,
    task: tokio::task::JoinHandle<()>,
}
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("journal", &self.journal)
            .finish_non_exhaustive()
    }
}
impl Session {
    /// Starts a session for `config`, journaling to a new file in `directory`.
    /// # Errors
    ///
    /// Fails if the journal cannot be created or its first record written.
    pub async fn open(config: Config, directory: PathBuf) -> Result<Self, SessionError> {
        let mut journal = Journal::create(&directory)
            .await
            .map_err(SessionError::Create)?;
        journal
            .append("session", header(&config), true)
            .await
            .map_err(SessionError::Write)?;
        let path = journal.path().to_path_buf();
        let (handle, engine_events, driver) = octet_engine::live::spawn(config);
        let (tx, events) = mpsc::channel(128);
        let task = tokio::spawn(pump(engine_events, journal, tx, handle.clone(), driver));
        Ok(Self {
            handle,
            events,
            journal: path,
            task,
        })
    }
    /// This session's journal file.
    pub fn journal(&self) -> &Path {
        &self.journal
    }
    /// Stops the vendor and waits for the last events to be journaled. It
    /// takes the session: there is nothing to do with one after it.
    pub async fn shutdown(mut self) {
        self.handle.shutdown();
        // Keep draining so shutdown and durable terminal events cannot wait on UI.
        loop {
            tokio::select! {
                _ = &mut self.task => break,
                event = self.events.recv() => {
                    if event.is_none() {
                        let _ = (&mut self.task).await;
                        break;
                    }
                }
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}
/// An event as one JSON object, in the journal's record shape:
/// `{"type": kind, "data": data}`.
pub fn event_json(event: &Event) -> Value {
    let (kind, data) = record(event);
    json!({"type": kind, "data": data})
}
/// Appends `event` to `out` as one JSON line: the bytes of
/// [`event_json`]'s value, then a newline. A text is written straight from
/// the event, without being copied into a value first. U+0080–U+009F, the
/// bidirectional controls and U+2028/U+2029 are written as `\uXXXX` escapes
/// ([`text::escape_json_controls`]): the value read back is the same.
pub fn write_event_line(event: &Event, out: &mut Vec<u8>) {
    let start = out.len();
    // Serialising to memory cannot fail: a JSON value has only string keys.
    if let Event::Text(text) = event {
        out.extend_from_slice(br#"{"data":"#);
        let _ = serde_json::to_writer(&mut *out, text);
        out.extend_from_slice(br#","type":"text"}"#);
    } else {
        let _ = serde_json::to_writer(&mut *out, &event_json(event));
    }
    text::escape_json_controls(out, start);
    out.push(b'\n');
}
/// Appends `value` to `out` as one JSON line, as [`write_event_line`] writes
/// an event's: U+0080–U+009F, the bidirectional controls and U+2028/U+2029
/// as `\uXXXX` escapes ([`text::escape_json_controls`]), then a newline. The
/// value read back is the same.
pub fn write_json_line(value: &Value, out: &mut Vec<u8>) {
    let start = out.len();
    // Serialising to memory cannot fail: a JSON value has only string keys.
    let _ = serde_json::to_writer(&mut *out, value);
    text::escape_json_controls(out, start);
    out.push(b'\n');
}
/// How long the interface may take to accept one event.
const DELIVERY: Duration = Duration::from_secs(2);
/// How long one journal write may take.
const JOURNAL_WRITE: Duration = Duration::from_secs(3);
/// The longest error that may use the journal's closing room: four fit in
/// it, with the storage failure's own records.
const CLOSING_ERROR: usize = 3 * 1024;
/// How long the storage-failure message may wait for the interface.
const LAST_WORDS: Duration = Duration::from_secs(1);
/// How long the driver may take to stop before it is aborted.
const DRIVER_STOP: Duration = Duration::from_secs(3);

/// Hands `event` to the interface; false when it is gone or too slow.
async fn deliver(tx: &mpsc::Sender<Event>, event: Event) -> bool {
    matches!(timeout(DELIVERY, tx.send(event)).await, Ok(Ok(())))
}

/// The most events [`pump`] takes from the engine at once.
const BATCH: usize = 64;
/// The longest text [`merge_text`] makes of adjacent ones: one event's worth.
/// A merged text must stay under the phone's 256 KiB frame cap
/// (`MAX_FRAME_BYTES` in `apps/mobile/src/client/frames.ts`), which drops a
/// longer frame whole, after JSON escaping: at worst six bytes a byte, so
/// 32 KiB × 6 = 192 KiB.
const MERGED_TEXT: usize = 32 * 1024;

/// Whether `event` is one of the records that end a turn or a session: a
/// turn's end, the session's, and an error (often why it ends). They are
/// made durable, and may use the room the journal keeps for them. A long
/// error may not, so it cannot fill the room.
fn closing(event: &Event) -> bool {
    match event {
        Event::Finished { .. } | Event::Stopped => true,
        Event::Error(error) => error.len() <= CLOSING_ERROR,
        _ => false,
    }
}

/// How many of `events` to journal and deliver first: up to the first
/// closing event that follows another kind, so the events before it reach
/// the interface without waiting for its sync.
fn first_part(events: &[Event]) -> usize {
    events
        .windows(2)
        .position(|pair| closing(&pair[1]) && !closing(&pair[0]))
        .map_or(events.len(), |before| before + 1)
}

/// `events` with each run of adjacent texts joined into one, of up to
/// [`MERGED_TEXT`] bytes; a longer run becomes several, and a text already
/// longer stays as it is. Every other event stays as it is, where it is.
fn merge_text(events: impl IntoIterator<Item = Event>) -> Vec<Event> {
    let mut merged: Vec<Event> = Vec::new();
    for event in events {
        if let Event::Text(text) = &event
            && let Some(Event::Text(last)) = merged.last_mut()
            && last.len() + text.len() <= MERGED_TEXT
        {
            last.push_str(text);
            continue;
        }
        merged.push(event);
    }
    merged
}

/// Journals the engine's events, then hands them to the interface. Each
/// wake-up takes every event already waiting (up to [`BATCH`]; it never
/// waits for more), joins adjacent texts, journals them with one write and
/// then delivers them in order. A turn's or the session's end starts a
/// write of its own (see [`first_part`]), so what came before it is shown
/// without waiting for its sync. A storage failure, or an interface that is
/// gone or too slow, stops the session; nothing of a write that failed is
/// delivered.
async fn pump(
    mut engine_events: mpsc::Receiver<Event>,
    mut journal: Journal,
    tx: mpsc::Sender<Event>,
    control: Handle,
    mut driver: tokio::task::JoinHandle<()>,
) {
    // Refusals re-send the current mode so the UI can clear its pending
    // state; the journal only records actual changes.
    let mut journaled_mode = None;
    // Vendors list their skills again on every mode change; this journal
    // records a list only when it differs from the last one in it. A
    // reconnect opens a new journal, which records its first list.
    let mut journaled_skills = None;
    let mut waiting = Vec::with_capacity(BATCH);
    'session: while engine_events.recv_many(&mut waiting, BATCH).await > 0 {
        let mut batch = merge_text(waiting.drain(..));
        // What comes before a turn's or the session's end is shown without
        // waiting for that end's sync.
        while !batch.is_empty() {
            let rest = batch.split_off(first_part(&batch));
            let events = std::mem::replace(&mut batch, rest);
            let mut records = Vec::with_capacity(events.len());
            for event in &events {
                if let Event::ModeChanged(mode) = event {
                    if journaled_mode == Some(*mode) {
                        continue;
                    }
                    journaled_mode = Some(*mode);
                }
                let record = if let Event::Text(text) = event {
                    Record::text("text", text)
                } else {
                    let (kind, data) = record(event);
                    if let Event::Skills(_) = event {
                        if journaled_skills.as_ref() == Some(&data) {
                            continue;
                        }
                        journaled_skills = Some(data.clone());
                    }
                    Record::new(kind, data)
                };
                records.push(if closing(event) {
                    record.closing()
                } else {
                    record
                });
            }
            let deadline = Instant::now() + JOURNAL_WRITE;
            let written = timeout_at(deadline, journal.append_batch(&records)).await;
            drop(records);
            if !matches!(written, Ok(Ok(()))) {
                let reason = match written {
                    Ok(Err(e)) => e.to_string(),
                    _ => "Journal write timed out".into(),
                };
                let mut message = format!("Storage failure: {reason}. Session stopped");
                // The journal says why it ends, in the room it keeps for that
                // (the limit leaves it), when it can still be written at all.
                // A write that timed out may still hold the file, and the session
                // stops within one write's limit: the closing records get what
                // is left of it.
                let closed = matches!(
                    timeout_at(deadline, async {
                        journal
                            .append_closing("error", json!(format!("{message}.")))
                            .await?;
                        journal.append_closing("stopped", Value::Null).await
                    })
                    .await,
                    Ok(Ok(()))
                );
                message.push_str(if closed {
                    "."
                } else {
                    "; journal may have an incomplete tail."
                });
                let _ = timeout(LAST_WORDS, tx.send(Event::Error(message))).await;
                break 'session;
            }
            for event in events {
                if !deliver(&tx, event).await {
                    // Stopping on a stalled interface is by design; doing it
                    // silently is not. The journal says why the session ended.
                    let reason = "The interface did not keep up with the vendor; session stopped.";
                    let _ = timeout(
                        JOURNAL_WRITE,
                        journal.append_closing("error", json!(reason)),
                    )
                    .await;
                    break 'session;
                }
            }
        }
    }
    control.shutdown();
    // The driver's last events have nowhere to go: dropping the receiver lets
    // its final sends fail at once instead of waiting out their timeouts.
    drop(engine_events);
    if timeout(DRIVER_STOP, &mut driver).await.is_err() {
        driver.abort();
        let _ = driver.await;
    }
}

fn record(event: &Event) -> (&'static str, Value) {
    match event {
        Event::Skills(skills) => {
            let skills: Vec<Value> = skills
                .iter()
                .map(|s| json!({"name":s.name,"description":s.description,"aliases":s.aliases}))
                .collect();
            ("skills", json!(skills))
        }
        Event::Models(models) => {
            let models: Vec<Value> = models
                .iter()
                .map(|m| {
                    json!({
                        "selection": m.selection,
                        "id": m.id,
                        "name": m.name,
                        "description": m.description,
                    })
                })
                .collect();
            ("models", json!(models))
        }
        Event::ModelSelected(id) => ("model_selected", json!(id)),
        Event::ModeChanged(mode) => ("mode", json!(mode.label())),
        Event::Effort(level) => ("effort", json!(level)),
        Event::Ready { session } => ("ready", json!(session)),
        Event::User(text) => ("user", json!(text)),
        Event::Started => ("started", Value::Null),
        Event::Text(text) => ("text", json!(text)),
        Event::Tool(call) => (
            "tool",
            json!({
                "id":call.id,"name":call.name,"target":call.target,
                "phase":call.phase.as_str(),"detail":call.detail}),
        ),
        Event::Approval {
            id,
            detail,
            summary,
        } => (
            "approval",
            json!({"id":id,"detail":detail,"summary":{
                "action":summary.action,"command":summary.command,"files":summary.files,
                "cwd":summary.cwd,"scope":summary.scope}}),
        ),
        Event::ApprovalClosed(id) => ("approval_closed", json!(id)),
        Event::Usage(text) => ("usage", json!(text)),
        Event::Background(tasks) => ("background", json!(tasks)),
        Event::Finished { outcome } => ("finished", json!(outcome.as_str())),
        Event::Hook {
            name,
            event,
            outcome,
            detail,
        } => {
            let mut data =
                json!({"name":name,"event":event,"outcome":outcome.as_str(),"detail":detail});
            if let Some(decision) = outcome.decision() {
                data["decision"] = json!(decision);
            }
            ("hook", data)
        }
        Event::Notice(text) => ("notice", json!(text)),
        Event::Error(text) => ("error", json!(text)),
        Event::Stopped => ("stopped", Value::Null),
    }
}

/// Export a bounded journal snapshot without overwriting any existing file.
///
/// # Errors
///
/// Fails if the journal cannot be read, or `target` exists or cannot be
/// written.
pub async fn export_journal(
    source: &std::path::Path,
    target: &std::path::Path,
) -> Result<(), ExportError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let read = |error| ExportError::Read {
        path: source.to_owned(),
        error,
    };
    let input = tokio::fs::File::open(source).await.map_err(read)?;
    let size = input.metadata().await.map_err(read)?.len();
    let mut output =
        octet_store::create_private(target)
            .await
            .map_err(|error| ExportError::Create {
                path: target.to_owned(),
                error,
            })?;
    let copied = async {
        tokio::io::copy(&mut input.take(size), &mut output).await?;
        output.flush().await?;
        output.sync_data().await
    }
    .await;
    if let Err(error) = copied {
        // A partial copy would look like a real export, and a retry to the
        // same path would then fail.
        drop(output);
        let _ = tokio::fs::remove_file(target).await;
        return Err(ExportError::Write {
            path: target.to_owned(),
            error,
        });
    }
    Ok(())
}

mod error;
pub use error::{ExportError, GoalError, SelectionError, SessionError};
pub mod background;
pub mod catalog;
pub mod goal;
pub mod model;
pub mod remote;
pub mod sessions;
pub mod skills;
pub mod text;
pub use octet_store::JournalSummary;
pub use sessions::{RecentSession, recent_sessions, recent_sessions_in};

pub use octet_engine::live::{ModelInfo, SkillInfo};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_claude_header_records_its_sign_in() {
        let mut config = Config::new(Engine::CLAUDE, "claude", "/work");
        assert_eq!(header(&config)["auth"], "subscription");
        config.auth = Auth::Key;
        assert_eq!(header(&config)["auth"], "key");
    }
    #[test]
    fn other_headers_have_no_auth() {
        let mut config = Config::new(Engine::CODEX, "codex", "/work");
        config.auth = Auth::Key;
        assert!(header(&config).get("auth").is_none());
    }
    #[test]
    fn a_hook_record_names_its_outcome_and_decision() {
        let hook = |outcome| Event::Hook {
            name: "PreToolUse:Bash".into(),
            event: "PreToolUse".into(),
            outcome,
            detail: String::new(),
        };
        let decided = event_json(&hook(HookOutcome::Decided("allow".into())));
        assert_eq!(decided["type"], "hook");
        assert_eq!(decided["data"]["outcome"], "decided");
        assert_eq!(decided["data"]["decision"], "allow");
        let ran = event_json(&hook(HookOutcome::Ran));
        assert_eq!(ran["data"]["outcome"], "ran");
        assert!(ran["data"].get("decision").is_none(), "{ran}");
    }

    #[test]
    fn a_tool_call_and_an_approval_journal_their_fields() {
        let call = Event::Tool(ToolCall {
            id: "t1".into(),
            name: "Bash".into(),
            target: "ls".into(),
            phase: ToolPhase::Failed,
            detail: "exit 2".into(),
        });
        assert_eq!(
            event_json(&call)["data"],
            json!({"id":"t1","name":"Bash","target":"ls","phase":"failed","detail":"exit 2"})
        );
        let summary = ApprovalSummary {
            command: Some("ls".into()),
            ..ApprovalSummary::new("Run a shell command")
        };
        let approval = Event::Approval {
            id: 3,
            detail: "{}".into(),
            summary,
        };
        let data = &event_json(&approval)["data"];
        assert_eq!(data["summary"]["action"], "Run a shell command");
        assert_eq!(data["summary"]["command"], "ls");
        assert_eq!(data["summary"]["scope"], APPROVAL_SCOPE);
    }

    #[test]
    fn a_json_line_escapes_c1_bidi_and_separators_and_reads_back_the_same() {
        let raw = "A\u{9b}2JB\u{9d}0;C1TITLE\u{9c}C\u{1b}D\u{202e}E\u{2028}F\u{61c}\u{200f}\u{2066}G\u{85}é—👩\u{200d}💻";
        let summary = ApprovalSummary {
            command: Some(raw.into()),
            ..ApprovalSummary::new(raw)
        };
        for event in [
            Event::Text(raw.into()),
            Event::Notice(raw.into()),
            Event::Approval {
                id: 1,
                detail: raw.into(),
                summary,
            },
        ] {
            let mut line = Vec::new();
            write_event_line(&event, &mut line);
            let text = String::from_utf8(line.clone()).unwrap();
            for c in text.chars() {
                assert!(
                    !matches!(c, '\u{80}'..='\u{9f}' | '\u{61c}' | '\u{200e}' | '\u{200f}'
                        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}'),
                    "{c:?} raw in {text}"
                );
            }
            assert!(
                text.contains("A\\u009b2JB\\u009d0;C1TITLE\\u009c"),
                "{text}"
            );
            assert!(text.contains("\\u202eE\\u2028F\\u061c"), "{text}");
            // Other characters stay as they are; a parser reads back the same value.
            assert!(text.contains("é—👩\u{200d}💻"), "{text}");
            assert!(text.ends_with('\n'));
            let back: Value = serde_json::from_slice(&line).unwrap();
            assert_eq!(back, event_json(&event));
        }
    }

    #[tokio::test]
    async fn a_failed_export_leaves_no_file() {
        let temp = octet_testkit::TempDir::new("octet-core-export");
        std::fs::create_dir_all(temp.path()).unwrap();
        // A directory opens, but reading it fails mid-copy.
        let source = temp.path().join("not-a-journal");
        std::fs::create_dir_all(&source).unwrap();
        let target = temp.path().join("export.jsonl");
        assert!(export_journal(&source, &target).await.is_err());
        assert!(!target.exists(), "a partial export was left behind");
    }
    #[test]
    fn an_event_line_is_its_json_and_a_newline() {
        let events = [
            Event::Text("a \"quoted\"\nline \u{1b}[2J é".into()),
            Event::Finished {
                outcome: Outcome::Completed,
            },
            Event::Stopped,
            Event::Error("why".into()),
        ];
        for event in events {
            let mut line = Vec::new();
            write_event_line(&event, &mut line);
            assert_eq!(line, format!("{}\n", event_json(&event)).into_bytes());
        }
    }
    #[test]
    fn adjacent_texts_are_joined_up_to_one_events_worth() {
        let text = |n: usize| Event::Text("x".repeat(n));
        let lengths = |events: Vec<Event>| -> Vec<Option<usize>> {
            events
                .iter()
                .map(|event| match event {
                    Event::Text(text) => Some(text.len()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            lengths(merge_text((0..40).map(|_| text(1024)))),
            [Some(MERGED_TEXT), Some(8 * 1024)]
        );
        assert_eq!(
            lengths(merge_text([
                text(20_000),
                text(20_000),
                text(40_000),
                text(1)
            ])),
            [Some(20_000), Some(20_000), Some(40_000), Some(1)]
        );
        assert_eq!(
            lengths(merge_text([
                text(1),
                Event::Started,
                text(2),
                text(3),
                Event::Stopped
            ])),
            [Some(1), None, Some(5), None]
        );
    }
    #[test]
    fn what_comes_before_a_turns_end_is_delivered_before_its_sync() {
        let text = || Event::Text("t".into());
        let finished = || Event::Finished {
            outcome: Outcome::Completed,
        };
        assert_eq!(first_part(&[text(), text(), finished(), Event::Stopped]), 2);
        assert_eq!(first_part(&[finished(), Event::Stopped, text()]), 3);
        assert_eq!(first_part(&[finished(), text(), finished()]), 2);
        assert_eq!(first_part(&[text(), Event::Error("e".repeat(4 * 1024))]), 2);
        assert_eq!(first_part(&[text(), Event::Error("e".into())]), 1);
        assert_eq!(first_part(&[text()]), 1);
        assert_eq!(first_part(&[]), 0);
    }
    /// The records of the journal at `path`, as `(type, data)`.
    fn journal_records(path: &Path) -> Vec<(String, Value)> {
        let text = std::fs::read_to_string(path).unwrap();
        text.lines()
            .enumerate()
            .map(|(seq, line)| {
                let record: Value = serde_json::from_str(line).unwrap();
                assert_eq!(record["seq"], seq, "{line:.80}");
                (
                    record["type"].as_str().unwrap().to_owned(),
                    record["data"].clone(),
                )
            })
            .collect()
    }
    /// Runs the pump over `events`, all already waiting, to the end; the
    /// events it delivered and the journal's records.
    async fn pump_all(events: Vec<Event>) -> (Vec<Event>, Vec<(String, Value)>) {
        let temp = octet_testkit::TempDir::new("octet-core-batch");
        let journal = Journal::create(temp.path()).await.unwrap();
        let path = journal.path().to_path_buf();
        let config = Config::new(Engine::DEMO, "demo", temp.path());
        let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
        let (engine_tx, engine_rx) = mpsc::channel(events.len());
        for event in events {
            engine_tx.try_send(event).unwrap();
        }
        drop(engine_tx);
        let (tx, mut rx) = mpsc::channel(8);
        let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
        let mut delivered = Vec::new();
        while let Some(event) = rx.recv().await {
            delivered.push(event);
        }
        pump.await.unwrap();
        (delivered, journal_records(&path))
    }
    #[tokio::test]
    async fn a_burst_of_text_is_journaled_and_delivered_as_fewer_larger_texts() {
        let deltas: Vec<String> = (0..3000).map(|n| format!("{n:>99}|")).collect();
        let mut events: Vec<Event> = deltas.iter().cloned().map(Event::Text).collect();
        events.push(Event::Finished {
            outcome: Outcome::Interrupted,
        });
        events.push(Event::Stopped);
        let (delivered, records) = pump_all(events).await;
        let reply = deltas.concat();
        // Delivered: every delta, in order, in fewer events, then the end.
        let texts: Vec<&str> = delivered
            .iter()
            .filter_map(|event| match event {
                Event::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts.concat(), reply);
        assert!(texts.len() < 300, "{} texts", texts.len());
        assert!(
            matches!(
                &delivered[texts.len()..],
                [Event::Finished { .. }, Event::Stopped]
            ),
            "{:?}",
            &delivered[texts.len()..]
        );
        // Journaled: the same texts, in the same order, before the end.
        let kinds: Vec<&str> = records.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(kinds.len(), texts.len() + 2);
        assert!(kinds[..texts.len()].iter().all(|kind| *kind == "text"));
        assert_eq!(kinds[texts.len()..], ["finished", "stopped"]);
        let journaled: String = records[..texts.len()]
            .iter()
            .map(|(_, data)| data.as_str().unwrap())
            .collect();
        assert_eq!(journaled, reply);
    }
    #[tokio::test]
    async fn text_is_never_joined_across_another_event() {
        let tool = Event::Tool(ToolCall {
            id: "t1".into(),
            name: "Bash".into(),
            target: "ls".into(),
            phase: ToolPhase::Running,
            detail: String::new(),
        });
        let text = |text: &str| Event::Text(text.into());
        let (delivered, records) = pump_all(vec![
            text("a"),
            text("b"),
            tool,
            text("c"),
            text("d"),
            Event::Finished {
                outcome: Outcome::Completed,
            },
        ])
        .await;
        assert!(
            matches!(
                delivered.as_slice(),
                [Event::Text(ab), Event::Tool(_), Event::Text(cd), Event::Finished { .. }]
                    if ab == "ab" && cd == "cd"
            ),
            "{delivered:?}"
        );
        let kinds: Vec<&str> = records.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(kinds, ["text", "tool", "text", "finished"]);
        assert_eq!(records[0].1, "ab");
        assert_eq!(records[2].1, "cd");
    }
    #[test]
    fn a_batch_whose_write_fails_delivers_none_of_it() {
        let temp = octet_testkit::TempDir::new("octet-core-failed-batch");
        let dir = temp.path().to_path_buf();
        let test = "tests::a_batch_whose_write_fails_delivers_none_of_it";
        octet_testkit::with_file_limit(test, 400, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let journal = Journal::create(&dir).await.unwrap();
                let path = journal.path().to_path_buf();
                let config = Config::new(Engine::DEMO, "demo", &dir);
                let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
                let (engine_tx, engine_rx) = mpsc::channel(8);
                let (tx, mut rx) = mpsc::channel(8);
                engine_tx.try_send(Event::Text("first".into())).unwrap();
                let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
                assert!(matches!(rx.recv().await, Some(Event::Text(t)) if t == "first"));
                // One batch (nothing runs between these sends on this
                // runtime) whose write runs past the disk's room partway.
                engine_tx.try_send(Event::Text("second".into())).unwrap();
                engine_tx.try_send(Event::Notice("n".repeat(600))).unwrap();
                let mut delivered = Vec::new();
                while let Some(event) = rx.recv().await {
                    delivered.push(event);
                }
                pump.await.unwrap();
                assert!(
                    matches!(delivered.as_slice(),
                        [Event::Error(error)] if error.starts_with("Storage failure")
                            && !error.contains("incomplete tail")),
                    "{delivered:?}"
                );
                // What the failed write left was cut away before the
                // records that say why the session stopped.
                let kinds: Vec<String> = journal_records(&path)
                    .into_iter()
                    .map(|(kind, _)| kind)
                    .collect();
                assert_eq!(kinds, ["text", "error", "stopped"]);
            });
        });
    }
    #[tokio::test]
    async fn a_consumer_stall_is_journaled() {
        let temp = octet_testkit::TempDir::new("octet-core-stall");
        let journal = Journal::create(temp.path()).await.unwrap();
        let path = journal.path().to_path_buf();
        let config = Config::new(Engine::DEMO, "demo", temp.path());
        let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
        let (engine_tx, engine_rx) = mpsc::channel(8);
        // The interface takes one event and then never reads again.
        let (tx, _never_read) = mpsc::channel(1);
        let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
        // Notices, not texts: adjacent texts would be joined into one event.
        for text in ["a", "b", "c"] {
            let _ = engine_tx.send(Event::Notice(text.into())).await;
        }
        tokio::time::timeout(Duration::from_secs(10), pump)
            .await
            .expect("the pump stopped")
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(last["type"], "error", "{text}");
        assert!(
            last["data"].as_str().unwrap().contains("did not keep up"),
            "{last}"
        );
    }
    #[tokio::test]
    async fn a_journal_stopped_by_its_limit_says_why() {
        let temp = octet_testkit::TempDir::new("octet-core-cap");
        let journal = Journal::create(temp.path()).await.unwrap();
        let path = journal.path().to_path_buf();
        let config = Config::new(Engine::DEMO, "demo", temp.path());
        let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
        let (engine_tx, engine_rx) = mpsc::channel(8);
        let (tx, mut rx) = mpsc::channel(8);
        let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
        tokio::spawn(async move {
            let chunk = "x".repeat(1024 * 1024);
            while engine_tx.send(Event::Text(chunk.clone())).await.is_ok() {}
        });
        let reader = tokio::spawn(async move {
            let mut last = None;
            while let Some(event) = rx.recv().await {
                last = Some(event);
            }
            last
        });
        tokio::time::timeout(Duration::from_secs(30), pump)
            .await
            .expect("the pump stopped")
            .unwrap();
        let last = reader.await.unwrap();
        // Its last records were written: the journal's tail is whole. It
        // says once that the session stopped.
        assert!(
            matches!(&last, Some(Event::Error(error))
                if error.contains("64 MiB")
                    && !error.contains("incomplete tail")
                    && error.to_lowercase().matches("session stopped").count() == 1),
            "{last:?}"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let tail: Vec<Value> = text
            .lines()
            .rev()
            .take(2)
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(tail[0]["type"], "stopped", "{:?}", tail[0]["type"]);
        assert_eq!(tail[1]["type"], "error", "{:?}", tail[1]["type"]);
        assert!(
            tail[1]["data"]
                .as_str()
                .unwrap()
                .contains("64 MiB session journal limit"),
            "{}",
            tail[1]["data"]
        );
    }
    #[test]
    fn a_journal_write_that_hangs_stops_the_session_within_one_write_limit() {
        // One blocking thread, held: the journal's writes wait behind it, as
        // they would on a disk that has stopped answering.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let temp = octet_testkit::TempDir::new("octet-core-hung");
        let (elapsed, last) = runtime.block_on(async {
            let journal = Journal::create(temp.path()).await.unwrap();
            let config = Config::new(Engine::DEMO, "demo", temp.path());
            let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
            let (engine_tx, engine_rx) = mpsc::channel(8);
            let (tx, mut rx) = mpsc::channel(8);
            let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
            tokio::task::spawn_blocking(move || {
                let _ = held_rx.recv_timeout(Duration::from_secs(20));
            });
            let started = tokio::time::Instant::now();
            let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
            engine_tx.send(Event::Text("a".into())).await.unwrap();
            let mut last = None;
            while let Some(event) = rx.recv().await {
                last = Some(event);
            }
            pump.await.unwrap();
            let elapsed = started.elapsed();
            drop(held_tx);
            (elapsed, last)
        });
        runtime.shutdown_timeout(Duration::from_secs(1));
        assert!(
            matches!(&last, Some(Event::Error(error)) if error.contains("incomplete tail")),
            "{last:?}"
        );
        assert!(
            elapsed < JOURNAL_WRITE + LAST_WORDS,
            "the session took {elapsed:?} to stop"
        );
    }
    /// A journal filled to `room` bytes short of the room kept for the
    /// records that end a session, and its path.
    async fn nearly_full_journal(dir: &Path, room: u64) -> (Journal, PathBuf) {
        const LIMIT: u64 = 64 * 1024 * 1024;
        const CLOSING_ROOM: u64 = 16 * 1024;
        let mut journal = Journal::create(dir).await.unwrap();
        let path = journal.path().to_path_buf();
        let size = || std::fs::metadata(&path).unwrap().len();
        let chunk = "x".repeat(1024 * 1024);
        while size() + 2 * 1024 * 1024 < LIMIT {
            journal.append("text", json!(chunk), false).await.unwrap();
        }
        // A record's frame around its text: write one and measure it.
        let before = size();
        journal.append("text", json!(""), false).await.unwrap();
        let frame = size() - before;
        let fill = LIMIT - CLOSING_ROOM - room - size() - frame;
        let text = "x".repeat(usize::try_from(fill).unwrap());
        journal.append("text", json!(text), false).await.unwrap();
        assert_eq!(size(), LIMIT - CLOSING_ROOM - room);
        (journal, path)
    }
    #[tokio::test]
    async fn a_session_that_ends_in_the_journals_last_room_ends_normally() {
        let temp = octet_testkit::TempDir::new("octet-core-last-room");
        // Too little room left under the kept room for a `finished` record.
        let (journal, path) = nearly_full_journal(temp.path(), 8).await;
        let config = Config::new(Engine::DEMO, "demo", temp.path());
        let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
        let (engine_tx, engine_rx) = mpsc::channel(8);
        let (tx, mut rx) = mpsc::channel(8);
        let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
        engine_tx
            .send(Event::Finished {
                outcome: octet_engine::live::Outcome::Completed,
            })
            .await
            .unwrap();
        engine_tx.send(Event::Stopped).await.unwrap();
        drop(engine_tx);
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        tokio::time::timeout(Duration::from_secs(10), pump)
            .await
            .expect("the pump stopped")
            .unwrap();
        assert!(
            matches!(events.as_slice(), [Event::Finished { .. }, Event::Stopped]),
            "{events:?}"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let kinds: Vec<String> = text
            .lines()
            .rev()
            .take(2)
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["type"].to_string())
            .collect();
        assert_eq!(kinds, [r#""stopped""#, r#""finished""#]);
    }
    #[tokio::test]
    async fn a_vendor_error_that_ends_a_session_in_the_journals_last_room_is_shown() {
        let temp = octet_testkit::TempDir::new("octet-core-last-error");
        let (journal, path) = nearly_full_journal(temp.path(), 8).await;
        let config = Config::new(Engine::DEMO, "demo", temp.path());
        let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
        let (engine_tx, engine_rx) = mpsc::channel(8);
        let (tx, mut rx) = mpsc::channel(8);
        let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
        let reason = "Codex exited unexpectedly";
        engine_tx.send(Event::Error(reason.into())).await.unwrap();
        engine_tx.send(Event::Stopped).await.unwrap();
        drop(engine_tx);
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        tokio::time::timeout(Duration::from_secs(10), pump)
            .await
            .expect("the pump stopped")
            .unwrap();
        assert!(
            matches!(events.as_slice(), [Event::Error(error), Event::Stopped] if error == reason),
            "{events:?}"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let tail: Vec<Value> = text
            .lines()
            .rev()
            .take(2)
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(tail[0]["type"], "stopped");
        assert_eq!(tail[1]["data"], reason);
    }
    #[tokio::test]
    async fn a_skills_list_is_journaled_only_when_it_changes() {
        let temp = octet_testkit::TempDir::new("octet-core-skills");
        let journal = Journal::create(temp.path()).await.unwrap();
        let path = journal.path().to_path_buf();
        let config = Config::new(Engine::DEMO, "demo", temp.path());
        let (handle, _driver_events, driver) = octet_engine::live::spawn(config);
        let (engine_tx, engine_rx) = mpsc::channel(8);
        let (tx, mut rx) = mpsc::channel(16);
        let pump = tokio::spawn(pump(engine_rx, journal, tx, handle, driver));
        let skill = |name: &str| SkillInfo {
            name: name.into(),
            description: "a skill".into(),
            aliases: Vec::new(),
            argument_hint: String::new(),
            path: None,
        };
        // A mode change and a reconnect each list the same skills again.
        for skills in [
            vec![skill("a")],
            vec![skill("a")],
            vec![skill("a"), skill("b")],
            vec![skill("a"), skill("b")],
        ] {
            engine_tx.send(Event::Skills(skills)).await.unwrap();
        }
        drop(engine_tx);
        let mut delivered = 0;
        while let Some(event) = rx.recv().await {
            delivered += usize::from(matches!(event, Event::Skills(_)));
        }
        pump.await.unwrap();
        // The interface still gets every list.
        assert_eq!(delivered, 4);
        let text = std::fs::read_to_string(&path).unwrap();
        let journaled = text
            .lines()
            .filter(|line| line.contains(r#""type":"skills""#))
            .count();
        assert_eq!(journaled, 2, "{text}");
    }
    #[tokio::test]
    async fn a_closed_receiver_is_not_a_delivery() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        assert!(!deliver(&tx, Event::Started).await);
        let (tx, mut rx) = mpsc::channel(1);
        assert!(deliver(&tx, Event::Started).await);
        assert!(matches!(rx.recv().await, Some(Event::Started)));
    }
}
