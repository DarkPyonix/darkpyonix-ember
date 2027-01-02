//! The main server's wire types, as the client sees them (PR-1, `ember-units/ember-server/src/{events,store}.rs`).
//!
//! Mirrored rather than shared so the client never links the server. Decoding is tolerant where
//! the server may grow: unknown event kinds and statuses decode to `Unknown` instead of failing,
//! so an additive server change never breaks an older client..

use serde::{Deserialize, Serialize};

/// How the editor reaches an OSE (`FR-W4c` (1), (1c), INTENT D55): through the server's relay
/// route to the DarkPyonix manager, which serves the editor server under `path` and authorises
/// each request by `ticket` (the cookie `dpx-editor=<ticket>`, or `?dpx-ticket=<ticket>` on a
/// browser's first page). The editor server has no connection token, so the launch carries none.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmberOseConnection {
    /// A direct `host:port` for the editor server, used only without `relay` (the demo's local
    /// OSE). The server's launches leave it out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub endpoint: String,
    /// The server's relay route to this OSE (`/api/computers/{computer}/ide/relay/{launch_id}`,
    /// FR-W4), below the server's base URL. The editor reaches the OSE through it when it is set
    /// (FR-N9.1); the demo leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// The editor server's base path at the manager (`/ide/ose/`). Every request goes below it.
    /// Empty from the demo, whose OSE is at the root.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// The manager's ticket for this launch. A credential: `Debug` prints `[REDACTED]`. Empty from
    /// the demo, whose OSE has no manager in front of it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ticket: String,
    /// The Code-OSS commit of the OSE build, when the server reports it (SPEC FR-E10, #32); the
    /// editor compares it with the commits it supports before connecting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ose_commit: Option<String>,
}

impl std::fmt::Debug for EmberOseConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmberOseConnection")
            .field("endpoint", &self.endpoint)
            .field("relay", &self.relay)
            .field("path", &self.path)
            .field("ticket", &"[REDACTED]")
            .field("ose_commit", &self.ose_commit)
            .finish()
    }
}

/// Launch data for the native editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmberLaunch {
    pub session: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub computer: String,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ose: Option<EmberOseConnection>,
}

#[cfg(test)]
mod ide_launch_tests {
    use super::*;

    /// SPEC FR-W4c (1), (1c), INTENT D55: the launch carries the relay, the manager's path and
    /// the ticket, round-trips, and never prints the ticket.
    #[test]
    fn fr_w4c_connection_carries_the_manager_path_and_ticket() {
        let value = serde_json::json!({
            "session": "s", "project": "p", "computer": "local", "folder": "/w",
            "server_url": null,
            "ose": {
                "relay": "/api/computers/local/ide/relay/l1",
                "path": "/ide/ose/",
                "ticket": "tk-secret",
                "ose_commit": "abc"
            }
        });
        let launch: EmberLaunch = serde_json::from_value(value.clone()).unwrap();
        let ose = launch.ose.as_ref().unwrap();
        assert_eq!((ose.path.as_str(), ose.ticket.as_str()), ("/ide/ose/", "tk-secret"));
        assert_eq!(ose.endpoint, "");
        assert!(!format!("{launch:?}").contains("tk-secret"));
        assert_eq!(serde_json::to_value(launch).unwrap(), value);
    }

    /// SPEC FR-W4c (1), INTENT D55: the launch has no connection token any more. One an older
    /// server still sends is not kept, so it is never sent anywhere.
    #[test]
    fn fr_w4c_an_older_launch_token_is_not_kept() {
        let launch: EmberLaunch = serde_json::from_value(serde_json::json!({
            "session": "s",
            "ose": { "endpoint": "http://127.0.0.1:9000", "relay": "/api/computers/local/ide/relay/a", "connection_token": "placeholder" }
        }))
        .unwrap();
        let back = serde_json::to_value(&launch).unwrap();
        assert!(back["ose"].get("connection_token").is_none(), "{back}");
        assert!(!back.to_string().contains("placeholder"));
        assert_eq!(launch.ose.unwrap().ticket, "");
    }

