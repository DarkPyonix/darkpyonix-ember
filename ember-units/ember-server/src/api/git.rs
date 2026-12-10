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
//! | `head` | `{}` (FR-L18.9: the checked out commit, `{sha}`, `null` before the first commit) |
//! | `numstat` | `{base}` (FR-L18.9: the work tree's changes since `base`, with line counts) |
//!
//! The server does not interpret the body. It adds `repo`, the working directory of the
//! project's most recent unarchived session (or of the session named by `?session=<id>`), and
//! sends Git work to that session's computer (the project's first assigned remote
//! computer when the session has none recorded, else this machine's node, which the composing
//! binary hands the server, SPEC FR-D1).
//! The node's status and body come back unchanged, so a 404 `not_a_repo` or a 409 reaches the
//! client as the node sent it. An unreachable node is 502; an unknown project, op or a project
//! without a session is 404.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use ember_network::work::git::{GitOperation, Request};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::computers::{Computers, LOCAL};
use crate::session::Sessions;

#[derive(Clone)]
struct GitState {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
}

pub fn router(sessions: Arc<Sessions>, computers: Arc<Computers>) -> Router {
    Router::new()
        .route("/api/projects/{name}/git/{*op}", post(relay))
        .with_state(GitState { sessions, computers })
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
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
    let computer_id = match s.computers.registry().session_computer(&rec.id) {
        Ok(Some(sc)) => sc.computer_id,
        Ok(None) => store
            .project(&name)
            .ok()
            .flatten()
            .and_then(|p| p.computers.into_iter().find(|c| c != LOCAL))
            .unwrap_or_else(|| LOCAL.to_string()),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    // FR-L18.8: a pull request made for a named session is recorded once the node made it.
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
