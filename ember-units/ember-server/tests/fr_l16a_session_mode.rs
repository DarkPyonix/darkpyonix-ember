//! FR-L16a (#1203): `POST /api/sessions` takes the permission mode, the server stores it and acts
//! on it (bypass, edits, plan).
//!
//! Written test first; not compiled or run by the author.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::{AgentEvent, SessionStatus};
use ember_server::session::Sessions;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";

/// A Codex adapter that is the scripted agent underneath (Codex has no plan mode).
struct FakeCodex;

#[async_trait]
impl AgentAdapter for FakeCodex {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }
    async fn detect(&self) -> Detected {
        Detected { kind: AgentKind::Codex, installed: true, version: Some("test".into()) }
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        ScriptedAdapter.start(req, events).await
    }
}

fn sessions() -> Arc<Sessions> {
    let store = Arc::new(Store::open_in_memory().unwrap());
    Sessions::new(store, vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>, Arc::new(FakeCodex)])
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

async fn create(app: &Router, agent: &str, mode: Option<&str>) -> (StatusCode, Value) {
    let mut b = json!({ "project": "p", "agent": agent, "chat_mode": "agent", "cwd": std::env::temp_dir() });
    if let Some(m) = mode {
        b["mode"] = json!(m);
    }
    call(app, Method::POST, "/api/sessions", Some(b)).await
}

async fn wait_status(s: &Sessions, id: &str, want: SessionStatus) {
    for _ in 0..400 {
        if s.store().session(id).unwrap().unwrap().status == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("session {id} never reached {want:?}");
}

#[tokio::test]
async fn fr_l16a_mode_is_stored_and_answered() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (st, body) = create(&app, "scripted", Some("edits")).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!(body["mode"], "edits");
    let id = body["id"].as_str().unwrap();
    let (_, got) = call(&app, Method::GET, &format!("/api/sessions/{id}"), None).await;
    assert_eq!(got["mode"], "edits");
    assert_eq!(s.store().session_mode(id).unwrap().as_deref(), Some("edits"));
}

