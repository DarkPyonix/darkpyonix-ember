//! File transfer to a computer, carried out as transfer work on its node's receiver (SPEC
//! `FR-F14`, `FR-X9d`, `FR-F6`, #773).
//!
//! | Method | Path | Work kind |
//! | ------ | ---- | --------- |
//! | GET    | `/api/computers/{id}/transfers` | `TransferState` |
//! | POST   | `/api/computers/{id}/transfers/offers` | `TransferOffer` (the server sets `owner`), 201 |
//! | POST   | `/api/computers/{id}/transfers/offers/{oid}/{accept,decline}` | `TransferAnswer` |
//! | POST   | `/api/computers/{id}/transfers/{tid}/chunks` | `TransferWrite` |
//! | GET    | `/api/computers/{id}/transfers/{tid}/resume-offset/{file}` | `TransferResumeOffset` |
//! | POST   | `/api/computers/{id}/transfers/{tid}/{complete,pause,resume,cancel}` | `TransferControl` |
//! | GET    | `/api/computers/{id}/transfers/history` | `TransferState` (its history) |
//! | DELETE | `/api/computers/{id}/transfers/history` | `TransferHistoryClear` |
//!
//! The routes sit beside the other `/api/computers/{id}/...` relays (D42: one authenticated door,
//! the client never holds a node credential) and not on `/api/transfers` with a target field,
//! because each receiver keeps its own offers, transfers and history: the client reads one
//! receiver's snapshot under one prefix, and the server's own receiver stays as it is.
//!
//! The bodies are the server's own `/api/transfers*` ones, so `ember-client` streams to either
//! receiver the same way. A chunk is held in memory only while it is sent; nothing is written on
//! this server's disk (`FR-F6`). The chunk's SHA-256 the client sends covers the client's leg:
//! it is checked here, and the work wire carries no per-chunk hash (`FR-X9d`). A refusal of the
//! node is answered with `{code, error}` and the status of `FR-X9d` (404, 410, 400, 403, 413, 409,
//! 507, 500); a node that does not answer is 502. Every computer is reached over the encrypted
//! transport (FR-X9h). The server's own computer is 400 (its receiver is `/api/transfers`), an
//! unknown computer 404.
//!
//! Every caller of this router is the owner (the owner API, `INTENT.md` D37), and every
//! registered computer is one the owner enrolled, so a relayed offer is marked `owner: true` and
//! the node accepts it in its default mode (`FR-F15`). In ask mode every offer waits. The
//! owner can answer through the same authenticated relay.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::{self as wire, transfer_offered, RefusalCode};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{Computers, LOCAL};

/// Largest request body: a 256 KiB chunk as base64 is about 350 KiB.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// Per-call deadline toward the node.
const DEADLINE: Duration = Duration::from_secs(60);

pub fn router(computers: Arc<Computers>) -> Router {
    Router::new()
        .route("/api/computers/{id}/transfers", get(snapshot))
        .route("/api/computers/{id}/transfers/offers", post(offer))
        .route("/api/computers/{id}/transfers/offers/{oid}/accept", post(accept))
        .route("/api/computers/{id}/transfers/offers/{oid}/decline", post(decline))
        .route("/api/computers/{id}/transfers/history", get(history).delete(clear_history))
        .route("/api/computers/{id}/transfers/{tid}/chunks", post(chunk))
        .route("/api/computers/{id}/transfers/{tid}/resume-offset/{file}", get(resume_offset))
        .route("/api/computers/{id}/transfers/{tid}/{op}", post(control))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(computers)
}

fn plain(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// An error in the body the node's receiver gave: its code and its words.
fn coded(status: StatusCode, code: &str, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "code": code, "error": msg.into() }))).into_response()
}

/// The work client of a computer that may receive files, or the refusal.
#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
fn target(c: &Computers, id: &str) -> Result<WorkClient, Response> {
    if id == LOCAL {
        return Err(plain(StatusCode::BAD_REQUEST, "the server's own computer receives on /api/transfers"));
    }
    let computer = match c.registry().get(id) {
        Ok(Some(computer)) => computer,
        Ok(None) => return Err(plain(StatusCode::NOT_FOUND, format!("unknown computer: {id}"))),
        Err(e) => return Err(plain(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))),
    };
    if computer.peer.is_none() {
        // A stored identity that failed revalidation (FR-N6): nothing can reach it.
        return Err(plain(StatusCode::BAD_GATEWAY, format!("computer {} has no valid peer id", computer.name)));
    }
    c.work(id).map_err(|e| plain(StatusCode::BAD_GATEWAY, format!("{e:#}")))
}

