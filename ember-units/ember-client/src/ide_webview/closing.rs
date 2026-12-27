//! Closing an IDE window without losing text (SPEC `FR-P8` (3), #1579).
//!
//! The workbench writes the backup of unsaved text a moment after the last key, into the browser's
//! storage. It says whether that is done in its `beforeunload` handler, which it prevents while a
//! backup is missing. A webview window that is closed never fires that event, so the window
//! fires it ([`ASK_PAGE_JS`]) and closes once the page lets it. A workbench that lets it has shut
//! down, so the window must then close.

use std::collections::HashMap;
use std::time::Duration;

use crate::ide_webview::cli::USER_CLOSED_EXIT_CODE;

/// Answers `true` when the page may close.
pub const ASK_PAGE_JS: &str = "window.dispatchEvent(new Event('beforeunload', { cancelable: true }))";
/// How often the page is asked, and for how long.
pub const ASK_EVERY: Duration = Duration::from_millis(200);
pub const ASK_FOR: Duration = Duration::from_secs(5);

/// What the two buttons of [`question_script`] send.
pub const CLOSE_ANYWAY: &str = "ember:close-anyway";
pub const KEEP_OPEN: &str = "ember:keep-open";

/// Who closes the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    User,
    /// The app ended.
    App,
}

impl Why {
    /// What the program ends with when this closes its last window (SPEC FR-P8 (3)): the user's own
    /// code, so the app forgets the window, or 0 with the app, so it is kept.
    pub fn exit_code(self) -> i32 {
        match self {
            Why::User => USER_CLOSED_EXIT_CODE,
            Why::App => 0,
        }
    }
}

/// What a wish to close leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnClose {
    /// Ask the page, as this attempt.
    Ask(u64),
    /// The page is being asked already.
    Wait,
    /// The user closes a window that asked them already.
    CloseNow,
}

#[derive(Debug)]
struct Closing {
    why: Why,
    attempt: u64,
    gave_up: bool,
}

/// The windows that are closing, by their logical id.
#[derive(Debug, Default)]
pub struct Closings {
    windows: HashMap<String, Closing>,
    attempts: u64,
}

impl Closings {
    pub fn request(&mut self, id: &str, why: Why) -> OnClose {
        match self.windows.get_mut(id) {
            Some(c) if !c.gave_up => {
                if why == Why::User {
                    c.why = why;
                }
                OnClose::Wait
            }
            Some(c) if c.why == Why::User && why == Why::User => OnClose::CloseNow,
            _ => {
                self.attempts += 1;
                let attempt = self.attempts;
                self.windows.insert(id.to_owned(), Closing { why, attempt, gave_up: false });
                OnClose::Ask(attempt)
            }
        }
    }

    /// Whether `attempt` still asks the page.
    pub fn asks(&self, id: &str, attempt: u64) -> bool {
        self.windows.get(id).is_some_and(|c| c.attempt == attempt && !c.gave_up)
    }

    /// The time of `attempt` is over: who wanted the window closed, when it is still open for it.
    pub fn give_up(&mut self, id: &str, attempt: u64) -> Option<Why> {
        let c = self.windows.get_mut(id).filter(|c| c.attempt == attempt && !c.gave_up)?;
        c.gave_up = true;
        Some(c.why)
    }

    /// The window closes: for whom. The user, when nobody asked for it here.
    pub fn close(&mut self, id: &str) -> Why {
        self.windows.remove(id).map_or(Why::User, |c| c.why)
    }

    /// The user keeps the window open.
    pub fn keep_open(&mut self, id: &str) {
        self.windows.remove(id);
    }
}

/// Shows the question over the page. It is built from elements, because the workbench's policy
/// refuses HTML given as text.
pub fn question_script() -> String {
    format!(
        "(function () {{\n\
           var ID = 'ember-close-question';\n\
           if (document.getElementById(ID)) return;\n\
           var back = document.createElement('div');\n\
           back.id = ID;\n\
           back.style.cssText = 'position:fixed;inset:0;z-index:2147483647;display:flex;align-items:center;justify-content:center;background:rgba(0,0,0,.5);font:13px system-ui';\n\
           var box = document.createElement('div');\n\
           box.setAttribute('role', 'alertdialog');\n\
           box.style.cssText = 'max-width:420px;padding:20px;border-radius:8px;background:#252526;color:#eee;line-height:1.5';\n\
           var text = document.createElement('p');\n\
           text.style.margin = '0 0 16px';\n\
           text.textContent = {QUESTION:?};\n\
           box.appendChild(text);\n\
           function button(label, message) {{\n\
             var b = document.createElement('button');\n\
             b.textContent = label;\n\
             b.style.cssText = 'margin-right:8px;padding:6px 14px;border:0;border-radius:4px;background:#3a3d41;color:#fff;font:inherit;cursor:pointer';\n\
             b.addEventListener('click', function () {{ back.remove(); window.ipc.postMessage(message); }});\n\
             box.appendChild(b);\n\
             return b;\n\
           }}\n\
           var keep = button({KEEP_LABEL:?}, {KEEP_OPEN:?});\n\
           button({CLOSE_LABEL:?}, {CLOSE_ANYWAY:?});\n\
           back.appendChild(box);\n\
           document.body.appendChild(back);\n\
           keep.focus();\n\
         }})();"
    )
}

