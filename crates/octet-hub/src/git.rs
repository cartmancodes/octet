//! Git in a session's workspace, for the phone's Changes screen: what changed, one file's diff,
//! and a commit.
//!
//! The workspace comes from the session's registration, never from the phone, and the hub fixes
//! every argument: the phone names a session, a path from the hub's own last listing, or a
//! message that goes on stdin.
//!
//! - **Scope.** Each call runs `git -c core.fsmonitor=false -C <workspace>`, and what it lists,
//!   stages and commits is limited to the workspace with the pathspec `.`: in a workspace below
//!   its repository's top, files outside it are never listed, staged or committed, and what was
//!   already staged outside stays staged. A diff runs at the top git itself reported for the
//!   workspace (the listed paths are relative to it), naming a listed path only.
//! - **Environment.** Every `GIT_*` variable of the hub's own environment is removed (a
//!   `GIT_DIR`, a `GIT_CONFIG_PARAMETERS`, an identity), then `GIT_TERMINAL_PROMPT=0`,
//!   `GIT_OPTIONAL_LOCKS=0` and `LC_ALL=C` are set. Read calls add `--no-optional-locks`.
//! - **Programs the repository names.** No fsmonitor hook runs (`core.fsmonitor=false`), and
//!   diffs and numstat take `--no-ext-diff --no-textconv`, so no `diff.external` or textconv
//!   driver runs. A file anything in the workspace can write (an agent, say) holds the
//!   repository's own config (`.git/config`, the worktree's config, and the files they
//!   include), so a filter driver defined there is not the user's: each read call (`changes`
//!   and `diff`) first lists the config (`git config --list --show-scope -z`) and switches off
//!   every filter driver defined at repository level, for that call, with `-c` (see
//!   [`repo_filter_overrides`]); a config it cannot list, or a driver `-c` cannot name, refuses
//!   the call. A filter driver of the user's global or system config (git-lfs installed for the
//!   user, say) still runs. A commit is refused, before anything is staged, when the
//!   repository's own config names a filter driver, hooks (a hooks folder, `core.hooksPath`, or
//!   any `hook.*` key, hooks defined in config), a signing program (`gpg.program`,
//!   `gpg.<format>.program`, `gpg.ssh.defaultKeyCommand`) or a program a gc runs
//!   (`gc.recentObjectsHook`): the phone is told to commit at the desk. The phone's `add` and
//!   `commit` take `-c maintenance.auto=false -c gc.auto=0`, so whatever the repository's config
//!   asks, a commit starts no automatic maintenance or gc, which would run programs and hooks of
//!   its own and, detached, outlive the call. Hooks already in `.git/hooks` run on a commit as
//!   they do at the desk. A file edit alone cannot make a new hook executable, but an agent that
//!   may edit files can rewrite an existing hook in place, which keeps its mode: an existing
//!   hook runs whoever last wrote it. A submodule has a config of its own
//!   (`.git/modules/<name>/config`, or wherever its `.git` file points), which is just as
//!   writable, so git never runs inside a submodule for the phone: every read call takes
//!   `--ignore-submodules=dirty` (diffs also `--submodule=short`), so a submodule whose HEAD
//!   moved is still listed and one with changes only inside it is not; and a commit is refused,
//!   before anything is staged, when the index holds a submodule in the workspace (a gitlink,
//!   from `ls-files --stage`, which reads only the index), since `add` would look inside it.
//! - **Time.** A call runs in a process group of its own, which is killed when the call takes
//!   over 10 seconds, or when the call is dropped before git ended, so no hook outlives it. At
//!   most two calls run at once; a third is refused as busy.
//! - **Output.** What git says on stderr, and what `add` and `commit` print, is read to the end
//!   and only its last 16 KiB kept, so git and its hooks are never cut off however much they say;
//!   a refusal carries the end of it, where a hook puts its summary. Only a read call's stdout
//!   (a listing, a diff) is cut off past its limit, which the call allows for.
use octet_core::remote::protocol::{
    ChangesInfo, Code, DiffInfo, FileChange, FileStatus, MAX_MESSAGE,
};
use octet_proc::GroupLeader;
use rustix::fs::OFlags;
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Component, Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{timeout, timeout_at},
};

/// How long one git call may take, hooks included.
pub(crate) const GIT_WITHIN: Duration = Duration::from_secs(10);
/// How long a git call past [`GIT_WITHIN`] has to stop after SIGTERM, which lets it remove its
/// lockfiles, before it and its hooks are killed.
const TERM_GRACE: Duration = Duration::from_secs(2);
/// Git calls that may run at once.
const SLOTS: usize = 2;
/// The most files one `changes` lists.
pub(crate) const FILES_LIMIT: usize = 500;
/// The most bytes of diff text sent.
pub(crate) const DIFF_BYTES: usize = 64 * 1024;
/// The most lines of diff text sent.
pub(crate) const DIFF_LINES: usize = 2000;
/// The most bytes of an untracked file read to count its lines.
const UNTRACKED_READ: u64 = 1024 * 1024;
/// The bytes of an untracked file in which a NUL means binary.
const BINARY_SNIFF: usize = 8 * 1024;
/// The most bytes of untracked files one `changes` reads, in all, to count their lines; past it,
/// the rest are listed uncounted.
const UNTRACKED_BUDGET: u64 = 8 * 1024 * 1024;
/// The bytes of an untracked file read at a time, past its first 8 KiB.
const COUNT_CHUNK: usize = 64 * 1024;
/// The most characters of git's own words a refusal carries.
pub(crate) const GIT_WORDS: usize = 2000;
/// The most bytes of `status` or `numstat` output read.
const LIST_OUTPUT: usize = 32 * 1024 * 1024;
/// The most bytes kept of anything else git says: its stderr, and what a write call prints.
const WORDS_OUTPUT: usize = 16 * 1024;
/// The most bytes read of the paths `rev-parse` reports: six of the longest a path can be fit.
const PATHS_OUTPUT: usize = 64 * 1024;
/// The longest branch or upstream name kept, in characters.
const NAME_CHARS: usize = 200;
/// The JSON a `changes` or `diff` frame may spend on paths and text: [`MAX_MESSAGE`], less room
/// for everything else in the frame.
const FRAME_ROOM: usize = MAX_MESSAGE - 4096;
/// The JSON one listed file costs besides its path.
const ENTRY_COST: usize = 100;
/// The top-level option every read call takes.
const READ_ONLY: &str = "--no-optional-locks";
/// The pathspec that keeps a call to the workspace.
const HERE: &str = ".";
/// What git leaves in its directory while a merge, rebase, cherry-pick or revert is under way.
const UNDER_WAY: [&str; 6] = [
    "MERGE_HEAD",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
];

/// The refusal for a workspace that is not a git work tree (none, bare or corrupt).
pub(crate) const NOT_A_REPOSITORY: &str = "This folder isn't a git repository";
/// The refusal for a third git call while two run.
pub(crate) const GIT_BUSY: &str = "Git is busy; try again";
/// The refusal for a commit with nothing changed.
pub(crate) const NOTHING_TO_COMMIT: &str = "Nothing to commit";
/// The refusal for a commit while a turn runs or an approval waits.
pub(crate) const TURN_FIRST: &str = "Finish or cancel the current turn first";
/// The refusal for a commit while a merge, rebase, cherry-pick or revert is under way.
pub(crate) const MERGE_FIRST: &str = "Finish the merge at the desk first";
/// The refusal for a git call past [`GIT_WITHIN`].
pub(crate) const GIT_TIMED_OUT: &str = "Git took too long; try again";
/// The refusal when git cannot be started.
const NO_GIT: &str = "Couldn't run git on the Mac";
/// The refusal of a read call or a commit when the repository's git config cannot be checked
/// for the programs it names, or names a filter the hub cannot switch off.
pub(crate) const REPO_CONFIG_REFUSED: &str =
    "Couldn't check this repository's git config for programs it runs; look at the desk";
/// The refusal of a commit when the repository's own git config names a program git would run.
pub(crate) const COMMIT_AT_THE_DESK: &str = "This repository's own git config names a program \
     git would run (a filter, hooks or a signing program); commit at the desk";
/// The refusal of a commit in a workspace whose index holds a submodule.
pub(crate) const SUBMODULES_AT_THE_DESK: &str =
    "This workspace has submodules, whose own git config git would read; commit at the desk";
/// The refusal of a commit when the index cannot be listed to look for submodules.
const SUBMODULES_UNCHECKED: &str =
    "Couldn't check this workspace for submodules; commit at the desk";
/// What every read call takes so that git never runs inside a submodule's working tree (where
/// the submodule's own config would name its programs): a submodule whose HEAD moved is still
/// listed, one with only changes inside it is not.
const NO_SUBMODULE_WORK: &str = "--ignore-submodules=dirty";
/// The most bytes read of the config listing.
const CONFIG_OUTPUT: usize = 1024 * 1024;
/// Settings that name a program a commit would run, besides a filter driver and a `hook.*` key
/// (hooks defined in config), as `git config --list` spells them.
const COMMIT_PROGRAMS: [&[u8]; 7] = [
    b"core.hookspath",
    b"gpg.program",
    b"gpg.openpgp.program",
    b"gpg.ssh.program",
    b"gpg.x509.program",
    b"gpg.ssh.defaultkeycommand",
    b"gc.recentobjectshook",
];
/// What a phone's `add` and `commit` take, before anything else: no automatic maintenance or gc,
/// whatever the repository's config asks, so a commit starts no `gc`, `prune` or `repack` (nor
/// their hooks), and nothing outlives the call in a process group of its own.
const NO_AUTO_MAINTENANCE: [&str; 4] = ["-c", "maintenance.auto=false", "-c", "gc.auto=0"];

/// The keys set at repository level, from what `git config --list --show-scope -z` printed:
/// in the `local` and `worktree` scopes, which take in the files they include. `None` when the
/// listing is not whole.
fn repository_keys(listing: &[u8]) -> Option<Vec<&[u8]>> {
    let Some(entries) = listing.strip_suffix(b"\0") else {
        return listing.is_empty().then(Vec::new);
    };
    // `scope NUL key LF value NUL`, or `scope NUL key NUL` for a key with no value.
    let fields: Vec<&[u8]> = entries.split(|&b| b == 0).collect();
    let (pairs, []) = fields.as_chunks::<2>() else {
        return None;
    };
    let keys = pairs
        .iter()
        .filter(|[scope, _]| matches!(*scope, b"local" | b"worktree"))
        .filter_map(|[_, entry]| entry.split(|&b| b == b'\n').next())
        .collect();
    Some(keys)
}

/// The name of the filter driver whose program `key` sets (`filter.<name>.clean`, `.smudge` or
/// `.process`), if it sets one.
fn filter_program(key: &[u8]) -> Option<&[u8]> {
    let rest = key.strip_prefix(b"filter.")?;
    let dot = rest.iter().rposition(|&b| b == b'.')?;
    matches!(&rest[dot + 1..], b"clean" | b"smudge" | b"process").then_some(&rest[..dot])
}

/// The `-c` options that switch off, for one git call, every filter driver the repository's
/// own config defines, from what `git config --list --show-scope -z` printed: for each driver
/// whose `clean`, `smudge` or `process` the `local` or `worktree` scope sets (or a file either
/// includes), `filter.<name>.clean=`, `.smudge=`, `.process=` and `.required=false`. Git reads
/// `-c` after every config file and runs no command that is empty, so the driver does nothing
/// and the files pass as they are. Drivers of the user's global and system config are left
/// alone. `None`, for the caller to refuse, when the listing is not whole or names a driver
/// that `-c` cannot carry (one with `=` in its name).
pub(crate) fn repo_filter_overrides(listing: &[u8]) -> Option<Vec<OsString>> {
    let mut names: Vec<&[u8]> = Vec::new();
    for name in repository_keys(listing)?
        .into_iter()
        .filter_map(filter_program)
    {
        if name.contains(&b'=') {
            return None;
        }
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let overrides = names.iter().flat_map(|name| {
        ["clean=", "smudge=", "process=", "required=false"].map(|setting| {
            let option = [&b"filter."[..], name, b".", setting.as_bytes()].concat();
            [OsString::from("-c"), OsString::from_vec(option)]
        })
    });
    Some(overrides.flatten().collect())
}

/// `args` after `overrides`, which are top-level options.
fn after<S: AsRef<OsStr>>(overrides: &[OsString], args: &[S]) -> Vec<OsString> {
    let args = args.iter().map(|arg| arg.as_ref().to_owned());
    overrides.iter().cloned().chain(args).collect()
}

fn config_refused() -> Refusal {
    refusal(Code::Unavailable, REPO_CONFIG_REFUSED)
}
/// What a failed git call says when git itself said nothing.
const GIT_FAILED: &str = "Git failed";

/// Why a git call was refused: a code and the words to show.
pub(crate) type Refusal = (Code, String);

fn refusal(code: Code, reason: &str) -> Refusal {
    (code, reason.to_owned())
}

fn not_a_repository() -> Refusal {
    refusal(Code::Unavailable, NOT_A_REPOSITORY)
}

/// Runs git, two calls at a time.
#[derive(Debug, Clone)]
pub(crate) struct Git {
    slots: Arc<Semaphore>,
    within: Duration,
    calls: Arc<AtomicUsize>,
    /// The most bytes of `status` or `numstat` output read.
    list_limit: usize,
    /// The environment git's is made from; the hub's own when none.
    environment: Option<Arc<Vec<(OsString, OsString)>>>,
    /// The most bytes of untracked files one `changes` reads to count their lines.
    count_budget: u64,
    /// How long one `changes` may spend counting untracked files' lines.
    count_within: Duration,
}

/// What a commit did: its short hash or refusal, and whether `add` had run (so files may be
/// staged even though it was refused).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Commit {
    pub(crate) result: Result<String, Refusal>,
    pub(crate) added: bool,
}

