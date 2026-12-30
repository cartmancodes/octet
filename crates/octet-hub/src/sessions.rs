//! The sessions the hub can reach: each running terminal UI's registration, its bridge socket
//! and its journals.
//!
//! # Replay and live events
//!
//! A session's [`Tail`] of its newest journal is the source of truth for live events. It starts
//! at the last whole line of the newest journal when the hub first sees the session (older
//! history is for [`replay`](crate::tail::replay)), and moves to each later journal from its
//! first byte, after the old journal's remaining whole lines are emitted. The old session can
//! still write its last records (usage, an error, `stopped`) after the new journal begins, so
//! the old journal's tail is kept and read alongside until it has a `stopped` record or ten
//! seconds have passed; its late records go out under its own name. Within a journal, records
//! are emitted in order, so a client's position is the last `seq` it has of each journal. A client that
//! subscribes registers first, then replays page by page (each page's last record is the next
//! cursor), meanwhile buffering live [`SessionUpdate::Event`]s in a capped buffer (a client that
//! overflows it is dropped, and resumes from its cursor), and then drops every buffered event at
//! or below what it has of that event's journal. Everything the tail emits after the
//! subscription is either in the replay or delivered live, so nothing is lost and nothing
//! repeats.
//!
//! # When the tails are read
//!
//! A terminal UI's bridge sends a `wrote` line once the vendor events it took are in the
//! journal, and the hub reads that session's tails as soon as the line arrives. Once a bridge has
//! sent one, its session is read on the timer only as a safety net, once a second; a session whose
//! bridge never sends it (one from before the line) or that has no link is read every 100 ms, as
//! before. A hub from before the line passes it over, as it does any type it does not know.
//!
//! # Facts
//!
//! The records a session's tails read also keep its [`Facts`]: the latest usage line, how many
//! error records came since the hub first saw it (for the error push), and whether the last
//! finished turn's reply ended on a question. When the hub first sees a session they are seeded
//! from at most the last [`SEED_BYTES`] of its newest journal (errors aside: those were before the
//! hub looked). A journal the session moved on from keeps every fact while it is drained before
//! the newest starts; what it gets later, read beside the newest, only counts errors. Moving on
//! to a fresh journal drops the question, which was the old journal's. A change to
//! them is a [`SessionUpdate::Changed`] after the records' events.
use crate::{
    push::Snapshot,
    tail::{Tail, event_of, file_name},
};
use octet_core::remote::{
    protocol::{
        BridgeCommand, Code, MAX_BRIDGE_LINE, MAX_MESSAGE, MAX_SESSION_ROWS, VERSION,
        bridge_command_json, sessions_frame,
    },
    run::Registration,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::SeekFrom,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc,
    task::AbortHandle,
    time::{Instant, Interval, MissedTickBehavior, interval_at, sleep_until, timeout},
};

/// How often a session's journals are read for new records while its bridge does not say when
/// it wrote them (a terminal UI from before the `wrote` line), or it has no link.
const TAIL_EVERY: Duration = Duration::from_millis(100);
/// How often a session whose bridge says when it wrote is read all the same: a safety net, in
/// case a nudge goes missing. Its nudges are what bring its records.
const NUDGED_EVERY: Duration = Duration::from_secs(1);
/// The least time from the start of one read of a session's journals to the read a nudge asks
/// for. A read costs about 0.25 ms of hub CPU: one per record, at 100 records a second, took 3 %
/// of a core (0.6 % before nudges), so while a session streams its nudges are read at most this
/// often, the last of a burst included. A nudge after a quiet spell is read at once.
const NUDGE_GAP: Duration = Duration::from_millis(25);
/// How long a bridge gets to accept a connection.
const CONNECT_WITHIN: Duration = Duration::from_millis(500);
/// How long one write to a bridge may take before the bridge is let go.
const WRITE_STALL: Duration = Duration::from_secs(30);
/// Lines waiting to be written to one bridge before it counts as too slow.
const LINK_QUEUE: usize = 64;
/// Frames read from bridges and not yet taken by [`Sessions::next`].
const INBOUND_QUEUE: usize = 256;
/// The longest line read from a bridge: a whole line and its newline.
const LINE_LIMIT: u64 = MAX_BRIDGE_LINE as u64 + 1;
/// The largest registration file read.
const REGISTRATION_LIMIT: u64 = 1024 * 1024;
/// The longest `goal` and `now` in a `sessions` row, in characters.
const GOAL_CHARS: usize = 200;
/// The optional row fields a `sessions` frame over [`MAX_MESSAGE`] drops, in this order: each
/// from every row, least recently active first, before the next. The approval keeps its count.
const SHED: [&str; 4] = ["approval", "usage", "now", "goal"];
/// How long a journal the session has moved on from is still read for its last records.
const FOLLOW_PREVIOUS: Duration = Duration::from_secs(10);
/// The most of a reply kept to tell whether it ended on a question, in characters.
const REPLY_CHARS: usize = 256;
/// The most of the newest journal read to seed a session's facts when the hub first sees it.
const SEED_BYTES: u64 = 256 * 1024;
/// Seeds read at once when the hub finds many sessions (at start, say).
const SEEDS_AT_ONCE: usize = 8;

/// What changed in the sessions since the last call to [`Sessions::next`].
#[derive(Debug, PartialEq)]
pub(crate) enum SessionUpdate {
    /// A new journal record: `record` is the event `{type, data}` and `seq` the record's number
    /// within `journal`, a file name.
    Event {
        id: String,
        journal: String,
        seq: u64,
        record: Value,
    },
    /// The session's state arrived: see [`Sessions::state`].
    State { id: String },
    /// The session's catalog arrived: see [`Sessions::catalog`].
    Catalog { id: String },
    /// The bridge answered command `req`: `ok` is false for a refusal, whose reason is `message`
    /// and code `code` (when the bridge gave a known one).
    Reply {
        id: String,
        req: u64,
        ok: bool,
        message: String,
        code: Option<Code>,
    },
    /// Sessions came, went or changed what a `sessions` row shows.
    Changed,
}

/// A frame from a bridge, or the end of its link.
#[derive(Debug)]
enum Frame {
    State(Value),
    Catalog(Value),
    /// The bridge's vendor events up to now are in the journal: read it.
    Wrote,
    Reply {
        req: u64,
        ok: bool,
        message: String,
        code: Option<Code>,
    },
    Closed,
}

/// A frame and where it came from: the session and which of its links.
#[derive(Debug)]
struct Inbound {
    session: String,
    link: u64,
    frame: Frame,
}

/// The connection to one bridge: the queue its writer drains, and the tasks.
#[derive(Debug)]
struct Link {
    number: u64,
    lines: mpsc::Sender<String>,
    reader: AbortHandle,
    writer: AbortHandle,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
    }
}

/// A journal the session moved on from, read for its last records until `until`.
#[derive(Debug)]
struct Previous {
    tail: Tail,
    until: Instant,
}

/// Most characters of a gist's text, and files in it.
const GIST_CHARS: usize = 200;
const GIST_FILES: usize = 3;

/// `text` cut to `GIST_CHARS` characters (on a character boundary, and never inside an escaped
/// token or a count: [`octet_core::text::cut_at`]), with "…" when it was cut.
fn clip(text: &str) -> String {
    match text.char_indices().nth(GIST_CHARS) {
        Some((end, _)) => format!("{}…", &text[..octet_core::text::cut_at(text, end)]),
        None => text.to_owned(),
    }
}

/// A command's first line, clipped; "…" also marks the lines left out.
fn clip_command(command: &str) -> String {
    let command = command.trim_start();
    let (first, rest) = command.split_once('\n').unwrap_or((command, ""));
    let mut line = clip(first.trim_end());
    if !rest.trim().is_empty() && !line.ends_with('…') {
        line.push('…');
    }
    line
}

/// An approval of the bridge's state as the `sessions` row carries it: just its gist, so a row
/// stays small whatever the summary holds. The session's own state frame has the whole summary.
/// None when the entry has no numeric id or no object summary.
fn gist(approval: &Value) -> Option<Value> {
    let id = approval.get("id")?.as_u64()?;
    let summary = approval.get("summary")?.as_object()?;
    let text = |key: &str| summary.get(key)?.as_str();
    let mut out = serde_json::Map::new();
    for key in ["action", "scope", "cwd"] {
        if let Some(value) = text(key) {
            out.insert(key.into(), json!(clip(value)));
        }
    }
    if let Some(command) = text("command") {
        out.insert("command".into(), json!(clip_command(command)));
    }
    if let Some(files) = summary.get("files").and_then(Value::as_array) {
        let mut shown: Vec<String> = files
            .iter()
            .filter_map(Value::as_str)
            .take(GIST_FILES)
            .map(clip)
            .collect();
        if files.len() > GIST_FILES {
            shown.push(format!("+{} more", files.len() - GIST_FILES));
        }
        out.insert("files".into(), json!(shown));
    }
    Some(json!({"id": id, "summary": out}))
}

/// What a session's journal records have said that its row and the pusher show.
#[derive(Debug, Default)]
struct Facts {
    /// The latest `usage` record's text, clipped to [`GOAL_CHARS`].
    usage: Option<String>,
    /// `error` records read since the hub first saw the session.
    errors: u64,
    /// The last [`REPLY_CHARS`] characters of the reply text since the last `user` record.
    reply: String,
    /// The last finished turn completed and its reply, trimmed, ended on `?`; cleared by the next
    /// `user` record, or when the session moves on to a fresh journal. A heuristic: the reply
    /// may ask in other words, or quote a question.
    question: bool,
}

impl Facts {
    /// Takes one record of `kind` with `data`; whether the row or the pusher sees a change. A
    /// reply's chunk costs at most [`REPLY_CHARS`] characters of work, however long it or the
    /// reply is.
    fn take(&mut self, kind: &str, data: &Value) -> bool {
        match kind {
            "usage" => {
                let Some(text) = data.as_str() else {
                    return false;
                };
                let usage: String = text.chars().take(GOAL_CHARS).collect();
                if self.usage.as_ref() == Some(&usage) {
                    return false;
                }
                self.usage = Some(usage);
                true
            }
            "error" => {
                self.errors = self.errors.saturating_add(1);
                true
            }
            "text" => {
                if let Some(chunk) = data.as_str() {
                    self.hear(chunk);
                }
                false
            }
            "user" => {
                self.reply.clear();
                std::mem::replace(&mut self.question, false)
            }
            "finished" => {
                // Only a turn that completed asked: an interrupted or failed one was cut short.
                let asked =
                    data.as_str() == Some("completed") && self.reply.trim_end().ends_with('?');
                asked != std::mem::replace(&mut self.question, asked)
            }
            _ => false,
        }
    }

    /// Takes one record of `kind` from a journal the session moved on from, read after the
    /// newest began ([`Heard::Late`]): only an error counts, since the usage, reply and question
    /// are the newest journal's now. Whether the pusher sees a change.
    fn take_late(&mut self, kind: &str) -> bool {
        kind == "error" && self.take(kind, &Value::Null)
    }

    /// Adds a chunk of the reply, keeping its last [`REPLY_CHARS`] characters.
    fn hear(&mut self, chunk: &str) {
        self.reply.push_str(last_chars(chunk, REPLY_CHARS));
        // At most twice the limit here, so counting is bounded too.
        let extra = self.reply.chars().count().saturating_sub(REPLY_CHARS);
        if extra > 0 {
            let cut = self
                .reply
                .char_indices()
                .nth(extra)
                .map_or(self.reply.len(), |(at, _)| at);
            self.reply.drain(..cut);
        }
    }
}

/// The last `count` characters of `text` (all of it when shorter), found from its end.
fn last_chars(text: &str, count: usize) -> &str {
    match count.checked_sub(1) {
        None => "",
        Some(back) => text
            .char_indices()
            .rev()
            .nth(back)
            .map_or(text, |(at, _)| &text[at..]),
    }
}

/// The record kinds a seed parses, as a journal line spells them; any other line is passed over
/// without being parsed.
const SEEDED: [&[u8]; 5] = [
    br#""type":"usage""#,
    br#""type":"error""#,
    br#""type":"text""#,
    br#""type":"user""#,
    br#""type":"finished""#,
];

/// [`seed_now`] off the async threads.
#[cfg(test)]
async fn seed(journal: &Path, end: u64) -> (Facts, u64) {
    let journal = journal.to_owned();
    tokio::task::spawn_blocking(move || seed_now(&journal, end))
        .await
        .unwrap_or_default()
}

/// The facts the last [`SEED_BYTES`] before `end` of `journal` hold, and the bytes read. One
/// bounded read, of the window and the byte before it: when the window starts past the
/// journal's beginning, everything through the first newline read is the end of an earlier line
/// and is passed over, so a line that starts the window exactly is kept whole. It blocks: the
/// hub runs it off the async threads ([`Sessions::seed_all`]). Errors are not counted: they
/// were before the hub looked. A journal that cannot be read seeds nothing.
fn seed_now(journal: &Path, end: u64) -> (Facts, u64) {
    use std::io::{Read, Seek};
    let start = end.saturating_sub(SEED_BYTES);
    let from = start.saturating_sub(1);
    let read = || {
        let mut file = std::fs::File::open(journal)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(end - from).read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    };
    let mut facts = Facts::default();
    let Ok(bytes) = read() else {
        return (facts, 0);
    };
    let mut lines = bytes.split(|&byte| byte == b'\n');
    if start > 0 {
        lines.next();
    }
    let seeded = |line: &[u8]| {
        SEEDED
            .iter()
            .any(|kind| line.windows(kind.len()).any(|at| at == *kind))
    };
    for line in lines.filter(|line| seeded(line)) {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if let Some(kind) = record.get("type").and_then(Value::as_str) {
            facts.take(kind, record.get("data").unwrap_or(&Value::Null));
        }
    }
    facts.errors = 0;
    (facts, bytes.len() as u64)
}

/// One session: its registration, bridge link, journal tails and what the bridge last said.
#[derive(Debug)]
struct Live {
    registration: Registration,
    link: Option<Link>,
    tail: Option<Tail>,
    /// Journals it moved on from that may still get records, oldest first.
    previous: Vec<Previous>,
    state: Option<Value>,
    catalog: Option<Value>,
    last_activity: Option<u64>,
    facts: Facts,
    /// Its bridge has sent a `wrote` line: it says when the journal grew, so the timer reads it
    /// only as a safety net ([`NUDGED_EVERY`]).
    nudges: bool,
    /// The journals or the link changed, the link closed, or a read stopped at `READ_CAP`, and
    /// the tails have not been read since: they are read at once.
    due: bool,
    /// A nudge came and the tails have not been read since: they are read once [`NUDGE_GAP`]
    /// has gone by since the last read began.
    nudged: bool,
    /// When the tails were last read.
    read_at: Option<Instant>,
    /// How many times its tails were read, for tests.
    #[cfg(test)]
    reads: u64,
}