    #[test]
    fn fr_l7_fr_l31_fr_w4_older_launch_has_no_connection() {
        let launch: EmberLaunch = serde_json::from_value(serde_json::json!({"session": "s"})).unwrap();
        assert!(launch.ose.is_none());
        assert!(serde_json::to_value(&launch).unwrap().get("ose").is_none());
    }

    #[test]
    fn fr_n9_connection_carries_the_relay_path_when_the_server_sends_one() {
        let value = serde_json::json!({
            "session": "s",
            "ose": {
                "relay": "/api/computers/local/ide/relay/abc",
                "path": "/ide/ose/",
                "ticket": "tk"
            }
        });
        let launch: EmberLaunch = serde_json::from_value(value.clone()).unwrap();
        let ose = launch.ose.as_ref().unwrap();
        assert_eq!(ose.relay.as_deref(), Some("/api/computers/local/ide/relay/abc"));
        assert!(format!("{ose:?}").contains("/api/computers/local/ide/relay/abc"));
        assert_eq!(serde_json::to_value(&launch).unwrap()["ose"]["relay"], "/api/computers/local/ide/relay/abc");

        // Without it (the demo's direct OSE) the field is absent and stays absent.
        let older: EmberLaunch = serde_json::from_value(serde_json::json!({
            "session": "s", "ose": { "endpoint": "127.0.0.1:9000" }
        }))
        .unwrap();
        assert_eq!(older.ose.as_ref().unwrap().relay, None);
        assert!(serde_json::to_value(&older).unwrap()["ose"].get("relay").is_none());
    }

    /// SPEC FR-W4c (1b), INTENT D55 (#1064): a launch with only the relay route still decodes,
    /// with an empty path and ticket.
    #[test]
    fn fr_l7_vscode_launch_with_only_a_relay_decodes() {
        let launch: EmberLaunch = serde_json::from_value(serde_json::json!({
            "session": "s", "project": "p", "computer": "node-a", "computer_name": "studio",
            "folder": "/w", "server_url": "http://127.0.0.1:8740",
            "ose": { "relay": "/api/computers/node-a/ide/relay/l1" }
        }))
        .unwrap();
        let ose = launch.ose.as_ref().unwrap();
        assert_eq!(ose.relay.as_deref(), Some("/api/computers/node-a/ide/relay/l1"));
        assert_eq!(ose.endpoint, "");
        assert_eq!((ose.path.as_str(), ose.ticket.as_str()), ("", ""));
    }
}

/// One thing that happened in a session (server `AgentEvent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    NativeSession { native_id: String },
    /// The server relaunched the agent at its start (SPEC FR-P8): shown as resumed.
    Resumed {},
    UserMessage { text: String },
    AssistantDelta { text: String },
    AssistantMessage { text: String },
    ToolCall { call_id: String, name: String, input: serde_json::Value },
    ToolResult { call_id: String, output: String, is_error: bool },
    /// `no_allow_once`: the agent can only be allowed for good, so "allow once" is not offered.
    ApprovalRequested {
        approval_id: String,
        tool: String,
        input: serde_json::Value,
        #[serde(default)]
        no_allow_once: bool,
    },
    ApprovalResolved { approval_id: String, decision: ApprovalDecision },
    Usage { input_tokens: u64, output_tokens: u64 },
    TurnEnded { outcome: TurnOutcome },
    Error { message: String },
    /// Something Ember shows in the session, not part of the agent's conversation (an A2A
    /// message refused by loop protection, the outcome of a mention, a teammate ended).
    Notice { message: String },
    /// The agent asks the person one or more questions and waits (FR-T11, FR-A5).
    QuestionAsked { question_id: String, questions: Vec<Question> },
    /// A question was answered (`answers` empty: skipped). Values of a secret question arrive as
    /// `***`; the client never holds the typed secret after sending it.
    QuestionAnswered { question_id: String, #[serde(default)] answers: Vec<QuestionAnswer> },
    /// The agent withdrew an approval or a question that was still waiting (server
    /// `PromptWithdrawn`). Nothing can be answered for `prompt_id` any more.
    PromptWithdrawn { prompt_id: String },
    /// The agent showed a web screen from the conversation (FR-S21 (1), FR-L41): `screen` is the
    /// id of the server's web screen record (`GET /api/web/{screen}`), `title` its title.
    WebScreen { screen: String, title: String },
    /// An event kind this client does not know yet. Ignored by the reducer.
    #[serde(other)]
    Unknown,
}

