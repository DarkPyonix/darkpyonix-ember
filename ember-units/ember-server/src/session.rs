//! Session lifecycle on the main server (SPEC FR-S1–FR-S3, FR-S6).
//!
//! A session exists in the store whether or not its agent process is running. The process is
//! started (or natively resumed) on the first message after the server starts or the session went
//! idle, and every event it emits is stored before it is pushed, so clients can come and go
//! without affecting the turn.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};

use crate::agents::catalog::{self, AgentModels};
use crate::agents::{AgentAdapter, AgentKind, AgentRun, Detected, Probe, StartRequest};
use crate::events::{
    approval_policy, redact_secret_answers, validate_question_answers, AgentEvent, AnswerInvalid, ApprovalDecision,
    Question, QuestionAnswer, SessionStatus, NO_ALLOW_ONCE, NO_ALLOW_ONCE_WAITS_NOTICE,
    QUESTION_WAITS_NOTICE,
};
use crate::projects::Project;
use crate::schedules::{Schedule, ScheduleRun};
use crate::store::{
    SessionPatch, SessionPermissions, SessionPlacement, SessionRecord, SessionSetup, Store,
    StoredEvent,
};

/// What the server pushes to every attached client (PR-1).
///
/// Variants are only ever added; a client skips a `type` it does not know.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Push {
    SessionCreated { session: SessionRecord },
    /// One stored event. `activity` is the session's latest activity after it (FR-S17), sent
    /// with the events that can change it; absent otherwise.
    Event {
        status: SessionStatus,
        event: StoredEvent,
        #[serde(skip_serializing_if = "Option::is_none")]
        activity: Option<crate::activity::SessionActivity>,
    },
    /// A session's metadata changed (title, pinned, archived: FR-L9). Carries the whole record;
    /// a client takes the metadata fields from it and keeps its own activity fields
    /// (`last_seq`, `status`, `updated_at`), which events update.
    SessionUpdated { session: SessionRecord },
    /// A project was created or its computer assignment changed (FR-L4).
    ProjectUpdated { project: Project },
    /// A project was deleted (FR-L26, #384). Carries only its name.
    ProjectDeleted { name: String },
    /// A team's members or tasks changed (FR-T7). Carries the whole team.
    TeamUpdated { team: crate::a2a::team::TeamView },
    /// A schedule was created (FR-A8), by a user or by an agent (`ember-a2a schedule add`).
    ScheduleCreated { schedule: Schedule },
    /// A schedule changed: edited, paused, resumed. Carries the whole record.
    ScheduleUpdated { schedule: Schedule },
    /// A schedule was deleted.
    ScheduleDeleted { id: String, project: String },
    /// A schedule run was recorded or changed status (`running`, `completed`, `failed`,
    /// `interrupted`, `skipped`, `missed`). A `missed` run's `error` is the notice text.
    ScheduleRun { run: ScheduleRun },
    /// A session's approve-everything mode was switched (FR-A5).
    ApproveAll { session_id: String, enabled: bool },
    /// A message was appended to a channel's log (FR-T10, FR-L12).
    ChannelMessage { channel_id: String, message: crate::channels::Message },
    ComputerStatus { computer_id: String, reachable: Option<bool>, error: Option<String> },
    /// A session's current computer changed (FR-X7b): a switch, or the fallback and return of
    /// FR-X3. A session never switched runs on `local`.
    SessionComputer { session_id: String, computer_id: String },
    TransferUpdated { transfer: crate::transfers::TransferUpdate },
}