/// A transfer id as the node makes them (`tr-` and hex); anything else never reaches a node.
#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
fn check_tid(tid: &str) -> Result<(), Response> {
    if !tid.is_empty() && tid.len() <= 64 && tid.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        Ok(())
    } else {
        Err(plain(StatusCode::BAD_REQUEST, "bad transfer id"))
    }
}

/// The answer to a failed unit of transfer work.
fn work_error(e: WorkError) -> Response {
    let WorkError::Refused { code, message, .. } = e else {
        return plain(StatusCode::BAD_GATEWAY, format!("node unreachable: {e}"));
    };
    let (status, code) = match code {
        RefusalCode::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        RefusalCode::TransferExpired => (StatusCode::GONE, "expired"),
        RefusalCode::BadRequest | RefusalCode::WrongInput | RefusalCode::BadFrame => (StatusCode::BAD_REQUEST, "bad_request"),
        RefusalCode::ReceiveOff => (StatusCode::FORBIDDEN, "forbidden"),
        RefusalCode::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        RefusalCode::Conflict => (StatusCode::CONFLICT, "conflict"),
        RefusalCode::NoSpace => (StatusCode::INSUFFICIENT_STORAGE, "no_space"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    coded(status, code, message)
}

/// Carries out one unit of transfer work on computer `id` and answers `status` with the JSON
/// `answer` makes of its result.
async fn relay<T, F, Fut, A>(c: &Computers, id: &str, status: StatusCode, call: F, answer: A) -> Response
where
    F: FnOnce(WorkClient) -> Fut,
    Fut: Future<Output = Result<T, WorkError>>,
    A: FnOnce(T) -> Result<Value, WorkError>,
{
    let node = match target(c, id) {
        Ok(node) => node,
        Err(r) => return r,
    };
    match tokio::time::timeout(DEADLINE, call(node)).await {
        Ok(Ok(value)) => match answer(value) {
            Ok(body) => (status, Json(body)).into_response(),
            Err(e) => work_error(e),
        },
        Ok(Err(e)) => work_error(e),
        Err(_) => plain(StatusCode::BAD_GATEWAY, format!("node unreachable: no answer within {}s", DEADLINE.as_secs())),
    }
}

async fn snapshot(State(c): State<Arc<Computers>>, Path(id): Path<String>) -> Response {
    relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_state().await }, state_json).await
}

async fn history(State(c): State<Arc<Computers>>, Path(id): Path<String>) -> Response {
    let history = |state: wire::TransferState| -> Result<Value, WorkError> {
        Ok(Value::Array(state.history.into_iter().map(record_json).collect::<Result<_, _>>()?))
    };
    relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_state().await }, history).await
}

async fn clear_history(State(c): State<Arc<Computers>>, Path(id): Path<String>) -> Response {
    let cleared = |()| -> Result<Value, WorkError> { Ok(json!({ "cleared": true })) };
    relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_clear_history().await }, cleared).await
}

/// The offer body the client sends. Neither `owner` nor a peer id is read from it: only the
/// server says who started the offer (`FR-F9`, `FR-F15`).
#[derive(Deserialize)]
struct OfferBody {
    from: String,
    files: Vec<OfferFile>,
}

#[derive(Deserialize)]
struct OfferFile {
    name: String,
    size: u64,
    #[serde(default)]
    sha256: Option<String>,
}

async fn offer(
    State(c): State<Arc<Computers>>,
    Path(id): Path<String>,
    caller: axum::http::Extensions,
    Json(v): Json<Value>,
) -> Response {
    let body: OfferBody = match serde_json::from_value(v) {
        Ok(body) => body,
        Err(e) => return plain(StatusCode::BAD_REQUEST, format!("an offer needs from and files: {e}")),
    };
    let offer = wire::TransferOffer {
        from: body.from,
        peer_id: crate::devices::scope::connected_peer(&caller).map(|p| p.to_string()),
        files: body.files.into_iter().map(|f| wire::TransferFile { name: f.name, size: f.size, sha256: f.sha256 }).collect(),
        owner: true,
    };
    relay(&c, &id, StatusCode::CREATED, |node| async move { node.transfer_offer(offer).await }, offered_json).await
}

