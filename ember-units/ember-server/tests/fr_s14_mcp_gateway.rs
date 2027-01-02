//! FR-S14 (#1231): per-use ask for MCP tools through the Ember MCP gateway, with a scripted
//! session, the real call route and the real `ember-a2a mcp gateway` in front of an MCP server.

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
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, McpServer, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::mcp::gateway::{DENIED_ACCESS, DENIED_PERSON, UNAVAILABLE};
use ember_server::mcp::{McpRegistry, NewMcp};
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tower::ServiceExt;

const A2A_BIN: &str = env!("CARGO_BIN_EXE_ember-a2a");

#[derive(Clone, Default)]
struct Recording(Arc<Mutex<HashMap<String, StartRequest>>>);

#[async_trait]
impl AgentAdapter for Recording {
    fn kind(&self) -> AgentKind {
        AgentKind::Scripted
    }
    async fn detect(&self) -> Detected {
        ScriptedAdapter.detect().await
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        let id = req.env.iter().find(|(k, _)| k == "EMBER_SESSION_ID").map(|(_, v)| v.clone());
        self.0.lock().unwrap().insert(id.unwrap_or_default(), req.clone());
        ScriptedAdapter.start(req, events).await
    }
}

impl Recording {
    fn request(&self, session: &str) -> StartRequest {
        self.0.lock().unwrap().get(session).cloned().unwrap_or_else(|| panic!("session {session} never started"))
    }
    fn token(&self, session: &str) -> String {
        env_of(&self.request(session).env, "EMBER_RUNTIME_TOKEN")
    }
}

fn env_of(env: &[(String, String)], name: &str) -> String {
    env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default()
}

struct World {
    sessions: Arc<Sessions>,
    agents: Recording,
    mcp: Arc<McpRegistry>,
    app: Router,
    _dir: tempfile::TempDir,
}

fn world(url: &str) -> World {
    world_with_mcp_credentials(url, None)
}

fn world_with_mcp_credentials(url: &str, credentials: Option<&str>) -> World {
    let dir = tempfile::tempdir().unwrap();
    if let Some(credentials) = credentials {
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        use std::io::Write;
        file.open(dir.path().join("mcp-http-credentials.json")).unwrap().write_all(credentials.as_bytes()).unwrap();
    }
    let store = Arc::new(Store::open_in_memory().unwrap());
    let agents = Recording::default();
    let sessions = Sessions::new(store.clone(), vec![Arc::new(agents.clone()) as Arc<dyn AgentAdapter>]);
    let mut config = A2aConfig::new(url);
    config.cli_path = Some(PathBuf::from(A2A_BIN));
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), config);
    a2a.install();
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    mcp.install(&sessions);
    let app = ember_server::api::tools::router(store, mcp.clone())
        .merge(ember_server::mcp::api::router(mcp.clone()))
        .merge(ember_server::mcp::calls::router(a2a, sessions.clone(), mcp.clone()))
        .layer(axum::Extension(ember_server::owner::OwnerCaller { name: "owner".into() }));
    World { sessions, agents, mcp, app, _dir: dir }
}

