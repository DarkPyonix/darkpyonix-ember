//! HTTP client for the main server's `/api` (see `ember-units/ember-server/src/api/mod.rs`).
//!
//! An [`Api`] reaches the server one of two ways, behind the same methods:
//!
//! - **HTTP** ([`Api::new`]): a base URL over TCP.
//! - **Transport** ([`Api::over_transport`]): the peer-to-peer transport (SPEC `FR-N1`), dialing
//!   the server by its [`PeerAddr`] for service [`SERVER_SERVICE`]. The server admits only
//!   devices on its allow-list (`FR-N3`). Each request runs on a fresh stream of one cached
//!   connection; the push socket ([`Api::open_push`]) gets its own stream.

use crate::core::transfers::TransferTarget;
use std::fmt;
use std::sync::Arc;

use ember_network::transport::{PeerAddr, PowerState};
use ember_network::Network;
use http::{header, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;

use crate::core::wire::{
    ApprovalDecision, DailyUsage, DetectedAgent, MentionCandidate, NewSession, Project, SearchHit, SessionDetail, SessionPatch,
    QuestionAnswer, SessionRecord, StoredEvent, TeamMail, TeamMember, TeamView,
};
use crate::core::channels::{Allowance, AllowanceBody, Channel, ChannelMessage, CreatedInvite, Guest, Invite, FeedAnswer, FeedDecision, FeedItem, MentionPreview, MentionPreviewRequest, MessagesQuery, NewChannel, NewChannelMessage, ReadBody};
use crate::core::wire::{NewSchedule, Schedule, SchedulePatch, ScheduleRun};

mod admin;
pub use admin::*;
mod web;
mod vscode_extensions;
pub use vscode_extensions::*;
pub use web::*;

/// Transport service name of the server API (matches `ember_server::transport::SERVER_SERVICE`).
pub const SERVER_SERVICE: &str = "ember-server";

/// Host name used in requests over the transport (the stream already names the peer).
const PEER_HOST: &str = "ember-server";

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("request failed: {0}")]
    Transport(#[from] reqwest::Error),
    /// The peer-to-peer transport failed (dial, stream, or HTTP over a stream).
    #[error("peer connection failed: {0}")]
    Peer(String),
    #[error("server answered {status}: {message}")]
    Status { status: u16, message: String, code: Option<String> },
    /// The server answered 401: the token is missing or wrong (FR-S11). The client never retries
    /// on this, because the same token would be refused again.
    #[error("authentication failed: the server refused the token ({0})")]
    Unauthorized(String),
    /// The server answered 400 `not_a_member` (FR-T13): the message mentions names that are not
    /// members of the channel. Nothing was stored. `unknown` lists those names.
    #[error("server answered 400: {message}")]
    NotAMember { message: String, unknown: Vec<String> },
    #[error("invalid response: {0}")]
    Decode(String),
    #[error("push connection failed: {0}")]
    Push(String),
    #[error("invalid base url {0:?}")]
    BadUrl(String),
}

/// What the person sends for a question: the answers, or a skip (`{"decline":true}`).
/// `Debug` shows only the count: the values may be a password.
#[derive(Clone, PartialEq)]
pub enum QuestionReply {
    Answers(Vec<QuestionAnswer>),
    Skip,
}

impl std::fmt::Debug for QuestionReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QuestionReply::Answers(a) => write!(f, "QuestionReply::Answers({} answers, values hidden)", a.len()),
            QuestionReply::Skip => write!(f, "QuestionReply::Skip"),
        }
    }
}

/// Path of `POST /sessions/{id}/questions/{question_id}/answer`, segments encoded.
pub(crate) fn question_answer_path(id: &str, question_id: &str) -> String {
    format!("/sessions/{}/questions/{}/answer", seg(id), seg(question_id))
}

/// The request body: exactly one of `answers` or `decline` (the server refuses both or neither).
pub(crate) fn question_reply_body(reply: &QuestionReply) -> serde_json::Value {
    match reply {
        QuestionReply::Answers(a) => json!({ "answers": a }),
        QuestionReply::Skip => json!({ "decline": true }),
    }
}

/// Why sending a question's answer failed, as the card tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionCallError {
    /// 404: unknown session, or the question is not pending any more. Terminal for the card.
    Gone,
    /// 400: the answers do not fit the question.
    Invalid,
    /// 409: the session has no running agent. Terminal for the card.
    NoAgent,
    /// 401 or 403: only the owner answers.
    NotOwner,
    /// 422: the request shape is not understood (app older than the server).
    Unsupported,
    /// Anything else, including transport.
    Failed,
}

impl QuestionCallError {
    pub fn from_error(e: &ApiError) -> QuestionCallError {
        match e {
            ApiError::Unauthorized(_) => QuestionCallError::NotOwner,
            ApiError::Status { status: 404, .. } => QuestionCallError::Gone,
            ApiError::Status { status: 400, .. } | ApiError::NotAMember { .. } => QuestionCallError::Invalid,
            ApiError::Status { status: 409, .. } => QuestionCallError::NoAgent,
            ApiError::Status { status: 401 | 403, .. } => QuestionCallError::NotOwner,
            ApiError::Status { status: 422, .. } => QuestionCallError::Unsupported,
            _ => QuestionCallError::Failed,
        }
    }

    /// A card that cannot be answered any more stays disabled.
    pub fn is_terminal(self) -> bool {
        matches!(self, QuestionCallError::Gone | QuestionCallError::NoAgent)
    }
}

impl QuestionCallError {
    /// The fixed sentence for this failure. Never the server's text, which is English and could
    /// echo input.
    pub fn text_ko(self) -> &'static str {
        match self {
            QuestionCallError::Gone => "이 질문은 이미 답했거나 끝난 질문입니다.",
            QuestionCallError::Invalid => "답이 질문과 맞지 않습니다. 선택을 확인해 주세요.",
            QuestionCallError::NoAgent => "에이전트가 실행 중이 아니어서 답을 보낼 수 없습니다.",
            QuestionCallError::NotOwner => "이 질문에는 소유자만 답할 수 있습니다.",
            QuestionCallError::Unsupported => "답을 보낼 수 없습니다. 앱을 업데이트해 주세요.",
            QuestionCallError::Failed => "답을 보내지 못했습니다. 연결을 확인하고 다시 시도해 주세요.",
        }
    }
}

/// The fixed sentence for a failed answer (see [`QuestionCallError::text_ko`]).
pub fn question_error_ko(e: &ApiError) -> &'static str {
    QuestionCallError::from_error(e).text_ko()
}

/// `POST /sessions/{id}/fork` body: `{turn_seq?}` (server `ForkBody`).
pub(crate) fn fork_body(turn_seq: Option<i64>) -> serde_json::Value {
    match turn_seq {
        Some(seq) => json!({ "turn_seq": seq }),
        None => json!({}),
    }
}

impl ApiError {
    /// True for 403 `owner_required` (`FR-S12`, #784): the route needs owner presence and this
    /// client sent no live owner key. Show "owner presence lost" and claim again; do not retry
    /// in a loop, because the same call is refused until a claim is granted.
    pub fn is_owner_required(&self) -> bool {
        matches!(self, ApiError::Status { status: 403, code: Some(c), .. } if c == "owner_required")
    }

    /// True for 400 `invalid_name` (`FR-S20`): the server refused the owner name.
    pub fn is_invalid_name(&self) -> bool {
        matches!(self, ApiError::Status { status: 400, code: Some(c), .. } if c == "invalid_name")
    }

    /// True for 403 `scope_denied` (`FR-N8`, #366): over the transport, this device's scope
    /// does not allow the route. Retrying does not help; the owner changes the scope.
    pub fn is_scope_denied(&self) -> bool {
        matches!(self, ApiError::Status { status: 403, code: Some(c), .. } if c == "scope_denied")
    }

    /// The server's JSON `code` (`invalid_hours`, `not_found`, ...), when the error body had one.
    pub fn code(&self) -> Option<&str> {
        match self {
            ApiError::Status { code, .. } => code.as_deref(),
            ApiError::NotAMember { .. } => Some("not_a_member"),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            ApiError::Status { status, .. } => Some(*status),
            ApiError::Unauthorized(_) => Some(401),
            ApiError::NotAMember { .. } => Some(400),
            _ => None,
        }
    }
}

fn peer_err(e: impl fmt::Display) -> ApiError {
    ApiError::Peer(e.to_string())
}

/// A failed WebSocket upgrade: an HTTP answer keeps its status, message and `code` (as
/// [`Api`]'s other calls report them); anything else is [`ApiError::Push`].
fn socket_error(e: tokio_tungstenite::tungstenite::Error) -> ApiError {
    match e {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            let status = resp.status();
            let body = Bytes::from(resp.body().clone().unwrap_or_default());
            match Api::check(Raw { status, body }) {
                Err(e) => e,
                Ok(_) => ApiError::Push(format!("the upgrade was answered with {status}")),
            }
        }
        other => ApiError::Push(other.to_string()),
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

// ---- git (FR-G4) ---------------------------------------------------------------------------

/// One changed file of `POST /projects/{id}/git/status`. `index` and `worktree` are the
/// porcelain v2 status characters (`M`, `A`, `D`, `R`, `.`; an untracked file is `?`, `?`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitFile {
    pub path: String,
    #[serde(default)]
    pub old_path: Option<String>,
    pub index: char,
    pub worktree: char,
}

/// `POST /projects/{id}/git/status` answer.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitStatus {
    pub branch: String,
    #[serde(default)]
    pub upstream: Option<String>,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    #[serde(default)]
    pub fetched_age_secs: Option<u64>,
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default)]
    pub files: Vec<GitFile>,
}

/// `POST /projects/{id}/git/diff` answer: a unified diff.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitDiff {
    pub patch: String,
}

/// `POST /projects/{id}/git/commit` answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitCommitted {
    pub sha: String,
}

/// `POST /projects/{id}/git/fetch|pull|push` answer: what git printed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitOutput {
    #[serde(default)]
    pub output: String,
}

/// `POST /projects/{id}/git/conflicts` answer: the unmerged paths.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitConflicts {
    #[serde(default)]
    pub paths: Vec<String>,
}

/// Repository history returned by the node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLog {
    pub commits: Vec<GitLogCommit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLogCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub subject: String,
    pub refs: Vec<GitLogRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLogRef {
    pub name: String,
    pub kind: GitLogRefKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitLogRefKind {
    Branch,
    Remote,
    Tag,
    Head,
}

/// One commit with its changed files (FR-G14).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitCommitDetail {
    pub sha: String,
    pub short: String,
    pub subject: String,
    #[serde(default)]
    pub body: String,
    pub author: String,
    /// Author time, ISO 8601 strict.
    pub time: String,
    pub parents: Vec<String>,
    #[serde(default)]
    pub refs: Vec<GitLogRef>,
    #[serde(default)]
    pub files: Vec<GitCommitFile>,
    #[serde(default)]
    pub files_total: usize,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitCommitFile {
    pub path: String,
    #[serde(default)]
    pub old_path: Option<String>,
    pub status: GitCommitFileStatus,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub binary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitCommitFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

/// The new HEAD after a revert or cherry-pick (FR-G15).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitCommitApplied {
    pub new_sha: String,
}

/// The merge in progress, for the conflict screen banner (`git/merge`, FR-G16).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitMergeState {
    #[serde(default)]
    pub in_progress: bool,
    /// The branch or ref being merged in; null when unknown.
    #[serde(default)]
    pub from: Option<String>,
    /// The current branch; null on a detached HEAD.
    #[serde(default)]
    pub into: Option<String>,
    #[serde(default)]
    pub conflict_files: u32,
    /// `in_progress` with no unmerged path left.
    #[serde(default)]
    pub can_commit: bool,
}

/// The answer of `git/merge/abort` (FR-G17).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitMergeAborted {
    #[serde(default)]
    pub ok: bool,
}

/// Local branches (`POST /projects/{id}/git/branches`, FR-G9).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitBranches {
    #[serde(default)]
    pub branches: Vec<GitBranchInfo>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitBranchInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub is_current: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub upstream: Option<String>,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    #[serde(default)]
    pub last_sha: String,
    #[serde(default)]
    pub last_subject: String,
    #[serde(default)]
    pub last_time: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
}

/// The Home GitHub card (`GET /api/integrations/github`, FR-G13). A number is `None` when its
/// call failed; the card shows that as 알 수 없음.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GithubSummary {
    #[serde(default)]
    pub state: GithubState,
    /// Korean reason when `state` is not `On`.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub repos: Vec<GithubRepo>,
    #[serde(default)]
    pub totals: GithubTotals,
    /// Epoch seconds of the check.
    #[serde(default)]
    pub checked_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GithubState {
    On,
    Warn,
    #[default]
    Off,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GithubRepo {
    #[serde(default)]
    pub name_with_owner: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub open_prs: Option<u64>,
    #[serde(default)]
    pub review_requested: Option<u64>,
    /// `open_prs` stopped at the 100 limit.
    #[serde(default)]
    pub capped: bool,
    /// Last workflow runs, newest first: `success`, `failure`, `cancelled`, `pending`.
    #[serde(default)]
    pub ci: Option<Vec<String>>,
    /// Korean text of the repository's first failed call.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GithubTotals {
    /// Repositories listed; null when the state is `off` or none is listed.
    #[serde(default)]
    pub repos: Option<u64>,
    /// Sum of the known values; null when no repository gave one (never an invented 0).
    #[serde(default)]
    pub open_prs: Option<u64>,
    /// Sum of the known values; null when no repository gave one.
    #[serde(default)]
    pub review_requested: Option<u64>,
    /// Null when no run is known.
    #[serde(default)]
    pub ci_pass_percent: Option<u64>,
}

// ---- the server's Tools section (FR-S14, read by the Tools screen of FR-L38) ------------------

/// How a tool may be used in a scope: 허용 (`allow`), 요청 시 확인 (`ask`: every use waits for an
/// approval) or 차단 (`deny`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolMode {
    Allow,
    /// The mockup's default for a tool with no setting yet (`tlAcc`).
    #[default]
    Ask,
    Deny,
}

impl ToolMode {
    /// How restrictive the mode is: allow 0, ask 1, deny 2 (FR-S14).
    pub fn rank(self) -> u8 {
        match self {
            ToolMode::Allow => 0,
            ToolMode::Ask => 1,
            ToolMode::Deny => 2,
        }
    }

    pub fn is_stricter_than(self, other: ToolMode) -> bool {
        self.rank() > other.rank()
    }
}

/// The level an effective mode came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessLevel {
    /// No level was set; the tool's default applies.
    Default,
    Project,
    /// The agent kind (`claude-code`, `codex`, ...).
    Agent,
    /// One conversation session.
    Session,
}

/// The mode that applies to a session and the level it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveMode {
    pub mode: ToolMode,
    pub level: AccessLevel,
}

/// The FR-S14 rule in one place: the most restrictive of the levels that are set (any deny
/// wins, ask beats allow). An unset level takes no part; the default applies only when all three
/// are unset. A tie names the earlier level (project, then agent, then session).
pub fn effective_mode(default: ToolMode, project: Option<ToolMode>, agent: Option<ToolMode>, session: Option<ToolMode>) -> EffectiveMode {
    let mut best: Option<EffectiveMode> = None;
    for (level, mode) in [(AccessLevel::Project, project), (AccessLevel::Agent, agent), (AccessLevel::Session, session)] {
        let Some(mode) = mode else { continue };
        if best.is_none_or(|b| mode.is_stricter_than(b.mode)) {
            best = Some(EffectiveMode { mode, level });
        }
    }
    best.unwrap_or(EffectiveMode { mode: default, level: AccessLevel::Default })
}

/// What a session setting cannot loosen: the stricter of the project's and the agent's setting,
/// or `None` when neither is set.
pub fn access_cap(project: Option<ToolMode>, agent: Option<ToolMode>) -> Option<EffectiveMode> {
    if project.is_none() && agent.is_none() {
        return None;
    }
    Some(effective_mode(ToolMode::Ask, project, agent, None))
}

/// The three sections of `GET /api/tools`, in the screen's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ToolKind {
    Integration,
    McpServer,
    Cli,
}

impl ToolKind {
    pub const ALL: [ToolKind; 3] = [ToolKind::Integration, ToolKind::McpServer, ToolKind::Cli];

    /// The `{kind}` segment of `PUT /api/tools/{kind}/{id}/access`: the section's key in the
    /// `GET /api/tools` body.
    pub fn path_segment(self) -> &'static str {
        match self {
            ToolKind::Integration => "integrations",
            ToolKind::McpServer => "mcp_servers",
            ToolKind::Cli => "clis",
        }
    }
}

/// A tool's access (FR-S14): the default, used only when no level is set, and the explicit
/// modes per project id, per agent kind and per session id. A missing entry is unset and takes no
/// part ([`effective_mode`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolAccess {
    #[serde(default)]
    pub default: ToolMode,
    #[serde(default)]
    pub projects: std::collections::BTreeMap<String, ToolMode>,
    #[serde(default)]
    pub agents: std::collections::BTreeMap<String, ToolMode>,
    #[serde(default)]
    pub sessions: std::collections::BTreeMap<String, ToolMode>,
}

impl ToolAccess {
    /// The explicit mode of one level, `None` when unset. The default scope reads the default.
    pub fn level(&self, scope: AccessScope, id: &str) -> Option<ToolMode> {
        match scope {
            AccessScope::Default => Some(self.default),
            AccessScope::Project => self.projects.get(id).copied(),
            AccessScope::Agent => self.agents.get(id).copied(),
            AccessScope::Session => self.sessions.get(id).copied(),
        }
    }

    /// The mode that applies to a session in `project`, run by agent kind `agent`.
    pub fn effective(&self, project: &str, agent: &str, session: &str) -> EffectiveMode {
        effective_mode(
            self.default,
            self.projects.get(project).copied(),
            self.agents.get(agent).copied(),
            self.sessions.get(session).copied(),
        )
    }

    /// What a session in `project` with agent kind `agent` cannot loosen.
    pub fn cap(&self, project: &str, agent: &str) -> Option<EffectiveMode> {
        access_cap(self.projects.get(project).copied(), self.agents.get(agent).copied())
    }
}

/// One row of `GET /api/tools`. `id`, `name` and `access` are the contract; the other fields are
/// optional display details the screen shows when the server sends them, and unknown fields are
/// ignored.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub access: ToolAccess,
    /// A registered integration's provider: `calendar`, `slack`, `discord`, `gmail` or `github`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The endpoint that supplies the integration card data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_path: Option<String>,
    /// `on`, `warn`, `off` or `busy` when the server reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// One line under the name (an account, a transport and command, a version and path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// In the CLI & Skill kind (FR-S18): `cli` (or absent) or `skill`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_detail: Option<String>,
    /// The version the server recorded for a CLI or skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A CLI that serves a web page (FR-S21 (2)): its loopback port and path, and the screen to
    /// open while the port listens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<CliWeb>,
    /// A CLI's recommended skills as its registration reported them (FR-S18a): empty for a CLI
    /// registered without any and for every other row. A recommendation may name a skill that is
    /// not registered on this server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended_skills: Vec<RecommendedSkill>,
}

/// One recommended skill of a CLI (FR-S18a): the skill's id and display name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecommendedSkill {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// One use of an integration's agent tool set (`GET /api/tools/integrations/{id}/activity`,
/// FR-S14c): `outcome` is `allowed`, `held`, `refused` or `failed`, `at` Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IntegrationUse {
    #[serde(default)]
    pub session_id: String,
    pub tool: String,
    pub outcome: String,
    #[serde(default)]
    pub at: i64,
}

#[derive(Deserialize)]
struct IntegrationActivity {
    #[serde(default)]
    activity: Vec<IntegrationUse>,
}

/// The path of an integration's activity.
pub fn integration_activity_path(id: &str) -> String {
    format!("/tools/integrations/{}/activity", seg(id))
}

/// `POST /api/tools/clis` (FR-S18): register a CLI or a skill. A skill names its folder in
/// `server_path`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RegisterCli {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_path: Option<String>,
    pub kind_detail: &'static str,
    /// Where the CLI serves its page (FR-S21.1); a skill has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<CliWeb>,
}

/// `POST /api/tools/integrations` (owner only): register an integration on a connection the server
/// operator provisioned. `provider` is `calendar`, `slack`, `discord` or `gmail`; `connection` is
/// the provisioned connection's name. Credentials stay on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisterIntegration {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub connection: String,
}

/// `POST /api/mcp` (owner only, FR-A7): a stdio command with its arguments, or an HTTP endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisterMcp {
    pub name: String,
    /// `stdio` or `http`.
    pub transport: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl RegisterMcp {
    pub fn stdio(name: &str, command: &str, args: Vec<String>) -> Self {
        Self { name: name.into(), transport: "stdio", command: command.into(), args, url: None }
    }

    pub fn http(name: &str, url: &str) -> Self {
        Self { name: name.into(), transport: "http", command: String::new(), args: Vec::new(), url: Some(url.into()) }
    }
}

/// One block of a calendar integration's day (`GET /api/tools/integrations/{id}/metrics`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct MetricsBlock {
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
}

/// `GET /api/tools/integrations/{id}/metrics`: what the provider reports for a registered
/// integration. `state` is `connected`, `disconnected`, `reauth_required` or `unavailable`; the
/// calendar fields come only from a calendar.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct IntegrationMetrics {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub checked_at: i64,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default)]
    pub time_zone: Option<String>,
    #[serde(default)]
    pub day: Option<String>,
    #[serde(default)]
    pub meeting_count: Option<u64>,
    #[serde(default)]
    pub focus_minutes: Option<i64>,
    #[serde(default)]
    pub timeline: Vec<MetricsBlock>,
    /// Slack only (FR-S14d): approval messages delivered in the last 7 days.
    #[serde(default)]
    pub notifications_delivered: Option<u64>,
    /// Slack only (FR-S14d): approvals completed there in the last 7 days.
    #[serde(default)]
    pub approvals_completed: Option<u64>,
    /// Gmail with a weekly summary only (FR-S14g).
    #[serde(default)]
    pub summary: Option<WeeklySummary>,
}

/// Gmail's weekly usage summary (FR-S14g). `weekday` is `mon` to `sun`; the times are Unix
/// milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct WeeklySummary {
    pub weekday: String,
    pub hour: u32,
    pub time_zone: String,
    pub next_at: Option<i64>,
    pub last_sent_at: Option<i64>,
    pub last_failure: Option<SummaryFailure>,
}

/// Why the weekly summary was not sent: `reauth_required` or `unavailable`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct SummaryFailure {
    pub at: i64,
    pub code: String,
}

/// `GET /api/tools` (FR-S14): every tool on the server by kind. Credentials are never in it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolsCatalog {
    #[serde(default)]
    pub integrations: Vec<ToolEntry>,
    #[serde(default)]
    pub mcp_servers: Vec<ToolEntry>,
    #[serde(default)]
    pub clis: Vec<ToolEntry>,
}

impl ToolsCatalog {
    pub fn of(&self, kind: ToolKind) -> &[ToolEntry] {
        match kind {
            ToolKind::Integration => &self.integrations,
            ToolKind::McpServer => &self.mcp_servers,
            ToolKind::Cli => &self.clis,
        }
    }

    pub fn of_mut(&mut self, kind: ToolKind) -> &mut Vec<ToolEntry> {
        match kind {
            ToolKind::Integration => &mut self.integrations,
            ToolKind::McpServer => &mut self.mcp_servers,
            ToolKind::Cli => &mut self.clis,
        }
    }
}

/// Which level of a tool's access one edit changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessScope {
    Default,
    Project,
    Agent,
    Session,
}

/// The body of `PUT /api/tools/{kind}/{id}/access` (owner only): one scoped mode. `id` names the
/// project, the agent kind or the session and is absent for the default; `mode` null resets that
/// entry to unset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAccessEdit {
    pub scope: AccessScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub mode: Option<ToolMode>,
}

/// Path of `PUT /tools/{kind}/{id}/access`, the id encoded.
pub fn tool_access_path(kind: ToolKind, id: &str) -> String {
    format!("/tools/{}/{}/access", kind.path_segment(), seg(id))
}

