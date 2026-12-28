//! The main server's accounts (FR-U1, FR-U2, FR-U4), computers and a session's current computer
//! (FR-X3), "Open IDE" targets (FR-L7, FR-W4c), new-member defaults and harness settings
//! (FR-L20), the Ember 에디터's extensions (FR-L31.14), the editor settings (FR-W7, FR-W7a,
//! FR-W7b) and the owner preferences (FR-S27), on [`Api`]. Shapes mirror `ember-units/ember-server/src/{accounts,computers}`,
//! `src/api/ide.rs`, `src/api/ide_extensions.rs` and `src/editor_settings.rs`.
//!
//! The client reads the current server's shape strictly: a field the server always sends is
//! required here, so an answer without it fails to decode. Only the fields the server itself
//! leaves out (`skip_serializing_if`) are optional.

use http::Method;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use super::{seg, Api, ApiError, ApiResult, Raw};

/// An `Option` the server always sends, as `null` when it has no value: a missing field fails
/// to decode (serde would otherwise read it as `None`).
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d)
}

// --- owner preferences (FR-S27) -----------------------------------------------------------------

/// The language of what the server writes for the owner (`ko` or `en`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OwnerLanguage {
    #[default]
    Ko,
    En,
}

/// `GET /api/owner/preferences`: what the owner set (`time_zone` is `null` for the server's own
/// zone) and the zones the server resolves.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OwnerPreferences {
    #[serde(deserialize_with = "present")]
    pub time_zone: Option<String>,
    pub language: OwnerLanguage,
    pub effective_time_zone: String,
    pub server_time_zone: String,
}

/// `PUT /api/owner/preferences` body: `time_zone` `None` is the server's own zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnerPreferencesPut {
    pub time_zone: Option<String>,
    pub language: OwnerLanguage,
}

// --- accounts (FR-U1, FR-U2, FR-U4) -------------------------------------------------------------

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

// --- computers (FR-X3, FR-L18) ------------------------------------------------------------------

/// `GET /api/computers` entry (`ComputerStatus`, flattened `ComputerView`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerStatus {
    pub id: String,
    pub name: String,
    pub local: bool,
    /// The node's transport peer id (hex); `None` for the server's own computer, which the
    /// server leaves it out for (FR-X9h).
    #[serde(default)]
    pub peer: Option<String>,
    /// `None` when not probed (the server sends `null`).
    #[serde(deserialize_with = "present")]
    pub reachable: Option<bool>,
    /// Left out by the server when the probe found nothing wrong.
    #[serde(default)]
    pub error: Option<String>,
    /// What the node announced when probed (FR-X10a); the server leaves out what it did not send.
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub os_name: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
}

impl ComputerStatus {
    /// The OS as shown ("macOS 15.2", "Ubuntu 24.04"): name and version, else the name, else the
    /// node's `os` word; `None` when the node said nothing (FR-X10a).
    pub fn os_text(&self) -> Option<String> {
        match (&self.os_name, &self.os_version) {
            (Some(n), Some(v)) => Some(format!("{n} {v}")),
            (Some(n), None) => Some(n.clone()),
            _ => self.os.clone(),
        }
    }
}

/// Where a computer's own ports are reached, as the server reports it (FR-L18, #519).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComputerAddress {
    /// Registered with a transport address: its IP (FR-X9h).
    Host { host: String },
    /// Registered by peer id only: it has no host.
    Peer,
    /// The server's own computer: its host is the host of the app's server address.
    Server,
    /// A record that no longer resolves, or a stored identity that failed revalidation.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerView {
    pub id: String,
    pub name: String,
    pub local: bool,
    /// The node's transport peer id (hex); the server leaves it out for its own computer.
    #[serde(default)]
    pub peer: Option<String>,
    pub address: ComputerAddress,
}

/// `GET /api/sessions/{id}/computer`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CurrentComputer {
    pub session_id: String,
    pub computer: ComputerView,
    pub implicit: bool,
    pub notice_pending: bool,
    /// The computer designated for the session (FR-X3), read-only.
    #[serde(deserialize_with = "present")]
    pub designated_computer_id: Option<String>,
}

/// `PUT /api/sessions/{id}/computer` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SwitchOutcome {
    pub session_id: String,
    pub computer: ComputerView,
    pub changed: bool,
    #[serde(deserialize_with = "present")]
    pub notice: Option<String>,
}

// --- "Open IDE" (FR-L7, FR-W4c, FR-W7b) -----------------------------------------------------------

/// One "Open IDE" target (`ember-units/ember-server/src/api/ide.rs` `Target`).
///
/// The VS Code target comes as `{kind: "vscode"}` with no `available`, no `reason` and no launch
/// (SPEC `FR-W4c` (1b), INTENT D55): the server leaves `available` out for it, because VS Code is
/// always offered and its OSE starts when it is picked ([`Api::ide_vscode`]). A target without
/// `available` therefore reads as available; the other fields are the ones the server leaves out
/// when they are empty.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IdeTarget {
    /// `ember`, `vscode` or `gateway`.
    pub kind: String,
    #[serde(default = "available_when_left_out")]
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

/// `available` of the VS Code target, which the server leaves out (`FR-W4c` (1b)).
fn available_when_left_out() -> bool {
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
    pub local: bool,
    /// The registered computer's display name beside its id `name`, when the server routes the
    /// IDE through its computer registry (`server/src/api/ide.rs` `computer_name`; left out
    /// otherwise).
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
    /// The effective `default_ide` of the listing's computer (FR-W7b, INTENT D56): the server's
    /// editor settings unless that node overrides it.
    pub default_ide: EditorDefaultIde,
}

impl IdeLaunch {
    pub fn target(&self, kind: &str) -> Option<&IdeTarget> {
        self.targets.iter().find(|t| t.kind == kind)
    }
}

/// `http://127.0.0.1:9000/` becomes `127.0.0.1:9000`; a bare `host:port` is kept.
pub fn host_port(endpoint: &str) -> String {
    let rest = endpoint.split_once("://").map_or(endpoint, |(_, r)| r);
    rest.trim_end_matches('/').to_string()
}

// --- agents (FR-L20, FR-S8) -----------------------------------------------------------------------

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
    /// The API-key provider whose key the proxy takes, by id (FR-U6).
    #[serde(default)]
    pub proxy_provider: Option<String>,
}

