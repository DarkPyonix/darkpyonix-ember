//! The main-server endpoints `ember-client` does not wrap yet: accounts (FR-U1/U2), computers
//! and a session's current computer (FR-X3), "Open IDE" targets (FR-L7), and session creation
//! with an account. Projects and computer assignment (FR-L4), session metadata, search and
//! export (FR-L9, FR-S4) go through `ember_client` (`Client::patch_session`,
//! `Client::assign_computer`, `Client::search`, `Api::export_session`). Shapes mirror `ember-units/ember-server/src/{accounts,computers}/api.rs` and
//! `ember-units/ember-server/src/api/ide.rs`, decoded tolerantly (unknown fields ignored, optional ones
//! defaulted) like `crate::core::wire`.
//!
//! TODO(ember-client): move these into `crate::core::api` once the client crate grows them;
//! the UI only depends on the types here.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::core::wire::SessionRecord;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("server answered {status}: {message}")]
    Status { status: u16, message: String },
    /// The server answered 401: the token is missing or wrong (FR-S11). Not retried.
    #[error("authentication failed: the server refused the token ({0})")]
    Unauthorized(String),
    /// The HTTP client could not be built (for example the TLS backend failed to initialise),
    /// the call could not be made over the transport (FR-N9), or the answer did not decode.
    /// The screens read it as "could not reach the server".
    #[error("server client failed: {0}")]
    Client(String),
}

impl ServerError {
    /// True for 403 `owner_required` (FR-S12, #842): the route needs the owner key and none
    /// live was sent. [`status_error`] keeps the code at the start of the message.
    pub fn is_owner_required(&self) -> bool {
        matches!(self, ServerError::Status { status: 403, message } if message.starts_with(OWNER_REQUIRED))
    }
}

/// The server's code for a missing owner key, kept at the start of a 403's message.
const OWNER_REQUIRED: &str = "owner_required";

pub type ServerResult<T> = Result<T, ServerError>;

/// `GET /api/accounts` entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Account {
    pub id: String,
    /// Agent kind, kebab-case (`claude-code`, `codex`, …).
    pub agent: String,
    pub label: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub limited: bool,
    /// The usage the agent last reported for the account, while its window has not reset
    /// (FR-L20d); `None` without a report.
    #[serde(default)]
    pub used_percent_now: Option<u8>,
}

/// The login commands the server returns with an account (`login_instructions`). The command
/// names the account's config directory, so it is shown to the owner and never logged.
#[derive(Clone, PartialEq, Default, Deserialize)]
pub struct Login {
    #[serde(default)]
    pub login: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub note: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").finish_non_exhaustive()
    }
}

/// `POST /api/accounts` and `POST /api/accounts/{id}/check` answer: the account and its login.
/// [`Account`] itself is decoded unchanged.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccountWithLogin {
    #[serde(flatten)]
    pub account: Account,
    #[serde(default)]
    pub login: Login,
}

/// The weekly per-app cap of a ChatGPT account (FR-U4). OpenAI reports no figure, so `known`
/// is false and the view points at where the user sets it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WeeklyCap {
    #[serde(default)]
    pub known: bool,
    #[serde(default)]
    pub manage_url: String,
    #[serde(default)]
    pub note: String,
}

/// `GET /api/chatgpt/accounts` entry (FR-U4); token material never reaches clients.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChatGptAccount {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub email: Option<String>,
    /// `signed_in` | `signed_out` | `not_eligible`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub limited: bool,
    #[serde(default)]
    pub limited_until: Option<i64>,
    #[serde(default)]
    pub limit_reason: Option<String>,
    #[serde(default)]
    pub tokens_today: u64,
    #[serde(default)]
    pub weekly_cap: Option<WeeklyCap>,
}

/// `GET /api/computers` entry (`ComputerStatus`, flattened `ComputerView`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerStatus {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub local: bool,
    /// The node's transport peer id (hex); `None` for a computer registered by plain HTTP and
    /// for the server's own computer.
    #[serde(default)]
    pub peer: Option<String>,
    /// `None` when not probed.
    #[serde(default)]
    pub reachable: Option<bool>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Where a computer's own ports are reached, as the server reports it (FR-L18, #519).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComputerAddress {
    /// Registered by URL: the host of its node URL.
    Host {
        #[serde(default)]
        host: String,
    },
    /// Registered by peer only: it has no host.
    Peer,
    /// The server's own computer: its host is the host of the app's server address.
    Server,
    /// An older server (no `address`), a kind this app does not know, or a lost record.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub local: bool,
    /// The node URL without credentials; empty for the server's own computer and for a
    /// peer-addressed computer.
    #[serde(default)]
    pub url: String,
    /// The node's transport peer id (hex), for a computer reached over the transport.
    #[serde(default)]
    pub peer: Option<String>,
    #[serde(default)]
    pub address: ComputerAddress,
}

/// `GET /api/sessions/{id}/computer`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CurrentComputer {
    pub session_id: String,
    pub computer: ComputerView,
    #[serde(default)]
    pub implicit: bool,
    #[serde(default)]
    pub notice_pending: bool,
    /// The computer designated for the session (FR-X3), read-only.
    #[serde(default)]
    pub designated_computer_id: Option<String>,
}

/// `PUT /api/sessions/{id}/computer` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SwitchOutcome {
    pub session_id: String,
    pub computer: ComputerView,
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub notice: Option<String>,
}

/// One "Open IDE" target (`ember-units/ember-server/src/api/ide.rs` `Target`).
///
/// The VS Code target comes as `{kind: "vscode"}` with no `available`, no `reason` and no launch
/// (SPEC `FR-W4c` (1b), INTENT D55): VS Code is always offered, its OSE starts when it is picked
/// ([`ServerApi::ide_vscode`]), and a failure shows only as that call's error. A target without
/// `available` therefore reads as available.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IdeTarget {
    /// `ember`, `vscode` or `gateway`.
    pub kind: String,
    #[serde(default = "available_when_absent")]
    pub available: bool,
    #[serde(default)]
    pub url: Option<String>,
    /// argv that opens `url` on the target computer (Gateway), for ember node to run there.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    #[serde(default)]
    pub launch: Option<crate::core::wire::EmberLaunch>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `available` of a target that leaves it out: the VS Code target always does (`FR-W4c` (1b)).
fn available_when_absent() -> bool {
    true
}

/// `POST /api/sessions/{id}/ide/vscode` (SPEC `FR-W4c` (1c), INTENT D55): the VS Code target's
/// launch, made when VS Code is picked. No `url`, no `endpoint`, no connection token: the relay
/// reaches the DarkPyonix manager, which serves the editor server under `ose.path` and
/// authorises requests by `ose.ticket`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VsCodeLaunch {
    pub session: String,
    pub project: String,
    /// The computer's registry id.
    pub computer: String,
    #[serde(default)]
    pub computer_name: Option<String>,
    /// The absolute folder the workbench opens.
    pub folder: String,
    /// The server's base URL; empty or absent means the app's own server.
    #[serde(default)]
    pub server_url: Option<String>,
    pub ose: VsCodeOse,
}

/// The relay of a [`VsCodeLaunch`]: the route, the manager's path and its ticket.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct VsCodeOse {
    /// `/api/computers/{id}/ide/relay/{launch_id}`.
    pub relay: String,
    /// The editor server's base path at the manager (`/ide/ose/`).
    pub path: String,
    /// The manager's ticket: `?dpx-ticket=` on the window's first page. A credential.
    pub ticket: String,
    #[serde(default)]
    pub ose_commit: Option<String>,
}

impl std::fmt::Debug for VsCodeOse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VsCodeOse")
            .field("relay", &self.relay)
            .field("path", &self.path)
            .field("ticket", &"[REDACTED]")
            .field("ose_commit", &self.ose_commit)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IdeComputer {
    pub name: String,
    #[serde(default)]
    pub local: bool,
    /// The registered computer's display name beside its id `name`, when the server routes the
    /// IDE through its computer registry (`server/src/api/ide.rs` `computer_name`).
    #[serde(default)]
    pub computer_name: Option<String>,
}

/// `GET /api/sessions/{id}/ide`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IdeLaunch {
    pub session: String,
    pub project: String,
    pub folder: String,
    pub computer: IdeComputer,
    pub targets: Vec<IdeTarget>,
    /// The effective `default_ide` of the listing's computer (`ember`, `vscode` or `gateway`,
    /// FR-W7b, INTENT D56): the server's editor settings unless that node overrides it. An older
    /// server sends none.
    #[serde(default)]
    pub default_ide: Option<String>,
}

impl IdeLaunch {
    pub fn target(&self, kind: &str) -> Option<&IdeTarget> {
        self.targets.iter().find(|t| t.kind == kind)
    }

    /// [`IdeLaunch::default_ide`] as an IDE this app knows; `None` when absent or unknown.
    pub fn default_ide_kind(&self) -> Option<crate::app::ide::IdeKind> {
        self.default_ide.as_deref().and_then(crate::app::ide::IdeKind::from_key)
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
            endpoint: ose.map(|o| host_port(&o.endpoint)).filter(|e| !e.is_empty()),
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
            vscode: crate::app::ide::VsCodeFallback::of_target(l.target("vscode"), &l.session),
        }
    }
}