/// Pull requests of the repository's GitHub remote (`POST /projects/{id}/git/prs`, FR-G8).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GitPrs {
    #[serde(default)]
    pub prs: Vec<GitPr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitPr {
    pub number: u64,
    pub title: String,
    pub state: GitPrState,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub base: String,
    /// ISO 8601 (`2026-11-05T10:00:00Z`).
    #[serde(default)]
    pub updated_at: String,
    pub review: GitPrReview,
    pub checks: GitPrChecks,
    pub merge: GitPrMerge,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitPrState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitPrReview {
    Approved,
    ChangesRequested,
    ReviewRequired,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GitPrChecks {
    #[serde(default)]
    pub passed: u32,
    #[serde(default)]
    pub failed: u32,
    #[serde(default)]
    pub pending: u32,
}

/// The merge gate: `reason` is the node's Korean text, also when `can_merge` is true.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrMerge {
    pub can_merge: bool,
    #[serde(default)]
    pub reason: String,
}

/// One pull request in full (`POST /projects/{id}/git/pr`, FR-G10). The list fields of
/// [`GitPr`] are flattened in (`checks` is the summary count); `check_runs` lists every check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitPrDetail {
    #[serde(flatten)]
    pub pr: GitPr,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub check_runs: Vec<GitPrCheck>,
    #[serde(default)]
    pub reviews: Vec<GitPrReviewItem>,
    /// Oldest first, at most the newest 50.
    #[serde(default)]
    pub comments: Vec<GitPrComment>,
    #[serde(default)]
    pub requested_reviewers: Vec<String>,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
    /// The head commit (40 hex characters) the fields describe; pass it to `git_pr_merge`.
    #[serde(default)]
    pub head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrCheck {
    pub name: String,
    pub state: GitPrCheckState,
    #[serde(default)]
    pub detail_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitPrCheckState {
    Passed,
    Failed,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitPrReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

/// A review, its body cut at 2000 characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrReviewItem {
    #[serde(default)]
    pub author: String,
    pub state: GitPrReviewState,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub submitted_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrComment {
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitPrReviewAction {
    Approve,
    RequestChanges,
    Comment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitPrMergeMethod {
    Merge,
    Squash,
    Rebase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrReviewed {
    pub number: u64,
    pub action: GitPrReviewAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrMerged {
    pub number: u64,
    pub merged: bool,
    pub method: GitPrMergeMethod,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPrCreated {
    pub number: u64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitStashEntry {
    pub index: u32,
    pub message: String,
    pub branch: String,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitConflict {
    pub blocks: Vec<GitConflictBlock>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum GitConflictBlock {
    Common { text: String },
    Conflict { ours: String, theirs: String, ours_label: String, theirs_label: String },
}

/// The `POST /projects/{id}/git/<op>` body for `diff`.
pub(crate) fn git_diff_body(path: Option<&str>, staged: bool) -> serde_json::Value {
    json!({ "path": path, "staged": staged })
}

/// The `diff` body for the whole work tree with the untracked files in the same patch.
pub(crate) fn git_diff_untracked_body() -> serde_json::Value {
    json!({ "path": null, "staged": false, "include_untracked": true })
}

/// The `POST /projects/{id}/git/commit` body.
pub(crate) fn git_commit_body(summary: &str, description: Option<&str>, amend: bool) -> serde_json::Value {
    json!({ "summary": summary, "description": description, "amend": amend })
}

/// `GET /health`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Health {
    pub ok: bool,
}

/// `POST /sessions/{id}/lease` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Lease {
    pub ttl_secs: u64,
}

/// Any byte stream the push WebSocket can run on (TCP or a transport stream).
pub trait PushIo: AsyncRead + AsyncWrite + Send + Sync + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin + 'static> PushIo for T {}

/// The push WebSocket, whichever way the server is reached.
pub type PushSocket = WebSocketStream<Box<dyn PushIo>>;

#[derive(Debug, Clone)]
enum Reach {
    Http(reqwest::Client),
    Peer { network: Network, addr: PeerAddr },
}

/// A main server's HTTP API. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Api {
    reach: Reach,
    /// e.g. `http://127.0.0.1:8740`, no trailing slash; `peer:<id>` over the transport.
    base: String,
    /// The `Authorization` header, sent on the plain HTTP reach only (the transport authenticates
    /// by device key, FR-N3). The value is marked sensitive, so `{:?}` prints `Sensitive`, never
    /// the token; the plaintext is not kept. Shared by clones, so a token re-read after a
    /// rotation (`FR-S9`, #369) reaches every clone.
    auth: Arc<std::sync::RwLock<Option<header::HeaderMap>>>,
    /// Where the token came from. Unless it was given ([`Api::with_token`]), a 401 re-reads it
    /// once and retries, so a rotated `server-token` is picked up (#369).
    source: TokenSource,
    /// The owner key as the `X-Ember-Owner` value (`FR-S12`, #784), sent on owner routes on the
    /// plain HTTP reach only. In memory only, marked sensitive, shared by clones. It has no
    /// environment or file source: it comes from a live claim ([`crate::core::owner::OwnerLink`]).
    owner: Arc<std::sync::RwLock<Option<header::HeaderValue>>>,
}

/// Where an [`Api`] re-reads its server token after a 401 (#369).
#[derive(Debug, Clone)]
enum TokenSource {
    /// Given by the caller, or no HTTP reach: never re-read.
    Fixed,
    /// The environment or the token file, as [`crate::core::token::server_token_from_env`] finds it.
    Env,
    /// This token file (its first line).
    File(std::path::PathBuf),
}

/// A status and a fully read body.
#[derive(Debug)]
struct Raw {
    status: StatusCode,
    body: Bytes,
}

impl Api {
    pub fn new(base_url: &str) -> ApiResult<Api> {
        // A server that is not local gets no token and none is read (FR-S11).
        let token = crate::core::token::token_allowed_for(base_url).then(crate::core::token::server_token_from_env).flatten();
        let mut api = Api::with_token(base_url, token)?;
        if crate::core::token::token_allowed_for(base_url) {
            api.source = TokenSource::Env;
        }
        Ok(api)
    }

    /// Like [`Api::new`], with the token read from `token_file` (its first line, trimmed) now and
    /// again after a 401, so a rotated token is picked up without a new `Api` (#369).
    pub fn with_token_file(base_url: &str, token_file: &std::path::Path) -> ApiResult<Api> {
        let token = Self::read_first_line(token_file);
        let mut api = Api::with_token(base_url, token)?;
        api.source = TokenSource::File(token_file.to_path_buf());
        Ok(api)
    }

    fn read_first_line(path: &std::path::Path) -> Option<String> {
        let s = std::fs::read_to_string(path).ok()?;
        let s = s.lines().next().unwrap_or_default().trim();
        (!s.is_empty()).then(|| s.to_owned())
    }

    /// Like [`Api::new`] with the server token given (`None` sends no `Authorization` header, as
    /// an older server expects). The token is read once here, never per request (FR-S11); a
    /// token given here is never re-read.
    pub fn with_token(base_url: &str, token: Option<String>) -> ApiResult<Api> {
        let base = base_url.trim_end_matches('/').to_string();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(ApiError::BadUrl(base_url.to_string()));
        }
        // The token goes only to a loopback or listed host (FR-S11).
        let auth = token
            .filter(|_| crate::core::token::token_allowed_for(&base))
            .as_deref()
            .and_then(crate::core::token::auth_headers);
        // The header is added per request from `auth`, so a re-read token replaces it (#369).
        // A server on this computer is never reached through a proxy (FR-S11, #1537).
        let builder = ember_network::http_client::builder(&base);
        Ok(Api {
            reach: Reach::Http(builder.build()?),
            base,
            auth: Arc::new(std::sync::RwLock::new(auth)),
            source: TokenSource::Fixed,
            owner: Arc::default(),
        })
    }

    /// The server reached over the transport at `addr`, through this device's `network`.
    pub fn over_transport(network: Network, addr: impl Into<PeerAddr>) -> Api {
        let addr = addr.into();
        Api { base: format!("peer:{}", addr.peer), reach: Reach::Peer { network, addr }, auth: Arc::default(), source: TokenSource::Fixed, owner: Arc::default() }
    }

    /// The base URL, or `peer:<id>` over the transport.
    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// The server's transport address, when reached over the transport.
    pub fn peer(&self) -> Option<&PeerAddr> {
        match &self.reach {
            Reach::Peer { addr, .. } => Some(addr),
            Reach::Http(_) => None,
        }
    }

    /// Tells the transport the app's power state. Over the peer-to-peer transport a backend that
    /// keeps a session alive slows its keepalives in the background; over plain
    /// HTTP this does nothing.
    pub fn set_power_state(&self, state: PowerState) {
        if let Reach::Peer { network, .. } = &self.reach {
            network.set_power_state(state);
        }
    }

    /// Re-establishes the transport's paths now (the app returned to the foreground, or the
    /// network changed). Open connections survive. Does nothing over plain HTTP.
    pub fn resume_transport(&self) {
        if let Reach::Peer { network, .. } = &self.reach {
            network.resume_now();
        }
    }

    /// The push WebSocket URL (`ws(s)://…/api/push`).
    pub fn push_url(&self) -> String {
        self.socket_url("/push")
    }

    /// The WebSocket URL of `path` (below `/api`): `ws(s)://<base>/api<path>` over plain HTTP,
    /// `ws://ember-server/api<path>` over the transport (the stream already names the peer).
    fn socket_url(&self, path: &str) -> String {
        match &self.reach {
            Reach::Http(_) => {
                let rest = self.base.strip_prefix("http").unwrap_or(&self.base);
                format!("ws{rest}/api{path}")
            }
            Reach::Peer { .. } => format!("ws://{PEER_HOST}/api{path}"),
        }
    }

    /// `path` is below `/api` and may carry a query string.
    async fn send(&self, method: Method, path: &str, json: Option<serde_json::Value>) -> ApiResult<Raw> {
        match &self.reach {
            Reach::Http(http) => {
                let url = format!("{}/api{path}", self.base);
                // The owner key goes on owner routes only (FR-S12). A 403 `owner_required` is
                // not retried: the same key would be refused again.
                let owner = self.owner_header(&method, path);
                let raw =
                    Self::send_http(http, method.clone(), &url, json.as_ref(), self.auth_headers(), owner.clone()).await?;
                // A rotated server token (#369): re-read it once and retry when it changed.
                if raw.status == StatusCode::UNAUTHORIZED && self.reload_token() {
                    return Self::send_http(http, method, &url, json.as_ref(), self.auth_headers(), owner).await;
                }
                Ok(raw)
            }
            Reach::Peer { network, addr } => {
                let stream = network.open(addr, SERVER_SERVICE).await.map_err(peer_err)?;
                let mut sender =
                    ember_network::transport::http::http1_handshake::<Full<Bytes>>(stream).await.map_err(peer_err)?;
                let mut req = hyper::Request::builder()
                    .method(method)
                    .uri(format!("http://{PEER_HOST}/api{path}"))
                    .header(header::HOST, PEER_HOST);
                let body = match json {
                    Some(v) => {
                        req = req.header(header::CONTENT_TYPE, "application/json");
                        Full::new(Bytes::from(serde_json::to_vec(&v).expect("json value serialises")))
                    }
                    None => Full::default(),
                };
                let req = req.body(body).map_err(peer_err)?;
                let resp = sender.send_request(req).await.map_err(peer_err)?;
                let status = resp.status();
                let body = resp.into_body().collect().await.map_err(peer_err)?.to_bytes();
                Ok(Raw { status, body })
            }
        }
    }

    async fn send_http(
        http: &reqwest::Client,
        method: Method,
        url: &str,
        json: Option<&serde_json::Value>,
        auth: Option<header::HeaderMap>,
        owner: Option<header::HeaderValue>,
    ) -> ApiResult<Raw> {
        let mut req = http.request(method, url);
        if let Some(headers) = auth {
            req = req.headers(headers);
        }
        if let Some(key) = owner {
            req = req.header(crate::core::owner::OWNER_HEADER, key);
        }
        if let Some(body) = json {
            req = req.json(body);
        }
        let res = req.send().await?;
        let status = res.status();
        Ok(Raw { status, body: res.bytes().await? })
    }

    fn auth_headers(&self) -> Option<header::HeaderMap> {
        self.auth.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sets or clears the owner key (`FR-S12`, #784), for this `Api` and its clones. Set it when
    /// a claim is granted ([`crate::core::owner::OwnerMessage::Granted`]) and clear it when the claim
    /// link closes. The key is sent as `X-Ember-Owner` on owner routes
    /// ([`crate::core::owner::owner_route`]) and only where the server token is sent: a loopback or
    /// listed host over plain HTTP, never over the transport. False when the key cannot be a
    /// header value, or this `Api` has nowhere to send it; nothing is stored then.
    pub fn set_owner_key(&self, key: Option<&crate::core::owner::OwnerKey>) -> bool {
        let value = match key {
            None => None,
            Some(k) => {
                if !matches!(self.reach, Reach::Http(_)) || !crate::core::token::token_allowed_for(&self.base) {
                    return false;
                }
                let Ok(mut v) = header::HeaderValue::from_str(k.expose()) else { return false };
                v.set_sensitive(true);
                Some(v)
            }
        };
        *self.owner.write().unwrap_or_else(|e| e.into_inner()) = value;
        true
    }

    /// Whether an owner key is set. It may be void already: the server decides.
    pub fn has_owner_key(&self) -> bool {
        self.owner.read().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// The owner header for `method` on `path` (below `/api`, a query string allowed): the key
    /// when one is set and the route is an owner route.
    fn owner_header(&self, method: &Method, path: &str) -> Option<header::HeaderValue> {
        let key = self.owner.read().unwrap_or_else(|e| e.into_inner()).clone()?;
        crate::core::owner::owner_route(method, &format!("/api{path}")).then_some(key)
    }

    /// Re-reads the server token from the environment or the token file (FR-S11) when this `Api`
    /// was made by [`Api::new`] or [`Api::with_token_file`]. True when a token was found and
    /// differs from the one in use, so the caller retries; the server rotated it
    /// (`POST /api/server-token/rotate`, #369). The token goes only to a loopback or listed host.
    pub fn reload_token(&self) -> bool {
        if !crate::core::token::token_allowed_for(&self.base) {
            return false;
        }
        let token = match &self.source {
            TokenSource::Fixed => return false,
            TokenSource::Env => crate::core::token::server_token_from_env(),
            TokenSource::File(path) => Self::read_first_line(path),
        };
        let Some(fresh) = token.as_deref().and_then(crate::core::token::auth_headers) else {
            return false;
        };
        let mut cur = self.auth.write().unwrap_or_else(|e| e.into_inner());
        let same = cur.as_ref().and_then(|h| h.get(header::AUTHORIZATION)) == fresh.get(header::AUTHORIZATION);
        if same {
            return false;
        }
        *cur = Some(fresh);
        true
    }

    /// Where this `Api` looked for its server token, for a message after a 401 (FR-S11, #982):
    /// `EMBER_SERVER_TOKEN` and the token files in lookup order ([`crate::core::token::TokenLookup`]),
    /// or the one token file of [`Api::with_token_file`]. Empty when the token was given by the
    /// caller or is not sent at all (over the transport). Never holds the token itself.
    pub fn token_lookup(&self) -> Vec<String> {
        if !matches!(self.reach, Reach::Http(_)) {
            return Vec::new();
        }
        match &self.source {
            TokenSource::Fixed => Vec::new(),
            TokenSource::Env => crate::core::token::TokenLookup::from_process().describe(),
            TokenSource::File(path) => vec![path.display().to_string()],
        }
    }

    fn check(raw: Raw) -> ApiResult<Raw> {
        if raw.status.is_success() {
            return Ok(raw);
        }
        let body = String::from_utf8_lossy(&raw.body).into_owned();
        // Ember's `{error: "<text>"}`, or the DarkPyonix manager's `{error: {code, message}}`
        // passed through by a node (FR-M10).
        let message = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                let e = v.get("error")?;
                e.as_str().or_else(|| e.get("message").and_then(|m| m.as_str())).map(str::to_string)
            })
            .unwrap_or_else(|| body.clone());
        if raw.status == StatusCode::UNAUTHORIZED {
            return Err(ApiError::Unauthorized(message));
        }
        if raw.status == StatusCode::BAD_REQUEST
            && let Some(unknown) = Self::not_a_member(&body) {
                return Err(ApiError::NotAMember { message, unknown });
            }
        let code = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_string));
        Err(ApiError::Status { status: raw.status.as_u16(), message, code })
    }

    /// The `unknown` names of a `not_a_member` error body, or `None` for any other body.
    fn not_a_member(body: &str) -> Option<Vec<String>> {
        let v: serde_json::Value = serde_json::from_str(body).ok()?;
        if v.get("code")?.as_str()? != "not_a_member" {
            return None;
        }
        Some(
            v.get("unknown")
                .and_then(|u| u.as_array())
                .map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
        )
    }

    fn decode<T: DeserializeOwned>(raw: Raw) -> ApiResult<T> {
        serde_json::from_slice(&Self::check(raw)?.body).map_err(|e| ApiError::Decode(e.to_string()))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
        Self::decode(self.send(Method::GET, path, None).await?)
    }

    async fn post(&self, path: &str, body: serde_json::Value) -> ApiResult<Raw> {
        Self::check(self.send(Method::POST, path, Some(body)).await?)
    }

    /// One request below `/api` (`path` may carry a query string), answered with the status and
    /// the body as they came, whatever the status: for a caller that reads the status itself
    /// (the terminal relay's create, `crate::app::terminal_stream`). It takes the same reach as
    /// every other call, over plain HTTP with the token and owner key rules, or over the
    /// transport (SPEC `FR-N9`).
    pub async fn raw_request(
        &self,
        method: Method,
        path: &str,
        json: Option<serde_json::Value>,
    ) -> ApiResult<(u16, Vec<u8>)> {
        let raw = self.send(method, path, json).await?;
        Ok((raw.status.as_u16(), raw.body.to_vec()))
    }

    /// Opens the push WebSocket (`/api/push`).
    pub async fn open_push(&self) -> ApiResult<PushSocket> {
        let url = self.push_url();
        let io: Box<dyn PushIo> = match &self.reach {
            Reach::Http(_) => socket_io(&url).await?,
            Reach::Peer { network, addr } => Box::new(network.open(addr, SERVER_SERVICE).await.map_err(peer_err)?),
        };
        let request = self.push_request(&url)?;
        // A refused upgrade keeps its status: a 401 is `Unauthorized` (FR-S11, #982).
        let (ws, _) = tokio_tungstenite::client_async(request, io).await.map_err(socket_error)?;
        Ok(ws)
    }

    /// Opens a WebSocket at `path` (below `/api`, e.g. a terminal's
    /// `/computers/{id}/terms/{tid}/attach`) over the transport, on its own stream as the push
    /// socket is (SPEC `FR-N9`, #867). No token or owner header goes with it: the device key is
    /// the credential. A refused upgrade keeps the server's status and `code`, so a 403
    /// `scope_denied` is [`ApiError::is_scope_denied`]; a failed dial is [`ApiError::Peer`]. Over
    /// plain HTTP this is refused ([`ApiError::Push`]): the caller has its own TLS path there.
    pub async fn open_peer_socket(&self, path: &str) -> ApiResult<PushSocket> {
        let Reach::Peer { network, addr } = &self.reach else {
            return Err(ApiError::Push(format!("{}: not reached over the transport", self.base)));
        };
        let io: Box<dyn PushIo> = Box::new(network.open(addr, SERVER_SERVICE).await.map_err(peer_err)?);
        let request = self.push_request(&self.socket_url(path))?;
        let (ws, _) = tokio_tungstenite::client_async(request, io).await.map_err(socket_error)?;
        Ok(ws)
    }

    /// Opens the file watch socket of `computer` (`GET /api/computers/{id}/fs/watch`, SPEC
    /// `FR-W4d`, #460), over plain HTTP with the server token or over the transport.
    pub async fn watch_fs(&self, computer: &str) -> ApiResult<crate::core::fs_watch::FsWatch> {
        let path = format!("/computers/{}/fs/watch", seg(computer));
        let socket = match &self.reach {
            Reach::Peer { .. } => self.open_peer_socket(&path).await?,
            Reach::Http(_) => self.open_http_socket(&path).await?,
        };
        Ok(crate::core::fs_watch::FsWatch::new(socket))
    }

    /// A WebSocket at `path` (below `/api`) over plain HTTP (`ws://`) or TLS (`wss://` for an
    /// `https` server), with the token rules of [`Api::open_push`]. A refused upgrade keeps the
    /// server's status and `code`; a 401 re-reads the token once and opens the socket again when
    /// it changed (#369, #1048), as the other HTTP calls do.
    async fn open_http_socket(&self, path: &str) -> ApiResult<PushSocket> {
        let url = self.socket_url(path);
        match self.http_socket_once(&url).await {
            Err(ApiError::Unauthorized(_)) if self.reload_token() => self.http_socket_once(&url).await,
            other => other,
        }
    }

    async fn http_socket_once(&self, url: &str) -> ApiResult<PushSocket> {
        let io = socket_io(url).await?;
        let request = self.push_request(url)?;
        let (ws, _) = tokio_tungstenite::client_async(request, io).await.map_err(socket_error)?;
        Ok(ws)
    }

    /// The WebSocket upgrade request for `url`, carrying `Authorization: Bearer` on the plain
    /// HTTP reach when a token exists (FR-S11).
    fn push_request(&self, url: &str) -> ApiResult<http::Request<()>> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = url.into_client_request().map_err(|e| ApiError::Push(e.to_string()))?;
        if let (Reach::Http(_), Some(headers)) = (&self.reach, self.auth_headers()) {
            request.headers_mut().extend(headers);
        }
        Ok(request)
    }

    pub async fn health(&self) -> ApiResult<Health> {
        self.get("/health").await
    }

    /// `GET /api/whoami` (FR-N8): the door this client came through and its scope.
    pub async fn whoami(&self) -> ApiResult<Whoami> {
        self.get("/whoami").await
    }

    /// `GET /api/owner/profile` (FR-S20): the name the server shows its owner by.
    pub async fn owner_profile(&self) -> ApiResult<OwnerProfile> {
        self.get("/owner/profile").await
    }

    /// `PUT /api/owner/profile {name}` (FR-S20, an owner route): the saved profile. A refused
    /// name is [`ApiError::is_invalid_name`].
    pub async fn set_owner_name(&self, name: &str) -> ApiResult<OwnerProfile> {
        Self::decode(self.send(Method::PUT, "/owner/profile", Some(json!({ "name": name }))).await?)
    }

    pub async fn agents(&self) -> ApiResult<Vec<DetectedAgent>> {
        self.get("/agents").await
    }

    /// All sessions, or one project's, most recently updated first.
    pub async fn sessions(&self, project: Option<&str>) -> ApiResult<Vec<SessionRecord>> {
        match project {
            Some(p) => {
                let q = serde_urlencoded::to_string([("project", p)]).map_err(|e| ApiError::Decode(e.to_string()))?;
                self.get(&format!("/sessions?{q}")).await
            }
            None => self.get("/sessions").await,
        }
    }

    pub async fn session(&self, id: &str) -> ApiResult<SessionDetail> {
        self.get(&format!("/sessions/{}", seg(id))).await
    }

    pub async fn create_session(&self, new: &NewSession) -> ApiResult<SessionRecord> {
        let body = serde_json::to_value(new).expect("NewSession serialises");
        Self::decode(self.post("/sessions", body).await?)
    }

    /// Stored events with `seq > after`, oldest first.
    pub async fn events(&self, id: &str, after: i64) -> ApiResult<Vec<StoredEvent>> {
        self.get(&format!("/sessions/{}/events?after={after}", seg(id))).await
    }

    pub async fn send_message(&self, id: &str, text: &str) -> ApiResult<()> {
        self.post(&format!("/sessions/{}/messages", seg(id)), json!({ "text": text })).await?;
        Ok(())
    }

    pub async fn answer(&self, id: &str, approval_id: &str, decision: ApprovalDecision) -> ApiResult<()> {
        let path = format!("/sessions/{}/approvals/{}", seg(id), seg(approval_id));
        self.post(&path, json!({ "decision": decision })).await?;
        Ok(())
    }

    /// Answer, or skip, an agent's question (FR-T11, FR-A5). Owner token only. The error
    /// carries the server's text, which the UI never shows: it maps the error with
    /// [`question_error_ko`].
    pub async fn answer_question(&self, id: &str, question_id: &str, reply: &QuestionReply) -> ApiResult<()> {
        self.post(&question_answer_path(id, question_id), question_reply_body(reply)).await?;
        Ok(())
    }

    /// Switch a session's approve-everything mode (FR-A5). The server answers the approvals
    /// already pending, and pushes the change to every client.
    pub async fn set_approve_all(&self, id: &str, enabled: bool) -> ApiResult<()> {
        let path = format!("/sessions/{}/approve-all", seg(id));
        Self::check(self.send(Method::PUT, &path, Some(json!({ "enabled": enabled }))).await?)?;
        Ok(())
    }

    pub async fn interrupt(&self, id: &str) -> ApiResult<()> {
        self.post(&format!("/sessions/{}/interrupt", seg(id)), json!({})).await?;
        Ok(())
    }

    /// Keep `id`'s agent alive while it is being viewed (FR-S6).
    pub async fn lease(&self, id: &str) -> ApiResult<Lease> {
        Self::decode(self.post(&format!("/sessions/{}/lease", seg(id)), json!({})).await?)
    }

    // ---- projects and computer assignment (FR-L4) ------------------------------------------

    /// The GitHub card: connection state, account, repositories and totals (FR-G13). The server
    /// caches its answer for 90 seconds.
    pub async fn github_summary(&self) -> ApiResult<GithubSummary> {
        self.get("/integrations/github").await
    }

    // ---- tools (FR-S14, FR-L38) ------------------------------------------------------------

    /// The server's Tools section: integrations, MCP servers and CLIs, each with its access per
    /// project and per agent.
    pub async fn tools(&self) -> ApiResult<ToolsCatalog> {
        self.get("/tools").await
    }

    /// The latest uses of a registered integration's agent tool set, newest first (FR-S14c).
    pub async fn integration_activity(&self, id: &str) -> ApiResult<Vec<IntegrationUse>> {
        let a: IntegrationActivity = self.get(&integration_activity_path(id)).await?;
        Ok(a.activity)
    }

    /// Change one scoped mode of a tool's access (owner only; another member gets 403
    /// `owner_required`). The answer's body is not read.
    pub async fn set_tool_access(&self, kind: ToolKind, id: &str, edit: &ToolAccessEdit) -> ApiResult<()> {
        let body = serde_json::to_value(edit).expect("ToolAccessEdit serialises");
        Self::check(self.send(Method::PUT, &tool_access_path(kind, id), Some(body)).await?)?;
        Ok(())
    }

    /// Register a CLI or a skill in the CLI & Skill kind (owner only).
    pub async fn register_cli(&self, body: &RegisterCli) -> ApiResult<()> {
        let body = serde_json::to_value(body).expect("RegisterCli serialises");
        Self::check(self.send(Method::POST, "/tools/clis", Some(body)).await?)?;
        Ok(())
    }

    /// Set where a registered CLI serves its page, or remove it (owner only, FR-S21.1).
    pub async fn set_cli_web(&self, id: &str, web: Option<&CliWeb>) -> ApiResult<()> {
        let body = serde_json::to_value(web).expect("CliWeb serialises");
        Self::check(self.send(Method::PUT, &format!("/tools/clis/{}/web", seg(id)), Some(body)).await?)?;
        Ok(())
    }

    /// Register an integration on a provisioned connection (owner only). The answer is the new
    /// row with its `status_path`.
    pub async fn register_integration(&self, body: &RegisterIntegration) -> ApiResult<ToolEntry> {
        let body = serde_json::to_value(body).expect("RegisterIntegration serialises");
        Self::decode(self.send(Method::POST, "/tools/integrations", Some(body)).await?)
    }

    /// Register an MCP server (owner only, FR-A7). The answer's body is not read.
    pub async fn register_mcp(&self, body: &RegisterMcp) -> ApiResult<()> {
        let body = serde_json::to_value(body).expect("RegisterMcp serialises");
        Self::check(self.send(Method::POST, "/mcp", Some(body)).await?)?;
        Ok(())
    }

    /// What the provider reports for one registered integration.
    pub async fn integration_metrics(&self, id: &str) -> ApiResult<IntegrationMetrics> {
        self.get(&format!("/tools/integrations/{}/metrics", seg(id))).await
    }

    /// Every project with its assigned computers.
    pub async fn projects(&self) -> ApiResult<Vec<Project>> {
        self.get("/projects").await
    }

    /// Create a project (no error when it exists).
    pub async fn create_project(&self, name: &str) -> ApiResult<Project> {
        Self::decode(self.post("/projects", json!({ "name": name })).await?)
    }

    /// Assign `computer_id` (`local` = the main server) to `project`. Idempotent.
    pub async fn assign_computer(&self, project: &str, computer_id: &str) -> ApiResult<Project> {
        let path = format!("/projects/{}/computers/{}", seg(project), seg(computer_id));
        Self::decode(self.send(Method::PUT, &path, None).await?)
    }

    /// Unassign `computer_id` from `project`. Idempotent.
    pub async fn unassign_computer(&self, project: &str, computer_id: &str) -> ApiResult<Project> {
        let path = format!("/projects/{}/computers/{}", seg(project), seg(computer_id));
        Self::decode(self.send(Method::DELETE, &path, None).await?)
    }

    // ---- git (FR-G4) -------------------------------------------------------------------------

    /// `POST /projects/{id}/git/<op>`; the server adds the repository path of the project.
    async fn git_post(&self, project: &str, op: &str, body: serde_json::Value) -> ApiResult<Raw> {
        self.post(&format!("/projects/{}/git/{op}", seg(project)), body).await
    }

    /// Any git operation as raw JSON: the body as the contract has it (without `repo`), the answer
    /// as a value (`Null` for a 204). The typed calls below wrap it; the app also uses it so a
    /// demo source can answer the same shapes.
    pub async fn git_raw(&self, project: &str, op: &str, body: serde_json::Value) -> ApiResult<serde_json::Value> {
        let raw = self.git_post(project, op, body).await?;
        if raw.body.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&raw.body).map_err(|e| ApiError::Decode(e.to_string()))
    }

    /// [`Api::git_raw`] in the folder of one session of the project (`?session=<id>`, FR-G4): the
    /// server runs the operation in that session's `cwd`, so a member in its own worktree reads
    /// its own branch (FR-L18.3). A session of another project answers 404.
    pub async fn git_raw_in(&self, project: &str, session: &str, op: &str, body: serde_json::Value) -> ApiResult<serde_json::Value> {
        let raw = self.post(&format!("/projects/{}/git/{op}?session={}", seg(project), seg(session)), body).await?;
        if raw.body.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&raw.body).map_err(|e| ApiError::Decode(e.to_string()))
    }

    /// Branch, remote state and changed files of the project's repository. A project whose
    /// path is not a repository answers 404.
    pub async fn git_status(&self, project: &str) -> ApiResult<GitStatus> {
        Self::decode(self.git_post(project, "status", json!({})).await?)
    }

    /// The unified diff of one file (`path`) or all, staged or not.
    pub async fn git_diff(&self, project: &str, path: Option<&str>, staged: bool) -> ApiResult<GitDiff> {
        Self::decode(self.git_post(project, "diff", git_diff_body(path, staged)).await?)
    }

    /// The work tree diff of the whole repository with every untracked file in the same patch (one
    /// call instead of one per file).
    pub async fn git_diff_untracked(&self, project: &str) -> ApiResult<GitDiff> {
        Self::decode(self.git_post(project, "diff", git_diff_untracked_body()).await?)
    }

    /// Stage whole files.
    pub async fn git_stage(&self, project: &str, paths: &[String]) -> ApiResult<()> {
        self.git_post(project, "stage", json!({ "paths": paths })).await?;
        Ok(())
    }

    /// Unstage whole files.
    pub async fn git_unstage(&self, project: &str, paths: &[String]) -> ApiResult<()> {
        self.git_post(project, "unstage", json!({ "paths": paths })).await?;
        Ok(())
    }

    /// Apply a unified patch to the index (`reverse` unstages it): a hunk or a line range.
    pub async fn git_apply(&self, project: &str, patch: &str, reverse: bool) -> ApiResult<()> {
        self.git_post(project, "apply", json!({ "patch": patch, "reverse": reverse })).await?;
        Ok(())
    }

    /// Commit the index. An empty index answers 409.
    pub async fn git_commit(
        &self,
        project: &str,
        summary: &str,
        description: Option<&str>,
        amend: bool,
    ) -> ApiResult<GitCommitted> {
        Self::decode(self.git_post(project, "commit", git_commit_body(summary, description, amend)).await?)
    }

    /// Switch to an existing local branch.
    pub async fn git_checkout(&self, project: &str, branch: &str) -> ApiResult<()> {
        self.git_post(project, "checkout", json!({ "branch": branch })).await?;
        Ok(())
    }

    /// Create a branch (from `from`, default the current one) and switch to it.
    pub async fn git_branch(&self, project: &str, name: &str, from: Option<&str>) -> ApiResult<()> {
        self.git_post(project, "branch", json!({ "name": name, "from": from })).await?;
        Ok(())
    }

    pub async fn git_fetch(&self, project: &str, remote: Option<&str>) -> ApiResult<GitOutput> {
        Self::decode(self.git_post(project, "fetch", json!({ "remote": remote })).await?)
    }

    /// Fast-forward only; a diverged branch answers 409 with git's message.
    pub async fn git_pull(&self, project: &str, remote: Option<&str>) -> ApiResult<GitOutput> {
        Self::decode(self.git_post(project, "pull", json!({ "remote": remote })).await?)
    }

    pub async fn git_push(&self, project: &str, remote: Option<&str>) -> ApiResult<GitOutput> {
        Self::decode(self.git_post(project, "push", json!({ "remote": remote })).await?)
    }

    /// The unmerged paths.
    pub async fn git_conflicts(&self, project: &str) -> ApiResult<GitConflicts> {
        Self::decode(self.git_post(project, "conflicts", json!({})).await?)
    }

    /// Read a page of repository history.
    pub async fn git_log(&self, project: &str, limit: u32, skip: u64, branch: Option<&str>) -> ApiResult<GitLog> {
        Self::decode(self.git_post(project, "log", json!({ "limit": limit, "skip": skip, "branch": branch })).await?)
    }

    /// One commit with its message, refs and changed files (FR-G14).
    pub async fn git_commit_show(&self, project: &str, sha: &str) -> ApiResult<GitCommitDetail> {
        Self::decode(self.git_post(project, "commit/show", json!({ "sha": sha })).await?)
    }

    /// Revert a commit on the current branch (FR-G15; 409 for a dirty tree or a conflict).
    pub async fn git_revert(&self, project: &str, sha: &str) -> ApiResult<GitCommitApplied> {
        Self::decode(self.git_post(project, "revert", json!({ "sha": sha, "confirm": true })).await?)
    }

    /// Cherry-pick a commit onto the current branch (FR-G15; 409 for a dirty tree or a conflict).
    pub async fn git_cherry_pick(&self, project: &str, sha: &str) -> ApiResult<GitCommitApplied> {
        Self::decode(self.git_post(project, "cherry-pick", json!({ "sha": sha, "confirm": true })).await?)
    }

    /// Whether a merge is in progress, what is merged into what, and how many files conflict (FR-G16).
    pub async fn git_merge_state(&self, project: &str) -> ApiResult<GitMergeState> {
        Self::decode(self.git_post(project, "merge", json!({})).await?)
    }

    /// Cancel the merge in progress (FR-G17; 409 when none is).
    pub async fn git_merge_abort(&self, project: &str) -> ApiResult<GitMergeAborted> {
        Self::decode(self.git_post(project, "merge/abort", json!({ "confirm": true })).await?)
    }

    /// Finish the merge in progress with a merge commit (FR-G17; 409 when none is or conflicts remain).
    pub async fn git_merge_commit(&self, project: &str) -> ApiResult<GitCommitApplied> {
        Self::decode(self.git_post(project, "merge/commit", json!({ "confirm": true })).await?)
    }

    /// List local branches with upstream ahead/behind, last commit, default and worktree (FR-G9).
    pub async fn git_branches(&self, project: &str) -> ApiResult<GitBranches> {
        Self::decode(self.git_post(project, "branches", json!({})).await?)
    }

    /// List pull requests (`state` is `open`, `closed`, `merged` or `all`). The node runs the
    /// computer's own `gh`; a missing or logged-out `gh` answers 409 with a Korean message.
    pub async fn git_prs(&self, project: &str, state: &str, limit: u32) -> ApiResult<GitPrs> {
        Self::decode(self.git_post(project, "prs", json!({ "state": state, "limit": limit })).await?)
    }

    /// One pull request in full (FR-G10).
    pub async fn git_pr(&self, project: &str, number: u64) -> ApiResult<GitPrDetail> {
        Self::decode(self.git_post(project, "pr", json!({ "number": number })).await?)
    }

    /// Approve, request changes or comment (FR-G11). `request_changes` and `comment` need a
    /// body. The call sends `confirm: true`, so call it only after the person confirmed.
    pub async fn git_pr_review(&self, project: &str, number: u64, action: GitPrReviewAction, body: Option<&str>) -> ApiResult<GitPrReviewed> {
        Self::decode(self.git_post(project, "pr/review", json!({ "number": number, "action": action, "body": body, "confirm": true })).await?)
    }

    /// Merge (FR-G11). A closed merge gate answers 409 with the Korean reason. The call sends
    /// `confirm: true`, so call it only after the person confirmed. `head_sha` is required: the
    /// `GitPrDetail::head_sha` the person saw (empty answers 400). When the head moved since, the node answers 409
    /// ("풀 리퀘스트가 바뀌었습니다...") and merges nothing.
    pub async fn git_pr_merge(&self, project: &str, number: u64, method: GitPrMergeMethod, delete_branch: bool, head_sha: &str) -> ApiResult<GitPrMerged> {
        let body = json!({ "number": number, "method": method, "delete_branch": delete_branch, "head_sha": head_sha, "confirm": true });
        Self::decode(self.git_post(project, "pr/merge", body).await?)
    }

    /// Create a pull request from a branch that already exists on the remote (FR-G12).
    pub async fn git_pr_create(&self, project: &str, title: &str, body: Option<&str>, base: Option<&str>, head: Option<&str>, draft: bool) -> ApiResult<GitPrCreated> {
        Self::decode(self.git_post(project, "pr/create", json!({ "title": title, "body": body, "base": base, "head": head, "draft": draft, "confirm": true })).await?)
    }

    pub async fn git_stash_list(&self, project: &str) -> ApiResult<Vec<GitStashEntry>> {
        Self::decode(self.git_post(project, "stash/list", json!({})).await?)
    }

    pub async fn git_stash_push(&self, project: &str, message: Option<&str>, include_untracked: bool) -> ApiResult<()> {
        self.git_post(project, "stash/push", json!({ "message": message, "include_untracked": include_untracked })).await?;
        Ok(())
    }

    pub async fn git_stash_apply(&self, project: &str, index: u32) -> ApiResult<()> {
        self.git_post(project, "stash/apply", json!({ "index": index })).await?;
        Ok(())
    }

    pub async fn git_stash_pop(&self, project: &str, index: u32) -> ApiResult<()> {
        self.git_post(project, "stash/pop", json!({ "index": index })).await?;
        Ok(())
    }

    pub async fn git_stash_drop(&self, project: &str, index: u32) -> ApiResult<()> {
        self.git_post(project, "stash/drop", json!({ "index": index })).await?;
        Ok(())
    }

    pub async fn git_conflict(&self, project: &str, path: &str) -> ApiResult<GitConflict> {
        Self::decode(self.git_post(project, "conflict", json!({ "path": path })).await?)
    }

    pub async fn git_resolve(&self, project: &str, path: &str, content: &str) -> ApiResult<()> {
        self.git_post(project, "resolve", json!({ "path": path, "content": content })).await?;
        Ok(())
    }

    // ---- channels (FR-T10, FR-T16) ---------------------------------------------------------

    /// Every channel, or one project's. Entries carry `last_message` and `unread`, no `messages`.
    pub async fn channels(&self, project: Option<&str>) -> ApiResult<Vec<Channel>> {
        let path = crate::core::channels::list_path(project).map_err(|e| ApiError::Decode(e.to_string()))?;
        self.get(&path).await
    }

    pub async fn create_channel(&self, new: &NewChannel) -> ApiResult<Channel> {
        let body = serde_json::to_value(new).expect("NewChannel serialises");
        Self::decode(self.post("/channels", body).await?)
    }

    /// One channel with its latest messages.
    pub async fn channel(&self, id: &str) -> ApiResult<Channel> {
        self.get(&format!("/channels/{}", seg(id))).await
    }

    /// Messages with `seq > after`, oldest first.
    pub async fn channel_messages(&self, id: &str, q: &MessagesQuery) -> ApiResult<Vec<ChannelMessage>> {
        self.get(&crate::core::channels::messages_path(id, q)).await
    }

    pub async fn post_channel_message(&self, id: &str, new: &NewChannelMessage) -> ApiResult<ChannelMessage> {
        let body = serde_json::to_value(new).expect("NewChannelMessage serialises");
        Self::decode(self.post(&format!("/channels/{}/messages", seg(id)), body).await?)
    }

    /// Which member agents `text` would reach and which `@names` are not members (FR-T12, FR-T13).
    pub async fn preview_channel_mentions(&self, id: &str, text: &str) -> ApiResult<MentionPreview> {
        let body = serde_json::to_value(MentionPreviewRequest { text: text.to_string() }).expect("MentionPreviewRequest serialises");
        Self::decode(self.post(&crate::core::channels::mentions_preview_path(id), body).await?)
    }

    /// Mark everything up to `upto` (default the latest) as read; the cursor only moves forward.
    pub async fn mark_channel_read(&self, id: &str, upto: Option<i64>) -> ApiResult<Channel> {
        let body = serde_json::to_value(ReadBody { seq: upto }).expect("ReadBody serialises");
        Self::decode(self.post(&format!("/channels/{}/read", seg(id)), body).await?)
    }

    /// The state of the guest door (FR-T14): on or off, its listen address and public URL, and
    /// whether the link needs a reachability check. Known before the first invite is made.
    pub async fn guest_door(&self) -> ApiResult<crate::core::channels::GuestDoorState> {
        self.get(crate::core::channels::GUEST_DOOR_PATH).await
    }

    /// The feed of a channel (FR-T11): pending approvals and last-turn reports of its agents,
    /// newest first.
    pub async fn channel_feed(&self, id: &str) -> ApiResult<Vec<FeedItem>> {
        self.get(&crate::core::channels::feed_path(id)).await
    }

    /// Answer a pending approval from the feed; the server answers 204.
    pub async fn answer_channel_feed(&self, id: &str, approval_id: &str, decision: FeedDecision) -> ApiResult<()> {
        let body = serde_json::to_value(FeedAnswer { decision }).expect("FeedAnswer serialises");
        self.post(&crate::core::channels::feed_answer_path(id, approval_id), body).await?;
        Ok(())
    }

    // ---- invites, guests, allowances (FR-T14, FR-T17) --------------------------------------

    /// Create a single-use invite. The token and link are in this answer only. `None` lets the
    /// server pick its default TTL; the body is `{}` then, never empty.
    pub async fn create_invite(&self, channel: &str, ttl_hours: Option<u32>) -> ApiResult<CreatedInvite> {
        let body = crate::core::channels::new_invite_body(ttl_hours);
        Self::decode(self.post(&crate::core::channels::invites_path(channel), body).await?)
    }

    /// Invites of a channel, newest first (no token, no link).
    pub async fn invites(&self, channel: &str) -> ApiResult<Vec<Invite>> {
        self.get(&crate::core::channels::invites_path(channel)).await
    }

    /// Revoke an invite (204); also ends the guest made from it.
    pub async fn revoke_invite(&self, channel: &str, invite_id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &crate::core::channels::invite_path(channel, invite_id), None).await?)?;
        Ok(())
    }

    /// Guests of a channel, newest first, revoked and expired ones included.
    pub async fn guests(&self, channel: &str) -> ApiResult<Vec<Guest>> {
        self.get(&crate::core::channels::guests_path(channel)).await
    }

    /// Remove a guest (204): the credential and allowance end at once.
    pub async fn remove_guest(&self, channel: &str, guest_id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &crate::core::channels::guest_path(channel, guest_id), None).await?)?;
        Ok(())
    }

    /// Allow the guest's mentions to reach agents for `hours` (1..=168); replaces any end time.
    pub async fn set_allowance(&self, channel: &str, guest_id: &str, hours: u32) -> ApiResult<Allowance> {
        let body = serde_json::to_value(AllowanceBody { hours }).expect("AllowanceBody serialises");
        let path = crate::core::channels::guest_allow_path(channel, guest_id);
        Self::decode(self.send(Method::PUT, &path, Some(body)).await?)
    }

    /// Stop delivering the guest's mentions (204).
    pub async fn clear_allowance(&self, channel: &str, guest_id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &crate::core::channels::guest_allow_path(channel, guest_id), None).await?)?;
        Ok(())
    }

    // ---- schedules (FR-A8) -----------------------------------------------------------------

    /// Every schedule, or one project's.
    pub async fn schedules(&self, project: Option<&str>) -> ApiResult<Vec<Schedule>> {
        match project {
            Some(p) => self.get(&format!("/schedules?project={}", seg(p))).await,
            None => self.get("/schedules").await,
        }
    }

    pub async fn create_schedule(&self, new: &NewSchedule) -> ApiResult<Schedule> {
        let body = serde_json::to_value(new).expect("NewSchedule serialises");
        Self::decode(self.post("/schedules", body).await?)
    }

    pub async fn update_schedule(&self, id: &str, patch: &SchedulePatch) -> ApiResult<Schedule> {
        let body = serde_json::to_value(patch).expect("SchedulePatch serialises");
        Self::decode(self.send(Method::PATCH, &format!("/schedules/{}", seg(id)), Some(body)).await?)
    }

    pub async fn delete_schedule(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &format!("/schedules/{}", seg(id)), None).await?)?;
        Ok(())
    }

    pub async fn pause_schedule(&self, id: &str) -> ApiResult<Schedule> {
        Self::decode(self.post(&format!("/schedules/{}/pause", seg(id)), json!({})).await?)
    }

    pub async fn resume_schedule(&self, id: &str) -> ApiResult<Schedule> {
        Self::decode(self.post(&format!("/schedules/{}/resume", seg(id)), json!({})).await?)
    }

    /// Run now; answers the run (the server answers 202).
    pub async fn run_schedule(&self, id: &str) -> ApiResult<ScheduleRun> {
        Self::decode(self.post(&format!("/schedules/{}/run", seg(id)), json!({})).await?)
    }

    /// The most recent runs, newest first (server default 50, at most 500).
    pub async fn schedule_runs(&self, id: &str, limit: Option<usize>) -> ApiResult<Vec<ScheduleRun>> {
        let q = limit.map(|n| format!("?limit={n}")).unwrap_or_default();
        self.get(&format!("/schedules/{}/runs{q}", seg(id))).await
    }

    // ---- session metadata, search, export, fork (FR-L9, FR-S4, FR-S5) -----------------------

    /// Rename, pin or archive a session; answers the updated record.
    pub async fn patch_session(&self, id: &str, patch: &SessionPatch) -> ApiResult<SessionRecord> {
        let body = serde_json::to_value(patch).expect("SessionPatch serialises");
        Self::decode(self.send(Method::PATCH, &format!("/sessions/{}", seg(id)), Some(body)).await?)
    }

    // ---- device scope (FR-N8, #366) ----------------------------------------------------------

    /// The admitted devices (`GET /api/devices`), each with its scope (FR-N8, #817). Owner only,
    /// like [`Api::set_device_scope`].
    pub async fn devices(&self) -> ApiResult<Vec<DeviceRecord>> {
        self.get("/devices").await
    }

    /// Sets an admitted device's scope (`PATCH /api/devices/{peer_id}`). Owner only: the route
    /// is on the local listener with the server token, never on the transport. Answers the
    /// updated device row.
    pub async fn set_device_scope(&self, peer_id: &str, scope: DeviceScope) -> ApiResult<DeviceRecord> {
        let body = serde_json::json!({ "scope": scope });
        Self::decode(self.send(Method::PATCH, &format!("/devices/{}", seg(peer_id)), Some(body)).await?)
    }

    /// Full-text search across every session's messages, best match first.
    pub async fn search(&self, query: &str, limit: Option<usize>) -> ApiResult<Vec<SearchHit>> {
        let mut q = vec![("q", query.to_string())];
        if let Some(n) = limit {
            q.push(("limit", n.to_string()));
        }
        let q = serde_urlencoded::to_string(q).map_err(|e| ApiError::Decode(e.to_string()))?;
        self.get(&format!("/search?{q}")).await
    }

    /// Tokens per account per UTC day for the last `days` days (FR-U7), oldest first. The server
    /// clamps `days` to 1..=366 and defaults to 7.
    pub async fn usage(&self, days: Option<u32>) -> ApiResult<Vec<DailyUsage>> {
        self.get(&usage_path(days)).await
    }

    /// The session as the server's self-contained export file (`format: "ember-transcript"`).
    pub async fn export_session(&self, id: &str) -> ApiResult<serde_json::Value> {
        self.get(&format!("/sessions/{}/export", seg(id))).await
    }

    /// Fork a session after its completed turn `turn_seq` (the last one when `None`, FR-S5).
    /// The server answers 409 without a completed turn; check [`SessionDetail::can_fork`] first.
    pub async fn fork_session(&self, id: &str, turn_seq: Option<i64>) -> ApiResult<SessionRecord> {
        let body = fork_body(turn_seq);
        Self::decode(self.post(&format!("/sessions/{}/fork", seg(id)), body).await?)
    }

    // ---- teams and mentions (FR-T6, FR-T7) ---------------------------------------------------

    /// The team `id` leads or belongs to (`None` when it is in none).
    pub async fn session_team(&self, id: &str) -> ApiResult<Option<TeamView>> {
        self.get(&format!("/sessions/{}/team", seg(id))).await
    }

    pub async fn team(&self, team_id: &str) -> ApiResult<TeamView> {
        self.get(&format!("/teams/{}", seg(team_id))).await
    }

    /// A team's mail, oldest first: the last `limit` (server default 20), or the first after
    /// mail number `after`.
    pub async fn team_mail(&self, team_id: &str, after: i64, limit: Option<usize>) -> ApiResult<Vec<TeamMail>> {
        let mut q = vec![("after", after.to_string())];
        if let Some(n) = limit {
            q.push(("limit", n.to_string()));
        }
        let q = serde_urlencoded::to_string(q).map_err(|e| ApiError::Decode(e.to_string()))?;
        self.get(&format!("/teams/{}/mail?{q}", seg(team_id))).await
    }

    /// End a teammate as the user: its agent stops and it leaves the team.
    pub async fn end_teammate(&self, team_id: &str, session_id: &str) -> ApiResult<TeamMember> {
        let path = format!("/teams/{}/members/{}/end", seg(team_id), seg(session_id));
        Self::decode(self.post(&path, json!({})).await?)
    }

    /// Sessions a message typed in `id` may mention as `@@...`, filtered by `query` (title
    /// substring or id prefix).
    pub async fn mention_candidates(&self, id: &str, query: &str, limit: Option<usize>) -> ApiResult<Vec<MentionCandidate>> {
        let mut q = vec![("q", query.to_string())];
        if let Some(n) = limit {
            q.push(("limit", n.to_string()));
        }
        let q = serde_urlencoded::to_string(q).map_err(|e| ApiError::Decode(e.to_string()))?;
        self.get(&format!("/sessions/{}/mentions?{q}", seg(id))).await
    }
}

