//! Test hooks of the server binary (SPEC FR-D1 test hooks, #1183), served only when
//! `EMBER_TEST_HOOKS=1`, on the local TCP listener, behind the server token like every route.
//! They let a test that drives the real binary as a subprocess (the client crate's tests) do what
//! an in-process test did through the server's internals:
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | POST | `/api/test-hooks/sessions/{id}/events` | one `AgentEvent` (`{"kind": ...}`) | 204; 400 when it is not recorded |
//! | POST | `/api/test-hooks/reap-idle` | `{"idle_ms": n}` | 200 `{"released": [session ids]}` |
//!
//! Never on in a release: the variable is read once at start, and the server logs a warning
//! when it is on.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::events::AgentEvent;
use crate::session::Sessions;

/// The variable that turns the hooks on.
pub const ENV: &str = "EMBER_TEST_HOOKS";

/// True when `value` (the variable's value) turns the hooks on: exactly `1`.
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("1")
}

/// The hook routes.
pub fn router(sessions: Arc<Sessions>) -> Router {
    Router::new()
        .route("/api/test-hooks/sessions/{id}/events", post(record))
        .route("/api/test-hooks/reap-idle", post(reap))
        .with_state(sessions)
}

async fn record(State(s): State<Arc<Sessions>>, Path(id): Path<String>, Json(event): Json<AgentEvent>) -> Response {
    match s.record_event(&id, &event) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": format!("{e:#}") }))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reap {
    idle_ms: u64,
}

async fn reap(State(s): State<Arc<Sessions>>, Json(r): Json<Reap>) -> Response {
    let released = s.reap_idle(Duration::from_millis(r.idle_ms)).await;
    Json(json!({ "released": released })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_d1_test_hooks_are_on_only_for_exactly_one() {
        assert!(enabled(Some("1")));
        for off in [None, Some(""), Some("0"), Some("true"), Some("yes")] {
            assert!(!enabled(off), "{off:?}");
        }
    }
}
