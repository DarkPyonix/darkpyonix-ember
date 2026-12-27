//! The installed app updates itself (SPEC `NFR-R2`, #880).
//!
//! Velopack installs and updates the desktop app. Three parts:
//!
//! - [`startup`]: Velopack's startup hook, the first thing the desktop `main` runs, so the
//!   install, update and uninstall hooks exit before any window. A downloaded update is not applied at start on its own: applying is the user's
//!   choice (NFR-R2 (5)).
//! - [`Updater`]: a small state machine over an [`UpdateBackend`]. The real backend is
//!   Velopack's `UpdateManager` in the platform driver ([`ember_platform::self_update`],
//!   desktop only); the tests use a fake one. Every call on it
//!   blocks, so the app runs it on the runtime's blocking pool ([`request_check`]).
//! - [`state_text`] and the button rules the 설정 section reads (`ui::cr::self_update`).
//!
//! The feed is [`DEFAULT_FEED`] (GitHub Releases, `releases/latest/download`); Velopack's
//! `HttpSource` reads `releases.<channel>.json` and the packages under that base, for the
//! channel the installed package was built with. [`FEED_ENV`] overrides it with another URL
//! or a local directory.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// Where the packages and `releases.<channel>.json` live: the newest GitHub release.
pub const DEFAULT_FEED: &str = "https://github.com/DarkPyonix/darkpyonix-ember/releases/latest/download";

/// The newest release's page, for a person who replaces the app by hand (NFR-R2 (8)).
pub const RELEASE_PAGE: &str = "https://github.com/DarkPyonix/darkpyonix-ember/releases/latest";

/// Overrides [`DEFAULT_FEED`]: an `http(s)://` URL, or a local directory holding a feed.
pub const FEED_ENV: &str = "EMBER_UPDATE_FEED";

/// The version this binary was built as. The release job refuses a tag that differs from it,
/// so it is also the installed package's version.
pub const RUNNING_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where to look for updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    Url(String),
    Dir(PathBuf),
}

/// The feed for an [`FEED_ENV`] value: unset or blank is [`DEFAULT_FEED`], `http://` or
/// `https://` is a URL, anything else a directory.
pub fn feed_from(value: Option<&str>) -> Feed {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Feed::Url(DEFAULT_FEED.to_string()),
        Some(v) if v.starts_with("http://") || v.starts_with("https://") => Feed::Url(v.to_string()),
        Some(v) => Feed::Dir(PathBuf::from(v)),
    }
}

/// [`feed_from`] for the environment.
pub fn feed_from_env() -> Feed {
    feed_from(std::env::var(FEED_ENV).ok().as_deref())
}

/// Which step failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Check,
    Download,
    /// The hand-over to the updater failed after the app had saved and closed its parts.
    Apply,
    /// The update was not put in place: it could not be prepared, or an earlier run handed it over
    /// and this start is still the old version.
    Install,
}

/// Where the update stands. Versions are the feed's strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    /// A build Velopack did not install (`cargo run`, the Store package, Android, iOS):
    /// nothing is checked.
    NotInstalled,
    /// Installed, not checked yet.
    Idle,
    Checking,
    /// No newer release; the installed version.
    UpToDate(String),
    /// A newer release was found; its download starts at once.
    Available(String),
    Downloading(String),
    /// Downloaded; applied when the user restarts with it.
    Ready(String),
    Failed { stage: Stage, reason: String },
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Nothing newer (or an empty feed); the installed version.
    UpToDate(String),
    /// A newer release to download.
    Available(String),
    /// A newer release already downloaded (an earlier run), waiting to be applied.
    Pending(String),
}

/// The update mechanism. Every call blocks. Velopack's `UpdateManager` on the desktop,
/// a fake in the tests.
pub trait UpdateBackend: Send + Sync + 'static {
    /// Reads the feed. Remembers what it found for [`UpdateBackend::download`] and
    /// [`UpdateBackend::apply_and_restart`].
    fn check(&self) -> Result<Found, String>;
    /// Downloads the release the last [`UpdateBackend::check`] found.
    fn download(&self) -> Result<(), String>;
    /// Makes the downloaded release ready to replace the app, before anything is saved or closed.
    /// Answers the folder it made for that, if it needed one (NFR-R2 (7)).
    fn prepare(&self) -> Result<Option<PathBuf>, String>;
    /// Applies the prepared release and restarts the app. Does not return on success.
    fn apply_and_restart(&self) -> Result<(), String>;
}

