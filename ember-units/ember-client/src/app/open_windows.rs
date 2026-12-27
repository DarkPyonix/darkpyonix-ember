//! The IDE and editor windows open on this device, opened again at the next start (SPEC `FR-P8`
//! (3), #1259).
//!
//! - **The record.** `<data folder>/open-windows.json` (format [`OPEN_WINDOWS_VERSION`]) lists
//!   per window its kind (`ember`, `vscode`, `gateway`), the computer id, the project, the folder,
//!   the session it was opened from and when. Never a ticket, a relay route, a server URL or an
//!   editor server path: those are asked for again at the next start, so the file holds nothing
//!   that authorises anything. It is written atomically and readable by its owner only
//!   ([`crate::app::atomic_file::write_atomic`]) on every open ([`record`]) and every close by the
//!   user ([`forget`]), never at exit, so a quit, a crash or a reboot leaves the windows of that
//!   moment in it. A file that does not read, or of another format, reads as empty (logged).
//! - **The reopen.** At the start of the desktop shell ([`start`]), one task waits (bounded) for
//!   the server connection, then opens each recorded window whose computer is online
//!   ([`reopen_plan`]); one that is offline or not probed yet is waited for during the run. A
//!   session or computer the server no longer knows (404), or a refusal, drops the window with one
//!   notice; a refused token opens nothing and says so once. A JetBrains Gateway hand-off is
//!   opened once and then forgotten (the app cannot see that window close).
//! - **One helper per window.** A VS Code window's helper can outlive the app. It holds a file
//!   lock of its window while it runs ([`hold_window`]), so a later start opens no second one and
//!   asks it to bring its window to the front ([`request_show`]). The lock file keeps the window's
//!   port (`crate::app::window_port`).
//! - **One process.** `<data folder>/instance.lock` holds the pid of the running app and is
//!   touched while it runs, like the editor's live markers (`editor_backup::marker_is_live`); a
//!   second app finds it fresh and reopens nothing, and a lock left by a killed app goes stale.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::app::ui::editor::EditorTarget;
use crate::core::state::{Computer, ConnectionState, Reachability};

/// The format this build writes and reads. A file of another version reads as empty.
pub const OPEN_WINDOWS_VERSION: u32 = 1;
/// The record's file name in the data folder.
pub const OPEN_WINDOWS_FILE: &str = "open-windows.json";
/// The folder beside the record with one lock file per window that has a helper process.
pub const WINDOW_LOCKS_DIR: &str = "open-windows.d";
/// The single-instance lock's file name in the data folder.
pub const INSTANCE_LOCK_FILE: &str = "instance.lock";
/// How long the reopen waits for the server connection before it gives up for this run (the
/// record is kept for the next start).
pub const CONNECT_WAIT: Duration = Duration::from_secs(120);
/// How often the reopen looks at the client again when nothing changed.
const RECHECK: Duration = Duration::from_secs(5);

/// What kind of window an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    /// An Ember 에디터 window of this process (FR-L31).
    Ember,
    /// A VS Code window (`ember-app --vscode-window`, FR-W5b).
    Vscode,
    /// A JetBrains Gateway hand-off (`jetbrains-gateway://`).
    Gateway,
    /// A web screen's window (`ember-web-window`, FR-L41.4). `folder` is the screen's id and
    /// `project` its title; it has no computer, because the main server serves it.
    Web,
}

impl WindowKind {
    /// The name a notice gives the window.
    pub fn label(self) -> &'static str {
        match self {
            WindowKind::Ember => "Ember 에디터",
            WindowKind::Vscode => "VS Code",
            WindowKind::Gateway => "JetBrains Gateway",
            WindowKind::Web => "웹 화면",
        }
    }
}

/// One recorded window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowEntry {
    pub kind: WindowKind,
    /// The computer's registry id; empty when the launch named none (the session's computer).
    pub computer: String,
    pub project: String,
    pub folder: String,
    /// The session the window was opened from: the IDE listing and the VS Code launch are asked
    /// for it again.
    pub session: String,
    /// When it was opened, in milliseconds since the Unix epoch.
    pub opened_at_ms: u64,
}