/// One question of a `QuestionAsked` event (server `Question`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    #[serde(default)]
    pub header: Option<String>,
    pub text: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub allow_other: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// The answer to one question. `Debug` never prints a value: an answer may be a password
/// (FR-T11).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub question_id: String,
    #[serde(default)]
    pub values: Vec<String>,
}

impl std::fmt::Debug for QuestionAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuestionAnswer")
            .field("question_id", &self.question_id)
            .field("values", &vec!["***"; self.values.len()])
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Interrupted,
    Failed,
}

/// Session status as stored on the server. The launcher's status adds "finished-unread" on top
/// (see [`crate::core::state::LauncherStatus`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    WaitingForApproval,
    Finished,
    Failed,
    #[serde(other)]
    Unknown,
}

/// What a project conversation is (FR-S19, FR-L42): 지식 (`knowledge`) or 에이전트 (`agent`),
/// chosen when it starts and fixed after.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatMode {
    Knowledge,
    Agent,
}

impl ChatMode {
    /// The other mode: the one press of the toggle (FR-L42).
    pub fn toggled(self) -> ChatMode {
        match self {
            ChatMode::Knowledge => ChatMode::Agent,
            ChatMode::Agent => ChatMode::Knowledge,
        }
    }

    /// The mode the way people see it: 지식 or 에이전트.
    pub fn label(self) -> &'static str {
        match self {
            ChatMode::Knowledge => "지식",
            ChatMode::Agent => "에이전트",
        }
    }
}

/// A session as the server lists it (server `SessionRecord`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub project: String,
    /// Agent kind (`claude-code`, `codex`, …). A string so new agents need no client change.
    pub agent: String,
    /// The server does not know the stored kind in `agent` (FR-D1): an unknown agent that cannot
    /// be started. Sent only as `true`; absent means known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_unknown: bool,
    pub cwd: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub native_id: Option<String>,
    pub status: SessionStatus,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_seq: i64,
    /// The account the session runs under (FR-U2); `None` = the server's own agent login.
    #[serde(default)]
    pub account_id: Option<String>,
    /// Why that account was chosen (FR-U3).
    #[serde(default)]
    pub account_reason: Option<String>,
    /// FR-L9. Absent from servers older than the metadata API: `false`.
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    /// 지식 or 에이전트 (FR-S19), set when the conversation was created.
    pub chat_mode: ChatMode,
    /// The server relaunched the agent after a restart and no user message has come since (FR-P8).
    /// Absent from older servers: `false`.
    #[serde(default)]
    pub resumed: bool,
}

impl SessionRecord {
    /// The agent as shown to the user: its kind, or 알 수 없는 에이전트 with the stored name (FR-D1).
    pub fn agent_display(&self) -> String {
        if self.agent_unknown {
            format!("알 수 없는 에이전트 ({})", self.agent)
        } else {
            self.agent.clone()
        }
    }

    /// Take the user-editable metadata (title, pin, archive) from `other`, keeping this
    /// record's activity fields. Returns whether anything changed.
    pub fn take_meta(&mut self, other: &SessionRecord) -> bool {
        let changed = self.title != other.title || self.pinned != other.pinned || self.archived != other.archived;
        self.title.clone_from(&other.title);
        self.pinned = other.pinned;
        self.archived = other.archived;
        changed
    }
}

