//! FR-S19 (#1244, INTENT D59): each project conversation stores a chat mode, `knowledge` or
//! `agent`, chosen at creation, returned by the session list and detail APIs. An `agent`
//! conversation sends through the existing list-agent path unchanged.
//!
//! Written test first; not compiled or run by the author.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::AgentAdapter;
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::session::Sessions;
use ember_server::store::{ChatMode, Store};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";

fn sessions() -> Arc<Sessions> {
    let store = Arc::new(Store::open_in_memory().unwrap());
    Sessions::new(store, vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>])
}

async fn call(app: &Router, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(path).header("host", LISTEN);
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let r = app.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn body(chat_mode: Option<Value>) -> Value {
    let mut b = json!({ "project": "p", "agent": "scripted", "cwd": std::env::temp_dir() });
    if let Some(m) = chat_mode {
        b["chat_mode"] = m;
    }
    b
}

#[tokio::test]
async fn fr_s19_a_conversation_cannot_be_created_without_a_mode() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (st, _) = call(&app, Method::POST, "/api/sessions", Some(body(None))).await;
    assert!(st.is_client_error(), "missing chat_mode is refused, got {st}");
    let (st, _) = call(&app, Method::POST, "/api/sessions", Some(body(Some(json!(null))))).await;
    assert!(st.is_client_error(), "null chat_mode is refused, got {st}");
    for bad in ["chat", "Knowledge", ""] {
        let (st, _) = call(&app, Method::POST, "/api/sessions", Some(body(Some(json!(bad))))).await;
        assert!(st.is_client_error(), "chat_mode {bad:?} is refused, got {st}");
    }
    assert!(s.store().sessions(None).unwrap().is_empty(), "no session was made");
}

#[tokio::test]
async fn fr_s19_the_mode_is_stored_and_returned_by_create_list_and_detail() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let mut ids = vec![];
    for mode in ["knowledge", "agent"] {
        let (st, created) = call(&app, Method::POST, "/api/sessions", Some(body(Some(json!(mode))))).await;
        assert_eq!(st, StatusCode::CREATED, "{created}");
        assert_eq!(created["chat_mode"], mode);
        ids.push((created["id"].as_str().unwrap().to_string(), mode));
    }
    let (_, list) = call(&app, Method::GET, "/api/sessions", None).await;
    for (id, mode) in &ids {
        let row = list.as_array().unwrap().iter().find(|r| r["id"] == *id).unwrap();
        assert_eq!(row["chat_mode"], *mode, "list row");
        let (_, got) = call(&app, Method::GET, &format!("/api/sessions/{id}"), None).await;
        assert_eq!(got["session"]["chat_mode"], *mode, "detail");
    }
    let rec = s.store().session(&ids[0].0).unwrap().unwrap();
    assert_eq!(rec.chat_mode, ChatMode::Knowledge);
    assert_eq!(s.store().session(&ids[1].0).unwrap().unwrap().chat_mode, ChatMode::Agent);
}

#[tokio::test]
async fn fr_s19_an_agent_conversation_sends_through_the_list_agent_path() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (_, created) = call(&app, Method::POST, "/api/sessions", Some(body(Some(json!("agent"))))).await;
    let id = created["id"].as_str().unwrap().to_string();
    s.send(&id, "hi").await.unwrap();
    // The scripted agent asks to run its tool; the person allows it, and the turn ends.
    let approval = wait_for(|| {
        s.store().events_after(&id, 0).unwrap().into_iter().find_map(|e| match e.event {
            AgentEvent::ApprovalRequested { approval_id, .. } => Some(approval_id),
            _ => None,
        })
    })
    .await
    .expect("the agent asked for its tool");
    s.answer(&id, &approval, ApprovalDecision::AllowOnce).await.unwrap();
    let finished = wait_for(|| (s.store().session(&id).unwrap().unwrap().status == SessionStatus::Finished).then_some(())).await;
    assert!(finished.is_some(), "the agent never finished its turn");
}

/// Polls `f` every 20 ms for up to 10 s.
async fn wait_for<T>(f: impl Fn() -> Option<T>) -> Option<T> {
    for _ in 0..500 {
        if let Some(v) = f() {
            return Some(v);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

#[test]
fn fr_s19_chat_mode_parses_only_its_two_names() {
    assert_eq!(ChatMode::parse("knowledge"), Some(ChatMode::Knowledge));
    assert_eq!(ChatMode::parse("agent"), Some(ChatMode::Agent));
    assert_eq!(ChatMode::parse("Agent"), None);
    assert_eq!(ChatMode::Knowledge.as_str(), "knowledge");
    assert_eq!(ChatMode::Agent.as_str(), "agent");
}
