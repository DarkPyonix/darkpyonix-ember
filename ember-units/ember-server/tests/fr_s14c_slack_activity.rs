//! FR-S14c (#1270): Slack notifications delivered and approvals completed through a registered
//! Slack integration are recorded under its connection and counted on its card, against a fake
//! Slack Web API and the real routes behind the server's token and owner layers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::routing::post;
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
use tower::ServiceExt;

const TOKEN: &str = "server-test-token";
const PROVISIONED: &str = r#"{
    "team-a": {"provider": "slack", "token": "xoxb-team-a", "channels": ["C1"], "signing_secret": "secret-a"},
    "team-b": {"provider": "slack", "token": "xoxb-team-b", "channels": ["C1"], "signing_secret": "secret-b"},
    "revoked": {"provider": "slack", "token": "xoxb-revoked", "channels": ["C1"], "signing_secret": "secret-r"}
}"#;

/// A fake Slack Web API: `auth.test` and `chat.postMessage`, keyed by the bearer token.
#[derive(Clone, Default)]
struct FakeSlack {
    posted: Arc<Mutex<Vec<(String, Value)>>>,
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

async fn fake_auth_test(headers: HeaderMap) -> Json<Value> {
    Json(match bearer(&headers).as_str() {
        "xoxb-revoked" => json!({"ok": false, "error": "invalid_auth"}),
        _ => json!({"ok": true, "team": "Acme"}),
    })
}

async fn fake_post(State(fake): State<FakeSlack>, headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    let token = bearer(&headers);
    if token == "xoxb-revoked" {
        return Json(json!({"ok": false, "error": "invalid_auth"}));
    }
    if body["channel"] != "C1" {
        return Json(json!({"ok": false, "error": "channel_not_found"}));
    }
    let n = fake.next_ts.fetch_add(1, Ordering::SeqCst) + 1;
    fake.posted.lock().unwrap().push((token, body));
    Json(json!({"ok": true, "channel": "C1", "ts": format!("1700000000.{n:06}")}))
}

async fn serve_fake(fake: FakeSlack) -> String {
    let app = Router::new()
        .route("/api/auth.test", post(fake_auth_test))
        .route("/api/chat.postMessage", post(fake_post))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/api/")
}

struct World {
    app: Router,
    owner: String,
    sessions: Arc<Sessions>,
    fake: FakeSlack,
    _dir: tempfile::TempDir,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&db).unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let fake = FakeSlack::default();
    let base = serve_fake(fake.clone()).await;
    let provisioning = Arc::new(
        Provisioning::from_json(PROVISIONED)
            .unwrap()
            .with_slack_api(base.parse().unwrap()),
    );
    let owner = Owner::new(Presence::Enforce);
    let key = owner.grant(
        owner.next_claim(),
        Claimant {
            pid: 1,
            exe: "ember".into(),
            name: "Owner".into(),
        },
    );
    let server_auth = ServerAuth::new(TOKEN.into(), "127.0.0.1:0".parse().unwrap(), []);
    let app = tools::router_with_integrations(store.clone(), mcp, provisioning.clone())
        .merge(slack::router(store, provisioning, sessions.clone()));
    let app = auth::protect_with_owner(app, server_auth, owner);
    let w = World { app, owner: key, sessions, fake, _dir: dir };
    for (id, connection) in [("slack-a", "team-a"), ("slack-b", "team-b"), ("slack-r", "revoked")] {
        let body = json!({"id": id, "name": id, "provider": "slack", "connection": connection});
        let (status, _) = w.call(Method::POST, "/api/tools/integrations", true, body).await;
        assert_eq!(status, StatusCode::CREATED, "{id}");
    }
    w
}