/// A project and the computers assigned to it (server `projects::Project`, FR-L4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    #[serde(default)]
    pub created_at: i64,
    /// Assigned computer ids (`local` = the main server itself), sorted.
    #[serde(default)]
    pub computers: Vec<String>,
    /// Repository address (FR-L26); `None` when none is set or the server is older.
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Defaults for new members; `None` or `null` reads as no defaults.
    #[serde(default)]
    pub member_defaults: Option<MemberDefaults>,
    /// `mongle`, `malang`, `crew`, `pocket`, `cream` or `keyring`.
    #[serde(default)]
    pub character_style: Option<String>,
    #[serde(default)]
    pub archived: bool,
    /// Harness to account id (FR-L26); `null` for a harness whose account was deleted. `{}`, a
    /// missing field or `null` reads as no overrides.
    #[serde(default, deserialize_with = "null_as_default")]
    pub profile_overrides: std::collections::BTreeMap<String, Option<String>>,
    /// Per-member character overrides saved from the team character editor (FR-L22, #489).
    #[serde(default, deserialize_with = "null_as_default")]
    pub character_overrides: std::collections::BTreeMap<String, CharacterOverride>,
    /// Session id of the project's leader (FR-L26, D52 Q5); `None` when none is set or the server is older.
    #[serde(default)]
    pub leader_session: Option<String>,
}

/// A saved character override for one member name in a project (FR-L22, #489).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silhouette: Option<usize>,
}

impl CharacterOverride {
    pub fn is_empty(&self) -> bool {
        *self == CharacterOverride::default()
    }
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// New member defaults of a project (FR-L26): harness kind, model id and permission mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl MemberDefaults {
    pub fn is_empty(&self) -> bool {
        self.agent.is_none() && self.model.is_none() && self.mode.is_none()
    }
}

/// `PATCH /projects/{name}` body (FR-L26). `None` fields are omitted. For the text fields an
/// empty string clears; `member_defaults: Some(None)` and `leader_session: Some(None)` send
/// `null` and clear.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProjectPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_defaults: Option<Option<MemberDefaults>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character_style: Option<String>,
    /// The whole map, harness to account id (`Some(map)` replaces the stored one, an empty map
    /// clears all). The field is never sent as `null` (the server answers 400).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_overrides: Option<std::collections::BTreeMap<String, Option<String>>>,
    /// Per-member character overrides (`Some(map)` replaces the stored one, an empty map clears
    /// all; FR-L22, #489).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character_overrides: Option<std::collections::BTreeMap<String, Option<CharacterOverride>>>,
    /// Session id of the project's leader (`Some(Some(id))` sets, `Some(None)` sends `null` to
    /// clear, `None` leaves it unchanged; FR-L26, D52 Q5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader_session: Option<Option<String>>,
    /// Archive (`Some(true)`) or restore (`Some(false)`) the project (FR-L26, #384). Never `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

impl ProjectPatch {
    /// True when nothing changed, so there is nothing to send.
    pub fn is_empty(&self) -> bool {
        *self == ProjectPatch::default()
    }
}

/// `PATCH /sessions/{id}` body (FR-L9); `None` fields are left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// `GET /usage` row (FR-U7): tokens one account reported on one UTC day. The server lists the
/// ChatGPT plan accounts (FR-U4) next to the agent accounts, keyed by account id.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DailyUsage {
    #[serde(default)]
    pub account_id: Option<String>,
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// Number of `usage` events (about one per turn).
    #[serde(default)]
    pub reports: u64,
}

impl DailyUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
}

/// Start of a matched term in [`SearchHit::snippet`].
pub const SNIPPET_OPEN: char = '\u{ab}';
/// End of a matched term in [`SearchHit::snippet`].
pub const SNIPPET_CLOSE: char = '\u{bb}';

/// `GET /search` hit (FR-S4): one message, by session and sequence number.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SearchHit {
    pub session_id: String,
    pub seq: i64,
    /// `user_message` or `assistant_message`.
    #[serde(default)]
    pub kind: String,
    /// Text around the match; matched terms between [`SNIPPET_OPEN`] and [`SNIPPET_CLOSE`].
    pub snippet: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub archived: bool,
}

impl SearchHit {
    /// The snippet without match markers.
    pub fn plain_snippet(&self) -> String {
        self.snippet.chars().filter(|c| *c != SNIPPET_OPEN && *c != SNIPPET_CLOSE).collect()
    }
}

/// One stored event with its per-session sequence number (server `StoredEvent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredEvent {
    pub session_id: String,
    pub seq: i64,
    pub at: i64,
    pub event: AgentEvent,
}