/// What makes two entries the same window: kind, computer, project and folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowKey {
    pub kind: WindowKind,
    pub computer: String,
    pub project: String,
    pub folder: String,
}

impl WindowEntry {
    pub fn key(&self) -> WindowKey {
        WindowKey { kind: self.kind, computer: self.computer.clone(), project: self.project.clone(), folder: self.folder.clone() }
    }

    /// The entry of an Ember 에디터 window: what it shows and its session, nothing of how it
    /// connects (no ticket, relay, server URL or editor server path).
    pub fn of_editor(target: &EditorTarget, now_ms: u64) -> Self {
        Self {
            kind: WindowKind::Ember,
            computer: target.computer.clone(),
            project: target.project.clone(),
            folder: target.folder.clone(),
            session: target.session.clone(),
            opened_at_ms: now_ms,
        }
    }

    /// The entry of a VS Code window opened from `launch`; its relay and ticket are not kept.
    pub fn of_vscode(launch: &crate::core::api::VsCodeLaunch, now_ms: u64) -> Self {
        Self {
            kind: WindowKind::Vscode,
            computer: launch.computer.clone(),
            project: launch.project.clone(),
            folder: launch.folder.clone(),
            session: launch.session.clone(),
            opened_at_ms: now_ms,
        }
    }

    /// The entry of a web screen's window.
    pub fn of_web(target: &crate::app::web_window::Target, now_ms: u64) -> Self {
        Self {
            kind: WindowKind::Web,
            computer: String::new(),
            project: target.title.clone(),
            folder: target.screen.clone(),
            session: target.session.clone().unwrap_or_default(),
            opened_at_ms: now_ms,
        }
    }

    /// The entry of a JetBrains Gateway hand-off from the IDE listing `listing`.
    pub fn of_gateway(listing: &crate::core::api::IdeLaunch, computer: &str, now_ms: u64) -> Self {
        Self {
            kind: WindowKind::Gateway,
            computer: computer.to_owned(),
            project: listing.project.clone(),
            folder: listing.folder.clone(),
            session: listing.session.clone(),
            opened_at_ms: now_ms,
        }
    }
}

/// The record file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWindows {
    pub version: u32,
    pub windows: Vec<WindowEntry>,
}

impl Default for OpenWindows {
    fn default() -> Self {
        Self { version: OPEN_WINDOWS_VERSION, windows: Vec::new() }
    }
}

impl OpenWindows {
    /// Adds `entry`, replacing the entry of the same window (kind, computer, project, folder).
    pub fn upsert(&mut self, entry: WindowEntry) {
        let key = entry.key();
        self.windows.retain(|e| e.key() != key);
        self.windows.push(entry);
    }

    /// Removes the entry of `key`. True when there was one.
    pub fn remove(&mut self, key: &WindowKey) -> bool {
        let before = self.windows.len();
        self.windows.retain(|e| e.key() != *key);
        self.windows.len() != before
    }
}

/// Why a record file was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// Not JSON, or not the fields of this format.
    Corrupt(String),
    /// Written by another format version.
    Version(u64),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Corrupt(reason) => write!(f, "not a window record: {reason}"),
            ReadError::Version(version) => write!(f, "window record format {version}, this build reads {OPEN_WINDOWS_VERSION}"),
        }
    }
}

pub fn encode(windows: &OpenWindows) -> Vec<u8> {
    // A struct of strings and numbers always serializes.
    serde_json::to_vec_pretty(windows).unwrap_or_default()
}

/// Reads a record. The version is checked before the fields, so a newer format reads as
/// [`ReadError::Version`]. Fields this format does not have are not read.
pub fn decode(bytes: &[u8]) -> Result<OpenWindows, ReadError> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| ReadError::Corrupt(e.to_string()))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| ReadError::Corrupt("no version".to_owned()))?;
    if version != u64::from(OPEN_WINDOWS_VERSION) {
        return Err(ReadError::Version(version));
    }
    serde_json::from_value(value).map_err(|e| ReadError::Corrupt(e.to_string()))
}

