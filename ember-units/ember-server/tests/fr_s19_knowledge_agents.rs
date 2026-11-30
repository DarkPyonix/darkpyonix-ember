//! FR-S19 (3) (#1244, leader 2026-11-30): 에이전트 만들기. Each press on a 지식 conversation makes
//! another agent profile in its project, seeded from that conversation; the conversation lists
//! them, and a session started with one gets the conversation as reference context.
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

/// Codex underneath is the scripted agent; it records the instructions each start was given.
struct RecordingCodex(Arc<Mutex<Vec<Option<String>>>>);

#[async_trait]
impl AgentAdapter for RecordingCodex {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }
    async fn detect(&self) -> Detected {
        Detected { kind: AgentKind::Codex, installed: true, version: Some("test".into()) }
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        self.0.lock().unwrap().push(req.instructions.clone());
        ScriptedAdapter.start(req, events).await
    }
}

fn fixture() -> (Arc<Sessions>, Router, Arc<Mutex<Vec<Option<String>>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let store = Arc::new(Store::open_in_memory().unwrap());
    let s = Sessions::new(store, vec![Arc::new(RecordingCodex(seen.clone())) as Arc<dyn AgentAdapter>]);
    let app = ember_server::api::router(s.clone());
    (s, app, seen)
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

async fn create(app: &Router, project: &str, chat_mode: &str, extra: Value) -> (StatusCode, Value) {
    let mut b = json!({ "project": project, "agent": "codex", "cwd": std::env::temp_dir(), "chat_mode": chat_mode });
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        b[k] = v;
    }
    call(app, Method::POST, "/api/sessions", Some(b)).await
}

/// A 지식 conversation with a short transcript.
async fn knowledge(s: &Sessions, app: &Router) -> String {
    let (st, k) = create(app, "p", "knowledge", json!({ "title": "Release notes" })).await;
    assert_eq!(st, StatusCode::CREATED, "{k}");
    let id = k["id"].as_str().unwrap().to_string();
    s.store().append(&id, &AgentEvent::UserMessage { text: "What ships in 0.2?".into() }).unwrap();
    s.store().append(&id, &AgentEvent::AssistantMessage { text: "The sidebar animation and chat modes.".into() }).unwrap();
    id
}

async fn wait_started(seen: &Arc<Mutex<Vec<Option<String>>>>, n: usize) {
    for _ in 0..400 {
        if seen.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the agent was never started {n} times");
}

#[tokio::test]
async fn fr_s19_two_presses_make_two_agents_both_listed_on_the_conversation() {
    let (s, app, _) = fixture();
    let k = knowledge(&s, &app).await;
    let mut ids = vec![];
    for name in ["Notes helper", "Notes helper"] {
        let (st, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": name, "instructions": "Answer from the release notes." }))).await;
        assert_eq!(st, StatusCode::CREATED, "{a}");
        assert_eq!(a["project"], "p");
        assert_eq!(a["source_session"], k.as_str());
        assert_eq!(a["harness"], "codex");
        ids.push(a["id"].as_str().unwrap().to_string());
    }
    assert_ne!(ids[0], ids[1], "every press makes another profile");
    let (_, list) = call(&app, Method::GET, &format!("/api/sessions/{k}/agents"), None).await;
    let listed: Vec<_> = list["agents"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(listed, ids, "creation order");
    let (_, detail) = call(&app, Method::GET, &format!("/api/sessions/{k}"), None).await;
    assert_eq!(detail["agents"].as_array().unwrap().len(), 2, "the detail carries the list too");
}

#[tokio::test]
async fn fr_s19_a_session_of_either_agent_gets_the_conversation_as_reference() {
    let (s, app, seen) = fixture();
    let k = knowledge(&s, &app).await;
    let mut agents = vec![];
    for (name, ins) in [("One", "Be brief."), ("Two", "Be thorough.")] {
        let (_, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": name, "instructions": ins }))).await;
        agents.push((a["id"].as_str().unwrap().to_string(), ins));
    }
    for (n, (agent, ins)) in agents.iter().enumerate() {
        let (st, rec) = create(&app, "p", "agent", json!({ "agent_profile": agent })).await;
        assert_eq!(st, StatusCode::CREATED, "{rec}");
        let id = rec["id"].as_str().unwrap().to_string();
        s.send(&id, "hi").await.unwrap();
        wait_started(&seen, n + 1).await;
        let got = seen.lock().unwrap()[n].clone().expect("instructions were given");
        assert!(got.contains(ins), "the agent's own instructions: {got}");
        assert!(got.contains("What ships in 0.2?") && got.contains("The sidebar animation and chat modes."), "the conversation is the reference: {got}");
        assert!(got.contains("Release notes"), "the reference is named: {got}");
        for _ in 0..400 {
            if s.store().session(&id).unwrap().unwrap().status == SessionStatus::Finished {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn fr_s19_only_a_knowledge_conversation_makes_agents_and_names_are_checked() {
    let (s, app, _) = fixture();
    let k = knowledge(&s, &app).await;
    let (_, agent_conv) = create(&app, "p", "agent", json!({})).await;
    let aid = agent_conv["id"].as_str().unwrap();
    let ok = json!({ "name": "x", "instructions": "y" });
    let (st, _) = call(&app, Method::POST, &format!("/api/sessions/{aid}/agents"), Some(ok.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "an 에이전트 conversation has no agents to make");
    let (st, _) = call(&app, Method::POST, "/api/sessions/nope/agents", Some(ok.clone())).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    for bad in [json!({ "name": "  ", "instructions": "y" }), json!({ "name": "x\u{7}", "instructions": "y" }), json!({ "name": "x", "instructions": "z".repeat(20_001) })] {
        let (st, _) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    let (_, list) = call(&app, Method::GET, &format!("/api/sessions/{k}/agents"), None).await;
    assert!(list["agents"].as_array().unwrap().is_empty(), "nothing was made");
}

#[tokio::test]
async fn fr_s19_a_session_names_an_agent_of_its_own_project_in_agent_mode() {
    let (s, app, _) = fixture();
    let k = knowledge(&s, &app).await;
    let (_, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": "x", "instructions": "y" }))).await;
    let agent = a["id"].as_str().unwrap();
    let (st, _) = create(&app, "other", "agent", json!({ "agent_profile": agent })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "another project");
    let (st, _) = create(&app, "p", "knowledge", json!({ "agent_profile": agent })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "an agent runs as 에이전트");
    let (st, _) = create(&app, "p", "agent", json!({ "agent_profile": "nope" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "unknown agent");
}