/// A profile whose model proxy the server cannot reach.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DownProxy {
    pub id: String,
    pub name: String,
    pub proxy: String,
}

#[derive(Deserialize)]
struct DownProxies {
    profiles: Vec<DownProxy>,
}

#[derive(Deserialize)]
struct CreatedProvider {
    id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct ProfilesResponse {
    #[serde(default)]
    profiles: Vec<ServerProfile>,
}

// --- extensions (FR-L31.14) -----------------------------------------------------------------------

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

/// The built-in market's id (FR-L31.14a).
pub const OPEN_VSX_MARKET: &str = "openvsx";

/// One market of the extensions panel (`GET /api/ide/markets`, FR-L31.14a).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct IdeMarket {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub removable: bool,
}

/// `GET /api/ide/markets`: Open VSX first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct IdeMarkets {
    #[serde(default)]
    pub markets: Vec<IdeMarket>,
}

/// The search path for `market` (no parameter for Open VSX).
pub fn extension_search_path(q: &str, offset: u64, market: &str) -> String {
    let mut path = format!("/ide/extensions/search?q={}&offset={offset}", seg(q));
    if market != OPEN_VSX_MARKET {
        path.push_str(&format!("&market={}", seg(market)));
    }
    path
}

/// `/ide/markets/{id}`.
pub fn market_path(id: &str) -> String {
    format!("/ide/markets/{}", seg(id))
}

/// The body of an install: the id, and the market it was found in unless that is Open VSX, which
/// the OSE asks itself (FR-L31.14a (4)).
pub fn extension_install_body(id: &str, market: &str) -> Value {
    if market == OPEN_VSX_MARKET {
        json!({ "id": id })
    } else {
        json!({ "id": id, "market": market })
    }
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

// --- editor settings (FR-W7, FR-W7a, FR-W7b, INTENT D56) -----------------------------------------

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

/// The DarkPyonix theme extension, always in the extension set (FR-W6; the server puts it back
/// when a record, a save or an override leaves it out, as `ember-network`'s `THEME_EXTENSION`).
pub const THEME_EXTENSION: &str = "DarkPyonix.vscode-darkpyonix-theme";

/// The server's editor settings record (`GET`/`PUT /api/editor/settings`, FR-W7). The server
/// sends every field, so each is required here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorSettings {
    pub editor_server: EditorServerKind,
    /// The manual script's text, shown to the owner before it is saved; required for
    /// `manual_script`.
    #[serde(deserialize_with = "present")]
    pub script: Option<String>,
    /// The owner accepted the VS Code Server licence; required for `vscode`.
    pub vscode_license_accepted: bool,
    /// Who accepted it, set by the server; never sent back.
    #[serde(skip_serializing, deserialize_with = "present")]
    pub vscode_license_accepted_by: Option<String>,
    /// When it was accepted (ms since the epoch), set by the server; never sent back.
    #[serde(skip_serializing, deserialize_with = "present")]
    pub vscode_license_accepted_at: Option<i64>,
    pub extensions: Vec<EditorExtension>,
    pub theme: String,
    pub default_ide: EditorDefaultIde,
    /// Room for later editor defaults, passed on to the manager's presets.
    pub settings: serde_json::Map<String, serde_json::Value>,
}

/// A fresh server's record, as `ember-server`'s `EditorSettings::default` makes it.
impl Default for EditorSettings {
    fn default() -> Self {
        EditorSettings {
            editor_server: EditorServerKind::default(),
            script: None,
            vscode_license_accepted: false,
            vscode_license_accepted_by: None,
            vscode_license_accepted_at: None,
            extensions: vec![EditorExtension { id: THEME_EXTENSION.to_string(), version: None }],
            theme: DEFAULT_EDITOR_THEME.to_string(),
            default_ide: EditorDefaultIde::default(),
            settings: serde_json::Map::new(),
        }
    }
}

/// A node's overrides (FR-W7a): the record's fields, each absent (or `null`) to inherit the
/// server's value. The server sends only the present ones (`skip_serializing_if`), so every
/// field is optional here, and only the present ones are sent.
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

/// One field of an [`ApplyReport`]: applied, or why not (the node leaves `reason` out when the
/// field was applied). `pending` marks a field kept for later, as when VS Code was never started
/// on the computer and the settings wait for its next start (FR-W6); an older node leaves it out.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FieldApply {
    pub applied: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub pending: bool,
}

/// What the node reported after applying its effective settings through its manager
/// (FR-W7a, `ember-node`'s `ApplyReport`): when, and per field (`editor_server`, `extensions`,
/// `theme`, `settings`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ApplyReport {
    pub applied_at: i64,
    pub fields: std::collections::BTreeMap<String, FieldApply>,
}

/// The fields an [`ApplyReport`] names, in the order the computer's page shows them.
pub const APPLY_FIELDS: [&str; 4] = ["editor_server", "extensions", "theme", "settings"];

/// `GET`/`PUT /api/computers/{id}/editor/settings`: the node's overrides, its effective record
/// and the last apply report (`null` before the first apply). `reachable: false` when the node
/// could not be asked for a fresher report.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ComputerEditorSettings {
    pub overrides: EditorOverrides,
    pub effective: EditorSettings,
    #[serde(deserialize_with = "present")]
    pub applied: Option<ApplyReport>,
    pub reachable: bool,
}