impl Push {
    /// A `GET` route that answers the same facts. A device gets a push only when its scope allows
    /// that route (`FR-N8`), so the stream never tells what the routes refuse.
    pub fn same_facts_route(&self) -> &'static str {
        match self {
            Push::SessionCreated { .. }
            | Push::Event { .. }
            | Push::SessionUpdated { .. }
            | Push::ApproveAll { .. }
            | Push::SessionComputer { .. } => "/api/sessions",
            Push::ProjectUpdated { .. } | Push::ProjectDeleted { .. } => "/api/projects",
            Push::TeamUpdated { .. } => "/api/teams/id",
            Push::ScheduleCreated { .. }
            | Push::ScheduleUpdated { .. }
            | Push::ScheduleDeleted { .. }
            | Push::ScheduleRun { .. } => "/api/schedules",
            Push::ChannelMessage { .. } => "/api/channels/id/messages",
            Push::ComputerStatus { .. } => "/api/computers",
            Push::TransferUpdated { .. } => "/api/transfers",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session {0} not found")]
    NotFound(String),
    #[error("agent {0} is not available on this server")]
    AgentUnavailable(&'static str),
    /// The session's stored agent kind is not one this build knows (FR-D1): it cannot start.
    #[error("unknown agent {0}: this session cannot be started")]
    UnknownAgent(&'static str),
    /// The requested account cannot be used, or the router found none available (FR-U2/U3).
    #[error("{0}")]
    Account(String),
    /// The turn the session's agent was running when the server restarted is still being read
    /// back (FR-S8): nothing may start a second agent for it until that drain ends.
    #[error("session {0} is busy: the turn interrupted by the server restart is still finishing; send again when it ends")]
    Busy(String),
    /// "Allow once" for a request whose agent can only allow for good (FR-A5). It still waits.
    #[error("{}", NO_ALLOW_ONCE)]
    NoAllowOnce,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Why a question could not be answered or skipped (FR-A5).
#[derive(Debug, thiserror::Error)]
pub enum QuestionError {
    #[error("session {0} not found")]
    NoSession(String),
    #[error("question {0} is not pending")]
    NotPending(String),
    #[error("{0}")]
    Invalid(#[from] AnswerInvalid),
    #[error("session {0} has no running agent")]
    NoAgent(String),
    /// The body names both or neither of `answers` and `decline: true`.
    #[error("send either answers or decline: true, not both")]
    BadBody,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// One answer in the body of a question route.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswerItem {
    pub question_id: String,
    pub values: Vec<String>,
}

/// The body of both question routes (`POST /api/sessions/{id}/questions/{question_id}/answer`
/// and `POST /api/channels/{id}/questions/{question_id}/answer`, FR-A5, FR-T11):
/// `{"answers":[{"question_id":"q0","values":["blue"]}]}` or `{"decline":true}`, exactly one.
/// An unknown field is refused (422). One type and one checker, so the routes cannot drift.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswerBody {
    pub answers: Option<Vec<QuestionAnswerItem>>,
    pub decline: Option<bool>,
}

/// What a valid [`QuestionAnswerBody`] asks for.
pub enum QuestionChoice {
    Answer(Vec<QuestionAnswer>),
    Decline,
}

impl QuestionAnswerBody {
    /// The one choice the body makes, or [`QuestionError::BadBody`] (400) when it makes both or none.
    pub fn choice(self) -> Result<QuestionChoice, QuestionError> {
        match (self.answers, self.decline) {
            (Some(items), None) => Ok(QuestionChoice::Answer(
                items
                    .into_iter()
                    .map(|a| QuestionAnswer { question_id: a.question_id, values: a.values })
                    .collect(),
            )),
            (None, Some(true)) => Ok(QuestionChoice::Decline),
            _ => Err(QuestionError::BadBody),
        }
    }
}

pub struct NewSession {
    pub project: String,
    pub agent: AgentKind,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub title: String,
    /// 지식 or 에이전트 (FR-S19). Team members, schedules and forks of agent conversations are
    /// `Agent`; a project conversation takes the mode its starter chose.
    pub chat_mode: crate::store::ChatMode,
}

/// A running agent plus the sender into its event pump. Session-originated events (user
/// messages, approval answers) go through the same channel as the agent's own, so the stored order
/// is the order things happened.
#[derive(Clone)]
struct LiveRun {
    run: Arc<Mutex<Box<dyn AgentRun>>>,
    events: mpsc::Sender<AgentEvent>,
    /// Distinguishes successive processes of one session, so an exiting pump only removes its
    /// own entry and never a newer process started after a release.
    generation: u64,
    /// `true` once the pump of an ended run stored its last event and took it off the live list
    /// (FR-S6). The channel closes before that, so a closed channel means: wait for this.
    settled: watch::Receiver<bool>,
}

/// Resolves when the process behind a run has ended; never for a run without that signal.
async fn process_end(ended: &mut Option<watch::Receiver<bool>>) {
    match ended {
        // An error means the reader is gone, which is the same end.
        Some(ended) => {
            let _ = ended.wait_for(|e| *e).await;
        }
        None => std::future::pending().await,
    }
}

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The approval id prefix of an approval Ember itself raises and waits for (FR-A5: the MCP
/// gateway's ask, FR-S14; a skill, FR-S18; a server CLI call, FR-X8). No adapter knows such an
/// id: [`Sessions::answer`] resolves it here.
pub const HELD_APPROVAL_PREFIX: &str = "ember-held:";

/// Why [`Sessions::hold_approval`] raised nothing.
#[derive(Debug, thiserror::Error)]
pub enum HoldError {
    #[error("session {0} not found")]
    NoSession(String),
    /// An approval with this key is already waiting.
    #[error("approval {0} is already waiting")]
    Taken(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// What ends a held approval besides its waiter going away (FR-A5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldEnds {
    /// The agent run that made the call ends it too (the MCP gateway, a skill).
    WithRun,
    /// Only its caller does (a server CLI call from a node terminal, which can outlive the run).
    WithCaller,
}

/// One held approval: its session, where the answer goes, and whether the run's end withdraws it.
struct HeldApproval {
    session: String,
    answer: oneshot::Sender<ApprovalDecision>,
    ends: HoldEnds,
}

/// A held approval raised by [`Sessions::hold_approval`]. Dropped unanswered (the caller went
/// away), it is withdrawn from the session.
pub struct HeldPrompt {
    sessions: Arc<Sessions>,
    session: String,
    approval_id: String,
    answer: oneshot::Receiver<ApprovalDecision>,
}

impl HeldPrompt {
    pub fn approval_id(&self) -> &str {
        &self.approval_id
    }

    /// The person's answer; `None` when the approval was withdrawn first (the agent cancelled the
    /// call, or its run ended). "Allow always" arrives as [`ApprovalDecision::AllowOnce`]: a held
    /// approval is for one use.
    pub async fn decision(&mut self) -> Option<ApprovalDecision> {
        (&mut self.answer).await.ok()
    }
}

impl Drop for HeldPrompt {
    fn drop(&mut self) {
        self.sessions.withdraw_held(&self.session, &self.approval_id);
    }
}

/// Contributes environment variables to an agent process when its session starts.
pub type StartHook = Arc<dyn Fn(&SessionRecord) -> Vec<(String, String)> + Send + Sync>;

/// Called with a session id when the session ends for good (its team member is ended). Releases
/// the session's per-session resources; a later start calls the start hooks again.
pub type EndHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Called with a session id when the session's agent run ends: it was stopped
/// ([`Sessions::release`]: idle release, team end, computer switch, token rotation), its event
/// channel closed, or its surviving turn was drained after a server restart. Never called for a
/// server that stops, so an agent that outlives the server keeps what the hook would release
/// (FR-S8). Runs while no new run of the session can start, so it never sees a newer run's state.
/// Releases per-run resources: the A2A runtime token (FR-T2a).
pub type RunEndHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Observes every event after it is stored (e.g. rate-limit detection, FR-U3). Runs inline on
/// the session's event pump, so it must be quick.
pub type EventHook = Arc<dyn Fn(&StoredEvent) + Send + Sync>;

/// An account chosen for a new session: `(account id, reason)`.
pub type AccountChoice = (String, String);

/// Picks the account for a new session (FR-U2, FR-U3). Given the agent and the account the
/// client asked for (`None` = let the router choose), returns the account to use, `Ok(None)` to
/// use the server's own agent login, or `Err(reason)` when no account may be used.
pub type AccountRouter =
    Arc<dyn Fn(AgentKind, Option<&str>) -> Result<Option<AccountChoice>, String> + Send + Sync>;

/// Contributes system-level instructions to an agent process when its session starts (e.g. how
/// to use the A2A tool). Contributions are joined with blank lines.
pub type InstructionsHook = Arc<dyn Fn(&SessionRecord) -> Option<String> + Send + Sync>;

/// Adjusts the whole start request of an agent process (computer switching: remote executor,
/// shell shim; see `crate::computers`). Runs after the start and instructions hooks; an error fails
/// the start rather than silently running the agent somewhere else.
pub type StartConfigHook =
    Arc<dyn Fn(&SessionRecord, &mut StartRequest) -> anyhow::Result<()> + Send + Sync>;

/// Prepares what an agent process needs before it starts and may take time doing it (the
/// project mount for a Claude Code session on another computer; see `crate::computers::mount`).
/// Awaited before the start-config hooks; an error fails the start. A returned directory is the
/// agent's cwd in place of the record's (a project the mounter placed, FR-X8).
pub type PrepareHook = Arc<
    dyn Fn(SessionRecord) -> futures::future::BoxFuture<'static, anyhow::Result<Option<PathBuf>>> + Send + Sync,
>;

/// Called with a session id before a message is delivered to its agent. A returned note is
/// recorded as [`AgentEvent::SystemNotice`] and put in front of that one message (FR-S7 v0).
/// The hook owns the note's lifetime: return it once.
pub type MessageHook = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Called with `(session id, text)` after a message **the user** typed was delivered (not
/// A2A deliveries): mentions of other sessions (FR-T6). Awaited by [`Sessions::send_from_user`].
pub type UserMessageHook =
    Arc<dyn Fn(String, String) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// The `harness_settings` key of the per-harness memory limit (FR-L20).
pub const MEM_LIMIT_KEY: &str = "mem_limit_mb";
/// Smallest accepted memory limit in MiB. An UNMEASURED assumption (FR-L20): nobody measured the
/// least memory a real agent needs.
pub const MEM_LIMIT_MIN_MB: u64 = 256;
/// Largest accepted memory limit in MiB (256 GiB): stops typos and keeps the shim's byte
/// arithmetic far from overflow.
pub const MEM_LIMIT_MAX_MB: u64 = 262_144;
/// The fixed refusal text for an out-of-range limit.
pub const MEM_LIMIT_RANGE_MESSAGE: &str = "mem_limit_mb must be 0 (clear) or between 256 and 262144 MiB";

/// The synthetic `harness_settings.harness` row used for global new-member defaults (FR-L20, #481, #670).
pub const DEFAULTS_HARNESS_ID: &str = "_defaults";
pub const DEFAULT_AGENT_KEY: &str = "agent";
pub const DEFAULT_MODEL_KEY: &str = "model";
pub const DEFAULT_EFFORT_KEY: &str = "effort";
pub const DEFAULT_MODE_KEY: &str = "mode";
pub const EFFORT_LEVELS: &[&str] = &["Low", "Medium", "High"];

/// The `harness_settings` keys of one harness besides [`MEM_LIMIT_KEY`] (FR-L20c). `model`,
/// `effort` and `mode` share the names of the new-member defaults, on the harness's own row.
pub const SHIM_KEY: &str = "shim";
pub const SANDBOX_KEY: &str = "sandbox";
pub const DEFAULT_PROFILE_KEY: &str = "default_profile";
/// Every key `PUT /api/agents/{agent}/settings` takes, in answer order.
pub const HARNESS_SETTING_KEYS: [&str; 7] = [
    MEM_LIMIT_KEY,
    SHIM_KEY,
    SANDBOX_KEY,
    DEFAULT_PROFILE_KEY,
    DEFAULT_MODEL_KEY,
    DEFAULT_EFFORT_KEY,
    DEFAULT_MODE_KEY,
];

/// How long a model list read from a CLI is kept (FR-L20e).
pub const MODELS_CACHE_FOR: Duration = Duration::from_secs(600);

/// The stored settings of one harness (FR-L20c); `None` is unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessSettings {
    pub mem_limit_mb: Option<u64>,
    pub shim: Option<bool>,
    pub sandbox: Option<bool>,
    pub default_profile: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
}

impl HarnessSettings {
    /// `{mem_limit_mb, shim, sandbox, default_profile, model, effort, mode}`, `null` when unset.
    pub fn to_json(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        m.insert(MEM_LIMIT_KEY.into(), serde_json::json!(self.mem_limit_mb));
        m.insert(SHIM_KEY.into(), serde_json::json!(self.shim));
        m.insert(SANDBOX_KEY.into(), serde_json::json!(self.sandbox));
        m.insert(DEFAULT_PROFILE_KEY.into(), serde_json::json!(self.default_profile));
        m.insert(DEFAULT_MODEL_KEY.into(), serde_json::json!(self.model));
        m.insert(DEFAULT_EFFORT_KEY.into(), serde_json::json!(self.effort));
        m.insert(DEFAULT_MODE_KEY.into(), serde_json::json!(self.mode));
        m
    }

    /// Only the keys that are set.
    pub fn stored_json(&self) -> serde_json::Map<String, serde_json::Value> {
        self.to_json().into_iter().filter(|(_, v)| !v.is_null()).collect()
    }
}

/// Global new-member defaults (`새 팀원 기본값`, FR-L20, #481, #670).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDefaults {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
}

pub(crate) struct PushClient(watch::Sender<usize>);

impl Drop for PushClient {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

pub struct Sessions {
    store: Arc<Store>,
    start_hooks: std::sync::Mutex<Vec<StartHook>>,
    end_hooks: std::sync::Mutex<Vec<EndHook>>,
    run_end_hooks: std::sync::Mutex<Vec<RunEndHook>>,
    event_hooks: std::sync::Mutex<Vec<EventHook>>,
    account_router: std::sync::Mutex<Option<AccountRouter>>,
    instructions_hooks: std::sync::Mutex<Vec<InstructionsHook>>,
    /// Where the reference files of sessions started with a made agent are written (FR-S19 (3)).
    reference_dir: std::sync::Mutex<PathBuf>,
    start_config_hooks: std::sync::Mutex<Vec<StartConfigHook>>,
    prepare_hooks: std::sync::Mutex<Vec<PrepareHook>>,
    message_hooks: std::sync::Mutex<Vec<MessageHook>>,
    user_message_hooks: std::sync::Mutex<Vec<UserMessageHook>>,
    adapters: HashMap<AgentKind, Arc<dyn AgentAdapter>>,
    live: Mutex<HashMap<String, LiveRun>>,
    push: broadcast::Sender<Push>,
    push_clients: watch::Sender<usize>,
    /// Last time each session recorded an event or received a message (FR-S6).
    last_active: std::sync::Mutex<HashMap<String, Instant>>,
    /// Sessions a client is looking at, and until when (FR-S6). Renewed by the client.
    leases: std::sync::Mutex<HashMap<String, Instant>>,
    /// Sessions in approve-everything mode (FR-A5). Opt-in per session, kept in memory: a server
    /// restart returns every session to asking.
    approve_all: std::sync::Mutex<HashSet<String>>,
    /// Sessions in `edits` mode (FR-L16a): file-edit approvals are answered by the server, every
    /// other request asks. In memory like [`Sessions::approve_all`].
    approve_edits: std::sync::Mutex<HashSet<String>>,
    /// The last model lists read without an error, and when (FR-L20e).
    models_cache: std::sync::Mutex<Option<(Instant, Vec<AgentModels>)>>,
    /// Questions answered or skipped through this server: `(session, question)`. Stops a second
    /// answer to the same question while the first one's event is still on its way to the store.
    questions_taken: std::sync::Mutex<HashSet<(String, String)>>,
    /// Memory limit in MiB per agent kind, from the settings (FR-L20, FR-S8). Applies to agents
    /// started afterwards; a running shim keeps the limit it started with.
    mem_limits: std::sync::Mutex<HashMap<AgentKind, u64>>,
    /// Sessions whose interrupted turn is being drained from the agent that outlived the
    /// previous server (FR-S8). While a session is here no agent is started for it.
    draining: std::sync::Mutex<HashSet<String>>,
    /// The tasks that store what the agents send: the event pumps and the background drains.
    /// `None` once [`Sessions::stop`] ended them.
    recorders: std::sync::Mutex<Option<tokio::task::JoinSet<()>>>,
    /// Approvals Ember raised itself and waits for, by approval id (FR-S14).
    held: std::sync::Mutex<HashMap<String, HeldApproval>>,
}

impl Sessions {
    pub fn new(store: Arc<Store>, adapters: Vec<Arc<dyn AgentAdapter>>) -> Arc<Sessions> {
        let (push, _) = broadcast::channel(1024);
        Arc::new(Sessions {
            store,
            start_hooks: std::sync::Mutex::new(Vec::new()),
            end_hooks: std::sync::Mutex::new(Vec::new()),
            run_end_hooks: std::sync::Mutex::new(Vec::new()),
            event_hooks: std::sync::Mutex::new(Vec::new()),
            account_router: std::sync::Mutex::new(None),
            instructions_hooks: std::sync::Mutex::new(Vec::new()),
            reference_dir: std::sync::Mutex::new(std::env::temp_dir().join("ember-reference")),
            start_config_hooks: std::sync::Mutex::new(Vec::new()),
            prepare_hooks: std::sync::Mutex::new(Vec::new()),
            message_hooks: std::sync::Mutex::new(Vec::new()),
            user_message_hooks: std::sync::Mutex::new(Vec::new()),
            adapters: adapters.into_iter().map(|a| (a.kind(), a)).collect(),
            live: Mutex::new(HashMap::new()),
            push,
            push_clients: watch::channel(0).0,
            last_active: std::sync::Mutex::new(HashMap::new()),
            leases: std::sync::Mutex::new(HashMap::new()),
            approve_all: std::sync::Mutex::new(HashSet::new()),
            approve_edits: std::sync::Mutex::new(HashSet::new()),
            models_cache: std::sync::Mutex::new(None),
            questions_taken: std::sync::Mutex::new(HashSet::new()),
            mem_limits: std::sync::Mutex::new(HashMap::new()),
            draining: std::sync::Mutex::new(HashSet::new()),
            recorders: std::sync::Mutex::new(Some(tokio::task::JoinSet::new())),
            held: std::sync::Mutex::new(HashMap::new()),
        })
    }

    /// Set (`Some(mb)`) or clear (`None`, `Some(0)`) the memory limit for agents of `agent`
    /// started from now on (FR-L20, FR-S8). Cleared falls back to `EMBER_SESSION_MEM_LIMIT_MB`.
    pub fn set_mem_limit_mb(&self, agent: AgentKind, limit: Option<u64>) {
        let mut m = self.mem_limits.lock().unwrap();
        match limit.filter(|mb| *mb > 0) {
            Some(mb) => {
                m.insert(agent, mb);
            }
            None => {
                m.remove(&agent);
            }
        }
    }

    /// Load every stored `mem_limit_mb` into memory (FR-L20, FR-S8). Call once at startup, after
    /// the store is open. A value that is not a `u64`, is outside
    /// [`MEM_LIMIT_MIN_MB`]..=[`MEM_LIMIT_MAX_MB`], or belongs to a harness that is no longer a
    /// known agent is ignored with a warning that names the harness only.
    pub fn load_settings(&self) {
        let rows = match self.store.harness_settings_with_key(MEM_LIMIT_KEY) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("agent settings could not be read: {e:#}");
                return;
            }
        };
        for (harness, value) in rows {
            let Some(agent) = AgentKind::parse(&harness) else {
                tracing::warn!(harness = %harness, "stored agent memory limit ignored: unknown harness");
                continue;
            };
            match value.parse::<u64>() {
                Ok(mb) if (MEM_LIMIT_MIN_MB..=MEM_LIMIT_MAX_MB).contains(&mb) => {
                    self.set_mem_limit_mb(agent, Some(mb));
                }
                _ => tracing::warn!(harness = %harness, "stored agent memory limit ignored: invalid value"),
            }
        }
    }

    /// Set (`Some(mb)`) or clear (`None`, `Some(0)`) the limit for `agent`, store it and apply it
    /// to agents started from now on (FR-L20, FR-S8). The range is checked here; an out-of-range
    /// value is an error and nothing changes. Store first, memory second, so a failed write never
    /// leaves a limit that a restart would lose.
    pub fn set_mem_limit_persisted(&self, agent: AgentKind, limit: Option<u64>) -> anyhow::Result<()> {
        match limit.filter(|mb| *mb > 0) {
            None => {
                self.store.clear_harness_setting(agent.as_str(), MEM_LIMIT_KEY)?;
                self.set_mem_limit_mb(agent, None);
            }
            Some(mb) => {
                anyhow::ensure!(
                    (MEM_LIMIT_MIN_MB..=MEM_LIMIT_MAX_MB).contains(&mb),
                    "{MEM_LIMIT_RANGE_MESSAGE}"
                );
                self.store.set_harness_setting(agent.as_str(), MEM_LIMIT_KEY, &mb.to_string())?;
                self.set_mem_limit_mb(agent, Some(mb));
            }
        }
        Ok(())
    }

    /// The memory limit in MiB for the next agent of `agent`, if one was set.
    pub fn mem_limit_mb(&self, agent: AgentKind) -> Option<u64> {
        self.mem_limits.lock().unwrap().get(&agent).copied()
    }

    /// Read the stored new-member defaults (`새 팀원 기본값`, FR-L20, #481, #670). Any invalid row in
    /// the database is ignored rather than returned.
    pub fn agent_defaults(&self) -> anyhow::Result<AgentDefaults> {
        let agent = self
            .store
            .harness_setting(DEFAULTS_HARNESS_ID, DEFAULT_AGENT_KEY)?
            .and_then(|a| match AgentKind::parse(&a) {
                Some(k) if !k.is_scripted() => Some(k.as_str().to_string()),
                _ => None,
            });
        let model = self
            .store
            .harness_setting(DEFAULTS_HARNESS_ID, DEFAULT_MODEL_KEY)?
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty() && m.chars().count() <= 128 && !m.chars().any(char::is_control));
        let effort = self
            .store
            .harness_setting(DEFAULTS_HARNESS_ID, DEFAULT_EFFORT_KEY)?
            .filter(|e| EFFORT_LEVELS.contains(&e.as_str()));
        let mode = self
            .store
            .harness_setting(DEFAULTS_HARNESS_ID, DEFAULT_MODE_KEY)?
            .filter(|m| crate::projects::PERMISSION_MODES.contains(&m.as_str()));
        Ok(AgentDefaults { agent, model, effort, mode })
    }

    /// Store or clear a single new-member default key (`agent`, `model`, `effort`, `mode`).
    pub fn set_agent_default_key(&self, key: &str, value: Option<&str>) -> anyhow::Result<()> {
        match value.map(str::trim).filter(|v| !v.is_empty()) {
            Some(v) => self.store.set_harness_setting(DEFAULTS_HARNESS_ID, key, v)?,
            None => self.store.clear_harness_setting(DEFAULTS_HARNESS_ID, key)?,
        }
        Ok(())
    }

    /// The stored settings of `agent` (FR-L20c). A row the API would refuse is read as unset.
    pub fn harness_settings(&self, agent: AgentKind) -> anyhow::Result<HarnessSettings> {
        let h = agent.as_str();
        let get = |key: &str| self.store.harness_setting(h, key);
        let flag = |v: Option<String>| v.and_then(|v| v.parse::<bool>().ok());
        Ok(HarnessSettings {
            mem_limit_mb: get(MEM_LIMIT_KEY)?
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|mb| (MEM_LIMIT_MIN_MB..=MEM_LIMIT_MAX_MB).contains(mb)),
            shim: flag(get(SHIM_KEY)?),
            sandbox: flag(get(SANDBOX_KEY)?).filter(|_| agent == AgentKind::Antigravity),
            default_profile: get(DEFAULT_PROFILE_KEY)?,
            model: get(DEFAULT_MODEL_KEY)?,
            effort: get(DEFAULT_EFFORT_KEY)?
                .filter(|e| EFFORT_LEVELS.contains(&e.as_str()) && catalog::takes_effort(agent)),
            mode: get(DEFAULT_MODE_KEY)?.filter(|m| catalog::supports_mode(agent, m)),
        })
    }

    /// Store (`Some`) or clear (`None`) one harness setting other than the memory limit
    /// (FR-L20c). The caller validated the value.
    pub fn set_harness_key(&self, agent: AgentKind, key: &str, value: Option<&str>) -> anyhow::Result<()> {
        match value {
            Some(v) => self.store.set_harness_setting(agent.as_str(), key, v),
            None => self.store.clear_harness_setting(agent.as_str(), key),
        }
    }

    /// The agents a session can be created for, in agent order, `scripted` left out.
    pub fn offered_agents(&self) -> Vec<AgentKind> {
        let mut kinds: Vec<AgentKind> =
            self.adapters.keys().copied().filter(|k| !k.is_scripted()).collect();
        kinds.sort_by_key(|k| k.as_str());
        kinds
    }

    /// The models, efforts and modes of every offered agent (FR-L20e). An answer without an error
    /// is kept for [`MODELS_CACHE_FOR`]; one with an error is asked again next time.
    pub async fn agent_models(&self) -> Vec<AgentModels> {
        if let Some((at, list)) = self.models_cache.lock().unwrap().as_ref() {
            if at.elapsed() < MODELS_CACHE_FOR {
                return list.clone();
            }
        }
        let mut out = Vec::new();
        for kind in self.offered_agents() {
            let Some(adapter) = self.adapters.get(&kind) else { continue };
            let (models, error) = match adapter.models().await {
                Ok(m) => (m, None),
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            };
            out.push(AgentModels {
                agent: kind.as_str().to_string(),
                models,
                modes: catalog::modes(kind).to_vec(),
                error,
            });
        }
        if out.iter().all(|a| a.error.is_none()) {
            *self.models_cache.lock().unwrap() = Some((Instant::now(), out.clone()));
        }
        out
    }

    /// Whether `id` is in `edits` mode (FR-L16a).
    pub fn approve_edits(&self, id: &str) -> bool {
        self.approve_edits.lock().unwrap().contains(id)
    }

    /// Register a hook that adds environment to every agent process this server starts.
    pub fn add_start_hook(&self, hook: StartHook) {
        self.start_hooks.lock().unwrap().push(hook);
    }

    /// Register a hook that runs when a session ends (see [`EndHook`]).
    pub fn add_end_hook(&self, hook: EndHook) {
        self.end_hooks.lock().unwrap().push(hook);
    }

    /// Run the end hooks for `id`. Call once the session has ended.
    pub fn session_ended(&self, id: &str) {
        self.release_questions(id, None);
        let hooks: Vec<EndHook> = self.end_hooks.lock().unwrap().clone();
        for hook in hooks {
            hook(id);
        }
    }

    /// Register a hook that runs when a session's agent run ends (see [`RunEndHook`]).
    pub fn add_run_end_hook(&self, hook: RunEndHook) {
        self.run_end_hooks.lock().unwrap().push(hook);
    }

    /// Run the run-end hooks for `id`. Called with the `live` lock held (or the session marked
    /// as draining), so no new run of `id` starts meanwhile.
    fn run_ended(&self, id: &str) {
        // The agent that made a held call is gone, and with it whoever waits for the answer.
        let held: Vec<String> = self
            .held
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, h)| h.session == id && h.ends == HoldEnds::WithRun)
            .map(|(approval_id, _)| approval_id.clone())
            .collect();
        for approval_id in held {
            self.withdraw_held(id, &approval_id);
        }
        let hooks: Vec<RunEndHook> = self.run_end_hooks.lock().unwrap().clone();
        for hook in hooks {
            hook(id);
        }
    }

