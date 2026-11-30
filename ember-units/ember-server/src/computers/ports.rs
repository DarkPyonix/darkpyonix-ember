//! Listening ports of the selected computer, received as typed node work.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::{ListeningPortEntry, ListeningPortOwner, ListeningPortScope, PortList};
use ember_platform::types::{ListeningPort, PortOwner, PortOwnerKind, PortScope};
use serde_json::json;

use super::{ComputerError, Computers};

#[derive(serde::Serialize)]
struct PortsResponse {
    ports: Vec<ListeningPort>,
    supported: bool,
}

impl TryFrom<PortList> for PortsResponse {
    type Error = &'static str;

    fn try_from(list: PortList) -> Result<Self, Self::Error> {
        let ports = list.ports.into_iter().map(public_port).collect::<Result<_, _>>()?;
        Ok(Self { ports, supported: list.supported })
    }
}

fn public_port(entry: ListeningPortEntry) -> Result<ListeningPort, &'static str> {
    let scope = match ListeningPortScope::try_from(entry.scope) {
        Ok(ListeningPortScope::Loopback) => PortScope::Loopback,
        Ok(ListeningPortScope::Lan) => PortScope::Lan,
        Ok(ListeningPortScope::Any) => PortScope::Any,
        _ => return Err("node returned an unknown port scope"),
    };
    let kind = match ListeningPortOwner::try_from(entry.owner_kind) {
        Ok(ListeningPortOwner::Term) => PortOwnerKind::Term,
        Ok(ListeningPortOwner::Job) => PortOwnerKind::Job,
        _ => return Err("node returned an unknown port owner kind"),
    };
    let port = u16::try_from(entry.port).map_err(|_| "node returned an invalid TCP port")?;
    Ok(ListeningPort {
        port,
        scope,
        process: entry.process,
        owner: PortOwner { kind, id: entry.owner_id },
        address: entry.address,
    })
}

pub fn router(computers: Arc<Computers>) -> Router {
    Router::new().route("/api/computers/{id}/ports", get(ports)).with_state(computers)
}

fn plain(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn ports(
    State(c): State<Arc<Computers>>,
    Path(id): Path<String>,
) -> Result<Json<PortsResponse>, Response> {
    let node = c.relay_work(&id).map_err(|e| {
        let code = match &e {
            ComputerError::NotFound(_) | ComputerError::SessionNotFound(_) => StatusCode::NOT_FOUND,
            ComputerError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ComputerError::Unreachable(..) => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        plain(code, format!("{e:#}"))
    })?;
    let list = node.list_ports().await
        .map_err(|e| plain(StatusCode::BAD_GATEWAY, format!("node work failed: {e}")))?;
    PortsResponse::try_from(list)
        .map(Json)
        .map_err(|message| plain(StatusCode::BAD_GATEWAY, message.into()))
}
