//! The MCP gateway's call route (SPEC FR-S14, #1231): Ember decides each MCP tool call.
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | POST   | `/api/a2a/mcp/calls` | `{server, call, tool, arguments?}` → `{decision: "allow"}` or `{decision: "deny", code}` |
//! | DELETE | `/api/a2a/mcp/calls/{call}` | → 204 (the agent cancelled the call: its approval is withdrawn) |
//!
//! Both take the session's runtime token (`Authorization: Bearer`, the A2A agent routes' rule,
//! [`crate::auth::token_exempt`]); the token names the calling session. `server` is a registry
//! id and `call` the gateway's id for the call (1 to 64 letters, digits, `-` or `_`). The mode is
//! the session's effective Tools access at this moment (`McpRegistry::mode_for`), so a change at
//! any level applies to the next call of a running agent. `code` is `access` (the access is
//! deny, or became deny while the approval waited), `person` (the person answered 거부) or
//! `unavailable` (the server is gone, off or out of the session's scope, or the approval was
//! withdrawn). An ask holds the request until the session's approval is answered: it is raised
//! with [`Sessions::hold_approval`] as `mcp__<server>__<tool>` and answered through the approval
//! routes like the agents' own requests. An access change while it waits
//! ([`McpRegistry::watch_access`]) resolves it at once: deny or allow answers the gateway and
//! withdraws the approval, ask keeps it waiting. A request that goes away while it waits
//! withdraws the approval. Errors are `{error, code}` with `code` one of `unauthorized`, `bad_request`,
//! `conflict`, `internal`. Served on the local listener only: agents run on this server (FR-A12).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::McpRegistry;
use crate::a2a::A2a;
use crate::api::tools::access::AccessMode;
use crate::events::ApprovalDecision;
use crate::session::{HoldError, Sessions, HELD_APPROVAL_PREFIX};

/// The card's note (Korean, the app's language): what is asked and why.
fn note(server: &str, tool: &str) -> String {
    format!("MCP 서버 {server}의 {tool} 도구를 사용하려고 합니다. 도구 접근이 '요청 시 확인'이라 한 번씩 승인이 필요합니다.")
}

#[derive(Clone)]
pub(super) struct Calls {
    pub(super) a2a: Arc<A2a>,
    pub(super) sessions: Arc<Sessions>,
    pub(super) registry: Arc<McpRegistry>,
    pub(super) http: reqwest::Client,
}

pub fn router(a2a: Arc<A2a>, sessions: Arc<Sessions>, registry: Arc<McpRegistry>) -> Router {
    Router::new()
        .route("/api/a2a/mcp/calls", post(decide))
        .route("/api/a2a/mcp/calls/{call}", delete(cancel))
        .route(
            "/api/a2a/mcp/http/{server}",
            post(super::http::relay).get(super::http::relay).delete(super::http::relay),
        )
        .with_state(Calls {
            a2a,
            sessions,
            registry,
            http: super::http::client(),
        })
}

#[derive(Deserialize)]
pub(super) struct CallBody {
    pub(super) server: String,
    pub(super) call: String,
    pub(super) tool: String,
    #[serde(default)]
    pub(super) arguments: Value,
}

