//! FR-G4: `/api/projects/{name}/git/<op>` relays to the project's computer node, with `repo`
//! added, and returns the node's status and body unchanged. The node is a stub, reached over the
//! in-memory transport by its peer id (FR-X9h).

#[path = "compose/mod.rs"]
mod compose;

#[path = "mem_node/mod.rs"]
mod mem_node;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_network::transport::PeerAddr;
use ember_network::work::git::{GitOperation, OPERATIONS};
use ember_network::work::WorkContext;
use ember_server::computers::{Computers, Registry};
use mem_node::{nobody, MemNet};
use ember_server::session::{NewSession, Sessions};
use ember_server::session_start::StartCommit;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<(String, WorkContext, Value)>>>;

/// The commit the stub node reports checked out.
const START: &str = "0123456789abcdef0123456789abcdef01234567";

fn stub_node(mem: &MemNet) -> (PeerAddr, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let node = mem.serve_git(move |start, context, body| {
        let capture = capture.clone();
        async move {
            let op = GitOperation::try_from(start.operation).unwrap().path().unwrap();
            capture.lock().unwrap().push((op.into(), context.unwrap(), body.clone()));
            let (status, value) = match op {
                "status" if body["repo"] == "/not/a/repo" => (404, json!({ "error": "not_a_repo" })),
                "commit" => (409, json!({ "error": "nothing to commit" })),
                "stage" => (204, Value::Null),
                "head" if body["repo"] == "/not/a/repo" => (404, json!({ "code": "not_a_repo", "error": "git 저장소가 아닙니다" })),
                "head" if body["repo"] == "/work/fresh" => (200, json!({ "sha": null })),
                "head" if body.get("x").is_none() => (200, json!({ "sha": START })),
                "numstat" if body["repo"] == "/work/gone" => (404, json!({ "code": "not_found", "error": "gone" })),
                "numstat" if body["base"].is_string() => (200, json!({
                    "base": body["base"],
                    "files": [{ "path": "a.rs", "status": "modified", "additions": 2, "deletions": 1 }],
                    "additions": 2,
                    "deletions": 1
                })),
                "pr/create" if body["title"] == "refused" => (409, json!({ "error": "gh refused" })),
                "pr/create" if body["title"].is_string() => (200, json!({ "number": 7, "url": "https://github.com/o/r/pull/7" })),
                _ => (200, json!({ "op": op, "echo": body })),
            };
            mem_node::git_reply(status, value)
        }
    });
    (node.addr, seen)
}

struct Fixture {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
    app: Router,
    mem: MemNet,
}

fn fixture() -> Fixture {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(ScriptedAdapter)];
    let sessions = Sessions::new(store.clone(), adapters);
    let mem = MemNet::new();
    let computers = compose::composed(mem.computers(Registry::new(store)), Default::default());
    let app = ember_server::api::router(sessions.clone())
        .merge(ember_server::api::git::router(sessions.clone(), computers.clone()));
    Fixture { sessions, computers, app, mem }
}

fn new_session(s: &Sessions, project: &str, cwd: &str) -> String {
    s.create(NewSession {
        project: project.into(),
        agent: AgentKind::Scripted,
        cwd: cwd.into(),
        model: None,
        title: "t".into(),
        chat_mode: ember_server::store::ChatMode::Agent,
    })
    .unwrap()
    .id
}

async fn call(app: &Router, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(Method::POST).uri(uri);
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
    (status, value)
}

/// A project `alpha` whose session lives at `cwd` on the stub node.
async fn on_node(cwd: &str) -> (Fixture, Seen) {
    let f = fixture();
    let (addr, seen) = stub_node(&f.mem);
    new_session(&f.sessions, "alpha", cwd);
    let c = f.computers.registry().insert_peer("studio", &addr).unwrap();
    f.sessions.store().assign_computer("alpha", &c.id).unwrap();
    (f, seen)
}

#[tokio::test]
async fn fr_x9j_every_project_git_op_reaches_the_work_service_with_context() {
    let (f, seen) = on_node("/work/alpha").await;
    for op in computers_ops() {
        let (st, out) = call(&f.app, &format!("/api/projects/alpha/git/{op}"), Some(json!({ "x": 1 }))).await;
        assert!(st == StatusCode::OK || st == StatusCode::CONFLICT || st == StatusCode::NO_CONTENT, "{op}: {st} {out}");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), computers_ops().len());
    for (op, context, body) in seen.iter() {
        assert_eq!(context.work_id.len(), 16, "{op}");
        assert_eq!(context.agent, "scripted", "{op}");
        assert!(!context.session.is_empty(), "{op}");
        assert_eq!(body["repo"], "/work/alpha", "{op}");
        assert_eq!(body["x"], 1, "{op}: the body is forwarded");
    }
}

