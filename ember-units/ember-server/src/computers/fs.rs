//! File operations of a computer, carried out as file work on its node (FR-W4, FR-L7, #456,
//! FR-X9j).
//!
//! | Method | Path | Work kind |
//! | ------ | ---- | --------- |
//! | POST   | `/api/computers/{id}/fs/stat`     | `FsStat` |
//! | POST   | `/api/computers/{id}/fs/lstat`    | `FsLstat` |
//! | POST   | `/api/computers/{id}/fs/read`     | `FsRead` |
//! | POST   | `/api/computers/{id}/fs/list`     | `FsList` |
//! | POST   | `/api/computers/{id}/fs/readlink` | `FsReadlink` |
//! | POST   | `/api/computers/{id}/fs/glob`     | `FsGlob` |
//! | POST   | `/api/computers/{id}/fs/grep`     | `FsGrep` |
//! | POST   | `/api/computers/{id}/fs/write`    | `FsWrite` (412 on a failed `expect`) |
//! | POST   | `/api/computers/{id}/fs/pwrite`   | `FsPwrite` |
//! | POST   | `/api/computers/{id}/fs/setattr`  | `FsSetattr` |
//! | POST   | `/api/computers/{id}/fs/mkdir`    | `FsMkdir` |
//! | POST   | `/api/computers/{id}/fs/remove`   | `FsRemove` (204) |
//! | POST   | `/api/computers/{id}/fs/rename`   | `FsRename` (204) |
//! | POST   | `/api/computers/{id}/fs/symlink`  | `FsSymlink` |
//! | GET (WS) | `/api/computers/{id}/fs/watch`  | one `FsWatch` per watch (`FR-W4d`, [`super::fs_watch`]) |
//!
//! The request and response bodies are [`body`]'s JSON (`remove` and `rename` answer 204 with no
//! body). A refusal is answered with the status and [`ErrorBody`] the node's file routes gave
//! (403 `forbidden_path`, 404 `not_found`, 400 `bad_request`, 409 for `EEXIST` and `ENOTEMPTY`,
//! 412 `precondition_failed` with `actual_sha256`, 413, 504, else 500), with its `errno`; an
//! unreachable node is 502; an unknown computer is 404. The local computer (this server) is
//! served by the server's in-process node, rooted at `$HOME` and refusing the server data dir
//! ([`Computers::work`], #981), its work handed over in memory (SPEC FR-D1).
//!
//! The write relay carries the content operations `write`, `pwrite` and `setattr` and the
//! namespace operations `mkdir`, `remove`, `rename` and `symlink`. On Unix the node opens the
//! file, or the parent directory of a namespace operation, first and checks the handle against
//! its roots before acting relative to it, and refuses a symlink whose target is outside the
//! roots (INTENT D48, #456). Any other `{op}` is 404. **[provisional]** A failed `expect`
//! precondition is 412 with the file's `actual_sha256`.
//!
//! The server adds no path check. The node resolves every path (symlinks and `..` included)
//! against its allowed roots and refuses the rest, so a second check here could only disagree
//! with it. A read-only request body is capped at 1 MiB ([`MAX_BODY`]); a write request body at
//! 24 MiB ([`MAX_WRITE_BODY`], room for 16 MiB of data in base64 and the JSON around it; the
//! node itself takes 64 MiB a write, `ember_network::work::MAX_WRITE`). A larger body is 413 and
//! never reaches the node. A read response is bounded by the node (`MAX_READ`, 16 MiB per call),
//! not by the server.
//!
//! Limits added by the server (#467) **[provisional]**:
//! - `glob` and `grep` `limit` is clamped to [`MAX_SEARCH_LIMIT`] (1000, the node's own default)
//!   before the request is sent, so a caller cannot ask the node for an unbounded result list.
//!   The node still collects every glob match before sorting and truncating; bounding that walk
//!   is node work (`ember-units/ember-node/src/fs.rs`, owned by another change) and is recorded in SPEC.
//! - At most [`FsLimits::concurrent`] relayed operations run at once across all computers (a
//!   global semaphore, default 8, so at most about 8 x 21 MB of read responses are buffered).
//!   A request that cannot get a permit within half the timeout answers 503.
//! - Every relayed operation has a deadline ([`FsLimits::timeout`], default 60 s). Past it the
//!   server answers 504 and drops the work stream. When the client disconnects, axum drops the
//!   handler future, which drops the work stream; the node may finish work it already started,
//!   the server no longer waits for it.
//! - Error text is not scrubbed: an unreachable node's message names its URL and a node error
//!   body may contain absolute node paths. These routes are owner-only (D37), so the owner sees
//!   their own addresses and paths. Scrubbing is required before any scoped access (#366).
//!
//! The routes sit in the main router, so on the local listener `auth::protect` (Host, Origin and
//! the server token) wraps them, and the guest door does not serve them.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use ember_network::node_proto::{ErrorBody, ErrorCode};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::RefusalCode;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use tokio::sync::Semaphore;

