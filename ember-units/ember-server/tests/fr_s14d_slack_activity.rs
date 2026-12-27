//! FR-S14d (#1270): Slack approvals through Socket Mode. A mock Slack serves the Web API
//! (`apps.connections.open`, `chat.postMessage`, `chat.update`, `chat.postEphemeral`, `auth.test`)
//! and the Socket Mode WebSocket; the real bridge posts approvals, answers presses and edits the
//! messages, and the Slack card counts the records of its own connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::{any, post};
use axum::{Json, Router};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::api::integration_cards::{slack, Provisioning};
use ember_server::api::tools;
use ember_server::auth::{self, ServerAuth};
use ember_server::events::ApprovalDecision;
use ember_server::mcp::McpRegistry;
use ember_server::owner::{Claimant, Owner, Presence, OWNER_HEADER};
use ember_server::session::{HeldPrompt, HoldEnds, NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

const TOKEN: &str = "server-test-token";
const PROVISIONED: &str = r#"{
    "team-a": {"provider": "slack", "token": "xoxb-a",
               "approvals": {"app_token": "xapp-a", "channel": "C1", "approvers": ["U1"]}},
    "team-b": {"provider": "slack", "token": "xoxb-b",
               "approvals": {"app_token": "xapp-b", "channel": "C1", "approvers": ["U1"]}},
    "broken": {"provider": "slack", "token": "xoxb-broken",
               "approvals": {"app_token": "xapp-broken", "channel": "C404", "approvers": ["U1"]}}
}"#;

/// One Web API call the mock received: method, bearer token, body, and the `ts` it answered.
#[derive(Clone, Debug)]
struct Call {
    method: String,
    token: String,
    body: Value,
    ts: Option<String>,
}

#[derive(Clone, Default)]
struct Mock {
    base: Arc<Mutex<String>>,
    calls: Arc<Mutex<Vec<Call>>>,
    opens: Arc<Mutex<HashMap<String, usize>>>,
    sockets: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
    frames: Arc<Mutex<Vec<(String, Value)>>>,
    next_ts: Arc<AtomicU64>,
}

fn bearer(headers: &HeaderMap) -> String {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_owned()
}

async fn web_api(State(mock): State<Mock>, Path(method): Path<String>, headers: HeaderMap, body: axum::body::Bytes) -> Json<Value> {
    let token = bearer(&headers);
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut ts = None;
    let answer = match method.as_str() {
        "apps.connections.open" => {
            *mock.opens.lock().unwrap().entry(token.clone()).or_default() += 1;
            let base = mock.base.lock().unwrap().clone();
            json!({"ok": true, "url": format!("ws://{base}/link/{token}")})
        }
        "auth.test" => json!({"ok": true, "team": "Acme"}),
        "chat.postMessage" if body["channel"] == "C1" => {
            let n = mock.next_ts.fetch_add(1, Ordering::SeqCst) + 1;
            let stamp = format!("1700000000.{n:06}");
            ts = Some(stamp.clone());
            json!({"ok": true, "channel": "C1", "ts": stamp})
        }
        "chat.postMessage" => json!({"ok": false, "error": "channel_not_found"}),
        "chat.update" => json!({"ok": true, "channel": body["channel"], "ts": body["ts"]}),
        "chat.postEphemeral" => json!({"ok": true, "message_ts": "1.0"}),
        _ => json!({"ok": false, "error": "unknown_method"}),
    };
    mock.calls.lock().unwrap().push(Call { method, token, body, ts });
    Json(answer)
}

async fn link(State(mock): State<Mock>, Path(token): Path<String>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| serve_socket(mock, token, socket))
}

async fn serve_socket(mock: Mock, token: String, mut socket: WebSocket) {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    mock.sockets.lock().unwrap().insert(token.clone(), tx);
    let hello = json!({"type": "hello", "num_connections": 1,
                       "debug_info": {"host": "mock", "approximate_connection_time": 18060},
                       "connection_info": {"app_id": "A1"}});
    if socket.send(Message::Text(hello.to_string().into())).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            out = rx.recv() => match out {
                Some(text) => if socket.send(Message::Text(text.into())).await.is_err() { return },
                None => return,
            },
            frame = socket.recv() => match frame {
                Some(Ok(Message::Text(text))) => {
                    let value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                    mock.frames.lock().unwrap().push((token.clone(), value));
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
        }
    }
}

struct World {
    app: Router,
    sessions: Arc<Sessions>,
    mock: Mock,
    _dir: tempfile::TempDir,
}

