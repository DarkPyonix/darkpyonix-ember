//! The home screen of a phone (SPEC `FR-L41.6` (5) to (7)): the shortcuts of installed web-screen
//! apps. The launcher owns them: it asks the user before it takes one and does not report a
//! refusal, and only the user can take one off.

use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

#[cfg(target_os = "android")]
mod android;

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

/// The home screen of this device: Android's, once the app's Activity attached it.
pub fn current() -> Option<&'static dyn HomeScreen> {
    #[cfg(target_os = "android")]
    if android::attached() {
        return Some(&android::Android);
    }
    None
}

/// The listener of taps, and the last tap that came before it.
struct Taps {
    listener: Option<fn(String)>,
    waiting: Option<String>,
}

static TAPS: Mutex<Taps> = Mutex::new(Taps { listener: None, waiting: None });

/// The address of a tapped shortcut, as the system gave it. A tap that starts the app comes before
/// the app listens, so the last one waits for [`on_tap`].
pub fn tapped(address: String) {
    let mut taps = TAPS.lock().unwrap_or_else(|e| e.into_inner());
    match taps.listener {
        Some(listener) => {
            drop(taps);
            listener(address);
        }
        None => taps.waiting = Some(address),
    }
}

/// Has `listener` run for every tap, the waiting one first.
pub fn on_tap(listener: fn(String)) {
    let waiting = {
        let mut taps = TAPS.lock().unwrap_or_else(|e| e.into_inner());
        taps.listener = Some(listener);
        taps.waiting.take()
    };
    if let Some(address) = waiting {
        listener(address);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC FR-L41.6 (6): the tap that started the app is not lost.
    #[test]
    fn fr_l41_6_a_tap_waits_for_the_app() {
        static HEARD: Mutex<Vec<String>> = Mutex::new(Vec::new());
        tapped("ember-app://one".into());
        tapped("ember-app://two".into());
        on_tap(|address| HEARD.lock().unwrap().push(address));
        tapped("ember-app://three".into());
        assert_eq!(*HEARD.lock().unwrap(), ["ember-app://two", "ember-app://three"]);
    }
}
