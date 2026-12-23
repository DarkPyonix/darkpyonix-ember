//! The agent-facing stdio side of the Streamable HTTP relay.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{header, HeaderValue, Method, StatusCode};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use zeroize::Zeroizing;

use super::{CALL_ID, LAST_EVENT_ID, MAX_FRAME, PROTOCOL, SESSION_ID, TARGET};

const RETRY: Duration = Duration::from_secs(1);

struct Bridge {
    client: reqwest::Client,
    endpoint: String,
    cancel_base: String,
    token: Zeroizing<String>,
    session: Mutex<Session>,
    initialize: tokio::sync::Mutex<Option<Value>>,
    initialized: watch::Sender<u64>,
}

#[derive(Clone, Default)]
struct Session {
    generation: u64,
    id: Option<HeaderValue>,
    protocol: Option<HeaderValue>,
    target: Option<HeaderValue>,
}

enum TransportError {
    Failed,
    SessionLost,
}

impl From<()> for TransportError {
    fn from(_: ()) -> Self {
        Self::Failed
    }
}

pub(in crate::mcp) fn run(server: &str) -> i32 {
    if server.is_empty()
        || !server
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        eprintln!("ember-a2a mcp gateway: invalid HTTP registry ID");
        return 2;
    }
    let (Ok(base), Ok(token)) = (
        std::env::var("EMBER_URL"),
        std::env::var("EMBER_RUNTIME_TOKEN"),
    ) else {
        eprintln!("ember-a2a mcp gateway: EMBER_URL and EMBER_RUNTIME_TOKEN must be set by Ember");
        return 2;
    };
    if crate::a2a::client::Client::new(&base, &token).is_err()
        || base.contains(['\\', '?', '#'])
        || token.is_empty()
    {
        eprintln!("ember-a2a mcp gateway: invalid local server configuration");
        return 2;
    }
    let base = base.trim_end_matches('/');
    let endpoint = format!("{base}/api/a2a/mcp/http/{server}");
    let cancel_base = format!("{base}/api/a2a/mcp/calls");
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    runtime.block_on(serve(endpoint, cancel_base, Zeroizing::new(token)));
    0
}

async fn serve(endpoint: String, cancel_base: String, token: Zeroizing<String>) {
    let bridge = Arc::new(Bridge {
        client: super::client(),
        endpoint,
        cancel_base,
        token,
        session: Mutex::new(Session::default()),
        initialize: tokio::sync::Mutex::new(None),
        initialized: watch::channel(0).0,
    });
    let (tx, mut input) = mpsc::channel(32);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            let mut limited = std::io::Read::take(&mut stdin, (MAX_FRAME + 1) as u64);
            let Ok(n) = limited.read_until(b'\n', &mut line) else {
                break;
            };
            if n == 0 || n > MAX_FRAME {
                break;
            }
            if let Ok(frame) = serde_json::from_slice::<Value>(&line) {
                if tx.blocking_send(frame).is_err() {
                    break;
                }
            }
        }
    });

    let mut active = HashMap::<String, (AbortHandle, Option<String>)>::new();
    let mut jobs = JoinSet::new();
    let mut listen = None;
    loop {
        tokio::select! {
            biased;
            result = jobs.join_next(), if !jobs.is_empty() => {
                if let Some(Ok(Some(id))) = result {
                    active.remove(&id);
                }
            }
            incoming = input.recv() => {
                let Some(frame) = incoming else { break };
                let id = request_id(&frame).map(Value::to_string);
                let method = frame["method"].as_str().unwrap_or_default();
                if method == "initialize" || method == "notifications/initialized" {
                    // The initialize response supplies headers used by subsequent requests.
                    if method == "initialize" {
                        bridge.initialize(&frame).await;
                    } else {
                        bridge.initialized(&frame).await;
                        if listen.is_none() {
                            let bridge = bridge.clone();
                            listen = Some(tokio::spawn(async move { bridge.listen().await }));
                        }
                    }
                    continue;
                }
                if method == "notifications/cancelled" {
                    if let Some((job, call)) = frame.pointer("/params/requestId").and_then(|id| active.remove(&id.to_string())) {
                        job.abort();
                        if let Some(call) = call {
                            let bridge = bridge.clone();
                            jobs.spawn(async move {
                                bridge.withdraw(&call).await;
                                None
                            });
                        }
                    }
                }
                if jobs.len() >= 64 {
                    send_error(&frame, "The MCP gateway has too many outstanding messages.");
                    continue;
                }
                if id.as_ref().is_some_and(|id| active.contains_key(id)) {
                    send_error(&frame, crate::mcp::gateway::DUPLICATE_ID);
                    continue;
                }
                let bridge = bridge.clone();
                let job_id = id.clone();
                let call = (method == "tools/call").then(|| uuid::Uuid::new_v4().simple().to_string());
                let job_call = call.clone();
                let job = jobs.spawn(async move {
                    bridge.send(&frame, job_call.as_deref()).await;
                    job_id
                });
                if let Some(id) = id {
                    active.insert(id, (job, call));
                }
            }
        }
    }
    jobs.shutdown().await;
    if let Some(listen) = listen {
        listen.abort();
    }
    let session = bridge.session.lock().unwrap().clone();
    if session.id.is_some() {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            bridge.request(Method::DELETE, &session).send(),
        )
        .await;
    }
}

