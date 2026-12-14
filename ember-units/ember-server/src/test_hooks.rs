//! Test hooks of the server binary (SPEC FR-D1 test hooks, #1183), served only when
//! `EMBER_TEST_HOOKS=1`, on the local TCP listener, behind the server token like every route.
//! They let a test that drives the real binary as a subprocess (the client crate's tests) do what
//! an in-process test did through the server's internals:
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | POST | `/api/test-hooks/sessions/{id}/events` | one `AgentEvent` (`{"kind": ...}`) | 204; 400 when it is not recorded |
//! | POST | `/api/test-hooks/reap-idle` | `{"idle_ms": n}` | 200 `{"released": [session ids]}` |
//! | GET | `/api/test-hooks/transport` | | 200 `{peer, addr, device_line}` (only with the transport on) |
//!
//! Never on in a release: the variable is read once at start, and the server logs a warning
//! when it is on.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ember_network::transport::PeerAddr;
use serde::{Deserialize, Serialize};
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

/// What the binary prints for devices at start with the transport on: `ember server peer id`,
/// `ember server peer addr` and the device line (`None` when it prints none).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportInfo {
    pub peer: String,
    pub addr: PeerAddr,
    pub device_line: Option<String>,
}

/// `GET /api/test-hooks/transport`: what the start printed, so a subprocess test reads the
/// server's transport address from a route instead of its output.
pub fn transport_router(info: TransportInfo) -> Router {
    Router::new().route("/api/test-hooks/transport", get(transport)).with_state(Arc::new(info))
}

async fn transport(State(info): State<Arc<TransportInfo>>) -> Json<TransportInfo> {
    Json((*info).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fr_d1_the_transport_hook_answers_what_the_start_printed() {
        use tower::ServiceExt;
        let peer = ember_network::transport::SecretKey::from_bytes([7; 32]).peer_id();
        let info = TransportInfo {
            peer: peer.to_string(),
            addr: PeerAddr { peer, relays: vec![], direct: vec!["127.0.0.1:7444".parse().unwrap()] },
            device_line: Some(format!("ember server device address: {peer}@127.0.0.1:7444")),
        };
        let res = transport_router(info.clone())
            .oneshot(axum::http::Request::get("/api/test-hooks/transport").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap();
        let back: TransportInfo = serde_json::from_slice(&body).unwrap();
        assert_eq!(back, info);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["peer"], serde_json::json!(peer.to_string()));
        assert!(v.get("device_line").is_some());
    }

    #[test]
    fn fr_d1_test_hooks_are_on_only_for_exactly_one() {
        assert!(enabled(Some("1")));
        for off in [None, Some(""), Some("0"), Some("true"), Some("yes")] {
            assert!(!enabled(off), "{off:?}");
        }
    }
}
