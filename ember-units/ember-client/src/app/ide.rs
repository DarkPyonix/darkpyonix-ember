//! "Open IDE": what each target does once the server has said how to reach it
//! (`GET /api/sessions/{id}/ide`).
//!
//! - **VS Code**: always offered (`FR-W4c` (1b), INTENT D55). Picking it calls
//!   `POST /api/sessions/{id}/ide/vscode` ([`start_vscode`]), which starts the folder's OSE and
//!   answers its relay launch; a failure shows only as that call's error. The launch opens in an
//!   `ember-app --vscode-window` helper process ([`run_vscode_window`]): it runs the loopback
//!   gateway of `FR-W5b` with the app's own reach (HTTP with the server token, or the transport
//!   with the device key, so a `peer:` server works too) and spawns the standalone
//!   `ember-ide-webview` window (its first page in `EMBER_IDE_WEBVIEW_URL`, not argv),
//!   which holds no server credential. The
//!   relay reaches the DarkPyonix manager, which serves the editor server under the launch's
//!   `path` and authorises it by the launch's ticket: the window's first page is
//!   `<gateway>/ide/ose/?folder=<enc>&dpx-ticket=<ticket>&egw=<gateway token>`. The helper lives
//!   as long as that window. Neither this launcher process nor the helper creates a webview
//!   (NFR-L2); only `ember-ide-webview` does.
//! - **Gateway**: the `jetbrains-gateway://` link, handed to the OS URL handler, which starts
//!   JetBrains Gateway on this machine.
//! - **Ember**: the editor screen.
//!
//! Only `http`, `https` and the JetBrains schemes are ever passed out, so a server
//! answer cannot make this app open an arbitrary file or program.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::core::api::{EditorDefaultIde, IdeLaunch, IdeTarget};
use crate::app::ui::editor::EditorTarget;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdeKind {
    Ember,
    VsCode,
    Gateway,
}

impl IdeKind {
    pub const ALL: [IdeKind; 3] = [IdeKind::Ember, IdeKind::VsCode, IdeKind::Gateway];

    /// The server's `kind` string.
    pub fn key(self) -> &'static str {
        match self {
            IdeKind::Ember => "ember",
            IdeKind::VsCode => "vscode",
            IdeKind::Gateway => "gateway",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            IdeKind::Ember => "Ember IDE",
            IdeKind::VsCode => "VS Code",
            IdeKind::Gateway => "JetBrains Gateway",
        }
    }

    pub fn from_key(k: &str) -> Option<IdeKind> {
        IdeKind::ALL.into_iter().find(|i| i.key() == k)
    }
}

/// The same IDE as the chooser names it (`default_ide`, FR-W7b).
impl From<EditorDefaultIde> for IdeKind {
    fn from(d: EditorDefaultIde) -> IdeKind {
        match d {
            EditorDefaultIde::Ember => IdeKind::Ember,
            EditorDefaultIde::Vscode => IdeKind::VsCode,
            EditorDefaultIde::Gateway => IdeKind::Gateway,
        }
    }
}

/// The computer's effective `default_ide` (FR-W7, FR-W7b, INTENT D56): the server's editor
/// settings, unless the node of the listing's computer overrides it. The server works it out
/// and sends it with the IDE listing (`GET /api/sessions/{id}/ide`, `default_ide`) the header
/// already loads, so this reads that listing. A project with no pick of its own launches this
/// one; `None` (no listing yet, or a failed one) opens the chooser.
/// On a phone the Ember 에디터 is the default whatever the computer says (`mobile_ide::default_ide`).
pub fn effective_default_ide(listing: Option<&Result<IdeLaunch, String>>) -> Option<IdeKind> {
    let computer = listing.and_then(|l| l.as_ref().ok()).map(|l| IdeKind::from(l.default_ide));
    crate::app::mobile_ide::default_ide(crate::app::mobile_ide::IdePlatform::current(), computer)
}

/// The `(project, folder)` the Ember editor opens (FR-L31); empty until the launch data arrives.
pub fn editor_target(launch: Option<&Result<IdeLaunch, String>>) -> (String, String) {
    launch
        .and_then(|r| r.as_ref().ok())
        .map(|l| (l.project.clone(), l.folder.clone()))
        .unwrap_or_default()
}

/// What the Ember editor window needs to connect: project, folder, the relay route, the
/// manager's path and ticket (`FR-W4c` (1), INTENT D55), and the demo's direct `host:port`.
pub fn editor_connection(launch: Option<&Result<IdeLaunch, String>>) -> EditorConnection {
    let Some(Ok(l)) = launch else {
        return EditorConnection::default();
    };
    let ember = l.target("ember").and_then(|t| t.launch.as_ref());
    let ose = ember.and_then(|e| e.ose.as_ref());
    EditorConnection {
        project: l.project.clone(),
        folder: l.folder.clone(),
        session: l.session.clone(),
        endpoint: ose.map(|o| crate::core::api::host_port(&o.endpoint)).filter(|e| !e.is_empty()),
        ose_path: ose.map(|o| o.path.clone()).filter(|p| !p.is_empty()),
        ticket: ose.map(|o| o.ticket.clone()).filter(|t| !t.is_empty()),
        relay: ose.and_then(|o| o.relay.clone()).filter(|r| !r.is_empty()),
        // The relay path takes the computer's registry id. The display name (`l.computer.name`) is not
        // an id, and writing it into `/api/computers/{id}/terminal` asked for a computer that does not exist.
        computer: ember.map(|e| e.computer.clone()).filter(|c| !c.is_empty()),
        server_url: ember
            .and_then(|e| e.server_url.clone())
            .filter(|u| !u.is_empty())
            .or_else(|| crate::app::services::try_services().map(|s| s.config.server_url.clone()).filter(|u| !u.is_empty())),
        vscode: VsCodeFallback::of_target(l.target("vscode"), &l.session),
    }
}

/// The editor window's connection data (`endpoint` is `host:port`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EditorConnection {
    pub project: String,
    pub folder: String,
    /// The session the listing was asked for: the window record names it, so the window is
    /// opened again from it at the next start (FR-P8 (3)).
    pub session: String,
    /// The demo's direct `host:port`, dialed only without a relay route.
    pub endpoint: Option<String>,
    /// The editor server's base path at the DarkPyonix manager (`/ide/ose/`, `FR-W4c` (1)).
    pub ose_path: Option<String>,
    /// The manager's ticket, sent as `Cookie: dpx-editor=<ticket>` (D55). A credential.
    pub ticket: Option<String>,
    /// The server's relay route to the OSE (`/api/computers/{id}/ide/relay/{launch}`, FR-W4),
    /// which the editor dials instead of `endpoint` when it is set (FR-N9.1).
    pub relay: Option<String>,
    /// The computer's id for the terminal relay.
    pub computer: Option<String>,
    /// The ember server's base URL for the terminal relay.
    pub server_url: Option<String>,
    /// The VS Code target, offered by the editor window when the server is a Code-OSS commit it
    /// does not support (SPEC FR-E10, #32): the session whose launch the button asks for
    /// (FR-W4c (1c), #1184).
    pub vscode: Option<VsCodeFallback>,
}

impl std::fmt::Debug for EditorConnection {
    // The ticket authorises the editor connection, so it never reaches logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorConnection")
            .field("project", &self.project)
            .field("folder", &self.folder)
            .field("session", &self.session)
            .field("endpoint", &self.endpoint)
            .field("ose_path", &self.ose_path)
            .field("ticket", &self.ticket.as_ref().map(|_| "[REDACTED]"))
            .field("relay", &self.relay)
            .field("computer", &self.computer)
            .field("server_url", &self.server_url)
            .field("vscode", &self.vscode)
            .finish()
    }
}

/// What choosing a target does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdeAction {
    /// VS Code was picked: ask the server for its launch (`POST /api/sessions/{id}/ide/vscode`,
    /// [`start_vscode`]), then open it in the `--vscode-window` helper.
    StartVsCode,
    /// Hand this URL to the OS.
    OpenUrl(String),
    /// Open the Ember editor window on the launch data.
    OpenEmberEditor,
    /// Why it cannot be opened.
    Unavailable(String),
}

/// The VS Code target's relay launch: what the `ember-app --vscode-window` helper needs.
#[derive(Clone, PartialEq, Eq)]
pub struct IdeRelay {
    /// The server's relay route to the computer's OSE, `/api/computers/{id}/ide/relay/{launch}`.
    pub relay: String,
    /// The editor server's base path at the DarkPyonix manager (`/ide/ose/`, `FR-W4c` (1c)).
    pub path: String,
    /// The manager's ticket for this launch (`?dpx-ticket=` on the window's first page). A
    /// credential: never in argv, never in a log.
    pub ticket: String,
    /// The folder the workbench opens.
    pub folder: String,
    /// The server's base URL from the launch; empty means the app's own server.
    pub server_url: String,
    /// The computer's registry id from the launch: with the project and the folder, the key of
    /// the window in the record, which the helper forgets on a user close (FR-P8 (3)).
    pub computer: String,
    /// The project from the launch.
    pub project: String,
}

impl std::fmt::Debug for IdeRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdeRelay")
            .field("relay", &self.relay)
            .field("path", &self.path)
            .field("ticket", &"[REDACTED]")
            .field("folder", &self.folder)
            .field("server_url", &self.server_url)
            .field("computer", &self.computer)
            .field("project", &self.project)
            .finish()
    }
}

pub fn plan(kind: IdeKind, target: Option<&IdeTarget>) -> IdeAction {
    if kind == IdeKind::Ember {
        // The caller opens the editor screen from the launch data (project, folder).
        return IdeAction::OpenEmberEditor;
    }
    if kind == IdeKind::VsCode {
        // VS Code is always offered (`FR-W4c` (1b), INTENT D55): picking it starts the launch on
        // the server (`POST /api/sessions/{id}/ide/vscode`), whatever the listing's target
        // carries; `available`, `reason`, `url` and `launch` are not read (#1184).
        return IdeAction::StartVsCode;
    }
    let Some(t) = target else {
        return IdeAction::Unavailable(format!("the server offers no {} target", kind.label()));
    };
    if !t.available {
        return IdeAction::Unavailable(t.reason.clone().unwrap_or_else(|| format!("{} is not available", kind.label())));
    }
    // Only Gateway is left here: Ember and VS Code returned above.
    match t.url.as_deref() {
        Some(url) if allowed_url(kind, url) => IdeAction::OpenUrl(url.to_string()),
        Some(url) => IdeAction::Unavailable(format!("refusing to open {url:?}: unexpected scheme")),
        None => IdeAction::Unavailable(format!("the server gave no URL for {}", kind.label())),
    }
}

