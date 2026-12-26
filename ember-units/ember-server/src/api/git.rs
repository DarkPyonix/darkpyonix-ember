//! Git per project (FR-G4): `POST /api/projects/{name}/git/<op>`, relayed to the node.
//!
//! | Op | Body (without `repo`) |
//! | -- | --------------------- |
//! | `status`, `conflicts` | `{}` |
//! | `toplevel` | `{}` (FR-L31.9: the work tree root and the session directory's path below it) |
//! | `diff` | `{path?, staged, include_untracked?}` |
//! | `stage`, `unstage` | `{paths}` |
//! | `apply` | `{patch, reverse}` |
//! | `commit` | `{summary, description?, amend}` |
//! | `checkout` | `{branch}` |
//! | `branch` | `{name, from?}` |
//! | `fetch`, `pull`, `push` | `{remote?}` |
//! | `branches` | `{}` (FR-G9) |
//! | `prs` | `{state?, limit?}` (FR-G8, through `gh` on the project's computer) |
//! | `pr` | `{number}` (FR-G10) |
//! | `pr/review` | `{number, action, body?, confirm}` (FR-G11) |
//! | `pr/merge` | `{number, method, delete_branch, head_sha, confirm}` (FR-G11) |
//! | `pr/create` | `{title, body?, base?, head?, draft, confirm}` (FR-G12) |
//! | `commit/show` | `{sha}` (FR-G14) |
//! | `revert`, `cherry-pick` | `{sha, confirm}` (FR-G15) |
//! | `merge` | `{}` (FR-G16) |
//! | `merge/abort`, `merge/commit` | `{confirm}` (FR-G17) |
//! | `blame` | `{path, line, contents?}` (FR-L31.8: one line's last commit for the editor) |
//! | `head` | `{}` (FR-L18.14: the checked out commit, `{sha}`, `null` before the first commit) |
//! | `numstat` | `{base}` (FR-L18.14: the work tree's changes since `base`, with line counts) |
//!
//! The server does not interpret the body. It adds `repo`, the working directory of the
//! project's most recent unarchived session (or of the session named by `?session=<id>`), and
//! sends Git work to that session's computer (the project's first assigned remote
//! computer when the session has none recorded, else this machine's node, which the composing
//! binary hands the server, SPEC FR-D1).
//! The node's status and body come back unchanged, so a 404 `not_a_repo` or a 409 reaches the
//! client as the node sent it. An unreachable node is 502; an unknown project, op or a project
//! without a session is 404.
//!
//! FR-L18.14: `GET /api/sessions/{id}/changes` answers the session folder's changes since the
//! session's start commit, which [`record_start_commits`] reads with `head` when a session is
//! announced and the route reads again while none is stored.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ember_network::work::git::{GitOperation, Request};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::computers::{Computers, LOCAL};
use crate::session::{Push, Sessions};
use crate::session_start::StartCommit;
use crate::store::{SessionRecord, Store};

#[derive(Clone)]
struct GitState {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
}

pub fn router(sessions: Arc<Sessions>, computers: Arc<Computers>) -> Router {
    Router::new()
        .route("/api/projects/{name}/git/{*op}", post(relay))
        .route("/api/sessions/{id}/changes", get(changes))
        .with_state(GitState { sessions, computers })
}

pub(super) fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

#[derive(Deserialize)]
struct Q {
    session: Option<String>,
}

