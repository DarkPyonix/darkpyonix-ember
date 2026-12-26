//! The review hooks (FR-L37, #1398): environment variables (`EMBER_CR_*`,
//! `EMBER_EDITOR_SETTINGS`, `EMBER_EDITOR_SETTINGS_QUERY`, `EMBER_EDITOR_LANG_SHEET`,
//! `EMBER_EDITOR_TERMINAL`, `EMBER_EDITOR_DEMO_NOTIFICATIONS`, `EMBER_EDITOR_DEMO_MODAL`) that open a
//! screen, a sheet, a menu or a scroll position at start for `.github/scripts/preview/`.
//!
//! They are read only in a build with the `review-capture` feature (the preview script and
//! `test-previews.yml` build with it) and in unit tests. In any other build [`env`] answers `None`
//! for every name, so a user's environment never changes what the app opens.

/// Whether this build reads the review hooks.
pub const ON: bool = cfg!(any(test, feature = "review-capture"));

/// The value of the review hook `name`, or `None` when it is unset or this build reads no hooks.
#[cfg(any(test, feature = "review-capture"))]
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The value of the review hook `name`: always `None`, because this build reads no hooks.
#[cfg(not(any(test, feature = "review-capture")))]
pub fn env(_name: &str) -> Option<String> {
    None
}

/// Whether the review hook `name` is set to `value`.
pub fn is(name: &str, value: &str) -> bool {
    env(name).as_deref() == Some(value)
}