async fn accept(State(c): State<Arc<Computers>>, Path((id, oid)): Path<(String, String)>) -> Response {
    if let Err(r) = check_tid(&oid) {
        return r;
    }
    relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_accept(oid).await }, row_json).await
}

async fn decline(State(c): State<Arc<Computers>>, Path((id, oid)): Path<(String, String)>) -> Response {
    if let Err(r) = check_tid(&oid) {
        return r;
    }
    relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_decline(oid).await }, record_json).await
}

/// The chunk body the client sends (`/api/transfers/{id}/chunks`).
#[derive(Deserialize)]
struct ChunkBody {
    #[serde(default)]
    file: u32,
    offset: u64,
    data_base64: String,
    /// The chunk's SHA-256 (hex), checked here (`FR-X9d`).
    #[serde(default)]
    sha256: Option<String>,
}

async fn chunk(State(c): State<Arc<Computers>>, Path((id, tid)): Path<(String, String)>, Json(v): Json<Value>) -> Response {
    use base64::Engine;
    if let Err(r) = check_tid(&tid) {
        return r;
    }
    let body: ChunkBody = match serde_json::from_value(v) {
        Ok(body) => body,
        Err(e) => return coded(StatusCode::BAD_REQUEST, "bad_request", format!("bad chunk body: {e}")),
    };
    let data = match base64::engine::general_purpose::STANDARD.decode(body.data_base64.trim()) {
        Ok(data) => data,
        Err(e) => return coded(StatusCode::BAD_REQUEST, "bad_request", format!("invalid base64 chunk: {e}")),
    };
    if let Some(want) = body.sha256.as_deref() {
        let got = format!("{:x}", Sha256::digest(&data));
        if !got.eq_ignore_ascii_case(want) {
            let msg = format!(
                "SHA-256 mismatch for the chunk of file {} at offset {}: expected {}, got {got}",
                body.file,
                body.offset,
                want.to_ascii_lowercase()
            );
            return coded(StatusCode::BAD_REQUEST, "bad_request", msg);
        }
    }
    let (file, offset) = (body.file, body.offset);
    relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_write(tid, file, offset, &data).await }, row_json).await
}

async fn resume_offset(State(c): State<Arc<Computers>>, Path((id, tid, file)): Path<(String, String, u32)>) -> Response {
    if let Err(r) = check_tid(&tid) {
        return r;
    }
    let node = match target(&c, &id) {
        Ok(node) => node,
        Err(r) => return r,
    };
    match tokio::time::timeout(DEADLINE, node.transfer_resume_offset(tid.clone(), file)).await {
        Ok(Ok(offset)) => Json(json!({ "id": tid, "file": file, "offset": offset })).into_response(),
        Ok(Err(e)) => work_error(e),
        Err(_) => plain(StatusCode::BAD_GATEWAY, format!("node unreachable: no answer within {}s", DEADLINE.as_secs())),
    }
}

async fn control(State(c): State<Arc<Computers>>, Path((id, tid, op)): Path<(String, String, String)>) -> Response {
    if !matches!(op.as_str(), "complete" | "pause" | "resume" | "cancel") {
        return plain(StatusCode::NOT_FOUND, format!("no such transfer operation: {op}"));
    }
    if let Err(r) = check_tid(&tid) {
        return r;
    }
    match op.as_str() {
        "complete" => {
            let stored = |files: Vec<wire::TransferStored>| -> Result<Value, WorkError> {
                Ok(json!({ "stored": files.into_iter().map(stored_json).collect::<Vec<_>>() }))
            };
            relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_complete(tid).await }, stored).await
        }
        "pause" => relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_pause(tid).await }, row_json).await,
        "resume" => relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_resume(tid).await }, row_json).await,
        _ => relay(&c, &id, StatusCode::OK, |node| async move { node.transfer_cancel(tid).await }, record_json).await,
    }
}

// ---------------------------------------------------------------------------------------------
// The work's answers as the JSON of `/api/transfers*`

fn unknown(what: &str, value: i32) -> WorkError {
    WorkError::Protocol(format!("an unknown {what} {value}"))
}