async fn relay(
    State(s): State<GitState>,
    Path((name, op)): Path<(String, String)>,
    Query(q): Query<Q>,
    body: Option<Json<Value>>,
) -> Response {
    let Some(operation) = GitOperation::from_path(&op).filter(|op| *op != GitOperation::Github) else {
        return error(StatusCode::NOT_FOUND, format!("unknown git operation {op}"));
    };
    let store = s.sessions.store();
    match store.project(&name) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, format!("project {name} not found")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
    let body = match body.map(|b| b.0).unwrap_or_else(|| json!({})) {
        Value::Object(m) => m,
        _ => return error(StatusCode::BAD_REQUEST, "the body must be a JSON object"),
    };
    // Pick the session whose directory is the repository.
    let rec = match &q.session {
        Some(id) => match store.session(id) {
            Ok(Some(r)) if r.project == name => Some(r),
            Ok(_) => return error(StatusCode::NOT_FOUND, format!("session {id} not in project {name}")),
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        },
        None => match store.sessions(Some(&name)) {
            Ok(all) => all.iter().find(|r| !r.archived).or(all.first()).cloned(),
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        },
    };
    let Some(rec) = rec else {
        return error(StatusCode::NOT_FOUND, format!("project {name} has no session, so no repository"));
    };
    let computer_id = match computer_of(&s.computers, store, &rec) {
        Ok(id) => id,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    // FR-L18.13: a pull request made for a named session is recorded once the node made it.
    let pr_args = (operation == GitOperation::PrCreate && q.session.is_some()).then(|| {
        let text = |k: &str| body.get(k).and_then(Value::as_str).map(str::to_string);
        (text("title").unwrap_or_default(), text("head"))
    });
    let session_id = rec.id.clone();
    let request = match Request::new(operation, rec.cwd, Value::Object(body)) {
        Ok(request) => request,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let client = match s.computers.work(&computer_id) {
        Ok(client) => client.serving(rec.agent.as_str(), rec.id),
        Err(e) => return error(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    };
    match client.git(request).await {
        Ok((204, _)) => StatusCode::NO_CONTENT.into_response(),
        Ok((status, body)) => {
            if let (true, Some((title, head))) = ((200..300).contains(&status), &pr_args) {
                let number = body.get("number").and_then(Value::as_u64);
                let url = body.get("url").and_then(Value::as_str);
                if let (Some(number), Some(url)) = (number, url) {
                    if let Err(e) = store.record_session_pr(&session_id, number, title.trim(), url, head.as_deref()) {
                        tracing::warn!("could not record pull request #{number} of session {session_id}: {e:#}");
                    }
                }
            }
            (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), Json(body)).into_response()
        }
        Err(e) => error(StatusCode::BAD_GATEWAY, format!("computer {computer_id}: {e}")),
    }
}

/// The computer that holds `rec`'s folder: the session's own, else the project's first remote
/// computer, else this machine.
fn computer_of(computers: &Computers, store: &Store, rec: &SessionRecord) -> anyhow::Result<String> {
    Ok(match computers.registry().session_computer(&rec.id)? {
        Some(sc) => sc.computer_id,
        None => store
            .project(&rec.project)
            .ok()
            .flatten()
            .and_then(|p| p.computers.into_iter().find(|c| c != LOCAL))
            .unwrap_or_else(|| LOCAL.to_string()),
    })
}

/// Send one git operation for `rec`'s folder; `Err` is the 5xx answer for the caller.
#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
pub(super) async fn session_git(
    sessions: &Sessions,
    computers: &Computers,
    rec: &SessionRecord,
    operation: GitOperation,
    body: Value,
) -> Result<(u16, Value), Response> {
    let computer_id = computer_of(computers, sessions.store(), rec)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let request = Request::new(operation, rec.cwd.clone(), body).map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?;
    let client = computers
        .work(&computer_id)
        .map_err(|e| error(StatusCode::BAD_GATEWAY, format!("{e:#}")))?
        .serving(rec.agent.as_str(), rec.id.clone());
    client.git(request).await.map_err(|e| error(StatusCode::BAD_GATEWAY, format!("computer {computer_id}: {e}")))
}

/// Read and store the start commit of `session_id` unless one is stored (FR-L18.14). A folder
/// that is not a repository, or a node not reached, stores nothing.
pub async fn record_start_commit(sessions: &Sessions, computers: &Computers, session_id: &str) -> anyhow::Result<StartCommit> {
    let store = sessions.store();
    let stored = store.start_commit(session_id)?;
    if stored != StartCommit::Unknown {
        return Ok(stored);
    }
    let Some(rec) = store.session(session_id)? else {
        return Ok(StartCommit::Unknown);
    };
    match session_git(sessions, computers, &rec, GitOperation::Head, json!({})).await {
        Ok((200, body)) => store.record_start_commit(session_id, body.get("sha").and_then(Value::as_str)),
        _ => Ok(StartCommit::Unknown),
    }
}

/// Record the start commit of every session the server announces (FR-L18.14). A missed
/// announcement (a lagging receiver) is read by the route's own retry.
pub fn record_start_commits(sessions: Arc<Sessions>, computers: Arc<Computers>) -> tokio::task::JoinHandle<()> {
    let mut rx = sessions.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(Push::SessionCreated { session }) => {
                    let (sessions, computers) = (sessions.clone(), computers.clone());
                    tokio::spawn(async move {
                        if let Err(e) = record_start_commit(&sessions, &computers, &session.id).await {
                            tracing::warn!("could not record the start commit of session {}: {e:#}", session.id);
                        }
                    });
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

pub(super) fn coded(status: StatusCode, code: &str, msg: &str) -> Response {
    (status, Json(json!({ "code": code, "error": msg }))).into_response()
}

/// FR-L18.14: the session folder's changes since its start commit.
async fn changes(State(s): State<GitState>, Path(id): Path<String>) -> Response {
    let store = s.sessions.store();
    let rec = match store.session(&id) {
        Ok(Some(rec)) => rec,
        Ok(None) => return error(StatusCode::NOT_FOUND, format!("session {id} not found")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let base = match store.start_commit(&id) {
        Ok(StartCommit::Sha(sha)) => sha,
        Ok(StartCommit::NoCommit) => {
            return coded(StatusCode::CONFLICT, "no_start_commit", "the session started before the repository's first commit")
        }
        Ok(StartCommit::Unknown) => match session_git(&s.sessions, &s.computers, &rec, GitOperation::Head, json!({})).await {
            Ok((200, body)) => match store.record_start_commit(&id, body.get("sha").and_then(Value::as_str)) {
                Ok(StartCommit::Sha(sha)) => sha,
                Ok(_) => return coded(StatusCode::CONFLICT, "no_start_commit", "the session started before the repository's first commit"),
                Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
            },
            Ok((status, body)) => return (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), Json(body)).into_response(),
            Err(response) => return response,
        },
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    match session_git(&s.sessions, &s.computers, &rec, GitOperation::Numstat, json!({ "base": base })).await {
        Ok((200, mut body)) => {
            if let Value::Object(m) = &mut body {
                m.insert("session_id".into(), Value::String(id));
            }
            Json(body).into_response()
        }
        Ok((404, body)) if body["code"] == "not_found" => {
            coded(StatusCode::CONFLICT, "start_commit_gone", "the session's start commit is no longer in the repository")
        }
        Ok((status, body)) => (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), Json(body)).into_response(),
        Err(response) => response,
    }
}
