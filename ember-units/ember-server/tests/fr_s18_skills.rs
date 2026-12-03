//! FR-S18 (#1242): skills of the CLI & Skill kind reach each harness in its own format, and a
//! skill set to ask is gated like an MCP call.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::mcp::McpRegistry;
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

#[derive(Clone)]
struct Recording(AgentKind, Arc<Mutex<HashMap<String, StartRequest>>>);

#[async_trait]
impl AgentAdapter for Recording {
    fn kind(&self) -> AgentKind {
        self.0
    }
    async fn detect(&self) -> Detected {
        ScriptedAdapter.detect().await
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        let id = req.env.iter().find(|(k, _)| k == "EMBER_SESSION_ID").map(|(_, v)| v.clone()).unwrap_or_default();
        self.1.lock().unwrap().insert(id, req.clone());
        ScriptedAdapter.start(req, events).await
    }
}

struct World {
    sessions: Arc<Sessions>,
    starts: Arc<Mutex<HashMap<String, StartRequest>>>,
    app: Router,
    dir: tempfile::TempDir,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let starts: Arc<Mutex<HashMap<String, StartRequest>>> = Default::default();
    let adapters: Vec<Arc<dyn AgentAdapter>> = [AgentKind::Scripted, AgentKind::ClaudeCode, AgentKind::Codex]
        .into_iter()
        .map(|k| Arc::new(Recording(k, starts.clone())) as Arc<dyn AgentAdapter>)
        .collect();
    let sessions = Sessions::new(store.clone(), adapters);
    let mut config = A2aConfig::new("http://127.0.0.1:1");
    config.cli_path = Some(PathBuf::from("/opt/ember/ember-a2a"));
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), config);
    a2a.install();
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    mcp.install(&sessions);
    ember_server::skills::install(store.clone(), &sessions, dir.path().join("runtime"));
    let app = ember_server::api::tools::router(store, mcp.clone())
        .merge(ember_server::skills::calls_router(a2a, sessions.clone(), mcp))
        .layer(axum::Extension(ember_server::owner::OwnerCaller { name: "owner".into() }));
    World { sessions, starts, app, dir }
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() })
}

/// A skill folder with a SKILL.md and one more file, registered under `name`.
async fn register(w: &World, name: &str) -> PathBuf {
    let folder = w.dir.path().join("src-skills").join(name);
    std::fs::create_dir_all(folder.join("scripts")).unwrap();
    std::fs::write(folder.join("SKILL.md"), format!("---\nname: {name}\ndescription: test\n---\n")).unwrap();
    std::fs::write(folder.join("scripts").join("run.sh"), "echo hi").unwrap();
    let body = json!({"id": format!("{name}-skill"), "name": name, "command": name, "kind_detail": "skill", "server_path": folder.to_str().unwrap()});
    assert_eq!(call(&w.app, "POST", "/api/tools/clis", None, Some(body)).await.0, StatusCode::CREATED);
    folder
}