fn request_id(frame: &Value) -> Option<&Value> {
    frame.get("method")?;
    frame
        .get("id")
        .filter(|id| id.is_number() || id.is_string())
}

fn stdout_frame(frame: &Value) {
    // Only protocol messages go to stdout.
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{frame}").and_then(|_| out.flush());
}

fn send_error(frame: &Value, message: &str) {
    if let Some(id) = request_id(frame) {
        stdout_frame(&json!({
            "jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": message}
        }));
    }
}

impl Bridge {
    fn request(&self, method: Method, session: &Session) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .request(method, &self.endpoint)
            .bearer_auth(self.token.as_str());
        if let Some(id) = &session.id {
            req = req.header(SESSION_ID, id.clone());
        }
        if let Some(version) = &session.protocol {
            req = req.header(PROTOCOL, version.clone());
        }
        if let Some(target) = &session.target {
            req = req.header(TARGET, target.clone());
        }
        req
    }

    async fn withdraw(&self, call: &str) {
        let request = self
            .client
            .delete(format!("{}/{call}", self.cancel_base))
            .bearer_auth(self.token.as_str())
            .timeout(Duration::from_secs(3));
        let _ = request.send().await;
    }

    async fn initialize(&self, frame: &Value) {
        let mut initialize = self.initialize.lock().await;
        let generation = self.session.lock().unwrap().generation;
        if self
            .forward(
                frame,
                None,
                &Session {
                    generation,
                    ..Session::default()
                },
                true,
            )
            .await
            .is_ok()
        {
            let s = self.session.lock().unwrap();
            if s.generation != generation {
                *initialize = Some(frame.clone());
            }
        } else {
            send_error(
                frame,
                "Could not initialize the MCP HTTP server with a supported protocol.",
            );
        }
    }

    async fn initialized(&self, frame: &Value) {
        let session = self.session.lock().unwrap().clone();
        if self.forward(frame, None, &session, true).await.is_ok() {
            self.initialized.send_replace(session.generation);
        }
    }

    async fn send(&self, frame: &Value, call: Option<&str>) {
        let session = self.session.lock().unwrap().clone();
        match self.forward(frame, call, &session, true).await {
            Ok(()) => {}
            Err(TransportError::SessionLost) => {
                self.recover(session.generation).await;
                send_error(frame, "The MCP HTTP session ended before its response.");
            }
            Err(TransportError::Failed) => {
                send_error(frame, "Ember could not complete the MCP HTTP request.")
            }
        }
    }

    async fn recover(&self, generation: u64) {
        let initialize = self.initialize.lock().await;
        let Some(initialize) = initialize.as_ref() else {
            return;
        };
        if self.session.lock().unwrap().generation != generation {
            return;
        }
        // A request whose session ended may already have run. Reconnect without replaying it.
        let fresh = Session {
            generation,
            ..Session::default()
        };
        if self.forward(initialize, None, &fresh, false).await.is_ok()
            && self.session.lock().unwrap().generation != generation
        {
            self.initialized(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
        }
    }

    async fn forward(
        &self,
        frame: &Value,
        call: Option<&str>,
        session: &Session,
        emit: bool,
    ) -> Result<(), TransportError> {
        let expected = request_id(frame);
        let init = frame["method"] == "initialize";
        let mut req = self.request(Method::POST, session).json(frame);
        if let Some(call) = call {
            req = req.header(CALL_ID, call);
        }
        let response = req.send().await.map_err(|_| ())?;
        check_status(&response, session)?;
        if expected.is_none() {
            return Ok(());
        }

        let mut incoming_session = session.clone();
        if init {
            incoming_session.id = response.headers().get(SESSION_ID).cloned();
            incoming_session.target = response.headers().get(TARGET).cloned();
        }
        let mut unsupported = false;
        let mut deliver = |message: Value| {
            let matches_request = expected == message.get("id")
                && (message.get("result").is_some() || message.get("error").is_some());
            if init && matches_request && message.get("result").is_some() {
                let Some(version) = initialize_version(&message) else {
                    unsupported = true;
                    return true;
                };
                let mut new_session = incoming_session.clone();
                new_session.generation = session.generation.wrapping_add(1);
                new_session.protocol = Some(version);
                *self.session.lock().unwrap() = new_session;
            }
            if emit {
                stdout_frame(&message);
            }
            matches_request
        };
        let mut cursor = Cursor::default();
        let matched = match media_type(&response) {
            "application/json" => deliver(json_body(response).await?),
            "text/event-stream" => {
                self.read_reply(response, &incoming_session, &mut cursor, deliver)
                    .await?
            }
            _ => false,
        };
        if matched && !unsupported {
            Ok(())
        } else {
            Err(TransportError::Failed)
        }
    }

    async fn read_reply(
        &self,
        response: reqwest::Response,
        session: &Session,
        cursor: &mut Cursor,
        mut deliver: impl FnMut(Value) -> bool,
    ) -> Result<bool, TransportError> {
        if read_events(response, cursor, &mut deliver).await? {
            return Ok(true);
        }
        for _ in 0..3 {
            let Some(id) = &cursor.id else { break };
            tokio::time::sleep(cursor.retry).await;
            let resumed = self
                .request(Method::GET, session)
                .header(LAST_EVENT_ID, id.clone())
                .send()
                .await
                .map_err(|_| ())?;
            check_status(&resumed, session)?;
            if media_type(&resumed) != "text/event-stream" {
                break;
            }
            if read_events(resumed, cursor, &mut deliver).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn listen(&self) {
        let mut initialized = self.initialized.subscribe();
        loop {
            let generation = *initialized.borrow_and_update();
            let session = self.session.lock().unwrap().clone();
            if generation > 0 && session.generation == generation {
                tokio::select! {
                    _ = initialized.changed() => continue,
                    _ = self.read_notifications(&session) => {}
                }
            }
            if initialized.changed().await.is_err() {
                return;
            }
        }
    }

    async fn read_notifications(&self, session: &Session) {
        let mut cursor = Cursor::default();
        loop {
            let mut req = self.request(Method::GET, session);
            if let Some(id) = &cursor.id {
                req = req.header(LAST_EVENT_ID, id.clone());
            }
            let Ok(response) = req.send().await else {
                return;
            };
            if response.status() != StatusCode::OK || media_type(&response) != "text/event-stream" {
                // Servers may decline an unsolicited stream with 405.
                return;
            }
            let _ = read_events(response, &mut cursor, &mut |message| {
                stdout_frame(&message);
                false
            })
            .await;
            tokio::time::sleep(cursor.retry).await;
        }
    }
}

fn initialize_version(message: &Value) -> Option<HeaderValue> {
    match message.pointer("/result/protocolVersion")?.as_str()? {
        version @ ("2025-03-26" | "2025-06-18" | "2025-11-25") => {
            HeaderValue::from_str(version).ok()
        }
        _ => None,
    }
}

fn check_status(response: &reqwest::Response, session: &Session) -> Result<(), TransportError> {
    match response.status() {
        status if status.is_success() => Ok(()),
        StatusCode::NOT_FOUND if session.id.is_some() => Err(TransportError::SessionLost),
        StatusCode::CONFLICT if session.target.is_some() => Err(TransportError::SessionLost),
        _ => Err(TransportError::Failed),
    }
}

fn media_type(response: &reqwest::Response) -> &str {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim()
}

async fn json_body(mut response: reqwest::Response) -> Result<Value, ()> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        if body.len() + chunk.len() > MAX_FRAME {
            return Err(());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ())
}

struct Cursor {
    id: Option<HeaderValue>,
    retry: Duration,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            id: None,
            retry: RETRY,
        }
    }
}