    /// Register a hook that sees every stored event.
    pub fn add_event_hook(&self, hook: EventHook) {
        self.event_hooks.lock().unwrap().push(hook);
    }

    /// Install the account router used by [`Sessions::create_with_account`].
    pub fn set_account_router(&self, router: AccountRouter) {
        *self.account_router.lock().unwrap() = Some(router);
    }

    /// Where the reference files of agents made from a 지식 conversation are written (FR-S19 (3)):
    /// the server's runtime dir in `main`. Until set, a folder in the system temp dir.
    pub fn set_reference_dir(&self, dir: PathBuf) {
        *self.reference_dir.lock().unwrap() = dir;
    }

    /// Register a hook that adds instructions to every agent process this server starts.
    pub fn add_instructions_hook(&self, hook: InstructionsHook) {
        self.instructions_hooks.lock().unwrap().push(hook);
    }

    /// Register a hook that may change any part of the start request.
    pub fn add_start_config_hook(&self, hook: StartConfigHook) {
        self.start_config_hooks.lock().unwrap().push(hook);
    }

    /// Register an async hook awaited before every agent process start.
    pub fn add_prepare_hook(&self, hook: PrepareHook) {
        self.prepare_hooks.lock().unwrap().push(hook);
    }

    /// Register a hook that may put a one-time note in front of the next message.
    pub fn add_message_hook(&self, hook: MessageHook) {
        self.message_hooks.lock().unwrap().push(hook);
    }

    /// Register a hook that sees every message the user sends (after delivery).
    pub fn add_user_message_hook(&self, hook: UserMessageHook) {
        self.user_message_hooks.lock().unwrap().push(hook);
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Push> {
        self.push.subscribe()
    }

    /// Count upgraded sockets only. Internal broadcast subscriptions do not trigger probes.
    pub(crate) fn push_client_connected(&self) -> PushClient {
        self.push_clients.send_modify(|count| *count += 1);
        PushClient(self.push_clients.clone())
    }

    pub(crate) fn subscribe_push_clients(&self) -> watch::Receiver<usize> {
        self.push_clients.subscribe()
    }

    /// How many push receivers are alive (one per open `/api/push` socket, plus internal
    /// listeners). Tests use it to see that a closed socket's task ended (#369).
    pub fn push_receiver_count(&self) -> usize {
        self.push.receiver_count()
    }

    /// Push something that did not come from a session's event pump (project changes, …).
    pub fn publish(&self, push: Push) {
        let _ = self.push.send(push);
    }

    /// Change a session's title, pin or archive mark and push the result (FR-L9).
    pub fn update_meta(&self, id: &str, patch: &SessionPatch) -> Result<SessionRecord, SessionError> {
        let rec = self.store.update_session_meta(id, patch)?.ok_or_else(|| SessionError::NotFound(id.into()))?;
        self.publish(Push::SessionUpdated { session: rec.clone() });
        Ok(rec)
    }

    pub async fn detect_agents(&self) -> Vec<Detected> {
        let mut out = Vec::new();
        for adapter in self.adapters.values() {
            if !adapter.kind().is_scripted() {
                out.push(adapter.detect().await);
            }
        }
        out.sort_by_key(|d| d.kind.as_str());
        out
    }

    /// [`Sessions::detect_agents`] with where each CLI was found and when (FR-A6.1). Runs every
    /// probe now; nothing is cached.
    pub async fn probe_agents(&self) -> Vec<Probe> {
        let mut out = Vec::new();
        for adapter in self.adapters.values() {
            if adapter.kind().is_scripted() {
                continue;
            }
            let d = adapter.detect().await;
            let path = adapter
                .binary()
                .and_then(|b| crate::agents::resolve_executable(&b))
                .map(|p| p.to_string_lossy().into_owned());
            let detected_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|t| t.as_millis() as i64)
                .unwrap_or(0);
            out.push(Probe { kind: d.kind, installed: d.installed, version: d.version, path, detected_at });
        }
        out.sort_by_key(|d| d.kind.as_str());
        out
    }