/// `host:port` (`default_port` when none is written) for `TcpStream::connect`, with IPv6
/// brackets removed.
fn authority_addr(authority: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some((host, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default_port);
            return (host.to_string(), port);
        }
    match authority.rsplit_once(':') {
        Some((h, p)) => match p.parse() {
            Ok(port) => (h.to_string(), port),
            Err(_) => (authority.to_string(), default_port),
        },
        None => (authority.to_string(), default_port),
    }
}

/// The byte stream for the WebSocket `url` over plain HTTP: a TCP connection for `ws://`, and
/// for `wss://` (an `https` server, FR-S11, #1048) a TLS session on it, verified against the
/// webpki roots with the host as the server name. There is no option to accept an unverified
/// certificate (the rule of FR-L31.19). Any other scheme is refused before connecting.
async fn socket_io(url: &str) -> ApiResult<Box<dyn PushIo>> {
    let (tls, rest) = if let Some(rest) = url.strip_prefix("ws://") {
        (false, rest)
    } else if let Some(rest) = url.strip_prefix("wss://") {
        (true, rest)
    } else {
        return Err(ApiError::Push(format!("{url}: not a ws:// or wss:// address")));
    };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = authority_addr(authority, if tls { 443 } else { 80 });
    let tcp = tokio::net::TcpStream::connect((host.as_str(), port)).await.map_err(|e| ApiError::Push(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    if tls {
        tls_io(&host, tcp).await
    } else {
        Ok(Box::new(tcp))
    }
}

/// A TLS client session over `tcp` to `host` (rustls with the ring provider, webpki roots).
#[cfg(feature = "tls")]
async fn tls_io(host: &str, tcp: tokio::net::TcpStream) -> ApiResult<Box<dyn PushIo>> {
    use tokio_rustls::rustls;
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| ApiError::Push(format!("TLS setup: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|e| ApiError::Push(format!("{host}: not a TLS server name: {e}")))?;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .map_err(|e| ApiError::Push(format!("TLS to {host}: {e}")))?;
    Ok(Box::new(stream))
}

/// Without the `tls` feature a `wss://` socket cannot be opened.
#[cfg(not(feature = "tls"))]
async fn tls_io(host: &str, _tcp: tokio::net::TcpStream) -> ApiResult<Box<dyn PushIo>> {
    Err(ApiError::Push(format!("wss://{host}: this build has no TLS (the `tls` feature of ember-client)")))
}

// ---- file transfer (FR-F3, FR-F4, FR-F5, FR-F8, #487; FR-F14, #773) -------------------------

impl Api {
    /// Everything the receiving computer holds: devices, transfers, offers, received files,
    /// history and settings.
    pub async fn transfers(&self) -> ApiResult<crate::core::transfers::TransfersSnapshot> {
        self.transfers_at(&TransferTarget::Server).await
    }

    /// [`Api::transfers`] of `target`.
    pub async fn transfers_at(&self, target: &TransferTarget) -> ApiResult<crate::core::transfers::TransfersSnapshot> {
        self.get(&target.prefix()).await
    }

    /// Offers files as device `from`, the name shown. Which device sends is the connection's.
    pub async fn offer_transfer(
        &self,
        from: &str,
        files: &[crate::core::transfers::DeclaredFile],
    ) -> ApiResult<crate::core::transfers::OfferCreated> {
        self.offer_transfer_at(&TransferTarget::Server, from, files).await
    }

    /// [`Api::offer_transfer`] to `target`.
    pub async fn offer_transfer_at(
        &self,
        target: &TransferTarget,
        from: &str,
        files: &[crate::core::transfers::DeclaredFile],
    ) -> ApiResult<crate::core::transfers::OfferCreated> {
        let body = json!({ "from": from, "files": files });
        Self::decode(self.post(&format!("{}/offers", target.prefix()), body).await?)
    }

    pub async fn accept_transfer_offer(&self, id: &str) -> ApiResult<crate::core::transfers::TransferItem> {
        self.accept_transfer_offer_at(&TransferTarget::Server, id).await
    }

    pub async fn accept_transfer_offer_at(&self, target: &TransferTarget, id: &str) -> ApiResult<crate::core::transfers::TransferItem> {
        Self::decode(self.post(&format!("{}/offers/{}/accept", target.prefix(), seg(id)), json!({})).await?)
    }

    pub async fn decline_transfer_offer(&self, id: &str) -> ApiResult<crate::core::transfers::HistoryRecord> {
        self.decline_transfer_offer_at(&TransferTarget::Server, id).await
    }

    pub async fn decline_transfer_offer_at(&self, target: &TransferTarget, id: &str) -> ApiResult<crate::core::transfers::HistoryRecord> {
        Self::decode(self.post(&format!("{}/offers/{}/decline", target.prefix(), seg(id)), json!({})).await?)
    }

    /// Appends `data` to file `file` of transfer `id` at `offset`. `sha256` is the chunk's hash
    /// (lowercase hex); the receiver refuses a chunk that does not match it (`FR-F5`).
    pub async fn transfer_chunk(
        &self,
        id: &str,
        file: usize,
        offset: u64,
        data: &[u8],
        sha256: Option<&str>,
    ) -> ApiResult<crate::core::transfers::TransferItem> {
        self.transfer_chunk_at(&TransferTarget::Server, id, file, offset, data, sha256).await
    }

    /// [`Api::transfer_chunk`] to `target`.
    pub async fn transfer_chunk_at(
        &self,
        target: &TransferTarget,
        id: &str,
        file: usize,
        offset: u64,
        data: &[u8],
        sha256: Option<&str>,
    ) -> ApiResult<crate::core::transfers::TransferItem> {
        use base64::Engine;
        let body = json!({
            "file": file,
            "offset": offset,
            "data_base64": base64::engine::general_purpose::STANDARD.encode(data),
            "sha256": sha256,
        });
        Self::decode(self.post(&format!("{}/{}/chunks", target.prefix(), seg(id)), body).await?)
    }

    /// The receiver's verified byte offset of file `file` (`FR-F5`): where to continue.
    pub async fn transfer_resume_offset(&self, id: &str, file: usize) -> ApiResult<u64> {
        self.transfer_resume_offset_at(&TransferTarget::Server, id, file).await
    }

    /// [`Api::transfer_resume_offset`] at `target`.
    pub async fn transfer_resume_offset_at(&self, target: &TransferTarget, id: &str, file: usize) -> ApiResult<u64> {
        let r: crate::core::transfers::ResumeOffset =
            self.get(&format!("{}/{}/resume-offset/{file}", target.prefix(), seg(id))).await?;
        Ok(r.offset)
    }

    /// Asks the receiver to verify and store the files of transfer `id`.
    pub async fn complete_transfer(&self, id: &str) -> ApiResult<Vec<crate::core::transfers::StoredFile>> {
        self.complete_transfer_at(&TransferTarget::Server, id).await
    }

    /// [`Api::complete_transfer`] at `target`.
    pub async fn complete_transfer_at(
        &self,
        target: &TransferTarget,
        id: &str,
    ) -> ApiResult<Vec<crate::core::transfers::StoredFile>> {
        let r: crate::core::transfers::Completed =
            Self::decode(self.post(&format!("{}/{}/complete", target.prefix(), seg(id)), json!({})).await?)?;
        Ok(r.stored)
    }

    pub async fn pause_transfer(&self, id: &str) -> ApiResult<crate::core::transfers::TransferItem> {
        self.transfer_control_at(&TransferTarget::Server, id, "pause").await
    }

    pub async fn resume_transfer(&self, id: &str) -> ApiResult<crate::core::transfers::TransferItem> {
        self.transfer_control_at(&TransferTarget::Server, id, "resume").await
    }

    /// Pauses (`op` `"pause"`) or resumes (`"resume"`) transfer `id` at `target`.
    pub async fn transfer_control_at(
        &self,
        target: &TransferTarget,
        id: &str,
        op: &str,
    ) -> ApiResult<crate::core::transfers::TransferItem> {
        Self::decode(self.post(&format!("{}/{}/{}", target.prefix(), seg(id), seg(op)), json!({})).await?)
    }

    /// Cancels an offer or a transfer; the receiver removes the partial files (`FR-F4`).
    pub async fn cancel_transfer(&self, id: &str) -> ApiResult<crate::core::transfers::HistoryRecord> {
        self.cancel_transfer_at(&TransferTarget::Server, id).await
    }

    /// [`Api::cancel_transfer`] at `target`.
    pub async fn cancel_transfer_at(
        &self,
        target: &TransferTarget,
        id: &str,
    ) -> ApiResult<crate::core::transfers::HistoryRecord> {
        Self::decode(self.post(&format!("{}/{}/cancel", target.prefix(), seg(id)), json!({})).await?)
    }

    pub async fn transfer_history(&self) -> ApiResult<Vec<crate::core::transfers::HistoryRecord>> {
        self.get("/transfers/history").await
    }

    /// Clears the history; received files stay on disk (`FR-F8`).
    pub async fn clear_transfer_history(&self) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, "/transfers/history", None).await?)?;
        Ok(())
    }
}

// ---- received files on the receiving computer (FR-F8, #1221) ---------------------------------

/// Path of `GET /transfers/received/{*path}` for a received file's `name` (the path below the
/// received-files folder, `/`-separated, as the snapshot lists it): each part encoded, the `/`
/// between them kept.
pub(crate) fn received_file_path(name: &str) -> String {
    let parts: Vec<String> = name.split('/').map(seg).collect();
    format!("/transfers/received/{}", parts.join("/"))
}

/// The file a download writes before it is complete: `<dest>.part`.
pub fn received_part_path(dest: &std::path::Path) -> std::path::PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".part");
    dest.with_file_name(name)
}

