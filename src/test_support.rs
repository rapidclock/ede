//! Shared timing policy for unit tests that wait on background workers.
//!
//! Tests here wait for threads (editor workers, pickers, save and recovery
//! services) to publish an observable state. A fixed wall-clock budget turns a
//! hang into a failure, but a budget that is too small fails healthy code when
//! the machine is oversubscribed, for example under parallel test threads or a
//! loaded CI runner. Every such wait uses [`timeout`] or [`deadline`] so the
//! budget is generous by default and adjustable in one place.
//!
//! Set `EDE_TEST_TIMEOUT_SECS` to a positive whole number of seconds to change
//! the budget, for example a small value to make a hanging test fail fast, or a
//! larger one on a slow emulator. Use these helpers only for waits that end as
//! soon as the expected state appears. Waits that assert something does *not*
//! happen within a window, and timeouts that are product behavior under test,
//! keep their own explicit durations.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

/// Budget used when `EDE_TEST_TIMEOUT_SECS` is unset or invalid.
const DEFAULT_SECS: u64 = 30;

/// The longest a test waits for an expected background state before failing.
pub(crate) fn timeout() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        Duration::from_secs(parse(
            std::env::var("EDE_TEST_TIMEOUT_SECS").ok().as_deref(),
        ))
    })
}

/// The instant at which a wait starting now gives up.
pub(crate) fn deadline() -> Instant {
    Instant::now() + timeout()
}

/// Read a positive number of seconds, falling back to the default.
fn parse(value: Option<&str>) -> u64 {
    value
        .and_then(|value| value.trim().parse().ok())
        .filter(|&secs| secs > 0)
        .unwrap_or(DEFAULT_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a positive whole number overrides the default budget.
    #[test]
    fn budget_parses_positive_seconds_only() {
        assert_eq!(parse(None), DEFAULT_SECS);
        assert_eq!(parse(Some("90")), 90);
        assert_eq!(parse(Some(" 7 ")), 7);
        assert_eq!(parse(Some("0")), DEFAULT_SECS);
        assert_eq!(parse(Some("-3")), DEFAULT_SECS);
        assert_eq!(parse(Some("fast")), DEFAULT_SECS);
    }
}