impl World {
    async fn call(&self, method: Method, path: &str, owner: bool, body: Value) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {TOKEN}"));
        if owner {
            builder = builder.header(OWNER_HEADER, &self.owner);
        }
        self.send(builder.body(Body::from(body.to_string())).unwrap()).await
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let data = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&data).unwrap_or(Value::Null);
        for secret in ["xoxb-team-a", "xoxb-team-b", "secret-a", "secret-b", "team-a", "team-b"] {
            assert!(!body.to_string().contains(secret), "{secret} leaked");
        }
        (status, body)
    }

    /// Slack's interactivity request: no server token, signed with `secret` at `timestamp`.
    async fn interaction(&self, id: &str, secret: &str, timestamp: i64, payload: &Value) -> StatusCode {
        let body = format!("payload={}", percent(&payload.to_string()));
        let ts = timestamp.to_string();
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/tools/integrations/{id}/slack/interactions"))
            .header("host", "127.0.0.1")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-slack-request-timestamp", &ts)
            .header("x-slack-signature", slack::signature(secret, &ts, body.as_bytes()))
            .body(Body::from(body))
            .unwrap();
        self.send(req).await.0
    }

    async fn card(&self, id: &str) -> Value {
        let (status, card) = self.call(Method::GET, &format!("/api/tools/integrations/{id}/metrics"), false, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        card
    }

    fn held(&self, key: &str) -> (String, HeldPrompt) {
        let sid = self
            .sessions
            .create(NewSession {
                chat_mode: ember_server::store::ChatMode::Agent,
                project: "acme".into(),
                agent: AgentKind::Scripted,
                cwd: std::env::temp_dir(),
                model: None,
                title: "slack".into(),
            })
            .unwrap()
            .id;
        let prompt = self
            .sessions
            .hold_approval(&sid, key, "mcp__deploy__run".into(), json!({}), HoldEnds::WithCaller)
            .unwrap();
        (sid, prompt)
    }
}

