//! Git snapshots of the user's work tree.
//!
//! [`take`] captures the whole work tree as a git tree without touching the
//! user's index, `HEAD` or branches: it works on a copy of the index.
//! [`keep`] puts that tree under a ref so `git gc` leaves it alone and a scratch
//! clone can check it out; [`scratch_clone`] makes that clone for the steps
//! that must not write to the user's checkout, and [`tree_of`] snapshots it
//! again to detect a write. [`diff`] renders the change between two trees.
//!
//! Every git command here turns `core.fsmonitor`, `core.untrackedCache` and
//! `core.ignoreStat` off, so no stat cache can hide a change, and
//! `core.splitIndex` off, so no index write leaves a file in the user's git
//! directory; it points `core.hooksPath` at `/dev/null`, so git runs no hook
//! from the repository's hooks folder or from a folder `core.hooksPath`
//! names; and it runs without the `GIT_*` variables a hook may have exported,
//! so the repository is the one named by the working directory. A `hook.*`
//! key in the repository's own config stops the snapshot (see
//! [`SnapshotError::RepositoryHook`]); one in the user's global config is
//! theirs and is left alone, and a git that supports hooks defined in config
//! runs it.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use octet_proc::git::FilterRefusal;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// The config every git command runs with: no cache may hide a change, the
/// scratch index is written whole (a split index would write a
/// `sharedindex.*` file into the user's git directory), and no hook runs
/// from a hooks folder (a step that can write `.git/config` or `.git/hooks`
/// must not get a command run by Octet's own git).
const CONFIG: [&str; 10] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "core.ignoreStat=false",
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.hooksPath=/dev/null",
];

/// Variables an outer git (a hook, a script) exports that would point git at
/// another repository or index than the working directory's.
const INHERITED: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// The identity of a snapshot commit, so a user's missing identity cannot fail it.
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "octet-fleet"),
    ("GIT_COMMITTER_NAME", "octet-fleet"),
    ("GIT_AUTHOR_EMAIL", "octet-fleet@localhost"),
    ("GIT_COMMITTER_EMAIL", "octet-fleet@localhost"),
];

/// Why a snapshot step failed. The runner treats every one as a local failure.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The directory is not inside a git work tree.
    #[error("{} is not inside a git work tree", .0.display())]
    NotARepository(PathBuf),
    /// The work tree is a sparse checkout, which snapshots cannot represent.
    #[error(
        "{} is a sparse checkout; clearing the skip-worktree flag would record the absent files \
         as deleted, so workflows refuse it",
        .0.display()
    )]
    SparseCheckout(PathBuf),
    /// A git command exited unsuccessfully.
    #[error("git {args} failed ({status}): {stderr}")]
    Git {
        /// The arguments after the fixed config, space separated.
        args: String,
        /// How the process ended.
        status: String,
        /// Its standard error, trimmed.
        stderr: String,
    },
    /// The data directory is inside the work tree and git does not ignore
    /// it: every snapshot would hold the run's own files.
    #[error(
        "the data directory {} is inside the work tree {} and git does not ignore it; choose \
         another with --journal-dir, or add it to .gitignore",
        .data_dir.display(),
        .top.display()
    )]
    DataDirInTree {
        /// The data directory, resolved.
        data_dir: PathBuf,
        /// The work tree's top level.
        top: PathBuf,
    },
    /// A tree or commit ID read from the run's records is not a full
    /// hexadecimal object ID, so it is never given to git.
    #[error("{0:?} is not a git object ID")]
    NotAnObjectId(String),
    /// The caller's directory, relative to the work tree's top, is not a
    /// plain relative path (it has a root, a prefix, `.` or `..`), so it is
    /// never joined to a folder.
    #[error("{0:?} is not a plain relative path inside the work tree")]
    NotRelative(PathBuf),
    /// The repository's own config defines a filter driver whose name `-c`
    /// cannot spell, so it cannot be switched off for Octet's git.
    #[error(
        "the repository's git config defines the filter driver {0:?}, which cannot be switched \
         off for Octet's snapshots; remove it from .git/config"
    )]
    UnswitchableFilter(String),
    /// The repository's own config sets a `hook.*` key, which defines a hook
    /// that `core.hooksPath` does not switch off. The key, as git listed it;
    /// its value is never shown. See [`repository_hook`] for the words.
    #[error("{}", repository_hook(.0))]
    RepositoryHook(String),
    /// Git could not be run, or a file could not be copied.
    #[error("snapshot I/O: {0}")]
    Io(#[from] std::io::Error),
}

/// The refusal for a repository `hook.*` key. The command that removes it is
/// printed only for a key of ASCII letters, digits, `.`, `-` and `_`, bare: a
/// key can hold almost any character and comes from a config a step may have
/// written, so any other key (one with `$(…)` or a backtick, which a shell
/// acts on when the line is pasted) gets no command. It is named by the
/// consent rule instead, every hidden character drawn as its token, and is to
/// be removed from `.git/config` by hand.
fn repository_hook(key: &str) -> String {
    let ordinary = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    let removal = if ordinary {
        format!("remove it (git config --local --unset-all {key} in that repository)")
    } else {
        "remove that key from the repository's .git/config by hand".to_owned()
    };
    format!(
        "the repository's git config sets \"{}\", which defines a hook git would run during \
         Octet's snapshots; if you did not set it, {removal}; a hook of your own belongs in your \
         global git config",
        octet_core::text::visible(key)
    )
}

/// Whether `id` is a full git object ID: 40 (SHA-1) or 64 (SHA-256)
/// lowercase hexadecimal digits, as git prints them. Only such an ID read
/// from the run's records reaches git or a printed command, so none can be
/// taken for an option or a revision expression.
#[must_use]
pub fn is_object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `id` if it [`is_object_id`].
fn object_id(id: &str) -> Result<&str, SnapshotError> {
    if is_object_id(id) {
        Ok(id)
    } else {
        Err(SnapshotError::NotAnObjectId(id.to_owned()))
    }
}

/// Whether `path` is relative with only normal components: no root, no
/// prefix, no `.` and no `..`. The empty path is.
#[must_use]
pub fn is_plain_relative(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// A git work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The work tree's top level.
    pub top: PathBuf,
    /// The directory the caller was in, relative to `top` (empty at the top).
    pub cwd_rel: PathBuf,
    /// The absolute git directory (of the linked work tree, if it is one).
    pub git_dir: PathBuf,
}

impl Repo {
    /// The caller's directory under `root` (the work tree's top, or a clone
    /// of it): `root` itself, or `root` joined with `cwd_rel`.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::NotRelative`] when `cwd_rel` is not a plain relative
    /// path, which could name a folder outside `root`.
    pub fn cwd_in(&self, root: &Path) -> Result<PathBuf, SnapshotError> {
        if !is_plain_relative(&self.cwd_rel) {
            return Err(SnapshotError::NotRelative(self.cwd_rel.clone()));
        }
        Ok(if self.cwd_rel.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&self.cwd_rel)
        })
    }
}