fn add(w: &World, body: Value) -> String {
    w.mcp.add(serde_json::from_value::<NewMcp>(body).unwrap()).unwrap().id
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

/// A session whose agent runs, with its first scripted turn finished.
async fn started(w: &World) -> String {
    let id = w
        .sessions
        .create(NewSession { chat_mode: ember_server::store::ChatMode::Agent,
            project: "acme".into(),
            agent: AgentKind::Scripted,
            cwd: std::env::temp_dir(),
            model: None,
            title: "gateway".into(),
        })
        .unwrap()
        .id;
    w.sessions.send(&id, "start").await.unwrap();
    let s = w.sessions.clone();
    let sid = id.clone();
    wait_for("the scripted approval", || s.store().session(&sid).unwrap().unwrap().status == SessionStatus::WaitingForApproval).await;
    w.sessions.answer(&id, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    wait_for("the first turn", || s.store().session(&sid).unwrap().unwrap().status == SessionStatus::Finished).await;
    id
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
    let v = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
    (status, v)
}

async fn set_access(w: &World, server: &str, change: Value) {
    let (status, _) = call(&w.app, "PUT", &format!("/api/tools/mcp_servers/{server}/access"), None, Some(change)).await;
    assert_eq!(status, StatusCode::OK);
}

/// `POST /api/a2a/mcp/calls` in the background: it may be held for an approval.
fn ask(w: &World, token: &str, server: &str, call_id: &str, tool: &str) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    let (app, token) = (w.app.clone(), token.to_string());
    let body = json!({ "server": server, "call": call_id, "tool": tool, "arguments": { "q": "ember" } });
    tokio::spawn(async move { call(&app, "POST", "/api/a2a/mcp/calls", Some(&token), Some(body)).await })
}

async fn answer_of(task: tokio::task::JoinHandle<(StatusCode, Value)>) -> Value {
    let (status, v) = tokio::time::timeout(Duration::from_secs(10), task).await.expect("no answer").unwrap();
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

fn events(w: &World, id: &str) -> Vec<AgentEvent> {
    w.sessions.store().events_after(id, 0).unwrap().into_iter().map(|e| e.event).collect()
}

fn requested(w: &World, id: &str, approval_id: &str) -> Option<(String, Value, bool)> {
    events(w, id).into_iter().find_map(|e| match e {
        AgentEvent::ApprovalRequested { approval_id: a, tool, input, needs_person, .. } if a == approval_id => {
            Some((tool, input, needs_person))
        }
        _ => None,
    })
}

async fn wait_held(w: &World, id: &str, approval_id: &str) {
    wait_for(approval_id, || requested(w, id, approval_id).is_some()).await;
}

fn withdrawn(w: &World, id: &str, approval_id: &str) -> bool {
    events(w, id).iter().any(|e| matches!(e, AgentEvent::PromptWithdrawn { prompt_id } if prompt_id == approval_id))
}

fn resolved(w: &World, id: &str, approval_id: &str) -> Option<ApprovalDecision> {
    events(w, id).into_iter().find_map(|e| match e {
        AgentEvent::ApprovalResolved { approval_id: a, decision, .. } if a == approval_id => Some(decision),
        _ => None,
    })
}

#[tokio::test]
async fn fr_s14_every_scoped_server_starts_behind_the_gateway_with_its_allow_rule() {
    let w = world("http://127.0.0.1:8740");
    let open = add(&w, json!({"name": "open", "command": "open-mcp", "args": ["--stdio"], "env": {"OPEN_KEY": "open-secret"}}));
    let asked = add(&w, json!({"name": "asked", "command": "asked-mcp"}));
    let blocked = add(&w, json!({"name": "blocked", "command": "blocked-mcp"}));
    set_access(&w, &asked, json!({"scope": "project", "id": "acme", "mode": "ask"})).await;
    set_access(&w, &blocked, json!({"scope": "agent", "id": "scripted", "mode": "deny"})).await;
    let id = started(&w).await;
    let req = w.agents.request(&id);
    // Deny included: the gateway refuses its calls, and a later allow needs no restart.
    let names: Vec<&str> = req.mcp_servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["asked", "blocked", "open"]);
    assert_eq!(req.allowed_tools, ["mcp__asked__*", "mcp__blocked__*", "mcp__open__*"]);
    let server: &McpServer = req.mcp_servers.iter().find(|s| s.name == "open").unwrap();
    assert_eq!(server.command, A2A_BIN);
    assert_eq!(server.args, ["mcp", "gateway", open.as_str(), "--", "open-mcp", "--stdio"]);
    assert_eq!(env_of(&server.env, "OPEN_KEY"), "open-secret");
    assert_eq!(env_of(&server.env, "EMBER_URL"), "http://127.0.0.1:8740");
    assert_eq!(env_of(&server.env, "EMBER_RUNTIME_TOKEN"), w.agents.token(&id));
    assert!(!server.args.iter().any(|a| a.contains("open-secret")), "a secret is never an argument");
}

#[tokio::test]
async fn fr_s14_an_asked_call_waits_for_the_sessions_approval_and_a_denial_reaches_the_agent() {
    let w = world("http://127.0.0.1:1");
    let server = add(&w, json!({"name": "search", "command": "search-mcp"}));
    set_access(&w, &server, json!({"scope": "default", "mode": "ask"})).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);

    // Allow once.
    let task = ask(&w, &token, &server, "c1", "find");
    wait_held(&w, &id, "ember-held:c1").await;
    let (tool, input, needs_person) = requested(&w, &id, "ember-held:c1").unwrap();
    assert_eq!(tool, "mcp__search__find");
    assert!(needs_person, "only a person answers the owner's ask");
    assert_eq!(input["server"], "search");
    assert_eq!(input["tool"], "find");
    assert_eq!(input["arguments"], json!({"q": "ember"}));
    assert_eq!(input["allow_always"], false);
    assert!(input["note"].as_str().unwrap().contains("search"));
    assert!(!task.is_finished(), "held until answered");
    w.sessions.answer(&id, "ember-held:c1", ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "allow"}));
    assert_eq!(resolved(&w, &id, "ember-held:c1"), Some(ApprovalDecision::AllowOnce));

    // Deny.
    let task = ask(&w, &token, &server, "c2", "find");
    wait_held(&w, &id, "ember-held:c2").await;
    w.sessions.answer(&id, "ember-held:c2", ApprovalDecision::Deny).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "person"}));

    // "Allow always" is one use: recorded and answered as allow once.
    let task = ask(&w, &token, &server, "c3", "find");
    wait_held(&w, &id, "ember-held:c3").await;
    w.sessions.answer(&id, "ember-held:c3", ApprovalDecision::AllowAlways).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "allow"}));
    assert_eq!(resolved(&w, &id, "ember-held:c3"), Some(ApprovalDecision::AllowOnce));

    // Approve-everything does not answer the owner's ask.
    w.sessions.set_approve_all(&id, true).await.unwrap();
    let task = ask(&w, &token, &server, "c4", "find");
    wait_held(&w, &id, "ember-held:c4").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!task.is_finished(), "approve-everything left it waiting");
    assert_eq!(resolved(&w, &id, "ember-held:c4"), None);
    w.sessions.answer(&id, "ember-held:c4", ApprovalDecision::Deny).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "person"}));

    // The same call id twice is refused while the first waits; another session cannot answer it.
    let task = ask(&w, &token, &server, "c5", "find");
    wait_held(&w, &id, "ember-held:c5").await;
    let (status, _) = answer_of_raw(ask(&w, &token, &server, "c5", "find")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let other = started(&w).await;
    assert!(w.sessions.answer(&other, "ember-held:c5", ApprovalDecision::AllowOnce).await.is_err());
    w.sessions.answer(&id, "ember-held:c5", ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "allow"}));

    // No token, no decision.
    let (status, _) = call(&w.app, "POST", "/api/a2a/mcp/calls", None, Some(json!({"server": server, "call": "c6", "tool": "find"}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

async fn answer_of_raw(task: tokio::task::JoinHandle<(StatusCode, Value)>) -> (StatusCode, Value) {
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("no answer").unwrap()
}

#[tokio::test]
async fn fr_s14a_a_live_session_override_does_not_change_a_sibling_conversation() {
    let w = world("http://127.0.0.1:1");
    let server = add(&w, json!({"name": "tool", "command": "mcp-tool"}));
    let first = started(&w).await;
    let second = started(&w).await;
    let first_token = w.agents.token(&first);
    let second_token = w.agents.token(&second);

    set_access(&w, &server, json!({"scope": "session", "id": first, "mode": "deny"})).await;
    assert_eq!(answer_of(ask(&w, &first_token, &server, "first", "read")).await,
        json!({"decision": "deny", "code": "access"}));
    assert_eq!(answer_of(ask(&w, &second_token, &server, "second", "read")).await,
        json!({"decision": "allow"}));

    set_access(&w, &server, json!({"scope": "session", "id": first, "mode": null})).await;
    assert_eq!(answer_of(ask(&w, &first_token, &server, "reset", "read")).await,
        json!({"decision": "allow"}));
}

#[tokio::test]
async fn fr_s14_a_session_level_change_applies_to_the_running_agents_next_call() {
    let w = world("http://127.0.0.1:1");
    let server = add(&w, json!({"name": "files", "command": "files-mcp"}));
    let id = started(&w).await;
    let token = w.agents.token(&id);

    // The MCP default (allow): no approval.
    assert_eq!(answer_of(ask(&w, &token, &server, "a1", "read")).await, json!({"decision": "allow"}));
    assert!(requested(&w, &id, "ember-held:a1").is_none());

    // Ask for this session only, set while the agent runs.
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "ask"})).await;
    let task = ask(&w, &token, &server, "a2", "read");
    wait_held(&w, &id, "ember-held:a2").await;
    w.sessions.answer(&id, "ember-held:a2", ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "allow"}));

    // A deny set while an approval waits answers it at once; the person's late allow finds
    // nothing waiting.
    let task = ask(&w, &token, &server, "a3", "read");
    wait_held(&w, &id, "ember-held:a3").await;
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "deny"})).await;
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "access"}));
    assert!(w.sessions.answer(&id, "ember-held:a3", ApprovalDecision::AllowOnce).await.is_err());

    // Deny: refused at once, nothing asked.
    assert_eq!(answer_of(ask(&w, &token, &server, "a4", "read")).await, json!({"decision": "deny", "code": "access"}));
    assert!(requested(&w, &id, "ember-held:a4").is_none());

    // Reset: the default applies again. The agent was never restarted.
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": null})).await;
    assert_eq!(answer_of(ask(&w, &token, &server, "a5", "read")).await, json!({"decision": "allow"}));

    // Deny to allow, live: the server was attached at the start whatever its mode.
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "deny"})).await;
    assert_eq!(answer_of(ask(&w, &token, &server, "a6", "read")).await, json!({"decision": "deny", "code": "access"}));
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "allow"})).await;
    assert_eq!(answer_of(ask(&w, &token, &server, "a7", "read")).await, json!({"decision": "allow"}));
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": null})).await;

    // A change while a call is held resolves it at once, from any level, and withdraws the
    // approval: to deny answers it as denied, to allow releases it, and another ask keeps it.
    set_access(&w, &server, json!({"scope": "default", "mode": "ask"})).await;
    let task = ask(&w, &token, &server, "h1", "read");
    wait_held(&w, &id, "ember-held:h1").await;
    set_access(&w, &server, json!({"scope": "project", "id": "acme", "mode": "ask"})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!task.is_finished(), "still ask: still waiting");
    set_access(&w, &server, json!({"scope": "project", "id": "acme", "mode": "deny"})).await;
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "access"}));
    assert!(withdrawn(&w, &id, "ember-held:h1"));
    assert_eq!(resolved(&w, &id, "ember-held:h1"), None);
    set_access(&w, &server, json!({"scope": "project", "id": "acme", "mode": null})).await;

    let task = ask(&w, &token, &server, "h2", "read");
    wait_held(&w, &id, "ember-held:h2").await;
    set_access(&w, &server, json!({"scope": "agent", "id": "scripted", "mode": "allow"})).await;
    assert_eq!(answer_of(task).await, json!({"decision": "allow"}));
    assert!(withdrawn(&w, &id, "ember-held:h2"));
    set_access(&w, &server, json!({"scope": "agent", "id": "scripted", "mode": null})).await;

    let task = ask(&w, &token, &server, "h3", "read");
    wait_held(&w, &id, "ember-held:h3").await;
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "deny"})).await;
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "access"}));
    assert!(withdrawn(&w, &id, "ember-held:h3"));
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": null})).await;

    // Switched off while held: unavailable at once.
    let task = ask(&w, &token, &server, "h4", "read");
    wait_held(&w, &id, "ember-held:h4").await;
    w.mcp.update(&server, serde_json::from_value(json!({"enabled": false})).unwrap()).unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "unavailable"}));
    assert!(withdrawn(&w, &id, "ember-held:h4"));
    w.mcp.update(&server, serde_json::from_value(json!({"enabled": true})).unwrap()).unwrap();

    // A server out of the session's scope is unavailable.
    w.mcp.update(&server, serde_json::from_value(json!({"scope": "project:other"})).unwrap()).unwrap();
    assert_eq!(answer_of(ask(&w, &token, &server, "a8", "read")).await, json!({"decision": "deny", "code": "unavailable"}));
}

