//! The Discord bridge of a Discord integration (SPEC FR-L38a), against a mock Discord REST server
//! (Get Gateway Bot, Create Message, Get Channel Messages) and a mock Gateway WebSocket server
//! that the test scripts frame by frame, as Discord's Gateway documentation describes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::api::integration_cards::discord_bridge::DiscordBridge;
use ember_server::api::integration_cards::Provisioning;
use ember_server::api::tools;
use ember_server::mcp::McpRegistry;
use ember_server::owner::preferences::{self, Language, OwnerPreferences};
use ember_server::session::Sessions;
use ember_server::store::{now_ms, Store};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{Request as WsRequest, Response as WsResponse};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::WebSocketStream;
use tower::ServiceExt;

const BOT_TOKEN: &str = "discord-bot-test-token";
const BOT_USER: &str = "5";
const CHANNEL: &str = "111";
const SENT_ID: &str = "9000000000000000001";
const INTENTS: u64 = 1 + 512 + 32768;
const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Mock {
    /// Status Create Message answers; 200 sends a message with id [`SENT_ID`].
    post_status: u16,
    posts: Vec<Value>,
    /// Messages in the channel, any order; Get Channel Messages answers those after `after`.
    messages: Vec<Value>,
    gateway_url: String,
}

type Shared = Arc<Mutex<Mock>>;

fn authorised(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bot {BOT_TOKEN}"))
        && headers.get("user-agent").and_then(|v| v.to_str().ok()).is_some_and(|ua| ua.starts_with("DiscordBot ("))
}

async fn gateway_bot(State(mock): State<Shared>, headers: HeaderMap) -> impl IntoResponse {
    assert!(authorised(&headers));
    let url = mock.lock().unwrap().gateway_url.clone();
    Json(json!({"url": url, "shards": 1, "session_start_limit": {"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}))
}

async fn create_message(State(mock): State<Shared>, Path(channel): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
    assert!(authorised(&headers));
    assert_eq!(channel, CHANNEL);
    let mut mock = mock.lock().unwrap();
    match mock.post_status {
        200 => {}
        429 => return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"message": "You are being rate limited.", "retry_after": 0.05, "global": false}))).into_response(),
        status => return (StatusCode::from_u16(status).unwrap(), Json(json!({"message": "Missing Permissions", "code": 50013}))).into_response(),
    }
    mock.posts.push(body.clone());
    Json(json!({"id": SENT_ID, "channel_id": CHANNEL, "content": body["content"], "author": {"id": BOT_USER, "username": "ember-bot"}})).into_response()
}

async fn channel_messages(State(mock): State<Shared>, Path(channel): Path<String>, headers: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>) -> impl IntoResponse {
    assert!(authorised(&headers));
    assert_eq!(channel, CHANNEL);
    assert_eq!(q.get("limit").map(String::as_str), Some("100"));
    let after: u64 = q["after"].parse().unwrap();
    let mock = mock.lock().unwrap();
    let mut page: Vec<Value> = mock.messages.iter().filter(|m| m["id"].as_str().unwrap().parse::<u64>().unwrap() > after).cloned().collect();
    page.sort_by_key(|m| std::cmp::Reverse(m["id"].as_str().unwrap().parse::<u64>().unwrap()));
    Json(Value::Array(page))
}

/// A snowflake for a time `offset_ms` from now (Discord epoch 2015-01-01).
fn snowflake(offset_ms: i64, increment: u64) -> String {
    ((((now_ms() + offset_ms) - 1_420_070_400_000) as u64) << 22 | increment).to_string()
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert!(!value.to_string().contains(BOT_TOKEN));
    (status, value)
}