    pub fn create(&self, new: NewSession) -> Result<SessionRecord, SessionError> {
        self.create_with_account(new, None)
    }

    /// Create a session in a permission mode and effort (FR-L16a): `mode`, else the agent's
    /// stored `mode` (FR-L20c), else `ask`; `effort`, else the agent's stored `effort`, else the
    /// agent's own; a missing model takes the agent's stored `model`. The caller checked that the
    /// agent supports `mode` and takes an effort. Returns the record, its mode and its effort.
    pub async fn create_with_mode(
        self: &Arc<Self>,
        mut new: NewSession,
        account: Option<&str>,
        mode: Option<&str>,
        effort: Option<&str>,
    ) -> Result<(SessionRecord, String, Option<String>), SessionError> {
        let settings = self.harness_settings(new.agent)?;
        let mode = mode.map(str::to_string).or(settings.mode).unwrap_or_else(|| "ask".to_string());
        if !catalog::supports_mode(new.agent, &mode) {
            return Err(SessionError::Other(anyhow::anyhow!("{} has no {mode} mode", new.agent.as_str())));
        }
        let effort = effort.map(str::to_string).or(settings.effort);
        if effort.is_some() && !catalog::takes_effort(new.agent) {
            return Err(SessionError::Other(anyhow::anyhow!("{} takes no effort", new.agent.as_str())));
        }
        if new.model.is_none() {
            new.model = settings.model;
        }
        let rec = self.persist_session(
            new,
            account,
            Some(SessionPermissions { mode: &mode, effort: effort.as_deref() }),
        )?;
        match mode.as_str() {
            "bypass" => {
                self.approve_all.lock().unwrap().insert(rec.id.clone());
            }
            "edits" => {
                self.approve_edits.lock().unwrap().insert(rec.id.clone());
            }
            _ => {}
        }
        self.publish_session_created(&rec);
        if mode == "bypass" {
            if let Err(err) = self.publish_approve_all(&rec.id, true) {
                tracing::warn!(session = %rec.id, %err, "could not record initial approval mode notice");
            }
        }
        Ok((rec, mode, effort))
    }

    /// Create a session under `account`. With `None` it is the account the project names for the
    /// agent (FR-L17, FR-L26), else the router's choice (FR-U2). The account is fixed for the
    /// session's lifetime.
    pub fn create_with_account(
        &self,
        new: NewSession,
        account: Option<&str>,
    ) -> Result<SessionRecord, SessionError> {
        let rec = self.persist_session(new, account, None)?;
        self.publish_session_created(&rec);
        Ok(rec)
    }

    fn persist_session(
        &self,
        new: NewSession,
        account: Option<&str>,
        permissions: Option<SessionPermissions<'_>>,
    ) -> Result<SessionRecord, SessionError> {
        if new.agent.is_unknown() {
            return Err(SessionError::UnknownAgent(new.agent.as_str()));
        }
        if !self.adapters.contains_key(&new.agent) {
            return Err(SessionError::AgentUnavailable(new.agent.as_str()));
        }
        let router = self.account_router.lock().unwrap().clone();
        let choice = match (router, account) {
            (Some(route), Some(id)) => route(new.agent, Some(id)).map_err(SessionError::Account)?,
            (Some(route), None) => {
                let named = self.store.project_account_override(&new.project, new.agent)?;
                let choice = route(new.agent, named.as_deref()).map_err(SessionError::Account)?;
                match named {
                    Some(_) => choice.map(|(id, why)| (id, why.replacen("chosen by the user", "chosen by the project", 1))),
                    None => choice,
                }
            }
            (None, Some(id)) => {
                return Err(SessionError::Account(format!("account {id}: accounts are not enabled")))
            }
            (None, None) => None,
        };
        Ok(self.store.create_session_with_setup(
            &new.project,
            new.agent,
            &new.cwd.to_string_lossy(),
            new.model.as_deref(),
            &new.title,
            SessionSetup {
                placement: SessionPlacement {
                    account: choice.as_ref().map(|(id, why)| (id.as_str(), why.as_str())),
                    chat_mode: new.chat_mode,
                },
                permissions,
            },
        )?)
    }

    fn publish_session_created(&self, rec: &SessionRecord) {
        let _ = self.push.send(Push::SessionCreated { session: rec.clone() });
        // The session may have created its project (FR-L1); clients listing projects learn it.
        if let Ok(Some(project)) = self.store.project(&rec.project) {
            let _ = self.push.send(Push::ProjectUpdated { project });
        }
    }

    /// Record and push an event that did not come from the agent (e.g. an A2A notice).
    pub fn record_event(&self, session_id: &str, event: &AgentEvent) -> anyhow::Result<()> {
        self.record(session_id, event)
    }

    /// Record and push one event.
    fn record(&self, session_id: &str, event: &AgentEvent) -> anyhow::Result<()> {
        let res = self.store.append(session_id, event);
        // The question is answered or withdrawn (or its append failed, #683): release the
        // double-answer guard's key so a failed append never leaves it held until the turn ends.
        match event {
            AgentEvent::QuestionAnswered { question_id, .. } => self.release_questions(session_id, Some(question_id.as_str())),
            AgentEvent::PromptWithdrawn { prompt_id } => self.release_questions(session_id, Some(prompt_id.as_str())),
            AgentEvent::TurnEnded { .. } => self.release_questions(session_id, None),
            _ => {}
        }
        let (stored, status) = res?;
        self.touch(session_id);
        let hooks = self.event_hooks.lock().unwrap().clone();
        for hook in hooks {
            hook(&stored);
        }
        // FR-S17: the member row's activity line updates with the event that changed it.
        let activity = if crate::activity::changes_activity(event) {
            self.store.session_activity(session_id).unwrap_or_else(|e| {
                tracing::warn!(session = %session_id, "session activity: {e:#}");
                None
            })
        } else {
            None
        };
        let _ = self.push.send(Push::Event { status, event: stored, activity });
        Ok(())
    }

    /// Stop storing what the agents send, for a server that stops (FR-S8, #1592). The server calls
    /// it before it closes anything: from then on the loss of a connection to an agent is the
    /// server's own doing and must not be stored as the agent's end. Output not stored by now is
    /// not acknowledged either, so the next server gets it again. Returns once every such task has
    /// ended; no agent starts after that.
    pub async fn stop(&self) {
        let recorders = self.recorders.lock().unwrap().take();
        if let Some(mut recorders) = recorders {
            recorders.shutdown().await;
        }
    }

    /// Run `task`, which stores what an agent sends, until it ends or the server stops
    /// ([`Sessions::stop`]). `false`: the server stops already and the task does not run.
    fn spawn_recorder(&self, task: impl std::future::Future<Output = ()> + Send + 'static) -> bool {
        let mut recorders = self.recorders.lock().unwrap();
        let Some(recorders) = recorders.as_mut() else { return false };
        // The set keeps a task that ended until it is asked for.
        while recorders.try_join_next().is_some() {}
        recorders.spawn(task);
        true
    }