async fn set(w: &World, name: &str, change: Value) {
    let uri = format!("/api/tools/clis/{name}-skill/access");
    assert_eq!(call(&w.app, "PUT", &uri, None, Some(change)).await.0, StatusCode::OK);
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

/// A started session of `agent` in `project`; returns its id and the start request.
async fn started(w: &World, agent: AgentKind, project: &str) -> (String, StartRequest) {
    let id = w
        .sessions
        .create(NewSession { chat_mode: ember_server::store::ChatMode::Agent, project: project.into(), agent, cwd: std::env::temp_dir(), model: None, title: "skills".into() })
        .unwrap()
        .id;
    w.sessions.send(&id, "start").await.unwrap();
    let s = w.sessions.clone();
    let sid = id.clone();
    wait_for("the scripted approval", || s.store().session(&sid).unwrap().unwrap().status == SessionStatus::WaitingForApproval).await;
    w.sessions.answer(&id, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    let req = w.starts.lock().unwrap().get(&id).cloned().expect("started");
    (id, req)
}

fn token(req: &StartRequest) -> String {
    req.env.iter().rev().find(|(k, _)| k == "EMBER_RUNTIME_TOKEN").map(|(_, v)| v.clone()).unwrap()
}

fn events(w: &World, id: &str) -> Vec<AgentEvent> {
    w.sessions.store().events_after(id, 0).unwrap().into_iter().map(|e| e.event).collect()
}

#[tokio::test]
async fn fr_s18_a_claude_code_session_gets_a_skills_directory_with_the_allowed_skills_only() {
    let w = world();
    let open = register(&w, "pdf").await;
    register(&w, "blocked").await;
    register(&w, "asked").await;
    set(&w, "pdf", json!({"scope": "default", "mode": "allow"})).await;
    set(&w, "blocked", json!({"scope": "project", "id": "acme", "mode": "deny"})).await;
    let (_, req) = started(&w, AgentKind::ClaudeCode, "acme").await;
    assert_eq!(req.plugin_dirs.len(), 1);
    let plugin = &req.plugin_dirs[0];
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(plugin.join(".claude-plugin/plugin.json")).unwrap()).unwrap();
    assert_eq!(manifest["name"], "ember-skills");
    // The whole folder is there, SKILL.md and its files.
    assert_eq!(std::fs::read_to_string(plugin.join("skills/pdf/SKILL.md")).unwrap(), std::fs::read_to_string(open.join("SKILL.md")).unwrap());
    assert!(plugin.join("skills/pdf/scripts/run.sh").is_file());
    // An ask skill is staged too, because its use is gated; a denied one is not there.
    assert!(plugin.join("skills/asked/SKILL.md").is_file());
    assert!(!plugin.join("skills/blocked").exists());
    assert!(req.skill_gate.as_deref().unwrap().ends_with("skill gate"));
    // Native format: no instruction list for Claude Code.
    assert!(req.instructions.as_deref().unwrap_or("").is_empty() || !req.instructions.as_deref().unwrap().contains("Agent skills available"));
    // The same skills in another project: the deny there removes only that one.
    let (_, other) = started(&w, AgentKind::ClaudeCode, "other").await;
    assert!(other.plugin_dirs[0].join("skills/blocked/SKILL.md").is_file());
}

#[tokio::test]
async fn fr_s18_a_skill_call_on_ask_waits_for_approval_and_deny_is_refused() {
    let w = world();
    register(&w, "pdf").await;
    set(&w, "pdf", json!({"scope": "default", "mode": "ask"})).await;
    let (id, req) = started(&w, AgentKind::ClaudeCode, "acme").await;
    let tok = token(&req);
    let ask = |call: &str, skill: &str| {
        let (app, tok) = (w.app.clone(), tok.clone());
        let body = json!({"call": call, "skill": skill});
        tokio::spawn(async move { call_post(&app, &tok, body).await })
    };

    let task = ask("t1", "pdf");
    wait_for("the held approval", || events(&w, &id).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { approval_id, .. } if approval_id == "ember-held:skill-t1"))).await;
    assert!(!task.is_finished(), "held until the person answers");
    let (tool, needs_person) = events(&w, &id)
        .into_iter()
        .find_map(|e| match e {
            AgentEvent::ApprovalRequested { approval_id, tool, needs_person, .. } if approval_id == "ember-held:skill-t1" => Some((tool, needs_person)),
            _ => None,
        })
        .unwrap();
    assert_eq!((tool.as_str(), needs_person), ("Skill", true));
    w.sessions.answer(&id, "ember-held:skill-t1", ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(done(task).await, json!({"decision": "allow"}));

    // The person says no.
    let task = ask("t2", "pdf");
    wait_for("the second approval", || events(&w, &id).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { approval_id, .. } if approval_id == "ember-held:skill-t2"))).await;
    w.sessions.answer(&id, "ember-held:skill-t2", ApprovalDecision::Deny).await.unwrap();
    assert_eq!(done(task).await, json!({"decision": "deny", "code": "person"}));

    // Deny at a level: refused at once, with no approval raised.
    set(&w, "pdf", json!({"scope": "session", "id": id.as_str(), "mode": "deny"})).await;
    let (_, v) = call_post(&w.app, &tok, json!({"call": "t3", "skill": "pdf"})).await;
    assert_eq!(v, json!({"decision": "deny", "code": "access"}));
    // Allow elsewhere does not loosen it, and a skill that is not registered is not Ember's.
    let (_, v) = call_post(&w.app, &tok, json!({"call": "t4", "skill": "mine"})).await;
    assert_eq!(v, json!({"decision": "unmanaged"}));
    // An access change while a call waits resolves it.
    set(&w, "pdf", json!({"scope": "session", "id": id.as_str(), "mode": null})).await;
    let task = ask("t5", "pdf");
    wait_for("the fifth approval", || events(&w, &id).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { approval_id, .. } if approval_id == "ember-held:skill-t5"))).await;
    set(&w, "pdf", json!({"scope": "default", "mode": "deny"})).await;
    assert_eq!(done(task).await, json!({"decision": "deny", "code": "access"}));
}