/// The one place a git [`Command`] is built: runs in `dir`, with the fixed
/// config and without the inherited `GIT_*` variables, in a process group of
/// its own, so a terminal's Ctrl+C (sent to the whole foreground group)
/// reaches Octet, which decides what to interrupt, and not a snapshot half
/// way through.
pub(crate) fn command<I, S>(dir: &Path, args: I) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new("git");
    cmd.args(CONFIG)
        .args(args)
        .current_dir(dir)
        .process_group(0)
        .kill_on_drop(true);
    for name in INHERITED {
        cmd.env_remove(name);
    }
    cmd
}

/// The `-c` arguments that switch off every filter driver the repository at
/// `dir` defines in its own config: the `local` and `worktree` scopes, and
/// the files they include (which git lists under the including scope), by
/// [`octet_proc::git::repo_filter_overrides`], which the hub shares. A step
/// that can write `.git/config` or `.git/info/attributes` must not get a
/// command run by Octet's own git; drivers from the global and system config
/// keep working. A listing that cannot be read whole, a driver name `-c`
/// cannot spell byte for byte (one that holds `=`, a line break or NUL), or
/// a `hook.*` key at repository level (a hook `core.hooksPath` does not
/// switch off) is an error; a name that is not UTF-8 is passed as the bytes
/// git listed.
async fn repo_filter_overrides(dir: &Path) -> Result<Vec<OsString>, SnapshotError> {
    let args = ["config", "--list", "--show-scope", "-z"];
    let mut cmd = Command::new("git");
    // In a group of its own, as every git here: a terminal's Ctrl+C is for
    // Octet, not for its git.
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    for name in INHERITED {
        cmd.env_remove(name);
    }
    let out = cmd.output().await?;
    let failed = |stderr: String| SnapshotError::Git {
        args: args.join(" "),
        status: out.status.to_string(),
        stderr,
    };
    if !out.status.success() {
        return Err(failed(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    let keys = octet_proc::git::repository_keys(&out.stdout)
        .ok_or_else(|| failed("the config listing is not whole".to_owned()))?;
    if let Some(key) = keys.iter().find(|key| key.starts_with(b"hook.")) {
        return Err(SnapshotError::RepositoryHook(
            String::from_utf8_lossy(key).into_owned(),
        ));
    }
    octet_proc::git::repo_filter_overrides(&out.stdout).map_err(|refusal| match refusal {
        FilterRefusal::NotWhole => failed("the config listing is not whole".to_owned()),
        FilterRefusal::Unnameable(name) => {
            SnapshotError::UnswitchableFilter(String::from_utf8_lossy(&name).into_owned())
        }
    })
}

/// A [`command`] in `dir` with the repository's own filter drivers switched
/// off ([`repo_filter_overrides`]): every git call snapshots make.
async fn command_in<I, S>(dir: &Path, args: I) -> Result<Command, SnapshotError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let overrides = repo_filter_overrides(dir).await?;
    let all: Vec<OsString> = overrides
        .into_iter()
        .chain(args.into_iter().map(|arg| arg.as_ref().to_owned()))
        .collect();
    Ok(command(dir, all))
}

/// A [`command_in`] that reads and writes the index at `index`.
async fn on_index<I, S>(dir: &Path, index: &Path, args: I) -> Result<Command, SnapshotError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = command_in(dir, args).await?;
    cmd.env("GIT_INDEX_FILE", index);
    Ok(cmd)
}

/// Runs `cmd` to completion, feeding it `input`; its standard output.
pub(crate) async fn exec(mut cmd: Command, input: &[u8]) -> Result<Vec<u8>, SnapshotError> {
    cmd.stdin(if input.is_empty() {
        Stdio::null()
    } else {
        Stdio::piped()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let mut stdin = child.stdin.take();
    let feed = async {
        if let Some(stdin) = stdin.as_mut() {
            stdin.write_all(input).await?;
            stdin.shutdown().await?;
        }
        drop(stdin.take());
        Ok::<(), std::io::Error>(())
    };
    let (fed, out) = tokio::join!(feed, child.wait_with_output());
    let out = out?;
    if !out.status.success() {
        // After the fixed config and the filter overrides: every leading
        // `-c` pair.
        let all: Vec<_> = cmd.as_std().get_args().collect();
        let mut start = 0;
        while all.get(start).is_some_and(|arg| *arg == "-c") {
            start += 2;
        }
        let args: Vec<_> = all
            .iter()
            .skip(start)
            .map(|arg| arg.to_string_lossy())
            .collect();
        return Err(SnapshotError::Git {
            args: args.join(" "),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    // A pipe closed early is only an error if git then succeeded.
    fed?;
    Ok(out.stdout)
}

/// Runs git in `dir` and returns its standard output.
async fn git<I, S>(dir: &Path, args: I) -> Result<Vec<u8>, SnapshotError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    exec(command_in(dir, args).await?, &[]).await
}

/// Standard output as one line of text, without its newline.
fn line(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .trim_end_matches(['\n', '\r'])
        .to_string()
}

/// A path git printed.
fn path_of(out: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(out.strip_suffix(b"\n").unwrap_or(out)))
}

/// The top level of the work tree `dir` is in.
async fn toplevel(dir: &Path) -> Result<PathBuf, SnapshotError> {
    // Only rev-parse's own failure means "not a repository".
    let cmd = command_in(dir, ["rev-parse", "--show-toplevel"]).await?;
    match exec(cmd, &[]).await {
        Ok(out) => Ok(path_of(&out)),
        Err(SnapshotError::Git { .. }) => Err(SnapshotError::NotARepository(dir.to_path_buf())),
        Err(other) => Err(other),
    }
}

/// Opens the work tree `cwd` is in.
///
/// # Errors
///
/// [`SnapshotError::NotARepository`] when `cwd` is not in a work tree,
/// [`SnapshotError::SparseCheckout`] when it is a sparse checkout, and the
/// other variants when git fails.
pub async fn open_repo(cwd: &Path) -> Result<Repo, SnapshotError> {
    let top = toplevel(cwd).await?;
    let prefix = git(cwd, ["rev-parse", "--show-prefix"]).await?;
    // The prefix is relative to `top` and so does not depend on how the
    // caller spelled the directory (macOS `/var` is `/private/var`).
    let cwd_rel = path_of(&prefix).components().collect();
    let git_dir = path_of(&git(&top, ["rev-parse", "--absolute-git-dir"]).await?);
    let repo = Repo {
        top,
        cwd_rel,
        git_dir,
    };
    if is_sparse(&repo).await? {
        return Err(SnapshotError::SparseCheckout(repo.top));
    }
    Ok(repo)
}

/// Whether the work tree is sparse: the setting is on, or an index entry has
/// `skip-worktree` set (tag `S`).
async fn is_sparse(repo: &Repo) -> Result<bool, SnapshotError> {
    let setting = git(
        &repo.top,
        [
            "config",
            "--type=bool",
            "--default=false",
            "--get",
            "core.sparseCheckout",
        ],
    )
    .await?;
    if line(&setting) == "true" {
        return Ok(true);
    }
    let listed = git(&repo.top, ["ls-files", "-t", "-z"]).await?;
    Ok(entries(&listed).any(|(tag, _)| tag == b'S'))
}

/// The `(tag, path)` of each entry of `git ls-files -t -z` or `-v -z`.
fn entries(listed: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    listed
        .split(|byte| *byte == 0)
        .filter(|entry| entry.len() > 2)
        .map(|entry| (entry[0], &entry[2..]))
}

/// Captures the whole work tree as a git tree and returns its id.
///
/// The user's index, `HEAD` and refs are not touched: the work happens on a
/// copy of the index at `scratch_index`, which is overwritten.
///
/// # Errors
///
/// A [`SnapshotError`] when a git command fails or the index cannot be copied.
pub async fn take(repo: &Repo, scratch_index: &Path) -> Result<String, SnapshotError> {
    tree_in(&repo.top, scratch_index).await
}

/// Captures the work tree of the scratch clone at `dir` (the clone's top level
/// or a directory inside it), as [`take`] does.
///
/// # Errors
///
/// A [`SnapshotError`] when `dir` is not in a work tree, a git command fails,
/// or the index cannot be copied.
pub async fn tree_of(dir: &Path, scratch_index: &Path) -> Result<String, SnapshotError> {
    tree_in(&toplevel(dir).await?, scratch_index).await
}

/// The four steps of a snapshot, in the work tree whose top level is `top`.
async fn tree_in(top: &Path, scratch_index: &Path) -> Result<String, SnapshotError> {
    let scratch = std::path::absolute(scratch_index)?;
    copy_index(top, &scratch).await?;
    // A flagged file's live contents must be read, not its indexed ones.
    let listed = on_index(top, &scratch, ["ls-files", "-v", "-z"]).await?;
    let listed = exec(listed, &[]).await?;
    let mut flagged = Vec::new();
    for (tag, path) in entries(&listed) {
        if tag.is_ascii_lowercase() {
            flagged.extend_from_slice(path);
            flagged.push(0);
        }
    }
    if !flagged.is_empty() {
        let clear = on_index(
            top,
            &scratch,
            ["update-index", "--no-assume-unchanged", "-z", "--stdin"],
        )
        .await?;
        exec(clear, &flagged).await?;
    }
    // From the top level, so the whole work tree and not `--cwd`.
    exec(on_index(top, &scratch, ["add", "-A"]).await?, &[]).await?;
    let tree = exec(on_index(top, &scratch, ["write-tree"]).await?, &[]).await?;
    Ok(line(&tree))
}

/// Copies the real index of the work tree at `top` to `scratch`; a repository
/// with no index yet starts from nothing. The copy keeps the original's
/// modification time, so git's racy-timestamp check treats entries as it
/// would in the original.
async fn copy_index(top: &Path, scratch: &Path) -> Result<(), SnapshotError> {
    let named = git(top, ["rev-parse", "--git-path", "index"]).await?;
    let real = top.join(path_of(&named));
    if let Some(parent) = scratch.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    match tokio::fs::metadata(&real).await {
        Ok(meta) => {
            tokio::fs::copy(&real, scratch).await?;
            let modified = meta.modified()?;
            let scratch = scratch.to_path_buf();
            tokio::task::spawn_blocking(move || {
                std::fs::File::options()
                    .write(true)
                    .open(scratch)?
                    .set_modified(modified)
            })
            .await
            .map_err(std::io::Error::other)??;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            match tokio::fs::remove_file(scratch).await {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
                _ => {}
            }
        }
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

/// Puts `tree` under `refs/octet-fleet/<run>/<seq>`, through a parentless
/// commit, so it survives `git gc` and a scratch clone can check it out.
/// Returns the commit id.
///
/// # Errors
///
/// A [`SnapshotError`] when git cannot make the commit or the ref.
pub async fn keep(repo: &Repo, run: &str, seq: u32, tree: &str) -> Result<String, SnapshotError> {
    let message = format!("octet-fleet {run} {seq}");
    let tree = object_id(tree)?;
    let mut commit = command_in(
        &repo.top,
        [
            "commit-tree",
            "--no-gpg-sign",
            "-m",
            &message,
            "--end-of-options",
            tree,
        ],
    )
    .await?;
    commit.envs(IDENTITY);
    let commit = line(&exec(commit, &[]).await?);
    let commit = object_id(&commit)?.to_owned();
    let name = format!("refs/octet-fleet/{run}/{seq}");
    git(&repo.top, ["update-ref", &name, &commit]).await?;
    Ok(commit)
}

/// The commit [`keep`] put under `refs/octet-fleet/<run>/<seq>`.
///
/// # Errors
///
/// A [`SnapshotError`] when the ref does not exist or git fails.
pub async fn kept(repo: &Repo, run: &str, seq: u32) -> Result<String, SnapshotError> {
    let name = format!("refs/octet-fleet/{run}/{seq}^{{commit}}");
    let out = git(&repo.top, ["rev-parse", "--verify", "--quiet", &name]).await?;
    Ok(object_id(&line(&out))?.to_owned())
}

/// The patch from tree or commit `from` to `to`: binary-safe, or a `--stat`
/// summary when `stat` is set.
///
/// # Errors
///
/// A [`SnapshotError`] when git cannot diff the two.
pub async fn diff(repo: &Repo, from: &str, to: &str, stat: bool) -> Result<String, SnapshotError> {
    let format = if stat { "--stat" } else { "--binary" };
    let args = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        format,
        "--end-of-options",
        object_id(from)?,
        object_id(to)?,
    ];
    let out = git(&repo.top, args).await?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Checks that snapshots of `repo` leave out the data directory `data_dir`
/// (which need not exist yet): it is outside the work tree, inside the git
/// directory, a directory git ignores, or in a submodule (a snapshot records
/// only the submodule's commit).
///
/// # Errors
///
/// [`SnapshotError::DataDirInTree`] when it is in the work tree and none of
/// those holds, or git cannot tell whether it is ignored; another
/// [`SnapshotError`] when git or the file system fails.
pub async fn check_data_dir(repo: &Repo, data_dir: &Path) -> Result<(), SnapshotError> {
    let resolved = resolve(data_dir)?;
    let Ok(rel) = resolved.strip_prefix(&repo.top) else {
        return Ok(());
    };
    let in_git_dir = resolved.starts_with(&repo.git_dir)
        || rel.components().next() == Some(std::path::Component::Normal(OsStr::new(".git")));
    if in_git_dir {
        return Ok(());
    }
    let refused = || SnapshotError::DataDirInTree {
        data_dir: resolved.clone(),
        top: repo.top.clone(),
    };
    if rel.as_os_str().is_empty() {
        return Err(refused());
    }
    // The trailing slash: a directory pattern (`data/`) matches a directory
    // that does not exist yet. The leading `./`: a name starting with `:` is
    // not read as pathspec magic (`:/data/` would ask about `data/`).
    let mut asked = std::ffi::OsString::from("./");
    asked.push(rel);
    asked.push("/");
    let mut check = command_in(&repo.top, ["check-ignore", "-q", "--"]).await?;
    check
        .arg(&asked)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // 0: ignored. 1: not ignored. Anything else (a path in a submodule is
    // exit 128) is not an answer: only a submodule then lets it pass.
    if check.status().await?.success() {
        return Ok(());
    }
    if in_submodule(repo, rel).await? {
        return Ok(());
    }
    Err(refused())
}

/// Whether `rel`, relative to the work tree's top level, is a submodule or in
/// one: the index has a gitlink (mode 160000) at it or at one of its
/// ancestors. A gitlink elsewhere below an ancestor (`vendor/lint` for
/// `vendor/data`) does not count.
async fn in_submodule(repo: &Repo, rel: &Path) -> Result<bool, SnapshotError> {
    let mut prefixes = Vec::new();
    let mut prefix = PathBuf::new();
    for component in rel.components() {
        prefix.push(component);
        prefixes.push(prefix.clone());
    }
    // Literal: a directory named like pathspec magic means itself.
    let mut listed = command(
        &repo.top,
        ["--literal-pathspecs", "ls-files", "--stage", "-z", "--"],
    );
    listed.args(&prefixes);
    let listed = exec(listed, &[]).await?;
    // `<mode> <object> <stage>\t<path>`, one per NUL.
    Ok(listed.split(|byte| *byte == 0).any(|entry| {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            return false;
        };
        entry.starts_with(b"160000 ")
            && prefixes
                .iter()
                .any(|prefix| prefix.as_os_str().as_bytes() == &entry[tab + 1..])
    }))
}

/// `path` made absolute, its deepest existing ancestor with symbolic links
/// resolved (as git reports the top level), the rest as given.
fn resolve(path: &Path) -> std::io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut rest = Vec::new();
    let mut existing = absolute.as_path();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(mut found) => {
                found.extend(rest.iter().rev());
                return Ok(found);
            }
            Err(error) => match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_owned());
                    existing = parent;
                }
                _ => return Err(error),
            },
        }
    }
}

