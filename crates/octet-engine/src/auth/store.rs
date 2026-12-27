//! Where the Claude key is kept: the operating system's keychain (macOS
//! `security`, Linux `secret-tool`) when there is one, else a private file in
//! Octet's data folder. The key reaches those tools only on their standard
//! input, never as an argument.
use super::{Secret, StoreKind, check_key, write_private};
use std::{
    fmt,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// What the key is filed under, as the service (macOS) or attribute (Linux).
const SERVICE: &str = "dev.octet.claude-key";
/// A service name nothing is stored under, for asking whether a Secret Service
/// is there without being able to read a secret.
#[cfg(any(target_os = "linux", test))]
const PROBE_SERVICE: &str = "dev.octet.availability-probe";
/// The account (macOS) or attribute (Linux) the key is filed under.
const ACCOUNT: &str = "octet";
/// The name of the file store's file inside the data folder.
const FILE: &str = "claude.key";
/// The macOS tool.
const SECURITY: &str = "/usr/bin/security";
/// The Linux tool's name.
const SECRET_TOOL: &str = "secret-tool";
/// Where the Linux tool is looked for, in this order: system folders only,
/// never `PATH`, so a folder early in `PATH` cannot put a program of its own
/// where the key is sent (macOS runs the absolute [`SECURITY`] the same way).
const SYSTEM_BIN: [&str; 4] = [
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/run/current-system/sw/bin",
];
/// The default Nix profile's programs, looked in after [`SYSTEM_BIN`] when
/// root owns it (a multi-user Nix install).
const NIX_DEFAULT_BIN: &str = "/nix/var/nix/profiles/default/bin";
/// Where NixOS keeps each user's profile, `<this>/<user>/bin`, looked in when
/// root owns it.
const NIX_PER_USER: &str = "/etc/profiles/per-user";
/// What `security` exits with when it finds no such item.
const MAC_NOT_FOUND: i32 = 44;
/// What `security` exits with when the keychain wants the user at the Mac.
const MAC_INTERACTION: [i32; 2] = [36, 51];
/// How long a keychain tool may take. A locked keychain can raise an unlock
/// prompt and wait for someone who is not there; past this the tool is
/// stopped and the session gets an error instead of waiting for ever.
pub const TOOL_DEADLINE: Duration = Duration::from_secs(10);

/// Why the key could not be read, written or cleared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// This machine has no keychain Octet can use.
    Unavailable,
    /// The keychain is locked; the text says what the tool reported.
    Locked(String),
    /// The tool did not finish within [`TOOL_DEADLINE`]; it was stopped.
    TimedOut,
    /// Anything else, as a sentence for the user.
    Failed(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("No keychain is available on this machine"),
            Self::Locked(_) => {
                f.write_str("The keychain is locked: unlock it (log in at the Mac) and try again")
            }
            Self::TimedOut => f.write_str(
                "The keychain did not answer within 10 seconds and may be locked: unlock it and try again",
            ),
            Self::Failed(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for StoreError {}

/// A place the one key is kept.
pub trait KeyStore: Send + Sync {
    /// Which store this is.
    fn kind(&self) -> StoreKind;

    /// The stored key; `None` when there is none.
    ///
    /// # Errors
    ///
    /// When the store cannot be read.
    fn read(&self) -> Result<Option<Secret>, StoreError>;

    /// Stores the key, replacing any old one.
    ///
    /// # Errors
    ///
    /// When the store cannot be written.
    fn write(&self, key: &Secret) -> Result<(), StoreError>;

    /// Removes the key; there being none is fine.
    ///
    /// # Errors
    ///
    /// When the store cannot be changed.
    fn clear(&self) -> Result<(), StoreError>;
}

/// A tool to run. These are built apart from running them so tests can check
/// them without a keychain. The key may be in `stdin`, and nowhere else.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The program to run.
    pub program: &'static str,
    /// Its arguments.
    pub args: Vec<String>,
    /// What to send it on standard input.
    pub stdin: Option<String>,
}

impl fmt::Debug for ToolCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolCall")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("stdin", &self.stdin.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// The macOS call that stores `key`: one `add-generic-password` command, fed
/// to an interactive `security` so the key is not in its arguments.
pub fn mac_write(key: &Secret) -> ToolCall {
    ToolCall {
        program: SECURITY,
        args: strings(&["-i"]),
        stdin: Some(format!(
            "add-generic-password -U -s {SERVICE} -a {ACCOUNT} -w {}\n",
            key.expose()
        )),
    }
}

/// The macOS call that prints the stored key.
pub fn mac_read() -> ToolCall {
    ToolCall {
        program: SECURITY,
        args: strings(&["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"]),
        stdin: None,
    }
}

/// The macOS call that deletes the stored key.
pub fn mac_clear() -> ToolCall {
    ToolCall {
        program: SECURITY,
        args: strings(&["delete-generic-password", "-s", SERVICE, "-a", ACCOUNT]),
        stdin: None,
    }
}

/// The Linux tool's absolute path, found in [`tool_folders`] once.
fn secret_tool() -> &'static str {
    static FOUND: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| {
        installed_in(tool_folders(), SECRET_TOOL)
            .to_string_lossy()
            .into_owned()
    })
}

/// The name `/etc/passwd` gives the process's own uid, which is the owner
/// the kernel shows for `/proc/self` (Linux; elsewhere there is none). The
/// uid is the kernel's and the file is root's, so neither `$USER` nor
/// another user can change which name this is.
fn own_user_name() -> Option<std::ffi::OsString> {
    use std::os::unix::fs::MetadataExt as _;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    let passwd = Path::new("/etc/passwd");
    if std::fs::metadata(passwd).ok()?.uid() != 0 {
        return None;
    }
    user_named(&std::fs::read(passwd).ok()?, uid)
}

