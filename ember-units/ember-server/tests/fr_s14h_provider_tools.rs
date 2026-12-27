//! FR-S14h (#1371): the Calendar, Slack, Discord and Gmail tool sets of a session's agent.
//!
//! One fake server stands for all four providers and records what reaches it. The call routes and
//! the gateway are GitHub's (`fr_s14c_github_tools.rs`); this file has what the four add: their
//! requests, the named fields of their answers, and a default that stays closed for reads too.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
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
const PROVIDERS: [&str; 4] = ["calendar", "slack", "discord", "gmail"];
const SECRETS: [&str; 5] = ["slack-credential", "discord-credential", "client-credential", "refresh-credential", "access-credential"];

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

/// One request a provider received: method and path, query, authorization, body.
#[derive(Clone, Debug)]
struct Received {
    call: String,
    query: HashMap<String, String>,
    auth: String,
    body: Value,
}

/// The four providers behind one address. `answers` replaces an answer by its method and path.
#[derive(Clone, Default)]
struct Fake {
    received: Arc<Mutex<Vec<Received>>>,
    answers: Arc<Mutex<HashMap<String, (u16, Value)>>>,
}

fn usual(call: &str) -> Value {
    match call {
        "GET /calendar/v3/calendars/team@example.test/events" => json!({"items": [
            {"id": "e1", "summary": "Planning", "location": "Room 2", "etag": "unnamed",
             "start": {"dateTime": "2026-12-28T10:00:00+09:00"}, "end": {"dateTime": "2026-12-28T11:00:00+09:00"}},
            {"id": "e2", "start": {"date": "2026-12-29"}, "end": {"date": "2026-12-30"}}
        ]}),
        "POST /calendar/v3/calendars/team@example.test/events" => json!({"id": "e3", "htmlLink": "https://calendar.invalid/e3", "etag": "unnamed"}),
        "GET /slack/conversations.list" => json!({"ok": true, "channels": [{"id": "C1", "name": "dev", "is_member": true, "creator": "unnamed"}],
            "response_metadata": {"next_cursor": ""}}),
        "GET /slack/conversations.history" => json!({"ok": true, "messages": [
            {"type": "message", "ts": "2.0", "user": "U1", "text": "Hello", "team": "unnamed"},
            {"type": "message", "ts": "1.0", "bot_id": "B1", "text": "Built"}
        ]}),
        "POST /slack/chat.postMessage" => json!({"ok": true, "ts": "3.0", "channel": "C1"}),
        "GET /discord/guilds/900/channels" => json!([
            {"id": "111", "name": "dev", "type": 0, "topic": "unnamed"},
            {"id": "222", "name": "private", "type": 0},
            {"id": "333", "name": "voice", "type": 2}
        ]),
        "GET /discord/channels/111/messages" => json!([
            {"id": "5", "timestamp": "2026-12-26T01:00:00+00:00", "content": "Hi", "nonce": "unnamed",
             "author": {"id": "7", "username": "ann", "global_name": "Ann"}}
        ]),
        "POST /discord/channels/111/messages" => json!({"id": "6", "content": "unnamed"}),
        "GET /gmail/v1/users/me/messages" => json!({"messages": [{"id": "a1", "threadId": "t"}, {"id": "b2", "threadId": "t"}]}),
        "GET /gmail/v1/users/me/messages/a1" => json!({"id": "a1", "snippet": "See the", "historyId": "unnamed", "payload": {
            "mimeType": "multipart/alternative",
            "headers": [{"name": "From", "value": "ann@example.test"}, {"name": "Subject", "value": "Plan"},
                        {"name": "Date", "value": "Sat, 26 Dec 2026 10:00:00 +0900"}],
            "parts": [{"mimeType": "text/plain", "filename": "", "body": {"data": "U2VlIHRoZSBwbGFu"}}]
        }}),
        "GET /gmail/v1/users/me/messages/b2" => json!({"id": "b2", "snippet": "Second", "payload": {"headers": []}}),
        "POST /gmail/v1/users/me/messages/send" => json!({"id": "c3", "labelIds": ["unnamed"]}),
        "POST /token" => json!({"access_token": "access-credential", "expires_in": 3599, "token_type": "Bearer"}),
        other => panic!("no provider has {other}"),
    }
}