/// A response body read chunk by chunk, whichever way the server is reached.
enum Download {
    Http(reqwest::Response),
    Peer(hyper::body::Incoming),
}

impl Download {
    async fn chunk(&mut self) -> ApiResult<Option<Bytes>> {
        match self {
            Download::Http(r) => Ok(r.chunk().await?),
            Download::Peer(b) => loop {
                match b.frame().await {
                    None => return Ok(None),
                    Some(Err(e)) => return Err(peer_err(e)),
                    Some(Ok(f)) => {
                        if let Ok(data) = f.into_data() {
                            return Ok(Some(data));
                        }
                    }
                }
            },
        }
    }
}

impl Api {
    /// Opens `GET <path>` and answers its body unread with the declared length; a refusal is
    /// read whole and answered as [`Api::check`] would.
    async fn open_get(&self, path: &str) -> ApiResult<(Download, Option<u64>)> {
        match &self.reach {
            Reach::Http(http) => {
                let url = format!("{}/api{path}", self.base);
                let request = |auth: Option<header::HeaderMap>| {
                    let mut req = http.get(&url);
                    if let Some(headers) = auth {
                        req = req.headers(headers);
                    }
                    req.send()
                };
                let mut res = request(self.auth_headers()).await?;
                // A rotated server token (#369): re-read it once and retry when it changed.
                if res.status() == StatusCode::UNAUTHORIZED && self.reload_token() {
                    res = request(self.auth_headers()).await?;
                }
                let status = res.status();
                if !status.is_success() {
                    let body = res.bytes().await?;
                    return Err(Self::check(Raw { status, body }).expect_err("a failure status is an error"));
                }
                let len = res.content_length();
                Ok((Download::Http(res), len))
            }
            Reach::Peer { network, addr } => {
                let stream = network.open(addr, SERVER_SERVICE).await.map_err(peer_err)?;
                let mut sender =
                    ember_network::transport::http::http1_handshake::<Full<Bytes>>(stream).await.map_err(peer_err)?;
                let req = hyper::Request::builder()
                    .method(Method::GET)
                    .uri(format!("http://{PEER_HOST}/api{path}"))
                    .header(header::HOST, PEER_HOST)
                    .body(Full::default())
                    .map_err(peer_err)?;
                let resp = sender.send_request(req).await.map_err(peer_err)?;
                let status = resp.status();
                let len = resp
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok());
                if !status.is_success() {
                    let body = resp.into_body().collect().await.map_err(peer_err)?.to_bytes();
                    return Err(Self::check(Raw { status, body }).expect_err("a failure status is an error"));
                }
                Ok((Download::Peer(resp.into_body()), len))
            }
        }
    }

    /// Downloads the received file `name` from the receiving computer (`FR-F8`, #1221,
    /// `GET /api/transfers/received/{*path}`) into `dest`, a chunk at a time, and answers the
    /// bytes written. `progress` gets the bytes so far and the declared total after each chunk.
    ///
    /// The bytes go to `<dest>.part` ([`received_part_path`]) and are renamed to `dest` only
    /// when every declared byte arrived, so `dest` is never a partial file; a failed download
    /// removes the part file. The parent folders of `dest` are created.
    pub async fn download_received_file(
        &self,
        name: &str,
        dest: &std::path::Path,
        mut progress: impl FnMut(u64, Option<u64>) + Send,
    ) -> Result<u64, crate::core::transfers::ReceivedFileError> {
        use crate::core::transfers::ReceivedFileError;
        // A URL resolves `.` and `..` parts before it is sent, so such a name would reach
        // another route; it is refused here, as the server refuses it (`FR-F8`).
        let climbs = name.split('/').any(|p| p.is_empty() || p == "." || p == "..");
        if climbs || name.contains('\\') || name.contains('\0') {
            return Err(ReceivedFileError::Refused);
        }
        let (mut body, total) = self.open_get(&received_file_path(name)).await.map_err(|e| {
            tracing::warn!("downloading a received file failed: {e}");
            ReceivedFileError::from_api(&e)
        })?;
        let part = received_part_path(dest);
        let written = Self::write_download(&mut body, total, &part, &mut progress).await;
        let written = match written {
            Ok(n) => n,
            Err(e) => {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(e);
            }
        };
        if let Err(e) = tokio::fs::rename(&part, dest).await {
            tracing::warn!("storing a received file in the cache failed: {e}");
            let _ = tokio::fs::remove_file(&part).await;
            return Err(ReceivedFileError::Disk);
        }
        Ok(written)
    }

    async fn write_download(
        body: &mut Download,
        total: Option<u64>,
        part: &std::path::Path,
        progress: &mut (impl FnMut(u64, Option<u64>) + Send),
    ) -> Result<u64, crate::core::transfers::ReceivedFileError> {
        use crate::core::transfers::ReceivedFileError;
        use tokio::io::AsyncWriteExt;
        let disk = |e: std::io::Error| {
            tracing::warn!("writing a received file to the cache failed: {e}");
            ReceivedFileError::Disk
        };
        if let Some(dir) = part.parent() {
            tokio::fs::create_dir_all(dir).await.map_err(disk)?;
        }
        let mut file = tokio::fs::File::create(part).await.map_err(disk)?;
        let mut done = 0u64;
        progress(done, total);
        loop {
            let chunk = body.chunk().await.map_err(|e| {
                tracing::warn!("a received file's download broke off: {e}");
                ReceivedFileError::Incomplete
            })?;
            let Some(chunk) = chunk else { break };
            file.write_all(&chunk).await.map_err(disk)?;
            done += chunk.len() as u64;
            progress(done, total);
        }
        file.flush().await.map_err(disk)?;
        file.sync_all().await.map_err(disk)?;
        if total.is_some_and(|t| t != done) {
            return Err(ReceivedFileError::Incomplete);
        }
        Ok(done)
    }
}

/// Percent-encode one path segment (ids are UUIDs today, but approval ids come from agents).
pub(crate) fn seg(s: &str) -> String {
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

/// Path of `GET /usage`, with `?days=` when given.
fn usage_path(days: Option<u32>) -> String {
    match days {
        Some(n) => format!("/usage?days={n}"),
        None => "/usage".to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Listening ports of a computer's sessions (FR-P7)
// ---------------------------------------------------------------------------------------------

/// How far a listening port is reachable. An unknown value from a newer node reads as `Lan`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortScope {
    Loopback,
    Any,
    #[default]
    #[serde(other)]
    Lan,
}

/// The terminal or job a listening process belongs to (`kind` is `term` or `job`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PortOwner {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub id: String,
}

/// One TCP port in LISTEN state under a node-owned terminal or job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ListeningPort {
    pub port: u16,
    #[serde(default)]
    pub scope: PortScope,
    /// Executable name only.
    #[serde(default)]
    pub process: String,
    #[serde(default)]
    pub owner: PortOwner,
    /// The address the socket is bound to, when it is one specific address: the port answers
    /// on that address only (FR-L18, #519). Absent for a port bound to every address and from
    /// older nodes.
    #[serde(default)]
    pub address: Option<String>,
}

/// `GET /api/computers/{id}/ports` answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Ports {
    #[serde(default)]
    pub ports: Vec<ListeningPort>,
    /// False where the node cannot look (not Linux or macOS). Older nodes omit it: true.
    #[serde(default = "ports_supported_default")]
    pub supported: bool,
}

impl Default for Ports {
    fn default() -> Self {
        Ports { ports: Vec::new(), supported: true }
    }
}

fn ports_supported_default() -> bool {
    true
}

impl Api {
    /// Listening TCP ports of the processes under a computer's terminals and jobs (FR-P7).
    pub async fn computer_ports(&self, computer_id: &str) -> ApiResult<Ports> {
        self.get(&ports_path(computer_id)).await
    }
}

fn ports_path(computer_id: &str) -> String {
    format!("/computers/{}/ports", seg(computer_id))
}

/// One client attached to a persistent terminal (FR-P3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct TermClientInfo {
    pub client: u64,
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub read_only: bool,
}

/// A persistent terminal on a computer, as `GET /api/computers/{id}/terms` lists it (FR-P6).
/// Only the fields a session list needs; unknown fields are ignored so a newer node still decodes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct TermSummary {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    /// What started it: `ide-vscode`, `ide-ember`, `agent` or `user`.
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// `running`, `exited` or `lost`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
    #[serde(default)]
    pub created_ms: i64,
    #[serde(default)]
    pub last_activity_ms: i64,
    #[serde(default)]
    pub clients: Vec<TermClientInfo>,
    /// The client in control (FR-P4), if any.
    #[serde(default)]
    pub controller: Option<TermClientInfo>,
    #[serde(default)]
    pub survives_node_restart: bool,
    #[serde(default)]
    pub adopted: bool,
}

/// Filters for [`Api::computer_terms`]; `None` leaves a filter out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TermFilter {
    pub project: Option<String>,
    pub origin: Option<String>,
    pub running: Option<bool>,
}

impl Api {
    /// Persistent terminals on a computer (`local` for this server's machine), oldest first (FR-P6).
    pub async fn computer_terms(&self, computer_id: &str, filter: &TermFilter) -> ApiResult<Vec<TermSummary>> {
        self.get(&terms_path(computer_id, filter)).await
    }

    /// Kill a terminal: SIGHUP, then SIGKILL after 3 s, or `signal` (FR-P6).
    pub async fn computer_term_kill(&self, computer_id: &str, term_id: &str, signal: Option<i32>) -> ApiResult<()> {
        let body = match signal {
            Some(s) => json!({ "signal": s }),
            None => json!({}),
        };
        Self::check(self.post(&format!("{}/kill", term_path(computer_id, term_id)), body).await?)?;
        Ok(())
    }

    /// Take (`take: true`) or release control for an attached client id (FR-P4).
    pub async fn computer_term_control(&self, computer_id: &str, term_id: &str, client: u64, take: bool) -> ApiResult<()> {
        let body = json!({ "client": client, "take": take });
        Self::check(self.post(&format!("{}/control", term_path(computer_id, term_id)), body).await?)?;
        Ok(())
    }

    /// Remove a finished terminal's record (409 while it runs).
    pub async fn computer_term_remove(&self, computer_id: &str, term_id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &term_path(computer_id, term_id), None).await?)?;
        Ok(())
    }
}

fn term_path(computer_id: &str, term_id: &str) -> String {
    format!("/computers/{}/terms/{}", seg(computer_id), seg(term_id))
}

fn terms_path(computer_id: &str, f: &TermFilter) -> String {
    let mut q = Vec::new();
    if let Some(p) = &f.project {
        q.push(format!("project={}", seg(p)));
    }
    if let Some(o) = &f.origin {
        q.push(format!("origin={}", seg(o)));
    }
    if let Some(r) = f.running {
        q.push(format!("running={r}"));
    }
    let base = format!("/computers/{}/terms", seg(computer_id));
    if q.is_empty() { base } else { format!("{base}?{}", q.join("&")) }
}

#[cfg(test)]
mod terms_tests {
    use super::*;

    #[test]
    fn fr_p6_terms_paths_escape_ids_and_carry_filters() {
        assert_eq!(terms_path("local", &TermFilter::default()), "/computers/local/terms");
        let f = TermFilter { project: Some("/a b".into()), origin: Some("agent".into()), running: Some(true) };
        assert_eq!(terms_path("c 1", &f), "/computers/c%201/terms?project=%2Fa%20b&origin=agent&running=true");
        assert_eq!(term_path("local", "ab/c"), "/computers/local/terms/ab%2Fc");
    }

    #[test]
    fn fr_p6_a_term_list_entry_decodes_with_origin_and_controller() {
        let t: TermSummary = serde_json::from_value(json!({
            "id": "3f2a", "key": null, "title": "zsh", "origin": "ide-vscode", "project": "/p",
            "argv": ["/bin/zsh", "-l"], "cwd": "/p", "pid": 4242, "state": "running",
            "exit_code": null, "signal": null, "size": {"rows": 40, "cols": 120},
            "created_ms": 1, "finished_ms": null, "last_activity_ms": 2, "tags": {},
            "clients": [{"client": 7, "device": "Mac", "kind": "vscode-companion", "pid": null,
                         "read_only": false, "size": null, "attached_ms": 0}],
            "controller": {"client": 7, "device": "Mac", "kind": null, "read_only": false},
            "survives_node_restart": true, "adopted": true, "has_screen": true, "future": 1
        }))
        .unwrap();
        assert_eq!(t.origin, "ide-vscode");
        assert_eq!(t.state, "running");
        assert_eq!(t.controller.as_ref().map(|c| c.client), Some(7));
        assert!(t.adopted && t.survives_node_restart);
    }
}

#[cfg(test)]
mod ports_tests {
    use super::*;

    #[test]
    fn fr_p7_the_ports_path_escapes_the_computer_id() {
        assert_eq!(ports_path("a b"), "/computers/a%20b/ports");
    }

    #[test]
    fn fr_p7_a_ports_answer_decodes() {
        let p: Ports = serde_json::from_value(json!({
            "ports": [
                {"port": 3000, "scope": "loopback", "process": "node", "owner": {"kind": "job", "id": "j1"}},
                {"port": 8080, "scope": "any", "process": "python3", "owner": {"kind": "term", "id": "t1"}},
                {"port": 22, "scope": "future", "process": "x", "owner": {"kind": "term", "id": "t2"}}
            ]
        }))
        .unwrap();
        assert_eq!(p.ports.len(), 3);
        assert_eq!(p.ports[0].scope, PortScope::Loopback);
        assert_eq!(p.ports[0].owner, PortOwner { kind: "job".into(), id: "j1".into() });
        assert_eq!(p.ports[1].scope, PortScope::Any);
        assert_eq!(p.ports[2].scope, PortScope::Lan);
        assert!(p.supported, "an older node omits supported: true");
        assert_eq!(serde_json::from_value::<Ports>(json!({})).unwrap(), Ports::default());
        let off: Ports = serde_json::from_value(json!({"ports": [], "supported": false})).unwrap();
        assert!(!off.supported);
    }

    /// FR-L18 (#519): the bound address of a port, absent from an older node and for a port
    /// bound to every address.
    #[test]
    fn fr_p7_bound_address_reads_when_present() {
        let p: Ports = serde_json::from_value(json!({
            "ports": [
                {"port": 3000, "scope": "lan", "process": "node", "owner": {"kind": "job", "id": "j1"}, "address": "192.168.0.10"},
                {"port": 8080, "scope": "any", "process": "python3", "owner": {"kind": "term", "id": "t1"}}
            ]
        }))
        .unwrap();
        assert_eq!(p.ports[0].address.as_deref(), Some("192.168.0.10"));
        assert_eq!(p.ports[1].address, None);
    }
}