/// What the settings show for a failed editor settings call: the server's own message (its
/// `error` text) for a refusal, else the error as it reads.
pub fn editor_error_text(e: &ApiError) -> String {
    match e {
        ApiError::Status { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// `GET`/`POST /api/computers/{id}/manager-forward` (FR-X12a): a loopback port on the main
/// server's machine that reaches the computer's DarkPyonix manager. `port` and `url` are `null`
/// while no forward is open; the server always sends every field.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ManagerForwardState {
    pub computer_id: String,
    pub open: bool,
    #[serde(deserialize_with = "present")]
    pub port: Option<u16>,
    /// `http://127.0.0.1:<port>`, an address on the main server's machine.
    #[serde(deserialize_with = "present")]
    pub url: Option<String>,
}

// --- the calls ------------------------------------------------------------------------------------

impl Api {
    /// One call below `/api`, a non-success answer as its [`ApiError`], the body decoded.
    async fn call_json<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> ApiResult<T> {
        Self::decode(self.send(method, path, body).await?)
    }

    fn to_body<T: Serialize>(value: &T) -> ApiResult<serde_json::Value> {
        serde_json::to_value(value).map_err(|e| ApiError::Decode(e.to_string()))
    }

    pub async fn accounts(&self) -> ApiResult<Vec<Account>> {
        self.call_json(Method::GET, "/accounts", None).await
    }

    /// `POST /api/accounts/{id}/default`: the per-agent default account (FR-U1, FR-L17).
    pub async fn set_default_account(&self, id: &str) -> ApiResult<Account> {
        self.call_json(Method::POST, &default_path(id), None).await
    }

    /// `POST /api/accounts`: a new account with its own config directory and the login command.
    pub async fn create_account(&self, agent: &str, label: &str) -> ApiResult<AccountWithLogin> {
        self.call_json(Method::POST, "/accounts", Some(create_account_body(agent, label))).await
    }

    /// `POST /api/accounts/{id}/check`: runs the agent's status command, records and returns it.
    pub async fn check_account(&self, id: &str) -> ApiResult<AccountWithLogin> {
        self.call_json(Method::POST, &check_path(id), None).await
    }

    /// ChatGPT plan accounts; an error (404 when sign-in is off, e.g. hosted) means none.
    pub async fn chatgpt_accounts(&self) -> ApiResult<Vec<ChatGptAccount>> {
        self.call_json(Method::GET, "/chatgpt/accounts", None).await
    }

    /// `probe = false` answers at once with `reachable: None`; `true` asks every node.
    pub async fn computers(&self, probe: bool) -> ApiResult<Vec<ComputerStatus>> {
        self.call_json(Method::GET, &format!("/computers?probe={probe}"), None).await
    }

    pub async fn session_computer(&self, id: &str) -> ApiResult<CurrentComputer> {
        self.call_json(Method::GET, &format!("/sessions/{}/computer", seg(id)), None).await
    }

    pub async fn switch_computer(&self, id: &str, computer_id: &str) -> ApiResult<SwitchOutcome> {
        let body = json!({ "computer_id": computer_id });
        self.call_json(Method::PUT, &format!("/sessions/{}/computer", seg(id)), Some(body)).await
    }

    pub async fn ide_targets(&self, id: &str, computer: Option<&str>) -> ApiResult<IdeLaunch> {
        self.call_json(Method::GET, &ide_targets_path(id, computer), None).await
    }

    /// `POST /api/sessions/{id}/ide/vscode[?computer=]`: starts or reuses the folder's VS Code OSE
    /// and answers its relay launch (SPEC `FR-W4c` (1c), INTENT D55). Called when VS Code is
    /// picked; a 502, 503 or 404 carries the server's `{code, error}`, whose `error` is the
    /// message.
    pub async fn ide_vscode(&self, id: &str, computer: Option<&str>) -> ApiResult<VsCodeLaunch> {
        self.call_json(Method::POST, &ide_vscode_path(id, computer), None).await
    }

    /// `POST /api/sessions/{id}/agents`: 에이전트 만들기 on a 지식 conversation (FR-S19 (3)).
    /// Every call makes another agent.
    pub async fn make_agent(&self, session: &str, name: &str, instructions: &str) -> ApiResult<KnowledgeAgent> {
        let body = json!({ "name": name, "instructions": instructions });
        self.call_json(Method::POST, &conversation_agents_path(session), Some(body)).await
    }

    /// `GET /api/sessions/{id}/agents`: the agents made from a 지식 conversation, oldest first.
    pub async fn conversation_agents(&self, session: &str) -> ApiResult<Vec<KnowledgeAgent>> {
        let r: KnowledgeAgentsResponse = self.call_json(Method::GET, &conversation_agents_path(session), None).await?;
        Ok(r.agents)
    }

    /// `GET /api/knowledge-agents[?project=]`: the agents made from 지식 conversations, of one
    /// project or of all (FR-S19 (3)): what the project screen and the Agents screen list.
    pub async fn knowledge_agents(&self, project: Option<&str>) -> ApiResult<Vec<KnowledgeAgent>> {
        let path = match project {
            Some(p) => format!("/knowledge-agents?project={}", seg(p)),
            None => "/knowledge-agents".to_string(),
        };
        let r: KnowledgeAgentsResponse = self.call_json(Method::GET, &path, None).await?;
        Ok(r.agents)
    }

    /// `GET /api/agents/defaults`: global new-member defaults (`새 팀원 기본값`, FR-L20, #481, #670).
    pub async fn agent_defaults(&self) -> ApiResult<AgentDefaults> {
        self.call_json(Method::GET, "/agents/defaults", None).await
    }

    /// `PUT /api/agents/defaults`: save global new-member defaults (FR-L20, #481, #670).
    pub async fn put_agent_defaults(&self, defaults: &AgentDefaults) -> ApiResult<AgentDefaults> {
        self.call_json(Method::PUT, "/agents/defaults", Some(Self::to_body(defaults)?)).await
    }

    /// `GET /api/agents/settings`: per-harness settings (`mem_limit_mb`, FR-L20, FR-S8).
    pub async fn agent_settings(&self) -> ApiResult<AgentSettingsResponse> {
        self.call_json(Method::GET, "/agents/settings", None).await
    }

    /// `PUT /api/agents/{agent}/settings` with some of `mem_limit_mb`, `shim`, `sandbox`,
    /// `default_profile`, `model`, `effort` and `mode` (`null` clears; FR-L20, FR-L20c, FR-S8).
    /// An owner route. Answers every setting of the agent.
    pub async fn put_agent_settings(&self, agent: &str, patch: serde_json::Value) -> ApiResult<AgentHarnessSettings> {
        self.call_json(Method::PUT, &agent_settings_path(agent), Some(patch)).await
    }

    /// `GET /api/agents/models`: each agent's models, efforts and modes (FR-L20e).
    pub async fn agent_models(&self) -> ApiResult<Vec<AgentModels>> {
        let r: AgentModelsResponse = self.call_json(Method::GET, "/agents/models", None).await?;
        Ok(r.agents)
    }

    /// `GET /api/agents/profiles` (FR-L17, FR-L20d).
    pub async fn agent_profiles(&self) -> ApiResult<Vec<ServerProfile>> {
        let r: ProfilesResponse = self.call_json(Method::GET, "/agents/profiles", None).await?;
        Ok(r.profiles)
    }

    /// `PUT /api/agents/profiles/{id}`: create or replace (FR-L20d). An owner route.
    pub async fn put_agent_profile(&self, profile: &ServerProfile) -> ApiResult<ServerProfile> {
        let path = format!("/agents/profiles/{}", seg(&profile.id));
        self.call_json(Method::PUT, &path, Some(Self::to_body(profile)?)).await
    }

    /// `GET /api/agents/unreachable-proxies`: the profiles whose model proxy does not answer (FR-U6).
    pub async fn unreachable_proxies(&self) -> ApiResult<Vec<DownProxy>> {
        let r: DownProxies = self.call_json(Method::GET, "/agents/unreachable-proxies", None).await?;
        Ok(r.profiles)
    }

    /// `POST /api/providers`: seals the key of a profile's model proxy on the server (FR-U6) and
    /// returns its id. An owner route; no answer holds the key.
    pub async fn create_proxy_key(&self, label: &str, key: &str) -> ApiResult<String> {
        let body = json!({ "label": label, "kind": "model-proxy", "api_key": key });
        let made: CreatedProvider = self.call_json(Method::POST, "/providers", Some(body)).await?;
        Ok(made.id)
    }

    /// `DELETE /api/providers/{id}`. An owner route; a key a profile names is 409.
    pub async fn delete_provider(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &format!("/providers/{}", seg(id)), None).await?)?;
        Ok(())
    }

    /// `DELETE /api/agents/profiles/{id}` (FR-L20d). An owner route; a harness default is 409.
    pub async fn delete_agent_profile(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &format!("/agents/profiles/{}", seg(id)), None).await?)?;
        Ok(())
    }

    /// `GET /api/ide/extensions/search`: the server asks Open VSX; the client never does
    /// (FR-L31.14, `ember-units/ember-server/src/api/ide_extensions.rs`).
    pub async fn ide_extension_search(&self, q: &str, offset: u64, market: &str) -> ApiResult<GallerySearch> {
        self.call_json(Method::GET, &extension_search_path(q, offset, market), None).await
    }

    /// `GET /api/ide/markets` (FR-L31.14a).
    pub async fn ide_markets(&self) -> ApiResult<IdeMarkets> {
        self.call_json(Method::GET, "/ide/markets", None).await
    }

    /// `POST /api/ide/markets` (owner). A refusal is a 400 whose message names the reason.
    pub async fn add_ide_market(&self, name: &str, url: &str) -> ApiResult<IdeMarket> {
        self.call_json(Method::POST, "/ide/markets", Some(json!({ "name": name, "url": url }))).await
    }

    /// `DELETE /api/ide/markets/{id}` (owner).
    pub async fn remove_ide_market(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &market_path(id), None).await?)?;
        Ok(())
    }

    /// `POST /api/computers/{id}/ide/extensions` with the id and its market, no version: the
    /// newest one is installed. Answers what the command printed.
    pub async fn ide_extension_install(&self, computer: &str, id: &str, market: &str) -> ApiResult<String> {
        let raw = self.send(Method::POST, &extensions_path(computer), Some(extension_install_body(id, market))).await?;
        extension_output(raw)
    }

    /// `DELETE /api/computers/{id}/ide/extensions/{publisher.name}`. Answers what the command printed.
    pub async fn ide_extension_uninstall(&self, computer: &str, id: &str) -> ApiResult<String> {
        let path = format!("{}/{}", extensions_path(computer), seg(id));
        extension_output(self.send(Method::DELETE, &path, None).await?)
    }

    /// `GET /api/owner/preferences` (an owner route, FR-S27).
    pub async fn owner_preferences(&self) -> ApiResult<OwnerPreferences> {
        self.call_json(Method::GET, OWNER_PREFERENCES_PATH, None).await
    }

    /// `PUT /api/owner/preferences` (an owner route, FR-S27): answers the GET body. A 400
    /// carries the server's reason.
    pub async fn put_owner_preferences(&self, prefs: &OwnerPreferencesPut) -> ApiResult<OwnerPreferences> {
        self.call_json(Method::PUT, OWNER_PREFERENCES_PATH, Some(Self::to_body(prefs)?)).await
    }

    /// `GET /api/editor/settings`.
    pub async fn editor_settings(&self) -> ApiResult<EditorSettings> {
        self.call_json(Method::GET, EDITOR_SETTINGS_PATH, None).await
    }

    /// `PUT /api/editor/settings` (an owner route, FR-S12): the whole record; answers the saved
    /// one. A 400 carries the server's reason.
    pub async fn put_editor_settings(&self, settings: &EditorSettings) -> ApiResult<EditorSettings> {
        self.call_json(Method::PUT, EDITOR_SETTINGS_PATH, Some(Self::to_body(settings)?)).await
    }

    /// `GET /api/computers/{id}/editor/settings` (`local` is this server's own machine).
    pub async fn computer_editor_settings(&self, id: &str) -> ApiResult<ComputerEditorSettings> {
        self.call_json(Method::GET, &computer_editor_settings_path(id), None).await
    }

    /// `PUT /api/computers/{id}/editor/settings` (an owner route): the node's overrides; the
    /// server applies them to that computer and answers the GET body.
    pub async fn put_computer_editor_settings(
        &self,
        id: &str,
        overrides: &EditorOverrides,
    ) -> ApiResult<ComputerEditorSettings> {
        self.call_json(Method::PUT, &computer_editor_settings_path(id), Some(Self::to_body(overrides)?)).await
    }

    /// `GET /api/computers/{id}/manager-forward` (FR-X12a): whether a forward is open, and where.
    pub async fn manager_forward(&self, id: &str) -> ApiResult<ManagerForwardState> {
        self.call_json(Method::GET, &manager_forward_path(id), None).await
    }

    /// `POST /api/computers/{id}/manager-forward` (an owner route): opens the forward, or answers
    /// the one already open. A node without a manager is 409 `manager_not_installed`, one whose
    /// manager does not answer 502 `manager_unreachable`.
    pub async fn open_manager_forward(&self, id: &str) -> ApiResult<ManagerForwardState> {
        self.call_json(Method::POST, &manager_forward_path(id), None).await
    }

    /// `DELETE /api/computers/{id}/manager-forward` (an owner route): closes the forward; 204
    /// whether or not one was open.
    pub async fn close_manager_forward(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &manager_forward_path(id), None).await?)?;
        Ok(())
    }
}

