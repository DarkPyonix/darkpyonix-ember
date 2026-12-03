//! HTTP API for computers and a session's current computer (FR-X3). Merged into the main
//! router by `main.rs`; all routes are under `/api`.
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/computers?probe=<bool>` | → `[ComputerStatus]` (`local` first; probe default true) |
//! | POST   | `/api/computers` | `{name, peer, addrs?}` → 201 `Computer`; 400 with `code` `peer_id_missing` (no `peer`), `peer_already_registered`, `name_taken` or `transport_off`; 422 for a `peer` that is not a device key or an unknown field |
//! | GET    | `/api/computers/{id}` | → `ComputerStatus` with `env` |
//! | DELETE | `/api/computers/{id}` | → 204 (409 while a session is on it or a browser egresses through it); its project assignments are removed |
//! | GET    | `/api/computers/placements` | → `{default: "local", sessions: {<session id>: <computer id>}}` (FR-X7b) |
//! | GET    | `/api/sessions/{id}/computer` | → `CurrentComputer` |
//! | PUT    | `/api/sessions/{id}/computer` | `{computer_id}` → `SwitchOutcome` (409 mid-turn, 502 unreachable) |
//! | PUT    | `/api/sessions/{id}/designated-computer` | `{computer_id}` (null clears) → 204; the session falls back to the main server when it is lost and returns (FR-X3) |
//!
//! A computer is registered by its peer id (`FR-X9h`, `FR-N1`): `peer` is 64 hex characters, and
//! `addrs` an optional list of `host:port` addresses of the node's letify listener (UDP, not
//! HTTP), dialed as `PeerAddr::direct` on a LAN or without a hub. There is no `url` and no
//! `token` (the node admits this server by its peer id alone): an unknown field is refused.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use std::net::SocketAddr;

use ember_network::transport::{PeerAddr, PeerId};
use serde::Deserialize;
use serde_json::json;

use super::{ComputerError, Computers};
use crate::session::{Push, Sessions};

#[derive(Clone)]
struct AppState {
    computers: Arc<Computers>,
    sessions: Arc<Sessions>,
}

pub fn router(computers: Arc<Computers>, sessions: Arc<Sessions>) -> Router {
    Router::new()
        .route("/api/computers", get(list).post(register))
        .route("/api/computers/{id}", get(status).delete(remove))
        .route("/api/computers/placements", get(placements))
        .route("/api/sessions/{id}/computer", get(current).put(switch))
        .route("/api/sessions/{id}/designated-computer", axum::routing::put(designate))
        .with_state(AppState { computers, sessions })
}

struct ApiError(ComputerError);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = match &self.0 {
            ComputerError::NotFound(_) | ComputerError::SessionNotFound(_) => StatusCode::NOT_FOUND,
            ComputerError::Busy(_) | ComputerError::InUse(..) | ComputerError::EgressInUse(..) => {
                StatusCode::CONFLICT
            }
            ComputerError::Unreachable(..) => StatusCode::BAD_GATEWAY,
            ComputerError::BadRequest(_) | ComputerError::MissingPeerId => StatusCode::BAD_REQUEST,
            ComputerError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // FR-L18 (#519): an error may quote a URL it failed on.
        let error = super::strip_urls_in_text(&format!("{:#}", self.0));
        // A registration refusal carries its typed code (FR-C2, FR-X9h), so the client's add
        // sheet names the reason without reading this text.
        match super::register_refusal_code(&self.0) {
            Some(typed) => (code, Json(json!({ "error": error, "code": typed }))).into_response(),
            None => (code, Json(json!({ "error": error }))).into_response(),
        }
    }
}

impl From<ComputerError> for ApiError {
    fn from(e: ComputerError) -> Self {
        ApiError(e)
    }
}

type ApiResult<T> = Result<T, ApiError>;

#[derive(Deserialize)]
struct ListQuery {
    probe: Option<bool>,
}

async fn list(State(s): State<AppState>, Query(q): Query<ListQuery>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.computers.list(q.probe.unwrap_or(true)).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterBody {
    name: String,
    #[serde(default)]
    peer: Option<PeerId>,
    /// `host:port` of the node's letify listener (FR-X9h).
    #[serde(default)]
    addrs: Vec<SocketAddr>,
}

async fn register(State(s): State<AppState>, Json(b): Json<RegisterBody>) -> ApiResult<impl IntoResponse> {
    let peer = b.peer.ok_or(ComputerError::MissingPeerId)?;
    let addr = PeerAddr { peer, relays: Vec::new(), direct: b.addrs };
    let c = s.computers.register(&b.name, &addr)?;
    Ok((StatusCode::CREATED, Json(c)))
}

async fn status(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.computers.status(&id).await?))
}

async fn remove(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    // Removal unassigns the computer from its projects (FR-L4): tell clients.
    let assigned = s.sessions.store().projects_of_computer(&id).map_err(ComputerError::Other)?;
    s.computers.remove(&id)?;
    for name in assigned {
        if let Ok(Some(project)) = s.sessions.store().project(&name) {
            s.sessions.publish(Push::ProjectUpdated { project });
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// FR-X7b: which computer each session runs on. A session not listed runs on [`super::LOCAL`].
async fn placements(State(s): State<AppState>) -> ApiResult<impl IntoResponse> {
    let sessions = s.computers.registry().session_placements()?;
    Ok(Json(json!({ "default": super::LOCAL, "sessions": sessions })))
}

async fn current(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.computers.current(&s.sessions, &id)?))
}

#[derive(Deserialize)]
struct SwitchBody {
    computer_id: String,
}

async fn switch(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<SwitchBody>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.computers.switch(&s.sessions, &id, &b.computer_id).await?))
}

#[derive(Deserialize)]
struct DesignateBody {
    computer_id: Option<String>,
}

async fn designate(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<DesignateBody>,
) -> ApiResult<impl IntoResponse> {
    s.computers.designate(&id, b.computer_id.as_deref())?;
    Ok(StatusCode::NO_CONTENT)
}
