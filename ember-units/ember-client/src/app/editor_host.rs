//! Runtime owner for a remote editor session.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use dioxus_compose::prelude::*;
use crate::editor::{ConnectOutcome, EditorSession, SessionConfig, SessionUpdate, StorageHub, WidgetEvent};
use crate::editor_conn::uri::UriComponents;
use tokio::sync::mpsc;
use crate::app::ui::editor::EditorTarget;

/// Canonical server key scoping one in-process [`StorageHub`], so two windows on the same server
/// share `globalState` updates while windows on different servers stay isolated.
pub(crate) fn canonical_server_key(target: &EditorTarget) -> String {
    if !target.relay.trim().is_empty() {
        let server = target.server_url.trim().trim_end_matches('/').to_ascii_lowercase();
        let computer = target.computer.trim().to_ascii_lowercase();
        if !computer.is_empty() {
            return format!("relay:{server}:{computer}");
        }
        return format!("relay:{server}:{}", target.relay.trim());
    }
    let host = if target.endpoint.trim().is_empty() { "localhost" } else { target.endpoint.trim() };
    format!("direct:{}", crate::editor::storage::canonicalize_authority(host))
}

/// Process-local pool owning one [`StorageHub`] per canonical server key.
#[derive(Default)]
pub(crate) struct StorageHubPool {
    hubs: Mutex<HashMap<String, StorageHub>>,
}

impl StorageHubPool {
    pub(crate) fn hub_for(&self, target: &EditorTarget) -> StorageHub {
        let key = canonical_server_key(target);
        self.hubs.lock().unwrap().entry(key).or_default().clone()
    }
}

fn storage_hubs() -> &'static StorageHubPool {
    static HUBS: OnceLock<StorageHubPool> = OnceLock::new();
    HUBS.get_or_init(StorageHubPool::default)
}

/// Build the base [`SessionConfig`] for `target`, wiring the per-server [`StorageHub`].
pub(crate) fn session_config_for(target: &EditorTarget, hubs: &StorageHubPool) -> SessionConfig {
    // The endpoint names the OSE's host in its requests; through the relay without one, `localhost`.
    let host = if target.endpoint.trim().is_empty() { "localhost".to_owned() } else { target.endpoint.clone() };
    let mut config = SessionConfig::new(host, target.folder.clone());
    // Behind the DarkPyonix manager every request goes below its path with its ticket as the
    // `dpx-editor` cookie; the editor server has no connection token (FR-W4c (1), INTENT D55).
    if !target.ose_path.trim().is_empty() {
        config.path = target.ose_path.trim().to_owned();
    }
    config.ticket = crate::editor_conn::handshake::Ticket::new(target.ticket.clone());
    config.storage_hub = Some(hubs.hub_for(target));
    config
}

/// Commands are serialized with session updates on the application runtime.
pub enum HostCommand {
    List(String),
    Open(String),
    Close(String),
    Focus(String),
    Widget(UriComponents, u64, WidgetEvent),
    Resync(UriComponents),
    /// Show `text` as the buffer of `path`, opening it if needed (FR-L31.6, after a reconnect).
    Restore { path: String, text: String },
    /// [`HostCommand::Restore`] with the file text the buffer was based on: a file that changed since raises the conflict.
    RestoreWithBase { path: String, text: String, base: Option<String> },
    /// Take the disk version of an open file even with unsaved edits (디스크 버전으로 되돌리기).
    Reload(String),
    /// Read the disk version of `path` for the compare view; the answer is [`HostState::compare`].
    CompareWithDisk(String),
    /// Connect again after the connection was lost; the window then puts its tabs back.
    Reconnect,
    /// Explorer edits through the OSE file channel; each lists the parent directory again after.
    CreateFile { parent: String, name: String },
    CreateDir { parent: String, name: String },
    Rename { path: String, new_name: String },
    /// List every file below the project folder for quick open.
    IndexFiles,
    /// Cancel a running index walk.
    CancelIndexFiles,
    Delete { path: String, is_dir: bool },
    DeleteMany { items: Vec<(String, bool)> },
    CopyPaths { sources: Vec<String>, dest_dir: String },
    MovePaths { sources: Vec<String>, dest_dir: String },
    ExecuteCommand(String),
    /// Search the project folder (FR-E7). `debounce` waits for a pause in typing first; a newer search
    /// replaces one still waiting.
    Search { id: u64, request: crate::editor::search::SearchRequest, debounce: bool },
    /// A debounced search whose pause is over (sent by the host to itself).
    SearchNow { id: u64, request: crate::editor::search::SearchRequest },
    CancelSearch(u64),
    /// A language feature at the caret: completion, definition, rename and the rest (FR-L31.13).
    Language(crate::editor::LanguageRequest),
    Debug(crate::editor::debugger::DebugRequest),
    /// Read the lines the breakpoint editor's list shows (FR-L31.42); the answers go to
    /// [`HostState::breakpoint_lines`].
    ReadBreakpointLines(Vec<BreakpointLine>),
    /// Open `.vscode/launch.json`, first writing `text` there when the file does not exist
    /// (FR-L31.42). An existing file is never overwritten.
    OpenLaunchJson { text: String },
    Replace { id: u64, request: crate::editor::search::ReplaceRequest },
    /// Discard working-tree changes for a file by reading it through the session, reconstructing
    /// the base text from `diff`, and writing it back only if reading succeeds.
    DiscardFile { path: String, diff: crate::app::ui::vcs::FileDiff },
    /// The status bar's pickers (FR-L31.7): line ending, encoding, language mode of an open file.
    SetEol { path: String, eol: crate::editor::Eol },
    SetEncoding { path: String, encoding: crate::editor::Encoding, mode: crate::editor::EncodingMode },
    SetLanguage { path: String, language_id: Option<String> },
    /// One choice of the indentation pick for an open file: its own options, or its leading whitespace.
    SetIndentation { path: String, action: crate::editor::IndentationAction },
    /// The answer to the workspace trust prompt (FR-L31.18); the window has saved it already.
    DecideTrust(bool),
    /// The window's resolved colour scheme changed: `true` is dark (FR-L31.43).
    ColorTheme(bool),
    /// Answer extension message `id` with the chosen button's handle, or `undefined` (FR-L31.16).
    AnswerMessage { id: u64, handle: Option<i64> },
    /// The output channel 출력 shows now, or none (FR-L31.35).
    ActiveOutputChannel(Option<String>),
    /// Read the project's `.vscode/tasks.json` for the 실행 window (FR-L31.16).
    LoadTasks,
    /// What a task's problem matchers found (FR-L31.42): the markers of `owner` per path, `None`
    /// removing them, for the problems and the squiggles.
    TaskMarkers { owner: String, entries: Vec<(String, Option<Vec<crate::editor_conn::exthost::MarkerData>>)> },
    /// The values of `${taskVar:<name>}` the window's tasks captured (FR-L31.42), for launch
    /// configurations.
    TaskVariables { variables: std::collections::BTreeMap<String, String> },
    /// Read the extension scan again on the management connection (FR-L31.14): after an install,
    /// an uninstall, or on the panel's refresh.
    RescanExtensions,
    /// Write one setting into the user's or the workspace's settings.json; `None` removes the key (FR-L31.17).
    WriteSetting { scope: crate::editor::SettingsScope, key: String, value: Option<serde_json::Value> },
    /// Open a settings file as a document, making it first when it is not there (FR-L31.17).
    OpenSettingsFile(crate::app::ui::editor_settings::SettingsFile),
    /// An event from an extension webview panel or view in the window (FR-E8).
    Webview(crate::editor::webview::WebviewEvent),
}

