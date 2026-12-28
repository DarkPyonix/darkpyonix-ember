//! MCP registry HTTP routes (SPEC FR-A7).
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/mcp` | → `[McpEntry]`, each with `arg_count` in place of `args` |
//! | POST   | `/api/mcp` | stdio command or HTTP URL plus optional provisioned credential alias → 201 `McpEntry` |
//! | GET    | `/api/mcp/{id}` | → `McpEntry` with `arg_count` in place of `args` |
//! | PATCH  | `/api/mcp/{id}` | `{name?, command?, args?, env?: {NAME: value or null}, enabled?, scope?}` → `McpEntry` |
//! | DELETE | `/api/mcp/{id}` | → 204 |
//!
//! Entries expose the transport and its endpoint. The arguments are answered to the owner's
//! writes only: servers take keys there (`--api-key`), and the reads are not owner routes. Stdio environment values and HTTP credential
//! aliases are write-only. `scope` is `all` (default) or `project:<name>`. Changes
//! apply from each agent process's next start; a server switched off or out of a session's scope
//! also has its next tool call refused by the MCP gateway (FR-S14, [`super::calls`]). Errors are
//! `{error, code}` with `code` one of `not_found`, `bad_request`, `conflict`, `internal`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use super::{McpEntry, McpError, McpPatch, McpRegistry, NewMcp};

pub fn router(registry: Arc<McpRegistry>) -> Router {
    Router::new()
        .route("/api/mcp", get(list).post(add))
        .route("/api/mcp/{id}", get(one).patch(update).delete(remove))
        .with_state(registry)
}

impl IntoResponse for McpError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            McpError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            McpError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            McpError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            McpError::Other(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        (status, Json(json!({ "error": format!("{self:#}"), "code": code }))).into_response()
    }
}

type ApiResult<T> = Result<T, McpError>;

/// `e` as a caller without owner presence sees it: how many arguments, not which.
fn for_readers(e: &McpEntry) -> anyhow::Result<serde_json::Value> {
    let mut v = serde_json::to_value(e)?;
    if let Some(o) = v.as_object_mut() {
        o.remove("args");
        o.insert("arg_count".into(), e.args.len().into());
    }
    Ok(v)
}

async fn list(State(r): State<Arc<McpRegistry>>) -> ApiResult<impl IntoResponse> {
    Ok(Json(r.list()?.iter().map(for_readers).collect::<anyhow::Result<Vec<_>>>()?))
}

async fn add(State(r): State<Arc<McpRegistry>>, Json(b): Json<NewMcp>) -> ApiResult<impl IntoResponse> {
    Ok((StatusCode::CREATED, Json(r.add(b)?)))
}

async fn one(State(r): State<Arc<McpRegistry>>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    Ok(Json(for_readers(&r.get(&id)?)?))
}

async fn update(
    State(r): State<Arc<McpRegistry>>,
    Path(id): Path<String>,
    Json(b): Json<McpPatch>,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(r.update(&id, b)?))
}

async fn remove(State(r): State<Arc<McpRegistry>>, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    r.delete(&id)?;
    Ok(StatusCode::NO_CONTENT)
}
