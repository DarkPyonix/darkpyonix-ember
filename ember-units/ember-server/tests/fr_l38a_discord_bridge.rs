//! The Discord bridge of a Discord integration (SPEC FR-L38a), against a mock Discord HTTP server
//! that answers the documented Create Message and Get Channel Messages routes.

use std::sync::{Arc, Mutex};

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
use ember_server::session::Sessions;
use ember_server::store::{now_ms, Store};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const BOT_TOKEN: &str = "discord-bot-test-token";
const CHANNEL: &str = "111";
const SENT_ID: &str = "9000000000000000001";

#[derive(Default)]
struct Mock {
    /// Status the Create Message route answers; 200 sends a message with id [`SENT_ID`].
    post_status: u16,
    posts: Vec<Value>,
    afters: Vec<String>,
    /// Messages in the channel, any order; the route answers those after `after`, newest first.
    messages: Vec<Value>,
}

type Shared = Arc<Mutex<Mock>>;

fn authorised(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bot {BOT_TOKEN}"))
        && headers.get("user-agent").and_then(|v| v.to_str().ok()).is_some_and(|ua| ua.starts_with("DiscordBot ("))
}

async fn create_message(State(mock): State<Shared>, Path(channel): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
    assert!(authorised(&headers));
    assert_eq!(channel, CHANNEL);
    let mut mock = mock.lock().unwrap();
    let status = mock.post_status;
    if status != 200 {
        return (StatusCode::from_u16(status).unwrap(), Json(json!({"message": "Missing Permissions", "code": 50013}))).into_response();
    }
    mock.posts.push(body.clone());
    // Discord lists the bot's own message in the channel too.
    mock.messages.push(json!({"id": SENT_ID, "type": 0, "content": body["content"], "author": {"id": "5", "username": "ember-bot", "global_name": null, "bot": true}}));
    Json(json!({"id": SENT_ID, "channel_id": CHANNEL, "content": body["content"]})).into_response()
}

async fn channel_messages(State(mock): State<Shared>, Path(channel): Path<String>, headers: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>) -> impl IntoResponse {
    assert!(authorised(&headers));
    assert_eq!(channel, CHANNEL);
    assert_eq!(q.get("limit").map(String::as_str), Some("100"));
    let after: u64 = q["after"].parse().unwrap();
    let mut mock = mock.lock().unwrap();
    mock.afters.push(q["after"].clone());
    let mut page: Vec<Value> = mock.messages.iter().filter(|m| m["id"].as_str().unwrap().parse::<u64>().unwrap() > after).cloned().collect();
    page.sort_by_key(|m| std::cmp::Reverse(m["id"].as_str().unwrap().parse::<u64>().unwrap()));
    Json(Value::Array(page))
}