fn status_name(value: i32) -> Result<&'static str, WorkError> {
    Ok(match wire::TransferStatus::try_from(value) {
        Ok(wire::TransferStatus::Queued) => "queued",
        Ok(wire::TransferStatus::Sending) => "sending",
        Ok(wire::TransferStatus::Paused) => "paused",
        Ok(wire::TransferStatus::Done) => "done",
        Ok(wire::TransferStatus::Failed) => "failed",
        Ok(wire::TransferStatus::Cancelled) => "cancelled",
        _ => return Err(unknown("transfer state", value)),
    })
}

fn direction_name(value: i32) -> Result<&'static str, WorkError> {
    Ok(match wire::TransferDirection::try_from(value) {
        Ok(wire::TransferDirection::Send) => "send",
        Ok(wire::TransferDirection::Receive) => "receive",
        _ => return Err(unknown("transfer direction", value)),
    })
}

fn result_name(value: i32) -> Result<&'static str, WorkError> {
    Ok(match wire::TransferResult::try_from(value) {
        Ok(wire::TransferResult::Done) => "done",
        Ok(wire::TransferResult::Failed) => "failed",
        Ok(wire::TransferResult::Declined) => "declined",
        Ok(wire::TransferResult::Expired) => "expired",
        Ok(wire::TransferResult::Cancelled) => "cancelled",
        _ => return Err(unknown("transfer result", value)),
    })
}

fn mode_name(value: i32) -> Result<&'static str, WorkError> {
    Ok(match wire::TransferReceiveMode::try_from(value) {
        Ok(wire::TransferReceiveMode::Owner) => "owner",
        Ok(wire::TransferReceiveMode::Ask) => "ask",
        Ok(wire::TransferReceiveMode::Off) => "off",
        _ => return Err(unknown("receive mode", value)),
    })
}

fn file_json(f: wire::TransferFile) -> Value {
    json!({ "name": f.name, "size": f.size, "sha256": f.sha256 })
}

fn row_json(t: wire::TransferRow) -> Result<Value, WorkError> {
    Ok(json!({
        "id": t.id,
        "name": t.name,
        "device": t.device,
        "direction": direction_name(t.direction)?,
        "total": t.total,
        "done": t.done,
        "bytes_per_sec": t.bytes_per_sec,
        "state": status_name(t.state)?,
        "files": t.files.into_iter().map(file_json).collect::<Vec<_>>(),
    }))
}

fn pending_json(p: wire::TransferPending) -> Value {
    json!({
        "id": p.id,
        "from": p.from,
        "peer_id": p.peer_id,
        "files": p.files.into_iter().map(file_json).collect::<Vec<_>>(),
        "cleaned_names": p.cleaned_names,
        "total": p.total,
        "created_at": p.created_at,
        "owner": p.owner,
    })
}

fn stored_json(s: wire::TransferStored) -> Value {
    json!({ "name": s.name, "path": s.path, "size": s.size, "sha256": s.sha256, "from": s.from })
}

fn record_json(h: wire::TransferRecord) -> Result<Value, WorkError> {
    Ok(json!({
        "id": h.id,
        "name": h.name,
        "device": h.device,
        "direction": direction_name(h.direction)?,
        "size": h.size,
        "result": result_name(h.result)?,
        "timestamp_ms": h.timestamp_ms,
    }))
}

fn offered_json(kind: transfer_offered::Kind) -> Result<Value, WorkError> {
    Ok(match kind {
        transfer_offered::Kind::Accepted(t) => {
            let id = t.id.clone();
            json!({ "status": "accepted", "id": id, "transfer": row_json(t)? })
        }
        transfer_offered::Kind::Offered(p) => {
            let id = p.id.clone();
            json!({ "status": "offered", "id": id, "offer": pending_json(p) })
        }
    })
}

fn state_json(s: wire::TransferState) -> Result<Value, WorkError> {
    Ok(json!({
        "ready": true,
        "devices": [],
        "transfers": s.transfers.into_iter().map(row_json).collect::<Result<Vec<_>, _>>()?,
        "pending_offers": s.pending_offers.into_iter().map(pending_json).collect::<Vec<_>>(),
        "received": s.received.into_iter().map(stored_json).collect::<Vec<_>>(),
        "history": s.history.into_iter().map(record_json).collect::<Result<Vec<_>, _>>()?,
        "settings": {
            "receive_mode": mode_name(s.receive_mode)?,
            "auto_accept_peers": [],
            "max_bytes": s.max_bytes,
            "received_dir": s.received_dir,
        },
    }))
}
