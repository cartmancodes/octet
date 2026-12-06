//! A panic's message with the session keys masked. The panic hook prints a
//! panic's text before anything else sees it, and a driver's panic can hold
//! the key (a tool's output sliced off a character boundary, for one), so
//! the hook Octet installs masks every key a session is using, by the same
//! rules as [`Redactor::line`], before the message reaches stderr.
use super::redact::Redactor;
use crate::auth::Secret;
use std::io::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The keys of the sessions running now, each with the number its
/// [`ActiveKey`] removes it by.
static ACTIVE: Mutex<Vec<(u64, Secret)>> = Mutex::new(Vec::new());
/// The number the next registered key gets.
static NEXT: Mutex<u64> = Mutex::new(0);

/// A key in the registry while this lives: a session's, from when key mode
/// prepares its child until the session ends.
#[must_use = "the key leaves the registry when this is dropped"]
#[derive(Debug)]
pub struct ActiveKey(u64);

impl Drop for ActiveKey {
    fn drop(&mut self) {
        active().retain(|(id, _)| *id != self.0);
    }
}

/// Adds `key` to the keys a panic's message is masked with, until the
/// returned [`ActiveKey`] is dropped.
pub fn register(key: &Secret) -> ActiveKey {
    let id = {
        let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
        *next += 1;
        *next
    };
    active().push((id, key.clone()));
    ActiveKey(id)
}

/// The registry, even after a panic elsewhere poisoned its lock: it only
/// ever holds whole entries.
fn active() -> MutexGuard<'static, Vec<(u64, Secret)>> {
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `text` with every registered key masked.
fn masked(text: &str) -> String {
    active().iter().fold(text.to_owned(), |text, (_, key)| {
        Redactor::new(key).line(&text)
    })
}

/// Installs the panic hook that prints to stderr, masked. Call it once, at
/// startup, before any hook that should run first (the interface's, which
/// restores the terminal) wraps it.
pub fn install() {
    install_with(|| Box::new(std::io::stderr()));
}

/// [`install`], printing to the writer `sink` gives for each panic.
pub fn install_with(sink: impl Fn() -> Box<dyn Write + Send> + Send + Sync + 'static) {
    std::panic::set_hook(Box::new(move |info| {
        let mut out = sink();
        let _ = out.write_all(report(info).as_bytes());
        let _ = out.flush();
    }));
}

/// What the hook prints for `info`, in the default hook's form, masked.
fn report(info: &std::panic::PanicHookInfo<'_>) -> String {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("<unnamed>");
    let message = info.payload_as_str().unwrap_or("Box<dyn Any>");
    let location = info
        .location()
        .map_or_else(|| "<unknown>".to_owned(), ToString::to_string);
    let backtrace = std::backtrace::Backtrace::capture();
    let tail = match backtrace.status() {
        std::backtrace::BacktraceStatus::Captured => format!("stack backtrace:\n{backtrace}"),
        _ => "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
            .to_owned(),
    };
    let text = format!("thread '{name}' panicked at {location}:\n{message}\n{tail}");
    masked(&text)
}
