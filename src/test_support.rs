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

/// A real server for `ssh`, which the tests of the whole program use too.
#[path = "../tests/support/sshd.rs"]
pub(crate) mod sshd;

use crate::document::{FaultInjector, IoPoint};
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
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

/// How many bytes of `file` are in memory and not on the disk, or `None` when
/// the kernel cannot say (before Linux 6.5, or where a sandbox forbids the
/// question). In the file systems of memory and of containers it is always 0.
#[cfg(target_os = "linux")]
pub(crate) fn unsynced(file: &fs::File) -> Option<u64> {
    use nix::libc;
    use std::os::fd::AsRawFd;
    // `cachestat` has this number wherever ede runs, and libc has no name for
    // it.
    const CACHESTAT: libc::c_long = 451;
    // Offset and length; no length stands for the whole file.
    let range = [0_u64; 2];
    // Pages in the cache, dirty, being written, evicted, recently evicted.
    let mut pages = [0_u64; 5];
    // SAFETY: The kernel reads `range` and writes `pages`. Both have the layout
    // of its `cachestat_range` and `cachestat`, and outlive the call.
    let result = unsafe {
        libc::syscall(
            CACHESTAT,
            file.as_raw_fd(),
            range.as_ptr(),
            pages.as_mut_ptr(),
            0,
        )
    };
    // SAFETY: It takes no pointer.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (result == 0).then(|| (pages[1] + pages[2]) * page as u64)
}

/// Fails at one point of storing something in the profile, until told otherwise.
#[derive(Debug, Default)]
pub(crate) struct FailsAt(Mutex<Option<IoPoint>>);

impl FailsAt {
    pub(crate) fn set(&self, point: Option<IoPoint>) {
        *self.0.lock().unwrap() = point;
    }
}

impl FaultInjector for FailsAt {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        let mut at = self.0.lock().unwrap();
        // The catalog is written, and nothing works any more after that.
        let is_over = *at == Some(IoPoint::JournalCut)
            && matches!(point, IoPoint::JournalSync | IoPoint::Publish);
        if *at == Some(IoPoint::JournalSync) && point == IoPoint::JournalWrite {
            *at = Some(IoPoint::JournalCut);
        } else if *at == Some(point) || is_over {
            return Err(io::Error::other("No space left on device"));
        }
        Ok(())
    }
}

/// A disk that does not keep one change of the saved Tab list.
///
/// The change gets into the file, but the disk confirms neither it nor a new
/// file, and does not let it be taken back. A little later the file does not
/// have it any more and all is well again. This is what the kernel makes of a
/// write that the disk refused.
#[derive(Debug, Default)]
pub(crate) struct ForgetfulDisk {
    /// The saved Tab list.
    pub(crate) catalog: PathBuf,
    /// The next change is the one.
    pub(crate) armed: AtomicBool,
    /// The file's length before the change, and how many new files are still
    /// refused before the file has that length again.
    failing: Mutex<Option<(u64, usize)>>,
}

impl ForgetfulDisk {
    pub(crate) fn new(catalog: PathBuf) -> Self {
        Self {
            catalog,
            ..Self::default()
        }
    }

    /// Whether the change was made and is gone.
    pub(crate) fn forgot(&self) -> bool {
        !self.armed.load(Ordering::Acquire) && self.failing.lock().unwrap().is_none()
    }
}

impl FaultInjector for ForgetfulDisk {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        let mut failing = self.failing.lock().unwrap();
        if point == IoPoint::JournalWrite && self.armed.swap(false, Ordering::AcqRel) {
            // One new file is tried for the change, one when its receipt is
            // looked for at once, and one by whoever waits for it.
            *failing = Some((fs::metadata(&self.catalog)?.len(), 3));
            return Ok(());
        }
        let Some((length, left)) = failing.as_mut() else {
            return Ok(());
        };
        match point {
            IoPoint::Publish => {
                *left -= 1;
                if *left == 0 {
                    let file = fs::OpenOptions::new().write(true).open(&self.catalog)?;
                    file.set_len(*length)?;
                    *failing = None;
                }
            }
            IoPoint::JournalSync | IoPoint::JournalCut => {}
            _ => return Ok(()),
        }
        Err(io::Error::other("injected disk failure"))
    }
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
