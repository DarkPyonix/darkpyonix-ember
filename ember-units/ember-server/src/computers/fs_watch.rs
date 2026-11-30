//! File watching of a computer, relayed from its node (SPEC `FR-W4d`, #460, `FR-X9j`).
//!
//! `GET /api/computers/{id}/fs/watch` is a WebSocket of JSON text frames:
//!
//! | Direction | Frame |
//! | --------- | ----- |
//! | client | `{"op":"watch","id":n,"path":"/abs","recursive":true}` |
//! | client | `{"op":"unwatch","id":n}` |
//! | server | `{"op":"watching","id":n,"path":"/canonical"}` |
//! | server | `{"op":"unwatched","id":n}` |
//! | server | `{"op":"error","id":n,"code":"...","message":"..."}` |
//! | server | `{"op":"change","id":n,"events":[{"kind":"created","path":"..."}]}` |
//! | server | `{"op":"overflow","id":n}`: events were lost, read the tree again |
//!
//! Each `watch` opens one `FsWatch` work stream on the computer's node (the local computer's
//! in-process node, `Computers::relay_work`, #455), and its `unwatch` cancels that stream. The
//! node checks every path against its roots and deny list, coalesces and bounds the events, and
//! caps the watches of the whole computer; this relay answers `duplicate_id`, `unknown_watch` and
//! its own per-socket cap ([`MAX_WATCHES_PER_SOCKET`]), and maps the node's refusals to the codes
//! `bad_request`, `forbidden_path`, `not_found`, `too_many_watches` and `watch_failed`.
//!
//! Gates, the same as the other fs relay routes: the route is in the main router, so the local
//! listener's `auth::protect` (Host, Origin, server token) wraps it and the guest door does not
//! serve it; on the transport only a `full` device passes (`computers/*/fs` is in no narrow
//! scope, `devices::scope`). The `Origin` check of the terminal relay runs before the upgrade.
//!
//! The node's description is asked before the upgrade, so an unknown computer is 404 and an
//! unreachable node 502. A binary frame from the client closes the socket with 1003. A client
//! message larger than [`MAX_CLIENT_MESSAGE`] is refused by the socket. At most [`MAX_SOCKETS`]
//! watch sockets are relayed at once (503 beyond). When the client goes (a revoked device's
//! stream is closed by the transport within one heartbeat, `FR-N3`), every watch stream of the
//! socket is cancelled and the node drops those watches.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::client::{FsWatchStream, WorkClient, WorkError};
use ember_network::work::{fs_watch_event, FsChangeKind, FsWatch, RefusalCode};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};

use super::{ComputerError, Computers};

/// Watch sockets relayed at once by this server.
pub const MAX_SOCKETS: usize = 64;
/// Watches one socket may hold.
pub const MAX_WATCHES_PER_SOCKET: usize = 64;
/// Largest message a client may send on the watch socket.
pub const MAX_CLIENT_MESSAGE: usize = 64 * 1024;
/// How long reaching the node may take before the upgrade.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the closing handshake may take once the socket ends.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// What a client sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WatchRequest {
    Watch {
        id: u64,
        path: PathBuf,
        #[serde(default)]
        recursive: bool,
    },
    Unwatch {
        id: u64,
    },
}

