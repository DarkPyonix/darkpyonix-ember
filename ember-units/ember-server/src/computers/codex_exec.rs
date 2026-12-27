//! Codex's executor on this server, carried out as work on a node (SPEC FR-X9l, FR-A12, #1196).
//!
//! codex app-server attaches a remote executor with `environment/add {environmentId,
//! execServerUrl}` and connects to that URL as a WebSocket client, one JSON-RPC message per Text
//! frame, in the dialect of codex-rs/exec-server-protocol at rust-v0.167.0 (no `"jsonrpc"`
//! field). No codex binary runs on the node (FR-A12): this module serves that protocol inside
//! ember server and turns every request into work for the node (FR-X9b, FR-X9j):
//!
//! ```text
//! codex app-server ──ws://127.0.0.1:<port>/<secret>──▶ CodexExecutor ──ExecStart, Fs*──▶ node
//! ```
//!
//! - `process/start` is an `ExecStart`; its output becomes `process/output` notifications and is
//!   kept for `process/read` (numbered by `seq` from 1, at most [`RETAINED_BYTES`] kept), its exit
//!   becomes `process/exited` and then `process/closed`. `process/write` is stdin,
//!   `process/signal` is SIGINT and `process/terminate` an explicit `Cancel`.
//! - The `fs/*` requests are the file kinds; the node's path policy checks every path, also each
//!   path below a walked or copied directory, because the walk and the copy are done here one
//!   listing at a time.
//! - A request's Codex `sandbox` (a `FileSystemSandboxContext`) is mapped to the work wire's
//!   `Sandbox` ([`map_sandbox`]): an `ExecStart.sandbox` for a process, the `WorkContext.scope` of
//!   every file kind for an `fs/*` request. The node enforces it or refuses the work, so a command
//!   never runs with weaker restrictions than asked. `enforceManagedNetwork` turns the network
//!   off; Codex's managed network proxy, which runs only inside its own executor, is refused.
//!   The environment policy is sent as `ExecStart.env_policy` and applied on the node.
//!
//! The listener is bound to loopback and the path carries a random secret, because codex cannot
//! present a credential. When a connection closes, its running processes are cancelled.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use ember_network::work::client::{ExecEvents, ExecSender, WorkClient, WorkError};
use ember_network::work::{
    exec_event, exec_start, sandbox_path, Argv, EnvInherit, ExecStart, ExitStatus, FileKind, FileReadHead, FileStat,
    FsMkdir, FsRead, FsWrite, PtySize, RefusalCode, Sandbox, SandboxAccess, SandboxPath, SpecialPath, MAX_READ,
};
use ember_platform::types::EnvInfo;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;

/// JSON-RPC error codes, the exec-server's own (`codex-rs/exec-server/src/rpc.rs`).
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const NOT_FOUND: i64 = -32004;
pub const INTERNAL_ERROR: i64 = -32603;

/// Output bytes kept per process for `process/read` (the exec-server's own retention).
pub const RETAINED_BYTES: usize = 1024 * 1024;
/// How long a closed process stays readable before it is forgotten (the exec-server's own).
const CLOSED_RETENTION: Duration = Duration::from_secs(30);
/// SIGINT, for `process/signal`.
const SIGINT: i32 = 2;
/// PTY size for `tty` processes (the protocol carries none).
const PTY: PtySize = PtySize { rows: 24, cols: 80 };
/// Limits of `fs/walk` (the exec-server's own maximums).
const MAX_WALK_DEPTH: usize = 64;
const MAX_WALK_DIRECTORIES: usize = 10_000;
const MAX_WALK_ENTRIES: usize = 100_000;

/// Codex's executor for one session on one computer. Dropping it stops accepting connections
/// and ends every open connection, cancelling the processes it started.
pub struct CodexExecutor {
    url: String,
    task: tokio::task::JoinHandle<()>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for CodexExecutor {
    fn drop(&mut self) {
        self.task.abort();
        let _ = self.stop.send(true);
    }
}

impl CodexExecutor {
    /// Bind a loopback listener and serve Codex's executor protocol, carrying it out on the node
    /// `work` reaches. `env` is the node's recorded environment (FR-X3), for `environment/info`.
    /// Callable from synchronous code that runs inside a Tokio runtime (the session start hook).
    /// Every `process/start` is recorded in `runs` as a run of the session (FR-L18.11).
    pub fn start(
        work: WorkClient,
        env: Option<EnvInfo>,
        runs: Option<crate::runs::RunRecorder>,
    ) -> anyhow::Result<CodexExecutor> {
        let handle = tokio::runtime::Handle::try_current().context("Codex's executor needs a Tokio runtime")?;
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std_listener.set_nonblocking(true)?;
        let addr = std_listener.local_addr()?;
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let path = format!("/{secret}");
        let url = format!("ws://{addr}{path}");
        let listener = {
            let _guard = handle.enter();
            tokio::net::TcpListener::from_std(std_listener)?
        };
        let node = Arc::new(NodeSide { work, env, runs });
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let task = handle.spawn(async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        tracing::warn!("Codex executor accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let path = path.clone();
                let node = node.clone();
                let stopped = stopped.clone();
                tokio::spawn(async move {
                    if let Err(e) = serve(stream, path, node, stopped).await {
                        tracing::debug!("Codex executor connection ended: {e:#}");
                    }
                });
            }
        });
        Ok(CodexExecutor { url, task, stop })
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

/// What every connection to one computer's executor shares.
struct NodeSide {
    work: WorkClient,
    env: Option<EnvInfo>,
    /// Records each process as a run of the session (FR-L18.11).
    runs: Option<crate::runs::RunRecorder>,
}

// The handshake callback's signature is fixed by tungstenite, error type included.
#[allow(clippy::result_large_err)]
/// Serve one connection until codex closes it or the executor stops (`stopped` turns true or its
/// sender is gone); either way the processes the connection started are cancelled.
async fn serve(
    stream: TcpStream,
    path: String,
    node: Arc<NodeSide>,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let check = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().path() == path {
            Ok(resp)
        } else {
            let mut err = ErrorResponse::new(Some("not found".into()));
            *err.status_mut() = StatusCode::NOT_FOUND;
            Err(err)
        }
    };
    let ws = tokio_tungstenite::accept_hdr_async(stream, check).await?;
    let (mut sink, mut source) = ws.split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if sink.send(Message::text(message.to_string())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let conn = Arc::new(Connection {
        node,
        out,
        session_id: uuid::Uuid::new_v4().to_string(),
        processes: Mutex::new(HashMap::new()),
        handles: Mutex::new(HashMap::new()),
    });
    let ended = loop {
        let next = tokio::select! {
            next = source.next() => next,
            _ = stopped.wait_for(|stop| *stop) => break Ok(()),
        };
        let text = match next {
            None => break Ok(()),
            Some(Err(e)) => break Err(anyhow::Error::from(e)),
            Some(Ok(Message::Text(t))) => t.as_str().to_owned(),
            Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
            Some(Ok(Message::Close(_))) => break Ok(()),
            Some(Ok(_)) => continue,
        };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            conn.dispatch(line);
        }
    };
    conn.cancel_all().await;
    writer.abort();
    ended
}

/// A JSON-RPC error answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError { code, message: message.into() }
    }
}

/// How a node's refusal reads to codex: `ENOENT` is not found (codex maps it to
/// `io::ErrorKind::NotFound`), a path or argument the caller got wrong an invalid request.
pub fn work_error(e: WorkError) -> RpcError {
    let code = if is_missing(&e) {
        NOT_FOUND
    } else if matches!(e.code(), Some(RefusalCode::ForbiddenPath | RefusalCode::BadRequest)) {
        INVALID_REQUEST
    } else if e.code() == Some(RefusalCode::SandboxUnavailable) {
        // As codex's own executor answers a sandbox it cannot prepare.
        INVALID_PARAMS
    } else {
        INTERNAL_ERROR
    };
    RpcError::new(code, e.to_string())
}

type RpcResult = Result<Value, RpcError>;

fn params_of<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value).map_err(|e| RpcError::new(INVALID_PARAMS, e.to_string()))
}

// ---------------------------------------------------------------------------------------------
// Paths

/// The absolute path a `file:` URI names (`file:///a/b`, `file://localhost/a/b`, and
/// `file:///C:/a` for a Windows node), percent-decoded. A trailing `/` is dropped.
pub fn uri_to_path(uri: &str) -> Result<String, RpcError> {
    let bad = |why: &str| RpcError::new(INVALID_PARAMS, format!("`{uri}` is not a file URI: {why}"));
    let rest = uri.strip_prefix("file://").ok_or_else(|| bad("no file:// scheme"))?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return Err(bad("a host other than localhost"));
    }
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = rest.get(i + 1..i + 3).ok_or_else(|| bad("a cut escape"))?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| bad("a bad escape"))?;
            decoded.push(byte);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let mut path = String::from_utf8(decoded).map_err(|_| bad("not UTF-8"))?;
    if path.contains('\0') {
        return Err(bad("a NUL byte"));
    }
    // `/C:/x` is the Windows path `C:/x`.
    let b = path.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        path.remove(0);
    }
    while path.len() > 1 && path.ends_with('/') && !path.ends_with(":/") {
        path.pop();
    }
    Ok(path)
}

/// The `file:` URI of an absolute node path (`\` read as `/` for a Windows path).
pub fn path_to_uri(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut out = String::from("file://");
    if !path.starts_with('/') {
        out.push('/');
    }
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' | b'@' | b'+' | b'=' | b',' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') || dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn kind(stat: &FileStat) -> FileKind {
    FileKind::try_from(stat.kind).unwrap_or(FileKind::Unspecified)
}