/// The editor window's connection data (`endpoint` is `host:port`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EditorConnection {
    pub project: String,
    pub folder: String,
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
    /// does not support (SPEC FR-E10, #32): its relay launch (FR-W4c, INTENT D55), else an old
    /// server's `url`.
    pub vscode: Option<crate::app::ide::VsCodeFallback>,
}

impl std::fmt::Debug for EditorConnection {
    // The ticket authorises the editor connection, so it never reaches logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorConnection")
            .field("project", &self.project)
            .field("folder", &self.folder)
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

/// `http://127.0.0.1:9000/` becomes `127.0.0.1:9000`; a bare `host:port` is kept.
pub fn host_port(endpoint: &str) -> String {
    let rest = endpoint.split_once("://").map_or(endpoint, |(_, r)| r);
    rest.trim_end_matches('/').to_string()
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
            computer: IdeComputer { name: "c".into(), local: true, computer_name: None },
            default_ide: None,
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
        use crate::app::ide::VsCodeFallback;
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
        assert_eq!(IdeLaunch::editor_connection(Some(&Ok(l.clone()))).vscode, None);
        // A relay launch in the listing is not carried: the button asks for the session's launch.
        l.targets.push(relay_target(true));
        assert_eq!(
            IdeLaunch::editor_connection(Some(&Ok(l.clone()))).vscode,
            Some(VsCodeFallback::Start { session: "s".into() })
        );
        // VS Code is always offered (FR-W4c (1b)): `available` is not read.
        l.targets.pop();
        l.targets.push(relay_target(false));
        assert!(matches!(IdeLaunch::editor_connection(Some(&Ok(l.clone()))).vscode, Some(VsCodeFallback::Start { .. })));

        // The current server lists `{kind: "vscode"}` alone: the button asks for the session's launch.
        l.targets.pop();
        l.targets.push(serde_json::from_value(serde_json::json!({ "kind": "vscode" })).unwrap());
        assert_eq!(
            IdeLaunch::editor_connection(Some(&Ok(l.clone()))).vscode,
            Some(VsCodeFallback::Start { session: "s".into() })
        );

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
        assert_eq!(
            IdeLaunch::editor_connection(Some(&Ok(l))).vscode,
            Some(VsCodeFallback::Start { session: "s".into() })
        );
    }

    #[test]
    fn fr_l31_editor_connection_strips_scheme_and_carries_the_ticket() {
        let c = IdeLaunch::editor_connection(Some(&launch(Some(("http://127.0.0.1:9000/", "tok")))));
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
        let c = IdeLaunch::editor_connection(Some(&launch_with_relay(Some(("", "tk")), Some(relay))));
        assert_eq!(c.relay.as_deref(), Some(relay));
        assert_eq!(c.endpoint, None, "the server's launch has no endpoint");
        assert_eq!(c.ose_path.as_deref(), Some("/ide/ose/"));
        assert_eq!(c.ticket.as_deref(), Some("tk"));
        // An older server sends no relay; an empty one is no relay either.
        assert_eq!(IdeLaunch::editor_connection(Some(&launch(Some(("http://127.0.0.1:9000/", "t"))))).relay, None);
        let empty = IdeLaunch::editor_connection(Some(&launch_with_relay(Some(("http://127.0.0.1:9000/", "t")), Some(""))));
        assert_eq!(empty.relay, None);
    }

    #[test]
    fn fr_l31_editor_connection_never_uses_the_display_name_as_the_computer_id() {
        let mut l = launch(None).unwrap();
        l.targets[0].launch.as_mut().unwrap().computer = String::new();
        l.computer.name = "이 컴퓨터".into();
        let c = IdeLaunch::editor_connection(Some(&Ok(l)));
        assert_eq!(c.computer, None, "the terminal relay path takes an id; a display name asks for a computer that does not exist");
    }

    #[test]
    fn fr_l31_editor_connection_without_ose_has_no_endpoint() {
        let c = IdeLaunch::editor_connection(Some(&launch(None)));
        assert_eq!(c.endpoint, None);
        assert_eq!(IdeLaunch::editor_connection(None), EditorConnection::default());
        assert_eq!(host_port("host:1"), "host:1");
    }
}

/// `GET /api/agents/defaults` and `PUT /api/agents/defaults`: global new-member defaults (`새 팀원 기본값`, FR-L20, #481, #670).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDefaults {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

/// `GET /api/agents/settings` response (FR-L20, FR-S8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AgentSettingsResponse {
    #[serde(default)]
    pub settings: std::collections::HashMap<String, AgentHarnessSettings>,
}

/// Per-harness settings in `GET /api/agents/settings` and the `PUT` answer (FR-L20, FR-L20c,
/// FR-S8); `None` is unset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AgentHarnessSettings {
    #[serde(default)]
    pub mem_limit_mb: Option<u64>,
    #[serde(default)]
    pub shim: Option<bool>,
    #[serde(default)]
    pub sandbox: Option<bool>,
    #[serde(default)]
    pub default_profile: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

/// One model of `GET /api/agents/models` (FR-L20e).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AgentModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
}

/// One agent of `GET /api/agents/models` (FR-L20e).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AgentModels {
    pub agent: String,
    #[serde(default)]
    pub models: Vec<AgentModelInfo>,
    #[serde(default)]
    pub modes: Vec<String>,
    /// Why the list is empty when the server could not read it.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct AgentModelsResponse {
    #[serde(default)]
    agents: Vec<AgentModels>,
}

/// A profile of `GET /api/agents/profiles` (FR-L17, FR-L20d). The `PUT` body is the same without
/// `id`. `mode` is `fixed` or `auto`, `policy` `order` or `most_left`, `on_fail`
/// `next_account`, `wait` or `stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProfile {
    #[serde(default, skip_serializing)]
    pub id: String,
    pub name: String,
    pub harness: String,
    pub mode: String,
    pub accounts: Vec<String>,
    pub threshold: u32,
    pub policy: String,
    pub on_fail: String,
    pub proxy: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct ProfilesResponse {
    #[serde(default)]
    profiles: Vec<ServerProfile>,
}

/// `POST /api/sessions` body, including the account (FR-U2) that
/// `crate::core::wire::NewSession` does not have yet.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CreateSession {
    pub project: String,
    pub agent: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 지식 or 에이전트 (FR-S19); the server refuses a conversation without one.
    pub chat_mode: crate::core::wire::ChatMode,
    /// An agent made from a 지식 conversation (FR-S19 (3)); the session gets that conversation
    /// as reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_profile: Option<String>,
    /// `None` lets the server's router choose (FR-U3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The permission mode (`ask`, `edits`, `plan`, `bypass`, FR-L16a); the server acts on it.
    /// `None` takes the agent's stored mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The effort (`Low`, `Medium`, `High`, FR-L16a), only for an agent that takes one; `None`
    /// takes the agent's stored effort.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// An agent made from a 지식 conversation (server `knowledge_agents::KnowledgeAgent`, FR-S19 (3)).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnowledgeAgent {
    pub id: String,
    pub project: String,
    /// The 지식 conversation it was made from.
    pub source_session: String,
    pub name: String,
    pub instructions: String,
    /// The harness its sessions run on.
    pub harness: String,
    /// The title of the 지식 conversation it was made from.
    #[serde(default)]
    pub source_title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct KnowledgeAgentsResponse {
    #[serde(default)]
    agents: Vec<KnowledgeAgent>,
}

#[derive(Debug, Clone)]
pub struct ServerApi {
    http: reqwest::Client,
    base: String,
    /// The claimed owner key as the `X-Ember-Owner` value (FR-S12, #842), sent on owner routes
    /// only. In memory only, marked sensitive (`Debug` prints `Sensitive`), shared by clones;
    /// set and cleared by the app's claim ([`crate::app::owner_claim`]).
    owner: std::sync::Arc<std::sync::RwLock<Option<reqwest::header::HeaderValue>>>,
    /// The server over the transport (FR-N9): every call goes through this `Api`
    /// (`Api::raw_request`) instead of `http`. `None`: plain HTTP to `base`.
    peer: Option<crate::core::api::Api>,
    /// The `Authorization` header for plain HTTP, added per request so a token read again after
    /// a 401 (a rotated `server-token`, FR-S9, #369, #1048) reaches every clone. Marked
    /// sensitive: `Debug` never prints the token.
    auth: std::sync::Arc<std::sync::RwLock<Option<reqwest::header::HeaderMap>>>,
    /// Where the token is read again after a 401; `None` for a token given by the caller.
    reload: Option<TokenReload>,
}

/// Reads the server token again (FR-S11 lookup order); shared by clones.
#[derive(Clone)]
struct TokenReload(std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>);

impl std::fmt::Debug for TokenReload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenReload")
    }
}

impl ServerApi {
    /// Reads the server token once from the environment (FR-S11, `crate::core::token`).
    /// Fails when the HTTP client cannot be built.
    /// After a 401 the token is read again the same way, once, and the call is retried when it
    /// changed (#369, #1048).
    pub fn new(base_url: &str) -> ServerResult<ServerApi> {
        Self::with_token_source(base_url, crate::core::token::server_token_from_env)
    }