/// The name of the first `passwd`-format line whose uid is `uid`.
fn user_named(passwd: &[u8], uid: u32) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt as _;
    passwd.split(|byte| *byte == b'\n').find_map(|line| {
        let mut fields = line.split(|byte| *byte == b':');
        let name = fields.next().filter(|name| !name.is_empty())?;
        let _password = fields.next()?;
        let id: u32 = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        (id == uid).then(|| std::ffi::OsStr::from_bytes(name).to_owned())
    })
}

/// Whether `folder` (links followed) is root's alone: owned by root, and
/// writable by neither its group nor others, so no other user can put a
/// program in it.
fn root_owned(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(folder)
        .is_ok_and(|meta| meta.is_dir() && only_root_writes(meta.uid(), meta.mode()))
}

/// Whether an owner `uid` and permission bits `mode` leave writing to root
/// alone.
fn only_root_writes(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

/// `<base>/<name>/bin`, the NixOS per-user profile's folder, when `name` is
/// a plain file name (its own last component, so `a/.`, `a/` and `..` are
/// not) and root owns the folder.
fn per_user_bin(base: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    let plain = Path::new(name).file_name() == Some(name);
    let folder = base.join(name).join("bin");
    (plain && root_owned(&folder)).then_some(folder)
}

/// Every folder the Linux tool is looked for in, in order, found once:
/// [`SYSTEM_BIN`], then the user's NixOS per-user profile
/// ([`NIX_PER_USER`]`/<name>/bin`, the name from [`own_user_name`]) and the
/// default Nix profile ([`NIX_DEFAULT_BIN`]), each only when it is root's
/// alone ([`root_owned`]).
fn tool_folders() -> &'static [PathBuf] {
    static FOLDERS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    FOLDERS.get_or_init(|| {
        let mut folders: Vec<PathBuf> = SYSTEM_BIN.iter().map(PathBuf::from).collect();
        folders
            .extend(own_user_name().and_then(|name| per_user_bin(Path::new(NIX_PER_USER), &name)));
        let default = Path::new(NIX_DEFAULT_BIN);
        if root_owned(default) {
            folders.push(default.to_path_buf());
        }
        folders
    })
}

/// `error` from running `program`, said plainly when it is the Linux tool
/// missing from every one of `folders`: the keychain was chosen when the key
/// was stored, so this is no longer "no keychain on this machine", and the
/// way out is the file store's setting.
fn tool_missing(program: &str, error: StoreError, folders: &[PathBuf]) -> StoreError {
    if error != StoreError::Unavailable || program == SECURITY {
        return error;
    }
    let searched = folders
        .iter()
        .map(|folder| folder.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    StoreError::Failed(format!(
        "The key is kept in the keychain, but {SECRET_TOOL} is in none of {searched}: \
         install it there, or keep the key in a file instead: add \"key_store\": \"file\" \
         to settings.json in Octet's data folder, then run octet auth set-key again"
    ))
}

/// `name` in the first of `folders` that holds it as a file; else in the
/// first folder, a path that does not run, so the tool counts as missing.
fn installed_in<P: AsRef<Path>>(folders: &[P], name: &str) -> PathBuf {
    folders
        .iter()
        .map(|folder| folder.as_ref().join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            folders
                .first()
                .map_or(Path::new(SYSTEM_BIN[0]), AsRef::as_ref)
                .join(name)
        })
}

/// The Linux call that stores `key`, which `secret-tool` reads from stdin.
pub fn linux_write(key: &Secret) -> ToolCall {
    ToolCall {
        program: secret_tool(),
        args: strings(&[
            "store",
            "--label=Octet Claude key",
            "service",
            SERVICE,
            "account",
            ACCOUNT,
        ]),
        stdin: Some(key.expose().to_owned()),
    }
}

/// The Linux call that prints the stored key.
pub fn linux_read() -> ToolCall {
    ToolCall {
        program: secret_tool(),
        args: strings(&["lookup", "service", SERVICE, "account", ACCOUNT]),
        stdin: None,
    }
}

/// The Linux call that deletes the stored key.
pub fn linux_clear() -> ToolCall {
    ToolCall {
        program: secret_tool(),
        args: strings(&["clear", "service", SERVICE, "account", ACCOUNT]),
        stdin: None,
    }
}

/// The text with every key-looking word replaced by its redacted form.
fn without_keys(text: &str) -> String {
    text.split_inclusive(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|piece| {
            let word = piece
                .trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'));
            // A key may be glued to what comes before it, as in `-wsk-ant-…`.
            if let Some(start) = word.find("sk-ant-") {
                let key = &word[start..];
                let shown = if key.chars().count() >= 40 {
                    Secret(key.to_owned()).redacted()
                } else {
                    "sk-ant-…".to_owned()
                };
                format!("{}{shown}{}", &word[..start], &piece[word.len()..])
            } else {
                piece.to_owned()
            }
        })
        .collect()
}

