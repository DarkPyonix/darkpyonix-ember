//! The pull requests a session made (SPEC FR-L18.13): `GET /api/sessions/{id}/outputs` for the
//! single view's 결과물 card.
//!
//! With a registered GitHub integration the server still holds, and a GitHub `repository` on the
//! project, the list is that repository's pull requests whose head is the branch checked out in
//! the session's folder (`source: "github"`), so one the agent opened with `gh` is in it.
//! Otherwise it is what the git relay recorded for the session (`source: "relay"`,
//! [`crate::session_prs`]). Nothing is read from tool calls or terminal output.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::DateTime;
use ember_network::work::git::GitOperation;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::git::{coded, error, session_git};
use super::integration_cards::{self, github_request, read_body, Provider, Provisioning};
use crate::computers::Computers;
use crate::schedules::ci::repo_path;
use crate::session::Sessions;
use crate::store::{SessionRecord, Store};

/// The most pull requests one card lists.
const LIMIT: &str = "30";

#[derive(Clone)]
struct OutputsState {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
    provisioning: Arc<Provisioning>,
}

pub fn router(sessions: Arc<Sessions>, computers: Arc<Computers>, provisioning: Arc<Provisioning>) -> Router {
    Router::new()
        .route("/api/sessions/{id}/outputs", get(outputs))
        .with_state(OutputsState { sessions, computers, provisioning })
}

/// One pull request of the card. `state` is unknown for a recorded one.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Output {
    number: u64,
    title: String,
    url: String,
    state: Option<&'static str>,
    head: Option<String>,
    created_at: i64,
}

/// A pull request as GitHub's REST API gives it.
#[derive(Deserialize)]
struct Pull {
    number: u64,
    title: String,
    html_url: String,
    state: String,
    merged_at: Option<String>,
    created_at: String,
    head: Head,
}

#[derive(Deserialize)]
struct Head {
    #[serde(rename = "ref")]
    name: String,
}

impl Pull {
    fn output(self) -> Option<Output> {
        let state = match (self.merged_at, self.state.as_str()) {
            (Some(_), _) => "merged",
            (None, "open") => "open",
            (None, _) => "closed",
        };
        Some(Output {
            number: self.number,
            title: self.title,
            url: self.html_url,
            state: Some(state),
            head: Some(self.head.name),
            created_at: DateTime::parse_from_rfc3339(&self.created_at).ok()?.timestamp_millis(),
        })
    }
}

/// The alias of every registered GitHub integration's connection, in the catalogue's order.
fn github_connections(store: &Store) -> rusqlite::Result<Vec<String>> {
    let rows = integration_cards::list(&store.conn())?;
    Ok(rows.into_iter().filter(|r| r.provider == Provider::Github).map(|r| r.connection).collect())
}

/// The branch checked out in the session's folder; `None` on a detached HEAD or outside a
/// repository. `Err` is the answer when the folder cannot be read.
#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn session_branch(s: &OutputsState, rec: &SessionRecord) -> Result<Option<String>, Response> {
    match session_git(&s.sessions, &s.computers, rec, GitOperation::Status, json!({})).await? {
        (200, body) => {
            let branch = body.get("branch").and_then(Value::as_str).unwrap_or_default();
            Ok((!branch.is_empty() && branch != "(detached)").then(|| branch.to_owned()))
        }
        (404, _) => Ok(None),
        (status, body) => Err((StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), Json(body)).into_response()),
    }
}

/// The pull requests of `owner/repo` whose head is `branch`, newest first; `None` when GitHub
/// does not answer with them.
async fn github_outputs(
    http: &reqwest::Client,
    (api_url, token): (&str, &str),
    (owner, repo): (&str, &str),
    branch: &str,
) -> Option<Vec<Output>> {
    let request = github_request(http, reqwest::Method::GET, api_url, &format!("/repos/{owner}/{repo}/pulls"), token)?;
    let head = format!("{owner}:{branch}");
    let query = [("state", "all"), ("head", head.as_str()), ("sort", "created"), ("direction", "desc"), ("per_page", LIMIT)];
    let mut response = request.query(&query).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let pulls: Vec<Pull> = serde_json::from_slice(&read_body(&mut response).await?).ok()?;
    // GitHub ignores a head filter it cannot read, so the branch is checked here too.
    pulls.into_iter().filter(|p| p.head.name == branch).map(Pull::output).collect()
}

async fn outputs(State(s): State<OutputsState>, Path(id): Path<String>) -> Response {
    let store = s.sessions.store();
    let rec = match store.session(&id) {
        Ok(Some(rec)) => rec,
        Ok(None) => return error(StatusCode::NOT_FOUND, format!("session {id} not found")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let repository = match store.project(&rec.project) {
        Ok(p) => p.and_then(|p| p.repository),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let aliases = match github_connections(store) {
        Ok(aliases) => aliases,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let connection = aliases.iter().find_map(|alias| s.provisioning.github(alias));
    if let (Some(connection), Some((owner, repo))) = (connection, repository.as_deref().and_then(repo_path)) {
        match session_branch(&s, &rec).await {
            Ok(Some(branch)) => {
                return match github_outputs(s.provisioning.http(), connection, (owner, repo), &branch).await {
                    Some(list) => Json(json!({ "session_id": id, "source": "github", "outputs": list })).into_response(),
                    None => coded(StatusCode::BAD_GATEWAY, "github_unavailable", "GitHub did not answer with the pull requests"),
                };
            }
            Ok(None) => {}
            Err(response) => return response,
        }
    }
    match store.session_prs(&id) {
        Ok(rows) => {
            let list: Vec<Output> = rows
                .into_iter()
                .map(|r| Output { number: r.number, title: r.title, url: r.url, state: None, head: r.head, created_at: r.created_at })
                .collect();
            Json(json!({ "session_id": id, "source": "relay", "outputs": list })).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}
