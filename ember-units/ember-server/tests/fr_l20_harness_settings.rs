//! FR-L20c, FR-L20e (#1203): every harness setting is stored on the server and reaches the next
//! agent start; the model list comes from the server.
//!
//! Written test first; not compiled or run by the author.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::accounts::profiles::{self, AccountMode, OnFail, Policy, Profile, ProfileBody};
use ember_server::agents::catalog::ModelInfo;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::AgentEvent;
use ember_server::session::Sessions;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";

/// An adapter of `kind` that is the scripted agent underneath, with a fixed model list.
struct Fake {
    kind: AgentKind,
    models: Result<Vec<ModelInfo>, String>,
}

#[async_trait]
impl AgentAdapter for Fake {
    fn kind(&self) -> AgentKind {
        self.kind
    }

    async fn detect(&self) -> Detected {
        Detected { kind: self.kind, installed: true, version: Some("test".into()) }
    }

    async fn models(&self) -> anyhow::Result<Vec<ModelInfo>> {
        self.models.clone().map_err(|e| anyhow::anyhow!(e))
    }

    async fn start(
        &self,
        req: StartRequest,
        events: mpsc::Sender<AgentEvent>,
    ) -> anyhow::Result<Box<dyn AgentRun>> {
        ScriptedAdapter.start(req, events).await
    }
}

fn model(id: &str) -> ModelInfo {
    ModelInfo { id: id.into(), name: id.to_uppercase(), efforts: vec!["High".into()], default_effort: Some("High".into()) }
}

fn fake(kind: AgentKind) -> Arc<dyn AgentAdapter> {
    Arc::new(Fake { kind, models: Ok(Vec::new()) })
}

fn sessions_on(store: Arc<Store>) -> Arc<Sessions> {
    Sessions::new(
        store,
        vec![
            Arc::new(Fake { kind: AgentKind::ClaudeCode, models: Ok(vec![model("opus"), model("haiku")]) }),
            Arc::new(Fake { kind: AgentKind::Codex, models: Err("codex app-server exited before answering".into()) }),
            fake(AgentKind::Antigravity),
            Arc::new(ScriptedAdapter),
        ],
    )
}

fn sessions() -> (Arc<Store>, Arc<Sessions>) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    (store.clone(), sessions_on(store))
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

async fn put(app: &Router, agent: &str, body: Value) -> (StatusCode, Value) {
    call(app, Method::PUT, &format!("/api/agents/{agent}/settings"), Some(body)).await
}

async fn settings(app: &Router) -> Value {
    let (st, body) = call(app, Method::GET, "/api/agents/settings", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    body["settings"].clone()
}

/// A profile stored directly (the API checks accounts; these tests need none).
fn store_profile(store: &Store, id: &str, harness: &str) {
    let body = ProfileBody {
        name: id.into(),
        harness: harness.into(),
        mode: AccountMode::Auto,
        accounts: vec!["acct".into()],
        threshold: 90,
        policy: Policy::Order,
        on_fail: OnFail::NextAccount,
        proxy: None,
        proxy_provider: None,
    };
    profiles::put(store, &Profile { id: id.into(), body }).unwrap();
}

#[tokio::test]
async fn fr_l20c_put_all_keys_then_get() {
    let (store, s) = sessions();
    store_profile(&store, "pf-1", "claude-code");
    let app = ember_server::api::router(s.clone());
    let (st, body) = put(
        &app,
        "claude-code",
        json!({
            "mem_limit_mb": 1024,
            "shim": false,
            "default_profile": "pf-1",
            "model": "haiku",
            "effort": "Low",
            "mode": "plan",
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "agent": "claude-code",
            "mem_limit_mb": 1024,
            "shim": false,
            "sandbox": null,
            "default_profile": "pf-1",
            "model": "haiku",
            "effort": "Low",
            "mode": "plan",
            "applies": "next_session",
        })
    );
    let (st, _) = put(&app, "antigravity", json!({ "sandbox": true })).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        settings(&app).await,
        json!({
            "claude-code": {
                "mem_limit_mb": 1024,
                "shim": false,
                "default_profile": "pf-1",
                "model": "haiku",
                "effort": "Low",
                "mode": "plan",
            },
            "antigravity": { "sandbox": true },
        }),
        "only stored keys are listed"
    );
    assert_eq!(s.mem_limit_mb(AgentKind::ClaudeCode), Some(1024), "the memory limit applies at once");
}