/// What a tool's failure means. A message that holds a key comes back with
/// the key replaced by its redacted form.
pub fn classify(program: &str, status: i32, stderr: &str) -> StoreError {
    let stderr = without_keys(stderr);
    let first = stderr.lines().next().unwrap_or("").trim().to_owned();
    let mac = program == SECURITY;
    if stderr.contains("User interaction is not allowed")
        || (mac && MAC_INTERACTION.contains(&status) && stderr.contains("interaction"))
    {
        return StoreError::Locked(first);
    }
    // "No such secret collection" is not here: a service answered, so it exists.
    let missing_service = [
        "was not provided by any .service files",
        "Cannot autolaunch",
    ];
    if missing_service.iter().any(|text| stderr.contains(text)) {
        return StoreError::Unavailable;
    }
    if first.is_empty() {
        StoreError::Failed(format!("{program} failed with status {status}"))
    } else {
        StoreError::Failed(first)
    }
}

/// What `lookup` and `find` printed, as a key, or nothing when there was no
/// key to find.
fn read_outcome(
    program: &str,
    status: i32,
    stdout: &str,
    stderr: &str,
) -> Result<Option<Secret>, StoreError> {
    let mac = program == SECURITY;
    if status == 0 {
        return check_key(stdout).map(Some).map_err(|_| {
            StoreError::Failed(
                "The keychain holds something that is not an Anthropic key: run octet auth set-key again"
                    .to_owned(),
            )
        });
    }
    let none_found = if mac {
        status == MAC_NOT_FOUND
    } else {
        status == 1 && stdout.trim().is_empty() && stderr.trim().is_empty()
    };
    if none_found {
        Ok(None)
    } else {
        Err(classify(program, status, stderr))
    }
}

/// Whether a store call worked. `security -i` can report a failed command on
/// its standard error and still exit cleanly, so any message there is a failure.
/// Input that did not all reach the tool is a failure too: `security -i` given
/// nothing exits cleanly and says nothing.
fn write_outcome(
    program: &str,
    status: i32,
    stderr: &str,
    input_sent: bool,
) -> Result<(), StoreError> {
    let quiet = program != SECURITY || stderr.trim().is_empty();
    if status == 0 && quiet {
        if input_sent {
            Ok(())
        } else {
            // A clean exit proves nothing when the tool may not have seen the key.
            Err(StoreError::Failed(format!(
                "Could not send the key to {program}"
            )))
        }
    } else {
        Err(classify(program, status, stderr))
    }
}

/// Whether a clear worked; there being no key to clear is fine.
fn clear_outcome(program: &str, status: i32, stderr: &str) -> Result<(), StoreError> {
    if status == 0 || (program == SECURITY && status == MAC_NOT_FOUND) {
        Ok(())
    } else {
        Err(classify(program, status, stderr))
    }
}

/// What a finished tool left: its exit status, standard output and standard error.
struct Done {
    status: i32,
    stdout: String,
    stderr: String,
    /// Whether all of the input reached the tool.
    input_sent: bool,
}

/// Runs a call with its stdin piped and its output captured, within
/// [`TOOL_DEADLINE`].
fn run(call: &ToolCall) -> Result<Done, StoreError> {
    run_within(call, TOOL_DEADLINE)
}

/// [`run`] with the deadline given. Input and output go through threads, so a
/// tool that neither reads nor exits cannot hold this past `deadline`; then
/// it is killed and reaped.
fn run_within(call: &ToolCall, deadline: Duration) -> Result<Done, StoreError> {
    let failed = |error: std::io::Error| {
        StoreError::Failed(format!("Could not run {}: {error}", call.program))
    };
    let mut child = Command::new(call.program)
        .args(&call.args)
        .stdin(if call.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                StoreError::Unavailable
            } else {
                failed(error)
            }
        })?;
    // The pipe closes when `stdin` drops, which is how the tool sees the end.
    let writer = match (call.stdin.clone(), child.stdin.take()) {
        (Some(text), Some(mut stdin)) => {
            let (send, receive) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = send.send(stdin.write_all(text.as_bytes()).is_ok());
            });
            Some(receive)
        }
        _ => None,
    };
    let reader = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            let _ = send.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        receive
    };
    let stdout = reader(child.stdout.take().map(|p| Box::new(p) as Box<_>));
    let stderr = reader(child.stderr.take().map(|p| Box::new(p) as Box<_>));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            // The threads end as their pipes close; nothing waits for them.
            return Err(StoreError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let remaining = || deadline.saturating_sub(started.elapsed());
    let input_sent = writer.is_none_or(|writer| writer.recv_timeout(remaining()).unwrap_or(false));
    // Something the tool started could hold its output open; the deadline
    // bounds that wait too.
    let collect = |pipe: &std::sync::mpsc::Receiver<String>| {
        pipe.recv_timeout(remaining())
            .map_err(|_| StoreError::TimedOut)
    };
    Ok(Done {
        status: status.code().unwrap_or(-1),
        stdout: collect(&stdout)?,
        stderr: collect(&stderr)?,
        input_sent,
    })
}

/// The calls this operating system's keychain tool takes.
struct Calls {
    write: fn(&Secret) -> ToolCall,
    read: fn() -> ToolCall,
    clear: fn() -> ToolCall,
}

#[cfg(target_os = "macos")]
static CALLS: Option<Calls> = Some(Calls {
    write: mac_write,
    read: mac_read,
    clear: mac_clear,
});
#[cfg(target_os = "linux")]
static CALLS: Option<Calls> = Some(Calls {
    write: linux_write,
    read: linux_read,
    clear: linux_clear,
});
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
static CALLS: Option<Calls> = None;

/// The operating system's keychain, through its command-line tool.
struct Keychain;

