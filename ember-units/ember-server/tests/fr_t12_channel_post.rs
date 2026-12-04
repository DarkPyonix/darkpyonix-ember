//! An agent posts into a channel with `ember-a2a channel post` (SPEC FR-T12, FR-S9).
//!
//! The route is `POST /api/channels/{id}/post`. It carries the session's runtime token, not the
//! server token, so `auth.rs` exempts exactly that path; every other channel route still needs
//! the server token.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::auth::{self, ServerAuth};
use ember_server::events::AgentEvent;
use ember_server::session::{NewSession, Push, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";

struct World {
    sessions: Arc<Sessions>,
    a2a: Arc<A2a>,
    app: Router,
    guarded: Router,
    server_token: String,
    channel: String,
    alpha: String,
    beta: String,
    outsider: String,
    _dir: tempfile::TempDir,
}

async fn call(app: &Router, method: &str, uri: &str, auth: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri).header("host", LISTEN);
    if let Some(t) = auth {
        req = req.header("authorization", format!("Bearer {t}"));
    }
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
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn new_session(s: &Sessions, title: &str) -> String {
    s.create(NewSession {
        project: "core".into(),
        agent: AgentKind::Scripted,
        cwd: std::env::temp_dir(),
        model: None,
        title: title.into(),
        chat_mode: ember_server::store::ChatMode::Agent,
    })
    .unwrap()
    .id
}

/// A channel `review` holding `alpha` and `beta`; `outsider` is not a member.
async fn world() -> World {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), A2aConfig::new("http://127.0.0.1:1"));
    a2a.install();
    let dir = tempfile::tempdir().unwrap();
    let app = ember_server::channels::api::router_with_a2a(store, sessions.clone(), dir.path(), a2a.clone());
    let server_token = auth::load_or_create_token(dir.path()).unwrap();
    let guarded = auth::protect(app.clone(), ServerAuth::new(server_token.clone(), LISTEN.parse::<SocketAddr>().unwrap(), []));
    let (alpha, beta, outsider) =
        (new_session(&sessions, "alpha"), new_session(&sessions, "beta"), new_session(&sessions, "out"));
    let (_, c) = call(
        &app,
        "POST",
        "/api/channels",
        None,
        Some(json!({"project":"core","name":"review","agents":[alpha, beta]})),
    )
    .await;
    let channel = c["id"].as_str().unwrap().to_string();
    World { sessions, a2a, app, guarded, server_token, channel, alpha, beta, outsider, _dir: dir }
}

impl World {
    fn token(&self, session: &str) -> String {
        self.a2a.store().issue_token(session).unwrap()
    }

    /// Record a person's mention of `session` in the channel, as delivery does (FR-T12).
    fn mention(&self, session: &str) {
        self.a2a.store().insert_channel_message(&self.channel, "나", session, "please look").unwrap();
    }

    fn path(&self) -> String {
        format!("/api/channels/{}/post", self.channel)
    }

    async fn post_as(&self, token: Option<&str>, text: &str) -> (StatusCode, Value) {
        call(&self.guarded, "POST", &self.path(), token, Some(json!({ "text": text }))).await
    }

    async fn log(&self) -> Vec<Value> {
        let uri = format!("/api/channels/{}/messages", self.channel);
        let (_, all) = call(&self.guarded, "GET", &uri, Some(&self.server_token), None).await;
        all.as_array().unwrap().clone()
    }

    fn user_messages(&self, id: &str) -> usize {
        self.sessions
            .store()
            .events_after(id, 0)
            .unwrap()
            .into_iter()
            .filter(|e| matches!(e.event, AgentEvent::UserMessage { .. }))
            .count()
    }
}

