//! FR-L18.13: `GET /api/sessions/{id}/outputs` lists the pull requests a session made, from GitHub
//! through the server-held connection when there is one, else from what the git relay recorded.
//! The node is a stub over the in-memory transport and GitHub is a local mock.

#[path = "mem_node/mod.rs"]
mod mem_node;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::git::GitOperation;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::api::integration_cards::Provisioning;
use ember_server::computers::Registry;
use ember_server::mcp::McpRegistry;
use ember_server::projects::ProjectPatch;
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use mem_node::MemNet;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "server-held-github-token";
/// The token of the second provisioned connection, `gh-2`.
const SECOND_TOKEN: &str = "second-github-token";
/// Holds the characters a query must escape.
const BRANCH: &str = "feat/card+one&two";

/// A mock of `GET /repos/{owner}/{repo}/pulls`: records each query, and answers every pull request
/// it has whatever the filter, or a failure.
#[derive(Clone, Default)]
struct FakeGithub {
    #[expect(clippy::type_complexity, reason = "each recorded query: path, parameters, authorization")]
    seen: Arc<Mutex<Vec<(String, HashMap<String, String>, String)>>>,
    down: bool,
}

impl FakeGithub {
    async fn serve(&self) -> String {
        async fn pulls(
            State(g): State<FakeGithub>,
            headers: HeaderMap,
            Path((owner, repo)): Path<(String, String)>,
            Query(query): Query<HashMap<String, String>>,
        ) -> (StatusCode, Json<Value>) {
            let auth = headers["authorization"].to_str().unwrap().to_string();
            g.seen.lock().unwrap().push((format!("{owner}/{repo}"), query, auth));
            if g.down {
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "message": "secret detail" })));
            }
            let pr = |number: u64, state: &str, merged: Option<&str>, head: &str| {
                json!({
                    "number": number, "title": format!("PR {number}"), "state": state, "merged_at": merged,
                    "html_url": format!("https://github.com/{owner}/{repo}/pull/{number}"),
                    "created_at": "2026-12-26T00:00:00Z", "head": { "ref": head },
                })
            };
            (StatusCode::OK, Json(json!([
                pr(12, "open", None, BRANCH),
                pr(11, "open", None, "someone/else"),
                pr(10, "closed", Some("2026-12-26T01:00:00Z"), BRANCH),
                pr(9, "closed", None, BRANCH),
            ])))
        }
        let app = Router::new().route("/repos/{owner}/{repo}/pulls", get(pulls)).with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }
}

struct World {
    app: Router,
    sessions: Arc<Sessions>,
    github: FakeGithub,
    /// Keeps the stub node reachable.
    _mem: MemNet,
    _dir: tempfile::TempDir,
}

