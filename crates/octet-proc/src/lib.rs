//! Bounded JSON-line transport for owned vendor subprocesses.
#[cfg(not(unix))]
compile_error!("Octet supports Linux and macOS only");

#[cfg(target_vendor = "apple")]
pub mod disk;
pub mod git;
mod group;
pub mod signal;
pub use group::GroupLeader;

use serde_json::Value;
use std::{
    collections::VecDeque,
    ffi::OsString,
    io,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinHandle,
    time::timeout,
};

#[derive(Clone)]
/// How to start a vendor process and how much of it to hold in memory.
pub struct ProcessConfig {
    /// The program to run.
    pub executable: PathBuf,
    /// Its arguments.
    pub args: Vec<OsString>,
    /// Extra environment variables for the child, on top of the inherited ones.
    pub env: Vec<(OsString, OsString)>,
    /// Inherited environment variables the child must not see. Removed
    /// before `env` is applied, so `env` can set one of them again.
    pub env_remove: Vec<OsString>,
    /// Its working directory; `None` keeps the caller's.
    pub cwd: Option<PathBuf>,
    /// Maximum number of bytes in one JSON payload, excluding LF.
    pub max_frame_bytes: usize,
    /// Maximum retained stdout frame bytes in the receive queue.
    pub queue_bytes: usize,
    /// Number of trailing stderr bytes kept for diagnostics.
    pub stderr_bytes: usize,
    /// Grace before process-group TERM.
    pub shutdown_grace: Duration,
    /// Grace between process-group TERM and KILL.
    pub term_grace: Duration,
}

impl std::fmt::Debug for ProcessConfig {
    /// Names the environment variables but never their values: they may be
    /// credentials.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<_> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("ProcessConfig")
            .field("executable", &self.executable)
            .field("args", &self.args)
            .field("env", &names)
            .field("env_remove", &self.env_remove)
            .field("cwd", &self.cwd)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("queue_bytes", &self.queue_bytes)
            .field("stderr_bytes", &self.stderr_bytes)
            .field("shutdown_grace", &self.shutdown_grace)
            .field("term_grace", &self.term_grace)
            .finish()
    }
}

#[derive(Debug, Error)]
/// Why the transport could not start, read or write.
pub enum ProcessError {
    /// The configuration's limits contradict each other.
    #[error("invalid process configuration: {0}")]
    InvalidConfig(&'static str),
    /// Spawning, reading or writing the child failed.
    #[error("process I/O failed: {0}")]
    Io(#[from] io::Error),
    /// A frame, sent or received, is over `max_frame_bytes`.
    #[error("JSON frame exceeds {limit} bytes")]
    FrameTooLarge {
        /// The limit it exceeded.
        limit: usize,
    },
    /// A received line is not valid JSON.
    #[error("invalid JSON frame: {0}")]
    InvalidJson(#[from] serde_json::Error),
    /// The child's stdin is gone: it exited, or shutdown began.
    #[error("process stdin is closed")]
    StdinClosed,
}

enum FrameEvent {
    Data(Box<[u8]>, OwnedSemaphorePermit),
    Error(ProcessError),
}

/// The frame a [`FrameParser`] is reading, and how far it has read.
#[derive(Clone, Default)]
struct FrameSource(Arc<Mutex<(Box<[u8]>, usize)>>);

impl io::Read for FrameSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut frame = self.0.lock().expect("frame source lock");
        let (bytes, at) = &mut *frame;
        let rest = &bytes[*at..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        *at += n;
        Ok(n)
    }
}

/// How much of a frame the parser reads at a time.
const PARSE_CHUNK: usize = 64 * 1024;

/// Parses frames with one parser for the session, so the buffer it decodes
/// strings into is grown once and kept. A parser made for each frame grows a
/// new one: for a 6 MiB command output with newlines or quotes in it, that is
/// an 8 MiB block a frame, which macOS keeps cached and dirty once freed
/// rather than reuse (about 400 MB after 64 such outputs). Kept, the buffer
/// holds at most `max.next_power_of_two()` bytes, `max` being the frame
/// limit.
struct FrameParser {
    source: FrameSource,
    values: serde_json::StreamDeserializer<
        'static,
        serde_json::de::IoRead<io::BufReader<FrameSource>>,
        Value,
    >,
}

impl FrameParser {
    fn new() -> Self {
        let source = FrameSource::default();
        let reader = io::BufReader::with_capacity(PARSE_CHUNK, source.clone());
        Self {
            source,
            values: serde_json::StreamDeserializer::new(serde_json::de::IoRead::new(reader)),
        }
    }

    /// Parses one frame, which must hold exactly one JSON value.
    fn parse(&mut self, bytes: Box<[u8]>) -> Result<Value, serde_json::Error> {
        *self.source.0.lock().expect("frame source lock") = (bytes, 0);
        let value = match (self.values.next(), self.values.next()) {
            (Some(Ok(value)), None) => Some(value),
            _ => None,
        };
        let (bytes, _) = std::mem::take(&mut *self.source.0.lock().expect("frame source lock"));
        if let Some(value) = value {
            return Ok(value);
        }
        // A bad frame ends the stream. Parsed again alone, its error gives
        // the place in this frame, not in the session's stream.
        *self = Self::new();
        serde_json::from_slice(&bytes)
    }
}

/// How long shutdown waits for the stderr reader to reach EOF once the child
/// is gone: a vendor's last words (why it rejected its arguments) may still
/// be in the pipe. A descendant that left the group may hold the pipe open,
/// hence the bound.
const STDERR_DRAIN: Duration = Duration::from_millis(100);

#[derive(Clone)]
/// A cloneable handle that writes frames to the child's stdin.
pub struct ProcessSender {
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    max_frame_bytes: usize,
}

impl std::fmt::Debug for ProcessSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessSender")
            .field("max_frame_bytes", &self.max_frame_bytes)
            .finish_non_exhaustive()
    }
}

