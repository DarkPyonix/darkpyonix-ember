//! The time the screens read, in one place, so a preview can hold it still.
//!
//! Every screen that shows a relative time ("5분", a day divider, a usage week) reads
//! [`now_ms`]. A preview pins it to the preview context's fixed timestamp with [`pin`], so the
//! same preview draws the same frame on every run; nothing else pins it, and an unpinned clock is
//! the system clock.
//!
//! The pin is per thread: a preview composes on the thread that pinned the clock, and a test
//! running beside it on another thread keeps the real time.

use std::cell::Cell;

const DAY_MS: i64 = 86_400_000;

thread_local! {
    static PINNED: Cell<Option<i64>> = const { Cell::new(None) };
}

/// Milliseconds since the Unix epoch: this thread's pinned time, or the system clock.
pub fn now_ms() -> i64 {
    PINNED.with(Cell::get).unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    })
}

/// Test and preview builds only.
#[cfg(any(test, compose_rust_preview))]
/// Holds this thread's clock at `ms` (`Some`) or lets it run again (`None`).
pub fn pin(ms: Option<i64>) {
    PINNED.with(|p| p.set(ms));
}

/// `YYYY-MM-DD` (UTC) of a time in milliseconds.
pub fn day_string(ms: i64) -> String {
    // Civil-from-days (Howard Hinnant's algorithm), so no date crate is needed.
    let z = ms.div_euclid(DAY_MS) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l37_a_pinned_clock_reads_the_pin_and_an_unpinned_one_runs() {
        pin(Some(1_767_225_600_000));
        assert_eq!(now_ms(), 1_767_225_600_000);
        assert_eq!(crate::app::model::now_ms(), 1_767_225_600_000);
        assert_eq!(crate::app::ui::cr::home::now_ms(), 1_767_225_600_000);
        pin(None);
        assert!(now_ms() > 1_767_225_600_000);
        // Another thread never sees this thread's pin.
        pin(Some(5));
        assert!(std::thread::spawn(now_ms).join().unwrap() > 5);
        pin(None);
    }

    #[test]
    fn day_strings_are_utc_dates() {
        assert_eq!(day_string(0), "1970-01-01");
        assert_eq!(day_string(951_782_400_000), "2000-02-29");
        assert_eq!(day_string(1_788_000_000_000), "2026-08-29");
    }
}