/// A relay launch the helper may open: a relay path under `/api/`, the manager's path, a ticket
/// and a folder.
fn checked_relay(relay: IdeRelay) -> Result<IdeRelay, String> {
    if !relay.relay.starts_with("/api/") {
        return Err(format!("refusing relay path {:?}", relay.relay));
    }
    if !valid_ose_path(&relay.path) {
        return Err(format!("refusing editor server path {:?}", relay.path));
    }
    if !valid_ticket(&relay.ticket) {
        return Err("the server gave no usable editor ticket for VS Code".into());
    }
    if relay.folder.trim().is_empty() {
        return Err("the server gave no folder for VS Code".into());
    }
    Ok(relay)
}

/// The relay launch of the on-pick route's answer, checked by [`checked_relay`].
pub fn relay_of_launch(launch: &crate::core::api::VsCodeLaunch) -> Result<IdeRelay, String> {
    checked_relay(IdeRelay {
        relay: launch.ose.relay.clone(),
        path: launch.ose.path.clone(),
        ticket: launch.ose.ticket.clone(),
        folder: launch.folder.clone(),
        server_url: launch.server_url.clone().unwrap_or_default(),
        computer: launch.computer.clone(),
        project: launch.project.clone(),
    })
}

/// The editor server's base path at the manager as the server gives it (`/ide/ose/`): absolute,
/// with no scheme, query, fragment, `..`, whitespace or control character.
pub fn valid_ose_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains("://")
        && !path.contains(['?', '#', '%'])
        && !path.split('/').any(|seg| seg == "..")
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The manager's ticket: one cookie value (`crate::editor_conn::handshake::Ticket`).
pub fn valid_ticket(ticket: &str) -> bool {
    crate::editor_conn::handshake::Ticket::is_cookie_value(ticket)
}

/// Picking VS Code (`FR-W4c` (1c)): `start(session, computer)` is the on-pick route, and `open`
/// opens its launch (the `--vscode-window` helper) with the launch's checked relay. The route's
/// error is the only place a VS Code failure shows, as its text.
pub async fn pick_vscode<S, F>(
    session: &str,
    computer: Option<&str>,
    start: S,
    open: impl FnOnce(&crate::core::api::VsCodeLaunch, IdeRelay) -> Result<(), String>,
) -> Result<(), String>
where
    S: FnOnce(String, Option<String>) -> F,
    F: std::future::Future<Output = Result<crate::core::api::VsCodeLaunch, String>>,
{
    let launch = start(session.to_owned(), computer.map(str::to_owned)).await?;
    let relay = relay_of_launch(&launch)?;
    open(&launch, relay)
}

/// The text of a failed on-pick call: the server's `error` for an answered status, else the
/// error as it reads.
fn start_error_text(e: crate::core::api::ApiError) -> String {
    match e {
        crate::core::api::ApiError::Status { message, .. } => message,
        other => other.to_string(),
    }
}

/// VS Code was picked for `session` (on `computer`, else the session's): call
/// `POST /api/sessions/{session}/ide/vscode` on the app's server, then open the launch
/// ([`open_vscode_launch`]). The demo has no server.
pub async fn start_vscode(session: String, computer: Option<String>) -> Result<(), String> {
    let s = crate::app::services::services();
    if s.demo.is_some() {
        return Err(crate::app::demo::UNAVAILABLE.to_owned());
    }
    pick_vscode(
        &session,
        computer.as_deref(),
        |sid, computer| async move {
            s.client.api().ide_vscode(&sid, computer.as_deref()).await.map_err(start_error_text)
        },
        open_vscode_launch,
    )
    .await
}

/// The VS Code windows this process started and that are still open, by what they show (FR-P8
/// (3)): a second launch of the same computer, project and folder opens no second window.
static VSCODE_WINDOWS: std::sync::Mutex<Vec<crate::app::open_windows::WindowKey>> = std::sync::Mutex::new(Vec::new());

fn vscode_windows() -> std::sync::MutexGuard<'static, Vec<crate::app::open_windows::WindowKey>> {
    VSCODE_WINDOWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a VS Code window this process started shows `key` and is still open.
pub fn vscode_window_open(key: &crate::app::open_windows::WindowKey) -> bool {
    vscode_windows().contains(key)
}

/// Claims `key` for a VS Code window about to open: true when no window of this process shows
/// it yet, and it is then taken. The check and the claim hold one lock, so a reopen racing a
/// pick opens one window, not two.
pub fn claim_vscode_window(key: &crate::app::open_windows::WindowKey) -> bool {
    let mut windows = vscode_windows();
    if windows.contains(key) {
        return false;
    }
    windows.push(key.clone());
    true
}

/// Gives back the claim on `key`: its helper failed to start or its window ended.
pub fn release_vscode_window(key: &crate::app::open_windows::WindowKey) {
    vscode_windows().retain(|k| k != key);
}

/// Opens a VS Code launch in the `--vscode-window` helper and records the window (FR-P8 (3)),
/// unless a window this process started already shows the same computer, project and folder.
/// The helper is waited for only to know when the window is gone: the helper itself forgets the
/// window on a user close ([`forget_ended_window`]), because it can outlive this process.
pub fn open_vscode_launch(launch: &crate::core::api::VsCodeLaunch, relay: IdeRelay) -> Result<(), String> {
    use crate::app::open_windows;
    let entry = open_windows::WindowEntry::of_vscode(launch, open_windows::now_ms());
    let key = entry.key();
    // A phone starts no second process and no Node, and does not offer VS Code.
    if crate::app::mobile_ide::IdePlatform::current().is_mobile() {
        return Err("VS Code is not offered on a phone".to_owned());
    }
    if !claim_vscode_window(&key) {
        tracing::info!(project = %key.project, folder = %key.folder, "the VS Code window is already open");
        open_windows::request_show(&key);
        return Ok(());
    }
    let child = match open_ide_relay(&relay) {
        Ok(child) => child,
        Err(e) => {
            release_vscode_window(&key);
            return Err(e);
        }
    };
    open_windows::record(entry);
    let watched = key.clone();
    let waiter = std::thread::Builder::new().name("vscode-window".into()).spawn(move || {
        let mut child = child;
        // The helper reads the end of this pipe as the end of the app, so it is held here until the
        // helper is gone (`Child::wait` would close it first).
        let app_pipe = child.stdin.take();
        let status = child.wait();
        drop(app_pipe);
        release_vscode_window(&watched);
        match status {
            Ok(status) if closed_by_user(status.code()) => tracing::info!("the user closed the VS Code window"),
            Ok(status) if status.code() == Some(WINDOW_ALREADY_OPEN_EXIT_CODE) => {
                tracing::info!("the VS Code window is already open in a helper of an earlier run");
            }
            Ok(status) => tracing::info!(%status, "the VS Code window ended without a user close; it stays recorded"),
            Err(e) => tracing::warn!("could not wait for the VS Code window: {e}"),
        }
    });
    if let Err(e) = waiter {
        tracing::warn!("could not watch the VS Code window: {e}");
        release_vscode_window(&key);
    }
    Ok(())
}

/// The exit code of `ember-ide-webview` when the user closed its last window (its
/// `cli::USER_CLOSED_EXIT_CODE`; this crate does not link the window crate, so the value is
/// repeated here). The `--vscode-window` helper exits with it too.
pub const WEBVIEW_USER_CLOSED_EXIT_CODE: i32 = 3;

/// The exit code of a `--vscode-window` helper whose window another helper already shows
/// (FR-P8 (3)): it opened nothing, and the window stays recorded.
pub const WINDOW_ALREADY_OPEN_EXIT_CODE: i32 = 4;

/// Whether a window process's exit `code` says the user closed it (not a quit, a crash or the
/// end of its parent).
pub fn closed_by_user(code: Option<i32>) -> bool {
    code == Some(WEBVIEW_USER_CLOSED_EXIT_CODE)
}

/// How the IDE window of a `--vscode-window` helper ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEnd {
    /// The user closed it: the helper exits with [`WEBVIEW_USER_CLOSED_EXIT_CODE`].
    ClosedByUser,
    /// A quit, or the end of the helper: exit 0, and the window stays recorded.
    Ended,
}

impl WindowEnd {
    /// The helper's exit code for this end.
    pub fn exit_code(self) -> i32 {
        match self {
            WindowEnd::ClosedByUser => WEBVIEW_USER_CLOSED_EXIT_CODE,
            WindowEnd::Ended => 0,
        }
    }
}

fn allowed_url(kind: IdeKind, url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    match kind {
        IdeKind::Gateway => lower.starts_with("jetbrains-gateway://") || lower.starts_with("jetbrains://"),
        IdeKind::VsCode | IdeKind::Ember => false,
    }
}

/// Environment variable overriding the path to the standalone IDE window binary.
pub const IDE_WEBVIEW_BIN_ENV: &str = "EMBER_IDE_WEBVIEW_BIN";

/// Executable file name of the standalone IDE window binary.
pub const IDE_WEBVIEW_BIN_NAME: &str = if cfg!(windows) {
    "ember-ide-webview.exe"
} else {
    "ember-ide-webview"
};

