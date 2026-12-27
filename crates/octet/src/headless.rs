//! Print, JSON and RPC modes: one session without the terminal interface.
//! Approvals fail closed: print mode denies them, RPC clients answer them.
use crate::args::{CliError, check_prompt_size};
use octet_core::{
    Command, Config, Event, Mode, Outcome, Session, background::Background, event_json,
    write_event_line,
};
use serde_json::Value;
use std::path::PathBuf;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    signal::unix::{Signal, SignalKind, signal},
    sync::mpsc,
};

/// The longest RPC command line: a full prompt, JSON-escaped, with room.
const LINE_LIMIT: usize = 4 * octet_core::PROMPT_LIMIT;
/// Exit code after SIGINT, as shells report it.
pub(crate) const INTERRUPTED: i32 = 130;
/// Exit code after SIGTERM, as shells report it.
pub(crate) const TERMINATED: i32 = 143;
/// Writes `octet: text` to stderr. A closed stderr is not worth a panic:
/// the session must still shut down.
pub(crate) fn warn(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{}", warning(text));
}

/// `octet: text`, as [`warn`] writes it: without escape sequences, control or invisible
/// formatting characters (tabs and line breaks stay), so vendor text in a notice or an error
/// cannot steer the terminal.
fn warning(text: &str) -> String {
    format!("octet: {}", octet_core::text::strip(text))
}

/// `text`'s first line without control or invisible formatting characters:
/// vendor text must not steer the terminal, nor reorder what it shows.
pub(crate) fn plain(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !invisible(*c))
        .collect()
}

pub(crate) use octet_core::text::invisible;

/// What a denied approval was for, on one line with every character shown: each hidden one,
/// line breaks included, as its token (`\u{9d}`).
pub(crate) fn denied(summary: &octet_core::ApprovalSummary) -> String {
    use octet_core::text::visible;
    match &summary.command {
        Some(command) => format!("{}: {}", visible(&summary.action), visible(command)),
        None => visible(&summary.action),
    }
}

/// Runs `prompt` as one turn. Text mode writes the reply to stdout; JSON
/// mode writes every event as a line. Notices and errors go to stderr.
/// Exits 0 when the turn completes, 130 when interrupted (even if the vendor
/// then stops), 143 on SIGTERM, 1 otherwise.
pub(crate) async fn print(
    config: Config,
    directory: PathBuf,
    prompt: String,
    json: bool,
) -> Result<i32, String> {
    let (mut session, mut signals) = open_headless(config, directory).await?;
    let result = drive_print(&mut session, &mut signals, prompt, json).await;
    // Always, whatever the loop returned: the vendor stops and the journal
    // ends with its stop record.
    session.shutdown().await;
    result
}

/// SIGINT and SIGTERM, registered before the session opens so a signal
/// while it opens is handled too.
struct Signals {
    interrupt: Signal,
    terminate: Signal,
}

/// Registers the signals, then opens the session.
async fn open_headless(config: Config, directory: PathBuf) -> Result<(Session, Signals), String> {
    let signals = Signals {
        interrupt: signal(SignalKind::interrupt()).map_err(|e| e.to_string())?,
        terminate: signal(SignalKind::terminate()).map_err(|e| e.to_string())?,
    };
    let session = Session::open(config, directory)
        .await
        .map_err(|e| e.to_string())?;
    Ok((session, signals))
}

