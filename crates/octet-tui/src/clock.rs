//! The clock the dialogs' answer guards read: the system's monotonic clock, which a test can
//! move forward ([`advance`]) instead of sleeping.
use std::time::Instant;

#[cfg(test)]
thread_local! {
    /// How far this test thread's clock is ahead of the system's.
    static AHEAD: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// Now, on the guards' clock.
pub(crate) fn now() -> Instant {
    let now = Instant::now();
    #[cfg(test)]
    let now = now + AHEAD.with(std::cell::Cell::get);
    now
}

/// Moves this test thread's clock forward by `by`.
#[cfg(test)]
pub(crate) fn advance(by: std::time::Duration) {
    AHEAD.with(|ahead| ahead.set(ahead.get() + by));
}
