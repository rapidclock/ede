//! Local wall-clock formatting for status text, such as `14:05:09`.
//!
//! Times are converted with the C library's `localtime_r`, which follows the
//! `TZ` variable and the system time zone. A time the C library cannot
//! convert falls back to UTC, so formatting never fails.

use std::time::{SystemTime, UNIX_EPOCH};

/// Broken-down local time.
struct Local {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

fn local(time: SystemTime) -> Local {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    };
    let value = seconds as nix::libc::time_t;
    let mut parts = std::mem::MaybeUninit::<nix::libc::tm>::uninit();
    // SAFETY: `localtime_r` reads `value` and writes only into `parts`, which
    // is valid for one `tm`. It returns null without initializing `parts` on
    // failure, which is checked before `parts` is read.
    let converted = unsafe { nix::libc::localtime_r(&value, parts.as_mut_ptr()) };
    if converted.is_null() {
        return utc(seconds);
    }
    // SAFETY: a non-null result means `localtime_r` initialized `parts`.
    let parts = unsafe { parts.assume_init() };
    Local {
        year: parts.tm_year + 1900,
        month: (parts.tm_mon + 1) as u32,
        day: parts.tm_mday as u32,
        hour: parts.tm_hour as u32,
        minute: parts.tm_min as u32,
        second: parts.tm_sec as u32,
    }
}

/// Civil UTC time from Unix seconds (Howard Hinnant's `civil_from_days`).
fn utc(seconds: i64) -> Local {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    Local {
        year,
        month,
        day,
        hour: rest / 3600,
        minute: rest / 60 % 60,
        second: rest % 60,
    }
}

/// Local time of day, `HH:MM:SS`.
pub(crate) fn time_of_day(time: SystemTime) -> String {
    let t = local(time);
    format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
}

/// Local date and minute, `YYYY-MM-DD HH:MM`.
pub(crate) fn date_minute(time: SystemTime) -> String {
    let t = local(time);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn utc_fallback_matches_known_dates() {
        let check = |seconds: i64, expected: (i32, u32, u32, u32, u32, u32)| {
            let t = utc(seconds);
            assert_eq!(
                (t.year, t.month, t.day, t.hour, t.minute, t.second),
                expected,
                "{seconds}"
            );
        };
        check(0, (1970, 1, 1, 0, 0, 0));
        check(951_782_400, (2000, 2, 29, 0, 0, 0));
        check(1_797_242_709, (2026, 12, 14, 10, 5, 9));
        check(-1, (1969, 12, 31, 23, 59, 59));
    }

    #[test]
    fn formats_have_fixed_widths() {
        let time = UNIX_EPOCH + Duration::from_secs(1_797_242_709);
        let clock = time_of_day(time);
        assert_eq!(clock.len(), 8);
        assert_eq!(clock.as_bytes()[2], b':');
        let date = date_minute(time);
        assert_eq!(date.len(), 16);
        assert!(date.starts_with("2026-12-1"), "{date}");
    }
}