// ---------------------------------------------------------------------------------------------
// Computer metrics (FR-X7, FR-L21)
// ---------------------------------------------------------------------------------------------

/// `GET /api/computers/{id}/metrics` answer: one sample of a computer's status. Decoded
/// tolerantly: a field an older node leaves out becomes its empty value.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct MetricsSample {
    /// Wall clock of the sample, milliseconds since the Unix epoch.
    #[serde(default)]
    pub at_ms: u64,
    #[serde(default)]
    pub cpu: CpuMetrics,
    #[serde(default)]
    pub memory: Option<MemoryMetrics>,
    #[serde(default)]
    pub disks: Vec<DiskMetrics>,
    /// Cumulative byte counters per interface; rates come from two samples.
    #[serde(default)]
    pub network: Vec<NetMetrics>,
    #[serde(default)]
    pub temperatures: Vec<TempMetrics>,
    #[serde(default)]
    pub gpu: GpuReport,
    #[serde(default)]
    pub processes: Vec<ProcessMetrics>,
    #[serde(default)]
    pub process_count: u32,
    /// The processor's name as the OS reports it (`Apple M2 Pro`), #389.
    #[serde(default)]
    pub chip: Option<String>,
    /// The OS name (`macOS`) and version (`15.2`) as the node reads them.
    #[serde(default)]
    pub os_name: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
    /// Why the processes' `power_watts` are empty, when they are.
    #[serde(default)]
    pub power_reason: Option<String>,
    /// The agent processes of Ember sessions on this computer (FR-X7): the server fills it for
    /// the computer its agents run on.
    #[serde(default)]
    pub sessions: Vec<SessionProcess>,
    /// Fan speeds the node can read (FR-X7c); empty with `fan_reason` where it cannot.
    #[serde(default)]
    pub fans: Vec<FanMetrics>,
    #[serde(default)]
    pub fan_reason: Option<String>,
}

/// One fan and its speed in RPM (FR-X7c).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct FanMetrics {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub rpm: u32,
}

/// One agent process of a session: the process row with this pid is the member's (FR-L21).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SessionProcess {
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub session: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CpuMetrics {
    #[serde(default)]
    pub total_percent: Option<f32>,
    #[serde(default)]
    pub cores: Vec<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct MemoryMetrics {
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub used_bytes: u64,
    #[serde(default)]
    pub swap_total_bytes: u64,
    #[serde(default)]
    pub swap_used_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct DiskMetrics {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mount: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct NetMetrics {
    #[serde(default)]
    pub interface: String,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct TempMetrics {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub celsius: f32,
}

/// GPU status; `devices` is empty with a `reason` when the node cannot read it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct GpuReport {
    #[serde(default)]
    pub devices: Vec<GpuMetrics>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct GpuMetrics {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub utilization_percent: Option<f32>,
    #[serde(default)]
    pub memory_total_bytes: Option<u64>,
    #[serde(default)]
    pub memory_used_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ProcessMetrics {
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cpu_percent: f32,
    #[serde(default)]
    pub memory_bytes: u64,
    /// Watts drawn by the process, where the node reports it (#389).
    #[serde(default)]
    pub power_watts: Option<f32>,
}

impl Api {
    /// One metrics sample of a computer, with at most `top` processes (FR-X7).
    pub async fn metrics(&self, computer_id: &str, top: u32) -> ApiResult<MetricsSample> {
        self.get(&metrics_path(computer_id, top)).await
    }
}

fn metrics_path(computer_id: &str, top: u32) -> String {
    format!("/computers/{}/metrics?top={top}", seg(computer_id))
}

// ---- computer load and session placement (FR-X7a, FR-X7b) -------------------------------------

/// One computer's load in `GET /api/computers/load` (FR-X7a). A value the node does not report
/// is `None`; an unreachable computer has `reachable: false` and its error.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ComputerLoad {
    pub computer_id: String,
    pub reachable: bool,
    pub cpu_percent: Option<f32>,
    pub memory_percent: Option<f32>,
    pub error: Option<String>,
}

/// `GET /api/computers/placements` (FR-X7b): the computer of every session that has one
/// recorded; a session not listed runs on `default` (the main server's computer).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Placements {
    pub default: String,
    pub sessions: std::collections::BTreeMap<String, String>,
}

impl Api {
    /// CPU and memory load of every computer, the local one first (FR-X7a).
    pub async fn computer_load(&self) -> ApiResult<Vec<ComputerLoad>> {
        self.get("/computers/load").await
    }

    /// Which computer each session runs on (FR-X7b).
    pub async fn placements(&self) -> ApiResult<Placements> {
        self.get("/computers/placements").await
    }
}

// ---- sub-agent threads (FR-S16) ---------------------------------------------------------------

/// One sub-agent thread of a session. `status` is the harness's own word (`running`,
/// `completed`, `failed`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SubAgentThread {
    pub task_id: String,
    pub call_id: Option<String>,
    pub agent_type: Option<String>,
    pub description: Option<String>,
    pub status: String,
    pub started_at: i64,
    pub updated_at: i64,
}

/// `GET /api/sessions/{id}/subagents`. `supported: false`: the session's harness reports no
/// sub-agents, so an empty list says nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SubAgents {
    pub session_id: String,
    pub supported: bool,
    pub threads: Vec<SubAgentThread>,
}

impl Api {
    /// Every session's latest activity (FR-S17).
    pub async fn session_activities(&self) -> ApiResult<Vec<crate::core::wire::SessionActivity>> {
        self.get("/sessions/activity").await
    }

    /// A session's sub-agent threads (FR-S16).
    pub async fn subagents(&self, session_id: &str) -> ApiResult<SubAgents> {
        self.get(&format!("/sessions/{}/subagents", seg(session_id))).await
    }

    /// A session's context use as its harness reported it (FR-L18.12).
    pub async fn session_context(&self, session_id: &str) -> ApiResult<SessionContext> {
        self.get(&format!("/sessions/{}/context", seg(session_id))).await
    }

    /// The files changed in a session's folder since its start commit (FR-L18.14).
    pub async fn session_changes(&self, session_id: &str) -> ApiResult<SessionChanges> {
        self.get(&format!("/sessions/{}/changes", seg(session_id))).await
    }

    /// The pull requests a session made (FR-L18.13).
    pub async fn session_outputs(&self, session_id: &str) -> ApiResult<SessionOutputs> {
        self.get(&format!("/sessions/{}/outputs", seg(session_id))).await
    }
}

/// One pull request of [`SessionOutputs`]. `state` is `open`, `closed` or `merged`, and `None`
/// when only its creation is known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SessionOutput {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: Option<String>,
    pub head: Option<String>,
    pub created_at: i64,
}

/// `GET /api/sessions/{id}/outputs` (FR-L18.13), newest first. `source` is `github` or `relay`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SessionOutputs {
    pub session_id: String,
    pub source: String,
    pub outputs: Vec<SessionOutput>,
}

/// `GET /api/sessions/{id}/context` (FR-L18.12). Without `supported` no figure is known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SessionContext {
    pub session_id: String,
    pub supported: bool,
    /// `harness` or `not_reported_yet` when not supported.
    pub reason: Option<String>,
    pub used_tokens: Option<u64>,
    pub window_tokens: Option<u64>,
    pub model: Option<String>,
    pub reported_at: Option<i64>,
}

/// One file of [`SessionChanges`]. A file without counts (binary, or too large) has neither.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SessionChange {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
}

/// `GET /api/sessions/{id}/changes` (FR-L18.14).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SessionChanges {
    pub session_id: String,
    pub base: String,
    pub files: Vec<SessionChange>,
    pub additions: u64,
    pub deletions: u64,
}

// ---- agent communication timeline (FR-L18.5) ----------------------------------------------------

/// One stretch of a lane, Unix milliseconds: `kind` is `think`, `tool`, `wait` or `fail`; `end`
/// is `None` while the stretch is still open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TimelineSpan {
    pub kind: String,
    pub start: i64,
    pub end: Option<i64>,
}

/// One session of the project, with the spans the server folded from its stored events.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TimelineLane {
    pub session_id: String,
    pub title: String,
    pub agent: String,
    pub leader: bool,
    /// The session was archived after it worked in the window; its lane stays, marked.
    pub archived: bool,
    pub spans: Vec<TimelineSpan>,
}

/// An A2A message from one session of the project to another, as the server stored it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TimelineHandoff {
    pub id: String,
    pub from_session: String,
    pub to_session: String,
    pub at: i64,
    pub delivered_at: Option<i64>,
    pub report: bool,
}

/// `GET /api/projects/{name}/timeline`: the window `[from, to]`, the lanes (leader first) and
/// the hand-offs, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ProjectTimeline {
    pub project: String,
    pub from: i64,
    pub to: i64,
    pub lanes: Vec<TimelineLane>,
    pub handoffs: Vec<TimelineHandoff>,
}

impl Api {
    /// The project's agent communication timeline over the server's default window, the last
    /// 60 minutes (FR-L18.5).
    pub async fn project_timeline(&self, project: &str) -> ApiResult<ProjectTimeline> {
        self.get(&format!("/projects/{}/timeline", seg(project))).await
    }
}

#[cfg(test)]
mod timeline_tests {
    use super::*;

    #[test]
    fn fr_l18_5_timeline_decodes_lanes_spans_and_handoffs() {
        let t: ProjectTimeline = serde_json::from_value(json!({
            "project": "acme", "from": 1000, "to": 5000,
            "lanes": [{"session_id": "s1", "title": "리더", "agent": "codex", "status": "running", "leader": true,
                       "spans": [{"kind": "think", "start": 1100, "end": 1200}, {"kind": "tool", "start": 1200, "end": null}]}],
            "handoffs": [{"id": "m1", "from_session": "s1", "to_session": "s2", "at": 1300, "delivered_at": null, "report": false, "later": 1}]
        }))
        .unwrap();
        assert_eq!((t.project.as_str(), t.from, t.to), ("acme", 1000, 5000));
        assert!(t.lanes[0].leader);
        assert_eq!(t.lanes[0].spans[1], TimelineSpan { kind: "tool".into(), start: 1200, end: None });
        assert_eq!((t.handoffs[0].from_session.as_str(), t.handoffs[0].to_session.as_str(), t.handoffs[0].at), ("s1", "s2", 1300));
    }
}

#[cfg(test)]
mod load_placement_subagent_tests {
    use super::*;

    #[test]
    fn fr_x7a_load_decodes_numbers_and_an_unreachable_computer() {
        let l: Vec<ComputerLoad> = serde_json::from_value(json!([
            {"computer_id": "local", "reachable": true, "cpu_percent": 12.5, "memory_percent": 40.0},
            {"computer_id": "pi", "reachable": false, "cpu_percent": null, "memory_percent": null, "error": "refused"}
        ]))
        .unwrap();
        assert_eq!(l[0].cpu_percent, Some(12.5));
        assert!(!l[1].reachable && l[1].cpu_percent.is_none());
        assert_eq!(l[1].error.as_deref(), Some("refused"));
    }

    #[test]
    fn fr_x7b_placements_decode() {
        let p: Placements = serde_json::from_value(json!({"default": "local", "sessions": {"s1": "pi"}})).unwrap();
        assert_eq!(p.default, "local");
        assert_eq!(p.sessions.get("s1").map(String::as_str), Some("pi"));
    }

    #[test]
    fn fr_s16_sub_agents_decode() {
        let s: SubAgents = serde_json::from_value(json!({
            "session_id": "s", "supported": true,
            "threads": [{"task_id": "t", "call_id": "c", "agent_type": "Explore", "description": "find", "status": "running", "started_at": 1, "updated_at": 2}]
        }))
        .unwrap();
        assert!(s.supported);
        assert_eq!(s.threads[0].agent_type.as_deref(), Some("Explore"));
        let none: SubAgents = serde_json::from_value(json!({"session_id": "s"})).unwrap();
        assert!(!none.supported && none.threads.is_empty());
    }

    #[test]
    fn fr_x7c_a_sample_decodes_fans_and_an_older_node_has_none() {
        let s: MetricsSample = serde_json::from_value(json!({"fans": [{"label": "CPU Fan", "rpm": 950}]})).unwrap();
        assert_eq!(s.fans, vec![FanMetrics { label: "CPU Fan".into(), rpm: 950 }]);
        let s: MetricsSample = serde_json::from_value(json!({})).unwrap();
        assert!(s.fans.is_empty() && s.fan_reason.is_none());
    }
}

#[cfg(test)]
mod metrics_tests {
    use super::*;

    #[test]
    fn fr_x7_the_metrics_path_escapes_the_computer_id() {
        assert_eq!(metrics_path("a b", 20), "/computers/a%20b/metrics?top=20");
    }

    #[test]
    fn fr_x7_a_sample_decodes_chip_os_power_and_sessions_and_an_older_node_leaves_them_empty() {
        let s: MetricsSample = serde_json::from_value(serde_json::json!({
            "at_ms": 5,
            "chip": "Apple M2 Pro",
            "os_name": "macOS",
            "os_version": "15.2",
            "power_reason": "not collected",
            "processes": [{"pid": 7, "name": "claude", "cpu_percent": 3.0, "memory_bytes": 1, "power_watts": 1.5}],
            "sessions": [{"pid": 7, "session": "s1"}]
        }))
        .unwrap();
        assert_eq!(s.chip.as_deref(), Some("Apple M2 Pro"));
        assert_eq!((s.os_name.as_deref(), s.os_version.as_deref()), (Some("macOS"), Some("15.2")));
        assert_eq!(s.power_reason.as_deref(), Some("not collected"));
        assert_eq!(s.processes[0].power_watts, Some(1.5));
        assert_eq!(s.sessions, vec![SessionProcess { pid: 7, session: "s1".into() }]);
        let old: MetricsSample = serde_json::from_value(serde_json::json!({
            "at_ms": 5, "processes": [{"pid": 7, "name": "a", "cpu_percent": 0.0, "memory_bytes": 0}]
        }))
        .unwrap();
        assert_eq!((old.chip, old.os_name, old.os_version, old.power_reason), (None, None, None, None));
        assert!(old.sessions.is_empty());
        assert_eq!(old.processes[0].power_watts, None);
    }

    #[test]
    fn fr_x7_a_full_sample_decodes() {
        let s: MetricsSample = serde_json::from_value(json!({
            "at_ms": 5,
            "cpu": {"total_percent": 12.5, "cores": [10.0, 15.0]},
            "memory": {"total_bytes": 16, "used_bytes": 8, "swap_total_bytes": 4, "swap_used_bytes": 1},
            "disks": [{"name": "d", "mount": "/", "total_bytes": 100, "available_bytes": 40}],
            "network": [{"interface": "en0", "rx_bytes": 7, "tx_bytes": 9}],
            "temperatures": [{"label": "cpu", "celsius": 51.5}],
            "gpu": {"devices": [], "reason": "not readable"},
            "processes": [{"pid": 1, "name": "init", "cpu_percent": 0.5, "memory_bytes": 1024}],
            "process_count": 300
        }))
        .unwrap();
        assert_eq!(s.cpu.cores.len(), 2);
        assert_eq!(s.memory.as_ref().unwrap().used_bytes, 8);
        assert_eq!(s.gpu.reason.as_deref(), Some("not readable"));
        assert_eq!(s.processes[0].pid, 1);
        assert_eq!(s.process_count, 300);
    }

    #[test]
    fn fr_x7_a_sample_with_missing_fields_decodes_to_empty_values() {
        let s: MetricsSample = serde_json::from_value(json!({"at_ms": 1, "cpu": {"total_percent": null}})).unwrap();
        assert_eq!(s.cpu.total_percent, None);
        assert!(s.memory.is_none() && s.disks.is_empty() && s.processes.is_empty());
        let s: MetricsSample = serde_json::from_value(json!({})).unwrap();
        assert_eq!(s, MetricsSample::default());
    }
}

/// Answer of `GET /api/owner/profile` (FR-S20): the owner's name and where it came from (`set`
/// by a person, or `hub` for the linked hub account's GitHub login). Both absent while the
/// server has no name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OwnerProfile {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

/// Answer of `GET /api/whoami` (FR-N8). `door` is `local` or `transport`; `peer_id` is set only
/// over the transport; `scope` is `full`, `read_only` or `chat_only`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whoami {
    pub door: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    pub scope: String,
}

#[cfg(test)]
mod whoami_tests {
    use super::Whoami;

    #[test]
    fn whoami_decodes_both_doors() {
        let local: Whoami = serde_json::from_str(r#"{"door":"local","scope":"full"}"#).unwrap();
        assert_eq!(local, Whoami { door: "local".into(), peer_id: None, scope: "full".into() });
        let remote: Whoami =
            serde_json::from_str(r#"{"door":"transport","peer_id":"abc","scope":"chat_only"}"#).unwrap();
        assert_eq!(remote.peer_id.as_deref(), Some("abc"));
        assert_eq!(remote.scope, "chat_only");
        assert_eq!(serde_json::to_string(&local).unwrap(), r#"{"door":"local","scope":"full"}"#);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-F8 (#1221): a received file's path keeps its folders and encodes each part.
    #[test]
    fn received_download_path_encodes_each_part() {
        assert_eq!(received_file_path("notes.pdf"), "/transfers/received/notes.pdf");
        assert_eq!(received_file_path("photos/a b.png"), "/transfers/received/photos/a%20b.png");
        assert_eq!(received_file_path("스샷.png"), "/transfers/received/%EC%8A%A4%EC%83%B7.png");
        assert_eq!(received_file_path("a?b#c"), "/transfers/received/a%3Fb%23c");
        assert_eq!(
            received_part_path(std::path::Path::new("/cache/ember/received/s/a.png")),
            std::path::PathBuf::from("/cache/ember/received/s/a.png.part")
        );
    }

    #[test]
    fn fr_t11_answer_question_posts_exact_body() {
        assert_eq!(question_answer_path("s 1", "r/1"), "/sessions/s%201/questions/r%2F1/answer");
        let a = QuestionAnswer { question_id: "q0".into(), values: vec!["blue".into()] };
        assert_eq!(
            question_reply_body(&QuestionReply::Answers(vec![a])),
            json!({"answers": [{"question_id": "q0", "values": ["blue"]}]})
        );
        assert_eq!(question_reply_body(&QuestionReply::Skip), json!({"decline": true}));
        let secret = QuestionReply::Answers(vec![QuestionAnswer { question_id: "q".into(), values: vec!["hunter2".into()] }]);
        assert!(!format!("{secret:?}").contains("hunter2"));
    }

    #[test]
    fn fr_t11_question_error_texts_are_fixed_korean() {
        let st = |status: u16| ApiError::Status { status, message: "secret server text".into(), code: None };
        let all = [
            (st(404), QuestionCallError::Gone),
            (st(400), QuestionCallError::Invalid),
            (st(409), QuestionCallError::NoAgent),
            (st(403), QuestionCallError::NotOwner),
            (ApiError::Unauthorized("x".into()), QuestionCallError::NotOwner),
            (st(422), QuestionCallError::Unsupported),
            (st(500), QuestionCallError::Failed),
            (ApiError::Peer("p".into()), QuestionCallError::Failed),
        ];
        for (e, want) in all {
            assert_eq!(QuestionCallError::from_error(&e), want);
            let t = question_error_ko(&e);
            assert!(!t.contains("secret server text"));
            assert!(t.ends_with('.') && t.chars().any(|c| ('가'..='힣').contains(&c)));
        }
        assert!(QuestionCallError::Gone.is_terminal() && QuestionCallError::NoAgent.is_terminal());
        assert!(!QuestionCallError::Invalid.is_terminal() && !QuestionCallError::Failed.is_terminal());
    }

    #[test]
    fn fr_s11_http_client_sends_bearer_only_with_a_token() {
        let with = Api::with_token("http://127.0.0.1:1", Some("tok".into())).unwrap();
        let req = with.push_request(&with.push_url()).unwrap();
        let value = req.headers().get(header::AUTHORIZATION).expect("header on the upgrade");
        assert_eq!(value, "Bearer tok");
        assert!(value.is_sensitive());
        let without = Api::with_token("http://127.0.0.1:1", None).unwrap();
        assert!(without.push_request(&without.push_url()).unwrap().headers().get(header::AUTHORIZATION).is_none());
    }

    #[test]
    fn fr_s11_debug_output_never_holds_the_token() {
        let api = Api::with_token("http://127.0.0.1:1", Some("secret".into())).unwrap();
        assert!(!format!("{api:?}").contains("secret"));
    }

    #[test]
    fn fr_s11_no_token_is_sent_to_a_remote_host() {
        let api = Api::with_token("https://example.com", Some("secret".into())).unwrap();
        assert!(api.push_request(&api.push_url()).unwrap().headers().get(header::AUTHORIZATION).is_none());
    }

    #[test]
    fn fr_s11_401_maps_to_the_auth_error() {
        let raw = Raw { status: StatusCode::UNAUTHORIZED, body: Bytes::from_static(br#"{"error":"unauthorized"}"#) };
        let err = Api::check(raw).expect_err("401 is an error");
        assert!(matches!(&err, ApiError::Unauthorized(m) if m == "unauthorized"));
        assert_eq!(err.status(), Some(401));
        let other = Raw { status: StatusCode::FORBIDDEN, body: Bytes::from_static(b"no") };
        assert!(matches!(Api::check(other), Err(ApiError::Status { status: 403, .. })));
    }

    #[test]
    fn fr_t17_client_error_code_is_exposed() {
        let raw = Raw {
            status: StatusCode::BAD_REQUEST,
            body: Bytes::from_static(br#"{"error":"hours must be a whole number from 1 to 168","code":"invalid_hours"}"#),
        };
        let e = Api::check(raw).expect_err("an error");
        assert_eq!(e.code(), Some("invalid_hours"));
        assert_eq!(e.status(), Some(400));
        assert_eq!(e.to_string(), "server answered 400: hours must be a whole number from 1 to 168");
        let raw = Raw { status: StatusCode::NOT_FOUND, body: Bytes::from_static(br#"{"error":"invite i1 not found","code":"not_found"}"#) };
        assert_eq!(Api::check(raw).expect_err("an error").code(), Some("not_found"));
        let raw = Raw { status: StatusCode::INTERNAL_SERVER_ERROR, body: Bytes::from_static(b"plain") };
        assert_eq!(Api::check(raw).expect_err("an error").code(), None);
    }

    #[test]
    fn fr_t14_client_not_a_member_code_and_invite_body() {
        let e = ApiError::NotAMember { message: "m".into(), unknown: vec![] };
        assert_eq!(e.code(), Some("not_a_member"));
        assert_eq!(ApiError::Unauthorized("x".into()).code(), None);
        assert_eq!(crate::core::channels::new_invite_body(None), json!({}));
    }

    #[test]
    fn fr_t10_client_not_a_member_maps_to_its_error() {
        let body = br#"{"error":"not a member: ghost","code":"not_a_member","reason":"not_a_member","unknown":["ghost","zed"]}"#;
        let raw = Raw { status: StatusCode::BAD_REQUEST, body: Bytes::from_static(body) };
        let err = Api::check(raw).expect_err("400 is an error");
        assert_eq!(err.status(), Some(400));
        assert!(err.to_string().contains("not a member: ghost"));
        match err {
            ApiError::NotAMember { message, unknown } => {
                assert_eq!(message, "not a member: ghost");
                assert_eq!(unknown, vec!["ghost".to_string(), "zed".to_string()]);
            }
            other => panic!("expected NotAMember, got {other:?}"),
        }
        // Another 400, with or without a code, stays a plain status error.
        for b in [&br#"{"error":"bad","code":"invalid"}"#[..], b"nope"] {
            let raw = Raw { status: StatusCode::BAD_REQUEST, body: Bytes::copy_from_slice(b) };
            assert!(matches!(Api::check(raw), Err(ApiError::Status { status: 400, .. })));
        }
    }

    #[test]
    fn fr_u7_usage_path_carries_days() {
        assert_eq!(usage_path(None), "/usage");
        assert_eq!(usage_path(Some(14)), "/usage?days=14");
    }

    #[test]
    fn fr_u7_daily_usage_decodes_server_rows() {
        let rows: Vec<DailyUsage> = serde_json::from_value(json!([
            {"account_id": "gpt-1", "day": "2026-10-25", "input_tokens": 1200, "output_tokens": 34, "reports": 3},
            {"account_id": null, "day": "2026-10-26", "input_tokens": 5, "output_tokens": 6, "reports": 1}
        ]))
        .unwrap();
        assert_eq!(rows[0].account_id.as_deref(), Some("gpt-1"));
        assert_eq!(rows[0].total_tokens(), 1234);
        assert_eq!((rows[1].account_id.clone(), rows[1].day.as_str()), (None, "2026-10-26"));
    }

    #[test]
    fn fr_s5_fork_body_names_turn_seq() {
        assert_eq!(fork_body(None), json!({}));
        assert_eq!(fork_body(Some(7)), json!({ "turn_seq": 7 }));
    }

    #[test]
    fn fr_s5_session_detail_decodes_fork_fields() {
        let d: SessionDetail = serde_json::from_value(json!({
            "session": {"id":"s","project":"p","agent":"codex","cwd":"/","status":"idle","title":"t",
                        "created_at":1,"updated_at":1,"chat_mode":"agent","last_seq":3},
            "live": false, "can_fork": true, "fork_turns": [2, 5],
            "fork_of": {"parent_id": "q", "turn_seq": 2, "forked_at": 9}
        }))
        .unwrap();
        let info = crate::core::wire::ForkInfo::from(&d);
        assert!(info.can_fork);
        assert_eq!(info.turns, vec![2, 5]);
        assert_eq!(info.origin.unwrap().parent_id, "q");
        // Older servers omit the fields.
        let d: SessionDetail = serde_json::from_value(json!({
            "session": {"id":"s","project":"p","agent":"codex","cwd":"/","status":"idle","title":"t",
                        "created_at":1,"updated_at":1,"chat_mode":"agent","last_seq":3},
            "live": false
        }))
        .unwrap();
        assert!(!crate::core::wire::ForkInfo::from(&d).can_fork);
    }

    #[test]
    fn urls() {
        let api = Api::new("http://h:1/").unwrap();
        assert_eq!(api.push_url(), "ws://h:1/api/push");
        assert_eq!(Api::new("https://h").unwrap().push_url(), "wss://h/api/push");
        assert!(Api::new("h:1").is_err());
        assert_eq!(seg("a b/c"), "a%20b%2Fc");
        assert_eq!(authority_addr("h:1", 80), ("h".to_string(), 1));
        assert_eq!(authority_addr("h", 80), ("h".to_string(), 80));
        assert_eq!(authority_addr("[::1]:8740", 80), ("::1".to_string(), 8740));
    }

    /// A `wss://` socket goes to port 443 unless one is written (FR-S11, #1048).
    #[test]
    fn fr_s11_wss_defaults_to_port_443() {
        assert_eq!(authority_addr("h", 443), ("h".to_string(), 443));
        assert_eq!(authority_addr("[fd00::1]", 443), ("fd00::1".to_string(), 443));
        assert_eq!(authority_addr("h:8443", 443), ("h".to_string(), 8443));
    }

    /// Neither `ws://` nor `wss://`: refused before any connection.
    #[tokio::test]
    async fn fr_s11_other_socket_schemes_are_refused() {
        match socket_io("ftp://127.0.0.1:1/api/push").await {
            Err(ApiError::Push(m)) => assert!(m.contains("not a ws:// or wss://"), "{m}"),
            Err(e) => panic!("expected a refusal, got {e:?}"),
            Ok(_) => panic!("expected a refusal, got a stream"),
        }
    }

    #[test]
    fn fr_n9_socket_urls_follow_the_reach() {
        let api = Api::new("http://h:1/").unwrap();
        assert_eq!(api.socket_url("/push"), api.push_url());
        assert_eq!(api.socket_url("/computers/c/terms/t/attach"), "ws://h:1/api/computers/c/terms/t/attach");
        let net = ember_network::transport::mem::MemNetwork::new();
        let (device, server) = (Network::in_memory(&net), Network::in_memory(&net));
        let peer = Api::over_transport(device, PeerAddr::new(server.peer_id()));
        assert_eq!(peer.socket_url("/computers/c/terms/t/attach"), format!("ws://{PEER_HOST}/api/computers/c/terms/t/attach"));
        // No token header on the transport (the device key is the credential).
        assert!(peer.push_request(&peer.socket_url("/push")).unwrap().headers().get(header::AUTHORIZATION).is_none());
    }

    #[test]
    fn fr_n9_a_refused_socket_upgrade_keeps_status_and_code() {
        use tokio_tungstenite::tungstenite::Error as WsError;
        let body = br#"{"code":"scope_denied","error":"no"}"#.to_vec();
        let resp = http::Response::builder().status(403).body(Some(body)).unwrap();
        let e = socket_error(WsError::Http(Box::new(resp)));
        assert!(e.is_scope_denied(), "{e:?}");
        let resp = http::Response::builder().status(502).body(None).unwrap();
        assert_eq!(socket_error(WsError::Http(Box::new(resp))).status(), Some(502));
        assert!(matches!(socket_error(WsError::ConnectionClosed), ApiError::Push(_)));
    }
}

// ---- token usage summary (FR-U7, #332) ---------------------------------------------------------

/// The period a usage summary covers. A day is a UTC calendar day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsagePeriod {
    /// The last N UTC days including today (the server clamps to 1..=366).
    Days(u32),
    /// One UTC day, `YYYY-MM-DD`.
    Day(String),
}

/// Tokens one harness reported. Missing fields decode as zero or `None`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct AgentUsageRow {
    pub agent: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub turns: u64,
    pub cost_usd: Option<f64>,
}

/// Tokens one session (a member) reported on one day. Missing fields decode as zero or `None`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct SessionDayRow {
    pub session_id: String,
    pub agent: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub turns: u64,
    pub cost_usd: Option<f64>,
}

/// One UTC day of a summary.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct UsageDayRow {
    pub day: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub turns: u64,
    pub cost_usd: Option<f64>,
    pub sessions: u64,
    pub by_agent: Vec<AgentUsageRow>,
    /// Every session that reported usage that day, most tokens first; one that reported
    /// nothing is absent.
    pub by_session: Vec<SessionDayRow>,
}

/// `GET /api/usage/summary`. `cost_usd` is `null` today: the SPEC has no price table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct UsageSummary {
    pub from: String,
    pub to: String,
    pub days: Vec<UsageDayRow>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub turns: u64,
    pub cost_usd: Option<f64>,
    pub by_agent: Vec<AgentUsageRow>,
    pub cost_note: Option<String>,
    /// Approvals answered inside the window (FR-U7a).
    pub approvals_answered: u64,
    /// Median request-to-answer time in ms; `None` when no approval was answered (FR-U7a).
    pub approval_wait_median_ms: Option<u64>,
}

/// `GET /api/sessions/{id}/usage`. `reported: false` means the harness sent no token counts:
/// the totals are then unknown, not zero.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct SessionUsage {
    pub session_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub turns: u64,
    pub cost_usd: Option<f64>,
    pub reported: bool,
    pub cost_note: Option<String>,
}

/// One member's (session's) ended turns and reported tokens over the window of
/// `GET /api/usage/members` (FR-L23.2). `reported: false` means its harness sent no token counts
/// there: `total_tokens` is then unknown, not zero.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct MemberUsageRow {
    pub session_id: String,
    pub agent: String,
    pub completed: u64,
    pub failed: u64,
    pub interrupted: u64,
    pub total_tokens: u64,
    pub reported: bool,
}

/// `GET /api/usage/members?days=&tz=`: every unarchived member that ended a turn in the last
/// `days` local days of the zone, most completed turns first. `from` and `to` are local days.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct MembersUsage {
    pub from: String,
    pub to: String,
    pub members: Vec<MemberUsageRow>,
}

fn members_usage_path(days: u32, tz: &str) -> String {
    let q = serde_urlencoded::to_string([("days", days.to_string()), ("tz", tz.to_string())]).unwrap_or_default();
    format!("/usage/members?{q}")
}

fn usage_summary_path(period: &UsagePeriod, project: Option<&str>) -> String {
    let mut q: Vec<(&str, String)> = match period {
        UsagePeriod::Days(n) => vec![("days", n.to_string())],
        UsagePeriod::Day(d) => vec![("day", d.clone())],
    };
    if let Some(p) = project {
        q.push(("project", p.to_string()));
    }
    let q = serde_urlencoded::to_string(q).unwrap_or_default();
    format!("/usage/summary?{q}")
}

impl Api {
    /// Tokens per UTC day and per harness (FR-U7), for the last N days or one day, optionally
    /// of one project. Cost is `None` until a price table is specified.
    pub async fn usage_summary(&self, period: &UsagePeriod, project: Option<&str>) -> ApiResult<UsageSummary> {
        self.get(&usage_summary_path(period, project)).await
    }

