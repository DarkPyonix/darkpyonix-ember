//! The review hooks (FR-L37, #1398): environment variables (`EMBER_CR_*`,
//! `EMBER_EDITOR_SETTINGS`, `EMBER_EDITOR_SETTINGS_QUERY`, `EMBER_EDITOR_LANG_SHEET`,
//! `EMBER_EDITOR_TERMINAL`, `EMBER_EDITOR_DEMO_NOTIFICATIONS`, `EMBER_EDITOR_DEMO_MODAL`) that open a
//! screen, a sheet, a menu or a scroll position at start for `.github/scripts/preview/`.
//!
//! They are read only in a build with the `review-capture` feature (the preview script and
//! `test-previews.yml` build with it) and in unit tests. In any other build [`env`] answers `None`
//! for every name, so a user's environment never changes what the app opens.
//!
//! A `#[Preview]` (`ui::cr::previews`) sets the hooks of its screen row for its own thread
//! (`set`, unit tests only). While they are set the environment is not read, so a preview draws
//! the same state whatever its shell exported.

/// Whether this build reads the review hooks.
pub const ON: bool = cfg!(any(test, feature = "review-capture"));

/// The value of the review hook `name`, or `None` when it is unset or this build reads no hooks.
#[cfg(any(test, feature = "review-capture"))]
pub fn env(name: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(value) = HOOKS.with_borrow(|hooks| {
        hooks.as_ref().map(|h| h.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
    }) {
        return value;
    }
    std::env::var(name).ok()
}

#[cfg(test)]
thread_local! {
    /// The hooks a preview set for this thread.
    static HOOKS: std::cell::RefCell<Option<Vec<(String, String)>>> = const { std::cell::RefCell::new(None) };
}

/// Sets this thread's hooks (`Some`), or goes back to the environment (`None`).
#[cfg(test)]
pub fn set(hooks: Option<&[(&str, &str)]>) {
    let owned = hooks.map(|h| h.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect());
    HOOKS.with_borrow_mut(|cell| *cell = owned);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l37_a_preview_hook_replaces_the_environment_on_its_thread() {
        set(Some(&[("EMBER_CR_VCS_SECTION", "stash")]));
        assert!(is("EMBER_CR_VCS_SECTION", "stash"));
        // Set hooks stand alone: a name they do not hold is unset, whatever the environment has.
        assert_eq!(env("PATH"), None);
        assert!(std::thread::spawn(|| env("PATH").is_some()).join().unwrap());
        set(None);
        assert!(env("PATH").is_some());
    }
}