/// The `output` of an install or uninstall answer; a failure keeps the command's output in its
/// message ([`extension_failure`]).
fn extension_output(raw: Raw) -> ApiResult<String> {
    if !raw.status.is_success() {
        return Err(extension_failure(raw));
    }
    let v: serde_json::Value = serde_json::from_slice(&raw.body).unwrap_or_default();
    Ok(v.get("output").and_then(|o| o.as_str()).unwrap_or_default().to_string())
}

/// How many characters of a failed command's output the message keeps (its end, where the
/// reason is).
const EXTENSION_OUTPUT_TAIL: usize = 600;

/// The error for a failed install or uninstall: the error of any other call, with the end of
/// the command's `output` after the server's `error` text.
fn extension_failure(raw: Raw) -> ApiError {
    let output = serde_json::from_slice::<serde_json::Value>(&raw.body)
        .ok()
        .and_then(|v| {
            // Ember's top-level `output`, or the manager's `error.data.output`.
            v.get("output")
                .or_else(|| v.pointer("/error/data/output"))
                .and_then(|o| o.as_str())
                .map(|o| o.trim().to_string())
        })
        .unwrap_or_default();
    let error = match Api::check(raw) {
        Err(e) => e,
        Ok(raw) => return ApiError::Status { status: raw.status.as_u16(), message: String::new(), code: None },
    };
    match error {
        ApiError::Status { status, message, code } if !output.is_empty() => {
            let skip = output.chars().count().saturating_sub(EXTENSION_OUTPUT_TAIL);
            let tail: String = output.chars().skip(skip).collect();
            ApiError::Status { status, message: format!("{message}\n{tail}"), code }
        }
        other => other,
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

fn extensions_path(computer: &str) -> String {
    format!("/computers/{}/ide/extensions", seg(computer))
}

const EDITOR_SETTINGS_PATH: &str = "/editor/settings";

const OWNER_PREFERENCES_PATH: &str = "/owner/preferences";

fn computer_editor_settings_path(id: &str) -> String {
    format!("/computers/{}/editor/settings", seg(id))
}

fn manager_forward_path(id: &str) -> String {
    format!("/computers/{}/manager-forward", seg(id))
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

#[cfg(test)]
mod tests {
    use super::*;
    use http::StatusCode;
    use hyper::body::Bytes;

    /// FR-L31.14a (#1483): the market list as the server sends it, and a search names its market
    /// by id (none for Open VSX, the default).
    #[test]
    fn fr_l31_14a_markets_decode_and_a_search_names_its_market() {
        let list: IdeMarkets = serde_json::from_value(json!({ "markets": [
            { "id": "openvsx", "name": "Open VSX", "url": "https://open-vsx.org", "removable": false },
            { "id": "m1", "name": "Team", "url": "https://gallery.example.com", "removable": true }
        ] }))
        .unwrap();
        assert_eq!(list.markets[0], IdeMarket { id: OPEN_VSX_MARKET.into(), name: "Open VSX".into(), url: "https://open-vsx.org".into(), removable: false });
        assert!(list.markets[1].removable);
        assert_eq!(extension_search_path("rust analyzer", 0, OPEN_VSX_MARKET), "/ide/extensions/search?q=rust%20analyzer&offset=0");
        assert_eq!(extension_search_path("x", 30, "m 1"), "/ide/extensions/search?q=x&offset=30&market=m%201");
        // An install names the market its result came from the same way.
        assert_eq!(extension_install_body("a.b", OPEN_VSX_MARKET), json!({ "id": "a.b" }));
        assert_eq!(extension_install_body("a.b", "m1"), json!({ "id": "a.b", "market": "m1" }));
        assert_eq!(market_path("m/1"), "/ide/markets/m%2F1");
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
        let with = crate::core::wire::NewSession {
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

    fn raw(status: u16, body: &str) -> Raw {
        Raw { status: StatusCode::from_u16(status).unwrap(), body: Bytes::from(body.to_string()) }
    }

    fn view(computer: serde_json::Value) -> serde_json::Result<ComputerView> {
        serde_json::from_value::<CurrentComputer>(json!({
            "session_id": "s1", "computer": computer, "implicit": false, "notice_pending": false,
            "designated_computer_id": null
        }))
        .map(|c| c.computer)
    }

    /// FR-L18 (#519): the address the server reports for a session's computer, every kind it
    /// sends; an answer without `address`, or a kind the server does not send, does not decode.
    #[test]
    fn fr_l18_computer_address_reads_every_kind_the_server_sends() {
        let with_addr = view(json!({
            "id": "c1", "name": "box", "peer": "ef01", "local": false,
            "address": { "kind": "host", "host": "192.168.0.20" }
        }))
        .unwrap();
        assert_eq!(with_addr.address, ComputerAddress::Host { host: "192.168.0.20".into() });
        let by_peer = view(json!({
            "id": "c2", "name": "gpu", "peer": "abcd", "local": false, "address": { "kind": "peer" }
        }))
        .unwrap();
        assert_eq!(by_peer.address, ComputerAddress::Peer);
        assert_eq!(by_peer.peer.as_deref(), Some("abcd"));
        let server =
            view(json!({ "id": "local", "name": "this server", "local": true, "address": { "kind": "server" } }))
                .unwrap();
        assert_eq!(server.address, ComputerAddress::Server);
        assert_eq!(server.peer, None, "the server leaves `peer` out for its own computer");
        let lost = view(json!({ "id": "c5", "name": "z", "local": false, "address": { "kind": "unknown" } })).unwrap();
        assert_eq!(lost.address, ComputerAddress::Unknown);
        assert!(view(json!({ "id": "c3", "name": "x", "local": false, "address": { "kind": "relay" } })).is_err());
        assert!(view(json!({ "id": "c4", "name": "y", "local": false })).is_err(), "no address");
    }

    /// The current server always sends a computer's `reachable` (`null` when not probed), a
    /// session computer's `implicit`, `notice_pending` and `designated_computer_id`, and a
    /// switch's `changed` and `notice`: each is required.
    #[test]
    fn fr_x3_computer_answers_require_every_field_the_server_sends() {
        let status = json!({ "id": "c1", "name": "studio", "peer": "ab12", "local": false, "reachable": null });
        let s: ComputerStatus = serde_json::from_value(status.clone()).unwrap();
        assert_eq!(s.reachable, None);
        let mut no_reachable = status;
        no_reachable.as_object_mut().unwrap().remove("reachable");
        assert!(serde_json::from_value::<ComputerStatus>(no_reachable).is_err());

        let computer = json!({ "id": "local", "name": "n", "local": true, "address": { "kind": "server" } });
        let current = json!({ "session_id": "s", "computer": computer, "implicit": true, "notice_pending": false,
            "designated_computer_id": null });
        assert!(serde_json::from_value::<CurrentComputer>(current.clone()).unwrap().implicit);
        for field in ["implicit", "notice_pending", "designated_computer_id"] {
            let mut v = current.clone();
            v.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<CurrentComputer>(v).is_err(), "{field}");
        }
        let switched = json!({ "session_id": "s", "computer": computer, "changed": true, "notice": null });
        assert!(serde_json::from_value::<SwitchOutcome>(switched.clone()).unwrap().changed);
        for field in ["changed", "notice"] {
            let mut v = switched.clone();
            v.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<SwitchOutcome>(v).is_err(), "{field}");
        }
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

    /// SPEC FR-W7: the record's paths, a fresh server's record, and a full round trip. The
    /// server sends every field, so an answer missing one does not decode; the server's licence
    /// fields are read, never sent.
    #[test]
    fn fr_w7_editor_settings_paths_defaults_and_round_trip() {
        assert_eq!(EDITOR_SETTINGS_PATH, "/editor/settings");
        assert_eq!(computer_editor_settings_path("local"), "/computers/local/editor/settings");
        assert_eq!(computer_editor_settings_path("a/b"), "/computers/a%2Fb/editor/settings");

        let fresh = EditorSettings::default();
        assert_eq!(
            serde_json::to_value(&fresh).unwrap(),
            json!({ "editor_server": "code_ose", "script": null, "vscode_license_accepted": false,
                "extensions": [{ "id": "DarkPyonix.vscode-darkpyonix-theme" }], "theme": "DarkPyonix Dark",
                "default_ide": "ember", "settings": {} })
        );
        assert!(serde_json::from_value::<EditorSettings>(json!({})).is_err(), "an answer with no fields");

        let wire = json!({
            "editor_server": "manual_script", "script": "#!/bin/sh\nexec my-serve-web\n",
            "vscode_license_accepted": true, "vscode_license_accepted_by": "brew",
            "vscode_license_accepted_at": 1795559536184_i64,
            "extensions": [{ "id": "rust-lang.rust-analyzer", "version": "0.4.1" }, { "id": "a.b" }],
            "theme": "Default Dark Modern", "default_ide": "gateway", "settings": { "editor.fontSize": 14 },
            "later_field": 1
        });
        let rec: EditorSettings = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(rec.editor_server, EditorServerKind::ManualScript);
        assert_eq!(rec.script.as_deref(), Some("#!/bin/sh\nexec my-serve-web\n"));
        assert_eq!(rec.vscode_license_accepted_by.as_deref(), Some("brew"));
        assert_eq!(rec.vscode_license_accepted_at, Some(1795559536184));
        assert_eq!(rec.extensions[1], EditorExtension { id: "a.b".into(), version: None });
        assert_eq!(rec.default_ide, EditorDefaultIde::Gateway);
        for field in ["editor_server", "script", "vscode_license_accepted", "vscode_license_accepted_by",
            "vscode_license_accepted_at", "extensions", "theme", "default_ide", "settings"]
        {
            let mut v = wire.clone();
            v.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<EditorSettings>(v).is_err(), "{field}");
        }
        let sent = serde_json::to_value(&rec).unwrap();
        assert!(sent.get("vscode_license_accepted_by").is_none() && sent.get("vscode_license_accepted_at").is_none(), "{sent}");
        assert_eq!(sent["extensions"], json!([{ "id": "rust-lang.rust-analyzer", "version": "0.4.1" }, { "id": "a.b" }]));
        assert_eq!(sent["settings"], json!({ "editor.fontSize": 14 }));
        let mut back = sent;
        back["vscode_license_accepted_by"] = json!(null);
        back["vscode_license_accepted_at"] = json!(null);
        let back: EditorSettings = serde_json::from_value(back).unwrap();
        assert_eq!(back, EditorSettings { vscode_license_accepted_by: None, vscode_license_accepted_at: None, ..rec });
        for (k, want) in [("code_ose", EditorServerKind::CodeOse), ("vscode", EditorServerKind::Vscode), ("manual_script", EditorServerKind::ManualScript)] {
            assert_eq!(serde_json::from_value::<EditorServerKind>(json!(k)).unwrap(), want);
        }
    }

    /// SPEC FR-W6 ([leader, 2026-12-03, #1235]): a fresh record holds the DarkPyonix theme
    /// extension, and a report field may be pending (kept until VS Code next starts); an older
    /// node's field without `pending` is not pending.
    #[test]
    fn fr_w6_theme_in_the_fresh_set_and_pending_fields() {
        assert_eq!(THEME_EXTENSION, "DarkPyonix.vscode-darkpyonix-theme");
        assert_eq!(EditorSettings::default().extensions, vec![EditorExtension { id: THEME_EXTENSION.into(), version: None }]);
        let f: FieldApply = serde_json::from_value(json!({ "applied": false, "pending": true, "reason": "r" })).unwrap();
        assert_eq!(f, FieldApply { applied: false, reason: Some("r".into()), pending: true });
        let older: FieldApply = serde_json::from_value(json!({ "applied": true })).unwrap();
        assert_eq!(older, FieldApply { applied: true, reason: None, pending: false });
    }

    /// SPEC FR-W7: the two PUTs carry the owner key and the GETs do not (FR-S12); a refusal shows
    /// the server's message.
    #[test]
    fn fr_w7_the_editor_settings_puts_are_owner_routes() {
        use crate::core::owner::OwnerKey;
        let api = Api::with_token("http://127.0.0.1:1", None).unwrap();
        assert!(api.set_owner_key(Some(&OwnerKey::new("eok_app_key"))));
        assert!(api.owner_header(&Method::PUT, EDITOR_SETTINGS_PATH).is_some());
        assert!(api.owner_header(&Method::PUT, &computer_editor_settings_path("c1")).is_some());
        assert!(api.owner_header(&Method::GET, EDITOR_SETTINGS_PATH).is_none());
        assert!(api.owner_header(&Method::GET, &computer_editor_settings_path("c1")).is_none());
        let e = Api::check(raw(400, &json!({ "error": "manual_script needs a script" }).to_string())).unwrap_err();
        assert_eq!(editor_error_text(&e), "manual_script needs a script");
        let e = Api::check(raw(403, r#"{"code":"owner_required","error":"this route needs owner presence"}"#)).unwrap_err();
        assert!(e.is_owner_required());
    }

    /// SPEC FR-W7a: overrides send only their present fields, `null` inherits, and the computer's
    /// answer carries the per-field report. The server always sends `overrides`, `effective`,
    /// `applied` (`null` before the first apply) and `reachable`.
    #[test]
    fn fr_w7_computer_editor_settings_overrides_and_report() {
        assert_eq!(serde_json::to_value(EditorOverrides::default()).unwrap(), json!({}));
        let o = EditorOverrides { theme: Some("Light".into()), default_ide: Some(EditorDefaultIde::Ember), ..Default::default() };
        assert_eq!(serde_json::to_value(&o).unwrap(), json!({ "theme": "Light", "default_ide": "ember" }));
        let parsed: EditorOverrides = serde_json::from_value(json!({ "theme": null, "extensions": [] })).unwrap();
        assert_eq!(parsed, EditorOverrides { extensions: Some(vec![]), ..Default::default() });

        let mut effective = serde_json::to_value(EditorSettings::default()).unwrap();
        effective["editor_server"] = json!("vscode");
        effective["vscode_license_accepted_by"] = json!(null);
        effective["vscode_license_accepted_at"] = json!(null);
        let answer = json!({
            "overrides": { "default_ide": "ember" },
            "effective": effective,
            "applied": { "applied_at": 1795559536184_i64, "fields": {
                "editor_server": { "applied": true },
                "extensions": { "applied": false, "reason": "확장을 설치하지 못했습니다: fail.ext was not installed" },
                "theme": { "applied": false, "pending": true, "reason": "VS Code를 다음에 시작할 때 적용합니다" } } },
            "reachable": false
        });
        let c: ComputerEditorSettings = serde_json::from_value(answer.clone()).unwrap();
        assert_eq!(c.overrides.default_ide, Some(EditorDefaultIde::Ember));
        assert_eq!(c.effective.editor_server, EditorServerKind::Vscode);
        assert_eq!(c.effective.theme, DEFAULT_EDITOR_THEME);
        let r = c.applied.as_ref().unwrap();
        assert_eq!(r.applied_at, 1795559536184);
        assert!(r.fields["editor_server"].applied);
        assert_eq!(r.fields["extensions"].reason.as_deref(), Some("확장을 설치하지 못했습니다: fail.ext was not installed"));
        assert!(!r.fields["editor_server"].pending && !r.fields["extensions"].pending, "pending defaults to false");
        assert!(r.fields["theme"].pending && !r.fields["theme"].applied);
        assert!(!c.reachable);
        let mut never = answer.clone();
        never["applied"] = json!(null);
        assert!(serde_json::from_value::<ComputerEditorSettings>(never).unwrap().applied.is_none());
        for field in ["overrides", "effective", "applied", "reachable"] {
            let mut v = answer.clone();
            v.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<ComputerEditorSettings>(v).is_err(), "{field}");
        }
        let mut no_time = answer;
        no_time["applied"].as_object_mut().unwrap().remove("applied_at");
        assert!(serde_json::from_value::<ComputerEditorSettings>(no_time).is_err(), "applied_at");
    }

    /// SPEC FR-X12a: the forward's path, the owner key on `POST` and `DELETE` only (FR-S12), and
    /// both bodies; the server always sends `port` and `url`, `null` while closed.
    #[test]
    fn fr_x12_manager_forward_path_owner_key_and_bodies() {
        use crate::core::owner::OwnerKey;
        assert_eq!(manager_forward_path("local"), "/computers/local/manager-forward");
        assert_eq!(manager_forward_path("a/b"), "/computers/a%2Fb/manager-forward");
        let api = Api::with_token("http://127.0.0.1:1", None).unwrap();
        assert!(api.set_owner_key(Some(&OwnerKey::new("eok_app_key"))));
        assert!(api.owner_header(&Method::POST, &manager_forward_path("c1")).is_some());
        assert!(api.owner_header(&Method::DELETE, &manager_forward_path("c1")).is_some());
        assert!(api.owner_header(&Method::GET, &manager_forward_path("c1")).is_none());

        let open: ManagerForwardState = serde_json::from_value(json!({
            "computer_id": "c1", "open": true, "port": 40123, "url": "http://127.0.0.1:40123"
        }))
        .unwrap();
        assert_eq!(
            open,
            ManagerForwardState {
                computer_id: "c1".into(),
                open: true,
                port: Some(40123),
                url: Some("http://127.0.0.1:40123".into()),
            }
        );
        let closed = json!({ "computer_id": "c1", "open": false, "port": null, "url": null });
        let c: ManagerForwardState = serde_json::from_value(closed.clone()).unwrap();
        assert!(!c.open && c.port.is_none() && c.url.is_none());
        for field in ["computer_id", "open", "port", "url"] {
            let mut v = closed.clone();
            v.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<ManagerForwardState>(v).is_err(), "{field}");
        }
        let e = Api::check(raw(409, r#"{"code":"manager_not_installed","error":"the computer has no DarkPyonix manager"}"#))
            .unwrap_err();
        assert!(matches!(&e, ApiError::Status { status: 409, code: Some(c), .. } if c == "manager_not_installed"));
        assert_eq!(editor_error_text(&e), "the computer has no DarkPyonix manager");
    }

    /// SPEC FR-W7b: the IDE listing carries the computer's `default_ide`; the server always
    /// sends it, so a listing without it, or with an IDE the server does not name, does not
    /// decode.
    #[test]
    fn fr_w7b_the_ide_listing_carries_the_default_ide() {
        let base = json!({ "session": "s", "project": "p", "folder": "/w", "computer": { "name": "c", "local": true }, "targets": [] });
        let mut with = base.clone();
        with["default_ide"] = json!("vscode");
        let l: IdeLaunch = serde_json::from_value(with).unwrap();
        assert_eq!(l.default_ide, EditorDefaultIde::Vscode);
        assert!(serde_json::from_value::<IdeLaunch>(base.clone()).is_err(), "no default_ide");
        let mut unknown = base;
        unknown["default_ide"] = json!("cursor");
        assert!(serde_json::from_value::<IdeLaunch>(unknown).is_err());
    }

    #[test]
    fn fr_l31_14_a_failed_install_keeps_the_end_of_the_command_output() {
        let long = format!("{}Extension 'a.b' not found.", "x".repeat(2000));
        let body = json!({ "error": "install failed: exit status: 1", "installed": false, "id": "a.b", "output": long }).to_string();
        match extension_failure(raw(502, &body)) {
            ApiError::Status { status, message, .. } => {
                assert_eq!(status, 502);
                assert!(message.starts_with("install failed: exit status: 1\n"), "{message}");
                assert!(message.ends_with("Extension 'a.b' not found."));
                assert!(message.chars().count() <= 31 + EXTENSION_OUTPUT_TAIL, "{}", message.chars().count());
            }
            other => panic!("{other:?}"),
        }
        // No output: the server's error text alone. 401 stays an authentication failure.
        match extension_failure(raw(409, &json!({ "error": "busy" }).to_string())) {
            ApiError::Status { message, .. } => assert_eq!(message, "busy"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(extension_failure(raw(401, &json!({ "error": "no", "output": "x" }).to_string())), ApiError::Unauthorized(_)));
    }

    #[test]
    fn fr_w4c_a_manager_refusal_shows_its_message_and_the_end_of_the_output() {
        // The DarkPyonix manager's error shape, passed through by the node unchanged (FR-M10).
        let body = json!({ "error": { "code": "extension_failed", "message": "a.b was not installed",
            "data": { "id": "a.b", "output": "Extension 'a.b' not found." } } })
        .to_string();
        match extension_failure(raw(422, &body)) {
            ApiError::Status { status, message, .. } => {
                assert_eq!(status, 422);
                assert_eq!(message, "a.b was not installed\nExtension 'a.b' not found.");
            }
            other => panic!("{other:?}"),
        }
        // A 204 with no body is a success with no output (the manager's uninstall).
        assert_eq!(extension_output(raw(204, "")).unwrap(), "");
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

    /// The claimed owner key goes on owner routes only, the paths below are the ones these calls
    /// send, and a 403 `owner_required` is recognised (FR-S12, #842).
    #[test]
    fn fr_s12_the_owner_key_goes_on_the_account_and_settings_owner_routes_only() {
        use crate::core::owner::OwnerKey;
        let api = Api::with_token("http://127.0.0.1:1", None).unwrap();
        assert!(api.set_owner_key(Some(&OwnerKey::new("eok_app_key"))));
        for (m, path) in [
            (Method::POST, "/accounts".to_string()),
            (Method::POST, default_path("a1")),
            (Method::POST, check_path("a1")),
            (Method::PUT, agent_settings_path("codex")),
        ] {
            let v = api.owner_header(&m, &path).unwrap_or_else(|| panic!("{m} {path}"));
            assert_eq!(v, "eok_app_key");
            assert!(v.is_sensitive());
        }
        for (m, path) in [(Method::GET, "/accounts"), (Method::POST, "/sessions"), (Method::GET, "/agents/settings")] {
            assert!(api.owner_header(&m, path).is_none(), "{m} {path}");
        }
        assert!(!Api::check(raw(403, r#"{"code":"scope_denied","error":"x"}"#)).unwrap_err().is_owner_required());
        assert!(!Api::check(raw(500, "boom")).unwrap_err().is_owner_required());
        assert!(matches!(Api::check(raw(401, r#"{"error":"unauthorized"}"#)).unwrap_err(), ApiError::Unauthorized(m) if m == "unauthorized"));
    }

    #[test]
    fn fr_n9_ide_paths_encode_the_session_and_computer() {
        assert_eq!(ide_targets_path("s 1", Some("a/b")), "/sessions/s%201/ide?computer=a%2Fb");
        assert_eq!(ide_targets_path("s", None), "/sessions/s/ide");
        assert_eq!(ide_vscode_path("s 1", Some("a/b")), "/sessions/s%201/ide/vscode?computer=a%2Fb");
        assert_eq!(ide_vscode_path("s", None), "/sessions/s/ide/vscode");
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
                { "kind": "vscode" },
                { "kind": "gateway", "available": true, "url": "jetbrains-gateway://connect#type=ssh",
                  "command": ["open", "jetbrains-gateway://connect#type=ssh"] }
            ],
            "default_ide": "ember"
        }))
        .unwrap();
        assert!(ide.target("vscode").unwrap().available, "the server leaves `available` out for VS Code");
        assert!(!ide.target("ember").unwrap().available);
        assert!(
            serde_json::from_value::<IdeComputer>(json!({ "name": "local" })).is_err(),
            "the server always sends `local`"
        );

        let cs: Vec<ComputerStatus> = serde_json::from_value(json!([
            { "id": "local", "name": "This computer", "local": true, "reachable": null },
            { "id": "c1", "name": "studio", "peer": "ab12", "local": false, "reachable": false, "error": "timeout" }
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
        assert_eq!(host_port("http://127.0.0.1:9000/"), "127.0.0.1:9000");
        assert_eq!(host_port("host:1"), "host:1");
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
    fn fr_l20_defaults_and_settings_wire_shapes() {
        let d = AgentDefaults {
            agent: Some("claude-code".into()),
            model: Some("Opus 4.7".into()),
            effort: Some("High".into()),
            mode: Some("edits".into()),
        };
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v, json!({ "agent": "claude-code", "model": "Opus 4.7", "effort": "High", "mode": "edits" }));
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
            "threshold": 90, "policy": "most_left", "on_fail": "next_account", "proxy": "http://127.0.0.1:4000", "proxy_provider": "pv-1"
        }))
        .unwrap();
        assert_eq!(p.id, "pf-1");
        let body = serde_json::to_value(&p).unwrap();
        assert!(body.get("id").is_none(), "the id is the path, never the body: {body}");
        assert_eq!(body["policy"], "most_left");
        assert_eq!(body["proxy_provider"], "pv-1", "a change made here keeps the proxy's key");

        let m: AgentModelsResponse = serde_json::from_value(json!({ "agents": [
            { "agent": "codex", "models": [], "modes": ["ask", "edits", "bypass"], "error": "codex model/list timed out" },
            { "agent": "claude-code", "models": [{ "id": "opus", "name": "Opus", "efforts": ["High"], "default_effort": "High" }], "modes": ["ask"] }
        ]}))
        .unwrap();
        assert_eq!(m.agents[0].error.as_deref(), Some("codex model/list timed out"));
        assert_eq!(m.agents[1].models[0].id, "opus");
    }
}