#[tokio::test]
async fn fr_s14_a_cancelled_call_a_dropped_request_and_an_ended_run_withdraw_the_approval() {
    let w = world("http://127.0.0.1:1");
    let server = add(&w, json!({"name": "slow", "command": "slow-mcp"}));
    set_access(&w, &server, json!({"scope": "default", "mode": "ask"})).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);

    // The agent cancels: the gateway's DELETE withdraws it, and the held request ends.
    let task = ask(&w, &token, &server, "w1", "wait");
    wait_held(&w, &id, "ember-held:w1").await;
    let (status, _) = call(&w.app, "DELETE", "/api/a2a/mcp/calls/w1", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "unavailable"}));
    assert!(withdrawn(&w, &id, "ember-held:w1"));
    assert!(w.sessions.answer(&id, "ember-held:w1", ApprovalDecision::AllowOnce).await.is_err(), "no longer waiting");

    // Another session's token cannot withdraw it.
    let other = started(&w).await;
    let task = ask(&w, &token, &server, "w2", "wait");
    wait_held(&w, &id, "ember-held:w2").await;
    let (status, _) = call(&w.app, "DELETE", "/api/a2a/mcp/calls/w2", Some(&w.agents.token(&other)), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!withdrawn(&w, &id, "ember-held:w2"));

    // The request goes away (the gateway died): withdrawn.
    task.abort();
    wait_for("the dropped request's withdrawal", || withdrawn(&w, &id, "ember-held:w2")).await;

    // The agent run ends: withdrawn, and the held request ends.
    let task = ask(&w, &token, &server, "w3", "wait");
    wait_held(&w, &id, "ember-held:w3").await;
    w.sessions.release(&id).await.unwrap();
    assert_eq!(answer_of(task).await, json!({"decision": "deny", "code": "unavailable"}));
    assert!(withdrawn(&w, &id, "ember-held:w3"));

    // One stored by a previous server, with nobody waiting: withdrawn at the next start, and
    // never handed to the agent as its own.
    let stale = AgentEvent::ApprovalRequested {
        approval_id: "ember-held:old".into(),
        tool: "mcp__slow__wait".into(),
        input: json!({}),
        needs_person: true,
        no_allow_once: false,
    };
    w.sessions.record_event(&id, &stale).unwrap();
    w.sessions.send(&id, "again").await.unwrap();
    assert!(withdrawn(&w, &id, "ember-held:old"));
}