    /// Like [`ServerApi::new`] with the token read by `read`, now and again after a 401. A server
    /// that is not local gets no token and `read` is never called (FR-S11).
    pub fn with_token_source(
        base_url: &str,
        read: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> ServerResult<ServerApi> {
        let allowed = crate::core::token::token_allowed_for(base_url);
        let token = if allowed { read() } else { None };
        let mut api = ServerApi::with_token(base_url, token)?;
        if allowed {
            api.reload = Some(TokenReload(std::sync::Arc::new(read)));
        }
        Ok(api)
    }

    /// Like [`ServerApi::new`] with the token given; `None` sends no `Authorization` header, and
    /// so does a base URL that is not loopback or listed in `EMBER_TOKEN_HOSTS`. Returns an error
    /// when the HTTP client cannot be built, rather than continuing without the header.
    pub fn with_token(base_url: &str, token: Option<String>) -> ServerResult<ServerApi> {
        let auth = token
            .filter(|_| crate::core::token::token_allowed_for(base_url))
            .as_deref()
            .and_then(crate::core::token::auth_headers);
        let api = Self::from_built(reqwest::Client::builder().build(), base_url)?;
        *api.auth.write().unwrap_or_else(|e| e.into_inner()) = auth;
        Ok(api)
    }

    /// Reads the token again when this client was made by [`ServerApi::new`] or
    /// [`ServerApi::with_token_source`]. True when a token was found and differs from the one in
    /// use, so the caller retries once.
    fn reload_token(&self) -> bool {
        let Some(reload) = &self.reload else { return false };
        let Some(fresh) = (reload.0)().as_deref().and_then(crate::core::token::auth_headers) else {
            return false;
        };
        let mut cur = self.auth.write().unwrap_or_else(|e| e.into_inner());
        let auth = reqwest::header::AUTHORIZATION;
        if cur.as_ref().and_then(|h| h.get(&auth)) == fresh.get(&auth) {
            return false;
        }
        *cur = Some(fresh);
        true
    }

    /// The server over the transport (FR-N9): the same calls, sent through `api` (an
    /// `Api::over_transport`). No token and no owner key travel on this reach; the device key
    /// is the credential (FR-N7). Fails only when the (unused) HTTP client cannot be built.
    pub fn over_transport(api: crate::core::api::Api) -> ServerResult<ServerApi> {
        let mut s = Self::from_built(reqwest::Client::builder().build(), api.base_url())?;
        s.peer = Some(api);
        Ok(s)
    }

    /// Wraps the result of building the HTTP client; a build failure becomes
    /// [`ServerError::Client`].
    fn from_built<E: std::fmt::Display>(
        built: Result<reqwest::Client, E>,
        base_url: &str,
    ) -> ServerResult<ServerApi> {
        let http = built.map_err(|e| ServerError::Client(e.to_string()))?;
        Ok(ServerApi {
            http,
            base: base_url.trim_end_matches('/').to_string(),
            owner: Default::default(),
            peer: None,
            auth: Default::default(),
            reload: None,
        })
    }

    /// True when the calls go over the transport (FR-N9).
    pub fn is_over_transport(&self) -> bool {
        self.peer.is_some()
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api{path}", self.base)
    }

    /// Sets or clears the owner key (FR-S12, #842) for this client and its clones, as
    /// `crate::core::api::Api::set_owner_key` does: kept only for a loopback or listed host
    /// (where the token goes) and only when it can be a header. False when it was not kept,
    /// and always for the transport reach.
    pub fn set_owner_key(&self, key: Option<&crate::core::owner::OwnerKey>) -> bool {
        let value = match key {
            None => None,
            Some(k) => {
                if self.peer.is_some() || !crate::core::token::token_allowed_for(&self.base) {
                    return false;
                }
                let Ok(mut v) = reqwest::header::HeaderValue::from_str(k.expose()) else { return false };
                v.set_sensitive(true);
                Some(v)
            }
        };
        *self.owner.write().unwrap_or_else(|e| e.into_inner()) = value;
        true
    }

    /// The owner header for `method` on `path` (below `/api`): the key when one is set and the
    /// route is an owner route (`crate::core::owner::owner_route`).
    fn owner_header(&self, method: &reqwest::Method, path: &str) -> Option<reqwest::header::HeaderValue> {
        let key = self.owner.read().unwrap_or_else(|e| e.into_inner()).clone()?;
        crate::core::owner::owner_route(method, &format!("/api{path}")).then_some(key)
    }

    /// One call to `path` (below `/api`, a query string allowed) on whichever reach this client
    /// has; the status and body as they came. `owner`: the call may carry the owner key on an
    /// owner route (the calls that did before FR-N9 still do; the others still do not).
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
        owner: bool,
    ) -> ServerResult<(u16, String)> {
        if let Some(api) = &self.peer {
            let (status, bytes) = api
                .raw_request(method, path, body)
                .await
                .map_err(|e| ServerError::Client(format!("over the transport: {e}")))?;
            return Ok((status, String::from_utf8_lossy(&bytes).into_owned()));
        }
        let key = if owner { self.owner_header(&method, path) } else { None };
        let answer = self.send_http(method.clone(), path, body.as_ref(), key.clone()).await?;
        // A rotated server token (#369, #1048): read it again once and retry when it changed.
        if answer.0 == 401 && self.reload_token() {
            return self.send_http(method, path, body.as_ref(), key).await;
        }
        Ok(answer)
    }

    async fn send_http(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
        key: Option<reqwest::header::HeaderValue>,
    ) -> ServerResult<(u16, String)> {
        let mut req = self.http.request(method, self.url(path));
        if let Some(headers) = self.auth.read().unwrap_or_else(|e| e.into_inner()).clone() {
            req = req.headers(headers);
        }
        if let Some(v) = key {
            req = req.header(crate::core::owner::OWNER_HEADER, v);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req.send().await?;
        let status = res.status().as_u16();
        Ok((status, res.text().await?))
    }

    /// [`ServerApi::call`], a non-success answer as [`status_error`], the body decoded.
    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
        owner: bool,
    ) -> ServerResult<T> {
        let body = Self::ok(self.call(method, path, body, owner).await?)?;
        serde_json::from_str(&body).map_err(|e| ServerError::Client(format!("invalid response: {e}")))
    }

    /// The body of a success answer, or the error for any other.
    fn ok((status, body): (u16, String)) -> ServerResult<String> {
        if (200..300).contains(&status) {
            Ok(body)
        } else {
            Err(status_error(status, body))
        }
    }

    pub async fn accounts(&self) -> ServerResult<Vec<Account>> {
        self.json(reqwest::Method::GET, "/accounts", None, false).await
    }

    /// `POST /api/accounts/{id}/default`: the per-agent default account (FR-U1, FR-L17).
    pub async fn set_default_account(&self, id: &str) -> ServerResult<Account> {
        self.json(reqwest::Method::POST, &default_path(id), None, true).await
    }

    /// `POST /api/accounts`: a new account with its own config directory and the login command.
    pub async fn create_account(&self, agent: &str, label: &str) -> ServerResult<AccountWithLogin> {
        self.json(reqwest::Method::POST, "/accounts", Some(create_account_body(agent, label)), true).await
    }

    /// `POST /api/accounts/{id}/check`: runs the agent's status command, records and returns it.
    pub async fn check_account(&self, id: &str) -> ServerResult<AccountWithLogin> {
        self.json(reqwest::Method::POST, &check_path(id), None, true).await
    }

    /// ChatGPT plan accounts; an error (404 when sign-in is off, e.g. hosted) means none.
    pub async fn chatgpt_accounts(&self) -> ServerResult<Vec<ChatGptAccount>> {
        self.json(reqwest::Method::GET, "/chatgpt/accounts", None, false).await
    }

    /// `probe = false` answers at once with `reachable: None`; `true` asks every node.
    pub async fn computers(&self, probe: bool) -> ServerResult<Vec<ComputerStatus>> {
        self.json(reqwest::Method::GET, &format!("/computers?probe={probe}"), None, false).await
    }

    pub async fn session_computer(&self, id: &str) -> ServerResult<CurrentComputer> {
        self.json(reqwest::Method::GET, &format!("/sessions/{}/computer", seg(id)), None, false).await
    }

    pub async fn switch_computer(&self, id: &str, computer_id: &str) -> ServerResult<SwitchOutcome> {
        let body = json!({ "computer_id": computer_id });
        self.json(reqwest::Method::PUT, &format!("/sessions/{}/computer", seg(id)), Some(body), false).await
    }

    pub async fn ide_targets(&self, id: &str, computer: Option<&str>) -> ServerResult<IdeLaunch> {
        self.json(reqwest::Method::GET, &ide_targets_path(id, computer), None, false).await
    }

    /// `POST /api/sessions/{id}/ide/vscode[?computer=]`: starts or reuses the folder's VS Code OSE
    /// and answers its relay launch (SPEC `FR-W4c` (1c), INTENT D55). Called when VS Code is
    /// picked; a 502, 503 or 404 carries the server's `{code, error}`, whose `error` is the
    /// message.
    pub async fn ide_vscode(&self, id: &str, computer: Option<&str>) -> ServerResult<VsCodeLaunch> {
        self.json(reqwest::Method::POST, &ide_vscode_path(id, computer), None, false).await
    }

    pub async fn create_session(&self, body: &CreateSession) -> ServerResult<SessionRecord> {
        let body = serde_json::to_value(body).map_err(|e| ServerError::Client(e.to_string()))?;
        self.json(reqwest::Method::POST, "/sessions", Some(body), false).await
    }

    /// `POST /api/sessions/{id}/agents`: 에이전트 만들기 on a 지식 conversation (FR-S19 (3)).
    /// Every call makes another agent.
    pub async fn make_agent(&self, session: &str, name: &str, instructions: &str) -> ServerResult<KnowledgeAgent> {
        let body = serde_json::json!({ "name": name, "instructions": instructions });
        self.json(reqwest::Method::POST, &conversation_agents_path(session), Some(body), false).await
    }