use super::{ComputerError, Computers};

pub mod body;

use body::{
    text, GlobRequest, GlobResponse, GrepRequest, GrepResponse, ListResponse, MkdirRequest, PathRequest, PwriteRequest,
    ReadRequest, ReadResponse, ReadlinkResponse, RemoveRequest, RenameRequest, SetAttrRequest, Stat, SymlinkRequest,
    WriteRequest, WriteResponse,
};

/// Largest request body the read-only routes accept.
pub const MAX_BODY: usize = 1024 * 1024;

/// Largest request body the content write routes (`write`, `pwrite`, `setattr`) accept. The
/// namespace routes carry only paths and keep [`MAX_BODY`].
pub const MAX_WRITE_BODY: usize = 24 * 1024 * 1024;

/// Most additional bytes drained from the request stream after [`MAX_BODY`] / [`MAX_WRITE_BODY`]
/// is exceeded, so a client sending an oversized body on a single HTTP/1.1 connection receives the
/// 413 response cleanly instead of racing a TCP `RST` while still writing.
const OVER_LIMIT_DRAIN_CAP: usize = 64 * 1024 * 1024;
const OVER_LIMIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// The operations relayed with [`MAX_BODY`].
const READ_OPS: &[&str] = &["stat", "lstat", "read", "list", "readlink", "glob", "grep"];
/// The operations relayed with [`MAX_WRITE_BODY`] (content writes, INTENT D48).
const WRITE_OPS: &[&str] = &["write", "pwrite", "setattr"];
/// The namespace operations, relayed on their own routes with [`MAX_BODY`] (INTENT D48, #456).
const NAMESPACE_OPS: &[&str] = &["mkdir", "remove", "rename", "symlink"];

/// Largest `limit` a relayed `glob` or `grep` may ask the node for.
pub const MAX_SEARCH_LIMIT: usize = 1000;

/// Concurrency and deadline of the relayed operations.
#[derive(Debug, Clone, Copy)]
pub struct FsLimits {
    /// Relayed operations in flight at once, across all computers.
    pub concurrent: usize,
    /// Deadline of one operation, waiting for a permit (at most half of it) included.
    pub timeout: Duration,
}

impl Default for FsLimits {
    fn default() -> Self {
        Self { concurrent: 8, timeout: Duration::from_secs(60) }
    }
}

#[derive(Clone)]
struct Relay {
    computers: Arc<Computers>,
    permits: Arc<Semaphore>,
    timeout: Duration,
}

pub fn router(computers: Arc<Computers>) -> Router {
    router_with(computers, FsLimits::default())
}

pub fn router_with(computers: Arc<Computers>, limits: FsLimits) -> Router {
    let state = Relay {
        computers,
        permits: Arc::new(Semaphore::new(limits.concurrent.max(1))),
        timeout: limits.timeout,
    };
    // The static write paths win over `{op}` in axum's router, so each body limit applies only
    // to its own operations. `DefaultBodyLimit::disable()` lets `read_json_capped` read up to each
    // route's limit and drain the remainder of a bounded oversized upload before answering 413, so
    // hyper does not drop the unread request body mid-write and reset the client's socket.
    let writes = Router::new()
        .route("/api/computers/{id}/fs/write", post(write_op))
        .route("/api/computers/{id}/fs/pwrite", post(pwrite_op))
        .route("/api/computers/{id}/fs/setattr", post(setattr_op))
        .layer(DefaultBodyLimit::disable())
        .with_state(state.clone());
    let namespace = Router::new()
        .route("/api/computers/{id}/fs/mkdir", post(mkdir_op))
        .route("/api/computers/{id}/fs/remove", post(remove_op))
        .route("/api/computers/{id}/fs/rename", post(rename_op))
        .route("/api/computers/{id}/fs/symlink", post(symlink_op))
        .layer(DefaultBodyLimit::disable())
        .with_state(state.clone());
    Router::new()
        .route("/api/computers/{id}/fs/{op}", post(relay))
        .layer(DefaultBodyLimit::disable())
        .with_state(state.clone())
        .merge(writes)
        .merge(namespace)
        // FR-W4d: the watch socket, with its own socket limit (not the operation semaphore).
        .merge(super::fs_watch::router(state.computers))
}

