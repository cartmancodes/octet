//! The git worktrees inside a workspace, which opencode 2.x would remove
//! unasked in accept-edits (see `edits_in`).
use std::{
    ffi::OsStr,
    io::ErrorKind,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

/// How long `git worktree list` may run before it is killed.
const LIMIT: Duration = Duration::from_secs(5);

/// The worktrees strictly inside `cwd`, as paths under `cwd`; none when it is
/// in no repository, or without git. It only reads, and runs nothing the
/// repository's configuration names.
///
/// # Errors
///
/// When git does not answer in time, or cannot list them.
pub(super) async fn inside(cwd: &Path) -> Result<Vec<PathBuf>, String> {
    let mut git = tokio::process::Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git.args(["-c", "core.fsmonitor=false"])
        .args(["worktree", "list", "--porcelain", "-z"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let listed = match tokio::time::timeout(LIMIT, git.output()).await {
        Err(_) => return Err("git took too long".to_owned()),
        Ok(Err(error)) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(Err(error)) => return Err(format!("git did not start: {error}")),
        Ok(Ok(listed)) => listed,
    };
    if !listed.status.success() {
        let none = String::from_utf8_lossy(&listed.stderr).contains("not a git repository");
        return if none {
            Ok(Vec::new())
        } else {
            Err(format!("git {}", listed.status))
        };
    }
    // git names real folders.
    let real = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    Ok(listed
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|line| line.strip_prefix(b"worktree "))
        .filter_map(|folder| {
            Path::new(OsStr::from_bytes(folder))
                .strip_prefix(&real)
                .ok()
        })
        .filter(|within| !within.as_os_str().is_empty())
        .map(|within| cwd.join(within))
        .collect())
}
