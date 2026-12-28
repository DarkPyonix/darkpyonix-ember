//! FR-U6, FR-L17 (#1668): the model proxy of a profile reaches the agents of the sessions that
//! follow it. Each test reads the environment the agent was started with.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use ember_server::accounts::profiles::{self, AccountMode, OnFail, Policy, Profile, ProfileBody};
use ember_server::accounts::secrets::{self, SecretBox};
use ember_server::accounts::Accounts;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{antigravity, codex, AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::AgentEvent;
use ember_server::members::{create_member_session, MemberDef, ProxySpec, PLACEHOLDER_KEY};
use ember_server::projects::ProjectPatch;
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use tokio::sync::mpsc;
use tower::ServiceExt;

const PROXY: &str = "http://127.0.0.1:4000";
const KEY: &str = "proxy-key-of-the-owner";

type Env = Vec<(String, String)>;

/// The scripted agent in the place of a real harness, recording each start's environment.
struct Fake {
    kind: AgentKind,
    starts: Arc<Mutex<Vec<Env>>>,
}

#[async_trait]
impl AgentAdapter for Fake {
    fn kind(&self) -> AgentKind {
        self.kind
    }
    async fn detect(&self) -> Detected {
        ScriptedAdapter.detect().await
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        self.starts.lock().unwrap().push(req.env.clone());
        ScriptedAdapter.start(req, events).await
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    store: Arc<Store>,
    sessions: Arc<Sessions>,
    accounts: Arc<Accounts>,
    starts: Arc<Mutex<Vec<Env>>>,
    agent: AgentKind,
}

fn fx(agent: AgentKind) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let starts = Arc::new(Mutex::new(Vec::new()));
    let fake = Fake { kind: agent, starts: starts.clone() };
    let sessions = Sessions::new(store.clone(), vec![Arc::new(fake) as Arc<dyn AgentAdapter>]);
    let accounts = Accounts::with_secrets(store.clone(), &dir.path().join("accounts"), SecretBox::ephemeral()).unwrap();
    accounts.install(&sessions);
    ember_server::members::install(&sessions);
    Fx { _dir: dir, store, sessions, accounts, starts, agent }
}

impl Fx {
    /// A new account, or none for a harness that cannot have one (FR-U1).
    fn account(&self, label: &str) -> String {
        if self.agent == AgentKind::Antigravity {
            return String::new();
        }
        self.accounts.create(self.agent, label).unwrap().id
    }

    fn profile(&self, id: &str, account: &str, proxy: Option<&str>, provider: Option<&str>) {
        let body = ProfileBody {
            name: id.into(),
            harness: self.agent.as_str().into(),
            mode: AccountMode::Fixed,
            accounts: Some(account.to_string()).filter(|a| !a.is_empty()).into_iter().collect(),
            threshold: 90,
            policy: Policy::Order,
            on_fail: OnFail::Wait,
            proxy: proxy.map(Into::into),
            proxy_provider: provider.map(Into::into),
        };
        profiles::put(&self.store, &Profile { id: id.into(), body }).unwrap();
    }

    fn key(&self) -> String {
        secrets::create_provider(&self.store, self.accounts.secrets(), "proxy", "openai", None, KEY).unwrap().id
    }

    fn new_session(&self) -> NewSession {
        NewSession {
            project: "acme".into(),
            agent: self.agent,
            cwd: std::env::temp_dir(),
            model: None,
            title: "t".into(),
            chat_mode: ember_server::store::ChatMode::Agent,
        }
    }

    fn session(&self, account: Option<&str>) -> String {
        self.sessions.create_with_account(self.new_session(), account).unwrap().id
    }

    /// Starts the agent of `id` and returns the environment it got.
    async fn start(&self, id: &str) -> Env {
        self.sessions.send(id, "go").await.unwrap();
        self.starts.lock().unwrap().last().cloned().expect("the agent started")
    }

    async fn call(&self, method: Method, path: &str) -> (StatusCode, String) {
        self.send(method, path, None).await
    }

    async fn send(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> (StatusCode, String) {
        let app = ember_server::api::router(self.sessions.clone()).merge(ember_server::accounts::api::router(self.accounts.clone()));
        let request = Request::builder().method(method).uri(path).header("content-type", "application/json");
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let r = app.oneshot(request.body(body).unwrap()).await.unwrap();
        let status = r.status();
        let body = r.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }
}

fn var<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    // The last one is what a child process gets.
    env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// The variables that carry the address and the key for each harness.
const ROUTES: [(AgentKind, &str, &str); 3] = [
    (AgentKind::ClaudeCode, "ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"),
    (AgentKind::Codex, codex::PROXY_BASE_ENV, codex::PROXY_KEY_ENV),
    (AgentKind::Antigravity, antigravity::PROXY_BASE_ENV, antigravity::PROXY_KEY_ENV),
];

async fn starts_on_the_proxy(agent: AgentKind) {
    let (_, base, key) = ROUTES.into_iter().find(|r| r.0 == agent).unwrap();
    let f = fx(agent);
    let account = f.account("a");
    f.profile("pf-1", &account, Some(PROXY), None);
    let env = f.start(&f.session(None)).await;
    assert_eq!((var(&env, base), var(&env, key)), (Some(PROXY), Some(PLACEHOLDER_KEY)));

    f.profile("pf-1", &account, Some(PROXY), Some(&f.key()));
    let env = f.start(&f.session(None)).await;
    assert_eq!((var(&env, base), var(&env, key)), (Some(PROXY), Some(KEY)));
}

#[tokio::test]
async fn fr_u6_claude_code_starts_on_the_proxy_of_its_profile() {
    starts_on_the_proxy(AgentKind::ClaudeCode).await;
}

#[tokio::test]
async fn fr_u6_codex_starts_on_the_proxy_of_its_profile() {
    starts_on_the_proxy(AgentKind::Codex).await;
}

#[tokio::test]
async fn fr_u6_antigravity_starts_on_the_proxy_of_its_profile() {
    starts_on_the_proxy(AgentKind::Antigravity).await;
}

#[tokio::test]
async fn fr_u6_a_changed_profile_holds_from_the_next_start() {
    let f = fx(AgentKind::ClaudeCode);
    let account = f.account("a");
    f.profile("pf-1", &account, Some(PROXY), None);
    let id = f.session(None);
    assert_eq!(var(&f.start(&id).await, "ANTHROPIC_BASE_URL"), Some(PROXY));

    f.profile("pf-1", &account, Some("https://proxy.example.com/v1"), None);
    f.sessions.release(&id).await.unwrap();
    assert_eq!(var(&f.start(&id).await, "ANTHROPIC_BASE_URL"), Some("https://proxy.example.com/v1"));

    f.profile("pf-1", &account, None, None);
    f.sessions.release(&id).await.unwrap();
    assert_eq!(var(&f.start(&id).await, "ANTHROPIC_BASE_URL"), None, "turned off");
}

#[tokio::test]
async fn fr_l17_a_session_follows_the_profile_that_holds_its_account() {
    let f = fx(AgentKind::ClaudeCode);
    let (a, b, c) = (f.account("a"), f.account("b"), f.account("c"));
    f.profile("pf-1", &a, None, None);
    f.profile("pf-2", &b, Some(PROXY), None);
    assert_eq!(var(&f.start(&f.session(None)).await, "ANTHROPIC_BASE_URL"), None, "the default profile has none");
    assert_eq!(var(&f.start(&f.session(Some(&b))).await, "ANTHROPIC_BASE_URL"), Some(PROXY), "chosen account");
    assert_eq!(var(&f.start(&f.session(Some(&c))).await, "ANTHROPIC_BASE_URL"), None, "no profile holds it");

    // The project's override decides the account, and with it the profile.
    f.store.ensure_project("acme").unwrap();
    let overrides = [("claude-code".to_string(), Some(serde_json::json!(b)))].into_iter().collect();
    let patch = ProjectPatch { profile_overrides: Some(Some(overrides)), ..Default::default() };
    f.store.patch_project("acme", &patch).unwrap();
    let def = MemberDef { harness: "claude code".into(), account: None, pipeline: true, proxy: None };
    let member = create_member_session(&f.sessions, &def, |_| f.new_session()).unwrap();
    assert_eq!(var(&f.start(&member.id).await, "ANTHROPIC_BASE_URL"), Some(PROXY), "the project's override");

    let own = ProxySpec { endpoint: "http://127.0.0.1:7777".into(), key_env: None };
    let def = MemberDef { proxy: Some(own), ..def };
    let member = create_member_session(&f.sessions, &def, |_| f.new_session()).unwrap();
    assert_eq!(var(&f.start(&member.id).await, "ANTHROPIC_BASE_URL"), Some("http://127.0.0.1:7777"), "the member's own");
}

#[tokio::test]
async fn fr_u6_a_proxy_that_cannot_be_used_fails_the_start() {
    let f = fx(AgentKind::ClaudeCode);
    let account = f.account("a");
    for (proxy, provider, why) in [("127.0.0.1:4000", None, "http://"), (PROXY, Some("gone"), "deleted")] {
        f.profile("pf-1", &account, Some(proxy), provider);
        let err = f.sessions.send(&f.session(None), "go").await.unwrap_err().to_string();
        assert!(err.contains("pf-1") && err.contains(why), "{err}");
    }
    assert!(f.starts.lock().unwrap().is_empty(), "no agent ran on the harness's own provider");
}

#[tokio::test]
async fn fr_u6_the_key_is_named_and_never_answered() {
    let f = fx(AgentKind::ClaudeCode);
    let provider = f.key();
    f.profile("pf-1", &f.account("a"), Some(PROXY), Some(&provider));
    let (st, body) = f.call(Method::GET, "/api/agents/profiles").await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains(&provider) && !body.contains(KEY), "{body}");

    let path = format!("/api/providers/{provider}");
    let (st, body) = f.call(Method::DELETE, &path).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    profiles::delete(&f.store, "pf-1").unwrap();
    assert_eq!(f.call(Method::DELETE, &path).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn fr_u6_a_proxy_key_no_profile_names_any_more_is_deleted() {
    let f = fx(AgentKind::ClaudeCode);
    let account = f.account("a");
    let make = |kind: &str| secrets::create_provider(&f.store, f.accounts.secrets(), "p", kind, None, KEY).unwrap().id;
    let kept = || secrets::list_providers(&f.store).unwrap().into_iter().map(|p| p.id).collect::<Vec<_>>();
    let put = |id: &str, provider: Option<&str>| {
        let body = serde_json::json!({
            "name": id, "harness": "claude-code", "mode": "fixed", "accounts": [account], "threshold": 90,
            "policy": "order", "on_fail": "wait", "proxy": provider.map(|_| PROXY), "proxy_provider": provider,
        });
        let path = format!("/api/agents/profiles/{id}");
        let f = &f;
        async move { assert_eq!(f.send(Method::PUT, &path, Some(body)).await.0, StatusCode::OK) }
    };
    let (own, shared) = (make(profiles::PROXY_KEY_KIND), make("openai"));
    put("pf-1", Some(&own)).await;
    put("pf-2", Some(&own)).await;
    put("pf-1", Some(&shared)).await;
    assert_eq!(kept(), [own.clone(), shared.clone()], "pf-2 still names it");
    assert_eq!(f.call(Method::DELETE, "/api/agents/profiles/pf-2").await.0, StatusCode::NO_CONTENT);
    assert_eq!(kept(), std::slice::from_ref(&shared));
    put("pf-1", None).await;
    assert_eq!(kept(), [shared], "a key made for something else stays");
}

#[tokio::test]
async fn fr_u6_the_profiles_whose_proxy_does_not_answer_are_listed() {
    let f = fx(AgentKind::ClaudeCode);
    let account = f.account("a");
    // One address answers, with a refusal; the other had a listener that is gone.
    let live = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = format!("http://{}", live.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(live, axum::Router::new()).await });
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let down = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    f.profile("up", &account, Some(&up), None);
    f.profile("down", &account, Some(&down), None);
    f.profile("off", &account, None, None);
    let (st, body) = f.call(Method::GET, "/api/agents/unreachable-proxies").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let got: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(got, serde_json::json!({ "profiles": [{ "id": "down", "name": "down", "proxy": down }] }));
}