#[derive(Default)]
pub struct HostState {
    pub connected: bool,
    /// Why the window cannot work at all (no endpoint, the first connection failed).
    pub error: Option<String>,
    /// The connection was lost after it worked: why (the server's words, for the log and a tooltip).
    /// The window stays as it is, with a banner and 다시 연결 (FR-L31.6).
    pub lost: Option<String>,
    /// A reconnect is running.
    pub reconnecting: bool,
    /// The first connection failed and 다시 시도 can start another (FR-L31.6 (7)); false for an
    /// empty endpoint, which has nothing to retry.
    pub can_retry: bool,
    /// How many reconnects succeeded; the window puts its tabs back each time it grows.
    pub reconnects: u64,
    /// The disk version read for the compare view: (path, text or the error).
    pub compare: Option<(String, Result<String, String>)>,
    /// Auto-save waits that ran out: (path, wait number) (FR-L31.6).
    pub autosave_due: Vec<(String, u64)>,
    pub entries: Vec<(String, u32)>,
    /// Every directory listed so far, by path, for the explorer tree.
    pub listings: std::collections::HashMap<String, Vec<(String, u32)>>,
    /// The files below the project folder as palette items (sorted), as far as the index has got.
    pub file_items: Arc<Vec<crate::app::ui::palette::Item>>,
    /// Monotonically increasing generation number for index walks.
    pub index_generation: u64,
    /// The index is still being built.
    pub index_running: bool,
    /// The index stopped at its cap: the list is not complete.
    pub index_capped: bool,
    /// Failures of explorer edits, for the window to show once.
    pub edit_errors: Vec<String>,
    /// Paths an explorer edit deleted, for the window to close their tabs.
    pub gone: Vec<String>,
    /// (old, new) paths an explorer edit renamed, for the window to move their tabs.
    pub renamed: Vec<(String, String)>,
    /// Extension commands from contributes.commands.
    pub extension_commands: Vec<crate::editor::ContributedCommand>,
    /// The languages for the language mode picker (FR-L31.7).
    pub languages: Vec<crate::editor::LanguageInfo>,
    /// The search panel's matches and the last replace's report (FR-E7).
    pub search: crate::app::ui::editor_search::SearchResults,
    /// The tasks of `.vscode/tasks.json` (FR-L31.16); `None` until the 실행 window asks.
    pub tasks: Option<crate::app::ui::editor_tasks::TasksLoad>,
    /// The extensions the OSE has and the ones the extension host runs (FR-L31.14).
    pub extensions: crate::app::ui::editor_extensions::ExtensionScan,
    /// The debuggers the running extensions contribute, for creating `launch.json` (FR-L31.42).
    pub debuggers: Vec<crate::editor::debugger::launch::DebuggerContribution>,
    /// The text last read of the lines other breakpoints are on, by breakpoint id and line, for the
    /// ones whose file is not open (FR-L31.42): `None` when it could not be read.
    pub breakpoint_lines: std::collections::HashMap<(String, u32), Option<String>>,
    /// The problem matchers of tasks: Code-OSS's and the running extensions' (FR-L31.42); `None`
    /// before the first connection, when only the built-ins are known.
    pub problem_matchers: Option<std::sync::Arc<crate::editor::problem_matcher::Registry>>,
    /// The settings of every scope, the list the settings view shows and the user's key bindings (FR-L31.17).
    pub settings: crate::app::ui::editor_settings::SettingsState,
    /// The language features' sheet, messages and symbols (FR-L31.13).
    pub language: crate::app::ui::editor_language::LanguageState,
    pub updates: Vec<SessionUpdate>,
    /// Workspace trust of the folder: the prompt and the restricted-mode banner (FR-L31.18).
    pub trust: crate::app::ui::workspace_trust::TrustState,
    /// The window's resolved colour scheme, `true` dark, once the page has drawn (FR-L31.43); a
    /// connection starts the extension host with it.
    pub color_theme_dark: Option<bool>,
    /// The extension's channel 출력 shows (FR-L31.35); a connection starts with it.
    pub shown_output: Option<String>,
    /// The server is a Code-OSS commit this editor does not support (or one it cannot read), so the
    /// window does not connect and offers VS Code instead (SPEC FR-E10, #32). Never set for a
    /// network or auth error, which stay [`HostState::error`].
    pub fallback: Option<crate::editor::fallback::FallbackTarget>,
}

const CONNECT_ERROR: &str = "서버에 연결할 수 없습니다";

impl HostState {
    /// State for a target whose endpoint is empty: nothing to connect to.
    pub fn missing_endpoint() -> Self {
        Self { error: Some(CONNECT_ERROR.into()), ..Self::default() }
    }

    /// The no-connection block's two lines (FR-L31.6 (7)): the headline and the reason under
    /// it. An error that is not a connection failure is its own headline.
    pub fn error_lines(error: &str) -> (&str, Option<&str>) {
        match error.strip_prefix(CONNECT_ERROR) {
            Some("") => (CONNECT_ERROR, None),
            Some(rest) => match rest.strip_prefix(": ") {
                Some(reason) => (CONNECT_ERROR, Some(reason)),
                None => (error, None),
            },
            None => (error, None),
        }
    }

    /// The server is not a supported Code-OSS commit: the window shows the fallback instead of
    /// the editor (SPEC FR-E10). It does not retry: another attempt meets the same server.
    pub fn fall_back(&mut self, target: crate::editor::fallback::FallbackTarget) {
        self.connected = false;
        self.reconnecting = false;
        self.error = None;
        self.fallback = Some(target);
    }

    /// The initial connection failed.
    pub fn connect_failed(&mut self, error: impl std::fmt::Display) {
        self.error = Some(format!("{CONNECT_ERROR}: {error}"));
        self.can_retry = true;
        self.reconnecting = false;
    }

    /// The first connection succeeded, at once or after 다시 시도 (FR-L31.6 (7)).
    pub fn first_connected(&mut self) {
        self.connected = true;
        self.reconnecting = false;
        self.error = None;
        self.can_retry = false;
    }

    /// The connection is lost: the host is no longer connected, and the window shows the banner while
    /// it keeps its tabs and buffers.
    pub fn connection_lost(&mut self, reason: &str) {
        self.connected = false;
        self.reconnecting = false;
        self.lost = Some(reason.to_owned());
    }

    /// A reconnect failed: still lost, with the new reason.
    pub fn reconnect_failed(&mut self, error: impl std::fmt::Display) {
        self.connection_lost(&error.to_string());
    }

    /// Connected again: the banner goes and the window puts its tabs back.
    pub fn reconnected(&mut self) {
        self.connected = true;
        self.reconnecting = false;
        self.lost = None;
        self.reconnects += 1;
    }