struct Fixture {
    store: Arc<Store>,
    app: Router,
    channel: String,
    mock: Shared,
    gateway: TcpListener,
    gateway_addr: String,
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    store.create_session("core", AgentKind::Scripted, "/tmp/x", None, "alpha").unwrap();
    let channel = store.channels(Some("core")).unwrap().into_iter().find(|c| c.default).unwrap().id;
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);

    let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_addr = format!("ws://{}", gateway.local_addr().unwrap());
    let mock: Shared = Arc::new(Mutex::new(Mock { post_status: 200, gateway_url: gateway_addr.clone(), ..Mock::default() }));
    let rest = Router::new()
        .route("/api/v10/gateway/bot", get(gateway_bot))
        .route("/api/v10/channels/{id}/messages", get(channel_messages).post(create_message))
        .with_state(mock.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api/v10", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, rest).await.unwrap() });

    let provisioned = json!({
        "guild": {"provider": "discord", "token": BOT_TOKEN, "guild_id": "1", "channel_ids": [CHANNEL]}
    });
    let provisioning = Arc::new(Provisioning::from_json_with_discord_api(&provisioned.to_string(), &api).unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let bridge = DiscordBridge::new(store.clone(), sessions.clone(), provisioning.clone());
    bridge.clone().start();
    let app = tools::router_with_integrations(store.clone(), mcp, provisioning)
        .merge(bridge.router())
        .merge(ember_server::channels::api::router(store.clone(), sessions));
    let (status, _) = call(
        &app,
        "POST",
        "/api/tools/integrations",
        Some(json!({"id": "team-discord", "name": "Team Discord", "provider": "discord", "connection": "guild"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    Fixture { store, app, channel, mock, gateway, gateway_addr, _dir: dir }
}

const BRIDGES: &str = "/api/tools/integrations/team-discord/discord/bridges";

fn bridges(channel: &str) -> Value {
    json!({"bridges": [{"discord_channel_id": CHANNEL, "channel": channel}]})
}

/// Accept the bridge's next gateway connection; returns it with the request path and query.
async fn accept(listener: &TcpListener) -> (WebSocketStream<TcpStream>, String) {
    let (stream, _) = tokio::time::timeout(WAIT, listener.accept()).await.expect("the bridge connects").unwrap();
    let seen = Arc::new(Mutex::new(String::new()));
    let record = seen.clone();
    // The callback type is tungstenite's, which returns its error response unboxed.
    #[allow(clippy::result_large_err)]
    let ws = tokio_tungstenite::accept_hdr_async(stream, move |req: &WsRequest, res: WsResponse| {
        *record.lock().unwrap() = req.uri().to_string();
        Ok(res)
    })
    .await
    .unwrap();
    let uri = seen.lock().unwrap().clone();
    (ws, uri)
}

async fn send(ws: &mut WebSocketStream<TcpStream>, value: Value) {
    ws.send(Frame::Text(value.to_string().into())).await.unwrap();
}

/// The next payload with opcode `op`; heartbeats on the way are acknowledged (op 11).
async fn expect_op(ws: &mut WebSocketStream<TcpStream>, op: u64) -> Value {
    tokio::time::timeout(WAIT, async {
        loop {
            let frame = ws.next().await.expect("open").unwrap();
            let Frame::Text(text) = frame else { continue };
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            if value["op"] == op {
                return value;
            }
            if value["op"] == 1 {
                send(ws, json!({"op": 11})).await;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("op {op} within {WAIT:?}"))
}

async fn until<F: Fn() -> bool>(what: &str, done: F) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn last_outcome(app: &Router) -> String {
    let (_, listing) = call(app, "GET", BRIDGES, None).await;
    listing["outcomes"][0]["outcome"].as_str().unwrap_or_default().to_owned()
}

fn imported(store: &Store, channel: &str) -> Vec<ember_server::channels::Message> {
    store.read_channel_messages(channel, 0).unwrap().into_iter().filter(|m| m.from == "integration:team-discord").collect()
}

/// Sets the owner's display name in the owner preferences (FR-S27), which the bridge reads at send time.
fn set_display_name(store: &Store, name: Option<&str>) {
    let owner = OwnerPreferences { time_zone: None, language: Language::Ko, display_name: name.map(str::to_owned) };
    preferences::save(store, &owner).unwrap();
}

#[tokio::test]
async fn fr_l38a_owner_bridges_only_provisioned_discord_channels_to_existing_ember_channels() {
    let f = fixture().await;
    for body in [
        json!({"bridges": [{"discord_channel_id": "222", "channel": f.channel}]}),
        json!({"bridges": [{"discord_channel_id": CHANNEL, "channel": "missing"}]}),
        json!({"bridges": [{"discord_channel_id": CHANNEL, "channel": f.channel}, {"discord_channel_id": CHANNEL, "channel": f.channel}]}),
    ] {
        assert_eq!(call(&f.app, "PUT", BRIDGES, Some(body)).await.0, StatusCode::BAD_REQUEST);
    }
    // There is no per-bridge name: the owner's display name lives in the owner preferences (FR-S27).
    assert_eq!(
        call(&f.app, "PUT", BRIDGES, Some(json!({"owner_name": "Brew", "bridges": []}))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(call(&f.app, "PUT", BRIDGES, Some(json!({}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(&f.app, "GET", "/api/tools/integrations/missing/discord/bridges", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&f.app, "POST", "/api/tools/integrations/team-discord/discord/sync", None).await.0, StatusCode::NOT_FOUND, "there is no sync route");

    let (status, listing) = call(&f.app, "PUT", BRIDGES, Some(bridges(&f.channel))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(listing.get("owner_name").is_none());
    assert_eq!(listing["bridges"][0]["discord_channel_id"], CHANNEL);
    assert_eq!(listing["bridges"][0]["channel"], f.channel.as_str());
    assert_eq!(listing["outcomes"], json!([]));
}

#[tokio::test]
async fn fr_l38a_gateway_identifies_heartbeats_imports_resumes_and_identifies_after_an_invalid_session() {
    let f = fixture().await;
    // History before the bridge exists is not copied.
    f.mock.lock().unwrap().messages.push(json!({"id": snowflake(-60_000, 0), "type": 0, "content": "old", "author": {"id": "7", "username": "alice"}}));
    assert_eq!(call(&f.app, "PUT", BRIDGES, Some(bridges(&f.channel))).await.0, StatusCode::OK);

    // 1. A new session: Hello, Identify, READY, heartbeat and its ACK, MESSAGE_CREATE.
    let (mut ws, uri) = accept(&f.gateway).await;
    assert_eq!(uri, "/?v=10&encoding=json");
    send(&mut ws, json!({"op": 10, "d": {"heartbeat_interval": 1000}})).await;
    let identify = expect_op(&mut ws, 2).await;
    assert_eq!(identify["d"]["token"], BOT_TOKEN);
    assert_eq!(identify["d"]["intents"], INTENTS);
    for key in ["os", "browser", "device"] {
        assert!(identify["d"]["properties"][key].is_string(), "{key}");
    }
    let resume_url = format!("{}/resume", f.gateway_addr);
    send(&mut ws, json!({"op": 0, "s": 1, "t": "READY", "d": {"v": 10, "session_id": "s1", "resume_gateway_url": resume_url, "user": {"id": BOT_USER, "username": "ember-bot"}}})).await;
    // The first heartbeat may come before READY (null); a later one carries the last sequence.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Frame::Text(text) = ws.next().await.unwrap().unwrap() else { continue };
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            if value["op"] == 1 {
                assert!(value["d"].is_null() || value["d"] == 1, "{value}");
                send(&mut ws, json!({"op": 11})).await;
                if value["d"] == 1 {
                    return;
                }
            }
        }
    })
    .await
    .expect("a heartbeat with the last sequence, acknowledged");

    let message = |s: u64, id: String, channel: &str, author: &str, content: &str| json!({"op": 0, "s": s, "t": "MESSAGE_CREATE", "d": {
        "id": id, "channel_id": channel, "guild_id": "1", "type": 0, "content": content,
        "author": {"id": author, "username": "alice", "global_name": "Alice"}}});
    send(&mut ws, message(2, snowflake(60_000, 1), "999", "7", "another channel")).await;
    send(&mut ws, message(3, snowflake(60_000, 2), CHANNEL, BOT_USER, "Brew: our own")).await;
    send(&mut ws, message(4, snowflake(60_000, 3), CHANNEL, "7", "hi from discord")).await;
    until("the gateway message reaches Ember", || !imported(&f.store, &f.channel).is_empty()).await;
    let got = imported(&f.store, &f.channel);
    assert_eq!(got.len(), 1, "other channels, the bot's own and old messages are not imported");
    assert_eq!(got[0].text, "Alice: hi from discord");
    assert_eq!(got[0].author_kind, "integration");
    assert_eq!(got[0].author_name, "Team Discord");

    // 2. Disconnect: the bridge resumes on resume_gateway_url with the last sequence.
    ws.send(Frame::Close(Some(CloseFrame { code: CloseCode::from(4000), reason: "unknown error".into() }))).await.unwrap();
    drop(ws);
    let (mut ws, uri) = accept(&f.gateway).await;
    assert_eq!(uri, "/resume/?v=10&encoding=json");
    send(&mut ws, json!({"op": 10, "d": {"heartbeat_interval": 1000}})).await;
    let resume = expect_op(&mut ws, 6).await;
    assert_eq!(resume["d"], json!({"token": BOT_TOKEN, "session_id": "s1", "seq": 4}));
    // A replayed event is not imported twice.
    send(&mut ws, message(4, snowflake(60_000, 3), CHANNEL, "7", "hi from discord")).await;
    send(&mut ws, json!({"op": 0, "s": 5, "t": "RESUMED", "d": {}})).await;

    // 3. Invalid session, not resumable: a fresh connection from Get Gateway Bot identifies.
    send(&mut ws, json!({"op": 9, "d": false})).await;
    let (mut ws, uri) = accept(&f.gateway).await;
    assert_eq!(uri, "/?v=10&encoding=json");
    send(&mut ws, json!({"op": 10, "d": {"heartbeat_interval": 1000}})).await;
    let identify = expect_op(&mut ws, 2).await;
    assert_eq!(identify["d"]["intents"], INTENTS);
    assert_eq!(imported(&f.store, &f.channel).len(), 1);

    let (_, listing) = call(&f.app, "GET", BRIDGES, None).await;
    let outcomes: Vec<&str> = listing["outcomes"].as_array().unwrap().iter().map(|o| o["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, vec!["imported"]);
    assert_eq!(listing["outcomes"][0]["seq"], got[0].seq);
}

#[tokio::test]
async fn fr_l38a_ember_messages_go_out_with_the_display_name_and_a_refusal_retries_in_order() {
    let f = fixture().await;
    set_display_name(&f.store, Some("Brew"));
    let posts = |mock: &Shared| -> Vec<String> { mock.lock().unwrap().posts.iter().map(|p| p["content"].as_str().unwrap().to_owned()).collect() };
    let messages = format!("/api/channels/{}/messages", f.channel);
    // Written before the bridge: never sent.
    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "before the bridge"}))).await.0, StatusCode::CREATED);
    assert_eq!(call(&f.app, "PUT", BRIDGES, Some(bridges(&f.channel))).await.0, StatusCode::OK);

    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "hello @everyone"}))).await.0, StatusCode::CREATED);
    until("the message reaches Discord", || posts(&f.mock).len() == 1).await;
    assert_eq!(posts(&f.mock), vec!["Brew: hello @everyone"]);
    assert_eq!(f.mock.lock().unwrap().posts[0]["allowed_mentions"], json!({"parse": []}));

    // Refused: the cursor stays, and the next message retries the first one first.
    f.mock.lock().unwrap().post_status = 403;
    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "first"}))).await.0, StatusCode::CREATED);
    let deadline = tokio::time::Instant::now() + WAIT;
    while last_outcome(&f.app).await != "forbidden" {
        assert!(tokio::time::Instant::now() < deadline, "forbidden is recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f.mock.lock().unwrap().post_status = 200;
    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "second"}))).await.0, StatusCode::CREATED);
    until("both reach Discord", || posts(&f.mock).len() == 3).await;
    assert_eq!(posts(&f.mock), vec!["Brew: hello @everyone", "Brew: first", "Brew: second"]);

    // Rate limited: retried after Discord's retry_after without another message.
    f.mock.lock().unwrap().post_status = 429;
    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "third"}))).await.0, StatusCode::CREATED);
    let deadline = tokio::time::Instant::now() + WAIT;
    while last_outcome(&f.app).await != "rate_limited" {
        assert!(tokio::time::Instant::now() < deadline, "rate_limited is recorded");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    f.mock.lock().unwrap().post_status = 200;
    until("the rate-limited message is retried", || posts(&f.mock).len() == 4).await;
    assert_eq!(posts(&f.mock)[3], "Brew: third");
}

