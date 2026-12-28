//! FR-L20d, FR-L17 (#1203): profiles are stored on the main server, and the router follows the
//! harness's default profile.
//!
//! Written test first; not compiled or run by the author.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::accounts::profiles::{self, AccountMode, OnFail, Policy, Profile, ProfileBody};
use ember_server::accounts::secrets::SecretBox;
use ember_server::accounts::Accounts;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::auth::{self, ServerAuth};
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::session::{NewSession, Sessions, DEFAULT_PROFILE_KEY};
use ember_server::store::{now_ms, Store};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<Store>,
    sessions: Arc<Sessions>,
    accounts: Arc<Accounts>,
}

fn fixture_on(store: Arc<Store>, dir: tempfile::TempDir) -> Fixture {
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let accounts = Accounts::with_secrets(store.clone(), &dir.path().join("accounts"), SecretBox::ephemeral()).unwrap();
    accounts.install(&sessions);
    Fixture { _dir: dir, store, sessions, accounts }
}

fn fixture() -> Fixture {
    fixture_on(Arc::new(Store::open_in_memory().unwrap()), tempfile::tempdir().unwrap())
}

fn app(f: &Fixture) -> Router {
    ember_server::api::router(f.sessions.clone())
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

fn body(harness: &str, accounts: &[&str]) -> Value {
    json!({
        "name": "업무용",
        "harness": harness,
        "mode": "auto",
        "accounts": accounts,
        "threshold": 90,
        "policy": "order",
        "on_fail": "next_account",
        "proxy": null,
        "proxy_provider": null,
    })
}

#[tokio::test]
async fn fr_l20d_put_get_delete() {
    let f = fixture();
    let app = app(&f);
    let a = f.accounts.create(AgentKind::ClaudeCode, "a").unwrap();
    let b = f.accounts.create(AgentKind::ClaudeCode, "b").unwrap();
    let (st, got) = call(&app, Method::GET, "/api/agents/profiles", None).await;
    assert_eq!((st, got), (StatusCode::OK, json!({ "profiles": [] })));

    let (st, got) = call(&app, Method::PUT, "/api/agents/profiles/pf-1", Some(body("claude-code", &[&a.id, &b.id]))).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    let mut want = body("claude-code", &[&a.id, &b.id]);
    want["id"] = json!("pf-1");
    assert_eq!(got, want);

    let (_, got) = call(&app, Method::PUT, "/api/agents/profiles/pf-2", Some(body("claude-code", &[&b.id]))).await;
    assert_eq!(got["id"], "pf-2");
    // Replacing pf-1 keeps its place in the order.
    let mut changed = body("claude-code", &[&b.id, &a.id]);
    changed["name"] = json!("  바뀐 이름 ");
    let (st, got) = call(&app, Method::PUT, "/api/agents/profiles/pf-1", Some(changed)).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["name"], "바뀐 이름", "the name is trimmed");
    let (_, list) = call(&app, Method::GET, "/api/agents/profiles", None).await;
    let ids: Vec<&str> = list["profiles"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["pf-1", "pf-2"]);
    assert_eq!(list["profiles"][0]["accounts"], json!([b.id, a.id]));

    let (st, _) = call(&app, Method::DELETE, "/api/agents/profiles/pf-2", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = call(&app, Method::DELETE, "/api/agents/profiles/pf-2", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fr_l20d_validation() {
    let f = fixture();
    let app = app(&f);
    let a = f.accounts.create(AgentKind::ClaudeCode, "a").unwrap();
    let b = f.accounts.create(AgentKind::ClaudeCode, "b").unwrap();
    let x = f.accounts.create(AgentKind::Codex, "x").unwrap();
    let put = |id: &str, v: Value| {
        let (app, path) = (app.clone(), format!("/api/agents/profiles/{id}"));
        async move { call(&app, Method::PUT, &path, Some(v)).await }
    };
    let with = |k: &str, v: Value| {
        let mut b = body("claude-code", &[&a.id]);
        b[k] = v;
        b
    };
    let fixed = |accounts: &[&str], on_fail: &str| {
        let mut b = body("claude-code", accounts);
        b["mode"] = json!("fixed");
        b["on_fail"] = json!(on_fail);
        b
    };
    for (what, v) in [
        ("empty name", with("name", json!("  "))),
        ("long name", with("name", json!("가".repeat(81)))),
        ("control name", with("name", json!("a\nb"))),
        ("unknown harness", with("harness", json!("nope"))),
        ("scripted", with("harness", json!("scripted"))),
        ("no accounts", with("accounts", json!([]))),
        ("missing account", with("accounts", json!(["nope"]))),
        ("other agent's account", with("accounts", json!([x.id]))),
        ("repeated account", with("accounts", json!([a.id, a.id]))),
        ("threshold low", with("threshold", json!(9))),
        ("threshold high", with("threshold", json!(101))),
        ("long proxy", with("proxy", json!(format!("http://{}", "p".repeat(257))))),
        ("proxy without a scheme", with("proxy", json!("127.0.0.1:4000"))),
        ("proxy without a host", with("proxy", json!("http://"))),
        ("proxy key without a proxy", with("proxy_provider", json!("x"))),
        ("password in the proxy", with("proxy", json!("http://me:hunter2@proxy.test:3128"))),
        ("password without a scheme", with("proxy", json!("me:hunter2@proxy.test:3128"))),
        ("fixed with two", fixed(&[&a.id, &b.id], "wait")),
        ("fixed with next_account", fixed(&[&a.id], "next_account")),
    ] {
        let (st, got) = put("pf-1", v).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{what}: {got}");
    }
    // Percent-encoded in the path; the route decodes them before the check.
    for id in ["has%20space", "a%2Fb", "%C3%A9", &"x".repeat(65)] {
        let (st, _) = put(id, body("claude-code", &[&a.id])).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{id:?}");
        let path = format!("/api/agents/profiles/{id}");
        let (st, _) = call(&app, Method::DELETE, &path, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{id:?}");
    }
    let mut unknown = body("claude-code", &[&a.id]);
    unknown["extra"] = json!(1);
    let mut missing = body("claude-code", &[&a.id]);
    missing.as_object_mut().unwrap().remove("name");
    for (what, v) in [
        ("unknown field", unknown),
        ("missing field", missing),
        ("wrong type", with("threshold", json!("90"))),
        ("unknown mode", with("mode", json!("sometimes"))),
        ("not an object", json!([1])),
    ] {
        let (st, got) = put("pf-1", v).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{what}: {got}");
    }
    let mut no_proxy = body("claude-code", &[&a.id]);
    no_proxy.as_object_mut().unwrap().remove("proxy");
    let (st, got) = put("pf-1", no_proxy).await;
    assert_eq!(st, StatusCode::OK, "proxy may be left out: {got}");
    // Antigravity cannot have accounts (FR-U1), so its profile names none.
    let mut agy = body(AgentKind::Antigravity.as_str(), &[]);
    agy["proxy"] = json!("http://127.0.0.1:4000");
    let (st, made) = put("pf-agy", agy).await;
    assert_eq!(st, StatusCode::OK, "{made}");
    assert_eq!(got["proxy"], Value::Null);
}

#[tokio::test]
async fn fr_l20d_default_profile_is_protected() {
    let f = fixture();
    let app = app(&f);
    let a = f.accounts.create(AgentKind::ClaudeCode, "a").unwrap();
    let x = f.accounts.create(AgentKind::Codex, "x").unwrap();
    call(&app, Method::PUT, "/api/agents/profiles/pf-1", Some(body("claude-code", &[&a.id]))).await;
    let (st, _) = call(&app, Method::PUT, "/api/agents/claude-code/settings", Some(json!({ "default_profile": "pf-1" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, got) = call(&app, Method::DELETE, "/api/agents/profiles/pf-1", None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{got}");
    let (st, got) = call(&app, Method::PUT, "/api/agents/profiles/pf-1", Some(body("codex", &[&x.id]))).await;
    assert_eq!(st, StatusCode::CONFLICT, "a default keeps its harness: {got}");
    // Once it is no longer the default it can go.
    call(&app, Method::PUT, "/api/agents/claude-code/settings", Some(json!({ "default_profile": null }))).await;
    let (st, _) = call(&app, Method::DELETE, "/api/agents/profiles/pf-1", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr_l20d_default_assignment_cannot_race_with_profile_deletion_or_reassignment() {
    let f = fixture();
    let app = app(&f);
    let claude = f.accounts.create(AgentKind::ClaudeCode, "claude").unwrap();
    let codex = f.accounts.create(AgentKind::Codex, "codex").unwrap();
    let settings = "/api/agents/claude-code/settings";
    for n in 0..24 {
        let id = format!("race-{n}");
        let profile = format!("/api/agents/profiles/{id}");
        let (status, _) = call(
            &app, Method::PUT, &profile, Some(body("claude-code", &[&claude.id])),
        ).await;
        assert_eq!(status, StatusCode::OK);

        let change = if n % 2 == 0 {
            (Method::DELETE, None, StatusCode::NO_CONTENT)
        } else {
            (Method::PUT, Some(body("codex", &[&codex.id])), StatusCode::OK)
        };
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let pending = tokio::spawn({
            let barrier = barrier.clone();
            let app = app.clone();
            let patch = json!({ "default_profile": id });
            async move {
                barrier.wait().await;
                call(&app, Method::PUT, settings, Some(patch)).await.0
            }
        });
        barrier.wait().await;
        let (changed, _) = call(&app, change.0, &profile, change.1).await;
        let assigned = pending.await.unwrap();
        assert!(
            (assigned, changed) == (StatusCode::OK, StatusCode::CONFLICT)
                || (assigned, changed) == (StatusCode::BAD_REQUEST, change.2),
            "unexpected assignment and profile mutation statuses: {assigned}, {changed}"
        );
        let (status, _) = call(
            &app, Method::PUT, settings, Some(json!({ "default_profile": null })),
        ).await;
        assert_eq!(status, StatusCode::OK);
    }
}

#[tokio::test]
async fn fr_l20c_failed_default_profile_patch_rolls_back_other_harness_settings() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let f = fixture_on(Arc::new(Store::open(&db).unwrap()), dir);
    let app = app(&f);
    let account = f.accounts.create(AgentKind::ClaudeCode, "claude").unwrap();
    let settings = "/api/agents/claude-code/settings";
    let (status, _) = call(
        &app, Method::PUT, "/api/agents/profiles/pf-1", Some(body("claude-code", &[&account.id])),
    ).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app, Method::PUT, settings, Some(json!({ "mem_limit_mb": 1024 })),
    ).await;
    assert_eq!(status, StatusCode::OK);

    // Fail the default-profile write after the memory-limit update in the same request.
    rusqlite::Connection::open(&db).unwrap().execute_batch(
        "CREATE TRIGGER refuse_default BEFORE INSERT ON harness_settings
         WHEN NEW.key = 'default_profile'
         BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;",
    ).unwrap();
    let (status, _) = call(
        &app, Method::PUT, settings,
        Some(json!({ "mem_limit_mb": 2048, "default_profile": "pf-1" })),
    ).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let (_, got) = call(&app, Method::GET, "/api/agents/settings", None).await;
    assert_eq!(got["settings"], json!({ "claude-code": { "mem_limit_mb": 1024 } }));
    assert_eq!(f.sessions.mem_limit_mb(AgentKind::ClaudeCode), Some(1024));
}

#[tokio::test]
async fn fr_l20d_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let id = {
        let f = fixture_on(Arc::new(Store::open(&db).unwrap()), tempfile::tempdir().unwrap());
        let a = f.accounts.create(AgentKind::ClaudeCode, "a").unwrap();
        let (st, _) = call(&app(&f), Method::PUT, "/api/agents/profiles/pf-1", Some(body("claude-code", &[&a.id]))).await;
        assert_eq!(st, StatusCode::OK);
        a.id
    };
    let f = fixture_on(Arc::new(Store::open(&db).unwrap()), tempfile::tempdir().unwrap());
    let (_, list) = call(&app(&f), Method::GET, "/api/agents/profiles", None).await;
    assert_eq!(list["profiles"][0]["accounts"], json!([id]));
}

/// A scripted profile, stored directly (the API offers no `scripted` harness).
fn scripted_profile(f: &Fixture, id: &str, accounts: &[&str], policy: Policy, on_fail: OnFail, mode: AccountMode) {
    let body = ProfileBody {
        name: id.into(),
        harness: "scripted".into(),
        mode,
        accounts: accounts.iter().map(|a| a.to_string()).collect(),
        threshold: 90,
        policy,
        on_fail,
        proxy: None,
        proxy_provider: None,
    };
    profiles::put(&f.store, &Profile { id: id.into(), body }).unwrap();
}

fn route(f: &Fixture) -> Result<Option<String>, String> {
    f.accounts.route(AgentKind::Scripted, None).map(|c| c.map(|(id, _)| id))
}

#[tokio::test]
async fn fr_l20d_router_follows_the_default_profile() {
    let f = fixture();
    let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
    let b = f.accounts.create(AgentKind::Scripted, "b").unwrap();
    // Without a profile, the least-used router (FR-U3).
    assert!(route(&f).unwrap().is_some());
    scripted_profile(&f, "first", &[&b.id, &a.id], Policy::Order, OnFail::NextAccount, AccountMode::Auto);
    scripted_profile(&f, "second", &[&a.id], Policy::Order, OnFail::Wait, AccountMode::Fixed);
    assert_eq!(route(&f).unwrap(), Some(b.id.clone()), "no default set: the harness's first profile");
    f.store.set_harness_setting("scripted", DEFAULT_PROFILE_KEY, "second").unwrap();
    let (id, reason) = f.accounts.route(AgentKind::Scripted, None).unwrap().unwrap();
    assert_eq!(id, a.id, "the default profile decides");
    assert!(reason.contains("profile second"), "{reason}");
}

#[tokio::test]
async fn fr_l20d_router_skips_limited_and_deleted_accounts() {
    let f = fixture();
    let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
    let b = f.accounts.create(AgentKind::Scripted, "b").unwrap();
    scripted_profile(&f, "p", &["gone", &a.id, &b.id], Policy::Order, OnFail::NextAccount, AccountMode::Auto);
    f.accounts.set_limit(&a.id, now_ms() + 3_600_000, "five_hour").unwrap();
    let (id, reason) = f.accounts.route(AgentKind::Scripted, None).unwrap().unwrap();
    assert_eq!(id, b.id);
    assert!(reason.contains("gone (deleted)"), "{reason}");
    assert!(reason.contains("five_hour"), "{reason}");
    f.accounts.set_limit(&b.id, now_ms() + 60_000, "quota").unwrap();
    let err = route(&f).unwrap_err();
    assert!(err.contains("profile p: no scripted account is available"), "{err}");
}

#[tokio::test]
async fn fr_l20d_most_left_takes_the_least_used() {
    let f = fixture();
    let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
    let b = f.accounts.create(AgentKind::Scripted, "b").unwrap();
    // Spend tokens on a: one scripted turn reports 15.
    let s = f
        .sessions
        .create_with_account(
            NewSession { project: "p".into(), agent: AgentKind::Scripted, cwd: std::env::temp_dir(), model: None, title: "t".into(), chat_mode: ember_server::store::ChatMode::Agent },
            Some(&a.id),
        )
        .unwrap();
    f.sessions.send(&s.id, "hi").await.unwrap();
    wait_status(&f.sessions, &s.id, SessionStatus::WaitingForApproval).await;
    f.sessions.answer(&s.id, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    wait_status(&f.sessions, &s.id, SessionStatus::Finished).await;

    scripted_profile(&f, "order", &[&a.id, &b.id], Policy::Order, OnFail::NextAccount, AccountMode::Auto);
    assert_eq!(route(&f).unwrap(), Some(a.id.clone()), "order takes a first");
    profiles::delete(&f.store, "order").unwrap();
    scripted_profile(&f, "left", &[&a.id, &b.id], Policy::MostLeft, OnFail::NextAccount, AccountMode::Auto);
    let (id, reason) = f.accounts.route(AgentKind::Scripted, None).unwrap().unwrap();
    assert_eq!(id, b.id, "most_left takes the account with fewer tokens today");
    assert!(reason.contains("fewest tokens today"), "{reason}");
}

#[tokio::test]
async fn fr_l20d_fixed_limited_wait_and_stop_refuse() {
    for (on_fail, word) in [(OnFail::Wait, "waits"), (OnFail::Stop, "stops")] {
        let f = fixture();
        let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
        let b = f.accounts.create(AgentKind::Scripted, "b").unwrap();
        scripted_profile(&f, "p", &[&a.id, &b.id], Policy::Order, on_fail, AccountMode::Auto);
        f.accounts.set_limit(&a.id, now_ms() + 3_600_000, "five_hour").unwrap();
        let err = route(&f).unwrap_err();
        assert!(err.contains(word) && err.contains("rate-limited until"), "{err}");
        // A refused session is a 409 with the reason.
        let (st, got) = call(
            &app(&f),
            Method::POST,
            "/api/sessions",
            Some(json!({ "project": "p", "agent": "scripted", "chat_mode": "agent", "cwd": "/tmp" })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{got}");
    }
}

/// Record a reported usage the way a running session's agent does (FR-L20d).
async fn report_usage(f: &Fixture, account: &str, used_percent: u8, resets_at: Option<i64>) {
    let s = f
        .sessions
        .create_with_account(
            NewSession { project: "p".into(), agent: AgentKind::Scripted, cwd: std::env::temp_dir(), model: None, title: "u".into(), chat_mode: ember_server::store::ChatMode::Agent },
            Some(account),
        )
        .unwrap();
    f.sessions.record_event(&s.id, &AgentEvent::AccountUsage { used_percent, resets_at }).unwrap();
}

#[tokio::test]
async fn fr_l20d_account_usage_is_recorded_and_expires() {
    let f = fixture();
    let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
    assert_eq!(f.accounts.get(&a.id).unwrap().unwrap().used_at(now_ms()), None, "no report yet");
    report_usage(&f, &a.id, 72, Some(now_ms() + 3_600_000)).await;
    let got = f.accounts.get(&a.id).unwrap().unwrap();
    assert_eq!(got.used_percent, Some(72));
    assert_eq!(got.used_at(now_ms()), Some(72));
    report_usage(&f, &a.id, 95, Some(now_ms() - 1)).await;
    assert_eq!(f.accounts.get(&a.id).unwrap().unwrap().used_at(now_ms()), None, "the window has reset");
    report_usage(&f, &a.id, 40, None).await;
    assert_eq!(f.accounts.get(&a.id).unwrap().unwrap().used_at(now_ms()), Some(40), "no reset given: it counts");
}

#[tokio::test]
async fn fr_l20d_threshold_skips_a_used_account() {
    let f = fixture();
    let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
    let b = f.accounts.create(AgentKind::Scripted, "b").unwrap();
    scripted_profile(&f, "p", &[&a.id, &b.id], Policy::Order, OnFail::Wait, AccountMode::Auto);
    // Threshold 90 (scripted_profile): 89% stays, 90% moves on, and `wait` does not apply.
    report_usage(&f, &a.id, 89, None).await;
    assert_eq!(route(&f).unwrap(), Some(a.id.clone()));
    report_usage(&f, &a.id, 90, None).await;
    let (id, reason) = f.accounts.route(AgentKind::Scripted, None).unwrap().unwrap();
    assert_eq!(id, b.id);
    assert!(reason.contains("used 90%, threshold 90%"), "{reason}");
    report_usage(&f, &b.id, 99, None).await;
    let err = route(&f).unwrap_err();
    assert!(err.contains("no scripted account is available"), "{err}");
    // A fixed profile has one account: the threshold does not apply.
    profiles::delete(&f.store, "p").unwrap();
    scripted_profile(&f, "f", &[&a.id], Policy::Order, OnFail::Wait, AccountMode::Fixed);
    assert_eq!(route(&f).unwrap(), Some(a.id.clone()));
}

#[tokio::test]
async fn fr_l20d_requested_account_wins() {
    let f = fixture();
    let a = f.accounts.create(AgentKind::Scripted, "a").unwrap();
    let b = f.accounts.create(AgentKind::Scripted, "b").unwrap();
    scripted_profile(&f, "p", &[&a.id], Policy::Order, OnFail::Wait, AccountMode::Fixed);
    let (id, reason) = f.accounts.route(AgentKind::Scripted, Some(&b.id)).unwrap().unwrap();
    assert_eq!(id, b.id);
    assert!(reason.starts_with("chosen by the user"), "{reason}");
}

#[tokio::test]
async fn fr_l20d_routes_need_the_token() {
    let f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let token = auth::load_or_create_token(dir.path()).unwrap();
    let protected = auth::protect(app(&f), ServerAuth::new(token, LISTEN.parse().unwrap(), []));
    for (m, p) in [
        (Method::GET, "/api/agents/profiles"),
        (Method::PUT, "/api/agents/profiles/pf-1"),
        (Method::DELETE, "/api/agents/profiles/pf-1"),
        (Method::GET, "/api/agents/models"),
    ] {
        let (st, _) = call(&protected, m.clone(), p, Some(json!({}))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{m} {p}");
    }
}

async fn wait_status(s: &Sessions, id: &str, want: SessionStatus) {
    for _ in 0..400 {
        if s.store().session(id).unwrap().unwrap().status == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("session {id} never reached {want:?}");
}