async fn drive_print(
    session: &mut Session,
    signals: &mut Signals,
    prompt: String,
    json: bool,
) -> Result<i32, String> {
    let mut out = Reply::default();
    let mut sent = false;
    let mut interrupted = false;
    let mut background = Background::default();
    // A finished turn's exit code, held while background work may still
    // start another turn.
    let mut held: Option<i32> = None;
    let code = loop {
        let event = tokio::select! {
            event = session.events.recv() => event,
            () = background.grace_over(), if held.is_some() => {
                match held {
                    Some(code) if !background.pending() => break code,
                    _ => continue,
                }
            }
            _ = signals.interrupt.recv() => {
                // The first ^C cancels a running turn; otherwise stop now.
                if sent && !interrupted && held.is_none() {
                    interrupted = true;
                    session.handle.interrupt();
                    continue;
                }
                break INTERRUPTED;
            }
            _ = signals.terminate.recv() => break TERMINATED,
        };
        // After ^C, a session that ends without finishing the turn (a vendor
        // that ignored the interrupt) still exits as interrupted.
        let stopped = if interrupted { INTERRUPTED } else { 1 };
        let Some(event) = event else {
            // The stream ended without `Stopped`: the session gave up (an
            // output reader that stalled), so say so rather than end quietly.
            warn(UNFINISHED);
            break stopped;
        };
        if json {
            write_line(&event_json(&event)).await?;
        }
        background.track(&event, held.is_some());
        match event {
            Event::Ready { .. } if !sent => {
                sent = true;
                session
                    .handle
                    .send(Command::Prompt(prompt.clone()))
                    .map_err(|e| e.to_string())?;
            }
            Event::Text(text) if !json => out.text(&text).await?,
            Event::Tool(_) if !json => out.tool().await?,
            Event::Approval { id, summary, .. } => {
                warn(&format!(
                    "denied an approval ({}); print mode cannot ask. \
                     Use --mode auto or --mode full-access for unattended runs.",
                    denied(&summary)
                ));
                session
                    .handle
                    .send(Command::Answer { id, allow: false })
                    .map_err(|e| e.to_string())?;
            }
            Event::Notice(text) | Event::Error(text) if !json => warn(&text),
            Event::Started => held = None,
            Event::Finished { outcome } => {
                let code = match outcome {
                    Outcome::Completed => 0,
                    Outcome::Interrupted => INTERRUPTED,
                    Outcome::Failed | Outcome::Other(_) => 1,
                };
                if interrupted || !background.pending() {
                    break code;
                }
                if !json {
                    warn(&format!(
                        "waiting for {} background task(s); Ctrl+C stops",
                        background.tasks()
                    ));
                }
                held = Some(code);
            }
            Event::Stopped => break stopped,
            _ => {}
        }
    };
    if !json {
        out.end_text().await?;
    }
    Ok(code)
}

/// Reads JSON-line commands from stdin and writes events as JSON lines to
/// stdout. Commands sent before `ready`, and prompts sent while a turn runs,
/// wait their turn in order. At the end of stdin the waiting work finishes,
/// with approvals nobody can answer any more denied. Exits 0 on `quit`, 0 at
/// the end of stdin if every turn completed, and 1 otherwise or if the
/// vendor stops.
pub(crate) async fn rpc(config: Config, directory: PathBuf) -> Result<i32, String> {
    let engine = config.engine;
    let (mut session, mut signals) = open_headless(config, directory).await?;
    let result = drive_rpc(&mut session, &mut signals, engine).await;
    session.shutdown().await;
    result
}

async fn drive_rpc(
    session: &mut Session,
    signals: &mut Signals,
    engine: octet_core::Engine,
) -> Result<i32, String> {
    let mut requests = read_lines(BufReader::new(stdin_on_a_thread()));
    let mut state = RpcState::default();
    let mut background = Background::default();
    let code = loop {
        if state.done(&background) {
            break i32::from(state.failed);
        }
        // What this wake-up writes, in order: one write and one flush.
        let mut out = Vec::new();
        let step = tokio::select! {
            () = background.grace_over() => Step::Next,
            // A signal stops the session cleanly: the vendor is stopped and
            // the journal finished before exit.
            _ = signals.interrupt.recv() => Step::End(INTERRUPTED),
            _ = signals.terminate.recv() => Step::End(TERMINATED),
            line = requests.recv(), if !state.input_closed => {
                if let Some(line) = line {
                    state.request(session, engine, line, &mut out)
                } else {
                    state.input_closed = true;
                    for id in std::mem::take(&mut state.approvals) {
                        send_or_report(session, Command::Answer { id, allow: false }, &mut out);
                    }
                    Step::Unflushed
                }
            }
            event = session.events.recv() => state.events(session, &mut background, event, &mut out),
        };
        if matches!(step, Step::Next) {
            state.flush(session, &mut out);
        }
        if !out.is_empty() {
            write_out(&out).await?;
        }
        if let Step::End(code) = step {
            break code;
        }
    };
    Ok(code)
}

