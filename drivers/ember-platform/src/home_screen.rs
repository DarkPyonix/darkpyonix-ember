//! The home screen of a phone (SPEC `FR-L41.6` (5) to (7)): the shortcuts of installed web-screen
//! apps. The launcher owns them: it asks the user before it takes one and does not report a
//! refusal, and only the user can take one off.

use std::io;
use std::path::PathBuf;

/// A shortcut, with the explicit intent a tap sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub id: String,
    pub label: String,
    /// A PNG file.
    pub icon: Option<PathBuf>,
    pub action: &'static str,
    pub package: &'static str,
    pub class: &'static str,
    pub data: String,
}

/// The calls on the system's shortcuts.
pub trait HomeScreen: Send + Sync {
    /// Whether the launcher takes a shortcut an app asks for.
    fn can_pin(&self) -> bool;
    /// The ids the home screen holds, those [`HomeScreen::disable`] turned off included.
    fn held(&self) -> io::Result<Vec<String>>;
    /// Has the launcher ask the user for `shortcut`. `taken` runs when the user takes it, on a thread
    /// of the system's; a refusal is not reported.
    fn pin(&self, shortcut: &Shortcut, taken: fn()) -> io::Result<()>;
    /// Turns the shortcut `id` off: a tap shows `message`. The id cannot be pinned again.
    fn disable(&self, id: &str, message: &str) -> io::Result<()>;
}

/// The home screen of this device. No build has one yet: Android's needs its Kotlin half, which
/// comes with the toolkit's web screen (`FR-L41.6` (1)).
pub fn current() -> Option<&'static dyn HomeScreen> {
    None
}