const QUESTION: &str = "저장하지 않은 글을 아직 보관하지 못했습니다. 지금 닫으면 그 글을 잃을 수 있습니다.";
const KEEP_LABEL: &str = "계속 열어 두기";
const CLOSE_LABEL: &str = "닫기";

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC FR-P8 (3), #1579: a user's close asks the page, then the user, and a second close after
    /// that question closes the window, also when the page no longer answers.
    #[test]
    fn fr_p8_windows_a_user_close_asks_the_page_then_the_user() {
        let mut c = Closings::default();
        let OnClose::Ask(first) = c.request("a", Why::User) else { panic!("the page is asked first") };
        assert_eq!(c.request("a", Why::User), OnClose::Wait, "one question at a time");
        assert!(c.asks("a", first));
        assert_eq!(c.give_up("a", first), Some(Why::User));
        assert!(!c.asks("a", first));
        assert_eq!(c.give_up("a", first), None, "the user is asked once");
        assert_eq!(c.request("a", Why::User), OnClose::CloseNow);

        c.keep_open("a");
        let OnClose::Ask(second) = c.request("a", Why::User) else { panic!("kept open, it starts over") };
        assert_ne!(first, second);
        assert_eq!(c.give_up("a", first), None, "an old attempt decides nothing");
        assert!(c.asks("a", second));
    }

    /// The end of the app never forces a window, and is not taken for a user's close.
    #[test]
    fn fr_p8_windows_the_end_of_the_app_leaves_a_window_that_is_not_ready() {
        let mut c = Closings::default();
        let OnClose::Ask(app) = c.request("a", Why::App) else { panic!() };
        assert_eq!(c.give_up("a", app), Some(Why::App));
        assert!(matches!(c.request("a", Why::User), OnClose::Ask(_)), "the user has not been asked yet");

        c.request("b", Why::App);
        assert_eq!(c.close("b"), Why::App);
        c.request("b", Why::App);
        assert_eq!(c.request("b", Why::User), OnClose::Wait);
        assert_eq!(c.close("b"), Why::User, "the user closed it meanwhile");
        // A page that lets the window go after its time has shut down, so it closes for its reason.
        let OnClose::Ask(late) = c.request("b", Why::App) else { panic!() };
        c.give_up("b", late);
        assert_eq!(c.close("b"), Why::App);
    }

    /// SPEC FR-P8 (3): the app reads a user's close from the exit code, and the app's own end is no such
    /// close. Each way a close is decided ends with the code of who asked for it.
    #[test]
    fn fr_p8_windows_a_user_close_exits_with_its_own_code() {
        let user = crate::app::ide::WEBVIEW_USER_CLOSED_EXIT_CODE;
        let mut c = Closings::default();
        // The page lets it go.
        c.request("a", Why::User);
        assert_eq!(c.close("a").exit_code(), user);
        // The page did not answer, and the user closes it anyway.
        let OnClose::Ask(attempt) = c.request("a", Why::User) else { panic!() };
        c.give_up("a", attempt);
        assert_eq!(c.request("a", Why::User), OnClose::CloseNow);
        assert_eq!(c.close("a").exit_code(), user);
        // The app ended.
        c.request("a", Why::App);
        assert_eq!(c.close("a").exit_code(), 0);
    }

    #[test]
    fn fr_p8_windows_the_question_is_built_without_html_text() {
        let js = question_script();
        for part in [QUESTION, KEEP_LABEL, CLOSE_LABEL, KEEP_OPEN, CLOSE_ANYWAY] {
            assert!(js.contains(&format!("{part:?}")), "{part}");
        }
        assert!(!js.contains("innerHTML"));
    }
}