/// What the RPC loop does after one wake-up's work.
enum Step {
    /// Sends the waiting commands it can, and goes on.
    Next,
    /// Goes on.
    Unflushed,
    /// Exits with this code.
    End(i32),
}

/// The most events one RPC wake-up writes.
const RPC_BATCH: usize = 64;

/// Why RPC refuses `compact` on the offline demo.
const NO_COMPACT: &str = "The offline demo has no context to compact";

/// Whether `engine`'s reasoning effort is fixed when its CLI starts (Claude):
/// the interface changes it by reconnecting, which `--rpc` cannot do.
fn effort_only_at_launch(engine: octet_core::Engine) -> bool {
    let provider = engine.provider();
    !provider.effort_live && !provider.offline
}

/// Why RPC refuses to set the effort where [`effort_only_at_launch`], and
/// how to start with what was asked: `level`, or (`None`) the vendor default.
fn effort_at_launch(engine: octet_core::Engine, level: Option<&str>) -> String {
    let how = match level {
        Some(_) => "start octet with --effort LEVEL",
        None => "start octet without --effort for the vendor default",
    };
    format!("{} takes reasoning effort at launch: {how}", engine.title())
}

/// Why a headless run ends when its session stops without saying so.
const UNFINISHED: &str = "The session ended without finishing the turn; see its journal";

/// Stdin, read on a plain thread and handed over in chunks. A read blocked
/// on the runtime's blocking pool would hold the process open after `quit`
/// for as long as the client keeps stdin open; a plain thread does not.
fn stdin_on_a_thread() -> ChannelReader {
    use std::io::Read;
    let (tx, rx) = mpsc::channel(4);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buffer = vec![0; 8192];
        loop {
            let chunk = match stdin.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => Ok(buffer[..n].to_vec()),
                Err(error) => Err(error),
            };
            let failed = chunk.is_err();
            if tx.blocking_send(chunk).is_err() || failed {
                break;
            }
        }
    });
    ChannelReader {
        chunks: rx,
        chunk: Vec::new(),
        read: 0,
    }
}

/// An `AsyncRead` over chunks from a channel; its end is end of input.
struct ChannelReader {
    chunks: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    chunk: Vec<u8>,
    read: usize,
}
impl tokio::io::AsyncRead for ChannelReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        use std::task::Poll;
        if self.read == self.chunk.len() {
            match self.chunks.poll_recv(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    self.chunk = chunk;
                    self.read = 0;
                }
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error)),
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
        let start = self.read;
        let n = buf.remaining().min(self.chunk.len() - start);
        buf.put_slice(&self.chunk[start..start + n]);
        self.read += n;
        Poll::Ready(Ok(()))
    }
}

/// The most RPC commands that may wait for `ready` or a running turn.
const RPC_WAITING: usize = 64;

/// What the RPC loop tracks between commands and events.
#[derive(Default)]
struct RpcState {
    /// The vendor session is ready for commands.
    ready: bool,
    /// A prompt is running.
    busy: bool,
    /// Commands waiting for `ready`, and prompts waiting for the turn.
    waiting: std::collections::VecDeque<Command>,
    /// Approvals the client has not answered.
    approvals: Vec<u64>,
    /// Stdin has ended.
    input_closed: bool,
    /// A turn failed.
    failed: bool,
}
impl RpcState {
    /// Whether the run is over: stdin has ended and nothing is left to do.
    fn done(&self, background: &Background) -> bool {
        self.input_closed && !self.busy && self.waiting.is_empty() && !background.pending()
    }

