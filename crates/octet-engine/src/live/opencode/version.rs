//! Which opencode Octet starts: 1.x and 2.x take other arguments, ask for
//! permission by other rules, and run commands and plugins differently, so
//! Octet asks the CLI for its version before it starts one.
use super::commands::unnamed_output;
use crate::live::Config;
use std::{
    io::{Read as _, Seek as _},
    path::Path,
    process::Stdio,
    time::Duration,
};

/// How long `opencode --version` may run before it is killed (2.7.0 takes
/// under 0.1 s; macOS can spend seconds scanning a CLI just updated).
const VERSION_LIMIT: Duration = Duration::from_secs(10);
/// The most bytes of its output Octet reads.
const MAX_OUTPUT: u64 = 4096;

/// The two kinds of opencode Octet starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    /// 1.x, and the versions before it.
    One,
    /// 2.0 and later; and any version Octet cannot read, since Octet then
    /// assumes the one under which it relies on opencode for less.
    Two,
}

/// The generation of the opencode whose version is `text`: what `opencode
/// --version` prints (`1.18.25`, `opencode v2.7.0`), or the version its
/// `initialize` reply names.
pub(super) fn generation(text: &str) -> Generation {
    let text = text.trim();
    let version = text.strip_prefix("opencode ").unwrap_or(text);
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut parts = version.split('.');
    let major = parts.next().filter(|major| is_number(major));
    let minor = parts.next().filter(|minor| is_number(minor));
    let one_word = !version.contains(char::is_whitespace);
    match (major.map(str::parse::<u32>), minor) {
        (Some(Ok(0 | 1)), Some(_)) if one_word => Generation::One,
        _ => Generation::Two,
    }
}

/// Whether `part` is digits alone.
fn is_number(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
}

/// The generation of `config`'s opencode: the one its connection read as it
/// was prepared, so every step of one launch goes by the same; read now for
/// a caller without a connection (the protocol gate).
pub(super) fn of(config: &Config) -> Generation {
    config.opencode.unwrap_or_else(|| read(config))
}

/// Runs `opencode --version` for `config`: once per connection, since the
/// CLI may have been updated since the last. It blocks, for at most
/// [`VERSION_LIMIT`].
pub(super) fn read(config: &Config) -> Generation {
    let (binary, cwd) = (config.binary.clone(), config.cwd.clone());
    let printed = super::blocking(async move { printed(&binary, &cwd).await }).flatten();
    generation(printed.as_deref().unwrap_or_default())
}

/// What `binary --version` prints when run in `cwd`; `None` when it does not
/// start, fails, or takes too long. It gets a process group of its own,
/// killed with whatever it started (see [`octet_proc::GroupLeader`]).
async fn printed(binary: &Path, cwd: &Path) -> Option<String> {
    let mut file = unnamed_output("version").ok()?;
    let stdout = file.try_clone().ok()?;
    let mut version = octet_proc::GroupLeader::new(
        tokio::process::Command::new(binary)
            .arg("--version")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .ok()?,
    );
    let exited = version.exited_within(VERSION_LIMIT).await;
    version.kill_group();
    if !exited || !version.child().wait().await.ok()?.success() {
        return None;
    }
    let mut text = String::new();
    file.seek(std::io::SeekFrom::Start(0)).ok()?;
    file.take(MAX_OUTPUT).read_to_string(&mut text).ok()?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generation_is_the_major_version_and_unreadable_ones_are_the_later() {
        for one in [
            "1.18.25",
            "1.18.25\n",
            "v1.0.0",
            "opencode v1.99.0",
            "0.15.3",
        ] {
            assert_eq!(generation(one), Generation::One, "{one:?}");
        }
        for two in [
            "opencode v2.7.0",
            "2.7.0",
            "2.0.0",
            "2.0.0-beta.1",
            "3.1.0",
            "10.1.0",
            "",
            "garbage",
            "1",
            "1.",
            "1.x",
            "error 1.18.25",
            "1.18.25\nopencode v2.7.0",
            "99999999999999999999999.1.0",
        ] {
            assert_eq!(generation(two), Generation::Two, "{two:?}");
        }
    }
}