/// One JSON-RPC frame from the gateway's stdout, within a few seconds.
async fn frame(out: &mut BufReader<tokio::process::ChildStdout>) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(20), out.read_line(&mut line)).await.expect("no frame").unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("not a frame ({e}): {line:?}"))
}

#[tokio::test]
async fn fr_s14_the_gateway_binary_asks_before_forwarding_a_call_to_the_mcp_server() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let w = world(&url);
    let app = w.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // The fake MCP server: the in-tree `ember` server (`list_agents`), which answers from the
    // Ember variables it gets. The gateway gives it none, so its answer also shows that.
    let server = add(&w, json!({"name": "peer", "command": A2A_BIN, "args": ["mcp", "ember"]}));
    set_access(&w, &server, json!({"scope": "default", "mode": "ask"})).await;
    let id = started(&w).await;
    let entry = w.agents.request(&id).mcp_servers.into_iter().find(|s| s.name == "peer").unwrap();

    let mut child = tokio::process::Command::new(&entry.command)
        .args(&entry.args)
        .envs(entry.env.iter().cloned())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    async fn send(stdin: &mut tokio::process::ChildStdin, v: Value) {
        stdin.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }

    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}})).await;
    let init = frame(&mut out).await;
    assert_eq!(init["id"], 1);
    assert!(init["result"].is_object(), "{init}");
    send(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
    let list = frame(&mut out).await;
    assert!(list["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "list_agents"), "{list}");
    assert!(events(&w, &id).iter().all(|e| !matches!(e, AgentEvent::ApprovalRequested { tool, .. } if tool.starts_with("mcp__peer"))), "only tools/call is asked");

    // Allowed once: the call reaches the server, which got no Ember variables.
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})).await;
    let held = || {
        events(&w, &id).into_iter().rev().find_map(|e| match e {
            AgentEvent::ApprovalRequested { approval_id, tool, .. } if tool == "mcp__peer__list_agents" => Some(approval_id),
            _ => None,
        })
    };
    wait_for("the gateway's approval", || held().is_some()).await;
    let first = held().unwrap();
    w.sessions.answer(&id, &first, ApprovalDecision::AllowOnce).await.unwrap();
    let result = frame(&mut out).await;
    assert_eq!(result["id"], 3);
    let text = result["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("only work inside an Ember agent session"), "{result}");

    // Denied: the gateway answers with a tool error; the server never sees the call.
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})).await;
    wait_for("the second approval", || held().is_some_and(|a| a != first)).await;
    let second = held().unwrap();
    w.sessions.answer(&id, &second, ApprovalDecision::Deny).await.unwrap();
    let denied = frame(&mut out).await;
    assert_eq!(denied, json!({"jsonrpc": "2.0", "id": 4, "result": {"content": [{"type": "text", "text": DENIED_PERSON}], "isError": true}}));

    // Cancelled while held: withdrawn, and no answer for it; the next call still works.
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})).await;
    wait_for("the third approval", || held().is_some_and(|a| a != second)).await;
    let third = held().unwrap();
    send(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 5}})).await;
    wait_for("the cancelled call's withdrawal", || withdrawn(&w, &id, &third)).await;
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "allow"})).await;
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})).await;
    assert_eq!(frame(&mut out).await["id"], 6, "the cancelled call got no answer; the allowed one passed unasked");

    // Deny: tools/list stays as the server reports it, and each call is refused by the gateway.
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "deny"})).await;
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 8, "method": "tools/list"})).await;
    let list = frame(&mut out).await;
    assert!(list["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "list_agents"), "{list}");
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})).await;
    assert_eq!(frame(&mut out).await["result"]["content"][0]["text"], DENIED_ACCESS);
    set_access(&w, &server, json!({"scope": "session", "id": id, "mode": "allow"})).await;

    // Off for this session: unavailable, said by the gateway in its own words.
    w.mcp.update(&server, serde_json::from_value(json!({"enabled": false})).unwrap()).unwrap();
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}})).await;
    assert_eq!(frame(&mut out).await["result"]["content"][0]["text"], UNAVAILABLE);

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.expect("the gateway exits with its input").unwrap();
    assert!(status.success(), "{status:?}");
}