fn percent(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            b' ' => "+".to_owned(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn press(action: &str, channel: &str, ts: &str) -> Value {
    json!({
        "type": "block_actions",
        "user": {"id": "U1"},
        "container": {"type": "message", "channel_id": channel, "message_ts": ts},
        "actions": [{"action_id": action, "type": "button"}]
    })
}

#[tokio::test]
async fn fr_s14c_a_delivered_notification_is_recorded_and_counted_on_its_connection_only() {
    let w = world().await;
    let messages = "/api/tools/integrations/slack-a/slack/messages";
    let card = w.card("slack-a").await;
    assert_eq!(card["state"], "connected");
    assert_eq!(card["notifications_delivered"], 0);
    assert_eq!(card["approvals_completed"], 0);

    // The owner alone sends; the channel must be configured and the text bounded.
    assert_eq!(w.call(Method::POST, messages, false, json!({"channel": "C1", "text": "hi"})).await.0, StatusCode::FORBIDDEN);
    for body in [
        json!({"channel": "C9", "text": "hi"}),
        json!({"channel": "C1", "text": ""}),
        json!({"channel": "C1", "text": "x".repeat(3001)}),
        json!({"channel": "C1", "text": "hi", "approval": {"session": "nope", "approval_id": "a"}}),
    ] {
        assert_eq!(w.call(Method::POST, messages, true, body).await.0, StatusCode::BAD_REQUEST);
    }
    let (status, _) = w
        .call(Method::POST, "/api/tools/integrations/missing/slack/messages", true, json!({"channel": "C1", "text": "hi"}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(w.fake.posted.lock().unwrap().is_empty());

    let (status, sent) = w.call(Method::POST, messages, true, json!({"channel": "C1", "text": "Build passed"})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(sent["channel"], "C1");
    assert!(sent["ts"].is_string());
    assert_eq!(w.fake.posted.lock().unwrap()[0].0, "xoxb-team-a");

    assert_eq!(w.card("slack-a").await["notifications_delivered"], 1);
    assert_eq!(w.card("slack-b").await["notifications_delivered"], 0);
}

#[tokio::test]
async fn fr_s14c_a_failed_delivery_records_nothing() {
    let w = world().await;
    let (status, body) = w
        .call(Method::POST, "/api/tools/integrations/slack-r/slack/messages", true, json!({"channel": "C1", "text": "hi"}))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["code"], "reauth_required");
    let card = w.card("slack-r").await;
    assert_eq!(card["state"], "reauth_required");
    assert_eq!(card["notifications_delivered"], 0);
    assert_eq!(card["approvals_completed"], 0);
}

#[tokio::test]
async fn fr_s14c_an_approval_completed_through_slack_is_answered_and_counted_once() {
    let w = world().await;
    let (sid, mut prompt) = w.held("call-1");
    let approval_id = prompt.approval_id().to_owned();
    let (status, sent) = w
        .call(
            Method::POST,
            "/api/tools/integrations/slack-a/slack/messages",
            true,
            json!({"channel": "C1", "text": "Deploy?", "approval": {"session": sid, "approval_id": approval_id}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let ts = sent["ts"].as_str().unwrap().to_owned();
    let posted = w.fake.posted.lock().unwrap()[0].1.clone();
    assert!(posted.to_string().contains("ember_allow_once"));
    assert!(posted.to_string().contains("ember_deny"));

    // A wrong signature, an old timestamp and another connection change nothing.
    let allow = press("ember_allow_once", "C1", &ts);
    assert_eq!(w.interaction("slack-a", "secret-b", now(), &allow).await, StatusCode::UNAUTHORIZED);
    assert_eq!(w.interaction("slack-a", "secret-a", now() - 301, &allow).await, StatusCode::UNAUTHORIZED);
    assert_eq!(w.interaction("slack-b", "secret-b", now(), &allow).await, StatusCode::NOT_FOUND);
    assert_eq!(w.interaction("slack-a", "secret-a", now(), &press("ember_allow_once", "C1", "1.0")).await, StatusCode::NOT_FOUND);
    assert_eq!(w.card("slack-a").await["approvals_completed"], 0);

    assert_eq!(w.interaction("slack-a", "secret-a", now(), &allow).await, StatusCode::OK);
    assert_eq!(prompt.decision().await, Some(ApprovalDecision::AllowOnce));
    // Slack retries and second presses are acknowledged without a second answer or count.
    assert_eq!(w.interaction("slack-a", "secret-a", now(), &allow).await, StatusCode::OK);
    assert_eq!(w.interaction("slack-a", "secret-a", now(), &press("ember_deny", "C1", &ts)).await, StatusCode::OK);

    let card = w.card("slack-a").await;
    assert_eq!(card["notifications_delivered"], 1);
    assert_eq!(card["approvals_completed"], 1);
    assert_eq!(w.card("slack-b").await["approvals_completed"], 0);

    // The same approval cannot be posted again once answered.
    let (status, _) = w
        .call(
            Method::POST,
            "/api/tools/integrations/slack-a/slack/messages",
            true,
            json!({"channel": "C1", "text": "Deploy?", "approval": {"session": sid, "approval_id": approval_id}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn fr_s14c_an_approval_answered_elsewhere_is_not_counted_for_slack() {
    let w = world().await;
    let (sid, mut prompt) = w.held("call-2");
    let approval_id = prompt.approval_id().to_owned();
    let (_, sent) = w
        .call(
            Method::POST,
            "/api/tools/integrations/slack-a/slack/messages",
            true,
            json!({"channel": "C1", "text": "Deploy?", "approval": {"session": sid, "approval_id": approval_id}}),
        )
        .await;
    let ts = sent["ts"].as_str().unwrap().to_owned();
    w.sessions.answer(&sid, &approval_id, ApprovalDecision::Deny).await.unwrap();
    assert_eq!(prompt.decision().await, Some(ApprovalDecision::Deny));

    assert_eq!(w.interaction("slack-a", "secret-a", now(), &press("ember_allow_once", "C1", &ts)).await, StatusCode::CONFLICT);
    assert_eq!(w.card("slack-a").await["approvals_completed"], 0);
}