/// `GET /sessions/{id}` response.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionDetail {
    pub session: SessionRecord,
    pub live: bool,
    /// Whether the fork action is offered (FR-S5); disabled, not failing, when `false`.
    #[serde(default)]
    pub can_fork: bool,
    /// Sequence numbers of the completed turns a fork may start after (FR-S5), oldest first.
    #[serde(default)]
    pub fork_turns: Vec<i64>,
    /// Where this session was forked from, if it is a fork (FR-S5).
    #[serde(default)]
    pub fork_of: Option<ForkOrigin>,
    /// Whether the session is in approve-everything mode (FR-A5).
    #[serde(default)]
    pub approve_all: bool,
}

/// Where a fork came from (server `ForkOrigin`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ForkOrigin {
    pub parent_id: String,
    /// Sequence number, in the parent, of the `turn_ended` event the fork starts after.
    pub turn_seq: i64,
    #[serde(default)]
    pub forked_at: i64,
}

/// What the client keeps of `GET /sessions/{id}` for the fork action (FR-S5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForkInfo {
    pub can_fork: bool,
    pub turns: Vec<i64>,
    pub origin: Option<ForkOrigin>,
}

impl From<&SessionDetail> for ForkInfo {
    fn from(d: &SessionDetail) -> ForkInfo {
        ForkInfo { can_fork: d.can_fork, turns: d.fork_turns.clone(), origin: d.fork_of.clone() }
    }
}

/// `GET /agents` entry.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct DetectedAgent {
    pub kind: String,
    pub installed: bool,
    #[serde(default)]
    pub version: Option<String>,
    /// Where the binary was found; `None` when the server did not report one (FR-A6.1).
    #[serde(default)]
    pub path: Option<String>,
    /// When the server last probed (epoch ms); `None` when not reported.
    #[serde(default)]
    pub detected_at: Option<i64>,
}

/// `POST /sessions` body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NewSession {
    pub project: String,
    pub agent: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 지식 or 에이전트; the server refuses a conversation without one (FR-S19).
    pub chat_mode: ChatMode,
    /// An agent made from a 지식 conversation (FR-S19 (3)); the session gets that conversation
    /// as reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_profile: Option<String>,
    /// The account (FR-U2); `None` lets the server's router choose (FR-U3).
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

#[cfg(test)]
mod new_session_tests {
    use super::*;

    #[test]
    fn create_body_omits_unset_fields() {
        let b = NewSession {
            project: "p".into(),
            agent: "codex".into(),
            cwd: "/w".into(),
            model: None,
            title: None,
            chat_mode: ChatMode::Knowledge,
            agent_profile: None,
            account: Some("a1".into()),
            mode: None,
            effort: None,
        };
        assert_eq!(
            serde_json::to_value(&b).unwrap(),
            serde_json::json!({ "project": "p", "agent": "codex", "cwd": "/w", "chat_mode": "knowledge", "account": "a1" })
        );
        let with_mode = NewSession { mode: Some("bypass".into()), ..b };
        assert_eq!(serde_json::to_value(&with_mode).unwrap()["mode"], "bypass", "FR-L16a: the mode goes to the server");
        let with_effort = NewSession { effort: Some("High".into()), ..with_mode };
        assert_eq!(serde_json::to_value(&with_effort).unwrap()["effort"], "High", "FR-L16a: the effort goes to the server");
        assert_eq!(crate::core::api::seg("a b/c"), "a%20b%2Fc");
    }
}

/// A session's latest activity (FR-S17): the open approval's request line, else a preview of the
/// last message. `kind` is `approval`, `user_message` or `agent_message`; an unknown kind from a
/// newer server is shown as a message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionActivity {
    pub session_id: String,
    pub kind: String,
    pub text: String,
    /// Unix milliseconds of its event.
    pub at: i64,
}