/// The `limit` actually sent to the node.
pub fn clamp_limit(limit: Option<usize>) -> Option<usize> {
    Some(limit.unwrap_or(MAX_SEARCH_LIMIT).min(MAX_SEARCH_LIMIT))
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

/// A failed file work as the answer the node's file routes gave: the status and [`ErrorBody`] of
/// its refusal, or 502 when the node did not answer.
fn work_error(e: WorkError) -> Response {
    let WorkError::Refused { code, message, errno, actual_sha256 } = e else {
        return plain(StatusCode::BAD_GATEWAY, format!("node unreachable: {e}"));
    };
    let (status, code) = match code {
        RefusalCode::ForbiddenPath => (StatusCode::FORBIDDEN, ErrorCode::ForbiddenPath),
        RefusalCode::NotFound => (StatusCode::NOT_FOUND, ErrorCode::NotFound),
        RefusalCode::BadRequest | RefusalCode::WrongInput | RefusalCode::BadFrame => {
            (StatusCode::BAD_REQUEST, ErrorCode::BadRequest)
        }
        // EEXIST and ENOTEMPTY: the caller's request against the current tree.
        RefusalCode::Conflict => (StatusCode::CONFLICT, ErrorCode::BadRequest),
        RefusalCode::PreconditionFailed => (StatusCode::PRECONDITION_FAILED, ErrorCode::PreconditionFailed),
        RefusalCode::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, ErrorCode::TooLarge),
        RefusalCode::Timeout => (StatusCode::GATEWAY_TIMEOUT, ErrorCode::Timeout),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal),
    };
    let errno = (!errno.is_empty()).then_some(errno);
    (status, Json(ErrorBody { code, error: message, actual_sha256, errno })).into_response()
}

#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
fn parse_body<T: DeserializeOwned>(v: Value) -> Result<T, Response> {
    serde_json::from_value(v).map_err(|e| plain(StatusCode::BAD_REQUEST, format!("bad request body: {e}")))
}

/// The JSON answer `R` made from the work's result.
fn out<T, R: serde::Serialize + From<T>>(r: Result<T, WorkError>) -> Response {
    match r {
        Ok(v) => Json(R::from(v)).into_response(),
        Err(e) => work_error(e),
    }
}

/// A work that returns nothing, answered 204 as the node's routes did.
fn no_content(r: Result<(), WorkError>) -> Response {
    match r {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => work_error(e),
    }
}

/// Most bytes pre-allocated from a declared `Content-Length` header before reading the body.
const INITIAL_BODY_CAP: usize = 64 * 1024;

/// `application/json` or `application/*+json` (any case), optional parameters such as `charset`
/// allowed, and at most one `Content-Type` header.
fn is_json_content_type(headers: &axum::http::HeaderMap) -> bool {
    let mut all = headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(v), None) = (all.next(), all.next()) else { return false };
    let Ok(raw) = v.to_str() else { return false };
    let media = raw.split(';').next().unwrap_or("").trim();
    let Some((ty, sub)) = media.split_once('/') else { return false };
    let (ty, sub) = (ty.trim(), sub.trim());
    ty.eq_ignore_ascii_case("application")
        && (sub.eq_ignore_ascii_case("json")
            || sub
                .rsplit_once('+')
                .is_some_and(|(prefix, ext)| !prefix.is_empty() && ext.eq_ignore_ascii_case("json")))
}

async fn drain_discard(mut body: Body, max_drain: usize) {
    let mut drained = 0usize;
    let _ = tokio::time::timeout(OVER_LIMIT_DRAIN_TIMEOUT, async {
        while let Some(Ok(frame)) = body.frame().await {
            if let Ok(data) = frame.into_data() {
                drained = drained.saturating_add(data.len());
                if drained >= max_drain {
                    break;
                }
            }
        }
    })
    .await;
}

