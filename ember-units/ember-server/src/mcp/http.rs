//! Streamable HTTP MCP. The agent speaks stdio to a bridge, and the bridge speaks HTTP to
//! ember-server. Only the server resolves the endpoint and attaches its provisioned credential.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use axum::body::{to_bytes, Body};
use axum::extract::{Path as RoutePath, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::calls::{self, CallBody, CallRefusal, Calls};
use super::{gateway, McpError};

mod bridge;

pub(super) use bridge::run;

const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL: &str = "mcp-protocol-version";
const LAST_EVENT_ID: &str = "last-event-id";
const CALL_ID: &str = "x-ember-mcp-call-id";
const TARGET: &str = "x-ember-mcp-target";
const MAX_FRAME: usize = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("build MCP HTTP client with static options")
}

fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 64
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn load_credentials(path: &Path) -> anyhow::Result<BTreeMap<String, Zeroizing<String>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e).context("open mcp-http-credentials.json"),
    };
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file(),
        "MCP HTTP credentials must be a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "mcp-http-credentials.json must be private (mode 0600)"
        );
    }
    let mut data = Zeroizing::new(Vec::new());
    file.take(65_537).read_to_end(&mut data)?;
    anyhow::ensure!(
        data.len() <= 65_536,
        "MCP HTTP credentials file is too large"
    );
    let credentials: BTreeMap<String, String> = serde_json::from_slice(&data)
        .map_err(|_| anyhow::anyhow!("MCP HTTP credentials must map aliases to bearer tokens"))?;
    let credentials: BTreeMap<_, _> = credentials
        .into_iter()
        .map(|(key, value)| (key, Zeroizing::new(value)))
        .collect();
    for (alias, token) in &credentials {
        anyhow::ensure!(
            valid_alias(alias) && !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "Invalid alias or token in MCP HTTP credentials"
        );
    }
    Ok(credentials)
}

pub(super) fn validate_url(input: &str) -> Result<(), McpError> {
    let invalid = || {
        McpError::BadRequest(
            "MCP URL must be HTTPS or loopback HTTP, with no credentials, query or fragment".into(),
        )
    };
    let url = reqwest::Url::parse(input).map_err(|_| invalid())?;
    let is_loopback = url
        .host_str()
        .and_then(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .is_some_and(|ip| ip.is_loopback());
    if url.host_str().is_none()
        || !(url.scheme() == "https" || (url.scheme() == "http" && is_loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn relay(
    State(c): State<Calls>,
    RoutePath(server): RoutePath<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let session = match crate::a2a::api::caller(&c.a2a, &parts.headers) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let headers = parts.headers;
    let method = parts.method;
    let message = if method == Method::POST {
        let Ok(bytes) = to_bytes(body, MAX_FRAME).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if !message.is_object() || message["jsonrpc"] != "2.0" {
            return StatusCode::BAD_REQUEST.into_response();
        }
        Some(message)
    } else {
        None
    };
    let call = message.as_ref().filter(|m| m["method"] == "tools/call");
    let unavailable = || {
        if let Some(m) = call {
            Json(gateway::denied_result(&m["id"], gateway::UNAVAILABLE)).into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        }
    };

    let Ok(Some(rec)) = c.sessions.store().session(&session) else {
        return unavailable();
    };
    let Ok(Some((entry, _))) = c.registry.mode_for(&server, &rec) else {
        return unavailable();
    };
    let (Some(url), Some(revision)) = (entry.url, entry.http_revision) else {
        return unavailable();
    };
    let initializing = message
        .as_ref()
        .is_some_and(|m| m["method"] == "initialize");
    if !initializing && headers.get(TARGET).and_then(|h| h.to_str().ok()) != Some(revision.as_str())
    {
        // The bridge must start a new session before it can use a replaced endpoint.
        return StatusCode::CONFLICT.into_response();
    }

    if let Some(m) = call {
        let Some(id) = m.get("id").filter(|id| id.is_number() || id.is_string()) else {
            // A tools/call notification is never forwarded without access approval.
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some(call_id) = headers.get(CALL_ID).and_then(|h| h.to_str().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some(tool) = m.pointer("/params/name").and_then(Value::as_str) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let decision = calls::authorize(
            &c,
            &session,
            CallBody {
                server: server.clone(),
                call: call_id.to_owned(),
                tool: tool.to_owned(),
                arguments: m
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            },
        )
        .await;
        match decision {
            Ok(()) => {}
            Err(CallRefusal::Denied(code)) => {
                return Json(gateway::denied_result(
                    id,
                    gateway::sentence_for_code(Some(code)),
                ))
                .into_response();
            }
            Err(CallRefusal::Failed(response)) => return *response,
        }
    }

    let Ok(credential) = c.registry.http_credential(&server, &revision) else {
        return unavailable();
    };
    let accept = match method {
        Method::GET => "text/event-stream",
        _ => "application/json, text/event-stream",
    };
    let mut out = c.http.request(method, &url).header(header::ACCEPT, accept);
    for key in [SESSION_ID, PROTOCOL, LAST_EVENT_ID] {
        if let Some(value) = headers.get(key) {
            out = out.header(key, value.clone());
        }
    }
    if let Some(token) = credential {
        out = out.bearer_auth(token);
    }
    let is_tool = call.is_some();
    if let Some(message) = message {
        out = out.json(&message);
    }
    // Never forward redirects, arbitrary response headers or upstream error bodies, which can
    // contain endpoint details or reflected credentials.
    let upstream = if is_tool {
        // The harness owns the tool's deadline. A provider may send headers only after work
        // finishes, so a control-request deadline must not truncate an approved tool.
        out.send().await.ok()
    } else {
        tokio::time::timeout(Duration::from_secs(30), out.send())
            .await
            .ok()
            .and_then(Result::ok)
    };
    let Some(upstream) = upstream else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let status = upstream.status();
    if !status.is_success() {
        return if status.is_redirection() {
            StatusCode::BAD_GATEWAY
        } else {
            status
        }
        .into_response();
    }
    let mut response = axum::http::Response::builder().status(status);
    if initializing {
        response = response.header(TARGET, revision);
    }
    for key in [header::CONTENT_TYPE.as_str(), SESSION_ID] {
        if let Some(value) = upstream.headers().get(key) {
            let mut value: HeaderValue = value.clone();
            if key == SESSION_ID {
                value.set_sensitive(true);
            }
            response = response.header(key, value);
        }
    }
    let stream = futures::stream::try_unfold(upstream, |mut upstream| async {
        upstream
            .chunk()
            .await
            .map(|chunk| chunk.map(|chunk| (chunk, upstream)))
            .map_err(|_| io::Error::other("MCP stream ended"))
    });
    response
        .body(Body::from_stream(stream))
        .expect("valid upstream status and headers")
}
