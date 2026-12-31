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

/// How long one `git worktree list` may run before it is killed.
const LIMIT: Duration = Duration::from_secs(5);

/// The worktrees strictly inside `cwd`, as paths under `cwd`; none when it is
/// in no repository, or without git. It only reads, and runs nothing the
/// repository's configuration names.
///
/// # Errors
///
/// When git does not answer in time, or cannot list them.
pub(super) async fn inside(cwd: &Path) -> Result<Vec<PathBuf>, String> {
    inside_by(Path::new("git"), cwd).await
}

/// [`inside`], with the git at `git`.
async fn inside_by(git: &Path, cwd: &Path) -> Result<Vec<PathBuf>, String> {
    // `-z` came with git 2.36. Without it a folder's name may hold no
    // newline, or its worktree is missed.
    let (listed, end) = match list(git, cwd, &["-z"]).await {
        Err(_) => (list(git, cwd, &[]).await?, b'\n'),
        Ok(listed) => (listed, 0),
    };
    // git names real folders.
    let real = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    Ok(listed
        .split(|byte| *byte == end)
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

/// What `git worktree list --porcelain` prints in `cwd`, given `more`
/// options; nothing outside a repository, or without git.
async fn list(git: &Path, cwd: &Path, more: &[&str]) -> Result<Vec<u8>, String> {
    let mut git = tokio::process::Command::new(git);
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git.args(["-c", "core.fsmonitor=false"])
        .args(["worktree", "list", "--porcelain"])
        .args(more)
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
    if listed.status.success() {
        Ok(listed.stdout)
    } else if String::from_utf8_lossy(&listed.stderr).contains("not a git repository") {
        Ok(Vec::new())
    } else {
        Err(format!("git {}", listed.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_git_without_z_lists_the_worktrees_too() {
        let dir = octet_testkit::TempDir::new("octet-worktrees");
        let repository = dir.path().join("w");
        std::fs::create_dir_all(&repository).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "a"],
            &["worktree", "add", "-q", ".worktrees/x y", "-b", "x"],
        ] {
            let done = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .current_dir(&repository)
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
        }
        // git before 2.36, as it answers an option it does not know.
        let old = octet_testkit::write_script(
            dir.path(),
            "git",
            "for a in \"$@\"; do [ \"$a\" = -z ] && { echo \"error: unknown switch \\`z'\" >&2; exit 129; }; done\n\
             exec git \"$@\"",
        );
        let found = Ok(vec![repository.join(".worktrees/x y")]);
        assert_eq!(inside_by(Path::new("git"), &repository).await, found);
        assert_eq!(inside_by(&old, &repository).await, found);
        // One that fails either way says so; outside a repository there are none.
        let broken = octet_testkit::write_script(dir.path(), "broken", "exit 3");
        let failed = inside_by(&broken, &repository).await;
        assert_eq!(failed, Err("git exit status: 3".to_owned()));
        assert_eq!(inside_by(&old, dir.path()).await, Ok(Vec::new()));
    }
}
