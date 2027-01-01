//! Shared timing policy for integration tests.
//!
//! Integration tests wait for the real executable or background services to
//! reach an observable state. A fixed wall-clock budget turns a hang into a
//! failure, but a budget that is too small fails healthy code when the machine
//! is oversubscribed, for example under parallel test threads or a loaded CI
//! runner. Every such wait uses [`timeout`] or [`deadline`] so the budget is
//! generous by default and adjustable in one place.
//!
//! Set `EDE_TEST_TIMEOUT_SECS` to a positive whole number of seconds to change
//! the budget. Use these helpers only for waits that end as soon as the
//! expected state appears. Absence checks and timeouts that are product
//! behavior under test keep their own explicit durations.
//!
//! Each integration test crate includes this module with `mod support;` and
//! may use only part of it.
#![allow(dead_code, reason = "each test crate uses a different subset")]

pub mod sshd;

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

/// Budget used when `EDE_TEST_TIMEOUT_SECS` is unset or invalid.
const DEFAULT_SECS: u64 = 30;

/// The longest a test waits for an expected state before failing.
pub fn timeout() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let secs = std::env::var("EDE_TEST_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .filter(|&secs: &u64| secs > 0)
            .unwrap_or(DEFAULT_SECS);
        Duration::from_secs(secs)
    })
}

/// The instant at which a wait starting now gives up.
pub fn deadline() -> Instant {
    Instant::now() + timeout()
}