/// One of the two places to run git; given back as it drops.
#[derive(Debug)]
pub(crate) struct Slot {
    _permit: OwnedSemaphorePermit,
}

/// What one git call did.
#[derive(Debug)]
struct Ran {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// Whether stdout went past what was kept of it: for [`Keep::Head`], git was cut off there.
    clipped: bool,
}

/// What a git call keeps of its stdout.
#[derive(Debug, Clone, Copy)]
enum Keep {
    /// The first this many bytes; past them the pipe is closed, and git is cut off by SIGPIPE.
    /// Only for a read call, which says it was cut off with [`Ran::clipped`] and allows for it.
    Head(usize),
    /// The last [`WORDS_OUTPUT`] bytes, read to the end so git is never cut off: for `add` and
    /// `commit`, which must finish whatever they and their hooks say.
    Tail,
}

/// One file of a listing: git's bytes for its path, and what the diff needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    raw: Vec<u8>,
    /// A rename's old name, diffed with it so the pairing shows.
    orig: Option<Vec<u8>>,
    untracked: bool,
    binary: bool,
}

/// What one `changes` listed, which is all a later `diff` may name.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listing {
    /// The repository's top, as git reported it for the workspace.
    top: PathBuf,
    /// What the files were compared with: `HEAD`, or the empty tree before the first commit.
    base: String,
    /// The listed files, by the path the phone was sent.
    files: HashMap<String, Listed>,
}

impl Listing {
    /// What `diff` needs for `path`, if this listing had it.
    pub(crate) fn target(&self, path: &str) -> Option<DiffTarget> {
        let file = self.files.get(path)?;
        Some(DiffTarget {
            top: self.top.clone(),
            base: self.base.clone(),
            path: path.to_owned(),
            file: file.clone(),
        })
    }
}

/// One listed file to diff.
#[derive(Debug, Clone)]
pub(crate) struct DiffTarget {
    top: PathBuf,
    base: String,
    path: String,
    file: Listed,
}

/// A `changes` answer: the frame's contents, and the listing a `diff` is checked against.
#[derive(Debug)]
pub(crate) struct Changes {
    pub(crate) info: ChangesInfo,
    pub(crate) listing: Listing,
}

/// What `git status --porcelain=v2 --branch -z` said.
#[derive(Debug, Default)]
struct Status {
    branch: Option<String>,
    upstream: Option<String>,
    ahead: u64,
    behind: u64,
    /// No commit yet.
    unborn: bool,
    entries: Vec<Entry>,
}

/// One changed path of a status.
#[derive(Debug)]
struct Entry {
    raw: Vec<u8>,
    /// A rename's old name.
    orig: Option<Vec<u8>>,
    status: FileStatus,
}

impl Git {
    /// Git with the 10-second limit.
    pub(crate) fn new() -> Self {
        Self::with_timeout(GIT_WITHIN)
    }

    /// Git whose calls may each take `within`.
    pub(crate) fn with_timeout(within: Duration) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(SLOTS)),
            within,
            calls: Arc::new(AtomicUsize::new(0)),
            list_limit: LIST_OUTPUT,
            environment: None,
            count_budget: UNTRACKED_BUDGET,
            count_within: within,
        }
    }

    /// Git that reads at most `budget` bytes of untracked files, for at most `within`, to count
    /// their lines.
    #[cfg(test)]
    fn with_counting(budget: u64, within: Duration) -> Self {
        Self {
            count_budget: budget,
            count_within: within,
            ..Self::new()
        }
    }

    /// Git that reads at most `limit` bytes of `status` or `numstat`.
    #[cfg(test)]
    fn with_list_limit(limit: usize) -> Self {
        Self {
            list_limit: limit,
            ..Self::new()
        }
    }

    /// Git as if the hub's environment were `environment`.
    #[cfg(test)]
    fn with_environment(environment: Vec<(OsString, OsString)>) -> Self {
        Self {
            environment: Some(Arc::new(environment)),
            ..Self::new()
        }
    }

    /// A place to run git, or busy while two calls run.
    ///
    /// # Errors
    ///
    /// Busy, "Git is busy; try again", while both places are taken.
    pub(crate) fn begin(&self) -> Result<Slot, Refusal> {
        Arc::clone(&self.slots)
            .try_acquire_owned()
            .map(|permit| Slot { _permit: permit })
            .map_err(|_| refusal(Code::Busy, GIT_BUSY))
    }

    /// How many git processes this has started.
    #[cfg(test)]
    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    /// What `ws` changed against HEAD: a `rev-parse` for the repository's top, a `config` for
    /// the filters to switch off, one `status` and one `numstat` (with a `hash-object` for the
    /// empty tree before the first commit), and the
    /// lines of each listed untracked file counted from at most its first 1 MiB. Counting reads
    /// at most 8 MiB in all and takes at most the call's time limit; files past either are
    /// listed `+0 −0` (the protocol has no "not counted"), and the listing is never refused for
    /// it.
    ///
    /// # Errors
    ///
    /// Not a repository, a config that cannot be checked ([`REPO_CONFIG_REFUSED`]), a timeout,
    /// or git's own words.
    pub(crate) async fn changes(&self, ws: &Path) -> Result<Changes, Refusal> {
        let top = self.top(ws).await?;
        let off = self.filters_off(ws).await?;
        let status = [
            READ_ONLY,
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
            NO_SUBMODULE_WORK,
            "--",
            HERE,
        ];
        let ran = self
            .run(ws, &after(&off, &status), None, Keep::Head(self.list_limit))
            .await?;
        // Output past its limit was cut off by the hub: what came is listed, and `more` says
        // there was more. `top` found a work tree, so any other failure is git's to explain (a
        // corrupt index, say).
        if !ran.status.success() && !ran.clipped {
            return Err((Code::Unavailable, words(&ran)));
        }
        let cut_short = ran.clipped;
        let status = parse_status(&ran.stdout);
        let base = if status.unborn {
            self.empty_tree(ws).await?
        } else {
            "HEAD".to_owned()
        };
        let counts = self.numstat(ws, &base, &off).await?;
        let total = status.entries.len();
        let mut files = Vec::new();
        let mut listed = HashMap::new();
        let mut room = FRAME_ROOM;
        let mut budget = self.count_budget;
        // Counting past `count_within` (or the budget) lists the rest uncounted: a slow disk or
        // big untracked files never refuse the listing.
        let deadline = tokio::time::Instant::now() + self.count_within;
        for entry in status.entries {
            if files.len() == FILES_LIMIT {
                break;
            }
            let path = String::from_utf8_lossy(&entry.raw).into_owned();
            // Two names that read alike once decoded: only the first can be asked for.
            if listed.contains_key(&path) {
                continue;
            }
            let cost = json_len(&path) + ENTRY_COST;
            if cost > room {
                break;
            }
            room -= cost;
            let untracked = entry.status == FileStatus::Untracked;
            let (add, del, binary) = if untracked {
                let count = count_lines(&top, &entry.raw, &mut budget);
                if tokio::time::Instant::now() < deadline {
                    timeout_at(deadline, count).await.unwrap_or_default()
                } else {
                    (0, 0, false)
                }
            } else {
                counts.get(&entry.raw).copied().unwrap_or_default()
            };
            files.push(FileChange {
                path: path.clone(),
                add,
                del,
                binary,
                status: entry.status,
            });
            let file = Listed {
                raw: entry.raw,
                orig: entry.orig,
                untracked,
                binary,
            };
            listed.insert(path, file);
        }
        let more = (total - files.len()) as u64 + u64::from(cut_short);
        Ok(Changes {
            info: ChangesInfo {
                branch: status.branch,
                upstream: status.upstream,
                ahead: status.ahead,
                behind: status.behind,
                files,
                more,
            },
            listing: Listing {
                top,
                base,
                files: listed,
            },
        })
    }

    /// `(added, deleted, binary)` of each tracked file of `ws` changed against `base`, by path
    /// from the top, from one `numstat` that takes the options `off`.
    async fn numstat(
        &self,
        ws: &Path,
        base: &str,
        off: &[OsString],
    ) -> Result<HashMap<Vec<u8>, (u64, u64, bool)>, Refusal> {
        // `--no-relative`: a user's `diff.relative` would name paths from the workspace, and
        // they would match none of the status's, which are from the top.
        let numstat = [
            READ_ONLY,
            "diff",
            "--numstat",
            "--no-relative",
            "--no-ext-diff",
            "--no-textconv",
            NO_SUBMODULE_WORK,
            "-z",
            base,
            "--",
            HERE,
        ];
        let ran = self
            .run(ws, &after(off, &numstat), None, Keep::Head(self.list_limit))
            .await?;
        if !ran.status.success() && !ran.clipped {
            return Err((Code::Unavailable, words(&ran)));
        }
        Ok(parse_numstat(&ran.stdout))
    }

    /// One listed file's diff against the listing's base, clipped at 64 KiB, 2,000 lines, or
    /// what the frame has room for. An untracked file is diffed against `/dev/null`.
    ///
    /// # Errors
    ///
    /// A config that cannot be checked ([`REPO_CONFIG_REFUSED`]), a timeout, or git's own words
    /// (the file went since it was listed, say).
    pub(crate) async fn diff(&self, target: &DiffTarget) -> Result<DiffInfo, Refusal> {
        let off = self.filters_off(&target.top).await?;
        let read = [
            READ_ONLY,
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
        ];
        let mut args = after(&off, &read);
        if target.file.untracked {
            // `-` alone would be stdin.
            let raw = &target.file.raw;
            let path = if raw == b"-" { &b"./-"[..] } else { raw };
            args.extend(["--no-index", "--", "/dev/null"].map(OsString::from));
            args.push(OsStr::from_bytes(path).to_owned());
        } else {
            // A literal pathspec: a name such as `*` or `:(glob)x` is only itself. A rename is
            // diffed over both its names, so it shows as one.
            let literal = |raw: &[u8]| OsString::from_vec([&b":(literal)"[..], raw].concat());
            let base = target.base.as_str();
            let submodule = [NO_SUBMODULE_WORK, "--submodule=short"];
            args.extend(
                submodule
                    .into_iter()
                    .chain(["-M", base, "--"])
                    .map(OsString::from),
            );
            args.push(literal(&target.file.raw));
            if let Some(orig) = &target.file.orig {
                args.push(literal(orig));
            }
        }
        let ran = self
            .run(&target.top, &args, None, Keep::Head(DIFF_BYTES))
            .await?;
        // `--no-index` exits 1 for differences, and for a file it cannot read (saying so on
        // stderr, with no diff); anything cut short was cut off by the hub.
        let fine = match ran.status.code() {
            Some(0) => true,
            Some(1) => target.file.untracked && !ran.stdout.is_empty(),
            _ => false,
        };
        if !fine && !ran.clipped {
            return Err((Code::Unavailable, words(&ran)));
        }
        let mut text = String::from_utf8_lossy(&ran.stdout).into_owned();
        if ran.clipped {
            // The last character may have been cut in two.
            while text.ends_with('\u{fffd}') {
                text.pop();
            }
        }
        let room = FRAME_ROOM.saturating_sub(json_len(&target.path));
        let cut = clip_text(&text, room);
        let clipped = ran.clipped || cut < text.len();
        text.truncate(cut);
        let binary = target.file.binary
            || text
                .lines()
                .any(|line| line.starts_with("Binary files ") && line.ends_with(" differ"));
        Ok(DiffInfo {
            path: target.path.clone(),
            text,
            clipped,
            binary,
        })
    }

    /// Stages everything in `ws` (and nothing outside it) and commits it with `message` on
    /// stdin, the repository's hooks running: the new commit's short hash (empty if git would
    /// not say it). It is refused, before anything is staged, when the repository's own config
    /// names a program ([`COMMIT_AT_THE_DESK`]) or cannot be checked, when the workspace holds
    /// a submodule ([`SUBMODULES_AT_THE_DESK`]), and while a merge, rebase, cherry-pick or
    /// revert is under way. `clear` is the hub's latest word on whether the session's turn
    /// allows a commit; it is looked at again just before `add`. A turn that starts after that
    /// look is not seen (the window is the time `add` takes to start, and the hub only learns of
    /// a turn when its bridge says so). The config is looked at once, before the status and
    /// `add`: a change to it after that look is not seen either, which needs something writing
    /// while `status` runs and until `add` starts (a turn that starts and ends inside that time
    /// passes too, as does a submodule staged there).
    pub(crate) async fn commit(
        &self,
        ws: &Path,
        message: &str,
        clear: &watch::Receiver<bool>,
    ) -> Commit {
        let mut added = false;
        let result = self.committing(ws, message, clear, &mut added).await;
        Commit { result, added }
    }

    async fn committing(
        &self,
        ws: &Path,
        message: &str,
        clear: &watch::Receiver<bool>,
        added: &mut bool,
    ) -> Result<String, Refusal> {
        self.top(ws).await?;
        let listing = self.config_listing(ws).await?;
        let keys = repository_keys(&listing).ok_or_else(config_refused)?;
        let names_program = |key: &&[u8]| {
            COMMIT_PROGRAMS.contains(key)
                || key.starts_with(b"hook.")
                || filter_program(key).is_some()
        };
        if keys.iter().any(names_program) {
            return Err(refusal(Code::NotAllowed, COMMIT_AT_THE_DESK));
        }
        if self.holds_a_submodule(ws).await? {
            return Err(refusal(Code::NotAllowed, SUBMODULES_AT_THE_DESK));
        }
        if self.under_way(ws).await? {
            // Not something to wait out: the merge needs the desk.
            return Err(refusal(Code::NotAllowed, MERGE_FIRST));
        }
        let status = [
            READ_ONLY,
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--",
            HERE,
        ];
        // Only whether it says anything matters: past its first bytes, git is cut off.
        let ran = self
            .run(ws, &status, None, Keep::Head(WORDS_OUTPUT))
            .await?;
        if !ran.status.success() && !ran.clipped {
            return Err((Code::Unavailable, words(&ran)));
        }
        if ran.stdout.is_empty() {
            return Err(refusal(Code::Invalid, NOTHING_TO_COMMIT));
        }
        if !*clear.borrow() {
            return Err(refusal(Code::TurnOpen, TURN_FIRST));
        }
        *added = true;
        let add = after(
            &NO_AUTO_MAINTENANCE.map(OsString::from),
            &["add", "-A", "--", HERE],
        );
        let ran = self.run(ws, &add, None, Keep::Tail).await?;
        if !ran.status.success() {
            return Err((Code::NotAllowed, words(&ran)));
        }
        // `--quiet`: no summary, no ` create mode` line per file; the hash comes from `rev-parse`.
        let commit = after(
            &NO_AUTO_MAINTENANCE.map(OsString::from),
            &["commit", "--quiet", "-F", "-", "--", HERE],
        );
        let ran = self
            .run(ws, &commit, Some(message.as_bytes()), Keep::Tail)
            .await?;
        if !ran.status.success() {
            let said = words(&ran);
            if said.contains("nothing to commit") || said.contains("no changes added") {
                return Err(refusal(Code::Invalid, NOTHING_TO_COMMIT));
            }
            return Err((Code::NotAllowed, said));
        }
        let short = [READ_ONLY, "rev-parse", "--short", "HEAD"];
        let ran = self.run(ws, &short, None, Keep::Head(WORDS_OUTPUT)).await?;
        let hash = String::from_utf8_lossy(&ran.stdout).trim().to_owned();
        Ok(if ran.status.success() {
            hash
        } else {
            String::new()
        })
    }

    /// What `git config --list --show-scope -z` says in `ws`, every scope and included file;
    /// refused when git cannot say it whole.
    async fn config_listing(&self, ws: &Path) -> Result<Vec<u8>, Refusal> {
        let args = [READ_ONLY, "config", "--list", "--show-scope", "-z"];
        let ran = self.run(ws, &args, None, Keep::Head(CONFIG_OUTPUT)).await?;
        if !ran.status.success() || ran.clipped {
            return Err(config_refused());
        }
        Ok(ran.stdout)
    }

    /// [`repo_filter_overrides`] for `ws`'s repository, read afresh: refused when its config
    /// cannot be read whole, or names a filter they cannot switch off. A filter defined after
    /// this listing and before the read that uses it starts (the time one git process takes to
    /// start) is not seen; the next read lists the config again.
    async fn filters_off(&self, ws: &Path) -> Result<Vec<OsString>, Refusal> {
        let listing = self.config_listing(ws).await?;
        repo_filter_overrides(&listing).ok_or_else(config_refused)
    }

    /// The top of the work tree `ws` is in, as git reports it; refused for a relative path, a
    /// folder that is not in a work tree, a bare repository or a corrupt one.
    async fn top(&self, ws: &Path) -> Result<PathBuf, Refusal> {
        if !ws.is_absolute() {
            return Err(not_a_repository());
        }
        let ran = self
            .run(
                ws,
                &[READ_ONLY, "rev-parse", "--show-toplevel"],
                None,
                Keep::Head(PATHS_OUTPUT),
            )
            .await?;
        let mut out = ran.stdout;
        if out.last() == Some(&b'\n') {
            out.pop();
        }
        if !ran.status.success() || ran.clipped || out.is_empty() {
            return Err(not_a_repository());
        }
        Ok(PathBuf::from(OsStr::from_bytes(&out)))
    }

    /// Whether the index holds a submodule (a gitlink, mode 160000) in `ws`: `add` would run git
    /// inside it, under the submodule's own config. Reads the index only; refused with git's own
    /// words when git fails (a corrupt index, say), and when the listing is too long to read
    /// whole.
    async fn holds_a_submodule(&self, ws: &Path) -> Result<bool, Refusal> {
        let args = [READ_ONLY, "ls-files", "--stage", "-z", "--", HERE];
        let ran = self
            .run(ws, &args, None, Keep::Head(self.list_limit))
            .await?;
        if ran.clipped {
            return Err(refusal(Code::Unavailable, SUBMODULES_UNCHECKED));
        }
        if !ran.status.success() {
            return Err((Code::Unavailable, words(&ran)));
        }
        Ok(records(&ran.stdout)
            .iter()
            .any(|record| record.starts_with(b"160000 ")))
    }

    /// Whether a merge, rebase, cherry-pick or revert is under way in `ws`'s repository: a
    /// partial commit would fail then, after `add` had staged the conflict away.
    async fn under_way(&self, ws: &Path) -> Result<bool, Refusal> {
        let mut args = vec![READ_ONLY, "rev-parse"];
        for marker in UNDER_WAY {
            args.extend(["--git-path", marker]);
        }
        let ran = self.run(ws, &args, None, Keep::Head(PATHS_OUTPUT)).await?;
        if !ran.status.success() || ran.clipped {
            return Err(not_a_repository());
        }
        for line in ran.stdout.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            // Relative to the directory git ran in.
            let path = ws.join(OsStr::from_bytes(line));
            if tokio::fs::symlink_metadata(&path).await.is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The empty tree's id in `ws`'s object format.
    async fn empty_tree(&self, ws: &Path) -> Result<String, Refusal> {
        let args = [READ_ONLY, "hash-object", "-t", "tree", "/dev/null"];
        let ran = self.run(ws, &args, None, Keep::Head(WORDS_OUTPUT)).await?;
        let id = String::from_utf8_lossy(&ran.stdout).trim().to_owned();
        if !ran.status.success() || id.is_empty() {
            return Err((Code::Unavailable, words(&ran)));
        }
        Ok(id)
    }

    /// Runs `git -C dir <args>`, feeding `input` on stdin (null without), keeping of stdout what
    /// `keep` says and the last [`WORDS_OUTPUT`] bytes of stderr, which is read to the end. Past
    /// the time limit, git's process group is killed.
    async fn run<S: AsRef<OsStr>>(
        &self,
        dir: &Path,
        args: &[S],
        input: Option<&[u8]>,
        keep: Keep,
    ) -> Result<Ran, Refusal> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let inherited = match &self.environment {
            Some(environment) => environment.to_vec(),
            None => std::env::vars_os().collect(),
        };
        let mut command = Command::new("git");
        command.env_clear();
        for (key, value) in inherited {
            if !key.as_bytes().starts_with(b"GIT_") {
                command.env(key, value);
            }
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .args(["-c", "core.fsmonitor=false", "-C"])
            .arg(dir)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        // Git leads its own group, killed whole as `git` drops unless git was waited for first:
        // a call dropped or timed out takes the hooks git started with it.
        let mut git = GroupLeader::new(
            command
                .spawn()
                .map_err(|_| refusal(Code::Unavailable, NO_GIT))?,
        );
        let child = git.child();
        let (stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let work = async {
            let feed = async move {
                if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                    let _ = pipe.write_all(bytes).await;
                }
            };
            let stdout = async move {
                match keep {
                    Keep::Head(limit) => read_head(stdout, limit).await,
                    Keep::Tail => read_tail(stdout, WORDS_OUTPUT).await,
                }
            };
            let ((), (stdout, clipped), (stderr, _)) =
                tokio::join!(feed, stdout, read_tail(stderr, WORDS_OUTPUT));
            // Waited for, git is reaped: its group is no longer signalled.
            let status = git.child().wait().await;
            (status, stdout, stderr, clipped)
        };
        // Dropped before git ended, `git` kills git and its hooks. Past the time limit, git is
        // asked to stop first (SIGTERM, to the whole group), so it takes its lockfiles away, and
        // is killed with the rest only if it has not stopped within `TERM_GRACE`.
        match timeout(self.within, work).await {
            Ok((Ok(status), stdout, stderr, clipped)) => Ok(Ran {
                status,
                stdout,
                stderr,
                clipped,
            }),
            Ok((Err(_), ..)) => Err(refusal(Code::Unavailable, NO_GIT)),
            Err(_) => {
                if git.term_group() {
                    // Waited for without reaping it, git keeps its group's id while the group is
                    // killed as `git` drops, straight after: a hook that ignored the TERM goes
                    // with it.
                    git.exited_within(TERM_GRACE).await;
                }
                Err(refusal(Code::Timeout, GIT_TIMED_OUT))
            }
        }
    }
}