impl ProcessSender {
    /// Writes `value` as one JSON line.
    ///
    /// # Errors
    ///
    /// `FrameTooLarge` if it serializes past the frame limit, `StdinClosed`
    /// once the child's stdin is gone, or `Io` if the write fails.
    pub async fn send(&self, value: &Value) -> Result<(), ProcessError> {
        // Serialize under the lock so concurrent senders cannot retain payload buffers.
        let mut guard = self.stdin.lock().await;
        if guard.is_none() {
            return Err(ProcessError::StdinClosed);
        }
        let mut payload = LimitedPayload {
            bytes: Vec::new(),
            limit: self.max_frame_bytes,
        };
        if serde_json::to_writer(&mut payload, value).is_err() {
            return Err(ProcessError::FrameTooLarge {
                limit: self.max_frame_bytes,
            });
        }
        // Taking ownership makes cancellation close the pipe rather than leaving a
        // partial frame for the next sender to append to.
        let mut stdin = guard.take().ok_or(ProcessError::StdinClosed)?;
        stdin.write_all(&payload.bytes).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        *guard = Some(stdin);
        Ok(())
    }
}

struct LimitedPayload {
    bytes: Vec<u8>,
    limit: usize,
}
impl io::Write for LimitedPayload {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("frame limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// How far shutdown had to go.
pub enum ShutdownStage {
    /// The child exited on its own once stdin closed.
    AlreadyExited,
    /// The process group needed SIGTERM.
    Term,
    /// The process group needed SIGKILL.
    Kill,
}

#[derive(Clone, Debug)]
/// What shutdown did, for callers that must confirm nothing is left running.
pub struct ShutdownReport {
    /// The child itself was waited for.
    pub reaped: bool,
    /// The strongest step taken.
    pub stage: ShutdownStage,
    /// Whether the owned process group was no longer observable after shutdown.
    pub descendants_stopped: bool,
    /// The last bytes the child wrote to stderr, for error messages.
    pub stderr_tail: Vec<u8>,
}

/// A vendor CLI in its own process group, read as bounded JSON lines.
pub struct Process {
    /// The child, which leads its own group: only this reaps it.
    leader: GroupLeader,
    sender: ProcessSender,
    frame_rx: mpsc::Receiver<FrameEvent>,
    reader_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<VecDeque<u8>>>,
    shutdown_grace: Duration,
    term_grace: Duration,
    shutdown_report: Option<ShutdownReport>,
    receive_failed: bool,
    parser: FrameParser,
    /// The child's process group, which it leads.
    group: libc::pid_t,
}

impl std::fmt::Debug for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Process")
            .field("group", &self.group)
            .field("receive_failed", &self.receive_failed)
            .field("shut_down", &self.shutdown_report.is_some())
            .finish_non_exhaustive()
    }
}