async fn read_events(
    mut response: reqwest::Response,
    cursor: &mut Cursor,
    mut deliver: impl FnMut(Value) -> bool,
) -> Result<bool, ()> {
    let mut line = Vec::new();
    let mut data = Vec::new();
    let mut event_id = None;
    while let Ok(Some(chunk)) = response.chunk().await {
        for (index, part) in chunk.split(|&b| b == b'\n').enumerate() {
            if index != 0 {
                let field = line.strip_suffix(b"\r").unwrap_or(&line);
                if field.is_empty() {
                    if let Some(id) = event_id.take() {
                        cursor.id = id;
                    }
                    if !data.iter().all(u8::is_ascii_whitespace) {
                        let message: Value = serde_json::from_slice(&data).map_err(|_| ())?;
                        if deliver(message) {
                            return Ok(true);
                        }
                    }
                    data.clear();
                } else if let Some(value) = event_field(field, b"data") {
                    if data.len() + value.len() + 1 > MAX_FRAME {
                        return Err(());
                    }
                    data.extend_from_slice(value);
                    data.push(b'\n');
                } else if let Some(value) = event_field(field, b"id") {
                    if value.is_empty() {
                        event_id = Some(None);
                    } else if let Ok(mut id) = HeaderValue::from_bytes(value) {
                        id.set_sensitive(true);
                        event_id = Some(Some(id));
                    }
                } else if let Some(value) = event_field(field, b"retry") {
                    if let Some(ms) = std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        cursor.retry = Duration::from_millis(ms.max(10));
                    }
                }
                line.clear();
            }
            if line.len() + part.len() > MAX_FRAME {
                return Err(());
            }
            line.extend_from_slice(part);
        }
    }
    Ok(false)
}

fn event_field<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let value = line.strip_prefix(key)?;
    if value.is_empty() {
        return Some(value);
    }
    let value = value.strip_prefix(b":")?;
    Some(value.strip_prefix(b" ").unwrap_or(value))
}
