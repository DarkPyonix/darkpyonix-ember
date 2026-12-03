//! Persistent terminal sessions of a computer, relayed through the server (FR-P3, FR-P6).
//!
//! The editor holds a server session and a computer entry, not a node credential. These routes
//! carry each request to the computer's node as terminal work (SPEC `FR-X9b`) through
//! [`Computers::work`]: over the server's transport for a registered computer (the node admits
//! the server by its peer id, FR-X9h), in memory for the local computer (FR-D1). The node has no
//! terminal HTTP route. The server owns no terminal state: the sessions are the node's core
//! keepers (FR-P9), so a server restart or a dropped client connection never ends one.
//! **[provisional]**
//!
//! | Method | Path | Work |
//! | ------ | ---- | ---- |
//! | GET    | `/api/computers/{id}/terms?project=&origin=&running=&session=` | `TermList` |
//! | POST   | `/api/computers/{id}/terms` | `TermCreate` (201 created, 200 key matched) |
//! | GET    | `/api/computers/{id}/terms/{tid}` | `TermGet` |
//! | GET    | `/api/computers/{id}/terms/{tid}/snapshot` | `TermSnapshotGet` |
//! | POST   | `/api/computers/{id}/terms/{tid}/control` | `TermControl` (204) |
//! | POST   | `/api/computers/{id}/terms/{tid}/kill` | `TermKill` (204) |
//! | DELETE | `/api/computers/{id}/terms/{tid}` | `TermRemove` (204) |
//! | GET (WS) | `/api/computers/{id}/terms/{tid}/attach` | `TermAttach` |
//!
//! Bodies and events are [`body`]'s JSON. A refusal keeps its meaning as a status with an
//! [`ErrorBody`]: `not_found` 404, `conflict` 409 (a create at the running-session cap, the
//! removal of a running session, a refused control), `bad_request` 400, `forbidden_path` 403.
//! An unreachable node is 502; an unknown computer is 404.
//!
//! Attach: the client sends a `TermHello` as its first text frame, then `TermInput`s. The
//! server sends the attach work with that hello and answers with the node's events as
//! `TermEvent`s, the first one `attached`. If the node does not attach or is unreachable, the
//! client gets one `error` event and the socket closes. When either side ends, the other is
//! detached; the session keeps running.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ember_network::node_proto::{ErrorBody, ErrorCode};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::RefusalCode;
use futures::{SinkExt, StreamExt};
use serde_json::json;

pub mod body;

use self::body::*;
use super::{ComputerError, Computers};

pub fn router(computers: Arc<Computers>) -> Router {
    Router::new()
        .route("/api/computers/{id}/terms", get(list).post(create))
        .route("/api/computers/{id}/terms/{tid}", get(one).delete(remove))
        .route("/api/computers/{id}/terms/{tid}/snapshot", get(snapshot))
        .route("/api/computers/{id}/terms/{tid}/control", post(control))
        .route("/api/computers/{id}/terms/{tid}/kill", post(kill))
        .route("/api/computers/{id}/terms/{tid}/attach", get(attach))
        .with_state(computers)
}

type S = State<Arc<Computers>>;

/// An error answered as `{ "error": .. }`, or as the [`ErrorBody`] of a refusal.
struct Failure(Response);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        self.0
    }
}

fn plain(code: StatusCode, msg: String) -> Failure {
    Failure((code, Json(json!({ "error": msg }))).into_response())
}

impl From<ComputerError> for Failure {
    fn from(e: ComputerError) -> Self {
        let code = match &e {
            ComputerError::NotFound(_) | ComputerError::SessionNotFound(_) => StatusCode::NOT_FOUND,
            ComputerError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ComputerError::Unreachable(..) => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        plain(code, format!("{e:#}"))
    }
}

impl From<WorkError> for Failure {
    fn from(e: WorkError) -> Self {
        let WorkError::Refused { code, message, .. } = e else {
            return plain(StatusCode::BAD_GATEWAY, format!("node unreachable: {e}"));
        };
        let (status, code) = match code {
            RefusalCode::NotFound => (StatusCode::NOT_FOUND, ErrorCode::NotFound),
            RefusalCode::Conflict => (StatusCode::CONFLICT, ErrorCode::Conflict),
            RefusalCode::ForbiddenPath => (StatusCode::FORBIDDEN, ErrorCode::ForbiddenPath),
            RefusalCode::BadRequest | RefusalCode::WrongInput | RefusalCode::BadFrame => {
                (StatusCode::BAD_REQUEST, ErrorCode::BadRequest)
            }
            RefusalCode::Timeout => (StatusCode::GATEWAY_TIMEOUT, ErrorCode::Timeout),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal),
        };
        Failure((status, Json(ErrorBody { code, error: message, actual_sha256: None, errno: None })).into_response())
    }
}