impl Live {
    /// Whether its records come by nudge: its bridge sends `wrote`, and it is linked.
    fn nudging(&self) -> bool {
        self.nudges && self.link.is_some()
    }

    /// When a waiting nudge's gap ends: [`NUDGE_GAP`] after the last read began. None when no
    /// nudge waits, or the tails were never read.
    fn gap_end(&self) -> Option<Instant> {
        self.read_at
            .filter(|_| self.nudged)
            .map(|at| at + NUDGE_GAP)
    }

    /// Whether its tails are to be read at `now`: something made it due, or a nudge waits and
    /// its gap has ended.
    fn ready(&self, now: Instant) -> bool {
        self.due || (self.nudged && self.gap_end().is_none_or(|end| end <= now))
    }

    /// The state's phase; none while there is no state.
    fn phase(&self) -> Option<&str> {
        self.state.as_ref()?.get("phase")?.as_str()
    }

    /// The ids of the state's open approvals.
    fn approval_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.state
            .as_ref()
            .and_then(|s| s.get("approvals")?.as_array())
            .into_iter()
            .flatten()
            .filter_map(|approval| approval.get("id")?.as_u64())
    }

    /// Forgets the link and what it said, which is no longer current.
    fn lose_link(&mut self) {
        self.link = None;
        self.state = None;
        self.catalog = None;
    }

    /// The row of the `sessions` frame.
    fn row(&self) -> Value {
        let registration = &self.registration;
        let state = self.state.as_ref();
        let text = |key: &str| state?.get(key)?.as_str();
        let goal = state
            .and_then(|s| s.get("goal")?.get("objective")?.as_str())
            .and_then(|objective| objective.lines().next())
            .filter(|line| !line.is_empty())
            .map(|line| line.chars().take(GOAL_CHARS).collect::<String>());
        let approvals = state
            .and_then(|s| s.get("approvals")?.as_array())
            .map_or(0, Vec::len);
        let front = state
            .and_then(|s| s.get("approvals")?.as_array()?.first())
            .and_then(gist);
        let mut row = json!({
            "id": registration.id,
            "engine": registration.engine,
            "workspace": registration.workspace.to_string_lossy(),
            "mode": text("mode").unwrap_or(&registration.mode),
            "phase": text("phase").unwrap_or("connecting"),
            "approvals": approvals,
            "from_phone": registration.from_phone,
        });
        let optional = [
            (
                "model",
                (!registration.model.is_empty()).then(|| json!(registration.model)),
            ),
            ("last_activity", self.last_activity.map(|t| json!(t))),
            ("goal", goal.map(|g| json!(g))),
            (
                "now",
                text("now").map(|now| json!(now.chars().take(GOAL_CHARS).collect::<String>())),
            ),
            ("tmux", registration.tmux.as_ref().map(|t| json!(t))),
            ("approval", front),
            ("usage", self.facts.usage.as_ref().map(|u| json!(u))),
            ("question", self.facts.question.then_some(json!(true))),
        ];
        for (key, value) in optional {
            if let Some(value) = value {
                row[key] = value;
            }
        }
        row
    }
}

/// Where a session runs and where its turn is, for git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    /// The workspace its registration names.
    pub(crate) workspace: PathBuf,
    /// The phase its bridge last said; none while it has no link, or before it said one.
    pub(crate) phase: Option<String>,
    /// The approvals waiting.
    pub(crate) approvals: usize,
}

/// Every session the hub can reach.
#[derive(Debug)]
pub(crate) struct Sessions {
    run: PathBuf,
    live: Vec<Live>,
    pending: VecDeque<SessionUpdate>,
    updates: mpsc::Receiver<Inbound>,
    sender: mpsc::Sender<Inbound>,
    tick: Option<Interval>,
    /// How often a session whose bridge says when it wrote is read all the same:
    /// [`NUDGED_EVERY`], longer in tests.
    nudged_every: Duration,
    links: u64,
    /// How many seeds run at once, for tests.
    #[cfg(test)]
    seeding: std::sync::Arc<Gauge>,
    /// How many times [`next`](Self::next) woke from its wait, for tests.
    #[cfg(test)]
    wakes: u64,
}

/// How many of something run at once, and the most that ever did.
#[cfg(test)]
#[derive(Debug, Default)]
struct Gauge {
    now: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl Gauge {
    /// One more runs until the guard drops.
    fn hold(self: &std::sync::Arc<Self>) -> impl Drop + use<> {
        use std::sync::atomic::Ordering::SeqCst;
        struct Held(std::sync::Arc<Gauge>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.now.fetch_sub(1, SeqCst);
            }
        }
        let now = self.now.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(now, SeqCst);
        Held(std::sync::Arc::clone(self))
    }
}

impl Sessions {
    /// Sessions found in the run directory `run`; call [`refresh`](Self::refresh) to look.
    pub(crate) fn new(run: PathBuf) -> Self {
        let (sender, updates) = mpsc::channel(INBOUND_QUEUE);
        Self {
            run,
            live: Vec::new(),
            pending: VecDeque::new(),
            updates,
            sender,
            tick: None,
            nudged_every: NUDGED_EVERY,
            links: 0,
            #[cfg(test)]
            seeding: std::sync::Arc::default(),
            #[cfg(test)]
            wakes: 0,
        }
    }

    /// One pass over the run directory. A registration is used only if its file is named for
    /// its pid, its id and socket follow from that pid (the socket is `<pid>.sock` in this
    /// directory and really a socket), and the socket connects. A registration that fails goes
    /// away, with its `.json` (and its socket, when it was the connection that failed). Sessions
    /// whose registration is gone are dropped, linked ones whose link broke are linked again,
    /// and a session that gained a journal moves its tail there. Every journal it lists must be
    /// a regular file (no symlink, FIFO or device) named like a journal, directly in the data
    /// directory (the run directory's parent); a registration with another is refused and its
    /// `.json` removed, and one whose journal does not exist yet waits.
    ///
    /// Not cancel-safe: call it from the server loop that also drives [`next`](Self::next),
    /// never as a branch of a `select!` that can drop it half done.
    pub(crate) async fn refresh(&mut self) {
        let home = tokio::fs::canonicalize(&self.run).await.ok();
        let mut changed = false;
        let mut present = HashSet::new();
        // Where each session the hub had before this pass is; new ones go after them.
        let known: HashMap<String, usize> = self
            .live
            .iter()
            .enumerate()
            .map(|(at, live)| (live.registration.id.clone(), at))
            .collect();
        // New sessions' facts, seeded once the pass has found them all.
        let mut unseeded = Vec::new();
        for (file, registration) in scan(&self.run).await {
            if !vetted(home.as_deref(), &file, &registration).await {
                let _ = tokio::fs::remove_file(&file).await;
                continue;
            }
            match check_journals(
                home.as_deref().and_then(Path::parent),
                &registration.journals,
            )
            .await
            {
                Journals::Fine => {}
                Journals::Refused => {
                    let _ = tokio::fs::remove_file(&file).await;
                    continue;
                }
                Journals::Missing => {
                    // Not trusted yet, but not wrong either: a session already known stays.
                    if known.contains_key(&registration.id) {
                        present.insert(registration.id.clone());
                    }
                    continue;
                }
            }
            let at = known.get(&registration.id).copied();
            let link = if at.is_none_or(|at| self.live[at].link.is_none()) {
                let Some(link) = self.connect(&registration).await else {
                    let _ = tokio::fs::remove_file(&file).await;
                    let _ = tokio::fs::remove_file(&registration.socket).await;
                    continue;
                };
                Some(link)
            } else {
                None
            };
            if !present.insert(registration.id.clone()) {
                // Two registration files naming one session: the first stands.
                continue;
            }
            match at {
                None => {
                    let tail = match registration.journals.last() {
                        Some(newest) => Some(Tail::at_end(newest.clone()).await),
                        None => None,
                    };
                    let last_activity = activity(&registration.journals).await;
                    if let Some(tail) = &tail {
                        unseeded.push((self.live.len(), tail.path().to_owned(), tail.offset()));
                    }
                    self.live.push(Live {
                        registration,
                        link,
                        tail,
                        previous: Vec::new(),
                        state: None,
                        catalog: None,
                        last_activity,
                        facts: Facts::default(),
                        nudges: false,
                        due: false,
                        nudged: false,
                        read_at: None,
                        #[cfg(test)]
                        reads: 0,
                    });
                    changed = true;
                }
                Some(at) => {
                    let live = &mut self.live[at];
                    if link.is_some() {
                        live.link = link;
                        // What it wrote while unlinked had no nudge to bring it.
                        live.due = true;
                    }
                    changed |= shows_differently(&live.registration, &registration);
                    if live.registration.journals != registration.journals {
                        changed |= follow(live, &registration.journals, &mut self.pending).await;
                        // The nudges for its new journal's first records may have come before
                        // this pass knew of it.
                        live.due = true;
                    }
                    live.registration = registration;
                    live.last_activity = activity(&live.registration.journals).await;
                }
            }
        }
        self.seed_all(unseeded).await;
        if self.drop_absent(&present).await || changed {
            self.push_changed();
        }
    }

    /// Drops the sessions `present` does not name, each read once more first, so the records
    /// it wrote as it stopped (no nudge brought them) go out before it does. Whether any went.
    async fn drop_absent(&mut self, present: &HashSet<String>) -> bool {
        let now = Instant::now();
        for live in &mut self.live {
            if !present.contains(&live.registration.id) {
                read_tails(live, &mut self.pending, now).await;
            }
        }
        let before = self.live.len();
        self.live.retain(|l| present.contains(&l.registration.id));
        self.live.len() != before
    }

    /// Seeds the facts of the new sessions `unseeded` names (where each is in `live`, its newest
    /// journal and where its tail starts), [`SEEDS_AT_ONCE`] at a time, off the async threads:
    /// a hub that finds two hundred sessions does not read them one by one.
    async fn seed_all(&mut self, unseeded: Vec<(usize, PathBuf, u64)>) {
        let mut running = tokio::task::JoinSet::new();
        let mut unseeded = unseeded.into_iter();
        loop {
            while running.len() < SEEDS_AT_ONCE
                && let Some((at, journal, end)) = unseeded.next()
            {
                #[cfg(test)]
                let gauge = std::sync::Arc::clone(&self.seeding);
                running.spawn_blocking(move || {
                    #[cfg(test)]
                    let _held = gauge.hold();
                    (at, seed_now(&journal, end).0)
                });
            }
            let Some(seeded) = running.join_next().await else {
                return;
            };
            if let Ok((at, facts)) = seeded
                && let Some(live) = self.live.get_mut(at)
            {
                live.facts = facts;
            }
        }
    }

    /// The rows of the `sessions` frame (see [`frame`](Self::frame)).
    #[cfg(test)]
    pub(crate) fn list(&self) -> Vec<Value> {
        self.bounded().into_iter().map(|(row, _)| row).collect()
    }

    /// The `sessions` frame, as the text that goes to phones: at most [`MAX_SESSION_ROWS`] rows,
    /// oldest session first, the most recently active kept; never over [`MAX_MESSAGE`], however
    /// much the sessions hold, since past it the rows lose their optional fields as [`SHED`]
    /// says, then the least recently active rows go, until it fits. Each row is written once.
    pub(crate) fn frame(&self) -> String {
        let rows: Vec<String> = self.bounded().into_iter().map(|(_, text)| text).collect();
        frame_text(&rows)
    }

    /// [`frame`](Self::frame)'s rows, each with its text.
    fn bounded(&self) -> Vec<(Value, String)> {
        // Least recently active first: the order rows give way in.
        let mut order: Vec<usize> = (0..self.live.len()).collect();
        order.sort_by_key(|&i| (self.live[i].last_activity, i));
        let over = order.len().saturating_sub(MAX_SESSION_ROWS);
        let (gone, order) = order.split_at(over);
        let mut rows: Vec<Option<(Value, String)>> = self
            .live
            .iter()
            .map(|live| {
                let row = live.row();
                let text = row.to_string();
                Some((row, text))
            })
            .collect();
        for &i in gone {
            rows[i] = None;
        }
        let mut size = FrameSize::of(rows.iter().flatten().map(|(_, text)| text.len()));
        for key in SHED {
            for &i in order {
                if size.fits() {
                    break;
                }
                if let Some((row, text)) = rows[i].as_mut()
                    && let Some(fields) = row.as_object_mut()
                    && fields.remove(key).is_some()
                {
                    let shorter = row.to_string();
                    size.replace(text.len(), shorter.len());
                    *text = shorter;
                }
            }
        }
        for &i in order {
            if size.fits() {
                break;
            }
            if let Some((_, text)) = rows[i].take() {
                size.remove(text.len());
            }
        }
        rows.into_iter().flatten().collect()
    }

    /// What each session looks like to the pusher: its journals, phase and open approval ids.
    pub(crate) fn snapshots(&self) -> Vec<Snapshot> {
        self.live
            .iter()
            .map(|live| Snapshot {
                id: live.registration.id.clone(),
                journals: live.registration.journals.clone(),
                phase: live.phase().map(str::to_owned),
                approvals: live.approval_ids().collect(),
                errors: live.facts.errors,
            })
            .collect()
    }

    /// Whether [`snapshots`](Self::snapshots) would give `snapshots` again, found without
    /// making them: a state that changes only what a row shows (its NOW line, say) leaves them
    /// as they were.
    pub(crate) fn same_as(&self, snapshots: &[Snapshot]) -> bool {
        self.live.len() == snapshots.len()
            && self.live.iter().zip(snapshots).all(|(live, snapshot)| {
                live.registration.id == snapshot.id
                    && live.facts.errors == snapshot.errors
                    && live.phase() == snapshot.phase.as_deref()
                    && live.approval_ids().eq(snapshot.approvals.iter().copied())
                    && live.registration.journals == snapshot.journals
            })
    }

    /// How many sessions the hub's `start` launched are registered.
    pub(crate) fn phone_started(&self) -> usize {
        self.live
            .iter()
            .filter(|l| l.registration.from_phone)
            .count()
    }