    /// The running agent for `id`, starting or natively resuming it if needed.
    async fn ensure_live(self: &Arc<Self>, id: &str) -> Result<LiveRun, SessionError> {
        if self.recorders.lock().unwrap().is_none() {
            return Err(SessionError::Other(anyhow::anyhow!("the server is stopping")));
        }
        // The old agent is still writing the interrupted turn (FR-S8): a start now would stop
        // it or run a second agent beside it.
        if self.is_draining(id) {
            return Err(SessionError::Busy(id.into()));
        }
        // The agent ended by itself (FR-S6, #1543): its run is put away before a new one starts,
        // so its last events are stored before anything of the new run.
        let mut live = loop {
            let mut live = self.live.lock().await;
            let over = live.get(id).filter(|l| l.events.is_closed()).map(|l| l.settled.clone());
            let Some(mut settled) = over else { break live };
            if *settled.borrow() || settled.has_changed().is_err() {
                // The pump is gone and left the run behind.
                live.remove(id);
                break live;
            }
            drop(live);
            let _ = settled.wait_for(|s| *s).await;
        };
        // A dead shim cannot accept another message. Discard its adapter so the next start
        // removes stale shim files and resumes from the stored native session id.
        if crate::agents::proc::shim_died(id) {
            live.remove(id);
        }
        if let Some(run) = live.get(id) {
            return Ok(run.clone());
        }
        let rec = self.store.session(id)?.ok_or_else(|| SessionError::NotFound(id.into()))?;
        if rec.agent.is_unknown() {
            return Err(SessionError::UnknownAgent(rec.agent.as_str()));
        }
        let adapter = self
            .adapters
            .get(&rec.agent)
            .ok_or(SessionError::AgentUnavailable(rec.agent.as_str()))?
            .clone();
        let env: Vec<(String, String)> =
            self.start_hooks.lock().unwrap().iter().flat_map(|h| h(&rec)).collect();
        let mut instructions: Vec<String> =
            self.instructions_hooks.lock().unwrap().iter().filter_map(|h| h(&rec)).collect();
        // A session started with an agent made from a 지식 conversation gets that conversation as
        // reference (FR-S19 (3)).
        let reference_dir = self.reference_dir.lock().unwrap().clone();
        if let Some(reference) = crate::knowledge_agents::prepare_reference(&self.store, id, &reference_dir)? {
            instructions.push(reference);
        }
        let mut env = env;
        let settings = self.harness_settings(rec.agent)?;
        // Lets the shared spawn helper run the agent under its per-session shim (FR-S8). Left out
        // when the harness's `shim` setting is off (FR-L20c): the agent is then started directly.
        if settings.shim != Some(false) {
            env.push((crate::agents::proc::SESSION_ENV.to_string(), id.to_string()));
        }
        let plan = self.store.session_mode(id)?.as_deref() == Some("plan");
        let effort = self.store.session_effort(id)?.filter(|_| catalog::takes_effort(rec.agent));
        let mut req = StartRequest {
            cwd: PathBuf::from(&rec.cwd),
            resume_native_id: rec.native_id.clone(),
            model: rec.model.clone(),
            env,
            instructions: (!instructions.is_empty()).then(|| instructions.join("\n\n")),
            remote: None,
            mcp_servers: Vec::new(),
            computer: None,
            runs: None,
            fork_from: None,
            mem_limit_mb: self.mem_limit_mb(rec.agent),
            allowed_tools: Vec::new(),
            sandbox: settings.sandbox,
            plan,
            effort,
            plugin_dirs: Vec::new(),
            skill_gate: None,
        };
        let prepare_hooks: Vec<PrepareHook> = self.prepare_hooks.lock().unwrap().clone();
        for hook in &prepare_hooks {
            if let Some(cwd) = hook(rec.clone()).await? {
                req.cwd = cwd;
            }
        }
        let config_hooks: Vec<StartConfigHook> = self.start_config_hooks.lock().unwrap().clone();
        for hook in &config_hooks {
            hook(&rec, &mut req)?;
        }
        let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
        // The shim output of this session is acknowledged only once the pump below has stored
        // the events it produced (FR-S8).
        let gate = crate::agents::proc::require_commit(id);
        // A fork whose agent forks natively (FR-S5): fork instead of starting fresh. If the
        // agent cannot after all, start fresh and put the copied conversation in front of it.
        let native_fork = if rec.native_id.is_none() { self.store.pending_native_fork(id)? } else { None };
        let mut run = match native_fork {
            Some(from) => {
                let mut forked = req.clone();
                forked.fork_from = Some(from);
                match adapter.start(forked, tx.clone()).await {
                    Ok(run) => {
                        self.store.settle_native_fork(id, true)?;
                        run
                    }
                    Err(e) => {
                        tracing::warn!(session = %id, "native fork failed, copying the conversation: {e:#}");
                        self.store.settle_native_fork(id, false)?;
                        let _ = self.record(
                            id,
                            &AgentEvent::Notice {
                                message: format!("The agent could not fork its session ({e:#}); the conversation was copied instead."),
                            },
                        );
                        adapter.start(req, tx.clone()).await?
                    }
                }
            }
            None => adapter.start(req, tx.clone()).await?,
        };
        // A rejoined agent may wait on a prompt the previous server stored (FR-S8). A held
        // approval is not the agent's: whoever waited for it went with the previous run.
        let (stale, pending): (Vec<_>, Vec<_>) =
            self.pending_approvals(id)?.into_iter().partition(|(a, _, _, _)| a.starts_with(HELD_APPROVAL_PREFIX));
        for (approval_id, _, _, _) in stale {
            if !self.held.lock().unwrap().contains_key(&approval_id) {
                // The agent already runs: a failed write must not leave it without its session.
                if let Err(e) = self.record(id, &AgentEvent::PromptWithdrawn { prompt_id: approval_id }) {
                    tracing::warn!(session = %id, "withdrawing a stale held approval failed: {e:#}");
                }
            }
        }
        if !pending.is_empty() {
            run.restore_pending_approvals(pending).await;
        }
        let questions = self.pending_questions(id)?;
        if !questions.is_empty() {
            run.restore_pending_questions(questions).await;
        }
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut ended = run.ended();
        let (settled_tx, settled) = watch::channel(false);
        let run = LiveRun { run: Arc::new(Mutex::new(run)), events: tx, generation, settled };
        live.insert(id.to_string(), run.clone());
        // FR-P8: kept until the agent is stopped on purpose, so a reboot relaunches it.
        if let Err(e) = self.store.set_agent_live(id) {
            tracing::warn!(session = %id, "could not note the live agent: {e:#}");
        }

        // Pump: store then push every event, until the agent's channel closes.
        // Weak: a run holds a sender of this channel, so the pump must not keep the run.
        let ended_run = Arc::downgrade(&run.run);
        let this = self.clone();
        let sid = id.to_string();
        let agent = rec.agent;
        let pump = async move {
            loop {
                // Everything sent so far is stored when nothing waits in the channel and no
                // event is being handled: that is when the agent's output may be acknowledged.
                gate.commit_if_idle(|| rx.is_empty());
                let event = tokio::select! {
                    ev = rx.recv() => match ev {
                        Some(ev) => ev,
                        None => break,
                    },
                    // The agent's reader moved on, with the channel already drained.
                    _ = gate.notified() => continue,
                    // The process ended by itself (FR-S6): take no more, store what is there.
                    _ = process_end(&mut ended) => {
                        ended = None;
                        rx.close();
                        continue;
                    }
                };
                // A resumed agent re-announces the native id we already have; skip the duplicate.
                if let AgentEvent::NativeSession { native_id } = &event {
                    if this.store.session(&sid).ok().flatten().and_then(|s| s.native_id).as_ref()
                        == Some(native_id)
                    {
                        continue;
                    }
                }
                if let Err(e) = this.record(&sid, &event) {
                    tracing::error!(session = %sid, "failed to store event: {e:#}");
                    gate.store_failed();
                }
                // Approve-everything mode answers a new request itself (FR-A5). Spawned: the
                // answer goes back through this very channel.
                if let AgentEvent::ApprovalRequested { approval_id, tool, input, needs_person, no_allow_once } = &event {
                    // `edits` mode (FR-L16a): a file edit is allowed here, anything else asks.
                    if !this.approve_all(&sid)
                        && !*needs_person
                        && !*no_allow_once
                        && this.approve_edits(&sid)
                        && catalog::is_file_edit(agent, tool, input)
                    {
                        let (this, sid, approval_id) = (this.clone(), sid.clone(), approval_id.clone());
                        tokio::spawn(async move {
                            if let Err(e) = this.answer_auto(&sid, &approval_id, ApprovalDecision::AllowOnce).await {
                                tracing::warn!(session = %sid, "auto-approve of an edit failed: {e}");
                            }
                        });
                    }
                    if this.approve_all(&sid) {
                        let policy = approval_policy(tool, *needs_person);
                        if policy.auto_in_approve_all && *no_allow_once {
                            // Allowing for good is a person's choice; no automatic mode makes it.
                            let note = AgentEvent::Notice { message: NO_ALLOW_ONCE_WAITS_NOTICE.into() };
                            if let Err(e) = this.record(&sid, &note) {
                                tracing::warn!(session = %sid, "failed to store notice: {e:#}");
                            }
                        } else if policy.auto_in_approve_all {
                            if let Some(message) = policy.auto_notice {
                                let note = AgentEvent::Notice { message: message.into() };
                                if let Err(e) = this.record(&sid, &note) {
                                    tracing::warn!(session = %sid, "failed to store notice: {e:#}");
                                }
                            }
                            let (this, sid, approval_id) = (this.clone(), sid.clone(), approval_id.clone());
                            tokio::spawn(async move {
                                if let Err(e) = this.answer_auto(&sid, &approval_id, ApprovalDecision::AllowOnce).await {
                                    tracing::warn!(session = %sid, "auto-approve failed: {e}");
                                }
                            });
                        } else {
                            // A question is for a person; no automatic mode answers it (FR-A5).
                            let note = AgentEvent::Notice { message: QUESTION_WAITS_NOTICE.into() };
                            if let Err(e) = this.record(&sid, &note) {
                                tracing::warn!(session = %sid, "failed to store notice: {e:#}");
                            }
                        }
                    }
                }
            }
            // The channel is closed and drained: all of it is stored.
            gate.commit_ready();
            crate::agents::proc::release_commit_of(&sid, &gate);
            // Reaps the process, or sees the shim off, before the next run may start.
            if let Some(run) = ended_run.upgrade() {
                let stopped = run.lock().await.shutdown().await;
                if let Err(e) = stopped {
                    tracing::warn!(session = %sid, "putting away an ended agent: {e:#}");
                }
            }
            let mut live = this.live.lock().await;
            if live.get(&sid).is_some_and(|l| l.generation == generation) {
                if let Err(e) = this.end_open_turn(&sid) {
                    tracing::error!(session = %sid, "ending the turn of an ended agent: {e:#}");
                }
                live.remove(&sid);
                // Still under the lock: a newer run cannot have started.
                this.run_ended(&sid);
            }
            let _ = settled_tx.send(true);
        };
        if !self.spawn_recorder(pump) {
            return Err(SessionError::Other(anyhow::anyhow!("the server is stopping")));
        }
        Ok(run)
    }

    /// The agent of `id` is gone and all its events are stored: a turn that is still open, such
    /// as one whose message arrived while the process was ending, will get no end of its own.
    fn end_open_turn(&self, id: &str) -> anyhow::Result<()> {
        let open = self
            .store
            .session(id)?
            .is_some_and(|s| matches!(s.status, SessionStatus::Running | SessionStatus::WaitingForApproval));
        if open {
            self.record(id, &AgentEvent::Error { message: "the agent exited before it finished the turn".into() })?;
            self.record(id, &AgentEvent::TurnEnded { outcome: crate::events::TurnOutcome::Failed })?;
        }
        Ok(())
    }

    /// Prompts of `id` that were asked and not answered or withdrawn by a turn end: `(approval id,
    /// tool, input, needs_person)` (FR-S8). `needs_person` is the stored flag of the request, so a
    /// rejoined adapter keeps the safety net for a tool the CLI marked as needing a person.
    fn pending_approvals(&self, id: &str) -> anyhow::Result<Vec<(String, String, serde_json::Value, bool)>> {
        let events = self.store.current_turn_prompt_events(id)?;
        Ok(pending_approvals_of(events))
    }

    /// Whether approval `approval_id` of session `id` waits for an answer (FR-S14c checks it before
    /// a Slack message offers it and before a Slack button answers it).
    pub fn approval_pending(&self, id: &str, approval_id: &str) -> anyhow::Result<bool> {
        Ok(self.pending_approvals(id)?.iter().any(|(a, _, _, _)| a == approval_id))
    }

    /// Whether the agent of `id` offers no way to allow `approval_id` only once (FR-A5).
    pub fn no_allow_once(&self, id: &str, approval_id: &str) -> anyhow::Result<bool> {
        let events = self.store.current_turn_prompt_events(id)?;
        Ok(events.iter().rev().find_map(|event| match event {
            AgentEvent::ApprovalRequested { approval_id: a, no_allow_once, .. } if a == approval_id => Some(*no_allow_once),
            _ => None,
        }) == Some(true))
    }

    /// Questions of `id` that were asked and not answered, skipped or withdrawn by a turn end:
    /// `(question id, questions)`, oldest first (FR-A5).
    pub fn pending_questions(&self, id: &str) -> anyhow::Result<Vec<(String, Vec<Question>)>> {
        let mut pending: Vec<(String, Vec<Question>)> = Vec::new();
        for event in self.store.current_turn_prompt_events(id)? {
            match event {
                AgentEvent::QuestionAsked { question_id, questions } => pending.push((question_id, questions)),
                AgentEvent::QuestionAnswered { question_id, .. } | AgentEvent::PromptWithdrawn { prompt_id: question_id } => {
                    pending.retain(|(p, _)| *p != question_id)
                }
                AgentEvent::TurnEnded { .. } => pending.clear(),
                _ => {}
            }
        }
        Ok(pending)
    }

    fn touch(&self, id: &str) {
        self.last_active.lock().unwrap().insert(id.to_string(), Instant::now());
    }

    /// A client is viewing `id`: keep its agent alive for `ttl` (FR-S6).
    pub fn lease(&self, id: &str, ttl: Duration) -> Result<(), SessionError> {
        self.store.session(id)?.ok_or_else(|| SessionError::NotFound(id.into()))?;
        self.leases.lock().unwrap().insert(id.to_string(), Instant::now() + ttl);
        Ok(())
    }

    /// Release agents that have been quiet for `idle`, are not mid-turn and are not leased
    /// (FR-S6). Their next message resumes them natively. Returns the released session ids.
    pub async fn reap_idle(self: &Arc<Self>, idle: Duration) -> Vec<String> {
        let now = Instant::now();
        let candidates: Vec<String> = self.live.lock().await.keys().cloned().collect();
        let mut released = Vec::new();
        for id in candidates {
            let leased = self.leases.lock().unwrap().get(&id).is_some_and(|until| *until > now);
            let quiet = self
                .last_active
                .lock()
                .unwrap()
                .get(&id)
                .is_none_or(|at| now.duration_since(*at) >= idle);
            let busy = matches!(
                self.store.session(&id).ok().flatten().map(|s| s.status),
                Some(SessionStatus::Running | SessionStatus::WaitingForApproval)
            );
            if leased || !quiet || busy {
                continue;
            }
            if let Err(e) = self.release(&id).await {
                tracing::warn!(session = %id, "idle release failed: {e:#}");
                continue;
            }
            released.push(id);
        }
        self.leases.lock().unwrap().retain(|_, until| *until > now);
        released
    }

    /// FR-S5: fork `id` after its completed turn `turn_seq` (the last one when `None`).
    pub fn fork(
        &self,
        id: &str,
        turn_seq: Option<i64>,
        title: Option<&str>,
    ) -> Result<SessionRecord, crate::fork::ForkError> {
        let parent = self.store.session(id)?;
        let rec = self.store.fork_session(id, turn_seq, title)?;
        // The agent's own fork first, the conversation copy as the fallback (FR-S5, #78).
        if let (Some(parent), Some(origin)) = (parent, self.store.fork_origin(&rec.id)?) {
            let mode = self.adapters.get(&parent.agent).map(|a| a.native_fork());
            let events = self.store.events_after(id, 0)?;
            let turns = crate::fork::completed_turns(&events);
            if let (Some(mode), Some(ordinal)) = (mode, turns.iter().position(|s| *s == origin.turn_seq)) {
                let trailing = events
                    .iter()
                    .any(|e| e.seq > origin.turn_seq && matches!(e.event, AgentEvent::UserMessage { .. }));
                if let Some(from) = crate::fork::plan_native_fork(
                    mode,
                    parent.native_id.as_deref(),
                    ordinal + 1,
                    turns.len(),
                    trailing,
                ) {
                    self.store.set_native_fork(&rec.id, &from)?;
                }
            }
        }
        let _ = self.push.send(Push::SessionCreated { session: rec.clone() });
        Ok(rec)
    }

