//! When ede tries again to reach a server whose connection dropped.
//!
//! The first tries follow each other quickly, for a network that is gone for a
//! moment. Later ones are further apart, and after an hour ede stops. Whatever
//! shows that the user or the computer is back starts it over (see [`Cause`]).
//!
//! This has no clock of its own: whoever uses it says what time it is.

use std::time::{Duration, Instant};

/// How long ede waits before each of the first tries. A wait begins when the
/// try before it has failed.
const FIRST: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
];
/// The same for the tries after them.
const THEN: Duration = Duration::from_secs(30);
/// Until when that goes on, from the start of the schedule.
const OFTEN: Duration = Duration::from_secs(10 * 60);
/// When the last tries are, from the start of the schedule.
const LAST: [Duration; 5] = [
    Duration::from_secs(20 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(40 * 60),
    Duration::from_secs(50 * 60),
    Duration::from_secs(60 * 60),
];
/// How far apart two restarts are at least.
const APART: Duration = Duration::from_secs(5);
/// The same for restarts by typing.
const TYPING_APART: Duration = Duration::from_secs(30);
/// How long a connection has to stay before the schedule is over.
const HOLDS: Duration = Duration::from_secs(60);

/// Why ede tries at once, and starts the schedule over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Cause {
    /// The computer was asleep.
    Wake,
    /// The user went to a session on the server.
    Session,
    /// The user saves a file there.
    Save,
    /// The user types in a file of the server.
    Typing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Next {
    At(Instant),
    /// A try goes on.
    Running,
    /// A try has succeeded. The connection may not hold.
    Connected(Instant),
    /// There is none any more.
    Never,
}

/// The tries after one drop.
#[derive(Debug)]
pub(super) struct Schedule {
    /// The drop, or the last restart.
    start: Instant,
    /// How many of the first waits are over.
    waited: usize,
    next: Next,
    restart: Option<Instant>,
    typing: Option<Instant>,
}

impl Schedule {
    /// The connection dropped now.
    pub(super) fn new(now: Instant) -> Self {
        let mut schedule = Self {
            start: now,
            waited: 0,
            next: Next::Running,
            restart: None,
            typing: None,
        };
        schedule.failed(now);
        schedule
    }

    /// How long it is until the next try. `None` while one goes on, and when
    /// there is none any more.
    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        match self.next {
            Next::At(at) => Some(at.saturating_duration_since(now)),
            _ => None,
        }
    }

    /// Whether ede has stopped trying.
    pub(super) fn is_over(&self) -> bool {
        self.next == Next::Never
    }

    /// A try begins.
    pub(super) fn begin(&mut self) {
        self.next = Next::Running;
    }

    /// The try has failed, or the connection that it gave did not hold.
    pub(super) fn failed(&mut self, now: Instant) {
        let wait = FIRST.get(self.waited).copied().unwrap_or(THEN);
        self.waited += 1;
        let at = now + wait;
        let last = || LAST.iter().map(|last| self.start + *last);
        self.next = if at <= self.start + OFTEN {
            Next::At(at)
        } else {
            last().find(|at| *at > now).map_or(Next::Never, Next::At)
        };
    }

    /// The try has succeeded.
    pub(super) fn connected(&mut self, now: Instant) {
        self.next = Next::Connected(now);
    }

    /// Whether the connection has stayed for long enough to end the schedule.
    pub(super) fn holds(&self, now: Instant) -> bool {
        matches!(self.next, Next::Connected(since) if now.saturating_duration_since(since) >= HOLDS)
    }

    /// Start over for this cause, unless that was done just before. True when
    /// there is a try to begin now: one that goes on is enough.
    pub(super) fn restart(&mut self, now: Instant, cause: Cause) -> bool {
        let is_soon = |last: Option<Instant>, apart| {
            last.is_some_and(|last| now.saturating_duration_since(last) < apart)
        };
        if matches!(self.next, Next::Connected(_))
            || is_soon(self.restart, APART)
            || cause == Cause::Typing && is_soon(self.typing, TYPING_APART)
        {
            return false;
        }
        if cause == Cause::Typing {
            self.typing = Some(now);
        }
        self.start_over(now);
        self.next != Next::Running
    }

    /// Start over because the user asks for it, which is always possible.
    pub(super) fn start_over(&mut self, now: Instant) {
        self.restart = Some(now);
        self.start = now;
        self.waited = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60;

    /// The seconds at which tries begin, from the drop on, when each of them
    /// fails after `lasts` seconds.
    fn tries(schedule: &mut Schedule, from: Instant, lasts: u64) -> Vec<u64> {
        let mut tries = Vec::new();
        let mut now = from;
        while let Some(wait) = schedule.wait(now) {
            now += wait;
            tries.push(now.duration_since(from).as_secs());
            schedule.begin();
            assert_eq!(schedule.wait(now), None);
            now += Duration::from_secs(lasts);
            schedule.failed(now);
            assert!(tries.len() < 100, "{tries:?}");
        }
        assert!(schedule.is_over());
        tries
    }

    /// C1: the agreed times.
    #[test]
    fn tries_come_at_the_agreed_times() {
        let start = Instant::now();
        let mut expected = vec![1, 3, 7, 15, 31];
        expected.extend((61..=600).step_by(30));
        expected.extend([1200, 1800, 2400, 3000, 3600]);
        assert_eq!(tries(&mut Schedule::new(start), start, 0), expected);
        // Slow tries shift those that follow, and not the last ones.
        let mut expected = vec![1, 18, 37, 60, 91];
        expected.extend((136..=600).step_by(45));
        expected.extend([1200, 1800, 2400, 3000, 3600]);
        assert_eq!(tries(&mut Schedule::new(start), start, 15), expected);
        // The slowest ones: `ssh` gives up after two minutes.
        let slow = tries(&mut Schedule::new(start), start, 120);
        assert_eq!(slow, [1, 123, 247, 375, 511, 1200, 1800, 2400, 3000, 3600]);
        // Slower than any: one try takes the place of the next.
        let slowest = tries(&mut Schedule::new(start), start, 700);
        assert_eq!(slowest, [1, 1200, 2400, 3600]);
    }

    /// C1: after a restart all times count from there.
    #[test]
    fn a_restart_starts_over() {
        let start = Instant::now();
        let mut schedule = Schedule::new(start);
        let mut now = start;
        while now < start + Duration::from_secs(20 * 60) {
            now += schedule.wait(now).unwrap();
            schedule.begin();
            schedule.failed(now);
        }
        now = start + Duration::from_secs(25 * 60);
        assert!(schedule.restart(now, Cause::Save));
        schedule.begin();
        schedule.failed(now);
        let mut expected = vec![1, 3, 7, 15, 31];
        expected.extend((61..=600).step_by(30));
        expected.extend([1200, 1800, 2400, 3000, 3600]);
        assert_eq!(tries(&mut schedule, now, 0), expected);
        // It can also start over when it was over.
        now += Duration::from_secs(3 * HOUR);
        assert!(schedule.restart(now, Cause::Wake));
        schedule.begin();
        schedule.failed(now);
        assert_eq!(schedule.wait(now), Some(FIRST[0]));
    }

    #[test]
    fn restarts_are_held_back() {
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        let mut schedule = Schedule::new(start);
        // The first one comes at once, the next ones not before their time.
        for (seconds, cause, expected) in [
            (0.1, Cause::Typing, true),
            (0.2, Cause::Typing, false),
            (5.0, Cause::Session, false),
            (5.2, Cause::Save, true),
            (9.0, Cause::Wake, false),
            (29.0, Cause::Typing, false),
            (30.2, Cause::Typing, true),
        ] {
            assert_eq!(schedule.restart(at(seconds), cause), expected, "{seconds}");
            if expected {
                schedule.begin();
                schedule.failed(at(seconds));
            }
        }
        // Two minutes of typing.
        let mut schedule = Schedule::new(start);
        let mut count = 0;
        for key in 0..1200 {
            if schedule.restart(at(f64::from(key) / 10.0), Cause::Typing) {
                count += 1;
                schedule.begin();
                schedule.failed(at(f64::from(key) / 10.0));
            }
        }
        assert!((1..=5).contains(&count), "{count}");
    }

    /// A try that goes on is the one, and the first wait comes after it.
    #[test]
    fn a_restart_during_a_try_begins_no_other() {
        let start = Instant::now();
        let mut schedule = Schedule::new(start);
        let later = start + Duration::from_secs(15);
        for _ in 0..5 {
            schedule.begin();
            schedule.failed(start);
        }
        schedule.begin();
        assert!(!schedule.restart(later, Cause::Save));
        schedule.failed(later);
        assert_eq!(schedule.wait(later), Some(FIRST[0]));
    }

    /// C5: a server that lets ede in and cuts the connection again.
    #[test]
    fn a_connection_that_does_not_hold_changes_nothing() {
        let start = Instant::now();
        let mut schedule = Schedule::new(start);
        let mut now = start;
        let mut tries = Vec::new();
        while let Some(wait) = schedule.wait(now) {
            now += wait;
            tries.push(now.duration_since(start).as_secs());
            schedule.begin();
            schedule.connected(now);
            assert!(!schedule.restart(now, Cause::Save));
            now += Duration::from_secs(2);
            assert!(!schedule.holds(now));
            schedule.failed(now);
        }
        assert_eq!(tries[..6], [1, 5, 11, 21, 39, 71]);
        assert_eq!(tries.last(), Some(&3600));
        assert!(schedule.is_over());
        schedule.connected(now);
        assert!(!schedule.holds(now + HOLDS - Duration::from_millis(1)));
        assert!(schedule.holds(now + HOLDS));
    }
}
