//! FR-L20e model-list pagination through the server API and a fake Codex app-server.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use ember_server::agents::codex::CodexAdapter;
use ember_server::session::Sessions;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const PAGED: &str = include_str!("fixtures/codex/paged-model-list.sh");
const UNBOUNDED: &str = include_str!("fixtures/codex/unbounded-model-list.sh");

fn app(bin: &Path) -> Router {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store, vec![Arc::new(CodexAdapter::new(bin))]);
    ember_server::api::router(sessions)
}

async fn models(app: &Router) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/agents/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["agents"][0]["agent"], "codex");
    body["agents"][0].clone()
}

fn ids(agent: &Value) -> Vec<&str> {
    agent["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn fr_l20e_default_model_precedes_models_from_earlier_pages() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let bin = dir.path().join("codex");
    common::write_exec_ready(&bin, PAGED);
    let agent = models(&app(&bin)).await;
    assert_eq!(ids(&agent), ["default", "first", "last"]);
    assert!(agent.get("error").is_none());
}

#[tokio::test]
async fn fr_l20e_an_incomplete_catalog_returns_an_error_and_is_retried() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let bin = dir.path().join("codex");
    common::write_exec_ready(&bin, UNBOUNDED);
    let app = app(&bin);
    let agent = models(&app).await;
    assert_eq!(agent["models"], json!([]));
    assert!(
        agent["error"]
            .as_str()
            .is_some_and(|err| err.contains("model/list") && err.contains("did not finish")),
        "{agent}"
    );

    common::write_exec_ready(&bin, PAGED);
    let agent = models(&app).await;
    assert_eq!(ids(&agent), ["default", "first", "last"]);
    assert!(agent.get("error").is_none());
}