    pub async fn send(self: &Arc<Self>, id: &str, text: &str) -> Result<(), SessionError> {
        self.touch(id);
        let mut live = self.ensure_live(id).await?;
        let hooks: Vec<MessageHook> = self.message_hooks.lock().unwrap().clone();
        // A fork's copied conversation goes first, once (FR-S5).
        let mut notes: Vec<String> = self.store.take_fork_seed(id)?.into_iter().collect();
        notes.extend(hooks.iter().filter_map(|h| h(id)));
        let mut records: Vec<AgentEvent> =
            notes.iter().map(|note| AgentEvent::SystemNotice { text: note.clone() }).collect();
        records.push(AgentEvent::UserMessage { text: text.to_string() });
        for mut event in records {
            // A run that ended since takes nothing: the event goes to the run that replaces it.
            loop {
                let sent = live.events.send(event).await;
                let Err(mpsc::error::SendError(back)) = sent else { break };
                event = back;
                live = self.ensure_live(id).await?;
            }
        }
        // The agent sees the notes first, then the user's words; the store keeps them apart.
        let agent_text = if notes.is_empty() {
            text.to_string()
        } else {
            format!("{}\n\n{text}", notes.join("\n\n"))
        };
        live.run.lock().await.send(&agent_text).await?;
        Ok(())
    }

    /// Hand `text` to the turn `id` is running now (FR-T3 mid-turn delivery, #997), through
    /// [`AgentRun::steer`](crate::agents::AgentRun::steer). `Ok(None)` when the session has no
    /// running agent or its harness takes no input mid-turn. Nothing is recorded here: the
    /// harness emits the message as a `UserMessage` when it takes it in.
    pub async fn steer(
        &self,
        id: &str,
        text: &str,
    ) -> Result<Option<tokio::sync::oneshot::Receiver<bool>>, SessionError> {
        let live = self.live.lock().await.get(id).cloned();
        let Some(live) = live else { return Ok(None) };
        let rx = live.run.lock().await.steer(text).await?;
        Ok(rx)
    }

    /// A message the user typed: [`Sessions::send`], then the user-message hooks (mentions,
    /// FR-T6). The HTTP API's `POST /sessions/{id}/messages` comes here.
    pub async fn send_from_user(self: &Arc<Self>, id: &str, text: &str) -> Result<(), SessionError> {
        self.send(id, text).await?;
        let hooks: Vec<UserMessageHook> = self.user_message_hooks.lock().unwrap().clone();
        for hook in hooks {
            hook(id.to_string(), text.to_string()).await;
        }
        Ok(())
    }

    /// A person's answer to an approval (the approvals API or a channel): recorded with
    /// `by_person`, so it counts toward the approval wait (FR-U7a).
    pub async fn answer(
        self: &Arc<Self>,
        id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), SessionError> {
        self.answer_as(id, approval_id, decision, true).await
    }

    /// Ember's own answer (approve-all, `edits` mode): recorded without `by_person` (FR-U7a).
    async fn answer_auto(
        self: &Arc<Self>,
        id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), SessionError> {
        self.answer_as(id, approval_id, decision, false).await
    }

    async fn answer_as(
        self: &Arc<Self>,
        id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
        by_person: bool,
    ) -> Result<(), SessionError> {
        if approval_id.starts_with(HELD_APPROVAL_PREFIX) {
            return self.answer_held(id, approval_id, decision, by_person);
        }
        // Before anything is recorded, so the request keeps waiting for another answer.
        if decision == ApprovalDecision::AllowOnce && self.no_allow_once(id, approval_id)? {
            return Err(SessionError::NoAllowOnce);
        }
        let live = self.live.lock().await.get(id).cloned().ok_or_else(|| {
            SessionError::Other(anyhow::anyhow!("session {id} has no running agent"))
        })?;
        live.events
            .send(AgentEvent::ApprovalResolved { approval_id: approval_id.to_string(), decision, by_person })
            .await
            .map_err(|_| anyhow::anyhow!("agent for session {id} has exited"))?;
        live.run.lock().await.answer(approval_id, decision).await?;
        Ok(())
    }

    /// Raise an approval Ember itself waits for (the MCP gateway's ask, FR-S14): recorded as
    /// [`AgentEvent::ApprovalRequested`] with id [`HELD_APPROVAL_PREFIX`]`<key>` and `needs_person`
    /// (approve-everything never answers it), and answered through [`Sessions::answer`] like the
    /// agents' own requests. It is recorded directly, not through the agent's event channel, so the
    /// automatic modes of the event pump never see it, and its request, answer and withdrawal are
    /// stored in the order they happen. A key already held is refused. `ends` says whether the end of
    /// the session's agent run withdraws it as well.
    pub fn hold_approval(
        self: &Arc<Self>,
        id: &str,
        key: &str,
        tool: String,
        input: serde_json::Value,
        ends: HoldEnds,
    ) -> Result<HeldPrompt, HoldError> {
        self.store.session(id)?.ok_or_else(|| HoldError::NoSession(id.into()))?;
        let approval_id = format!("{HELD_APPROVAL_PREFIX}{key}");
        let (tx, rx) = oneshot::channel();
        {
            let mut held = self.held.lock().unwrap();
            if held.contains_key(&approval_id) {
                return Err(HoldError::Taken(approval_id));
            }
            held.insert(approval_id.clone(), HeldApproval { session: id.to_string(), answer: tx, ends });
        }
        let prompt = HeldPrompt { sessions: self.clone(), session: id.to_string(), approval_id: approval_id.clone(), answer: rx };
        let event = AgentEvent::ApprovalRequested { approval_id, tool, input, needs_person: true, no_allow_once: false };
        // On failure the prompt is dropped, which takes the entry out again.
        self.record(id, &event)?;
        Ok(prompt)
    }

    /// Withdraw the held approval `approval_id` of session `id` (the agent cancelled the call, the
    /// waiter went away or the run ended). Whoever waits gets `None`. Returns whether it was held.
    pub fn withdraw_held(&self, id: &str, approval_id: &str) -> bool {
        let removed = {
            let mut held = self.held.lock().unwrap();
            match held.get(approval_id) {
                Some(h) if h.session == id => held.remove(approval_id),
                _ => None,
            }
        };
        if removed.is_none() {
            return false;
        }
        let event = AgentEvent::PromptWithdrawn { prompt_id: approval_id.to_string() };
        if let Err(e) = self.record(id, &event) {
            tracing::warn!(session = %id, "recording a withdrawn held approval failed: {e:#}");
        }
        true
    }

    /// [`Sessions::answer`] for a held approval. One that is no longer held (its waiter went with a
    /// server restart) is withdrawn from the session and refused.
    fn answer_held(
        &self,
        id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
        by_person: bool,
    ) -> Result<(), SessionError> {
        let held = {
            let mut held = self.held.lock().unwrap();
            match held.get(approval_id) {
                Some(h) if h.session == id => held.remove(approval_id),
                _ => None,
            }
        };
        let Some(held) = held else {
            if self.pending_approvals(id)?.iter().any(|(a, _, _, _)| a == approval_id) {
                self.record(id, &AgentEvent::PromptWithdrawn { prompt_id: approval_id.to_string() })?;
            }
            return Err(SessionError::Other(anyhow::anyhow!("approval {approval_id} is no longer waiting")));
        };
        let decision = match decision {
            ApprovalDecision::AllowAlways => ApprovalDecision::AllowOnce,
            other => other,
        };
        self.record(id, &AgentEvent::ApprovalResolved { approval_id: approval_id.to_string(), decision, by_person })?;
        // The waiter may have gone just now; its drop finds nothing held and records nothing.
        let _ = held.answer.send(decision);
        Ok(())
    }

    /// Answer a pending question (FR-A5). Checked against the stored question, recorded as
    /// [`AgentEvent::QuestionAnswered`] (values of a `secret` question as `***`), then sent to
    /// the agent with the real values.
    pub async fn answer_question(
        self: &Arc<Self>,
        id: &str,
        question_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), QuestionError> {
        self.resolve_question(id, question_id, Some(answers)).await
    }