async fn world() -> World {
    let mock = Mock::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *mock.base.lock().unwrap() = listener.local_addr().unwrap().to_string();
    let slack_app = Router::new()
        .route("/api/{method}", post(web_api))
        .route("/link/{token}", any(link))
        .with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, slack_app).await.unwrap() });
    let base = format!("http://{}/api/", mock.base.lock().unwrap());

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("ember.db")).unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let provisioning = Arc::new(Provisioning::from_json(PROVISIONED).unwrap().with_slack_api(base.parse().unwrap()));
    let owner = Owner::new(Presence::Enforce);
    let key = owner.grant(owner.next_claim(), Claimant { pid: 1, exe: "ember".into(), name: "Owner".into() });
    let server_auth = ServerAuth::new(TOKEN.into(), "127.0.0.1:0".parse().unwrap(), []);
    let app = auth::protect_with_owner(
        tools::router_with_integrations(store.clone(), mcp, provisioning.clone(), Default::default()),
        server_auth,
        owner,
    );
    let w = World { app, sessions: sessions.clone(), mock, _dir: dir };
    for (id, connection) in [("slack-a", "team-a"), ("slack-b", "team-b"), ("slack-broken", "broken")] {
        let body = json!({"id": id, "name": id, "provider": "slack", "connection": connection});
        let (status, _) = w.call(Method::POST, "/api/tools/integrations", Some(&key), body).await;
        assert_eq!(status, StatusCode::CREATED, "{id}");
    }
    slack::start(store, provisioning, sessions);
    let mock = w.mock.clone();
    wait_for("three Socket Mode connections", || mock.sockets.lock().unwrap().len() == 3).await;
    w
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

impl World {
    async fn call(&self, method: Method, path: &str, owner: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {TOKEN}"));
        if let Some(owner) = owner {
            builder = builder.header(OWNER_HEADER, owner);
        }
        let response = self.app.clone().oneshot(builder.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = response.status();
        let data = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
        for secret in ["xoxb-", "xapp-", "team-a", "team-b"] {
            assert!(!body.to_string().contains(secret), "{secret} leaked");
        }
        (status, body)
    }

    async fn card(&self, id: &str) -> Value {
        let (status, card) = self.call(Method::GET, &format!("/api/tools/integrations/{id}/metrics"), None, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        card
    }

    fn calls(&self, method: &str, token: &str) -> Vec<Call> {
        self.mock.calls.lock().unwrap().iter().filter(|c| c.method == method && c.token == token).cloned().collect()
    }

    fn push(&self, app_token: &str, envelope: Value) {
        self.mock.sockets.lock().unwrap()[app_token].send(envelope.to_string()).unwrap();
    }

    async fn acked(&self, app_token: &str, envelope_id: &str) {
        let frames = self.mock.frames.clone();
        wait_for(envelope_id, || {
            frames.lock().unwrap().iter().any(|(t, f)| t == app_token && f == &json!({"envelope_id": envelope_id}))
        })
        .await;
    }

    /// A pending approval in a new session, and the `ts` of its message on connection `team-a`.
    async fn posted(&self, key: &str) -> (String, HeldPrompt, String) {
        let before = self.calls("chat.postMessage", "xoxb-a").len();
        let sid = self
            .sessions
            .create(NewSession {
                chat_mode: ember_server::store::ChatMode::Agent,
                project: "acme".into(),
                agent: AgentKind::Scripted,
                cwd: std::env::temp_dir(),
                model: None,
                title: "release".into(),
            })
            .unwrap()
            .id;
        let prompt = self.sessions.hold_approval(&sid, key, "mcp__deploy__run".into(), json!({}), HoldEnds::WithCaller).unwrap();
        let calls = self.mock.calls.clone();
        wait_for("the posts on every connection", || {
            let calls = calls.lock().unwrap();
            let count = |t: &str| calls.iter().filter(|c| c.method == "chat.postMessage" && c.token == t).count();
            count("xoxb-a") == before + 1 && count("xoxb-b") == before + 1 && count("xoxb-broken") == before + 1
        })
        .await;
        let post = self.calls("chat.postMessage", "xoxb-a").pop().unwrap();
        let text = post.body.to_string();
        assert!(text.contains("ember_allow_once") && text.contains("ember_deny"));
        assert!(text.contains("acme") && text.contains("release") && text.contains("mcp__deploy__run"));
        (sid, prompt, post.ts.unwrap())
    }
}

fn press(envelope_id: &str, user: &str, action: &str, ts: &str) -> Value {
    json!({
        "envelope_id": envelope_id,
        "type": "interactive",
        "accepts_response_payload": false,
        "payload": {
            "type": "block_actions",
            "user": {"id": user},
            "container": {"type": "message", "channel_id": "C1", "message_ts": ts},
            "actions": [{"action_id": action, "type": "button"}]
        }
    })
}

#[tokio::test]
async fn fr_s14d_an_allowed_press_answers_once_and_others_change_nothing() {
    let w = world().await;
    let (sid, mut prompt, ts) = w.posted("call-1").await;
    let approval = prompt.approval_id().to_owned();
    assert_eq!(w.card("slack-a").await["notifications_delivered"], 1);
    // A post Slack refused is not recorded.
    let broken = w.card("slack-broken").await;
    assert_eq!(broken["notifications_delivered"], 0);

    // A user who is not an approver is refused ephemerally and nothing changes.
    w.push("xapp-a", press("e1", "U9", "ember_allow_once", &ts));
    w.acked("xapp-a", "e1").await;
    let mock = w.mock.clone();
    wait_for("the ephemeral refusal", || {
        mock.calls.lock().unwrap().iter().any(|c| c.method == "chat.postEphemeral" && c.body["user"] == "U9" && c.body["channel"] == "C1")
    })
    .await;
    // The same press through another connection's socket acts on nothing of team-a.
    w.push("xapp-b", press("e2", "U1", "ember_allow_once", &ts));
    w.acked("xapp-b", "e2").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(w.sessions.approval_pending(&sid, &approval).unwrap());
    assert_eq!(w.card("slack-a").await["approvals_completed"], 0);

    w.push("xapp-a", press("e3", "U1", "ember_allow_once", &ts));
    w.acked("xapp-a", "e3").await;
    assert_eq!(prompt.decision().await, Some(ApprovalDecision::AllowOnce));
    // A retried envelope and a second press answer nothing more, and are still acknowledged.
    w.push("xapp-a", press("e3", "U1", "ember_allow_once", &ts));
    w.push("xapp-a", press("e4", "U1", "ember_deny", &ts));
    w.acked("xapp-a", "e4").await;

    let mock = w.mock.clone();
    wait_for("the edited messages", || {
        let calls = mock.calls.lock().unwrap();
        ["xoxb-a", "xoxb-b"].iter().all(|t| calls.iter().any(|c| c.method == "chat.update" && c.token == *t))
    })
    .await;
    let updates = w.calls("chat.update", "xoxb-a");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].body["ts"], ts.as_str());
    assert!(updates[0].body.to_string().contains("허용됨"));
    assert!(!updates[0].body.to_string().contains("ember_allow_once"));
    assert!(w.calls("chat.update", "xoxb-broken").is_empty());

