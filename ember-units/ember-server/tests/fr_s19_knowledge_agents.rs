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

/// Start a session of `agent` and wait until its start was recorded as the `n`th.
async fn start_session(s: &Sessions, app: &Router, seen: &Arc<Mutex<Vec<Option<String>>>>, agent: &str, n: usize) -> (String, String) {
    let (st, rec) = create(app, "p", "agent", json!({ "agent_profile": agent })).await;
    assert_eq!(st, StatusCode::CREATED, "{rec}");
    let id = rec["id"].as_str().unwrap().to_string();
    s.send(&id, "hi").await.unwrap();
    wait_started(seen, n).await;
    let got = seen.lock().unwrap()[n - 1].clone().expect("instructions were given");
    (id, got)
}

/// The reference path the instructions name.
fn named_path(instructions: &str) -> std::path::PathBuf {
    let marker = "in the file ";
    let at = instructions.find(marker).expect("the instructions name the file") + marker.len();
    let rest = &instructions[at..];
    std::path::PathBuf::from(rest[..rest.find(".md").expect("a .md file") + 3].to_string())
}

#[tokio::test]
async fn fr_s19_the_instructions_name_a_reference_file_holding_the_conversation() {
    let (s, app, seen) = fixture();
    let dir = tempfile::tempdir().unwrap();
    s.set_reference_dir(dir.path().to_path_buf());
    let k = knowledge(&s, &app).await;
    let mut agents = vec![];
    for (name, ins) in [("One", "Be brief."), ("Two", "Be thorough.")] {
        let (_, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": name, "instructions": ins }))).await;
        agents.push((a["id"].as_str().unwrap().to_string(), ins));
    }
    for (n, (agent, ins)) in agents.iter().enumerate() {
        let (_, got) = start_session(&s, &app, &seen, agent, n + 1).await;
        assert!(got.contains(ins), "the agent's own instructions: {got}");
        let path = named_path(&got);
        assert!(path.starts_with(dir.path()), "{path:?}");
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(file.contains("What ships in 0.2?") && file.contains("The sidebar animation and chat modes."), "{file}");
        assert!(!got.contains("What ships in 0.2?"), "the conversation is in the file, not the instructions");
    }
}

#[tokio::test]
async fn fr_s19_a_conversation_over_24000_characters_arrives_whole() {
    let (s, app, seen) = fixture();
    let dir = tempfile::tempdir().unwrap();
    s.set_reference_dir(dir.path().to_path_buf());
    let k = knowledge(&s, &app).await;
    let long = format!("START-{}-END", "x".repeat(30_000));
    s.store().append(&k, &AgentEvent::AssistantMessage { text: long.clone() }).unwrap();
    let (_, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": "Long", "instructions": "" }))).await;
    let (_, got) = start_session(&s, &app, &seen, a["id"].as_str().unwrap(), 1).await;
    let file = std::fs::read_to_string(named_path(&got)).unwrap();
    assert!(file.contains(&long), "the whole message is in the file");
    assert!(file.contains("What ships in 0.2?"), "and the first message, which a tail would have cut");
}

#[tokio::test]
async fn fr_s19_a_message_added_later_is_in_the_file_at_the_next_start() {
    let (s, app, seen) = fixture();
    let dir = tempfile::tempdir().unwrap();
    s.set_reference_dir(dir.path().to_path_buf());
    let k = knowledge(&s, &app).await;
    let (_, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": "Late", "instructions": "x" }))).await;
    let agent = a["id"].as_str().unwrap().to_string();
    let (_, first) = start_session(&s, &app, &seen, &agent, 1).await;
    assert!(!std::fs::read_to_string(named_path(&first)).unwrap().contains("ADDED-LATER"));
    s.store().append(&k, &AgentEvent::UserMessage { text: "ADDED-LATER".into() }).unwrap();
    let (_, second) = start_session(&s, &app, &seen, &agent, 2).await;
    assert!(std::fs::read_to_string(named_path(&second)).unwrap().contains("ADDED-LATER"));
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

/// First-class: the project's agents and the Agents screen list every made agent with the
/// conversation it came from.
#[tokio::test]
async fn fr_s19_made_agents_are_listed_by_project_with_their_source() {
    let (s, app, _) = fixture();
    let k = knowledge(&s, &app).await;
    let (_, a) = call(&app, Method::POST, &format!("/api/sessions/{k}/agents"), Some(json!({ "name": "Notes", "instructions": "" }))).await;
    let (st, all) = call(&app, Method::GET, "/api/knowledge-agents", None).await;
    assert_eq!(st, StatusCode::OK);
    let row = &all["agents"][0];
    assert_eq!((row["id"].clone(), row["source_session"].clone(), row["source_title"].clone()), (a["id"].clone(), json!(k), json!("Release notes")));
    let (_, mine) = call(&app, Method::GET, "/api/knowledge-agents?project=p", None).await;
    assert_eq!(mine["agents"].as_array().unwrap().len(), 1);
    let (_, other) = call(&app, Method::GET, "/api/knowledge-agents?project=other", None).await;
    assert!(other["agents"].as_array().unwrap().is_empty());
}