    /// `GET /api/sessions/{id}/agents`: the agents made from a 지식 conversation, oldest first.
    pub async fn conversation_agents(&self, session: &str) -> ServerResult<Vec<KnowledgeAgent>> {
        let r: KnowledgeAgentsResponse =
            self.json(reqwest::Method::GET, &conversation_agents_path(session), None, false).await?;
        Ok(r.agents)
    }

    /// `GET /api/knowledge-agents[?project=]`: the agents made from 지식 conversations, of one
    /// project or of all (FR-S19 (3)): what the project screen and the Agents screen list.
    pub async fn knowledge_agents(&self, project: Option<&str>) -> ServerResult<Vec<KnowledgeAgent>> {
        let path = match project {
            Some(p) => format!("/knowledge-agents?project={}", seg(p)),
            None => "/knowledge-agents".to_string(),
        };
        let r: KnowledgeAgentsResponse = self.json(reqwest::Method::GET, &path, None, false).await?;
        Ok(r.agents)
    }

    /// `GET /api/agents/defaults`: global new-member defaults (`새 팀원 기본값`, FR-L20, #481, #670).
    pub async fn agent_defaults(&self) -> ServerResult<AgentDefaults> {
        self.json(reqwest::Method::GET, "/agents/defaults", None, false).await
    }

    /// `PUT /api/agents/defaults`: save global new-member defaults (FR-L20, #481, #670).
    pub async fn put_agent_defaults(&self, defaults: &AgentDefaults) -> ServerResult<AgentDefaults> {
        let body = serde_json::to_value(defaults).map_err(|e| ServerError::Client(e.to_string()))?;
        self.json(reqwest::Method::PUT, "/agents/defaults", Some(body), false).await
    }

    /// `GET /api/agents/settings`: per-harness settings (`mem_limit_mb`, FR-L20, FR-S8).
    pub async fn agent_settings(&self) -> ServerResult<AgentSettingsResponse> {
        self.json(reqwest::Method::GET, "/agents/settings", None, false).await
    }

    /// `PUT /api/agents/{agent}/settings` with some of `mem_limit_mb`, `shim`, `sandbox`,
    /// `default_profile`, `model`, `effort` and `mode` (`null` clears; FR-L20, FR-L20c, FR-S8).
    /// An owner route. Answers every setting of the agent.
    pub async fn put_agent_settings(&self, agent: &str, patch: serde_json::Value) -> ServerResult<AgentHarnessSettings> {
        self.json(reqwest::Method::PUT, &agent_settings_path(agent), Some(patch), true).await
    }

    /// `GET /api/agents/models`: each agent's models, efforts and modes (FR-L20e).
    pub async fn agent_models(&self) -> ServerResult<Vec<AgentModels>> {
        let r: AgentModelsResponse = self.json(reqwest::Method::GET, "/agents/models", None, false).await?;
        Ok(r.agents)
    }

    /// `GET /api/agents/profiles` (FR-L17, FR-L20d).
    pub async fn agent_profiles(&self) -> ServerResult<Vec<ServerProfile>> {
        let r: ProfilesResponse = self.json(reqwest::Method::GET, "/agents/profiles", None, false).await?;
        Ok(r.profiles)
    }

    /// `PUT /api/agents/profiles/{id}`: create or replace (FR-L20d). An owner route.
    pub async fn put_agent_profile(&self, profile: &ServerProfile) -> ServerResult<ServerProfile> {
        let body = serde_json::to_value(profile).map_err(|e| ServerError::Client(e.to_string()))?;
        self.json(reqwest::Method::PUT, &format!("/agents/profiles/{}", seg(&profile.id)), Some(body), true).await
    }

    /// `DELETE /api/agents/profiles/{id}` (FR-L20d). An owner route; a harness default is 409.
    pub async fn delete_agent_profile(&self, id: &str) -> ServerResult<()> {
        Self::ok(self.call(reqwest::Method::DELETE, &format!("/agents/profiles/{}", seg(id)), None, true).await?)?;
        Ok(())
    }
}

/// `GET /api/sessions/{id}/ide`, with `?computer=` when one is named.
fn ide_targets_path(id: &str, computer: Option<&str>) -> String {
    match computer {
        Some(c) => format!("/sessions/{}/ide?computer={}", seg(id), seg(c)),
        None => format!("/sessions/{}/ide", seg(id)),
    }
}

/// `POST /api/sessions/{id}/ide/vscode`, with `?computer=` when one is named.
fn ide_vscode_path(id: &str, computer: Option<&str>) -> String {
    match computer {
        Some(c) => format!("/sessions/{}/ide/vscode?computer={}", seg(id), seg(c)),
        None => format!("/sessions/{}/ide/vscode", seg(id)),
    }
}

/// One Open VSX search result as the server rebuilds it (`GET /api/ide/extensions/search`,
/// FR-L31.14). The server passes on no URL of the gallery.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct GalleryExtension {
    /// `namespace.name`: what the install route takes.
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub deprecated: bool,
}

/// One page of `GET /api/ide/extensions/search`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct GallerySearch {
    #[serde(default)]
    pub offset: u64,
    /// How many extensions match in all.
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub extensions: Vec<GalleryExtension>,
}

/// Extension management for the Ember 에디터 (FR-L31.14, `ember-units/ember-server/src/api/ide_extensions.rs`).
impl ServerApi {
    /// `GET /api/ide/extensions/search`: the server asks Open VSX; the client never does.
    pub async fn ide_extension_search(&self, q: &str, offset: u64) -> ServerResult<GallerySearch> {
        let path = format!("/ide/extensions/search?q={}&offset={offset}", seg(q));
        self.json(reqwest::Method::GET, &path, None, false).await
    }

    /// `POST /api/computers/{id}/ide/extensions` with the id only: the OSE picks the newest
    /// compatible version. Answers what the command printed.
    pub async fn ide_extension_install(&self, computer: &str, id: &str) -> ServerResult<String> {
        let answer = self.call(reqwest::Method::POST, &extensions_path(computer), Some(json!({ "id": id })), false).await?;
        Self::extension_output(answer)
    }

    /// `DELETE /api/computers/{id}/ide/extensions/{publisher.name}`. Answers what the command printed.
    pub async fn ide_extension_uninstall(&self, computer: &str, id: &str) -> ServerResult<String> {
        let path = format!("{}/{}", extensions_path(computer), seg(id));
        Self::extension_output(self.call(reqwest::Method::DELETE, &path, None, false).await?)
    }

    /// The `output` of an install or uninstall answer; a failure keeps the command's output in
    /// its message ([`extension_failure`]).
    fn extension_output((status, body): (u16, String)) -> ServerResult<String> {
        if !(200..300).contains(&status) {
            return Err(extension_failure(status, body));
        }
        let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        Ok(v.get("output").and_then(|o| o.as_str()).unwrap_or_default().to_string())
    }
}

fn extensions_path(computer: &str) -> String {
    format!("/computers/{}/ide/extensions", seg(computer))
}

// --- editor settings (FR-W7, FR-W7a, FR-W7b, INTENT D56) -----------------------------------

/// The editor server a computer runs: `code_ose` (the pinned OSE release, the default),
/// `vscode` (the user's own Microsoft `code serve-web`, D10) or `manual_script` (the owner's
/// script).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorServerKind {
    #[default]
    CodeOse,
    Vscode,
    ManualScript,
}

impl EditorServerKind {
    pub const ALL: [EditorServerKind; 3] = [EditorServerKind::CodeOse, EditorServerKind::Vscode, EditorServerKind::ManualScript];

    /// The choice's label in the settings.
    pub fn label(self) -> &'static str {
        match self {
            EditorServerKind::CodeOse => "Code OSE",
            EditorServerKind::Vscode => "VS Code",
            EditorServerKind::ManualScript => "직접 스크립트",
        }
    }
}

/// The IDE a project with no pick of its own launches (`default_ide`, FR-W7b).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorDefaultIde {
    #[default]
    Ember,
    Vscode,
    Gateway,
}

impl EditorDefaultIde {
    pub const ALL: [EditorDefaultIde; 3] = [EditorDefaultIde::Ember, EditorDefaultIde::Vscode, EditorDefaultIde::Gateway];

    pub fn label(self) -> &'static str {
        match self {
            EditorDefaultIde::Ember => "Ember 에디터",
            EditorDefaultIde::Vscode => "VS Code",
            EditorDefaultIde::Gateway => "Gateway",
        }
    }

    /// The same IDE as the chooser names it.
    pub fn kind(self) -> crate::app::ide::IdeKind {
        match self {
            EditorDefaultIde::Ember => crate::app::ide::IdeKind::Ember,
            EditorDefaultIde::Vscode => crate::app::ide::IdeKind::VsCode,
            EditorDefaultIde::Gateway => crate::app::ide::IdeKind::Gateway,
        }
    }
}

/// One extension pre-installed into the editor server: `publisher.name`, and a version when
/// one is pinned.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EditorExtension {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// The theme a fresh server sets as `workbench.colorTheme` (FR-W6).
pub const DEFAULT_EDITOR_THEME: &str = "DarkPyonix Dark";

fn default_editor_theme() -> String {
    DEFAULT_EDITOR_THEME.to_string()
}

