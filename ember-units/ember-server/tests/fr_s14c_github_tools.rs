//! FR-S14c (#1371): the GitHub integration reaches a session's agent as the MCP tool set
//! `ember-<integration id>` through the Ember MCP gateway, answered by ember-server with the
//! connection the server holds (INTENT D65).
//!
//! Written before the implementation; it does not compile until `ember_server::integrations`
//! exists. Contract fixed here:
//! - a registered `github` integration is attached to every session at its start as the MCP
//!   server `ember-<id>`, run by `ember-a2a mcp gateway --integration <id>`, with no credential in
//!   its arguments or environment;
//! - `GET /api/a2a/integrations/{id}/tools` (runtime token) lists the tools, each with `write`;
//! - `POST /api/a2a/integrations/calls` (runtime token) `{integration, call, tool, arguments}`
//!   answers `{decision: "allow", result}` or `{decision: "deny", code}`, like the MCP call route;
//! - read tools follow the integration's Tools access (`FR-L38`, default ask: a read with no
//!   access set is held for approval); a write tool is refused unless a project, agent or session
//!   level of that access allows (or asks) it, so the default alone never opens a write;
//! - a registered integration whose server-held connection is gone answers `not_connected`;
//! - each use is listed by `GET /api/tools/integrations/{id}/activity` for the card.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::api::integration_cards::Provisioning;
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::mcp::McpRegistry;
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

const A2A_BIN: &str = env!("CARGO_BIN_EXE_ember-a2a");
const CREDENTIAL: &str = "ghs_server_held_test_credential";
const INTEGRATION: &str = "acme-github";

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
        self.request(session).env.iter().rev().find(|(k, _)| k == "EMBER_RUNTIME_TOKEN").map(|(_, v)| v.clone()).unwrap()
    }
}

/// A fake GitHub REST API: records every request it receives, with its authorization header.
#[derive(Clone, Default)]
struct FakeGithub(Arc<Mutex<Vec<(String, String, Value)>>>);

impl FakeGithub {
    fn received(&self) -> Vec<(String, String, Value)> {
        self.0.lock().unwrap().clone()
    }