/// A decoded push message (server `Push`, plus the `lagged` notice the push loop sends itself).
#[derive(Debug, Clone, PartialEq)]
pub enum Push {
    SessionCreated { session: SessionRecord },
    /// One stored event, with the session's latest activity after it when the event changed it
    /// (FR-S17).
    Event { status: SessionStatus, event: StoredEvent, activity: Option<SessionActivity> },
    /// The server dropped `missed` messages for this client; it must resync from the store.
    Lagged { missed: u64 },
    /// A session's title, pin or archive mark changed (FR-L9). Only those fields are taken
    /// from `session`; events own the activity fields.
    SessionUpdated { session: SessionRecord },
    /// A project was created or its computer assignment changed (FR-L4).
    ProjectUpdated { project: Project },
    /// A project was deleted (FR-L26, #384): only its name.
    ProjectDeleted { name: String },
    /// A team's members or tasks changed (FR-T7): the whole team.
    TeamUpdated { team: TeamView },
    /// A session's approve-everything mode was switched (FR-A5).
    ApproveAll { session_id: String, enabled: bool },
    /// A message was posted to a channel (FR-T10, FR-L12).
    ChannelMessage { channel_id: String, message: crate::core::channels::ChannelMessage },
    /// A schedule was created (FR-A8), by a user or by an agent.
    ScheduleCreated { schedule: Schedule },
    /// A schedule was edited, paused or resumed: the whole record.
    ScheduleUpdated { schedule: Schedule },
    /// A schedule was deleted.
    ScheduleDeleted { id: String, project: String },
    /// A schedule run was recorded or changed status.
    ScheduleRun { run: ScheduleRun },
    /// A registered computer's reachability changed (FR-L3): the server's background probe
    /// (every 30 s while a push client is connected). `reachable: None` is not known.
    ComputerStatus { computer_id: String, reachable: Option<bool> },
    /// A session's current computer changed (FR-X7b).
    SessionComputer { session_id: String, computer_id: String },
    /// A transfer was offered, moved or ended (FR-L27.8, throttled to 4 a second per transfer):
    /// only its id; the files screen reads the snapshot again.
    TransferUpdated { id: String },
}

// ---- teams and mentions (FR-T6, FR-T7; server `a2a::team`, `a2a::mention`) -------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamRole {
    Leader,
    Teammate,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    InProgress,
    Blocked,
    Done,
    Cancelled,
    #[serde(other)]
    Unknown,
}

impl TaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            TaskStatus::Open => "open",
            TaskStatus::InProgress => "in progress",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Done => "done",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Unknown => "unknown",
        }
    }
}

/// A team member. `title`, `agent` and `status` are a snapshot from when the team last
/// changed; a UI takes live status from the session record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamMember {
    pub session_id: String,
    pub name: String,
    pub role: TeamRole,
    #[serde(default)]
    pub joined_at: i64,
    /// Set once the teammate was ended.
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub status: Option<SessionStatus>,
}

impl TeamMember {
    pub fn active(&self) -> bool {
        self.ended_at.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamTask {
    pub id: String,
    #[serde(default)]
    pub team_id: String,
    /// `#n` within the team.
    pub number: i64,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub status: TaskStatus,
    /// Assignee session id.
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub assignee_name: Option<String>,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

/// A team: leader first among `members`, then teammates (ended ones included); tasks by number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamView {
    pub id: String,
    #[serde(default)]
    pub project: String,
    /// The leader's session id.
    pub leader: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub members: Vec<TeamMember>,
    #[serde(default)]
    pub tasks: Vec<TeamTask>,
}

impl TeamView {
    pub fn member(&self, session_id: &str) -> Option<&TeamMember> {
        self.members.iter().find(|m| m.session_id == session_id)
    }
}

/// `GET /teams/{id}/mail` entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TeamMail {
    pub id: i64,
    #[serde(default)]
    pub team_id: String,
    pub from_session: String,
    #[serde(default)]
    pub from_name: Option<String>,
    /// `None` = the whole team.
    #[serde(default)]
    pub to_session: Option<String>,
    #[serde(default)]
    pub to_name: Option<String>,
    pub text: String,
    #[serde(default)]
    pub created_at: i64,
}

/// `GET /sessions/{id}/mentions` entry: a session the composer may mention as `@@...`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MentionCandidate {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub agent: String,
    pub status: SessionStatus,
}

// ---- schedules (FR-A8, server `schedules`) -----------------------------------------------