/// The server's editor settings record (`GET`/`PUT /api/editor/settings`, FR-W7). Every field
/// defaults, so an older or newer server's answer still parses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub editor_server: EditorServerKind,
    /// The manual script's text, shown to the owner before it is saved; required for
    /// `manual_script`.
    pub script: Option<String>,
    /// The owner accepted the VS Code Server licence; required for `vscode`.
    pub vscode_license_accepted: bool,
    /// Who accepted it, set by the server; never sent back.
    #[serde(skip_serializing)]
    pub vscode_license_accepted_by: Option<String>,
    /// When it was accepted (ms since the epoch), set by the server; never sent back.
    #[serde(skip_serializing)]
    pub vscode_license_accepted_at: Option<i64>,
    pub extensions: Vec<EditorExtension>,
    pub theme: String,
    pub default_ide: EditorDefaultIde,
    /// Room for later editor defaults, passed on to the manager's presets.
    pub settings: serde_json::Map<String, serde_json::Value>,
}

impl Default for EditorSettings {
    fn default() -> Self {
        EditorSettings {
            editor_server: EditorServerKind::default(),
            script: None,
            vscode_license_accepted: false,
            vscode_license_accepted_by: None,
            vscode_license_accepted_at: None,
            extensions: Vec::new(),
            theme: default_editor_theme(),
            default_ide: EditorDefaultIde::default(),
            settings: serde_json::Map::new(),
        }
    }
}

/// A node's overrides (FR-W7a): the record's fields, each absent (or `null`) to inherit the
/// server's value. Only the present ones are sent.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_server: Option<EditorServerKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vscode_license_accepted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<EditorExtension>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ide: Option<EditorDefaultIde>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Map<String, serde_json::Value>>,
}

/// One field of an [`ApplyReport`]: applied, or why not.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct FieldApply {
    pub applied: bool,
    pub reason: Option<String>,
}

/// What the node reported after applying its effective settings through its manager
/// (FR-W7a): per field (`editor_server`, `extensions`, `theme`, `settings`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct ApplyReport {
    pub applied_at: Option<i64>,
    pub fields: std::collections::BTreeMap<String, FieldApply>,
}

/// The fields an [`ApplyReport`] names, in the order the computer's page shows them.
pub const APPLY_FIELDS: [&str; 4] = ["editor_server", "extensions", "theme", "settings"];

fn reachable_when_absent() -> bool {
    true
}

/// `GET`/`PUT /api/computers/{id}/editor/settings`: the node's overrides, its effective record
/// and the last apply report. `reachable: false` when the node could not be asked for a
/// fresher report (an older server sends none, which reads as reachable).
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ComputerEditorSettings {
    #[serde(default)]
    pub overrides: EditorOverrides,
    #[serde(default)]
    pub effective: EditorSettings,
    #[serde(default)]
    pub applied: Option<ApplyReport>,
    #[serde(default = "reachable_when_absent")]
    pub reachable: bool,
}

/// The editor settings routes (FR-W7, FR-W7a). The PUTs are owner routes (FR-S12).
impl ServerApi {
    /// `GET /api/editor/settings`.
    pub async fn editor_settings(&self) -> ServerResult<EditorSettings> {
        self.json(reqwest::Method::GET, EDITOR_SETTINGS_PATH, None, false).await
    }

    /// `PUT /api/editor/settings`: the whole record; answers the saved one. A 400 carries the
    /// server's reason.
    pub async fn put_editor_settings(&self, settings: &EditorSettings) -> ServerResult<EditorSettings> {
        let body = serde_json::to_value(settings).map_err(|e| ServerError::Client(e.to_string()))?;
        self.json(reqwest::Method::PUT, EDITOR_SETTINGS_PATH, Some(body), true).await
    }

    /// `GET /api/computers/{id}/editor/settings` (`local` is this server's own machine).
    pub async fn computer_editor_settings(&self, id: &str) -> ServerResult<ComputerEditorSettings> {
        self.json(reqwest::Method::GET, &computer_editor_settings_path(id), None, false).await
    }

    /// `PUT /api/computers/{id}/editor/settings`: the node's overrides; the server applies them
    /// to that computer and answers the GET body.
    pub async fn put_computer_editor_settings(
        &self,
        id: &str,
        overrides: &EditorOverrides,
    ) -> ServerResult<ComputerEditorSettings> {
        let body = serde_json::to_value(overrides).map_err(|e| ServerError::Client(e.to_string()))?;
        self.json(reqwest::Method::PUT, &computer_editor_settings_path(id), Some(body), true).await
    }
}

const EDITOR_SETTINGS_PATH: &str = "/editor/settings";

fn computer_editor_settings_path(id: &str) -> String {
    format!("/computers/{}/editor/settings", seg(id))
}