/// What the relay sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WatchReply {
    Watching { id: u64, path: PathBuf },
    Unwatched { id: u64 },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        code: String,
        message: String,
    },
    Change { id: u64, events: Vec<WatchEvent> },
    Overflow { id: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Created,
    Changed,
    Removed,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchEvent {
    pub kind: ChangeKind,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<PathBuf>,
}

#[derive(Clone)]
struct Relay {
    computers: Arc<Computers>,
    permits: Arc<Semaphore>,
    per_socket: usize,
}

pub fn router(computers: Arc<Computers>) -> Router {
    router_with(computers, MAX_SOCKETS, MAX_WATCHES_PER_SOCKET)
}

pub fn router_with(computers: Arc<Computers>, max_sockets: usize, per_socket: usize) -> Router {
    Router::new().route("/api/computers/{id}/fs/watch", get(watch)).with_state(Relay {
        computers,
        permits: Arc::new(Semaphore::new(max_sockets.max(1))),
        per_socket: per_socket.max(1),
    })
}

fn plain(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

fn computer_error(e: ComputerError) -> Response {
    let code = match &e {
        ComputerError::NotFound(_) | ComputerError::SessionNotFound(_) => StatusCode::NOT_FOUND,
        ComputerError::BadRequest(_) => StatusCode::BAD_REQUEST,
        ComputerError::Unreachable(..) => StatusCode::BAD_GATEWAY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    plain(code, format!("{e:#}"))
}

async fn watch(State(r): State<Relay>, Path(id): Path<String>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if let Err(code) = crate::api::origin::check_origin(&headers) {
        return plain(code, "origin not allowed".into());
    }
    let work = match r.computers.relay_work(&id) {
        Ok(w) => w,
        Err(e) => return computer_error(e),
    };
    let Ok(permit) = r.permits.clone().try_acquire_owned() else {
        return plain(StatusCode::SERVICE_UNAVAILABLE, "too many file watch sockets".into());
    };
    match tokio::time::timeout(OPEN_TIMEOUT, work.describe()).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return plain(StatusCode::BAD_GATEWAY, format!("node unreachable: {e}")),
        Err(_) => return plain(StatusCode::GATEWAY_TIMEOUT, "node did not answer in time".into()),
    }
    let per_socket = r.per_socket;
    ws.max_message_size(MAX_CLIENT_MESSAGE).on_upgrade(move |socket| session(socket, work, per_socket, permit))
}

fn error(id: Option<u64>, code: &str, message: impl Into<String>) -> WatchReply {
    WatchReply::Error { id, code: code.into(), message: message.into() }
}

/// The client's error code for a watch the node did not start.
fn refusal_code(e: &WorkError) -> &'static str {
    match e.code() {
        Some(RefusalCode::BadRequest) => "bad_request",
        Some(RefusalCode::ForbiddenPath) => "forbidden_path",
        Some(RefusalCode::NotFound) => "not_found",
        Some(RefusalCode::Conflict) => "too_many_watches",
        _ => "watch_failed",
    }
}

fn change_kind(kind: FsChangeKind) -> ChangeKind {
    match kind {
        FsChangeKind::Created => ChangeKind::Created,
        FsChangeKind::Removed => ChangeKind::Removed,
        FsChangeKind::Renamed => ChangeKind::Renamed,
        FsChangeKind::Changed | FsChangeKind::Unspecified => ChangeKind::Changed,
    }
}

/// What a watch task tells the socket. `generation` tells a watch from an earlier one with the
/// same id.
enum Up {
    Reply { id: u64, generation: u64, reply: WatchReply },
    Ended { id: u64, generation: u64 },
}

/// One client watch: its generation and the handle that cancels its work stream (dropping it
/// cancels too).
struct Held {
    generation: u64,
    cancel: oneshot::Sender<()>,
}

async fn session(socket: WebSocket, work: WorkClient, per_socket: usize, _permit: OwnedSemaphorePermit) {
    let (mut client_tx, mut client_rx) = socket.split();
    let (up_tx, mut up_rx) = mpsc::channel::<Up>(64);
    let mut held: HashMap<u64, Held> = HashMap::new();
    let mut generation = 0u64;
    let mut close: Option<CloseFrame> = None;
    loop {
        tokio::select! {
            msg = client_rx.next() => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Binary(_))) => {
                        close = Some(CloseFrame { code: 1003, reason: "the file watch socket takes text frames".into() });
                        break;
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => continue,
                };
                let answer = match serde_json::from_str::<WatchRequest>(text.as_str()) {
                    Err(e) => Some(error(None, "bad_request", format!("bad frame: {e}"))),
                    Ok(WatchRequest::Watch { id, path, recursive }) => {
                        if held.contains_key(&id) {
                            Some(error(Some(id), "duplicate_id", format!("watch {id} exists")))
                        } else if held.len() >= per_socket {
                            Some(error(Some(id), "too_many_watches", format!("at most {per_socket} watches per socket")))
                        } else {
                            generation += 1;
                            let (cancel, cancelled) = oneshot::channel();
                            held.insert(id, Held { generation, cancel });
                            let request = FsWatch { path: path.to_string_lossy().into_owned(), recursive };
                            tokio::spawn(run_watch(work.clone(), id, generation, request, up_tx.clone(), cancelled));
                            None
                        }
                    }
                    Ok(WatchRequest::Unwatch { id }) => match held.remove(&id) {
                        None => Some(error(Some(id), "unknown_watch", format!("no watch {id}"))),
                        Some(h) => {
                            let _ = h.cancel.send(());
                            Some(WatchReply::Unwatched { id })
                        }
                    },
                };
                if let Some(answer) = answer {
                    if !send(&mut client_tx, &answer).await {
                        break;
                    }
                }
            }
            Some(up) = up_rx.recv() => match up {
                Up::Reply { id, generation, reply } => {
                    // A reply of a watch already unwatched (or replaced) is not shown.
                    if held.get(&id).is_some_and(|h| h.generation == generation) && !send(&mut client_tx, &reply).await {
                        break;
                    }
                }
                Up::Ended { id, generation } => {
                    if held.get(&id).is_some_and(|h| h.generation == generation) {
                        held.remove(&id);
                    }
                }
            },
        }
    }
    // Dropping the handles cancels every watch stream of this socket.
    drop(held);
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, client_tx.send(Message::Close(close))).await;
}