type R<T> = Result<T, Failure>;

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
fn node(c: &Computers, id: &str) -> R<WorkClient> {
    Ok(c.work(id)?)
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn list(State(c): S, Path(id): Path<String>, Query(q): Query<TermListQuery>) -> R<Json<Vec<TermInfo>>> {
    let terms = node(&c, &id)?.term_list(q.into()).await?;
    Ok(Json(terms.into_iter().map(TermInfo::from).collect()))
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn create(State(c): S, Path(id): Path<String>, Json(r): Json<TermCreateRequest>) -> R<Response> {
    let res = TermCreateResponse::from(node(&c, &id)?.term_create(r.into()).await?);
    let status = if res.created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(res)).into_response())
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn one(State(c): S, Path((id, tid)): Path<(String, String)>) -> R<Json<TermInfo>> {
    Ok(Json(node(&c, &id)?.term_get(tid).await?.into()))
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn snapshot(State(c): S, Path((id, tid)): Path<(String, String)>) -> R<Json<TermSnapshot>> {
    Ok(Json(node(&c, &id)?.term_snapshot(tid).await?.into()))
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn control(
    State(c): S,
    Path((id, tid)): Path<(String, String)>,
    Json(r): Json<TermControlRequest>,
) -> R<StatusCode> {
    node(&c, &id)?.term_control(tid, r.client, r.take).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn kill(
    State(c): S,
    Path((id, tid)): Path<(String, String)>,
    body: Option<Json<TermKillRequest>>,
) -> R<StatusCode> {
    node(&c, &id)?.term_kill(tid, body.and_then(|b| b.0.signal)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn remove(State(c): S, Path((id, tid)): Path<(String, String)>) -> R<StatusCode> {
    node(&c, &id)?.term_remove(tid).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn attach(
    State(c): S,
    Path((id, tid)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> R<impl IntoResponse> {
    // Refuse a cross-site browser page before anything reaches the node (FR-P3).
    crate::api::origin::check_origin(&headers).map_err(|c| plain(c, "origin not allowed".into()))?;
    // Resolve the computer before upgrading, so an unknown one is a plain 404.
    let node = node(&c, &id)?;
    Ok(ws.on_upgrade(move |socket| relay(socket, node, tid)))
}

fn event(ev: &TermEvent) -> Message {
    Message::Text(serde_json::to_string(ev).expect("serialisable").into())
}

async fn relay(socket: WebSocket, node: WorkClient, tid: String) {
    let (mut out, mut inp) = socket.split();
    // The client's first frame is its hello.
    let hello = loop {
        match inp.next().await {
            Some(Ok(Message::Text(t))) => match serde_json::from_str::<TermHello>(t.as_str()) {
                Ok(h) => break h,
                Err(e) => {
                    let _ = out.send(event(&TermEvent::Error { message: format!("bad hello: {e}") })).await;
                    return;
                }
            },
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return,
        }
    };
    let attachment = match node.term_attach(hello.work(tid)).await {
        Ok(attachment) => attachment,
        Err(e) => {
            let message = match e {
                WorkError::NotStarted(message) | WorkError::Refused { message, .. } => message,
                other => format!("node unreachable: {other}"),
            };
            let _ = out.send(event(&TermEvent::Error { message })).await;
            let _ = out.close().await;
            return;
        }
    };
    let (attached, sender, mut events) = attachment.into_split();
    if out.send(event(&TermEvent::from(attached))).await.is_err() {
        let _ = sender.detach().await;
        return;
    }
    let up = async {
        while let Some(Ok(msg)) = inp.next().await {
            match msg {
                Message::Text(t) => match serde_json::from_str::<TermInput>(t.as_str()).map(TermInput::work) {
                    Ok(Some(input)) => {
                        if sender.send(input).await.is_err() {
                            return;
                        }
                    }
                    // Detach.
                    Ok(None) => break,
                    // Unparseable input is dropped, as the node would.
                    Err(_) => {}
                },
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = sender.detach().await;
    };
    let down = async {
        loop {
            match events.recv().await {
                Ok(Some(kind)) => {
                    let ev = TermEvent::from(kind);
                    let last = matches!(ev, TermEvent::Exit { .. } | TermEvent::Error { .. });
                    if out.send(event(&ev)).await.is_err() || last {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = out.send(event(&TermEvent::Error { message: format!("node link lost: {e}") })).await;
                    break;
                }
            }
        }
        let _ = out.close().await;
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
}