/// Read and parse a JSON request body bounded by `max_bytes`. Requires an `application/json`
/// `Content-Type` (`415 Unsupported Media Type` otherwise). When the body exceeds `max_bytes`,
/// drains and discards the remaining frames (up to [`OVER_LIMIT_DRAIN_CAP`]) without buffering them
/// before answering `413 Payload Too Large` with `Connection: close`, so an HTTP/1.1 client that
/// is still writing the request body reads `413` cleanly instead of seeing `ECONNRESET`.
#[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
async fn read_json_capped(req: Request, max_bytes: usize) -> Result<Value, Response> {
    if !is_json_content_type(req.headers()) {
        return Err(plain(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected Content-Type: application/json".into(),
        ));
    }
    let declared_len = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let (_, mut body) = req.into_parts();
    if let Some(len) = declared_len {
        if len > max_bytes as u64 {
            if len <= (max_bytes + OVER_LIMIT_DRAIN_CAP) as u64 {
                drain_discard(body, max_bytes + OVER_LIMIT_DRAIN_CAP).await;
            }
            let mut res = plain(StatusCode::PAYLOAD_TOO_LARGE, "request body too large".into());
            res.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
            return Err(res);
        }
    }

    let init_cap = declared_len
        .unwrap_or(0)
        .min(max_bytes as u64)
        .min(INITIAL_BODY_CAP as u64) as usize;
    let mut buf = Vec::with_capacity(init_cap);
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| plain(StatusCode::BAD_REQUEST, format!("bad request body: {e}")))?;
        if let Ok(data) = frame.into_data() {
            if buf.len().saturating_add(data.len()) > max_bytes {
                drop(buf);
                drain_discard(body, OVER_LIMIT_DRAIN_CAP).await;
                let mut res = plain(StatusCode::PAYLOAD_TOO_LARGE, "request body too large".into());
                res.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
                return Err(res);
            }
            buf.extend_from_slice(&data);
        }
    }
    serde_json::from_slice(&buf).map_err(|e| plain(StatusCode::BAD_REQUEST, format!("bad request body: {e}")))
}

async fn write_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_WRITE_BODY).await {
        Ok(v) => run(r, id, "write", v).await,
        Err(res) => res,
    }
}

async fn pwrite_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_WRITE_BODY).await {
        Ok(v) => run(r, id, "pwrite", v).await,
        Err(res) => res,
    }
}

async fn setattr_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_WRITE_BODY).await {
        Ok(v) => run(r, id, "setattr", v).await,
        Err(res) => res,
    }
}

async fn mkdir_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_BODY).await {
        Ok(v) => run(r, id, "mkdir", v).await,
        Err(res) => res,
    }
}

async fn remove_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_BODY).await {
        Ok(v) => run(r, id, "remove", v).await,
        Err(res) => res,
    }
}

async fn rename_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_BODY).await {
        Ok(v) => run(r, id, "rename", v).await,
        Err(res) => res,
    }
}

async fn symlink_op(State(r): State<Relay>, Path(id): Path<String>, req: Request) -> Response {
    match read_json_capped(req, MAX_BODY).await {
        Ok(v) => run(r, id, "symlink", v).await,
        Err(res) => res,
    }
}

async fn relay(
    State(r): State<Relay>,
    Path((id, op)): Path<(String, String)>,
    req: Request,
) -> Response {
    let v = match read_json_capped(req, MAX_BODY).await {
        Ok(v) => v,
        Err(res) => return res,
    };
    // Only the read-only operations go through `{op}`; check the name before touching the
    // computer. A write or namespace op reaching here (it cannot, its static route wins) is
    // refused too.
    if !READ_OPS.contains(&op.as_str()) {
        return plain(StatusCode::NOT_FOUND, format!("no such file operation: {op}"));
    }
    run(r, id, &op, v).await
}

async fn run(r: Relay, id: String, op: &str, v: Value) -> Response {
    debug_assert!(READ_OPS.contains(&op) || WRITE_OPS.contains(&op) || NAMESPACE_OPS.contains(&op));
    let node = match r.computers.work(&id) {
        Ok(n) => n,
        Err(e) => return computer_error(e),
    };
    let deadline = tokio::time::Instant::now() + r.timeout;
    // Waiting for a permit may use at most half the deadline, so a request that does get one
    // still has time to run instead of timing out at once.
    let wait = tokio::time::Instant::now() + r.timeout / 2;
    let _permit = match tokio::time::timeout_at(wait, r.permits.clone().acquire_owned()).await {
        Ok(Ok(p)) => p,
        _ => return plain(StatusCode::SERVICE_UNAVAILABLE, "too many file operations in flight".into()),
    };
    match tokio::time::timeout_at(deadline, call(&node, op, v)).await {
        Ok(resp) => resp,
        Err(_) => plain(StatusCode::GATEWAY_TIMEOUT, format!("file operation {op} timed out")),
    }
}