    /// Handles one command line from stdin; its lines go to `out`.
    fn request(
        &mut self,
        session: &Session,
        engine: octet_core::Engine,
        line: Result<String, String>,
        out: &mut Vec<u8>,
    ) -> Step {
        match line.and_then(|line| parse(&line)) {
            Ok(Request::Quit) => return Step::End(0),
            Ok(Request::Interrupt) => session.handle.interrupt(),
            // An answer is for the approval waiting now: it must not
            // queue behind a prompt for the next turn.
            Ok(Request::Send(answer @ Command::Answer { .. })) if self.ready => {
                send_or_report(session, answer, out);
            }
            // The offline demo has no context: `compact` is refused before
            // it would queue as a turn that never starts.
            Ok(Request::Send(Command::Compact)) if engine == octet_core::Engine::DEMO => {
                write_event_line(&Event::Error(NO_COMPACT.into()), out);
            }
            // A provider that takes effort only at launch cannot change it
            // in the session, and `--rpc` cannot reconnect. The offline demo
            // answers for itself that it has none.
            Ok(Request::Send(Command::SetEffort(level))) if effort_only_at_launch(engine) => {
                let message = effort_at_launch(engine, level.as_deref());
                write_event_line(&Event::Error(message), out);
            }
            Ok(Request::Send(_)) if self.waiting.len() >= RPC_WAITING => {
                let message = format!("Too many commands waiting ({RPC_WAITING})");
                write_event_line(&Event::Error(message), out);
            }
            Ok(Request::Send(command)) => self.waiting.push_back(command),
            Err(message) => write_event_line(&Event::Error(message), out),
        }
        Step::Next
    }

    /// Handles `event`, then each event already waiting behind it, up to
    /// [`RPC_BATCH`] in all, as if each had had a wake-up of its own: the
    /// waiting commands are sent after each, and they stop once the run is
    /// over. Their lines go to `out`; `None` is a session that ended.
    fn events(
        &mut self,
        session: &mut Session,
        background: &mut Background,
        mut event: Option<Event>,
        out: &mut Vec<u8>,
    ) -> Step {
        let mut handled = 0;
        loop {
            let Some(next) = event.take() else {
                write_event_line(&Event::Error(UNFINISHED.into()), out);
                return Step::End(1);
            };
            write_event_line(&next, out);
            background.track(&next, !self.busy);
            match next {
                Event::Ready { .. } => self.ready = true,
                // A turn Claude started of its own runs like a prompt.
                Event::Started => self.busy = true,
                Event::Finished { outcome } => {
                    self.busy = false;
                    self.failed |= matches!(outcome, Outcome::Failed | Outcome::Other(_));
                }
                Event::Approval { id, .. } if self.input_closed => {
                    send_or_report(session, Command::Answer { id, allow: false }, out);
                }
                Event::Approval { id, .. } => self.approvals.push(id),
                Event::ApprovalClosed(id) => self.approvals.retain(|open| *open != id),
                Event::Stopped => return Step::End(1),
                _ => {}
            }
            self.flush(session, out);
            handled += 1;
            if handled == RPC_BATCH || self.done(background) {
                break;
            }
            event = match session.events.try_recv() {
                Ok(next) => Some(next),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => None,
            };
        }
        // The waiting commands were sent after each event.
        Step::Unflushed
    }

    /// Sends waiting commands in order, stopping at a prompt while one runs.
    fn flush(&mut self, session: &Session, out: &mut Vec<u8>) {
        while self.ready {
            let prompt = self.waiting.front().is_some_and(Command::starts_turn);
            if prompt && self.busy {
                break;
            }
            let Some(command) = self.waiting.pop_front() else {
                break;
            };
            if send_or_report(session, command, out) && prompt {
                self.busy = true;
            }
        }
    }
}