    /// Each member's completed, failed and interrupted turns and reported tokens over the last
    /// `days` days counted in the IANA zone `tz` (FR-L23.2).
    pub async fn usage_members(&self, days: u32, tz: &str) -> ApiResult<MembersUsage> {
        self.get(&members_usage_path(days, tz)).await
    }

    /// Tokens one session's harness reported (FR-U7).
    pub async fn session_usage(&self, id: &str) -> ApiResult<SessionUsage> {
        self.get(&format!("/sessions/{}/usage", seg(id))).await
    }
}

// ---- project settings (FR-L26) ----------------------------------------------------------------

/// Why `PATCH /projects/{name}` failed. The server answers `{error, code}`; the status and the
/// `code` are kept so a UI can pick its own sentence and never shows the raw text.
#[derive(Debug, thiserror::Error)]
pub enum ProjectPatchError {
    /// The server refused the patch: `code` is e.g. `name_taken`, `protected_project`,
    /// `unknown_field`, `not_yet` (absent for an answer without a code).
    #[error("server answered {status} ({code:?}): {message}")]
    Rejected { status: u16, code: Option<String>, message: String },
    /// Anything else: transport, authentication, undecodable answer.
    #[error(transparent)]
    Api(#[from] ApiError),
}

impl ProjectPatchError {
    /// The error `code` of a refusal, if the server sent one.
    pub fn code(&self) -> Option<&str> {
        match self {
            ProjectPatchError::Rejected { code, .. } => code.as_deref(),
            ProjectPatchError::Api(_) => None,
        }
    }

    /// The HTTP status of a refusal.
    pub fn status(&self) -> Option<u16> {
        match self {
            ProjectPatchError::Rejected { status, .. } => Some(*status),
            ProjectPatchError::Api(ApiError::Status { status, .. }) => Some(*status),
            ProjectPatchError::Api(_) => None,
        }
    }

    /// Reads a non-success answer: status, `code` and `error` of a JSON body.
    pub(crate) fn from_answer(status: u16, body: &[u8]) -> ProjectPatchError {
        let text = String::from_utf8_lossy(body).into_owned();
        let v: Option<serde_json::Value> = serde_json::from_str(&text).ok();
        let code = v.as_ref().and_then(|v| v.get("code")).and_then(|c| c.as_str()).map(str::to_string);
        let message = v.as_ref().and_then(|v| v.get("error")).and_then(|e| e.as_str()).map(str::to_string).unwrap_or(text);
        if status == 401 {
            return ProjectPatchError::Api(ApiError::Unauthorized(message));
        }
        ProjectPatchError::Rejected { status, code, message }
    }
}

impl Api {
    /// `PATCH /projects/{name}` (FR-L26): only the fields set in `patch` are sent. Answers the
    /// updated project; a rename answers under the new name.
    pub async fn patch_project(&self, name: &str, patch: &crate::core::wire::ProjectPatch) -> Result<Project, ProjectPatchError> {
        let body = serde_json::to_value(patch).expect("ProjectPatch serialises");
        let raw = self.send(Method::PATCH, &format!("/projects/{}", seg(name)), Some(body)).await?;
        if !raw.status.is_success() {
            return Err(ProjectPatchError::from_answer(raw.status.as_u16(), &raw.body));
        }
        serde_json::from_slice(&raw.body).map_err(|e| ProjectPatchError::Api(ApiError::Decode(e.to_string())))
    }

    /// `DELETE /projects/{name}` (FR-L26, D52 Q2/Q4, #327, #384): deletes an archived project and
    /// its records. A refusal keeps status and `code` (`project_not_archived` 409,
    /// `sessions_running` 409, `protected_project` 403, `not_found` 404).
    pub async fn delete_project(&self, name: &str) -> Result<(), ProjectPatchError> {
        let raw = self.send(Method::DELETE, &format!("/projects/{}", seg(name)), None).await?;
        if !raw.status.is_success() {
            return Err(ProjectPatchError::from_answer(raw.status.as_u16(), &raw.body));
        }
        Ok(())
    }
}

#[cfg(test)]
mod project_patch_tests {
    use super::*;
    use crate::core::wire::{MemberDefaults, ProjectPatch};

    #[test]
    fn fr_l26_a_patch_sends_only_its_set_fields() {
        let p = ProjectPatch { repository: Some("github.com/a/b".into()), ..Default::default() };
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"repository": "github.com/a/b"}));
        assert!(ProjectPatch::default().is_empty());
        assert_eq!(serde_json::to_value(ProjectPatch::default()).unwrap(), json!({}));
    }

    #[test]
    fn fr_l26_clearing_sends_an_empty_string_or_null() {
        let p = ProjectPatch { default_branch: Some(String::new()), member_defaults: Some(None), ..Default::default() };
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"default_branch": "", "member_defaults": null}));
        let p = ProjectPatch {
            member_defaults: Some(Some(MemberDefaults { agent: Some("codex".into()), ..Default::default() })),
            ..Default::default()
        };
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"member_defaults": {"agent": "codex"}}));
    }

    #[test]
    fn fr_l26_profile_overrides_decode_with_tolerant_defaults() {
        let p: Project = serde_json::from_value(json!({"name": "p", "profile_overrides": {"codex": "acc-1", "claude-code": null}})).unwrap();
        assert_eq!(p.profile_overrides.get("codex"), Some(&Some("acc-1".to_string())));
        assert_eq!(p.profile_overrides.get("claude-code"), Some(&None), "a deleted account reads as null");
        let missing: Project = serde_json::from_value(json!({"name": "p"})).unwrap();
        assert!(missing.profile_overrides.is_empty());
        let null: Project = serde_json::from_value(json!({"name": "p", "profile_overrides": null})).unwrap();
        assert!(null.profile_overrides.is_empty());
    }

    #[test]
    fn fr_l26_profile_overrides_patch_sends_the_whole_object_or_nothing() {
        assert_eq!(serde_json::to_value(ProjectPatch::default()).unwrap(), json!({}));
        let mut m = std::collections::BTreeMap::new();
        m.insert("codex".to_string(), Some("acc-1".to_string()));
        let p = ProjectPatch { profile_overrides: Some(m), ..Default::default() };
        assert!(!p.is_empty());
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"profile_overrides": {"codex": "acc-1"}}));
        let p = ProjectPatch { profile_overrides: Some(Default::default()), ..Default::default() };
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"profile_overrides": {}}), "an empty map clears all");
    }

    #[test]
    fn fr_l26_archive_is_sent_as_a_bool() {
        let p = ProjectPatch { archived: Some(true), ..Default::default() };
        assert!(!p.is_empty());
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"archived": true}));
        let p = ProjectPatch { archived: Some(false), ..Default::default() };
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"archived": false}));
    }

    #[test]
    fn fr_l26_leader_session_serializes_and_decodes() {
        let set = ProjectPatch { leader_session: Some(Some("sess-1".into())), ..Default::default() };
        assert!(!set.is_empty());
        assert_eq!(serde_json::to_value(&set).unwrap(), json!({"leader_session": "sess-1"}));
        let clear = ProjectPatch { leader_session: Some(None), ..Default::default() };
        assert!(!clear.is_empty());
        assert_eq!(serde_json::to_value(&clear).unwrap(), json!({"leader_session": null}));
        let omit = ProjectPatch::default();
        assert_eq!(serde_json::to_value(&omit).unwrap(), json!({}));

        let p: Project = serde_json::from_value(json!({"name": "p", "leader_session": "sess-1"})).unwrap();
        assert_eq!(p.leader_session.as_deref(), Some("sess-1"));
        let p_none: Project = serde_json::from_value(json!({"name": "p"})).unwrap();
        assert_eq!(p_none.leader_session, None);
    }

    #[test]
    fn fr_l26_a_delete_refusal_keeps_status_and_code() {
        let e = ProjectPatchError::from_answer(409, br#"{"error":"archive first","code":"project_not_archived"}"#);
        assert_eq!((e.status(), e.code()), (Some(409), Some("project_not_archived")));
        let e = ProjectPatchError::from_answer(409, br#"{"error":"busy","code":"sessions_running","running":2}"#);
        assert_eq!((e.status(), e.code()), (Some(409), Some("sessions_running")));
    }

    #[test]
    fn fr_l26_a_refusal_keeps_status_and_code() {
        let e = ProjectPatchError::from_answer(409, br#"{"error":"name taken","code":"name_taken"}"#);
        assert_eq!((e.status(), e.code()), (Some(409), Some("name_taken")));
        let e = ProjectPatchError::from_answer(502, b"bad gateway");
        assert_eq!((e.status(), e.code()), (Some(502), None));
        assert!(matches!(ProjectPatchError::from_answer(401, b"{}"), ProjectPatchError::Api(ApiError::Unauthorized(_))));
    }

    #[test]
    fn fr_l26_a_project_decodes_with_and_without_the_new_fields() {
        let old: Project = serde_json::from_value(json!({"name": "p", "created_at": 1, "computers": ["local"]})).unwrap();
        assert_eq!((old.repository, old.member_defaults, old.archived), (None, None, false));
        let new: Project = serde_json::from_value(json!({
            "name": "p", "repository": "r", "default_branch": "develop",
            "member_defaults": {"agent": "codex", "mode": "plan"}, "character_style": "crew", "archived": false
        }))
        .unwrap();
        assert_eq!(new.default_branch.as_deref(), Some("develop"));
        assert_eq!(new.member_defaults.unwrap().mode.as_deref(), Some("plan"));
        let nulls: Project = serde_json::from_value(json!({"name": "p", "member_defaults": null, "character_style": null})).unwrap();
        assert_eq!(nulls.member_defaults, None);
    }
}

#[cfg(test)]
mod usage_summary_tests {
    use super::*;

    #[test]
    fn fr_l23_eff_members_path_carries_days_and_the_zone() {
        assert_eq!(members_usage_path(7, "Asia/Seoul"), "/usage/members?days=7&tz=Asia%2FSeoul");
    }

    #[test]
    fn fr_l23_eff_members_decode_the_server_shape() {
        let m: MembersUsage = serde_json::from_value(json!({
            "from": "2026-11-04", "to": "2026-11-10",
            "members": [
                {"session_id": "s1", "agent": "codex", "completed": 4, "failed": 1, "interrupted": 2,
                 "total_tokens": 1200, "reported": true},
                {"session_id": "s2", "completed": 0, "failed": 0, "interrupted": 1}
            ]
        }))
        .unwrap();
        assert_eq!((m.from.as_str(), m.to.as_str()), ("2026-11-04", "2026-11-10"));
        assert_eq!(m.members.len(), 2);
        let a = &m.members[0];
        assert_eq!((a.completed, a.failed, a.interrupted, a.total_tokens, a.reported), (4, 1, 2, 1200, true));
        assert_eq!(a.agent, "codex");
        let b = &m.members[1];
        assert!(!b.reported, "a missing field decodes as not reported, never as a known 0");
        assert_eq!(b.interrupted, 1);
        let empty: MembersUsage = serde_json::from_value(json!({})).unwrap();
        assert!(empty.members.is_empty());
    }

    #[test]
    fn fr_u7_summary_path_carries_days_day_and_project() {
        assert_eq!(usage_summary_path(&UsagePeriod::Days(7), None), "/usage/summary?days=7");
        assert_eq!(
            usage_summary_path(&UsagePeriod::Day("2026-11-06".into()), Some("a b")),
            "/usage/summary?day=2026-11-06&project=a+b"
        );
    }

    #[test]
    fn fr_u7_summary_decodes_server_shape_and_null_cost() {
        let s: UsageSummary = serde_json::from_value(json!({
            "from": "2026-11-05", "to": "2026-11-06",
            "days": [{"day": "2026-11-06", "input_tokens": 10, "output_tokens": 5, "total_tokens": 15,
                      "turns": 2, "cost_usd": null, "sessions": 1,
                      "by_agent": [{"agent": "codex", "input_tokens": 10, "output_tokens": 5, "total_tokens": 15, "turns": 2, "cost_usd": null}]}],
            "input_tokens": 10, "output_tokens": 5, "total_tokens": 15, "turns": 2, "cost_usd": null,
            "by_agent": [], "cost_note": "no price table"
        }))
        .unwrap();
        assert_eq!(s.days[0].by_agent[0].agent, "codex");
        assert_eq!(s.total_tokens, 15);
        assert_eq!(s.cost_usd, None);
        assert_eq!(s.cost_note.as_deref(), Some("no price table"));
    }

    #[test]
    fn fr_u7_summary_decodes_tokens_per_session_of_a_day() {
        let s: UsageSummary = serde_json::from_value(json!({
            "days": [{"day": "2026-11-06", "total_tokens": 45, "turns": 3,
                      "by_session": [
                          {"session_id": "s1", "agent": "codex", "input_tokens": 20, "output_tokens": 10, "total_tokens": 30, "turns": 2, "cost_usd": null},
                          {"session_id": "s2", "total_tokens": 15}
                      ]}]
        }))
        .unwrap();
        let rows = &s.days[0].by_session;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].session_id, "s1");
        assert_eq!(rows[0].agent, "codex");
        assert_eq!(rows[0].total_tokens, 30);
        assert_eq!(rows[1].agent, "", "a missing field decodes as empty, not an error");
        let older: UsageDayRow = serde_json::from_value(json!({"day": "2026-11-06"})).unwrap();
        assert!(older.by_session.is_empty());
    }

    #[test]
    fn fr_u7_summary_decode_is_tolerant_of_missing_fields() {
        let s: UsageSummary = serde_json::from_value(json!({})).unwrap();
        assert_eq!(s, UsageSummary::default());
        let u: SessionUsage = serde_json::from_value(json!({"session_id": "s"})).unwrap();
        assert!(!u.reported, "a missing flag is unknown, not reported");
        let u: SessionUsage = serde_json::from_value(json!({"session_id": "s", "total_tokens": 9, "reported": true})).unwrap();
        assert!(u.reported && u.total_tokens == 9);
    }
}

// ---- harness detection (FR-A6.1) -------------------------------------------------------------

/// One entry of `POST /api/computers/{id}/harnesses/detect`. Every field but `harness` is
/// tolerant: a missing `version` or `path` is unknown, never invented.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct DetectedHarness {
    pub harness: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// Epoch ms of the probe.
    #[serde(default)]
    pub detected_at: Option<i64>,
}

/// `POST /computers/{id}/harnesses/detect`, below `/api`.
pub(crate) fn detect_path(computer_id: &str) -> String {
    format!("/computers/{}/harnesses/detect", seg(computer_id))
}

impl Api {
    /// Probe a computer's harnesses now. `local` is this server. Another computer answers
    /// 501 `not_implemented` (`code()` says so) and an unknown id 404.
    pub async fn detect_harnesses(&self, computer_id: &str) -> ApiResult<Vec<DetectedHarness>> {
        let raw = self.post(&detect_path(computer_id), json!({})).await?;
        serde_json::from_slice(&raw.body).map_err(|e| ApiError::Decode(e.to_string()))
    }
}

#[cfg(test)]
mod detect_tests {
    use super::*;

    #[test]
    fn fr_a6_1_detect_decodes_server_shape_and_nulls() {
        let v: Vec<DetectedHarness> = serde_json::from_value(json!([
            {"harness": "claude-code", "installed": true, "version": "2.1.4", "path": "/opt/x/claude", "detected_at": 1761900000000i64},
            {"harness": "codex", "installed": false, "version": null, "path": null, "detected_at": 1761900000000i64},
            {"harness": "omp"}
        ]))
        .unwrap();
        assert_eq!(v[0].path.as_deref(), Some("/opt/x/claude"));
        assert_eq!(v[0].detected_at, Some(1761900000000));
        assert!(!v[1].installed && v[1].version.is_none() && v[1].path.is_none());
        assert_eq!(v[2], DetectedHarness { harness: "omp".into(), ..Default::default() });
    }

    #[test]
    fn fr_a6_1_detect_path_escapes_the_id() {
        assert_eq!(detect_path("local"), "/computers/local/harnesses/detect");
        assert_eq!(detect_path("a/b c"), "/computers/a%2Fb%20c/harnesses/detect");
    }

    #[test]
    fn fr_a6_1_not_implemented_maps_to_status_and_code() {
        let raw = Raw {
            status: StatusCode::NOT_IMPLEMENTED,
            body: Bytes::from_static(br#"{"error":"not yet","code":"not_implemented"}"#),
        };
        let e = Api::check(raw).unwrap_err();
        assert_eq!(e.status(), Some(501));
        assert_eq!(e.code(), Some("not_implemented"));
    }
}

// ---- hub devices, read only (FR-C1 / FR-C2, D39, #490) ------------------------

/// What a device says it runs (`app` of the hub's device). Tolerant: a hint only.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HubDeviceApp {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub version: String,
}

/// One entry of `GET /api/hub/devices`: the hub's `Device` fields the UI needs, flattened, plus
/// the server's own flags. The hub reports no operating system, so none is shown.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HubDevice {
    pub endpoint_id: String,
    #[serde(default)]
    pub name: String,
    /// `main_server`, `computer` or `client`; empty when the server did not say.
    #[serde(default)]
    pub role: String,
    /// `None` when the hub did not report it.
    #[serde(default)]
    pub online: Option<bool>,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub app: Option<HubDeviceApp>,
    /// This server itself.
    #[serde(default)]
    pub this_server: bool,
    /// The computer registered for this device, if any.
    #[serde(default)]
    pub computer_id: Option<String>,
    /// On this server's devices allow-list.
    #[serde(default)]
    pub allowed: bool,
}