#[tokio::test]
async fn fr_t12_channel_post_appends_agent_message_attributed_to_the_session() {
    let w = world().await;
    w.mention(&w.alpha);
    let mut push = w.sessions.subscribe();
    let (st, m) = w.post_as(Some(&w.token(&w.alpha)), "looks fine to me").await;
    assert_eq!(st, StatusCode::CREATED, "{m}");
    assert_eq!(m["from"], w.alpha.as_str());
    assert_eq!(m["text"], "looks fine to me");
    let log = w.log().await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["from"], w.alpha.as_str());
    let got = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match push.recv().await {
                Ok(Push::ChannelMessage { channel_id, message }) => break (channel_id, message),
                Ok(_) => continue,
                Err(e) => panic!("push closed: {e}"),
            }
        }
    })
    .await
    .expect("the post is pushed");
    assert_eq!(got.0, w.channel);
    assert_eq!(got.1.from, w.alpha);
}

#[tokio::test]
async fn fr_t12_channel_post_by_non_member_is_403() {
    let w = world().await;
    w.mention(&w.outsider);
    let (st, body) = w.post_as(Some(&w.token(&w.outsider)), "let me in").await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
    assert!(w.log().await.is_empty(), "nothing stored");
}

#[tokio::test]
async fn fr_t12_channel_post_without_or_with_bad_token_is_401() {
    let w = world().await;
    w.mention(&w.alpha);
    let (st, _) = w.post_as(None, "hi").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, body) = w.post_as(Some("not-a-token"), "hi").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "unauthorized", "the handler, not the server-token layer, answered: {body}");
    // The server token is not a session token either.
    let (st, _) = w.post_as(Some(&w.server_token), "hi").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(w.log().await.is_empty());
}

#[tokio::test]
async fn fr_t12_channel_post_without_a_recent_mention_is_403() {
    let w = world().await;
    // alpha is a member but nobody mentioned it; beta was mentioned in another channel only.
    let (st, body) = w.post_as(Some(&w.token(&w.alpha)), "unprompted").await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
    assert!(body["error"].as_str().unwrap().contains("mention"), "{body}");
    w.a2a.store().insert_channel_message("some-other-channel", "나", &w.beta, "x").unwrap();
    let (st, _) = w.post_as(Some(&w.token(&w.beta)), "wrong channel").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(w.log().await.is_empty());
}

const MINUTE_MS: i64 = 60_000;

/// A person's mention of `session` in the channel; its time in ms.
fn mention_at(w: &World, session: &str) -> i64 {
    w.a2a.store().insert_channel_message(&w.channel, "나", session, "please look").unwrap().created_at
}

fn forbidden(r: Result<(), ember_server::a2a::A2aError>) -> bool {
    matches!(r, Err(ember_server::a2a::A2aError::Forbidden(_)))
}

#[tokio::test]
async fn fr_t12_the_mention_window_expires_after_30_minutes() {
    let w = world().await;
    let t = mention_at(&w, &w.alpha);
    // The agent answers, which closes the mention thread: later posts rest on the window alone.
    let (st, b) = w.post_as(Some(&w.token(&w.alpha)), "on it").await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    assert!(w.a2a.check_channel_post_at(&w.alpha, &w.channel, t + 30 * MINUTE_MS - 1).is_ok());
    match w.a2a.check_channel_post_at(&w.alpha, &w.channel, t + 30 * MINUTE_MS + 1) {
        Err(ember_server::a2a::A2aError::Forbidden(m)) => assert!(m.contains("30 minutes"), "{m}"),
        other => panic!("expected Forbidden after 30 minutes, got {other:?}"),
    }
}

#[tokio::test]
async fn fr_t12_an_open_mention_thread_allows_an_answer_after_the_window() {
    let w = world().await;
    let t = mention_at(&w, &w.alpha);
    // A long turn: 45 minutes later the agent has not answered yet, so it may.
    assert!(w.a2a.check_channel_post_at(&w.alpha, &w.channel, t + 45 * MINUTE_MS).is_ok());
    // Its answer closes the thread: a second post at 45 minutes needs a new mention.
    let (st, b) = w.post_as(Some(&w.token(&w.alpha)), "done, see the PR").await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    assert!(forbidden(w.a2a.check_channel_post_at(&w.alpha, &w.channel, t + 45 * MINUTE_MS)));
    // A new mention opens a new thread (a few ms later, so it is after the answer).
    tokio::time::sleep(Duration::from_millis(5)).await;
    let t2 = mention_at(&w, &w.alpha);
    assert!(w.a2a.check_channel_post_at(&w.alpha, &w.channel, t2 + 45 * MINUTE_MS).is_ok());
}