/// Resolve the standalone IDE window binary in priority order:
/// 1. `EMBER_IDE_WEBVIEW_BIN` environment override,
/// 2. sibling executable next to the running `ember-app` binary,
/// 3. lookup on `PATH`.
pub fn resolve_ide_webview_bin(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(p) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(IDE_WEBVIEW_BIN_NAME))
        .filter(|p| p.is_file())
    {
        return Some(sibling);
    }
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            let candidate = dir.join(IDE_WEBVIEW_BIN_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Environment variables that carry a server credential or a manager's ticket, which the IDE
/// window never inherits (INTENT D55: the window holds no server credential; it gets the ticket
/// only in its first page's URL).
pub const CREDENTIAL_ENVS: [&str; 2] = ["EMBER_SERVER_TOKEN", VSCODE_WINDOW_TICKET_ENV];

/// Environment variable carrying the manager's ticket to the `--vscode-window` helper (never argv).
pub const VSCODE_WINDOW_TICKET_ENV: &str = "EMBER_VSCODE_WINDOW_TICKET";

/// The query that carries the manager's ticket on the window's first page; the manager answers
/// it with a 302 to the same URL without it and `Set-Cookie: dpx-editor=...` (INTENT D55).
pub const TICKET_QUERY: &str = "dpx-ticket";

/// CLI flag that starts this binary as the VS Code window's helper (INTENT D55, `FR-W5b`): the
/// loopback gateway and the `ember-ide-webview` window it opens. No webview in this process.
pub const VSCODE_WINDOW_ARG: &str = "--vscode-window";

/// The `--vscode-window` helper's arguments. No credential in argv: the helper reads the server
/// token and the device key from the app's own sources, as the shell does, and the
/// manager's ticket from [`VSCODE_WINDOW_TICKET_ENV`].
#[derive(Clone, PartialEq, Eq)]
pub struct VsCodeWindowArgs {
    /// The server's relay route, `/api/computers/{id}/ide/relay/{launch_id}`.
    pub relay_path: String,
    /// The server the launch came from (`http(s)://...`, or the app's `peer:<id>`).
    pub server_url: String,
    /// The absolute folder the workbench opens.
    pub folder: String,
    /// The editor server's base path at the manager (`/ide/ose/`).
    pub ose_path: String,
    /// The manager's ticket, from the environment.
    pub ticket: String,
    /// The computer's registry id of the window (its key in the record, FR-P8 (3)).
    pub computer: String,
    /// The project of the window.
    pub project: String,
    /// `--end-with-app`: stdin is a pipe the app holds, and its end is the end of the app
    /// (FR-P8 (3), #1579).
    pub end_with_app: bool,
    /// `--any-port`: open on any port for this run, because the window's own is in use.
    pub any_port: bool,
}

/// The flag of [`VsCodeWindowArgs::end_with_app`].
pub const END_WITH_APP_FLAG: &str = "--end-with-app";
/// The flag of [`VsCodeWindowArgs::any_port`].
pub const ANY_PORT_FLAG: &str = "--any-port";

impl VsCodeWindowArgs {
    /// The window of `relay` on `server_url`, shown by this process (a phone, `FR-W5a`) instead of
    /// a helper, with the checks a helper's arguments get.
    pub fn of_relay(relay: IdeRelay, server_url: String) -> Result<VsCodeWindowArgs, String> {
        let relay = checked_relay(relay)?;
        if !valid_relay_path(&relay.relay) {
            return Err(format!("not a server relay path: {:?}", relay.relay));
        }
        if !valid_folder(&relay.folder) {
            return Err(format!("the folder must be an absolute path: {:?}", relay.folder));
        }
        Ok(VsCodeWindowArgs {
            relay_path: relay.relay,
            server_url,
            folder: relay.folder,
            ose_path: relay.path,
            ticket: relay.ticket,
            computer: relay.computer,
            project: relay.project,
            end_with_app: false,
            any_port: false,
        })
    }

    /// The key of this window in the record: the one the shell recorded for its launch
    /// ([`crate::app::open_windows::WindowEntry::of_vscode`]).
    pub fn window_key(&self) -> crate::app::open_windows::WindowKey {
        crate::app::open_windows::WindowKey {
            kind: crate::app::open_windows::WindowKind::Vscode,
            computer: self.computer.clone(),
            project: self.project.clone(),
            folder: self.folder.clone(),
        }
    }
}

/// Forgets the helper's window in the record at `path` when the user closed it (FR-P8 (3)). The
/// helper does this itself, not the shell, so a window closed after the shell quit is forgotten
/// too. Any other end (a quit, the end of the parent, a crash) keeps the window.
pub fn forget_ended_window_in(path: &Path, args: &VsCodeWindowArgs, end: WindowEnd) -> std::io::Result<()> {
    match end {
        WindowEnd::ClosedByUser => crate::app::open_windows::forget_in(path, &args.window_key()),
        WindowEnd::Ended => Ok(()),
    }
}

/// [`forget_ended_window_in`] on this app's record, when it keeps one.
pub fn forget_ended_window(args: &VsCodeWindowArgs, end: WindowEnd) {
    if end == WindowEnd::ClosedByUser {
        crate::app::open_windows::forget(&args.window_key());
    }
}

impl std::fmt::Debug for VsCodeWindowArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VsCodeWindowArgs")
            .field("relay_path", &self.relay_path)
            .field("server_url", &self.server_url)
            .field("folder", &self.folder)
            .field("ose_path", &self.ose_path)
            .field("ticket", &"[REDACTED]")
            .field("computer", &self.computer)
            .field("project", &self.project)
            .field("end_with_app", &self.end_with_app)
            .field("any_port", &self.any_port)
            .finish()
    }
}

/// A relay route as the server gives it: under `/api/`, an `/ide/relay/` path, with no scheme,
/// query, fragment or whitespace.
fn valid_relay_path(path: &str) -> bool {
    path.starts_with("/api/")
        && path.contains("/ide/relay/")
        && !path.contains("://")
        && !path.contains(['?', '#'])
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// An absolute folder (`/...`, or `C:\...` / `C:/...` on Windows) with no control characters.
fn valid_folder(folder: &str) -> bool {
    let b = folder.as_bytes();
    let windows_abs = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    !folder.chars().any(char::is_control) && (folder.starts_with('/') || windows_abs)
}

/// Parse `--vscode-window --relay-path <p> --server-url <u> --folder <abs> --ose-path <path>
/// --computer <id> --project <name> [--end-with-app] [--any-port]`
/// from an argument list (`std::env::args()`), with the ticket from [`VSCODE_WINDOW_TICKET_ENV`].
/// `None` when the flag is absent; an error names a missing or bad argument.
pub fn parse_vscode_window_args<I, S>(args: I) -> Option<Result<VsCodeWindowArgs, String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    parse_vscode_window_args_with_ticket(args, std::env::var(VSCODE_WINDOW_TICKET_ENV).unwrap_or_default())
}

fn parse_vscode_window_args_with_ticket<I, S>(args: I, ticket: String) -> Option<Result<VsCodeWindowArgs, String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let at = args.iter().position(|a| a == VSCODE_WINDOW_ARG)?;
    let (mut relay_path, mut server_url, mut folder, mut ose_path) = (None, None, None, None);
    let (mut computer, mut project) = (None, None);
    let (mut end_with_app, mut any_port) = (false, false);
    let mut it = args[at + 1..].iter();
    while let Some(flag) = it.next() {
        let slot = match flag.as_str() {
            "--relay-path" => &mut relay_path,
            "--server-url" => &mut server_url,
            "--folder" => &mut folder,
            "--ose-path" => &mut ose_path,
            "--computer" => &mut computer,
            "--project" => &mut project,
            END_WITH_APP_FLAG => {
                end_with_app = true;
                continue;
            }
            ANY_PORT_FLAG => {
                any_port = true;
                continue;
            }
            other => return Some(Err(format!("{VSCODE_WINDOW_ARG}: unknown argument {other:?}"))),
        };
        let Some(value) = it.next() else {
            return Some(Err(format!("{VSCODE_WINDOW_ARG}: {flag} requires a value")));
        };
        *slot = Some(value.clone());
    }
    let need = |v: Option<String>, name: &str| v.ok_or_else(|| format!("{VSCODE_WINDOW_ARG}: {name} is required"));
    Some((|| {
        let relay_path = need(relay_path, "--relay-path")?;
        let server_url = need(server_url, "--server-url")?;
        let folder = need(folder, "--folder")?;
        let ose_path = need(ose_path, "--ose-path")?;
        let computer = need(computer, "--computer")?;
        let project = need(project, "--project")?;
        if !valid_relay_path(&relay_path) {
            return Err(format!("{VSCODE_WINDOW_ARG}: not a server relay path: {relay_path:?}"));
        }
        if !valid_folder(&folder) {
            return Err(format!("{VSCODE_WINDOW_ARG}: the folder must be an absolute path: {folder:?}"));
        }
        if server_url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!("{VSCODE_WINDOW_ARG}: bad server address: {server_url:?}"));
        }
        if !valid_ose_path(&ose_path) {
            return Err(format!("{VSCODE_WINDOW_ARG}: not an editor server path: {ose_path:?}"));
        }
        if computer.chars().any(char::is_control) {
            return Err(format!("{VSCODE_WINDOW_ARG}: bad computer id: {computer:?}"));
        }
        if project.chars().any(char::is_control) {
            return Err(format!("{VSCODE_WINDOW_ARG}: bad project: {project:?}"));
        }
        if !valid_ticket(&ticket) {
            return Err(format!("{VSCODE_WINDOW_ARG}: {VSCODE_WINDOW_TICKET_ENV} holds no usable editor ticket"));
        }
        Ok(VsCodeWindowArgs { relay_path, server_url, folder, ose_path, ticket, computer, project, end_with_app, any_port })
    })())
}

/// The `(executable, args)` pair that starts the `--vscode-window` helper (this same binary) on
/// `relay`, against `server_url`. The ticket is not here: it goes in the child's environment
/// ([`VSCODE_WINDOW_TICKET_ENV`], [`vscode_window_env`]).
pub fn vscode_window_command(exe: &Path, server_url: &str, relay: &IdeRelay) -> (PathBuf, Vec<String>) {
    (
        exe.to_path_buf(),
        vec![
            VSCODE_WINDOW_ARG.to_string(),
            "--relay-path".to_string(),
            relay.relay.clone(),
            "--server-url".to_string(),
            server_url.to_string(),
            "--folder".to_string(),
            relay.folder.clone(),
            "--ose-path".to_string(),
            relay.path.clone(),
            "--computer".to_string(),
            relay.computer.clone(),
            "--project".to_string(),
            relay.project.clone(),
            END_WITH_APP_FLAG.to_string(),
        ],
    )
}

/// The environment the `--vscode-window` helper is started with: the manager's ticket.
pub fn vscode_window_env(relay: &IdeRelay) -> Vec<(&'static str, String)> {
    vec![(VSCODE_WINDOW_TICKET_ENV, relay.ticket.clone())]
}

/// The window's first page on the gateway at `addr`:
/// `http://127.0.0.1:<port><path>?folder=<enc>&dpx-ticket=<ticket>&egw=<gateway token>`. The
/// gateway answers `egw` with a 302 that keeps the other query parameters, and the manager answers
/// `dpx-ticket` with a 302 and its own cookie (INTENT D55), so both leave the address bar.
pub fn vscode_page_url(addr: std::net::SocketAddr, gateway_token: &str, args: &VsCodeWindowArgs) -> String {
    let path = format!("{}/", args.ose_path.trim_end_matches('/'));
    crate::gateway::page_url_at(
        addr,
        gateway_token,
        &path,
        &[("folder", args.folder.as_str()), (TICKET_QUERY, args.ticket.as_str())],
    )
}

/// The variable `ember-ide-webview` reads its page URL from, its only source (its `cli::URL_ENV`;
/// this crate does not link the window crate, so the name is repeated here).
pub const IDE_WEBVIEW_URL_ENV: &str = "EMBER_IDE_WEBVIEW_URL";