    /// The journals of session `id`, oldest first.
    pub(crate) fn journals(&self, id: &str) -> Option<Vec<PathBuf>> {
        Some(self.find(id)?.registration.journals.clone())
    }

    /// The last state session `id` sent; none while it has no link.
    pub(crate) fn state(&self, id: &str) -> Option<&Value> {
        self.find(id)?.state.as_ref()
    }

    /// The last catalog session `id` sent; none while it has no link.
    pub(crate) fn catalog(&self, id: &str) -> Option<&Value> {
        self.find(id)?.catalog.as_ref()
    }

    /// Every linked session's last catalog, oldest session first.
    pub(crate) fn catalogs(&self) -> impl Iterator<Item = &Value> {
        self.live.iter().filter_map(|live| live.catalog.as_ref())
    }

    /// Queues `command` for session `id`'s bridge, on behalf of the device `by`. It never
    /// waits for the bridge: one whose queue is full is let go (and linked again by the next
    /// refresh).
    ///
    /// # Errors
    ///
    /// Why the command was not queued, with its code: no such session, no link, or a bridge too
    /// slow.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the hub awaits sends like every session call"
    )]
    pub(crate) async fn send(
        &mut self,
        id: &str,
        req: u64,
        by: &str,
        command: &BridgeCommand,
    ) -> Result<(), (Code, &'static str)> {
        let live = self
            .live
            .iter_mut()
            .find(|l| l.registration.id == id)
            .ok_or((Code::Unavailable, "No such session"))?;
        let link = live
            .link
            .as_ref()
            .ok_or((Code::NotConnected, "The session is not connected"))?;
        let line = format!("{}\n", bridge_command_json(req, by, command));
        let failed = match link.lines.try_send(line) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                (Code::Busy, "The session is not keeping up")
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                (Code::NotConnected, "The session disconnected")
            }
        };
        live.lose_link();
        self.push_changed();
        Err(failed)
    }

    /// Where session `id` runs, from its registration, and where its turn is, from what its
    /// bridge last said; none for a session the hub does not have.
    pub(crate) fn place(&self, id: &str) -> Option<Place> {
        let live = self.find(id)?;
        let state = live.state.as_ref();
        Some(Place {
            workspace: live.registration.workspace.clone(),
            phase: state
                .and_then(|s| s.get("phase")?.as_str())
                .map(str::to_owned),
            approvals: state
                .and_then(|s| s.get("approvals")?.as_array())
                .map_or(0, Vec::len),
        })
    }

    /// Whether session `id` is there and its bridge linked.
    pub(crate) fn linked(&self, id: &str) -> bool {
        self.find(id).is_some_and(|live| live.link.is_some())
    }

    /// The next thing that happened. A session whose bridge nudged is read at once, or, when its
    /// last read began less than [`NUDGE_GAP`] ago, as that gap ends; one that is due otherwise
    /// (its link closed or changed, its journals changed, a read stopped at the cap) is read at
    /// once. The rest are read on a timer: every [`TAIL_EVERY`] while any session's bridge does
    /// not nudge, every [`NUDGED_EVERY`] once all do. Cancel-safe: nothing is lost if the future
    /// is dropped.
    pub(crate) async fn next(&mut self) -> SessionUpdate {
        loop {
            if let Some(update) = self.pending.pop_front() {
                return update;
            }
            let now = Instant::now();
            if let Some(live) = self.live.iter_mut().find(|live| live.ready(now)) {
                read_tails(live, &mut self.pending, now).await;
                continue;
            }
            // When the first waiting nudge may be read; every such time is still ahead, since a
            // session whose gap has ended was read above.
            let gap_end = self.live.iter().filter_map(Live::gap_end).min();
            let every = if self.live.iter().all(Live::nudging) {
                self.nudged_every
            } else {
                TAIL_EVERY
            };
            let fresh = |start: Instant| {
                let mut tick = interval_at(start, every);
                tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
                tick
            };
            if self
                .tick
                .as_ref()
                .is_some_and(|tick| tick.period() != every)
            {
                self.tick = Some(fresh(Instant::now() + every));
            }
            let tick = self.tick.get_or_insert_with(|| fresh(Instant::now()));
            tokio::select! {
                Some(inbound) = self.updates.recv() => self.take(inbound),
                _ = tick.tick() => self.poll_tails(every).await,
                () = sleep_until(gap_end.unwrap_or(now)), if gap_end.is_some() => {}
            }
            #[cfg(test)]
            {
                self.wakes += 1;
            }
        }
    }

    fn find(&self, id: &str) -> Option<&Live> {
        self.live.iter().find(|l| l.registration.id == id)
    }

    fn push_changed(&mut self) {
        push_changed(&mut self.pending);
    }

    /// Applies a frame from a bridge; one from a link that has since been replaced is ignored.
    fn take(&mut self, inbound: Inbound) {
        let Inbound {
            session,
            link,
            frame,
        } = inbound;
        let Some(live) = self.live.iter_mut().find(|l| l.registration.id == session) else {
            return;
        };
        if live.link.as_ref().is_none_or(|l| l.number != link) {
            return;
        }
        let update = match frame {
            Frame::State(state) => {
                live.state = Some(state);
                SessionUpdate::State { id: session }
            }
            Frame::Catalog(catalog) => {
                live.catalog = Some(catalog);
                SessionUpdate::Catalog { id: session }
            }
            Frame::Wrote => {
                live.nudges = true;
                live.nudged = true;
                return;
            }
            Frame::Reply {
                req,
                ok,
                message,
                code,
            } => SessionUpdate::Reply {
                id: session,
                req,
                ok,
                message,
                code,
            },
            Frame::Closed => {
                live.lose_link();
                // What it wrote as it stopped had no nudge: read it now, not on the timer.
                live.due = true;
                SessionUpdate::Changed
            }
        };
        self.pending.push_back(update);
    }

    /// Reads the sessions' journals for records written since the last pass, on a tick of
    /// period `every`. On the [`TAIL_EVERY`] tick that is every session's, but a nudging one's
    /// only once [`NUDGED_EVERY`] (less one tick) has gone by since it was last read; on the
    /// [`NUDGED_EVERY`] tick, when every session nudges, it is every session's, so a record
    /// whose nudge went missing waits one tick at most. See [`read_tails`].
    async fn poll_tails(&mut self, every: Duration) {
        let now = Instant::now();
        let rested = self.nudged_every.saturating_sub(TAIL_EVERY);
        let skip_fresh = every != self.nudged_every;
        for live in &mut self.live {
            let fresh = live
                .read_at
                .is_some_and(|at| now.saturating_duration_since(at) < rested);
            if skip_fresh && live.nudging() && fresh {
                continue;
            }
            read_tails(live, &mut self.pending, now).await;
        }
    }

    /// Connects to `registration`'s bridge and starts the tasks that carry its lines.
    async fn connect(&mut self, registration: &Registration) -> Option<Link> {
        let is_socket = tokio::fs::symlink_metadata(&registration.socket)
            .await
            .is_ok_and(|m| m.file_type().is_socket());
        if !is_socket {
            return None;
        }
        let stream = timeout(CONNECT_WITHIN, UnixStream::connect(&registration.socket))
            .await
            .ok()?
            .ok()?;
        let (read, write) = stream.into_split();
        let (lines, queue) = mpsc::channel(LINK_QUEUE);
        self.links += 1;
        let number = self.links;
        let (id, sender) = (registration.id.clone(), self.sender.clone());
        let reader =
            tokio::spawn(read_frames(read, id.clone(), number, sender.clone())).abort_handle();
        let writer = tokio::spawn(write_lines(write, queue, id, number, sender)).abort_handle();
        Some(Link {
            number,
            lines,
            reader,
            writer,
        })
    }
}

/// The bytes of a `sessions` frame around its rows, and between them.
#[derive(Debug, Clone, Copy)]
struct FrameSize {
    /// The bytes of the frame without rows.
    bare: usize,
    /// The rows' bytes.
    rows: usize,
    /// How many rows there are.
    count: usize,
}

impl FrameSize {
    /// The size of a frame of rows `lengths` bytes long.
    fn of(lengths: impl Iterator<Item = usize>) -> Self {
        let bare = frame_text(&[]).len();
        lengths.fold(
            Self {
                bare,
                rows: 0,
                count: 0,
            },
            |size, len| Self {
                rows: size.rows + len,
                count: size.count + 1,
                ..size
            },
        )
    }

    /// The whole frame's bytes: the frame without rows, the rows and a comma between each two.
    fn bytes(self) -> usize {
        self.bare + self.rows + self.count.saturating_sub(1)
    }

    fn fits(self) -> bool {
        self.bytes() <= MAX_MESSAGE
    }

    /// A row of `old` bytes is now `new` bytes long.
    fn replace(&mut self, old: usize, new: usize) {
        self.rows = self.rows - old + new;
    }

    /// A row of `len` bytes is gone.
    fn remove(&mut self, len: usize) {
        self.rows -= len;
        self.count -= 1;
    }
}

/// The text of the `sessions` frame whose rows' texts are `rows`, as
/// [`sessions_frame`](octet_core::remote::protocol::sessions_frame) writes it.
fn frame_text(rows: &[String]) -> String {
    let empty = sessions_frame(&[]).to_string();
    let (head, tail) = empty.split_once("[]").unwrap_or((&empty, ""));
    let mut text =
        String::with_capacity(empty.len() + rows.iter().map(|r| r.len() + 1).sum::<usize>());
    text.push_str(head);
    text.push('[');
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            text.push(',');
        }
        text.push_str(row);
    }
    text.push(']');
    text.push_str(tail);
    text
}

/// Queues a `Changed`, unless one is already the last thing queued.
fn push_changed(pending: &mut VecDeque<SessionUpdate>) {
    if pending.back() != Some(&SessionUpdate::Changed) {
        pending.push_back(SessionUpdate::Changed);
    }
}

/// Whether two registrations of one session differ in what a `sessions` row shows.
fn shows_differently(old: &Registration, new: &Registration) -> bool {
    (
        &old.engine,
        &old.model,
        &old.workspace,
        &old.mode,
        old.from_phone,
        &old.tmux,
    ) != (
        &new.engine,
        &new.model,
        &new.workspace,
        &new.mode,
        new.from_phone,
        &new.tmux,
    )
}

/// What [`emit`] queued.
#[derive(Debug, Default, Clone, Copy)]
struct Emitted {
    /// Any event.
    any: bool,
    /// A `stopped` record: the journal's session has ended.
    stopped: bool,
    /// A record changed the session's [`Facts`].
    changed: bool,
}

/// How the records a tail reads reach the session's [`Facts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    /// In the session's order: the newest journal, or one drained before the newest starts.
    Whole,
    /// From a journal the session moved on from, read after the newest began: errors only.
    Late,
}

/// Queues an event for each record `records` holds, and keeps `facts` up to date with them as
/// `heard` says.
fn emit(
    pending: &mut VecDeque<SessionUpdate>,
    (facts, heard): (&mut Facts, Heard),
    id: &str,
    journal: &str,
    records: &[Value],
) -> Emitted {
    let mut emitted = Emitted::default();
    for (seq, record) in records.iter().filter_map(event_of) {
        emitted.any = true;
        emitted.stopped |= record["type"] == "stopped";
        if let Some(kind) = record["type"].as_str() {
            emitted.changed |= match heard {
                Heard::Whole => facts.take(kind, &record["data"]),
                Heard::Late => facts.take_late(kind),
            };
        }
        pending.push_back(SessionUpdate::Event {
            id: id.to_owned(),
            journal: journal.to_owned(),
            seq,
            record,
        });
    }
    emitted
}

/// Reads `live`'s journals for records written since it was last read: the journals it moved on
/// from first, each let go once it stops or its time is up, then the newest. A change to its
/// facts is a `Changed` queued right after that journal's events, so a read the hub loop drops
/// halfway loses none, and the session stays due until a read ends.
async fn read_tails(live: &mut Live, pending: &mut VecDeque<SessionUpdate>, now: Instant) {
    let id = &live.registration.id;
    let mut wrote = false;
    live.previous.retain(|previous| previous.until > now);
    let mut index = 0;
    while index < live.previous.len() {
        let tail = &mut live.previous[index].tail;
        let found = match tail.read().await {
            Ok(records) => emit(
                pending,
                (&mut live.facts, Heard::Late),
                id,
                &file_name(tail.path()),
                &records,
            ),
            Err(_) => Emitted::default(),
        };
        wrote |= found.any;
        if found.changed {
            push_changed(pending);
        }
        if found.stopped {
            live.previous.remove(index);
        } else {
            index += 1;
        }
    }
    if let Some(tail) = live.tail.as_mut()
        && let Ok(records) = tail.read().await
    {
        let found = emit(
            pending,
            (&mut live.facts, Heard::Whole),
            id,
            &file_name(tail.path()),
            &records,
        );
        wrote |= found.any;
        if found.changed {
            push_changed(pending);
        }
    }
    if wrote {
        live.last_activity = activity(&live.registration.journals).await;
    }
    // A read stops at `READ_CAP`: what is left is read next, without waiting for a nudge.
    live.due = live.tail.as_ref().is_some_and(Tail::behind)
        || live.previous.iter().any(|previous| previous.tail.behind());
    live.nudged = false;
    live.read_at = Some(now);
    #[cfg(test)]
    {
        live.reads += 1;
    }
}

/// Moves `live`'s tail to the newest of `journals`. What the old journal has left is emitted
/// first, then every journal between whole (every earlier one when it had no tail or its journal
/// left the list), and the tail starts the newest from its first byte. Each journal it moves on
/// from without a `stopped` record is kept in `previous`, to be read for a while longer. Once they
/// are drained the question and the reply so far are dropped: a fresh journal (`/new`, or a
/// `/reconnect`) has asked nothing yet. Whether the session's facts changed.
async fn follow(
    live: &mut Live,
    journals: &[PathBuf],
    pending: &mut VecDeque<SessionUpdate>,
) -> bool {
    let Some(newest) = journals.last() else {
        return false;
    };
    let current = live.tail.as_ref().map(|t| t.path().to_owned());
    if current.as_ref() == Some(newest) {
        return false;
    }
    let id = live.registration.id.clone();
    let until = Instant::now() + FOLLOW_PREVIOUS;
    let mut passed: Vec<Tail> = live.tail.take().into_iter().collect();
    // Journals before the newest that this tail has not passed come whole: all of the new
    // ones when it had none or its journal left the list, those after its journal otherwise.
    let start = current
        .and_then(|c| journals.iter().position(|j| *j == c))
        .map_or(0, |at| at + 1);
    let between = journals.get(start..journals.len() - 1).unwrap_or_default();
    passed.extend(between.iter().map(|path| Tail::new(path.clone())));
    let mut changed = false;
    for mut tail in passed {
        // What these journals have left comes before the newest's first record, in the
        // session's own order, so it is the session's history and keeps every fact. Only what
        // they get later, read beside the newest (`previous`), is late and counts errors alone.
        let drained = drain(&mut tail, &mut live.facts, &id, pending).await;
        changed |= drained.changed;
        if !drained.stopped {
            live.previous.push(Previous { tail, until });
        }
    }
    live.facts.reply.clear();
    changed |= std::mem::replace(&mut live.facts.question, false);
    live.tail = Some(Tail::new(newest.clone()));
    changed
}