#[tokio::test]
async fn fr_s14_http_mcp_registration_validates_endpoints_and_redacts_credential_aliases() {
    let w = world("http://127.0.0.1:1");
    for url in [
        "file:///usr/local/share/mcp",
        "http://mcp.example.com/mcp",
        "https://name:password@mcp.example.com/mcp",
        "https://mcp.example.com/mcp?token=secret",
        "https://mcp.example.com/mcp#fragment",
    ] {
        let (status, _) = call(&w.app, "POST", "/api/mcp", None, Some(json!({
            "name": "invalid", "transport": "http", "url": url,
        }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let remote = "https://mcp.example.com/mcp";
    let (status, created) = call(&w.app, "POST", "/api/mcp", None, Some(json!({
        "name": "remote", "transport": "http", "url": remote,
    }))).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["transport"], "http");
    assert_eq!(created["url"], remote);

    let id = created["id"].as_str().unwrap();
    let (status, listed) = call(&w.app, "GET", &format!("/api/mcp/{id}"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    // The owner's write is answered with the arguments, a read with their number only.
    let mut read = created.clone();
    assert_eq!(read.as_object_mut().unwrap().remove("args"), Some(json!([])));
    read["arg_count"] = json!(0);
    assert_eq!(listed, read);

    let (status, _) = call(&w.app, "POST", "/api/mcp", None, Some(json!({
        "name": "missing-credential", "transport": "http", "url": remote, "credential": "unknown",
    }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(&w.app, "POST", &format!("/api/a2a/mcp/http/{id}"), None, Some(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
    }))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn fr_s14_http_mcp_reuses_live_access_and_relays_json_and_sse() {
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::Json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Provider {
        forwarded: AtomicUsize,
        initializes: AtomicUsize,
        redirected: AtomicUsize,
    }

    async fn upstream(
        State(provider): State<Arc<Provider>>,
        headers: HeaderMap,
        Json(message): Json<Value>,
    ) -> axum::response::Response {
        assert_eq!(headers["accept"], "application/json, text/event-stream");
        assert_eq!(headers["authorization"], "Bearer provisioned-test-secret");
        let id = &message["id"];
        match message["method"].as_str().unwrap() {
            "initialize" => {
                provider.initializes.fetch_add(1, Ordering::SeqCst);
                (
                [("mcp-session-id", "provider-session")],
                Json(json!({
                    "jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fixture", "version": "1"}
                    }
                }))
                ).into_response()
            }
            method => {
                assert_eq!(headers["mcp-session-id"], "provider-session");
                assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
                match method {
                    "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                    "tools/list" if id == 5 => StatusCode::NOT_FOUND.into_response(),
                    "tools/list" => Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": []}})).into_response(),
                    "tools/call" => {
                        provider.forwarded.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(id, 2, "only the approved request reaches the provider");
                        (
                            [("content-type", "text/event-stream")],
                            "id: resume-2\r\ndata:\r\n\r\n",
                        ).into_response()
                    }
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }
        }
    }

    async fn stream(headers: HeaderMap) -> axum::response::Response {
        assert_eq!(headers["authorization"], "Bearer provisioned-test-secret");
        assert_eq!(headers["mcp-session-id"], "provider-session");
        assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
        if headers.get("last-event-id").is_none() {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        assert_eq!(headers["last-event-id"], "resume-2");
        let result = json!({
            "jsonrpc": "2.0", "id": 2, "result": {
                "content": [{ "type": "text", "text": "forwarded" }]
            }
        });
        (
            [("content-type", "text/event-stream")],
            format!("event: message\r\ndata: {result}\r\n\r\n"),
        ).into_response()
    }

    async fn redirect() -> impl IntoResponse {
        (StatusCode::TEMPORARY_REDIRECT, [("location", "/trap")])
    }

    async fn trap(State(provider): State<Arc<Provider>>) -> StatusCode {
        provider.redirected.fetch_add(1, Ordering::SeqCst);
        StatusCode::NO_CONTENT
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}/mcp", upstream_listener.local_addr().unwrap());
    let provider = Arc::new(Provider::default());
    let upstream_app = Router::new()
        .route("/mcp", post(upstream).get(stream))
        .route("/redirect", post(redirect))
        .route("/trap", post(trap))
        .with_state(provider.clone());
    tokio::spawn(async move { axum::serve(upstream_listener, upstream_app).await.unwrap() });
    let w = world_with_mcp_credentials(&url, Some(r#"{"fixture":"provisioned-test-secret"}"#));
    let app = w.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (status, entry) = call(&w.app, "POST", "/api/mcp", None, Some(json!({
        "name": "remote", "transport": "http", "url": upstream_url, "credential": "fixture",
    }))).await;
    assert_eq!(status, StatusCode::CREATED, "{entry}");
    assert!(entry.get("credential").is_none());
    let server = entry["id"].as_str().unwrap();
    set_access(&w, server, json!({"scope": "default", "mode": "ask"})).await;

    let id = started(&w).await;
    let start = w.agents.request(&id).mcp_servers.into_iter().find(|s| s.name == "remote").unwrap();
    assert!(!start.args.iter().any(|a| a.contains("fixture") || a.contains(&upstream_url)));
    assert!(!start.env.iter().any(|(_, value)| value.contains("provisioned-test-secret")));
    let mut child = tokio::process::Command::new(&start.command)
        .args(&start.args)
        .envs(start.env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    async fn send(stdin: &mut tokio::process::ChildStdin, value: Value) {
        stdin.write_all(format!("{value}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }
    send(&mut stdin, json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}},
    })).await;
    assert_eq!(frame(&mut out).await["result"]["protocolVersion"], "2025-11-25");
    send(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    let tool = |id| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "read", "arguments": {}}});
    send(&mut stdin, tool(2)).await;
    let held = || events(&w, &id).into_iter().rev().find_map(|e| match e {
        AgentEvent::ApprovalRequested { approval_id, tool, .. } if tool == "mcp__remote__read" => Some(approval_id),
        _ => None,
    });
    wait_for("the HTTP MCP approval", || held().is_some()).await;
    assert_eq!(provider.forwarded.load(Ordering::SeqCst), 0);
    let approval = held().unwrap();
    w.sessions.answer(&id, &approval, ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(frame(&mut out).await["result"]["content"][0]["text"], "forwarded");
    assert_eq!(provider.forwarded.load(Ordering::SeqCst), 1, "stream recovery must never replay the tool POST");

    send(&mut stdin, tool(3)).await;
    wait_for("a second HTTP MCP approval", || held().is_some_and(|a| a != approval)).await;
    let cancelled = held().unwrap();
    send(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3}})).await;
    wait_for("withdrawal of the HTTP MCP approval", || withdrawn(&w, &id, &cancelled)).await;

    set_access(&w, server, json!({"scope": "session", "id": id, "mode": "deny"})).await;
    send(&mut stdin, tool(4)).await;
    let denied = frame(&mut out).await;
    assert_eq!(denied["id"], 4);
    assert_eq!(denied["result"]["content"][0]["text"], DENIED_ACCESS);
    assert_eq!(provider.forwarded.load(Ordering::SeqCst), 1, "stream recovery must never replay the tool POST");

    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"})).await;
    let lost = frame(&mut out).await;
    assert_eq!(lost["id"], 5);
    assert!(lost.get("error").is_some(), "{lost}");
    assert_eq!(provider.initializes.load(Ordering::SeqCst), 2, "expired MCP sessions reinitialize");
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 6, "method": "tools/list"})).await;
    assert_eq!(frame(&mut out).await, json!({"jsonrpc": "2.0", "id": 6, "result": {"tools": []}}));

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.expect("gateway closes").unwrap();
    assert!(status.success(), "{status:?}");

    // A bridge with old upstream session headers cannot send them to an edited endpoint.
    // A fresh bridge can initialize the new endpoint, but Ember does not follow its redirects.
    let client = reqwest::Client::new();
    let relay = format!("{url}/api/a2a/mcp/http/{server}");
    let token = w.agents.token(&id);
    let initialize = || client.post(&relay).bearer_auth(&token).json(&json!({
        "jsonrpc": "2.0", "id": 7, "method": "initialize",
    }));
    let initial = initialize().send().await.unwrap();
    assert_eq!(initial.status(), StatusCode::OK);
    let target = initial.headers()["x-ember-mcp-target"].clone();
    let (_, updated) = call(&w.app, "PATCH", &format!("/api/mcp/{server}"), None, Some(json!({
        "url": upstream_url.replace("/mcp", "/redirect"),
    }))).await;
    assert!(updated["url"].as_str().unwrap().ends_with("/redirect"));
    let stale = client.post(&relay).bearer_auth(&token)
        .header("x-ember-mcp-target", target)
        .header("mcp-session-id", "provider-session")
        .json(&json!({"jsonrpc": "2.0", "id": 8, "method": "tools/list"}))
        .send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(initialize().send().await.unwrap().status(), StatusCode::BAD_GATEWAY);
    assert_eq!(provider.redirected.load(Ordering::SeqCst), 0);

}