    /// [`Sessions::answer_question`] or [`Sessions::decline_question`] as the body of a question
    /// route chooses; `"answered"` or `"declined"` is the `status` the routes answer with. The body
    /// is checked before the session is looked at.
    pub async fn resolve_question_body(
        self: &Arc<Self>,
        id: &str,
        question_id: &str,
        body: QuestionAnswerBody,
    ) -> Result<&'static str, QuestionError> {
        match body.choice()? {
            QuestionChoice::Answer(answers) => {
                self.answer_question(id, question_id, answers).await?;
                Ok("answered")
            }
            QuestionChoice::Decline => {
                self.decline_question(id, question_id).await?;
                Ok("declined")
            }
        }
    }

    /// Skip a pending question: the agent is told that the person did not answer (FR-A5). An
    /// explicit choice, recorded as [`AgentEvent::QuestionAnswered`] with no answers.
    pub async fn decline_question(self: &Arc<Self>, id: &str, question_id: &str) -> Result<(), QuestionError> {
        self.resolve_question(id, question_id, None).await
    }

    async fn resolve_question(
        self: &Arc<Self>,
        id: &str,
        question_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), QuestionError> {
        self.store.session(id)?.ok_or_else(|| QuestionError::NoSession(id.into()))?;
        let questions = self
            .pending_questions(id)?
            .into_iter()
            .find(|(q, _)| q == question_id)
            .map(|(_, questions)| questions)
            .ok_or_else(|| QuestionError::NotPending(question_id.into()))?;
        if let Some(answers) = &answers {
            validate_question_answers(&questions, answers)?;
        }
        let live = self
            .live
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| QuestionError::NoAgent(id.into()))?;
        // (a) Take the key: a second answer to the same question is refused while this one is in
        // flight. (b) The agent is asked first. (c) Only an answer it accepted is recorded.
        // (d) Any failure releases the key, so a retry or a decline can follow; the key is also
        // released when the question is recorded as answered or withdrawn (see `release_questions`).
        let key = (id.to_string(), question_id.to_string());
        if !self.questions_taken.lock().unwrap().insert(key.clone()) {
            return Err(QuestionError::NotPending(question_id.into()));
        }
        let stored = answers.as_deref().map(|a| redact_secret_answers(&questions, a)).unwrap_or_default();
        let sent = {
            let mut run = live.run.lock().await;
            match &answers {
                Some(answers) => run.answer_question(question_id, answers).await,
                None => run.decline_question(question_id).await,
            }
        };
        if let Err(e) = sent {
            self.questions_taken.lock().unwrap().remove(&key);
            return Err(e.into());
        }
        if live
            .events
            .send(AgentEvent::QuestionAnswered { question_id: question_id.to_string(), answers: stored })
            .await
            .is_err()
        {
            self.questions_taken.lock().unwrap().remove(&key);
            return Err(QuestionError::Other(anyhow::anyhow!("agent for session {id} has exited")));
        }
        Ok(())
    }

    /// Release the double-answer keys of `session_id`: all of them when `question_id` is `None`,
    /// else that question's.
    fn release_questions(&self, session_id: &str, question_id: Option<&str>) {
        self.questions_taken
            .lock()
            .unwrap()
            .retain(|(s, q)| s != session_id || question_id.is_some_and(|only| only != q));
    }

    /// Number of questions held by the double-answer guard (tests: the set must not grow).
    #[doc(hidden)]
    pub fn questions_taken_len(&self) -> usize {
        self.questions_taken.lock().unwrap().len()
    }

    /// Whether `id` is in approve-everything mode (FR-A5).
    pub fn approve_all(&self, id: &str) -> bool {
        self.approve_all.lock().unwrap().contains(id)
    }

    /// Tell the session's screens that approve-everything mode changed, and record the notice.
    fn publish_approve_all(&self, id: &str, enabled: bool) -> anyhow::Result<()> {
        let _ = self.push.send(Push::ApproveAll { session_id: id.to_string(), enabled });
        let message = if enabled {
            "Approve everything is on: tool requests in this session are allowed without asking."
        } else {
            "Approve everything is off: tool requests ask again."
        };
        self.record(id, &AgentEvent::Notice { message: message.into() })
    }

    /// Switch approve-everything mode for `id` (FR-A5). Switching it on also allows every approval
    /// the running turn is waiting on; later requests are allowed as they arrive (see the event
    /// pump). It works for every agent kind because it only answers through [`Sessions::answer_auto`].
    pub async fn set_approve_all(self: &Arc<Self>, id: &str, enabled: bool) -> Result<(), SessionError> {
        self.store.session(id)?.ok_or_else(|| SessionError::NotFound(id.into()))?;
        let changed = {
            let mut set = self.approve_all.lock().unwrap();
            if enabled { set.insert(id.to_string()) } else { set.remove(id) }
        };
        if !changed {
            return Ok(());
        }
        self.publish_approve_all(id, enabled)?;
        if enabled {
            let mut pending: Vec<(String, Option<&'static str>)> = Vec::new();
            for event in self.store.current_turn_prompt_events(id)? {
                match event {
                    AgentEvent::ApprovalRequested { approval_id, tool, needs_person, no_allow_once, .. } => {
                        // A question is never answered by the mode (FR-A5, one policy table).
                        let policy = approval_policy(&tool, needs_person);
                        if policy.auto_in_approve_all && !no_allow_once {
                            pending.push((approval_id, policy.auto_notice));
                        }
                    }
                    AgentEvent::ApprovalResolved { approval_id, .. }
                    | AgentEvent::PromptWithdrawn { prompt_id: approval_id } => {
                        pending.retain(|(p, _)| *p != approval_id)
                    }
                    AgentEvent::TurnEnded { .. } => pending.clear(),
                    _ => {}
                }
            }
            for (approval_id, notice) in pending {
                if let Some(message) = notice {
                    self.record(id, &AgentEvent::Notice { message: message.into() })?;
                }
                if let Err(e) = self.answer_auto(id, &approval_id, ApprovalDecision::AllowOnce).await {
                    tracing::warn!(session = %id, "approve-all of pending {approval_id} failed: {e}");
                }
            }
        }
        Ok(())
    }

    pub async fn interrupt(self: &Arc<Self>, id: &str) -> Result<(), SessionError> {
        if let Some(live) = self.live.lock().await.get(id).cloned() {
            live.run.lock().await.interrupt().await?;
        }
        Ok(())
    }

    /// Stop an agent process (idle release, FR-S6). Its native state stays for resume.
    /// The run-end hooks run once the agent is down, still under the `live` lock, so they
    /// never touch a run started after this one (FR-T2a).
    pub async fn release(self: &Arc<Self>, id: &str) -> Result<(), SessionError> {
        let mut live = self.live.lock().await;
        // FR-P8: stopped on purpose, so the next server start does not relaunch it.
        if let Err(e) = self.store.clear_agent_live(id) {
            tracing::warn!(session = %id, "could not clear the live agent: {e:#}");
        }
        if let Some(run) = live.remove(id) {
            let stopped = run.run.lock().await.shutdown().await;
            self.run_ended(id);
            stopped?;
        }
        Ok(())
    }

    /// Server startup (FR-S8), the one place that holds the order: first the sessions whose
    /// agent outlived the previous server are rejoined, or their drain is started, and only
    /// then are the sessions that were mid-turn and have no surviving agent marked idle. The
    /// other order (reset first) hides every interrupted turn from the drain, which only looks
    /// at mid-turn sessions, and shows a rejoined session as idle while its turn runs.
    ///
    /// The rejoins are awaited (they are fast). Each drain runs as a background task and this
    /// function returns without waiting for it, so the listeners that start after it are not
    /// held back for the length of an agent's turn. A rejoined session keeps its status. A
    /// draining session keeps its stored status while the drain runs, which is true, ends as
    /// [`Sessions::drain_turn`] leaves it, and is guarded until then
    /// ([`Sessions::is_draining`]). Every other mid-turn session is marked idle, so its next
    /// message resumes it natively: no live shim, a rejoin that failed, or an adapter that
    /// neither rejoins nor drains. With `rt = None` (shims off) no agent survived, so all of
    /// them are marked idle.
    ///
    /// Call it inside the runtime, after the start hooks are installed (a rejoin goes through
    /// `ensure_live`) and before anything reads a session status: listeners, the A2A flush,
    /// the scheduler.
    pub async fn recover_after_restart(
        self: &Arc<Self>,
        rt: Option<&crate::agents::proc::ShimRuntime>,
    ) -> anyhow::Result<Recovery> {
        let (mut rejoined, mut draining) = (Vec::new(), Vec::new());
        if let Some(rt) = rt {
            let (rejoinable, drainable) = self.surviving_agents(rt).await;
            for (id, adapter) in drainable {
                let (this, rt, session) = (self.clone(), rt.clone(), id.clone());
                self.spawn_recorder(async move { this.drain_one(&rt, &session, adapter).await });
                draining.push(id);
            }
            rejoined = self.rejoin_all(rejoinable).await;
        }
        let mut keep = rejoined.clone();
        keep.extend(draining.iter().cloned());
        // FR-P8: read before the reset below changes the statuses it orders by.
        let relaunching: Vec<String> =
            self.store.live_agent_sessions()?.into_iter().filter(|id| !keep.contains(id)).collect();
        // A turn cut off by the stop is stored as interrupted and is not sent again on its own
        // (FR-P8); the session is then idle, as FR-S8 leaves it.
        let cut: Vec<String> =
            self.store.mid_turn_sessions()?.into_iter().filter(|id| !keep.contains(id)).collect();
        for id in &cut {
            if let Err(e) = self.record(id, &AgentEvent::TurnEnded { outcome: crate::events::TurnOutcome::Interrupted }) {
                tracing::warn!(session = %id, "could not store the interrupted turn: {e:#}");
            }
        }
        self.store.mark_idle(&cut)?;
        let reset = cut.len() + self.store.reset_live_statuses_except(&keep)?;
        if !rejoined.is_empty() {
            tracing::info!("rejoined {} running session(s) from the previous server", rejoined.len());
        }
        if !draining.is_empty() {
            tracing::info!(
                "draining the interrupted turn of {} session(s) from the previous server in the background",
                draining.len()
            );
        }
        if reset > 0 {
            tracing::info!("{reset} session(s) were mid-turn at shutdown; marked idle for resume");
        }
        if !relaunching.is_empty() {
            tracing::info!(
                "relaunching {} agent(s) that were live when the previous server stopped, {RELAUNCH_AT_ONCE} at a time",
                relaunching.len()
            );
            let (this, ids) = (self.clone(), relaunching.clone());
            tokio::spawn(async move { this.relaunch(ids).await });
        }
        Ok(Recovery { rejoined, draining, reset, relaunching })
    }

    /// FR-P8: start the agents of `ids` again with their harness and native resume id, at most
    /// [`RELAUNCH_AT_ONCE`] at a time and in the given order (mid-turn sessions first, as
    /// [`Store::live_agent_sessions`] orders them). Each one that starts stores
    /// [`AgentEvent::Resumed`]. A session whose computer does not answer yet is tried again until
    /// it does: the server is often up before the other computers. Returns the sessions that
    /// started, once none waits for its computer any more.
    pub async fn relaunch(self: &Arc<Self>, ids: Vec<String>) -> Vec<String> {
        let (mut started, mut waiting) = self.relaunch_once(ids).await;
        let mut wait = RELAUNCH_RETRY_FIRST;
        while !waiting.is_empty() {
            tracing::info!("{} agent(s) wait for their computer; next try in {} s", waiting.len(), wait.as_secs());
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RELAUNCH_RETRY_MAX);
            for (computer, ids) in std::mem::take(&mut waiting) {
                let mut ids = self.still_to_relaunch(ids).await;
                if ids.is_empty() {
                    continue;
                }
                // One session finds out whether the computer answers; the rest follow it then.
                let rest = ids.split_off(1);
                let (up, absent) = self.relaunch_once(ids).await;
                started.extend(up);
                if absent.is_empty() {
                    let (up, absent) = self.relaunch_once(rest).await;
                    started.extend(up);
                    for (computer, ids) in absent {
                        waiting.entry(computer).or_default().extend(ids);
                    }
                } else {
                    let ids = absent.into_values().flatten().chain(rest);
                    waiting.entry(computer).or_default().extend(ids);
                }
            }
        }
        started
    }

    /// One start of each of `ids`: the sessions that started, and by computer name those whose
    /// computer does not answer.
    async fn relaunch_once(self: &Arc<Self>, ids: Vec<String>) -> (Vec<String>, BTreeMap<String, Vec<String>>) {
        use crate::computers::mount::MountError;
        use futures::StreamExt;
        let results: Vec<(String, Result<LiveRun, SessionError>)> = futures::stream::iter(ids)
            .map(|id| {
                let this = self.clone();
                async move {
                    let run = this.ensure_live(&id).await;
                    if run.is_ok() {
                        if let Err(e) = this.record(&id, &AgentEvent::Resumed {}) {
                            tracing::warn!(session = %id, "could not store the resume: {e:#}");
                        }
                    }
                    (id, run)
                }
            })
            .buffered(RELAUNCH_AT_ONCE)
            .collect()
            .await;
        let (mut started, mut absent) = (Vec::new(), BTreeMap::<String, Vec<String>>::new());
        for (id, run) in results {
            let e = match run {
                Ok(_) => {
                    started.push(id);
                    continue;
                }
                Err(e) => e,
            };
            let computer = match &e {
                SessionError::Other(e) => match e.downcast_ref::<MountError>() {
                    Some(MountError::Unreachable { computer, .. }) => Some(computer.clone()),
                    _ => None,
                },
                _ => None,
            };
            match computer {
                Some(computer) => absent.entry(computer).or_default().push(id),
                None => tracing::warn!(session = %id, "could not relaunch its agent: {e:#}"),
            }
        }
        (started, absent)
    }

    /// Those of `ids` that still wait for their relaunch: not started by a message meanwhile, not
    /// stopped on purpose and not deleted.
    async fn still_to_relaunch(&self, ids: Vec<String>) -> Vec<String> {
        let noted = match self.store.live_agent_sessions() {
            Ok(noted) => noted,
            Err(e) => {
                tracing::warn!("could not read the live agents: {e:#}");
                return ids;
            }
        };
        let live = self.live.lock().await;
        ids.into_iter().filter(|id| noted.contains(id) && !live.contains_key(id)).collect()
    }

    /// Whether the interrupted turn of `id` is still being drained after a server restart
    /// (FR-S8). While it is, a message to the session is refused with [`SessionError::Busy`].
    pub fn is_draining(&self, id: &str) -> bool {
        self.draining.lock().unwrap().contains(id)
    }

    /// Rejoin the sessions whose agent outlived the previous server (FR-S8).
    /// Agents that can be rejoined as they run are attached from their stored output offset, so
    /// the rest of an interrupted turn arrives; for the others a turn in flight is drained, the
    /// old agent is stopped and the session resumes natively on its next message. Returns the
    /// rejoined session ids, after every drain has ended.
    ///
    /// The server start calls [`Sessions::recover_after_restart`], which runs the drains in the
    /// background and settles the statuses; this is the same work, awaited.
    pub async fn rejoin_shims(self: &Arc<Self>, rt: &crate::agents::proc::ShimRuntime) -> Vec<String> {
        let (rejoinable, drainable) = self.surviving_agents(rt).await;
        // All sessions at once: an update with many running sessions must not attach them one
        // after the other.
        let drains =
            futures::future::join_all(drainable.into_iter().map(|(id, adapter)| async move {
                self.drain_one(rt, &id, adapter).await
            }));
        let (rejoined, _) = futures::future::join(self.rejoin_all(rejoinable), drains).await;
        rejoined
    }

    /// The sessions with a live shim (FR-S8): those whose agent can be rejoined as it runs, and
    /// those that were mid-turn and whose agent's output can be drained. A session of the
    /// second list is marked as draining here, before anything else can start an agent for it;
    /// [`Sessions::drain_one`] removes the mark. A live shim that is neither is left: its agent
    /// is stopped when the session starts again.
    async fn surviving_agents(
        &self,
        rt: &crate::agents::proc::ShimRuntime,
    ) -> (Vec<String>, Vec<(String, Arc<dyn AgentAdapter>)>) {
        let ids = match crate::agents::proc::live_shim_sessions(rt).await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!("could not scan session shims: {e:#}");
                return (Vec::new(), Vec::new());
            }
        };
        let (mut rejoinable, mut drainable) = (Vec::new(), Vec::new());
        for id in ids {
            let Some(rec) = self.store.session(&id).ok().flatten() else { continue };
            let Some(adapter) = self.adapters.get(&rec.agent).cloned() else { continue };
            if adapter.rejoins_shim() {
                rejoinable.push(id);
            } else if adapter.drains_shim()
                && matches!(rec.status, SessionStatus::Running | SessionStatus::WaitingForApproval)
                // A second drain of the same session is never started.
                && self.draining.lock().unwrap().insert(id.clone())
            {
                drainable.push((id, adapter));
            }
        }
        (rejoinable, drainable)
    }

    /// Attach the agents of `ids`, all at once. Returns the sessions that were rejoined.
    async fn rejoin_all(self: &Arc<Self>, ids: Vec<String>) -> Vec<String> {
        let results = futures::future::join_all(ids.into_iter().map(|id| async move {
            match self.ensure_live(&id).await {
                Ok(_) => Some(id),
                Err(e) => {
                    tracing::warn!(session = %id, "could not rejoin its agent: {e}");
                    None
                }
            }
        }))
        .await;
        results.into_iter().flatten().collect()
    }

    /// Drain the interrupted turn of one session marked by [`Sessions::surviving_agents`]: the
    /// turn is read back from the surviving agent, which is then stopped; the session resumes
    /// natively on its next message. A drain that fails ends the turn as failed (so whoever
    /// waits for the turn end is told), or marks the session idle if even that cannot be
    /// stored. The draining mark is removed last, when the status is settled.
    async fn drain_one(
        self: &Arc<Self>,
        rt: &crate::agents::proc::ShimRuntime,
        id: &str,
        adapter: Arc<dyn AgentAdapter>,
    ) {
        if let Err(e) = self.drain_turn(rt, id, adapter.as_ref()).await {
            tracing::warn!(session = %id, "could not drain the surviving turn: {e:#}");
            let ended = self
                .record(id, &AgentEvent::Error { message: "the turn interrupted by the server restart could not be read back".into() })
                .and_then(|_| self.record(id, &AgentEvent::TurnEnded { outcome: crate::events::TurnOutcome::Failed }));
            if let Err(e) = ended {
                tracing::warn!(session = %id, "could not end the undrained turn, marking the session idle: {e:#}");
                let _ = self.store.reset_live_status(id);
            }
        }
        // The surviving agent is stopped; still marked as draining, so no new run has started.
        self.run_ended(id);
        self.draining.lock().unwrap().remove(id);
    }

    /// FR-S8: store what a surviving agent wrote while no server was attached, then stop it.
    async fn drain_turn(
        self: &Arc<Self>,
        rt: &crate::agents::proc::ShimRuntime,
        id: &str,
        adapter: &dyn AgentAdapter,
    ) -> anyhow::Result<()> {
        let max = Duration::from_secs(
            std::env::var("EMBER_SHIM_DRAIN_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(600),
        );
        let lines = crate::agents::proc::drain_surviving_lines(rt, id, max, |l| adapter.drain_turn_end(l)).await?;
        // The adapter sees the tool calls stored for the turn in flight, so a call announced
        // before the server died is not stored a second time (#310). Only an adapter that
        // compares them is given them, and only those rows are read.
        let stored: Vec<AgentEvent> =
            if adapter.drain_reads_stored() { self.store.open_turn_tool_events(id)? } else { Vec::new() };
        for event in adapter.translate_drained_after(&lines, &stored) {
            self.record(id, &event)?;
        }
        // A turn that did not finish cannot continue: end it, so the session is not stuck running.
        let status = self.store.session(id)?.map(|s| s.status);
        if matches!(status, Some(SessionStatus::Running | SessionStatus::WaitingForApproval)) {
            self.record(
                id,
                &AgentEvent::Error { message: "the agent was stopped while the server restarted".into() },
            )?;
            self.record(id, &AgentEvent::TurnEnded { outcome: crate::events::TurnOutcome::Failed })?;
        }
        Ok(())
    }

    pub async fn is_live(&self, id: &str) -> bool {
        self.live.lock().await.contains_key(id)
    }
}