/// A hub call failed. 503 means the server runs with the hub off, which is a state and not a
/// failure; the message of the server is never carried to the screen.
#[derive(Debug)]
pub enum HubCallError {
    Off,
    Api(ApiError),
}

impl HubCallError {
    pub fn status(&self) -> Option<u16> {
        match self {
            HubCallError::Off => Some(503),
            HubCallError::Api(e) => e.status(),
        }
    }
}

impl From<ApiError> for HubCallError {
    fn from(e: ApiError) -> Self {
        if e.status() == Some(503) {
            HubCallError::Off
        } else {
            HubCallError::Api(e)
        }
    }
}

/// `/hub/devices`, below `/api`.
pub(crate) fn hub_devices_path() -> &'static str {
    "/hub/devices"
}

impl Api {
    /// The account's devices as the hub integration lists them.
    pub async fn hub_devices(&self) -> Result<Vec<HubDevice>, HubCallError> {
        Ok(self.get(hub_devices_path()).await?)
    }
}

#[cfg(test)]
mod hub_device_tests {
    use super::*;

    #[test]
    fn fr_c2_hub_devices_decode_the_server_shape_and_missing_fields() {
        let v: Vec<HubDevice> = serde_json::from_value(json!([
            {"endpoint_id": "abc", "name": "studio", "role": "computer", "created_at": 1, "last_seen": 5,
             "online": true, "app": {"kind": "ember-node", "version": "0.9", "services": []},
             "this_server": false, "computer_id": "studio", "allowed": true},
            {"endpoint_id": "def"}
        ]))
        .unwrap();
        assert_eq!(v[0].computer_id.as_deref(), Some("studio"));
        assert_eq!(v[0].app.as_ref().map(|a| a.kind.as_str()), Some("ember-node"));
        assert!(v[0].online == Some(true) && v[0].allowed && !v[0].this_server);
        assert_eq!(v[1], HubDevice { endpoint_id: "def".into(), ..Default::default() });
        assert_eq!(v[1].online, None);
    }

    #[test]
    fn fr_c2_hub_devices_path_is_fixed() {
        assert_eq!(hub_devices_path(), "/hub/devices");
    }