/// Up to `limit` bytes from `pipe`, and whether there was more; the pipe is closed after, so a
/// writer still writing is cut off.
async fn read_head(pipe: Option<impl AsyncRead + Unpin>, limit: usize) -> (Vec<u8>, bool) {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        let wanted = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
        let _ = pipe.take(wanted).read_to_end(&mut bytes).await;
    }
    let clipped = bytes.len() > limit;
    bytes.truncate(limit);
    (bytes, clipped)
}

/// All of `pipe`, read to its end so the writer is never cut off, of which the last `limit` bytes
/// are kept (at most twice that is held at once); and whether any were thrown away.
async fn read_tail(pipe: Option<impl AsyncRead + Unpin>, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut dropped = false;
    if let Some(mut pipe) = pipe {
        let mut chunk = vec![0; 8 * 1024];
        while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
            kept.extend_from_slice(&chunk[..n]);
            if kept.len() > 2 * limit {
                kept.drain(..kept.len() - limit);
                dropped = true;
            }
        }
    }
    if kept.len() > limit {
        kept.drain(..kept.len() - limit);
        dropped = true;
    }
    (kept, dropped)
}

/// What git said on stderr, then stdout: its last [`GIT_WORDS`] characters, where a hook puts
/// its summary, behind `…` when the start was dropped.
fn words(ran: &Ran) -> String {
    let mut said = String::from_utf8_lossy(&ran.stderr).trim().to_owned();
    let out = String::from_utf8_lossy(&ran.stdout);
    let out = out.trim();
    if !out.is_empty() {
        if !said.is_empty() {
            said.push('\n');
        }
        said.push_str(out);
    }
    if said.is_empty() {
        return GIT_FAILED.to_owned();
    }
    let count = said.chars().count();
    if count <= GIT_WORDS {
        return said;
    }
    // A character the hub's own cut split in two reads as U+FFFD.
    let tail: String = said.chars().skip(count - (GIT_WORDS - 1)).collect();
    format!("…{}", tail.trim_start_matches(['\u{fffd}', ' ', '\n']))
}

/// The bytes `text` takes as a JSON string, quotes included.
fn json_len(text: &str) -> usize {
    2 + text.chars().map(escaped_len).sum::<usize>()
}

/// The bytes `c` takes inside a JSON string.
fn escaped_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    }
}

/// Where to cut `text` so it keeps at most [`DIFF_BYTES`] bytes, [`DIFF_LINES`] lines and `room`
/// bytes of JSON: its length when it fits.
fn clip_text(text: &str, room: usize) -> usize {
    let (mut lines, mut json) = (0, 2);
    for (at, c) in text.char_indices() {
        json += escaped_len(c);
        if at + c.len_utf8() > DIFF_BYTES || json > room {
            return at;
        }
        if c == '\n' {
            lines += 1;
            if lines == DIFF_LINES {
                return at + 1;
            }
        }
    }
    text.len()
}

/// Counts the lines of the untracked file `raw` under `top` from at most its first 1 MiB, and at
/// most `budget` bytes, which it spends: a NUL in its first 8 KiB means binary, and the file is
/// read no further. Only a regular file is read, never through a symlink, and nothing that could
/// block (a FIFO put there since git looked) holds it up. A file it cannot or does not read is
/// `(0, 0, false)`, as an empty one: the protocol has no "not counted".
async fn count_lines(top: &Path, raw: &[u8], budget: &mut u64) -> (u64, u64, bool) {
    let relative = Path::new(OsStr::from_bytes(raw));
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return (0, 0, false);
    }
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed();
    let Ok(file) = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(top.join(relative))
        .await
    else {
        return (0, 0, false);
    };
    if !file.metadata().await.is_ok_and(|meta| meta.is_file()) {
        return (0, 0, false);
    }
    let mut reader = file.take(UNTRACKED_READ.min(*budget));
    let mut chunk = vec![0; COUNT_CHUNK];
    let (mut read, mut lines, mut last) = (0, 0_u64, None);
    loop {
        // The first 8 KiB on their own, so a binary file is read no further.
        let want = if read < BINARY_SNIFF {
            BINARY_SNIFF - read
        } else {
            COUNT_CHUNK
        };
        let n = match reader.read(&mut chunk[..want]).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let piece = &chunk[..n];
        let sniffed = read < BINARY_SNIFF;
        read += n;
        *budget = budget.saturating_sub(n as u64);
        if sniffed && piece.contains(&0) {
            return (0, 0, true);
        }
        lines += piece.iter().fold(0, |n: u64, &b| n + u64::from(b == b'\n'));
        last = piece.last().copied();
    }
    if last.is_some_and(|b| b != b'\n') {
        lines += 1;
    }
    (lines, 0, false)
}