/// When a schedule fires (server `ScheduleKind`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleKind {
    /// A five-field cron expression evaluated in `tz` (IANA name).
    Cron { expr: String, tz: String },
    /// Every `seconds`.
    Interval { seconds: u64 },
    /// Once, at `at` (Unix ms).
    Once { at: i64 },
    /// On an event (FR-L23): `on: ci_failed` fires once per failed GitHub workflow run of
    /// `repository` (`owner/name`), on `branch` when given. No `next_run_at`.
    Event {
        on: EventOn,
        repository: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
}

/// What an event schedule waits for (server `EventOn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventOn {
    /// A GitHub Actions workflow run concluded `failure`.
    CiFailed,
}

/// What each run does (server `ScheduleTarget`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleTarget {
    /// Send the prompt into this existing session.
    Continue { session_id: String },
    /// Start a new session and send the prompt there.
    New {
        #[serde(default)]
        title: Option<String>,
    },
}

/// One schedule (`GET /schedules`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub project: String,
    pub agent: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub computer_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    pub prompt: String,
    pub kind: ScheduleKind,
    pub target: ScheduleTarget,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub catch_up: bool,
    /// Next planned trigger (Unix ms); `None` when paused or a one-off is done.
    #[serde(default)]
    pub next_run_at: Option<i64>,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

/// How a run ended (server `RunStatus`); a status this client does not know decodes to `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    Skipped,
    Missed,
    #[serde(other)]
    Unknown,
}

/// One run of a schedule (`GET /schedules/{id}/runs`, newest first).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScheduleRun {
    pub id: String,
    pub schedule_id: String,
    /// The trigger time this run belongs to (Unix ms).
    pub scheduled_at: i64,
    pub status: RunStatus,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
}

/// `POST /schedules` body. `agent` and `cwd` are required for `New` targets.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NewSchedule {
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub prompt: String,
    pub kind: ScheduleKind,
    pub target: ScheduleTarget,
    pub catch_up: bool,
    pub paused: bool,
}

/// `PATCH /schedules/{id}` body; `None` fields are left alone.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SchedulePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// For `new` sessions: `Some("")` clears `computer_id` to `None` (this server).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<ScheduleTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ScheduleKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catch_up: Option<bool>,
}

#[cfg(test)]
mod question_wire_tests {
    use super::*;
    use serde_json::json;

    /// FR-D1 (#1386): a session whose agent kind the server does not know is shown as an
    /// unknown agent with its stored name, never as another agent.
    #[test]
    fn fr_d1_unknown_agent_session_shows_stored_name() {
        let rec: SessionRecord = serde_json::from_value(json!({
            "id": "s", "project": "p", "agent": "old-thing", "agent_unknown": true, "cwd": "/",
            "status": "idle", "title": "t", "created_at": 0, "updated_at": 0, "last_seq": 0,
            "chat_mode": "agent"
        }))
        .unwrap();
        assert!(rec.agent_unknown);
        assert_eq!(rec.agent_display(), "알 수 없는 에이전트 (old-thing)");
        let known = SessionRecord { agent_unknown: false, agent: "codex".into(), ..rec };
        assert_eq!(known.agent_display(), "codex");
    }

    #[test]
    fn fr_l23_event_schedule_kind_round_trips() {
        let k = ScheduleKind::Event { on: EventOn::CiFailed, repository: "o/r".into(), branch: None };
        let v = serde_json::to_value(&k).unwrap();
        assert_eq!(v, json!({"type": "event", "on": "ci_failed", "repository": "o/r"}));
        assert_eq!(serde_json::from_value::<ScheduleKind>(v).unwrap(), k);
    }