impl Process {
    /// Starts the child and its reader tasks. Call it inside a Tokio runtime:
    /// the pipes register with the runtime's reactor.
    ///
    /// # Errors
    ///
    /// `InvalidConfig` if the limits contradict each other, or `Io` if the
    /// child cannot start.
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime (the reader tasks are spawned on it),
    /// or if the OS reports no process ID for the child it just started.
    pub fn spawn(config: &ProcessConfig) -> Result<Self, ProcessError> {
        if config.max_frame_bytes == 0 || config.max_frame_bytes > config.queue_bytes {
            return Err(ProcessError::InvalidConfig(
                "max_frame_bytes must fit inside queue_bytes",
            ));
        }
        if config.queue_bytes > u32::MAX as usize {
            return Err(ProcessError::InvalidConfig(
                "queue_bytes exceeds semaphore capacity",
            ));
        }
        let mut command = Command::new(&config.executable);
        command.args(&config.args);
        for name in &config.env_remove {
            command.env_remove(name);
        }
        command.envs(config.env.iter().map(|(key, value)| (key, value)));
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.kill_on_drop(true);
        // SAFETY: pre_exec runs in the forked child before exec; setpgid is
        // async-signal-safe and the closure allocates nothing.
        unsafe {
            // The child becomes leader of a new process group before exec.
            command.pre_exec(|| {
                if libc::setpgid(0, 0) == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = command.spawn()?;
        let process_group = libc::pid_t::try_from(child.id().expect("spawned child must have pid"))
            .expect("pid fits pid_t");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (frame_tx, frame_rx) = mpsc::channel(64);
        let permits = Arc::new(Semaphore::new(config.queue_bytes));
        let reader_task = tokio::spawn(read_frames(
            stdout,
            frame_tx,
            permits,
            config.max_frame_bytes,
        ));
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(config.stderr_bytes)));
        let stderr_task = tokio::spawn(read_stderr(
            stderr,
            Arc::clone(&stderr_tail),
            config.stderr_bytes,
        ));
        Ok(Self {
            leader: GroupLeader::new(child),
            sender: ProcessSender {
                stdin: Arc::new(AsyncMutex::new(Some(stdin))),
                max_frame_bytes: config.max_frame_bytes,
            },
            frame_rx,
            reader_task: Some(reader_task),
            stderr_task: Some(stderr_task),
            stderr_tail,
            shutdown_grace: config.shutdown_grace,
            term_grace: config.term_grace,
            shutdown_report: None,
            receive_failed: false,
            parser: FrameParser::new(),
            group: process_group,
        })
    }

    /// A handle for writing to the child.
    pub fn sender(&self) -> ProcessSender {
        self.sender.clone()
    }

    /// The next JSON line from the child; `None` once its output ends.
    ///
    /// # Errors
    ///
    /// `InvalidJson` or `FrameTooLarge` for a bad line, or `Io` if reading
    /// fails. After an error the stream ends.
    pub async fn next_frame(&mut self) -> Result<Option<Value>, ProcessError> {
        if self.receive_failed {
            return Ok(None);
        }
        match self.frame_rx.recv().await {
            Some(FrameEvent::Data(bytes, _permit)) => match self.parser.parse(bytes) {
                Ok(value) => Ok(Some(value)),
                Err(error) => {
                    self.receive_failed = true;
                    if let Some(task) = &self.reader_task {
                        task.abort();
                    }
                    while self.frame_rx.try_recv().is_ok() {}
                    self.frame_rx.close();
                    Err(ProcessError::InvalidJson(error))
                }
            },
            Some(FrameEvent::Error(error)) => {
                self.receive_failed = true;
                Err(error)
            }
            None => Ok(None),
        }
    }

    /// Stops the child and its group: closes stdin, waits `shutdown_grace`,
    /// then SIGTERM and SIGKILL as needed. Calling it again returns the first
    /// report.
    ///
    /// # Panics
    ///
    /// Panics if the stderr reader panicked while holding its buffer.
    #[must_use = "a failed cleanup is only visible in the report"]
    pub async fn shutdown(&mut self) -> ShutdownReport {
        if let Some(report) = &self.shutdown_report {
            return report.clone();
        }
        // This path never takes the writer mutex: an unresponsive stdin write cannot delay kill.
        // A cooperative protocol child receives EOF if no write is currently in progress.
        if let Ok(mut guard) = self.sender.stdin.try_lock() {
            guard.take();
        }
        let mut stage = ShutdownStage::AlreadyExited;
        let initial_exit = self.leader.child().try_wait().ok().flatten().is_some();
        if !initial_exit {
            let _ = timeout(self.shutdown_grace, self.leader.child().wait()).await;
        }
        if self.group_alive() {
            stage = ShutdownStage::Term;
            self.signal_group(libc::SIGTERM);
            self.wait_for_group_exit(false).await;
        }
        if self.group_alive() {
            stage = ShutdownStage::Kill;
            self.kill_group();
            self.wait_for_group_exit(true).await;
        }
        let reaped = if self.leader.child().try_wait().ok().flatten().is_some() {
            true
        } else {
            matches!(
                timeout(self.term_grace, self.leader.child().wait()).await,
                Ok(Ok(_))
            )
        };
        if let Some(task) = &self.reader_task {
            task.abort();
        }
        if let Some(task) = self.reader_task.take() {
            let _ = task.await;
        }
        if let Some(mut task) = self.stderr_task.take()
            && timeout(STDERR_DRAIN, &mut task).await.is_err()
        {
            task.abort();
            let _ = task.await;
        }
        let stderr_tail = self
            .stderr_tail
            .lock()
            .expect("stderr ring lock")
            .iter()
            .copied()
            .collect();
        let descendants_stopped = !self.group_alive();
        let report = ShutdownReport {
            reaped,
            stage,
            descendants_stopped,
            stderr_tail,
        };
        self.shutdown_report = Some(report.clone());
        report
    }

    /// Shutdown ran and confirmed nothing is left running.
    fn shutdown_complete(&self) -> bool {
        self.shutdown_report
            .as_ref()
            .is_some_and(|report| report.reaped && report.descendants_stopped)
    }

    /// Waits, at most `term_grace`, for the group to be gone, reaping the
    /// leader once it exits. With `kill`, a member still seen is killed again
    /// each time: one forked as an earlier SIGKILL went out missed it.
    async fn wait_for_group_exit(&mut self, kill: bool) {
        let deadline = tokio::time::Instant::now() + self.term_grace;
        loop {
            let _ = self.leader.child().try_wait();
            if !self.group_alive() || tokio::time::Instant::now() >= deadline {
                break;
            }
            if kill {
                self.signal_group(libc::SIGKILL);
            }
            tokio::time::sleep_until(
                deadline.min(tokio::time::Instant::now() + Duration::from_millis(10)),
            )
            .await;
        }
    }

    /// SIGKILLs the group: while the leader is unreaped, killed, waited for
    /// and killed again (see [`GroupLeader::kill_group`]). Once it is reaped,
    /// a member seen just before keeps the group's id from reuse, and the
    /// group is killed once.
    fn kill_group(&self) {
        if !self.leader.kill_group() && self.group_alive() {
            self.signal_group(libc::SIGKILL);
        }
    }

    fn signal_group(&self, signal: i32) {
        debug_assert!(self.group > 1, "never signal init or every process");
        // SAFETY: killpg only sends a signal; the group is our own child's.
        unsafe {
            libc::killpg(self.group, signal);
        }
    }

    fn group_alive(&self) -> bool {
        // SAFETY: signal 0 performs only the existence and permission check.
        (unsafe { libc::killpg(self.group, 0) == 0 })
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Last-resort synchronous cleanup when callers forget explicit
        // shutdown; `kill_on_drop` then covers the leader itself.
        if !self.shutdown_complete() {
            self.kill_group();
        }
        if let Some(task) = &self.reader_task {
            task.abort();
        }
        if let Some(task) = &self.stderr_task {
            task.abort();
        }
    }
}

/// How much of a pipe one read takes, and the frame buffer's first size.
const READ_CHUNK: usize = 8192;

async fn read_frames<R: AsyncRead + Unpin>(
    mut stdout: R,
    tx: mpsc::Sender<FrameEvent>,
    permits: Arc<Semaphore>,
    max: usize,
) {
    let mut frame = Vec::with_capacity(max.min(READ_CHUNK));
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        match stdout.read(&mut chunk).await {
            Ok(0) => {
                if !frame.is_empty() {
                    let _ = tx
                        .send(FrameEvent::Error(ProcessError::Io(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "partial JSON frame at EOF",
                        ))))
                        .await;
                }
                break;
            }
            Ok(n) => {
                // Copy whole runs up to each newline instead of byte by byte.
                let mut rest = &chunk[..n];
                loop {
                    let newline = rest.iter().position(|byte| *byte == b'\n');
                    let part = &rest[..newline.unwrap_or(rest.len())];
                    if frame.len() + part.len() > max {
                        let _ = tx
                            .send(FrameEvent::Error(ProcessError::FrameTooLarge {
                                limit: max,
                            }))
                            .await;
                        return;
                    }
                    frame.extend_from_slice(part);
                    let Some(newline) = newline else {
                        break;
                    };
                    rest = &rest[newline + 1..];
                    // A blank line (or a stray CR) is no frame: JSONL readers skip it.
                    if frame.iter().all(u8::is_ascii_whitespace) {
                        frame.clear();
                        continue;
                    }
                    let size = frame.len();
                    let Ok(permit) = Arc::clone(&permits)
                        .acquire_many_owned(
                            u32::try_from(size.max(1))
                                .expect("frame size fits u32: queue_bytes is checked at spawn"),
                        )
                        .await
                    else {
                        return;
                    };
                    // Copy out the exact bytes and keep the buffer, at the
                    // size it grew to, for the next frame. It is never shrunk
                    // or replaced: macOS keeps a freed block of 8 MiB or more
                    // cached and dirty rather than reuse it, so a buffer grown
                    // afresh for each large frame held one such block per
                    // frame (about 400 MB after 64 big tool outputs). Kept, it
                    // holds at most `max.next_power_of_two()` bytes for the
                    // session: it starts at a power of two and doubles.
                    let complete: Box<[u8]> = frame.as_slice().into();
                    frame.clear();
                    if tx.send(FrameEvent::Data(complete, permit)).await.is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                let _ = tx.send(FrameEvent::Error(ProcessError::Io(error))).await;
                break;
            }
        }
    }
}