/// The NUL-ended records of `out`; a last record with no NUL after it was cut short, and is
/// dropped.
fn records(out: &[u8]) -> Vec<&[u8]> {
    let mut pieces: Vec<&[u8]> = out.split(|&b| b == 0).collect();
    pieces.pop();
    pieces
}

/// At most [`NAME_CHARS`] characters of a branch name, read as UTF-8.
fn name(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .take(NAME_CHARS)
        .collect()
}

/// The rest of `record` after its first `fields` space-separated fields: the path.
fn after_fields(record: &[u8], fields: usize) -> Option<&[u8]> {
    record.splitn(fields + 1, |&b| b == b' ').nth(fields)
}

/// Parses `git status --porcelain=v2 --branch -z`. A path is git's bytes, NULs apart, so no
/// name can be misread; a rename is listed by its new name.
fn parse_status(out: &[u8]) -> Status {
    let mut status = Status::default();
    let pieces = records(out);
    let mut at = 0;
    while at < pieces.len() {
        let record = pieces[at];
        at += 1;
        let mut orig_name = None;
        let (kind, rest) = (record.first(), record.get(2..).unwrap_or_default());
        let entry = match kind {
            Some(b'#') => {
                header(&mut status, rest);
                continue;
            }
            Some(b'1') => {
                let xy = rest.get(..2).unwrap_or_default();
                let file = match xy {
                    [b'D', _] | [_, b'D'] => FileStatus::Deleted,
                    [b'A', _] => FileStatus::Added,
                    [b'R' | b'C', _] => FileStatus::Renamed,
                    _ => FileStatus::Modified,
                };
                after_fields(record, 8).map(|path| (path, file))
            }
            Some(b'2') => {
                // The original name follows as a record of its own.
                let Some(orig) = pieces.get(at) else {
                    break;
                };
                at += 1;
                orig_name = Some(orig.to_vec());
                after_fields(record, 9).map(|path| (path, FileStatus::Renamed))
            }
            Some(b'u') => after_fields(record, 10).map(|path| (path, FileStatus::Unmerged)),
            Some(b'?') => Some((rest, FileStatus::Untracked)),
            _ => None,
        };
        if let Some((path, file)) = entry.filter(|(path, _)| !path.is_empty()) {
            status.entries.push(Entry {
                raw: path.to_vec(),
                orig: orig_name,
                status: file,
            });
        }
    }
    status
}

/// One `# branch.*` header of a status.
fn header(status: &mut Status, line: &[u8]) {
    let mut parts = line.splitn(2, |&b| b == b' ');
    let (Some(key), Some(value)) = (parts.next(), parts.next()) else {
        return;
    };
    match key {
        b"branch.oid" => status.unborn = value == b"(initial)",
        b"branch.head" if value != b"(detached)" => status.branch = Some(name(value)),
        b"branch.upstream" => status.upstream = Some(name(value)),
        b"branch.ab" => {
            let mut counts = value.split(|&b| b == b' ').map(|count| {
                std::str::from_utf8(count.get(1..).unwrap_or_default())
                    .ok()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_default()
            });
            status.ahead = counts.next().unwrap_or_default();
            status.behind = counts.next().unwrap_or_default();
        }
        _ => {}
    }
}