    /// Store a directory listing, or surface its error.
    pub fn set_listing<E: std::fmt::Display>(&mut self, result: Result<Vec<(String, u32)>, E>) {
        match result {
            Ok(entries) => self.entries = entries,
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// Store the listing of one directory for the tree, and keep it as the current entries.
    pub fn set_dir_listing<E: std::fmt::Display>(&mut self, dir: &str, result: Result<Vec<(String, u32)>, E>) {
        if let Ok(entries) = &result {
            self.listings.insert(dir.to_string(), entries.clone());
        }
        self.set_listing(result);
    }

    /// Forget the listings of a path that was deleted or renamed and of everything below it.
    pub fn forget_below(&mut self, path: &str) {
        self.listings.retain(|dir, _| !crate::app::ui::editor::is_at_or_below(dir, path));
    }

    /// Handle one session update: search and replace results go to the search panel, connection loss is
    /// recorded, every other update is queued in order.
    pub fn apply_update(&mut self, update: SessionUpdate) {
        if self.search.apply(&update) || self.language.apply(&update) {
            return;
        }
        if let SessionUpdate::ConnectionLost { reason } = &update {
            self.connection_lost(reason);
        }
        if let SessionUpdate::WorkspaceTrustRequested = &update {
            self.trust.requested();
            return;
        }
        if let SessionUpdate::Commands { commands } = &update {
            self.extension_commands = commands.clone();
        }
        if let SessionUpdate::Languages { languages } = &update {
            self.languages = languages.clone();
        }
        self.updates.push(update);
    }

    /// Drain the queued updates in arrival order.
    pub fn take_updates(&mut self) -> Vec<SessionUpdate> {
        std::mem::take(&mut self.updates)
    }
}

/// The line a breakpoint is on, to be read from its file.
#[derive(Debug, Clone, PartialEq)]
pub struct BreakpointLine {
    /// The breakpoint.
    pub id: String,
    pub uri: UriComponents,
    /// Counted from 1.
    pub line: u32,
}

/// Line `line` of `text`, counted from 1, without the space around it; `None` past the end.
pub fn source_line(text: &str, line: u32) -> Option<String> {
    text.split('\n').nth(line.checked_sub(1)? as usize).map(|line| line.trim().to_owned())
}

/// Reads the file of every asked line once and gives each breakpoint its text.
async fn read_breakpoint_lines(reader: crate::editor::SourceReader, asked: Vec<BreakpointLine>, shared: Arc<Mutex<HostState>>, revision: SyncSignal<u64>) {
    let mut files: Vec<(UriComponents, Vec<(String, u32)>)> = Vec::new();
    for BreakpointLine { id, uri, line } in asked {
        match files.iter_mut().find(|(of, _)| *of == uri) {
            Some((_, lines)) => lines.push((id, line)),
            None => files.push((uri, vec![(id, line)])),
        }
    }
    for (uri, lines) in files {
        let text = reader.read(&uri).await.ok();
        let read = lines.into_iter().map(|(id, line)| {
            let source = text.as_deref().and_then(|text| source_line(text, line));
            ((id, line), source)
        });
        shared.lock().unwrap().breakpoint_lines.extend(read);
        redraw(revision);
    }
}

/// How many files and directories the quick open index takes before it stops.
pub const INDEX_MAX_FILES: usize = 20_000;
pub const INDEX_MAX_DIRS: usize = 5_000;
/// The list is published to the window every this many directories while the walk goes on.
pub const INDEX_PUBLISH_EVERY: usize = 200;

/// Walks the project below `root`, breadth first, through the OSE file channel and keeps `shared`
/// up to date: the files so far every few hundred directories and the finished list at the end.
/// Directories the index does not enter are named by [`crate::app::ui::palette::skipped_directory`]; a
/// symbolic link to a directory is not followed.
async fn index_files(lister: crate::editor::DirLister, root: String, shared: Arc<Mutex<HostState>>, revision: SyncSignal<u64>, generation: u64) {
    use crate::editor_conn::remote_fs::file_type::{DIRECTORY, SYMBOLIC_LINK};
    let mut files: Vec<String> = Vec::new();
    let mut queue = std::collections::VecDeque::from([root.clone()]);
    let mut visited = 0usize;
    let mut capped = false;
    while let Some(dir) = queue.pop_front() {
        {
            let state = shared.lock().unwrap();
            if state.index_generation != generation {
                return;
            }
        }
        if files.len() >= INDEX_MAX_FILES || visited >= INDEX_MAX_DIRS {
            capped = true;
            break;
        }
        visited += 1;
        let Ok(entries) = lister.read_dir(&dir).await else { continue };
        let siblings: Vec<(String, u32)> = entries.clone();
        for (name, kind) in entries {
            let path = crate::app::ui::editor_workbench::join_path(&dir, &name);
            if kind & DIRECTORY != 0 {
                if !crate::app::ui::palette::skipped_directory(&name, &siblings) && kind & SYMBOLIC_LINK == 0 {
                    queue.push_back(path);
                }
            } else if name != ".DS_Store" {
                files.push(path);
                if files.len() >= INDEX_MAX_FILES {
                    capped = true;
                    break;
                }
            }
        }
        if capped {
            break;
        }
        if visited.is_multiple_of(INDEX_PUBLISH_EVERY) {
            let mut state = shared.lock().unwrap();
            if state.index_generation != generation {
                return;
            }
            state.file_items = Arc::new(crate::app::ui::palette::file_items(&root, &files));
            drop(state);
            redraw(revision);
        }
    }
    {
        let mut state = shared.lock().unwrap();
        if state.index_generation != generation {
            return;
        }
        state.file_items = Arc::new(crate::app::ui::palette::file_items(&root, &files));
        state.index_running = false;
        state.index_capped = capped;
    }
    redraw(revision);
}

fn parent_of(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

/// After an explorer edit: record a failure for the window, then list the parent again so the tree
/// shows what is on disk.
async fn finish_edit(session: &crate::editor::EditorSession, shared: &Arc<Mutex<HostState>>, action: &str, parent: &str, result: Result<(), crate::editor::Error>) {
    if let Err(error) = result {
        // The window shows a Korean reason; the server's own text goes to the log.
        tracing::warn!("explorer edit failed ({action}): {error}");
        let text = match &error {
            crate::editor::Error::Path(path) => format!("{action} 실패: {path}"),
            other => crate::app::ui::editor::edit_failure_text(action, &other.to_string()),
        };
        shared.lock().unwrap().edit_errors.push(text);
    }
    let listed = session.read_dir(&session.uri(parent)).await;
    shared.lock().unwrap().set_dir_listing(parent, listed);
}

/// The path of `.vscode/launch.json` in `folder`.
pub fn launch_json_path(folder: &str) -> String {
    format!("{}/{}", folder.trim_end_matches('/'), crate::editor::debugger::launch::LAUNCH_JSON)
}

/// `.vscode/launch.json` of `folder`, written with `text` when it is not there (FR-L31.42). An
/// existing file is kept as it is, as Code-OSS opens it instead of writing it again.
async fn ensure_launch_json(session: &crate::editor::EditorSession, folder: &str, text: &str) -> Result<String, crate::editor::Error> {
    let path = launch_json_path(folder);
    if session.stat(&session.uri(&path)).await.is_ok() {
        return Ok(path);
    }
    let vscode = format!("{}/.vscode", folder.trim_end_matches('/'));
    if session.stat(&session.uri(&vscode)).await.is_err() {
        session.create_dir(folder, ".vscode").await?;
    }
    // `create_file` never overwrites, so a file made since the stat above is kept.
    session.create_file(&vscode, "launch.json").await?;
    session.write_file(&path, text.as_bytes()).await?;
    Ok(path)
}

/// `target` with a new launch of its folder, for another try after a lost or failed connection. The
/// node keeps a launch in memory, so the relay route of the one the window was opened with is
/// unknown (404) once the server was started again; the listing starts or reuses the folder's
/// OSE and names a new one. Without a relay route or a session (the demo), when the server does
/// not answer, or when the session's folder is another one now, the target stays as it is and the
/// connection itself says what is wrong.
async fn relaunched(api: &crate::core::api::Api, target: EditorTarget) -> EditorTarget {
    if target.relay.trim().is_empty() || target.session.trim().is_empty() {
        return target;
    }
    let computer = (!target.computer.is_empty()).then_some(target.computer.as_str());
    let listing = match api.ide_targets(&target.session, computer).await {
        Ok(listing) => listing,
        Err(error) => {
            tracing::warn!(%error, "no new editor launch for the reconnect");
            return target;
        }
    };
    let new = crate::app::ide::editor_connection(Some(&Ok(listing)));
    let Some(relay) = new.relay.filter(|_| new.folder == target.folder) else { return target };
    EditorTarget {
        relay,
        ose_path: new.ose_path.unwrap_or_default(),
        ticket: new.ticket.unwrap_or_default(),
        ..target
    }
}

/// While the connection is lost: wait for 다시 연결. Other commands have no session to go to and are
/// dropped. False when the window is gone.
async fn wait_for_reconnect(rx: &mut mpsc::UnboundedReceiver<HostCommand>, shared: &Arc<Mutex<HostState>>, revision: SyncSignal<u64>) -> bool {
    loop {
        match rx.recv().await {
            Some(HostCommand::Reconnect) => {
                shared.lock().unwrap().reconnecting = true;
                redraw(revision);
                return true;
            }
            Some(_) => {}
            None => return false,
        }
    }
}

#[derive(Clone)]
pub struct EditorHost {
    pub state: Arc<Mutex<HostState>>,
    tx: mpsc::UnboundedSender<HostCommand>,
}

/// Asks the editor window to draw again. A task that outlives its window (the window was closed
/// while the task waited or ran) finds the signal dropped with the window's tree and does
/// nothing.
pub fn redraw(mut revision: SyncSignal<u64>) {
    if let Ok(mut value) = revision.try_write() {
        *value += 1;
    }
}

impl EditorHost {
    pub fn start(target: EditorTarget, revision: SyncSignal<u64>) -> Self {
        let saved = crate::app::ui::workspace_trust::decision(
            &crate::app::services::services().ui.prefs.get_untracked().workspace_trust,
            &target.computer,
            &target.folder,
        );
        let trust = crate::app::ui::workspace_trust::TrustState::at_open(saved);
        let state = Arc::new(Mutex::new(HostState { trust, ..HostState::default() }));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let shared = state.clone();
        // Weak, so the loop holds no sender of its own: when the window's last handle goes (the
        // window was closed), the command channel closes and the session ends.
        let self_tx = tx.downgrade();
        // Extensions the user disabled on this computer are scanned but not run (FR-L31.14).
        let disabled_extensions = crate::app::services::services().ui.prefs.get_untracked().disabled_extensions_for(&target.computer);
        crate::app::services::services().rt.spawn(async move {
            // A relay route alone is enough: the OSE is reached through the server (FR-N9.1).
            if target.endpoint.trim().is_empty() && target.relay.trim().is_empty() {
                shared.lock().unwrap().error = HostState::missing_endpoint().error;
                redraw(revision);
                return;
            }
            let mut target = target;
            let root = target.folder.clone();
            // A lost connection ends the session (`EditorSession` does not resume its sockets); 다시 연결
            // starts a new one and the window puts its tabs and buffers back (FR-L31.6).
            // Until the first session connects, a failure is the window's no-connection state and
            // 다시 시도 tries again as a first connection (FR-L31.6 (7)); after it, a failure is a lost
            // connection (FR-L31.6 (4)).
            let mut ever_connected = false;
            let mut again = false;
            loop {
                if std::mem::replace(&mut again, true) {
                    target = relaunched(crate::app::services::services().client.api(), target).await;
                }
                let mut config = session_config_for(&target, storage_hubs());
                config.app_language = "ko".into();
                // The answer given since the window opened holds across a reconnect (FR-L31.18, FR-L31.6).
                config.workspace_trusted = shared.lock().unwrap().trust.trusted;
                // The scheme the page drew last holds across a reconnect (FR-L31.43).
                if let Some(dark) = shared.lock().unwrap().color_theme_dark {
                    config.color_theme_dark = dark;
                }
                config.disabled_extensions = disabled_extensions.clone();
                // Settings (FR-L31.17): the user's files are on this machine, the workspace's and the
                // server's own are read by the session while it connects.
                let user_files = crate::app::ui::editor_settings::UserFiles::in_dir(crate::app::services::services().config.editor_user_dir());
                let (user_layer, user_error) = crate::app::ui::editor_settings::read_user_layer(&user_files);
                config.user_settings = user_layer;
                config.user_files = user_files.paths();
                config.server_settings = true;
                // With a relay path every socket goes through the server's relay route, over the transport or
                // HTTP as the app reaches the server (FR-N9.1); direct TCP only without one (the demo endpoint).
                // The server's commit is checked at connect; an unsupported one is a fallback, not an
                // error (SPEC FR-E10, #32).
                let connected = if target.relay.trim().is_empty() {
                    EditorSession::connect_tcp_or_fallback(config).await
                } else {
                    let reach = crate::app::editor_reach::reach_for(&target.server_url);
                    let relay = target.relay.clone();
                    EditorSession::connect_or_fallback(config, move || {
                        let (reach, relay) = (reach.clone(), relay.clone());
                        async move { crate::app::editor_reach::dial(&reach, &relay).await }
                    })
                    .await
                };
                let (session, mut updates) = match connected {
                    Ok(ConnectOutcome::Connected { session, updates }) => (session, updates),
                    Ok(ConnectOutcome::Fallback(fallback)) => {
                        shared.lock().unwrap().fall_back(fallback);
                        redraw(revision);
                        return;
                    }
                    Err(error) => {
                        if ever_connected {
                            shared.lock().unwrap().reconnect_failed(error);
                        } else {
                            shared.lock().unwrap().connect_failed(error);
                        }
                        redraw(revision);
                        if wait_for_reconnect(&mut rx, &shared, revision).await { continue } else { return }
                    }
                };
                let session = Arc::new(session);
                let first = !ever_connected;
                ever_connected = true;
                {
                    let entries = session.read_dir(&session.workspace_uri()).await;
                    let mut state = shared.lock().unwrap();
                    if first {
                        state.first_connected();
                        state.set_dir_listing(&root, entries);
                    } else {
                        state.reconnected();
                        // A failed listing after a reconnect keeps the tree it had instead of replacing the window.
                        if let Ok(entries) = entries { state.set_dir_listing(&root, Ok::<_, String>(entries)); }
                    }
                    // The scopes this session read, on the first connection and after a reconnect (FR-L31.17).
                    state.settings = crate::app::ui::editor_settings::start_state(&session, &user_files, user_error);
                    // The scan of this connection, on the first one and after a reconnect (FR-L31.14).
                    state.extensions.connected(session.installed_extensions().to_vec(), session.running_extensions());
                    state.debuggers = session.debuggers().to_vec();
                    state.problem_matchers = Some(session.problem_matchers().clone());
                    if first && crate::app::ui::editor_extensions::capture_hook().is_some_and(|c| c.adds_samples()) {
                        state.extensions.add_capture_samples();
                    }
                }
                let _ = session.debug(crate::editor::debugger::DebugRequest::ListConfigurations);
                // The breakpoints the workspace kept (FR-L31.42, Code-OSS `DebugStorage`), on the first
                // connection and after a reconnect, whose session starts with an empty registry.
                let kept = crate::app::services::services().ui.prefs.get_untracked().debug_store(&target.computer, &target.folder).breakpoints;
                if !kept.is_empty() {
                    let _ = session.debug(crate::editor::debugger::DebugRequest::RestoreBreakpoints(kept));
                }
                // The channel 출력 shows holds across a reconnect (FR-L31.35).
                let shown_output = shared.lock().unwrap().shown_output.clone();
                if shown_output.is_some() {
                    let _ = session.set_active_output_channel(shown_output);
                }
                redraw(revision);
                let mut index_task: Option<tokio::task::JoinHandle<()>> = None;
                // The newest search the window asked for: a debounced one that is no longer it is dropped.
                let mut latest_search = 0u64;
                let mut lost = false;
                loop {
                    tokio::select! {
                        command = rx.recv() => match command {
                            Some(HostCommand::List(path)) => {
                                let result = session.read_dir(&session.uri(&path)).await;
                                shared.lock().unwrap().set_dir_listing(&path, result);
                            }
                            Some(HostCommand::CreateFile { parent, name }) => {
                                let result = session.create_file(&parent, &name).await;
                                finish_edit(&session, &shared, "새 파일", &parent, result.map(|_| ())).await;
                            }
                            Some(HostCommand::CreateDir { parent, name }) => {
                                let result = session.create_dir(&parent, &name).await;
                                finish_edit(&session, &shared, "새 폴더", &parent, result.map(|_| ())).await;
                            }
                            Some(HostCommand::Rename { path, new_name }) => {
                                let parent = parent_of(&path);
                                let result = session.rename_path(&path, &new_name).await;
                                if let Ok(new_path) = &result {
                                    let had_listing = {
                                        let mut state = shared.lock().unwrap();
                                        let had = state.listings.contains_key(&path);
                                        state.forget_below(&path);
                                        state.renamed.push((path.clone(), new_path.clone()));
                                        had
                                    };
                                    if had_listing {
                                        let listed = session.read_dir(&session.uri(new_path)).await;
                                        shared.lock().unwrap().set_dir_listing(new_path, listed);
                                    }
                                }
                                finish_edit(&session, &shared, "이름 변경", &parent, result.map(|_| ())).await;
                            }
                            Some(HostCommand::Delete { path, is_dir }) => {
                                let session_bg = Arc::clone(&session);
                                let shared_bg = Arc::clone(&shared);
                                let rev = revision;
                                tokio::spawn(async move {
                                    let name = crate::app::ui::editor::base_name(&path);
                                    if is_dir {
                                        shared_bg.lock().unwrap().edit_errors.push(format!("폴더를 삭제하는 중입니다: {name}"));
                                        redraw(rev);
                                    }
                                    let parent = parent_of(&path);
                                    let result = session_bg.delete_path(&path, is_dir).await;
                                    if result.is_ok() {
                                        let mut state = shared_bg.lock().unwrap();
                                        state.forget_below(&path);
                                        state.gone.push(path.clone());
                                        if is_dir {
                                            state.edit_errors.push(format!("삭제했습니다: {name}"));
                                        }
                                    }
                                    finish_edit(&session_bg, &shared_bg, "삭제", &parent, result).await;
                                    redraw(rev);
                                });
                            }
                            Some(HostCommand::DeleteMany { items }) => {
                                let session_bg = Arc::clone(&session);
                                let shared_bg = Arc::clone(&shared);
                                let rev = revision;
                                tokio::spawn(async move {
                                    let has_dir = items.iter().any(|(_, d)| *d);
                                    if has_dir || items.len() > 1 {
                                        shared_bg.lock().unwrap().edit_errors.push(format!("{}개 항목을 삭제하는 중입니다", items.len()));
                                        redraw(rev);
                                    }
                                    for (path, is_dir) in items {
                                        let parent = parent_of(&path);
                                        let result = session_bg.delete_path(&path, is_dir).await;
                                        if result.is_ok() {
                                            let mut state = shared_bg.lock().unwrap();
                                            state.forget_below(&path);
                                            state.gone.push(path.clone());
                                        }
                                        finish_edit(&session_bg, &shared_bg, "삭제", &parent, result).await;
                                    }
                                    redraw(rev);
                                });
                            }
                            Some(HostCommand::CopyPaths { sources, dest_dir }) => {
                                for src in sources {
                                    let result = session.copy_path(&src, &dest_dir).await;
                                    finish_edit(&session, &shared, "복사", &dest_dir, result.map(|_| ())).await;
                                }
                            }
                            Some(HostCommand::MovePaths { sources, dest_dir }) => {
                                for src in sources {
                                    let old_parent = parent_of(&src);
                                    let result = session.move_path(&src, &dest_dir).await;
                                    if let Ok(new_path) = &result {
                                        let mut state = shared.lock().unwrap();
                                        state.forget_below(&src);
                                        state.renamed.push((src.clone(), new_path.clone()));
                                    }
                                    let listed = session.read_dir(&session.uri(&old_parent)).await;
                                    shared.lock().unwrap().set_dir_listing(&old_parent, listed);
                                    finish_edit(&session, &shared, "이동", &dest_dir, result.map(|_| ())).await;
                                }
                            }
                            Some(HostCommand::DiscardFile { path, diff }) => {
                                let parent = parent_of(&path);
                                if !diff.hunks.is_empty() {
                                    let cur = session.read_file_text(&path).await;
                                    let result = match crate::app::ui::editor_scm::reconstruct_base_from_read(|| cur, &diff) {
                                        Ok(base) => {
                                            let write_res = session.write_file(&path, base.as_bytes()).await;
                                            if write_res.is_ok() {
                                                let _ = session.reload(session.uri(&path));
                                            }
                                            write_res
                                        }
                                        Err(err) => Err(err),
                                    };
                                    finish_edit(&session, &shared, "변경 사항 취소", &parent, result).await;
                                }
                            }
                            Some(HostCommand::RescanExtensions) => {
                                shared.lock().unwrap().extensions.begin_rescan();
                                redraw(revision);
                                let result = session.rescan_extensions().await;
                                shared.lock().unwrap().extensions.finish_rescan(result);
                            }
                            Some(HostCommand::IndexFiles) => {
                                // A fresh index replaces the last one and a running one is cancelled; the walk runs
                                // in a task of its own so the session keeps answering while it goes.
                                if let Some(task) = index_task.take() { task.abort(); }
                                let generation = {
                                    let mut state = shared.lock().unwrap();
                                    state.index_generation += 1;
                                    state.file_items = Arc::new(Vec::new());
                                    state.index_running = true;
                                    state.index_capped = false;
                                    state.index_generation
                                };
                                redraw(revision);
                                index_task = Some(tokio::spawn(index_files(session.lister(), root.clone(), shared.clone(), revision, generation)));
                            }
                            Some(HostCommand::CancelIndexFiles) => {
                                if let Some(task) = index_task.take() { task.abort(); }
                                {
                                    let mut state = shared.lock().unwrap();
                                    state.index_generation += 1;
                                    state.index_running = false;
                                }
                                redraw(revision);
                            }
                            Some(HostCommand::Search { id, request, debounce }) => {
                                latest_search = id;
                                if debounce {
                                    let tx = self_tx.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep(std::time::Duration::from_millis(crate::app::ui::editor_search::SEARCH_DEBOUNCE_MS)).await;
                                        if let Some(tx) = tx.upgrade() {
                                            let _ = tx.send(HostCommand::SearchNow { id, request });
                                        }
                                    });
                                } else {
                                    let _ = session.search(id, request);
                                }
                            }
                            Some(HostCommand::SearchNow { id, request }) => {
                                if id == latest_search { let _ = session.search(id, request); }
                            }
                            Some(HostCommand::CancelSearch(id)) => {
                                if id == latest_search { latest_search = 0; }
                                let _ = session.cancel_search(id);
                            }
                            Some(HostCommand::Replace { id, request }) => { let _ = session.replace(id, request); }
                            Some(HostCommand::Language(request)) => { let _ = session.language(request); }
                            Some(HostCommand::Debug(request)) => { let _ = session.debug(request); }
                            Some(HostCommand::TaskMarkers { owner, entries }) => { let _ = session.task_markers(owner, entries); }
                            Some(HostCommand::TaskVariables { variables }) => { let _ = session.task_variables(variables); }
                            Some(HostCommand::OpenLaunchJson { text }) => {
                                match ensure_launch_json(&session, &root, &text).await {
                                    Ok(path) => {
                                        let uri = session.document_uri(&path);
                                        let _ = session.open(uri.clone());
                                        let _ = session.focus(uri);
                                        let _ = session.debug(crate::editor::debugger::DebugRequest::ListConfigurations);
                                    }
                                    Err(error) => {
                                        tracing::warn!("launch.json: {error}");
                                        shared.lock().unwrap().edit_errors.push(format!("launch.json을 만들지 못했습니다: {error}"));
                                    }
                                }
                            }
                            // In a task of its own, so the session keeps answering while the files are read.
                            Some(HostCommand::ReadBreakpointLines(asked)) => {
                                tokio::spawn(read_breakpoint_lines(session.source_reader(), asked, shared.clone(), revision));
                            }
                            Some(HostCommand::AnswerMessage { id, handle }) => { let _ = session.answer_message(id, handle); }
                            Some(HostCommand::ActiveOutputChannel(id)) => { let _ = session.set_active_output_channel(id); }
                            Some(HostCommand::LoadTasks) => {
                                shared.lock().unwrap().tasks = Some(crate::app::ui::editor_tasks::TasksLoad::Loading);
                                redraw(revision);
                                let read = session.read_file_text(&crate::app::ui::editor_tasks::tasks_json_path(&root)).await;
                                shared.lock().unwrap().tasks = Some(crate::app::ui::editor_tasks::TasksLoad::from_read(read.map_err(|e| e.to_string())));
                                redraw(revision);
                            }
                            // The settings view and webview panels are tabs but not documents: the session never opens files for them.
                            Some(HostCommand::Open(path) | HostCommand::Close(path) | HostCommand::Focus(path))
                                if crate::app::ui::editor_settings::is_settings_tab(&path) || crate::app::ui::editor_workbench::is_webview_tab(&path) => {}
                            Some(HostCommand::Open(path)) => { let _ = session.open(session.document_uri(&path)); }
                            Some(HostCommand::Close(path)) => { let _ = session.close(session.document_uri(&path)); }
                            Some(HostCommand::Focus(path)) => { let _ = session.focus(session.document_uri(&path)); }
                            Some(HostCommand::WriteSetting { scope, key, value }) => {
                                crate::app::ui::editor_settings::write_setting(&session, &shared, &user_files, scope, &key, value).await;
                            }
                            Some(HostCommand::OpenSettingsFile(file)) => {
                                let path = crate::app::ui::editor_settings::file_tab_path(&shared.lock().unwrap().settings, file);
                                match crate::app::ui::editor_settings::ensure_file(&session, &user_files, file).await {
                                    Ok(()) => {
                                        if let Some(path) = path {
                                            let uri = session.document_uri(&path);
                                            let _ = session.open(uri.clone());
                                            let _ = session.focus(uri);
                                        }
                                    }
                                    Err(error) => shared.lock().unwrap().edit_errors.push(format!("설정 파일을 열지 못했습니다: {error}")),
                                }
                            }
                            Some(HostCommand::Widget(uri, generation, event)) => { let _ = session.widget_event(uri, generation, event); }
                            Some(HostCommand::Resync(uri)) => { let _ = session.resync(uri); }
                            Some(HostCommand::DecideTrust(trusted)) => {
                                shared.lock().unwrap().trust.answer(trusted);
                                let _ = session.decide_workspace_trust(trusted);
                            }
                            Some(HostCommand::ColorTheme(dark)) => { let _ = session.set_color_theme(dark); }
                            Some(HostCommand::SetEol { path, eol }) => { let _ = session.set_eol(session.document_uri(&path), eol); }
                            Some(HostCommand::SetEncoding { path, encoding, mode }) => { let _ = session.set_encoding(session.document_uri(&path), encoding, mode); }
                            Some(HostCommand::SetLanguage { path, language_id }) => { let _ = session.set_language(session.document_uri(&path), language_id); }
                            Some(HostCommand::SetIndentation { path, action }) => { let _ = session.set_indentation(session.document_uri(&path), action); }
                            Some(HostCommand::Restore { path, text }) => { let _ = session.restore(session.document_uri(&path), text); }
                            Some(HostCommand::RestoreWithBase { path, text, base }) => { let _ = session.restore_with_base(session.document_uri(&path), text, base); }
                            Some(HostCommand::Reload(path)) => { let _ = session.reload(session.document_uri(&path)); }
                            Some(HostCommand::CompareWithDisk(path)) => {
                                let result = session.read_file_text(&path).await.map_err(|e| e.to_string());
                                shared.lock().unwrap().compare = Some((path, result));
                            }
                            // Connected: nothing to do.
                            Some(HostCommand::Reconnect) => {}
                            Some(HostCommand::ExecuteCommand(id)) => {
                                if let Err(error) = session.execute_command(id.clone(), Vec::new()) {
                                    shared.lock().unwrap().edit_errors.push(format!("명령 {id}을(를) 실행하지 못했습니다: {error}"));
                                }
                            }
                            Some(HostCommand::Webview(event)) => {
                                let _ = session.webview(event);
                            }
                            None => break,
                        },
                        update = updates.recv() => match update {
                            Some(update) => {
                                let is_lost = matches!(update, SessionUpdate::ConnectionLost { .. });
                                // After a replace the search runs again so the list shows what is left.
                                let (refresh, saved_settings) = {
                                    let mut state = shared.lock().unwrap();
                                    let saved_settings = crate::app::ui::editor_settings::saved_settings_file(&state.settings, &update);
                                    state.apply_update(update);
                                    (state.search.take_refresh(), saved_settings)
                                };
                                // A saved settings file, and one that something else changed, takes effect at once (FR-L31.17).
                                if let Some(file) = saved_settings {
                                    crate::app::ui::editor_settings::reload_after_save(&session, &shared, &user_files, file).await;
                                }
                                if let Some((id, request)) = refresh {
                                    latest_search = id;
                                    let _ = session.search(id, request);
                                }
                                if is_lost {
                                    lost = true;
                                    break;
                                }
                            }
                            None => {
                                // The session ended without saying why.
                                shared.lock().unwrap().apply_update(SessionUpdate::ConnectionLost { reason: "session ended".into() });
                                lost = true;
                                break;
                            }
                        }
                    }
                    redraw(revision);
                }
                if let Some(task) = index_task.take() { task.abort(); }
                drop(session);
                redraw(revision);
                if !lost || !wait_for_reconnect(&mut rx, &shared, revision).await {
                    return;
                }
            }
        });
        Self { state, tx }
    }

    pub fn send(&self, command: HostCommand) -> bool { self.tx.send(command).is_ok() }

    /// The page drew the window in `dark` or light (FR-L31.43). A change is remembered for the
    /// next connection and sent to the extension host; the same scheme again sends nothing.
    pub fn set_color_theme(&self, dark: bool) {
        let changed = crate::app::editor_host::note_color_theme(&mut self.state.lock().unwrap().color_theme_dark, dark);
        if changed {
            self.send(HostCommand::ColorTheme(dark));
        }
    }

    /// The page shows output channel `id`, or none (FR-L31.35). A change is remembered for the next
    /// connection and sent to the session; the same channel again sends nothing.
    pub fn set_shown_output(&self, id: Option<String>) {
        let changed = {
            let mut state = self.state.lock().unwrap();
            let changed = state.shown_output != id;
            state.shown_output.clone_from(&id);
            changed
        };
        if changed {
            self.send(HostCommand::ActiveOutputChannel(id));
        }
    }
}

/// Records the window's scheme; `true` when it differs from the one recorded (FR-L31.43). Pure.
pub fn note_color_theme(recorded: &mut Option<bool>, dark: bool) -> bool {
    let changed = *recorded != Some(dark);
    *recorded = Some(dark);
    changed
}

#[cfg(test)]
impl EditorHost {
    /// A host with no session behind it, for tests that drive the workbench page: the commands
    /// sent to it wait in the returned receiver instead of running, and the test writes `state`.
    pub(crate) fn fake() -> (Self, mpsc::UnboundedReceiver<HostCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { state: Arc::new(Mutex::new(HostState::default())), tx }, rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-L31.6 (4): the server was started again and no longer knows the launch the window was
    /// opened with, so 다시 연결 asks for the folder's launch again.
    #[tokio::test]
    async fn fr_l31_6_another_try_asks_for_a_new_launch() {
        let listing = |folder: &str| {
            serde_json::json!({
                "session": "s1", "project": "p", "folder": folder, "default_ide": "ember",
                "computer": { "name": "c", "local": true },
                "targets": [{ "kind": "ember", "available": true, "launch": {
                    "session": "s1", "project": "p", "computer": "local", "folder": folder,
                    "ose": { "relay": "/api/computers/local/ide/relay/new", "path": "/ide/ose/", "ticket": "t2" },
                }}],
            })
        };
        let (here, moved) = (listing("/w"), listing("/elsewhere"));
        let router = axum::Router::new()
            .route("/api/sessions/s1/ide", axum::routing::get(move || async move { axum::Json(here) }))
            .route("/api/sessions/s2/ide", axum::routing::get(move || async move { axum::Json(moved) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = crate::core::api::Api::with_token(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        let old = EditorTarget {
            project: "p".into(), folder: "/w".into(), computer: "local".into(), session: "s1".into(),
            relay: "/api/computers/local/ide/relay/old".into(), ose_path: "/ide/ose/".into(), ticket: "t1".into(),
            ..Default::default()
        };
        let new = relaunched(&api, old.clone()).await;
        assert_eq!((new.relay.as_str(), new.ticket.as_str()), ("/api/computers/local/ide/relay/new", "t2"));
        assert_eq!(EditorTarget { relay: old.relay.clone(), ticket: old.ticket.clone(), ..new }, old, "nothing else changes");
        for kept in [
            EditorTarget { session: "s2".into(), ..old.clone() },
            EditorTarget { session: "gone".into(), ..old.clone() },
            EditorTarget { session: String::new(), ..old.clone() },
            EditorTarget { relay: String::new(), ..old },
        ] {
            assert_eq!(relaunched(&api, kept.clone()).await, kept);
        }
    }

    fn lost(reason: &str) -> SessionUpdate {
        SessionUpdate::ConnectionLost { reason: reason.into() }
    }

    #[test]
    fn fr_l31_42_the_line_of_a_breakpoint_is_shown_without_the_space_around_it() {
        let text = "def add(a, b):\r\n    return a + b  \r\n";
        assert_eq!(source_line(text, 1).as_deref(), Some("def add(a, b):"));
        assert_eq!(source_line(text, 2).as_deref(), Some("return a + b"));
        assert_eq!(source_line(text, 3).as_deref(), Some(""));
        assert_eq!(source_line(text, 4), None, "the file became shorter");
        assert_eq!(source_line(text, 0), None);
    }

    #[test]
    fn fr_l31_save_states_connection_lost_keeps_the_window_and_records_why() {
        let mut state = HostState { connected: true, ..Default::default() };
        state.apply_update(lost("socket closed"));
        assert!(!state.connected);
        // The window is not replaced by an error page: it keeps its tabs and shows the banner.
        assert_eq!(state.error, None);
        assert_eq!(state.lost.as_deref(), Some("socket closed"));
        assert_eq!(state.updates.len(), 1);
    }

    #[test]
    fn fr_l31_save_states_reconnect_clears_the_banner_and_counts() {
        let mut state = HostState { connected: true, ..Default::default() };
        state.apply_update(lost("socket closed"));
        state.reconnecting = true;
        state.reconnect_failed("refused");
        assert_eq!(state.lost.as_deref(), Some("refused"));
        assert!(!state.reconnecting);
        state.reconnected();
        assert!(state.connected);
        assert_eq!(state.lost, None);
        assert_eq!(state.reconnects, 1);
    }

    /// SPEC FR-E10 (#32 phase A step 5): an unsupported server commit reaches the window state as a
    /// fallback (the window shows the sentence and the button), never as an error; a network error
    /// stays an error with no fallback.
    #[test]
    fn fr_e10_host_state_carries_fallback() {
        use crate::editor::{Fallback, FallbackTarget};
        let mut state = HostState { reconnecting: true, ..Default::default() };
        state.connect_failed("connection refused");
        assert!(state.fallback.is_none(), "a network error is not a fallback");
        let target = FallbackTarget { fallback: Fallback::OpenInVsCode { server_commit: Some("abc123".into()) } };
        state.fall_back(target.clone());
        assert_eq!(state.fallback, Some(target));
        assert!(state.error.is_none(), "the fallback replaces the connect error");
        assert!(!state.connected && !state.reconnecting);
    }

    #[test]
    fn fr_e1_updates_are_queued_in_order_and_drained() {
        let mut state = HostState::default();
        state.apply_update(lost("first"));
        state.apply_update(lost("second"));
        let drained = state.take_updates();
        let reasons: Vec<_> = drained
            .iter()
            .map(|u| match u {
                SessionUpdate::ConnectionLost { reason } => reason.clone(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(reasons, ["first", "second"]);
        assert!(state.updates.is_empty());
    }

    #[test]
    fn fr_e1_listing_error_surfaces_and_success_keeps_entries() {
        let mut state = HostState::default();
        state.set_listing(Ok::<_, String>(vec![("src".into(), 2)]));
        assert_eq!(state.entries, vec![("src".to_string(), 2)]);
        assert!(state.error.is_none());
        state.set_listing(Err::<Vec<(String, u32)>, _>("permission denied"));
        assert_eq!(state.error.as_deref(), Some("permission denied"));
        assert_eq!(state.entries.len(), 1);
    }

    #[test]
    fn fr_e7_search_updates_go_to_the_panel_not_the_queue() {
        use crate::editor::search::{SearchEnd, SearchRequest};
        let mut state = HostState::default();
        state.search.start(4, SearchRequest::default());
        state.apply_update(SessionUpdate::SearchDone { id: 4, end: SearchEnd::Complete { limit_hit: false } });
        assert!(state.updates.is_empty());
        assert!(!state.search.running);
        state.apply_update(lost("x"));
        assert_eq!(state.updates.len(), 1);
    }

    #[test]
    fn fr_l31_13_language_updates_go_to_the_language_state_not_the_queue() {
        use crate::editor::language::{Feature, LanguageUpdate};
        let mut state = HostState::default();
        let uri = UriComponents::remote("h", "/w/a.rs");
        state.apply_update(SessionUpdate::Language(LanguageUpdate::Unavailable { uri, feature: Feature::Format }));
        assert!(state.updates.is_empty());
        assert_eq!(state.language.notices.len(), 1);
    }

    #[test]
    fn fr_e1_empty_endpoint_error_text() {
        let state = HostState::missing_endpoint();
        assert_eq!(state.error.as_deref(), Some("서버에 연결할 수 없습니다"));
        assert!(!state.connected);
    }

    /// FR-L31.6 (7): a failed first connection offers 다시 시도; a retry shows as running and a
    /// success clears the state. An empty endpoint has nothing to retry.
    #[test]
    fn fr_l31_6_a_failed_first_connection_can_be_retried() {
        assert!(!HostState::missing_endpoint().can_retry);
        let mut state = HostState::default();
        state.connect_failed("refused");
        assert!(state.can_retry);
        assert!(!state.reconnecting);
        state.reconnecting = true;
        state.connect_failed("again");
        assert!(!state.reconnecting, "a failed retry stops running");
        assert_eq!(state.error.as_deref(), Some("서버에 연결할 수 없습니다: again"));
        state.first_connected();
        assert!(state.connected && state.error.is_none() && !state.can_retry && !state.reconnecting);
        assert!(state.lost.is_none(), "a retry that connects is not a reconnect");
    }

    #[test]
    fn fr_l31_6_the_no_connection_block_puts_the_reason_under_the_headline() {
        assert_eq!(HostState::error_lines("서버에 연결할 수 없습니다: refused"), ("서버에 연결할 수 없습니다", Some("refused")));
        assert_eq!(HostState::error_lines("서버에 연결할 수 없습니다"), ("서버에 연결할 수 없습니다", None));
        assert_eq!(HostState::error_lines("permission denied"), ("permission denied", None));
    }

    #[test]
    fn fr_e1_connect_failure_appends_the_cause() {
        let mut state = HostState::default();
        state.connect_failed("refused");
        assert_eq!(state.error.as_deref(), Some("서버에 연결할 수 없습니다: refused"));
    }

    /// SPEC FR-W4c (1), FR-N9.1, INTENT D55: the editor window's session goes below the
    /// manager's path with its ticket; the demo's direct OSE stays at the root with no cookie.
    #[test]
    fn fr_w4c_editor_session_takes_the_manager_path_and_ticket() {
        let pool = StorageHubPool::default();
        let relayed = EditorTarget {
            project: "p".into(),
            folder: "/work".into(),
            ose_path: "/ide/ose/".into(),
            ticket: "tk-ember".into(),
            relay: "/api/computers/local/ide/relay/e1".into(),
            ..Default::default()
        };
        let config = session_config_for(&relayed, &pool);
        let opts = crate::editor::session::connect_options(&config);
        assert_eq!(opts.path, "/ide/ose/");
        assert_eq!(opts.ticket.as_ref().map(|t| t.as_str()), Some("tk-ember"));
        assert_eq!(opts.host, "localhost");
        assert!(crate::editor_conn::handshake::upgrade_request(&opts, false).starts_with("GET /ide/ose/?reconnectionToken="));

        let demo = EditorTarget { project: "p".into(), folder: "/work".into(), endpoint: "127.0.0.1:18765".into(), ..Default::default() };
        let opts = crate::editor::session::connect_options(&session_config_for(&demo, &pool));
        assert_eq!((opts.path.as_str(), opts.ticket.is_none(), opts.host.as_str()), ("/", true, "127.0.0.1:18765"));
    }

    #[test]
    fn storage_hub_pool_shares_per_canonical_server_and_isolates_distinct_servers() {
        let pool = StorageHubPool::default();
        let make_direct = |endpoint: &str, folder: &str| EditorTarget {
            project: "p".into(),
            folder: folder.into(),
            endpoint: endpoint.into(),
            ose_path: String::new(),
            ticket: String::new(),
            server_url: String::new(),
            computer: String::new(),
            relay: String::new(),
            session: String::new(),
            vscode: false,
        };

        // Same server (localhost vs 127.0.0.1) in two different folders shares one StorageHub.
        let cfg_a = session_config_for(&make_direct("localhost:8000", "/work/a"), &pool);
        let cfg_b = session_config_for(&make_direct("127.0.0.1:8000", "/work/b"), &pool);
        let hub_a = cfg_a.storage_hub.expect("storage_hub must be wired");
        let hub_b = cfg_b.storage_hub.expect("storage_hub must be wired");
        let mut rx_b = hub_b.subscribe();
        hub_a.publish(1, "pub.ext".into(), Some(r#"{"v":1}"#.into()));
        let msg = rx_b.try_recv().expect("two sessions on the same server must share one StorageHub");
        assert_eq!(msg.extension_id, "pub.ext");

        // Different direct server gets a distinct StorageHub.
        let cfg_other = session_config_for(&make_direct("other-host:8000", "/work/a"), &pool);
        let hub_other = cfg_other.storage_hub.expect("storage_hub must be wired");
        let mut rx_other = hub_other.subscribe();
        hub_a.publish(1, "pub.ext".into(), Some(r#"{"v":2}"#.into()));
        assert!(rx_other.try_recv().is_err(), "different servers must not share a StorageHub");

        // Relay targets on the same server + computer share one hub; different computers stay isolated.
        let make_relay = |computer: &str, folder: &str| EditorTarget {
            project: "p".into(),
            folder: folder.into(),
            endpoint: String::new(),
            ose_path: "/ide/ose/".into(),
            ticket: "tk".into(),
            server_url: "https://Ember.Example.com/".into(),
            computer: computer.into(),
            relay: format!("/api/computers/{computer}/ide/relay/1"),
            session: String::new(),
            vscode: false,
        };
        let r1 = session_config_for(&make_relay("mac-mini", "/a"), &pool).storage_hub.unwrap();
        let r2 = session_config_for(&make_relay("MAC-MINI", "/b"), &pool).storage_hub.unwrap();
        let r3 = session_config_for(&make_relay("linux-box", "/a"), &pool).storage_hub.unwrap();
        let mut rx_r2 = r2.subscribe();
        let mut rx_r3 = r3.subscribe();
        r1.publish(1, "pub.relay".into(), Some(r#"{"ok":true}"#.into()));
        assert_eq!(rx_r2.try_recv().expect("same relay computer shares hub").extension_id, "pub.relay");
        assert!(rx_r3.try_recv().is_err(), "different relay computers must have distinct hubs");
    }
}