/// Queues the events of everything `tail` has left to read, keeping `facts` up to date; whether
/// one was a `stopped` record, and whether the facts changed.
async fn drain(
    tail: &mut Tail,
    facts: &mut Facts,
    id: &str,
    pending: &mut VecDeque<SessionUpdate>,
) -> Emitted {
    let journal = file_name(tail.path());
    let mut drained = Emitted::default();
    loop {
        let before = tail.offset();
        let Ok(records) = tail.read().await else {
            return drained;
        };
        let found = emit(pending, (facts, Heard::Whole), id, &journal, &records);
        drained.any |= found.any;
        drained.stopped |= found.stopped;
        drained.changed |= found.changed;
        if tail.offset() <= before {
            return drained;
        }
    }
}

/// Seconds since the Unix epoch at which the newest of `journals` last changed.
async fn activity(journals: &[PathBuf]) -> Option<u64> {
    let modified = tokio::fs::metadata(journals.last()?)
        .await
        .ok()?
        .modified()
        .ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// Every registration file in `run`, with its path; the run directory is not trusted, so a
/// file over a megabyte or one that does not parse is passed over.
async fn scan(run: &Path) -> Vec<(PathBuf, Registration)> {
    let Ok(mut entries) = tokio::fs::read_dir(run).await else {
        return Vec::new();
    };
    let mut found = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // A symlink, FIFO or directory named like a registration is not one.
        if !entry.file_type().await.is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(file) = tokio::fs::File::open(&path).await else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(REGISTRATION_LIMIT)
            .read_to_end(&mut bytes)
            .await
            .is_err()
        {
            continue;
        }
        let parsed = serde_json::from_slice::<Value>(&bytes).ok();
        if let Some(registration) = parsed.as_ref().and_then(Registration::from_json) {
            found.push((path, registration));
        }
    }
    found.sort_by_key(|(_, r)| (r.started, r.pid));
    found
}

/// Whether `registration`, read from `file`, is what the run directory `home` (canonical, if
/// it could be) should hold: named for its pid, with the id and socket that pid implies.
async fn vetted(home: Option<&Path>, file: &Path, registration: &Registration) -> bool {
    let pid = registration.pid;
    let socket = &registration.socket;
    let in_home = match (home, socket.parent()) {
        (Some(home), Some(parent)) => tokio::fs::canonicalize(parent)
            .await
            .is_ok_and(|p| p == home),
        _ => false,
    };
    file.file_name().and_then(|n| n.to_str()) == Some(&format!("{pid}.json"))
        && registration.id == format!("{pid}-{}", registration.started)
        && socket.file_name().and_then(|n| n.to_str()) == Some(&format!("{pid}.sock"))
        && in_home
}

/// What the journals a registration lists amount to.
#[derive(Debug, PartialEq, Eq)]
enum Journals {
    /// Every one is a regular file the hub may read.
    Fine,
    /// One is not a journal of this data directory, or not a regular file.
    Refused,
    /// One does not exist (yet).
    Missing,
}

/// Whether `journals` are all regular files (not symlinks) named like journals, directly in
/// `data`, the canonical data directory: the hub reads nothing else, and opens nothing that
/// could block, such as a FIFO.
async fn check_journals(data: Option<&Path>, journals: &[PathBuf]) -> Journals {
    let Some(data) = data else {
        return Journals::Refused;
    };
    let mut verified: Option<&Path> = None;
    let mut missing = false;
    for journal in journals {
        let Some(parent) = journal.parent() else {
            return Journals::Refused;
        };
        if octet_store::journal_stamp(journal).is_none() {
            return Journals::Refused;
        }
        if verified != Some(parent) {
            match tokio::fs::canonicalize(parent).await {
                Ok(canonical) if canonical == data => verified = Some(parent),
                _ => return Journals::Refused,
            }
        }
        match tokio::fs::symlink_metadata(journal).await {
            Ok(meta) if meta.file_type().is_file() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing = true,
            _ => return Journals::Refused,
        }
    }
    if missing {
        Journals::Missing
    } else {
        Journals::Fine
    }
}

/// Reads the bridge's lines and forwards its frames, until the link ends.
async fn read_frames(
    read: OwnedReadHalf,
    session: String,
    link: u64,
    sender: mpsc::Sender<Inbound>,
) {
    let mut reader = BufReader::new(read);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut reader)
            .take(LINE_LIMIT)
            .read_until(b'\n', &mut line)
            .await;
        // No newline means the bridge went away, or the line is over the limit.
        if !read.is_ok_and(|n| n > 0) || line.last() != Some(&b'\n') {
            break;
        }
        match parse_frame(&line) {
            Err(()) => break,
            Ok(None) => {}
            Ok(Some(frame)) => {
                let inbound = Inbound {
                    session: session.clone(),
                    link,
                    frame,
                };
                if sender.send(inbound).await.is_err() {
                    return;
                }
            }
        }
    }
    let _ = sender
        .send(Inbound {
            session,
            link,
            frame: Frame::Closed,
        })
        .await;
}

/// Writes the queued lines to the bridge, until the link ends.
async fn write_lines(
    mut write: OwnedWriteHalf,
    mut queue: mpsc::Receiver<String>,
    session: String,
    link: u64,
    sender: mpsc::Sender<Inbound>,
) {
    while let Some(line) = queue.recv().await {
        let sent = timeout(WRITE_STALL, write.write_all(line.as_bytes())).await;
        if !sent.is_ok_and(|result| result.is_ok()) {
            break;
        }
    }
    let _ = sender
        .send(Inbound {
            session,
            link,
            frame: Frame::Closed,
        })
        .await;
}