async fn provider(State(fake): State<Fake>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    let path = parts.uri.path().replace("%40", "@");
    let call = format!("{} {path}", parts.method);
    let answer = fake.answers.lock().unwrap().get(&call).cloned();
    let (status, answer) = answer.unwrap_or_else(|| (200, usual(&call)));
    // The token endpoint is not a call of the tool.
    if path != "/token" {
        let query = url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes()).into_owned().collect();
        let auth = parts.headers.get("authorization").map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        fake.received.lock().unwrap().push(Received { call, query, auth, body });
    }
    (StatusCode::from_u16(status).unwrap(), Json(answer)).into_response()
}

impl Fake {
    fn take(&self) -> Vec<Received> {
        std::mem::take(&mut *self.received.lock().unwrap())
    }

    fn answer(&self, call: &str, status: u16, answer: Value) {
        self.answers.lock().unwrap().insert(call.into(), (status, answer));
    }
}

struct World {
    sessions: Arc<Sessions>,
    agents: Recording,
    app: Router,
    fake: Fake,
    _dir: tempfile::TempDir,
}

/// The four integrations, registered and connected, each with its provider's name as its id.
async fn world() -> World {
    let fake = Fake::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = Router::new().fallback(provider).with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });

    let refresh = json!({"client_id": "client", "client_secret": "client-credential", "refresh_token": "refresh-credential"});
    let connections = json!({
        "calendar": {"provider": "calendar", "refresh": refresh, "calendar_id": "team@example.test", "time_zone": "Asia/Seoul"},
        "slack": {"provider": "slack", "token": "slack-credential"},
        "discord": {"provider": "discord", "token": "discord-credential", "guild_id": "900", "channel_ids": ["111", "333"]},
        "gmail": {"provider": "gmail", "refresh": refresh},
    });
    let provisioning = Provisioning::from_json_with_discord_api(&connections.to_string(), &format!("{base}/discord"))
        .unwrap()
        .with_slack_api(format!("{base}/slack/").parse().unwrap())
        .with_google_api(&base);
    let provisioning = Arc::new(provisioning);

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
    let integrations = ember_server::integrations::AgentIntegrations::new(store.clone(), provisioning.clone());
    integrations.install(&sessions);
    let app = ember_server::api::tools::router_with_integrations(store, mcp, provisioning, Default::default())
        .merge(ember_server::integrations::calls::router(a2a, sessions.clone(), integrations))
        .layer(axum::Extension(ember_server::owner::OwnerCaller { name: "owner".into() }));
    let w = World { sessions, agents, app, fake, _dir: dir };
    for provider in PROVIDERS {
        let body = json!({"id": provider, "name": provider, "provider": provider, "connection": provider});
        let (status, answer) = call(&w.app, "POST", "/api/tools/integrations", None, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
    }
    w
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string()))).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    for secret in SECRETS {
        assert!(!text.contains(secret), "a credential is never in an answer: {text}");
    }
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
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
            title: "provider tools".into(),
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

async fn set_access(w: &World, integration: &str, change: Value) -> (StatusCode, Value) {
    call(&w.app, "PUT", &format!("/api/tools/integrations/{integration}/access"), None, Some(change)).await
}