#[tokio::test]
async fn fr_l20c_null_clears_and_omitted_keys_stay() {
    let (_, s) = sessions();
    let app = ember_server::api::router(s);
    put(&app, "codex", json!({ "shim": false, "model": "gpt-x", "effort": "High" })).await;
    let (st, body) = put(&app, "codex", json!({ "shim": null, "model": "" })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["shim"], Value::Null);
    assert_eq!(body["model"], Value::Null, "an empty string clears like null");
    assert_eq!(body["effort"], "High", "a key left out keeps its value");
    assert_eq!(settings(&app).await, json!({ "codex": { "effort": "High" } }));
}

#[tokio::test]
async fn fr_l20c_bad_values_are_400_and_shapes_422() {
    let (_, s) = sessions();
    let app = ember_server::api::router(s);
    put(&app, "codex", json!({ "effort": "Medium" })).await;
    for body in [
        json!({ "shim": "no" }),
        json!({ "shim": 1 }),
        json!({ "model": 5 }),
        json!({ "model": "x".repeat(129) }),
        json!({ "model": "a\u{7}b" }),
        json!({ "effort": "Max" }),
        json!({ "mode": "sometimes" }),
        json!({ "default_profile": 3 }),
        // One bad key refuses the whole body: the good one is not stored either.
        json!({ "effort": "Low", "mode": "sometimes" }),
    ] {
        let (st, b) = put(&app, "codex", body.clone()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}: {b}");
    }
    for body in [json!({}), json!({ "run_mode": "x" }), json!([]), json!(null)] {
        let (st, b) = put(&app, "codex", body.clone()).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {b}");
    }
    assert_eq!(settings(&app).await, json!({ "codex": { "effort": "Medium" } }), "nothing refused was stored");
    let (st, _) = put(&app, "scripted", json!({ "shim": false })).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fr_l20c_sandbox_only_for_antigravity() {
    let (_, s) = sessions();
    let app = ember_server::api::router(s);
    for agent in ["claude-code", "codex"] {
        let (st, body) = put(&app, agent, json!({ "sandbox": true })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{agent}");
        assert_eq!(body["error"], "sandbox is only for antigravity");
    }
    let (st, body) = put(&app, "antigravity", json!({ "sandbox": false })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["sandbox"], false);
}

#[tokio::test]
async fn fr_l20c_default_profile_must_belong_to_the_agent() {
    let (store, s) = sessions();
    store_profile(&store, "pf-codex", "codex");
    let app = ember_server::api::router(s);
    let (st, body) = put(&app, "claude-code", json!({ "default_profile": "pf-codex" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    let (st, _) = put(&app, "claude-code", json!({ "default_profile": "nope" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, body) = put(&app, "codex", json!({ "default_profile": "pf-codex" })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["default_profile"], "pf-codex");
}

#[tokio::test]
async fn fr_l20c_mode_must_be_supported() {
    let (_, s) = sessions();
    let app = ember_server::api::router(s);
    let (st, body) = put(&app, "codex", json!({ "mode": "plan" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "Codex has no plan mode: {body}");
    let (st, _) = put(&app, "antigravity", json!({ "mode": "edits" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "Antigravity has no edits mode");
    let (st, _) = put(&app, "claude-code", json!({ "mode": "plan" })).await;
    assert_eq!(st, StatusCode::OK);
}

type Starts = Arc<Mutex<Vec<StartRequest>>>;

fn record_starts(s: &Sessions) -> Starts {
    let starts: Starts = Arc::default();
    let log = starts.clone();
    s.add_start_config_hook(Arc::new(move |_rec, req| {
        log.lock().unwrap().push(req.clone());
        Ok(())
    }));
    starts
}

fn has_shim_marker(req: &StartRequest) -> bool {
    req.env.iter().any(|(k, _)| k == ember_server::agents::proc::SESSION_ENV)
}

#[tokio::test]
async fn fr_l20c_shim_off_starts_without_the_shim() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().to_str().unwrap().to_string();
    let (store, s) = sessions();
    let starts = record_starts(&s);
    let app = ember_server::api::router(s.clone());

    let a = store.create_session("p", AgentKind::Codex, &cwd, None, "a").unwrap().id;
    s.send(&a, "hi").await.unwrap();
    put(&app, "codex", json!({ "shim": false })).await;
    let b = store.create_session("p", AgentKind::Codex, &cwd, None, "b").unwrap().id;
    s.send(&b, "hi").await.unwrap();
    put(&app, "codex", json!({ "shim": true })).await;
    let c = store.create_session("p", AgentKind::Codex, &cwd, None, "c").unwrap().id;
    s.send(&c, "hi").await.unwrap();

    let got: Vec<bool> = starts.lock().unwrap().iter().map(has_shim_marker).collect();
    assert_eq!(got, [true, false, true], "unset and true keep the shim, false starts directly");
}

#[tokio::test]
async fn fr_l20c_sandbox_reaches_the_start_request() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().to_str().unwrap().to_string();
    let (store, s) = sessions();
    let starts = record_starts(&s);
    let app = ember_server::api::router(s.clone());

    let a = store.create_session("p", AgentKind::Antigravity, &cwd, None, "a").unwrap().id;
    s.send(&a, "hi").await.unwrap();
    put(&app, "antigravity", json!({ "sandbox": true })).await;
    let b = store.create_session("p", AgentKind::Antigravity, &cwd, None, "b").unwrap().id;
    s.send(&b, "hi").await.unwrap();

    let got: Vec<Option<bool>> = starts.lock().unwrap().iter().map(|r| r.sandbox).collect();
    assert_eq!(got, [None, Some(true)], "unset keeps the adapter default");
}

#[tokio::test]
async fn fr_l20c_default_model_and_mode_apply_to_new_sessions() {
    let (_, s) = sessions();
    let app = ember_server::api::router(s.clone());
    put(&app, "claude-code", json!({ "model": "haiku", "mode": "edits" })).await;
    let create = |extra: Value| {
        let mut b = json!({ "project": "p", "agent": "claude-code", "chat_mode": "agent", "cwd": "/tmp" });
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let (st, body) = call(&app, Method::POST, "/api/sessions", Some(create(json!({})))).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!(body["model"], "haiku", "the stored model when the body has none");
    assert_eq!(body["mode"], "edits", "the stored mode when the body has none");
    let (st, body) = call(&app, Method::POST, "/api/sessions", Some(create(json!({ "model": "opus", "mode": "ask" })))).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!((body["model"].as_str(), body["mode"].as_str()), (Some("opus"), Some("ask")), "the body wins");
}

#[tokio::test]
async fn fr_l20e_models_route_lists_registered_agents() {
    let (_, s) = sessions();
    let app = ember_server::api::router(s);
    let (st, body) = call(&app, Method::GET, "/api/agents/models", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let agents = body["agents"].as_array().unwrap();
    let names: Vec<&str> = agents.iter().map(|a| a["agent"].as_str().unwrap()).collect();
    assert_eq!(names, ["antigravity", "claude-code", "codex"], "scripted is never offered");
    let claude = &agents[1];
    assert_eq!(claude["models"][0], json!({ "id": "opus", "name": "OPUS", "efforts": ["High"], "default_effort": "High" }));
    assert_eq!(claude["modes"], json!(["ask", "edits", "plan", "bypass"]));
    assert!(claude.get("error").is_none());
    let codex = &agents[2];
    assert_eq!(codex["models"], json!([]), "a list that could not be read is empty, never invented");
    assert!(codex["error"].as_str().unwrap().contains("app-server"), "{codex}");
    assert_eq!(codex["modes"], json!(["ask", "edits", "bypass"]));
    assert_eq!(agents[0]["models"], json!([]));
    assert_eq!(agents[0]["modes"], json!(["ask", "bypass"]));
}