async fn read_stderr<R: AsyncRead + Unpin>(
    mut stderr: R,
    tail: Arc<Mutex<VecDeque<u8>>>,
    limit: usize,
) {
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let read = &chunk[..n];
                let keep = &read[read.len().saturating_sub(limit)..];
                let mut ring = tail.lock().expect("stderr ring lock");
                let excess = (ring.len() + keep.len()).saturating_sub(limit);
                ring.drain(..excess);
                ring.extend(keep);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FrameParser;
    use serde_json::json;

    fn frame(text: &str) -> Box<[u8]> {
        text.as_bytes().into()
    }

    #[test]
    fn one_parser_reads_frame_after_frame() {
        let mut parser = FrameParser::new();
        for (text, value) in [
            (r#"{"a":"x\ny \"z\""}"#, json!({"a": "x\ny \"z\""})),
            ("12", json!(12)),
            (" [true, null] ", json!([true, null])),
            (r#""\u00e9""#, json!("é")),
        ] {
            assert_eq!(parser.parse(frame(text)).unwrap(), value, "{text}");
        }
    }

    #[test]
    fn a_frame_holds_exactly_one_value_and_errors_name_its_own_place() {
        let mut parser = FrameParser::new();
        assert!(parser.parse(frame(r#"{"a":1}"#)).is_ok());
        for text in [r#"{"a":1} {"b":2}"#, "1 2", r#"{"a":"#, "nul", r#""\q""#] {
            let error = parser.parse(frame(text)).unwrap_err();
            assert_eq!(error.line(), 1, "{text}");
            assert!(error.column() <= text.len(), "{text}: {error}");
        }
        assert_eq!(parser.parse(frame("[1]")).unwrap(), json!([1]));
    }
}