/// The record at `path`: empty when there is none, or when it does not read (logged).
pub fn load(path: &Path) -> OpenWindows {
    match std::fs::read(path) {
        Ok(bytes) => decode(&bytes).unwrap_or_else(|e| {
            tracing::warn!("ignoring the window record {}: {e}", path.display());
            OpenWindows::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => OpenWindows::default(),
        Err(e) => {
            tracing::warn!("could not read the window record {}: {e}", path.display());
            OpenWindows::default()
        }
    }
}

/// Writes the record at `path` atomically, readable by its owner only.
pub fn save(path: &Path, windows: &OpenWindows) -> std::io::Result<()> {
    crate::app::atomic_file::write_atomic(path, &encode(windows))
}

/// The advisory lock file beside the record at `path`: `open-windows.json.lock`. The record
/// itself is replaced by a rename on every write, so the lock lives in a file that stays.
fn lock_file_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// One read-change-write of the record at a time, across processes: the app and its VS Code
/// helpers both change it (FR-P8 (3)). An exclusive `File::lock` (flock on Unix, LockFileEx on
/// Windows) on a fresh handle of [`lock_file_path`], held until the returned file is dropped. A
/// fresh handle per call also keeps two threads of one process apart, as the lock is per handle.
/// `None` when `create` is off and the record's folder does not exist (nothing to change).
fn lock_record(path: &Path, create: bool) -> std::io::Result<Option<std::fs::File>> {
    let lock_path = lock_file_path(path);
    if create && let Some(dir) = lock_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = match options.open(&lock_path) {
        Ok(file) => file,
        Err(e) if !create && e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    file.lock()?;
    Ok(Some(file))
}

/// Records `entry` in the file at `path` (an open).
pub fn record_in(path: &Path, entry: WindowEntry) -> std::io::Result<()> {
    let _lock = lock_record(path, true)?;
    let mut windows = load(path);
    windows.upsert(entry);
    save(path, &windows)
}

/// Removes the window `key` from the file at `path` (a close by the user). Nothing is written
/// when it was not recorded.
pub fn forget_in(path: &Path, key: &WindowKey) -> std::io::Result<()> {
    let Some(_lock) = lock_record(path, false)? else {
        return Ok(());
    };
    let mut windows = load(path);
    if windows.remove(key) {
        save(path, &windows)?;
    }
    Ok(())
}

/// The lock file of the window `key` beside the record at `path`. The name is a digest, because a
/// folder is not a file name.
fn window_lock_path(path: &Path, key: &WindowKey) -> PathBuf {
    use sha2::{Digest, Sha256};
    let text = format!("{:?}\0{}\0{}\0{}", key.kind, key.computer, key.project, key.folder);
    let name: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    path.with_file_name(WINDOW_LOCKS_DIR).join(format!("{name}.lock"))
}

/// Takes the window `key` for the process that shows it, until the returned file is dropped or
/// the process ends for any reason. `None` when another process shows it (FR-P8 (3)).
pub fn hold_window_in(path: &Path, key: &WindowKey) -> std::io::Result<Option<std::fs::File>> {
    let lock_path = window_lock_path(path, key);
    if let Some(dir) = lock_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// The file that asks the process showing the window `key` to bring it to the front.
fn show_request_path(path: &Path, key: &WindowKey) -> PathBuf {
    window_lock_path(path, key).with_extension("show")
}

/// Asks the process that shows the window `key` to bring it to the front (FR-P8 (3), #1579).
pub fn request_show_in(path: &Path, key: &WindowKey) -> std::io::Result<()> {
    std::fs::write(show_request_path(path, key), b"")
}

/// Takes a request of [`request_show_in`]: true when there was one.
pub fn take_show_request_in(path: &Path, key: &WindowKey) -> bool {
    std::fs::remove_file(show_request_path(path, key)).is_ok()
}

/// [`request_show_in`] beside this app's record.
pub fn request_show(key: &WindowKey) {
    if let Some(path) = record_path()
        && let Err(e) = request_show_in(&path, key)
    {
        tracing::warn!("could not ask for the open window beside {}: {e}", path.display());
    }
}

/// [`take_show_request_in`] beside this app's record.
pub fn take_show_request(key: &WindowKey) -> bool {
    record_path().is_some_and(|path| take_show_request_in(&path, key))
}

/// The folder of the window locks beside this app's record.
pub fn window_locks_dir() -> Option<PathBuf> {
    record_path().map(|path| path.with_file_name(WINDOW_LOCKS_DIR))
}

/// What [`hold_window`] found.
pub enum WindowHold {
    /// This process shows the window. The file is the lock; there is none when this process keeps
    /// no record or the lock could not be taken.
    Mine(Option<std::fs::File>),
    /// Another process shows it.
    Elsewhere,
}

/// [`hold_window_in`] beside this app's record.
pub fn hold_window(key: &WindowKey) -> WindowHold {
    let Some(path) = record_path() else { return WindowHold::Mine(None) };
    match hold_window_in(&path, key) {
        Ok(Some(file)) => WindowHold::Mine(Some(file)),
        Ok(None) => WindowHold::Elsewhere,
        Err(e) => {
            tracing::warn!("could not lock the window beside {}: {e}", path.display());
            WindowHold::Mine(None)
        }
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    crate::app::clock::now_ms().max(0) as u64
}

/// Whether this process keeps the record: the desktop app with a server (not the demo, not
/// Android or iOS, whose one window is the screen).
pub fn records(platform: crate::app::config::AppPlatform, demo: bool) -> bool {
    platform == crate::app::config::AppPlatform::Desktop && !demo
}

/// The record's path when this process keeps it.
fn record_path() -> Option<PathBuf> {
    let s = crate::app::services::try_services()?;
    if !records(s.config.platform, s.demo.is_some()) {
        return None;
    }
    s.config.open_windows_path()
}

/// Records a window that opened. Nothing in the demo, on a phone, or without a data folder.
pub fn record(entry: WindowEntry) {
    if let Some(path) = record_path()
        && let Err(e) = record_in(&path, entry)
    {
        tracing::warn!("could not record the open window in {}: {e}", path.display());
    }
}

/// Forgets a window the user closed.
pub fn forget(key: &WindowKey) {
    if let Some(path) = record_path()
        && let Err(e) = forget_in(&path, key)
    {
        tracing::warn!("could not update the window record {}: {e}", path.display());
    }
}

// --- The reopen at start ----------------------------------------------------------------------

/// Where the reopen runs: the desktop shell with more than one window, with a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReopenContext {
    /// The desktop shell (not the `--vscode-window` helper or the gallery), on an OS with more
    /// than one window (not Android).
    pub desktop_shell: bool,
    pub demo: bool,
}

impl ReopenContext {
    pub fn applies(self) -> bool {
        self.desktop_shell && !self.demo
    }
}

/// What the reopen does with one entry now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Its computer is online (or the entry names none): open it.
    Launch(WindowEntry),
    /// Its computer is offline or not probed yet: wait for it during this run.
    Wait(WindowEntry),
    /// Its computer is no longer listed: forget it, with the reason for the notice.
    Drop { entry: WindowEntry, reason: String },
}

/// What the reopen does now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing to open, or not here (the demo, a phone, the helper).
    Nothing,
    /// Not connected yet: wait (bounded by [`CONNECT_WAIT`]).
    WaitForConnection,
    /// The server refused the token: open nothing, keep the record, say so once.
    Unauthorized,
    Steps(Vec<Step>),
}

/// The notice when the server refused the token at start.
pub const UNAUTHORIZED_NOTICE: &str = "서버가 이 기기의 토큰을 거절해 지난번에 열려 있던 창을 다시 열지 않았습니다";

/// The reason a computer that is no longer listed gives.
pub const COMPUTER_GONE: &str = "컴퓨터가 더 이상 목록에 없습니다";

/// What to do with `entries` now, given the connection and the computers the client knows.
/// An entry whose computer is missing from a list that has computers is dropped; with no list
/// yet it waits, as an unprobed computer does.
pub fn reopen_plan(entries: &[WindowEntry], context: ReopenContext, connection: &ConnectionState, computers: &[Computer]) -> Plan {
    if !context.applies() || entries.is_empty() {
        return Plan::Nothing;
    }
    match connection {
        ConnectionState::Connected => {}
        ConnectionState::Unauthorized { .. } => return Plan::Unauthorized,
        _ => return Plan::WaitForConnection,
    }
    let steps = entries
        .iter()
        .cloned()
        .map(|entry| {
            if entry.computer.is_empty() {
                return Step::Launch(entry);
            }
            match computers.iter().find(|c| c.id == entry.computer) {
                Some(c) if c.reachability == Reachability::Online => Step::Launch(entry),
                Some(_) => Step::Wait(entry),
                None if computers.is_empty() => Step::Wait(entry),
                None => Step::Drop { entry, reason: COMPUTER_GONE.to_owned() },
            }
        })
        .collect();
    Plan::Steps(steps)
}

/// Why opening a recorded window failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    /// The server no longer knows the session or the computer (404).
    Gone(String),
    /// The server refused it (another 4xx), or the listing offers no way to open it.
    Refused(String),
    /// The server refused the token.
    Unauthorized,
    /// The server or the network failed for now (5xx, transport): kept for the next start.
    Transient(String),
    /// This device could not open it (no `ember-ide-webview`, the OS handler): kept, and said.
    Local(String),
}

impl LaunchError {
    /// The error of a server call.
    pub fn of_api(e: &crate::core::api::ApiError) -> Self {
        use crate::core::api::ApiError;
        match e {
            ApiError::Status { status: 404, message, .. } => LaunchError::Gone(message.clone()),
            ApiError::Status { status, message, .. } if (400..500).contains(status) => LaunchError::Refused(message.clone()),
            ApiError::NotAMember { message, .. } => LaunchError::Refused(message.clone()),
            ApiError::Unauthorized(_) => LaunchError::Unauthorized,
            other => LaunchError::Transient(other.to_string()),
        }
    }
}

/// Whether the entry stays recorded after a reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterLaunch {
    Keep,
    Forget,
}

