//! FR-L18.12 to FR-L18.14: the single view's context, outputs and changes cards, served per
//! session. The adapters' `context` parsers are tested on recorded runs in
//! `src/agents/claude_code.rs` and `src/agents/codex.rs`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::events::AgentEvent;
use ember_server::session::Sessions;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn app() -> (Arc<Store>, axum::Router) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let s = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    (store, ember_server::api::router(s))
}

#[tokio::test]
async fn fr_l18_12_context_route_answers_the_newest_report() {
    let (store, app) = app();
    let s = store.create_session("p", AgentKind::ClaudeCode, "/", None, "lead").unwrap();
    store.append(&s.id, &AgentEvent::Context { used_tokens: 10, window_tokens: 200_000, model: Some("m".into()) }).unwrap();
    store.append(&s.id, &AgentEvent::Context { used_tokens: 27_260, window_tokens: 200_000, model: Some("m".into()) }).unwrap();
    let (st, v) = get(&app, &format!("/api/sessions/{}/context", s.id)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["supported"], true);
    assert_eq!((v["used_tokens"].clone(), v["window_tokens"].clone(), v["model"].clone()), (json!(27_260), json!(200_000), json!("m")));
    assert_eq!(v["items"], json!([]));
    assert!(v["reported_at"].is_i64());
    assert!(v.get("reason").is_none());
}

#[tokio::test]
async fn fr_l18_12_context_route_is_unsupported_without_a_report() {
    let (store, app) = app();
    let codex = store.create_session("p", AgentKind::Codex, "/", None, "a").unwrap();
    let agy = store.create_session("p", AgentKind::Antigravity, "/", None, "b").unwrap();
    let (_, v) = get(&app, &format!("/api/sessions/{}/context", codex.id)).await;
    assert_eq!(v, json!({ "session_id": codex.id, "supported": false, "reason": "not_reported_yet", "items": [] }));
    let (_, v) = get(&app, &format!("/api/sessions/{}/context", agy.id)).await;
    assert_eq!(v, json!({ "session_id": agy.id, "supported": false, "reason": "harness", "items": [] }));
}

#[tokio::test]
async fn fr_l18_12_context_route_404s_for_an_unknown_session() {
    let (_, app) = app();
    let (st, _) = get(&app, "/api/sessions/nope/context").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