#[tokio::test]
async fn fr_t12_an_open_mention_thread_closes_after_24_hours() {
    let w = world().await;
    let t = mention_at(&w, &w.alpha);
    let day = 24 * 60 * MINUTE_MS;
    assert!(w.a2a.check_channel_post_at(&w.alpha, &w.channel, t + day).is_ok());
    assert!(forbidden(w.a2a.check_channel_post_at(&w.alpha, &w.channel, t + day + 1)));
    // A member never mentioned here has no thread, and a mention elsewhere opens none here.
    assert!(forbidden(w.a2a.check_channel_post_at(&w.beta, &w.channel, t + 1)));
    w.a2a.store().insert_channel_message("some-other-channel", "나", &w.beta, "x").unwrap();
    assert!(forbidden(w.a2a.check_channel_post_at(&w.beta, &w.channel, t + 45 * MINUTE_MS)));
}

#[tokio::test]
async fn fr_t12_channel_post_is_rate_limited_429() {
    let w = world().await;
    w.mention(&w.alpha);
    w.mention(&w.beta);
    let (ta, tb) = (w.token(&w.alpha), w.token(&w.beta));
    for i in 0..ember_server::a2a::CHANNEL_POSTS_PER_MINUTE {
        let (st, b) = w.post_as(Some(&ta), &format!("post {i}")).await;
        assert_eq!(st, StatusCode::CREATED, "{b}");
    }
    let (st, body) = w.post_as(Some(&ta), "one too many").await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["code"], "rate_limited");
    // The limit is per session: beta still posts.
    let (st, b) = w.post_as(Some(&tb), "my turn").await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    assert_eq!(w.log().await.len() as u32, ember_server::a2a::CHANNEL_POSTS_PER_MINUTE + 1);
}