/// What the settings show for a failed editor settings call: the server's own message (its
/// `error` text) for a refusal, else the error as it reads.
pub fn editor_error_text(e: &ServerError) -> String {
    match e {
        ServerError::Status { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// How many characters of a failed command's output the message keeps (its end, where the
/// reason is).
const EXTENSION_OUTPUT_TAIL: usize = 600;

/// The error for a failed install or uninstall: like [`status_error`], with the end of the
/// command's `output` after the server's `error` text.
fn extension_failure(status: u16, body: String) -> ServerError {
    let output = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            // Ember's top-level `output`, or the manager's `error.data.output`.
            v.get("output")
                .or_else(|| v.pointer("/error/data/output"))
                .and_then(|o| o.as_str())
                .map(|o| o.trim().to_string())
        })
        .unwrap_or_default();
    match status_error(status, body) {
        ServerError::Status { status, message } if !output.is_empty() => {
            let skip = output.chars().count().saturating_sub(EXTENSION_OUTPUT_TAIL);
            let tail: String = output.chars().skip(skip).collect();
            ServerError::Status { status, message: format!("{message}\n{tail}") }
        }
        other => other,
    }
}

/// The error for a non-success answer: 401 is [`ServerError::Unauthorized`], the rest carry the
/// server's `error` text (or the raw body). A 403 `owner_required` keeps the code in front of
/// the text, so it is recognised wherever the error is shown (FR-S12, #842).
fn status_error(status: u16, body: String) -> ServerError {
    let parsed = serde_json::from_str::<serde_json::Value>(&body).ok();
    let owner_required =
        status == 403 && parsed.as_ref().and_then(|v| v.get("code")).and_then(|c| c.as_str()) == Some(OWNER_REQUIRED);
    let message = parsed
        .as_ref()
        .and_then(|v| {
            let e = v.get("error")?;
            // Ember's `{error: "<text>"}`, or the DarkPyonix manager's `{error: {code, message}}`.
            e.as_str().or_else(|| e.get("message").and_then(|m| m.as_str())).map(str::to_string)
        })
        .unwrap_or(body);
    let message = if owner_required { format!("{OWNER_REQUIRED}: {message}") } else { message };
    if status == 401 {
        ServerError::Unauthorized(message)
    } else {
        ServerError::Status { status, message }
    }
}

fn default_path(id: &str) -> String {
    format!("/accounts/{}/default", seg(id))
}

fn check_path(id: &str) -> String {
    format!("/accounts/{}/check", seg(id))
}

fn conversation_agents_path(session: &str) -> String {
    format!("/sessions/{}/agents", seg(session))
}

fn agent_settings_path(agent: &str) -> String {
    format!("/agents/{}/settings", seg(agent))
}

fn create_account_body(agent: &str, label: &str) -> serde_json::Value {
    json!({ "agent": agent, "label": label })
}

/// Percent-encode one path segment.
fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-L18 (#519): the address the server reports for a session's computer.
    #[test]
    fn fr_l18_computer_address_reads_every_kind_and_defaults_to_unknown() {
        let read = |computer: serde_json::Value| -> ComputerView {
            let c: CurrentComputer =
                serde_json::from_value(json!({ "session_id": "s1", "computer": computer })).unwrap();
            c.computer
        };
        let by_url = read(json!({
            "id": "c1", "name": "box", "url": "http://192.168.0.20:8740", "local": false,
            "address": { "kind": "host", "host": "192.168.0.20" }
        }));
        assert_eq!(by_url.address, ComputerAddress::Host { host: "192.168.0.20".into() });
        assert_eq!(by_url.url, "http://192.168.0.20:8740");
        let by_peer = read(json!({
            "id": "c2", "name": "gpu", "url": "", "peer": "abcd", "local": false, "address": { "kind": "peer" }
        }));
        assert_eq!(by_peer.address, ComputerAddress::Peer);
        assert_eq!(by_peer.peer.as_deref(), Some("abcd"));
        let server = read(json!({ "id": "local", "name": "this server", "url": "", "local": true, "address": { "kind": "server" } }));
        assert_eq!(server.address, ComputerAddress::Server);
        // A kind this app does not know, and an older server with no address at all.
        let later = read(json!({ "id": "c3", "name": "x", "address": { "kind": "relay", "via": "r1" } }));
        assert_eq!(later.address, ComputerAddress::Unknown);
        let older = read(json!({ "id": "c4", "name": "y", "local": false }));
        assert_eq!(older.address, ComputerAddress::Unknown);
        assert_eq!(older.url, "");
        assert_eq!(older.peer, None);
    }

    #[test]
    fn fr_l31_14_extension_paths_and_answers() {
        assert_eq!(extensions_path("local"), "/computers/local/ide/extensions");
        assert_eq!(extensions_path("a/b"), "/computers/a%2Fb/ide/extensions");
        let page: GallerySearch = serde_json::from_value(json!({
            "offset": 30, "total": 566,
            "extensions": [{ "id": "rust-lang.rust-analyzer", "name": "rust-analyzer", "namespace": "rust-lang",
                "display_name": "rust-analyzer", "description": "Rust", "version": "0.4.1", "downloads": 7, "verified": true,
                "deprecated": false, "later_field": 1 }, { "id": "a.b" }]
        }))
        .unwrap();
        assert_eq!((page.offset, page.total, page.extensions.len()), (30, 566, 2));
        assert!(page.extensions[0].verified);
        assert_eq!(page.extensions[1], GalleryExtension { id: "a.b".into(), ..Default::default() });
        assert_eq!(serde_json::from_value::<GallerySearch>(json!({})).unwrap(), GallerySearch::default());
    }

    /// SPEC FR-W7: the record's paths, the defaults of a fresh server, a full round trip, and an
    /// older server's partial answer. The server's licence fields are read, never sent.
    #[test]
    fn fr_w7_editor_settings_paths_defaults_and_round_trip() {
        assert_eq!(EDITOR_SETTINGS_PATH, "/editor/settings");
        assert_eq!(computer_editor_settings_path("local"), "/computers/local/editor/settings");
        assert_eq!(computer_editor_settings_path("a/b"), "/computers/a%2Fb/editor/settings");

        let fresh = EditorSettings::default();
        assert_eq!(
            serde_json::to_value(&fresh).unwrap(),
            json!({ "editor_server": "code_ose", "script": null, "vscode_license_accepted": false,
                "extensions": [], "theme": "DarkPyonix Dark", "default_ide": "ember", "settings": {} })
        );
        assert_eq!(serde_json::from_value::<EditorSettings>(json!({})).unwrap(), fresh, "an older server's empty answer");

        let wire = json!({
            "editor_server": "manual_script", "script": "#!/bin/sh\nexec my-serve-web\n",
            "vscode_license_accepted": true, "vscode_license_accepted_by": "brew",
            "vscode_license_accepted_at": 1795559536184_i64,
            "extensions": [{ "id": "rust-lang.rust-analyzer", "version": "0.4.1" }, { "id": "a.b" }],
            "theme": "Default Dark Modern", "default_ide": "gateway", "settings": { "editor.fontSize": 14 },
            "later_field": 1
        });
        let rec: EditorSettings = serde_json::from_value(wire).unwrap();
        assert_eq!(rec.editor_server, EditorServerKind::ManualScript);
        assert_eq!(rec.script.as_deref(), Some("#!/bin/sh\nexec my-serve-web\n"));
        assert_eq!(rec.vscode_license_accepted_by.as_deref(), Some("brew"));
        assert_eq!(rec.vscode_license_accepted_at, Some(1795559536184));
        assert_eq!(rec.extensions[1], EditorExtension { id: "a.b".into(), version: None });
        assert_eq!(rec.default_ide.kind(), crate::app::ide::IdeKind::Gateway);
        let sent = serde_json::to_value(&rec).unwrap();
        assert!(sent.get("vscode_license_accepted_by").is_none() && sent.get("vscode_license_accepted_at").is_none(), "{sent}");
        assert_eq!(sent["extensions"], json!([{ "id": "rust-lang.rust-analyzer", "version": "0.4.1" }, { "id": "a.b" }]));
        assert_eq!(sent["settings"], json!({ "editor.fontSize": 14 }));
        let back: EditorSettings = serde_json::from_value(sent).unwrap();
        assert_eq!(back, EditorSettings { vscode_license_accepted_by: None, vscode_license_accepted_at: None, ..rec });
        for (k, want) in [("code_ose", EditorServerKind::CodeOse), ("vscode", EditorServerKind::Vscode), ("manual_script", EditorServerKind::ManualScript)] {
            assert_eq!(serde_json::from_value::<EditorServerKind>(json!(k)).unwrap(), want);
        }
    }

    /// SPEC FR-W7: the two PUTs carry the owner key and the GETs do not (FR-S12); a refusal shows
    /// the server's message.
    #[test]
    fn fr_w7_the_editor_settings_puts_are_owner_routes() {
        use crate::core::owner::OwnerKey;
        use reqwest::Method;
        let api = ServerApi::with_token("http://127.0.0.1:1", None).unwrap();
        assert!(api.set_owner_key(Some(&OwnerKey::new("eok_app_key"))));
        assert!(api.owner_header(&Method::PUT, EDITOR_SETTINGS_PATH).is_some());
        assert!(api.owner_header(&Method::PUT, &computer_editor_settings_path("c1")).is_some());
        assert!(api.owner_header(&Method::GET, EDITOR_SETTINGS_PATH).is_none());
        assert!(api.owner_header(&Method::GET, &computer_editor_settings_path("c1")).is_none());
        let e = status_error(400, json!({ "error": "manual_script needs a script" }).to_string());
        assert_eq!(editor_error_text(&e), "manual_script needs a script");
        let e = status_error(403, r#"{"code":"owner_required","error":"this route needs owner presence"}"#.into());
        assert!(e.is_owner_required());
    }

    /// SPEC FR-W7a: overrides send only their present fields, `null` inherits, and the computer's
    /// answer carries the per-field report; `reachable` reads true when an older server leaves it out.
    #[test]
    fn fr_w7_computer_editor_settings_overrides_and_report() {
        assert_eq!(serde_json::to_value(EditorOverrides::default()).unwrap(), json!({}));
        let o = EditorOverrides { theme: Some("Light".into()), default_ide: Some(EditorDefaultIde::Ember), ..Default::default() };
        assert_eq!(serde_json::to_value(&o).unwrap(), json!({ "theme": "Light", "default_ide": "ember" }));
        let parsed: EditorOverrides = serde_json::from_value(json!({ "theme": null, "extensions": [] })).unwrap();
        assert_eq!(parsed, EditorOverrides { extensions: Some(vec![]), ..Default::default() });

        let c: ComputerEditorSettings = serde_json::from_value(json!({
            "overrides": { "default_ide": "ember" },
            "effective": { "editor_server": "vscode", "default_ide": "ember" },
            "applied": { "applied_at": 1795559536184_i64, "fields": {
                "editor_server": { "applied": true },
                "extensions": { "applied": false, "reason": "VS Code의 확장은 사용자가 직접 설치합니다" } } },
            "reachable": false
        }))
        .unwrap();
        assert_eq!(c.overrides.default_ide, Some(EditorDefaultIde::Ember));
        assert_eq!(c.effective.editor_server, EditorServerKind::Vscode);
        assert_eq!(c.effective.theme, DEFAULT_EDITOR_THEME, "an absent field is the default");
        let r = c.applied.as_ref().unwrap();
        assert_eq!(r.applied_at, Some(1795559536184));
        assert!(r.fields["editor_server"].applied);
        assert_eq!(r.fields["extensions"].reason.as_deref(), Some("VS Code의 확장은 사용자가 직접 설치합니다"));
        assert!(!c.reachable);
        let older: ComputerEditorSettings = serde_json::from_value(json!({ "overrides": {}, "effective": {}, "applied": null })).unwrap();
        assert!(older.reachable && older.applied.is_none());
    }

    /// SPEC FR-W7b: the IDE listing's `default_ide`, and an older server's listing without it.
    #[test]
    fn fr_w7b_the_ide_listing_carries_the_default_ide() {
        let base = json!({ "session": "s", "project": "p", "folder": "/w", "computer": { "name": "c" }, "targets": [] });
        let mut with = base.clone();
        with["default_ide"] = json!("vscode");
        let l: IdeLaunch = serde_json::from_value(with).unwrap();
        assert_eq!(l.default_ide_kind(), Some(crate::app::ide::IdeKind::VsCode));
        let old: IdeLaunch = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(old.default_ide, None);
        assert_eq!(old.default_ide_kind(), None);
        let mut unknown = base;
        unknown["default_ide"] = json!("cursor");
        assert_eq!(serde_json::from_value::<IdeLaunch>(unknown).unwrap().default_ide_kind(), None);
    }

    #[test]
    fn fr_l31_14_a_failed_install_keeps_the_end_of_the_command_output() {
        let long = format!("{}Extension 'a.b' not found.", "x".repeat(2000));
        let body = json!({ "error": "install failed: exit status: 1", "installed": false, "id": "a.b", "output": long }).to_string();
        match extension_failure(502, body) {
            ServerError::Status { status, message } => {
                assert_eq!(status, 502);
                assert!(message.starts_with("install failed: exit status: 1\n"), "{message}");
                assert!(message.ends_with("Extension 'a.b' not found."));
                assert!(message.chars().count() <= 31 + EXTENSION_OUTPUT_TAIL, "{}", message.chars().count());
            }
            other => panic!("{other:?}"),
        }
        // No output: the server's error text alone. 401 stays an authentication failure.
        match extension_failure(409, json!({ "error": "busy" }).to_string()) {
            ServerError::Status { message, .. } => assert_eq!(message, "busy"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(extension_failure(401, json!({ "error": "no", "output": "x" }).to_string()), ServerError::Unauthorized(_)));
    }

    #[test]
    fn fr_w4c_a_manager_refusal_shows_its_message_and_the_end_of_the_output() {
        // The DarkPyonix manager's error shape, passed through by the node unchanged (FR-M10).
        let body = json!({ "error": { "code": "extension_failed", "message": "a.b was not installed",
            "data": { "id": "a.b", "output": "Extension 'a.b' not found." } } })
        .to_string();
        match extension_failure(422, body) {
            ServerError::Status { status, message } => {
                assert_eq!(status, 422);
                assert_eq!(message, "a.b was not installed\nExtension 'a.b' not found.");
            }
            other => panic!("{other:?}"),
        }
        // A 204 with no body is a success with no output (the manager's uninstall).
        assert_eq!(ServerApi::extension_output((204, String::new())).unwrap(), "");
    }

    #[test]
    fn fr_l17_choosing_an_account_posts_the_default_endpoint() {
        assert_eq!(default_path("a1"), "/accounts/a1/default");
        assert_eq!(default_path("a/b c"), "/accounts/a%2Fb%20c/default");
        assert_eq!(check_path("a/b"), "/accounts/a%2Fb/check");
        assert_eq!(create_account_body("codex", "work"), json!({ "agent": "codex", "label": "work" }));
    }

    #[test]
    fn fr_u1_decodes_the_login_and_never_prints_the_command() {
        let a: AccountWithLogin = serde_json::from_value(json!({
            "id": "a1", "agent": "codex", "label": "w", "status": "logged_out", "is_default": false,
            "config_dir": "/x", "login": { "env": {"CODEX_HOME": "/x"}, "login": "CODEX_HOME=/x codex login",
            "status": "s", "logout": "l", "note": "n" }
        }))
        .unwrap();
        assert_eq!(a.account.id, "a1");
        assert_eq!(a.login.login, "CODEX_HOME=/x codex login");
        assert!(!format!("{a:?}").contains("codex login"));
        let bare: AccountWithLogin = serde_json::from_value(json!({ "id": "b", "agent": "x", "label": "l" })).unwrap();
        assert_eq!(bare.login, Login::default());
    }

    #[test]
    fn fr_s11_server_api_default_headers_carry_a_sensitive_bearer() {
        let h = crate::core::token::auth_headers("tok").unwrap();
        let v = h.get(reqwest::header::AUTHORIZATION).unwrap();
        assert_eq!(v, "Bearer tok");
        assert!(v.is_sensitive());
        assert!(crate::core::token::auth_headers("bad\ntoken").is_none());
    }

    #[test]
    fn fr_s11_server_api_debug_output_never_holds_the_token() {
        let api = ServerApi::with_token("http://127.0.0.1:1", Some("secret".into())).unwrap();
        assert!(!format!("{api:?}").contains("secret"));
    }

    #[test]
    fn fr_s11_server_api_client_build_failure_is_an_error() {
        let e = ServerApi::from_built(Err("tls backend failed"), "http://127.0.0.1:1").unwrap_err();
        assert!(matches!(&e, ServerError::Client(m) if m == "tls backend failed"));
        assert!(ServerApi::with_token("http://127.0.0.1:1", None).is_ok());
    }

    /// The app's own HTTP client sends the claimed owner key on owner routes only, keeps it for a
    /// local server only, never prints it, and marks a 403 `owner_required` (FR-S12, #842).
    #[test]
    fn fr_s12_server_api_sends_the_owner_key_on_owner_routes_only() {
        use crate::core::owner::OwnerKey;
        use reqwest::Method;
        let api = ServerApi::with_token("http://127.0.0.1:1", None).unwrap();
        assert!(api.owner_header(&Method::POST, "/accounts").is_none(), "no key yet");
        assert!(api.set_owner_key(Some(&OwnerKey::new("eok_app_key"))));
        let clone = api.clone();
        for (m, path) in [
            (Method::POST, "/accounts"),
            (Method::POST, "/accounts/a1/default"),
            (Method::POST, "/accounts/a1/check"),
            (Method::PUT, "/agents/codex/settings"),
        ] {
            let v = clone.owner_header(&m, path).unwrap_or_else(|| panic!("{m} {path}"));
            assert_eq!(v, "eok_app_key");
            assert!(v.is_sensitive());
        }
        for (m, path) in [(Method::GET, "/accounts"), (Method::POST, "/sessions"), (Method::GET, "/agents/settings")] {
            assert!(api.owner_header(&m, path).is_none(), "{m} {path}");
        }
        assert!(!format!("{api:?}").contains("eok_app_key"));
        assert!(api.set_owner_key(None));
        assert!(clone.owner_header(&Method::POST, "/accounts").is_none(), "clones share the key");
        // A server elsewhere never gets the key.
        let remote = ServerApi::with_token("http://192.0.2.1:8740", None).unwrap();
        assert!(!remote.set_owner_key(Some(&OwnerKey::new("eok_app_key"))));
        assert!(remote.owner_header(&Method::POST, "/accounts").is_none());

        let e = status_error(403, r#"{"code":"owner_required","error":"this route needs owner presence"}"#.into());
        assert!(e.is_owner_required(), "{e:?}");
        assert!(crate::app::owner_claim::text_is_owner_required(&e.to_string()), "{e}");
        assert!(!status_error(403, r#"{"code":"scope_denied","error":"x"}"#.into()).is_owner_required());
        assert!(!status_error(500, "boom".into()).is_owner_required());
    }

    /// Over the transport the app's own client names the peer, never keeps an owner key, and
    /// builds the same paths it sends over HTTP (FR-N9).
    #[tokio::test]
    async fn fr_n9_server_api_over_the_transport_names_the_peer_and_takes_no_owner_key() {
        let net = ember_network::transport::mem::MemNetwork::new();
        let (me, server) = (net.transport(), net.transport());
        let api = crate::core::api::Api::over_transport(ember_network::transport::Dialer::new(me), server.peer_id());
        let s = ServerApi::over_transport(api).unwrap();
        assert!(s.is_over_transport());
        assert_eq!(s.base, format!("peer:{}", server.peer_id()));
        assert!(!s.set_owner_key(Some(&crate::core::owner::OwnerKey::new("eok_app_key"))));
        assert!(s.owner_header(&reqwest::Method::POST, "/accounts").is_none());
        assert!(!ServerApi::with_token("http://127.0.0.1:1", None).unwrap().is_over_transport());
        assert_eq!(ide_targets_path("s 1", Some("a/b")), "/sessions/s%201/ide?computer=a%2Fb");
        assert_eq!(ide_targets_path("s", None), "/sessions/s/ide");
        assert_eq!(ide_vscode_path("s 1", Some("a/b")), "/sessions/s%201/ide/vscode?computer=a%2Fb");
        assert_eq!(ide_vscode_path("s", None), "/sessions/s/ide/vscode");
    }

    /// A rotated token is read again after a 401 and the call retried once; an unchanged token
    /// is not retried, and a token given by the caller is never read again (#369, #1048).
    #[tokio::test]
    async fn fr_s11_server_api_rereads_a_rotated_token_once() {
        use std::sync::{Arc, Mutex};
        use axum::http::{HeaderMap, StatusCode};
        let current = Arc::new(Mutex::new("new".to_string()));
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let (cur, log) = (current.clone(), seen.clone());
        let accounts = move |headers: HeaderMap| {
            let (cur, log) = (cur.clone(), log.clone());
            async move {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string);
                log.lock().unwrap().push(auth.clone());
                if auth.as_deref() == Some(&format!("Bearer {}", cur.lock().unwrap())) {
                    (StatusCode::OK, axum::Json(serde_json::json!([])))
                } else {
                    (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({"error": "unauthorized"})))
                }
            }
        };
        let app = axum::Router::new().route("/api/accounts", axum::routing::get(accounts));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let file = Arc::new(Mutex::new("old".to_string()));
        let read = file.clone();
        let api = ServerApi::with_token_source(&url, move || Some(read.lock().unwrap().clone())).unwrap();
        // Unchanged: one attempt, the auth error.
        assert!(matches!(api.accounts().await, Err(ServerError::Unauthorized(_))));
        assert_eq!(seen.lock().unwrap().len(), 1);
        // Rotated: read again, retried with the new token, and kept for the next call.
        *file.lock().unwrap() = "new".into();
        assert!(api.clone().accounts().await.is_ok());
        assert!(api.accounts().await.is_ok());
        assert_eq!(
            seen.lock().unwrap()[1..],
            [Some("Bearer old".into()), Some("Bearer new".into()), Some("Bearer new".into())]
        );
        // Given by the caller: never read again.
        let fixed = ServerApi::with_token(&url, Some("old".into())).unwrap();
        assert!(matches!(fixed.accounts().await, Err(ServerError::Unauthorized(_))));
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn fr_s11_server_api_401_is_the_auth_error() {
        let e = status_error(401, r#"{"error":"unauthorized"}"#.into());
        assert!(matches!(&e, ServerError::Unauthorized(m) if m == "unauthorized"));
        assert!(matches!(status_error(500, "boom".into()), ServerError::Status { status: 500, .. }));
    }

    /// SPEC FR-W4c (1), INTENT D55: the Ember target's launch carries the relay, the manager's
    /// path and the ticket, and the editor connection takes them as they are.
    #[test]
    fn fr_l7_fr_l31_fr_w4_decodes_editor_connection() {
        let ide: IdeLaunch = serde_json::from_value(json!({
            "session": "s", "project": "p", "folder": "/w",
            "computer": { "name": "local", "local": true },
            "targets": [{ "kind": "ember", "available": true, "launch": {
                "session": "s", "project": "p", "computer": "local", "folder": "/w",
                "server_url": "http://localhost:8740",
                "ose": { "relay": "/api/computers/local/ide/relay/l1", "path": "/ide/ose/", "ticket": "secret" }
            }}]
        })).unwrap();
        let connection = ide.target("ember").unwrap().launch.as_ref().unwrap().ose.as_ref().unwrap();
        assert_eq!(connection.endpoint, "");
        assert_eq!((connection.path.as_str(), connection.ticket.as_str()), ("/ide/ose/", "secret"));
        let c = IdeLaunch::editor_connection(Some(&Ok(ide)));
        assert_eq!(c.relay.as_deref(), Some("/api/computers/local/ide/relay/l1"));
        assert_eq!((c.ose_path.as_deref(), c.ticket.as_deref(), c.endpoint.as_deref()), (Some("/ide/ose/"), Some("secret"), None));
    }

    /// SPEC FR-W4c (1c), INTENT D55: the on-pick launch needs the path and the ticket, and never
    /// prints the ticket.
    #[test]
    fn fr_w4c_vscode_launch_carries_the_manager_path_and_ticket() {
        let launch: VsCodeLaunch = serde_json::from_value(json!({
            "session": "s1", "project": "p", "computer": "node-a", "folder": "/work/repo",
            "server_url": "http://127.0.0.1:8740",
            "ose": { "relay": "/api/computers/node-a/ide/relay/v1", "path": "/ide/ose/", "ticket": "tk-secret" }
        }))
        .unwrap();
        assert_eq!((launch.ose.path.as_str(), launch.ose.ticket.as_str()), ("/ide/ose/", "tk-secret"));
        assert!(!format!("{launch:?}").contains("tk-secret"));
        // A launch without them (a server older than the manager's endpoint) does not decode.
        assert!(serde_json::from_value::<VsCodeLaunch>(json!({
            "session": "s1", "project": "p", "computer": "node-a", "folder": "/work/repo",
            "ose": { "relay": "/api/computers/node-a/ide/relay/v1" }
        }))
        .is_err());
    }

    #[test]
    fn decodes_server_shapes() {
        let ide: IdeLaunch = serde_json::from_value(json!({
            "session": "s", "project": "p", "folder": "/w",
            "computer": { "name": "local", "local": true },
            "targets": [
                { "kind": "ember", "available": false, "launch": { "session": "s" }, "reason": "M8" },
                { "kind": "vscode", "available": true, "url": "http://127.0.0.1:8890/?folder=%2Fw" },
                { "kind": "gateway", "available": true, "url": "jetbrains-gateway://connect#type=ssh",
                  "command": ["open", "jetbrains-gateway://connect#type=ssh"] }
            ]
        }))
        .unwrap();
        assert_eq!(ide.target("vscode").unwrap().url.as_deref(), Some("http://127.0.0.1:8890/?folder=%2Fw"));
        assert!(!ide.target("ember").unwrap().available);

        let cs: Vec<ComputerStatus> = serde_json::from_value(json!([
            { "id": "local", "name": "This computer", "url": "", "local": true, "reachable": null },
            { "id": "c1", "name": "studio", "url": "http://studio:8741", "local": false, "reachable": false, "error": "timeout" }
        ]))
        .unwrap();
        assert_eq!(cs[1].reachable, Some(false));

        let a: Vec<Account> = serde_json::from_value(json!([{
            "id": "a1", "agent": "claude-code", "label": "work", "config_dir": "/x", "status": "logged_in",
            "is_default": true, "limited_until": null, "limit_reason": null, "created_at": 1,
            "limited": false, "tokens_today": 3, "login": {}
        }]))
        .unwrap();
        assert_eq!(a[0].label, "work");
    }

    #[test]
    fn fr_u4_decodes_chatgpt_accounts_with_the_weekly_cap() {
        let a: Vec<ChatGptAccount> = serde_json::from_value(json!([{
            "id": "g1", "kind": "chatgpt", "label": "me", "email": "me@x.dev", "client_id": "c",
            "scopes": [], "plan_usage": true, "status": "signed_in", "access_expires_at": 5,
            "limited_until": null, "limit_reason": null, "created_at": 1, "updated_at": 2,
            "limited": false, "tokens_today": 15,
            "weekly_cap": { "known": false, "manage_url": "https://chatgpt.com/x", "note": "n" }
        }]))
        .unwrap();
        assert_eq!(a[0].tokens_today, 15);
        let cap = a[0].weekly_cap.as_ref().unwrap();
        assert!(!cap.known);
        assert_eq!(cap.manage_url, "https://chatgpt.com/x");
    }

    #[test]
    fn fr_s19_agent_paths_and_wire_shapes() {
        assert_eq!(conversation_agents_path("a b"), "/sessions/a%20b/agents");
        let a: KnowledgeAgent = serde_json::from_value(json!({
            "id": "k1", "project": "p", "source_session": "s", "name": "N", "instructions": "I",
            "harness": "codex", "created_ms": 5
        }))
        .unwrap();
        assert_eq!((a.id.as_str(), a.harness.as_str()), ("k1", "codex"));
        let r: KnowledgeAgentsResponse = serde_json::from_value(json!({ "agents": [] })).unwrap();
        assert!(r.agents.is_empty());
        let with = CreateSession {
            project: "p".into(),
            agent: "codex".into(),
            cwd: "/w".into(),
            model: None,
            title: None,
            chat_mode: crate::core::wire::ChatMode::Agent,
            agent_profile: Some("k1".into()),
            account: None,
            mode: None,
            effort: None,
        };
        assert_eq!(serde_json::to_value(&with).unwrap()["agent_profile"], "k1");
    }

    #[test]
    fn create_body_omits_unset_fields() {
        let b = CreateSession {
            project: "p".into(),
            agent: "codex".into(),
            cwd: "/w".into(),
            model: None,
            title: None,
            chat_mode: crate::core::wire::ChatMode::Knowledge,
            agent_profile: None,
            account: Some("a1".into()),
            mode: None,
            effort: None,
        };
        assert_eq!(
            serde_json::to_value(&b).unwrap(),
            json!({ "project": "p", "agent": "codex", "cwd": "/w", "chat_mode": "knowledge", "account": "a1" })
        );
        let with_mode = CreateSession { mode: Some("bypass".into()), ..b };
        assert_eq!(serde_json::to_value(&with_mode).unwrap()["mode"], "bypass", "FR-L16a: the mode goes to the server");
        let with_effort = CreateSession { effort: Some("High".into()), ..with_mode };
        assert_eq!(serde_json::to_value(&with_effort).unwrap()["effort"], "High", "FR-L16a: the effort goes to the server");
        assert_eq!(seg("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn fr_l20_defaults_and_settings_wire_shapes() {
        let d = AgentDefaults {
            agent: Some("claude-code".into()),
            model: Some("Opus 4.7".into()),
            effort: Some("High".into()),
            mode: Some("edits".into()),
        };
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(
            v,
            json!({
                "agent": "claude-code",
                "model": "Opus 4.7",
                "effort": "High",
                "mode": "edits"
            })
        );
        let decoded: AgentDefaults = serde_json::from_value(v).unwrap();
        assert_eq!(decoded, d);

        let empty: AgentDefaults = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, AgentDefaults::default());

        let s: AgentSettingsResponse = serde_json::from_value(json!({
            "settings": { "codex": { "mem_limit_mb": 4096 } }
        }))
        .unwrap();
        assert_eq!(s.settings.get("codex").and_then(|c| c.mem_limit_mb), Some(4096));
        assert_eq!(agent_settings_path("claude-code"), "/agents/claude-code/settings");
    }

    #[test]
    fn fr_l20c_settings_profiles_and_models_wire_shapes() {
        let s: AgentHarnessSettings = serde_json::from_value(json!({
            "agent": "antigravity", "mem_limit_mb": null, "shim": false, "sandbox": true,
            "default_profile": "pf-1", "model": null, "effort": "High", "mode": "bypass",
            "applies": "next_session"
        }))
        .unwrap();
        assert_eq!(s.shim, Some(false));
        assert_eq!(s.sandbox, Some(true));
        assert_eq!(s.default_profile.as_deref(), Some("pf-1"));
        assert_eq!(s.mode.as_deref(), Some("bypass"));

        let p: ServerProfile = serde_json::from_value(json!({
            "id": "pf-1", "name": "업무용", "harness": "codex", "mode": "auto", "accounts": ["a", "b"],
            "threshold": 90, "policy": "most_left", "on_fail": "next_account", "proxy": null
        }))
        .unwrap();
        assert_eq!(p.id, "pf-1");
        let body = serde_json::to_value(&p).unwrap();
        assert!(body.get("id").is_none(), "the id is the path, never the body: {body}");
        assert_eq!(body["policy"], "most_left");

        let m: AgentModelsResponse = serde_json::from_value(json!({ "agents": [
            { "agent": "codex", "models": [], "modes": ["ask", "edits", "bypass"], "error": "codex model/list timed out" },
            { "agent": "claude-code", "models": [{ "id": "opus", "name": "Opus", "efforts": ["High"], "default_effort": "High" }], "modes": ["ask"] }
        ]}))
        .unwrap();
        assert_eq!(m.agents[0].error.as_deref(), Some("codex model/list timed out"));
        assert_eq!(m.agents[1].models[0].id, "opus");
    }
}