    let card = w.card("slack-a").await;
    assert_eq!(card["notifications_delivered"], 1);
    assert_eq!(card["approvals_completed"], 1);
    let other = w.card("slack-b").await;
    assert_eq!(other["notifications_delivered"], 1);
    assert_eq!(other["approvals_completed"], 0);
}

#[tokio::test]
async fn fr_s14d_an_approval_answered_in_ember_edits_the_message_and_is_not_counted() {
    let w = world().await;
    let (sid, mut prompt, ts) = w.posted("call-2").await;
    let approval = prompt.approval_id().to_owned();
    w.sessions.answer(&sid, &approval, ApprovalDecision::Deny).await.unwrap();
    assert_eq!(prompt.decision().await, Some(ApprovalDecision::Deny));
    let mock = w.mock.clone();
    wait_for("the edited message", || {
        mock.calls.lock().unwrap().iter().any(|c| c.method == "chat.update" && c.token == "xoxb-a")
    })
    .await;
    let update = w.calls("chat.update", "xoxb-a").pop().unwrap();
    assert_eq!(update.body["ts"], ts.as_str());
    assert!(update.body.to_string().contains("거부됨"));

    // A press on the closed message answers nothing.
    w.push("xapp-a", press("e5", "U1", "ember_allow_once", &ts));
    w.acked("xapp-a", "e5").await;
    assert_eq!(w.card("slack-a").await["approvals_completed"], 0);
}

#[tokio::test]
async fn fr_s14d_a_refresh_opens_a_new_socket_and_envelopes_are_still_acknowledged() {
    let w = world().await;
    assert_eq!(w.mock.opens.lock().unwrap()["xapp-a"], 1);
    w.push("xapp-a", json!({"type": "disconnect", "reason": "refresh_requested", "debug_info": {"host": "mock"}}));
    let opens = w.mock.opens.clone();
    wait_for("a second apps.connections.open", || opens.lock().unwrap()["xapp-a"] == 2).await;
    let frames = w.mock.frames.clone();
    // The new socket registers itself; an envelope on it is acknowledged.
    tokio::time::sleep(Duration::from_millis(100)).await;
    w.push("xapp-a", json!({"envelope_id": "e6", "type": "events_api", "accepts_response_payload": false, "payload": {}}));
    w.acked("xapp-a", "e6").await;
    assert!(frames.lock().unwrap().iter().all(|(_, f)| f.get("envelope_id").is_some()));
}