#[tokio::test]
async fn fr_t12_channel_post_works_when_the_agents_own_a2a_is_off() {
    let w = world().await;
    w.mention(&w.alpha);
    w.a2a.set_session_enabled(&w.alpha, false).unwrap();
    let (st, b) = w.post_as(Some(&w.token(&w.alpha)), "replying anyway").await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    // Still gated by the mention: with A2A off, a new mention is refused, so no row exists for beta.
    w.a2a.set_session_enabled(&w.beta, false).unwrap();
    let (st, _) = w.post_as(Some(&w.token(&w.beta)), "no mention").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn fr_t12_agent_message_with_at_name_triggers_no_delivery() {
    let w = world().await;
    w.mention(&w.alpha);
    let before = w.a2a.store().pending_for(&w.beta).unwrap().len();
    let (st, m) = w.post_as(Some(&w.token(&w.alpha)), "@beta please take over").await;
    assert_eq!(st, StatusCode::CREATED, "{m}");
    assert_eq!(m["mentions"], json!([]), "an agent's message parses no mentions: {m}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.user_messages(&w.beta), 0, "beta got no turn");
    assert_eq!(w.a2a.store().pending_for(&w.beta).unwrap().len(), before);
}

#[tokio::test]
async fn fr_s9_channels_user_routes_still_need_the_server_token_and_post_needs_the_runtime_token() {
    let w = world().await;
    w.mention(&w.alpha);
    let id = &w.channel;
    for (method, uri) in [
        ("POST", format!("/api/channels/{id}/messages")),
        ("GET", format!("/api/channels/{id}/messages")),
        ("GET", format!("/api/channels/{id}")),
        ("POST", format!("/api/channels/{id}/read")),
        ("GET", "/api/channels".to_string()),
        ("GET", format!("/api/channels/{id}/post")),
        ("POST", format!("/api/channels/{id}/post/extra")),
        ("POST", format!("/api/channels/{id}/x/post")),
    ] {
        let (st, _) = call(&w.guarded, method, &uri, None, Some(json!({"text": "hi"}))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{method} {uri} needs the server token");
    }
    // A runtime token does not open a user route.
    let (st, _) = call(&w.guarded, "GET", "/api/channels", Some(&w.token(&w.alpha)), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // The post route takes the runtime token and reaches the handler.
    let (st, b) = w.post_as(Some(&w.token(&w.alpha)), "hi").await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    // The Host check still applies to it.
    let req = Request::builder()
        .method("POST")
        .uri(w.path())
        .header("host", "evil.example")
        .header("authorization", format!("Bearer {}", w.token(&w.alpha)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"text":"x"}).to_string()))
        .unwrap();
    assert_eq!(w.guarded.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let _ = &w.app;
}

#[tokio::test]
async fn fr_t12_instructions_name_channel_post() {
    let w = world().await;
    let text = w.a2a.instructions();
    assert!(text.contains("# Channels"), "{text}");
    assert!(text.contains("ember-a2a channel post <channel-id>"), "{text}");
    assert!(text.contains("not shown in the channel"), "{text}");
}

/// Real model turns calling `channel_post`, one per harness, recorded on 2026-12-05 (#1350).
///
/// Each harness was given the `ember-channels` server through its own extension point (Claude
/// Code `--mcp-config`, Codex `-c mcp_servers.…` with `approval_mode="approve"`, agy
/// `.agents/mcp_config.json`, ACP `session/new` `mcpServers` on `agy acp`) and one prompt holding
/// a mention header. The server it talked to was a recorder answering with the same
/// `initialize` and `tools/list` as `ember-a2a mcp`; `<harness>.frames.jsonl` is every frame the
/// harness sent it, `<harness>.stream.jsonl` is what the harness printed. Local paths are
/// rewritten to `/work/...` and `/home/user`.
///
/// The tests replay the recorded frames, in order, into the real `ember-a2a mcp` with a member's
/// runtime token, so the harness's own handshake and call reach the real server and the post
/// lands in the channel.
mod recorded_turns {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    /// The channel id in the recorded prompt; the replay swaps it for the test channel's id.
    const RECORDED_CHANNEL: &str = "6f1c2a9e-1b7d-4c55-9e0a-3f2b8d4c7a10";

    fn fixture(name: &str) -> Vec<Value> {
        let path = format!("{}/tests/fixtures/channel_post_turns/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{path}: not JSON ({e}): {l}")))
            .collect()
    }

    /// The one `tools/call` the harness sent: it names `channel_post`, passes only `channel` and
    /// `text`, and uses the channel id from the mention header.
    fn recorded_call(frames: &[Value]) -> &Value {
        let calls: Vec<_> = frames.iter().filter(|f| f["method"] == "tools/call").collect();
        assert_eq!(calls.len(), 1, "one call per turn: {calls:?}");
        let p = &calls[0]["params"];
        assert_eq!(p["name"], "channel_post", "{p}");
        let args = p["arguments"].as_object().expect("arguments object");
        let mut keys: Vec<_> = args.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["channel", "text"], "{p}");
        assert_eq!(args["channel"], RECORDED_CHANNEL, "{p}");
        assert!(!args["text"].as_str().unwrap().trim().is_empty());
        let methods: Vec<_> = frames.iter().filter_map(|f| f["method"].as_str()).collect();
        let at = |m: &str| methods.iter().position(|x| *x == m).unwrap_or_else(|| panic!("no {m} in {methods:?}"));
        assert!(at("initialize") < at("tools/list") && at("tools/list") < at("tools/call"), "{methods:?}");
        &p["arguments"]["text"]
    }

    /// Replay `frames` into the real `ember-a2a mcp` as `alpha`, mentioned in `review`; return the
    /// answer to the `tools/call` and the channel log.
    async fn replay(frames: &[Value]) -> (Value, Vec<Value>, String) {
        let w = world().await;
        w.mention(&w.alpha);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let served = auth::protect(w.app.clone(), ServerAuth::new(w.server_token.clone(), addr, []));
        tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
        let token = w.token(&w.alpha);
        let channel = w.channel.clone();
        let frames: Vec<Value> = frames
            .iter()
            .map(|f| serde_json::from_str(&f.to_string().replace(RECORDED_CHANNEL, &channel)).unwrap())
            .collect();
        let url = format!("http://{addr}");
        let answers = tokio::task::spawn_blocking(move || {
            let mut child = Command::new(env!("CARGO_BIN_EXE_ember-a2a"))
                .arg("mcp")
                .env("EMBER_URL", &url)
                .env("EMBER_RUNTIME_TOKEN", &token)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut out = BufReader::new(child.stdout.take().unwrap());
            let mut answers = vec![];
            for f in &frames {
                writeln!(stdin, "{f}").unwrap();
                stdin.flush().unwrap();
                if f.get("id").is_some() {
                    let mut line = String::new();
                    out.read_line(&mut line).unwrap();
                    let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
                    assert_eq!(v["id"], f["id"], "answers come in order: {v}");
                    answers.push((f["method"].as_str().unwrap().to_string(), v));
                }
            }
            drop(stdin);
            assert_eq!(child.wait().unwrap().code(), Some(0));
            answers
        })
        .await
        .unwrap();
        for (method, v) in &answers {
            match method.as_str() {
                "initialize" => assert_eq!(v["result"]["serverInfo"]["name"], "ember-channels", "{v}"),
                "tools/list" => assert_eq!(v["result"]["tools"][0]["name"], "channel_post", "{v}"),
                "server/discover" => assert_eq!(v["error"]["code"], -32601, "{v}"),
                _ => {}
            }
        }
        let call = answers.into_iter().find(|(m, _)| m == "tools/call").expect("the call was answered").1;
        let log = w.log().await;
        (call, log, w.alpha.clone())
    }

    async fn assert_turn_posts(harness: &str) {
        let frames = fixture(&format!("{harness}.frames.jsonl"));
        let text = recorded_call(&frames).clone();
        let (call, log, alpha) = replay(&frames).await;
        assert!(call["result"]["isError"].is_null(), "{call}");
        assert!(call["result"]["content"][0]["text"].as_str().unwrap().starts_with("Posted message "), "{call}");
        let mine: Vec<_> = log.iter().filter(|m| m["from"] == alpha.as_str()).collect();
        assert_eq!(mine.len(), 1, "{log:?}");
        assert_eq!(mine[0]["text"], text);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fr_t12_recorded_claude_code_turn_posts_through_the_real_server() {
        let stream = fixture("claude.stream.jsonl");
        let init = stream.iter().find(|l| l["type"] == "system" && l["mcp_servers"].is_array()).expect("init line");
        assert_eq!(init["claude_code_version"], "2.1.337");
        assert_eq!(init["mcp_servers"][0], json!({ "name": "ember-channels", "status": "connected", "source": "dynamic" }));
        let uses: Vec<_> = stream
            .iter()
            .filter(|l| l["type"] == "assistant")
            .flat_map(|l| l["message"]["content"].as_array().unwrap().iter())
            .filter(|c| c["type"] == "tool_use" && c["name"] == "mcp__ember-channels__channel_post")
            .collect();
        assert_eq!(uses.len(), 1, "the model called the tool once by its MCP name");
        let done = stream.iter().find(|l| l["type"] == "result").unwrap();
        assert_eq!(done["is_error"], false);
        let frames = fixture("claude.frames.jsonl");
        assert_eq!(recorded_call(&frames), &uses[0]["input"]["text"]);
        assert_turn_posts("claude").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fr_t12_recorded_codex_turn_posts_through_the_real_server() {
        let stream = fixture("codex.stream.jsonl");
        let items: Vec<_> = stream
            .iter()
            .filter(|l| l["type"] == "item.completed" && l["item"]["type"] == "mcp_tool_call")
            .map(|l| &l["item"])
            .collect();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["server"], "ember-channels");
        assert_eq!(items[0]["tool"], "channel_post");
        assert_eq!(items[0]["status"], "completed");
        assert!(items[0]["error"].is_null());
        // approval_mode="approve" let the call run with no approval request: none is in the stream.
        assert!(stream.iter().all(|l| !l.to_string().contains("elicitation")));
        let frames = fixture("codex.frames.jsonl");
        assert!(frames.iter().all(|f| f["method"] != "elicitation/create"));
        assert_eq!(recorded_call(&frames), &items[0]["arguments"]["text"]);
        assert_turn_posts("codex").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fr_t12_recorded_agy_turn_posts_through_the_real_server() {
        let stream = fixture("agy.stream.jsonl");
        let done: Vec<_> = stream
            .iter()
            .map(|l| &l["step_update"])
            .filter(|s| s["tool_name"] == "call_mcp_tool" && s["state"] == "DONE")
            .collect();
        assert_eq!(done.len(), 1);
        let p = &done[0]["tool_info"]["parameters"];
        // The call reaches agy's tools as `call_mcp_tool {ServerName, ToolName}`.
        assert_eq!(p["ServerName"], "ember-channels");
        assert_eq!(p["ToolName"], "channel_post");
        assert!(done[0]["tool_info"]["output"].as_str().unwrap().starts_with("Posted message "));
        let result = stream.iter().find(|l| l["event"] == "result").unwrap();
        assert_eq!(result["result"]["status"], "SUCCESS");
        let frames = fixture("agy.frames.jsonl");
        assert_eq!(frames.iter().find(|f| f["method"] == "initialize").unwrap()["params"]["clientInfo"]["name"], "antigravity-client");
        assert_eq!(recorded_call(&frames), &p["Arguments"]["text"]);
        assert_turn_posts("agy").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fr_t12_recorded_acp_turn_posts_through_the_real_server() {
        let stream = fixture("acp.stream.jsonl");
        // The session was opened with the server in the shape Ember's ACP adapter sends.
        let new: Vec<_> = stream
            .iter()
            .filter(|l| l["dir"] == "client" && l["frame"]["method"] == "session/new")
            .map(|l| &l["frame"])
            .collect();
        assert_eq!(new.len(), 1);
        let server = &new[0]["params"]["mcpServers"][0];
        assert_eq!(server["name"], "ember-channels");
        assert!(server["args"].is_array() && server["env"].is_array(), "{server}");
        let shape = fixture_shape();
        let keys = |v: &Value| {
            let mut k: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(keys(server), keys(&shape["params"]["mcpServers"][0]));
        // The agent asked once before running the tool, naming server and tool.
        let asks: Vec<_> = stream
            .iter()
            .filter(|l| l["dir"] == "agent" && l["frame"]["method"] == "session/request_permission")
            .map(|l| &l["frame"]["params"]["toolCall"])
            .collect();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0]["name"], "mcp_ember-channels_channel_post");
        let completed: Vec<_> = stream
            .iter()
            .map(|l| &l["frame"]["params"]["update"])
            .filter(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed")
            .collect();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0]["name"], "mcp_ember-channels_channel_post");
        let end = stream.iter().find(|l| l["frame"]["result"]["stopReason"].is_string()).unwrap();
        assert_eq!(end["frame"]["result"]["stopReason"], "end_turn");
        let frames = fixture("acp.frames.jsonl");
        assert_eq!(recorded_call(&frames), &completed[0]["args"]["text"]);
        assert_turn_posts("acp").await;
    }

    fn fixture_shape() -> Value {
        let path = format!("{}/tests/fixtures/acp/session_new_channel_post.json", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }
}