#[tokio::test]
async fn fr_l38a_without_a_display_name_the_owner_messages_are_not_sent() {
    let f = fixture().await;
    let posts = |mock: &Shared| -> Vec<String> { mock.lock().unwrap().posts.iter().map(|p| p["content"].as_str().unwrap().to_owned()).collect() };
    let messages = format!("/api/channels/{}/messages", f.channel);
    assert_eq!(call(&f.app, "PUT", BRIDGES, Some(bridges(&f.channel))).await.0, StatusCode::OK);

    // No name is invented: the owner's message is recorded and not sent.
    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "nameless"}))).await.0, StatusCode::CREATED);
    let deadline = tokio::time::Instant::now() + WAIT;
    while last_outcome(&f.app).await != "no_display_name" {
        assert!(tokio::time::Instant::now() < deadline, "no_display_name is recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, listing) = call(&f.app, "GET", BRIDGES, None).await;
    assert!(listing["outcomes"][0]["seq"].is_i64());
    assert!(posts(&f.mock).is_empty());

    // The cursor moved on: once a name is set, only later messages go out, with that name.
    set_display_name(&f.store, Some("Brew"));
    assert_eq!(call(&f.app, "POST", &messages, Some(json!({"text": "named"}))).await.0, StatusCode::CREATED);
    until("the named message reaches Discord", || posts(&f.mock).len() == 1).await;
    assert_eq!(posts(&f.mock), vec!["Brew: named"]);
}