    #[test]
    fn fr_c2_a_503_is_the_typed_hub_off_error() {
        let raw = Raw {
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: Bytes::from_static(br#"{"error":"the hub is off"}"#),
        };
        let e: HubCallError = Api::check(raw).unwrap_err().into();
        assert!(matches!(e, HubCallError::Off));
        let raw = Raw { status: StatusCode::BAD_REQUEST, body: Bytes::from_static(br#"{"error":"x"}"#) };
        let e: HubCallError = Api::check(raw).unwrap_err().into();
        assert_eq!(e.status(), Some(400));
    }
}

// ---- adding a computer by peer id or from the hub (FR-C2, FR-X9h, #1290) -------------------

/// What both add routes answer with 201: the server's `Computer`. Its peer record is not read:
/// the computer list is fetched again after an add.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AddedComputer {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// An add call failed. The kind decides the sentence on screen; the server's text never reaches
/// it.
#[derive(Debug)]
pub enum AddComputerError {
    /// 503: the hub is off on this server (hub pick only).
    HubOff,
    /// 400 `transport_off`: the server runs without the transport, so it reaches no computer.
    TransportOff,
    /// 400 `peer_already_registered`: a computer with this peer id is already in the list.
    AlreadyRegistered,
    /// 400 `name_taken`: another computer has this name.
    NameTaken,
    /// 422, or 400 `peer_id_missing`: the server could not read the peer id (or an address) as
    /// a device key.
    BadPeer,
    /// 404 on the hub route: the device is not in the server's hub account.
    UnknownDevice,
    /// 409 or 410 on the hub route: the server is not linked to a hub account, or the hub
    /// removed it.
    HubNotLinked,
    /// 502 on the hub route: the hub could not be reached.
    HubUnreachable,
    Api(ApiError),
}

impl AddComputerError {
    pub fn status(&self) -> Option<u16> {
        match self {
            AddComputerError::HubOff => Some(503),
            AddComputerError::TransportOff | AddComputerError::AlreadyRegistered | AddComputerError::NameTaken => Some(400),
            AddComputerError::BadPeer => Some(422),
            AddComputerError::UnknownDevice => Some(404),
            AddComputerError::HubNotLinked => Some(409),
            AddComputerError::HubUnreachable => Some(502),
            AddComputerError::Api(e) => e.status(),
        }
    }
}

impl From<ApiError> for AddComputerError {
    fn from(e: ApiError) -> Self {
        let code = e.code().map(str::to_string);
        match (e.status(), code.as_deref()) {
            (Some(503), _) => AddComputerError::HubOff,
            (Some(400), Some("transport_off")) => AddComputerError::TransportOff,
            (Some(400), Some("peer_already_registered")) => AddComputerError::AlreadyRegistered,
            (Some(400), Some("name_taken")) => AddComputerError::NameTaken,
            (Some(400), Some("peer_id_missing")) | (Some(422), _) => AddComputerError::BadPeer,
            (Some(404), _) => AddComputerError::UnknownDevice,
            (Some(409 | 410), _) => AddComputerError::HubNotLinked,
            (Some(502), _) => AddComputerError::HubUnreachable,
            _ => AddComputerError::Api(e),
        }
    }
}

/// `/computers`, below `/api`.
pub(crate) fn computers_path() -> &'static str {
    "/computers"
}

/// `POST /computers` body: `{name, peer}` and `addrs` only when given. The server refuses
/// unknown fields, so nothing else is sent (no `url`, no `token`).
pub(crate) fn add_computer_body(name: &str, peer: &str, addrs: &[String]) -> serde_json::Value {
    if addrs.is_empty() {
        json!({ "name": name, "peer": peer })
    } else {
        json!({ "name": name, "peer": peer, "addrs": addrs })
    }
}

/// `/hub/devices/{endpoint_id}/computer`, below `/api`. The id is one path segment.
pub(crate) fn hub_device_computer_path(endpoint_id: &str) -> String {
    format!("{}/{}/computer", hub_devices_path(), seg(endpoint_id))
}

/// `POST /hub/devices/{id}/computer` body: `{name}` when the owner typed one, else `{}` (the
/// server takes the hub's name).
pub(crate) fn hub_device_computer_body(name: Option<&str>) -> serde_json::Value {
    match name {
        Some(n) => json!({ "name": n }),
        None => json!({}),
    }
}

impl Api {
    /// Registers a computer by the peer id the owner typed (an owner route), with the optional
    /// `host:port` addresses of the node's transport listener.
    pub async fn add_computer(&self, name: &str, peer: &str, addrs: &[String]) -> Result<AddedComputer, AddComputerError> {
        Ok(Self::decode(self.post(computers_path(), add_computer_body(name, peer, addrs)).await?)?)
    }

    /// Registers one of the hub account's devices as a computer (an owner route). The server
    /// finds its address through the hub; `name` `None` keeps the hub's name.
    pub async fn add_hub_computer(&self, endpoint_id: &str, name: Option<&str>) -> Result<AddedComputer, AddComputerError> {
        Ok(Self::decode(self.post(&hub_device_computer_path(endpoint_id), hub_device_computer_body(name)).await?)?)
    }
}

#[cfg(test)]
mod add_computer_tests {
    use super::*;

    const PEER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn refusal(status: StatusCode, body: &'static str) -> AddComputerError {
        Api::check(Raw { status, body: Bytes::from_static(body.as_bytes()) }).unwrap_err().into()
    }

    #[test]
    fn fr_c2_owner_adds_a_computer_by_peer_id() {
        assert_eq!(computers_path(), "/computers");
        assert_eq!(add_computer_body("lab", PEER, &[]), json!({"name": "lab", "peer": PEER}));
        let addrs = vec!["192.168.0.20:7000".to_string(), "[fe80::1]:7000".to_string()];
        let body = add_computer_body("lab", PEER, &addrs);
        assert_eq!(body, json!({"name": "lab", "peer": PEER, "addrs": ["192.168.0.20:7000", "[fe80::1]:7000"]}));
        assert!(body.get("url").is_none() && body.get("token").is_none());
        // The 201 answer is the server's Computer, with its peer record.
        let c: AddedComputer = serde_json::from_value(json!({
            "id": "c1", "name": "lab", "peer": {"peer": PEER, "relays": [], "direct": []}, "created_at": 5
        }))
        .unwrap();
        assert_eq!(c, AddedComputer { id: "c1".into(), name: "lab".into() });
        // POST /api/computers is an owner route: the owner key goes with it over HTTP.
        assert!(crate::core::owner::owner_route(&Method::POST, "/api/computers"));
    }

    #[test]
    fn fr_c2_owner_registers_a_hub_device() {
        assert_eq!(hub_device_computer_path(PEER), format!("/hub/devices/{PEER}/computer"));
        assert!(!hub_device_computer_path("a/b").contains("a/b"));
        assert_eq!(hub_device_computer_body(None), json!({}));
        assert_eq!(hub_device_computer_body(Some("gpu box")), json!({"name": "gpu box"}));
        assert!(crate::core::owner::owner_route(&Method::POST, &format!("/api{}", hub_device_computer_path(PEER))));
    }

    #[test]
    fn fr_c2_add_computer_refusals_are_typed_by_status_and_code() {
        let bad = StatusCode::BAD_REQUEST;
        assert!(matches!(
            refusal(bad, r#"{"error":"a computer with this peer id is already registered","code":"peer_already_registered"}"#),
            AddComputerError::AlreadyRegistered
        ));
        assert!(matches!(refusal(bad, r#"{"error":"x","code":"name_taken"}"#), AddComputerError::NameTaken));
        assert!(matches!(refusal(bad, r#"{"error":"x","code":"transport_off"}"#), AddComputerError::TransportOff));
        assert!(matches!(refusal(bad, r#"{"error":"x","code":"peer_id_missing"}"#), AddComputerError::BadPeer));
        // axum's JSON rejection: a peer id that is not a device key, as plain text.
        assert!(matches!(refusal(StatusCode::UNPROCESSABLE_ENTITY, "Failed to deserialize"), AddComputerError::BadPeer));
        assert!(matches!(refusal(StatusCode::SERVICE_UNAVAILABLE, r#"{"error":"the hub is off"}"#), AddComputerError::HubOff));
        assert!(matches!(refusal(StatusCode::NOT_FOUND, r#"{"error":"device x is not in this hub account"}"#), AddComputerError::UnknownDevice));
        assert!(matches!(refusal(StatusCode::CONFLICT, r#"{"error":"not registered"}"#), AddComputerError::HubNotLinked));
        assert!(matches!(refusal(StatusCode::GONE, r#"{"error":"revoked"}"#), AddComputerError::HubNotLinked));
        assert!(matches!(refusal(StatusCode::BAD_GATEWAY, r#"{"error":"hub down"}"#), AddComputerError::HubUnreachable));
        // A 400 with no known code stays the plain error, with its status.
        let e = refusal(bad, r#"{"error":"invalid computer name"}"#);
        assert!(matches!(e, AddComputerError::Api(_)));
        assert_eq!(e.status(), Some(400));
        let e = refusal(StatusCode::FORBIDDEN, r#"{"error":"x","code":"owner_required"}"#);
        assert!(matches!(&e, AddComputerError::Api(a) if a.is_owner_required()));
    }
}

// ---- linking the server to the hub and approving link codes (FR-C2, FR-N2, #1290) -----------

/// A device as `GET /api/hub` names this server's registration: only what the sheet shows.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HubLinkedDevice {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub role: String,
}

/// A link that waits for approval: the code to show and the address to open. `expires_at` is in
/// Unix seconds.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HubPendingLink {
    pub user_code: String,
    #[serde(default)]
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: String,
    #[serde(default)]
    pub expires_at: i64,
}

impl HubPendingLink {
    /// The address to open: the one that carries the code, else the plain approval page.
    pub fn url(&self) -> &str {
        if self.verification_uri_complete.trim().is_empty() {
            &self.verification_uri
        } else {
            &self.verification_uri_complete
        }
    }
}

/// `GET /api/hub`'s pending link: the server waits for an approval until `expires_at` (Unix
/// seconds). The code comes from [`Api::hub_pending_link`], an owner route.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
pub struct HubPendingWait {
    #[serde(default)]
    pub expires_at: i64,
}

/// `GET /api/hub`: the parts of the server's hub status the add-computer sheet reads. Tolerant:
/// a field the server did not send keeps its default.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HubLinkStatus {
    #[serde(default)]
    pub hub_url: String,
    /// This server's endpoint id on the hub.
    #[serde(default)]
    pub endpoint_id: String,
    #[serde(default)]
    pub registered: bool,
    #[serde(default)]
    pub device: Option<HubLinkedDevice>,
    /// The GitHub login of the account; `None` when the server does not know it yet.
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub pending: Option<HubPendingWait>,
    /// Why the last link attempt ended without a registration. Only whether it is set is read:
    /// its text never reaches the screen.
    #[serde(default)]
    pub last_error: Option<String>,
}

/// `GET /api/hub/link-codes/{code}`: the device a pending code would let into the account.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct LinkCodeRequest {
    #[serde(default)]
    pub user_code: String,
    pub endpoint_id: String,
    #[serde(default)]
    pub name: String,
    /// `main_server`, `computer` or `client`.
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub expires_at: i64,
}

/// A hub link or approval call failed. The kind decides the sentence on screen; the server's text
/// never reaches it.
#[derive(Debug)]
pub enum HubLinkError {
    /// 503 `hub_off`: the server runs with the hub off.
    HubOff,
    /// 409 `already_linked`: this server is linked already.
    AlreadyLinked,
    /// 409 `readmit_required`: the hub knows this server's key (it removed it and the owner has
    /// not re-admitted it on darkpyonix.dev).
    ReadmitRequired,
    /// 409 `hub_not_linked`: this server is not linked, so it cannot look up or decide a code.
    NotLinked,
    /// 410 `hub_revoked`: the hub removed this server.
    Revoked,
    /// 404 `not_found`: the code is unknown, decided already or expired.
    CodeNotFound,
    /// 404 without a code: this connection does not serve the route (linking and approving are
    /// on the server's local listener only, never over the transport).
    LocalOnly,
    /// 403 `browser_approval_required`: only a browser signed in to darkpyonix.dev may approve
    /// this code (a `main_server` link, or a re-admitted device's link).
    BrowserApprovalRequired,
    /// 429 `rate_limited`: the hub asks to wait.
    RateLimited,
    /// 502 `hub_unreachable`: the hub could not be reached, or answered unexpectedly.
    HubUnreachable,
    Api(ApiError),
}

impl HubLinkError {
    pub fn status(&self) -> Option<u16> {
        match self {
            HubLinkError::HubOff => Some(503),
            HubLinkError::AlreadyLinked | HubLinkError::ReadmitRequired | HubLinkError::NotLinked => Some(409),
            HubLinkError::Revoked => Some(410),
            HubLinkError::CodeNotFound | HubLinkError::LocalOnly => Some(404),
            HubLinkError::BrowserApprovalRequired => Some(403),
            HubLinkError::RateLimited => Some(429),
            HubLinkError::HubUnreachable => Some(502),
            HubLinkError::Api(e) => e.status(),
        }
    }
}

impl From<ApiError> for HubLinkError {
    fn from(e: ApiError) -> Self {
        let code = e.code().map(str::to_string);
        match (e.status(), code.as_deref()) {
            (Some(503), _) => HubLinkError::HubOff,
            (Some(409), Some("already_linked")) => HubLinkError::AlreadyLinked,
            (Some(409), Some("readmit_required")) => HubLinkError::ReadmitRequired,
            (Some(409), Some("hub_not_linked")) => HubLinkError::NotLinked,
            (Some(410), _) => HubLinkError::Revoked,
            (Some(404), Some("not_found")) => HubLinkError::CodeNotFound,
            (Some(404), None) => HubLinkError::LocalOnly,
            (Some(403), Some("browser_approval_required")) => HubLinkError::BrowserApprovalRequired,
            (Some(429), _) => HubLinkError::RateLimited,
            (Some(502), _) => HubLinkError::HubUnreachable,
            _ => HubLinkError::Api(e),
        }
    }
}

/// `/hub`, below `/api`.
pub(crate) fn hub_status_path() -> &'static str {
    "/hub"
}

/// `/hub/link`, below `/api`.
pub(crate) fn hub_link_path() -> &'static str {
    "/hub/link"
}

/// `POST /hub/link` body: `{name}` when the owner typed one, else `{}` (the server names itself
/// after its host).
pub(crate) fn hub_link_body(name: Option<&str>) -> serde_json::Value {
    match name {
        Some(n) => json!({ "name": n }),
        None => json!({}),
    }
}

/// `/hub/link-codes/{code}`, below `/api`. The code is one path segment.
pub(crate) fn hub_link_code_path(code: &str) -> String {
    format!("/hub/link-codes/{}", seg(code))
}

/// `POST /hub/link-codes/{code}` body.
pub(crate) fn hub_decide_body(approve: bool) -> serde_json::Value {
    json!({ "approve": approve })
}

impl Api {
    /// The server's hub registration: linked, waiting for approval, removed, or not linked.
    pub async fn hub_status(&self) -> Result<HubLinkStatus, HubLinkError> {
        Ok(self.get(hub_status_path()).await?)
    }

    /// Starts linking this server to the darkpyonix.dev account (an owner route). The answer is
    /// the code and the address the owner opens in a signed-in browser; a link already waiting
    /// is answered as it is.
    pub async fn hub_link(&self, name: Option<&str>) -> Result<HubPendingLink, HubLinkError> {
        Ok(Self::decode(self.post(hub_link_path(), hub_link_body(name)).await?)?)
    }

    /// The code and the address of the link the server waits for (an owner route).
    /// [`HubLinkError::CodeNotFound`] when none waits.
    pub async fn hub_pending_link(&self) -> Result<HubPendingLink, HubLinkError> {
        Ok(self.get(hub_link_path()).await?)
    }

    /// Takes this server out of its account (an owner route).
    pub async fn hub_leave(&self) -> Result<(), HubLinkError> {
        Self::check(self.send(Method::DELETE, "/hub/registration", None).await?)?;
        Ok(())
    }

    /// Stops waiting for a link (an owner route).
    pub async fn hub_link_cancel(&self) -> Result<(), HubLinkError> {
        Self::check(self.send(Method::DELETE, hub_link_path(), None).await?)?;
        Ok(())
    }

    /// Who a pending link code would let into the account.
    pub async fn hub_link_code(&self, code: &str) -> Result<LinkCodeRequest, HubLinkError> {
        Ok(self.get(&hub_link_code_path(code)).await?)
    }

    /// Approves or refuses a pending link code as the account's main server (an owner route).
    pub async fn hub_decide_link_code(&self, code: &str, approve: bool) -> Result<(), HubLinkError> {
        self.post(&hub_link_code_path(code), hub_decide_body(approve)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod hub_link_tests {
    use super::*;

    const PEER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn refusal(status: StatusCode, body: &'static str) -> HubLinkError {
        Api::check(Raw { status, body: Bytes::from_static(body.as_bytes()) }).unwrap_err().into()
    }

    #[test]
    fn fr_c2_owner_links_the_server_to_the_hub() {
        assert_eq!(hub_status_path(), "/hub");
        assert_eq!(hub_link_path(), "/hub/link");
        assert_eq!(hub_link_body(None), json!({}));
        assert_eq!(hub_link_body(Some("mini")), json!({"name": "mini"}));
        // Linking, reading the code and stopping are owner routes: the owner key goes with them
        // over HTTP. Reading the status is not.
        assert!(crate::core::owner::owner_route(&Method::GET, "/api/hub/link"));
        assert!(crate::core::owner::owner_route(&Method::POST, "/api/hub/link"));
        assert!(crate::core::owner::owner_route(&Method::DELETE, "/api/hub/link"));
        assert!(!crate::core::owner::owner_route(&Method::GET, "/api/hub"));

        // The 202 answer is the server's PendingView.
        let p: HubPendingLink = serde_json::from_value(json!({
            "user_code": "BCDF-GHJK", "verification_uri": "https://darkpyonix.dev/link",
            "verification_uri_complete": "https://darkpyonix.dev/link?code=BCDF-GHJK", "expires_at": 1700000900
        }))
        .unwrap();
        assert_eq!(p.url(), "https://darkpyonix.dev/link?code=BCDF-GHJK");
        assert_eq!(p.expires_at, 1_700_000_900);
        let plain = HubPendingLink { verification_uri_complete: " ".into(), ..p.clone() };
        assert_eq!(plain.url(), "https://darkpyonix.dev/link");

        // The status: registered with the hub's device, waiting, or removed; extra fields are
        // skipped and missing ones keep their default.
        let st: HubLinkStatus = serde_json::from_value(json!({
            "hub_url": "https://api.darkpyonix.dev", "relay_url": null, "relay_urls": [], "relay_source": "derived",
            "pkarr_url": "https://api.darkpyonix.dev/pkarr", "long_poll": true, "endpoint_id": PEER,
            "registered": true, "device": {"endpoint_id": PEER, "name": "mini", "role": "main_server", "created_at": 5,
            "online": true}, "account": "octocat", "registered_at": 6, "revoked": false, "revoked_at": null, "pending": null,
            "last_error": null, "sync_devices": false
        }))
        .unwrap();
        assert!(st.registered && !st.revoked && st.pending.is_none());
        assert_eq!(st.account.as_deref(), Some("octocat"));
        assert_eq!(st.device, Some(HubLinkedDevice { name: "mini".into(), role: "main_server".into() }));
        let waiting: HubLinkStatus = serde_json::from_value(json!({
            "registered": false, "revoked": false, "last_error": null,
            "pending": {"expires_at": 1700000900}
        }))
        .unwrap();
        assert_eq!(waiting.pending, Some(HubPendingWait { expires_at: 1_700_000_900 }));
        let bare: HubLinkStatus = serde_json::from_value(json!({})).unwrap();
        assert_eq!(bare, HubLinkStatus::default());
    }

    #[test]
    fn fr_c2_owner_approves_a_link_code() {
        assert_eq!(hub_link_code_path("BCDF-GHJK"), "/hub/link-codes/BCDF-GHJK");
        assert!(!hub_link_code_path("a/b?c").contains("a/b"));
        assert_eq!(hub_decide_body(true), json!({"approve": true}));
        assert_eq!(hub_decide_body(false), json!({"approve": false}));
        // Deciding is an owner route; looking up who asks is not.
        assert!(crate::core::owner::owner_route(&Method::POST, &format!("/api{}", hub_link_code_path("BCDF-GHJK"))));
        assert!(!crate::core::owner::owner_route(&Method::GET, &format!("/api{}", hub_link_code_path("BCDF-GHJK"))));
        let r: LinkCodeRequest = serde_json::from_value(json!({
            "user_code": "BCDF-GHJK", "endpoint_id": PEER, "name": "laptop", "role": "computer", "expires_at": 9
        }))
        .unwrap();
        assert_eq!(
            r,
            LinkCodeRequest { user_code: "BCDF-GHJK".into(), endpoint_id: PEER.into(), name: "laptop".into(), role: "computer".into(), expires_at: 9 }
        );
    }

    #[test]
    fn fr_c2_hub_link_refusals_are_typed_by_status_and_code() {
        let conflict = StatusCode::CONFLICT;
        assert!(matches!(refusal(StatusCode::SERVICE_UNAVAILABLE, r#"{"error":"the hub is off","code":"hub_off"}"#), HubLinkError::HubOff));
        assert!(matches!(refusal(conflict, r#"{"error":"x","code":"already_linked"}"#), HubLinkError::AlreadyLinked));
        assert!(matches!(refusal(conflict, r#"{"error":"x","code":"readmit_required"}"#), HubLinkError::ReadmitRequired));
        assert!(matches!(refusal(conflict, r#"{"error":"x","code":"hub_not_linked"}"#), HubLinkError::NotLinked));
        assert!(matches!(refusal(StatusCode::GONE, r#"{"error":"x","code":"hub_revoked"}"#), HubLinkError::Revoked));
        assert!(matches!(refusal(StatusCode::NOT_FOUND, r#"{"error":"x","code":"not_found"}"#), HubLinkError::CodeNotFound));
        // A route this connection does not serve answers 404 with no body.
        assert!(matches!(refusal(StatusCode::NOT_FOUND, ""), HubLinkError::LocalOnly));
        assert!(matches!(
            refusal(StatusCode::FORBIDDEN, r#"{"error":"x","code":"browser_approval_required"}"#),
            HubLinkError::BrowserApprovalRequired
        ));
        assert!(matches!(refusal(StatusCode::TOO_MANY_REQUESTS, r#"{"error":"x","code":"rate_limited"}"#), HubLinkError::RateLimited));
        assert!(matches!(refusal(StatusCode::BAD_GATEWAY, r#"{"error":"x","code":"hub_unreachable"}"#), HubLinkError::HubUnreachable));
        // A 409 with no known code stays the plain error, with its status.
        let e = refusal(conflict, r#"{"error":"conflict on the hub (409): x"}"#);
        assert!(matches!(e, HubLinkError::Api(_)));
        assert_eq!(e.status(), Some(409));
        let e = refusal(StatusCode::FORBIDDEN, r#"{"error":"x","code":"owner_required"}"#);
        assert!(matches!(&e, HubLinkError::Api(a) if a.is_owner_required()));
        let e = refusal(StatusCode::FORBIDDEN, r#"{"error":"x","code":"scope_denied"}"#);
        assert!(matches!(&e, HubLinkError::Api(a) if a.is_scope_denied()));
        assert_eq!(HubLinkError::LocalOnly.status(), Some(404));
        assert_eq!(HubLinkError::Revoked.status(), Some(410));
    }
}

// ---- Enrol code flow (FR-C1, FR-C2, FR-C2c, FR-C2g, D39) ----

/// The answer to minting a one-time enrol code. The code and the command hold the secret, so
/// `Debug` prints neither them nor the fingerprint (FR-C2g). The server sends `code` once.
/// `door`, `server` and `server_fingerprint` are optional: older servers omit them.
#[derive(Clone, Deserialize, PartialEq)]
pub struct EnrolMinted {
    pub id: String,
    pub code: String,
    pub expires_ms: i64,
    /// The line to run on the other machine, exactly as the server gave it.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub warning: Option<String>,
    /// `on` when present. A closed door mints nothing (409 `door_off`).
    #[serde(default)]
    pub door: Option<String>,
    /// The server's full transport peer id; the server pins it in `command`. Omitted when the
    /// transport is off. Never printed.
    #[serde(default)]
    pub server_peer_id: Option<String>,
    /// The door URL the node should use.
    #[serde(default)]
    pub server: Option<String>,
    /// The server's short fingerprint, for comparison on screen only.
    #[serde(default)]
    pub server_fingerprint: Option<String>,
}

impl fmt::Debug for EnrolMinted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrolMinted")
            .field("id", &self.id)
            .field("code", &"<redacted>")
            .field("expires_ms", &self.expires_ms)
            .field("command", &"<redacted>")
            .field("door", &self.door)
            .finish_non_exhaustive()
    }
}

/// The state of an enrolment, as the admin status route spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrolState {
    Waiting,
    AwaitingConfirmation,
    Joined,
    Denied,
    Expired,
    /// A state this client does not know; shown as a failure, never guessed.
    #[serde(other)]
    Unknown,
}

/// What a node says about itself. Untrusted display data: show it as plain text.
#[derive(Clone, Default, Deserialize, PartialEq)]
pub struct EnrolNodeInfo {
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub node_version: String,
    #[serde(default)]
    pub peer_id: Option<String>,
    /// `host:port` of the node's letify listener, transport dial hints (FR-X9h).
    #[serde(default)]
    pub addrs: Vec<String>,
}

impl fmt::Debug for EnrolNodeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrolNodeInfo").field("hostname", &self.hostname).finish_non_exhaustive()
    }
}

/// `GET /computers/enrol-codes/{id}`. The optional fields appear only while the owner can decide.
#[derive(Clone, Deserialize, PartialEq)]
pub struct EnrolStatus {
    pub status: EnrolState,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub node_info: Option<EnrolNodeInfo>,
    #[serde(default)]
    pub observed_addr: Option<String>,
    /// Short form of the NODE's peer id, to compare with the node's screen.
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub confirm_deadline_ms: Option<i64>,
    /// How the server will register the computer: `peer` (FR-X9h). Appears while the owner can
    /// decide and the server would register the node.
    #[serde(default)]
    pub registered_by: Option<String>,
}

impl fmt::Debug for EnrolStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrolStatus").field("status", &self.status).finish_non_exhaustive()
    }
}

/// What a confirm answered: `{computer_id, name}`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct EnrolConfirmed {
    pub computer_id: String,
    #[serde(default)]
    pub name: String,
}

/// An enrol call failed. The server's text never reaches the screen; the kind decides the line.
#[derive(Debug)]
pub enum EnrolCallError {
    /// 503: the part of the server behind the call is off.
    Off,
    /// 404: the enrolment is not known (any more).
    NotFound,
    /// 409 `door_off`: the enrol door is not listening, so no code was made.
    DoorOff,
    /// 409 `door_url_unknown`: the door is on but no usable public URL is known; no code was made.
    DoorUrlUnknown,
    /// 409 `name_taken`: choose another name; the enrolment stays awaiting confirmation.
    NameTaken,
    /// 409 `wrong_state`: it is no longer awaiting confirmation.
    WrongState,
    /// 409 `fingerprint_mismatch`: the typed fingerprint differs from the node's (or the node has
    /// no peer id). Nothing changed; the enrolment stays awaiting confirmation.
    FingerprintMismatch,
    /// 409 `fingerprint_required`: the node has only a peer id and no fingerprint was sent.
    FingerprintRequired,
    /// 410: the enrolment expired.
    Expired,
    Api(ApiError),
}

impl EnrolCallError {
    pub fn status(&self) -> Option<u16> {
        match self {
            EnrolCallError::Off => Some(503),
            EnrolCallError::NotFound => Some(404),
            EnrolCallError::NameTaken | EnrolCallError::WrongState | EnrolCallError::FingerprintMismatch | EnrolCallError::FingerprintRequired | EnrolCallError::DoorOff | EnrolCallError::DoorUrlUnknown => Some(409),
            EnrolCallError::Expired => Some(410),
            EnrolCallError::Api(e) => e.status(),
        }
    }
}

impl From<ApiError> for EnrolCallError {
    fn from(e: ApiError) -> Self {
        match &e {
            ApiError::Status { status: 503, .. } => EnrolCallError::Off,
            ApiError::Status { status: 404, .. } => EnrolCallError::NotFound,
            ApiError::Status { status: 410, .. } => EnrolCallError::Expired,
            ApiError::Status { status: 409, message, .. } if message == "door_off" => EnrolCallError::DoorOff,
            ApiError::Status { status: 409, message, .. } if message == "door_url_unknown" => EnrolCallError::DoorUrlUnknown,
            ApiError::Status { status: 409, message, .. } if message == "name_taken" => EnrolCallError::NameTaken,
            ApiError::Status { status: 409, message, .. } if message == "wrong_state" => EnrolCallError::WrongState,
            ApiError::Status { status: 409, message, .. } if message == "fingerprint_mismatch" => EnrolCallError::FingerprintMismatch,
            ApiError::Status { status: 409, message, .. } if message == "fingerprint_required" => EnrolCallError::FingerprintRequired,
            _ => EnrolCallError::Api(e),
        }
    }
}

/// Paths below `/api`. The id is one path segment.
pub(crate) fn enrol_codes_path() -> &'static str {
    "/computers/enrol-codes"
}

pub(crate) fn enrol_code_path(id: &str, tail: &str) -> String {
    format!("{}/{}{tail}", enrol_codes_path(), seg(id))
}

/// `POST` body of a mint: `{name}`.
pub(crate) fn enrol_mint_body(name: &str) -> serde_json::Value {
    json!({ "name": name })
}

/// `POST .../confirm` body: `{name}` and, only when given, `expect_fingerprint` (the text the owner
/// typed from the node's screen; mandatory for a node that reported a peer id and no url). The
/// server refuses other unknown fields (422).
pub(crate) fn enrol_confirm_body(name: &str, expect_fingerprint: Option<&str>) -> serde_json::Value {
    match expect_fingerprint {
        Some(fp) => json!({ "name": name, "expect_fingerprint": fp }),
        None => json!({ "name": name }),
    }
}

impl Api {
    /// Mints a one-time code for a new computer called `name`.
    pub async fn enrol_mint(&self, name: &str) -> Result<EnrolMinted, EnrolCallError> {
        Ok(Self::decode(self.post(enrol_codes_path(), enrol_mint_body(name)).await?)?)
    }

    pub async fn enrol_status(&self, id: &str) -> Result<EnrolStatus, EnrolCallError> {
        Ok(self.get(&enrol_code_path(id, "")).await?)
    }

    /// Confirms the enrolment under `name` (the owner may rename). `expect_fingerprint` is the text
    /// the owner typed from the node's screen, sent only for a peer-only node.
    pub async fn enrol_confirm(&self, id: &str, name: &str, expect_fingerprint: Option<&str>) -> Result<EnrolConfirmed, EnrolCallError> {
        Ok(Self::decode(self.post(&enrol_code_path(id, "/confirm"), enrol_confirm_body(name, expect_fingerprint)).await?)?)
    }

    pub async fn enrol_deny(&self, id: &str) -> Result<(), EnrolCallError> {
        self.post(&enrol_code_path(id, "/deny"), json!({})).await?;
        Ok(())
    }

    /// Cancels a code that is not used yet.
    pub async fn enrol_cancel(&self, id: &str) -> Result<(), EnrolCallError> {
        Self::check(self.send(Method::DELETE, &enrol_code_path(id, ""), None).await?)?;
        Ok(())
    }
}

#[cfg(test)]
mod enrol_tests {
    use super::*;

    const CODE: &str = "SECRETCODE-0123456789abcdef";

    fn minted() -> EnrolMinted {
        serde_json::from_value(json!({
            "id": "e1", "code": CODE, "expires_ms": 5,
            "command": format!("ember-node enrol {CODE} --server http://x:1"),
            "warning": "w", "door": "on", "server": "http://x:1", "server_fingerprint": "ab12 cd34", "server_peer_id": "PEERID9999"
        }))
        .unwrap()
    }

    #[test]
    fn fr_c2_enrol_minted_debug_hides_the_code_command_and_fingerprint() {
        let m = minted();
        let d = format!("{m:?}");
        assert!(!d.contains(CODE) && !d.contains("ember-node enrol") && !d.contains("ab12") && !d.contains("PEERID9999"), "{d}");
        assert!(d.contains("e1"));
        assert_eq!(m.code, CODE);
    }

    #[test]
    fn fr_c2_enrol_minted_decodes_the_old_shape_without_door_keys() {
        let m: EnrolMinted = serde_json::from_value(json!({"id":"e","code":"c","expires_ms":1,"command":"x","warning":"w"})).unwrap();
        assert_eq!((m.door, m.server, m.server_fingerprint), (None, None, None));
    }

    #[test]
    fn fr_c2_enrol_status_decodes_every_state_and_missing_fields() {
        for (s, want) in [
            ("waiting", EnrolState::Waiting),
            ("awaiting_confirmation", EnrolState::AwaitingConfirmation),
            ("joined", EnrolState::Joined),
            ("denied", EnrolState::Denied),
            ("expired", EnrolState::Expired),
            ("something_new", EnrolState::Unknown),
        ] {
            let st: EnrolStatus = serde_json::from_value(json!({"status": s, "name": "lab"})).unwrap();
            assert_eq!(st.status, want);
            assert!(st.node_info.is_none() && st.observed_addr.is_none() && st.fingerprint.is_none());
        }
        let st: EnrolStatus = serde_json::from_value(json!({
            "status": "awaiting_confirmation", "name": "lab", "observed_addr": "10.0.0.5:5000",
            "node_info": {"hostname": "box", "os": "linux", "arch": "x86_64", "node_version": "0.1"},
            "fingerprint": "ab12 cd34", "confirm_deadline_ms": 9
        }))
        .unwrap();
        assert_eq!(st.node_info.as_ref().map(|n| n.hostname.as_str()), Some("box"));
        assert!(!format!("{st:?}").contains("ab12"));
        assert_eq!(st.registered_by, None);
        let st: EnrolStatus = serde_json::from_value(json!({"status": "awaiting_confirmation", "registered_by": "peer"})).unwrap();
        assert_eq!(st.registered_by.as_deref(), Some("peer"));
    }

    #[test]
    fn fr_c2_enrol_paths_and_bodies_are_fixed_and_carry_no_code_or_fingerprint() {
        assert_eq!(enrol_codes_path(), "/computers/enrol-codes");
        assert_eq!(enrol_code_path("e1", "/confirm"), "/computers/enrol-codes/e1/confirm");
        assert_eq!(enrol_mint_body("lab"), json!({"name": "lab"}));
        let c = enrol_confirm_body("lab", None);
        assert_eq!(c, json!({"name": "lab"}));
        assert!(c.get("expect_fingerprint").is_none());
        assert_eq!(enrol_confirm_body("lab", Some("ab12 cd34")), json!({"name": "lab", "expect_fingerprint": "ab12 cd34"}));
        assert!(!enrol_code_path("a/b", "").contains("a/b"));
    }

    #[test]
    fn fr_c2_enrol_errors_are_typed_by_status_and_key() {
        let st = |status: u16, message: &str| ApiError::Status { status, message: message.into(), code: None };
        assert!(matches!(EnrolCallError::from(st(503, "x")), EnrolCallError::Off));
        assert!(matches!(EnrolCallError::from(st(404, "x")), EnrolCallError::NotFound));
        assert!(matches!(EnrolCallError::from(st(410, "expired")), EnrolCallError::Expired));
        assert!(matches!(EnrolCallError::from(st(409, "name_taken")), EnrolCallError::NameTaken));
        assert!(matches!(EnrolCallError::from(st(409, "wrong_state")), EnrolCallError::WrongState));
        assert!(matches!(EnrolCallError::from(st(409, "fingerprint_mismatch")), EnrolCallError::FingerprintMismatch));
        assert_eq!(EnrolCallError::FingerprintMismatch.status(), Some(409));
        assert!(matches!(EnrolCallError::from(st(409, "fingerprint_required")), EnrolCallError::FingerprintRequired));
        assert_eq!(EnrolCallError::FingerprintRequired.status(), Some(409));
        assert!(matches!(EnrolCallError::from(st(409, "door_off")), EnrolCallError::DoorOff));
        assert!(matches!(EnrolCallError::from(st(409, "door_url_unknown")), EnrolCallError::DoorUrlUnknown));
        assert_eq!(EnrolCallError::from(st(400, "bad")).status(), Some(400));
    }
}

// ---- device scope (FR-N8, #366) --------------------------------------------------------------

/// What an admitted device may call over the transport (server `devices::Scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScope {
    #[default]
    Full,
    ReadOnly,
    ChatOnly,
}

/// One row of `GET /api/devices` (server `devices::Device`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub peer_id: String,
    pub name: String,
    pub created_at: i64,
    pub source: String,
    /// Absent on a server older than #366, which means `full`.
    #[serde(default)]
    pub scope: DeviceScope,
}

#[cfg(test)]
mod device_scope_tests {
    use super::*;

    #[test]
    fn scope_wire_names_match_the_server() {
        assert_eq!(serde_json::to_value(DeviceScope::ReadOnly).unwrap(), "read_only");
        assert_eq!(serde_json::to_value(DeviceScope::ChatOnly).unwrap(), "chat_only");
        let d: DeviceRecord =
            serde_json::from_str(r#"{"peer_id":"p","name":"n","created_at":1,"source":"local"}"#).unwrap();
        assert_eq!(d.scope, DeviceScope::Full);
    }
}

#[cfg(test)]
mod tools_tests {
    use super::*;

    #[test]
    fn fr_s14c_integration_activity_decodes_and_escapes_the_id() {
        let a: IntegrationActivity = serde_json::from_value(json!({"activity": [
            {"session_id": "s1", "tool": "create_issue_comment", "outcome": "refused", "at": 5, "later": 1}
        ]}))
        .unwrap();
        assert_eq!(a.activity[0].tool, "create_issue_comment");
        assert_eq!(a.activity[0].outcome, "refused");
        assert_eq!(integration_activity_path("acme github"), "/tools/integrations/acme%20github/activity");
    }

    #[test]
    fn fr_l38_tools_catalog_decodes_the_server_body_and_ignores_unknown_fields() {
        let c: ToolsCatalog = serde_json::from_value(json!({
            "integrations": [
                {"id": "github", "name": "GitHub", "status_path": "/api/integrations/github",
                 "access": {"default": "ask", "projects": {"ember": "allow", "site": "deny"},
                            "agents": {"s12": "ask"}},
                 "state": "on", "later_field": {"x": 1}}
            ],
            "mcp_servers": [
                {"id": "playwright", "name": "Playwright", "access": {"default": "deny"}}
            ],
            "clis": [{"id": "gh", "name": "gh"}],
            "future_section": []
        }))
        .unwrap();
        let g = &c.integrations[0];
        assert_eq!(g.status_path.as_deref(), Some("/api/integrations/github"));
        assert_eq!(g.access.default, ToolMode::Ask);
        assert_eq!(g.access.projects.get("ember"), Some(&ToolMode::Allow));
        assert_eq!(g.access.projects.get("site"), Some(&ToolMode::Deny));
        assert_eq!(g.access.agents.get("s12"), Some(&ToolMode::Ask));
        assert_eq!(g.state.as_deref(), Some("on"));
        assert_eq!(c.mcp_servers[0].access.default, ToolMode::Deny);
        assert!(c.mcp_servers[0].access.projects.is_empty());
        // A row with no access reads as the default with no exceptions.
        assert_eq!(c.clis[0].access, ToolAccess::default());
        assert!(g.access.sessions.is_empty());
        assert_eq!(c.of(ToolKind::Cli).len(), 1);
        // An empty body is an empty catalog.
        assert_eq!(serde_json::from_value::<ToolsCatalog>(json!({})).unwrap(), ToolsCatalog::default());
        // FR-S18a: a CLI row as the server sends it, with its recommendations; a row without them
        // reads as none.
        let cli: ToolEntry = serde_json::from_value(json!({
            "id": "gh", "name": "gh", "command": "gh", "server_path": "/opt/homebrew/bin/gh", "version": "2.62.0",
            "kind_detail": "cli", "recommended_skills": [{"id": "gh-pr", "name": "gh-pr"}, {"id": "pr-review", "name": "PR 리뷰"}],
            "access": {"default": "ask"}
        }))
        .unwrap();
        assert_eq!(cli.version.as_deref(), Some("2.62.0"));
        assert_eq!(cli.recommended_skills, vec![
            RecommendedSkill { id: "gh-pr".into(), name: "gh-pr".into() },
            RecommendedSkill { id: "pr-review".into(), name: "PR 리뷰".into() },
        ]);
        assert!(c.clis[0].recommended_skills.is_empty());
    }

    #[test]
    fn fr_l38_access_edit_bodies_and_path() {
        let set = ToolAccessEdit { scope: AccessScope::Project, id: Some("ember".into()), mode: Some(ToolMode::Deny) };
        assert_eq!(serde_json::to_value(&set).unwrap(), json!({"scope": "project", "id": "ember", "mode": "deny"}));
        let reset = ToolAccessEdit { scope: AccessScope::Agent, id: Some("s1".into()), mode: None };
        assert_eq!(serde_json::to_value(&reset).unwrap(), json!({"scope": "agent", "id": "s1", "mode": null}));
        let def = ToolAccessEdit { scope: AccessScope::Default, id: None, mode: Some(ToolMode::Allow) };
        assert_eq!(serde_json::to_value(&def).unwrap(), json!({"scope": "default", "mode": "allow"}));
        assert_eq!(tool_access_path(ToolKind::Integration, "github"), "/tools/integrations/github/access");
        assert_eq!(tool_access_path(ToolKind::McpServer, "a b"), "/tools/mcp_servers/a%20b/access");
        assert_eq!(tool_access_path(ToolKind::Cli, "gh"), "/tools/clis/gh/access");
        let skill = RegisterCli {
            id: "pdf-skill".into(),
            name: "pdf".into(),
            command: "pdf".into(),
            server_path: Some("/srv/skills/pdf".into()),
            kind_detail: "skill",
            web: None,
        };
        assert_eq!(
            serde_json::to_value(&skill).unwrap(),
            json!({"id": "pdf-skill", "name": "pdf", "command": "pdf", "server_path": "/srv/skills/pdf", "kind_detail": "skill"})
        );
        let session = ToolAccessEdit { scope: AccessScope::Session, id: Some("s9".into()), mode: Some(ToolMode::Ask) };
        assert_eq!(serde_json::to_value(&session).unwrap(), json!({"scope": "session", "id": "s9", "mode": "ask"}));
        let session_reset = ToolAccessEdit { scope: AccessScope::Session, id: Some("s9".into()), mode: None };
        assert_eq!(serde_json::to_value(&session_reset).unwrap(), json!({"scope": "session", "id": "s9", "mode": null}));
    }

    #[test]
    fn fr_s14_access_decodes_the_session_level() {
        let a: ToolAccess = serde_json::from_value(json!({
            "default": "deny",
            "projects": {"ember": "allow"},
            "agents": {"codex": "ask"},
            "sessions": {"s1": "deny", "s2": "allow"}
        }))
        .unwrap();
        assert_eq!(a.sessions.get("s1"), Some(&ToolMode::Deny));
        assert_eq!(a.sessions.get("s2"), Some(&ToolMode::Allow));
        assert_eq!(a.level(AccessScope::Session, "s1"), Some(ToolMode::Deny));
        assert_eq!(a.level(AccessScope::Agent, "codex"), Some(ToolMode::Ask));
        assert_eq!(a.level(AccessScope::Project, "core"), None);
        // A body from before the session level reads with no session entries.
        let old: ToolAccess = serde_json::from_value(json!({"default": "ask", "agents": {"codex": "deny"}})).unwrap();
        assert!(old.sessions.is_empty());
    }

    use ToolMode::{Allow, Ask, Deny};

    #[test]
    fn fr_s14_effective_mode_all_unset_takes_the_default() {
        for d in [Allow, Ask, Deny] {
            assert_eq!(effective_mode(d, None, None, None), EffectiveMode { mode: d, level: AccessLevel::Default });
        }
    }

    #[test]
    fn fr_s14_effective_mode_deny_at_any_level_wins() {
        // The default does not take part once a level is set, so a default deny does not block.
        assert_eq!(effective_mode(Deny, Some(Allow), None, None).mode, Allow);
        assert_eq!(effective_mode(Allow, Some(Deny), Some(Allow), Some(Allow)), EffectiveMode { mode: Deny, level: AccessLevel::Project });
        assert_eq!(effective_mode(Allow, Some(Allow), Some(Deny), Some(Allow)), EffectiveMode { mode: Deny, level: AccessLevel::Agent });
        assert_eq!(effective_mode(Allow, Some(Allow), Some(Ask), Some(Deny)), EffectiveMode { mode: Deny, level: AccessLevel::Session });
        assert_eq!(effective_mode(Allow, None, None, Some(Deny)).mode, Deny);
    }

    #[test]
    fn fr_s14_effective_mode_ask_beats_allow() {
        assert_eq!(effective_mode(Allow, Some(Allow), Some(Ask), None), EffectiveMode { mode: Ask, level: AccessLevel::Agent });
        assert_eq!(effective_mode(Deny, Some(Ask), None, Some(Allow)), EffectiveMode { mode: Ask, level: AccessLevel::Project });
        // A session allow never loosens its project's ask.
        assert_eq!(effective_mode(Allow, Some(Ask), None, Some(Allow)).mode, Ask);
        // A tie names the earlier level: project, then agent, then session.
        assert_eq!(effective_mode(Allow, Some(Ask), Some(Ask), Some(Ask)).level, AccessLevel::Project);
        assert_eq!(effective_mode(Allow, None, Some(Allow), Some(Allow)).level, AccessLevel::Agent);
    }

    #[test]
    fn fr_s14_effective_mode_skips_unset_levels() {
        // An unset level does not bring in the default: a project allow is enough with a default deny.
        assert_eq!(effective_mode(Deny, Some(Allow), None, None), EffectiveMode { mode: Allow, level: AccessLevel::Project });
        assert_eq!(effective_mode(Deny, None, Some(Allow), None), EffectiveMode { mode: Allow, level: AccessLevel::Agent });
        assert_eq!(effective_mode(Ask, None, None, Some(Allow)), EffectiveMode { mode: Allow, level: AccessLevel::Session });
        // The cap a session cannot loosen comes from the project and the agent only.
        assert_eq!(access_cap(None, None), None);
        assert_eq!(access_cap(Some(Allow), Some(Ask)), Some(EffectiveMode { mode: Ask, level: AccessLevel::Agent }));
        assert_eq!(access_cap(None, Some(Deny)), Some(EffectiveMode { mode: Deny, level: AccessLevel::Agent }));
        // Through a held access: the session's project, agent kind and id.
        let a = ToolAccess {
            default: Deny,
            projects: [("ember".to_string(), Allow)].into_iter().collect(),
            agents: [("codex".to_string(), Ask)].into_iter().collect(),
            sessions: [("s2".to_string(), Deny)].into_iter().collect(),
        };
        assert_eq!(a.effective("ember", "claude-code", "s1").mode, Allow);
        assert_eq!(a.effective("ember", "codex", "s1").mode, Ask);
        assert_eq!(a.effective("ember", "claude-code", "s2").mode, Deny);
        assert_eq!(a.effective("site", "claude-code", "s3"), EffectiveMode { mode: Deny, level: AccessLevel::Default });
        assert_eq!(a.cap("ember", "codex"), Some(EffectiveMode { mode: Ask, level: AccessLevel::Agent }));
        assert!(Deny.is_stricter_than(Ask) && Ask.is_stricter_than(Allow) && !Allow.is_stricter_than(Allow));
    }
}