/// Sends `command`; whether it was accepted (a refusal is an error line in
/// `out`).
fn send_or_report(session: &Session, command: Command, out: &mut Vec<u8>) -> bool {
    match session.handle.send(command) {
        Ok(()) => true,
        Err(error) => {
            write_event_line(&Event::Error(error.to_string()), out);
            false
        }
    }
}

/// The prompt for `--print -`: all of stdin, less one trailing newline.
///
/// # Errors
///
/// A run failure if stdin cannot be read; a usage error for a prompt over
/// the limit or not UTF-8.
pub(crate) async fn read_prompt() -> Result<String, CliError> {
    let mut bytes = Vec::new();
    // Read past the limit, so a longer prompt is reported as one rather
    // than cut, possibly inside a character.
    tokio::io::stdin()
        .take(octet_core::PROMPT_LIMIT as u64 + 3)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| CliError::Run(format!("Cannot read the prompt from stdin: {e}")))?;
    prompt_text(bytes)
}

/// The prompt in `bytes`, less one line ending, checked against the limit
/// before UTF-8.
pub(crate) fn prompt_text(mut bytes: Vec<u8>) -> Result<String, CliError> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    check_prompt_size(bytes.len())?;
    String::from_utf8(bytes).map_err(|_| CliError::Usage("The prompt is not UTF-8 text".into()))
}

/// One RPC command.
#[derive(Debug, PartialEq)]
enum Request {
    Send(Command),
    Interrupt,
    Quit,
}

/// Parses `{"type": …}` commands: prompt, answer, interrupt, mode, effort,
/// compact and quit.
fn parse(line: &str) -> Result<Request, String> {
    let v: Value = serde_json::from_str(line).map_err(|e| format!("Invalid JSON: {e}"))?;
    let send = |command| Ok(Request::Send(command));
    match v["type"].as_str().unwrap_or_default() {
        "prompt" => match v["text"].as_str() {
            Some(text) => send(Command::Prompt(text.to_owned())),
            None => Err(r#"prompt needs "text""#.into()),
        },
        "answer" => match (v["id"].as_u64(), v["allow"].as_bool()) {
            (Some(id), Some(allow)) => send(Command::Answer { id, allow }),
            _ => Err(r#"answer needs "id" and "allow""#.into()),
        },
        "interrupt" => Ok(Request::Interrupt),
        "mode" => match v["mode"].as_str().and_then(Mode::parse) {
            Some(mode) => send(Command::SetMode(mode)),
            None => Err(r#"mode needs "mode": ask, accept-edits, auto or full-access"#.into()),
        },
        "effort" => match v.get("level") {
            // No `level` is a question, as `/effort` alone is: it names the
            // level in force and changes nothing.
            None => send(Command::DescribeEffort),
            Some(Value::Null) => send(Command::SetEffort(None)),
            Some(Value::String(level)) if octet_core::valid_effort(level) => {
                send(Command::SetEffort(Some(level.clone())))
            }
            _ => Err(
                r#"effort needs "level": one word, or null for the vendor default; leave "level" out to ask"#
                    .into(),
            ),
        },
        "compact" => send(Command::Compact),
        "quit" => Ok(Request::Quit),
        other => Err(format!(
            "Unknown command type {other:?}; use prompt, answer, interrupt, mode, effort, \
             compact or quit"
        )),
    }
}

/// Reads lines on a task of their own, so a partly read line survives the
/// select loop. A line over `LINE_LIMIT` is skipped whole and reported.
fn read_lines(
    mut reader: impl AsyncBufRead + Unpin + Send + 'static,
) -> mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            let Ok(Some(line)) = read_line(&mut reader).await else {
                break;
            };
            if matches!(&line, Ok(text) if text.trim().is_empty()) {
                continue;
            }
            if tx.send(line).await.is_err() {
                break;
            }
        }
    });
    rx
}