/// An update the app handed over to the updater, which works after the app has ended
/// (NFR-R2 (8)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Attempt {
    /// The version that handed it over.
    from: String,
    /// The version that is to come.
    to: String,
    /// The folder [`UpdateBackend::prepare`] made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<PathBuf>,
}

impl Attempt {
    fn write(&self, path: &Path) -> std::io::Result<()> {
        crate::app::atomic_file::write_atomic(path, &serde_json::to_vec(self)?)
    }

    /// Reads the record at `path`, then removes it and the folder it names.
    fn take(path: &Path) -> Option<Attempt> {
        let bytes = std::fs::read(path).ok()?;
        if let Err(e) = std::fs::remove_file(path) {
            tracing::warn!("the record of the last update stays: {e}");
        }
        let attempt = serde_json::from_slice::<Attempt>(&bytes)
            .inspect_err(|e| tracing::warn!("the record of the last update is unreadable: {e}"))
            .ok()?;
        if let Some(folder) = &attempt.folder {
            ember_platform::self_update::remove_copy(folder);
        }
        Some(attempt)
    }
}

/// The state machine. One check (with its download) runs at a time.
pub struct Updater {
    backend: Option<Arc<dyn UpdateBackend>>,
    state: Mutex<UpdateState>,
    busy: AtomicBool,
    /// Where an [`Attempt`] is recorded; `None` without a data folder.
    attempt: Option<PathBuf>,
    on_change: Box<dyn Fn(&UpdateState) + Send + Sync>,
}

impl Updater {
    /// `backend` is `None` for a build Velopack did not install. `attempt` is the file an update
    /// is recorded in when it is handed over. `on_change` hears every new state, from whatever
    /// thread made it.
    pub fn new(
        backend: Option<Arc<dyn UpdateBackend>>,
        attempt: Option<PathBuf>,
        on_change: impl Fn(&UpdateState) + Send + Sync + 'static,
    ) -> Self {
        let state = if backend.is_some() { UpdateState::Idle } else { UpdateState::NotInstalled };
        Updater {
            backend,
            state: Mutex::new(state),
            busy: AtomicBool::new(false),
            attempt,
            on_change: Box::new(on_change),
        }
    }

    /// Clears the record of an update an earlier run handed over. True, with
    /// [`Stage::Install`] shown, when `running` is still the version that handed it over.
    pub fn last_update_failed(&self, running: &str) -> bool {
        if self.backend.is_none() {
            return false;
        }
        let Some(attempt) = self.attempt.as_deref().and_then(Attempt::take) else { return false };
        if attempt.from != running {
            return false;
        }
        let reason = format!("still {running} after the update to {}", attempt.to);
        tracing::warn!(stage = "install", "self-update was not installed: {reason}");
        self.set(UpdateState::Failed { stage: Stage::Install, reason });
        true
    }

