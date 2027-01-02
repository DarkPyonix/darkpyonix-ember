//! HTTP API and push channel for clients (SPEC §L via FR-S*, PR-1).
//!
//! All routes live under `/api`. The push channel is a WebSocket at `/api/push`; on connect
//! a client sends nothing and receives every [`Push`] from then on. To catch up after a gap, it
//! reads `/sessions/{id}/events?after=<seq>` and then relies on the stream.
//!
//! "Open IDE" launch targets (`FR-L7`) are in [`ide`], with their own router merged in
//! `main.rs`, since they need the IDE configuration as well as the sessions.
//!
//! Projects, session metadata, search and export (FR-L4, FR-L9, FR-S4, FR-S5):
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/projects` | → `[Project]` (`{name, created_at, computers, repository, default_branch, member_defaults, character_style, archived}`) |
//! | POST   | `/api/projects` | `{name}` → 201 `Project` (200 when it existed) |
//! | GET    | `/api/projects/{name}` | → `Project` |
//! | PATCH  | `/api/projects/{name}` | `{name?, repository?, default_branch?, member_defaults?, character_style?, profile_overrides?, character_overrides?, leader_session?, archived?}` → `Project` (FR-L26); errors `{error, code}` |
//! | DELETE | `/api/projects/{name}` | → 204; 409 `project_not_archived` if not archived, 409 `sessions_running` `{running}` while sessions run, 403 for 기본 프로젝트 (FR-L26) |
//! | PUT    | `/api/projects/{name}/computers/{computer_id}` | → `Project` (assign; idempotent) |
//! | DELETE | `/api/projects/{name}/computers/{computer_id}` | → `Project` (unassign; idempotent) |
//! | PATCH  | `/api/sessions/{id}` | `{title?, pinned?, archived?}` → `SessionRecord` |
//! | GET    | `/api/search?q=&limit=` | → `[SearchHit]` (`{session_id, seq, kind, snippet, title, project, archived}`) |
//! | GET    | `/api/sessions/{id}/export` | → transcript file (JSON, `Content-Disposition: attachment`) |
//! | POST   | `/api/sessions/{id}/questions/{question_id}/answer` | `{answers:[{question_id, values}]}` or `{decline:true}` (exactly one; unknown field 422) → `{status: "answered"\|"declined"}`; 404 unknown session or question not pending, 400 invalid answers or both/neither, 409 no running agent (FR-A5; owner token only) |
//! | PUT    | `/api/sessions/{id}/approve-all` | `{enabled}` → `{approve_all}` (FR-A5; `GET /sessions/{id}` carries `approve_all`; push `approve_all`) |
//! | POST   | `/api/sessions/{id}/fork` | `{turn_seq?, title?}` → 201 new session; 409 without a completed turn |
//!
//! Tokens (FR-U7; cost is always `null`, the response says why in `cost_note`):
//!
//! | Method | Path | Response |
//! | ------ | ---- | -------- |
//! | GET    | `/api/usage/summary?days=7&project=` or `?day=YYYY-MM-DD` | `{from, to, days:[{day, input_tokens, output_tokens, total_tokens, turns, cost_usd, sessions, by_agent:[{agent, ...}], by_session:[{session_id, agent, ...}]}], input_tokens, output_tokens, total_tokens, turns, cost_usd, by_agent, cost_note}` |
//! | GET    | `/api/usage/members?days=7&tz=<IANA zone>` | `{from, to, members:[{session_id, agent, completed, failed, interrupted, total_tokens, reported}]}`: the last `days` local days ending now, every unarchived session that ended a turn there, most completed turns first (FR-L23.2); 400 `{error, code}` with `missing_time_zone` or `unknown_time_zone` |
//! | GET    | `/api/sessions/activity?project=` | `[{session_id, kind, text, at}]` (FR-S17) |
//! | GET    | `/api/sessions/{id}/subagents` | `{session_id, supported, threads:[{task_id, call_id, agent_type, description, status, started_at, updated_at}]}` (FR-S16) |
//! | GET    | `/api/sessions/{id}/context` | `{session_id, supported, reason?, used_tokens?, window_tokens?, model?, items, reported_at?}` (FR-L18.12) |
//! | GET    | `/api/sessions/{id}/usage` | `{session_id, input_tokens, output_tokens, total_tokens, turns, cost_usd, reported, cost_note}`; also `usage` in `GET /sessions/{id}` |
//!
//! (`GET /api/usage` is per account, in `crate::accounts::api`.)
//!
//! Git per project (FR-G4) is in [`git`]: `POST /api/projects/{name}/git/<op>`.
//!
//! A session's pull requests (FR-L18.13) are in [`session_outputs`]: `GET /api/sessions/{id}/outputs`.
//!
//! GitHub card data (FR-G13) is in [`integrations`]: `GET /api/integrations/github`.
//!
//! Project names are path segments: clients percent-encode them. Assignment and metadata
//! changes are pushed (`project_updated`, `session_updated`).

pub mod agents;
pub mod git;
pub mod harnesses;
pub mod ide;
pub mod ide_extensions;
pub mod ide_markets;
pub mod market_vsix;
pub mod integration_cards;
pub mod integrations;
pub mod origin;
pub mod session_outputs;
pub mod tools;
pub mod web;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::http::header;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::agents::AgentKind;
use crate::devices::scope::{Caller, Scope};
use crate::events::ApprovalDecision;
use crate::projects::ProjectError;
use crate::session::{NewSession, Push, QuestionAnswerBody, QuestionError, SessionError, Sessions};
use crate::store::{now_ms, SessionPatch};

pub fn router(sessions: Arc<Sessions>) -> Router {
    Router::new()
        .route("/api/health", get(|| async { Json(json!({ "ok": true })) }))
        .route("/api/whoami", get(crate::devices::scope::whoami))
        .route("/api/agents", get(agents))
        // Settings, defaults, profiles and models (FR-L20, FR-L20c to FR-L20e).
        .merge(agents::routes())
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/{id}", get(get_session).patch(patch_session))
        .route("/api/sessions/{id}/agents", get(list_agents).post(make_agent))
        .route("/api/knowledge-agents", get(list_knowledge_agents))
        .route("/api/sessions/{id}/export", get(export_session))
        .route("/api/sessions/{id}/fork", post(fork_session))
        .route("/api/search", get(search))
        .route("/api/usage/summary", get(usage_summary))
        .route("/api/usage/members", get(usage_members))
        .route("/api/sessions/{id}/subagents", get(subagents))
        .route("/api/sessions/activity", get(activities))
        .route("/api/sessions/{id}/usage", get(session_usage))
        .route("/api/sessions/{id}/context", get(session_context))
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/{name}", get(get_project).patch(patch_project).delete(delete_project))
        .route("/api/projects/{name}/computers/{computer_id}", put(assign).delete(unassign))
        .route("/api/sessions/{id}/events", get(events))
        .route("/api/sessions/{id}/messages", post(send_message))
        .route("/api/sessions/{id}/approvals/{approval_id}", post(answer))
        .route("/api/sessions/{id}/questions/{question_id}/answer", post(answer_question))
        .route("/api/sessions/{id}/approve-all", put(set_approve_all))
        .route("/api/sessions/{id}/interrupt", post(interrupt))
        .route("/api/sessions/{id}/lease", post(lease))
        .route("/api/push", get(push))
        .with_state(sessions)
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<SessionError> for ApiError {
    fn from(e: SessionError) -> Self {
        let code = match &e {
            SessionError::NotFound(_) => StatusCode::NOT_FOUND,
            SessionError::AgentUnavailable(_) => StatusCode::BAD_REQUEST,
            SessionError::UnknownAgent(_) | SessionError::Account(_) | SessionError::Busy(_) | SessionError::NoAllowOnce => StatusCode::CONFLICT,
            SessionError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError(code, format!("{e:#}"))
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl From<ProjectError> for ApiError {
    fn from(e: ProjectError) -> Self {
        let code = match &e {
            ProjectError::NotFound(_) | ProjectError::ComputerNotFound(_) => StatusCode::NOT_FOUND,
            ProjectError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ProjectError::Protected(_) => StatusCode::FORBIDDEN,
            ProjectError::NameTaken(_)
            | ProjectError::SessionsRunning { .. }
            | ProjectError::NotArchived { .. } => StatusCode::CONFLICT,
            ProjectError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError(code, format!("{e:#}"))
    }
}

type ApiResult<T> = Result<T, ApiError>;

async fn agents(State(s): State<Arc<Sessions>>) -> impl IntoResponse {
    Json(s.probe_agents().await)
}

#[derive(Deserialize)]
struct ListQuery {
    project: Option<String>,
}

async fn list_sessions(
    State(s): State<Arc<Sessions>>,
    Query(q): Query<ListQuery>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store().sessions(q.project.as_deref())?))
}

#[derive(Deserialize)]
struct CreateBody {
    project: String,
    agent: String,
    cwd: PathBuf,
    model: Option<String>,
    title: Option<String>,
    /// 지식 or 에이전트 (FR-S19). Required: a conversation cannot start without one.
    chat_mode: crate::store::ChatMode,
    /// An agent made from a 지식 conversation (FR-S19 (3)); the session gets that conversation as
    /// reference. It must be of this project and the session must be `agent`.
    agent_profile: Option<String>,
    /// Account id (FR-U2); omitted = the project's (FR-L17), else the router chooses.
    account: Option<String>,
    /// Permission mode (FR-L16a); omitted = the agent's stored mode, else `ask`.
    mode: Option<String>,
    /// Effort, `Low`, `Medium` or `High` (FR-L16a); omitted = the agent's stored effort.
    effort: Option<String>,
}

async fn create_session(
    State(s): State<Arc<Sessions>>,
    Json(b): Json<CreateBody>,
) -> ApiResult<impl IntoResponse> {
    let agent = AgentKind::parse(&b.agent)
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, format!("unknown agent {}", b.agent)))?;
    if let Some(m) = b.mode.as_deref() {
        if !crate::agents::catalog::supports_mode(agent, m) {
            return Err(ApiError(StatusCode::BAD_REQUEST, format!("{} has no {m} mode", agent.as_str())));
        }
    }
    if let Some(e) = b.effort.as_deref() {
        if !crate::session::EFFORT_LEVELS.contains(&e) {
            return Err(ApiError(StatusCode::BAD_REQUEST, format!("invalid effort {e}")));
        }
        if !crate::agents::catalog::takes_effort(agent) {
            return Err(ApiError(StatusCode::BAD_REQUEST, format!("{} takes no effort", agent.as_str())));
        }
    }
    let made_agent = match b.agent_profile.as_deref() {
        None => None,
        Some(id) => {
            let a = crate::knowledge_agents::get(s.store(), id)?
                .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, format!("unknown agent {id}")))?;
            if a.project != b.project {
                return Err(ApiError(StatusCode::BAD_REQUEST, "that agent belongs to another project".into()));
            }
            if b.chat_mode != crate::store::ChatMode::Agent {
                return Err(ApiError(StatusCode::BAD_REQUEST, "an agent runs in an 에이전트 conversation".into()));
            }
            if a.harness != agent.as_str() {
                return Err(ApiError(StatusCode::BAD_REQUEST, format!("that agent runs on {}", a.harness)));
            }
            Some(a)
        }
    };
    let (rec, mode, effort) = s
        .create_with_mode(
            NewSession {
                project: b.project,
                agent,
                cwd: b.cwd,
                model: b.model,
                title: b.title.unwrap_or_else(|| "New conversation".into()),
                chat_mode: b.chat_mode,
            },
            b.account.as_deref(),
            b.mode.as_deref(),
            b.effort.as_deref(),
        )
        .await?;
    if let Some(a) = &made_agent {
        crate::knowledge_agents::link_session(s.store(), &rec.id, &a.id)?;
    }
    let mut body = serde_json::to_value(&rec).map_err(anyhow::Error::from)?;
    body["mode"] = json!(mode);
    body["effort"] = json!(effort);
    Ok((StatusCode::CREATED, Json(body)))
}

async fn get_session(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let rec = s.store().session(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    // `can_fork`: whether the fork action is offered (FR-S5: disabled, not failing). It needs a
    // completed turn; `fork_turns` lists the sequence numbers a fork may start after.
    let turns = crate::fork::completed_turns(&s.store().events_after(&id, 0)?);
    Ok(Json(json!({
        "session": rec,
        "live": s.is_live(&id).await,
        "can_fork": !turns.is_empty(),
        "fork_turns": turns,
        "fork_of": s.store().fork_origin(&id)?,
        "approve_all": s.approve_all(&id),
        "mode": s.store().session_mode(&id)?.unwrap_or_else(|| "ask".to_string()),
        "effort": s.store().session_effort(&id)?,
        "usage": s.store().session_usage(&id)?,
        "agents": crate::knowledge_agents::of_conversation(s.store(), &id)?,
    })))
}

/// FR-S19 (3): the agents made from a 지식 conversation.
async fn list_agents(State(s): State<Arc<Sessions>>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    s.store().session(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    Ok(Json(json!({ "agents": crate::knowledge_agents::of_conversation(s.store(), &id)? })))
}

#[derive(Deserialize)]
struct KnowledgeAgentsQuery {
    project: Option<String>,
}

/// FR-S19 (3): the agents made from 지식 conversations, of one project or of all, each with its
/// source conversation: what the project screen and the Agents screen list.
async fn list_knowledge_agents(
    State(s): State<Arc<Sessions>>,
    Query(q): Query<KnowledgeAgentsQuery>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(json!({ "agents": crate::knowledge_agents::listed(s.store(), q.project.as_deref())? })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MakeAgentBody {
    name: String,
    #[serde(default)]
    instructions: String,
}

/// FR-S19 (3): 에이전트 만들기. Each call makes another agent.
async fn make_agent(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    Json(b): Json<MakeAgentBody>,
) -> ApiResult<impl IntoResponse> {
    use crate::knowledge_agents::MakeError;
    let agent = crate::knowledge_agents::make(s.store(), &id, &b.name, &b.instructions).map_err(|e| match e {
        MakeError::NotFound(_) => ApiError(StatusCode::NOT_FOUND, e.to_string()),
        MakeError::NotKnowledge => ApiError(StatusCode::CONFLICT, e.to_string()),
        MakeError::Invalid(_) => ApiError(StatusCode::BAD_REQUEST, e.to_string()),
        MakeError::Other(e) => ApiError::from(e),
    })?;
    Ok((StatusCode::CREATED, Json(agent)))
}

/// FR-U7: tokens one session's harness reported.
async fn session_usage(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let u = s.store().session_usage(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    Ok(Json(u))
}

#[derive(Deserialize)]
struct UsageQuery {
    /// One UTC day, `YYYY-MM-DD`; wins over `days`.
    day: Option<String>,
    /// The last N UTC days including today (default 7, 1..=366).
    days: Option<i64>,
    project: Option<String>,
}

/// FR-U7: tokens per UTC day (and per harness), from the usage events the agents reported.
async fn usage_summary(
    State(s): State<Arc<Sessions>>,
    Query(q): Query<UsageQuery>,
) -> ApiResult<impl IntoResponse> {
    let (now, days) = match &q.day {
        Some(day) => {
            let start = s.store().day_start_ms(day)?.ok_or_else(|| {
                ApiError(StatusCode::BAD_REQUEST, format!("day must be a date like 2026-11-06, got {day:?}"))
            })?;
            (start, 1)
        }
        None => (now_ms(), q.days.unwrap_or(7)),
    };
    Ok(Json(s.store().usage_summary(now, days, q.project.as_deref())?))
}

#[derive(Deserialize)]
struct MembersQuery {
    /// Local days in the window, today included (default 7, 1..=366).
    days: Option<i64>,
    /// The user's IANA time zone, such as `Asia/Seoul`.
    tz: Option<String>,
}

/// FR-L23.2: each member's ended turns and reported tokens over the last days in the user's zone.
async fn usage_members(State(s): State<Arc<Sessions>>, Query(q): Query<MembersQuery>) -> Response {
    let Some(tz) = q.tz.as_deref() else {
        return coded(StatusCode::BAD_REQUEST, "missing_time_zone", "tz must name an IANA time zone, such as Asia/Seoul");
    };
    let window = match crate::usage::local_window(now_ms(), q.days.unwrap_or(7), tz) {
        Ok(w) => w,
        Err(e) => return coded(StatusCode::BAD_REQUEST, "unknown_time_zone", e),
    };
    match s.store().member_usage(&window) {
        Ok(m) => Json(m).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
struct ActivityQuery {
    project: Option<String>,
}

/// FR-S17: every session's latest activity.
async fn activities(State(s): State<Arc<Sessions>>, Query(q): Query<ActivityQuery>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store().activities(q.project.as_deref())?))
}

/// FR-L18.12: a session's context use, as its harness reported it.
async fn session_context(State(s): State<Arc<Sessions>>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    let context = s.store().session_context(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    Ok(Json(context))
}

/// FR-S16: a session's sub-agent threads.
async fn subagents(State(s): State<Arc<Sessions>>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    let threads = s.store().subagents(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    Ok(Json(threads))
}

/// FR-L9: rename, pin, archive.
async fn patch_session(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    Json(patch): Json<SessionPatch>,
) -> ApiResult<impl IntoResponse> {
    if patch.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "title must not be empty".into()));
    }
    Ok(Json(s.update_meta(&id, &patch)?))
}

/// Version of the export file (`format: "ember-transcript"`).
pub const EXPORT_VERSION: u32 = 1;

/// FR-L9: the session as one self-contained JSON file: its record and every stored event in
/// order (the normalised transcript, FR-S2).
/// Streaming deltas are included so the file replays exactly as clients saw the session.
async fn export_session(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let rec = s.store().session(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    let events = s.store().events_after(&id, 0)?;
    let body = json!({
        "format": "ember-transcript",
        "version": EXPORT_VERSION,
        "exported_at": now_ms(),
        "session": rec,
        "events": events,
    });
    let disposition = format!("attachment; filename=\"ember-session-{}.json\"", file_safe(&id));
    Ok(([(header::CONTENT_DISPOSITION, disposition)], Json(body)))
}

/// Keep only characters safe in a quoted header filename.
fn file_safe(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

#[derive(Deserialize, Default)]
struct ForkBody {
    /// Sequence number of a completed turn's `turn_ended`; the last completed turn when absent.
    #[serde(default)]
    turn_seq: Option<i64>,
    #[serde(default)]
    title: Option<String>,
}

/// FR-S5: a new session that starts after a completed turn of this one. 409 when the session has
/// no such turn (the client reads `can_fork` and does not offer the action).
async fn fork_session(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    body: Option<Json<ForkBody>>,
) -> ApiResult<Response> {
    let b = body.map(|Json(b)| b).unwrap_or_default();
    match s.fork(&id, b.turn_seq, b.title.as_deref()) {
        Ok(rec) => Ok((StatusCode::CREATED, Json(rec)).into_response()),
        Err(crate::fork::ForkError::NotFound(_)) => Err(SessionError::NotFound(id).into()),
        Err(crate::fork::ForkError::BadTurn(m)) => Err(ApiError(StatusCode::CONFLICT, m)),
        Err(crate::fork::ForkError::Other(e)) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

/// Default and maximum number of search hits.
pub const SEARCH_LIMIT: usize = 50;
pub const SEARCH_LIMIT_MAX: usize = 500;

/// FR-S4: indexed full-text search across every session's messages.
async fn search(State(s): State<Arc<Sessions>>, Query(q): Query<SearchQuery>) -> ApiResult<impl IntoResponse> {
    let limit = q.limit.unwrap_or(SEARCH_LIMIT).clamp(1, SEARCH_LIMIT_MAX);
    Ok(Json(s.store().search(&q.q, limit)?))
}

async fn list_projects(State(s): State<Arc<Sessions>>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store().projects()?))
}

#[derive(Deserialize)]
struct ProjectBody {
    name: String,
}

async fn create_project(
    State(s): State<Arc<Sessions>>,
    Json(b): Json<ProjectBody>,
) -> ApiResult<impl IntoResponse> {
    let (project, created) = s.store().ensure_project(&b.name)?;
    if created {
        s.publish(Push::ProjectUpdated { project: project.clone() });
    }
    Ok((if created { StatusCode::CREATED } else { StatusCode::OK }, Json(project)))
}

async fn get_project(State(s): State<Arc<Sessions>>, Path(name): Path<String>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.store().project(&name)?.ok_or(ProjectError::NotFound(name))?))
}

/// A failed project change as `{error, code}` (FR-L26).
fn coded(status: StatusCode, code: &str, error: impl std::fmt::Display) -> Response {
    (status, Json(json!({ "error": error.to_string(), "code": code }))).into_response()
}

fn project_error(e: ProjectError) -> Response {
    let code = match &e {
        ProjectError::NotFound(_) | ProjectError::ComputerNotFound(_) => "not_found",
        ProjectError::BadRequest(_) => "invalid_field",
        ProjectError::Protected(_) => "protected_project",
        ProjectError::NameTaken(_) => "name_taken",
        ProjectError::SessionsRunning { .. } => "sessions_running",
        ProjectError::NotArchived { .. } => "project_not_archived",
        ProjectError::Other(_) => "internal",
    };
    let message = format!("{e:#}");
    if let ProjectError::SessionsRunning { running, .. } = &e {
        let body = json!({
            "error": message,
            "code": code,
            "running": running,
        });
        return (StatusCode::CONFLICT, Json(body)).into_response();
    }
    coded(ApiError::from(e).0, code, message)
}

fn draining_count(s: &Sessions, project: &str) -> Result<usize, anyhow::Error> {
    Ok(s.store().sessions(Some(project))?.into_iter().filter(|rec| s.is_draining(&rec.id)).count())
}

/// FR-L26: change project settings. Body fields are optional; unknown fields are 400
/// `unknown_field`. Pushes `project_updated` with the new state.
async fn patch_project(
    State(s): State<Arc<Sessions>>,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return coded(StatusCode::BAD_REQUEST, "invalid_body", "the body must be a JSON object");
    };
    let patch: crate::projects::ProjectPatch = match serde_json::from_value(serde_json::Value::Object(map)) {
        Ok(p) => p,
        Err(e) => {
            let msg = e.to_string();
            let code = if msg.contains("unknown field") { "unknown_field" } else { "invalid_field" };
            return coded(StatusCode::BAD_REQUEST, code, msg);
        }
    };
    if patch.archived == Some(true) && name != crate::projects::DEFAULT_PROJECT_NAME {
        match draining_count(&s, &name) {
            Ok(running) if running > 0 => {
                return project_error(ProjectError::SessionsRunning { name, running });
            }
            Ok(_) => {}
            Err(e) => return project_error(ProjectError::Other(e)),
        }
    }
    match s.store().patch_project(&name, &patch) {
        Ok(project) => {
            s.publish(Push::ProjectUpdated { project: project.clone() });
            Json(project).into_response()
        }
        Err(e) => project_error(e),
    }
}

/// FR-L26 (D52 Q2/Q4, #327, #384): delete an archived project and cascade-remove all its records.
/// 204 on success; 409 `project_not_archived` when not archived; 409 `sessions_running` with
/// `{running}` when sessions are running or draining; 403 `protected_project` for 기본 프로젝트;
/// 404 `not_found`. Releases any idle live agent processes and pushes `project_deleted`.
async fn delete_project(State(s): State<Arc<Sessions>>, Path(name): Path<String>) -> Response {
    match s.store().project(&name) {
        Ok(None) => return project_error(ProjectError::NotFound(name)),
        Ok(Some(_)) if name == crate::projects::DEFAULT_PROJECT_NAME => {
            return project_error(ProjectError::Protected(name));
        }
        Ok(Some(p)) if !p.archived => return project_error(ProjectError::NotArchived { name }),
        Ok(Some(_)) => {}
        Err(e) => return project_error(ProjectError::Other(e)),
    }
    match draining_count(&s, &name) {
        Ok(running) if running > 0 => {
            return project_error(ProjectError::SessionsRunning { name, running });
        }
        Ok(_) => {}
        Err(e) => return project_error(ProjectError::Other(e)),
    }
    match s.store().delete_project(&name) {
        Ok(deleted_sessions) => {
            for id in deleted_sessions {
                if let Err(e) = s.release(&id).await {
                    tracing::warn!(project = %name, session = %id, "failed to release deleted session: {e:#}");
                }
                // A deleted session has ended for good: its per-session resources go.
                s.session_ended(&id);
            }
            tracing::info!(project = %name, "project deleted");
            s.publish(Push::ProjectDeleted { name });
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => project_error(e),
    }
}

/// FR-L4: assign a computer to a project.
async fn assign(
    State(s): State<Arc<Sessions>>,
    Path((name, computer_id)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let project = s.store().assign_computer(&name, &computer_id)?;
    s.publish(Push::ProjectUpdated { project: project.clone() });
    Ok(Json(project))
}

/// FR-L4: unassign a computer from a project.
async fn unassign(
    State(s): State<Arc<Sessions>>,
    Path((name, computer_id)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let project = s.store().unassign_computer(&name, &computer_id)?;
    s.publish(Push::ProjectUpdated { project: project.clone() });
    Ok(Json(project))
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after: i64,
}

async fn events(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<impl IntoResponse> {
    s.store().session(&id)?.ok_or_else(|| SessionError::NotFound(id.clone()))?;
    Ok(Json(s.store().events_after(&id, q.after)?))
}

#[derive(Deserialize)]
struct MessageBody {
    text: String,
}

async fn send_message(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    Json(b): Json<MessageBody>,
) -> ApiResult<impl IntoResponse> {
    // Mentions of other sessions are delivered by the A2A hook (FR-T6).
    s.send_from_user(&id, &b.text).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
struct AnswerBody {
    decision: ApprovalDecision,
}

async fn answer(
    State(s): State<Arc<Sessions>>,
    Path((id, approval_id)): Path<(String, String)>,
    Json(b): Json<AnswerBody>,
) -> ApiResult<impl IntoResponse> {
    s.answer(&id, &approval_id, b.decision).await?;
    Ok(StatusCode::ACCEPTED)
}

impl From<QuestionError> for ApiError {
    fn from(e: QuestionError) -> Self {
        let code = match &e {
            QuestionError::NoSession(_) | QuestionError::NotPending(_) => StatusCode::NOT_FOUND,
            QuestionError::Invalid(_) | QuestionError::BadBody => StatusCode::BAD_REQUEST,
            QuestionError::NoAgent(_) => StatusCode::CONFLICT,
            QuestionError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError(code, format!("{e:#}"))
    }
}

/// FR-A5: answer or skip a pending question. Only the owner's server token reaches it (the
/// route is not exempt in `auth.rs`), so no team leader or A2A runtime token can answer.
async fn answer_question(
    State(s): State<Arc<Sessions>>,
    Path((id, question_id)): Path<(String, String)>,
    Json(b): Json<QuestionAnswerBody>,
) -> ApiResult<impl IntoResponse> {
    let status = s.resolve_question_body(&id, &question_id, b).await?;
    Ok(Json(json!({ "status": status })))
}

#[derive(Deserialize)]
struct ApproveAllBody {
    enabled: bool,
}

/// FR-A5: switch a session's approve-everything mode.
async fn set_approve_all(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    Json(b): Json<ApproveAllBody>,
) -> ApiResult<impl IntoResponse> {
    s.set_approve_all(&id, b.enabled).await?;
    Ok(Json(json!({ "approve_all": b.enabled })))
}

async fn interrupt(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    s.interrupt(&id).await?;
    Ok(StatusCode::ACCEPTED)
}

/// How long one lease keeps a viewed session's agent alive; clients renew well before it ends.
pub const LEASE_TTL: std::time::Duration = std::time::Duration::from_secs(90);

async fn lease(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    s.lease(&id, LEASE_TTL)?;
    Ok(Json(json!({ "ttl_secs": LEASE_TTL.as_secs() })))
}

async fn push(
    State(s): State<Arc<Sessions>>,
    headers: axum::http::HeaderMap,
    caller: axum::http::Extensions,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, StatusCode> {
    origin::check_origin(&headers)?;
    // Subscribe before the upgrade response goes out, so an event stored in between is not lost.
    let rx = s.subscribe();
    // The local listener has no device, so no scope. A changed scope closes the connection
    // (`Devices::set_scope`), so the one read here holds for the stream's life.
    let scope = caller.get::<Caller>().map_or(Scope::Full, |c| c.scope);
    Ok(ws.on_upgrade(move |socket| async move {
        let _client = s.push_client_connected();
        push_loop(socket, rx, scope).await;
    }))
}

/// Forwards pushes to one socket. It also reads the socket, so a close (or a dead connection)
/// ends the task and drops its broadcast receiver at once, not on the next push (#369). Anything
/// the client sends is ignored; axum answers pings itself.
async fn push_loop(mut socket: WebSocket, mut rx: tokio::sync::broadcast::Receiver<Push>, scope: Scope) {
    loop {
        let next = tokio::select! {
            m = rx.recv() => m,
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => continue,
            },
        };
        let msg = match next {
            Ok(p) if !scope.allows(&Method::GET, p.same_facts_route()) => continue,
            Ok(p) => p,
            // A slow client missed messages: tell it to resync from the events endpoint.
            Err(RecvError::Lagged(n)) => {
                let lag = json!({ "type": "lagged", "missed": n }).to_string();
                if socket.send(Message::Text(lag.into())).await.is_err() {
                    return;
                }
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        let text = match serde_json::to_string::<Push>(&msg) {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("push encode failed: {e}");
                continue;
            }
        };
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
}