/// One line without its ending; `Err` for a line too long or not UTF-8.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> std::io::Result<Option<Result<String, String>>> {
    let mut line = Vec::new();
    let limit = LINE_LIMIT as u64 + 1;
    if (&mut *reader)
        .take(limit)
        .read_until(b'\n', &mut line)
        .await?
        == 0
    {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') && line.len() > LINE_LIMIT {
        // Skip the rest of the line, in bounded pieces.
        let mut rest = Vec::new();
        loop {
            rest.clear();
            let read = (&mut *reader)
                .take(limit)
                .read_until(b'\n', &mut rest)
                .await?;
            if read == 0 || rest.last() == Some(&b'\n') {
                break;
            }
        }
        return Ok(Some(Err(format!(
            "A command line is over {LINE_LIMIT} bytes"
        ))));
    }
    Ok(Some(
        String::from_utf8(line)
            .map(|text| text.trim_end_matches(['\n', '\r']).to_owned())
            .map_err(|_| "A command line is not UTF-8".to_owned()),
    ))
}

/// The reply text in print mode, streamed to stdout through the stripping cleaner, whether or
/// not stdout is a terminal: escape sequences (even split across chunks), control and invisible
/// formatting characters go; tabs and line breaks stay. JSON mode is the raw form.
struct Reply {
    /// Cleans the reply as it streams.
    clean: octet_core::text::Sanitizer,
    /// Whether the last text written left a line open.
    open_line: bool,
    /// Whether any reply text was written.
    written: bool,
    /// A tool call came after the text: the next text is a new paragraph.
    paragraph: bool,
}
impl Default for Reply {
    fn default() -> Self {
        Self {
            clean: octet_core::text::Sanitizer::keeping_tabs(),
            open_line: false,
            written: false,
            paragraph: false,
        }
    }
}
impl Reply {
    /// `text` as print mode writes it, continuing from the text before it.
    fn shown(&mut self, text: &str) -> String {
        self.clean.push(text)
    }
    async fn text(&mut self, text: &str) -> Result<(), String> {
        let text = &self.shown(text);
        if !text.is_empty() {
            if std::mem::take(&mut self.paragraph) {
                write_out(b"\n").await?;
            }
            self.open_line = !text.ends_with('\n');
            self.written = true;
        }
        write_out(text.as_bytes()).await
    }
    /// A tool call: the line is ended now, so a note about it (a denied
    /// approval) starts its own line, and the text after it is a new
    /// paragraph, as the terminal interface shows it.
    async fn tool(&mut self) -> Result<(), String> {
        if self.written {
            self.end_text().await?;
            self.paragraph = true;
        }
        Ok(())
    }
    /// Ends the reply with a newline, if it did not end with one.
    async fn end_text(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.open_line) {
            write_out(b"\n").await?;
        }
        Ok(())
    }
}

/// Writes `value` as one JSON line.
async fn write_line(value: &Value) -> Result<(), String> {
    write_out(format!("{value}\n").as_bytes()).await
}