async fn mock_discord() -> (String, Shared) {
    let mock: Shared = Arc::new(Mutex::new(Mock { post_status: 200, ..Mock::default() }));
    let app = Router::new()
        .route("/api/v10/channels/{id}/messages", get(channel_messages).post(create_message))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/api/v10"), mock)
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
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    store.create_session("core", AgentKind::Scripted, "/tmp/x", None, "alpha").unwrap();
    let channel = store.channels(Some("core")).unwrap().into_iter().find(|c| c.default).unwrap().id;
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let (api, mock) = mock_discord().await;
    let provisioned = json!({
        "guild": {"provider": "discord", "token": BOT_TOKEN, "guild_id": "1", "channel_ids": [CHANNEL]}
    });
    let provisioning = Arc::new(Provisioning::from_json_with_discord_api(&provisioned.to_string(), &api).unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let bridge = DiscordBridge::new(store.clone(), sessions, provisioning.clone());
    let app = tools::router_with_shared_integrations(store.clone(), mcp, provisioning).merge(bridge.router());
    let (status, _) = call(
        &app,
        "POST",
        "/api/tools/integrations",
        Some(json!({"id": "team-discord", "name": "Team Discord", "provider": "discord", "connection": "guild"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    Fixture { store, app, channel, mock, _dir: dir }
}

const BRIDGES: &str = "/api/tools/integrations/team-discord/discord/bridges";
const SYNC: &str = "/api/tools/integrations/team-discord/discord/sync";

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
    let missing = "/api/tools/integrations/missing/discord/bridges";
    assert_eq!(call(&f.app, "GET", missing, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&f.app, "POST", "/api/tools/integrations/missing/discord/sync", None).await.0, StatusCode::NOT_FOUND);

    let (status, listing) = call(&f.app, "PUT", BRIDGES, Some(json!({"bridges": [{"discord_channel_id": CHANNEL, "channel": f.channel}]}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listing["bridges"][0]["discord_channel_id"], CHANNEL);
    assert_eq!(listing["bridges"][0]["channel"], f.channel.as_str());
    assert_eq!(listing["outcomes"], json!([]));
}

#[tokio::test]
async fn fr_l38a_sync_delivers_and_imports_with_outcomes_attributed_to_the_integration() {
    let f = fixture().await;
    // History before the bridge exists is not copied in either direction.
    f.store.post_channel_message(&f.channel, "user", "before the bridge").unwrap();
    f.mock.lock().unwrap().messages.push(json!({"id": snowflake(-60_000, 0), "type": 0, "content": "old", "author": {"id": "7", "username": "alice"}}));
    assert_eq!(call(&f.app, "PUT", BRIDGES, Some(json!({"bridges": [{"discord_channel_id": CHANNEL, "channel": f.channel}]}))).await.0, StatusCode::OK);

    f.store.post_channel_message(&f.channel, "user", "hello @everyone").unwrap();
    {
        let mut mock = f.mock.lock().unwrap();
        mock.messages.push(json!({"id": snowflake(60_000, 1), "type": 0, "content": "hi from discord", "author": {"id": "7", "username": "alice", "global_name": "Alice"}}));
        mock.messages.push(json!({"id": snowflake(60_000, 2), "type": 19, "content": "", "author": {"id": "8", "username": "bob", "global_name": null}}));
        mock.messages.push(json!({"id": snowflake(60_000, 3), "type": 7, "content": "joined", "author": {"id": "9", "username": "carol"}}));
    }

    let (status, sync) = call(&f.app, "POST", SYNC, None).await;
    assert_eq!(status, StatusCode::OK);
    let outcomes: Vec<(&str, &str)> = sync["outcomes"].as_array().unwrap().iter().map(|o| (o["direction"].as_str().unwrap(), o["outcome"].as_str().unwrap())).collect();
    assert_eq!(outcomes, vec![("deliver", "delivered"), ("import", "imported"), ("import", "skipped_empty")]);
    assert_eq!(sync["outcomes"][0]["discord_message_id"], SENT_ID);

    {
        let mock = f.mock.lock().unwrap();
        assert_eq!(mock.posts.len(), 1);
        assert_eq!(mock.posts[0]["content"], "나: hello @everyone");
        assert_eq!(mock.posts[0]["allowed_mentions"], json!({"parse": []}));
    }

    let messages = f.store.read_channel_messages(&f.channel, 0).unwrap();
    let imported: Vec<_> = messages.iter().filter(|m| m.from == "integration:team-discord").collect();
    assert_eq!(imported.len(), 1, "the bridge's own message and the old message are not imported");
    assert_eq!(imported[0].text, "Alice: hi from discord");
    assert_eq!(imported[0].author_kind, "integration");
    assert_eq!(imported[0].author_name, "Team Discord");
    assert_eq!(sync["outcomes"][1]["seq"], imported[0].seq);

    // Nothing new: the cursors moved, and the imported message is not sent back.
    let (_, again) = call(&f.app, "POST", SYNC, None).await;
    assert_eq!(again["outcomes"], json!([]));
    assert_eq!(f.mock.lock().unwrap().posts.len(), 1);
    assert_eq!(f.mock.lock().unwrap().afters.last().unwrap(), &snowflake_max(&f.mock));

    let (_, listing) = call(&f.app, "GET", BRIDGES, None).await;
    assert_eq!(listing["outcomes"].as_array().unwrap().len(), 3);
    assert_eq!(listing["outcomes"][0]["outcome"], "skipped_empty", "newest first");
}

fn snowflake_max(mock: &Shared) -> String {
    let mock = mock.lock().unwrap();
    mock.messages.iter().map(|m| m["id"].as_str().unwrap().parse::<u64>().unwrap()).max().unwrap().to_string()
}

#[tokio::test]
async fn fr_l38a_a_refused_delivery_keeps_the_cursor_and_retries_in_order() {
    let f = fixture().await;
    assert_eq!(call(&f.app, "PUT", BRIDGES, Some(json!({"bridges": [{"discord_channel_id": CHANNEL, "channel": f.channel}]}))).await.0, StatusCode::OK);
    f.store.post_channel_message(&f.channel, "user", "first").unwrap();
    f.store.post_channel_message(&f.channel, "user", "second").unwrap();

    f.mock.lock().unwrap().post_status = 403;
    let (_, sync) = call(&f.app, "POST", SYNC, None).await;
    assert_eq!(sync["outcomes"][0]["outcome"], "forbidden");
    assert_eq!(sync["outcomes"].as_array().unwrap().iter().filter(|o| o["direction"] == "deliver").count(), 1, "the second waits behind the first");

    f.mock.lock().unwrap().post_status = 429;
    let (_, sync) = call(&f.app, "POST", SYNC, None).await;
    assert_eq!(sync["outcomes"][0]["outcome"], "rate_limited");

    f.mock.lock().unwrap().post_status = 200;
    let (_, sync) = call(&f.app, "POST", SYNC, None).await;
    let delivered: Vec<&Value> = sync["outcomes"].as_array().unwrap().iter().filter(|o| o["direction"] == "deliver").collect();
    assert_eq!(delivered.len(), 2);
    assert!(delivered.iter().all(|o| o["outcome"] == "delivered"));
    let posts: Vec<String> = f.mock.lock().unwrap().posts.iter().map(|p| p["content"].as_str().unwrap().to_owned()).collect();
    assert_eq!(posts, vec!["나: first", "나: second"]);
}