/// Sends one operation to the node as file work. Dropping this future drops the work stream.
async fn call(node: &WorkClient, op: &str, v: Value) -> Response {
    match op {
        "stat" => match parse_body::<PathRequest>(v) {
            Ok(r) => out::<_, Stat>(node.fs_stat(text(&r.path)).await),
            Err(e) => e,
        },
        "lstat" => match parse_body::<PathRequest>(v) {
            Ok(r) => out::<_, Stat>(node.fs_lstat(text(&r.path)).await),
            Err(e) => e,
        },
        "list" => match parse_body::<PathRequest>(v) {
            Ok(r) => out::<_, ListResponse>(node.fs_list(text(&r.path)).await),
            Err(e) => e,
        },
        "readlink" => match parse_body::<PathRequest>(v) {
            Ok(r) => out::<_, ReadlinkResponse>(node.fs_readlink(text(&r.path)).await),
            Err(e) => e,
        },
        "read" => match parse_body::<ReadRequest>(v) {
            Ok(r) => out::<_, ReadResponse>(node.fs_read(r.work()).await),
            Err(e) => e,
        },
        "glob" => match parse_body::<GlobRequest>(v) {
            Ok(mut r) => {
                r.limit = clamp_limit(r.limit);
                out::<_, GlobResponse>(node.fs_glob(r.work()).await)
            }
            Err(e) => e,
        },
        "grep" => match parse_body::<GrepRequest>(v) {
            Ok(mut r) => {
                r.limit = clamp_limit(r.limit);
                out::<_, GrepResponse>(node.fs_grep(r.work()).await)
            }
            Err(e) => e,
        },
        "write" => match parse_body::<WriteRequest>(v) {
            Ok(r) => out::<_, WriteResponse>(node.fs_write(r.work(), &r.data).await),
            Err(e) => e,
        },
        "pwrite" => match parse_body::<PwriteRequest>(v) {
            Ok(r) => out::<_, Stat>(node.fs_pwrite(text(&r.path), r.offset, &r.data).await),
            Err(e) => e,
        },
        "setattr" => match parse_body::<SetAttrRequest>(v) {
            Ok(r) => out::<_, Stat>(node.fs_setattr(r.work()).await),
            Err(e) => e,
        },
        "mkdir" => match parse_body::<MkdirRequest>(v) {
            Ok(r) => out::<_, Stat>(node.fs_mkdir(r.work()).await),
            Err(e) => e,
        },
        "remove" => match parse_body::<RemoveRequest>(v) {
            Ok(r) => no_content(node.fs_remove(text(&r.path), r.recursive).await),
            Err(e) => e,
        },
        "rename" => match parse_body::<RenameRequest>(v) {
            Ok(r) => no_content(node.fs_rename(r.work()).await),
            Err(e) => e,
        },
        "symlink" => match parse_body::<SymlinkRequest>(v) {
            Ok(r) => out::<_, Stat>(node.fs_symlink(text(&r.path), text(&r.target)).await),
            Err(e) => e,
        },
        _ => unreachable!("checked above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_w4_fs_relay_limit_is_clamped() {
        assert_eq!(clamp_limit(None), Some(MAX_SEARCH_LIMIT));
        assert_eq!(clamp_limit(Some(5)), Some(5));
        assert_eq!(clamp_limit(Some(usize::MAX)), Some(MAX_SEARCH_LIMIT));
        assert_eq!(clamp_limit(Some(0)), Some(0));
    }

    #[test]
    fn fr_w4_fs_relay_content_type_must_be_json() {
        let h = |vals: &[&str]| {
            let mut map = axum::http::HeaderMap::new();
            for v in vals {
                map.append(header::CONTENT_TYPE, axum::http::HeaderValue::from_str(v).unwrap());
            }
            map
        };
        assert!(is_json_content_type(&h(&["application/json"])));
        assert!(is_json_content_type(&h(&["Application/JSON; charset=utf-8"])));
        assert!(is_json_content_type(&h(&["application/problem+json"])));
        assert!(!is_json_content_type(&h(&[])));
        assert!(!is_json_content_type(&h(&["text/plain"])));
        assert!(!is_json_content_type(&h(&["application/x-www-form-urlencoded"])));
        assert!(!is_json_content_type(&h(&["application/json", "application/json"])));
    }
}