#[tokio::test]
async fn fr_l16a_default_mode_comes_from_the_settings() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (_, body) = create(&app, "codex", None).await;
    assert_eq!(body["mode"], "ask", "nothing stored: ask");
    let (st, _) = call(&app, Method::PUT, "/api/agents/codex/settings", Some(json!({ "mode": "bypass" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, body) = create(&app, "codex", None).await;
    assert_eq!(body["mode"], "bypass");
    assert!(s.approve_all(body["id"].as_str().unwrap()));
}

#[tokio::test]
async fn fr_l16a_explicit_mode_and_effort_override_the_harness_settings() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (status, settings) = call(
        &app,
        Method::PUT,
        "/api/agents/codex/settings",
        Some(json!({"mode": "bypass", "effort": "High"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{settings}");

    let (status, created) = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({
            "project": "p",
            "agent": "codex",
            "chat_mode": "knowledge",
            "cwd": std::env::temp_dir(),
            "mode": "ask",
            "effort": "Low",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["mode"], "ask");
    assert_eq!(created["effort"], "Low");
    assert_eq!(created["chat_mode"], "knowledge");

    let id = created["id"].as_str().unwrap();
    let (status, detail) = call(&app, Method::GET, &format!("/api/sessions/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["mode"], "ask");
    assert_eq!(detail["effort"], "Low");
    assert_eq!(detail["session"]["chat_mode"], "knowledge");
    assert_eq!(detail["approve_all"], false);
}

#[tokio::test]
async fn fr_l16a_a_failed_mode_write_leaves_no_session_or_creation_event() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&db).unwrap());
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_mode_insert BEFORE INSERT ON session_modes
             BEGIN SELECT RAISE(ABORT, 'session mode write failed'); END;",
        )
        .unwrap();
    let s = Sessions::new(store, vec![Arc::new(ScriptedAdapter)]);
    let mut push = s.subscribe();
    let app = ember_server::api::router(s.clone());

    let (status, error) = create(&app, "scripted", Some("edits")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    assert!(s.store().sessions(None).unwrap().is_empty());
    assert!(s.store().project("p").unwrap().is_none());
    assert!(matches!(
        push.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn fr_l16a_unsupported_mode_is_400() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    for mode in ["plan", "sometimes"] {
        let (st, body) = create(&app, "codex", Some(mode)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{mode}: {body}");
    }
    assert!(s.store().sessions(None).unwrap().is_empty(), "no session was made");
}

#[tokio::test]
async fn fr_l16a_bypass_approves_everything() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (_, body) = create(&app, "scripted", Some("bypass")).await;
    let id = body["id"].as_str().unwrap().to_string();
    assert!(s.approve_all(&id));
    s.send(&id, "hi").await.unwrap();
    wait_status(&s, &id, SessionStatus::Finished).await;
}

#[tokio::test]
async fn fr_l16a_edits_approves_only_file_edits() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let (_, body) = create(&app, "scripted", Some("edits")).await;
    let id = body["id"].as_str().unwrap().to_string();
    assert!(!s.approve_all(&id), "edits is not approve-everything");
    // The scripted agent asks for `Write` on a message with "write": allowed by the server.
    s.send(&id, "please write it").await.unwrap();
    wait_status(&s, &id, SessionStatus::Finished).await;
    // `Bash` is not an edit: it waits for the person.
    s.send(&id, "run it").await.unwrap();
    wait_status(&s, &id, SessionStatus::WaitingForApproval).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.store().session(&id).unwrap().unwrap().status, SessionStatus::WaitingForApproval);
}

#[tokio::test]
async fn fr_l16a_plan_reaches_the_start_request() {
    let s = sessions();
    let plans: Arc<Mutex<Vec<bool>>> = Arc::default();
    let log = plans.clone();
    s.add_start_config_hook(Arc::new(move |_rec, req| {
        log.lock().unwrap().push(req.plan);
        Ok(())
    }));
    let app = ember_server::api::router(s.clone());
    for mode in ["plan", "ask"] {
        let (_, body) = create(&app, "scripted", Some(mode)).await;
        s.send(body["id"].as_str().unwrap(), "hi").await.unwrap();
    }
    assert_eq!(*plans.lock().unwrap(), [true, false]);
}

/// An Antigravity adapter over the scripted agent (Antigravity takes no effort).
struct FakeAgy;

#[async_trait]
impl AgentAdapter for FakeAgy {
    fn kind(&self) -> AgentKind {
        AgentKind::Antigravity
    }
    async fn detect(&self) -> Detected {
        Detected { kind: AgentKind::Antigravity, installed: true, version: Some("test".into()) }
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        ScriptedAdapter.start(req, events).await
    }
}

#[tokio::test]
async fn fr_l16a_effort_is_stored_and_reaches_the_start_request() {
    let s = sessions();
    let efforts: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let log = efforts.clone();
    s.add_start_config_hook(Arc::new(move |_rec, req| {
        log.lock().unwrap().push(req.effort.clone());
        Ok(())
    }));
    let app = ember_server::api::router(s.clone());
    let mut body = json!({ "project": "p", "agent": "codex", "chat_mode": "agent", "cwd": std::env::temp_dir(), "effort": "Low" });
    let (st, got) = call(&app, Method::POST, "/api/sessions", Some(body.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{got}");
    assert_eq!(got["effort"], "Low");
    let id = got["id"].as_str().unwrap().to_string();
    let (_, read) = call(&app, Method::GET, &format!("/api/sessions/{id}"), None).await;
    assert_eq!(read["effort"], "Low");
    s.send(&id, "hi").await.unwrap();
    // The stored effort applies when the body has none.
    call(&app, Method::PUT, "/api/agents/codex/settings", Some(json!({ "effort": "High" }))).await;
    body.as_object_mut().unwrap().remove("effort");
    let (_, got) = call(&app, Method::POST, "/api/sessions", Some(body)).await;
    assert_eq!(got["effort"], "High");
    s.send(got["id"].as_str().unwrap(), "hi").await.unwrap();
    assert_eq!(*efforts.lock().unwrap(), [Some("Low".to_string()), Some("High".to_string())]);
}

#[tokio::test]
async fn fr_l16a_effort_for_an_agent_without_one_is_400() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let s = Sessions::new(store, vec![Arc::new(FakeAgy) as Arc<dyn AgentAdapter>]);
    let app = ember_server::api::router(s.clone());
    let body = json!({ "project": "p", "agent": "antigravity", "chat_mode": "agent", "cwd": std::env::temp_dir(), "effort": "High" });
    let (st, got) = call(&app, Method::POST, "/api/sessions", Some(body)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");
    let (st, got) = call(&app, Method::PUT, "/api/agents/antigravity/settings", Some(json!({ "effort": "High" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{got}");
    let bad = json!({ "project": "p", "agent": "antigravity", "chat_mode": "agent", "cwd": std::env::temp_dir(), "effort": "Max" });
    assert_eq!(call(&app, Method::POST, "/api/sessions", Some(bad)).await.0, StatusCode::BAD_REQUEST);
    assert!(s.store().sessions(None).unwrap().is_empty());
}