/// What the helper spawns: the IDE window on its first page ([`vscode_page_url`]), which injects
/// tab detach and the `dragToOpenWindow` default (no proxy on the desktop, INTENT D55). The page URL carries the manager's ticket and the gateway's token, so it
/// goes in [`IDE_WEBVIEW_URL_ENV`], never argv (any process on the machine can read argv,
/// #1064); the window reads it once and removes it from its environment.
///
/// `--exit-on-stdin-eof` makes the window end with this helper (#1128): the helper holds the
/// write end of the window's stdin pipe ([`run_window_child`]), and the operating system closes
/// it when the helper ends for any reason (exit, SIGTERM, SIGKILL, a crash), so the window reads
/// end of file and exits instead of showing a workbench with no gateway behind it.
pub fn vscode_webview_command(bin: &Path, page_url: &str) -> (PathBuf, Vec<String>, Vec<(&'static str, String)>) {
    (
        bin.to_path_buf(),
        vec![WEBVIEW_EXIT_WITH_PARENT_FLAG.to_string()],
        vec![(IDE_WEBVIEW_URL_ENV, page_url.to_string())],
    )
}

/// The `ember-ide-webview` flag that makes the window exit when its stdin reaches end of file
/// (its `cli::EXIT_ON_STDIN_EOF_FLAG`; this crate does not link the window crate, so the name is
/// repeated here).
pub const WEBVIEW_EXIT_WITH_PARENT_FLAG: &str = "--exit-on-stdin-eof";

/// What the helper tells its window, a line each (repeated in `ide_webview::parent::Message`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMessage {
    /// The window was chosen again: to the front.
    Show,
    /// The app ended: close once the unsaved text is kept, and stay open otherwise.
    AppEnded,
}

impl WindowMessage {
    pub fn line(self) -> &'static str {
        match self {
            WindowMessage::Show => "show\n",
            WindowMessage::AppEnded => "app-ended\n",
        }
    }
}

/// The write end of the window's stdin.
#[derive(Clone)]
pub struct WindowPipe(Arc<Mutex<std::process::ChildStdin>>);

impl WindowPipe {
    pub fn send(&self, message: WindowMessage) -> std::io::Result<()> {
        use std::io::Write;
        let mut pipe = self.0.lock().unwrap_or_else(|e| e.into_inner());
        pipe.write_all(message.line().as_bytes())?;
        pipe.flush()
    }
}

/// How often the helper looks for a request to show its window.
const SHOW_CHECK: std::time::Duration = std::time::Duration::from_millis(250);

/// Tells the window on `pipe` what happens outside it, until the helper ends: a request to come to
/// the front and, with `--end-with-app`, the end of the app.
fn tell_window(args: &VsCodeWindowArgs, pipe: WindowPipe) {
    let spawn = |name: &str, work: Box<dyn FnOnce() + Send>| {
        if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(work) {
            tracing::warn!("could not start {name}: {e}");
        }
    };
    if args.end_with_app {
        let pipe = pipe.clone();
        spawn(
            "app-watch",
            Box::new(move || {
                // The app sends nothing; its end closes the pipe, whatever ended it.
                let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
                if let Err(e) = pipe.send(WindowMessage::AppEnded) {
                    tracing::info!("the window ended before the app: {e}");
                }
            }),
        );
    }
    let key = args.window_key();
    spawn(
        "show-watch",
        Box::new(move || {
            loop {
                std::thread::sleep(SHOW_CHECK);
                if crate::app::open_windows::take_show_request(&key) && pipe.send(WindowMessage::Show).is_err() {
                    return;
                }
            }
        }),
    );
}

