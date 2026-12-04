//! A loopback port on the server's machine that reaches a computer's DarkPyonix manager, opened
//! by the owner (SPEC FR-X12a, INTENT D66).
//!
//! | Method | Path | Class | Does |
//! | ------ | ---- | ----- | ---- |
//! | GET    | `/api/computers/{id}/manager-forward` | token | the forward's state |
//! | POST   | `/api/computers/{id}/manager-forward` | owner | opens it, or answers the open one |
//! | DELETE | `/api/computers/{id}/manager-forward` | owner | closes it |
//!
//! The forward lives here because the server is the only peer a node's work gate admits
//! (FR-X9b): a client on another device opens no node work of its own. Each connection accepted
//! on the port becomes one `ManagerOpen` tunnel ([`ManagerForward`]); the bytes pass unchanged,
//! so the caller authenticates with the manager's own token and the server never holds it.
//! Forwards are kept in memory until closed, the computer is removed, or the server stops.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::client::{ManagerForward, WorkError};
use ember_network::work::RefusalCode;
use serde::Serialize;
use serde_json::json;

use super::{ComputerError, Computers, LOCAL};

/// The route's body: `port` and `url` are `null` while no forward is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForwardState {
    pub computer_id: String,
    pub open: bool,
    pub port: Option<u16>,
    /// `http://127.0.0.1:<port>`, what a CLI, IDE or agent on this machine uses as the manager.
    pub url: Option<String>,
}

impl ForwardState {
    pub fn of(computer_id: &str, addr: Option<SocketAddr>) -> ForwardState {
        ForwardState {
            computer_id: computer_id.to_string(),
            open: addr.is_some(),
            port: addr.map(|a| a.port()),
            url: addr.map(|a| format!("http://{a}")),
        }
    }
}

/// Why a forward could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    #[error(transparent)]
    Computer(#[from] ComputerError),
    /// The node refused `MANAGER_NOT_INSTALLED`.
    #[error("the computer has no DarkPyonix manager: {0}")]
    NotInstalled(String),
    /// The node refused `MANAGER_UNREACHABLE`.
    #[error("the computer's DarkPyonix manager does not answer: {0}")]
    ManagerUnreachable(String),
    /// Any other failure of the node work.
    #[error("node work failed: {0}")]
    Node(String),
    #[error("could not listen on a loopback port: {0}")]
    Listen(#[from] std::io::Error),
}

fn refusal(e: WorkError) -> ForwardError {
    match e.code() {
        Some(RefusalCode::ManagerNotInstalled) => ForwardError::NotInstalled(e.to_string()),
        Some(RefusalCode::ManagerUnreachable) => ForwardError::ManagerUnreachable(e.to_string()),
        _ => ForwardError::Node(e.to_string()),
    }
}

impl Computers {
    /// The key of computer `id`'s forward: [`LOCAL`], or the registered computer's id. An unknown
    /// id is [`ComputerError::NotFound`].
    fn forward_key(&self, id: &str) -> Result<String, ComputerError> {
        Ok(self.resolve(id)?.map_or_else(|| LOCAL.to_string(), |c| c.id))
    }

    /// The loopback address of computer `id`'s open forward, `None` while none is open.
    pub fn manager_forward(&self, id: &str) -> Result<Option<SocketAddr>, ComputerError> {
        let key = self.forward_key(id)?;
        Ok(self.manager_forwards.lock().unwrap().get(&key).map(ManagerForward::local_addr))
    }

    /// Opens computer `id`'s forward on a free loopback port, or answers the one already open.
    /// One tunnel is opened first, so a node without a reachable manager is reported here, and
    /// no port is left open after a failure.
    pub async fn open_manager_forward(&self, id: &str) -> Result<SocketAddr, ForwardError> {
        let key = self.forward_key(id)?;
        let open = self.manager_forwards.lock().unwrap().get(&key).map(ManagerForward::local_addr);
        if let Some(addr) = open {
            return Ok(addr);
        }
        let node = self.work(&key)?;
        let probe = node.open_manager().await.map_err(refusal)?;
        drop(probe);
        let forward = ManagerForward::bind(node, 0).await?;
        // Another request may have opened one meanwhile: that one stays, so the port already
        // given out keeps working, and this one is dropped.
        let mut forwards = self.manager_forwards.lock().unwrap();
        Ok(forwards.entry(key).or_insert(forward).local_addr())
    }

    /// Closes computer `id`'s forward, if one is open. Connections already forwarded run until
    /// either side closes.
    pub fn close_manager_forward(&self, id: &str) -> Result<(), ComputerError> {
        let key = self.forward_key(id)?;
        self.manager_forwards.lock().unwrap().remove(&key);
        Ok(())
    }
}

pub fn router(computers: Arc<Computers>) -> Router {
    Router::new()
        .route("/api/computers/{id}/manager-forward", get(state).post(open).delete(close))
        .with_state(computers)
}

fn failure(status: StatusCode, code: Option<&str>, message: String) -> Response {
    let body = match code {
        Some(code) => json!({ "error": message, "code": code }),
        None => json!({ "error": message }),
    };
    (status, Json(body)).into_response()
}

fn computer_failure(e: ComputerError) -> Response {
    let status = match &e {
        ComputerError::NotFound(_) | ComputerError::SessionNotFound(_) => StatusCode::NOT_FOUND,
        ComputerError::BadRequest(_) | ComputerError::MissingPeerId => StatusCode::BAD_REQUEST,
        ComputerError::Unreachable(..) => StatusCode::BAD_GATEWAY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    failure(status, None, format!("{e:#}"))
}

fn forward_failure(e: ForwardError) -> Response {
    match e {
        ForwardError::Computer(e) => computer_failure(e),
        e @ ForwardError::NotInstalled(_) => failure(StatusCode::CONFLICT, Some("manager_not_installed"), e.to_string()),
        e @ ForwardError::ManagerUnreachable(_) => {
            failure(StatusCode::BAD_GATEWAY, Some("manager_unreachable"), e.to_string())
        }
        e @ ForwardError::Node(_) => failure(StatusCode::BAD_GATEWAY, None, e.to_string()),
        e @ ForwardError::Listen(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, None, e.to_string()),
    }
}

async fn state(State(c): State<Arc<Computers>>, Path(id): Path<String>) -> Response {
    match c.manager_forward(&id) {
        Ok(addr) => Json(ForwardState::of(&id, addr)).into_response(),
        Err(e) => computer_failure(e),
    }
}

async fn open(State(c): State<Arc<Computers>>, Path(id): Path<String>) -> Response {
    match c.open_manager_forward(&id).await {
        Ok(addr) => {
            tracing::info!(computer = %id, "manager forward on http://{addr}");
            Json(ForwardState::of(&id, Some(addr))).into_response()
        }
        Err(e) => forward_failure(e),
    }
}

async fn close(State(c): State<Arc<Computers>>, Path(id): Path<String>) -> Response {
    match c.close_manager_forward(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => computer_failure(e),
    }
}