async fn send<S>(tx: &mut S, reply: &WatchReply) -> bool
where
    S: futures::Sink<Message> + Unpin,
{
    let text = serde_json::to_string(reply).expect("serialisable");
    tx.send(Message::Text(text.into())).await.is_ok()
}

/// One client watch on the node: its start (or refusal), then its events, until it is cancelled
/// or the node ends it.
async fn run_watch(
    work: WorkClient,
    id: u64,
    generation: u64,
    request: FsWatch,
    up: mpsc::Sender<Up>,
    mut cancelled: oneshot::Receiver<()>,
) {
    let reply = |reply| Up::Reply { id, generation, reply };
    let opened = tokio::select! {
        r = work.fs_watch(request) => Some(r),
        _ = &mut cancelled => None,
    };
    match opened {
        None => {}
        Some(Err(e)) => {
            let _ = up.send(reply(error(Some(id), refusal_code(&e), e.to_string()))).await;
        }
        Some(Ok(stream)) => {
            let path = PathBuf::from(stream.root());
            if up.send(reply(WatchReply::Watching { id, path })).await.is_ok() {
                follow(id, stream, &up, &mut cancelled, reply).await;
            }
        }
    }
    let _ = up.send(Up::Ended { id, generation }).await;
}

async fn follow(
    id: u64,
    mut stream: FsWatchStream,
    up: &mpsc::Sender<Up>,
    cancelled: &mut oneshot::Receiver<()>,
    reply: impl Fn(WatchReply) -> Up,
) {
    loop {
        let next = tokio::select! {
            next = stream.next() => next,
            // Cancelled, or the socket is gone.
            _ = &mut *cancelled => {
                let _ = stream.cancel().await;
                return;
            }
        };
        let out = match next {
            Ok(Some(fs_watch_event::Kind::Changes(changes))) => WatchReply::Change {
                id,
                events: changes
                    .events
                    .into_iter()
                    .map(|c| WatchEvent { kind: change_kind(c.kind()), path: c.path.into(), to: c.to.map(PathBuf::from) })
                    .collect(),
            },
            Ok(Some(fs_watch_event::Kind::Overflow(_))) => WatchReply::Overflow { id },
            Ok(Some(fs_watch_event::Kind::Watching(_))) => continue,
            Ok(None) => error(Some(id), "watch_failed", "the node ended the watch"),
            Err(e) => error(Some(id), "watch_failed", e.to_string()),
        };
        let last = matches!(out, WatchReply::Error { .. });
        if up.send(reply(out)).await.is_err() || last {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_w4d_wire_frames() {
        let r: WatchRequest = serde_json::from_str(r#"{"op":"watch","id":3,"path":"/r","recursive":true}"#).unwrap();
        assert_eq!(r, WatchRequest::Watch { id: 3, path: "/r".into(), recursive: true });
        let r: WatchRequest = serde_json::from_str(r#"{"op":"unwatch","id":3}"#).unwrap();
        assert_eq!(r, WatchRequest::Unwatch { id: 3 });
        let c = WatchReply::Change {
            id: 3,
            events: vec![WatchEvent { kind: ChangeKind::Renamed, path: "/r/a".into(), to: Some("/r/b".into()) }],
        };
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({"op":"change","id":3,"events":[{"kind":"renamed","path":"/r/a","to":"/r/b"}]})
        );
        assert_eq!(serde_json::to_value(WatchReply::Overflow { id: 3 }).unwrap(), serde_json::json!({"op":"overflow","id":3}));
    }
}
