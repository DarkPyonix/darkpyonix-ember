//! The review hooks (`EMBER_CR_*`) a screen reads to open in a given state: a section, an open
//! sheet, a room, a sample.
//!
//! The app reads them from the environment, as `.github/scripts/preview/side-by-side.sh` sets
//! them for a capture. A preview sets the same hooks for its own thread with [`set`], and while
//! they are set the environment is not read at all, so a preview draws the same state whatever
//! the shell it runs in exported.

use std::cell::RefCell;
use std::env::VarError;

thread_local! {
    static HOOKS: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
}

/// A hook's value, read like `std::env::var`: from this thread's hooks when a preview set them,
/// otherwise from the environment.
pub fn var(name: &str) -> Result<String, VarError> {
    HOOKS.with_borrow(|hooks| match hooks {
        Some(hooks) => hooks
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .ok_or(VarError::NotPresent),
        None => std::env::var(name),
    })
}

/// Test and preview builds only.
#[cfg(any(test, compose_rust_preview))]
/// Sets this thread's hooks to `hooks` (`Some`), or goes back to the environment (`None`).
pub fn set(hooks: Option<&[(&str, &str)]>) {
    let owned = hooks.map(|h| h.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect());
    HOOKS.with_borrow_mut(|cell| *cell = owned);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l37_a_preview_hook_replaces_the_environment_on_its_thread() {
        set(Some(&[("EMBER_CR_VCS_SECTION", "stash")]));
        assert_eq!(var("EMBER_CR_VCS_SECTION").as_deref(), Ok("stash"));
        // Set hooks stand alone: a name they do not hold is absent, whatever the environment has.
        assert_eq!(var("PATH"), Err(VarError::NotPresent));
        assert!(std::thread::spawn(|| var("PATH").is_ok()).join().unwrap());
        set(None);
        assert!(var("PATH").is_ok());
    }
}