pub(crate) enum CallRefusal {
    Denied(&'static str),
    /// Boxed: a `Response` is large, and the refusal travels in every `authorize` result.
    Failed(Box<Response>),
}

pub(crate) fn failed(response: Response) -> CallRefusal {
    CallRefusal::Failed(Box::new(response))
}

pub(crate) fn error(status: StatusCode, code: &'static str, msg: &'static str) -> Response {
    (status, Json(json!({ "error": msg, "code": code }))).into_response()
}

pub(crate) fn internal(err: impl std::fmt::Display) -> Response {
    tracing::error!("MCP gateway call check failed: {err}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Could not check the MCP tool call")
}

fn allow() -> Response {
    Json(json!({ "decision": "allow" })).into_response()
}

pub(crate) fn deny(code: &'static str) -> Response {
    Json(json!({ "decision": "deny", "code": code })).into_response()
}

pub(crate) fn valid_call_id(call: &str) -> bool {
    !call.is_empty() && call.len() <= 64 && call.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn valid_name(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

async fn decide(State(c): State<Calls>, headers: HeaderMap, Json(body): Json<CallBody>) -> Response {
    let session = match crate::a2a::api::caller(&c.a2a, &headers) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    match authorize(&c, &session, body).await {
        Ok(()) => allow(),
        Err(CallRefusal::Denied(code)) => deny(code),
        Err(CallRefusal::Failed(response)) => *response,
    }
}

pub(super) async fn authorize(c: &Calls, session: &str, body: CallBody) -> Result<(), CallRefusal> {
    // Before the mode is read, so no change between the read and the wait is missed.
    let changes = c.registry.watch_access();
    if !valid_call_id(&body.call) || !valid_name(&body.server) || !valid_name(&body.tool) {
        return Err(failed(error(StatusCode::BAD_REQUEST, "bad_request", "Invalid MCP tool call")));
    }
    let rec = match c.sessions.store().session(session) {
        Ok(Some(rec)) => rec,
        Ok(None) => return Err(CallRefusal::Denied("unavailable")),
        Err(e) => return Err(failed(internal(e))),
    };
    let entry = match c.registry.mode_for(&body.server, &rec) {
        Ok(Some((entry, _))) => entry,
        Ok(None) => return Err(CallRefusal::Denied("unavailable")),
        Err(e) => return Err(failed(internal(e))),
    };
    let held = HeldCall {
        session,
        call: &body.call,
        tool: format!("mcp__{}__{}", entry.name, body.tool),
        input: json!({
            "server": entry.name,
            "tool": body.tool,
            "arguments": body.arguments,
            "note": note(&entry.name, &body.tool),
            // One use per approval: the Tools access is where "always" is set.
            "allow_always": false,
        }),
    };
    let mode_now = || -> anyhow::Result<Option<AccessMode>> { Ok(c.registry.mode_for(&body.server, &rec)?.map(|(_, mode)| mode)) };
    settle(&c.sessions, changes, held, mode_now, || {}).await
}

/// The approval a call raises when its mode is ask: the approval's tool name
/// (`mcp__<name>__<tool>`) and its input, held under the gateway's call id.
pub(crate) struct HeldCall<'a> {
    pub(crate) session: &'a str,
    pub(crate) call: &'a str,
    pub(crate) tool: String,
    pub(crate) input: Value,
}

/// Decide one gateway call by its mode at this moment (`mode_now`, `None` when the tool is no
/// longer available to the session): allow and deny answer at once; ask raises `held` in the
/// session ([`Sessions::hold_approval`], after `on_hold`) and waits for its answer or an access
/// change seen on `changes` (subscribed before the caller read anything, so none is missed).
/// The one decision path of the MCP gateway (FR-S14) and the integration tool sets (FR-S14c).
pub(crate) async fn settle(
    sessions: &Arc<Sessions>,
    mut changes: tokio::sync::watch::Receiver<u64>,
    held: HeldCall<'_>,
    mode_now: impl Fn() -> anyhow::Result<Option<AccessMode>>,
    on_hold: impl FnOnce(),
) -> Result<(), CallRefusal> {
    use CallRefusal::Denied;

    match mode_now() {
        Ok(None) => return Err(Denied("unavailable")),
        Ok(Some(AccessMode::Allow)) => return Ok(()),
        Ok(Some(AccessMode::Deny)) => return Err(Denied("access")),
        Ok(Some(AccessMode::Ask)) => {}
        Err(e) => return Err(failed(internal(e))),
    }
    let mut prompt = match sessions.hold_approval(held.session, held.call, held.tool, held.input, crate::session::HoldEnds::WithRun) {
        Ok(p) => p,
        Err(HoldError::Taken(_)) => return Err(failed(error(StatusCode::CONFLICT, "conflict", "This MCP tool call is already waiting"))),
        Err(HoldError::NoSession(_)) => return Err(Denied("unavailable")),
        Err(HoldError::Other(e)) => return Err(failed(internal(e))),
    };
    on_hold();
    // Held until answered, withdrawn, or the access no longer asks. Whenever the call ends
    // unanswered, `prompt` is dropped here, which withdraws the approval from the session (a
    // request that goes away drops it the same way).
    loop {
        let decision = tokio::select! {
            d = prompt.decision() => Some(d),
            changed = changes.changed() => {
                if changed.is_err() {
                    // The store is gone with the server; the answer still decides.
                    Some(prompt.decision().await)
                } else {
                    None
                }
            }
        };
        let now = match mode_now() {
            Ok(mode) => mode,
            Err(e) => return Err(failed(internal(e))),
        };
        return match (now, decision) {
            // The access changed while the call was held: deny answers it as denied, allow
            // releases it, and ask keeps it waiting.
            (None, None) => Err(Denied("unavailable")),
            (Some(AccessMode::Deny), None) => Err(Denied("access")),
            (Some(AccessMode::Allow), None) => Ok(()),
            (Some(AccessMode::Ask), None) => continue,
            // Answered: read again, so a deny set at the same moment wins over the answer.
            (None, Some(_)) => Err(Denied("unavailable")),
            (Some(AccessMode::Deny), Some(_)) => Err(Denied("access")),
            (_, Some(Some(ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways))) => Ok(()),
            (_, Some(Some(ApprovalDecision::Deny))) => Err(Denied("person")),
            (_, Some(None)) => Err(Denied("unavailable")),
        };
    }
}

async fn cancel(State(c): State<Calls>, headers: HeaderMap, Path(call): Path<String>) -> Response {
    let session = match crate::a2a::api::caller(&c.a2a, &headers) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    if !valid_call_id(&call) {
        return error(StatusCode::BAD_REQUEST, "bad_request", "Invalid MCP tool call");
    }
    // Only the caller's own held approval; anything else is already gone, which is the same.
    c.sessions.withdraw_held(&session, &format!("{HELD_APPROVAL_PREFIX}{call}"));
    StatusCode::NO_CONTENT.into_response()
}