async fn call(app: &Router, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    let response = app.clone().oneshot(request.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Project `alpha` on a stub node, with `repository`; `connected` registers a GitHub integration.
async fn world(connected: bool, down: bool, repository: Option<&str>) -> World {
    let github = FakeGithub { down, ..Default::default() };
    let api_url = github.serve().await;
    let provisioned = json!({
        "gh": { "provider": "github", "token": TOKEN, "api_url": api_url },
        "gh-2": { "provider": "github", "token": SECOND_TOKEN, "api_url": api_url },
    });
    let provisioning = Arc::new(Provisioning::from_json(&provisioned.to_string()).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let mem = MemNet::new();
    let computers = mem.computers(Registry::new(store.clone()));
    let node = mem.serve_git(|start, _, body| async move {
        let op = GitOperation::try_from(start.operation).unwrap().path().unwrap();
        let (status, value) = match (op, body["repo"].as_str().unwrap()) {
            ("status", "/not/a/repo") => (404, json!({ "code": "not_a_repo", "error": "no repository" })),
            ("status", "/work/detached") => (200, json!({ "branch": "(detached)" })),
            ("status", _) => (200, json!({ "branch": BRANCH })),
            ("pr/create", _) => (200, json!({ "number": 7, "url": "https://github.com/o/r/pull/7" })),
            other => panic!("unexpected git work: {other:?}"),
        };
        mem_node::git_reply(status, value)
    });
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = ember_server::api::git::router(sessions.clone(), computers.clone())
        .merge(ember_server::api::session_outputs::router(sessions.clone(), computers.clone(), provisioning.clone()))
        .merge(ember_server::api::tools::router_with_integrations(store.clone(), mcp, provisioning, Default::default()))
        .layer(axum::Extension(ember_server::owner::OwnerCaller { name: "owner".into() }));
    if connected {
        let body = json!({ "id": "acme", "name": "Acme GitHub", "provider": "github", "connection": "gh" });
        let (status, answer) = call(&app, Method::POST, "/api/tools/integrations", body).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
    }
    let w = World { app, sessions, github, _mem: mem, _dir: dir };
    w.session("/work/first");
    let computer = computers.registry().insert_peer("studio", &node.addr).unwrap();
    store.assign_computer("alpha", &computer.id).unwrap();
    store.patch_project("alpha", &ProjectPatch { repository: Some(repository.map(Into::into)), ..Default::default() }).unwrap();
    w
}

impl World {
    fn session(&self, cwd: &str) -> String {
        let new = NewSession {
            project: "alpha".into(),
            agent: AgentKind::Scripted,
            cwd: cwd.into(),
            model: None,
            title: "t".into(),
            chat_mode: ember_server::store::ChatMode::Agent,
        };
        self.sessions.create(new).unwrap().id
    }

    async fn outputs(&self, id: &str) -> (StatusCode, Value) {
        call(&self.app, Method::GET, &format!("/api/sessions/{id}/outputs"), Value::Null).await
    }

    /// Makes pull request 7 for `id` through the relay.
    async fn relay_pr(&self, id: &str) {
        let body = json!({ "title": "Relayed", "head": "feat/relayed", "draft": false, "confirm": true });
        let (status, answer) = call(&self.app, Method::POST, &format!("/api/projects/alpha/git/pr/create?session={id}"), body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
}

fn numbers(answer: &Value) -> Vec<u64> {
    answer["outputs"].as_array().unwrap().iter().map(|o| o["number"].as_u64().unwrap()).collect()
}

#[tokio::test]
async fn fr_l18_13_github_lists_prs_whose_head_is_the_session_branch() {
    let w = world(true, false, Some("https://github.com/Acme/App.git")).await;
    let id = w.session("/work/card");
    let (status, answer) = w.outputs(&id).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!((answer["session_id"].as_str(), answer["source"].as_str()), (Some(id.as_str()), Some("github")));
    assert_eq!(numbers(&answer), [12, 10, 9], "another branch's pull request is not the session's");
    let states: Vec<_> = answer["outputs"].as_array().unwrap().iter().map(|o| o["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["open", "merged", "closed"]);
    assert_eq!(
        answer["outputs"][0],
        json!({
            "number": 12, "title": "PR 12", "url": "https://github.com/Acme/App/pull/12", "state": "open",
            "head": BRANCH, "created_at": 1_798_243_200_000_i64,
        })
    );
    let seen = w.github.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (repo, query, auth) = &seen[0];
    assert_eq!((repo.as_str(), auth.as_str()), ("Acme/App", format!("Bearer {TOKEN}").as_str()));
    assert_eq!((query["head"].as_str(), query["state"].as_str()), (format!("Acme:{BRANCH}").as_str(), "all"));
}

/// The later registration has the smaller id, so neither the registration order nor the
/// connection's name picks it.
#[tokio::test]
async fn fr_l18_13_the_first_github_integration_by_id_is_asked_for_at_most_30() {
    let w = world(true, false, Some("acme/app")).await;
    let body = json!({ "id": "aaa", "name": "Second GitHub", "provider": "github", "connection": "gh-2" });
    let (status, answer) = call(&w.app, Method::POST, "/api/tools/integrations", body).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let id = w.session("/work/card");
    let (status, answer) = w.outputs(&id).await;
    assert_eq!((status, answer["source"].as_str()), (StatusCode::OK, Some("github")), "{answer}");
    let seen = w.github.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one connection is asked, once");
    let (_, query, auth) = &seen[0];
    assert_eq!(auth, &format!("Bearer {SECOND_TOKEN}"), "`aaa` comes before `acme`");
    assert_eq!(query["per_page"], "30");
    assert_eq!((query["sort"].as_str(), query["direction"].as_str()), ("created", "desc"), "the newest 30");
}

/// The agent ran `gh` itself, so the relay recorded nothing.
#[tokio::test]
async fn fr_l18_13_github_lists_a_pr_made_outside_the_relay() {
    let w = world(true, false, Some("acme/app")).await;
    let id = w.session("/work/card");
    assert!(w.sessions.store().session_prs(&id).unwrap().is_empty());
    assert_eq!(numbers(&w.outputs(&id).await.1), [12, 10, 9]);
}

#[tokio::test]
async fn fr_l18_13_without_a_connection_only_relay_prs_with_the_session_are_listed() {
    // Provisioned but not registered; and registered, but the project names no GitHub repository.
    for (connected, repository) in [(false, Some("acme/app")), (true, None), (true, Some("https://gitlab.com/acme/app"))] {
        let w = world(connected, false, repository).await;
        let (id, other) = (w.session("/work/card"), w.session("/work/other"));
        w.relay_pr(&id).await;
        let (status, answer) = w.outputs(&id).await;
        assert_eq!((status, answer["source"].as_str()), (StatusCode::OK, Some("relay")), "{answer}");
        assert_eq!(numbers(&answer), [7]);
        assert_eq!((&answer["outputs"][0]["state"], &answer["outputs"][0]["head"]), (&Value::Null, &json!("feat/relayed")));
        assert!(numbers(&w.outputs(&other).await.1).is_empty(), "another session made none");
        assert!(w.github.seen.lock().unwrap().is_empty(), "GitHub is not asked");
    }
}

#[tokio::test]
async fn fr_l18_13_a_detached_head_lists_only_relay_prs() {
    let w = world(true, false, Some("acme/app")).await;
    for cwd in ["/work/detached", "/not/a/repo"] {
        let id = w.session(cwd);
        w.relay_pr(&id).await;
        let (status, answer) = w.outputs(&id).await;
        assert_eq!((status, answer["source"].as_str()), (StatusCode::OK, Some("relay")), "{cwd}: {answer}");
        assert_eq!(numbers(&answer), [7], "{cwd}");
    }
    assert!(w.github.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fr_l18_13_github_failure_is_a_fixed_502() {
    let w = world(true, true, Some("acme/app")).await;
    let id = w.session("/work/card");
    w.relay_pr(&id).await;
    let (status, answer) = w.outputs(&id).await;
    assert_eq!((status, answer["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("github_unavailable")));
    assert!(answer.get("outputs").is_none(), "the relay's rows do not stand in for GitHub's: {answer}");
    let text = answer.to_string();
    assert!(!text.contains("secret detail") && !text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn fr_l18_13_outputs_route_404s_for_an_unknown_session() {
    let w = world(false, false, None).await;
    assert_eq!(w.outputs("nope").await.0, StatusCode::NOT_FOUND);
}
