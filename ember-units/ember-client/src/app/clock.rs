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

/// Holds this thread's clock at `ms` (`Some`) or lets it run again (`None`). Tests only: the
/// preview tool builds the crate's library tests.
#[cfg(test)]
pub fn pin(ms: Option<i64>) {
    PINNED.with(|p| p.set(ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l37_a_pinned_clock_reads_the_pin_and_an_unpinned_one_runs() {
        pin(Some(1_767_225_600_000));
        assert_eq!(now_ms(), 1_767_225_600_000);
        assert_eq!(crate::app::demo::now_ms(), 1_767_225_600_000);
        assert_eq!(crate::app::model::now_ms(), 1_767_225_600_000);
        assert_eq!(crate::app::ui::cr::home::now_ms(), 1_767_225_600_000);
        pin(None);
        assert!(now_ms() > 1_767_225_600_000);
        // Another thread never sees this thread's pin.
        pin(Some(5));
        assert!(std::thread::spawn(now_ms).join().unwrap() > 5);
        pin(None);
    }
}
