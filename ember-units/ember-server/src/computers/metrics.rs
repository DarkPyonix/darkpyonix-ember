//! Computer metrics of a computer, asked of its node as metrics work (FR-X7, FR-L21). The node
//! serves no metrics route (INTENT D58).
//!
//! | Method | Path | Node work |
//! | ------ | ---- | --------- |
//! | GET    | `/api/computers/{id}/metrics?top=` | `MetricsGet { top }` |
//! | GET    | `/api/computers/load` | `MetricsGet { top: 0 }` on every computer (FR-X7a) |
//!
//! The body is the node's sample as `MetricsSample` (`ember_network::node_proto`). A node that
//! refuses or cannot be reached is 502; an unknown computer is 404. The local computer (this
//! server) is answered by the server's in-process node ([`Computers::work`], #981), and its
//! sample carries the pids of the agents this server
//! started (`sessions`, [`crate::agents::proc::agent_pids`], #389): every agent process runs on
//! this machine, so a registered computer's sample has none. The server keeps no samples: the
//! monitor sheet polls about once a second while it is open. **[provisional]**
//!
//! `GET /api/computers/load` (SPEC FR-X7a) asks every computer, the local one first, for one
//! sample without processes, in parallel and each within [`super::PROBE_TIMEOUT`], and answers
//! one [`ComputerLoad`] per computer. Home's 컴퓨터 부하 tile and the Session screen's 컴퓨터
//! block ask while they are shown.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::node_proto::{MetricsSample, SessionProcess};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ComputerError, Computers};

pub fn router(computers: Arc<Computers>) -> Router {
    Router::new()
        .route("/api/computers/{id}/metrics", get(metrics))
        .route("/api/computers/load", get(load))
        .with_state(computers)
}

/// `?top=<n>`: how many processes to list (the node's default without it, at most 200).
#[derive(Debug, Clone, Default, Deserialize)]
struct MetricsQuery {
    top: Option<u32>,
}

/// One computer's load (FR-X7a). A value the node does not report is `None`; a computer that
/// does not answer is `reachable: false` with the error.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ComputerLoad {
    pub computer_id: String,
    pub reachable: bool,
    pub cpu_percent: Option<f32>,
    /// Used over total memory, 0 to 100.
    pub memory_percent: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ComputerLoad {
    /// The load in one sample.
    pub fn of(computer_id: &str, s: &MetricsSample) -> ComputerLoad {
        let memory_percent = s
            .memory
            .as_ref()
            .filter(|m| m.total_bytes > 0)
            .map(|m| (m.used_bytes as f64 / m.total_bytes as f64 * 100.0).clamp(0.0, 100.0) as f32);
        ComputerLoad {
            computer_id: computer_id.to_string(),
            reachable: true,
            cpu_percent: s.cpu.total_percent,
            memory_percent,
            error: None,
        }
    }

    fn unreachable(computer_id: &str, error: String) -> ComputerLoad {
        ComputerLoad {
            computer_id: computer_id.to_string(),
            reachable: false,
            cpu_percent: None,
            memory_percent: None,
            error: Some(super::strip_urls_in_text(&error)),
        }
    }
}

/// One computer's load, within the probe timeout.
async fn load_one(c: &Computers, id: &str) -> ComputerLoad {
    let node = match c.work(id) {
        Ok(n) => n,
        Err(e) => return ComputerLoad::unreachable(id, format!("{e:#}")),
    };
    match tokio::time::timeout(super::PROBE_TIMEOUT, node.metrics(Some(0))).await {
        Ok(Ok(s)) => ComputerLoad::of(id, &s),
        Ok(Err(e)) => ComputerLoad::unreachable(id, format!("{e}")),
        Err(_) => ComputerLoad::unreachable(id, "metrics timed out".into()),
    }
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn load(State(c): State<Arc<Computers>>) -> Result<Json<Vec<ComputerLoad>>, Response> {
    let registered = c.registry().list().map_err(|e| plain(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let mut ids = vec![super::LOCAL.to_string()];
    ids.extend(registered.into_iter().map(|r| r.id));
    let loads = futures::future::join_all(ids.iter().map(|id| load_one(&c, id))).await;
    Ok(Json(loads))
}

fn plain(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn metrics(
    State(c): State<Arc<Computers>>,
    Path(id): Path<String>,
    Query(q): Query<MetricsQuery>,
) -> Result<Json<MetricsSample>, Response> {
    let local = id == super::LOCAL;
    let node = c.work(&id).map_err(|e| {
        let code = match &e {
            ComputerError::NotFound(_) | ComputerError::SessionNotFound(_) => StatusCode::NOT_FOUND,
            ComputerError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ComputerError::Unreachable(..) => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        plain(code, format!("{e:#}"))
    })?;
    match node.metrics(q.top).await {
        Ok(mut s) => {
            if local {
                s.sessions = crate::agents::proc::agent_pids()
                    .into_iter()
                    .map(|(session, pid)| SessionProcess { pid, session })
                    .collect();
            }
            Ok(Json(s))
        }
        Err(e) if e.is_transport() => Err(plain(StatusCode::BAD_GATEWAY, format!("node unreachable: {e}"))),
        Err(e) => Err(plain(StatusCode::BAD_GATEWAY, format!("node error: {e}"))),
    }
}