    /// The current state.
    pub fn state(&self) -> UpdateState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, next: UpdateState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = next.clone();
        (self.on_change)(&next);
    }

    /// Claims the one check slot and shows [`UpdateState::Checking`]. False (and nothing
    /// changes) when the build is not installed, a check or download runs, or an update is
    /// already downloaded.
    pub fn begin_check(&self) -> bool {
        if self.backend.is_none() || matches!(self.state(), UpdateState::Ready(_)) {
            return false;
        }
        if self.busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        self.set(UpdateState::Checking);
        true
    }

    /// The rest of a check [`Updater::begin_check`] started: read the feed, download a newer
    /// release. Blocks. Releases the slot.
    pub fn finish_check(&self) {
        let Some(backend) = self.backend.clone() else { return };
        let next = match backend.check() {
            Err(reason) => {
                tracing::warn!(stage = "check", "self-update check failed: {reason}");
                UpdateState::Failed { stage: Stage::Check, reason }
            }
            Ok(Found::UpToDate(v)) => UpdateState::UpToDate(v),
            Ok(Found::Pending(v)) => UpdateState::Ready(v),
            Ok(Found::Available(v)) => {
                self.set(UpdateState::Available(v.clone()));
                self.set(UpdateState::Downloading(v.clone()));
                match backend.download() {
                    Ok(()) => UpdateState::Ready(v),
                    Err(reason) => {
                        tracing::warn!(stage = "download", "self-update download failed: {reason}");
                        UpdateState::Failed { stage: Stage::Download, reason }
                    }
                }
            }
        };
        self.set(next);
        self.busy.store(false, Ordering::Release);
    }

    /// [`Updater::begin_check`] then [`Updater::finish_check`], blocking. False when the
    /// check was not started.
    pub fn check_now(&self) -> bool {
        if !self.begin_check() {
            return false;
        }
        self.finish_check();
        true
    }

    /// Applies a downloaded update and restarts. The update is prepared first; then `before` runs
    /// (the app saves its preferences and cache), and the hand-over is recorded for the next start.
    /// Returns only when nothing was ready or a step failed.
    pub fn apply(&self, before: impl FnOnce()) -> bool {
        let Some(backend) = self.backend.clone() else { return false };
        let UpdateState::Ready(to) = self.state() else { return false };
        // A second click while the first one saves and applies does nothing.
        if self.busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        let failed = match backend.prepare() {
            Ok(folder) => {
                before();
                self.hand_over(&*backend, Attempt { from: RUNNING_VERSION.to_string(), to, folder })
                    .map_err(|reason| (Stage::Apply, reason))
            }
            Err(reason) => Err((Stage::Install, reason)),
        };
        if let Err((stage, reason)) = failed {
            tracing::warn!(?stage, "self-update apply failed: {reason}");
            self.set(UpdateState::Failed { stage, reason });
        }
        self.busy.store(false, Ordering::Release);
        false
    }

    /// Records `attempt` and starts the updater. Returns only when that failed, with the record
    /// and its folder removed.
    fn hand_over(&self, backend: &dyn UpdateBackend, attempt: Attempt) -> Result<(), String> {
        if let Some(path) = &self.attempt {
            // The update goes on without the record: only the word about a failure is lost.
            if let Err(e) = attempt.write(path) {
                tracing::warn!("the update is not recorded: {e}");
            }
        }
        let done = backend.apply_and_restart();
        if done.is_err() {
            if let Some(path) = &self.attempt {
                let _ = std::fs::remove_file(path);
            }
            if let Some(folder) = &attempt.folder {
                ember_platform::self_update::remove_copy(folder);
            }
        }
        done
    }
}

// ---- what 설정 shows ----------------------------------------------------------------------

/// The section's title and the line under it.
pub const TITLE: &str = "업데이트";
pub const SUBTITLE: &str = "설치된 Ember는 GitHub 릴리스에서 새 버전을 확인합니다.";
pub const VERSION_LABEL: &str = "현재 버전";
pub const CHECK_LABEL: &str = "업데이트 확인";
pub const RESTART_LABEL: &str = "업데이트 후 다시 시작";
pub const DOWNLOAD_PAGE_LABEL: &str = "다운로드 페이지";

/// The line for a state.
pub fn state_text(state: &UpdateState) -> String {
    match state {
        UpdateState::NotInstalled => {
            "설치 프로그램으로 설치한 앱이 아니므로 업데이트를 확인하지 않습니다.".to_string()
        }
        UpdateState::Idle => "아직 업데이트를 확인하지 않았습니다.".to_string(),
        UpdateState::Checking => "업데이트를 확인하는 중입니다.".to_string(),
        UpdateState::UpToDate(v) => format!("최신 버전을 사용하고 있습니다 ({v})."),
        UpdateState::Available(v) => format!("새 버전 {v}을(를) 찾았습니다."),
        UpdateState::Downloading(v) => format!("새 버전 {v}을(를) 내려받는 중입니다."),
        UpdateState::Ready(v) => format!("새 버전 {v}을(를) 내려받았습니다. 다시 시작하면 적용됩니다."),
        UpdateState::Failed { stage: Stage::Check, .. } => {
            "업데이트를 확인하지 못했습니다. 잠시 후 다시 시도해 주세요.".to_string()
        }
        UpdateState::Failed { stage: Stage::Download, .. } => {
            "새 버전을 내려받지 못했습니다. 네트워크 상태를 확인한 뒤 다시 시도해 주세요.".to_string()
        }
        UpdateState::Failed { stage: Stage::Apply, .. } => {
            "업데이트를 적용하지 못했습니다. 앱을 닫았다가 다시 열어 주세요.".to_string()
        }
        UpdateState::Failed { stage: Stage::Install, .. } => {
            "업데이트를 설치하지 못했습니다. 다운로드 페이지에서 새 버전을 받아 앱을 교체해 주세요.".to_string()
        }
    }
}