impl Keychain {
    fn calls() -> Result<&'static Calls, StoreError> {
        CALLS.as_ref().ok_or(StoreError::Unavailable)
    }

    /// Runs `call` for a keychain that was chosen before; a Linux tool gone
    /// since then is said plainly (see [`tool_missing`]).
    fn run(call: &ToolCall) -> Result<Done, StoreError> {
        run(call).map_err(|error| tool_missing(call.program, error, tool_folders()))
    }
}

impl KeyStore for Keychain {
    fn kind(&self) -> StoreKind {
        StoreKind::Keychain
    }

    fn read(&self) -> Result<Option<Secret>, StoreError> {
        let call = (Self::calls()?.read)();
        let done = Self::run(&call)?;
        read_outcome(call.program, done.status, &done.stdout, &done.stderr)
    }

    fn write(&self, key: &Secret) -> Result<(), StoreError> {
        let call = (Self::calls()?.write)(key);
        let done = Self::run(&call)?;
        write_outcome(call.program, done.status, &done.stderr, done.input_sent)
    }

    fn clear(&self) -> Result<(), StoreError> {
        let call = (Self::calls()?.clear)();
        let done = Self::run(&call)?;
        clear_outcome(call.program, done.status, &done.stderr)
    }
}

/// A private file in the data folder.
struct FileStore {
    dir: PathBuf,
}

impl FileStore {
    fn path(&self) -> PathBuf {
        key_file(&self.dir)
    }
}

impl KeyStore for FileStore {
    fn kind(&self) -> StoreKind {
        StoreKind::File
    }

    fn read(&self) -> Result<Option<Secret>, StoreError> {
        let path = self.path();
        let failed = |what: &str| StoreError::Failed(format!("{}: {what}", path.display()));
        let mode = match std::fs::metadata(&path) {
            Ok(meta) => meta.permissions().mode(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failed(&format!("could not be read: {error}"))),
        };
        if mode & 0o077 != 0 {
            return Err(StoreError::Failed(format!(
                "{} must be readable only by you (chmod 600)",
                path.display()
            )));
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| failed(&format!("could not be read: {error}")))?;
        check_key(&text)
            .map(Some)
            .map_err(|_| failed("does not hold an Anthropic key: run octet auth set-key again"))
    }

    fn write(&self, key: &Secret) -> Result<(), StoreError> {
        std::fs::create_dir_all(&self.dir)
            .and_then(|()| write_private(&self.dir, FILE, key.expose().as_bytes()))
            .map_err(|error| {
                StoreError::Failed(format!(
                    "Could not write {}: {error}",
                    self.path().display()
                ))
            })
    }

    fn clear(&self) -> Result<(), StoreError> {
        match std::fs::remove_file(self.path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(StoreError::Failed(format!(
                "Could not remove {}: {error}",
                self.path().display()
            ))),
        }
    }
}

/// The store of this kind, with `data_dir` for the file store.
pub fn open(kind: StoreKind, data_dir: &Path) -> Box<dyn KeyStore> {
    match kind {
        StoreKind::Keychain => Box::new(Keychain),
        StoreKind::File => Box::new(FileStore {
            dir: data_dir.to_path_buf(),
        }),
    }
}

/// The keychain if this machine has one, else the file store. A keychain that
/// is there but locked or refusing is an error, never a reason to use the file.
///
/// # Errors
///
/// When a keychain service exists but cannot be used; the text says why.
pub fn pick(data_dir: &Path) -> Result<Box<dyn KeyStore>, StoreError> {
    let kind = if keychain_available()? {
        StoreKind::Keychain
    } else {
        StoreKind::File
    };
    Ok(open(kind, data_dir))
}

/// The Linux call that asks whether a Secret Service answers. It looks up
/// attributes nothing stores, so it can never print a secret.
#[cfg(any(target_os = "linux", test))]
fn linux_probe() -> ToolCall {
    ToolCall {
        program: secret_tool(),
        args: strings(&["lookup", "service", PROBE_SERVICE, "account", ACCOUNT]),
        stdin: None,
    }
}

/// What asking for a keychain service found, when it was not an error.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
enum Probe {
    /// A service answered.
    Available,
    /// There is no service to ask: no `secret-tool`, or no Secret Service on D-Bus.
    NoService,
}

/// What the probe means. It found nothing, quietly: a service answered. A
/// missing `secret-tool`, or D-Bus saying nothing provides the service, is no
/// keychain. Anything else is a service that is there and cannot be used.
#[cfg(any(target_os = "linux", test))]
fn probe_outcome(done: &Result<Done, StoreError>) -> Result<Probe, StoreError> {
    match done {
        Err(StoreError::Unavailable) => Ok(Probe::NoService),
        Err(error) => Err(error.clone()),
        Ok(done) if done.status == 0 => Ok(Probe::Available),
        Ok(done)
            if done.status == 1
                && done.stdout.trim().is_empty()
                && done.stderr.trim().is_empty() =>
        {
            Ok(Probe::Available)
        }
        Ok(done) => match classify(secret_tool(), done.status, &done.stderr) {
            StoreError::Unavailable => Ok(Probe::NoService),
            error => Err(error),
        },
    }
}

/// Whether the keychain can be used: on macOS always; on Linux when
/// `secret-tool` is installed and a Secret Service answers it; elsewhere never.
///
/// # Errors
///
/// On Linux, when a Secret Service exists but is locked or refuses.
pub fn keychain_available() -> Result<bool, StoreError> {
    #[cfg(target_os = "macos")]
    {
        Ok(true)
    }
    #[cfg(target_os = "linux")]
    {
        probe_outcome(&run(&linux_probe())).map(|probe| probe == Probe::Available)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Ok(false)
    }
}