/// Clones the repository to `into` without a checkout, then checks out
/// `commit` detached. Returns the directory in the clone at the same relative
/// path as the repository's `cwd_rel`.
///
/// The clone shares the repository's objects, so `commit` (kept under a ref
/// there) arrives with it; refs are not cloned, the clone has no remote (a
/// push from it cannot reach the user's refs), and no hook runs (as for every
/// git command here).
///
/// # Errors
///
/// A [`SnapshotError`] when git cannot clone or check out.
pub async fn scratch_clone(
    repo: &Repo,
    commit: &str,
    into: &Path,
) -> Result<PathBuf, SnapshotError> {
    clone_with_env(repo, commit, into, &[]).await
}

/// [`scratch_clone`] with `env` set on the `git clone` process (a test's
/// stand-in for the user's global git config).
async fn clone_with_env(
    repo: &Repo,
    commit: &str,
    into: &Path,
    env: &[(&str, &str)],
) -> Result<PathBuf, SnapshotError> {
    let target = std::path::absolute(into)?;
    let mut clone = command_in(
        &repo.top,
        ["clone", "--quiet", "--shared", "--no-checkout"]
            .into_iter()
            // A user's `clone.defaultRemoteName` must not rename it.
            .chain(["--origin", "origin"]),
    )
    .await?;
    clone.envs(env.iter().copied());
    clone.arg(&repo.top).arg(&target);
    exec(clone, &[]).await?;
    // No remote: a vendor's `git push` from the clone must not reach the
    // user's refs (the objects come through the alternates anyway).
    git(&target, ["remote", "remove", "origin"]).await?;
    let checkout = [
        "checkout",
        "--quiet",
        "--detach",
        "--end-of-options",
        object_id(commit)?,
        "--",
    ];
    git(&target, checkout).await?;
    let cwd = repo.cwd_in(into)?;
    // A directory with nothing tracked in it is not in the checkout.
    tokio::fs::create_dir_all(&cwd).await?;
    Ok(cwd)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use octet_testkit::TempDir;

    use super::*;

    /// The hook refusal prints a paste-ready command only for a key of ASCII letters, digits,
    /// `.`, `-` and `_`, bare. Any other key, which a shell could act on when pasted, gets no
    /// command: it is named by the consent rule (hidden characters as tokens, nothing dropped)
    /// and to be removed from `.git/config` by hand.
    #[test]
    fn the_hook_refusal_prints_a_command_only_for_an_ordinary_key() {
        let said = |key: &str| SnapshotError::RepositoryHook(key.to_owned()).to_string();
        let plain = said("hook.lint.command");
        assert!(
            plain.contains("(git config --local --unset-all hook.lint.command in that repository)"),
            "{plain}"
        );
        assert!(
            plain.contains("if you did not set it, remove it"),
            "{plain}"
        );
        assert!(
            plain.ends_with("a hook of your own belongs in your global git config"),
            "{plain}"
        );
        for (key, shown) in [
            ("hook.$(touch x).command", "hook.$(touch x).command"),
            ("hook.`touch x`.command", "hook.`touch x`.command"),
            ("hook.a \"b.command", "hook.a \"b.command"),
            ("hook.a\u{1b}[2Jb.command", "hook.a\\u{1b}[2Jb.command"),
            ("hook.ab\u{202e}dmc.command", "hook.ab\\u{202e}dmc.command"),
            ("hook.Up-Per_9.événement", "hook.Up-Per_9.événement"),
        ] {
            let message = said(key);
            assert!(
                !message.contains("git config --local --unset-all"),
                "{message}"
            );
            assert!(message.contains(shown), "{key:?}: {message}");
            assert!(
                message.contains(
                    "if you did not set it, remove that key from the repository's \
                                  .git/config by hand"
                ),
                "{message}"
            );
            assert!(
                message.ends_with("a hook of your own belongs in your global git config"),
                "{message}"
            );
            assert!(
                !message.chars().any(octet_core::text::hidden),
                "{key:?}: {message:?}"
            );
        }
    }

    /// Runs git in `dir` for a test, as a user would: no inherited `GIT_*`.
    fn sh(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for name in INHERITED {
            cmd.env_remove(name);
        }
        let out = cmd.output().expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_string()
    }

    /// A fresh repository with a local identity and no signing.
    fn init() -> TempDir {
        let dir = TempDir::new("octet-fleet-snapshot");
        fs::create_dir_all(dir.path()).expect("repo dir");
        sh(dir.path(), &["init", "--quiet"]);
        sh(dir.path(), &["config", "user.name", "Tester"]);
        sh(dir.path(), &["config", "user.email", "tester@example.com"]);
        sh(dir.path(), &["config", "commit.gpgsign", "false"]);
        dir
    }

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().expect("a parent")).expect("parent dir");
        fs::write(path, text).expect("file");
    }

    fn commit_all(dir: &Path) {
        sh(dir, &["add", "-A"]);
        sh(dir, &["commit", "--quiet", "-m", "base"]);
    }

    /// The paths in `tree`, sorted, newline-safe.
    fn paths(dir: &Path, tree: &str) -> Vec<String> {
        let out = sh(dir, &["ls-tree", "-r", "-z", "--name-only", tree]);
        let mut paths: Vec<_> = out
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect();
        paths.sort();
        paths
    }

    fn show(dir: &Path, tree: &str, path: &str) -> String {
        sh(dir, &["show", &format!("{tree}:{path}")])
    }

    /// Opens `dir` and takes a snapshot, with the scratch index beside it.
    async fn snap(dir: &TempDir, scratch: &TempDir) -> (Repo, String) {
        let repo = open_repo(dir.path()).await.expect("opens");
        let tree = take(&repo, &scratch.path().join("index.tmp"))
            .await
            .expect("takes");
        (repo, tree)
    }

    /// The `sharedindex.*` files in `dir`'s git directory.
    fn shared_indexes(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir.join(".git"))
            .expect("git dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.starts_with("sharedindex."))
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_data_directory_in_the_tree_must_be_ignored() {
        let dir = init();
        write(dir.path(), ".gitignore", "ignored/\n");
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path());
        let repo = open_repo(dir.path()).await.expect("opens");
        let refused = |result: Result<(), SnapshotError>| match result {
            Err(SnapshotError::DataDirInTree { data_dir, top }) => {
                assert_eq!(top, repo.top);
                data_dir
            }
            other => panic!("expected DataDirInTree, got {other:?}"),
        };
        // Not ignored, existing or not, and the top level itself: refused,
        // naming the resolved directory.
        let named = refused(check_data_dir(&repo, &dir.path().join(".octet/data")).await);
        assert_eq!(named, repo.top.join(".octet/data"));
        fs::create_dir_all(dir.path().join("data")).expect("dir");
        refused(check_data_dir(&repo, &dir.path().join("data")).await);
        refused(check_data_dir(&repo, dir.path()).await);
        // Ignored (also before it exists), in the git directory, or outside.
        for ok in [
            dir.path().join("ignored"),
            dir.path().join("ignored/deeper"),
            dir.path().join(".git/octet"),
            dir.path().parent().expect("a parent").join("elsewhere"),
        ] {
            check_data_dir(&repo, &ok)
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", ok.display()));
        }
        fs::create_dir_all(dir.path().join("ignored")).expect("dir");
        check_data_dir(&repo, &dir.path().join("ignored"))
            .await
            .expect("an ignored directory");
    }

    #[tokio::test]
    async fn a_data_directory_named_like_pathspec_magic_means_itself() {
        let dir = init();
        // `data/` at the top is ignored; `:/data` and `:(top)data` are
        // not, though git would read `:/data/` and `:(top)data/` as `data/`.
        write(dir.path(), ".gitignore", "/data/\n");
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path());
        let repo = open_repo(dir.path()).await.expect("opens");
        for named in [":/data", ":(top)data"] {
            fs::create_dir_all(dir.path().join(named)).expect("dir");
            assert!(
                matches!(
                    check_data_dir(&repo, &dir.path().join(named)).await,
                    Err(SnapshotError::DataDirInTree { .. })
                ),
                "{named} is not ignored"
            );
        }
        check_data_dir(&repo, &dir.path().join("data"))
            .await
            .expect("the ignored directory");
    }

    #[tokio::test]
    async fn a_data_directory_in_a_submodule_is_outside_the_snapshot() {
        let inner = init();
        write(inner.path(), "a.txt", "inner\n");
        commit_all(inner.path());
        let dir = init();
        let source = inner.path().display().to_string();
        sh(
            dir.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                &source,
                "sub",
            ],
        );
        commit_all(dir.path());
        let repo = open_repo(dir.path()).await.expect("opens");
        // A snapshot records only the submodule's commit: its contents,
        // existing or not, are not in the tree.
        for ok in [dir.path().join("sub/data"), dir.path().join("sub")] {
            check_data_dir(&repo, &ok)
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", ok.display()));
        }
        fs::create_dir_all(dir.path().join("sub/data")).expect("dir");
        check_data_dir(&repo, &dir.path().join("sub/data"))
            .await
            .expect("an existing directory in the submodule");
        // Beside it, the rule still holds.
        assert!(matches!(
            check_data_dir(&repo, &dir.path().join("data")).await,
            Err(SnapshotError::DataDirInTree { .. })
        ));
        // Also beside a submodule under a shared parent: only a gitlink at
        // the path or above it counts, not one elsewhere below an ancestor.
        sh(
            dir.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                &source,
                "vendor/lint",
            ],
        );
        commit_all(dir.path());
        let repo = open_repo(dir.path()).await.expect("opens");
        check_data_dir(&repo, &dir.path().join("vendor/lint/data"))
            .await
            .expect("a directory in the nested submodule");
        for beside in ["vendor/data", "vendor/lint-data"] {
            assert!(
                matches!(
                    check_data_dir(&repo, &dir.path().join(beside)).await,
                    Err(SnapshotError::DataDirInTree { .. })
                ),
                "{beside} is only beside the submodule"
            );
        }
    }

    #[tokio::test]
    async fn a_split_index_repository_gets_no_new_shared_index() {
        let dir = init();
        sh(dir.path(), &["config", "core.splitIndex", "true"]);
        // Every index write would write a new shared index.
        sh(dir.path(), &["config", "splitIndex.maxPercentChange", "0"]);
        write(dir.path(), "a.txt", "one\n");
        commit_all(dir.path());
        let before = shared_indexes(dir.path());
        assert!(!before.is_empty(), "the repository uses a split index");
        write(dir.path(), "b.txt", "two\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        assert_eq!(paths(dir.path(), &tree), ["a.txt", "b.txt"]);
        assert_eq!(shared_indexes(dir.path()), before);
        // A second snapshot, from the scratch copy's own index, adds none either.
        take(&repo, &scratch.path().join("index.tmp"))
            .await
            .expect("takes");
        assert_eq!(shared_indexes(dir.path()), before);
    }

    #[tokio::test]
    async fn tracked_ignored_files_are_kept() {
        let dir = init();
        write(dir.path(), ".gitignore", "*.log\n");
        write(dir.path(), "a.log", "tracked\n");
        write(dir.path(), "src.txt", "x\n");
        commit_all(dir.path());
        sh(dir.path(), &["add", "-f", "a.log"]);
        sh(
            dir.path(),
            &["commit", "--quiet", "-m", "log", "--allow-empty"],
        );
        write(dir.path(), "a.log", "tracked, edited\n");
        write(dir.path(), "b.log", "ignored and untracked\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (_, tree) = snap(&dir, &scratch).await;
        assert_eq!(paths(dir.path(), &tree), [".gitignore", "a.log", "src.txt"]);
        assert_eq!(show(dir.path(), &tree, "a.log"), "tracked, edited");
    }

    #[tokio::test]
    async fn staged_additions_are_kept() {
        let dir = init();
        write(dir.path(), "base.txt", "base\n");
        commit_all(dir.path());
        write(dir.path(), "staged.txt", "staged\n");
        sh(dir.path(), &["add", "staged.txt"]);
        let scratch = TempDir::new("octet-fleet-scratch");
        let (_, tree) = snap(&dir, &scratch).await;
        assert_eq!(paths(dir.path(), &tree), ["base.txt", "staged.txt"]);
    }

    #[tokio::test]
    async fn assume_unchanged_edit_is_captured() {
        let dir = init();
        write(dir.path(), "f.txt", "v1\n");
        write(dir.path(), "g.txt", "same\n");
        commit_all(dir.path());
        sh(dir.path(), &["update-index", "--assume-unchanged", "f.txt"]);
        write(dir.path(), "f.txt", "v2\n");
        // Git itself no longer sees the edit, which is what the test is about.
        assert_eq!(sh(dir.path(), &["status", "--porcelain"]), "");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (_, tree) = snap(&dir, &scratch).await;
        assert_eq!(show(dir.path(), &tree, "f.txt"), "v2");
        assert_eq!(show(dir.path(), &tree, "g.txt"), "same");
        // The user's flag is still set: only the copy was cleared.
        assert!(sh(dir.path(), &["ls-files", "-v"]).starts_with("h f.txt"));
    }

    #[tokio::test]
    async fn a_sparse_checkout_is_refused() {
        let dir = init();
        write(dir.path(), "a/x.txt", "x\n");
        write(dir.path(), "b/y.txt", "y\n");
        commit_all(dir.path());
        open_repo(dir.path()).await.expect("a full checkout opens");
        sh(dir.path(), &["sparse-checkout", "set", "--cone", "a"]);
        let err = open_repo(dir.path()).await.expect_err("refused");
        assert!(matches!(err, SnapshotError::SparseCheckout(_)), "{err}");

        // The skip-worktree flag alone is enough.
        sh(dir.path(), &["sparse-checkout", "disable"]);
        sh(dir.path(), &["config", "core.sparseCheckout", "false"]);
        open_repo(dir.path()).await.expect("opens again");
        sh(dir.path(), &["update-index", "--skip-worktree", "b/y.txt"]);
        let err = open_repo(dir.path()).await.expect_err("refused");
        assert!(matches!(err, SnapshotError::SparseCheckout(_)), "{err}");
    }

    #[tokio::test]
    async fn a_directory_outside_a_repository_is_refused() {
        let dir = TempDir::new("octet-fleet-plain");
        fs::create_dir_all(dir.path()).expect("dir");
        let err = open_repo(dir.path()).await.expect_err("refused");
        assert!(matches!(err, SnapshotError::NotARepository(_)), "{err}");
    }

    #[tokio::test]
    async fn untracked_and_deleted() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        write(dir.path(), "b.txt", "b\n");
        commit_all(dir.path());
        fs::remove_file(dir.path().join("a.txt")).expect("remove");
        write(dir.path(), "b.txt", "b2\n");
        write(dir.path(), "new/c.txt", "c\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (_, tree) = snap(&dir, &scratch).await;
        assert_eq!(paths(dir.path(), &tree), ["b.txt", "new/c.txt"]);
        assert_eq!(show(dir.path(), &tree, "b.txt"), "b2");
    }

    #[tokio::test]
    async fn a_fresh_repository_has_no_index_to_copy() {
        let dir = init();
        write(dir.path(), "first.txt", "1\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        fs::create_dir_all(scratch.path()).expect("dir");
        // A stale scratch index from an earlier run must not leak in.
        fs::write(scratch.path().join("index.tmp"), "junk").expect("stale");
        assert!(!dir.path().join(".git/index").exists());
        let (repo, tree) = snap(&dir, &scratch).await;
        assert_eq!(paths(dir.path(), &tree), ["first.txt"]);
        assert!(!dir.path().join(".git/index").exists());

        // And a commit-less repository still clones.
        let commit = keep(&repo, "r", 1, &tree).await.expect("kept");
        let into = TempDir::new("octet-fleet-clone");
        let cwd = scratch_clone(&repo, &commit, into.path())
            .await
            .expect("clones");
        assert_eq!(
            fs::read_to_string(cwd.join("first.txt")).expect("file"),
            "1\n"
        );
    }

    #[tokio::test]
    async fn the_users_index_and_head_are_untouched() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        write(dir.path(), "b.txt", "b\n");
        commit_all(dir.path());
        sh(dir.path(), &["update-index", "--assume-unchanged", "b.txt"]);
        write(dir.path(), "a.txt", "a2\n");
        write(dir.path(), "b.txt", "b2\n");
        write(dir.path(), "u.txt", "untracked\n");
        let git = dir.path().join(".git");
        let branch = sh(dir.path(), &["symbolic-ref", "HEAD"]);
        let refs = |dir: &Path| sh(dir, &["for-each-ref", "--format=%(refname) %(objectname)"]);
        let before = (
            fs::read(git.join("index")).expect("index"),
            fs::read(git.join("HEAD")).expect("HEAD"),
            refs(dir.path()),
            sh(dir.path(), &["rev-parse", &branch]),
            sh(dir.path(), &["status", "--porcelain=2"]),
        );
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        keep(&repo, "run", 1, &tree).await.expect("kept");
        let after_refs = refs(dir.path());
        let user_refs: Vec<_> = after_refs
            .lines()
            .filter(|l| !l.contains("octet-fleet"))
            .collect();
        assert_eq!(user_refs.join("\n"), before.2);
        assert_eq!(
            fs::read(git.join("index")).expect("index"),
            before.0,
            "index"
        );
        assert_eq!(fs::read(git.join("HEAD")).expect("HEAD"), before.1, "HEAD");
        assert_eq!(sh(dir.path(), &["rev-parse", &branch]), before.3, "branch");
        assert_eq!(
            sh(dir.path(), &["status", "--porcelain=2"]),
            before.4,
            "status"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("b.txt")).expect("file"),
            "b2\n"
        );
    }

    #[tokio::test]
    async fn cwd_below_the_top_level() {
        let dir = init();
        write(dir.path(), "top.txt", "t\n");
        write(dir.path(), "sub/deep/in.txt", "i\n");
        commit_all(dir.path());
        write(dir.path(), "outside.txt", "o\n");
        let deep = dir.path().join("sub/deep");
        let repo = open_repo(&deep).await.expect("opens");
        let top = fs::canonicalize(dir.path()).expect("canonical");
        assert_eq!(repo.top, top);
        assert_eq!(repo.cwd_rel, Path::new("sub/deep"));
        assert_eq!(repo.git_dir, top.join(".git"));
        let scratch = TempDir::new("octet-fleet-scratch");
        let tree = take(&repo, &scratch.path().join("index.tmp"))
            .await
            .expect("takes");
        // The whole work tree, not the directory the caller was in.
        assert_eq!(
            paths(dir.path(), &tree),
            ["outside.txt", "sub/deep/in.txt", "top.txt"]
        );

        let commit = keep(&repo, "run", 1, &tree).await.expect("kept");
        let into = TempDir::new("octet-fleet-clone");
        let cwd = scratch_clone(&repo, &commit, into.path())
            .await
            .expect("clones");
        assert_eq!(cwd, into.path().join("sub/deep"));
        assert_eq!(fs::read_to_string(cwd.join("in.txt")).expect("file"), "i\n");
    }

    #[tokio::test]
    async fn refs_keep_trees() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        write(dir.path(), "kept.txt", "kept\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        let commit = keep(&repo, "run-7", 3, &tree).await.expect("kept");
        let name = "refs/octet-fleet/run-7/3";
        assert_eq!(sh(dir.path(), &["cat-file", "-t", &commit]), "commit");
        assert_eq!(sh(dir.path(), &["rev-parse", name]), commit);
        assert_eq!(
            sh(dir.path(), &["rev-parse", &format!("{name}^{{tree}}")]),
            tree
        );
        assert_eq!(
            sh(dir.path(), &["log", "-1", "--format=%an <%ae> %s", name]),
            "octet-fleet <octet-fleet@localhost> octet-fleet run-7 3"
        );
        assert_eq!(
            sh(dir.path(), &["rev-list", "--parents", "-1", name]),
            commit,
            "no parent"
        );
        // Unreachable but for the ref: gc would prune it without one.
        sh(dir.path(), &["gc", "--quiet", "--prune=now"]);
        assert_eq!(sh(dir.path(), &["cat-file", "-t", &tree]), "tree");
        assert_eq!(show(dir.path(), &tree, "kept.txt"), "kept");
    }

    #[tokio::test]
    async fn a_signing_user_does_not_fail_a_snapshot() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        sh(dir.path(), &["config", "commit.gpgsign", "true"]);
        sh(dir.path(), &["config", "gpg.program", "/nonexistent/gpg"]);
        sh(dir.path(), &["config", "--unset", "user.name"]);
        sh(dir.path(), &["config", "--unset", "user.email"]);
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        keep(&repo, "run", 1, &tree)
            .await
            .expect("kept without signing or identity");
    }

    #[tokio::test]
    async fn a_push_from_a_scratch_clone_cannot_reach_the_users_refs() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let branch = sh(dir.path(), &["symbolic-ref", "--short", "HEAD"]);
        let head = sh(dir.path(), &["rev-parse", "HEAD"]);
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        let commit = keep(&repo, "run", 1, &tree).await.expect("kept");
        let into = TempDir::new("octet-fleet-clone");
        let cwd = scratch_clone(&repo, &commit, &into.path().join("tree"))
            .await
            .expect("clones");
        assert_eq!(sh(&cwd, &["remote"]), "", "the clone names no remote");
        // A vendor commits in the clone and pushes, as an allowlisted
        // `git push` would.
        write(&cwd, "a.txt", "pushed\n");
        sh(&cwd, &["add", "-A"]);
        sh(
            &cwd,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--quiet",
                "-m",
                "vendor",
            ],
        );
        for target in [
            format!("HEAD:refs/heads/{branch}"),
            "HEAD:refs/heads/evil".to_owned(),
        ] {
            let pushed = std::process::Command::new("git")
                .args(["push", "--quiet", "origin", &target])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(&cwd)
                .output()
                .expect("git runs");
            assert!(!pushed.status.success(), "{target}: the push failed");
        }
        assert_eq!(sh(dir.path(), &["rev-parse", "HEAD"]), head);
        assert_eq!(
            sh(
                dir.path(),
                &["for-each-ref", "--format=%(refname)", "refs/heads"]
            ),
            format!("refs/heads/{branch}")
        );
    }

    #[tokio::test]
    async fn a_scratch_clone_has_no_remote_whatever_the_default_remote_name() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        let commit = keep(&repo, "run", 1, &tree).await.expect("kept");
        let into = TempDir::new("octet-fleet-clone");
        // As if the user's global config said `clone.defaultRemoteName=upstream`.
        let config = [
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "clone.defaultRemoteName"),
            ("GIT_CONFIG_VALUE_0", "upstream"),
        ];
        let cwd = clone_with_env(&repo, &commit, &into.path().join("tree"), &config)
            .await
            .expect("clones");
        assert_eq!(sh(&cwd, &["remote"]), "", "the clone names no remote");
    }

    #[tokio::test]
    async fn a_scratch_clone_checks_out_the_candidate() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let head = sh(dir.path(), &["rev-parse", "HEAD"]);
        write(dir.path(), "a.txt", "candidate\n");
        write(dir.path(), "extra.txt", "untracked\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        let commit = keep(&repo, "run", 1, &tree).await.expect("kept");
        let into = TempDir::new("octet-fleet-clone");
        let cwd = scratch_clone(&repo, &commit, &into.path().join("tree"))
            .await
            .expect("clones");
        assert_eq!(cwd, into.path().join("tree"));
        assert_eq!(
            fs::read_to_string(cwd.join("a.txt")).expect("file"),
            "candidate\n"
        );
        assert_eq!(
            fs::read_to_string(cwd.join("extra.txt")).expect("file"),
            "untracked\n"
        );
        assert_eq!(sh(&cwd, &["rev-parse", "HEAD"]), commit);
        assert!(
            !sh(&cwd, &["status", "--porcelain"]).contains("a.txt"),
            "clean checkout"
        );
        let detached = std::process::Command::new("git")
            .args(["symbolic-ref", "-q", "HEAD"])
            .current_dir(&cwd)
            .status()
            .expect("git runs");
        assert!(!detached.success(), "HEAD is detached");

        // The clone's tree is the candidate's, until something writes to it.
        let index = scratch.path().join("clone-index");
        assert_eq!(tree_of(&cwd, &index).await.expect("tree"), tree);
        write(&cwd, "a.txt", "tampered\n");
        assert_ne!(tree_of(&cwd, &index).await.expect("tree"), tree);
        // Nothing reached the user's checkout or refs.
        assert_eq!(sh(dir.path(), &["rev-parse", "HEAD"]), head);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).expect("file"),
            "candidate\n"
        );
        assert!(sh(dir.path(), &["for-each-ref", "refs/heads"]).contains(&head));
    }

    #[tokio::test]
    async fn diff_shows_the_change_between_trees() {
        let dir = init();
        write(dir.path(), "a.txt", "one\n");
        fs::write(dir.path().join("bin.dat"), [0u8, 1, 2, 255]).expect("binary");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, from) = snap(&dir, &scratch).await;
        write(dir.path(), "a.txt", "two\n");
        fs::write(dir.path().join("bin.dat"), [0u8, 9, 9, 255]).expect("binary");
        let to = take(&repo, &scratch.path().join("index.tmp"))
            .await
            .expect("takes");
        let patch = diff(&repo, &from, &to, false).await.expect("diff");
        assert!(patch.contains("-one\n+two\n"), "{patch}");
        assert!(patch.contains("GIT binary patch"), "{patch}");
        let stat = diff(&repo, &from, &to, true).await.expect("stat");
        assert!(
            stat.contains("a.txt") && stat.contains("2 files changed"),
            "{stat}"
        );
        let missing = "0".repeat(from.len());
        let err = diff(&repo, &from, &missing, false)
            .await
            .expect_err("fails");
        assert!(
            matches!(&err, SnapshotError::Git { stderr, .. } if !stderr.is_empty()),
            "{err}"
        );
    }

    /// A tree or commit ID that is not a full hexadecimal object ID (an
    /// option, a revision expression, an abbreviation) never reaches git:
    /// nothing it would make git do happens.
    #[tokio::test]
    async fn ids_from_records_must_be_object_ids() {
        let dir = init();
        write(dir.path(), "a.txt", "one\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (repo, tree) = snap(&dir, &scratch).await;
        let written = scratch.path().join("written.patch");
        let option = format!("--output={}", written.display());
        let upper = tree.to_uppercase();
        let bad = [
            option.as_str(),
            "nonsense",
            "HEAD",
            "HEAD~1",
            &tree[..12],
            upper.as_str(),
            "",
        ];
        for id in bad {
            for (from, to) in [(id, tree.as_str()), (tree.as_str(), id)] {
                let err = diff(&repo, from, to, false).await.expect_err("refused");
                assert!(
                    matches!(err, SnapshotError::NotAnObjectId(_)),
                    "{id}: {err}"
                );
            }
            let err = keep(&repo, "r", 1, id).await.expect_err("refused");
            assert!(
                matches!(err, SnapshotError::NotAnObjectId(_)),
                "{id}: {err}"
            );
            let into = scratch.path().join("clone");
            let err = scratch_clone(&repo, id, &into).await.expect_err("refused");
            assert!(
                matches!(err, SnapshotError::NotAnObjectId(_)),
                "{id}: {err}"
            );
            let _ = fs::remove_dir_all(&into);
        }
        assert!(!written.exists());
        assert!(is_object_id(&tree));
        assert!(is_object_id(&"a".repeat(64)));
        assert!(!is_object_id(&"a".repeat(41)));
        // A good ID still works, through `--end-of-options`.
        let commit = keep(&repo, "r", 1, &tree).await.expect("kept");
        assert_eq!(kept(&repo, "r", 1).await.expect("found"), commit);
        let into = scratch.path().join("clone");
        scratch_clone(&repo, &commit, &into).await.expect("cloned");
        assert_eq!(fs::read_to_string(into.join("a.txt")).expect("a"), "one\n");
    }

    /// A `cwd_rel` read back from a record is joined to a folder only when
    /// it is a plain relative path: an absolute one or one with `..` never
    /// names a folder outside the clone, and the clone creates none there.
    #[tokio::test]
    async fn a_cwd_rel_that_is_not_plain_relative_is_never_joined() {
        let dir = init();
        write(dir.path(), "a.txt", "a\n");
        commit_all(dir.path());
        let scratch = TempDir::new("octet-fleet-scratch");
        let (mut repo, tree) = snap(&dir, &scratch).await;
        let commit = keep(&repo, "r", 1, &tree).await.expect("kept");
        let outside = scratch.path().join("outside");
        let absolute = outside.join("made");
        for bad in [
            absolute.clone(),
            PathBuf::from("../outside/made"),
            PathBuf::from("sub/../../outside/made"),
            PathBuf::from("./sub"),
        ] {
            assert!(!is_plain_relative(&bad), "{}", bad.display());
            repo.cwd_rel.clone_from(&bad);
            let err = repo.cwd_in(&repo.top).expect_err("refused");
            assert!(matches!(err, SnapshotError::NotRelative(_)), "{err}");
            let into = scratch.path().join("clone");
            let err = scratch_clone(&repo, &commit, &into)
                .await
                .expect_err("refused");
            assert!(matches!(err, SnapshotError::NotRelative(_)), "{err}");
            assert!(!outside.exists(), "{}", bad.display());
            let _ = fs::remove_dir_all(&into);
        }
        for good in ["", "sub", "sub/deep"] {
            assert!(is_plain_relative(Path::new(good)), "{good}");
            repo.cwd_rel = PathBuf::from(good);
            let want = if good.is_empty() {
                repo.top.clone()
            } else {
                repo.top.join(good)
            };
            assert_eq!(repo.cwd_in(&repo.top).expect("joined"), want);
        }
    }

    #[tokio::test]
    async fn paths_with_spaces_and_unicode() {
        let dir = init();
        let names = [
            "a b.txt",
            "héllo wörld/ñ 日本.txt",
            "line\nbreak.txt",
            "-dash.txt",
            "tab\there.txt",
        ];
        for name in names {
            write(dir.path(), name, "v1\n");
        }
        commit_all(dir.path());
        sh(
            dir.path(),
            &[
                "update-index",
                "--assume-unchanged",
                "--",
                "line\nbreak.txt",
                "héllo wörld/ñ 日本.txt",
            ],
        );
        for name in names {
            write(dir.path(), name, "v2\n");
        }
        write(dir.path(), "new ünï.txt", "n\n");
        let scratch = TempDir::new("octet-fleet-scratch");
        let (_, tree) = snap(&dir, &scratch).await;
        let mut expected: Vec<String> = names.iter().map(ToString::to_string).collect();
        expected.push("new ünï.txt".into());
        expected.sort();
        assert_eq!(paths(dir.path(), &tree), expected);
        for name in names {
            assert_eq!(show(dir.path(), &tree, name), "v2", "{name:?}");
        }
    }
}