/// The message shown wherever the user is, for a state they would not look for in 설정.
pub fn notice_text(state: &UpdateState) -> Option<&'static str> {
    match state {
        UpdateState::Failed { stage: Stage::Install, .. } => {
            Some("업데이트를 설치하지 못했습니다. 설정의 업데이트에서 새 버전을 직접 받을 수 있습니다.")
        }
        _ => None,
    }
}

/// 다운로드 페이지 shows only when the app could not replace itself.
pub fn can_download_by_hand(state: &UpdateState) -> bool {
    matches!(state, UpdateState::Failed { stage: Stage::Install, .. })
}

/// 업데이트 확인 is offered unless the build is not installed, a check or download runs, or
/// an update is ready.
pub fn can_check(state: &UpdateState) -> bool {
    !matches!(
        state,
        UpdateState::NotInstalled
            | UpdateState::Checking
            | UpdateState::Available(_)
            | UpdateState::Downloading(_)
            | UpdateState::Ready(_)
    )
}

/// 업데이트 후 다시 시작 shows only with a downloaded update.
pub fn can_restart(state: &UpdateState) -> bool {
    matches!(state, UpdateState::Ready(_))
}

// ---- the app's one updater -------------------------------------------------------------------

static UPDATER: OnceLock<Arc<Updater>> = OnceLock::new();

/// The installed updater, once [`start`] ran (the main shell process only).
pub fn current() -> Option<Arc<Updater>> {
    UPDATER.get().cloned()
}

/// Velopack's startup hook (NFR-R2 (1)): the first thing the desktop `main` runs. On an
/// install, update or uninstall hook it exits the process; otherwise it returns at once, also
/// for a build Velopack did not install. The platform driver runs it
/// ([`ember_platform::self_update::startup`]; nothing on Android and iOS). Its uninstall hook
/// removes the login entry ([`crate::app::login_start::on_uninstall`], FR-P8 (4b)).
pub fn startup() {
    ember_platform::self_update::startup(crate::app::login_start::on_uninstall);
}

/// The real backend for `feed`, or `None` for a build Velopack did not install (and on
/// Android and iOS). Another error opening it is logged and also reads as `None`.
pub fn open_backend(feed: &Feed) -> Option<Arc<dyn UpdateBackend>> {
    let source = match feed {
        Feed::Url(url) => ember_platform::self_update::Source::Url(url.clone()),
        Feed::Dir(dir) => ember_platform::self_update::Source::Dir(dir.clone()),
    };
    match ember_platform::self_update::Installer::open(&source) {
        Ok(b) => Some(Arc::new(b)),
        Err(e) => {
            tracing::info!("self-update off: {e}");
            None
        }
    }
}

/// [`UpdateBackend`] over the platform driver's Velopack installer.
impl UpdateBackend for ember_platform::self_update::Installer {
    fn check(&self) -> Result<Found, String> {
        use ember_platform::self_update::Check;
        Ok(match ember_platform::self_update::Installer::check(self)? {
            Check::UpToDate(v) => Found::UpToDate(v),
            Check::Available(v) => Found::Available(v),
            Check::Pending(v) => Found::Pending(v),
        })
    }

    fn download(&self) -> Result<(), String> {
        ember_platform::self_update::Installer::download(self)
    }

    fn prepare(&self) -> Result<Option<PathBuf>, String> {
        ember_platform::self_update::Installer::prepare(self)
    }

    fn apply_and_restart(&self) -> Result<(), String> {
        ember_platform::self_update::Installer::apply_and_restart(self)
    }
}

/// Installs the app's updater with `backend` and checks once on `rt`'s blocking pool
/// (NFR-R2 (3)); `on_change` hears every state. A start that finds the last update not installed
/// says so and leaves the check to the user, because its result would hide that (NFR-R2 (8)). A
/// second call does nothing.
pub fn start(
    rt: &tokio::runtime::Handle,
    backend: Option<Arc<dyn UpdateBackend>>,
    attempt: Option<PathBuf>,
    on_change: impl Fn(&UpdateState) + Send + Sync + 'static,
) {
    let updater = Arc::new(Updater::new(backend, attempt, on_change));
    (updater.on_change)(&updater.state());
    if UPDATER.set(updater.clone()).is_err() {
        return;
    }
    if !updater.last_update_failed(RUNNING_VERSION) {
        request_check(rt);
    }
}