    #[test]
    fn fr_t11_question_unknown_fields_and_old_rows_decode() {
        let ev: AgentEvent = serde_json::from_value(json!({
            "kind": "question_asked", "question_id": "r1", "future": 1,
            "questions": [{"id": "q0", "text": "Colour?", "extra": true}]
        }))
        .unwrap();
        let AgentEvent::QuestionAsked { question_id, questions } = ev else { panic!() };
        assert_eq!(question_id, "r1");
        let q = &questions[0];
        assert!(q.header.is_none() && q.options.is_empty());
        assert!(!q.multi_select && !q.secret && !q.allow_other);
        // An approval with the server's newer `needs_person` field still decodes.
        let ev: AgentEvent = serde_json::from_value(json!({
            "kind": "approval_requested", "approval_id": "a", "tool": "T", "input": {}, "needs_person": true
        }))
        .unwrap();
        assert!(matches!(ev, AgentEvent::ApprovalRequested { no_allow_once: false, .. }));
        let ev: AgentEvent = serde_json::from_value(json!({
            "kind": "approval_requested", "approval_id": "a", "tool": "T", "input": {}, "no_allow_once": true
        }))
        .unwrap();
        assert!(matches!(ev, AgentEvent::ApprovalRequested { no_allow_once: true, .. }));
    }

    #[test]
    fn fr_t11_question_answered_decodes_skipped_and_secret_stars() {
        let ev: AgentEvent =
            serde_json::from_value(json!({"kind": "question_answered", "question_id": "r1", "answers": []})).unwrap();
        assert!(matches!(ev, AgentEvent::QuestionAnswered { ref answers, .. } if answers.is_empty()));
        let ev: AgentEvent = serde_json::from_value(json!({
            "kind": "question_answered", "question_id": "r1",
            "answers": [{"question_id": "q0", "values": ["***"]}]
        }))
        .unwrap();
        assert!(matches!(ev, AgentEvent::QuestionAnswered { ref answers, .. } if answers[0].values == ["***"]));
    }

    #[test]
    fn fr_t11_question_answer_debug_never_prints_a_value() {
        let a = QuestionAnswer { question_id: "q0".into(), values: vec!["hunter2".into(), "x".into()] };
        let shown = format!("{a:?}");
        assert!(!shown.contains("hunter2") && !shown.contains("\"x\""), "{shown}");
        assert!(shown.contains("***"));
    }
}

#[cfg(test)]
mod chat_mode_tests {
    use super::*;

    /// FR-S19: the wire names are `knowledge` and `agent`; the labels are 지식 and 에이전트.
    #[test]
    fn fr_s19_chat_mode_wire_names_and_labels() {
        assert_eq!(serde_json::to_value(ChatMode::Knowledge).unwrap(), "knowledge");
        assert_eq!(serde_json::to_value(ChatMode::Agent).unwrap(), "agent");
        assert_eq!(serde_json::from_str::<ChatMode>("\"knowledge\"").unwrap(), ChatMode::Knowledge);
        assert!(serde_json::from_str::<ChatMode>("\"chat\"").is_err());
        assert_eq!(ChatMode::Knowledge.toggled(), ChatMode::Agent);
        assert_eq!(ChatMode::Agent.toggled(), ChatMode::Knowledge);
        assert_eq!(ChatMode::Knowledge.label(), "지식");
        assert_eq!(ChatMode::Agent.label(), "에이전트");
    }

    /// FR-S19: a session record carries its mode; a record without one is refused.
    #[test]
    fn fr_s19_session_record_carries_the_chat_mode() {
        let base = |extra: &str| {
            format!(
                r#"{{"id":"s","project":"p","agent":"codex","cwd":"/w","status":"idle","title":"t",
                "created_at":1,"updated_at":1,"last_seq":0{extra}}}"#
            )
        };
        let k: SessionRecord = serde_json::from_str(&base(r#","chat_mode":"knowledge""#)).unwrap();
        assert_eq!(k.chat_mode, ChatMode::Knowledge);
        assert!(serde_json::from_str::<SessionRecord>(&base("")).is_err());
    }

    /// FR-S19: `POST /sessions` always sends the mode.
    #[test]
    fn fr_s19_new_session_body_carries_the_chat_mode() {
        let n = NewSession {
            project: "p".into(),
            agent: "codex".into(),
            cwd: "/w".into(),
            model: None,
            title: None,
            chat_mode: ChatMode::Knowledge,
            agent_profile: None,
            account: None,
            mode: None,
            effort: None,
        };
        assert_eq!(serde_json::to_value(&n).unwrap()["chat_mode"], "knowledge");
    }
}
