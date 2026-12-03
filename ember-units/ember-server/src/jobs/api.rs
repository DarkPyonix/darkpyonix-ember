//! Job routes for agents (SPEC FR-X4), authenticated with `Authorization: Bearer
//! <EMBER_RUNTIME_TOKEN>`; the token names the calling session:
//!
//! - `POST /api/a2a/jobs` `{command | argv, cwd?, label?}` → `201 SessionJob`: starts the job on
//!   the caller's current computer;
//! - `GET  /api/a2a/jobs` → `[SessionJob]`: the caller's jobs, oldest first, each with
//!   `reported_at` once its report is stored.
//!
//! Errors are `{error, code}`: `unauthorized` 401, `bad_request` 400, `forbidden` 403 (the node's
//! `FORBIDDEN_PATH`), `not_found` 404 (the node's `NOT_FOUND`), `refused` 400 (any other refusal),
//! `unreachable` 502, `internal` 500.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::RefusalCode;
use serde::Deserialize;
use serde_json::json;

use super::{JobError, NewJob, SessionJobs};
use crate::a2a::A2a;

#[derive(Clone)]
struct JobsState {
    jobs: Arc<SessionJobs>,
    a2a: Arc<A2a>,
}

pub fn router(jobs: Arc<SessionJobs>, a2a: Arc<A2a>) -> Router {
    Router::new().route("/api/a2a/jobs", get(list).post(start)).with_state(JobsState { jobs, a2a })
}

/// An error answered as `{error, code}`.
enum Failure {
    Unauthorized,
    Job(JobError),
}

impl From<JobError> for Failure {
    fn from(e: JobError) -> Self {
        Failure::Job(e)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, code, text) = match self {
            Failure::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid runtime token".to_string()),
            Failure::Job(e) => {
                let (status, code) = match &e {
                    JobError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
                    JobError::SessionNotFound(_) => (StatusCode::UNAUTHORIZED, "unauthorized"),
                    JobError::Refused { code: RefusalCode::ForbiddenPath, .. } => (StatusCode::FORBIDDEN, "forbidden"),
                    JobError::Refused { code: RefusalCode::NotFound, .. } => (StatusCode::NOT_FOUND, "not_found"),
                    JobError::Refused { .. } => (StatusCode::BAD_REQUEST, "refused"),
                    JobError::Unreachable(..) => (StatusCode::BAD_GATEWAY, "unreachable"),
                    JobError::Other(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
                };
                (status, code, format!("{e:#}"))
            }
        };
        (status, Json(json!({ "error": text, "code": code }))).into_response()
    }
}

fn caller(st: &JobsState, headers: &HeaderMap) -> Result<String, Failure> {
    crate::a2a::api::caller(&st.a2a, headers).map_err(|_| Failure::Unauthorized)
}

async fn list(State(st): State<JobsState>, headers: HeaderMap) -> Result<Response, Failure> {
    let me = caller(&st, &headers)?;
    Ok(Json(st.jobs.list(&me)?).into_response())
}

#[derive(Deserialize)]
struct StartBody {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    argv: Option<Vec<String>>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    label: Option<String>,
}

async fn start(State(st): State<JobsState>, headers: HeaderMap, Json(b): Json<StartBody>) -> Result<Response, Failure> {
    let me = caller(&st, &headers)?;
    let job = st.jobs.start_job(&me, NewJob { command: b.command, argv: b.argv, cwd: b.cwd, label: b.label }).await?;
    Ok((StatusCode::CREATED, Json(job)).into_response())
}
