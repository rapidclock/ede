//! Notices that the computer was asleep.
//!
//! The clock that ede measures time with stands still while the computer
//! sleeps, and the clock of the day goes on. So a sleep shows as a jump of one
//! against the other. A clock of the day that is set forward looks the same,
//! which does no harm: ede only looks after its connections then.

use std::time::{Duration, Instant, SystemTime};

/// How often it is worth a look.
const BETWEEN: Duration = Duration::from_secs(1);
/// How far one clock has to run ahead of the other. Clocks are also corrected
/// while the computer is awake.
const JUMP: Duration = Duration::from_secs(10);

/// Looks at both clocks from time to time.
#[derive(Debug, Default)]
pub(super) struct Watch {
    last: Option<(Instant, SystemTime)>,
}

impl Watch {
    /// How long the computer slept since the last look, if it did.
    pub(super) fn look(&mut self, now: Instant, day: SystemTime) -> Option<Duration> {
        let Some((then, day_then)) = self.last else {
            self.last = Some((now, day));
            return None;
        };
        let awake = now.saturating_duration_since(then);
        // The clock of the day can also go back.
        let passed = day.duration_since(day_then).unwrap_or_default();
        let asleep = passed.saturating_sub(awake);
        if awake < BETWEEN && asleep < JUMP {
            return None;
        }
        self.last = Some((now, day));
        (asleep >= JUMP).then_some(asleep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sleep_is_noticed_once() {
        let (start, day) = (Instant::now(), SystemTime::now());
        let mut watch = Watch::default();
        let seconds = Duration::from_secs;
        let mut look =
            |awake: u64, passed: u64| watch.look(start + seconds(awake), day + seconds(passed));
        assert_eq!(look(0, 0), None);
        assert_eq!(look(1, 1), None);
        // The clock was corrected.
        assert_eq!(look(2, 11), None);
        assert_eq!(look(3, 3612), Some(seconds(3600)));
        assert_eq!(look(4, 3613), None);
        // Nobody looked for a while, and the computer was awake.
        assert_eq!(look(1000, 4609), None);
        // The clock went back.
        assert_eq!(look(1001, 5), None);
        assert_eq!(look(1002, 16), Some(seconds(10)));
        // Right after a look.
        assert_eq!(look(1002, 5016), Some(seconds(5000)));
    }

    /// Small corrections do not add up to a sleep.
    #[test]
    fn a_fast_clock_is_no_sleep() {
        let (start, day) = (Instant::now(), SystemTime::now());
        let mut watch = Watch::default();
        for second in 0..100 {
            let now = start + Duration::from_secs(second);
            assert_eq!(watch.look(now, day + Duration::from_secs(5 * second)), None);
        }
    }
}