/// Writes to stdout and flushes, so a reader sees each line as it happens.
async fn write_out(bytes: &[u8]) -> Result<(), String> {
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(bytes)
        .await
        .and(stdout.flush().await)
        .map_err(|e| format!("Cannot write to stdout: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_commands_parse_or_say_what_is_wrong() {
        assert_eq!(
            parse(r#"{"type":"prompt","text":"hi"}"#),
            Ok(Request::Send(Command::Prompt("hi".into())))
        );
        assert_eq!(
            parse(r#"{"type":"answer","id":3,"allow":false}"#),
            Ok(Request::Send(Command::Answer {
                id: 3,
                allow: false
            }))
        );
        assert_eq!(
            parse(r#"{"type":"mode","mode":"auto"}"#),
            Ok(Request::Send(Command::SetMode(Mode::Auto)))
        );
        assert_eq!(
            parse(r#"{"type":"effort","level":null}"#),
            Ok(Request::Send(Command::SetEffort(None)))
        );
        assert_eq!(
            parse(r#"{"type":"compact"}"#),
            Ok(Request::Send(Command::Compact))
        );
        assert_eq!(parse(r#"{"type":"interrupt"}"#), Ok(Request::Interrupt));
        assert_eq!(parse(r#"{"type":"quit"}"#), Ok(Request::Quit));
        assert!(parse(r#"{"type":"prompt"}"#).unwrap_err().contains("text"));
        // A missing `level` asks; an explicit null resets; anything else
        // that is not a word is an error.
        assert_eq!(
            parse(r#"{"type":"effort"}"#),
            Ok(Request::Send(Command::DescribeEffort))
        );
        assert_eq!(
            parse(r#"{"type":"effort","level":"high"}"#),
            Ok(Request::Send(Command::SetEffort(Some("high".into()))))
        );
        assert!(parse(r#"{"type":"effort","level":"two words"}"#).is_err());
        assert!(parse(r#"{"type":"effort","level":5}"#).is_err());
        assert!(parse("not json").unwrap_err().starts_with("Invalid JSON"));
    }

    #[tokio::test]
    async fn long_lines_are_skipped_whole() {
        let long = "x".repeat(LINE_LIMIT + 10);
        let input = format!("{long}\nshort\r\n");
        let mut reader = BufReader::new(input.as_bytes());
        assert!(read_line(&mut reader).await.unwrap().unwrap().is_err());
        assert_eq!(
            read_line(&mut reader).await.unwrap().unwrap(),
            Ok("short".to_owned())
        );
        assert_eq!(read_line(&mut reader).await.unwrap(), None);
    }

    #[test]
    fn plain_text_loses_bidi_and_zero_width_characters() {
        assert_eq!(plain("/bin/cl\u{200b}aude"), "/bin/claude");
        assert_eq!(plain("rm \u{202e}fdp.exe"), "rm fdp.exe");
        assert_eq!(plain("a\u{2066}b\u{2069}\u{feff}c"), "abc");
        assert_eq!(plain("naïve — ok"), "naïve — ok");
    }

    #[test]
    fn a_denied_approval_names_every_character_on_one_line() {
        let summary = octet_core::ApprovalSummary {
            command: Some("echo \u{1b}[2Jhi\rthere\nrm -rf /\u{9d}x\u{9c}\u{200b}\u{2028}".into()),
            ..octet_core::ApprovalSummary::new("Run\u{1b}[31m a shell command\nsecond")
        };
        assert_eq!(
            denied(&summary),
            "Run\\u{1b}[31m a shell command\\u{a}second: \
             echo \\u{1b}[2Jhi\\u{d}there\\u{a}rm -rf /\\u{9d}x\\u{9c}\\u{200b}\\u{2028}"
        );
        let bare = octet_core::ApprovalSummary::new("Approve a Codex request");
        assert_eq!(denied(&bare), "Approve a Codex request");
    }

    #[test]
    fn print_mode_strips_what_a_terminal_would_act_on() {
        // A reply, streamed: escape sequences split across chunks go, tabs and lines stay.
        let mut reply = Reply::default();
        let chunks = [
            "hello \u{1b}]0;PWNED-TITLE\u{7} \u{1b}]52;c;cm0gLXJmIH4K",
            "\u{7} \u{1b}[2J\u{1b}[31mRED\u{1b}[0m \u{1b}]8;;http://evil.example\u{7}click\u{1b}]8;;\u{7}\n",
            "\tcode\u{9d}0;C1TITLE\u{9c} \u{9b}2Jx zw\u{200b}\u{2028}next\r\n",
        ];
        let shown: String = chunks.iter().map(|chunk| reply.shown(chunk)).collect();
        assert_eq!(shown, "hello   RED click\n\tcode x zw\nnext\n");
        // A notice or an error.
        assert_eq!(
            warning("boom \u{1b}]0;ERR-TITLE\u{7}\u{1b}]52;c;ZXZpbA==\u{7}\u{1b}[1A\rforged"),
            "octet: boom forged"
        );
    }
}