/// Spawn `cmd` with its stdin on a pipe whose write end this process holds until the child
/// exits, and wait for it (#1128). `Child::wait` closes a child's stdin before it waits, so the
/// handle is taken out first and dropped only after the wait: the child sees end of file exactly
/// when this process ends (the operating system closes the handle on any exit, SIGKILL
/// included) and never while it is still waiting. `on_started` gets the pipe for the
/// [`WindowMessage`]s.
pub fn run_window_child(cmd: &mut Command, on_started: impl FnOnce(WindowPipe)) -> std::io::Result<std::process::ExitStatus> {
    cmd.stdin(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    let parent_pipe = child.stdin.take().map(|pipe| WindowPipe(Arc::new(Mutex::new(pipe))));
    if let Some(pipe) = &parent_pipe {
        on_started(pipe.clone());
    }
    let status = child.wait();
    drop(parent_pipe);
    status
}

/// Spawn the `--vscode-window` helper (`current_exe`) for `relay` on `server_url`. The window
/// binary is looked up first, so a missing `ember-ide-webview` is reported here, where the user
/// sees it, and never falls back to a browser. No server credential goes to the helper (it reads
/// them itself), and the manager's ticket goes in its environment, never argv.
pub fn open_ide_relay_with<T>(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
    server_url: &str,
    relay: &IdeRelay,
    spawn: impl FnOnce(&Path, &[String], &[(&'static str, String)]) -> std::io::Result<T>,
) -> Result<T, String> {
    if resolve_ide_webview_bin(env_override, current_exe, path_var).is_none() {
        let msg = missing_ide_webview_error(env_override, current_exe, path_var);
        tracing::warn!(relay = %relay.relay, "{msg}");
        return Err(msg);
    }
    let Some(exe) = current_exe else {
        return Err("the path of this program is unknown, so the VS Code window cannot start".to_owned());
    };
    let (program, args) = vscode_window_command(exe, server_url, relay);
    spawn(&program, &args, &vscode_window_env(relay)).map_err(|e| {
        let msg = format!("failed to start the VS Code window helper ({}): {e}", program.display());
        tracing::warn!(relay = %relay.relay, "{msg}");
        msg
    })
}

/// The server `relay` is reached at: the launch's, else the app's own. Over HTTP the server token
/// goes only where the terminal relay may send it (`FR-S11`, `FR-L31.19`), checked here so the
/// refusal shows; a server reached over the transport (`peer:<id>`) is dialed with the device key.
pub fn relay_server(relay: &IdeRelay) -> Result<String, String> {
    let services = crate::app::services::try_services();
    let server_url = if relay.server_url.trim().is_empty() {
        services.map(|s| s.config.server_url.clone()).unwrap_or_default()
    } else {
        relay.server_url.clone()
    };
    if !services.is_some_and(|s| s.client.api().peer().is_some()) {
        crate::app::terminal_stream::relay_allowed(&server_url)?;
    }
    Ok(server_url)
}

/// Open the VS Code target's relay launch in the `--vscode-window` helper, whose process is
/// returned. The server is [`relay_server`]'s, which the helper dials.
pub fn open_ide_relay(relay: &IdeRelay) -> Result<std::process::Child, String> {
    let server_url = relay_server(relay)?;
    let env_override = std::env::var(IDE_WEBVIEW_BIN_ENV).ok();
    let current_exe = std::env::current_exe().ok();
    let path_var = std::env::var_os("PATH");
    open_ide_relay_with(
        env_override.as_deref(),
        current_exe.as_deref(),
        path_var.as_deref(),
        &server_url,
        relay,
        |program, args, envs| {
            let mut cmd = Command::new(program);
            cmd.args(args);
            for (name, value) in envs {
                cmd.env(name, value);
            }
            cmd.stdin(std::process::Stdio::piped()).spawn()
        },
    )
}

/// The listener of the helper's gateway: the port kept in the window's `lock`, or any port when the
/// window has no lock file or the user chose so (`--any-port`), which is not kept.
pub fn window_listener(args: &VsCodeWindowArgs, lock: Option<&std::fs::File>) -> std::io::Result<crate::app::window_port::Listen> {
    use crate::app::window_port::{Listen, TAKEN_WAIT, kept_in, listen, listen_anywhere};
    let rt = &crate::app::services::services().rt;
    match lock {
        Some(lock) if !args.any_port => {
            let others = crate::app::open_windows::window_locks_dir().map(|dir| kept_in(&dir)).unwrap_or_default();
            rt.block_on(listen(lock, &others, TAKEN_WAIT))
        }
        _ => rt.block_on(listen_anywhere()).map(Listen::Open),
    }
}

/// The `--vscode-window` helper (INTENT D55, `FR-W5b`): runs in this process after the app's
/// services are prepared (the same server token and device key as the shell).
/// Starts the gateway on `listener` ([`window_listener`]) with the app's reach for
/// `args.server_url`, spawns `ember-ide-webview` with the gateway page in `EMBER_IDE_WEBVIEW_URL` and waits for it; when the window exits, the
/// gateway stops with this process. Creates no webview itself (NFR-L2). Says whether the user
/// closed the window ([`WindowEnd`]), which the helper passes on as its exit code (FR-P8 (3)).
pub fn run_vscode_window(args: &VsCodeWindowArgs, listener: tokio::net::TcpListener) -> Result<WindowEnd, String> {
    let s = crate::app::services::services();
    let reach = crate::app::editor_reach::reach_for(&args.server_url);
    let dial = crate::app::editor_reach::ReachDial::new(reach, args.relay_path.clone());
    let gateway = s
        .rt
        .block_on(async { crate::gateway::Gateway::start_on(listener, dial) })
        .map_err(|e| format!("failed to start the IDE gateway: {e}"))?;
    tracing::info!(origin = %gateway.origin(), relay = %args.relay_path, "IDE gateway started");
    let env_override = std::env::var(IDE_WEBVIEW_BIN_ENV).ok();
    let current_exe = std::env::current_exe().ok();
    let path_var = std::env::var_os("PATH");
    let Some(bin) = resolve_ide_webview_bin(env_override.as_deref(), current_exe.as_deref(), path_var.as_deref()) else {
        return Err(missing_ide_webview_error(env_override.as_deref(), current_exe.as_deref(), path_var.as_deref()));
    };
    let (program, argv, envs) = vscode_webview_command(&bin, &vscode_page_url(gateway.addr(), gateway.token(), args));
    let mut cmd = Command::new(&program);
    cmd.args(&argv);
    for name in CREDENTIAL_ENVS {
        cmd.env_remove(name);
    }
    for (name, value) in envs {
        cmd.env(name, value);
    }
    let status = run_window_child(&mut cmd, |pipe| tell_window(args, pipe))
        .map_err(|e| format!("failed to launch {} ({}): {e}", IDE_WEBVIEW_BIN_NAME, program.display()))?;
    drop(gateway);
    if closed_by_user(status.code()) {
        Ok(WindowEnd::ClosedByUser)
    } else if status.success() {
        Ok(WindowEnd::Ended)
    } else {
        Err(format!("{IDE_WEBVIEW_BIN_NAME} exited with {status}"))
    }
}

/// Format a clear error naming the missing standalone IDE window binary and every
/// location that was checked.
pub fn missing_ide_webview_error(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> String {
    let mut searched = Vec::new();
    match env_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => searched.push(format!("{IDE_WEBVIEW_BIN_ENV}={p}")),
        None => searched.push(format!("{IDE_WEBVIEW_BIN_ENV} (unset)")),
    }
    if let Some(dir) = current_exe.and_then(Path::parent) {
        searched.push(format!("sibling {}", dir.join(IDE_WEBVIEW_BIN_NAME).display()));
    }
    if path_var.is_some_and(|p| !p.is_empty()) {
        searched.push("PATH".to_owned());
    } else {
        searched.push("PATH (unset)".to_owned());
    }
    format!(
        "{IDE_WEBVIEW_BIN_NAME} binary was not found (checked: {}). Install or build {IDE_WEBVIEW_BIN_NAME}, or set {IDE_WEBVIEW_BIN_ENV}.",
        searched.join(", ")
    )
}

/// What the Ember editor window's `VS Code에서 열기` opens when the server is a Code-OSS commit
/// the editor does not support (SPEC FR-E10, #32).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VsCodeFallback {
    /// VS Code is offered with no launch (FR-W4c (1b)): the button asks the server for the
    /// session's launch ([`start_vscode`]) and opens it in the helper.
    Start { session: String },
}

impl VsCodeFallback {
    /// The VS Code target of an IDE launch for `session`: the on-pick launch. VS Code is always
    /// offered (FR-W4c (1b)), so `available` is not read; with no target at all there is nothing
    /// to offer.
    pub fn of_target(target: Option<&IdeTarget>, session: &str) -> Option<VsCodeFallback> {
        target?;
        (!session.trim().is_empty()).then(|| VsCodeFallback::Start { session: session.to_owned() })
    }

    /// The fallback of an editor window's target: the session's on-pick launch. `None` when the
    /// target names no session, and the window then shows no button.
    pub fn for_editor(target: &EditorTarget) -> Option<VsCodeFallback> {
        let session = target.session.trim();
        (target.vscode && !session.is_empty()).then(|| VsCodeFallback::Start { session: session.to_owned() })
    }

    /// Open the IDE window for this fallback: the on-pick route first ([`start_vscode`], on the
    /// app's runtime; its error is posted as the notice, the only place a VS Code failure shows),
    /// then the `--vscode-window` helper on its launch.
    pub fn open(&self) -> Result<(), String> {
        match self {
            VsCodeFallback::Start { session } => {
                let session = session.clone();
                let s = crate::app::services::try_services().ok_or_else(|| "the app is not ready".to_owned())?;
                // The editor window that asked, for the notice the worker posts.
                let window = crate::app::open_editors::current();
                s.rt.spawn(async move {
                    if let Err(e) = start_vscode(session, None).await {
                        tracing::warn!("could not open the VS Code target: {e}");
                        crate::app::ui::cr::notice::post_to(window, format!("VS Code: 열지 못했습니다: {e}"));
                    }
                });
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(kind: &str, available: bool, url: Option<&str>) -> IdeTarget {
        IdeTarget {
            kind: kind.into(),
            available,
            url: url.map(String::from),
            command: None,
            launch: None,
            reason: (!available).then(|| "no ssh_host configured".into()),
        }
    }

    #[test]
    fn fr_l7_targets() {
        // The IDE window has no URL mode (#1184): a VS Code `url` is never opened.
        assert_eq!(
            plan(IdeKind::VsCode, Some(&target("vscode", true, Some("http://h:8890/?folder=%2Fw")))),
            IdeAction::StartVsCode
        );
        assert_eq!(
            plan(IdeKind::Gateway, Some(&target("gateway", true, Some("jetbrains-gateway://connect#type=ssh")))),
            IdeAction::OpenUrl("jetbrains-gateway://connect#type=ssh".into())
        );
        assert_eq!(plan(IdeKind::Ember, None), IdeAction::OpenEmberEditor);
        // VS Code is always offered (FR-W4c (1b)): with no launch and no url, picking it starts
        // the launch on the server, whatever `available` says.
        assert_eq!(plan(IdeKind::VsCode, Some(&target("vscode", false, None))), IdeAction::StartVsCode);
        assert_eq!(plan(IdeKind::VsCode, None), IdeAction::StartVsCode);
        assert_eq!(
            plan(IdeKind::Gateway, Some(&target("gateway", false, None))),
            IdeAction::Unavailable("no ssh_host configured".into())
        );
        // A server cannot make the client open a local file or program.
        assert_eq!(
            plan(IdeKind::VsCode, Some(&target("vscode", true, Some("file:///etc/passwd")))),
            IdeAction::StartVsCode
        );
        assert!(matches!(
            plan(IdeKind::Gateway, Some(&target("gateway", true, Some("http://x")))),
            IdeAction::Unavailable(_)
        ));
        assert_eq!(IdeKind::from_key("gateway"), Some(IdeKind::Gateway));
    }

    /// SPEC FR-L7, FR-W4c (1b), INTENT D55 (#1064): the current server lists VS Code as
    /// `{kind: "vscode"}` alone. It parses as available, picking it starts the launch, and its
    /// chooser row is an ordinary row: no badge, no unavailable line.
    #[test]
    fn fr_l7_vscode_is_always_offered() {
        let t: IdeTarget = serde_json::from_value(serde_json::json!({ "kind": "vscode" })).unwrap();
        assert!(t.available, "a vscode target without `available` is available");
        assert_eq!((t.url.as_deref(), t.launch.as_ref(), t.reason.as_deref()), (None, None, None));
        assert_eq!(plan(IdeKind::VsCode, Some(&t)), IdeAction::StartVsCode);

        let launch: IdeLaunch = serde_json::from_value(serde_json::json!({
            "session": "s", "project": "p", "folder": "/work/repo",
            "computer": { "name": "local", "local": true },
            "targets": [
                { "kind": "ember", "available": false, "reason": "no OSE" },
                { "kind": "vscode" },
                { "kind": "gateway", "available": false, "reason": "no ssh_host" }
            ],
            "default_ide": "ember"
        }))
        .unwrap();
        assert!(launch.target("vscode").unwrap().available);
        let choices = crate::app::ui::session::ide_choices(None);
        let rows = crate::app::ui::cr::session::ide_pop_rows(&choices, None);
        let rows = crate::app::ui::cr::session::with_ember_notice(rows, &choices, Some(&Ok(launch)));
        let (row, _) = rows
            .iter()
            .zip(&choices)
            .find(|(_, c)| c.kind == IdeKind::VsCode)
            .expect("VS Code is in the chooser");
        assert!(row.badge.is_none(), "no badge on VS Code: {:?}", row.badge);
        assert_eq!(row.description.as_deref(), Some(crate::app::ui::session::ide_description(IdeKind::VsCode)));
        assert!(!row.danger && !row.spinner);
    }

    fn vscode_launch() -> crate::core::api::VsCodeLaunch {
        serde_json::from_value(serde_json::json!({
            "session": "s1", "project": "p", "computer": "node-a", "computer_name": "studio",
            "folder": "/work/repo", "server_url": "http://127.0.0.1:8740",
            "ose": { "relay": "/api/computers/node-a/ide/relay/v1", "path": "/ide/ose/", "ticket": "tk-v1", "ose_commit": "abc" }
        }))
        .unwrap()
    }

    fn v1_relay() -> IdeRelay {
        IdeRelay {
            relay: "/api/computers/node-a/ide/relay/v1".into(),
            path: "/ide/ose/".into(),
            ticket: "tk-v1".into(),
            folder: "/work/repo".into(),
            server_url: "http://127.0.0.1:8740".into(),
            computer: "node-a".into(),
            project: "p".into(),
        }
    }

    type Spawned = Option<(PathBuf, Vec<String>, Vec<(&'static str, String)>)>;

    /// SPEC FR-L7, FR-W4c (1c), INTENT D55: picking VS Code calls the on-pick route for the
    /// session, then spawns `ember-app --vscode-window` on its launch, with no credential in argv;
    /// the route's error is what the user sees, and nothing is spawned then.
    #[tokio::test]
    async fn fr_l7_vscode_pick_calls_the_on_pick_route_then_spawns_the_helper() {
        let mut asked: Option<(String, Option<String>)> = None;
        let mut spawned: Spawned = None;
        pick_vscode(
            "s1",
            None,
            |sid, computer| {
                asked = Some((sid, computer));
                async { Ok(vscode_launch()) }
            },
            |launch, relay| {
                assert_eq!(launch.session, "s1");
                assert_eq!(relay, v1_relay());
                open_ide_relay_with(
                    Some("/custom/ember-ide-webview"),
                    Some(Path::new("/opt/ember/ember-app")),
                    None,
                    &relay.server_url,
                    &relay,
                    |prog, args, envs| {
                        spawned = Some((prog.to_path_buf(), args.to_vec(), envs.to_vec()));
                        Ok(())
                    },
                )
            },
        )
        .await
        .expect("picked");
        assert_eq!(asked, Some(("s1".to_owned(), None)));
        let (prog, args, envs) = spawned.expect("the helper was spawned");
        assert_eq!(prog, PathBuf::from("/opt/ember/ember-app"), "the helper is this same program");
        assert_eq!(
            args,
            vec![
                "--vscode-window",
                "--relay-path",
                "/api/computers/node-a/ide/relay/v1",
                "--server-url",
                "http://127.0.0.1:8740",
                "--folder",
                "/work/repo",
                "--ose-path",
                "/ide/ose/",
                "--computer",
                "node-a",
                "--project",
                "p",
                "--end-with-app",
            ]
        );
        assert!(!args.iter().any(|a| a.contains("ember-ide-webview")), "the shell does not start the window itself");
        assert!(!args.iter().any(|a| a.contains("tk-v1")), "the ticket is never in argv");
        assert_eq!(envs, vec![(VSCODE_WINDOW_TICKET_ENV, "tk-v1".to_owned())], "the ticket goes in the environment");

        // The route's error is shown as it is, and nothing opens.
        let mut opened = false;
        let err = pick_vscode(
            "s1",
            Some("node-a"),
            |_, computer| async move {
                assert_eq!(computer.as_deref(), Some("node-a"));
                Err("node unreachable: connection refused".to_owned())
            },
            |_, _| {
                opened = true;
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "node unreachable: connection refused");
        assert!(!opened);
        assert_eq!(
            start_error_text(crate::core::api::ApiError::Status { status: 502, message: "no OSE binary".into(), code: None }),
            "no OSE binary"
        );

        // A launch whose relay is outside `/api/` or has no folder is not opened.
        let mut bad = vscode_launch();
        bad.ose.relay = "http://evil/relay".into();
        assert!(relay_of_launch(&bad).is_err());
        let mut no_folder = vscode_launch();
        no_folder.folder = String::new();
        assert!(relay_of_launch(&no_folder).is_err());
        let mut no_ticket = vscode_launch();
        no_ticket.ose.ticket = String::new();
        assert!(relay_of_launch(&no_ticket).is_err());
        let mut bad_ticket = vscode_launch();
        bad_ticket.ose.ticket = "a;b".into();
        assert!(relay_of_launch(&bad_ticket).is_err());
        let mut bad_path = vscode_launch();
        bad_path.ose.path = "http://evil/".into();
        assert!(relay_of_launch(&bad_path).is_err());
        assert!(!format!("{:?}", v1_relay()).contains("tk-v1"), "the ticket never reaches a log");

        // A missing window binary is reported by the shell, before any helper starts.
        let mut called = false;
        let missing = open_ide_relay_with(
            None,
            Some(Path::new("/nonexistent/ember-dir/ember-app")),
            None,
            "http://127.0.0.1:8740",
            &relay_of_launch(&vscode_launch()).unwrap(),
            |_, _, _| {
                called = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert!(!called && missing.contains(IDE_WEBVIEW_BIN_NAME), "{missing}");
    }

    /// SPEC FR-L7, INTENT D55: `ember-app --vscode-window` takes the relay path, the server, an
    /// absolute folder and the manager's path in argv, and the ticket from the environment only;
    /// the command and environment the shell builds parse back.
    #[test]
    fn fr_l7_helper_args_parse() {
        assert_eq!(parse_vscode_window_args(["ember-app"]), None);
        assert_eq!(parse_vscode_window_args(["ember-app", "--unknown", "p", "/w"]), None);
        let relay = relay_of_launch(&vscode_launch()).unwrap();
        let (_, args) = vscode_window_command(Path::new("ember-app"), "peer:abcd", &relay);
        let env = vscode_window_env(&relay);
        assert_eq!(env[0].0, VSCODE_WINDOW_TICKET_ENV);
        let parsed = parse_vscode_window_args_with_ticket(std::iter::once("ember-app".to_owned()).chain(args), env[0].1.clone())
            .unwrap()
            .unwrap();
        assert_eq!(
            parsed,
            VsCodeWindowArgs {
                relay_path: "/api/computers/node-a/ide/relay/v1".into(),
                server_url: "peer:abcd".into(),
                folder: "/work/repo".into(),
                ose_path: "/ide/ose/".into(),
                ticket: "tk-v1".into(),
                computer: "node-a".into(),
                project: "p".into(),
                end_with_app: true,
                any_port: false,
            }
        );
        assert!(!format!("{parsed:?}").contains("tk-v1"));
        let good = [
            "--relay-path", "/api/computers/c/ide/relay/l", "--server-url", "http://127.0.0.1:8740", "--folder", "/w",
            "--ose-path", "/ide/ose/", "--computer", "c", "--project", "p",
        ];
        let parse_with = |args: &[&str], ticket: &str| {
            parse_vscode_window_args_with_ticket(["ember-app", "--vscode-window"].iter().chain(args.iter()).copied(), ticket.to_owned())
        };
        let parse = |args: &[&str]| parse_with(args, "tk");
        let plain = parse(&good).unwrap().unwrap();
        assert!(!plain.end_with_app && !plain.any_port, "a helper started by hand keeps its window");
        let mut flags = good.to_vec();
        flags.extend([ANY_PORT_FLAG, END_WITH_APP_FLAG]);
        let flags = parse(&flags).unwrap().unwrap();
        assert!(flags.end_with_app && flags.any_port);
        assert!(parse(&good[..8]).unwrap().unwrap_err().contains("--computer"));
        assert!(parse(&good[..10]).unwrap().unwrap_err().contains("--project"));
        assert!(parse(&good[..6]).unwrap().unwrap_err().contains("--ose-path"));
        assert!(parse(&good[..4]).unwrap().unwrap_err().contains("--folder"));
        assert!(parse(&good[2..]).unwrap().unwrap_err().contains("--relay-path"));
        assert!(parse(&good[..5]).unwrap().unwrap_err().contains("requires a value"));
        // No ticket in the environment, or one that is not a cookie value: refused.
        assert!(parse_with(&good, "").unwrap().unwrap_err().contains(VSCODE_WINDOW_TICKET_ENV));
        assert!(parse_with(&good, "a b").unwrap().is_err());
        let mut ticket_arg = good.to_vec();
        ticket_arg.extend(["--ticket", "tk"]);
        assert!(parse(&ticket_arg).unwrap().unwrap_err().contains("unknown argument"), "no ticket in argv");
        let mut token = good.to_vec();
        token.extend(["--token", "secret"]);
        assert!(parse(&token).unwrap().unwrap_err().contains("unknown argument"), "no credential in argv");
        for (i, bad) in [
            (1, "/other/path"),
            (1, "/api/computers/c/ide/relay/l?x=1"),
            (1, "http://evil/api/computers/c/ide/relay/l"),
            (3, "http://a b"),
            (5, "relative/dir"),
            (7, "http://evil/"),
            (7, "/ide/../x/"),
            (7, "/ide/ose/?x=1"),
            (9, "node\na"),
            (11, "p\u{7}"),
        ] {
            let mut args = good.to_vec();
            args[i] = bad;
            assert!(parse(&args).unwrap().is_err(), "{bad:?} must be refused");
        }
        let mut win = good.to_vec();
        win[5] = "C:\\work";
        assert!(parse(&win).unwrap().is_ok());
    }

    fn window_args(folder: &str) -> VsCodeWindowArgs {
        VsCodeWindowArgs {
            relay_path: "/api/computers/node-a/ide/relay/v1".into(),
            server_url: "http://127.0.0.1:8740".into(),
            folder: folder.into(),
            ose_path: "/ide/ose/".into(),
            ticket: "tk-v1".into(),
            computer: "node-a".into(),
            project: "p".into(),
            end_with_app: false,
            any_port: false,
        }
    }

    /// SPEC FR-P8 (3), #1259: the `--vscode-window` helper forgets its own window when the user
    /// closes it, so a window closed after the app quit (no parent left to read the exit code)
    /// does not open again at the next start. Any other end keeps the entry.
    #[test]
    fn fr_p8_windows_the_helper_forgets_its_own_window_on_a_user_close() {
        use crate::app::open_windows::{load, record_in, WindowEntry, WindowKind, OPEN_WINDOWS_FILE};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OPEN_WINDOWS_FILE);
        let launch = vscode_launch();
        let mine = WindowEntry::of_vscode(&launch, 1);
        let other = WindowEntry { folder: "/work/other".into(), ..mine.clone() };
        record_in(&path, mine.clone()).unwrap();
        record_in(&path, other.clone()).unwrap();
        // The helper's key is the shell's entry's key, built from the arguments the shell gives it.
        let relay = relay_of_launch(&launch).unwrap();
        let (_, argv) = vscode_window_command(Path::new("ember-app"), "peer:abcd", &relay);
        let args = parse_vscode_window_args_with_ticket(std::iter::once("ember-app".to_owned()).chain(argv), relay.ticket.clone())
            .unwrap()
            .unwrap();
        assert_eq!(args.window_key(), mine.key());
        assert_eq!(args.window_key().kind, WindowKind::Vscode);

        forget_ended_window_in(&path, &args, WindowEnd::Ended).unwrap();
        assert_eq!(load(&path).windows.len(), 2, "a quit or the parent's end keeps the window");
        forget_ended_window_in(&path, &args, WindowEnd::ClosedByUser).unwrap();
        assert_eq!(load(&path).windows, vec![other], "a user close forgets only this window");
        // The launch path wires it: the helper forgets on its own end, before it exits.
        let src = include_str!("mod.rs");
        let helper = src.split("ide::run_vscode_window(&args, listener)").nth(1).unwrap();
        let before_exit = helper.split("std::process::exit(code)").next().unwrap();
        assert!(before_exit.contains("ide::forget_ended_window(&args, end);"), "{before_exit}");
        // The shell's waiter no longer forgets (the helper does, even after the shell quit).
        let waiter = include_str!("ide.rs").split("fn open_vscode_launch(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(!waiter.contains("open_windows::forget("), "{waiter}");
    }

    /// SPEC FR-L7, FR-W4c (1c), FR-W5b, INTENT D55: the window's first page is the manager's path
    /// on the gateway, with the folder, the manager's ticket and the gateway's token in the query.
    #[test]
    fn fr_l7_vscode_window_url_carries_the_manager_path_and_ticket() {
        let addr: std::net::SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let page = vscode_page_url(addr, "0123abcd", &window_args("/work/ember app"));
        assert_eq!(page, "http://127.0.0.1:41234/ide/ose/?folder=%2Fwork%2Fember%20app&dpx-ticket=tk-v1&egw=0123abcd");
        // A path without its trailing slash is the same page.
        let bare = VsCodeWindowArgs { ose_path: "/ide/ose".into(), ..window_args("/w") };
        assert!(vscode_page_url(addr, "t", &bare).starts_with("http://127.0.0.1:41234/ide/ose/?folder=%2Fw&"));
        // The gateway's 302 for `egw` keeps the manager's ticket and the folder.
        let target = page.strip_prefix("http://127.0.0.1:41234").unwrap();
        assert_eq!(
            crate::gateway::access(format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(), addr.port(), "0123abcd"),
            crate::gateway::Access::Redirect("/ide/ose/?folder=%2Fwork%2Fember%20app&dpx-ticket=tk-v1".into())
        );
        // The window title still comes from `?folder=` (`<folder> - Ember IDE`).
        assert!(page.contains("?folder=%2Fwork%2Fember%20app&"));
    }

    /// SPEC FR-L7, FR-W5b, INTENT D55: the helper opens `ember-ide-webview` on the window's first
    /// page (the window has one mode, the VS Code target), and strips the server credentials and tickets from the window's
    /// environment.
    #[test]
    fn fr_l7_helper_spawns_the_window_on_the_gateway_url() {
        let addr: std::net::SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let page = vscode_page_url(addr, "0123abcd", &window_args("/work/ember app"));
        let (prog, args, envs) = vscode_webview_command(Path::new("/opt/ember/ember-ide-webview"), &page);
        assert_eq!(prog, PathBuf::from("/opt/ember/ember-ide-webview"));
        assert_eq!(args, vec![WEBVIEW_EXIT_WITH_PARENT_FLAG]);
        assert_eq!(envs, vec![(IDE_WEBVIEW_URL_ENV, page.clone())]);
        assert!(!args.iter().any(|a| a.contains("/ide/relay/") || a.contains("--relay-path")));
        for name in ["EMBER_SERVER_TOKEN", VSCODE_WINDOW_TICKET_ENV] {
            assert!(CREDENTIAL_ENVS.contains(&name), "{name}");
        }
        // The helper itself never builds a webview: the browser engine is an optional dependency
        // that only the `ide-webview` feature (the `ember-ide-webview` binary) turns on, and that
        // feature is not a default one, so `ember-app` links none.
        let manifest = include_str!("../../Cargo.toml");
        for dep in ["wry", "tao"] {
            let line = manifest.lines().find(|l| l.starts_with(&format!("{dep} = "))).expect("declared");
            assert!(line.contains("optional = true"), "{line}");
        }
        let default = manifest.lines().find(|l| l.starts_with("default = ")).expect("the default features");
        assert!(!default.contains("ide-webview"), "ide-webview is not a default feature: {default}");
        assert!(manifest.contains("required-features = [\"ide-webview\"]"));
    }

    /// SPEC FR-W5b (#1128): the window ends with its helper. The helper asks the window to exit
    /// on stdin end of file, spawns it through `run_window_child`, and that gives the child a pipe
    /// on stdin (not the helper's inherited stdin, not null, which would read end of file at once).
    #[test]
    fn fr_w5b_window_ends_with_its_helper_through_a_stdin_pipe() {
        assert_eq!(WEBVIEW_EXIT_WITH_PARENT_FLAG, "--exit-on-stdin-eof");
        let cli = include_str!("../ide_webview/cli.rs");
        assert!(cli.contains("pub const EXIT_ON_STDIN_EOF_FLAG: &str = \"--exit-on-stdin-eof\";"));
        let src = include_str!("ide.rs");
        let run = src.split("pub fn run_vscode_window(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(run.contains("run_window_child(&mut cmd,"));
        assert!(!run.contains(".status()") && !run.contains("Stdio::"));
        let child = src.split("pub fn run_window_child(").nth(1).unwrap().split("\n}\n").next().unwrap();
        // The write end is taken out before the wait and dropped after it.
        let take = child.find("child.stdin.take()").unwrap();
        let wait = child.find("child.wait()").unwrap();
        let drop_at = child.find("drop(parent_pipe)").unwrap();
        assert!(child.contains("Stdio::piped()") && take < wait && wait < drop_at);
    }

    /// SPEC FR-P8 (3), #1579: the window crate reads the lines the helper writes.
    #[cfg(unix)]
    #[test]
    fn fr_p8_windows_the_helpers_messages_reach_the_child() {
        let mut child = Command::new("sh");
        child.args(["-c", "read a; read b; test \"$a $b\" = 'show app-ended'"]);
        let status = run_window_child(&mut child, |pipe| {
            pipe.send(WindowMessage::Show).unwrap();
            pipe.send(WindowMessage::AppEnded).unwrap();
        });
        assert!(status.unwrap().success());
    }

    /// SPEC FR-W5b (#1128): a real child spawned by `run_window_child` has a pipe on stdin
    /// (`test -p` passes only for a FIFO), and the pipe stays open while the child runs: a
    /// background `cat` reading the child's stdin (through fd 3, because a background job's own
    /// stdin is /dev/null in a non-interactive shell) is still alive after a pause, which it would
    /// not be had it read end of file.
    #[cfg(unix)]
    #[test]
    fn fr_w5b_run_window_child_pipes_stdin_and_holds_it_open() {
        let mut piped = Command::new("sh");
        piped.args(["-c", "test -p /dev/stdin"]);
        assert!(run_window_child(&mut piped, |_| {}).unwrap().success(), "stdin is not a pipe");
        let mut held = Command::new("sh");
        held.args(["-c", "exec 3<&0; cat <&3 >/dev/null & pid=$!; sleep 1; kill -0 $pid && kill $pid"]);
        assert!(run_window_child(&mut held, |_| {}).unwrap().success(), "the helper closed the pipe before the child exited");
    }

    /// SPEC FR-L7, INTENT D55 (#1064): the window's first page carries the manager's ticket
    /// (`dpx-ticket`) and the gateway's token (`egw`), so the helper hands it to `ember-ide-webview`
    /// in `EMBER_IDE_WEBVIEW_URL` and keeps argv free of both.
    #[test]
    fn fr_l7_helper_spawns_the_window_with_the_url_in_the_environment() {
        let addr: std::net::SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let page = vscode_page_url(addr, "0123abcd", &window_args("/work/repo"));
        assert!(page.contains("dpx-ticket=tk-v1") && page.contains("egw=0123abcd"));
        let (_, args, envs) = vscode_webview_command(Path::new("/opt/ember/ember-ide-webview"), &page);
        for a in &args {
            assert!(!a.contains("dpx-ticket") && !a.contains("egw") && !a.contains("tk-v1") && !a.contains("0123abcd"), "{a}");
        }
        assert_eq!(IDE_WEBVIEW_URL_ENV, "EMBER_IDE_WEBVIEW_URL");
        assert_eq!(envs.iter().find(|(n, _)| *n == IDE_WEBVIEW_URL_ENV).map(|(_, v)| v.as_str()), Some(page.as_str()));
        // The spawn sets them: `run_vscode_window` applies every pair to the child.
        let src = include_str!("ide.rs");
        let run = src.split("pub fn run_vscode_window(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(run.contains("let (program, argv, envs) = vscode_webview_command(") && run.contains("cmd.env(name, value)"));
        // The window crate reads the same name.
        let cli = include_str!("../ide_webview/cli.rs");
        assert!(cli.contains("pub const URL_ENV: &str = \"EMBER_IDE_WEBVIEW_URL\";"));
    }

    /// SPEC FR-L7 (VS Code target), FR-W4c (1b), #1184: picking VS Code always starts the
    /// launch on the server, whatever the listing's target carries (a relay launch or a `url` of
    /// an older server is not opened), and the launch it answers opens in the helper.
    #[test]
    fn fr_l7_vscode_target_always_starts_the_launch() {
        let t: IdeTarget = serde_json::from_value(serde_json::json!({
            "kind": "vscode", "available": true,
            "url": "http://h:8890/?folder=%2Fw",
            "launch": {
                "session": "s", "project": "p", "computer": "node-a", "computer_name": "studio",
                "folder": "/work/repo", "server_url": "http://127.0.0.1:8740",
                "ose": { "relay": "/api/computers/node-a/ide/relay/l1", "path": "/ide/ose/", "ticket": "tk-l1" }
            }
        }))
        .unwrap();
        assert_eq!(plan(IdeKind::VsCode, Some(&t)), IdeAction::StartVsCode);
        let mut unavailable = t.clone();
        unavailable.available = false;
        assert_eq!(plan(IdeKind::VsCode, Some(&unavailable)), IdeAction::StartVsCode);
        // The Ember target's launch is the editor's, not the VS Code window's.
        let mut ember = t.clone();
        ember.kind = "ember".into();
        assert_eq!(plan(IdeKind::Ember, Some(&ember)), IdeAction::OpenEmberEditor);

        // The on-pick launch opens in the helper, with the relay path in argv and no credential.
        let relay = v1_relay();
        let mut captured: Spawned = None;
        open_ide_relay_with(
            Some("/custom/ember-ide-webview"),
            Some(Path::new("/opt/ember/ember-app")),
            None,
            &relay.server_url,
            &relay,
            |prog, args, envs| {
                captured = Some((prog.to_path_buf(), args.to_vec(), envs.to_vec()));
                Ok(())
            },
        )
        .expect("spawn");
        let (prog, args, envs) = captured.unwrap();
        assert_eq!(prog, PathBuf::from("/opt/ember/ember-app"));
        assert_eq!(args[0], VSCODE_WINDOW_ARG);
        assert!(args.windows(2).any(|w| w == ["--relay-path", relay.relay.as_str()]));
        assert_eq!(envs, vec![(VSCODE_WINDOW_TICKET_ENV, relay.ticket.clone())]);
        assert!(!args.iter().any(|a| a.contains(relay.ticket.as_str())), "no credential is ever in argv");
    }

    #[test]
    fn fr_l7_ide_webview_binary_resolution() {
        let base = std::env::temp_dir().join(format!(
            "ember-ide-webview-resolve-{}",
            std::process::id()
        ));
        let sibling_dir = base.join("sibling");
        let path_dir = base.join("path_bin");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sibling_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        let sibling_bin = sibling_dir.join(IDE_WEBVIEW_BIN_NAME);
        let path_bin = path_dir.join(IDE_WEBVIEW_BIN_NAME);
        std::fs::write(&sibling_bin, b"stub").unwrap();
        std::fs::write(&path_bin, b"stub").unwrap();

        let fake_exe = sibling_dir.join("ember-app");
        let path_os = std::env::join_paths([&path_dir]).unwrap();

        // 1. Environment override wins over sibling and PATH.
        assert_eq!(
            resolve_ide_webview_bin(
                Some("/custom/ember-ide-webview"),
                Some(&fake_exe),
                Some(path_os.as_os_str()),
            ),
            Some(PathBuf::from("/custom/ember-ide-webview"))
        );

        // 2. Sibling next to current_exe wins over PATH.
        assert_eq!(
            resolve_ide_webview_bin(None, Some(&fake_exe), Some(path_os.as_os_str())),
            Some(sibling_bin.clone())
        );

        // 3. PATH lookup finds the binary when no sibling exists.
        let other_exe = base.join("other/ember-app");
        assert_eq!(
            resolve_ide_webview_bin(None, Some(&other_exe), Some(path_os.as_os_str())),
            Some(path_bin)
        );

        // 4. Returns None when nothing matches.
        assert_eq!(resolve_ide_webview_bin(None, Some(&other_exe), None), None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fr_l7_open_ide_relay_errors_without_browser_fallback_when_missing() {
        let missing_exe = Path::new("/nonexistent/ember-dir/ember-app");
        let mut spawn_called = false;
        let err = open_ide_relay_with(
            None,
            Some(missing_exe),
            None,
            "http://127.0.0.1:8740",
            &v1_relay(),
            |_, _, _| {
                spawn_called = true;
                Ok(())
            },
        )
        .expect_err("missing window binary must return an error instead of falling back");
        assert!(!spawn_called, "the helper must never be spawned when the window binary is missing");
        assert!(err.contains(IDE_WEBVIEW_BIN_NAME), "error should name {IDE_WEBVIEW_BIN_NAME}, got: {err}");
        assert!(err.contains(IDE_WEBVIEW_BIN_ENV), "error should mention {IDE_WEBVIEW_BIN_ENV}, got: {err}");
        assert!(err.contains("ember-dir"), "error should include searched sibling directory, got: {err}");
    }

    /// SPEC FR-E10 (#32), FR-W4c (1c), #1184: the editor window's fallback asks the server for
    /// the session's VS Code launch; a listing's relay launch or `url` is never carried to the
    /// editor.
    #[test]
    fn fr_e10_fallback_asks_for_the_sessions_launch() {
        let start = EditorTarget { session: "s1".into(), vscode: true, ..Default::default() };
        assert_eq!(VsCodeFallback::for_editor(&start), Some(VsCodeFallback::Start { session: "s1".into() }));
        assert_eq!(VsCodeFallback::for_editor(&EditorTarget::default()), None);
        let blank = EditorTarget { session: "  ".into(), vscode: true, ..Default::default() };
        assert_eq!(VsCodeFallback::for_editor(&blank), None);
        // A session with no VS Code target offers no button.
        let no_vscode = EditorTarget { session: "s1".into(), vscode: false, ..Default::default() };
        assert_eq!(VsCodeFallback::for_editor(&no_vscode), None);

        // A listing's target, whatever it carries, gives the on-pick launch.
        let t: IdeTarget = serde_json::from_value(serde_json::json!({
            "kind": "vscode", "url": "http://h:8890/",
            "launch": { "session": "s", "project": "p", "folder": "/w",
                "ose": { "relay": "/api/computers/c/ide/relay/v1", "path": "/ide/ose/", "ticket": "tk-v1" } }
        }))
        .unwrap();
        assert_eq!(VsCodeFallback::of_target(Some(&t), "s1"), Some(VsCodeFallback::Start { session: "s1".into() }));
        assert_eq!(VsCodeFallback::of_target(None, "s1"), None);
        // The removed variables are not read or set any more.
        let source = include_str!("ide.rs");
        for gone in ["EMBER_EDITOR_VSCODE_RELAY", "EMBER_EDITOR_VSCODE_PATH", "EMBER_EDITOR_VSCODE_TICKET", "EMBER_EDITOR_VSCODE_FOLDER"] {
            assert_eq!(source.matches(gone).count(), 1, "{gone} appears only in this list");
        }
    }
}

#[cfg(test)]
mod editor_connection_tests {
    use super::*;

    /// `ose` is `(endpoint, ticket)`; the path is the manager's when there is a ticket.
    fn launch(ose: Option<(&str, &str)>) -> Result<IdeLaunch, String> {
        launch_with_relay(ose, None)
    }

    fn launch_with_relay(ose: Option<(&str, &str)>, relay: Option<&str>) -> Result<IdeLaunch, String> {
        Ok(IdeLaunch {
            session: "s".into(),
            project: "p".into(),
            folder: "/w".into(),
            computer: crate::core::api::IdeComputer { name: "c".into(), local: true, computer_name: None },
            default_ide: EditorDefaultIde::Ember,
            targets: vec![IdeTarget {
                kind: "ember".into(),
                available: true,
                url: None,
                command: None,
                launch: Some(crate::core::wire::EmberLaunch {
                    session: "s".into(),
                    project: "p".into(),
                    computer: "c".into(),
                    folder: "/w".into(),
                    server_url: Some("http://srv:7".into()),
                    ose: ose.map(|(e, t)| crate::core::wire::EmberOseConnection {
                        endpoint: e.into(),
                        relay: relay.map(str::to_owned),
                        path: if t.is_empty() { String::new() } else { "/ide/ose/".into() },
                        ticket: t.into(),
                        ose_commit: None,
                    }),
                }),
                reason: None,
            }],
        })
    }

    /// SPEC FR-E10 (#32), FR-W4c, INTENT D55: the editor connection carries the VS Code target,
    /// which the window offers on a fallback: the session whose launch the button asks for,
    /// whatever the listing's target carries (#1184).
    #[test]
    fn fr_e10_editor_connection_carries_the_vscode_target() {
        let relay_target = |available: bool| -> IdeTarget {
            serde_json::from_value(serde_json::json!({
                "kind": "vscode", "available": available,
                "launch": {
                    "session": "s", "project": "p", "computer": "c", "folder": "/w",
                    "server_url": "http://srv:7",
                    "ose": { "relay": "/api/computers/c/ide/relay/v1", "path": "/ide/ose/", "ticket": "tk-v1" }
                }
            }))
            .unwrap()
        };
        let mut l = launch(Some(("http://127.0.0.1:9000/", "tok"))).unwrap();
        assert_eq!(editor_connection(Some(&Ok(l.clone()))).vscode, None);
        // A relay launch in the listing is not carried: the button asks for the session's launch.
        l.targets.push(relay_target(true));
        assert_eq!(editor_connection(Some(&Ok(l.clone()))).vscode, Some(VsCodeFallback::Start { session: "s".into() }));
        // VS Code is always offered (FR-W4c (1b)): `available` is not read.
        l.targets.pop();
        l.targets.push(relay_target(false));
        assert!(matches!(editor_connection(Some(&Ok(l.clone()))).vscode, Some(VsCodeFallback::Start { .. })));

        // The current server lists `{kind: "vscode"}` alone: the button asks for the session's launch.
        l.targets.pop();
        l.targets.push(serde_json::from_value(serde_json::json!({ "kind": "vscode" })).unwrap());
        assert_eq!(editor_connection(Some(&Ok(l.clone()))).vscode, Some(VsCodeFallback::Start { session: "s".into() }));

        // A target with a `url` and no relay launch never opens the url (the IDE window has no URL
        // mode, #1184): the button asks for the session's launch.
        l.targets.pop();
        l.targets.push(IdeTarget {
            kind: "vscode".into(),
            available: true,
            url: Some("http://c:8890/?folder=%2Fw".into()),
            command: None,
            launch: None,
            reason: None,
        });
        assert_eq!(editor_connection(Some(&Ok(l))).vscode, Some(VsCodeFallback::Start { session: "s".into() }));
    }

    #[test]
    fn fr_l31_editor_connection_strips_scheme_and_carries_the_ticket() {
        let c = editor_connection(Some(&launch(Some(("http://127.0.0.1:9000/", "tok")))));
        assert_eq!(c.endpoint.as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(c.ticket.as_deref(), Some("tok"));
        assert!(!format!("{c:?}").contains("tok\""), "{c:?}");
        assert_eq!((c.project.as_str(), c.folder.as_str()), ("p", "/w"));
        assert_eq!(c.computer.as_deref(), Some("c"));
        assert_eq!(c.server_url.as_deref(), Some("http://srv:7"));
    }

    #[test]
    fn fr_n9_editor_connection_carries_the_relay_path() {
        let relay = "/api/computers/local/ide/relay/abc";
        let c = editor_connection(Some(&launch_with_relay(Some(("", "tk")), Some(relay))));
        assert_eq!(c.relay.as_deref(), Some(relay));
        assert_eq!(c.endpoint, None, "the server's launch has no endpoint");
        assert_eq!(c.ose_path.as_deref(), Some("/ide/ose/"));
        assert_eq!(c.ticket.as_deref(), Some("tk"));
        // A launch with no relay, or an empty one, is no relay.
        assert_eq!(editor_connection(Some(&launch(Some(("http://127.0.0.1:9000/", "t"))))).relay, None);
        let empty = editor_connection(Some(&launch_with_relay(Some(("http://127.0.0.1:9000/", "t")), Some(""))));
        assert_eq!(empty.relay, None);
    }

    #[test]
    fn fr_l31_editor_connection_never_uses_the_display_name_as_the_computer_id() {
        let mut l = launch(None).unwrap();
        l.targets[0].launch.as_mut().unwrap().computer = String::new();
        l.computer.name = "이 컴퓨터".into();
        let c = editor_connection(Some(&Ok(l)));
        assert_eq!(c.computer, None, "the terminal relay path takes an id; a display name asks for a computer that does not exist");
    }

    #[test]
    fn fr_l31_editor_connection_without_ose_has_no_endpoint() {
        let c = editor_connection(Some(&launch(None)));
        assert_eq!(c.endpoint, None);
        assert_eq!(editor_connection(None), EditorConnection::default());
    }

    /// SPEC FR-W4c (1), INTENT D55: the Ember target's launch carries the relay, the manager's
    /// path and the ticket, and the editor connection takes them as they are.
    #[test]
    fn fr_l7_fr_l31_fr_w4_decodes_editor_connection() {
        let ide: IdeLaunch = serde_json::from_value(serde_json::json!({
            "session": "s", "project": "p", "folder": "/w",
            "computer": { "name": "local", "local": true },
            "targets": [{ "kind": "ember", "available": true, "launch": {
                "session": "s", "project": "p", "computer": "local", "folder": "/w",
                "server_url": "http://localhost:8740",
                "ose": { "relay": "/api/computers/local/ide/relay/l1", "path": "/ide/ose/", "ticket": "secret" }
            }}],
            "default_ide": "ember"
        }))
        .unwrap();
        let connection = ide.target("ember").unwrap().launch.as_ref().unwrap().ose.as_ref().unwrap();
        assert_eq!(connection.endpoint, "");
        assert_eq!((connection.path.as_str(), connection.ticket.as_str()), ("/ide/ose/", "secret"));
        let c = editor_connection(Some(&Ok(ide)));
        assert_eq!(c.relay.as_deref(), Some("/api/computers/local/ide/relay/l1"));
        assert_eq!((c.ose_path.as_deref(), c.ticket.as_deref(), c.endpoint.as_deref()), (Some("/ide/ose/"), Some("secret"), None));
    }

    /// SPEC FR-W7b: the listing's `default_ide` is the IDE the chooser names; no listing, or a
    /// failed one, has none.
    #[test]
    fn fr_w7b_the_listings_default_ide_is_the_choosers_kind() {
        let mut l = launch(None).unwrap();
        for (d, k) in [
            (EditorDefaultIde::Ember, IdeKind::Ember),
            (EditorDefaultIde::Vscode, IdeKind::VsCode),
            (EditorDefaultIde::Gateway, IdeKind::Gateway),
        ] {
            l.default_ide = d;
            assert_eq!(effective_default_ide(Some(&Ok(l.clone()))), Some(k));
        }
        assert_eq!(effective_default_ide(None), None);
        assert_eq!(effective_default_ide(Some(&Err("down".into()))), None);
    }
}