/// After a reopen of a `kind` window ended with `result`: an opened Gateway hand-off is
/// forgotten (it is opened once), a window the server no longer knows or refuses is forgotten,
/// and the rest stay (an opened window was recorded again by its open).
pub fn after_launch(kind: WindowKind, result: &Result<(), LaunchError>) -> AfterLaunch {
    match result {
        Ok(()) if kind == WindowKind::Gateway => AfterLaunch::Forget,
        Ok(()) => AfterLaunch::Keep,
        Err(LaunchError::Gone(_) | LaunchError::Refused(_)) => AfterLaunch::Forget,
        Err(LaunchError::Unauthorized | LaunchError::Transient(_) | LaunchError::Local(_)) => AfterLaunch::Keep,
    }
}

/// The one notice for the windows a round of the reopen could not open: `(entry, reason)`.
pub fn failed_notice(failed: &[(WindowEntry, String)]) -> Option<String> {
    match failed {
        [] => None,
        [(entry, reason)] => Some(format!(
            "지난번에 열려 있던 {} 창({})을 다시 열지 못했습니다: {reason}",
            entry.kind.label(),
            entry.project
        )),
        many => Some(format!(
            "지난번에 열려 있던 창 {}개를 다시 열지 못했습니다: {}",
            many.len(),
            many.iter().map(|(e, _)| format!("{} ({})", e.kind.label(), e.project)).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The computer id of an IDE listing: its Ember target's computer, else the session's computer
/// as the client knows it.
pub fn listing_computer(listing: &crate::core::api::IdeLaunch) -> String {
    let ember = listing.target("ember").and_then(|t| t.launch.as_ref()).map(|l| l.computer.clone()).filter(|c| !c.is_empty());
    ember.unwrap_or_else(|| {
        crate::app::services::try_services()
            .map(|s| s.client.read(|st| st.session_computer(&listing.session).to_owned()))
            .unwrap_or_default()
    })
}

/// Opens one recorded window: asks the server again for the session's listing or VS Code launch
/// on the recorded computer, and opens it as a pick would.
async fn launch(s: &'static crate::app::services::Services, entry: &WindowEntry) -> Result<(), LaunchError> {
    use crate::app::ide::{plan, IdeAction, IdeKind};
    let computer = (!entry.computer.is_empty()).then_some(entry.computer.as_str());
    let api = s.client.api();
    match entry.kind {
        WindowKind::Ember => {
            let listing = api.ide_targets(&entry.session, computer).await.map_err(|e| LaunchError::of_api(&e))?;
            let c = crate::app::ide::editor_connection(Some(&Ok(listing)));
            if c.endpoint.as_deref().is_none_or(str::is_empty) && c.relay.as_deref().is_none_or(str::is_empty) {
                return Err(LaunchError::Refused("서버가 OSE 런타임을 시작하지 못했습니다".to_owned()));
            }
            // An editor already open on it is brought forward (`OpenEditor::shows`).
            s.ui.open_editor_connection(c);
            Ok(())
        }
        WindowKind::Vscode => {
            let launch = api.ide_vscode(&entry.session, computer).await.map_err(|e| LaunchError::of_api(&e))?;
            let relay = crate::app::ide::relay_of_launch(&launch).map_err(LaunchError::Refused)?;
            crate::app::ide::open_vscode_launch(&launch, relay).map_err(LaunchError::Local)
        }
        WindowKind::Gateway => {
            let listing = api.ide_targets(&entry.session, computer).await.map_err(|e| LaunchError::of_api(&e))?;
            match plan(IdeKind::Gateway, listing.target(IdeKind::Gateway.key())) {
                IdeAction::OpenUrl(url) => tokio::task::spawn_blocking(move || ember_platform::open::url(&url))
                    .await
                    .map_err(|e| LaunchError::Local(e.to_string()))?
                    .map_err(|e| LaunchError::Local(e.to_string())),
                IdeAction::Unavailable(why) => Err(LaunchError::Refused(why)),
                other => Err(LaunchError::Refused(format!("unexpected Gateway action {other:?}"))),
            }
        }
        WindowKind::Web => {
            let screen = api.web_screen(&entry.folder).await.map_err(|e| LaunchError::of_api(&e))?;
            crate::app::web_window::open(crate::app::web_window::Target::of(&screen)).map_err(LaunchError::Local)
        }
    }
}

/// The reopen of this run: opens what it can, waits for offline computers, and stops when every
/// entry is opened or dropped (or the connection never came).
async fn reopen(s: &'static crate::app::services::Services, path: PathBuf, context: ReopenContext) {
    let mut pending = load(&path).windows;
    if pending.is_empty() {
        return;
    }
    tracing::info!(windows = pending.len(), "opening the windows of the last run again");
    let mut revision = s.client.watch_revision();
    let started = std::time::Instant::now();
    let mut told_unauthorized = false;
    let shell = crate::app::ui::cr::notice::SHELL_WINDOW;
    loop {
        let (connection, computers) = s.client.read(|st| (st.connection().clone(), st.computers().to_vec()));
        match reopen_plan(&pending, context, &connection, &computers) {
            Plan::Nothing => return,
            Plan::Unauthorized => {
                crate::app::ui::cr::notice::post_to(shell, UNAUTHORIZED_NOTICE);
                return;
            }
            Plan::WaitForConnection => {
                if started.elapsed() > CONNECT_WAIT {
                    tracing::info!("no server connection for the reopen; the windows stay recorded for the next start");
                    return;
                }
            }
            Plan::Steps(steps) => {
                pending.clear();
                let mut failed = Vec::new();
                for step in steps {
                    match step {
                        Step::Wait(entry) => pending.push(entry),
                        Step::Drop { entry, reason } => {
                            forget(&entry.key());
                            failed.push((entry, reason));
                        }
                        Step::Launch(entry) => {
                            let result = launch(s, &entry).await;
                            if after_launch(entry.kind, &result) == AfterLaunch::Forget {
                                forget(&entry.key());
                            }
                            match result {
                                Ok(()) => {}
                                Err(LaunchError::Gone(reason) | LaunchError::Refused(reason) | LaunchError::Local(reason)) => {
                                    tracing::warn!(kind = ?entry.kind, project = %entry.project, "could not open the window again: {reason}");
                                    failed.push((entry, reason));
                                }
                                Err(LaunchError::Unauthorized) => {
                                    if !std::mem::replace(&mut told_unauthorized, true) {
                                        crate::app::ui::cr::notice::post_to(shell, UNAUTHORIZED_NOTICE);
                                    }
                                }
                                Err(LaunchError::Transient(reason)) => {
                                    tracing::info!(kind = ?entry.kind, project = %entry.project, "the window stays recorded: {reason}");
                                }
                            }
                        }
                    }
                }
                if let Some(text) = failed_notice(&failed) {
                    crate::app::ui::cr::notice::post_to(shell, text);
                }
                if pending.is_empty() {
                    return;
                }
            }
        }
        // A probe or a connection change moves the revision; look again at least every few seconds.
        if let Ok(Err(_)) = tokio::time::timeout(RECHECK, revision.changed()).await {
            return;
        }
    }
}

/// Opens the windows of the last run again (FR-P8 (3)), once per start of the desktop shell
/// that holds the single-instance lock. Called after the bridge started; returns at once.
pub fn start(desktop_shell: bool) {
    let Some(s) = crate::app::services::try_services() else { return };
    let context = ReopenContext { desktop_shell, demo: s.demo.is_some() };
    if !context.applies() {
        return;
    }
    let (Some(path), Some(dir)) = (s.config.open_windows_path(), s.config.data_dir.clone()) else { return };
    match try_lock(&dir, std::process::id(), SystemTime::now()) {
        Ok(LockOutcome::Acquired) => {}
        Ok(LockOutcome::HeldBy(pid)) => {
            tracing::info!(pid, "another Ember app runs on this data folder; it reopened the windows");
            return;
        }
        Err(e) => {
            tracing::warn!("could not take the instance lock in {}: {e}", dir.display());
            return;
        }
    }
    HELD.store(true, Ordering::SeqCst);
    let beat_dir = dir.clone();
    s.rt.spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(crate::app::editor_backup::HEARTBEAT_MS));
        loop {
            tick.tick().await;
            if !HELD.load(Ordering::SeqCst) {
                return;
            }
            if let Err(e) = touch_lock(&beat_dir, std::process::id()) {
                tracing::debug!("could not touch the instance lock: {e}");
            }
        }
    });
    s.rt.spawn(reopen(s, path, context));
}

/// Gives the single-instance lock back at exit (the record itself is not written at exit).
pub fn release() {
    if !HELD.swap(false, Ordering::SeqCst) {
        return;
    }
    if let Some(dir) = crate::app::services::try_services().and_then(|s| s.config.data_dir.clone()) {
        release_lock(&dir, std::process::id());
    }
}

// --- The single-instance lock -----------------------------------------------------------------

static HELD: AtomicBool = AtomicBool::new(false);

/// What [`try_lock`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockOutcome {
    Acquired,
    /// Another running app (this pid) holds it.
    HeldBy(u32),
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join(INSTANCE_LOCK_FILE)
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Takes the lock in `dir` for `pid`, unless another pid holds it and touched it within
/// `editor_backup::LIVE_WINDOW_MS` of `now`. A lock nobody touched (its app was killed) or one
/// that does not read is taken over.
pub fn try_lock(dir: &Path, pid: u32, now: SystemTime) -> std::io::Result<LockOutcome> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let path = lock_path(dir);
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(pid.to_string().as_bytes())?;
            return Ok(LockOutcome::Acquired);
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    if let Some(other) = read_pid(&path).filter(|p| *p != pid)
        && crate::app::editor_backup::marker_is_live(&path, now)
    {
        return Ok(LockOutcome::HeldBy(other));
    }
    crate::app::atomic_file::write_atomic(&path, pid.to_string().as_bytes())?;
    // Two apps that both found it stale: the last write wins, and the other sees its pid.
    match read_pid(&path) {
        Some(holder) if holder != pid => Ok(LockOutcome::HeldBy(holder)),
        _ => Ok(LockOutcome::Acquired),
    }
}

/// Marks the lock of `pid` as alive. Does nothing when another pid took it over.
pub fn touch_lock(dir: &Path, pid: u32) -> std::io::Result<()> {
    let path = lock_path(dir);
    if read_pid(&path) == Some(pid) {
        crate::app::atomic_file::write_atomic(&path, pid.to_string().as_bytes())?;
    }
    Ok(())
}

/// Removes the lock when `pid` holds it.
pub fn release_lock(dir: &Path, pid: u32) {
    let path = lock_path(dir);
    if read_pid(&path) == Some(pid) {
        let _ = std::fs::remove_file(&path);
    }
}
