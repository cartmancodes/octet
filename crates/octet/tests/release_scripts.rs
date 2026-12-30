//! The release workflow's shell steps, run against a fake `gh`.
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    reason = "test code: an unwrap that fails is the test failing"
)]
use std::{path::Path, process::Command};

fn script(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts")
        .join(name)
}

fn folder(prefix: &str) -> octet_testkit::TempDir {
    let dir = octet_testkit::TempDir::new(prefix);
    std::fs::create_dir_all(dir.path()).unwrap();
    dir
}

/// Keeps a command's `git` from reading the user's global or the system's git config (signing,
/// hooks, templates, a default branch), so a scratch repository behaves the same on every machine.
fn without_user_git_config(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

/// Runs `git` in `dir` with a fixed identity and no signing; the trimmed standard output.
fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    let out = without_user_git_config(&mut command)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository whose master has one commit that names version 0.2.0-rc1,
/// with `origin/master` at that commit (what a full checkout in CI has).
fn tagged_repository() -> octet_testkit::TempDir {
    let dir = folder("octet-release-tag");
    git(dir.path(), &["init", "-q", "-b", "master"]);
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"octet\"\nversion = \"0.2.0-rc1\"\n",
    )
    .unwrap();
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "one"]);
    git(
        dir.path(),
        &["update-ref", "refs/remotes/origin/master", "HEAD"],
    );
    dir
}

fn check(dir: &Path, tag: &str) -> std::process::Output {
    let mut command = Command::new(script("release-tag-check.sh"));
    without_user_git_config(&mut command)
        .args([tag, "Cargo.toml"])
        .current_dir(dir)
        .output()
        .unwrap()
}

#[test]
fn the_tag_must_name_the_crate_version() {
    let dir = tagged_repository();
    git(dir.path(), &["tag", "v0.2.0-rc1"]);
    git(dir.path(), &["tag", "v0.2.0"]);
    assert!(check(dir.path(), "v0.2.0-rc1").status.success());
    let wrong = check(dir.path(), "v0.2.0");
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("does not match"));
}

#[test]
fn the_tagged_commit_must_be_on_origin_master() {
    let dir = tagged_repository();
    git(dir.path(), &["checkout", "-q", "-b", "side"]);
    std::fs::write(dir.path().join("side.txt"), "x").unwrap();
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "side"]);
    git(dir.path(), &["tag", "v0.2.0-rc1"]);
    let off = check(dir.path(), "v0.2.0-rc1");
    assert!(!off.status.success());
    assert!(String::from_utf8_lossy(&off.stderr).contains("not on origin/master"));
    // Once master has that commit, the same tag passes.
    git(
        dir.path(),
        &["update-ref", "refs/remotes/origin/master", "HEAD"],
    );
    assert!(check(dir.path(), "v0.2.0-rc1").status.success());
}

#[test]
fn a_missing_tag_or_missing_origin_master_fails_closed() {
    let dir = tagged_repository();
    let none = check(dir.path(), "v0.2.0-rc1");
    assert!(!none.status.success(), "a tag that does not exist");
    git(dir.path(), &["tag", "v0.2.0-rc1"]);
    git(
        dir.path(),
        &["update-ref", "-d", "refs/remotes/origin/master"],
    );
    let shallow = check(dir.path(), "v0.2.0-rc1");
    assert!(!shallow.status.success());
    assert!(String::from_utf8_lossy(&shallow.stderr).contains("origin/master is not in"));
}

/// Runs the publish script for `tag` with a fake `gh` whose `release view`
/// exits `view_exit` and lists `assets` as the release's files; whether the
/// script succeeded and the `gh` calls it made.
fn publish_with(tag: &str, view_exit: i32, assets: &str) -> (bool, Vec<String>) {
    let dir = folder("octet-release-publish");
    let bin = dir.path().join("bin");
    let dist = dir.path().join("dist");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("octet.tar.gz"), "x").unwrap();
    let log = dir.path().join("gh.log");
    octet_testkit::write_script(
        &bin,
        "gh",
        "echo \"$*\" >> \"$GH_LOG\"\n\
         if [ \"$1 $2\" = \"release view\" ]; then\n\
         case \" $* \" in *\" --json \"*) printf '%s\\n' \"$GH_ASSETS\";; esac\n\
         exit \"$GH_VIEW_EXIT\"; fi",
    );
    let path = octet_testkit::path_with(&bin);
    let status = Command::new(script("release-publish.sh"))
        .args([tag, dist.to_str().unwrap()])
        .env("PATH", path)
        .env("GH_LOG", &log)
        .env("GH_VIEW_EXIT", view_exit.to_string())
        .env("GH_ASSETS", assets)
        .env("GITHUB_REPOSITORY", "owner/octet")
        .status()
        .unwrap();
    let calls = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    (status.success(), calls)
}

/// `publish_with` for a run that must succeed.
fn publish(tag: &str, view_exit: i32) -> Vec<String> {
    let (ok, calls) = publish_with(tag, view_exit, "");
    assert!(ok, "{calls:?}");
    calls
}

#[test]
fn a_new_release_is_created_and_a_dash_makes_it_a_pre_release() {
    let calls = publish("v0.2.0", 1);
    assert!(calls[1].starts_with("release create v0.2.0 "), "{calls:?}");
    assert!(!calls[1].contains("--prerelease"));
    let calls = publish("v0.2.0-rc1", 1);
    assert!(calls[1].ends_with("--prerelease"), "{calls:?}");
}

#[test]
fn a_rerun_adds_files_to_an_existing_release_without_replacing_any() {
    let (ok, calls) = publish_with("v0.2.0", 0, "other.tar.gz");
    assert!(ok, "{calls:?}");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[2].starts_with("release upload v0.2.0 "));
    assert!(!calls[2].contains("--clobber"), "{calls:?}");
}

#[test]
fn a_file_the_release_already_has_is_an_error_and_nothing_is_uploaded() {
    let (ok, calls) = publish_with("v0.2.0", 0, "other.tar.gz\noctet.tar.gz");
    assert!(!ok, "{calls:?}");
    assert!(
        calls.iter().all(|call| !call.starts_with("release upload")),
        "{calls:?}"
    );
}