/// The frame a bridge line holds: `Err` for a line that is not a JSON object (the link goes),
/// `None` for one the hub has no use for.
fn parse_frame(line: &[u8]) -> Result<Option<Frame>, ()> {
    let Ok(Value::Object(message)) = serde_json::from_slice::<Value>(line) else {
        return Err(());
    };
    if message.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return Ok(None);
    }
    let object = |key: &str| message.get(key).filter(|v| v.is_object()).cloned();
    let text = |key: &str| message.get(key).and_then(Value::as_str).map(str::to_owned);
    let req = message.get("req").and_then(Value::as_u64);
    Ok(match message.get("type").and_then(Value::as_str) {
        Some("state") => object("state").map(Frame::State),
        Some("catalog") => object("catalog").map(Frame::Catalog),
        Some("wrote") => Some(Frame::Wrote),
        Some("ack") => req.map(|req| Frame::Reply {
            req,
            ok: true,
            message: text("message").unwrap_or_default(),
            code: None,
        }),
        Some("refused") => req.map(|req| Frame::Reply {
            req,
            ok: false,
            message: text("reason").unwrap_or_default(),
            code: text("code").as_deref().and_then(Code::parse),
        }),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use octet_core::remote::{
        protocol::{
            ack, bridge_catalog_frame, bridge_state_frame, bridge_wrote_frame,
            parse_bridge_command, refused,
        },
        run::Registration,
    };
    use serde_json::json;
    use std::{
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
        time::timeout,
    };

    /// Whether `shown` (a clip's text before its "…") holds only whole units: each `\u{` opens a
    /// whole token (hex digits, then `}`), and each `[` is closed (the texts here have brackets
    /// only for counts).
    fn whole_units(shown: &str) -> bool {
        let tokens = shown.match_indices("\\u{").all(|(at, _)| {
            let rest = &shown[at + 3..];
            let hex = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
            hex > 0 && rest[hex..].starts_with('}')
        });
        let counts = shown.rfind('[').is_none_or(|at| shown[at..].contains(']'));
        tokens && counts
    }

    /// Approval text with tokens and counts in it, as the terminal interface and its desk write
    /// them.
    const TOKENED: &str = "rm \u{5c}u{202e}fdp\u{5c}u{200b} [␠×9] x [␠×100 \u{5c}u{a0}×100] \
                           y\u{5c}u{1f}[\u{5c}u{3164} ␠ \u{5c}u{3164}]z \u{5c}u{10ffff}";

    /// A gist's clip, wherever its 200 characters end, ends in "…" and never cuts a token or a
    /// count: the cut moves to before it, and what is kept is the text's start.
    #[test]
    fn a_gist_clip_never_cuts_inside_a_token_or_a_count() {
        assert!(TOKENED.contains("\\u{202e}") && TOKENED.contains("[␠×100 \\u{a0}×100]"));
        // Leads that put the 200th character at every place of the tokened text.
        let first = (GIST_CHARS + 1).saturating_sub(TOKENED.chars().count());
        for lead in first..=GIST_CHARS {
            let text = format!("{}{TOKENED}", "x".repeat(lead));
            let clipped = clip(&text);
            let shown = clipped.strip_suffix('…').expect("ends in …");
            assert!(shown.chars().count() <= GIST_CHARS, "{lead}: {clipped}");
            assert!(text.starts_with(shown), "{lead}: {clipped}");
            assert!(whole_units(shown), "{lead}: {clipped}");
        }
        assert_eq!(clip(TOKENED), TOKENED);
    }

    /// A short run directory under `/tmp` (socket paths are limited to about 104 bytes).
    struct Env {
        root: PathBuf,
        run: PathBuf,
    }

    impl Env {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = PathBuf::from(format!("/tmp/oh{}-{n}", std::process::id()));
            let run = root.join("run");
            std::fs::create_dir_all(&run).unwrap();
            Self { root, run }
        }

        fn registration(&self, pid: u32, journals: &[&str]) -> Registration {
            Registration {
                id: format!("{pid}-1790000000"),
                pid,
                started: 1_790_000_000,
                socket: self.run.join(format!("{pid}.sock")),
                engine: "claude".into(),
                workspace: "/work".into(),
                model: "opus".into(),
                mode: "ask".into(),
                vendor_session: String::new(),
                journals: journals.iter().map(|j| self.root.join(j)).collect(),
                from_phone: false,
                tmux: None,
            }
        }

        fn listen(registration: &Registration) -> UnixListener {
            UnixListener::bind(&registration.socket).unwrap()
        }

        /// Waits until nothing listens on `registration`'s socket any more. On macOS a socket
        /// is made close-on-exec only after it is made, so a child another test spawns in that
        /// moment (a `sleep 5`, say) keeps a dropped listener open until it exits.
        async fn refused(registration: &Registration) {
            timeout(Duration::from_secs(10), async {
                while std::os::unix::net::UnixStream::connect(&registration.socket).is_ok() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("the dropped listener's socket refuses");
        }

        fn journal(&self, name: &str, seqs: std::ops::Range<u64>) {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.root.join(name))
                .unwrap();
            for seq in seqs {
                let line =
                    json!({"format": "octet-preview-1", "seq": seq, "type": "t", "data": name});
                writeln!(file, "{line}").unwrap();
            }
        }

        /// Appends one record of `kind` with `data` to the journal `name`, making it if need be.
        fn write(&self, name: &str, seq: u64, kind: &str, data: &Value) {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.root.join(name))
                .unwrap();
            let line = json!({"format": "octet-preview-1", "seq": seq, "type": kind, "data": data});
            writeln!(file, "{line}").unwrap();
        }

        /// Appends one record of `kind` to the journal `name`.
        fn record(&self, name: &str, seq: u64, kind: &str) {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(self.root.join(name))
                .unwrap();
            let line = json!({"format": "octet-preview-1", "seq": seq, "type": kind, "data": null});
            writeln!(file, "{line}").unwrap();
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    async fn next(sessions: &mut Sessions) -> SessionUpdate {
        timeout(Duration::from_secs(5), sessions.next())
            .await
            .expect("an update arrives")
    }

    fn event(update: &SessionUpdate) -> (&str, u64) {
        match update {
            SessionUpdate::Event { journal, seq, .. } => (journal, *seq),
            other => panic!("expected an event, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_reconnect_continues_into_the_next_journal() {
        let env = Env::new();
        env.journal("session-1-1.jsonl", 0..2);
        let one = env.registration(4001, &["session-1-1.jsonl"]);
        let _bridge = Env::listen(&one);
        one.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(sessions.list().len(), 1);
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        // History before the hub looked is for replay, not for the live tail.
        env.journal("session-1-1.jsonl", 2..4);
        assert_eq!(event(&next(&mut sessions).await), ("session-1-1.jsonl", 2));
        assert_eq!(event(&next(&mut sessions).await), ("session-1-1.jsonl", 3));
        // The terminal UI reconnects: a record lands in `a` just before, then `b` begins.
        env.journal("session-1-1.jsonl", 4..5);
        env.journal("session-2-1.jsonl", 0..2);
        let two = env.registration(4001, &["session-1-1.jsonl", "session-2-1.jsonl"]);
        two.write(&env.run).await.unwrap();
        sessions.refresh().await;
        let got = [
            next(&mut sessions).await,
            next(&mut sessions).await,
            next(&mut sessions).await,
        ];
        assert_eq!(event(&got[0]), ("session-1-1.jsonl", 4));
        assert_eq!(event(&got[1]), ("session-2-1.jsonl", 0));
        assert_eq!(event(&got[2]), ("session-2-1.jsonl", 1));
        env.journal("session-2-1.jsonl", 2..3);
        assert_eq!(event(&next(&mut sessions).await), ("session-2-1.jsonl", 2));
    }

    #[tokio::test]
    async fn the_previous_journal_is_followed_until_it_stops() {
        let (old, new) = ("session-1-1.jsonl", "session-2-1.jsonl");
        let env = Env::new();
        env.journal(old, 0..2);
        let one = env.registration(4080, &[old]);
        let _bridge = Env::listen(&one);
        one.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        env.journal(new, 0..1);
        env.registration(4080, &[old, new])
            .write(&env.run)
            .await
            .unwrap();
        sessions.refresh().await;
        assert_eq!(event(&next(&mut sessions).await), (new, 0));
        // The old session's last words land after the switch: they still arrive, once.
        env.record(old, 2, "usage");
        assert_eq!(event(&next(&mut sessions).await), (old, 2));
        env.record(old, 3, "stopped");
        assert_eq!(event(&next(&mut sessions).await), (old, 3));
        // After its stop record the old journal is let go.
        env.record(old, 4, "error");
        env.journal(new, 1..2);
        assert_eq!(event(&next(&mut sessions).await), (new, 1));
        let quiet = timeout(Duration::from_millis(400), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
    }

    #[tokio::test]
    async fn the_previous_journal_is_let_go_after_ten_seconds() {
        let (old, new) = ("session-1-1.jsonl", "session-2-1.jsonl");
        let env = Env::new();
        env.journal(old, 0..1);
        let one = env.registration(4081, &[old]);
        let _bridge = Env::listen(&one);
        one.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        env.journal(new, 0..1);
        env.registration(4081, &[old, new])
            .write(&env.run)
            .await
            .unwrap();
        sessions.refresh().await;
        assert_eq!(event(&next(&mut sessions).await), (new, 0));
        assert_eq!(sessions.live[0].previous.len(), 1);
        // Its ten seconds are up: a record written after is not read.
        sessions.live[0].previous[0].until = Instant::now();
        env.record(old, 1, "usage");
        let quiet = timeout(Duration::from_millis(400), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        assert!(sessions.live[0].previous.is_empty());
    }

    #[tokio::test]
    async fn journals_that_appear_later_are_read_whole_and_in_order() {
        let env = Env::new();
        let none = env.registration(4050, &[]);
        let _bridge = Env::listen(&none);
        none.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        // The first journal appears after the hub looked: all of it is new.
        env.journal("session-1-1.jsonl", 0..2);
        env.registration(4050, &["session-1-1.jsonl"])
            .write(&env.run)
            .await
            .unwrap();
        sessions.refresh().await;
        assert_eq!(event(&next(&mut sessions).await), ("session-1-1.jsonl", 0));
        assert_eq!(event(&next(&mut sessions).await), ("session-1-1.jsonl", 1));
        // Two reconnects between passes: `a`'s rest, all of `b`, then `c` as it is written.
        env.journal("session-1-1.jsonl", 2..3);
        env.journal("session-2-1.jsonl", 0..2);
        env.journal("session-3-1.jsonl", 0..1);
        let three = env.registration(
            4050,
            &[
                "session-1-1.jsonl",
                "session-2-1.jsonl",
                "session-3-1.jsonl",
            ],
        );
        three.write(&env.run).await.unwrap();
        sessions.refresh().await;
        let mut got = Vec::new();
        for _ in 0..4 {
            let update = next(&mut sessions).await;
            got.push((event(&update).0.to_owned(), event(&update).1));
        }
        let expected = [
            ("session-1-1.jsonl", 2),
            ("session-2-1.jsonl", 0),
            ("session-2-1.jsonl", 1),
            ("session-3-1.jsonl", 0),
        ];
        assert_eq!(got, expected.map(|(j, s)| (j.to_owned(), s)));
    }

    #[tokio::test]
    async fn journals_that_are_not_the_hubs_to_read_are_refused() {
        let env = Env::new();
        let outside = Env::new();
        let fifo = env.root.join("session-9-1.jsonl");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !made.is_ok_and(|status| status.success()) {
            return;
        }
        env.journal("notes.jsonl", 0..1);
        env.journal("real-session-1-1.jsonl", 0..1);
        outside.journal("session-8-1.jsonl", 0..1);
        env.journal("session-7-1.jsonl", 0..1);
        std::os::unix::fs::symlink(
            env.root.join("session-7-1.jsonl"),
            env.root.join("session-6-1.jsonl"),
        )
        .unwrap();
        let cases = [
            (4060, vec![fifo]),
            (4061, vec![outside.root.join("session-8-1.jsonl")]),
            (4062, vec![env.root.join("notes.jsonl")]),
            (4063, vec![env.root.join("session-6-1.jsonl")]),
            (
                4064,
                vec![
                    env.root.join("session-7-1.jsonl"),
                    env.root.join("session-5-1.jsonl"),
                ],
            ),
            (4065, vec![env.root.join("sub/../session-7-1.jsonl")]),
        ];
        let mut keep = Vec::new();
        for (pid, journals) in cases {
            let mut registration = env.registration(pid, &[]);
            registration.journals = journals;
            keep.push(Env::listen(&registration));
            registration.write(&env.run).await.unwrap();
        }
        // The good one, beside them.
        env.journal("session-4-1.jsonl", 0..1);
        let good = env.registration(4066, &["session-4-1.jsonl"]);
        keep.push(Env::listen(&good));
        good.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        timeout(Duration::from_secs(5), sessions.refresh())
            .await
            .expect("a journal that is not a file does not wedge the hub");
        let ids: Vec<_> = sessions
            .list()
            .iter()
            .map(|row| row["id"].clone())
            .collect();
        assert_eq!(ids, [json!("4066-1790000000")]);
        for pid in [4060, 4061, 4062, 4063, 4065] {
            assert!(!env.run.join(format!("{pid}.json")).exists(), "{pid} stays");
        }
        // A journal that does not exist yet is not wrong: the registration waits for it.
        assert!(env.run.join("4064.json").exists());
    }

    #[tokio::test]
    async fn a_session_that_gains_journals_loses_none_of_their_records() {
        let env = Env::new();
        let none = env.registration(4070, &[]);
        let _bridge = Env::listen(&none);
        none.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        env.journal("session-1-1.jsonl", 0..2);
        env.journal("session-2-1.jsonl", 0..1);
        let two = env.registration(4070, &["session-1-1.jsonl", "session-2-1.jsonl"]);
        two.write(&env.run).await.unwrap();
        sessions.refresh().await;
        for want in [
            ("session-1-1.jsonl", 0),
            ("session-1-1.jsonl", 1),
            ("session-2-1.jsonl", 0),
        ] {
            assert_eq!(event(&next(&mut sessions).await), want);
        }
        assert_eq!(
            sessions.journals("4070-1790000000"),
            Some(two.journals.clone())
        );
        // The journal it followed leaves the list: the earlier ones in the new list come whole.
        env.journal("session-3-1.jsonl", 0..2);
        env.journal("session-4-1.jsonl", 0..1);
        let moved = env.registration(4070, &["session-3-1.jsonl", "session-4-1.jsonl"]);
        moved.write(&env.run).await.unwrap();
        sessions.refresh().await;
        for want in [
            ("session-3-1.jsonl", 0),
            ("session-3-1.jsonl", 1),
            ("session-4-1.jsonl", 0),
        ] {
            assert_eq!(event(&next(&mut sessions).await), want);
        }
        assert_eq!(sessions.journals("nobody"), None);
    }

    #[tokio::test]
    async fn a_registration_whose_socket_refuses_is_dropped_and_removed() {
        let env = Env::new();
        let dead = env.registration(4002, &[]);
        dead.write(&env.run).await.unwrap();
        // A stale socket file nobody listens on.
        drop(Env::listen(&dead));
        assert!(dead.socket.exists());
        Env::refused(&dead).await;
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert!(sessions.list().is_empty());
        assert!(!env.run.join("4002.json").exists());
        assert!(!dead.socket.exists());
        // A registration with no socket at all goes the same way.
        let missing = env.registration(4003, &[]);
        missing.write(&env.run).await.unwrap();
        sessions.refresh().await;
        assert!(sessions.list().is_empty());
        assert!(!env.run.join("4003.json").exists());
    }

    #[tokio::test]
    async fn a_registration_that_lies_is_not_trusted() {
        let env = Env::new();
        // Its socket is outside the run directory: not connected to, not removed.
        let outside = env.root.join("outside.sock");
        let _outside = UnixListener::bind(&outside).unwrap();
        let mut stray = env.registration(4004, &[]);
        stray.socket = outside.clone();
        stray.write(&env.run).await.unwrap();
        // Its file name says another pid.
        let honest = env.registration(4005, &[]);
        let _bridge = Env::listen(&honest);
        std::fs::write(env.run.join("9999.json"), honest.to_json().to_string()).unwrap();
        // Its id does not follow from its pid and start time.
        let mut renamed = env.registration(4006, &[]);
        renamed.id = "someone-else".into();
        let _renamed = Env::listen(&renamed);
        renamed.write(&env.run).await.unwrap();
        // Its socket is a symlink to a live one.
        let mut link = env.registration(4007, &[]);
        std::os::unix::fs::symlink(&outside, &link.socket).unwrap();
        link.id = "4007-1790000000".into();
        link.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert!(sessions.list().is_empty());
        assert!(outside.exists());
        for name in ["4004.json", "9999.json", "4006.json", "4007.json"] {
            assert!(!env.run.join(name).exists(), "{name} stays");
        }
    }

    #[tokio::test]
    async fn a_state_that_changes_only_its_row_leaves_the_snapshots_as_they_were() {
        // Pushes and the Live Activity look only at the snapshots: a storm of NOW lines must
        // not cost each session's snapshot on every frame.
        /// Sends `frame` as the bridge's state, and takes its update.
        async fn send(write: &mut OwnedWriteHalf, sessions: &mut Sessions, frame: Value) {
            write
                .write_all(format!("{}\n", bridge_state_frame(&frame)).as_bytes())
                .await
                .unwrap();
            assert!(matches!(next(sessions).await, SessionUpdate::State { .. }));
        }
        let env = Env::new();
        env.journal("session-1-1.jsonl", 0..1);
        let registration = env.registration(4011, &["session-1-1.jsonl"]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        let state = |now: &str, approvals: Value| {
            json!({"phase": "running", "queue": [], "queued": 0, "mode": "ask", "now": now,
                "approvals": approvals})
        };
        send(&mut write, &mut sessions, state("Step 1", json!([]))).await;
        let seen = sessions.snapshots();
        assert!(sessions.same_as(&seen));
        send(&mut write, &mut sessions, state("Step 2", json!([]))).await;
        assert!(sessions.same_as(&seen), "a NOW line changed the snapshots");
        send(
            &mut write,
            &mut sessions,
            state("Step 3", json!([{"id": 1, "summary": {"action": "Edit"}}])),
        )
        .await;
        assert!(
            !sessions.same_as(&seen),
            "an approval left the snapshots as they were"
        );
        let seen = sessions.snapshots();
        let mut idle = state("Step 3", json!([{"id": 1, "summary": {"action": "Edit"}}]));
        idle["phase"] = json!("idle");
        send(&mut write, &mut sessions, idle).await;
        assert!(
            !sessions.same_as(&seen),
            "a phase left the snapshots as they were"
        );
        assert!(!sessions.same_as(&[]), "no snapshots is the same as one");
    }

    #[tokio::test]
    async fn bridge_frames_and_replies_reach_the_hub() {
        let env = Env::new();
        env.journal("session-1-1.jsonl", 0..1);
        let registration = env.registration(4010, &["session-1-1.jsonl"]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let state = json!({"phase": "running", "queue": [], "queued": 0, "mode": "ask",
            "goal": {"objective": "ship it\nplease", "status": "active", "turns": 1, "max": 9},
            "approvals": [{"id": 1, "summary": {"action": "Run Bash", "command": "ls",
                "files": [], "scope": "this call"}}, {"id": 2, "summary": {"action": "Edit"}}]});
        let lines = [
            bridge_state_frame(&state),
            bridge_catalog_frame(&json!({"modes": ["ask"]})),
            ack(7, "queued"),
            refused(8, Code::Busy, "busy"),
        ];
        for line in lines {
            write
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        let id = "4010-1790000000".to_owned();
        assert_eq!(
            next(&mut sessions).await,
            SessionUpdate::State { id: id.clone() }
        );
        assert_eq!(
            next(&mut sessions).await,
            SessionUpdate::Catalog { id: id.clone() }
        );
        let reply = |req, ok: bool, message: &str, code| SessionUpdate::Reply {
            id: id.clone(),
            req,
            ok,
            message: message.into(),
            code,
        };
        assert_eq!(next(&mut sessions).await, reply(7, true, "queued", None));
        assert_eq!(
            next(&mut sessions).await,
            reply(8, false, "busy", Some(Code::Busy))
        );
        assert_eq!(sessions.state(&id), Some(&state));
        assert_eq!(sessions.catalog(&id), Some(&json!({"modes": ["ask"]})));
        let rows = sessions.list();
        assert_eq!(rows.len(), 1);
        let mtime = std::fs::metadata(env.root.join("session-1-1.jsonl"))
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            rows[0],
            json!({"id": id, "engine": "claude", "model": "opus", "workspace": "/work",
                "mode": "ask", "phase": "running", "approvals": 2, "last_activity": mtime,
                "goal": "ship it", "from_phone": false,
                "approval": {"id": 1, "summary": {"action": "Run Bash", "command": "ls",
                    "files": [], "scope": "this call"}}})
        );
        // The hub's commands reach the bridge as parsable lines.
        let command = BridgeCommand::Prompt {
            text: "hello".into(),
        };
        sessions.send(&id, 11, "phone", &command).await.unwrap();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        assert_eq!(
            parse_bridge_command(&line),
            Ok((11, "phone".into(), command.clone()))
        );
        assert!(sessions.send("nobody", 1, "phone", &command).await.is_err());
    }

    #[tokio::test]
    async fn a_row_carries_the_now_line_and_the_tmux_session() {
        let env = Env::new();
        let mut registration = env.registration(4011, &[]);
        registration.from_phone = true;
        registration.tmux = Some("octet-abc123".into());
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        let row = &sessions.list()[0];
        assert_eq!(row["tmux"], "octet-abc123");
        assert!(row.get("now").is_none(), "{row}");
        let state = json!({"phase": "running", "queue": [], "queued": 0, "mode": "ask",
            "now": "Running Bash cargo test", "approvals": []});
        write
            .write_all(format!("{}\n", bridge_state_frame(&state)).as_bytes())
            .await
            .unwrap();
        let id = "4011-1790000000".to_owned();
        assert_eq!(next(&mut sessions).await, SessionUpdate::State { id });
        assert_eq!(sessions.list()[0]["now"], "Running Bash cargo test");
    }

    /// The worst summary the bridge's clip lets through: a 4 KiB command, 20 files of 512 bytes,
    /// and long action, scope and cwd.
    fn worst_summary() -> Value {
        json!({"action": "A".repeat(2000), "command": "é".repeat(4096), "scope": "S".repeat(2000),
            "cwd": "/w".repeat(1000),
            "files": (0..20).map(|i| format!("{i}{}", "f".repeat(511))).collect::<Vec<_>>()})
    }

    fn live_with(env: &Env, pid: u32, state: Value) -> Live {
        Live {
            registration: env.registration(pid, &[]),
            link: None,
            tail: None,
            previous: Vec::new(),
            state: Some(state),
            catalog: None,
            last_activity: None,
            facts: Facts::default(),
            nudges: false,
            due: false,
            nudged: false,
            read_at: None,
            reads: 0,
        }
    }

    /// The updates up to and including the next `Changed`.
    async fn until_changed(sessions: &mut Sessions) -> Vec<SessionUpdate> {
        let mut got = Vec::new();
        loop {
            let update = next(sessions).await;
            let changed = update == SessionUpdate::Changed;
            got.push(update);
            if changed {
                return got;
            }
        }
    }

    #[test]
    fn question_tail_is_bounded() {
        let mut facts = Facts::default();
        facts.take("user", &json!("go on"));
        // A reply of 10,000 chunks of 2 KiB: the tail never holds more than 256 characters, and
        // each chunk costs the same however long the reply has grown.
        let chunk = json!(format!("{} ", "é".repeat(1023)));
        let started = std::time::Instant::now();
        for _ in 0..10_000 {
            facts.take("text", &chunk);
            assert!(facts.reply.chars().count() <= REPLY_CHARS);
            assert!(facts.reply.len() <= REPLY_CHARS * 4);
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // One huge chunk is read from its end only.
        facts.take(
            "text",
            &json!(format!("{} Shall I go on?\n", "é".repeat(1_000_000))),
        );
        assert!(facts.reply.chars().count() <= REPLY_CHARS);
        assert!(facts.reply.ends_with("Shall I go on?\n"), "{}", facts.reply);
        facts.take("finished", &json!("completed"));
        assert!(facts.question);
    }

    #[test]
    fn a_reply_ending_in_a_question_asks_until_the_next_user_record() {
        let env = Env::new();
        let mut live = live_with(&env, 4091, json!({"phase": "idle", "approvals": []}));
        assert!(!live.facts.take("user", &json!("Fix the build")));
        live.facts.take("text", &json!("Fixed it. Shall I"));
        live.facts.take("text", &json!(" push too?  \n\n"));
        // Not before the turn is over.
        assert!(live.row().get("question").is_none());
        assert!(live.facts.take("finished", &json!("completed")));
        assert_eq!(live.row()["question"], true);
        // The answer clears it.
        assert!(live.facts.take("user", &json!("yes")));
        assert!(live.row().get("question").is_none());
        // A question mark that is not the reply's last word is no question.
        live.facts
            .take("text", &json!("Why? Because it was stale."));
        assert!(!live.facts.take("finished", &json!("completed")));
        assert!(live.row().get("question").is_none());
        // Nor is a reply from before the last user record.
        live.facts.take("text", &json!("Want more?"));
        live.facts.take("user", &json!("next"));
        live.facts.take("text", &json!("Done."));
        live.facts.take("finished", &json!("completed"));
        assert!(!live.facts.question);
    }

    #[test]
    fn a_turn_that_did_not_complete_asks_nothing() {
        let mut facts = Facts::default();
        for outcome in ["interrupted", "failed", "something new"] {
            facts.take("user", &json!("go"));
            facts.take("text", &json!("Shall I go on?"));
            assert!(!facts.take("finished", &json!(outcome)), "{outcome}");
            assert!(!facts.question, "{outcome}");
        }
        assert!(!facts.take("finished", &Value::Null));
        assert!(facts.take("finished", &json!("completed")));
        assert!(facts.question);
        // A turn that ends otherwise after one that asked: the question is no longer open.
        facts.take("text", &json!(" Or not?"));
        assert!(facts.take("finished", &json!("interrupted")));
        assert!(!facts.question);
    }

    #[test]
    fn usage_is_latest_wins_and_clipped() {
        let env = Env::new();
        let mut live = live_with(&env, 4092, json!({"phase": "idle", "approvals": []}));
        assert!(live.row().get("usage").is_none());
        assert!(live.facts.take("usage", &json!("5h 10% · week 2%")));
        assert_eq!(live.row()["usage"], "5h 10% · week 2%");
        assert!(!live.facts.take("usage", &json!("5h 10% · week 2%")));
        assert!(live.facts.take("usage", &json!("é".repeat(500))));
        assert_eq!(live.row()["usage"], "é".repeat(200));
        // A record that is not text changes nothing.
        assert!(!live.facts.take("usage", &json!(7)));
        assert_eq!(live.row()["usage"], "é".repeat(200));
        // Errors are counted, for the pusher; the row does not show them.
        assert!(live.facts.take("error", &json!("boom")));
        assert!(live.facts.take("error", &Value::Null));
        assert_eq!(live.facts.errors, 2);
        assert!(live.row().get("errors").is_none());
    }

    #[tokio::test]
    async fn the_seed_reads_at_most_256_kib() {
        let env = Env::new();
        let name = "session-1-1.jsonl";
        let path = env.root.join(name);
        let size = || std::fs::metadata(&path).unwrap().len();
        env.write(name, 0, "usage", &json!("old 1%"));
        env.write(name, 1, "user", &json!("first"));
        env.write(name, 2, "text", &json!("An old question?"));
        env.write(name, 3, "finished", &json!("completed"));
        // Over 256 KiB after them: what came before is not read.
        for seq in 4..304 {
            env.write(name, seq, "notice", &json!("n".repeat(1000)));
        }
        assert!(size() > SEED_BYTES + 1024);
        let (facts, read) = seed(&path, size()).await;
        // The window, and the byte before it that says whether its first line is whole.
        assert!(read <= SEED_BYTES + 1, "{read}");
        assert_eq!((facts.usage, facts.question), (None, false));
        // What is inside the window seeds, but its errors are from before the hub looked.
        env.write(name, 304, "usage", &json!("new 2%"));
        env.write(name, 305, "user", &json!("again"));
        env.write(name, 306, "error", &json!("boom"));
        env.write(name, 307, "text", &json!("Ready to ship?"));
        env.write(name, 308, "finished", &json!("completed"));
        let (facts, read) = seed(&path, size()).await;
        assert!(read <= SEED_BYTES + 1, "{read}");
        assert_eq!(facts.usage.as_deref(), Some("new 2%"));
        assert!(facts.question);
        // A session the hub first sees gets its row from the seed.
        let registration = env.registration(4093, &[name]);
        let _bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let row = &sessions.list()[0];
        assert_eq!(
            (&row["usage"], &row["question"]),
            (&json!("new 2%"), &json!(true))
        );
        assert_eq!(sessions.snapshots()[0].errors, 0);
        // A journal too small to fill the window is read whole.
        let small = env.root.join("session-2-1.jsonl");
        env.write("session-2-1.jsonl", 0, "usage", &json!("tiny"));
        let (facts, read) = seed(&small, std::fs::metadata(&small).unwrap().len()).await;
        assert_eq!(facts.usage.as_deref(), Some("tiny"));
        assert_eq!(read, std::fs::metadata(&small).unwrap().len());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn many_new_sessions_are_seeded_a_few_at_a_time() {
        let env = Env::new();
        let mut bridges = Vec::new();
        for i in 0..40u32 {
            let name = format!("session-{}-1.jsonl", i + 1);
            for seq in 0..200 {
                env.write(&name, seq, "notice", &json!("n".repeat(1000)));
            }
            env.write(&name, 200, "usage", &json!(format!("5h {i}%")));
            let registration = env.registration(4400 + i, &[name.as_str()]);
            bridges.push(Env::listen(&registration));
            registration.write(&env.run).await.unwrap();
        }
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let most = sessions.seeding.most.load(Ordering::SeqCst);
        assert!(most > 1 && most <= SEEDS_AT_ONCE, "{most} at once");
        // Each session got its own facts.
        let rows = sessions.list();
        assert_eq!(rows.len(), 40);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row["usage"], format!("5h {i}%"), "{row}");
        }
        drop(bridges);
    }

    #[tokio::test]
    async fn the_seed_keeps_a_line_that_starts_its_window() {
        let env = Env::new();
        let line = |seq: u64, kind: &str, data: &Value| {
            let record =
                json!({"format": "octet-preview-1", "seq": seq, "type": kind, "data": data});
            u64::try_from(record.to_string().len()).unwrap() + 1
        };
        // The usage line starts exactly where the window does, then one byte before it.
        for (name, before) in [("session-1-1.jsonl", 0), ("session-2-1.jsonl", 1)] {
            env.write(name, 0, "notice", &json!("before"));
            let usage = json!("5h 4%");
            env.write(name, 1, "usage", &usage);
            let pad =
                SEED_BYTES - line(1, "usage", &usage) - line(2, "notice", &json!("")) + before;
            let pad = "n".repeat(usize::try_from(pad).unwrap());
            env.write(name, 2, "notice", &json!(pad));
            let path = env.root.join(name);
            let size = std::fs::metadata(&path).unwrap().len();
            let (facts, read) = seed(&path, size).await;
            // The window and the byte before it, which says whether its first line is whole.
            assert_eq!(read, SEED_BYTES + 1, "{name}");
            let kept = (before == 0).then_some("5h 4%");
            assert_eq!(facts.usage.as_deref(), kept, "{name}");
        }
    }

    #[tokio::test]
    async fn late_records_of_the_previous_journal_only_count_errors() {
        let (old, new) = ("session-1-1.jsonl", "session-2-1.jsonl");
        let env = Env::new();
        env.write(old, 0, "usage", &json!("5h 1%"));
        let one = env.registration(4095, &[old]);
        let _bridge = Env::listen(&one);
        one.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        env.write(new, 0, "user", &json!("next"));
        env.registration(4095, &[old, new])
            .write(&env.run)
            .await
            .unwrap();
        sessions.refresh().await;
        assert_eq!(event(&next(&mut sessions).await), (new, 0));
        // The old vendor process's last words: still sent, but only the error is a fact.
        env.write(old, 1, "usage", &json!("late 9%"));
        env.write(old, 2, "text", &json!("Late question?"));
        env.write(old, 3, "finished", &json!("completed"));
        env.write(old, 4, "error", &json!("late crash"));
        let got = until_changed(&mut sessions).await;
        assert_eq!(got.len(), 5, "{got:?}");
        assert_eq!(event(&got[3]), (old, 4));
        let row = &sessions.list()[0];
        assert_eq!(row["usage"], "5h 1%");
        assert!(row.get("question").is_none(), "{row}");
        assert_eq!(sessions.snapshots()[0].errors, 1);
        // The late text did not reach the newest journal's reply either.
        env.write(new, 1, "finished", &json!("completed"));
        assert_eq!(event(&next(&mut sessions).await), (new, 1));
        assert!(sessions.list()[0].get("question").is_none());
    }

    #[tokio::test]
    async fn a_fresh_journal_drops_the_old_question() {
        let (old, new) = ("session-1-1.jsonl", "session-2-1.jsonl");
        let env = Env::new();
        env.write(old, 0, "user", &json!("Fix it"));
        let one = env.registration(4096, &[old]);
        let _bridge = Env::listen(&one);
        one.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        env.write(old, 1, "text", &json!("Fixed. Shall I"));
        until_events(&mut sessions, 1).await;
        env.write(old, 2, "text", &json!(" push?"));
        env.write(old, 3, "finished", &json!("completed"));
        let got = until_changed(&mut sessions).await;
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(sessions.list()[0]["question"], true);
        // `/new`: the old journal's last words are drained, then the question is gone.
        env.write(old, 4, "notice", &json!("bye"));
        env.write(new, 0, "notice", &json!("fresh"));
        env.registration(4096, &[old, new])
            .write(&env.run)
            .await
            .unwrap();
        sessions.refresh().await;
        let got = until_changed(&mut sessions).await;
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(event(&got[0]), (old, 4));
        assert!(sessions.list()[0].get("question").is_none());
        // Nor does the old reply's tail reach the fresh journal's first turn.
        env.write(new, 1, "text", &json!("Done"));
        env.write(new, 2, "finished", &json!("completed"));
        until_events(&mut sessions, 3).await;
        assert!(sessions.list()[0].get("question").is_none());
        assert!(sessions.live[0].facts.reply.ends_with("Done"));
        assert!(!sessions.live[0].facts.reply.contains("Shall"));
    }

    /// Waits for `count` events.
    async fn until_events(sessions: &mut Sessions, count: usize) {
        let mut seen = 0;
        while seen < count {
            if matches!(next(sessions).await, SessionUpdate::Event { .. }) {
                seen += 1;
            }
        }
    }

    #[tokio::test]
    async fn the_tail_keeps_usage_errors_and_the_question() {
        let env = Env::new();
        let name = "session-1-1.jsonl";
        env.write(name, 0, "error", &json!("from before"));
        let registration = env.registration(4094, &[name]);
        let _bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        assert_eq!(sessions.snapshots()[0].errors, 0);
        env.write(name, 1, "user", &json!("Fix it"));
        env.write(name, 2, "text", &json!("Fixed. Shall I push?"));
        env.write(name, 3, "usage", &json!("5h 3%"));
        env.write(name, 4, "error", &json!("rate limited"));
        env.write(name, 5, "finished", &json!("completed"));
        // The records go out as events, then the row is said to have changed.
        let got = until_changed(&mut sessions).await;
        assert_eq!(got.len(), 6, "{got:?}");
        assert_eq!(event(&got[4]), (name, 5));
        let row = &sessions.list()[0];
        assert_eq!(
            (&row["usage"], &row["question"]),
            (&json!("5h 3%"), &json!(true))
        );
        assert_eq!(sessions.snapshots()[0].errors, 1);
        // Text alone changes nothing the row shows, so it is not a change.
        env.write(name, 6, "text", &json!("more"));
        assert_eq!(event(&next(&mut sessions).await), (name, 6));
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        env.write(name, 7, "user", &json!("yes"));
        let got = until_changed(&mut sessions).await;
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(sessions.list()[0].get("question").is_none());
    }

    #[tokio::test]
    async fn a_pass_dropped_midway_still_says_the_facts_changed() {
        let env = Env::new();
        let mut bridges = Vec::new();
        for i in 0..60u32 {
            let name = format!("session-{}-1.jsonl", i + 1);
            env.write(&name, 0, "notice", &json!("start"));
            let registration = env.registration(4300 + i, &[name.as_str()]);
            bridges.push(Env::listen(&registration));
            registration.write(&env.run).await.unwrap();
        }
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // The first session the pass reads gets an error: a fact the pusher acts on.
        env.write("session-1-1.jsonl", 1, "error", &json!("boom"));
        tokio::time::sleep(TAIL_EVERY + Duration::from_millis(50)).await;
        {
            // The hub loop drops `next` when another branch fires: here, a few reads into the
            // pass, each read given time to finish so every poll moves it on by one.
            let mut pass = std::pin::pin!(sessions.next());
            for poll in 0..20 {
                let polled =
                    std::future::poll_fn(|cx| std::task::Poll::Ready(pass.as_mut().poll(cx))).await;
                assert!(polled.is_pending(), "the pass ended by poll {poll}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(sessions.snapshots()[0].errors, 1, "the error was read");
        // The change is not lost with the pass: it comes after the record's event.
        let got = timeout(Duration::from_secs(1), until_changed(&mut sessions))
            .await
            .expect("the change still comes");
        assert_eq!(event(&got[0]), ("session-1-1.jsonl", 1));
        drop(bridges);
    }

    #[test]
    fn the_rows_approval_is_a_gist_of_the_summary() {
        let env = Env::new();
        let state = json!({"phase": "waiting", "approvals": [
            {"id": 3, "summary": worst_summary()}]});
        let row = live_with(&env, 4030, state).row();
        let approval = &row["approval"];
        assert_eq!(approval["id"], 3);
        let summary = &approval["summary"];
        let cut = |c: &str| format!("{}…", c.repeat(200));
        assert_eq!(summary["action"], cut("A"));
        assert_eq!(summary["command"], cut("é"));
        assert_eq!(summary["scope"], cut("S"));
        assert_eq!(summary["cwd"], format!("{}…", "/w".repeat(100)));
        let files = summary["files"].as_array().unwrap();
        assert_eq!(files.len(), 4);
        for (i, file) in files.iter().take(3).enumerate() {
            assert_eq!(*file, json!(format!("{i}{}…", "f".repeat(199))));
        }
        assert_eq!(files[3], "+17 more");
    }

    #[test]
    fn the_gist_keeps_a_commands_first_line_and_short_text_whole() {
        let env = Env::new();
        let summary = json!({"action": "Run Bash", "command": "\n\nls -la\nrm -rf /", "files": ["a", "b", "c"],
            "scope": "once"});
        let state = json!({"approvals": [{"id": 1, "summary": summary}]});
        let row = live_with(&env, 4031, state).row();
        assert_eq!(
            row["approval"]["summary"],
            json!({"action": "Run Bash", "command": "ls -la…", "files": ["a", "b", "c"],
                "scope": "once"})
        );
        let one = json!({"approvals": [{"id": 1, "summary": {"command": "ls\n"}}]});
        assert_eq!(
            live_with(&env, 4032, one).row()["approval"]["summary"]["command"],
            "ls"
        );
    }

    #[test]
    fn a_front_approval_without_an_object_summary_is_left_out() {
        let env = Env::new();
        for approval in [
            json!({"id": 1}),
            json!({"id": 1, "summary": "rm"}),
            json!({"id": 1, "summary": null}),
            json!({"id": "1", "summary": {}}),
            json!({"summary": {}}),
        ] {
            let row = live_with(&env, 4033, json!({"approvals": [approval]})).row();
            assert!(row.get("approval").is_none(), "{row}");
            assert_eq!(row["approvals"], 1);
        }
    }

    /// A row's facts at their largest: the longest usage line, and a question.
    fn worst_facts(live: &mut Live) {
        live.facts.take("usage", &json!("é".repeat(5000)));
        live.facts.take("text", &json!("?"));
        live.facts.take("finished", &json!("completed"));
    }

    #[test]
    fn sixteen_worst_case_rows_fit_one_sessions_frame() {
        let env = Env::new();
        let rows: Vec<Value> = (0..16)
            .map(|i| {
                let state = json!({"phase": "waiting", "now": "n".repeat(300),
                    "goal": {"objective": "g".repeat(5000)},
                    "approvals": [{"id": i, "summary": worst_summary()}]});
                let mut live = live_with(&env, 4100 + i, state);
                worst_facts(&mut live);
                live.row()
            })
            .collect();
        let frame = json!({"v": 1, "type": "sessions", "sessions": rows}).to_string();
        assert!(
            frame.len() < octet_core::remote::protocol::MAX_MESSAGE,
            "{} bytes",
            frame.len()
        );
    }

    #[test]
    fn the_rows_now_is_clipped_like_the_goal() {
        let env = Env::new();
        let state = json!({"phase": "running", "now": "é".repeat(5000), "approvals": []});
        let row = live_with(&env, 4040, state).row();
        assert_eq!(row["now"], "é".repeat(200));
        let short = json!({"phase": "running", "now": "Running Bash ls", "approvals": []});
        assert_eq!(live_with(&env, 4041, short).row()["now"], "Running Bash ls");
    }

    #[test]
    fn sixty_worst_case_rows_fit_and_the_most_recent_keep_their_gists() {
        let env = Env::new();
        let mut sessions = Sessions::new(env.run.clone());
        for i in 0..60u32 {
            let state = json!({"phase": "waiting", "now": "é".repeat(300),
                "goal": {"objective": "é".repeat(5000)},
                "approvals": [{"id": i, "summary": worst_summary()}]});
            let mut live = live_with(&env, 4200 + i, state);
            // The newest activity is in the middle of the list, the oldest at its ends.
            live.last_activity = Some(1_790_000_000 + u64::from(30 - i.abs_diff(30)));
            sessions.live.push(live);
        }
        let rows = sessions.list();
        assert_eq!(rows.len(), 60);
        let frame = json!({"v": 1, "type": "sessions", "sessions": rows}).to_string();
        assert!(
            frame.len() < octet_core::remote::protocol::MAX_MESSAGE,
            "{} bytes",
            frame.len()
        );
        assert!(rows.iter().all(|row| row["approvals"] == 1));
        assert!(
            rows[30].get("approval").is_some(),
            "the newest keeps its gist"
        );
        assert!(
            rows[0].get("approval").is_none(),
            "the oldest loses its gist"
        );
        let kept = rows
            .iter()
            .filter(|row| row.get("approval").is_some())
            .count();
        assert!(kept > 0 && kept < 60, "{kept}");
        // Every row that kept its gist is at least as recent as every row that lost one.
        let recency = |row: &Value| row["last_activity"].as_u64().unwrap();
        let newest_lost = rows
            .iter()
            .filter(|row| row.get("approval").is_none())
            .map(recency)
            .max()
            .unwrap();
        let oldest_kept = rows
            .iter()
            .filter(|row| row.get("approval").is_some())
            .map(recency)
            .min()
            .unwrap();
        assert!(oldest_kept >= newest_lost);
        // Every row's facts at their largest too: the gists give way, and the frame still fits.
        for live in &mut sessions.live {
            worst_facts(live);
        }
        let rows = sessions.list();
        let frame = json!({"v": 1, "type": "sessions", "sessions": rows}).to_string();
        assert!(
            frame.len() < octet_core::remote::protocol::MAX_MESSAGE,
            "{} bytes",
            frame.len()
        );
        assert!(rows.iter().all(|row| row["question"] == true));
        // A few rows are under the budget and keep every gist.
        sessions.live.truncate(4);
        assert!(
            sessions
                .list()
                .iter()
                .all(|row| row.get("approval").is_some())
        );
    }

    /// `count` sessions of `state`, each with its facts at their largest, active one second
    /// apart (the first least recently).
    fn fleet(env: &Env, count: u32, state: &dyn Fn(u32) -> Value) -> Sessions {
        let mut sessions = Sessions::new(env.run.clone());
        for i in 0..count {
            let mut live = live_with(env, 5000 + i, state(i));
            worst_facts(&mut live);
            live.last_activity = Some(1_790_000_000 + u64::from(i));
            sessions.live.push(live);
        }
        sessions
    }

    /// The frame `sessions` sends, its rows, and a check that it is what they make.
    fn sent(sessions: &Sessions) -> (String, Vec<Value>) {
        let (frame, rows) = (sessions.frame(), sessions.list());
        assert_eq!(
            frame,
            octet_core::remote::protocol::sessions_frame(&rows).to_string()
        );
        (frame, rows)
    }

    /// The least recent activity among `rows` that have `key`, and the most recent among those
    /// that lost it.
    fn kept_and_lost(rows: &[Value], key: &str) -> (Option<u64>, Option<u64>) {
        let recency = |row: &Value| row["last_activity"].as_u64().unwrap();
        let oldest_kept = rows
            .iter()
            .filter(|r| r.get(key).is_some())
            .map(recency)
            .min();
        let newest_lost = rows
            .iter()
            .filter(|r| r.get(key).is_none())
            .map(recency)
            .max();
        (oldest_kept, newest_lost)
    }

    #[test]
    fn two_hundred_rows_of_two_byte_text_fit_one_message() {
        let env = Env::new();
        let sessions = fleet(&env, 200, &|i| {
            json!({"phase": "waiting", "now": "é".repeat(300),
                "goal": {"objective": "é".repeat(5000)},
                "approvals": [{"id": i, "summary": worst_summary()}]})
        });
        let (frame, rows) = sent(&sessions);
        assert!(frame.len() <= MAX_MESSAGE, "{} bytes", frame.len());
        // Every session is still listed, with its count of approvals.
        assert_eq!(rows.len(), 200);
        assert!(rows.iter().all(|row| row["approvals"] == 1));
        // The optional fields went in order: every gist, usage and NOW line, then the goals of
        // the least recently active rows.
        for key in ["approval", "usage", "now"] {
            assert!(rows.iter().all(|row| row.get(key).is_none()), "{key}");
        }
        let (oldest_kept, newest_lost) = kept_and_lost(&rows, "goal");
        assert!(
            oldest_kept >= newest_lost,
            "{oldest_kept:?} {newest_lost:?}"
        );
        assert!(rows[199].get("goal").is_some(), "the newest keeps its goal");
        assert!(rows[0].get("goal").is_none(), "the oldest loses its goal");
        assert!(rows.iter().all(|row| row["question"] == true));
    }

    #[test]
    fn two_hundred_realistic_rows_fit_one_message_and_lose_little() {
        let env = Env::new();
        let goal = "Refactor the hub's sessions list so a fleet of two hundred stays fast; ";
        let mut sessions = fleet(&env, 200, &|_| {
            json!({"phase": "running", "now": "Running Bash cargo test -p octet-hub",
                "goal": {"objective": goal.repeat(4)}, "approvals": []})
        });
        for (i, live) in sessions.live.iter_mut().enumerate() {
            live.facts
                .take("usage", &json!("5h 41% · week 12% · resets 18:00"));
            live.registration.workspace = format!("/Users/someone/Projects/octet-{i}").into();
        }
        let (frame, rows) = sent(&sessions);
        assert!(frame.len() <= MAX_MESSAGE, "{} bytes", frame.len());
        assert_eq!(rows.len(), 200);
        // Only usage lines give way, the least recently active first; goals and NOW lines stay.
        assert!(rows.iter().all(|row| row.get("goal").is_some()));
        assert!(rows.iter().all(|row| row.get("now").is_some()));
        let (oldest_kept, newest_lost) = kept_and_lost(&rows, "usage");
        assert!(
            oldest_kept >= newest_lost,
            "{oldest_kept:?} {newest_lost:?}"
        );
        assert!(rows[199].get("usage").is_some());
    }

    #[test]
    fn past_two_hundred_or_past_a_message_the_oldest_rows_go() {
        let env = Env::new();
        // More sessions than a frame lists: the most recently active 200, in their order.
        let sessions = fleet(&env, 230, &|_| json!({"phase": "idle", "approvals": []}));
        let (frame, rows) = sent(&sessions);
        assert!(frame.len() <= MAX_MESSAGE, "{} bytes", frame.len());
        assert_eq!(rows.len(), MAX_SESSION_ROWS);
        assert_eq!(rows[0]["id"], "5030-1790000000");
        assert_eq!(rows[199]["id"], "5229-1790000000");
        // Rows too big even bare (a very long workspace): the least recently active go too.
        let mut sessions = fleet(&env, 200, &|_| json!({"phase": "idle", "approvals": []}));
        for live in &mut sessions.live {
            live.registration.workspace = format!("/{}", "w".repeat(1000)).into();
        }
        let (frame, rows) = sent(&sessions);
        assert!(frame.len() <= MAX_MESSAGE, "{} bytes", frame.len());
        assert!(rows.len() < 200 && rows.len() > 50, "{}", rows.len());
        assert_eq!(rows.last().unwrap()["id"], "5199-1790000000");
        let ids: Vec<u64> = rows
            .iter()
            .map(|row| row["last_activity"].as_u64().unwrap())
            .collect();
        assert!(
            ids.windows(2).all(|w| w[0] + 1 == w[1]),
            "the newest, in order"
        );
        // No sessions: an empty list.
        let (frame, rows) = sent(&Sessions::new(env.run.clone()));
        assert!(rows.is_empty());
        assert!(frame.len() < 64, "{frame}");
    }

    #[tokio::test]
    async fn a_row_carries_the_first_approval_while_one_waits() {
        let env = Env::new();
        let registration = env.registration(4012, &[]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        assert!(sessions.list()[0].get("approval").is_none());
        let id = "4012-1790000000".to_owned();
        let summary = |action: &str| {
            json!({"action": action, "command": "rm -rf build", "files": [], "cwd": "/work",
                "scope": "this call"})
        };
        let mut state = json!({"phase": "waiting", "queue": [], "queued": 0, "mode": "ask",
            "approvals": [{"id": 7, "summary": summary("Run Bash")},
                {"id": 8, "summary": summary("Edit")}]});
        write
            .write_all(format!("{}\n", bridge_state_frame(&state)).as_bytes())
            .await
            .unwrap();
        assert_eq!(
            next(&mut sessions).await,
            SessionUpdate::State { id: id.clone() }
        );
        let row = &sessions.list()[0];
        assert_eq!(row["approvals"], 2);
        assert_eq!(
            row["approval"],
            json!({"id": 7, "summary": summary("Run Bash")})
        );
        state["approvals"] = json!([]);
        write
            .write_all(format!("{}\n", bridge_state_frame(&state)).as_bytes())
            .await
            .unwrap();
        assert_eq!(next(&mut sessions).await, SessionUpdate::State { id });
        let row = &sessions.list()[0];
        assert_eq!(row["approvals"], 0);
        assert!(row.get("approval").is_none(), "{row}");
    }

    #[tokio::test]
    async fn a_bridge_that_misbehaves_loses_its_link_and_gets_it_back() {
        let env = Env::new();
        let registration = env.registration(4020, &[]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (mut stream, _) = bridge.accept().await.unwrap();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        let id = "4020-1790000000";
        let command = BridgeCommand::Cancel;
        sessions.send(id, 1, "p", &command).await.unwrap();
        // An oversize line drops the link.
        let flood = async {
            let _ = stream.write_all(&vec![b'x'; 200 * 1024]).await;
            let _ = stream.write_all(b"\n").await;
        };
        let (update, ()) = tokio::join!(next(&mut sessions), flood);
        assert_eq!(update, SessionUpdate::Changed);
        assert!(sessions.send(id, 2, "p", &command).await.is_err());
        // The registration is still alive, so the next pass links again.
        sessions.refresh().await;
        let (mut second, _) = timeout(Duration::from_secs(5), bridge.accept())
            .await
            .expect("hub reconnects")
            .unwrap();
        assert!(sessions.send(id, 3, "p", &command).await.is_ok());
        // Garbage that is not JSON drops it too.
        second.write_all(b"not json\n").await.unwrap();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        assert!(sessions.send(id, 4, "p", &command).await.is_err());
        assert_eq!(sessions.list().len(), 1);
    }

    #[tokio::test]
    async fn a_slow_bridge_never_blocks_the_hub() {
        let env = Env::new();
        let registration = env.registration(4030, &[]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (_silent, _) = bridge.accept().await.unwrap();
        let id = "4030-1790000000";
        let command = BridgeCommand::Prompt {
            text: "x".repeat(60 * 1024),
        };
        let sent = timeout(Duration::from_secs(5), async {
            for req in 0..10_000 {
                if sessions.send(id, req, "p", &command).await.is_err() {
                    return Some(req);
                }
            }
            None
        })
        .await
        .expect("send never waits for the bridge");
        assert!(sent.is_some(), "a bridge that never reads is let go");
    }

    #[tokio::test]
    async fn a_vanished_registration_drops_its_session() {
        let env = Env::new();
        let registration = env.registration(4040, &[]);
        let _bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        registration.remove(&env.run).await;
        sessions.refresh().await;
        assert!(sessions.list().is_empty());
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        assert!(sessions.state("4040-1790000000").is_none());
    }

    /// The bridge's `wrote` line.
    fn wrote() -> String {
        format!("{}\n", bridge_wrote_frame())
    }

    #[tokio::test]
    async fn a_wrote_line_reads_the_journal_at_once_and_the_timer_steps_back() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        env.journal(journal, 0..1);
        let registration = env.registration(4500, &[journal]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        // The safety net never comes round here: only a nudge can bring a record.
        sessions.nudged_every = Duration::from_secs(3600);
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        // A nudge with nothing new to read is taken quietly.
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // From then on the 100 ms timer leaves this session alone: a record waits for its nudge.
        env.journal(journal, 1..2);
        let quiet = timeout(Duration::from_millis(500), sessions.next()).await;
        assert!(quiet.is_err(), "read without a nudge: {quiet:?}");
        write.write_all(wrote().as_bytes()).await.unwrap();
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        env.journal(journal, 2..4);
        write.write_all(wrote().as_bytes()).await.unwrap();
        assert_eq!(event(&next(&mut sessions).await), (journal, 2));
        assert_eq!(event(&next(&mut sessions).await), (journal, 3));
    }

    #[tokio::test]
    async fn a_bridge_that_never_says_it_wrote_is_still_read_on_the_timer() {
        // A terminal UI from before the `wrote` line, beside one that sends it.
        let (old, new) = ("session-1-1.jsonl", "session-2-1.jsonl");
        let env = Env::new();
        env.journal(old, 0..1);
        env.journal(new, 0..1);
        let older = env.registration(4510, &[old]);
        let newer = env.registration(4511, &[new]);
        let (older_bridge, newer_bridge) = (Env::listen(&older), Env::listen(&newer));
        older.write(&env.run).await.unwrap();
        newer.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.nudged_every = Duration::from_secs(3600);
        sessions.refresh().await;
        let _older_link = older_bridge.accept().await.unwrap();
        let (stream, _) = newer_bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // Both write; only the older is read without a nudge, and at once.
        let started = Instant::now();
        env.journal(new, 1..2);
        env.journal(old, 1..2);
        assert_eq!(event(&next(&mut sessions).await), (old, 1));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        write.write_all(wrote().as_bytes()).await.unwrap();
        assert_eq!(event(&next(&mut sessions).await), (new, 1));
        // With the older gone, the timer would read nobody: the newer still gets its nudges.
        drop(older_bridge);
        older.remove(&env.run).await;
        sessions.refresh().await;
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        env.journal(new, 2..3);
        write.write_all(wrote().as_bytes()).await.unwrap();
        assert_eq!(event(&next(&mut sessions).await), (new, 2));
    }

    #[tokio::test]
    async fn a_nudged_session_is_still_read_once_a_second() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        env.journal(journal, 0..1);
        let registration = env.registration(4520, &[journal]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // A nudge that never comes: the record still arrives, on the safety net.
        env.journal(journal, 1..2);
        let started = Instant::now();
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(3), "{waited:?}");
    }

    #[tokio::test]
    async fn a_session_whose_link_closes_is_read_at_once() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        env.journal(journal, 0..1);
        let registration = env.registration(4521, &[journal]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.nudged_every = Duration::from_secs(3600);
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // The terminal UI writes its last records as it stops, with no nudge, and goes.
        env.journal(journal, 1..2);
        drop((read, write));
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        // From here time moves only when the hub waits on a timer.
        tokio::time::pause();
        let started = Instant::now();
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        assert_eq!(started.elapsed(), Duration::ZERO, "read on a timer");
    }

    #[tokio::test]
    async fn a_session_that_goes_is_read_once_before_it_is_dropped() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        env.journal(journal, 0..1);
        let registration = env.registration(4522, &[journal]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.nudged_every = Duration::from_secs(3600);
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // Its last record, then its registration goes before anything read the record.
        env.journal(journal, 1..2);
        registration.remove(&env.run).await;
        sessions.refresh().await;
        assert!(sessions.list().is_empty());
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
    }

    #[tokio::test]
    async fn with_every_session_nudging_a_record_with_no_nudge_waits_one_tick_at_most() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        env.journal(journal, 0..1);
        let registration = env.registration(4523, &[journal]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        // The first nudge makes the timer's period NUDGED_EVERY, starting then.
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // From here time moves only when the hub waits on a timer, or the test moves it.
        tokio::time::pause();
        let tick = sessions.tick.as_ref().expect("a timer").period();
        assert_eq!(tick, NUDGED_EVERY);
        // A nudge halfway to the next tick reads the session then.
        tokio::time::advance(NUDGED_EVERY / 2).await;
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(10), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // A record whose nudge never comes is read on the next tick, not the one after.
        env.journal(journal, 1..2);
        let started = Instant::now();
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        let waited = started.elapsed();
        assert!(waited > Duration::ZERO, "read on the nudge, not the timer");
        assert!(waited <= NUDGED_EVERY, "{waited:?}");
    }

    /// A session `pid` linked with journal `name` (record 0 in it), whose bridge has nudged once
    /// and been read; the safety net never comes round. Time is paused from here: it moves only
    /// when the hub or the test waits on a timer.
    async fn nudging_and_paused(
        env: &Env,
        pid: u32,
        name: &str,
    ) -> (Sessions, UnixListener, OwnedReadHalf, OwnedWriteHalf) {
        env.journal(name, 0..1);
        let registration = env.registration(pid, &[name]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.nudged_every = Duration::from_secs(3600);
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        tokio::time::pause();
        (sessions, bridge, read, write)
    }

    /// Writes records 1 to 100 to `name` 1 ms apart, a nudge behind each, and takes the hub's
    /// updates until the last record comes: when each record came, and when the last nudge went.
    async fn burst(
        env: &Env,
        name: &str,
        sessions: &mut Sessions,
        write: &mut OwnedWriteHalf,
    ) -> (Vec<(Instant, u64)>, Instant) {
        let writer = async {
            // Paced from one start, so a timer's rounding up to the next millisecond does not
            // stretch the burst.
            let start = Instant::now();
            for seq in 1..=100 {
                tokio::time::sleep_until(start + Duration::from_millis(seq - 1)).await;
                env.journal(name, seq..seq + 1);
                write.write_all(wrote().as_bytes()).await.unwrap();
            }
            Instant::now()
        };
        let taker = async {
            let mut came = Vec::new();
            while came.last().is_none_or(|&(_, seq)| seq < 100) {
                let update = next(sessions).await;
                came.push((Instant::now(), event(&update).1));
            }
            came
        };
        tokio::join!(taker, writer)
    }

    #[tokio::test]
    async fn a_nudge_after_a_quiet_spell_is_read_at_once() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        let (mut sessions, _bridge, _read, mut write) =
            nudging_and_paused(&env, 4524, journal).await;
        tokio::time::advance(NUDGE_GAP * 4).await;
        let started = Instant::now();
        env.journal(journal, 1..2);
        write.write_all(wrote().as_bytes()).await.unwrap();
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "an isolated nudge waited"
        );
    }

    #[tokio::test]
    async fn a_burst_of_nudges_is_read_every_gap_and_its_last_record_comes_within_one() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        let (mut sessions, _bridge, _read, mut write) =
            nudging_and_paused(&env, 4525, journal).await;
        tokio::time::advance(NUDGE_GAP * 4).await;
        let reads = sessions.live[0].reads;
        let (came, last_nudge) = burst(&env, journal, &mut sessions, &mut write).await;
        let seqs: Vec<u64> = came.iter().map(|&(_, seq)| seq).collect();
        assert_eq!(seqs, (1..=100).collect::<Vec<_>>());
        let read = sessions.live[0].reads - reads;
        let mut times: Vec<Instant> = came.iter().map(|&(at, _)| at).collect();
        times.dedup();
        assert!(read <= 6, "{read} reads for 100 nudges over 100 ms");
        assert!(times.len() <= 6, "records came at {} times", times.len());
        // The last nudge's read is the gap's trailing edge: no further nudge, no tick.
        let last = came.last().unwrap().0;
        assert!(last - last_nudge <= NUDGE_GAP, "{:?}", last - last_nudge);
    }

    #[tokio::test]
    async fn a_link_that_closes_inside_the_gap_is_read_at_once() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        let (mut sessions, _bridge, read, mut write) =
            nudging_and_paused(&env, 4526, journal).await;
        tokio::time::advance(NUDGE_GAP * 4).await;
        env.journal(journal, 1..2);
        write.write_all(wrote().as_bytes()).await.unwrap();
        assert_eq!(event(&next(&mut sessions).await), (journal, 1));
        // Inside the gap: a last record and its nudge, then the link closes.
        tokio::time::advance(NUDGE_GAP / 5).await;
        env.journal(journal, 2..3);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let started = Instant::now();
        drop((read, write));
        let mut updates = vec![next(&mut sessions).await, next(&mut sessions).await];
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the close waited for the gap"
        );
        updates.retain(|update| *update != SessionUpdate::Changed);
        assert_eq!(updates.len(), 1, "{updates:?}");
        assert_eq!(event(&updates[0]), (journal, 2));
    }

    #[tokio::test]
    async fn after_a_burst_nothing_wakes_the_hub_until_the_tick() {
        let journal = "session-1-1.jsonl";
        let env = Env::new();
        let (mut sessions, _bridge, _read, mut write) =
            nudging_and_paused(&env, 4527, journal).await;
        tokio::time::advance(NUDGE_GAP * 4).await;
        burst(&env, journal, &mut sessions, &mut write).await;
        let (wakes, reads) = (sessions.wakes, sessions.live[0].reads);
        // Real time again, so a hub that spins cannot hold the clock still.
        tokio::time::resume();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        assert_eq!(sessions.wakes - wakes, 0, "the hub woke with nothing due");
        assert_eq!(sessions.live[0].reads - reads, 0, "a read with nothing due");
    }

    #[tokio::test]
    async fn a_nudged_session_reads_its_new_journal_once_registered() {
        let (one, two) = ("session-1-1.jsonl", "session-2-1.jsonl");
        let env = Env::new();
        env.journal(one, 0..1);
        let registration = env.registration(4530, &[one]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.nudged_every = Duration::from_secs(3600);
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        write.write_all(wrote().as_bytes()).await.unwrap();
        let quiet = timeout(Duration::from_millis(300), sessions.next()).await;
        assert!(quiet.is_err(), "{quiet:?}");
        // The terminal UI reconnects: its nudges for the new journal's first records came
        // before the hub knew of that journal.
        env.journal(two, 0..2);
        env.registration(4530, &[one, two])
            .write(&env.run)
            .await
            .unwrap();
        sessions.refresh().await;
        assert_eq!(event(&next(&mut sessions).await), (two, 0));
        assert_eq!(event(&next(&mut sessions).await), (two, 1));
    }

    #[tokio::test]
    async fn an_unknown_bridge_line_is_passed_over_and_the_link_stays() {
        // How a hub that predates a line takes it: `wrote` reached older hubs this way.
        assert!(matches!(
            parse_frame(br#"{"v":1,"type":"something_newer"}"#),
            Ok(None)
        ));
        let env = Env::new();
        let registration = env.registration(4540, &[]);
        let bridge = Env::listen(&registration);
        registration.write(&env.run).await.unwrap();
        let mut sessions = Sessions::new(env.run.clone());
        sessions.refresh().await;
        let (stream, _) = bridge.accept().await.unwrap();
        let (_read, mut write) = stream.into_split();
        assert_eq!(next(&mut sessions).await, SessionUpdate::Changed);
        let state = json!({"phase": "idle", "queue": [], "queued": 0, "mode": "ask",
            "approvals": []});
        let lines = format!(
            "{}\n{}\n",
            json!({"v": 1, "type": "something_newer", "extra": [1, 2]}),
            bridge_state_frame(&state)
        );
        write.write_all(lines.as_bytes()).await.unwrap();
        assert!(matches!(
            next(&mut sessions).await,
            SessionUpdate::State { .. }
        ));
        assert!(sessions.linked("4540-1790000000"));
    }
}