/// Parses `git diff --numstat -z`: `(added, deleted, binary)` by path, a binary file's counts
/// `-` read as 0, and a rename (an empty path, then the old and new names) kept by its new name.
fn parse_numstat(out: &[u8]) -> HashMap<Vec<u8>, (u64, u64, bool)> {
    let count = |field: &[u8]| {
        std::str::from_utf8(field)
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or_default()
    };
    let mut counts = HashMap::new();
    let pieces = records(out);
    let mut at = 0;
    while at < pieces.len() {
        let mut fields = pieces[at].splitn(3, |&b| b == b'\t');
        at += 1;
        let (Some(add), Some(del), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            let Some(new) = pieces.get(at + 1) else {
                break;
            };
            at += 2;
            *new
        } else {
            path
        };
        let binary = add == b"-" && del == b"-";
        counts.insert(path.to_vec(), (count(add), count(del), binary));
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use octet_core::remote::protocol::{MAX_MESSAGE, changes_frame};
    use octet_testkit::TempDir;
    use rustix::process::{Pid, Signal, kill_process_group};
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::OnceLock;
    use std::time::Instant;

    /// An empty home that no test writes to: the git these tests run, the hub's and the desk's,
    /// reads no global config of the machine's user.
    fn no_ones_home() -> &'static Path {
        static HOME: OnceLock<PathBuf> = OnceLock::new();
        HOME.get_or_init(|| {
            let home = std::env::temp_dir().join("octet-git-empty-home");
            std::fs::create_dir_all(&home).expect("an empty home");
            home
        })
    }

    /// The test's own environment with `home` as its home, and its XDG config inside it.
    fn at_home(home: &Path) -> Vec<(OsString, OsString)> {
        let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(key, _)| key != "HOME" && key != "XDG_CONFIG_HOME")
            .collect();
        environment.push(("HOME".into(), home.into()));
        environment.push(("XDG_CONFIG_HOME".into(), home.join(".config").into()));
        environment
    }

    /// `git` as the hub runs it, with [`no_ones_home`] for its home.
    fn isolated(git: Git) -> Git {
        Git {
            environment: Some(Arc::new(at_home(no_ones_home()))),
            ..git
        }
    }

    /// The desk's git, with [`no_ones_home`] for its home and no global or system config.
    fn desk_git(dir: &Path) -> std::process::Command {
        let mut command = std::process::Command::new("git");
        command
            .arg("-C")
            .arg(dir)
            .env("HOME", no_ones_home())
            .env("XDG_CONFIG_HOME", no_ones_home().join(".config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        command
    }

    /// Runs git in `dir` as a person at the desk would, with an identity of its own.
    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = desk_git(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A fresh repository whose own config names who commits, so the hub's git needs nothing
    /// from the machine.
    fn repo(name: &str) -> TempDir {
        let dir = TempDir::new(name);
        std::fs::create_dir_all(dir.path()).expect("repo directory");
        git_in(dir.path(), &["init", "-q"]);
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git_in(dir.path(), &["config", key, value]);
        }
        dir
    }

    /// A repository with one commit of `tracked.txt`.
    fn committed(name: &str) -> TempDir {
        let dir = repo(name);
        std::fs::write(dir.path().join("tracked.txt"), "one\ntwo\n").expect("write");
        git_in(dir.path(), &["add", "-A"]);
        git_in(dir.path(), &["commit", "-q", "-m", "First"]);
        dir
    }

    /// Writes the hook `name` of the repository at `dir`, a shell script running `body`.
    fn hook(dir: &Path, name: &str, body: &str) {
        let path = dir.join(".git/hooks").join(name);
        std::fs::create_dir_all(path.parent().expect("hooks")).expect("hooks directory");
        script(&path, body);
    }

    /// Writes the shell script `path` running `body` with [`octet_testkit::write_script`],
    /// which runs it once first: git's first run of a newly written program could otherwise
    /// wait past a test's limit for macOS to check it, or fail on Linux as "Text file busy".
    fn script(path: &Path, body: &str) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            panic!("a script path: {}", path.display());
        };
        octet_testkit::write_script(dir, name, body);
    }

    /// Commits with the session's turn clear throughout.
    async fn commit(git: &Git, ws: &Path, message: &str) -> Result<String, Refusal> {
        let (_clear, turn) = watch::channel(true);
        git.commit(ws, message, &turn).await.result
    }

    /// A program the repository's config could name: it leaves a mark in `marks`, then does
    /// what a harmless one would (`cat` its file, or for fsmonitor, say nothing is known).
    fn marker(bin: &Path, marks: &Path, name: &str) -> String {
        std::fs::create_dir_all(marks).expect("marks");
        std::fs::create_dir_all(bin).expect("bin");
        let script = bin.join(format!("{name}.sh"));
        let body = format!(
            "#!/bin/sh\ntouch '{}/{name}-'$$\n[ -f \"$1\" ] && cat \"$1\"\nexit 0\n",
            marks.display()
        );
        std::fs::write(&script, body).expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        script.to_str().expect("a UTF-8 temp path").to_owned()
    }

    fn marks_left(marks: &Path) -> Vec<String> {
        std::fs::read_dir(marks)
            .expect("marks")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn paths(changes: &Changes) -> Vec<&str> {
        changes.info.files.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn porcelain_v2_parses_with_nuls_in_mind() {
        let text = b"# branch.oid 0123abcd\0# branch.head feat/x\0\
            # branch.upstream origin/feat/x\0# branch.ab +2 -1\0\
            1 .M N... 100644 100644 100644 aaaa aaaa src/a b.rs\0\
            1 A. N... 000000 100644 100644 0000 bbbb new\nline.txt\0\
            2 R. N... 100644 100644 100644 cccc cccc R100 to me.txt\0from me.txt\0\
            1 .D N... 100644 100644 000000 dddd dddd gone.txt\0\
            u UU N... 100644 100644 100644 100644 e e e conflict.rs\0\
            ? -rf --no-preserve-root\0! ignored.log\0";
        let status = parse_status(text);
        assert_eq!(status.branch.as_deref(), Some("feat/x"));
        assert_eq!(status.upstream.as_deref(), Some("origin/feat/x"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        assert!(!status.unborn);
        let entries: Vec<(&[u8], FileStatus)> = status
            .entries
            .iter()
            .map(|e| (e.raw.as_slice(), e.status))
            .collect();
        assert_eq!(
            entries,
            [
                (&b"src/a b.rs"[..], FileStatus::Modified),
                (&b"new\nline.txt"[..], FileStatus::Added),
                (&b"to me.txt"[..], FileStatus::Renamed),
                (&b"gone.txt"[..], FileStatus::Deleted),
                (&b"conflict.rs"[..], FileStatus::Unmerged),
                (&b"-rf --no-preserve-root"[..], FileStatus::Untracked),
            ]
        );

        assert_eq!(status.entries[2].orig.as_deref(), Some(&b"from me.txt"[..]));
        assert_eq!(status.entries[0].orig, None);
        let fresh = parse_status(b"# branch.oid (initial)\0# branch.head (detached)\0");
        assert!(fresh.unborn);
        assert_eq!(fresh.branch, None);
        assert_eq!(fresh.upstream, None);
        assert!(fresh.entries.is_empty());
        // A record cut short (output past its limit) is dropped, not misread.
        let cut = parse_status(b"1 .M N... 100644 100644 100644 aaaa aaaa ok.rs\0\x31 .M N");
        assert_eq!(cut.entries.len(), 1);
    }

    #[test]
    fn numstat_parses_renames_and_binaries() {
        let counts =
            parse_numstat(b"3\t1\tsrc/a b.rs\0-\t-\timg.png\x005\t0\t\0from.txt\0to\tme.txt\0");
        assert_eq!(counts.get(&b"src/a b.rs"[..]), Some(&(3, 1, false)));
        assert_eq!(counts.get(&b"img.png"[..]), Some(&(0, 0, true)));
        assert_eq!(counts.get(&b"to\tme.txt"[..]), Some(&(5, 0, false)));
        assert_eq!(counts.len(), 3);
        assert!(parse_numstat(b"").is_empty());
        assert!(parse_numstat(b"garbage").is_empty());
    }

    #[tokio::test]
    async fn not_a_repository() {
        let git = isolated(Git::new());
        let plain = TempDir::new("octet-git-plain");
        std::fs::create_dir_all(plain.path()).expect("plain directory");
        let bare = TempDir::new("octet-git-bare");
        std::fs::create_dir_all(bare.path()).expect("bare directory");
        git_in(bare.path(), &["init", "-q", "--bare"]);
        let corrupt = TempDir::new("octet-git-corrupt");
        std::fs::create_dir_all(corrupt.path().join(".git")).expect("corrupt directory");
        std::fs::write(corrupt.path().join(".git/HEAD"), "garbage").expect("HEAD");
        let missing = TempDir::new("octet-git-missing");
        let file = TempDir::new("octet-git-file");
        std::fs::write(file.path(), "a file").expect("file");
        for ws in [
            plain.path(),
            bare.path(),
            corrupt.path(),
            missing.path(),
            file.path(),
            Path::new("relative/path"),
        ] {
            let refusal = git.changes(ws).await.expect_err("refused");
            assert_eq!(
                refusal,
                (Code::Unavailable, NOT_A_REPOSITORY.to_owned()),
                "{}",
                ws.display()
            );
            let refusal = commit(&git, ws, "Message").await.expect_err("refused");
            assert_eq!(refusal, (Code::Unavailable, NOT_A_REPOSITORY.to_owned()));
        }
        // Git is still there for the next caller.
        let fine = committed("octet-git-fine");
        assert!(git.changes(fine.path()).await.is_ok());
    }

    #[tokio::test]
    async fn hostile_names_round_trip() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-hostile");
        let ws = dir.path();
        let tracked = "-tracked \"q\" 'x'\n.txt";
        std::fs::write(ws.join(tracked), "base\n").expect("write");
        git_in(ws, &["add", "-A"]);
        git_in(ws, &["commit", "-q", "-m", "Hostile"]);
        std::fs::write(ws.join(tracked), "base\nhello tracked\n").expect("write");
        let untracked = [
            "new\nline.txt",
            "quote\"d 'name'.txt",
            "-rf",
            "--output=pwned",
            "ünïcødé ✓.txt",
            "..dots",
            "tab\there",
            "back\\slash",
            " leading space",
            "$(touch pwned)",
            ":(glob)*",
            "HEAD",
            "-",
        ];
        std::fs::create_dir_all(ws.join("dir")).expect("dir");
        let nested = "dir/..hidden";
        for (n, name) in untracked.iter().chain([&nested]).enumerate() {
            std::fs::write(ws.join(name), format!("hello {n}\n")).expect("write");
        }
        let changes = git.changes(ws).await.expect("changes");
        let listed = paths(&changes);
        for name in untracked.iter().chain([&nested]) {
            let file = changes
                .info
                .files
                .iter()
                .find(|f| f.path == *name)
                .unwrap_or_else(|| panic!("{name:?} not in {listed:?}"));
            assert_eq!(file.status, FileStatus::Untracked, "{name:?}");
            assert_eq!((file.add, file.del, file.binary), (1, 0, false), "{name:?}");
        }
        let file = changes.info.files.iter().find(|f| f.path == tracked);
        let file = file.unwrap_or_else(|| panic!("{tracked:?} not in {listed:?}"));
        assert_eq!(file.status, FileStatus::Modified);
        assert_eq!((file.add, file.del), (1, 0));
        // Each one's diff is its own file's, whatever its name says.
        for (n, name) in untracked.iter().chain([&nested]).enumerate() {
            let target = changes.listing.target(name).expect("listed");
            let diff = git.diff(&target).await.expect("diff");
            assert_eq!(diff.path, *name);
            assert!(
                diff.text.contains(&format!("+hello {n}\n")),
                "{name:?}: {}",
                diff.text
            );
            assert!(!diff.text.contains("+hello tracked"), "{name:?}");
        }
        let target = changes.listing.target(tracked).expect("listed");
        let diff = git.diff(&target).await.expect("diff");
        assert!(diff.text.contains("+hello tracked\n"), "{}", diff.text);
        assert!(!diff.text.contains("hello 0"), "{}", diff.text);
        // Nothing reached a shell or became an option.
        assert!(!ws.join("pwned").exists());
        assert_eq!(changes.info.files.len(), untracked.len() + 2);
    }

    #[tokio::test]
    async fn diffs_are_clipped_and_say_binary() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-diffs");
        let ws = dir.path();
        let long = (0..5000).fold(String::new(), |mut text, n| {
            let _ = writeln!(text, "line {n}");
            text
        });
        std::fs::write(ws.join("tracked.txt"), &long).expect("write");
        std::fs::write(ws.join("wide.txt"), "é".repeat(200_000)).expect("write");
        std::fs::write(ws.join("blob.bin"), b"\x00\x01\x02binary").expect("write");
        let changes = git.changes(ws).await.expect("changes");
        let tracked = changes.info.files.iter().find(|f| f.path == "tracked.txt");
        assert_eq!(tracked.map(|f| (f.add, f.del)), Some((5000, 2)));
        let blob = changes.info.files.iter().find(|f| f.path == "blob.bin");
        assert!(blob.is_some_and(|f| f.binary && f.add == 0));

        let diff = git
            .diff(&changes.listing.target("tracked.txt").expect("listed"))
            .await
            .expect("diff");
        assert!(diff.clipped);
        assert!(diff.text.lines().count() <= DIFF_LINES);
        assert!(diff.text.contains("+line 0\n"));
        let diff = git
            .diff(&changes.listing.target("wide.txt").expect("listed"))
            .await
            .expect("diff");
        assert!(diff.clipped);
        assert!(diff.text.len() <= DIFF_BYTES);
        assert!(!diff.text.ends_with('\u{fffd}'));
        let diff = git
            .diff(&changes.listing.target("blob.bin").expect("listed"))
            .await
            .expect("diff");
        assert!(diff.binary);
        assert!(!diff.clipped);

        // A diff whose file went since the listing is refused in git's words, and git goes on.
        std::fs::remove_file(ws.join("wide.txt")).expect("remove");
        let gone = git
            .diff(&changes.listing.target("wide.txt").expect("listed"))
            .await;
        assert!(gone.is_err());
        assert!(git.changes(ws).await.is_ok());
    }

    #[tokio::test]
    async fn a_repository_with_no_commit_lists_and_diffs_against_the_empty_tree() {
        let git = isolated(Git::new());
        let dir = repo("octet-git-unborn");
        let ws = dir.path();
        std::fs::write(ws.join("staged.txt"), "a\nb\n").expect("write");
        git_in(ws, &["add", "staged.txt"]);
        std::fs::write(ws.join("loose.txt"), "c\n").expect("write");
        let changes = git.changes(ws).await.expect("changes");
        let staged = changes.info.files.iter().find(|f| f.path == "staged.txt");
        assert_eq!(
            staged.map(|f| (f.status, f.add, f.del)),
            Some((FileStatus::Added, 2, 0))
        );
        assert!(changes.info.branch.is_some());
        let diff = git
            .diff(&changes.listing.target("staged.txt").expect("listed"))
            .await
            .expect("diff");
        assert!(diff.text.contains("+a\n+b\n"), "{}", diff.text);
        // A first commit works too.
        let hash = commit(&git, ws, "First").await.expect("committed");
        assert_eq!(hash, git_in(ws, &["rev-parse", "--short", "HEAD"]).trim());
    }

    #[tokio::test]
    async fn a_workspace_below_the_top_lists_and_commits_only_itself() {
        let git = isolated(Git::new());
        let dir = repo("octet-git-below");
        let top = dir.path();
        let ws = top.join("ws");
        std::fs::create_dir_all(top.join("other")).expect("other");
        std::fs::create_dir_all(&ws).expect("ws");
        for (path, text) in [
            (".bashrc", "dot\n"),
            ("other/o.txt", "o\n"),
            ("ws/keep.txt", "k\n"),
            ("ws/old.txt", "r\n"),
        ] {
            std::fs::write(top.join(path), text).expect("write");
        }
        git_in(top, &["add", "-A"]);
        git_in(top, &["commit", "-q", "-m", "First"]);
        std::fs::write(top.join(".bashrc"), "dot\nchanged\n").expect("write");
        std::fs::write(top.join("other/new.txt"), "x\n").expect("write");
        git_in(top, &["add", "other/new.txt"]);
        std::fs::write(ws.join("keep.txt"), "k\nw\n").expect("write");
        git_in(top, &["mv", "ws/old.txt", "ws/renamed.txt"]);
        std::fs::write(ws.join("new.txt"), "n\n").expect("write");

        let changes = git.changes(&ws).await.expect("changes");
        let mut listed = paths(&changes);
        listed.sort_unstable();
        assert_eq!(listed, ["ws/keep.txt", "ws/new.txt", "ws/renamed.txt"]);
        assert_eq!(changes.info.more, 0);
        for path in listed {
            let target = changes.listing.target(path).expect("listed");
            assert!(git.diff(&target).await.is_ok_and(|d| !d.text.is_empty()));
        }
        // A rename shows as one, from its old name.
        let target = changes.listing.target("ws/renamed.txt").expect("listed");
        let diff = git.diff(&target).await.expect("diff");
        assert!(
            diff.text.contains("rename from ws/old.txt"),
            "{}",
            diff.text
        );
        assert!(
            diff.text.contains("rename to ws/renamed.txt"),
            "{}",
            diff.text
        );

        commit(&git, &ws, "Only the workspace")
            .await
            .expect("committed");
        let committed = git_in(
            top,
            &["show", "--no-renames", "--name-only", "--format=", "HEAD"],
        );
        let mut committed: Vec<&str> = committed.lines().collect();
        committed.sort_unstable();
        assert_eq!(
            committed,
            ["ws/keep.txt", "ws/new.txt", "ws/old.txt", "ws/renamed.txt"]
        );
        // What was staged outside stays staged, and the rest of the top is untouched.
        assert_eq!(
            git_in(top, &["diff", "--cached", "--name-only"]).trim(),
            "other/new.txt"
        );
        assert_eq!(git_in(top, &["diff", "--name-only"]).trim(), ".bashrc");
        assert_eq!(
            commit(&git, &ws, "Again").await,
            Err((Code::Invalid, NOTHING_TO_COMMIT.to_owned()))
        );
    }

    #[tokio::test]
    async fn the_repository_runs_no_programs_of_its_own() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-programs");
        let ws = dir.path();
        let (bin, marks) = (
            TempDir::new("octet-git-bin"),
            TempDir::new("octet-git-marks"),
        );
        let textconv = marker(bin.path(), marks.path(), "textconv");
        let fsmonitor = marker(bin.path(), marks.path(), "fsmonitor");
        let external = marker(bin.path(), marks.path(), "external");
        std::fs::write(ws.join(".gitattributes"), "*.txt diff=evil\n").expect("attributes");
        git_in(ws, &["add", "-A"]);
        git_in(ws, &["commit", "-q", "-m", "Attributes"]);
        for (key, value) in [
            ("diff.evil.textconv", textconv.as_str()),
            ("diff.external", external.as_str()),
            ("core.fsmonitor", fsmonitor.as_str()),
        ] {
            git_in(ws, &["config", key, value]);
        }
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        std::fs::write(ws.join("loose.txt"), "loose\n").expect("write");
        let changes = git.changes(ws).await.expect("changes");
        for path in ["tracked.txt", "loose.txt"] {
            let target = changes.listing.target(path).expect("listed");
            let diff = git.diff(&target).await.expect("diff");
            assert!(diff.text.contains("@@"), "{path}: {}", diff.text);
        }
        commit(&git, ws, "No programs").await.expect("committed");
        assert_eq!(marks_left(marks.path()), Vec::<String>::new());
    }

    /// A filter program: it leaves a mark in `marks`, then passes what it is given through, as a
    /// clean filter does.
    fn filter_marker(bin: &Path, marks: &Path, name: &str) -> String {
        std::fs::create_dir_all(marks).expect("marks");
        let body = format!("touch '{}/{name}-'$$\ncat", marks.display());
        let path = octet_testkit::write_script(bin, &format!("{name}.sh"), &body);
        path.to_str().expect("a UTF-8 temp path").to_owned()
    }

    /// Git as the hub runs it, at home in `home`.
    fn at_home_in(home: &Path) -> Git {
        Git {
            environment: Some(Arc::new(at_home(home))),
            ..Git::new()
        }
    }

    #[tokio::test]
    async fn the_repositorys_own_filters_never_run_and_the_users_still_do() {
        let dir = committed("octet-git-filters");
        let ws = dir.path();
        let (bin, marks, home) = (
            TempDir::new("octet-git-filter-bin"),
            TempDir::new("octet-git-filter-marks"),
            TempDir::new("octet-git-filter-home"),
        );
        let names = [
            "local", "required", "process", "included", "worktree", "mine",
        ];
        // The files and the attributes are committed before any filter is defined, so the
        // desk's git runs none of them.
        let attributes = names.iter().fold(String::new(), |mut all, n| {
            let _ = writeln!(all, "*.{n} filter={n}");
            all
        });
        std::fs::write(ws.join(".gitattributes"), attributes).expect("attributes");
        for name in names {
            std::fs::write(ws.join(format!("file.{name}")), "one\n").expect("write");
        }
        git_in(ws, &["add", "-A"]);
        git_in(ws, &["commit", "-q", "-m", "Filtered files"]);
        let program = |name: &str| filter_marker(bin.path(), marks.path(), name);
        // The repository's own: in its config (one of them required, one a process filter), in
        // a file its config includes, and in its worktree config.
        git_in(ws, &["config", "filter.local.clean", &program("local")]);
        git_in(
            ws,
            &["config", "filter.required.clean", &program("required")],
        );
        git_in(ws, &["config", "filter.required.required", "true"]);
        git_in(
            ws,
            &["config", "filter.process.process", &program("process")],
        );
        let included = ws.join(".git/more.cfg");
        let section = format!("[filter \"included\"]\n\tclean = {}\n", program("included"));
        std::fs::write(&included, section).expect("included config");
        let included = included.to_str().expect("a UTF-8 temp path");
        git_in(ws, &["config", "include.path", included]);
        git_in(ws, &["config", "extensions.worktreeConfig", "true"]);
        let worktree = program("worktree");
        git_in(
            ws,
            &["config", "--worktree", "filter.worktree.clean", &worktree],
        );
        // The user's own, in their global config.
        std::fs::create_dir_all(home.path()).expect("home");
        let mine = format!("[filter \"mine\"]\n\tclean = {}\n", program("mine"));
        std::fs::write(home.path().join(".gitconfig"), mine).expect("global config");
        let git = at_home_in(home.path());
        for name in names {
            std::fs::write(ws.join(format!("file.{name}")), "one\ntwo\n").expect("write");
            std::fs::write(ws.join(format!("new.{name}")), "new\n").expect("write");
        }
        let changes = git.changes(ws).await;
        let mut diffs = Vec::new();
        if let Ok(changes) = &changes {
            for name in names {
                for path in [format!("file.{name}"), format!("new.{name}")] {
                    let target = changes.listing.target(&path).expect("listed");
                    diffs.push((path, git.diff(&target).await));
                }
            }
        }
        let mut left = marks_left(marks.path());
        left.retain(|mark| !mark.starts_with("mine-"));
        assert_eq!(
            left,
            Vec::<String>::new(),
            "the repository's own filters ran"
        );
        assert!(
            marks_left(marks.path())
                .iter()
                .any(|m| m.starts_with("mine-")),
            "the user's own filter did not run"
        );
        let changes = changes.expect("changes");
        let counted = counted(&changes);
        for name in names {
            let file = format!("file.{name}");
            assert!(
                counted.contains(&(file.as_str(), 1, 0, false)),
                "{name}: {counted:?}"
            );
        }
        for (path, diff) in diffs {
            let diff = diff.expect("diff");
            assert!(diff.text.contains("@@"), "{path}: {}", diff.text);
        }
    }

    #[tokio::test]
    async fn a_repository_filter_that_cannot_be_switched_off_refuses_the_reads() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-unswitchable");
        let ws = dir.path();
        let (bin, marks) = (
            TempDir::new("octet-git-unswitchable-bin"),
            TempDir::new("octet-git-unswitchable-marks"),
        );
        std::fs::write(ws.join(".gitattributes"), "*.txt filter=x=y\n").expect("attributes");
        git_in(ws, &["add", "-A"]);
        git_in(ws, &["commit", "-q", "-m", "Attributes"]);
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        let changes = git.changes(ws).await.expect("changes");
        let target = changes.listing.target("tracked.txt").expect("listed");
        // A name with `=` in it, which `-c` cannot carry: a filter the hub cannot switch off,
        // defined after the listing.
        let program = filter_marker(bin.path(), marks.path(), "unswitchable");
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(ws.join(".git/config"))
            .expect("config");
        std::io::Write::write_all(
            &mut config,
            format!("[filter \"x=y\"]\n\tclean = {program}\n").as_bytes(),
        )
        .expect("append");
        let refused = (Code::Unavailable, REPO_CONFIG_REFUSED.to_owned());
        assert_eq!(git.diff(&target).await.err(), Some(refused.clone()));
        assert_eq!(git.changes(ws).await.err(), Some(refused));
        assert_eq!(marks_left(marks.path()), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_commit_is_refused_when_the_repositorys_own_config_names_a_program() {
        let git = isolated(Git::new());
        let (bin, marks) = (
            TempDir::new("octet-git-named-bin"),
            TempDir::new("octet-git-named-marks"),
        );
        let program = filter_marker(bin.path(), marks.path(), "named");
        let program = program.as_str();
        let cases = [
            ("filter.x.clean", "--local"),
            ("filter.x.smudge", "--local"),
            ("filter.x.process", "--local"),
            ("filter.x.clean", "--worktree"),
            ("core.hooksPath", "--local"),
            ("core.hooksPath", "--worktree"),
            ("core.hooksPath", "--include"),
            ("gpg.program", "--local"),
            ("gpg.openpgp.program", "--local"),
            ("gpg.ssh.program", "--local"),
            ("gpg.x509.program", "--local"),
            ("gpg.ssh.defaultKeyCommand", "--local"),
            ("gc.recentObjectsHook", "--local"),
            ("hook.lint.command", "--local"),
            ("hook.lint.event", "--local"),
        ];
        for (key, scope) in cases {
            let dir = committed("octet-git-named");
            let ws = dir.path();
            std::fs::write(ws.join(".gitattributes"), "*.txt filter=x\n").expect("attributes");
            git_in(ws, &["add", "-A"]);
            git_in(ws, &["commit", "-q", "-m", "Attributes"]);
            match scope {
                "--worktree" => {
                    git_in(ws, &["config", "extensions.worktreeConfig", "true"]);
                    git_in(ws, &["config", "--worktree", key, program]);
                }
                "--include" => {
                    let included = ws.join(".git/more.cfg");
                    std::fs::write(&included, format!("[core]\n\thooksPath = {program}\n"))
                        .expect("included config");
                    let included = included.to_str().expect("a UTF-8 temp path");
                    git_in(ws, &["config", "include.path", included]);
                }
                _ => {
                    git_in(ws, &["config", key, program]);
                }
            }
            std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
            std::fs::write(ws.join("new.txt"), "new\n").expect("write");
            let (_clear, turn) = watch::channel(true);
            let done = git.commit(ws, "Refused", &turn).await;
            assert_eq!(
                done,
                Commit {
                    result: Err((Code::NotAllowed, COMMIT_AT_THE_DESK.to_owned())),
                    added: false,
                },
                "{key} {scope}"
            );
            assert_eq!(git_in(ws, &["diff", "--cached", "--name-only"]), "");
            assert_eq!(git_in(ws, &["rev-list", "--count", "HEAD"]).trim(), "2");
        }
        assert_eq!(marks_left(marks.path()), Vec::<String>::new());
    }

    /// Writes 1,000 loose objects into the repository at `ws`, two or more of them in
    /// `objects/17`, which `gc.auto = 1` counts as too many.
    fn loose_objects(ws: &Path) {
        let blobs = TempDir::new("octet-git-blobs");
        std::fs::create_dir_all(blobs.path()).expect("blobs");
        let mut paths = String::new();
        for n in 0..1000 {
            let path = blobs.path().join(format!("blob{n}"));
            std::fs::write(&path, format!("loose object {n}\n")).expect("blob");
            let _ = writeln!(paths, "{}", path.display());
        }
        let mut hashing = desk_git(ws)
            .args(["hash-object", "-w", "--stdin-paths"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("git runs");
        std::io::Write::write_all(&mut hashing.stdin.take().expect("stdin"), paths.as_bytes())
            .expect("paths");
        assert!(hashing.wait().expect("git ends").success());
        let bucket = std::fs::read_dir(ws.join(".git/objects/17")).expect("objects/17");
        assert!(bucket.count() >= 2, "too few loose objects for gc.auto");
    }

    /// Waits a moment for a program that may have been started in the background, then lists
    /// the marks left.
    async fn marks_after_a_moment(marks: &Path) -> Vec<String> {
        tokio::time::sleep(Duration::from_secs(2)).await;
        marks_left(marks)
    }

    #[tokio::test]
    async fn a_phone_commit_starts_no_maintenance_the_repository_asks_for() {
        let git = isolated(Git::new());
        let (bin, marks) = (
            TempDir::new("octet-git-maintenance-bin"),
            TempDir::new("octet-git-maintenance-marks"),
        );
        let program = filter_marker(bin.path(), marks.path(), "maintenance");
        // A repository whose own config asks for automatic maintenance at once, with a hook git
        // runs before an automatic gc, which the hub leaves to `.git/hooks` as at the desk: it
        // runs only if the commit started a gc.
        let dir = committed("octet-git-maintenance");
        let ws = dir.path();
        loose_objects(ws);
        for (key, value) in [
            ("gc.auto", "1"),
            ("gc.autoDetach", "false"),
            ("maintenance.autoDetach", "false"),
        ] {
            git_in(ws, &["config", key, value]);
        }
        hook(ws, "pre-auto-gc", &format!("{program} </dev/null"));
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        commit(&git, ws, "No maintenance").await.expect("committed");
        assert_eq!(
            marks_after_a_moment(marks.path()).await,
            Vec::<String>::new()
        );

        // The program a gc runs from the repository's own config is refused outright.
        let dir = committed("octet-git-recent-objects");
        let ws = dir.path();
        loose_objects(ws);
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(ws.join(".git/config"))
            .expect("config");
        let gc = format!(
            "[gc]\n\tauto = 1\n\tpruneExpire = 1.second.ago\n\trecentObjectsHook = {program}\n"
        );
        std::io::Write::write_all(&mut config, gc.as_bytes()).expect("append");
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        assert_eq!(
            commit(&git, ws, "Refused").await,
            Err((Code::NotAllowed, COMMIT_AT_THE_DESK.to_owned()))
        );
        assert_eq!(
            marks_after_a_moment(marks.path()).await,
            Vec::<String>::new()
        );
    }

    /// Adds a repository of one commit as the submodule `at` of the repository at `top`, and
    /// commits it there; the submodule's own repository is the one given back.
    fn with_submodule(top: &Path, at: &str) -> TempDir {
        let sub = committed("octet-git-submodule");
        let from = sub.path().to_str().expect("a UTF-8 temp path");
        let add = [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            from,
            at,
        ];
        git_in(top, &add);
        git_in(top, &["commit", "-q", "-m", "Submodule"]);
        sub
    }

    /// Changes `path` to `text` of the same length, dated long ago: git can tell it changed only
    /// by reading it, and so runs its clean filter.
    fn changed_in_place(path: &Path, text: &str) {
        std::fs::write(path, text).expect("write");
        let file = std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open");
        let long_ago = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        file.set_modified(long_ago).expect("mtime");
    }

    #[tokio::test]
    async fn reads_never_run_git_inside_a_submodule() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-with-submodule");
        let ws = dir.path();
        let _sub = with_submodule(ws, "sub");
        let (bin, marks) = (
            TempDir::new("octet-git-submodule-bin"),
            TempDir::new("octet-git-submodule-marks"),
        );
        let inside = ws.join("sub");
        // The submodule's HEAD moves, at the desk, before any filter is planted.
        std::fs::write(inside.join("more.txt"), "more\n").expect("write");
        git_in(&inside, &["add", "-A"]);
        git_in(&inside, &["commit", "-q", "-m", "Moved"]);
        // A filter in the submodule's own config, named by its attributes, and a file in it
        // that git can see changed only by reading it; and the repository asking for
        // submodule diffs in full.
        let program = filter_marker(bin.path(), marks.path(), "submodule");
        git_in(&inside, &["config", "filter.sub.clean", &program]);
        std::fs::write(inside.join(".gitattributes"), "* filter=sub\n").expect("attributes");
        changed_in_place(&inside.join("tracked.txt"), "eno\ntwo\n");
        git_in(ws, &["config", "diff.submodule", "diff"]);
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        let read = async || {
            let changes = git.changes(ws).await.expect("changes");
            let listed = paths(&changes).iter().map(|p| (*p).to_owned()).collect();
            let target = changes
                .listing
                .target("sub")
                .expect("the moved submodule is listed");
            let diff = git.diff(&target).await.expect("diff");
            (listed, diff.text)
        };
        let (mut listed, text): (Vec<String>, String) = read().await;
        assert_eq!(marks_left(marks.path()), Vec::<String>::new());
        listed.sort_unstable();
        assert_eq!(listed, ["sub", "tracked.txt"]);
        assert!(text.contains("Subproject commit"), "{text}");

        // The submodule's gitfile pointed at another repository, whose own config names a
        // filter. Its HEAD is a commit of its own: a repository made as the submodule's was, in
        // the same second, would have the very commit the top recorded, and show no change.
        let other = committed("octet-git-other");
        std::fs::write(other.path().join("other.txt"), "other\n").expect("write");
        git_in(other.path(), &["add", "-A"]);
        git_in(other.path(), &["commit", "-q", "-m", "Elsewhere"]);
        let elsewhere = filter_marker(bin.path(), marks.path(), "elsewhere");
        git_in(other.path(), &["config", "filter.sub.clean", &elsewhere]);
        let gitdir = format!("gitdir: {}\n", other.path().join(".git").display());
        std::fs::write(inside.join(".git"), gitdir).expect("gitfile");
        changed_in_place(&inside.join("tracked.txt"), "ene\ntwo\n");
        let (listed, _) = read().await;
        assert!(listed.contains(&"sub".to_owned()), "{listed:?}");
        assert_eq!(marks_left(marks.path()), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_commit_is_refused_when_the_workspace_holds_a_submodule() {
        let git = isolated(Git::new());
        // A submodule in the workspace: refused before anything is staged.
        let dir = committed("octet-git-commit-submodule");
        let ws = dir.path();
        let _sub = with_submodule(ws, "sub");
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        let (_clear, turn) = watch::channel(true);
        assert_eq!(
            git.commit(ws, "Refused", &turn).await,
            Commit {
                result: Err((Code::NotAllowed, SUBMODULES_AT_THE_DESK.to_owned())),
                added: false,
            }
        );
        assert_eq!(git_in(ws, &["diff", "--cached", "--name-only"]), "");
        // In a workspace below the top, a submodule inside it refuses the commit, and one
        // outside it does not.
        let dir = committed("octet-git-commit-below");
        let top = dir.path();
        std::fs::create_dir_all(top.join("ws")).expect("ws");
        std::fs::write(top.join("ws/a.txt"), "a\n").expect("write");
        git_in(top, &["add", "-A"]);
        git_in(top, &["commit", "-q", "-m", "Workspace"]);
        let _outside = with_submodule(top, "outside");
        std::fs::write(top.join("ws/a.txt"), "a\nb\n").expect("write");
        commit(&git, &top.join("ws"), "Mine")
            .await
            .expect("committed");
        let _inside = with_submodule(top, "ws/inside");
        std::fs::write(top.join("ws/a.txt"), "a\nb\nc\n").expect("write");
        assert_eq!(
            commit(&git, &top.join("ws"), "Refused").await,
            Err((Code::NotAllowed, SUBMODULES_AT_THE_DESK.to_owned()))
        );
    }

    #[tokio::test]
    async fn the_users_own_hooks_folder_and_filters_still_commit() {
        let dir = committed("octet-git-users-own");
        let ws = dir.path();
        let (bin, marks, home) = (
            TempDir::new("octet-git-users-own-bin"),
            TempDir::new("octet-git-users-own-marks"),
            TempDir::new("octet-git-users-own-home"),
        );
        std::fs::write(ws.join(".gitattributes"), "*.txt filter=mine\n").expect("attributes");
        git_in(ws, &["add", "-A"]);
        git_in(ws, &["commit", "-q", "-m", "Attributes"]);
        let filter = filter_marker(bin.path(), marks.path(), "mine");
        let hooks = home.path().join("hooks");
        script(
            &hooks.join("pre-commit"),
            &format!("touch '{}/hook-'$$", marks.path().display()),
        );
        let global = format!(
            "[filter \"mine\"]\n\tclean = {filter}\n[core]\n\thooksPath = {}\n",
            hooks.display()
        );
        std::fs::write(home.path().join(".gitconfig"), global).expect("global config");
        let git = at_home_in(home.path());
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        commit(&git, ws, "Mine").await.expect("committed");
        let left = marks_left(marks.path());
        for mark in ["mine-", "hook-"] {
            assert!(left.iter().any(|m| m.starts_with(mark)), "{mark}: {left:?}");
        }
    }

    #[test]
    fn repository_filters_are_switched_off_by_name() {
        let listing = |entries: &[(&str, &str)]| -> Vec<u8> {
            let mut out = Vec::new();
            for (scope, entry) in entries {
                out.extend_from_slice(scope.as_bytes());
                out.push(0);
                out.extend_from_slice(entry.as_bytes());
                out.push(0);
            }
            out
        };
        let shown = |overrides: Option<Vec<OsString>>| -> Option<Vec<String>> {
            overrides.map(|o| o.iter().map(|a| a.to_string_lossy().into_owned()).collect())
        };
        let off = |name: &str| -> Vec<String> {
            ["clean=", "smudge=", "process=", "required=false"]
                .iter()
                .flat_map(|var| ["-c".to_owned(), format!("filter.{name}.{var}")])
                .collect()
        };
        // The user's own (global, system) and the command line's are left alone, and so is a
        // repository setting that names no program.
        let mine = listing(&[
            ("system", "filter.lfs.clean\ngit-lfs clean -- %f"),
            ("global", "filter.mine.process\nmine"),
            ("command", "filter.cmd.clean\ncat"),
            ("local", "filter.lfs.required\ntrue"),
            ("local", "core.bare\nfalse"),
            ("local", "filterx.y.clean\ncat"),
        ]);
        assert_eq!(shown(repo_filter_overrides(&mine)), Some(vec![]));
        // Each driver once, by its name as git spells it, dots and case kept.
        let repo = listing(&[
            ("local", "filter.x.clean\nevil"),
            ("local", "filter.x.smudge\nevil"),
            ("worktree", "filter.Up.Per.process\nevil"),
            ("local", "filter.lone.smudge\nevil"),
        ]);
        let want: Vec<String> = ["x", "Up.Per", "lone"]
            .iter()
            .flat_map(|n| off(n))
            .collect();
        assert_eq!(shown(repo_filter_overrides(&repo)), Some(want));
        // A name `-c` cannot carry, a listing cut short, and one git did not write are refused.
        for bad in [
            listing(&[("local", "filter.x=y.clean\nevil")]),
            b"local\0filter.x.clean\nevil".to_vec(),
            b"local\0filter.x.clean\nevil\0local\0".to_vec(),
            b"local\0filter.x.clean".to_vec(),
        ] {
            assert_eq!(repo_filter_overrides(&bad), None, "{bad:?}");
        }
        assert_eq!(shown(repo_filter_overrides(b"")), Some(vec![]));
    }

    #[tokio::test]
    async fn the_hubs_own_git_environment_never_reaches_git() {
        let dir = committed("octet-git-environment");
        let ws = dir.path();
        let elsewhere = committed("octet-git-elsewhere");
        let inherited = [
            ("GIT_CONFIG_PARAMETERS", "'user.name'='Evil'".to_owned()),
            ("GIT_AUTHOR_NAME", "Evil".to_owned()),
            ("GIT_COMMITTER_NAME", "Evil".to_owned()),
            (
                "GIT_DIR",
                elsewhere.path().join(".git").display().to_string(),
            ),
            ("GIT_INDEX_FILE", "/nonexistent/index".to_owned()),
        ];
        let git = Git::with_environment(
            at_home(no_ones_home())
                .into_iter()
                .chain(inherited.map(|(k, v)| (k.into(), v.into())))
                .collect(),
        );
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        let changes = git.changes(ws).await.expect("changes");
        assert_eq!(paths(&changes), ["new.txt"]);
        commit(&git, ws, "Mine").await.expect("committed");
        assert_eq!(
            git_in(ws, &["log", "-1", "--format=%an %cn"]).trim(),
            "Test Test"
        );
        assert_eq!(
            git_in(elsewhere.path(), &["rev-list", "--count", "HEAD"]).trim(),
            "1"
        );
    }

    #[tokio::test]
    async fn a_clipped_status_lists_what_it_has() {
        let git = isolated(Git::with_list_limit(2000));
        let dir = committed("octet-git-clipped");
        // About 13 bytes a file, over 128 KiB in all: more than a pipe holds, so git is still
        // writing when the hub stops reading, and is cut off.
        for n in 0..10_000 {
            std::fs::write(dir.path().join(format!("f{n:05}.txt")), "x\n").expect("write");
        }
        let changes = git.changes(dir.path()).await.expect("changes");
        let shown = changes.info.files.len();
        assert!(shown > 0 && shown < 10_000, "{shown}");
        assert!(changes.info.more >= 1);
        assert_eq!(changes.info.files[0].path, "f00000.txt");
    }

    #[tokio::test]
    async fn a_commit_stops_before_add_when_a_turn_starts() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-turn");
        let ws = dir.path();
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        let (clear, turn) = watch::channel(true);
        clear.send_replace(false);
        let commit = git.commit(ws, "Too late", &turn).await;
        assert_eq!(commit.result, Err((Code::TurnOpen, TURN_FIRST.to_owned())));
        assert!(!commit.added);
        assert_eq!(git_in(ws, &["diff", "--cached", "--name-only"]), "");
        // Once git has staged, a refusal says so.
        hook(ws, "pre-commit", "exit 1");
        clear.send_replace(true);
        let commit = git.commit(ws, "Refused", &turn).await;
        assert!(commit.result.is_err() && commit.added);
        let fresh = committed("octet-git-turn-clean");
        let commit = git.commit(fresh.path(), "Nothing", &turn).await;
        assert_eq!(
            (commit.result, commit.added),
            (Err((Code::Invalid, NOTHING_TO_COMMIT.to_owned())), false)
        );
    }

    /// Runs git in `dir` as the desk would, and says whether it succeeded.
    fn git_tries(dir: &Path, args: &[&str]) -> bool {
        desk_git(dir)
            .args(args)
            .output()
            .expect("git runs")
            .status
            .success()
    }

    #[tokio::test]
    async fn a_commit_during_a_merge_is_refused_before_add() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-merge");
        let ws = dir.path();
        let main = git_in(ws, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let main = main.trim();
        git_in(ws, &["checkout", "-q", "-b", "other"]);
        std::fs::write(ws.join("tracked.txt"), "theirs\n").expect("write");
        git_in(ws, &["commit", "-q", "-am", "Theirs"]);
        git_in(ws, &["checkout", "-q", main]);
        std::fs::write(ws.join("tracked.txt"), "ours\n").expect("write");
        git_in(ws, &["commit", "-q", "-am", "Ours"]);
        assert!(
            !git_tries(ws, &["merge", "-q", "other"]),
            "the merge conflicts"
        );
        std::fs::write(ws.join("loose.txt"), "loose\n").expect("write");
        let index = git_in(ws, &["ls-files", "--stage"]);
        assert!(index.contains(" 3\ttracked.txt"), "{index}");

        let commit = git.commit(ws, "Mid-merge", &watch::channel(true).1).await;
        assert_eq!(
            (commit.result, commit.added),
            (Err((Code::NotAllowed, MERGE_FIRST.to_owned())), false)
        );
        assert_eq!(git_in(ws, &["ls-files", "--stage"]), index);
        assert_eq!(git_in(ws, &["rev-list", "--count", "HEAD"]).trim(), "2");

        // A rebase or a cherry-pick under way is the same.
        git_in(ws, &["merge", "--abort"]);
        for marker in ["rebase-merge", "rebase-apply"] {
            std::fs::create_dir(ws.join(".git").join(marker)).expect("marker");
            assert_eq!(
                commit_now(&git, ws).await,
                Err((Code::NotAllowed, MERGE_FIRST.to_owned())),
                "{marker}"
            );
            std::fs::remove_dir(ws.join(".git").join(marker)).expect("unmark");
        }
        for marker in [
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "MERGE_HEAD",
        ] {
            let head = git_in(ws, &["rev-parse", "HEAD"]);
            std::fs::write(ws.join(".git").join(marker), head).expect("marker");
            assert_eq!(
                commit_now(&git, ws).await,
                Err((Code::NotAllowed, MERGE_FIRST.to_owned())),
                "{marker}"
            );
            std::fs::remove_file(ws.join(".git").join(marker)).expect("unmark");
        }
        assert_eq!(git_in(ws, &["diff", "--cached", "--name-only"]), "");
        assert!(commit_now(&git, ws).await.is_ok());
    }

    async fn commit_now(git: &Git, ws: &Path) -> Result<String, Refusal> {
        commit(git, ws, "Now").await
    }

    #[tokio::test]
    async fn a_dropped_call_takes_its_hooks_with_it() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-dropped");
        let ws = dir.path().to_owned();
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        let pid_file = dir.path().join(".git/hook.pid");
        hook(
            &ws,
            "pre-commit",
            &format!("echo $$ > '{}'\nsleep 30", pid_file.display()),
        );
        let call = tokio::spawn(async move { commit(&git, &ws, "Hangs").await });
        let began = Instant::now();
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|t| t.trim().parse::<i32>().ok())
            {
                break pid;
            }
            assert!(
                began.elapsed() < Duration::from_secs(5),
                "the hook never ran"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        call.abort();
        let _ = call.await;
        let alive = |pid: i32| {
            std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let began = Instant::now();
        while alive(pid) {
            assert!(
                began.elapsed() < Duration::from_secs(3),
                "the hook outlived its call"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    // Multi-threaded: the call makes progress while the test polls for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_child_forked_as_the_call_drops_dies_too() {
        // The hook is still forking when git's group is killed. On macOS a child mid-fork is not
        // yet in the group the kill goes to: the hook dies and the child lives on.
        let git = isolated(Git::new());
        let dir = committed("octet-git-dropped-forking");
        let ws = dir.path().to_owned();
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        let pid_file = dir.path().join(".git/hook.pid");
        hook(
            &ws,
            "pre-commit",
            &format!(
                "echo $$ > '{}'\ni=0; while [ $i -lt 100 ]; do sleep 30 & i=$((i+1)); done; wait",
                pid_file.display()
            ),
        );
        let call = tokio::spawn(async move { commit(&git, &ws, "Forks").await });
        let hook_pid = |text: String| text.strip_suffix('\n')?.parse::<i32>().ok();
        assert!(
            octet_testkit::wait_until(octet_testkit::QUICK, || {
                std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(hook_pid)
                    .is_some()
            }),
            "the hook never ran"
        );
        let pid = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(hook_pid)
            .and_then(Pid::from_raw)
            .expect("the hook's pid");
        // Git's group: the hook, alive until the call drops, is in it.
        let group = rustix::process::getpgid(Some(pid)).expect("the hook's group");
        call.abort();
        let _ = call.await;
        let gone = octet_testkit::wait_until(octet_testkit::QUICK, || {
            rustix::process::test_kill_process_group(group).is_err()
        });
        // A failed run leaves nothing behind.
        let _ = kill_process_group(group, Signal::KILL);
        assert!(gone, "a child forked as the call dropped outlived it");
    }

    #[tokio::test]
    async fn commit_refusals_and_hook_failure() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-commit");
        let ws = dir.path();
        assert_eq!(
            commit(&git, ws, "Nothing here").await,
            Err((Code::Invalid, NOTHING_TO_COMMIT.to_owned()))
        );

        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        hook(
            ws,
            "pre-commit",
            "echo \"lint failed: $(printf 'x%.0s' $(seq 1 3000))\" >&2\nexit 1",
        );
        let (code, words) = commit(&git, ws, "Add new")
            .await
            .expect_err("the hook refuses");
        assert_eq!(code, Code::NotAllowed);
        // The end of what git said, behind a mark that its start was dropped.
        assert!(
            words.starts_with("…xxx") && words.ends_with("xxx"),
            "{words}"
        );
        assert!(words.chars().count() <= GIT_WORDS, "{}", words.len());
        // The index stays as git left it: `add -A` ran.
        assert!(git_in(ws, &["diff", "--cached", "--name-only"]).contains("new.txt"));

        // A hook that hangs ends at the timeout.
        hook(ws, "pre-commit", "sleep 15");
        let quick = isolated(Git::with_timeout(Duration::from_secs(1)));
        let began = Instant::now();
        assert_eq!(
            commit(&quick, ws, "Add new").await,
            Err((Code::Timeout, GIT_TIMED_OUT.to_owned()))
        );
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
        // Git was asked to stop (SIGTERM) before it was killed, so it took its index lock away
        // with it: neither the next commit nor the desk's git finds one.
        assert!(!ws.join(".git/index.lock").exists(), "git left its lock");

        std::fs::remove_file(ws.join(".git/hooks/pre-commit")).expect("unhook");
        let message = "-m evil --amend\n\nThe body; $(touch pwned)\n";
        let hash = commit(&git, ws, message).await.expect("committed");
        assert_eq!(hash, git_in(ws, &["rev-parse", "--short", "HEAD"]).trim());
        assert_eq!(
            git_in(ws, &["log", "-1", "--format=%B"]).trim_end(),
            message.trim_end()
        );
        assert_eq!(git_in(ws, &["rev-list", "--count", "HEAD"]).trim(), "2");
        assert!(!ws.join("pwned").exists());
        assert_eq!(
            commit(&git, ws, "Again").await,
            Err((Code::Invalid, NOTHING_TO_COMMIT.to_owned()))
        );
    }

    #[tokio::test]
    async fn huge_change_is_capped() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-huge");
        let ws = dir.path();
        let vendor = ws.join("vendor");
        std::fs::create_dir_all(&vendor).expect("vendor");
        for n in 0..20_000 {
            std::fs::write(vendor.join(format!("f{n:05}.js")), "x\n").expect("write");
        }
        std::fs::write(ws.join("tracked.txt"), "changed\n").expect("write");
        let before = git.calls();
        let changes = git.changes(ws).await.expect("changes");
        // One rev-parse for the top, one config listing, one status and one numstat: none per
        // file.
        assert_eq!(git.calls() - before, 4);
        assert_eq!(changes.info.files.len(), FILES_LIMIT);
        assert_eq!(changes.info.more, 20_001 - FILES_LIMIT as u64);
        assert_eq!(changes.listing.files.len(), FILES_LIMIT);
        let frame = changes_frame(1, &changes.info).to_string();
        assert!(frame.len() < MAX_MESSAGE, "{}", frame.len());

        // Long names fill the frame before the count does.
        let dir = committed("octet-git-long-names");
        let ws = dir.path();
        let deep = ws.join("d".repeat(200));
        std::fs::create_dir_all(&deep).expect("deep");
        for n in 0..600 {
            std::fs::write(deep.join(format!("{n:03}{}", "\"".repeat(200))), "x\n").expect("write");
        }
        let changes = git.changes(ws).await.expect("changes");
        let shown = changes.info.files.len() as u64;
        assert!(shown < 600, "{shown}");
        assert_eq!(shown + changes.info.more, 600);
        let frame = changes_frame(1, &changes.info).to_string();
        assert!(frame.len() < MAX_MESSAGE, "{}", frame.len());
    }

    #[tokio::test]
    async fn a_commit_of_many_new_files_acks() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-many");
        let ws = dir.path();
        // Git says ` create mode 100644 <name>` of each file after it has moved HEAD: about
        // 38 KB here, more than the hub keeps of what git says.
        for n in 0..500 {
            let name = format!("a-rather-long-file-name-for-its-create-mode-line-{n:04}.txt");
            std::fs::write(ws.join(name), "x\n").expect("write");
        }
        let hash = commit(&git, ws, "Many").await.expect("committed");
        assert_eq!(hash, git_in(ws, &["rev-parse", "--short", "HEAD"]).trim());
        assert_eq!(git_in(ws, &["rev-list", "--count", "HEAD"]).trim(), "2");
        assert_eq!(git_in(ws, &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn a_hook_that_says_a_lot_still_commits() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-chatty");
        let ws = dir.path();
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        // About 100 KB, which git passes on to its stderr, then success.
        hook(
            ws,
            "pre-commit",
            "i=0\nwhile [ $i -lt 3000 ]; do echo \"lint: checked file number $i ok\"; i=$((i+1)); done\nexit 0",
        );
        let hash = commit(&git, ws, "Chatty").await.expect("committed");
        assert_eq!(hash, git_in(ws, &["rev-parse", "--short", "HEAD"]).trim());
        assert_eq!(git_in(ws, &["rev-list", "--count", "HEAD"]).trim(), "2");
    }

    #[tokio::test]
    async fn a_failing_hook_keeps_its_last_words() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-last-words");
        let ws = dir.path();
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        hook(
            ws,
            "pre-commit",
            "i=0\nwhile [ $i -lt 3000 ]; do echo \"lint: checked file number $i ok\"; i=$((i+1)); done\n\
             echo 'lint: 3 errors in src/app.rs' >&2\nexit 1",
        );
        let (code, words) = commit(&git, ws, "Refused")
            .await
            .expect_err("the hook refuses");
        assert_eq!(code, Code::NotAllowed);
        assert!(words.ends_with("lint: 3 errors in src/app.rs"), "{words}");
        assert!(words.starts_with('…'), "{words}");
        assert!(
            words.chars().count() <= GIT_WORDS,
            "{}",
            words.chars().count()
        );
        assert_eq!(git_in(ws, &["rev-list", "--count", "HEAD"]).trim(), "1");
    }

    #[tokio::test]
    async fn a_read_call_that_warns_a_lot_is_not_cut_off() {
        // A stand-in for git that warns past what the hub keeps on stderr, then answers.
        let bin = TempDir::new("octet-git-fake-bin");
        std::fs::create_dir_all(bin.path()).expect("bin");
        let fake = bin.path().join("git");
        script(
            &fake,
            "i=0\nwhile [ $i -lt 3000 ]; do \
             echo \"warning: could not open directory number $i\" >&2; i=$((i+1)); done\necho listed",
        );
        let git = Git::with_environment(vec![("PATH".into(), bin.path().into())]);
        let ws = TempDir::new("octet-git-fake-ws");
        std::fs::create_dir_all(ws.path()).expect("ws");
        let ran = git
            .run(
                ws.path(),
                &[READ_ONLY, "status"],
                None,
                Keep::Head(WORDS_OUTPUT),
            )
            .await
            .expect("ran");
        assert!(ran.status.success(), "{:?}", ran.status);
        assert_eq!(ran.stdout, b"listed\n");
        assert!(!ran.clipped);
        assert!(ran.stderr.len() <= WORDS_OUTPUT);
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(said.trim_end().ends_with("number 2999"), "{said}");
    }

    #[tokio::test]
    async fn a_relative_diff_setting_leaves_the_counts_alone() {
        let git = isolated(Git::new());
        let dir = repo("octet-git-relative");
        let top = dir.path();
        let ws = top.join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        std::fs::write(ws.join("a.txt"), "one\n").expect("write");
        git_in(top, &["add", "-A"]);
        git_in(top, &["commit", "-q", "-m", "First"]);
        // The user's own setting: numstat would name paths from the workspace, not the top.
        git_in(top, &["config", "diff.relative", "true"]);
        std::fs::write(ws.join("a.txt"), "one\ntwo\nthree\n").expect("write");
        let changes = git.changes(&ws).await.expect("changes");
        let counts: Vec<(&str, u64, u64)> = changes
            .info
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.add, f.del))
            .collect();
        assert_eq!(counts, [("ws/a.txt", 2, 0)]);
    }

    #[tokio::test]
    async fn a_status_that_fails_in_a_repository_says_what_git_said() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-bad-index");
        let ws = dir.path();
        std::fs::write(ws.join("new.txt"), "new\n").expect("write");
        std::fs::write(ws.join(".git/index"), "not an index").expect("index");
        let (code, words) = git.changes(ws).await.expect_err("refused");
        assert_eq!(code, Code::Unavailable);
        assert!(words.contains("index"), "{words}");
        assert_ne!(words, NOT_A_REPOSITORY);
        let (code, words) = commit(&git, ws, "Message").await.expect_err("refused");
        assert_eq!(code, Code::Unavailable);
        assert!(words.contains("index"), "{words}");
    }

    #[tokio::test]
    async fn a_huge_change_of_tracked_files_costs_one_numstat() {
        let git = isolated(Git::new());
        let dir = committed("octet-git-huge-tracked");
        let ws = dir.path();
        let vendor = ws.join("vendor");
        std::fs::create_dir_all(&vendor).expect("vendor");
        // Four listings' worth: the listing is cut short, and git still runs once, not per
        // file. Git's own work grows with the change (per file it opens it twice, maps it,
        // hashes it and diffs it): 20,000 files took it 2 s alone on a Mac, and past its 10 s
        // limit with a few such tests at once.
        let changed = 4 * FILES_LIMIT;
        for n in 0..changed {
            std::fs::write(vendor.join(format!("f{n:05}.js")), "x\n").expect("write");
        }
        git_in(ws, &["add", "-A"]);
        git_in(ws, &["commit", "-q", "-m", "Vendor"]);
        // A vendored update: every tracked file changed, which numstat diffs one by one.
        for n in 0..changed {
            std::fs::write(vendor.join(format!("f{n:05}.js")), "y\ny\n").expect("write");
        }
        let before = git.calls();
        let began = Instant::now();
        let changes = git.changes(ws).await.expect("changes");
        assert!(began.elapsed() < GIT_WITHIN, "{:?}", began.elapsed());
        assert_eq!(git.calls() - before, 4);
        assert_eq!(changes.info.files.len(), FILES_LIMIT);
        assert_eq!(changes.info.more, (changed - FILES_LIMIT) as u64);
        assert!(
            changes
                .info
                .files
                .iter()
                .all(|f| (f.add, f.del, f.status) == (2, 1, FileStatus::Modified)),
            "{:?}",
            changes.info.files.first()
        );
        let frame = changes_frame(1, &changes.info).to_string();
        assert!(frame.len() < MAX_MESSAGE, "{}", frame.len());
    }

    #[tokio::test]
    async fn a_commit_during_a_merge_is_refused_below_the_top_too() {
        let git = isolated(Git::new());
        let dir = repo("octet-git-merge-below");
        let top = dir.path();
        let ws = top.join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        std::fs::write(ws.join("a.txt"), "one\n").expect("write");
        git_in(top, &["add", "-A"]);
        git_in(top, &["commit", "-q", "-m", "First"]);
        std::fs::write(ws.join("a.txt"), "two\n").expect("write");
        let head = git_in(top, &["rev-parse", "HEAD"]);
        std::fs::write(top.join(".git/MERGE_HEAD"), head).expect("marker");
        let commit = git.commit(&ws, "Mid-merge", &watch::channel(true).1).await;
        assert_eq!(
            (commit.result, commit.added),
            (Err((Code::NotAllowed, MERGE_FIRST.to_owned())), false)
        );
        assert_eq!(git_in(top, &["diff", "--cached", "--name-only"]), "");
        std::fs::remove_file(top.join(".git/MERGE_HEAD")).expect("unmark");
        assert!(commit_now(&git, &ws).await.is_ok());
    }

    /// The listed files' `(path, added, deleted, binary)`.
    fn counted(changes: &Changes) -> Vec<(&str, u64, u64, bool)> {
        changes
            .info
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.add, f.del, f.binary))
            .collect()
    }

    #[tokio::test]
    async fn untracked_counts_stop_at_the_budget() {
        let git = isolated(Git::with_counting(200, GIT_WITHIN));
        let dir = committed("octet-git-budget");
        let ws = dir.path();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(ws.join(name), "line\n".repeat(20)).expect("write");
        }
        // 100 bytes each: the first two fill the budget, and the third is listed uncounted.
        let changes = git.changes(ws).await.expect("changes");
        assert_eq!(
            counted(&changes),
            [
                ("a.txt", 20, 0, false),
                ("b.txt", 20, 0, false),
                ("c.txt", 0, 0, false),
            ]
        );
    }

    #[tokio::test]
    async fn a_binary_untracked_file_is_read_no_further_than_its_first_8_kib() {
        let git = isolated(Git::with_counting(64 * 1024, GIT_WITHIN));
        let dir = committed("octet-git-binary-sniff");
        let ws = dir.path();
        let mut binary = vec![0_u8];
        binary.extend(std::iter::repeat_n(b'x', 1024 * 1024));
        std::fs::write(ws.join("a.bin"), binary).expect("write");
        std::fs::write(ws.join("b.txt"), "one\ntwo\nthree\n").expect("write");
        // Read to 1 MiB, the binary file would spend the whole budget before b.txt.
        let changes = git.changes(ws).await.expect("changes");
        assert_eq!(
            counted(&changes),
            [("a.bin", 0, 0, true), ("b.txt", 3, 0, false)]
        );
    }

    #[tokio::test]
    async fn counting_that_runs_out_of_time_lists_the_rest_uncounted() {
        let git = isolated(Git::with_counting(UNTRACKED_BUDGET, Duration::ZERO));
        let dir = committed("octet-git-slow-count");
        let ws = dir.path();
        std::fs::write(ws.join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
        std::fs::write(ws.join("loose.txt"), "a\nb\n").expect("write");
        let changes = git.changes(ws).await.expect("changes, not a timeout");
        assert_eq!(
            counted(&changes),
            [("tracked.txt", 1, 0, false), ("loose.txt", 0, 0, false)]
        );
        // An uncounted file still diffs.
        let target = changes.listing.target("loose.txt").expect("listed");
        assert!(git.diff(&target).await.expect("diff").text.contains("+b"));
    }

    #[tokio::test]
    async fn a_third_call_is_busy() {
        let git = isolated(Git::new());
        let one = git.begin().expect("a slot");
        let two = git.begin().expect("a second slot");
        assert_eq!(
            git.begin().map(|_| ()),
            Err((Code::Busy, GIT_BUSY.to_owned()))
        );
        drop(one);
        let three = git.begin().expect("a slot again");
        drop((two, three));
    }
}
