//! FR-S16: a session's sub-agent threads served by the API from its stored `sub_agent` events.
//! The parser of Claude Code's `task_*` lines is tested on a recorded 2.1.332 run in
//! `src/agents/claude_code.rs`; the fold in `src/subagents.rs`.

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

#[tokio::test]
async fn fr_s16_route_lists_threads_and_says_which_harness_reports_them() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let s = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let app = ember_server::api::router(s.clone());
    let claude = store.create_session("p", AgentKind::ClaudeCode, "/", None, "lead").unwrap();
    let codex = store.create_session("p", AgentKind::Codex, "/", None, "other").unwrap();
    store
        .append(
            &claude.id,
            &AgentEvent::SubAgent {
                task_id: "t1".into(),
                call_id: Some("toolu_1".into()),
                agent_type: Some("Explore".into()),
                description: Some("proxy router".into()),
                status: "running".into(),
            },
        )
        .unwrap();
    store
        .append(
            &claude.id,
            &AgentEvent::SubAgent { task_id: "t1".into(), call_id: None, agent_type: None, description: None, status: "completed".into() },
        )
        .unwrap();

    let (st, v) = get(&app, &format!("/api/sessions/{}/subagents", claude.id)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["supported"], true);
    let threads = v["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    let t = &threads[0];
    assert_eq!(
        (t["task_id"].clone(), t["call_id"].clone(), t["agent_type"].clone(), t["description"].clone(), t["status"].clone()),
        (json!("t1"), json!("toolu_1"), json!("Explore"), json!("proxy router"), json!("completed"))
    );
    assert!(t["started_at"].as_i64().unwrap() <= t["updated_at"].as_i64().unwrap());

    let (_, v) = get(&app, &format!("/api/sessions/{}/subagents", codex.id)).await;
    assert_eq!(v, json!({ "session_id": codex.id, "supported": false, "threads": [] }));
    let (st, _) = get(&app, "/api/sessions/nope/subagents").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