/// Where the file store keeps the key inside `data_dir`.
pub fn key_file(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::check_key;
    use octet_testkit::TempDir;

    /// A made-up key.
    const DUMMY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";

    fn dummy() -> Secret {
        check_key(DUMMY).unwrap()
    }

    fn args(call: &ToolCall) -> Vec<&str> {
        call.args.iter().map(String::as_str).collect()
    }

    #[test]
    fn key_is_never_an_argument() {
        let key = dummy();
        let calls = [
            mac_write(&key),
            mac_read(),
            mac_clear(),
            linux_write(&key),
            linux_read(),
            linux_clear(),
        ];
        for call in &calls {
            assert!(!call.args.join(" ").contains(DUMMY), "{call:?}");
            assert!(!format!("{call:?}").contains(DUMMY), "Debug leaks the key");
        }
        for call in [&calls[0], &calls[3]] {
            assert!(call.stdin.as_deref().unwrap().contains(DUMMY));
        }
        for call in [&calls[1], &calls[2], &calls[4], &calls[5]] {
            assert_eq!(call.stdin, None);
        }
    }

    #[test]
    fn mac_write_sends_one_command_on_stdin() {
        let call = mac_write(&dummy());
        assert_eq!(call.program, "/usr/bin/security");
        assert_eq!(args(&call), ["-i"]);
        assert_eq!(
            call.stdin.as_deref(),
            Some(
                format!("add-generic-password -U -s dev.octet.claude-key -a octet -w {DUMMY}\n")
                    .as_str()
            )
        );
    }

    #[test]
    fn mac_read_and_clear_shapes() {
        let read = mac_read();
        assert_eq!(read.program, "/usr/bin/security");
        assert_eq!(
            args(&read),
            [
                "find-generic-password",
                "-s",
                "dev.octet.claude-key",
                "-a",
                "octet",
                "-w"
            ]
        );
        let clear = mac_clear();
        assert_eq!(clear.program, "/usr/bin/security");
        assert_eq!(
            args(&clear),
            [
                "delete-generic-password",
                "-s",
                "dev.octet.claude-key",
                "-a",
                "octet"
            ]
        );
    }

    #[test]
    fn linux_shapes() {
        let write = linux_write(&dummy());
        assert_eq!(
            args(&write),
            [
                "store",
                "--label=Octet Claude key",
                "service",
                "dev.octet.claude-key",
                "account",
                "octet"
            ]
        );
        assert_eq!(write.stdin.as_deref(), Some(DUMMY), "no newline");
        let attributes = ["service", "dev.octet.claude-key", "account", "octet"];
        assert_eq!(args(&linux_read()), [&["lookup"][..], &attributes].concat());
        assert_eq!(args(&linux_clear()), [&["clear"][..], &attributes].concat());
        for call in [write, linux_read(), linux_clear(), linux_probe()] {
            assert!(
                Path::new(call.program).is_absolute(),
                "{call:?} is looked up through PATH"
            );
            assert!(call.program.ends_with("/secret-tool"), "{call:?}");
        }
    }

    #[test]
    fn the_linux_tool_comes_from_a_system_folder_never_from_path() {
        let root = octet_testkit::TempDir::new("octet-store-secret-tool");
        let (first, second, empty) = (
            root.path().join("first"),
            root.path().join("second"),
            root.path().join("empty"),
        );
        for folder in [&first, &second, &empty] {
            std::fs::create_dir_all(folder).unwrap();
        }
        // A folder holding a directory of that name is passed over.
        std::fs::create_dir_all(first.join("secret-tool")).unwrap();
        let tool = octet_testkit::write_script(&second, "secret-tool", "exit 0\n");
        assert_eq!(
            installed_in(&[&empty, &first, &second], "secret-tool"),
            tool
        );
        // Not installed in any: the first folder's path, which does not run,
        // so the keychain is unavailable rather than found through PATH.
        assert_eq!(
            installed_in(&[&empty, &first], "secret-tool"),
            empty.join("secret-tool")
        );
        assert!(SYSTEM_BIN.iter().all(|folder| folder.starts_with('/')));
        assert!(!SYSTEM_BIN.iter().any(|folder| folder.starts_with("/home")));
    }

    #[test]
    fn the_nix_profile_folders_count_only_when_root_owns_them() {
        use std::os::unix::fs::MetadataExt as _;
        // The name comes from the process's own uid, never from `$USER`. A
        // uid with no name (a container run as a bare uid) has nothing to
        // compare: `id -un` fails there, and the check is skipped.
        if cfg!(target_os = "linux") {
            let id = Command::new("id").arg("-un").output().unwrap();
            if id.status.success() {
                let name = String::from_utf8(id.stdout).unwrap();
                assert_eq!(
                    own_user_name().as_deref(),
                    Some(std::ffi::OsStr::new(name.trim()))
                );
            }
        } else {
            assert_eq!(own_user_name(), None, "no /proc here");
        }
        let passwd = b"root:x:0:0::/root:/bin/sh\nbroken\n:x:7:7::/:/bin/sh\n\
                       alice:x:1000:100::/home/alice:/bin/sh\nbob:x:1001:100::/home/bob:/bin/sh";
        assert_eq!(
            user_named(passwd, 1001).as_deref(),
            Some(std::ffi::OsStr::new("bob"))
        );
        assert_eq!(user_named(passwd, 7), None, "a line with no name");
        assert_eq!(user_named(passwd, 4242), None);
        // A folder that is root's alone counts: `/usr/bin`, where there is one.
        let usr_bin = Path::new("/usr/bin").is_dir();
        if usr_bin {
            assert_eq!(
                per_user_bin(Path::new("/"), std::ffi::OsStr::new("usr")),
                Some(PathBuf::from("/usr/bin"))
            );
        }
        // One the user (or anyone else but root) owns does not; run as root
        // (a container), the test's own folder is root's, so that half is moot.
        let mine = octet_testkit::TempDir::new("octet-store-per-user");
        std::fs::create_dir_all(mine.path().join("me/bin")).unwrap();
        if std::fs::metadata(mine.path()).unwrap().uid() != 0 {
            assert_eq!(per_user_bin(mine.path(), std::ffi::OsStr::new("me")), None);
        }
        // A name that would leave the folder is refused.
        for name in ["", ".", "..", "../usr", "a/b", "usr/.", "usr/", "/usr"] {
            assert_eq!(
                per_user_bin(Path::new("/"), std::ffi::OsStr::new(name)),
                None
            );
        }
        // Root's alone: no group or other write bit either. `/tmp` is root's
        // but anyone may write in it.
        assert!(!root_owned(Path::new("/tmp")));
        if usr_bin {
            assert!(root_owned(Path::new("/usr/bin")));
        }
        for (uid, mode, alone) in [
            (0, 0o40755, true),
            (0, 0o40555, true),
            (0, 0o40775, false),
            (0, 0o40757, false),
            (0, 0o41777, false),
            (501, 0o40755, false),
        ] {
            assert_eq!(only_root_writes(uid, mode), alone, "{uid} {mode:o}");
        }
        let folders = tool_folders();
        assert_eq!(
            folders[..SYSTEM_BIN.len()],
            SYSTEM_BIN.map(PathBuf::from)[..]
        );
        for folder in &folders[SYSTEM_BIN.len()..] {
            assert_eq!(std::fs::metadata(folder).unwrap().uid(), 0, "{folder:?}");
            assert!(
                folder.starts_with("/nix/var/nix/profiles/default")
                    || folder.starts_with("/etc/profiles/per-user"),
                "{folder:?}"
            );
        }
    }

    #[test]
    fn a_chosen_keychain_whose_tool_is_gone_says_so_and_names_the_file_setting() {
        let folders = [PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
        match tool_missing(linux_read().program, StoreError::Unavailable, &folders) {
            StoreError::Failed(text) => assert_eq!(
                text,
                "The key is kept in the keychain, but secret-tool is in none of /usr/bin, /bin: \
                 install it there, or keep the key in a file instead: add \"key_store\": \"file\" \
                 to settings.json in Octet's data folder, then run octet auth set-key again"
            ),
            other => panic!("{other:?}"),
        }
        // macOS's tool, and any other failure, are left as they are.
        assert_eq!(
            tool_missing(SECURITY, StoreError::Unavailable, &folders),
            StoreError::Unavailable
        );
        assert_eq!(
            tool_missing(linux_read().program, StoreError::TimedOut, &folders),
            StoreError::TimedOut
        );
    }

    #[test]
    fn store_errors_are_classified() {
        let locked = classify(
            "/usr/bin/security",
            36,
            "security: SecKeychainItemCreateFromContent (<unknown>): User interaction is not allowed.\n",
        );
        assert!(matches!(locked, StoreError::Locked(_)), "{locked:?}");
        assert_eq!(
            locked.to_string(),
            "The keychain is locked: unlock it (log in at the Mac) and try again"
        );
        assert!(matches!(
            classify("/usr/bin/security", 51, "interaction not possible"),
            StoreError::Locked(_)
        ));
        for stderr in [
            "Cannot autolaunch D-Bus without X11 $DISPLAY",
            "The name org.freedesktop.secrets was not provided by any .service files",
        ] {
            assert!(
                matches!(classify("secret-tool", 1, stderr), StoreError::Unavailable),
                "{stderr}"
            );
        }
        // A service that answers "no such collection" is there, so this is an error.
        assert_eq!(
            classify(
                "secret-tool",
                1,
                "No such secret collection at path: /org/freedesktop/secrets/collection/login\n"
            ),
            StoreError::Failed(
                "No such secret collection at path: /org/freedesktop/secrets/collection/login"
                    .to_owned()
            )
        );
        match classify(
            "/usr/bin/security",
            1,
            "security: something odd\nsecond line\n",
        ) {
            StoreError::Failed(text) => assert_eq!(text, "security: something odd"),
            other => panic!("{other:?}"),
        }
        match classify("secret-tool", 1, "") {
            StoreError::Failed(text) => assert!(text.contains("secret-tool"), "{text}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_key_in_stderr_is_replaced() {
        let stderr = format!("security: bad value {DUMMY} for -w\n");
        match classify("/usr/bin/security", 1, &stderr) {
            StoreError::Failed(text) => {
                assert!(!text.contains(DUMMY), "{text}");
                assert!(text.contains("sk-ant-usr…wxyz"), "{text}");
            }
            other => panic!("{other:?}"),
        }
        let locked = classify(
            "/usr/bin/security",
            36,
            &format!("User interaction is not allowed {DUMMY}"),
        );
        assert!(!format!("{locked:?}").contains(DUMMY));
    }

    #[test]
    fn tool_output_reads_as_a_key_or_nothing() {
        let found = format!("{DUMMY}\n");
        let key = read_outcome("/usr/bin/security", 0, &found, "")
            .unwrap()
            .unwrap();
        assert_eq!(key.expose(), DUMMY);
        assert_eq!(
            read_outcome("/usr/bin/security", 44, "", "not found").unwrap(),
            None
        );
        assert_eq!(read_outcome("secret-tool", 1, "", "").unwrap(), None);
        assert!(matches!(
            read_outcome("secret-tool", 1, "", "Cannot autolaunch D-Bus"),
            Err(StoreError::Unavailable)
        ));
        assert!(matches!(
            read_outcome("/usr/bin/security", 1, "", "boom"),
            Err(StoreError::Failed(_))
        ));
        // A stored value that is not a key is reported without its text.
        match read_outcome("secret-tool", 0, "hunter2-not-a-key", "") {
            Err(StoreError::Failed(text)) => assert!(!text.contains("hunter2"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert!(clear_outcome("/usr/bin/security", 44, "").is_ok());
        assert!(clear_outcome("secret-tool", 0, "").is_ok());
        assert!(clear_outcome("/usr/bin/security", 1, "boom").is_err());
        assert!(write_outcome("/usr/bin/security", 0, "", true).is_ok());
        assert!(write_outcome("/usr/bin/security", 0, "security: odd failure", true).is_err());
        assert!(write_outcome("secret-tool", 1, "", true).is_err());
    }

    #[test]
    fn file_store_round_trips_and_is_owner_only() {
        let dir = TempDir::new("octet-auth-store-file");
        let store = open(StoreKind::File, dir.path());
        assert_eq!(store.kind(), StoreKind::File);
        assert_eq!(store.read().unwrap(), None);
        store.write(&dummy()).unwrap();
        let path = dir.path().join("claude.key");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DUMMY, "no newline");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(store.read().unwrap().unwrap().expose(), DUMMY);
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file is left behind");
        store.clear().unwrap();
        assert_eq!(store.read().unwrap(), None);
        store.clear().unwrap();
    }

    #[test]
    fn file_store_refuses_a_readable_file() {
        let dir = TempDir::new("octet-auth-store-readable");
        let store = open(StoreKind::File, dir.path());
        store.write(&dummy()).unwrap();
        let path = dir.path().join("claude.key");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        match store.read() {
            Err(StoreError::Failed(text)) => {
                assert!(text.contains(&path.display().to_string()), "{text}");
                assert!(
                    text.ends_with("must be readable only by you (chmod 600)"),
                    "{text}"
                );
                assert!(!text.contains(DUMMY));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn file_store_rejects_a_file_that_is_not_a_key() {
        let dir = TempDir::new("octet-auth-store-bad");
        let store = open(StoreKind::File, dir.path());
        store.write(&dummy()).unwrap();
        std::fs::write(dir.path().join("claude.key"), "not a key").unwrap();
        assert!(matches!(store.read(), Err(StoreError::Failed(_))));
    }

    #[test]
    fn a_failed_write_to_stdin_is_a_failed_store() {
        // A clean exit with nothing on stderr is no proof the tool saw the input.
        let sent = write_outcome("/usr/bin/security", 0, "", true);
        assert!(sent.is_ok(), "{sent:?}");
        for program in ["/usr/bin/security", "secret-tool"] {
            match write_outcome(program, 0, "", false) {
                Err(StoreError::Failed(text)) => assert!(!text.contains("sk-ant"), "{text}"),
                other => panic!("{other:?}"),
            }
        }
        assert!(write_outcome("secret-tool", 1, "", false).is_err());
    }

    #[test]
    fn run_reports_a_tool_that_never_read_its_input() {
        // `true` exits at once; a megabyte cannot fit in the pipe.
        let call = ToolCall {
            program: "/usr/bin/true",
            args: Vec::new(),
            stdin: Some("x".repeat(1 << 20)),
        };
        let done = run(&call).unwrap();
        assert_eq!(done.status, 0);
        assert!(!done.input_sent);
        assert!(write_outcome(call.program, done.status, &done.stderr, done.input_sent).is_err());
    }

    #[test]
    fn run_captures_output_and_delivers_end_of_input() {
        let call = ToolCall {
            program: "/bin/cat",
            args: Vec::new(),
            stdin: Some("hello\nworld".to_owned()),
        };
        let done = run(&call).unwrap();
        assert_eq!(done.status, 0);
        assert_eq!(done.stdout, "hello\nworld");
        assert_eq!(done.stderr, "");
        assert!(done.input_sent);
        let none = ToolCall {
            program: "/bin/cat",
            args: Vec::new(),
            stdin: None,
        };
        let done = run(&none).unwrap();
        assert_eq!(done.stdout, "");
        assert!(done.input_sent, "nothing to send is nothing failed");
    }

    /// Whether a process with this ID exists, a zombie included.
    fn exists(pid: &str) -> bool {
        Command::new("/bin/kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn a_tool_that_never_answers_is_stopped_at_the_deadline() {
        let dir = TempDir::new("octet-store-slow-tool");
        std::fs::create_dir_all(dir.path()).unwrap();
        let pid_file = dir.path().join("pid");
        let tool = dir.path().join("slow-tool");
        // The pid is written first and atomically (temp file, then rename),
        // so after `run_within` returns, having killed and reaped the tool,
        // the file holds the whole pid or does not exist at all.
        std::fs::write(
            &tool,
            format!(
                "#!/bin/sh\necho $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\nexec sleep 30\n",
                pid = pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let program: &'static str = Box::leak(tool.display().to_string().into_boxed_str());
        let deadline = Duration::from_millis(500);
        // On a loaded machine the deadline can pass before the tool runs its
        // first line; that attempt still proves the timeout, so try again
        // until one records its pid and the reaping can be checked too.
        let mut pid = None;
        for _ in 0..5 {
            let call = ToolCall {
                program,
                args: Vec::new(),
                stdin: Some("x".repeat(1 << 20)),
            };
            let started = Instant::now();
            let result = run_within(&call, deadline);
            let took = started.elapsed();
            assert!(
                matches!(result, Err(StoreError::TimedOut)),
                "{:?}",
                result.as_ref().err()
            );
            assert!(took >= deadline, "{took:?}");
            assert!(took < deadline + Duration::from_secs(3), "{took:?}");
            if let Ok(written) = std::fs::read_to_string(&pid_file) {
                pid = Some(written);
                break;
            }
        }
        let pid = pid.expect("the tool recorded its pid in one of five attempts");
        assert!(!exists(pid.trim()), "the tool was killed and reaped");
        assert_eq!(
            StoreError::TimedOut.to_string(),
            "The keychain did not answer within 10 seconds and may be locked: unlock it and try again"
        );
        assert_eq!(TOOL_DEADLINE, Duration::from_secs(10));
    }

    #[test]
    fn run_maps_a_missing_program_to_unavailable() {
        let call = ToolCall {
            program: "/nonexistent/octet-no-such-tool",
            args: Vec::new(),
            stdin: None,
        };
        assert!(matches!(run(&call), Err(StoreError::Unavailable)));
    }

    #[test]
    fn a_key_glued_to_a_prefix_is_still_replaced() {
        let stderr = format!("bad option -w{DUMMY} here");
        let shown = without_keys(&stderr);
        assert_eq!(shown, "bad option -wsk-ant-usr\u{2026}wxyz here");
        let stderr = "bad option -wsk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz here";
        let shown = without_keys(stderr);
        assert!(!shown.contains("abcdefghijklmnop"), "{shown}");
        assert!(shown.starts_with("bad option -w"), "{shown}");
        assert!(shown.ends_with(" here"), "{shown}");
        match classify("/usr/bin/security", 1, stderr) {
            StoreError::Failed(text) => assert!(!text.contains("abcdefghijklmnop"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(without_keys("see sk-ant-x."), "see sk-ant-\u{2026}.");
    }

    #[test]
    fn the_linux_probe_cannot_read_a_secret() {
        let probe = linux_probe();
        assert_eq!(probe.program, secret_tool());
        assert_eq!(
            args(&probe),
            [
                "lookup",
                "service",
                "dev.octet.availability-probe",
                "account",
                "octet"
            ]
        );
        assert_eq!(probe.stdin, None);
        assert!(
            !args(&probe).contains(&SERVICE),
            "never the key's own attributes"
        );
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the shape of what `run` returns, which is what the probe judges"
    )]
    fn finished(status: i32, stdout: &str, stderr: &str) -> Result<Done, StoreError> {
        Ok(Done {
            status,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
            input_sent: true,
        })
    }

    #[test]
    fn a_quiet_probe_finds_a_secret_service() {
        assert_eq!(probe_outcome(&finished(1, "", "")), Ok(Probe::Available));
        // Finding something would also prove a service answered.
        assert_eq!(probe_outcome(&finished(0, "", "")), Ok(Probe::Available));
    }

    #[test]
    fn a_probe_with_no_service_to_ask_is_no_keychain() {
        assert_eq!(
            probe_outcome(&Err(StoreError::Unavailable)),
            Ok(Probe::NoService),
            "secret-tool is not installed"
        );
        for stderr in [
            "Cannot autolaunch D-Bus without X11 $DISPLAY",
            "The name org.freedesktop.secrets was not provided by any .service files",
        ] {
            assert_eq!(
                probe_outcome(&finished(1, "", stderr)),
                Ok(Probe::NoService),
                "{stderr}"
            );
        }
    }

    #[test]
    fn a_probe_that_fails_any_other_way_is_an_error_not_a_fallback() {
        let locked = probe_outcome(&finished(1, "", "User interaction is not allowed."));
        assert!(matches!(locked, Err(StoreError::Locked(_))), "{locked:?}");
        let collection =
            "No such secret collection at path: /org/freedesktop/secrets/collection/login";
        assert_eq!(
            probe_outcome(&finished(1, "", collection)),
            Err(StoreError::Failed(collection.to_owned())),
            "a Secret Service that answers exists, so this is no reason to use the file"
        );
        let refused = probe_outcome(&finished(1, "", "secret-tool: Access denied\nmore"));
        assert_eq!(
            refused,
            Err(StoreError::Failed("secret-tool: Access denied".to_owned()))
        );
        assert!(matches!(
            probe_outcome(&finished(2, "", "")),
            Err(StoreError::Failed(_))
        ));
        assert!(matches!(
            probe_outcome(&finished(1, "output", "")),
            Err(StoreError::Failed(_))
        ));
        let spawn = StoreError::Failed("Could not run secret-tool: busy".to_owned());
        assert_eq!(
            probe_outcome(&Err(spawn)),
            Err(StoreError::Failed(
                "Could not run secret-tool: busy".to_owned()
            ))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_always_has_a_keychain_and_pick_never_runs_a_tool() {
        assert_eq!(keychain_available(), Ok(true));
        let dir = TempDir::new("octet-store-pick");
        let store = pick(dir.path()).unwrap();
        assert_eq!(store.kind(), StoreKind::Keychain);
    }
}
