//! Opening a web screen in its own window (SPEC `FR-L41.4` (5), (6), #1243): the app starts
//! `ember-web-window`, holds its stdin and stdout, records it (`FR-P8`) and forgets it when the
//! user closes it. The window itself is `crate::web_window`.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::app::open_windows::{self, WindowEntry};
use crate::core::api::WebScreen;
use crate::web_window::cli::{Args, BIN_NAME, CONVERSATION_LINE, FOCUS_LINE, Show, USER_CLOSED_EXIT_CODE};

/// The button that opens a screen's window from a conversation.
pub const OPEN_CARD: &str = "PWA 창으로 열기";
/// The same button in the 앱 list.
pub const OPEN_ROW: &str = "창으로 열기";
pub const ON_PHONE: &str = "휴대폰에서는 웹 화면 창을 열 수 없습니다.";

/// The screen a window is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub screen: String,
    pub title: String,
    /// The conversation that showed it.
    pub session: Option<String>,
}

impl Target {
    pub fn of(screen: &WebScreen) -> Target {
        Target {
            screen: screen.id.clone(),
            title: crate::app::installed_apps::shown_title(&screen.title).to_owned(),
            session: screen.session.clone(),
        }
    }
}

/// A window this app started: its screen, and the pipe that brings it forward and, by closing,
/// ends it with the app. The pipe is `None` between the claim and the start.
struct Open {
    screen: String,
    stdin: Option<ChildStdin>,
}

/// The windows this app started that are still open.
#[derive(Clone, Default)]
pub struct Windows(Arc<Mutex<Vec<Open>>>);

impl Windows {
    fn lock(&self) -> MutexGuard<'_, Vec<Open>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts `command` as the window of `screen`, unless one is open: that one comes forward.
    /// Returns whether a window started. `on_conversation` hears the window's link, and `on_end`
    /// whether the user closed it. Both are called on a thread of the window's own.
    pub fn start(
        &self,
        screen: &str,
        mut command: Command,
        on_conversation: impl Fn() + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> std::io::Result<bool> {
        {
            // The check and the claim hold one lock, so a reopen racing a press opens one window.
            let mut open = self.lock();
            if let Some(window) = open.iter_mut().find(|w| w.screen == screen) {
                if let Some(stdin) = &mut window.stdin {
                    writeln!(stdin, "{FOCUS_LINE}")?;
                }
                return Ok(false);
            }
            open.push(Open { screen: screen.to_owned(), stdin: None });
        }
        let started = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().and_then(|mut child| {
            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            if let Some(window) = self.lock().iter_mut().find(|w| w.screen == screen) {
                window.stdin = stdin;
            }
            let (windows, screen) = (self.clone(), screen.to_owned());
            std::thread::Builder::new().name("web-window".into()).spawn(move || {
                for line in stdout.into_iter().flat_map(|out| BufReader::new(out).lines()).map_while(Result::ok) {
                    if line == CONVERSATION_LINE {
                        on_conversation();
                    }
                }
                let closed = child.wait().is_ok_and(|status| status.code() == Some(USER_CLOSED_EXIT_CODE));
                windows.release(&screen);
                on_end(closed);
            })
        });
        match started {
            Ok(_) => Ok(true),
            Err(e) => {
                self.release(screen);
                Err(e)
            }
        }
    }

    /// Lets every window go: each reads the end of its stdin and closes, and stays recorded.
    pub fn let_go(&self) {
        for window in self.lock().iter_mut() {
            window.stdin = None;
        }
    }

    fn release(&self, screen: &str) {
        self.lock().retain(|w| w.screen != screen);
    }
}

/// The windows of this app.
pub fn windows() -> &'static Windows {
    static WINDOWS: std::sync::LazyLock<Windows> = std::sync::LazyLock::new(Windows::default);
    &WINDOWS
}

/// The window's binary beside this one, when it is there.
fn window_bin() -> Option<PathBuf> {
    let bin = std::env::current_exe().ok()?.parent()?.join(BIN_NAME);
    bin.is_file().then_some(bin)
}

/// Why no web screen's window opens here; `None` when it can.
pub fn unavailable() -> Option<&'static str> {
    if crate::app::mobile_ide::IdePlatform::current().is_mobile() {
        return Some(ON_PHONE);
    }
    window_bin().is_none().then_some(crate::app::installed_apps::WINDOW_MISSING)
}

/// Opens `target`'s window, or brings it forward when it is open, and records it.
pub fn open(target: Target) -> Result<(), String> {
    let s = crate::app::services::services();
    if s.demo.is_some() {
        return Err(crate::app::demo::UNAVAILABLE.to_owned());
    }
    if let Some(why) = unavailable() {
        return Err(why.to_owned());
    }
    let bin = window_bin().ok_or(crate::app::installed_apps::WINDOW_MISSING)?;
    let session_title =
        target.session.as_deref().and_then(|id| s.client.read(|st| st.session(id).map(|v| v.record.title.clone())));
    let entry = WindowEntry::of_web(&target, open_windows::now_ms());
    let key = entry.key();
    let mut command = Command::new(bin);
    command.args(
        Args {
            show: Show::Screen {
                screen: target.screen.clone(),
                title: target.title.clone(),
                session: target.session.clone(),
                session_title,
            },
            with_app: true,
        }
        .to_args(),
    );
    let session = target.session.clone();
    let on_conversation = move || {
        if let Some(id) = session.clone() {
            // Opening a conversation starts work on the app's runtime.
            s.rt.spawn(async move { s.ui.bring_conversation(&id) });
        }
    };
    let on_end = move |closed| {
        if closed {
            open_windows::forget(&key);
        }
    };
    let started = windows()
        .start(&target.screen, command, on_conversation, on_end)
        .map_err(|e| format!("웹 화면 창을 열지 못했습니다: {e}"))?;
    if started {
        open_windows::record(entry);
    }
    Ok(())
}

/// [`open`] for a press: a failure is a notice.
pub fn open_or_notice(target: Target) {
    if let Err(why) = open(target) {
        crate::app::ui::cr::notice::post(why);
    }
}