// ---------------------------------------------------------------------------------------------
// Sandboxes

/// A Codex `FileSystemSandboxContext` on the wire (codex-rs/file-system at rust-v0.167.0,
/// `WireFileSystemSandboxContext`): the permissions and the paths they are read against.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexSandbox {
    permissions: Profile,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    policy_context: Option<PolicyContext>,
    #[serde(default)]
    workspace_roots: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyContext {
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    workspace_roots: Vec<String>,
}

/// `ExecPermissionProfile`.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Profile {
    Managed { file_system: FileSystem, network: Network },
    Disabled,
    External { network: Network },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum FileSystem {
    Restricted { entries: Vec<Entry> },
    Unrestricted,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Network {
    Restricted,
    Enabled,
}

#[derive(Deserialize)]
struct Entry {
    path: EntryPath,
    access: Access,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Access {
    Read,
    Write,
    #[serde(alias = "none")]
    Deny,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum EntryPath {
    Path { path: String },
    GlobPattern { pattern: String },
    Special { value: Special },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Special {
    Root,
    Minimal,
    #[serde(alias = "current_working_directory")]
    ProjectRoots {
        #[serde(default)]
        subpath: Option<String>,
    },
    Tmpdir,
    SlashTmp,
    #[serde(other)]
    Unknown,
}

/// The whole filesystem readable and writable: `/` stands for every root, each drive root on
/// a Windows node.
fn everything(network: bool) -> Sandbox {
    Sandbox { read_all: true, paths: vec![path_entry("/".into(), SandboxAccess::Write)], network, deny_read_globs: Vec::new() }
}

fn path_entry(path: String, access: SandboxAccess) -> SandboxPath {
    SandboxPath { target: Some(sandbox_path::Target::Path(path)), access: access as i32 }
}

fn special_entry(special: SpecialPath, access: SandboxAccess) -> SandboxPath {
    SandboxPath { target: Some(sandbox_path::Target::Special(special as i32)), access: access as i32 }
}

fn is_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with('/') || path.starts_with('\\') || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'))
}

/// The work wire's sandbox for a Codex sandbox (SPEC FR-X9l, design (b)), or `None` when it
/// asks for none (`disabled`). `fallback_cwd` is the process cwd, which Codex's executor reads
/// project roots against when the context names no cwd. An entry this cannot map exactly is
/// refused, never dropped.
pub fn map_sandbox(sandbox: CodexSandbox, fallback_cwd: Option<&str>) -> Result<Option<Sandbox>, RpcError> {
    let refuse = |why: String| RpcError::new(INVALID_REQUEST, why);
    let (entries, network) = match sandbox.permissions {
        Profile::Disabled => return Ok(None),
        Profile::External { network } | Profile::Managed { file_system: FileSystem::Unrestricted, network } => {
            return Ok(Some(everything(network == Network::Enabled)))
        }
        Profile::Managed { file_system: FileSystem::Restricted { entries }, network } => (entries, network),
    };
    let context = sandbox.policy_context.unwrap_or(PolicyContext { cwd: None, workspace_roots: Vec::new() });
    let cwd = match context.cwd.or(sandbox.cwd) {
        Some(uri) => Some(uri_to_path(&uri)?),
        None => fallback_cwd.map(str::to_string),
    };
    let roots = if context.workspace_roots.is_empty() { sandbox.workspace_roots } else { context.workspace_roots };
    let roots: Vec<String> = match roots.is_empty() {
        false => roots.iter().map(|uri| uri_to_path(uri)).collect::<Result<_, _>>()?,
        true => cwd.iter().cloned().collect(),
    };
    let mut out = Sandbox { network: network == Network::Enabled, ..Default::default() };
    for entry in entries {
        let access = match entry.access {
            Access::Read => SandboxAccess::Read,
            Access::Write => SandboxAccess::Write,
            Access::Deny => SandboxAccess::Deny,
        };
        match entry.path {
            EntryPath::Path { path } => out.paths.push(path_entry(uri_to_path(&path)?, access)),
            EntryPath::GlobPattern { pattern } => {
                if entry.access != Access::Deny {
                    return Err(refuse(format!("a sandbox glob `{pattern}` that grants access; Codex allows only deny globs")));
                }
                // A relative pattern is read against the policy cwd, as Codex reads it.
                let pattern = match (&cwd, is_absolute(&pattern)) {
                    (Some(cwd), false) => join(cwd, &pattern),
                    _ => pattern,
                };
                out.deny_read_globs.push(pattern);
            }
            EntryPath::Special { value } => match value {
                Special::Root => match entry.access {
                    Access::Read => out.read_all = true,
                    Access::Write => {
                        out.read_all = true;
                        out.paths.push(path_entry("/".into(), SandboxAccess::Write));
                    }
                    Access::Deny => out.paths.push(path_entry("/".into(), SandboxAccess::Deny)),
                },
                Special::Minimal => out.paths.push(special_entry(SpecialPath::Minimal, access)),
                Special::Tmpdir => out.paths.push(special_entry(SpecialPath::Tmpdir, access)),
                Special::SlashTmp => out.paths.push(special_entry(SpecialPath::SlashTmp, access)),
                Special::ProjectRoots { subpath } => {
                    if roots.is_empty() {
                        return Err(refuse("a sandbox `:project_roots` entry with no cwd or workspace root to read it against".into()));
                    }
                    for root in &roots {
                        let path = match subpath.as_deref() {
                            Some(sub) if !sub.is_empty() => join(root, sub),
                            _ => root.clone(),
                        };
                        out.paths.push(path_entry(path, access));
                    }
                }
                Special::Unknown => return Err(refuse("a sandbox special path this executor does not know".into())),
            },
        }
    }
    protect_metadata(&mut out);
    Ok(Some(out))
}

/// Codex's protected metadata names (codex-rs protocol `PROTECTED_METADATA_PATH_NAMES`).
pub const PROTECTED_METADATA: [&str; 4] = [".git", ".agents", ".codex", ".aws"];

/// Keeps the protected metadata of every writable root read-only, as Codex's own sandbox does
/// (`metadata_write_denial`, `default_read_only_subpaths_for_writable_root`): a read entry for
/// each name below each writable path, unless the sandbox already names that path. The most
/// specific entry decides, so a write entry at or below one of them still allows it.
fn protect_metadata(sandbox: &mut Sandbox) {
    let named = |sandbox: &Sandbox, path: &str| {
        sandbox.paths.iter().any(|e| matches!(&e.target, Some(sandbox_path::Target::Path(p)) if p == path))
    };
    let writable: Vec<String> = sandbox
        .paths
        .iter()
        .filter(|e| e.access == SandboxAccess::Write as i32)
        .filter_map(|e| match &e.target {
            Some(sandbox_path::Target::Path(p)) if p != "/" => Some(p.clone()),
            _ => None,
        })
        .collect();
    for root in writable {
        for name in PROTECTED_METADATA {
            let path = join(&root, name);
            if !named(sandbox, &path) {
                sandbox.paths.push(path_entry(path, SandboxAccess::Read));
            }
        }
    }
}

/// The work wire's scope for an `fs/*` request's `sandbox`, if it carries one.
fn file_scope(params: &Value) -> Result<Option<Sandbox>, RpcError> {
    match params.get("sandbox") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => map_sandbox(params_of(value.clone())?, None),
    }
}

/// `sandboxType` of a process started on a node of `os` (`std::env::consts::OS`): the mechanism
/// the node's enforcer uses there.
fn sandbox_type(os: Option<&str>) -> &'static str {
    match os {
        Some("macos") => "macosSeatbelt",
        Some("linux") => "linuxSeccomp",
        Some("windows") => "windowsRestrictedToken",
        _ => "none",
    }
}

// ---------------------------------------------------------------------------------------------
// A connection

struct Connection {
    node: Arc<NodeSide>,
    out: mpsc::UnboundedSender<Value>,
    session_id: String,
    processes: Mutex<HashMap<String, Arc<Process>>>,
    /// The `fs/open` handles.
    handles: Mutex<HashMap<String, OpenFile>>,
}

/// What an `fs/open` handle reads: the node keeps no file open between two works.
#[derive(Clone)]
struct OpenFile {
    path: String,
    /// The scope it was opened in; every block is read in it.
    scope: Option<Sandbox>,
    opened: FileVersion,
}

/// Tells whether two reads were of the same, unchanged file.
#[derive(Debug, Clone, Copy)]
struct FileVersion {
    size: u64,
    mtime_ms: Option<u64>,
    /// `None` from a Windows node, or a node that does not send it with a read.
    ino: Option<u64>,
}

impl FileVersion {
    fn of_stat(stat: &FileStat) -> Self {
        Self { size: stat.size, mtime_ms: stat.mtime_ms, ino: stat.ino }
    }

    fn of_read(head: &FileReadHead) -> Self {
        Self { size: head.size, mtime_ms: head.mtime_ms, ino: head.ino }
    }

    /// An error that names `path` unless `now` is still this version.
    fn check(&self, now: FileVersion, path: &str) -> Result<(), RpcError> {
        let replaced = matches!((self.ino, now.ino), (Some(was), Some(is)) if was != is);
        if replaced || self.size != now.size || self.mtime_ms != now.mtime_ms {
            return Err(RpcError::new(INTERNAL_ERROR, format!("{path} changed while it was read; read it again from the start")));
        }
        Ok(())
    }
}

impl Connection {
    fn send(&self, message: Value) {
        let _ = self.out.send(message);
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({ "method": method, "params": params }));
    }

    fn answer(&self, id: Value, result: RpcResult) {
        self.send(match result {
            Ok(result) => json!({ "id": id, "result": result }),
            Err(e) => json!({ "id": id, "error": { "code": e.code, "message": e.message } }),
        });
    }

    /// One client line: a request runs on its own task; a notification (`initialized`) and a
    /// response need nothing.
    fn dispatch(self: &Arc<Self>, line: &str) {
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return self.answer(json!(-1), Err(RpcError::new(INVALID_REQUEST, format!("malformed JSON-RPC message: {e}"))))
            }
        };
        let (Some(method), Some(id)) = (value.get("method").and_then(Value::as_str), value.get("id")) else {
            return;
        };
        let method = method.to_owned();
        let id = id.clone();
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let conn = self.clone();
        tokio::spawn(async move {
            if method == "process/start" {
                // Answered inside, before any output of the process is sent.
                return conn.process_start(id, params).await;
            }
            let result = conn.call(&method, params).await;
            conn.answer(id, result);
        });
    }

    async fn call(self: &Arc<Self>, method: &str, params: Value) -> RpcResult {
        match method {
            "initialize" => Ok(json!({ "sessionId": self.session_id, "environmentInfo": self.environment_info() })),
            "environment/info" => Ok(self.environment_info()),
            "environment/status" => Ok(json!({ "status": "ready" })),
            "process/read" => self.process_read(params).await,
            "process/write" => self.process_write(params).await,
            "process/signal" => self.process_signal(params).await,
            "process/terminate" => self.process_terminate(params).await,
            "capabilityRoots/discoverV1" => discover_v1(params),
            "fs/watchMissing" => Ok(json!({ "watching": false })),
            "fs/close" => {
                let p: HandleParams = params_of(params)?;
                self.handles.lock().unwrap().remove(&p.handle_id);
                Ok(json!({}))
            }
            "fs/readBlock" => self.fs_read_block(params).await,
            m if m.starts_with("fs/") && m != "fs/writeBlock" => {
                let scope = file_scope(&params)?;
                self.fs(m, params, scope).await
            }
            other => Err(RpcError::new(METHOD_NOT_FOUND, format!("Ember's executor does not serve `{other}`"))),
        }
    }

    /// The node as `environment/info` describes it: from its recorded environment, with no
    /// optional capability, so codex sends none of the requests they gate.
    fn environment_info(&self) -> Value {
        let env = self.node.env.as_ref();
        let shell = env.and_then(|e| e.shell.clone()).unwrap_or_else(|| "/bin/sh".into());
        let name = shell.rsplit(['/', '\\']).next().unwrap_or("sh").trim_end_matches(".exe").to_string();
        let mut info = json!({
            "shell": { "name": name, "path": shell },
            "executorVersion": "0.0.0",
            "capabilities": {
                "networkProxyLaunch": false,
                "capabilityDiscoverySandbox": false,
                "capabilityDiscoveryV2": false,
                "environmentConfigRead": false,
                "httpHeaderEnvVars": false,
                "sandboxedFileStreaming": false,
                "fileWriteStreaming": false,
                "shellSnapshotV2": false,
                "windowsMxc": false
            }
        });
        if let Some(env) = env {
            info["platformOs"] = json!(env.os);
            if let Some(home) = &env.home {
                info["userHomeDir"] = json!(path_to_uri(&home.to_string_lossy()));
            }
        }
        info
    }

    // -----------------------------------------------------------------------------------------
    // Processes

    fn process(&self, id: &str) -> Result<Arc<Process>, RpcError> {
        self.processes
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| RpcError::new(INVALID_REQUEST, format!("unknown process id {id}")))
    }

    async fn process_start(self: Arc<Self>, id: Value, params: Value) {
        let started = self.start_exec(params).await;
        let (process_id, process, events, sandboxed) = match started {
            Ok(started) => started,
            Err(e) => return self.answer(id, Err(e)),
        };
        let sandbox_type = match sandboxed {
            true => sandbox_type(self.node.env.as_ref().map(|env| env.os.as_str())),
            false => "none",
        };
        self.answer(id, Ok(json!({ "processId": process_id, "sandboxType": sandbox_type })));
        tokio::spawn(self.pump(process_id, process, events));
    }

    /// Starts the process on the node: its id, the process, its events, and whether it runs
    /// sandboxed.
    async fn start_exec(&self, params: Value) -> Result<(String, Arc<Process>, ExecEvents, bool), RpcError> {
        let p: StartParams = params_of(params)?;
        if p.managed_network.is_some() || p.network_proxy.is_some() {
            return Err(RpcError::new(
                INVALID_REQUEST,
                "Codex's managed network proxy runs only inside Codex's own executor, so a process that asks for it does not run on this node",
            ));
        }
        let cwd = uri_to_path(&p.cwd)?;
        let mut sandbox = match p.sandbox {
            Some(sandbox) => map_sandbox(sandbox, Some(&cwd))?,
            None => None,
        };
        if p.enforce_managed_network {
            // Managed networking with no details fails closed, as Codex reads it: no network.
            sandbox.get_or_insert_with(|| everything(false)).network = false;
        }
        if p.argv.is_empty() {
            return Err(RpcError::new(INVALID_PARAMS, "argv is empty"));
        }
        if self.processes.lock().unwrap().contains_key(&p.process_id) {
            return Err(RpcError::new(INVALID_REQUEST, format!("process id {} already exists", p.process_id)));
        }
        let env_policy = p.env_policy.map(|policy| ember_network::work::EnvPolicy {
            inherit: match policy.inherit {
                Inherit::All => EnvInherit::All,
                Inherit::Core => EnvInherit::Core,
                Inherit::None => EnvInherit::None,
            } as i32,
            ignore_default_excludes: policy.ignore_default_excludes,
            exclude: policy.exclude,
            include_only: policy.include_only,
            set: policy.set,
        });
        let sandboxed = sandbox.is_some();
        let (command, run_cwd) = (p.argv.clone(), cwd.clone());
        let start = ExecStart {
            program: Some(exec_start::Program::Argv(Argv { args: p.argv })),
            cwd,
            // With a policy the node builds the environment and adds these on top; without one
            // the process gets exactly these.
            env_clear: env_policy.is_none(),
            env: p.env,
            pty: p.tty.then_some(PTY),
            sandbox,
            env_policy,
            ..Default::default()
        };
        let exec = self.node.work.exec(start).await.map_err(work_error)?;
        let (sender, events) = exec.into_split();
        let stdin_open = p.tty || p.pipe_stdin;
        if !stdin_open {
            let _ = sender.close_stdin().await;
        }
        let run = self.node.runs.as_ref().map(|runs| runs.start(command, &run_cwd));
        let process = Arc::new(Process {
            sender,
            run,
            tty: p.tty,
            state: Mutex::new(ProcessState { next_seq: 1, stdin_open, ..Default::default() }),
            changed: Notify::new(),
        });
        let taken = {
            let mut processes = self.processes.lock().unwrap();
            let taken = processes.contains_key(&p.process_id);
            if !taken {
                processes.insert(p.process_id.clone(), process.clone());
            }
            taken
        };
        if taken {
            let _ = process.sender.cancel().await;
            return Err(RpcError::new(INVALID_REQUEST, format!("process id {} already exists", p.process_id)));
        }
        Ok((p.process_id, process, events, sandboxed))
    }

    /// Carries the node's exec events to codex until the exit, then forgets the process after
    /// [`CLOSED_RETENTION`].
    async fn pump(self: Arc<Self>, id: String, process: Arc<Process>, mut events: ExecEvents) {
        let (code, failure, status) = loop {
            match events.recv().await {
                Ok(Some(exec_event::Kind::Stdout(o))) => self.output(&id, &process, false, o.data),
                Ok(Some(exec_event::Kind::Stderr(o))) => self.output(&id, &process, true, o.data),
                Ok(Some(exec_event::Kind::Started(_))) => {}
                Ok(Some(exec_event::Kind::Exit(status))) => break (exit_code(&status), None, Some(status)),
                Ok(Some(exec_event::Kind::Error(message))) => break (-1, Some(message), None),
                Ok(None) if process.terminated() => break (137, None, None),
                Ok(None) => break (-1, Some("the node ended the command's stream without an exit".into()), None),
                Err(e) => break (-1, Some(e.to_string()), None),
            }
        };
        if let Some(run) = &process.run {
            match &status {
                Some(status) => run.exit(status.code, status.signal),
                None => run.exit(None, None),
            }
        }
        let seq = process.record(|st| {
            st.exit_code = Some(code);
            st.failure = failure;
        });
        self.notify("process/exited", json!({ "processId": id, "seq": seq, "exitCode": code, "sandboxDenied": false }));
        let seq = process.record(|st| st.closed = true);
        self.notify("process/closed", json!({ "processId": id, "seq": seq }));
        tokio::time::sleep(CLOSED_RETENTION).await;
        let mut processes = self.processes.lock().unwrap();
        if processes.get(&id).is_some_and(|p| Arc::ptr_eq(p, &process)) {
            processes.remove(&id);
        }
    }

    fn output(&self, id: &str, process: &Process, stderr: bool, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        let stream = if process.tty {
            "pty"
        } else if stderr {
            "stderr"
        } else {
            "stdout"
        };
        let chunk = BASE64.encode(&data);
        if let Some(run) = &process.run {
            run.output(&data);
        }
        let seq = process.record(|st| {
            st.retained += data.len();
            st.chunks.push_back(Chunk { seq: st.next_seq, stream, data });
            while st.retained > RETAINED_BYTES && st.chunks.len() > 1 {
                if let Some(old) = st.chunks.pop_front() {
                    st.retained -= old.data.len();
                }
            }
        });
        self.notify("process/output", json!({ "processId": id, "seq": seq, "stream": stream, "chunk": chunk }));
    }

    async fn process_read(&self, params: Value) -> RpcResult {
        let p: ReadParams = params_of(params)?;
        let process = self.process(&p.process_id)?;
        let after = p.after_seq.unwrap_or(0);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(p.wait_ms.unwrap_or(0));
        loop {
            let notified = process.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (response, ready) = {
                let st = process.state.lock().unwrap();
                let mut chunks = Vec::new();
                let mut total = 0usize;
                let mut next_seq = st.next_seq;
                for chunk in st.chunks.iter().filter(|c| c.seq > after) {
                    if let Some(max) = p.max_bytes {
                        if !chunks.is_empty() && total + chunk.data.len() > max {
                            next_seq = chunk.seq;
                            break;
                        }
                    }
                    total += chunk.data.len();
                    chunks.push(json!({ "seq": chunk.seq, "stream": chunk.stream, "chunk": BASE64.encode(&chunk.data) }));
                }
                let new_terminal = st.exit_code.is_some() && after < st.next_seq.saturating_sub(1);
                let ready = !chunks.is_empty() || st.closed || new_terminal;
                let response = json!({
                    "chunks": chunks,
                    "nextSeq": next_seq,
                    "exited": st.exit_code.is_some(),
                    "exitCode": st.exit_code,
                    "closed": st.closed,
                    "failure": st.failure,
                    "sandboxDenied": false
                });
                (response, ready)
            };
            if ready || tokio::time::Instant::now() >= deadline {
                return Ok(response);
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    async fn process_write(&self, params: Value) -> RpcResult {
        let p: WriteParams = params_of(params)?;
        let Ok(process) = self.process(&p.process_id) else {
            return Ok(json!({ "status": "unknownProcess" }));
        };
        let data = BASE64.decode(p.chunk.as_bytes()).map_err(|e| RpcError::new(INVALID_PARAMS, e.to_string()))?;
        {
            let st = process.state.lock().unwrap();
            if !st.stdin_open || st.exit_code.is_some() {
                return Ok(json!({ "status": "stdinClosed" }));
            }
        }
        match process.sender.stdin(&data).await {
            Ok(()) => Ok(json!({ "status": "accepted" })),
            Err(_) => Ok(json!({ "status": "stdinClosed" })),
        }
    }

    async fn process_signal(&self, params: Value) -> RpcResult {
        let p: SignalParams = params_of(params)?;
        if p.signal != "interrupt" {
            return Err(RpcError::new(INVALID_PARAMS, format!("unknown signal `{}`", p.signal)));
        }
        let process = self.process(&p.process_id)?;
        process.sender.signal(SIGINT).await.map_err(work_error)?;
        Ok(json!({}))
    }

    async fn process_terminate(&self, params: Value) -> RpcResult {
        let p: ProcessParams = params_of(params)?;
        let Ok(process) = self.process(&p.process_id) else {
            return Ok(json!({ "running": false }));
        };
        {
            let mut st = process.state.lock().unwrap();
            if st.exit_code.is_some() {
                return Ok(json!({ "running": false }));
            }
            st.terminated = true;
        }
        process.sender.cancel().await.map_err(work_error)?;
        Ok(json!({ "running": true }))
    }

    /// The connection closed: cancel what still runs, since nobody reads it any more.
    async fn cancel_all(&self) {
        let running: Vec<Arc<Process>> = self.processes.lock().unwrap().values().cloned().collect();
        for process in running {
            let live = {
                let mut st = process.state.lock().unwrap();
                st.terminated = true;
                st.exit_code.is_none()
            };
            if live {
                let _ = process.sender.cancel().await;
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Files

    /// An `fs/*` request as file work, every unit in `scope` when the request has a sandbox.
    async fn fs(&self, method: &str, params: Value, scope: Option<Sandbox>) -> RpcResult {
        let work = &self.node.work.scoped(scope.clone());
        match method {
            "fs/readFile" => {
                let p: PathParams = params_of(params)?;
                let path = uri_to_path(&p.path)?;
                if p.follow_symlinks == Some(false) && kind(&work.fs_lstat(path.clone()).await.map_err(work_error)?) == FileKind::Symlink {
                    return Err(RpcError::new(INVALID_REQUEST, format!("{path} is a symbolic link and followSymlinks is false")));
                }
                let data = read_whole(work, &path).await?;
                Ok(json!({ "dataBase64": BASE64.encode(data) }))
            }
            "fs/writeFile" => {
                let p: WriteFileParams = params_of(params)?;
                let path = uri_to_path(&p.path)?;
                let data = BASE64.decode(p.data_base64.as_bytes()).map_err(|e| RpcError::new(INVALID_PARAMS, e.to_string()))?;
                work.fs_write(FsWrite { path, ..Default::default() }, &data).await.map_err(work_error)?;
                Ok(json!({}))
            }
            "fs/createDirectory" => {
                let p: RecursiveParams = params_of(params)?;
                let path = uri_to_path(&p.path)?;
                work.fs_mkdir(FsMkdir { path, parents: p.recursive.unwrap_or(true), mode: None }).await.map_err(work_error)?;
                Ok(json!({}))
            }
            "fs/getMetadata" => {
                let p: PathParams = params_of(params)?;
                let path = uri_to_path(&p.path)?;
                let link = work.fs_lstat(path.clone()).await.map_err(work_error)?;
                let is_symlink = kind(&link) == FileKind::Symlink;
                let stat = if is_symlink && p.follow_symlinks != Some(false) {
                    work.fs_stat(path).await.map_err(work_error)?
                } else {
                    link
                };
                let modified = stat.mtime_ms.unwrap_or(0) as i64;
                Ok(json!({
                    "isDirectory": kind(&stat) == FileKind::Dir,
                    "isFile": kind(&stat) == FileKind::File,
                    "isSymlink": is_symlink,
                    "size": stat.size,
                    // The work wire has no birth time; the status change time is the nearest.
                    "createdAtMs": stat.ctime_ms.map(|t| t as i64).unwrap_or(modified),
                    "modifiedAtMs": modified
                }))
            }
            "fs/canonicalize" => {
                let p: PathParams = params_of(params)?;
                let stat = work.fs_stat(uri_to_path(&p.path)?).await.map_err(work_error)?;
                Ok(json!({ "path": path_to_uri(&stat.path) }))
            }
            "fs/readDirectory" => {
                let p: PathParams = params_of(params)?;
                let listing = work.fs_list(uri_to_path(&p.path)?).await.map_err(work_error)?;
                let entries: Vec<Value> = listing
                    .entries
                    .iter()
                    .map(|e| {
                        let k = FileKind::try_from(e.kind).unwrap_or(FileKind::Unspecified);
                        json!({ "fileName": e.name, "isDirectory": k == FileKind::Dir, "isFile": k == FileKind::File })
                    })
                    .collect();
                Ok(json!({ "entries": entries }))
            }
            "fs/walk" => {
                let p: WalkParams = params_of(params)?;
                walk(work, &uri_to_path(&p.path)?, &p.options).await
            }
            "fs/remove" => {
                let p: RemoveParams = params_of(params)?;
                let path = uri_to_path(&p.path)?;
                match work.fs_remove(path, p.recursive.unwrap_or(true)).await {
                    Err(e) if p.force.unwrap_or(true) && is_missing(&e) => Ok(json!({})),
                    Err(e) => Err(work_error(e)),
                    Ok(()) => Ok(json!({})),
                }
            }
            "fs/copy" => {
                let p: CopyParams = params_of(params)?;
                copy(work, &uri_to_path(&p.source_path)?, &uri_to_path(&p.destination_path)?, p.recursive).await?;
                Ok(json!({}))
            }
            "fs/open" => {
                let p: OpenParams = params_of(params)?;
                if p.mode.as_deref().unwrap_or("read") != "read" {
                    return Err(RpcError::new(INVALID_REQUEST, "Ember's executor does not support writable file streams"));
                }
                let path = uri_to_path(&p.path)?;
                let stat = work.fs_stat(path.clone()).await.map_err(work_error)?;
                if kind(&stat) != FileKind::File {
                    return Err(RpcError::new(INVALID_REQUEST, format!("{path} is not a regular file")));
                }
                let file = OpenFile { path, scope, opened: FileVersion::of_stat(&stat) };
                self.handles.lock().unwrap().insert(p.handle_id.clone(), file);
                Ok(json!({ "handleId": p.handle_id }))
            }
            other => Err(RpcError::new(METHOD_NOT_FOUND, format!("Ember's executor does not serve `{other}`"))),
        }
    }

    async fn fs_read_block(&self, params: Value) -> RpcResult {
        let p: ReadBlockParams = params_of(params)?;
        let file = self
            .handles
            .lock()
            .unwrap()
            .get(&p.handle_id)
            .cloned()
            .ok_or_else(|| RpcError::new(INVALID_REQUEST, format!("unknown file handle {}", p.handle_id)))?;
        let read = FsRead { path: file.path.clone(), offset: p.offset, len: Some(p.len as u64), hash: false };
        let read = self.node.work.scoped(file.scope).fs_read(read).await.map_err(work_error)?;
        file.opened.check(FileVersion::of_read(&read.head), &file.path)?;
        Ok(json!({ "chunk": BASE64.encode(&read.data), "eof": read.head.eof }))
    }
}

/// The node refused because the path does not exist.
fn is_missing(e: &WorkError) -> bool {
    e.code() == Some(RefusalCode::NotFound) || e.errno() == Some("ENOENT")
}

/// The whole file, read in ranges of at most [`MAX_READ`]; an error when it changed between two.
async fn read_whole(work: &WorkClient, path: &str) -> Result<Vec<u8>, RpcError> {
    let mut data = Vec::new();
    let mut first: Option<FileVersion> = None;
    loop {
        let read = FsRead { path: path.to_string(), offset: data.len() as u64, len: Some(MAX_READ), hash: false };
        let read = work.fs_read(read).await.map_err(work_error)?;
        let now = FileVersion::of_read(&read.head);
        first.get_or_insert(now).check(now, path)?;
        let empty = read.data.is_empty();
        data.extend_from_slice(&read.data);
        if read.head.eof || empty {
            return Ok(data);
        }
    }
}

/// `fs/walk` as listings, breadth first, each name sorted, within the request's limits. A
/// symbolic link is followed only to a directory and only when asked; a directory reached twice
/// (by its canonical path) is not entered again.
async fn walk(work: &WorkClient, root: &str, options: &WalkOptions) -> RpcResult {
    if options.max_directories == 0 || options.max_entries == 0 {
        return Err(RpcError::new(INVALID_REQUEST, "filesystem walk limits must be greater than zero"));
    }
    if options.max_depth > MAX_WALK_DEPTH || options.max_directories > MAX_WALK_DIRECTORIES || options.max_entries > MAX_WALK_ENTRIES {
        return Err(RpcError::new(INVALID_REQUEST, "filesystem walk limits exceed the maximums"));
    }
    let empty = json!({ "entries": [], "errors": [], "truncated": false });
    let link = work.fs_lstat(root.to_string()).await.map_err(work_error)?;
    let root_stat = if kind(&link) == FileKind::Symlink {
        if !options.follow_directory_symlinks {
            return Ok(empty);
        }
        work.fs_stat(root.to_string()).await.map_err(work_error)?
    } else {
        link
    };
    if kind(&root_stat) != FileKind::Dir {
        return Ok(empty);
    }
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut visited = HashSet::from([root_stat.path.clone()]);
    let mut queue = VecDeque::from([(root.to_string(), 0usize)]);
    let mut directories = 1usize;
    let mut seen = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        let listing = match work.fs_list(dir.clone()).await {
            Ok(listing) => listing,
            Err(e) => {
                errors.push(json!({ "path": path_to_uri(&dir), "message": e.to_string() }));
                continue;
            }
        };
        for entry in listing.entries {
            if seen == options.max_entries {
                return Ok(json!({ "entries": entries, "errors": errors, "truncated": true }));
            }
            seen += 1;
            let path = join(&dir, &entry.name);
            let mut k = FileKind::try_from(entry.kind).unwrap_or(FileKind::Unspecified);
            let mut canonical = None;
            if k == FileKind::Symlink {
                if !options.follow_directory_symlinks {
                    continue;
                }
                match work.fs_stat(path.clone()).await {
                    Ok(stat) if kind(&stat) == FileKind::Dir => {
                        k = FileKind::Dir;
                        canonical = Some(stat.path);
                    }
                    Ok(_) => continue,
                    Err(e) => {
                        errors.push(json!({ "path": path_to_uri(&path), "message": e.to_string() }));
                        continue;
                    }
                }
            }
            let kind_name = match k {
                FileKind::Dir => "directory",
                FileKind::File => "file",
                _ => continue,
            };
            entries.push(json!({ "path": path_to_uri(&path), "kind": kind_name }));
            if k != FileKind::Dir || depth >= options.max_depth {
                continue;
            }
            if options.prune_hidden_directories && entry.name.starts_with('.') {
                continue;
            }
            let identity = canonical.unwrap_or_else(|| path.clone());
            if !visited.insert(identity) {
                continue;
            }
            if directories == options.max_directories {
                return Ok(json!({ "entries": entries, "errors": errors, "truncated": true }));
            }
            directories += 1;
            queue.push_back((path, depth + 1));
        }
    }
    Ok(json!({ "entries": entries, "errors": errors, "truncated": false }))
}

/// `fs/copy`: a file by reading and writing it; with `recursive`, a directory by recreating it
/// one listing at a time (symbolic links copied as links).
async fn copy(work: &WorkClient, from: &str, to: &str, recursive: bool) -> Result<(), RpcError> {
    let top = work.fs_lstat(from.to_string()).await.map_err(work_error)?;
    match kind(&top) {
        FileKind::Dir if !recursive => Err(RpcError::new(INVALID_REQUEST, format!("{from} is a directory and recursive is false"))),
        FileKind::Dir => {
            let mut queue = VecDeque::from([(from.to_string(), to.to_string())]);
            while let Some((src, dst)) = queue.pop_front() {
                work.fs_mkdir(FsMkdir { path: dst.clone(), parents: true, mode: None }).await.map_err(work_error)?;
                for entry in work.fs_list(src.clone()).await.map_err(work_error)?.entries {
                    let (s, d) = (join(&src, &entry.name), join(&dst, &entry.name));
                    match FileKind::try_from(entry.kind).unwrap_or(FileKind::Unspecified) {
                        FileKind::Dir => queue.push_back((s, d)),
                        FileKind::Symlink => {
                            let link = work.fs_readlink(s).await.map_err(work_error)?;
                            work.fs_symlink(d, link.target).await.map_err(work_error)?;
                        }
                        FileKind::File => copy_file(work, &s, &d).await?,
                        _ => {}
                    }
                }
            }
            Ok(())
        }
        FileKind::Symlink => {
            let link = work.fs_readlink(from.to_string()).await.map_err(work_error)?;
            work.fs_symlink(to.to_string(), link.target).await.map_err(work_error)?;
            Ok(())
        }
        _ => copy_file(work, from, to).await,
    }
}

async fn copy_file(work: &WorkClient, from: &str, to: &str) -> Result<(), RpcError> {
    let data = read_whole(work, from).await?;
    work.fs_write(FsWrite { path: to.to_string(), ..Default::default() }, &data).await.map_err(work_error)?;
    Ok(())
}

/// `capabilityRoots/discoverV1`: no plugin and no skill on a node, because Codex's plugins and
/// skills are the server's (FR-A12).
fn discover_v1(params: Value) -> RpcResult {
    let p: DiscoverParams = params_of(params)?;
    let roots: Vec<Value> = p
        .roots
        .into_iter()
        .map(|r| json!({ "id": r.id, "path": r.path, "plugin": null, "skills": [], "namespaceManifests": [], "warnings": [], "error": null }))
        .collect();
    Ok(json!({ "roots": roots }))
}

fn exit_code(status: &ExitStatus) -> i32 {
    match (status.code, status.signal) {
        (Some(code), _) => code,
        (None, Some(signal)) => 128 + signal,
        (None, None) => -1,
    }
}

// ---------------------------------------------------------------------------------------------
// Process state

struct Process {
    sender: ExecSender,
    /// Its run record (FR-L18.11).
    run: Option<crate::runs::RunWriter>,
    tty: bool,
    state: Mutex<ProcessState>,
    changed: Notify,
}

impl Process {
    fn terminated(&self) -> bool {
        self.state.lock().unwrap().terminated
    }

    /// Applies `change` under the next `seq`, wakes readers and returns that `seq`.
    fn record(&self, change: impl FnOnce(&mut ProcessState)) -> u64 {
        let seq = {
            let mut st = self.state.lock().unwrap();
            let seq = st.next_seq;
            change(&mut st);
            st.next_seq = seq + 1;
            seq
        };
        self.changed.notify_waiters();
        seq
    }
}

#[derive(Default)]
struct ProcessState {
    chunks: VecDeque<Chunk>,
    retained: usize,
    next_seq: u64,
    exit_code: Option<i32>,
    closed: bool,
    failure: Option<String>,
    stdin_open: bool,
    /// `process/terminate` (or the connection's end) cancelled it.
    terminated: bool,
}

struct Chunk {
    seq: u64,
    stream: &'static str,
    data: Vec<u8>,
}

// ---------------------------------------------------------------------------------------------
// Request parameters (codex-rs/exec-server-protocol/src/protocol.rs at rust-v0.167.0)

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartParams {
    process_id: String,
    argv: Vec<String>,
    cwd: String,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    env_policy: Option<EnvPolicy>,
    tty: bool,
    #[serde(default)]
    pipe_stdin: bool,
    #[serde(default)]
    sandbox: Option<CodexSandbox>,
    #[serde(default)]
    enforce_managed_network: bool,
    #[serde(default)]
    managed_network: Option<Value>,
    #[serde(default)]
    network_proxy: Option<Value>,
}

/// `ExecEnvPolicy`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvPolicy {
    inherit: Inherit,
    #[serde(default)]
    ignore_default_excludes: bool,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default, rename = "set")]
    set: HashMap<String, String>,
    #[serde(default)]
    include_only: Vec<String>,
}

/// `ShellEnvironmentPolicyInherit`.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Inherit {
    Core,
    All,
    None,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadParams {
    process_id: String,
    after_seq: Option<u64>,
    max_bytes: Option<usize>,
    wait_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteParams {
    process_id: String,
    chunk: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignalParams {
    process_id: String,
    signal: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessParams {
    process_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathParams {
    path: String,
    #[serde(default)]
    follow_symlinks: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileParams {
    path: String,
    data_base64: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecursiveParams {
    path: String,
    recursive: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveParams {
    path: String,
    recursive: Option<bool>,
    force: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyParams {
    source_path: String,
    destination_path: String,
    recursive: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenParams {
    handle_id: String,
    path: String,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandleParams {
    handle_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadBlockParams {
    handle_id: String,
    offset: u64,
    len: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WalkParams {
    path: String,
    options: WalkOptions,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WalkOptions {
    max_depth: usize,
    max_directories: usize,
    max_entries: usize,
    follow_directory_symlinks: bool,
    #[serde(default)]
    prune_hidden_directories: bool,
}

#[derive(Deserialize)]
struct DiscoverParams {
    roots: Vec<DiscoverRoot>,
}

#[derive(Deserialize)]
struct DiscoverRoot {
    id: String,
    path: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_network::work::{fake::FakeWork, input, output, work, DirEntry, DirListing, FileChunk, FileWritten, Inputs, Output, Outputs, Work, WorkHandler};
    use futures::future::BoxFuture;
    use tokio_tungstenite::tungstenite::Error as WsError;

    type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

    async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(10), fut).await.expect("timed out")
    }

    async fn connect(executor: &CodexExecutor) -> Socket {
        within(tokio_tungstenite::connect_async(executor.url())).await.unwrap().0
    }

    async fn next(ws: &mut Socket) -> Value {
        let text = within(ws.next()).await.unwrap().unwrap().into_text().unwrap();
        serde_json::from_str(text.as_str()).unwrap()
    }

    /// Sends a request and returns its answer, collecting the notifications that come before it.
    async fn request(ws: &mut Socket, id: u64, method: &str, params: Value, seen: &mut Vec<Value>) -> Value {
        ws.send(Message::text(json!({ "id": id, "method": method, "params": params }).to_string())).await.unwrap();
        loop {
            let message = next(ws).await;
            if message["id"] == json!(id) {
                return message;
            }
            seen.push(message);
        }
    }

    /// A node whose exec is [`FakeWork`]'s and whose files live in memory; it records the work
    /// it was sent.
    #[derive(Default)]
    struct MemNode {
        files: Mutex<HashMap<String, Vec<u8>>>,
        sent: Mutex<Vec<Work>>,
        /// The next read is answered, then its file has this content instead.
        after_read: Mutex<Option<Vec<u8>>>,
        /// How often each file was replaced: its inode, and its time in seconds, follow from it.
        replaced: Mutex<HashMap<String, u64>>,
    }

    fn out(kind: output::Kind) -> Output {
        Output { kind: Some(kind) }
    }

    fn missing(path: &str) -> Output {
        ember_network::work::refused_errno(RefusalCode::NotFound, format!("{path}: not found"), Some("ENOENT"))
    }

    fn file_stat(path: &str, kind: FileKind, size: u64) -> FileStat {
        FileStat { path: path.into(), kind: kind as i32, size, mtime_ms: Some(1_000), ctime_ms: Some(500), ..Default::default() }
    }

    impl MemNode {
        fn get(&self, path: &str) -> Option<Vec<u8>> {
            self.files.lock().unwrap().get(path).cloned()
        }

        fn replaced(&self, path: &str) -> u64 {
            self.replaced.lock().unwrap().get(path).copied().unwrap_or(0)
        }

        fn put(&self, path: String, data: Vec<u8>) {
            self.files.lock().unwrap().insert(path, data);
        }

        fn take(&self, path: &str) -> Option<Vec<u8>> {
            self.files.lock().unwrap().remove(path)
        }

        fn list(&self, dir: &str) -> Vec<DirEntry> {
            let prefix = format!("{dir}/");
            let mut entries: Vec<DirEntry> = self
                .files
                .lock()
                .unwrap()
                .iter()
                .filter_map(|(p, d)| p.strip_prefix(&prefix).map(|name| (name.to_string(), d.len())))
                .filter(|(name, _)| !name.contains('/'))
                .map(|(name, size)| DirEntry { name, kind: FileKind::File as i32, size: size as u64, ..Default::default() })
                .collect();
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            entries
        }
    }

    /// The [`WorkHandler`] of a [`MemNode`].
    struct MemHandler(Arc<MemNode>);

    impl WorkHandler for MemHandler {
        fn handle(&self, given: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
            self.0.sent.lock().unwrap().push(given.clone());
            let node = self.0.clone();
            Box::pin(async move {
                let answer = match given.kind.clone() {
                    Some(work::Kind::Exec(_)) => return FakeWork.handle(given, inputs, outputs).await,
                    Some(work::Kind::FsWrite(w)) => {
                        let mut data = Vec::new();
                        while (data.len() as u64) < w.size {
                            match inputs.recv().await {
                                Some(Ok(ember_network::work::Input { kind: Some(input::Kind::FileChunk(c)) })) => data.extend(c.data),
                                _ => break,
                            }
                        }
                        let size = data.len() as u64;
                        node.put(w.path.clone(), data);
                        out(output::Kind::FileWritten(FileWritten { path: w.path, size, sha256: String::new() }))
                    }
                    Some(work::Kind::FsRead(r)) => {
                        let Some(data) = node.get(&r.path) else {
                            let _ = outputs.send(&missing(&r.path)).await;
                            return;
                        };
                        let start = (r.offset as usize).min(data.len());
                        let end = data.len().min(start + r.len.unwrap_or(MAX_READ) as usize);
                        let path = r.path.clone();
                        let head = FileReadHead {
                            path: r.path,
                            mtime_ms: Some(1_000 * (1 + node.replaced(&path))),
                            ino: Some(node.replaced(&path)),
                            size: data.len() as u64,
                            offset: r.offset,
                            len: (end - start) as u64,
                            eof: end == data.len(),
                            ..Default::default()
                        };
                        if let Some(next) = node.after_read.lock().unwrap().take() {
                            node.put(path.clone(), next);
                            *node.replaced.lock().unwrap().entry(path).or_default() += 1;
                        }
                        let _ = outputs.send(&out(output::Kind::FileRead(head))).await;
                        if end > start {
                            let chunk = FileChunk { offset: r.offset, data: data[start..end].to_vec() };
                            let _ = outputs.send(&out(output::Kind::FileChunk(chunk))).await;
                        }
                        return;
                    }
                    Some(work::Kind::FsStat(ember_network::work::FsStat { path }))
                    | Some(work::Kind::FsLstat(ember_network::work::FsLstat { path })) => match node.get(&path) {
                        Some(d) => {
                            let stat = file_stat(&path, FileKind::File, d.len() as u64);
                            let n = node.replaced(&path);
                            out(output::Kind::FileStat(FileStat { mtime_ms: Some(1_000 * (1 + n)), ino: Some(n), ..stat }))
                        }
                        None => missing(&path),
                    },
                    Some(work::Kind::FsList(l)) => {
                        let entries = node.list(&l.path);
                        out(output::Kind::DirListing(DirListing { path: l.path, entries }))
                    }
                    Some(work::Kind::FsRemove(r)) => match node.take(&r.path) {
                        Some(_) => out(output::Kind::Done(ember_network::work::Done {})),
                        None => missing(&r.path),
                    },
                    _ => ember_network::work::refused(RefusalCode::UnknownKind, "unknown"),
                };
                let _ = outputs.send(&answer).await;
            })
        }
    }

    fn executor(node: &Arc<MemNode>) -> CodexExecutor {
        let work = WorkClient::in_process(Arc::new(MemHandler(node.clone())));
        CodexExecutor::start(work, None, None).unwrap()
    }

    #[test]
    fn fr_x9l_file_uris_decode_to_node_paths() {
        assert_eq!(uri_to_path("file:///home/pi/a%20b").unwrap(), "/home/pi/a b");
        assert_eq!(uri_to_path("file://localhost/home/pi/").unwrap(), "/home/pi");
        assert_eq!(uri_to_path("file:///").unwrap(), "/");
        assert_eq!(uri_to_path("file:///C:/Users/pi").unwrap(), "C:/Users/pi");
        assert!(uri_to_path("file://evil/x").is_err());
        assert!(uri_to_path("/home/pi").is_err());
        assert!(uri_to_path("file:///a%00b").is_err());
        assert_eq!(path_to_uri("/home/pi/a b"), "file:///home/pi/a%20b");
        assert_eq!(path_to_uri("C:\\Users\\pi"), "file:///C:/Users/pi");
        assert_eq!(uri_to_path(&path_to_uri("/a/#?%")).unwrap(), "/a/#?%");
    }

    #[tokio::test]
    async fn fr_x9l_a_connection_on_another_path_is_refused() {
        let node = Arc::new(MemNode::default());
        let executor = executor(&node);
        let url = executor.url().to_string();
        assert!(url.starts_with("ws://127.0.0.1:"), "{url}");
        let path = url.splitn(4, '/').nth(3).unwrap();
        assert_eq!(path.len(), 32);
        let Err(err) = tokio_tungstenite::connect_async(url.replace(path, "nope")).await else { panic!("refused") };
        assert!(matches!(&err, WsError::Http(r) if r.status() == 404), "{err:?}");
    }

    #[tokio::test]
    async fn fr_x9l_process_start_runs_as_exec_work_and_reports_output_and_exit() {
        let node = Arc::new(MemNode::default());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let init = request(&mut ws, 1, "initialize", json!({ "clientName": "test" }), &mut seen).await;
        assert!(init["result"]["sessionId"].is_string(), "{init}");
        assert_eq!(init["result"]["environmentInfo"]["capabilities"]["fileWriteStreaming"], false);

        let start = json!({
            "processId": "p1", "argv": ["cat"], "cwd": "file:///home/pi/proj%20x/", "env": { "A": "1" },
            "tty": false, "pipeStdin": true
        });
        let started = request(&mut ws, 2, "process/start", start, &mut seen).await;
        assert_eq!(started["result"]["processId"], "p1", "{started}");
        let exec = node.sent.lock().unwrap().iter().find_map(|w| match &w.kind {
            Some(work::Kind::Exec(e)) => Some(e.clone()),
            _ => None,
        });
        let exec = exec.expect("an ExecStart reached the node");
        assert_eq!(exec.cwd, "/home/pi/proj x");
        assert_eq!(exec.program, Some(exec_start::Program::Argv(Argv { args: vec!["cat".into()] })));
        assert!(exec.env_clear);
        assert_eq!(exec.env.get("A").map(String::as_str), Some("1"));

        // FakeWork echoes stdin as stdout.
        let wrote = request(&mut ws, 3, "process/write", json!({ "processId": "p1", "chunk": BASE64.encode("hi"), "writeId": "w1" }), &mut seen).await;
        assert_eq!(wrote["result"]["status"], "accepted", "{wrote}");
        let output = loop {
            if let Some(o) = seen.iter().find(|m| m["method"] == "process/output") {
                break o.clone();
            }
            seen.push(next(&mut ws).await);
        };
        assert_eq!(output["params"]["seq"], 1);
        assert_eq!(output["params"]["stream"], "stdout");
        assert_eq!(output["params"]["chunk"], BASE64.encode("hi"));

        let read = request(&mut ws, 4, "process/read", json!({ "processId": "p1", "afterSeq": 0 }), &mut seen).await;
        assert_eq!(read["result"]["chunks"][0]["chunk"], BASE64.encode("hi"), "{read}");
        assert_eq!(read["result"]["nextSeq"], 2);
        assert_eq!(read["result"]["exited"], false);

        // Terminate is an explicit Cancel; FakeWork then exits.
        let term = request(&mut ws, 5, "process/terminate", json!({ "processId": "p1" }), &mut seen).await;
        assert_eq!(term["result"]["running"], true, "{term}");
        let mut methods = Vec::new();
        while !methods.contains(&"process/closed".to_string()) {
            let m = next(&mut ws).await;
            if let Some(name) = m["method"].as_str() {
                methods.push(name.to_string());
            }
        }
        assert_eq!(methods, ["process/exited", "process/closed"]);
        let read = request(&mut ws, 6, "process/read", json!({ "processId": "p1", "afterSeq": 1 }), &mut seen).await;
        assert_eq!(read["result"]["exited"], true, "{read}");
        assert_eq!(read["result"]["closed"], true);
    }

    /// FR-L18.11: a `process/start` is recorded as one run of the session, with its output and
    /// exit; what codex reads is unchanged.
    #[tokio::test]
    async fn fr_l18_11_a_process_start_records_one_run() {
        let node = Arc::new(MemNode::default());
        let runs = crate::runs::Runs::open_in_memory().unwrap();
        let work = WorkClient::in_process(Arc::new(MemHandler(node.clone())));
        let executor = CodexExecutor::start(work, None, Some(runs.recorder("s1"))).unwrap();
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let start = json!({ "processId": "p", "argv": ["true"], "cwd": "file:///tmp", "env": {}, "tty": false });
        let started = request(&mut ws, 1, "process/start", start, &mut seen).await;
        assert!(started.get("error").is_none(), "{started}");
        let exited = next(&mut ws).await;
        assert_eq!(exited["method"], "process/exited", "{exited}");
        assert_eq!(exited["params"]["exitCode"], 0);
        let list = runs.list("s1").unwrap();
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0].command, vec!["true"]);
        assert_eq!((list[0].cwd.as_str(), list[0].exit_code), ("/tmp", Some(0)));
        assert_eq!(list[0].state, crate::runs::RunState::Exited);
    }

    #[tokio::test]
    async fn fr_x9l_a_stopped_executor_ends_its_open_connections() {
        let node = Arc::new(MemNode::default());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let start = json!({ "processId": "p1", "argv": ["cat"], "cwd": "file:///tmp", "env": {}, "tty": false, "pipeStdin": true });
        let started = request(&mut ws, 1, "process/start", start, &mut seen).await;
        assert!(started.get("error").is_none(), "{started}");
        drop(executor);
        // The connection ends (its processes are cancelled as on a close by codex).
        loop {
            match within(ws.next()).await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(_)) => continue,
            }
        }
    }

    #[tokio::test]
    async fn fr_x9l_a_process_without_piped_stdin_exits_through_exited_then_closed() {
        let node = Arc::new(MemNode::default());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let start = json!({ "processId": "p", "argv": ["true"], "cwd": "file:///tmp", "env": {}, "tty": false });
        let started = request(&mut ws, 1, "process/start", start, &mut seen).await;
        assert!(started.get("error").is_none(), "{started}");
        let exited = next(&mut ws).await;
        assert_eq!(exited["method"], "process/exited", "{exited}");
        assert_eq!(exited["params"]["exitCode"], 0);
        assert_eq!(exited["params"]["seq"], 1);
        let closed = next(&mut ws).await;
        assert_eq!(closed["method"], "process/closed", "{closed}");
        assert_eq!(closed["params"]["seq"], 2);
    }

    #[tokio::test]
    async fn fr_x9l_file_requests_round_trip_through_file_work() {
        let node = Arc::new(MemNode::default());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let file = "file:///home/pi/notes.txt";
        let wrote = request(&mut ws, 1, "fs/writeFile", json!({ "path": file, "dataBase64": BASE64.encode("hello") }), &mut seen).await;
        assert_eq!(wrote["result"], json!({}), "{wrote}");
        assert_eq!(node.files.lock().unwrap().get("/home/pi/notes.txt").map(Vec::as_slice), Some(&b"hello"[..]));

        let read = request(&mut ws, 2, "fs/readFile", json!({ "path": file }), &mut seen).await;
        assert_eq!(read["result"]["dataBase64"], BASE64.encode("hello"), "{read}");

        let meta = request(&mut ws, 3, "fs/getMetadata", json!({ "path": file }), &mut seen).await;
        assert_eq!(meta["result"]["isFile"], true, "{meta}");
        assert_eq!(meta["result"]["isDirectory"], false);
        assert_eq!(meta["result"]["size"], 5);
        assert_eq!(meta["result"]["modifiedAtMs"], 1000);

        let dir = request(&mut ws, 4, "fs/readDirectory", json!({ "path": "file:///home/pi" }), &mut seen).await;
        assert_eq!(dir["result"]["entries"], json!([{ "fileName": "notes.txt", "isDirectory": false, "isFile": true }]), "{dir}");

        let removed = request(&mut ws, 5, "fs/remove", json!({ "path": file, "recursive": false, "force": false }), &mut seen).await;
        assert_eq!(removed["result"], json!({}), "{removed}");
        let gone = request(&mut ws, 6, "fs/readFile", json!({ "path": file }), &mut seen).await;
        assert_eq!(gone["error"]["code"], NOT_FOUND, "{gone}");
        // force: a missing file is fine.
        let forced = request(&mut ws, 7, "fs/remove", json!({ "path": file }), &mut seen).await;
        assert_eq!(forced["result"], json!({}), "{forced}");
    }

    #[tokio::test]
    async fn fr_x9l_a_file_that_changes_between_two_blocks_is_an_error_not_a_mix() {
        let node = Arc::new(MemNode::default());
        node.put("/home/pi/a".into(), b"old-old-".to_vec());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let open = json!({ "handleId": "h1", "path": "file:///home/pi/a" });
        let block = |offset: u64| json!({ "handleId": "h1", "offset": offset, "len": 4 });

        // Unchanged: the blocks are the file.
        request(&mut ws, 1, "fs/open", open.clone(), &mut seen).await;
        let first = request(&mut ws, 2, "fs/readBlock", block(0), &mut seen).await;
        assert_eq!(first["result"], json!({ "chunk": BASE64.encode("old-"), "eof": false }), "{first}");
        let last = request(&mut ws, 3, "fs/readBlock", block(4), &mut seen).await;
        assert_eq!(last["result"], json!({ "chunk": BASE64.encode("old-"), "eof": true }), "{last}");

        // Replaced by a file of the same size after the first block.
        *node.after_read.lock().unwrap() = Some(b"new-new-".to_vec());
        let first = request(&mut ws, 4, "fs/readBlock", block(0), &mut seen).await;
        assert_eq!(first["result"]["chunk"], BASE64.encode("old-"), "{first}");
        let mixed = request(&mut ws, 5, "fs/readBlock", block(4), &mut seen).await;
        assert_eq!(mixed["error"]["code"], INTERNAL_ERROR, "{mixed}");
        let message = mixed["error"]["message"].as_str().unwrap();
        assert!(message.contains("/home/pi/a") && message.contains("changed while it was read"), "{message}");

        // Opened again: the new content.
        request(&mut ws, 6, "fs/open", open, &mut seen).await;
        let again = request(&mut ws, 7, "fs/readBlock", block(4), &mut seen).await;
        assert_eq!(again["result"]["chunk"], BASE64.encode("new-"), "{again}");
    }

    #[tokio::test]
    async fn fr_x9l_a_file_that_changes_between_two_ranges_of_a_whole_read_is_an_error() {
        let node = Arc::new(MemNode::default());
        let size = MAX_READ as usize + 1;
        node.put("/home/pi/big".into(), vec![b'o'; size]);
        let work = WorkClient::in_process(Arc::new(MemHandler(node.clone())));
        assert_eq!(read_whole(&work, "/home/pi/big").await.unwrap().len(), size);

        *node.after_read.lock().unwrap() = Some(vec![b'n'; size]);
        let error = read_whole(&work, "/home/pi/big").await.unwrap_err();
        assert_eq!(error.code, INTERNAL_ERROR);
        assert!(error.message.contains("changed while it was read"), "{}", error.message);
        // The next read is of the new file, whole.
        assert!(read_whole(&work, "/home/pi/big").await.unwrap().iter().all(|b| *b == b'n'));
    }

    /// The size, the time and the inode each tell a change; a node that sends no inode with a read
    /// is compared by the other two.
    #[test]
    fn fr_x9l_a_file_version_differs_by_size_time_or_inode() {
        let was = FileVersion { size: 5, mtime_ms: Some(1), ino: Some(7) };
        assert!(was.check(was, "/a").is_ok());
        assert!(was.check(FileVersion { ino: None, ..was }, "/a").is_ok());
        for now in [
            FileVersion { size: 6, ..was },
            FileVersion { mtime_ms: Some(2), ..was },
            FileVersion { ino: Some(8), ..was },
        ] {
            assert!(was.check(now, "/a").is_err(), "{now:?}");
        }
    }

    #[tokio::test]
    async fn fr_x9l_unknown_methods_are_refused_before_the_node() {
        let node = Arc::new(MemNode::default());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        for (id, method) in [(1, "http/request"), (2, "environmentConfig/read"), (3, "fs/writeBlock"), (4, "no/such")] {
            let answer = request(&mut ws, id, method, json!({}), &mut seen).await;
            assert_eq!(answer["error"]["code"], METHOD_NOT_FOUND, "{method}: {answer}");
        }
        assert!(node.sent.lock().unwrap().is_empty(), "nothing reached the node");
    }

    fn linux_executor(node: &Arc<MemNode>) -> CodexExecutor {
        let work = WorkClient::in_process(Arc::new(MemHandler(node.clone())));
        let env = EnvInfo {
            os: "linux".into(),
            os_version: None,
            kernel: None,
            arch: "x86_64".into(),
            hostname: "node".into(),
            user: None,
            home: None,
            shell: None,
            roots: Vec::new(),
            toolchains: Default::default(),
        };
        CodexExecutor::start(work, Some(env), None).unwrap()
    }

    fn sent_exec(node: &MemNode) -> Option<ExecStart> {
        node.sent.lock().unwrap().iter().find_map(|w| match &w.kind {
            Some(work::Kind::Exec(e)) => Some(e.clone()),
            _ => None,
        })
    }

    fn has(sandbox: &Sandbox, path: &str, access: SandboxAccess) -> bool {
        sandbox.paths.iter().any(|e| e.target == Some(sandbox_path::Target::Path(path.into())) && e.access == access as i32)
    }

    /// Codex's workspace-write profile as its controller sends it.
    fn workspace_write() -> Value {
        json!({
            "permissions": {
                "type": "managed",
                "network": "restricted",
                "file_system": { "type": "restricted", "entries": [
                    { "path": { "type": "special", "value": { "kind": "root" } }, "access": "read" },
                    { "path": { "type": "special", "value": { "kind": "project_roots" } }, "access": "write" },
                    { "path": { "type": "special", "value": { "kind": "tmpdir" } }, "access": "write" },
                    { "path": { "type": "special", "value": { "kind": "project_roots", "subpath": ".git" } }, "access": "read" },
                    { "path": { "type": "path", "path": "file:///home/pi/extra" }, "access": "write" },
                    { "path": { "type": "path", "path": "file:///home/pi/extra/.codex" }, "access": "write" },
                    { "path": { "type": "glob_pattern", "pattern": "**/*.pem" }, "access": "deny" }
                ] }
            },
            "policyContext": { "cwd": "file:///home/pi/proj" },
            "windowsSandboxLevel": "disabled"
        })
    }

    #[tokio::test]
    async fn fr_x9l_a_sandboxed_process_reaches_the_node_with_the_mapped_sandbox_and_env_policy() {
        let node = Arc::new(MemNode::default());
        let executor = linux_executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let start = json!({
            "processId": "p", "argv": ["ls"], "cwd": "file:///home/pi/proj/src", "env": { "A": "1" }, "tty": false,
            "sandbox": workspace_write(),
            "envPolicy": { "inherit": "core", "ignoreDefaultExcludes": false, "exclude": ["AWS_*"], "set": { "B": "2" }, "includeOnly": [] }
        });
        let started = request(&mut ws, 1, "process/start", start, &mut seen).await;
        assert_eq!(started["result"]["sandboxType"], "linuxSeccomp", "{started}");
        let exec = sent_exec(&node).expect("an ExecStart reached the node");
        let sandbox = exec.sandbox.expect("the sandbox was sent");
        assert!(sandbox.read_all && !sandbox.network);
        assert!(has(&sandbox, "/home/pi/proj", SandboxAccess::Write));
        assert!(has(&sandbox, "/home/pi/extra", SandboxAccess::Write));
        assert!(sandbox.paths.contains(&special_entry(SpecialPath::Tmpdir, SandboxAccess::Write)));
        // Codex's protected metadata stays read-only in every writable root, once each, unless
        // the profile itself names the path.
        for name in PROTECTED_METADATA {
            assert!(has(&sandbox, &format!("/home/pi/proj/{name}"), SandboxAccess::Read), "{name}");
        }
        let git = sandbox.paths.iter().filter(|e| e.target == Some(sandbox_path::Target::Path("/home/pi/proj/.git".into()))).count();
        assert_eq!(git, 1);
        assert!(has(&sandbox, "/home/pi/extra/.codex", SandboxAccess::Write));
        assert!(!has(&sandbox, "/home/pi/extra/.codex", SandboxAccess::Read));
        assert!(has(&sandbox, "/home/pi/extra/.git", SandboxAccess::Read));
        assert_eq!(sandbox.deny_read_globs, ["/home/pi/proj/**/*.pem"]);
        let policy = exec.env_policy.expect("the env policy was sent");
        assert_eq!(policy.inherit, EnvInherit::Core as i32);
        assert_eq!(policy.exclude, ["AWS_*"]);
        assert_eq!(policy.set.get("B").map(String::as_str), Some("2"));
        assert!(!exec.env_clear, "the node builds the environment from the policy");
        assert_eq!(exec.env.get("A").map(String::as_str), Some("1"));
    }

    #[test]
    fn fr_x9l_full_access_sends_no_sandbox_and_external_sandboxes_keep_the_network_setting() {
        let map = |permissions: Value| {
            map_sandbox(serde_json::from_value(json!({ "permissions": permissions, "windowsSandboxLevel": "disabled" })).unwrap(), Some("/w"))
        };
        assert_eq!(map(json!({ "type": "disabled" })).unwrap(), None);
        assert_eq!(map(json!({ "type": "external", "network": "enabled" })).unwrap(), Some(everything(true)));
        let unrestricted = json!({ "type": "managed", "network": "restricted", "file_system": { "type": "unrestricted" } });
        assert_eq!(map(unrestricted).unwrap(), Some(everything(false)));
        // An entry this executor cannot map is refused, never dropped.
        let unknown = json!({ "type": "managed", "network": "restricted", "file_system": { "type": "restricted", "entries": [
            { "path": { "type": "special", "value": { "kind": "something_new", "path": "x" } }, "access": "read" }
        ] } });
        assert_eq!(map(unknown).unwrap_err().code, INVALID_REQUEST);
        let granting_glob = json!({ "type": "managed", "network": "restricted", "file_system": { "type": "restricted", "entries": [
            { "path": { "type": "glob_pattern", "pattern": "*.rs" }, "access": "write" }
        ] } });
        assert_eq!(map(granting_glob).unwrap_err().code, INVALID_REQUEST);
    }

    #[tokio::test]
    async fn fr_x9l_managed_networking_turns_the_network_off_and_its_proxy_is_refused() {
        let node = Arc::new(MemNode::default());
        let executor = linux_executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let proxy = json!({
            "processId": "q", "argv": ["ls"], "cwd": "file:///tmp", "env": {}, "tty": false,
            "enforceManagedNetwork": true, "managedNetwork": { "proxy": "details" }
        });
        let refused = request(&mut ws, 1, "process/start", proxy, &mut seen).await;
        assert_eq!(refused["error"]["code"], INVALID_REQUEST, "{refused}");
        assert!(node.sent.lock().unwrap().is_empty(), "nothing reached the node");

        let closed = json!({ "processId": "r", "argv": ["ls"], "cwd": "file:///tmp", "env": {}, "tty": false, "enforceManagedNetwork": true });
        let started = request(&mut ws, 2, "process/start", closed, &mut seen).await;
        assert_eq!(started["result"]["sandboxType"], "linuxSeccomp", "{started}");
        assert_eq!(sent_exec(&node).unwrap().sandbox, Some(everything(false)));
    }

    #[tokio::test]
    async fn fr_x9l_a_sandboxed_file_request_carries_the_scope() {
        let node = Arc::new(MemNode::default());
        node.put("/home/pi/proj/a".into(), b"a".to_vec());
        let executor = executor(&node);
        let mut ws = connect(&executor).await;
        let mut seen = Vec::new();
        let read = request(&mut ws, 1, "fs/readFile", json!({ "path": "file:///home/pi/proj/a", "sandbox": workspace_write() }), &mut seen).await;
        assert_eq!(read["result"]["dataBase64"], BASE64.encode("a"), "{read}");
        let scope = node.sent.lock().unwrap().iter().find_map(|w| match &w.kind {
            Some(work::Kind::FsRead(_)) => w.context.as_ref().and_then(|c| c.scope.clone()),
            _ => None,
        });
        let scope = scope.expect("the read carried a scope");
        assert!(has(&scope, "/home/pi/proj", SandboxAccess::Write));
        assert!(has(&scope, "/home/pi/proj/.git", SandboxAccess::Read));

        // Without a sandbox, no scope.
        node.sent.lock().unwrap().clear();
        request(&mut ws, 2, "fs/readFile", json!({ "path": "file:///home/pi/proj/a" }), &mut seen).await;
        assert!(node.sent.lock().unwrap().iter().all(|w| w.context.as_ref().is_none_or(|c| c.scope.is_none())));
    }
}