fn computers_ops() -> Vec<&'static str> {
    OPERATIONS.iter().filter(|(_, op)| *op != GitOperation::Github).map(|(path, _)| *path).collect()
}

#[test]
fn fr_g4_the_contract_ops_are_all_routed() {
    let mut ops = computers_ops();
    ops.sort();
    let mut want =
        vec!["status", "toplevel", "diff", "stage", "unstage", "apply", "commit", "checkout", "branch", "fetch", "pull", "push", "conflicts", "log", "branches", "prs", "pr", "pr/review", "pr/merge", "pr/create", "commit/show", "revert", "cherry-pick", "merge", "merge/abort", "merge/commit", "stash/list", "stash/push", "stash/apply", "stash/pop", "stash/drop", "conflict", "resolve", "blame", "head", "numstat"];
    want.sort();
    assert_eq!(ops, want);
}

#[tokio::test]
async fn fr_g4_node_status_and_body_are_relayed_unchanged() {
    let (f, _) = on_node("/not/a/repo").await;
    let (st, out) = call(&f.app, "/api/projects/alpha/git/status", Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(out["error"], "not_a_repo");
    let (st, out) = call(&f.app, "/api/projects/alpha/git/commit", Some(json!({ "summary": "s", "amend": false }))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(out["error"], "nothing to commit");
}

#[tokio::test]
async fn fr_g9_branches_is_relayed_with_the_repo() {
    let (f, seen) = on_node("/work/alpha").await;
    let (st, out) = call(&f.app, "/api/projects/alpha/git/branches", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(out["op"], "branches");
    assert_eq!(seen.lock().unwrap()[0].2, json!({ "repo": "/work/alpha" }));
}

#[tokio::test]
async fn fr_l31_9_toplevel_is_relayed_with_the_repo() {
    let (f, seen) = on_node("/work/alpha/sub").await;
    let (st, out) = call(&f.app, "/api/projects/alpha/git/toplevel", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(out["op"], "toplevel");
    assert_eq!(seen.lock().unwrap()[0].2, json!({ "repo": "/work/alpha/sub" }));
}

#[tokio::test]
async fn fr_g8_prs_is_relayed_with_repo_state_and_limit() {
    let (f, seen) = on_node("/work/alpha").await;
    let (st, out) = call(&f.app, "/api/projects/alpha/git/prs", Some(json!({ "state": "merged", "limit": 5 }))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(out["op"], "prs");
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0, "prs");
    assert_eq!(seen[0].2, json!({ "repo": "/work/alpha", "state": "merged", "limit": 5 }));
}

#[tokio::test]
async fn fr_g11_pr_ops_with_a_slash_are_relayed() {
    let (f, seen) = on_node("/work/alpha").await;
    let body = json!({ "number": 7, "method": "squash", "delete_branch": true, "head_sha": "0123456789abcdef0123456789abcdef01234567", "confirm": true });
    let (st, out) = call(&f.app, "/api/projects/alpha/git/pr/merge", Some(body)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(out["op"], "pr/merge");
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0, "pr/merge");
    assert_eq!(seen[0].2, json!({ "repo": "/work/alpha", "number": 7, "method": "squash", "delete_branch": true, "head_sha": "0123456789abcdef0123456789abcdef01234567", "confirm": true }));
}

#[tokio::test]
async fn fr_l18_13_pr_create_with_a_session_records_an_output() {
    let (f, _) = on_node("/work/alpha").await;
    let sid = new_session(&f.sessions, "alpha", "/work/alpha-wt");
    let body = json!({ "title": " Add a card ", "head": "feat/card", "draft": false, "confirm": true });
    let (st, out) = call(&f.app, &format!("/api/projects/alpha/git/pr/create?session={sid}"), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let prs = f.sessions.store().session_prs(&sid).unwrap();
    assert_eq!(prs.len(), 1);
    assert_eq!((prs[0].number, prs[0].title.as_str(), prs[0].url.as_str(), prs[0].head.as_deref()), (7, "Add a card", "https://github.com/o/r/pull/7", Some("feat/card")));
    // Without `?session=` nothing is recorded: the relay does not guess whose pull request it is.
    let first = f.sessions.store().sessions(Some("alpha")).unwrap().into_iter().find(|r| r.id != sid).unwrap();
    call(&f.app, "/api/projects/alpha/git/pr/create", Some(body)).await;
    assert!(f.sessions.store().session_prs(&first.id).unwrap().is_empty());
}

#[tokio::test]
async fn fr_l18_13_failed_pr_create_records_nothing() {
    let (f, _) = on_node("/work/alpha").await;
    let sid = new_session(&f.sessions, "alpha", "/work/alpha");
    let body = json!({ "title": "refused", "draft": false, "confirm": true });
    let (st, _) = call(&f.app, &format!("/api/projects/alpha/git/pr/create?session={sid}"), Some(body)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(f.sessions.store().session_prs(&sid).unwrap().is_empty());
}

#[tokio::test]
async fn fr_l18_13_deleting_a_session_drops_its_prs() {
    let (f, _) = on_node("/work/alpha").await;
    let sid = new_session(&f.sessions, "alpha", "/work/alpha");
    let body = json!({ "title": "t", "draft": false, "confirm": true });
    call(&f.app, &format!("/api/projects/alpha/git/pr/create?session={sid}"), Some(body)).await;
    assert_eq!(f.sessions.store().session_prs(&sid).unwrap().len(), 1);
    let archive = ember_server::projects::ProjectPatch { archived: Some(true), ..Default::default() };
    f.sessions.store().patch_project("alpha", &archive).unwrap();
    f.sessions.store().delete_project("alpha").unwrap();
    assert!(f.sessions.store().session_prs(&sid).unwrap().is_empty());
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn fr_l18_14_session_start_records_the_head_of_its_folder() {
    let (f, _) = on_node("/work/alpha").await;
    let recorder = ember_server::api::git::record_start_commits(f.sessions.clone(), f.computers.clone());
    let sid = new_session(&f.sessions, "alpha", "/work/alpha-wt");
    let mut stored = StartCommit::Unknown;
    for _ in 0..200 {
        stored = f.sessions.store().start_commit(&sid).unwrap();
        if stored != StartCommit::Unknown {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(stored, StartCommit::Sha(START.into()));
    recorder.abort();
}

#[tokio::test]
async fn fr_l18_14_no_repo_at_start_records_nothing() {
    let (f, _) = on_node("/not/a/repo").await;
    let sid = f.sessions.store().sessions(Some("alpha")).unwrap()[0].id.clone();
    let got = ember_server::api::git::record_start_commit(&f.sessions, &f.computers, &sid).await.unwrap();
    assert_eq!(got, StartCommit::Unknown);
    let (st, v) = get(&f.app, &format!("/api/sessions/{sid}/changes")).await;
    assert_eq!((st, v["code"].clone()), (StatusCode::NOT_FOUND, json!("not_a_repo")));
    // A repository with no commit stores that, and the card says there is nothing to compare.
    let fresh = new_session(&f.sessions, "alpha", "/work/fresh");
    let (st, v) = get(&f.app, &format!("/api/sessions/{fresh}/changes")).await;
    assert_eq!((st, v["code"].clone()), (StatusCode::CONFLICT, json!("no_start_commit")));
    assert_eq!(f.sessions.store().start_commit(&fresh).unwrap(), StartCommit::NoCommit);
}

#[tokio::test]
async fn fr_l18_14_start_commit_is_recorded_on_a_later_call_when_the_node_was_down() {
    let f = fixture();
    let sid = new_session(&f.sessions, "alpha", "/work/alpha");
    let dead = f.computers.registry().insert_peer("gone", &nobody()).unwrap();
    f.sessions.store().assign_computer("alpha", &dead.id).unwrap();
    assert_eq!(ember_server::api::git::record_start_commit(&f.sessions, &f.computers, &sid).await.unwrap(), StartCommit::Unknown);
    let (st, _) = get(&f.app, &format!("/api/sessions/{sid}/changes")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(f.sessions.store().start_commit(&sid).unwrap(), StartCommit::Unknown);
    // The node is back: the next call reads and stores the commit, then compares with it.
    let (addr, _) = stub_node(&f.mem);
    let back = f.computers.registry().insert_peer("studio", &addr).unwrap();
    f.sessions.store().unassign_computer("alpha", &dead.id).unwrap();
    f.sessions.store().assign_computer("alpha", &back.id).unwrap();
    let (st, v) = get(&f.app, &format!("/api/sessions/{sid}/changes")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(f.sessions.store().start_commit(&sid).unwrap(), StartCommit::Sha(START.into()));
}

#[tokio::test]
async fn fr_l18_14_changes_keep_the_agents_own_commits() {
    let (f, seen) = on_node("/work/alpha").await;
    let sid = f.sessions.store().sessions(Some("alpha")).unwrap()[0].id.clone();
    let (st, v) = get(&f.app, &format!("/api/sessions/{sid}/changes")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(
        v,
        json!({
            "session_id": sid,
            "base": START,
            "files": [{ "path": "a.rs", "status": "modified", "additions": 2, "deletions": 1 }],
            "additions": 2,
            "deletions": 1
        })
    );
    // The comparison is with the start commit, not HEAD, so commits made since stay in.
    let seen = seen.lock().unwrap();
    let numstat = seen.iter().find(|(op, _, _)| op == "numstat").unwrap();
    assert_eq!(numstat.2, json!({ "repo": "/work/alpha", "base": START }));
}

#[tokio::test]
async fn fr_l18_14_changes_route_passes_not_a_repo() {
    let (f, _) = on_node("/not/a/repo").await;
    let sid = f.sessions.store().sessions(Some("alpha")).unwrap()[0].id.clone();
    let (st, v) = get(&f.app, &format!("/api/sessions/{sid}/changes")).await;
    assert_eq!((st, v["code"].clone()), (StatusCode::NOT_FOUND, json!("not_a_repo")));
}

#[tokio::test]
async fn fr_l18_14_changes_route_answers_start_commit_gone() {
    let (f, _) = on_node("/work/gone").await;
    let sid = f.sessions.store().sessions(Some("alpha")).unwrap()[0].id.clone();
    let (st, v) = get(&f.app, &format!("/api/sessions/{sid}/changes")).await;
    assert_eq!((st, v["code"].clone()), (StatusCode::CONFLICT, json!("start_commit_gone")));
}

#[tokio::test]
async fn fr_l18_14_changes_route_404s_for_an_unknown_session() {
    let f = fixture();
    let (st, _) = get(&f.app, "/api/sessions/nope/changes").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fr_g4_a_client_cannot_choose_the_repo() {
    let (f, seen) = on_node("/work/alpha").await;
    call(&f.app, "/api/projects/alpha/git/diff", Some(json!({ "repo": "/etc", "staged": false }))).await;
    assert_eq!(seen.lock().unwrap()[0].2["repo"], "/work/alpha");
}

#[tokio::test]
async fn fr_g4_the_session_query_picks_the_repo_and_an_empty_body_is_allowed() {
    let (f, seen) = on_node("/work/alpha").await;
    let other = new_session(&f.sessions, "alpha", "/work/alpha-wt");
    let (st, _) = call(&f.app, &format!("/api/projects/alpha/git/conflicts?session={other}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seen.lock().unwrap()[0].2["repo"], "/work/alpha-wt");
}

#[tokio::test]
async fn fr_g4_unknown_project_op_or_missing_session_is_404_and_a_dead_node_is_502() {
    let f = fixture();
    let (st, _) = call(&f.app, "/api/projects/nope/git/status", Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (f, _) = on_node("/work/alpha").await;
    let (st, _) = call(&f.app, "/api/projects/alpha/git/rebase", Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = call(&f.app, "/api/projects/alpha/git/stash/unknown", Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let f2 = fixture();
    f2.sessions.store().ensure_project("empty").unwrap();
    let (st, _) = call(&f2.app, "/api/projects/empty/git/status", Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let f3 = fixture();
    new_session(&f3.sessions, "beta", "/work/beta");
    let c = f3.computers.registry().insert_peer("down", &nobody()).unwrap();
    f3.sessions.store().assign_computer("beta", &c.id).unwrap();
    let (st, _) = call(&f3.app, "/api/projects/beta/git/status", Some(json!({}))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
}

/// The in-process local node serves Git status work with no remote computer. The node is rooted at
/// `$HOME`, so the test points `HOME` at a scratch directory first (this is the only test in the
/// binary that reads `HOME`, and the node is built on first use).
#[tokio::test]
async fn fr_g4_the_local_node_serves_status_without_a_remote_computer() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch").join(format!("git-relay-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let base = base.canonicalize().unwrap();
    let repo = repo.canonicalize().unwrap();
    let git = |args: &[&str]| {
        let o = std::process::Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    // Set before the local node is built.
    std::env::set_var("HOME", &base);

    let f = fixture();
    new_session(&f.sessions, "local", repo.to_str().unwrap());
    let (st, out) = call(&f.app, "/api/projects/local/git/status", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let files = out["files"].as_array().expect("files array");
    assert!(files.iter().any(|x| x["path"] == "a.txt"), "{out}");

    let (st, out) = call(&f.app, "/api/projects/local/git/conflicts", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let _ = std::fs::remove_dir_all(&base);
}