    async fn serve(&self) -> String {
        async fn pulls(State(g): State<FakeGithub>, headers: HeaderMap, Path((o, r)): Path<(String, String)>) -> Json<Value> {
            g.record("GET", &format!("/repos/{o}/{r}/pulls"), &headers, Value::Null);
            Json(json!([{"number": 7, "title": "Add tools", "state": "open"}]))
        }
        async fn comment(
            State(g): State<FakeGithub>,
            headers: HeaderMap,
            Path((o, r, n)): Path<(String, String, u64)>,
            Json(body): Json<Value>,
        ) -> (StatusCode, Json<Value>) {
            g.record("POST", &format!("/repos/{o}/{r}/issues/{n}/comments"), &headers, body);
            (StatusCode::CREATED, Json(json!({"id": 99, "html_url": "https://github.invalid/c/99"})))
        }
        let app = Router::new()
            .route("/repos/{o}/{r}/pulls", get(pulls))
            .route("/repos/{o}/{r}/issues/{n}/comments", post(comment))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    fn record(&self, method: &str, path: &str, headers: &HeaderMap, body: Value) {
        let auth = headers.get("authorization").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
        self.0.lock().unwrap().push((format!("{method} {path}"), auth, body));
    }
}

struct World {
    sessions: Arc<Sessions>,
    agents: Recording,
    app: Router,
    github: FakeGithub,
    _dir: tempfile::TempDir,
}

/// `connected`: whether the operator provisioned a server-held GitHub connection.
async fn world(connected: bool) -> World {
    world_with(connected, connected).await
}

/// `registered`: the integration was registered while its connection was provisioned;
/// `held`: the connection is still provisioned when the agents start (false: removed since).
async fn world_with(registered: bool, held: bool) -> World {
    let github = FakeGithub::default();
    let api_url = github.serve().await;
    let connection = json!({"gh-server": {"provider": "github", "token": CREDENTIAL, "api_url": api_url}}).to_string();
    let provisioned = if registered { connection } else { "{}".to_string() };
    let held_now = if held { provisioned.clone() } else { "{}".to_string() };
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let agents = Recording::default();
    let sessions = Sessions::new(store.clone(), vec![Arc::new(agents.clone()) as Arc<dyn AgentAdapter>]);
    let mut config = A2aConfig::new("http://127.0.0.1:8740");
    config.cli_path = Some(PathBuf::from(A2A_BIN));
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), config);
    a2a.install();
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    mcp.install(&sessions);
    let provisioning = Arc::new(Provisioning::from_json(&held_now).unwrap());
    let integrations = ember_server::integrations::AgentIntegrations::new(store.clone(), provisioning.clone());
    integrations.install(&sessions);
    let app = ember_server::api::tools::router_with_integrations(store.clone(), mcp.clone(), Provisioning::from_json(&provisioned).unwrap(), Default::default())
        .merge(ember_server::integrations::calls::router(a2a, sessions.clone(), integrations))
        .layer(axum::Extension(ember_server::owner::OwnerCaller { name: "owner".into() }));
    if registered {
        let (status, body) = call(
            &app,
            "POST",
            "/api/tools/integrations",
            None,
            Some(json!({"id": INTEGRATION, "name": "Acme GitHub", "provider": "github", "connection": "gh-server"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    World { sessions, agents, app, github, _dir: dir }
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
    assert!(!v.to_string().contains(CREDENTIAL), "the credential is never in an answer: {v}");
    (status, v)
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

async fn started(w: &World) -> String {
    let id = w
        .sessions
        .create(NewSession {
            chat_mode: ember_server::store::ChatMode::Agent,
            project: "acme".into(),
            agent: AgentKind::Scripted,
            cwd: std::env::temp_dir(),
            model: None,
            title: "github tools".into(),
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

async fn set_access(w: &World, change: Value) {
    let (status, body) = call(&w.app, "PUT", &format!("/api/tools/integrations/{INTEGRATION}/access"), None, Some(change)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn use_tool(w: &World, token: &str, call_id: &str, tool: &str, arguments: Value) -> Value {
    let body = json!({"integration": INTEGRATION, "call": call_id, "tool": tool, "arguments": arguments});
    let (status, v) = call(&w.app, "POST", "/api/a2a/integrations/calls", Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

fn events(w: &World, id: &str) -> Vec<AgentEvent> {
    w.sessions.store().events_after(id, 0).unwrap().into_iter().map(|e| e.event).collect()
}

fn requested_tool(w: &World, id: &str, approval_id: &str) -> Option<String> {
    events(w, id).into_iter().find_map(|e| match e {
        AgentEvent::ApprovalRequested { approval_id: a, tool, .. } if a == approval_id => Some(tool),
        _ => None,
    })
}

async fn activity(w: &World, id: &str) -> (StatusCode, Value) {
    call(&w.app, "GET", &format!("/api/tools/integrations/{id}/activity"), None, None).await
}

fn list_pulls() -> Value {
    json!({"owner": "acme", "repo": "app"})
}

fn comment() -> Value {
    json!({"owner": "acme", "repo": "app", "number": 7, "body": "Looks good"})
}

#[tokio::test]
async fn fr_s14c_github_is_attached_behind_the_gateway_without_its_credential() {
    let w = world(true).await;
    let id = started(&w).await;
    let req = w.agents.request(&id);
    let server = req.mcp_servers.iter().find(|s| s.name == format!("ember-{INTEGRATION}")).expect("the GitHub tool set is attached");
    assert_eq!(server.command, A2A_BIN);
    assert_eq!(server.args, ["mcp", "gateway", "--integration", INTEGRATION]);
    assert!(req.allowed_tools.contains(&format!("mcp__ember-{INTEGRATION}__*")));
    let start = format!("{:?}", req);
    assert!(!start.contains(CREDENTIAL), "the credential is not in the start request, its env or args");
    assert!(!req.env.iter().any(|(_, v)| v.contains(CREDENTIAL)));
}

#[tokio::test]
async fn fr_s14c_tools_list_marks_reads_and_writes() {
    let w = world(true).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);
    let (status, list) = call(&w.app, "GET", &format!("/api/a2a/integrations/{INTEGRATION}/tools"), Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let tools: HashMap<String, bool> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap().to_string(), t["write"].as_bool().unwrap()))
        .collect();
    assert_eq!(tools.get("list_pull_requests"), Some(&false));
    assert_eq!(tools.get("create_issue_comment"), Some(&true));
    let (status, _) = call(&w.app, "GET", &format!("/api/a2a/integrations/{INTEGRATION}/tools"), None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn fr_s14c_an_allowed_read_tool_uses_the_server_connection() {
    let w = world(true).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);
    set_access(&w, json!({"scope": "project", "id": "acme", "mode": "allow"})).await;
    let answer = use_tool(&w, &token, "r1", "list_pull_requests", list_pulls()).await;
    assert_eq!(answer["decision"], "allow", "{answer}");
    assert!(answer["result"].to_string().contains("Add tools"));
    let got = w.github.received();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "GET /repos/acme/app/pulls");
    assert_eq!(got[0].1, format!("Bearer {CREDENTIAL}"), "the server calls GitHub with the connection it holds");

    // A deny at any level refuses the read and GitHub receives nothing.
    set_access(&w, json!({"scope": "project", "id": "acme", "mode": "deny"})).await;
    let answer = use_tool(&w, &token, "r2", "list_pull_requests", list_pulls()).await;
    assert_eq!(answer, json!({"decision": "deny", "code": "access"}));
    assert_eq!(w.github.received().len(), 1);
}

#[tokio::test]
async fn fr_s14c_a_write_tool_is_refused_until_access_allows_writes() {
    let w = world(true).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);

    // The default (allow) opens reads only.
    let answer = use_tool(&w, &token, "w1", "create_issue_comment", comment()).await;
    assert_eq!(answer, json!({"decision": "deny", "code": "access"}));
    set_access(&w, json!({"scope": "default", "mode": "allow"})).await;
    let answer = use_tool(&w, &token, "w2", "create_issue_comment", comment()).await;
    assert_eq!(answer, json!({"decision": "deny", "code": "access"}));
    assert!(w.github.received().is_empty(), "a refused write never reaches GitHub");

    // An allow for this session, set while the agent runs, opens writes at the next call.
    set_access(&w, json!({"scope": "session", "id": id, "mode": "allow"})).await;
    let answer = use_tool(&w, &token, "w3", "create_issue_comment", comment()).await;
    assert_eq!(answer["decision"], "allow", "{answer}");
    let got = w.github.received();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "POST /repos/acme/app/issues/7/comments");
    assert_eq!(got[0].1, format!("Bearer {CREDENTIAL}"));
    assert_eq!(got[0].2, json!({"body": "Looks good"}));

    // An agent-level deny wins over the session allow.
    set_access(&w, json!({"scope": "agent", "id": "scripted", "mode": "deny"})).await;
    let answer = use_tool(&w, &token, "w4", "create_issue_comment", comment()).await;
    assert_eq!(answer, json!({"decision": "deny", "code": "access"}));
    assert_eq!(w.github.received().len(), 1);
}

#[tokio::test]
async fn fr_s14c_without_a_server_connection_github_is_not_offered() {
    // The session computer's `gh` login is never a fallback for an agent (INTENT D65).
    let w = world(false).await;
    let id = started(&w).await;
    let req = w.agents.request(&id);
    assert!(!req.mcp_servers.iter().any(|s| s.name.starts_with("ember-")), "no integration tool set without a connection");
    let token = w.agents.token(&id);
    let body = json!({"integration": INTEGRATION, "call": "n1", "tool": "list_pull_requests", "arguments": list_pulls()});
    let (status, _) = call(&w.app, "POST", "/api/a2a/integrations/calls", Some(&token), Some(body)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(w.github.received().is_empty());
}

#[tokio::test]
async fn fr_s14c_a_read_with_no_access_set_is_held_as_ask() {
    let w = world(true).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);
    let app = w.app.clone();
    let task = tokio::spawn(async move {
        let body = json!({"integration": INTEGRATION, "call": "h1", "tool": "list_pull_requests", "arguments": list_pulls()});
        call(&app, "POST", "/api/a2a/integrations/calls", Some(&token), Some(body)).await
    });
    wait_for("the held read", || requested_tool(&w, &id, "ember-held:h1").is_some()).await;
    assert_eq!(requested_tool(&w, &id, "ember-held:h1").unwrap(), format!("mcp__ember-{INTEGRATION}__list_pull_requests"));
    assert!(w.github.received().is_empty(), "nothing reaches GitHub while the read waits");
    assert!(!task.is_finished());
    w.sessions.answer(&id, "ember-held:h1", ApprovalDecision::AllowOnce).await.unwrap();
    let (status, answer) = task.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["decision"], "allow", "{answer}");
    assert_eq!(w.github.received().len(), 1);
}

#[tokio::test]
async fn fr_s14c_a_removed_server_connection_answers_not_connected() {
    let w = world_with(true, false).await;
    let id = started(&w).await;
    let req = w.agents.request(&id);
    assert!(
        req.mcp_servers.iter().any(|s| s.name == format!("ember-{INTEGRATION}")),
        "still attached, so the agent hears why it cannot use GitHub"
    );
    let token = w.agents.token(&id);
    set_access(&w, json!({"scope": "project", "id": "acme", "mode": "allow"})).await;
    let answer = use_tool(&w, &token, "n1", "list_pull_requests", list_pulls()).await;
    assert_eq!(answer, json!({"decision": "deny", "code": "not_connected"}));
    assert!(w.github.received().is_empty());
}

#[tokio::test]
async fn fr_s14c_each_use_is_listed_for_the_integration_card() {
    let w = world(true).await;
    let id = started(&w).await;
    let token = w.agents.token(&id);
    let (status, empty) = activity(&w, INTEGRATION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty, json!({"activity": []}));

    // With no access set, a write is refused (the default never allows a write).
    use_tool(&w, &token, "a1", "create_issue_comment", comment()).await;
    set_access(&w, json!({"scope": "project", "id": "acme", "mode": "allow"})).await;
    use_tool(&w, &token, "a2", "list_pull_requests", list_pulls()).await;
    let (status, list) = activity(&w, INTEGRATION).await;
    assert_eq!(status, StatusCode::OK);
    let rows = list["activity"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    // Newest first.
    assert_eq!((rows[0]["tool"].as_str(), rows[0]["outcome"].as_str()), (Some("list_pull_requests"), Some("allowed")));
    assert_eq!((rows[1]["tool"].as_str(), rows[1]["outcome"].as_str()), (Some("create_issue_comment"), Some("refused")));
    assert_eq!(rows[0]["session_id"], id.as_str());
    assert!(rows[0]["at"].as_i64().unwrap() > 0);

    let (status, _) = activity(&w, "no-such-integration").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
