//! The integration tool sets' routes (SPEC FR-S14c, #1371): the gateway in integration mode lists
//! the tools here and forwards each call, and the server answers it with the connection it holds.
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/a2a/integrations/{id}/tools` | → `{tools: [{name, description, write, inputSchema}]}` |
//! | POST   | `/api/a2a/integrations/calls` | `{integration, call, tool, arguments?}` → `{decision: "allow", result}` or `{decision: "deny", code}` |
//!
//! Both take the session's runtime token, like the MCP call route (`crate::mcp::calls`), and are
//! served on the local listener only. An integration that is not registered is 404 `not_found`;
//! one whose connection the server no longer holds answers `{decision: "deny", code:
//! "not_connected"}`, before any approval is raised. A read tool follows the integration's effective
//! Tools access (`FR-L38`) for the session; a write tool needs an allow (or ask) set at the
//! project, agent or session level, so the default alone never opens it, and the
//! default of a calendar, a chat or a mailbox is deny for reads too (FR-S14h). The decision, ask and
//! its held approval (`mcp__ember-<id>__<tool>`) included, is the gateway's one path
//! (`crate::mcp::calls::settle`), with the same deny codes; an agent's cancel goes to
//! `DELETE /api/a2a/mcp/calls/{call}`. `result` is an MCP tool result: the tool's JSON as text, or
//! with `isError: true` a fixed sentence when the arguments are invalid or the provider fails. Each use
//! is recorded for the integration's card: allowed, held, refused or failed.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::tools::{self, tools_of, Tool};
use super::{tool_set_name, AgentIntegrations, Outcome};
use crate::a2a::A2a;
use crate::api::tools::access::{self, AccessMode, ToolKind};
use crate::mcp::calls::{deny, error, internal, settle, valid_call_id, valid_name, CallRefusal, HeldCall};
use crate::session::Sessions;

#[derive(Clone)]
struct IntegrationCalls {
    a2a: Arc<A2a>,
    sessions: Arc<Sessions>,
    integrations: Arc<AgentIntegrations>,
}

pub fn router(a2a: Arc<A2a>, sessions: Arc<Sessions>, integrations: Arc<AgentIntegrations>) -> Router {
    Router::new()
        .route("/api/a2a/integrations/{id}/tools", get(tools))
        .route("/api/a2a/integrations/calls", post(decide))
        .with_state(IntegrationCalls { a2a, sessions, integrations })
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "Integration not found")
}

/// The card's note (Korean, the app's language): what is asked and why.
fn note(name: &str, tool: &str) -> String {
    format!("연동 {name}의 {tool} 도구를 사용하려고 합니다. 도구 접근이 '요청 시 확인'이라 한 번씩 승인이 필요합니다.")
}

async fn tools(State(c): State<IntegrationCalls>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(e) = crate::a2a::api::caller(&c.a2a, &headers) {
        return e.into_response();
    }
    let entry = match c.integrations.find(&id) {
        Ok(Some(entry)) => entry,
        Ok(None) => return not_found(),
        Err(e) => return internal(e),
    };
    let tools: Vec<Value> = tools_of(entry.provider).iter().map(Tool::listing).collect();
    Json(json!({ "tools": tools })).into_response()
}

#[derive(Deserialize)]
struct CallBody {
    integration: String,
    call: String,
    tool: String,
    #[serde(default)]
    arguments: Value,
}

async fn decide(State(c): State<IntegrationCalls>, headers: HeaderMap, Json(body): Json<CallBody>) -> Response {
    let session = match crate::a2a::api::caller(&c.a2a, &headers) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    // Before the mode is read, so no change between the read and the wait is missed.
    let changes = c.sessions.store().watch_tool_access();
    if !valid_call_id(&body.call) || !valid_name(&body.integration) || !valid_name(&body.tool) {
        return error(StatusCode::BAD_REQUEST, "bad_request", "Invalid integration tool call");
    }
    let entry = match c.integrations.find(&body.integration) {
        Ok(Some(entry)) => entry,
        Ok(None) => return not_found(),
        Err(e) => return internal(e),
    };
    let Some(tool) = tools_of(entry.provider).iter().find(|t| t.name == body.tool) else {
        return error(StatusCode::BAD_REQUEST, "bad_request", "Unknown integration tool");
    };
    let rec = match c.sessions.store().session(&session) {
        Ok(Some(rec)) => rec,
        Ok(None) => return deny("unavailable"),
        Err(e) => return internal(e),
    };
    let integrations = &c.integrations;
    if integrations.connection(&entry).is_none() {
        integrations.record(&entry.id, &session, tool.name, Outcome::Refused);
        return deny("not_connected");
    }
    let record = |outcome: Outcome| integrations.record(&entry.id, &session, tool.name, outcome);
    // Read at each step, so an access change, or the integration or its connection going away,
    // applies while the call waits.
    let mode_now = || -> anyhow::Result<Option<AccessMode>> {
        if integrations.find(&entry.id)?.is_none() {
            return Ok(None);
        }
        let policy = access::read(&integrations.store.conn(), ToolKind::Integration, &entry.id)?;
        let (project, agent) = (rec.project.as_str(), rec.agent.as_str());
        Ok(Some(if tool.write {
            policy.set_levels(project, agent, &rec.id).unwrap_or(AccessMode::Deny)
        } else {
            policy.effective(project, agent, &rec.id)
        }))
    };
    let held = HeldCall {
        session: &session,
        call: &body.call,
        tool: format!("mcp__{}__{}", tool_set_name(&entry.id), tool.name),
        input: json!({
            "integration": entry.name,
            "tool": tool.name,
            "arguments": body.arguments,
            "note": note(&entry.name, tool.name),
            // One use per approval: the Tools access is where "always" is set.
            "allow_always": false,
        }),
    };
    match settle(&c.sessions, changes, held, mode_now, || record(Outcome::Held)).await {
        Ok(()) => {}
        Err(CallRefusal::Denied(code)) => {
            record(Outcome::Refused);
            return deny(code);
        }
        Err(CallRefusal::Failed(response)) => {
            record(Outcome::Failed);
            return *response;
        }
    }
    // Read again after the wait: the connection is the one the server holds now.
    let Some(connection) = c.integrations.connection(&entry) else {
        record(Outcome::Refused);
        return deny("not_connected");
    };
    let result = match tools::call(c.integrations.provisioning.http(), connection, tool.name, &body.arguments).await {
        Ok(answer) => {
            record(Outcome::Allowed);
            let text = serde_json::to_string_pretty(&answer).unwrap_or_default();
            json!({ "content": [{ "type": "text", "text": text }], "isError": false })
        }
        Err(failure) => {
            record(Outcome::Failed);
            json!({ "content": [{ "type": "text", "text": failure.sentence(entry.provider) }], "isError": true })
        }
    };
    Json(json!({ "decision": "allow", "result": result })).into_response()
}