#[tokio::test]
async fn fr_s18_an_allow_skill_flipped_to_ask_is_held_on_its_next_call_and_to_deny_is_refused() {
    let w = world();
    register(&w, "pdf").await;
    set(&w, "pdf", json!({"scope": "default", "mode": "allow"})).await;
    // Allow at start: the skill is staged and the gate hook is installed all the same.
    let (id, req) = started(&w, AgentKind::ClaudeCode, "acme").await;
    assert!(req.plugin_dirs[0].join("skills/pdf/SKILL.md").is_file());
    assert!(req.skill_gate.is_some(), "the hook is there for an allow skill");
    let tok = token(&req);
    assert_eq!(call_post(&w.app, &tok, json!({"call": "a1", "skill": "pdf"})).await.1, json!({"decision": "allow"}));

    // Flipped to ask: the next call waits for approval.
    set(&w, "pdf", json!({"scope": "default", "mode": "ask"})).await;
    let (app, t) = (w.app.clone(), tok.clone());
    let task = tokio::spawn(async move { call_post(&app, &t, json!({"call": "a2", "skill": "pdf"})).await });
    wait_for("the held approval", || events(&w, &id).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { approval_id, .. } if approval_id == "ember-held:skill-a2"))).await;
    assert!(!task.is_finished());
    w.sessions.answer(&id, "ember-held:skill-a2", ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(done(task).await, json!({"decision": "allow"}));

    // Flipped to deny: refused, nothing raised.
    set(&w, "pdf", json!({"scope": "default", "mode": "deny"})).await;
    assert_eq!(call_post(&w.app, &tok, json!({"call": "a3", "skill": "pdf"})).await.1, json!({"decision": "deny", "code": "access"}));
    assert!(!events(&w, &id).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { approval_id, .. } if approval_id == "ember-held:skill-a3")));
}

async fn call_post(app: &Router, token: &str, body: Value) -> (StatusCode, Value) {
    call(app, "POST", "/api/a2a/skills/calls", Some(token), Some(body)).await
}

async fn done(task: tokio::task::JoinHandle<(StatusCode, Value)>) -> Value {
    let (status, v) = tokio::time::timeout(Duration::from_secs(10), task).await.expect("no answer").unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

#[tokio::test]
async fn fr_s18_a_harness_with_no_native_format_gets_the_list_as_the_fallback() {
    let w = world();
    let folder = register(&w, "pdf").await;
    register(&w, "asked").await;
    let blocked = register(&w, "blocked").await;
    set(&w, "pdf", json!({"scope": "default", "mode": "allow"})).await;
    set(&w, "blocked", json!({"scope": "agent", "id": "codex", "mode": "deny"})).await;
    let (_, req) = started(&w, AgentKind::Codex, "acme").await;
    assert!(req.plugin_dirs.is_empty() && req.skill_gate.is_none(), "no native format, no gate");
    let text = req.instructions.expect("the list");
    assert!(text.contains(folder.to_str().unwrap()), "{text}");
    // The denied skill is not listed (the word itself also names an A2A task status).
    assert!(!text.contains(blocked.to_str().unwrap()), "{text}");
    // A use that cannot be gated is listed with the ask-first note, not turned into deny.
    let asked_line = text.lines().find(|l| l.starts_with("- asked")).expect("the ask skill is listed");
    assert!(asked_line.contains("ask the person"), "{asked_line}");
    let pdf_line = text.lines().find(|l| l.starts_with("- pdf")).unwrap();
    assert!(!pdf_line.contains("ask the person"), "{pdf_line}");
}