async fn open(w: &World, integration: &str) {
    let (status, body) = set_access(w, integration, json!({"scope": "project", "id": "acme", "mode": "allow"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn decide(w: &World, token: &str, integration: &str, tool: &str, arguments: Value) -> Value {
    let body = json!({"integration": integration, "call": "c1", "tool": tool, "arguments": arguments});
    let (status, v) = call(&w.app, "POST", "/api/a2a/integrations/calls", Some(token), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v
}

/// The JSON an allowed tool answered.
async fn result(w: &World, token: &str, integration: &str, tool: &str, arguments: Value) -> Value {
    let v = decide(w, token, integration, tool, arguments).await;
    assert_eq!(v["result"]["isError"], false, "{v}");
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("unnamed"), "only the named fields are answered: {text}");
    serde_json::from_str(text).unwrap()
}

/// The sentence an allowed tool failed with.
async fn failure(w: &World, token: &str, integration: &str, tool: &str, arguments: Value) -> String {
    let v = decide(w, token, integration, tool, arguments).await;
    assert_eq!(v["result"]["isError"], true, "{v}");
    v["result"]["content"][0]["text"].as_str().unwrap().to_owned()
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

/// A read and a write of each provider, with arguments it takes.
fn read_and_write(provider: &str) -> [(&'static str, Value); 2] {
    match provider {
        "calendar" => [
            ("list_events", json!({"from": "2026-12-28T00:00:00+09:00", "to": "2026-12-30T00:00:00+09:00"})),
            ("create_event", json!({"title": "Sync", "start": "2026-12-28T10:00:00+09:00", "end": "2026-12-28T10:30:00+09:00"})),
        ],
        "slack" => [("list_messages", json!({"channel": "C1"})), ("send_message", json!({"channel": "C1", "text": "Hi"}))],
        "discord" => [("list_messages", json!({"channel": "111"})), ("send_message", json!({"channel": "111", "text": "Hi"}))],
        "gmail" => [
            ("list_messages", json!({})),
            ("send_message", json!({"to": "ann@example.test", "subject": "Plan", "body": "Hi"})),
        ],
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn fr_s14h_the_four_are_attached_with_their_own_tools_and_no_credential() {
    let w = world().await;
    let id = started(&w).await;
    let start = format!("{:?}", w.agents.request(&id));
    for secret in SECRETS {
        assert!(!start.contains(secret));
    }
    let token = w.agents.token(&id);
    for (provider, tools) in [
        ("calendar", vec![("list_events", false), ("create_event", true)]),
        ("slack", vec![("list_channels", false), ("list_messages", false), ("send_message", true)]),
        ("discord", vec![("list_channels", false), ("list_messages", false), ("send_message", true)]),
        ("gmail", vec![("list_messages", false), ("get_message", false), ("send_message", true)]),
    ] {
        assert!(w.agents.request(&id).mcp_servers.iter().any(|s| s.name == format!("ember-{provider}")));
        let (status, list) = call(&w.app, "GET", &format!("/api/a2a/integrations/{provider}/tools"), Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let listed: Vec<_> = list["tools"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap(), t["write"].as_bool().unwrap())).collect();
        assert_eq!(listed, tools, "{provider}");
    }
}

#[tokio::test]
async fn fr_s14h_no_tool_opens_until_the_owner_allows_it() {
    let w = world().await;
    let id = started(&w).await;
    let token = w.agents.token(&id);
    let (_, catalogue) = call(&w.app, "GET", "/api/tools", None, None).await;
    for provider in PROVIDERS {
        let row = catalogue["integrations"].as_array().unwrap().iter().find(|r| r["id"] == provider).unwrap();
        assert_eq!(row["access"]["default"], "deny", "the access settings show the default closed");
        // The default cannot be opened, only a project, an agent or a session.
        for mode in ["allow", "ask"] {
            let (status, answer) = set_access(&w, provider, json!({"scope": "default", "mode": mode})).await;
            assert_eq!((status, &answer["code"]), (StatusCode::CONFLICT, &json!("default_closed")));
        }
        for (tool, arguments) in read_and_write(provider) {
            let answer = decide(&w, &token, provider, tool, arguments.clone()).await;
            assert_eq!(answer, json!({"decision": "deny", "code": "access"}), "{provider} {tool}");
        }
        assert!(w.fake.take().is_empty(), "nothing reaches {provider}");

        set_access(&w, provider, json!({"scope": "session", "id": id, "mode": "allow"})).await;
        for (tool, arguments) in read_and_write(provider) {
            result(&w, &token, provider, tool, arguments).await;
        }
        assert!(!w.fake.take().is_empty());

        set_access(&w, provider, json!({"scope": "agent", "id": "scripted", "mode": "deny"})).await;
        for (tool, arguments) in read_and_write(provider) {
            assert_eq!(decide(&w, &token, provider, tool, arguments).await["code"], "access");
        }
        assert!(w.fake.take().is_empty());

        let (_, list) = call(&w.app, "GET", &format!("/api/tools/integrations/{provider}/activity"), None, None).await;
        let outcomes: Vec<_> = list["activity"].as_array().unwrap().iter().map(|r| r["outcome"].as_str().unwrap()).collect();
        assert_eq!(outcomes, ["refused", "refused", "allowed", "allowed", "refused", "refused"]);
    }
}

#[tokio::test]
async fn fr_s14h_a_read_set_to_ask_waits_for_a_person() {
    let w = world().await;
    let id = started(&w).await;
    let token = w.agents.token(&id);
    set_access(&w, "gmail", json!({"scope": "project", "id": "acme", "mode": "ask"})).await;
    let app = w.app.clone();
    let task = tokio::spawn(async move {
        let body = json!({"integration": "gmail", "call": "h1", "tool": "get_message", "arguments": {"id": "a1"}});
        call(&app, "POST", "/api/a2a/integrations/calls", Some(&token), Some(body)).await
    });
    wait_for("the held read", || requested_tool(&w, &id, "ember-held:h1").is_some()).await;
    assert_eq!(requested_tool(&w, &id, "ember-held:h1").unwrap(), "mcp__ember-gmail__get_message");
    assert!(w.fake.take().is_empty());
    w.sessions.answer(&id, "ember-held:h1", ApprovalDecision::AllowOnce).await.unwrap();
    assert_eq!(task.await.unwrap().1["decision"], "allow");
    assert_eq!(w.fake.take().len(), 1);
}

#[tokio::test]
async fn fr_s14h_calendar_reads_and_adds_events() {
    let w = world().await;
    let token = w.agents.token(&started(&w).await);
    open(&w, "calendar").await;
    let [(list, range), (create, event)] = read_and_write("calendar");
    assert_eq!(
        result(&w, &token, "calendar", list, range).await,
        json!({"more": false, "events": [
            {"id": "e1", "title": "Planning", "location": "Room 2", "start": "2026-12-28T10:00:00+09:00", "end": "2026-12-28T11:00:00+09:00"},
            {"id": "e2", "title": null, "location": null, "start": "2026-12-29", "end": "2026-12-30"}
        ]})
    );
    assert_eq!(result(&w, &token, "calendar", create, event).await, json!({"id": "e3", "link": "https://calendar.invalid/e3"}));
    let got = w.fake.take();
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|r| r.auth == "Bearer access-credential"));
    assert_eq!((got[0].query["timeMin"].as_str(), got[0].query["singleEvents"].as_str()), ("2026-12-28T00:00:00+09:00", "true"));
    assert_eq!(got[1].query["sendUpdates"], "none");
    assert_eq!(got[1].body["summary"], "Sync");
    assert_eq!(got[1].body["start"], json!({"dateTime": "2026-12-28T10:00:00+09:00"}));
    assert!(got[1].body.get("attendees").is_none());

    for (tool, bad) in [
        (list, json!({"from": "2026-12-01T00:00:00Z", "to": "2027-01-02T00:00:00Z"})),
        (list, json!({"from": "2026-12-02T00:00:00Z", "to": "2026-12-01T00:00:00Z"})),
        (list, json!({"from": "today", "to": "tomorrow"})),
        (create, json!({"title": " ", "start": "2026-12-01T00:00:00Z", "end": "2026-12-01T01:00:00Z"})),
    ] {
        assert!(failure(&w, &token, "calendar", tool, bad).await.contains("missing or invalid"));
    }
    assert!(w.fake.take().is_empty());
}

#[tokio::test]
async fn fr_s14h_slack_reads_and_sends_in_channels() {
    let w = world().await;
    let token = w.agents.token(&started(&w).await);
    open(&w, "slack").await;
    assert_eq!(
        result(&w, &token, "slack", "list_channels", json!({})).await,
        json!({"channels": [{"id": "C1", "name": "dev", "member": true}], "more": false})
    );
    assert_eq!(
        result(&w, &token, "slack", "list_messages", json!({"channel": "C1", "limit": 2})).await,
        json!({"messages": [{"id": "2.0", "from": "U1", "text": "Hello"}, {"id": "1.0", "from": "B1", "text": "Built"}]})
    );
    let sent = result(&w, &token, "slack", "send_message", json!({"channel": "C1", "text": "<!channel> a & b"})).await;
    assert_eq!(sent, json!({"id": "3.0"}));
    let got = w.fake.take();
    assert!(got.iter().all(|r| r.auth == "Bearer slack-credential"));
    assert_eq!(got[0].query["types"], "public_channel");
    assert_eq!((got[1].query["channel"].as_str(), got[1].query["limit"].as_str()), ("C1", "2"));
    assert_eq!(got[2].body, json!({"channel": "C1", "text": "&lt;!channel&gt; a &amp; b"}), "a message pings nobody");

    // A direct message, a person, a channel's name, and a count out of range.
    for bad in [json!({"channel": "D1"}), json!({"channel": "U1"}), json!({"channel": "#dev"}), json!({"channel": "C1", "limit": 51})] {
        assert!(failure(&w, &token, "slack", "list_messages", bad).await.contains("missing or invalid"));
    }
    assert!(w.fake.take().is_empty());

    // Slack refuses with HTTP 200.
    w.fake.answer("POST /slack/chat.postMessage", 200, json!({"ok": false, "error": "not_in_channel"}));
    let send = json!({"channel": "C1", "text": "Hi"});
    assert_eq!(failure(&w, &token, "slack", "send_message", send.clone()).await, "Slack refused this call.");
    w.fake.answer("POST /slack/chat.postMessage", 200, json!({"ok": false, "error": "token_revoked"}));
    assert!(failure(&w, &token, "slack", "send_message", send).await.contains("connect it again"));
}

#[tokio::test]
async fn fr_s14h_discord_stays_in_the_connections_channels() {
    let w = world().await;
    let token = w.agents.token(&started(&w).await);
    open(&w, "discord").await;
    // 222 is not among the connection's channels, and 333 is a voice channel.
    assert_eq!(result(&w, &token, "discord", "list_channels", json!({})).await, json!({"channels": [{"id": "111", "name": "dev"}]}));
    assert_eq!(
        result(&w, &token, "discord", "list_messages", json!({"channel": "111"})).await,
        json!({"messages": [{"id": "5", "at": "2026-12-26T01:00:00+00:00", "from": "Ann", "text": "Hi"}]})
    );
    assert_eq!(result(&w, &token, "discord", "send_message", json!({"channel": "111", "text": "@everyone"})).await, json!({"id": "6"}));
    let got = w.fake.take();
    assert!(got.iter().all(|r| r.auth == "Bot discord-credential"));
    let read = got.iter().find(|r| r.call == "GET /discord/channels/111/messages").unwrap();
    assert_eq!(read.query["limit"], "20");
    assert_eq!(got.last().unwrap().body, json!({"content": "@everyone", "allowed_mentions": {"parse": []}}));

    for bad in ["222", "333", "444", "../users/@me"] {
        assert!(failure(&w, &token, "discord", "send_message", json!({"channel": bad, "text": "Hi"})).await.contains("missing or invalid"));
    }
    assert!(failure(&w, &token, "discord", "send_message", json!({"channel": "111", "text": "a".repeat(2001)})).await.contains("missing or invalid"));
    assert!(w.fake.take().iter().all(|r| r.call == "GET /discord/guilds/900/channels"), "no other channel is read or written");
}

#[tokio::test]
async fn fr_s14h_gmail_lists_reads_and_sends_mail() {
    let w = world().await;
    let token = w.agents.token(&started(&w).await);
    open(&w, "gmail").await;
    let date = "Sat, 26 Dec 2026 10:00:00 +0900";
    assert_eq!(
        result(&w, &token, "gmail", "list_messages", json!({"query": "from:ann", "limit": 2})).await,
        json!({"messages": [
            {"id": "a1", "from": "ann@example.test", "subject": "Plan", "date": date, "snippet": "See the"},
            {"id": "b2", "from": null, "subject": null, "date": null, "snippet": "Second"}
        ]})
    );
    let got = w.fake.take();
    assert_eq!((got[0].query["q"].as_str(), got[0].query["maxResults"].as_str()), ("from:ann", "2"));
    assert!(got[1..].iter().all(|r| r.query["format"] == "metadata"), "a list reads no mail's text");
    assert_eq!(
        result(&w, &token, "gmail", "get_message", json!({"id": "a1"})).await,
        json!({"id": "a1", "from": "ann@example.test", "to": null, "subject": "Plan", "date": date,
               "snippet": "See the", "text": "See the plan", "truncated": false})
    );
    let sent = result(&w, &token, "gmail", "send_message", json!({"to": "ann@example.test", "subject": "계획", "body": "안녕"})).await;
    assert_eq!(sent, json!({"id": "c3"}));
    let raw = w.fake.take().pop().unwrap().body["raw"].as_str().unwrap().to_owned();
    use base64::Engine as _;
    let mail = String::from_utf8(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw).unwrap()).unwrap();
    assert!(mail.starts_with("To: ann@example.test\r\nSubject: =?UTF-8?B?"), "{mail}");

    for bad in [
        json!({"to": "ann@example.test, bob@example.test", "subject": "Plan", "body": "Hi"}),
        json!({"to": "ann@example.test", "subject": "Plan\r\nBcc: bob@example.test", "body": "Hi"}),
        json!({"to": "ann@example.test", "subject": "Plan"}),
    ] {
        assert!(failure(&w, &token, "gmail", "send_message", bad).await.contains("missing or invalid"));
    }
    assert!(failure(&w, &token, "gmail", "get_message", json!({"id": "../profile"})).await.contains("missing or invalid"));
    assert!(w.fake.take().is_empty());

    w.fake.answer("POST /gmail/v1/users/me/messages/send", 403, json!({"error": {"message": "unnamed"}}));
    let send = json!({"to": "ann@example.test", "subject": "Plan", "body": "Hi"});
    assert_eq!(failure(&w, &token, "gmail", "send_message", send).await, "Gmail answered this call with HTTP 403.");
}

#[tokio::test]
async fn fr_s14h_a_withdrawn_google_grant_tells_the_agent_to_have_it_connected_again() {
    let w = world().await;
    let token = w.agents.token(&started(&w).await);
    w.fake.answer("POST /token", 400, json!({"error": "invalid_grant"}));
    for provider in ["calendar", "gmail"] {
        open(&w, provider).await;
        let [(read, arguments), _] = read_and_write(provider);
        assert!(failure(&w, &token, provider, read, arguments).await.ends_with("The owner has to connect it again."));
    }
    assert!(w.fake.take().is_empty());
}