/// What [`Sessions::recover_after_restart`] did at the server start (FR-S8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Sessions whose running agent was rejoined; they keep their status.
    pub rejoined: Vec<String>,
    /// Sessions whose interrupted turn is being read back from the surviving agent in the
    /// background; each ends its turn when its drain ends ([`Sessions::is_draining`]).
    pub draining: Vec<String>,
    /// How many mid-turn sessions had no surviving agent and were marked idle.
    pub reset: usize,
    /// FR-P8: sessions whose agent was live when the previous server stopped and did not
    /// survive, in relaunch order; [`Sessions::relaunch`] starts them in the background.
    pub relaunching: Vec<String>,
}

/// FR-P8: how many agents start at once when a server start relaunches them.
pub const RELAUNCH_AT_ONCE: usize = 4;

/// FR-P8: the wait before a session whose computer did not answer is tried again; it doubles up
/// to [`RELAUNCH_RETRY_MAX`].
pub const RELAUNCH_RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(5);
/// FR-P8: the longest wait between two tries.
pub const RELAUNCH_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// The approvals still pending in `events` (oldest first): asked, not resolved, and not withdrawn
/// by a turn end. `needs_person` is the stored flag, so it survives a server restart (FR-S8, FR-A5).
fn pending_approvals_of(events: Vec<AgentEvent>) -> Vec<(String, String, serde_json::Value, bool)> {
    let mut pending: Vec<(String, String, serde_json::Value, bool)> = Vec::new();
    for event in events {
        match event {
            AgentEvent::ApprovalRequested { approval_id, tool, input, needs_person, .. } => {
                pending.push((approval_id, tool, input, needs_person))
            }
            AgentEvent::ApprovalResolved { approval_id, .. } | AgentEvent::PromptWithdrawn { prompt_id: approval_id } => {
                pending.retain(|(p, _, _, _)| *p != approval_id)
            }
            AgentEvent::TurnEnded { .. } => pending.clear(),
            _ => {}
        }
    }
    pending
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use crate::events::TurnOutcome;

    fn asked(id: &str, tool: &str, needs_person: bool) -> AgentEvent {
        AgentEvent::ApprovalRequested {
            approval_id: id.into(),
            tool: tool.into(),
            input: serde_json::json!({ "k": id }),
            needs_person,
            no_allow_once: false,
        }
    }

    /// Review finding of #675: the rebuilt pending list used to drop the `needs_person` flag, so
    /// after a rejoin an unknown flagged tool lost its safety net and could be remembered.
    #[test]
    fn fr_a5_pending_approvals_keep_the_stored_needs_person_flag() {
        let pending = pending_approvals_of(vec![
            asked("a1", "SomeNewTool", true),
            asked("a2", "Bash", false),
            AgentEvent::ApprovalResolved { approval_id: "a2".into(), decision: ApprovalDecision::AllowOnce, by_person: true },
        ]);
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].0.as_str(), pending[0].1.as_str(), pending[0].3), ("a1", "SomeNewTool", true));
        // Both flags survive side by side, and a turn end withdraws everything.
        let pending = pending_approvals_of(vec![asked("a1", "X", true), asked("a2", "Y", false)]);
        assert_eq!(pending.iter().map(|p| p.3).collect::<Vec<_>>(), vec![true, false]);
        let pending = pending_approvals_of(vec![
            asked("a1", "X", true),
            AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
            asked("a3", "Z", true),
        ]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "a3");
    }

    /// A row stored before the flag existed has no `needs_person` and reads as false.
    #[test]
    fn fr_a5_a_stored_row_without_the_flag_restores_as_false() {
        let old: AgentEvent = serde_json::from_str(
            r#"{"kind":"approval_requested","approval_id":"o1","tool":"Bash","input":{}}"#,
        )
        .unwrap();
        let p = pending_approvals_of(vec![old]);
        assert_eq!(p.len(), 1);
        assert!(!p[0].3);
    }

    /// FR-D1 (#1386): a session whose stored agent kind is unknown loads with that name and
    /// cannot be started: sending fails with `UnknownAgent` and no run is made.
    #[tokio::test]
    async fn fr_d1_session_with_unknown_agent_loads_and_cannot_start() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let rec = store.create_session("p", AgentKind::Scripted, "/tmp", None, "t").unwrap();
        store
            .conn()
            .execute("UPDATE sessions SET agent = 'no such/agent' WHERE id = ?1", [&rec.id])
            .unwrap();
        let loaded = store.session(&rec.id).unwrap().unwrap();
        assert!(loaded.agent.is_unknown());
        assert_eq!(loaded.agent.as_str(), "no such/agent");
        let json = serde_json::to_value(&loaded).unwrap();
        assert_eq!(json["agent"], "no such/agent");
        assert_eq!(json["agent_unknown"], true);

        let s = Sessions::new(store, vec![Arc::new(crate::agents::scripted::ScriptedAdapter) as Arc<dyn AgentAdapter>]);
        let err = s.send(&rec.id, "hi").await.unwrap_err();
        assert!(matches!(err, SessionError::UnknownAgent(name) if name == "no such/agent"), "{err:?}");
        assert!(s.live.lock().await.get(&rec.id).is_none());
    }

    /// FR-A5 (#683): a failed `store.append` in `Sessions::record` still releases the question's
    /// double-answer key, so it does not stay held until the turn ends.
    #[test]
    fn fr_a5_a_failed_store_append_in_record_releases_the_question_key() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = Sessions::new(store, Vec::new());
        s.questions_taken.lock().unwrap().insert(("no-such-session".into(), "q1".into()));
        s.questions_taken.lock().unwrap().insert(("no-such-session".into(), "q2".into()));
        assert_eq!(s.questions_taken_len(), 2);

        let err = s
            .record_event("no-such-session", &AgentEvent::QuestionAnswered { question_id: "q1".into(), answers: vec![] })
            .unwrap_err();
        assert!(!err.to_string().is_empty());
        assert_eq!(s.questions_taken_len(), 1, "q1 key was released even though store.append failed");

        let _ = s.record_event("no-such-session", &AgentEvent::PromptWithdrawn { prompt_id: "q2".into() }).unwrap_err();
        assert_eq!(s.questions_taken_len(), 0, "q2 key was released even though store.append failed");
    }
}