/// Starts a check on `rt`'s blocking pool, never on the UI thread. Ignored while one runs or
/// before [`start`].
pub fn request_check(rt: &tokio::runtime::Handle) -> bool {
    let Some(updater) = current() else { return false };
    if !updater.begin_check() {
        return false;
    }
    rt.spawn_blocking(move || updater.finish_check());
    true
}

/// Applies a downloaded update on its own thread (not a runtime thread, because `before`
/// may block on the runtime) and restarts the app.
pub fn request_apply(before: impl FnOnce() + Send + 'static) {
    let Some(updater) = current() else { return };
    std::thread::spawn(move || {
        updater.apply(before);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A backend that answers from a script. `gate`, when set, holds `check` until the test
    /// sends on it.
    struct Fake {
        check: Result<Found, String>,
        download: Result<(), String>,
        prepare: Result<Option<PathBuf>, String>,
        apply: Result<(), String>,
        /// Read when the update is handed over, as the updater's next start would find it.
        record: Option<PathBuf>,
        recorded: Mutex<Option<Attempt>>,
        gate: Mutex<Option<mpsc::Receiver<()>>>,
        entered: Mutex<Option<mpsc::Sender<()>>>,
        calls: Mutex<Vec<&'static str>>,
    }

    impl Fake {
        fn new(check: Result<Found, String>, download: Result<(), String>) -> Self {
            Fake {
                check,
                download,
                prepare: Ok(None),
                apply: Err("테스트".into()),
                record: None,
                recorded: Mutex::new(None),
                gate: Mutex::new(None),
                entered: Mutex::new(None),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl UpdateBackend for Fake {
        fn check(&self) -> Result<Found, String> {
            self.calls.lock().unwrap().push("check");
            if let Some(tx) = self.entered.lock().unwrap().take() {
                tx.send(()).unwrap();
            }
            if let Some(rx) = self.gate.lock().unwrap().take() {
                rx.recv().unwrap();
            }
            self.check.clone()
        }
        fn download(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("download");
            self.download.clone()
        }
        fn prepare(&self) -> Result<Option<PathBuf>, String> {
            self.calls.lock().unwrap().push("prepare");
            self.prepare.clone()
        }
        fn apply_and_restart(&self) -> Result<(), String> {
            self.calls.lock().unwrap().push("apply");
            if let Some(path) = &self.record {
                *self.recorded.lock().unwrap() = serde_json::from_slice(&std::fs::read(path).unwrap()).ok();
            }
            self.apply.clone()
        }
    }

    /// An updater over `fake` that records every state it reports.
    fn updater(fake: Option<Arc<Fake>>) -> (Updater, Arc<Mutex<Vec<UpdateState>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let backend = fake.map(|f| f as Arc<dyn UpdateBackend>);
        (Updater::new(backend, None, move |s| log.lock().unwrap().push(s.clone())), seen)
    }

    #[test]
    fn nfr_r2_a_build_not_installed_checks_nothing() {
        let (u, seen) = updater(None);
        assert_eq!(u.state(), UpdateState::NotInstalled);
        assert!(!u.check_now());
        assert!(!u.apply(|| panic!("nothing to apply")));
        assert_eq!(u.state(), UpdateState::NotInstalled);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn nfr_r2_up_to_date() {
        let fake = Arc::new(Fake::new(Ok(Found::UpToDate("0.1.0".into())), Ok(())));
        let (u, seen) = updater(Some(fake.clone()));
        assert_eq!(u.state(), UpdateState::Idle);
        assert!(u.check_now());
        assert_eq!(u.state(), UpdateState::UpToDate("0.1.0".into()));
        assert_eq!(*seen.lock().unwrap(), vec![UpdateState::Checking, UpdateState::UpToDate("0.1.0".into())]);
        assert_eq!(fake.calls(), vec!["check"]);
        assert!(u.check_now(), "a later check runs again");
    }

    #[test]
    fn nfr_r2_an_update_is_found_then_downloaded() {
        let fake = Arc::new(Fake::new(Ok(Found::Available("0.2.0".into())), Ok(())));
        let (u, seen) = updater(Some(fake.clone()));
        assert!(u.check_now());
        let v = || "0.2.0".to_string();
        assert_eq!(
            *seen.lock().unwrap(),
            vec![UpdateState::Checking, UpdateState::Available(v()), UpdateState::Downloading(v()), UpdateState::Ready(v())]
        );
        assert_eq!(fake.calls(), vec!["check", "download"]);
        assert!(!u.check_now(), "no check while an update waits to be applied");
    }

    #[test]
    fn nfr_r2_an_update_downloaded_earlier_is_ready_without_a_download() {
        let fake = Arc::new(Fake::new(Ok(Found::Pending("0.2.0".into())), Ok(())));
        let (u, _) = updater(Some(fake.clone()));
        assert!(u.check_now());
        assert_eq!(u.state(), UpdateState::Ready("0.2.0".into()));
        assert_eq!(fake.calls(), vec!["check"]);
    }

    #[test]
    fn nfr_r2_a_failed_check_is_shown_and_can_be_retried() {
        let fake = Arc::new(Fake::new(Err("Network error".into()), Ok(())));
        let (u, _) = updater(Some(fake.clone()));
        assert!(u.check_now());
        assert_eq!(u.state(), UpdateState::Failed { stage: Stage::Check, reason: "Network error".into() });
        assert!(can_check(&u.state()));
        assert!(u.check_now());
        assert_eq!(fake.calls(), vec!["check", "check"]);
    }

    #[test]
    fn nfr_r2_a_failed_download_is_shown() {
        let fake = Arc::new(Fake::new(Ok(Found::Available("0.2.0".into())), Err("Checksum did not match".into())));
        let (u, _) = updater(Some(fake.clone()));
        assert!(u.check_now());
        assert_eq!(u.state(), UpdateState::Failed { stage: Stage::Download, reason: "Checksum did not match".into() });
        assert!(!u.apply(|| panic!("nothing downloaded")));
        assert_eq!(fake.calls(), vec!["check", "download"]);
    }

    #[test]
    fn nfr_r2_a_second_check_while_one_runs_is_ignored() {
        let fake = Arc::new(Fake::new(Ok(Found::UpToDate("0.1.0".into())), Ok(())));
        let (release, gate) = mpsc::channel();
        let (entered_tx, entered) = mpsc::channel();
        *fake.gate.lock().unwrap() = Some(gate);
        *fake.entered.lock().unwrap() = Some(entered_tx);
        let (u, _) = updater(Some(fake.clone()));
        let u = Arc::new(u);
        let first = {
            let u = u.clone();
            std::thread::spawn(move || u.check_now())
        };
        entered.recv().unwrap();
        assert_eq!(u.state(), UpdateState::Checking);
        assert!(!u.check_now(), "a check asked for during a check is ignored");
        assert!(!u.begin_check());
        release.send(()).unwrap();
        assert!(first.join().unwrap());
        assert_eq!(fake.calls(), vec!["check"]);
        assert_eq!(u.state(), UpdateState::UpToDate("0.1.0".into()));
    }

    #[test]
    fn nfr_r2_apply_saves_first_and_reports_a_failure() {
        let fake = Arc::new(Fake::new(Ok(Found::Available("0.2.0".into())), Ok(())));
        let (u, _) = updater(Some(fake.clone()));
        let saved = Arc::new(AtomicBool::new(false));
        let s = saved.clone();
        assert!(!u.apply(|| panic!("nothing ready before a check")));
        assert!(u.check_now());
        assert!(!u.apply(move || s.store(true, Ordering::SeqCst)));
        assert!(saved.load(Ordering::SeqCst), "prefs and cache are saved before applying");
        assert_eq!(fake.calls(), vec!["check", "download", "prepare", "apply"]);
        assert_eq!(u.state(), UpdateState::Failed { stage: Stage::Apply, reason: "테스트".into() });
    }

    /// An updater with an update ready and its record in `dir`.
    fn ready_in(dir: &Path, fake: Fake) -> (Updater, Arc<Fake>, PathBuf) {
        let record = dir.join("update-attempt.json");
        let fake = Arc::new(Fake { record: Some(record.clone()), ..fake });
        let u = Updater::new(Some(fake.clone()), Some(record.clone()), |_| {});
        assert!(u.check_now());
        assert_eq!(u.state(), UpdateState::Ready("9.9.9".into()));
        (u, fake, record)
    }

    fn pending() -> Fake {
        Fake::new(Ok(Found::Pending("9.9.9".into())), Ok(()))
    }

    /// The folder a platform's `prepare` makes, with the package in it.
    fn copy_in(dir: &Path) -> PathBuf {
        let folder = dir.join("system-made").join("ember-update");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ember-full.nupkg"), b"package").unwrap();
        folder
    }

    #[test]
    fn nfr_r2_an_update_that_cannot_be_prepared_closes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (u, fake, record) = ready_in(dir.path(), Fake { prepare: Err("read-only disk".into()), ..pending() });
        u.apply(|| panic!("nothing is saved or closed for an update that cannot be installed"));
        assert_eq!(fake.calls(), vec!["check", "prepare"]);
        assert_eq!(u.state(), UpdateState::Failed { stage: Stage::Install, reason: "read-only disk".into() });
        assert!(!record.exists());
        assert!(u.check_now(), "the user can try again");
    }

    #[test]
    fn nfr_r2_an_update_is_recorded_before_it_is_handed_over() {
        let dir = tempfile::tempdir().unwrap();
        let folder = copy_in(dir.path());
        let (u, fake, record) = ready_in(dir.path(), Fake { prepare: Ok(Some(folder.clone())), apply: Ok(()), ..pending() });
        u.apply(|| {});
        let want = Attempt { from: RUNNING_VERSION.into(), to: "9.9.9".into(), folder: Some(folder.clone()) };
        assert_eq!(*fake.recorded.lock().unwrap(), Some(want));
        assert!(record.exists() && folder.exists(), "both stay for the updater and the next start");
    }

    #[test]
    fn nfr_r2_an_update_that_was_not_handed_over_leaves_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let folder = copy_in(dir.path());
        let (u, _, record) = ready_in(dir.path(), Fake { prepare: Ok(Some(folder.clone())), ..pending() });
        u.apply(|| {});
        assert!(matches!(u.state(), UpdateState::Failed { stage: Stage::Apply, .. }));
        assert!(!record.exists() && !folder.exists());
    }

    #[test]
    fn nfr_r2_the_next_start_says_that_an_update_was_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("update-attempt.json");
        let start = |running: &str| {
            let u = Updater::new(Some(Arc::new(pending())), Some(record.clone()), |_| {});
            (u.last_update_failed(running), u.state())
        };
        assert_eq!(start("0.5.0"), (false, UpdateState::Idle), "no update was handed over");

        let folder = copy_in(dir.path());
        let attempt = Attempt { from: "0.5.0".into(), to: "0.6.0".into(), folder: Some(folder.clone()) };
        attempt.write(&record).unwrap();
        let (failed, state) = start("0.5.0");
        assert!(failed);
        assert!(matches!(state, UpdateState::Failed { stage: Stage::Install, .. }), "{state:?}");
        assert!(notice_text(&state).is_some() && can_download_by_hand(&state) && can_check(&state));
        assert!(!record.exists() && !folder.exists());
        assert_eq!(start("0.5.0"), (false, UpdateState::Idle), "it is said once");

        // The new version runs: nothing to say, and the copy goes.
        let folder = copy_in(dir.path());
        attempt.write(&record).unwrap();
        assert_eq!(start("0.6.0"), (false, UpdateState::Idle));
        assert!(!record.exists() && !folder.exists());

        std::fs::write(&record, b"{").unwrap();
        assert_eq!(start("0.5.0"), (false, UpdateState::Idle), "an unreadable record says nothing");
        assert!(!record.exists());
    }

    #[test]
    fn nfr_r2_only_an_update_not_installed_is_said_outside_the_settings() {
        for stage in [Stage::Check, Stage::Download, Stage::Apply] {
            let state = UpdateState::Failed { stage, reason: "x".into() };
            assert_eq!(notice_text(&state), None, "{state:?}");
            assert!(!can_download_by_hand(&state), "{state:?}");
        }
        assert_eq!(notice_text(&UpdateState::Ready("0.2.0".into())), None);
        assert!(DEFAULT_FEED.starts_with(RELEASE_PAGE), "the page and the feed are one release");
    }

    #[test]
    fn nfr_r2_the_feed_defaults_to_github_and_the_env_value_overrides_it() {
        assert_eq!(feed_from(None), Feed::Url(DEFAULT_FEED.to_string()));
        assert_eq!(feed_from(Some("  ")), Feed::Url(DEFAULT_FEED.to_string()));
        assert_eq!(feed_from(Some("https://example.test/feed")), Feed::Url("https://example.test/feed".into()));
        assert_eq!(feed_from(Some("http://127.0.0.1:8000/")), Feed::Url("http://127.0.0.1:8000/".into()));
        assert_eq!(feed_from(Some(" /srv/ember-feed ")), Feed::Dir(PathBuf::from("/srv/ember-feed")));
        assert_eq!(DEFAULT_FEED, "https://github.com/DarkPyonix/darkpyonix-ember/releases/latest/download");
        assert_eq!(FEED_ENV, "EMBER_UPDATE_FEED");
    }

    #[test]
    fn nfr_r2_settings_text_and_buttons_for_every_state() {
        let v = || "0.2.0".to_string();
        let rows = [
            (UpdateState::NotInstalled, "설치 프로그램으로 설치한 앱이 아니므로 업데이트를 확인하지 않습니다.", false, false),
            (UpdateState::Idle, "아직 업데이트를 확인하지 않았습니다.", true, false),
            (UpdateState::Checking, "업데이트를 확인하는 중입니다.", false, false),
            (UpdateState::UpToDate("0.1.0".into()), "최신 버전을 사용하고 있습니다 (0.1.0).", true, false),
            (UpdateState::Available(v()), "새 버전 0.2.0을(를) 찾았습니다.", false, false),
            (UpdateState::Downloading(v()), "새 버전 0.2.0을(를) 내려받는 중입니다.", false, false),
            (UpdateState::Ready(v()), "새 버전 0.2.0을(를) 내려받았습니다. 다시 시작하면 적용됩니다.", false, true),
            (
                UpdateState::Failed { stage: Stage::Check, reason: "x".into() },
                "업데이트를 확인하지 못했습니다. 잠시 후 다시 시도해 주세요.",
                true,
                false,
            ),
            (
                UpdateState::Failed { stage: Stage::Download, reason: "x".into() },
                "새 버전을 내려받지 못했습니다. 네트워크 상태를 확인한 뒤 다시 시도해 주세요.",
                true,
                false,
            ),
            (
                UpdateState::Failed { stage: Stage::Apply, reason: "x".into() },
                "업데이트를 적용하지 못했습니다. 앱을 닫았다가 다시 열어 주세요.",
                true,
                false,
            ),
            (
                UpdateState::Failed { stage: Stage::Install, reason: "x".into() },
                "업데이트를 설치하지 못했습니다. 다운로드 페이지에서 새 버전을 받아 앱을 교체해 주세요.",
                true,
                false,
            ),
        ];
        for (state, text, check, restart) in rows {
            assert_eq!(state_text(&state), text, "{state:?}");
            assert_eq!(can_check(&state), check, "{state:?}");
            assert_eq!(can_restart(&state), restart, "{state:?}");
        }
        assert_eq!(RUNNING_VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn nfr_l4_self_update_messages_hide_raw_errors_and_use_hamnidache() {
        let raw_errors = [
            (Stage::Check, "ureq: connection refused (os error 61)"),
            (Stage::Download, "Checksum did not match for package"),
            (Stage::Apply, "Velopack Error: Access is denied"),
            (Stage::Install, "Velopack Error: Cross-device link (os error 18)"),
        ];
        for (stage, reason) in raw_errors {
            let text = state_text(&UpdateState::Failed { stage, reason: reason.into() });
            assert!(!text.contains(reason), "raw error leaked into UI: {text}");
            assert!(!text.contains("ureq") && !text.contains("Velopack") && !text.contains("Checksum"), "{text}");
            assert!(!text.contains("십시오"), "must use 합니다체, not 하십시오체: {text}");
            assert!(text.ends_with("주세요."), "must end in 합니다체: {text}");
        }

        let all_states = [
            UpdateState::NotInstalled,
            UpdateState::Idle,
            UpdateState::Checking,
            UpdateState::UpToDate("0.1.0".into()),
            UpdateState::Available("0.2.0".into()),
            UpdateState::Downloading("0.2.0".into()),
            UpdateState::Ready("0.2.0".into()),
            UpdateState::Failed { stage: Stage::Check, reason: "raw".into() },
            UpdateState::Failed { stage: Stage::Download, reason: "raw".into() },
            UpdateState::Failed { stage: Stage::Apply, reason: "raw".into() },
            UpdateState::Failed { stage: Stage::Install, reason: "raw".into() },
        ];
        for state in all_states {
            let text = state_text(&state);
            assert!(!text.contains("십시오"), "no 하십시오체: {text}");
            let polite = text.ends_with("습니다.")
                || text.ends_with("니다.")
                || text.ends_with("주세요.")
                || (text.contains("습니다 (") && text.ends_with(")."));
            assert!(polite, "every self-update message must use 합니다체: {text}");
        }
    }
}
