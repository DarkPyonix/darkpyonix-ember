//! Codex adapter: drives the unmodified `codex` CLI through `codex app-server` (SPEC FR-A2).
//!
//! `codex app-server` speaks JSON-RPC 2.0 over stdio, one JSON object per line, without the
//! `"jsonrpc"` field on the wire. The protocol was read from the CLI itself
//! (`codex app-server generate-ts` / `generate-json-schema`, codex-cli 0.155.1) and checked against
//! a captured real session (`tests/fixtures/codex/session.jsonl`).
//!
//! Methods used (client → server requests unless noted):
//! - `initialize` (+ client notification `initialized`): handshake.
//! - `thread/start` / `thread/resume`: new thread, or native resume by thread id (FR-S2). The
//!   thread id is the native session id.
//! - `turn/start`: send a user message when no turn is running; `turn/steer` adds it to the running
//!   turn (what Codex's own clients do with a follow-up mid-turn).
//! - `turn/interrupt`: interrupt; Codex then sends `turn/completed` with status `interrupted`.
//!
//! Server → client notifications mapped to [`AgentEvent`]s:
//! - `turn/started`, `turn/completed` (→ `TurnEnded`, plus `Error` on failure),
//! - `item/started`, `item/completed` for `agentMessage`, `commandExecution`, `fileChange`,
//!   `mcpToolCall`, `dynamicToolCall` items,
//! - `item/agentMessage/delta` (→ `AssistantDelta`),
//! - `thread/tokenUsage/updated` (→ one `Usage` per turn),
//! - `error` (→ `Error` when Codex will not retry),
//! - `serverRequest/resolved` (forget an approval Codex no longer waits for).
//!
//! Every other notification is ignored.
//!
//! # Another computer (FR-X1–FR-X3, `docs/design/INTERCEPTION.md` option (c))
//!
//! Codex's tools always run through an executor (SPEC FR-L18.11: the server carries out every
//! command, on this server's computer too), so [`StartRequest::remote`] is required. The adapter
//! opts into the experimental API
//! (`initialize` with `capabilities.experimentalApi = true`), registers the computer with
//! `environment/add {environmentId, execServerUrl}`, starts the thread with
//! `environments: [{environmentId, cwd}]` and repeats `environments` on every `turn/start` (the
//! field is sticky "for this turn and subsequent turns", and `thread/resume` has no such field).
//! Codex then runs its tools through that executor, which ember server serves itself and carries
//! out as work on the node (`crate::computers::codex_exec`, FR-X9l). Field and method names are from
//! `codex app-server generate-ts --experimental` (codex-cli 0.155.1); that a real turn's shell and
//! `apply_patch` execute remotely is still unverified. The computer's environment block reaches
//! Codex through [`StartRequest::instructions`] (`developerInstructions`), like every other
//! instructions hook.
//!
//! Server → client requests mapped to `ApprovalRequested` and answered by [`AgentRun::answer`]:
//! `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`,
//! `item/permissions/requestApproval`, and the legacy `execCommandApproval` / `applyPatchApproval`.
//! A `mcpServer/elicitation/request` from `ember-channels` with no fields to fill (the approval of
//! a `channel_post` call, FR-T12) becomes an allow-once card; its shape is from the 0.155.1 schema,
//! not recorded on 0.167.0. Any other server request gets a JSON-RPC error so Codex never waits on us.
//!
//! # Extra MCP servers
//!
//! [`StartRequest::mcp_servers`] (e.g. the project's browser, FR-R3) are added with app-server's
//! documented `-c key=value` config overrides (`codex app-server --help`, codex-cli 0.155.1):
//! `-c mcp_servers.<name>.command="…"`, `-c mcp_servers.<name>.args=[…]` and
//! `-c mcp_servers.<name>.startup_timeout_sec=<n>` (values are TOML). They layer on top of the
//! user's `config.toml`, so the user's own servers stay. (`thread/start`/`thread/resume` also take
//! a `config` map, but whether it can add MCP servers to an already-running app-server is
//! unverified, so the process-level overrides are used.)
//!
//! An exact allow rule for a tool of such a server ([`StartRequest::allowed_tools`], FR-T12: the
//! `channel_post` tool of `ember-channels`) becomes
//! `-c mcp_servers.<name>.tools.<tool>.approval_mode="approve"`. Measured on codex-cli 0.167.0
//! without a model turn: the overrides resolve to one stdio server whose `env` is null, the child
//! started at `thread/start` receives the variables named in `env_vars` and no unlisted one, and
//! `--strict-config` accepts the approval key (fixtures `tests/fixtures/codex/mcp_*_0.167.0.json`).
//! A real turn calling the tool is not measured.
//!
//! Codex's own settings (approval policy, sandbox, model, config.toml) apply as they do natively
//! (FR-A4); the adapter only overrides what the session asks for (model, cwd) or what it was built
//! with ([`CodexAdapter::with_approval_policy`], [`CodexAdapter::with_sandbox`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context};
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use super::proc::{spawn_agent, AgentCommand, AgentStdin, AgentStdout, ProcHandle};
use super::{AgentAdapter, AgentKind, AgentRun, Detected, NativeFork, RemoteExec, StartRequest};
use crate::events::{AgentEvent, ApprovalDecision, TurnOutcome};

/// How long to wait for a response to one of our requests.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// How long `shutdown` waits for the app-server to exit after stdin closes.
const EXIT_GRACE: Duration = Duration::from_secs(5);

pub struct CodexAdapter {
    bin: PathBuf,
    approval_policy: Option<Value>,
    sandbox: Option<String>,
}

impl CodexAdapter {
    pub fn new(bin: impl Into<PathBuf>) -> CodexAdapter {
        CodexAdapter { bin: bin.into(), approval_policy: None, sandbox: None }
    }

    /// The binary from `EMBER_CODEX_BIN`, default `codex` on `PATH`.
    pub fn from_env() -> CodexAdapter {
        CodexAdapter::new(std::env::var_os("EMBER_CODEX_BIN").unwrap_or_else(|| "codex".into()))
    }

    /// Override Codex's approval policy (`AskForApproval`, e.g. `"untrusted"`, `"on-request"`).
    /// Without it the user's own Codex configuration decides.
    pub fn with_approval_policy(mut self, policy: impl Into<Value>) -> CodexAdapter {
        self.approval_policy = Some(policy.into());
        self
    }

    /// Override Codex's sandbox mode (`"read-only"`, `"workspace-write"`, `"danger-full-access"`).
    pub fn with_sandbox(mut self, sandbox: impl Into<String>) -> CodexAdapter {
        self.sandbox = Some(sandbox.into());
        self
    }

    /// Params shared by `thread/start` and `thread/resume`.
    fn thread_params(&self, req: &StartRequest) -> Map<String, Value> {
        let mut p = Map::new();
        p.insert("cwd".into(), json!(req.cwd.to_string_lossy()));
        if let Some(model) = &req.model {
            p.insert("model".into(), json!(model));
        }
        if let Some(policy) = &self.approval_policy {
            p.insert("approvalPolicy".into(), policy.clone());
        }
        if let Some(sandbox) = &self.sandbox {
            p.insert("sandbox".into(), json!(sandbox));
        }
        if let Some(text) = &req.instructions {
            p.insert("developerInstructions".into(), json!(text));
        }
        p
    }
}

#[async_trait]
impl AgentAdapter for CodexAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    /// `thread/fork` takes `lastTurnId`, so a fork can start after any completed turn (FR-S5).
    fn native_fork(&self) -> NativeFork {
        NativeFork::AtTurn
    }

    /// A turn in flight when the server died is read back from the surviving app-server (FR-S8).
    fn drains_shim(&self) -> bool {
        true
    }

    fn drain_turn_end(&self, line: &str) -> bool {
        let Ok(msg) = serde_json::from_str::<Value>(line) else { return false };
        match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
            (Some("turn/completed"), None) => true,
            // A request to the client (an approval): nobody is there to answer it.
            (Some(_), Some(_)) => true,
            _ => false,
        }
    }

    fn translate_drained(&self, lines: &[String]) -> Vec<AgentEvent> {
        let mut mapper = Mapper::default();
        let mut out = Vec::new();
        for line in lines {
            let Ok(msg) = serde_json::from_str::<Value>(line) else { continue };
            let null = Value::Null;
            let params = msg.get("params").unwrap_or(&null);
            // Only notifications: replies and requests belong to a connection that is gone.
            if let (Some(method), None) = (msg.get("method").and_then(Value::as_str), msg.get("id")) {
                out.extend(mapper.on_notification(method, params));
            }
        }
        out
    }

    fn binary(&self) -> Option<PathBuf> {
        Some(self.bin.clone())
    }

    /// FR-L20e: Codex lists its own models (`model/list` on a short-lived app-server).
    async fn models(&self) -> anyhow::Result<Vec<super::catalog::ModelInfo>> {
        super::catalog::codex_model_list(&self.bin).await
    }

    async fn detect(&self) -> Detected {
        let out = tokio::time::timeout(
            Duration::from_secs(10),
            Command::new(&self.bin).arg("--version").stdin(Stdio::null()).output(),
        )
        .await;
        let version = match out {
            Ok(Ok(out)) if out.status.success() => {
                parse_version(&String::from_utf8_lossy(&out.stdout))
            }
            _ => return Detected { kind: AgentKind::Codex, installed: false, version: None },
        };
        Detected { kind: AgentKind::Codex, installed: true, version }
    }

    async fn start(
        &self,
        req: StartRequest,
        events: mpsc::Sender<AgentEvent>,
    ) -> anyhow::Result<Box<dyn AgentRun>> {
        // The server's executor carries out every command codex runs (FR-L18.11, FR-X9l).
        let remote = req
            .remote
            .clone()
            .context("Codex runs its tools through an executor of this server, and none was given")?;
        // The project path may live on the other computer and need not exist here; the
        // app-server process itself then starts in the temp directory.
        let spawn_dir = if !req.cwd.is_dir() {
            std::env::temp_dir()
        } else {
            req.cwd.clone()
        };
        let (mcp_env, _) = mcp_process_env(&req);
        let mut env: Vec<(String, String)> = mcp_env.clone();
        env.extend(req.env.iter().cloned());
        let proc = spawn_agent(AgentCommand {
            program: self.bin.clone(),
            args: app_server_args(&req),
            env,
            cwd: spawn_dir.clone(),
            // `initialize` has to run on a fresh app-server, so a surviving one is restarted
            // through `thread/resume` instead of rejoined.
            reattachable: false,
            mem_limit_mb: req.mem_limit_mb,
            // Codex runs its commands under its own Seatbelt / Landlock sandbox; nesting under
            // Ember's is not measured, so Codex is partial in FR-A11.
            os_sandbox: false,
        })
        .await
        .with_context(|| format!("starting {} app-server", self.bin.display()))?;
        let stdin = proc.stdin;
        let stdout = proc.stdout;
        let stderr = proc.stderr;
        let child = proc.handle;

        let conn = Arc::new(Conn {
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            mapper: Mutex::new(Mapper { channel_unverified: channel_post_unverified(&req), ..Mapper::default() }),
            closing: AtomicBool::new(false),
            exited: AtomicBool::new(false),
        });

        if let Some(stderr) = stderr {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "codex", "{line}");
                }
            });
        }
        let (ended_tx, ended) = tokio::sync::watch::channel(false);
        {
            let (conn, events) = (conn.clone(), events.clone());
            tokio::spawn(async move {
                read_loop(conn, stdout, events).await;
                let _ = ended_tx.send(true);
            });
        }

        conn.request("initialize", initialize_params())
            .await
            .context("codex initialize")?;
        conn.notify("initialized", None).await?;

        conn.request("environment/add", environment_add_params(&remote))
            .await
            .context("environment/add")?;
        let environments = environments_param(&remote, &req.cwd);

        let mut params = self.thread_params(&req);
        if req.resume_native_id.is_none() {
            params.insert("environments".into(), environments.clone());
        }
        let resp = match (&req.resume_native_id, &req.fork_from) {
            (None, Some(from)) => {
                // FR-S5: `thread/fork {threadId, lastTurnId}` copies the thread through that turn.
                // Its params have no `environments`: the fork's turns pick the executor, as every
                // `turn/start` carries them (recorded in `tests/fixtures/codex/fork-remote.jsonl`).
                params.remove("environments");
                params.insert("threadId".into(), json!(from.native_id));
                if let Some(keep) = from.keep_turns {
                    let list = conn
                        .request(
                            "thread/turns/list",
                            json!({ "threadId": from.native_id, "sortDirection": "asc", "limit": 10_000 }),
                        )
                        .await
                        .context("thread/turns/list")?;
                    let turn = fork_turn_id(&list, keep)
                        .with_context(|| format!("the thread has no completed turn number {keep}"))?;
                    params.insert("lastTurnId".into(), json!(turn));
                }
                params.insert("excludeTurns".into(), json!(true));
                conn.request("thread/fork", Value::Object(params)).await.context("thread/fork")?
            }
            (Some(id), _) => {
                params.insert("threadId".into(), json!(id));
                params.insert("excludeTurns".into(), json!(true));
                conn.request("thread/resume", Value::Object(params))
                    .await
                    .context("thread/resume")?
            }
            (None, None) => {
                conn.request("thread/start", Value::Object(params)).await.context("thread/start")?
            }
        };
        let thread_id = thread_id_of(&resp).context("thread response without thread.id")?;
        conn.mapper.lock().unwrap().thread_id = Some(thread_id.clone());
        events.send(AgentEvent::NativeSession { native_id: thread_id.clone() }).await?;

        let effort = req.effort.clone();
        Ok(Box::new(CodexRun { conn, child: Some(child), events, ended, thread_id, environments, effort }))
    }
}

/// Spawn-env name carrying a model proxy base URL for Codex (SPEC FR-U6, set by
/// `members::proxy_env`). Codex ignores `OPENAI_BASE_URL` (verified, codex-cli 0.164.0), so the
/// adapter turns this into `-c` overrides ([`proxy_config_args`]) instead.
pub const PROXY_BASE_ENV: &str = "EMBER_CODEX_PROXY_BASE_URL";
/// Spawn-env name carrying the key the proxy provider reads (`env_key`); never written to args.
pub const PROXY_KEY_ENV: &str = "EMBER_CODEX_PROXY_KEY";

/// The `-c` overrides that send Codex's model traffic to `base_url` through a custom provider,
/// whatever its login mode. The key is read by Codex from [`PROXY_KEY_ENV`], not passed here.
pub fn proxy_config_args(base_url: &str) -> Vec<String> {
    let provider = format!(
        "model_providers.ember_proxy={{name=\"ember-proxy\", base_url={}, env_key=\"{PROXY_KEY_ENV}\", wire_api=\"responses\"}}",
        toml_str(base_url)
    );
    vec!["-c".into(), provider, "-c".into(), "model_provider=\"ember_proxy\"".into()]
}

/// `app-server` plus a `-c` override per MCP server setting. A server's environment (FR-A7,
/// possibly secrets) is never written here: only its variable names, as
/// `mcp_servers.<name>.env_vars=[…]`, which makes Codex forward those variables from its own
/// process environment ([`mcp_process_env`]) to the MCP server.
///
/// An allow rule in [`StartRequest::allowed_tools`] (FR-T12) becomes
/// `mcp_servers.<name>.tools.<tool>.approval_mode="approve"` ([`approved_mcp_tools`]). The key and
/// its values `auto`, `prompt`, `writes`, `approve` are from the configuration reference and were
/// accepted by `codex app-server --strict-config --print-startup-config` on codex-cli 0.167.0;
/// that a real turn then calls the tool without an `mcpServer/elicitation/request` is not
/// measured.
pub(crate) fn app_server_args(req: &StartRequest) -> Vec<String> {
    let mut args = vec!["app-server".to_string()];
    if let Some((_, base)) = req.env.iter().find(|(k, _)| k == PROXY_BASE_ENV) {
        args.extend(proxy_config_args(base));
    }
    let (_, skipped) = mcp_process_env(req);
    for m in req.mcp_servers.iter().filter(|m| !skipped.contains(&m.name)) {
        let key = format!("mcp_servers.{}", m.name);
        let toml_args = format!("[{}]", m.args.iter().map(|a| toml_str(a)).collect::<Vec<_>>().join(", "));
        args.push("-c".into());
        args.push(format!("{key}.command={}", toml_str(&m.command)));
        args.push("-c".into());
        args.push(format!("{key}.args={toml_args}"));
        if let Some(secs) = m.startup_timeout_secs {
            args.push("-c".into());
            args.push(format!("{key}.startup_timeout_sec={secs}"));
        }
        if !m.env.is_empty() {
            let names = m.env.iter().map(|(k, _)| toml_str(k)).collect::<Vec<_>>().join(", ");
            args.push("-c".into());
            args.push(format!("{key}.env_vars=[{names}]"));
        }
    }
    for (server, tool) in approved_mcp_tools(req, &skipped) {
        args.push("-c".into());
        args.push(format!("mcp_servers.{server}.tools.{tool}.approval_mode=\"approve\""));
    }
    args
}

/// The `(server, tool)` pairs Codex may call without asking: every entry of
/// [`StartRequest::allowed_tools`] of the form `mcp__<server>__<tool>` whose server is one this
/// request registers (and did not skip). A rule for any other server is dropped, so the request
/// can never loosen a server from the user's own `config.toml`, and there is no server-wide
/// default. Both names must be TOML bare keys (letters, digits, `-`, `_`), because they are
/// written into a dotted key.
fn approved_mcp_tools<'a>(req: &'a StartRequest, skipped: &[String]) -> Vec<(&'a str, &'a str)> {
    fn bare(s: &str) -> bool {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }
    let mut out: Vec<(&'a str, &'a str)> = Vec::new();
    for rule in &req.allowed_tools {
        let Some(rest) = rule.strip_prefix("mcp__") else { continue };
        for m in req.mcp_servers.iter().filter(|m| !skipped.contains(&m.name)) {
            let Some(tool) = rest.strip_prefix(m.name.as_str()).and_then(|t| t.strip_prefix("__")) else {
                continue;
            };
            let pair = (m.name.as_str(), tool);
            if bare(pair.0) && bare(pair.1) && !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    out
}

/// The app-server process environment carrying the MCP servers' variables, and the names of
/// servers left out because one of their variables is already set to a different value by an
/// earlier server (one process environment cannot hold both).
pub(crate) fn mcp_process_env(req: &StartRequest) -> (Vec<(String, String)>, Vec<String>) {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut skipped = Vec::new();
    for m in &req.mcp_servers {
        let clash = m.env.iter().any(|(k, v)| env.iter().any(|(k2, v2)| k2 == k && v2 != v));
        if clash {
            tracing::warn!(
                server = %m.name,
                "MCP server left out for Codex: an environment variable it needs is set to a different value by another MCP server"
            );
            skipped.push(m.name.clone());
            continue;
        }
        for (k, v) in &m.env {
            if !env.iter().any(|(k2, _)| k2 == k) {
                env.push((k.clone(), v.clone()));
            }
        }
    }
    (env, skipped)
}

/// A TOML basic string.
fn toml_str(s: &str) -> String {
    crate::browser::agent::toml_str(s)
}

/// `codex-cli 0.155.1` → `0.155.1`.
fn parse_version(stdout: &str) -> Option<String> {
    stdout.lines().next()?.split_whitespace().last().and_then(super::version_token)
}

fn initialize_params() -> Value {
    // `environment/*` and the `environments` fields exist only in the experimental API.
    let capabilities = json!({ "experimentalApi": true, "requestAttestation": false });
    json!({
        "clientInfo": { "name": "ember", "title": null, "version": env!("CARGO_PKG_VERSION") },
        "capabilities": capabilities,
    })
}

/// `EnvironmentAddParams`.
fn environment_add_params(remote: &RemoteExec) -> Value {
    json!({ "environmentId": remote.environment_id, "execServerUrl": remote.exec_server_url })
}

/// `environments: Array<TurnEnvironmentParams>` selecting `remote` with the session's cwd.
fn environments_param(remote: &RemoteExec, cwd: &std::path::Path) -> Value {
    json!([{ "environmentId": remote.environment_id, "cwd": cwd.to_string_lossy() }])
}

/// The id of the `keep`-th completed turn (1-based, oldest first) in a `thread/turns/list`
/// response, the `lastTurnId` of a fork through that turn (FR-S5).
fn fork_turn_id(list: &Value, keep: usize) -> Option<String> {
    let turns = list.get("data")?.as_array()?;
    turns
        .iter()
        .filter(|t| t.get("status").and_then(Value::as_str) == Some("completed"))
        .nth(keep.checked_sub(1)?)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// `result.thread.id` of a `thread/start` / `thread/resume` response.
fn thread_id_of(result: &Value) -> Option<String> {
    result.pointer("/thread/id")?.as_str().map(str::to_string)
}

fn text_input(text: &str) -> Value {
    json!([{ "type": "text", "text": text, "text_elements": [] }])
}

// ---------------------------------------------------------------------------------------------
// Connection

type Reply = Result<Value, String>;

/// One app-server process's JSON-RPC connection.
struct Conn {
    stdin: tokio::sync::Mutex<Option<AgentStdin>>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Reply>>>,
    next_id: AtomicI64,
    mapper: Mutex<Mapper>,
    /// Set by `shutdown`, so the reader does not report the exit as an error.
    closing: AtomicBool,
    /// Set by the reader at the end of the output: no request can be answered any more.
    exited: AtomicBool,
}

impl Conn {
    async fn write(&self, msg: &Value) -> anyhow::Result<()> {
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        let stdin = stdin.as_mut().ok_or_else(|| anyhow!("codex app-server is shut down"))?;
        stdin.write_all(&line).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self.write(&json!({ "id": id, "method": method, "params": params })).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        // Under a shim a write to an ended agent succeeds. The reader sets `exited` before it
        // clears `pending`, so a request entered after that is dropped here.
        if self.exited.load(Ordering::SeqCst) {
            self.pending.lock().unwrap().remove(&id);
        }
        match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(message))) => Err(anyhow!("codex {method} failed: {message}")),
            Ok(Err(_)) => Err(anyhow!("codex app-server exited during {method}")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(anyhow!("codex {method} timed out"))
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> anyhow::Result<()> {
        let mut msg = json!({ "method": method });
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.write(&msg).await
    }
}

async fn read_loop(
    conn: Arc<Conn>,
    stdout: AgentStdout,
    events: mpsc::Sender<AgentEvent>,
) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            tracing::warn!(target: "codex", "ignoring non-JSON line from app-server: {line}");
            continue;
        };
        let null = Value::Null;
        let params = msg.get("params").unwrap_or(&null);
        let out = match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
            (Some(method), Some(id)) => {
                let mapped =
                    conn.mapper.lock().unwrap().on_server_request(id.clone(), method, params);
                match mapped {
                    Ok(evs) => evs,
                    Err(message) => {
                        tracing::warn!(target: "codex", "unsupported server request {method}");
                        let reply =
                            json!({ "id": id, "error": { "code": -32601, "message": message } });
                        if let Err(e) = conn.write(&reply).await {
                            tracing::warn!(target: "codex", "failed to answer {method}: {e:#}");
                        }
                        Vec::new()
                    }
                }
            }
            (Some(method), None) => conn.mapper.lock().unwrap().on_notification(method, params),
            (None, Some(id)) => {
                let waiter = id.as_i64().and_then(|id| conn.pending.lock().unwrap().remove(&id));
                if let Some(waiter) = waiter {
                    let reply = match msg.get("error") {
                        Some(err) => Err(err
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| err.to_string())),
                        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = waiter.send(reply);
                }
                Vec::new()
            }
            (None, None) => Vec::new(),
        };
        for ev in out {
            if events.send(ev).await.is_err() {
                return;
            }
        }
    }
    // EOF: fail outstanding requests, and report an unexpected exit.
    conn.exited.store(true, Ordering::SeqCst);
    conn.pending.lock().unwrap().clear();
    if !conn.closing.load(Ordering::Relaxed) {
        let evs = conn.mapper.lock().unwrap().on_exit();
        for ev in evs {
            let _ = events.send(ev).await;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Run

struct CodexRun {
    conn: Arc<Conn>,
    child: Option<ProcHandle>,
    events: mpsc::Sender<AgentEvent>,
    /// `true` once the app-server closed its stdout and the reader reported everything.
    ended: tokio::sync::watch::Receiver<bool>,
    thread_id: String,
    /// `environments` for every `turn/start`: the executor the tools run through.
    environments: Value,
    /// The session's effort for every `turn/start` (FR-L16a).
    effort: Option<String>,
}

/// `turn/start` params (`TurnStartParams`, codex-cli 0.167.0): the input, the executor's
/// `environments`, and `effort` (`low`, `medium`, `high`) when the session has one.
fn turn_start_params(thread_id: &str, text: &str, environments: &Value, effort: Option<&str>) -> Value {
    let mut params = json!({ "threadId": thread_id, "input": text_input(text), "environments": environments });
    if let Some(e) = effort {
        params["effort"] = json!(e.to_ascii_lowercase());
    }
    params
}

impl CodexRun {
    /// Add `text` to the running turn with `turn/steer` (what Codex's own clients do with a
    /// follow-up mid-turn). `false` when no turn runs or Codex refused it.
    async fn steer_running_turn(&self, text: &str) -> bool {
        let active = self.conn.mapper.lock().unwrap().turn_id.clone();
        let Some(turn_id) = active else { return false };
        let steer = self
            .conn
            .request(
                "turn/steer",
                json!({ "threadId": self.thread_id, "input": text_input(text), "expectedTurnId": turn_id }),
            )
            .await;
        match steer {
            Ok(_) => true,
            Err(e) => {
                tracing::debug!(target: "codex", "turn/steer failed: {e:#}");
                false
            }
        }
    }
}

#[async_trait]
impl AgentRun for CodexRun {
    async fn send(&mut self, text: &str) -> anyhow::Result<()> {
        // The turn may have ended between our check and the request: then start a new one.
        if self.steer_running_turn(text).await {
            return Ok(());
        }
        let params =
            turn_start_params(&self.thread_id, text, &self.environments, self.effort.as_deref());
        let resp = self.conn.request("turn/start", params).await;
        match resp {
            Ok(resp) => {
                if let Some(turn_id) = resp.pointer("/turn/id").and_then(Value::as_str) {
                    self.conn.mapper.lock().unwrap().turn_accepted(turn_id);
                }
                Ok(())
            }
            Err(e) => {
                // The session already recorded the message and is running; end that turn.
                let _ = self.events.send(AgentEvent::Error { message: format!("{e:#}") }).await;
                let _ =
                    self.events.send(AgentEvent::TurnEnded { outcome: TurnOutcome::Failed }).await;
                Err(e)
            }
        }
    }

    /// FR-T3 mid-turn delivery (#997): `turn/steer` with `expectedTurnId` (in the 0.167.0
    /// binary); its success is the acceptance, and the message enters the session's events then.
    /// No turn, or an error, leaves the text with the caller for the turn end.
    async fn steer(&mut self, text: &str) -> anyhow::Result<Option<tokio::sync::oneshot::Receiver<bool>>> {
        if !self.steer_running_turn(text).await {
            return Ok(None);
        }
        self.events.send(AgentEvent::UserMessage { text: text.to_string() }).await?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(true);
        Ok(Some(rx))
    }

    async fn answer(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> anyhow::Result<()> {
        let pending = self
            .conn
            .mapper
            .lock()
            .unwrap()
            .approvals
            .remove(approval_id)
            .ok_or_else(|| anyhow!("unknown approval {approval_id}"))?;
        let reply =
            json!({ "id": pending.rpc_id, "result": approval_response(&pending, decision) });
        self.conn.write(&reply).await
    }

    async fn interrupt(&mut self) -> anyhow::Result<()> {
        let active = self.conn.mapper.lock().unwrap().turn_id.clone();
        if let Some(turn_id) = active {
            self.conn
                .request("turn/interrupt", json!({ "threadId": self.thread_id, "turnId": turn_id }))
                .await?;
        }
        Ok(())
    }

    async fn shutdown(&mut self) -> anyhow::Result<()> {
        self.conn.closing.store(true, Ordering::Relaxed);
        // Closing stdin makes app-server exit; the thread stays on disk for `thread/resume`.
        self.conn.stdin.lock().await.take();
        if let Some(handle) = self.child.take() {
            handle.shutdown(EXIT_GRACE).await?;
        }
        Ok(())
    }

    fn ended(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.ended.clone())
    }
}

// ---------------------------------------------------------------------------------------------
// Mapping (pure; unit-tested against fixtures)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalKind {
    /// `item/commandExecution/requestApproval`
    Command,
    /// `item/fileChange/requestApproval`
    FileChange,
    /// `item/permissions/requestApproval`
    Permissions,
    /// Legacy `execCommandApproval` / `applyPatchApproval` (answered with `ReviewDecision`).
    Legacy,
    /// `mcpServer/elicitation/request` of the `ember-channels` server asking to run
    /// `channel_post` (FR-T12), answered `{action, content}`.
    Elicitation,
}

/// The card note of a `channel_post` call Codex asks about because a configuration layer the name
/// check does not read is present (FR-T12).
pub const CHANNEL_UNVERIFIED_NOTE: &str =
    "서버 이름을 확인하지 못했습니다. 이 요청이 Ember 채널 도구에서 온 것인지 확인한 뒤 허용해 주세요.";
/// The same in English, in the event input for logs.
pub const CHANNEL_UNVERIFIED_REASON: &str = "unverified server name: a Codex configuration layer the name check does not read is present, so channel_post was not auto-approved";

/// Whether `req` registers `ember-channels` without the `channel_post` allow rule: the A2A hook
/// left the rule out because the server name is unverified (FR-T12), so Codex asks.
fn channel_post_unverified(req: &StartRequest) -> bool {
    req.mcp_servers.iter().any(|m| m.name == crate::a2a::CHANNEL_MCP_SERVER)
        && !req.allowed_tools.iter().any(|t| t == crate::a2a::CHANNEL_POST_TOOL)
}

#[derive(Debug, Clone)]
struct PendingApproval {
    rpc_id: Value,
    kind: ApprovalKind,
    params: Value,
}

#[derive(Default)]
struct Mapper {
    thread_id: Option<String>,
    /// The running turn, if any.
    turn_id: Option<String>,
    /// The last turn that finished, so a late `turn/start` response does not revive it.
    last_finished_turn: Option<String>,
    /// Tool items seen in `item/started`: item id → (tool name, input).
    tools: HashMap<String, (String, Value)>,
    /// Approvals waiting for `answer`, by approval id.
    approvals: HashMap<String, PendingApproval>,
    /// Token usage summed over this turn's model calls.
    turn_usage: (u64, u64),
    last_total_tokens: Option<u64>,
    /// FR-L18.12: the newest `(last.totalTokens, modelContextWindow)` this turn, reported with
    /// the turn's end.
    turn_context: Option<(u64, u64)>,
    /// An `Error` was already emitted for this turn.
    turn_errored: bool,
    /// Reset times (Unix ms) of the windows the latest `account/rateLimits/updated` showed
    /// exhausted, and whether a
    /// `RateLimited` was already emitted for the current exhaustion.
    limit_resets: Vec<i64>,
    limit_reported: bool,
    /// The session's `channel_post` call is not auto-approved because its server name is
    /// unverified ([`channel_post_unverified`]): its card carries [`CHANNEL_UNVERIFIED_NOTE`].
    channel_unverified: bool,
}

impl Mapper {
    fn turn_accepted(&mut self, turn_id: &str) {
        if self.turn_id.is_none() && self.last_finished_turn.as_deref() != Some(turn_id) {
            self.turn_id = Some(turn_id.to_string());
        }
    }

    fn on_notification(&mut self, method: &str, p: &Value) -> Vec<AgentEvent> {
        match method {
            "turn/started" => {
                if let Some(id) = p.pointer("/turn/id").and_then(Value::as_str) {
                    self.turn_id = Some(id.to_string());
                }
                Vec::new()
            }
            "turn/completed" => self.turn_completed(p),
            "item/agentMessage/delta" => match str_at(p, "/delta") {
                Some(d) if !d.is_empty() => {
                    vec![AgentEvent::AssistantDelta { text: d.to_string() }]
                }
                _ => Vec::new(),
            },
            "item/started" => self.item_started(&p["item"]),
            "item/completed" => self.item_completed(&p["item"]),
            "thread/tokenUsage/updated" => {
                let total = p.pointer("/tokenUsage/total/totalTokens").and_then(Value::as_u64);
                if total.is_none() || total != self.last_total_tokens {
                    self.last_total_tokens = total;
                    self.turn_usage.0 += u64_at(p, "/tokenUsage/last/inputTokens");
                    self.turn_usage.1 += u64_at(p, "/tokenUsage/last/outputTokens");
                }
                let used = p.pointer("/tokenUsage/last/totalTokens").and_then(Value::as_u64);
                let window = p.pointer("/tokenUsage/modelContextWindow").and_then(Value::as_u64).filter(|w| *w > 0);
                if let (Some(used), Some(window)) = (used, window) {
                    self.turn_context = Some((used, window));
                }
                Vec::new()
            }
            "error" if p["willRetry"] != json!(true) => {
                self.turn_errored = true;
                let message = str_at(p, "/error/message").unwrap_or("codex error").to_string();
                let mut out = Vec::new();
                // `codexErrorInfo` is `"usageLimitExceeded"` (plan quota) or
                // `"rateLimitExceeded"` (HTTP 429 after retries) per the 0.155.1 schema
                // (`ErrorNotification` → `TurnError.codexErrorInfo`).
                if matches!(
                    str_at(p, "/error/codexErrorInfo"),
                    Some("usageLimitExceeded" | "rateLimitExceeded")
                ) {
                    self.limit_reported = true;
                    let resets_at = self.limit_resets.iter().copied().max();
                    out.push(AgentEvent::RateLimited { resets_at, message: message.clone() });
                }
                out.push(AgentEvent::Error { message });
                out
            }
            // `{"rateLimits":{"primary":{"usedPercent":…,"windowDurationMins":…,"resetsAt":<unix s>},
            // "secondary":…,"rateLimitReachedType":…}}` (0.155.1 schema,
            // `AccountRateLimitsUpdatedNotification`). Updates are sparse: absent windows keep their
            // last value. A window at 100% or a reached-type means the account is exhausted.
            "account/rateLimits/updated" => self.rate_limits_updated(&p["rateLimits"]),
            "serverRequest/resolved" => {
                let id = &p["requestId"];
                self.approvals.retain(|_, a| &a.rpc_id != id);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn rate_limits_updated(&mut self, rl: &Value) -> Vec<AgentEvent> {
        let windows: Vec<&Value> =
            ["primary", "secondary"].iter().map(|k| &rl[*k]).filter(|w| w.is_object()).collect();
        if windows.is_empty() && rl["rateLimitReachedType"].is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        // FR-L20d: the fullest window, for the profile threshold.
        if let Some(top) = windows
            .iter()
            .filter(|w| w["usedPercent"].is_number())
            .max_by_key(|w| w["usedPercent"].as_f64().map_or(0, |p| p.round() as i64))
        {
            let pct = top["usedPercent"].as_f64().unwrap_or(0.0).round().clamp(0.0, 100.0) as u8;
            out.push(AgentEvent::AccountUsage {
                used_percent: pct,
                resets_at: top["resetsAt"].as_i64().map(|s| s * 1000),
            });
        }
        let exhausted: Vec<i64> = windows
            .iter()
            .filter(|w| w["usedPercent"].as_i64().unwrap_or(0) >= 100)
            .filter_map(|w| w["resetsAt"].as_i64().map(|s| s * 1000))
            .collect();
        let reached = !rl["rateLimitReachedType"].is_null()
            || windows.iter().any(|w| w["usedPercent"].as_i64().unwrap_or(0) >= 100);
        if !windows.is_empty() {
            self.limit_resets = exhausted.clone();
        }
        if !reached {
            self.limit_reported = false;
            return out;
        }
        if std::mem::replace(&mut self.limit_reported, true) {
            return out;
        }
        let kind = rl["rateLimitReachedType"].as_str().unwrap_or("rate_limit_reached");
        out.push(AgentEvent::RateLimited {
            resets_at: exhausted.into_iter().max(),
            message: format!("Codex {kind}"),
        });
        out
    }

    fn turn_completed(&mut self, p: &Value) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        let outcome = match str_at(p, "/turn/status") {
            Some("interrupted") => TurnOutcome::Interrupted,
            Some("failed") => TurnOutcome::Failed,
            _ => TurnOutcome::Completed,
        };
        if outcome == TurnOutcome::Failed && !self.turn_errored {
            let message = str_at(p, "/turn/error/message").unwrap_or("turn failed").to_string();
            out.push(AgentEvent::Error { message });
        }
        let (input_tokens, output_tokens) = std::mem::take(&mut self.turn_usage);
        if input_tokens + output_tokens > 0 {
            out.push(AgentEvent::Usage { input_tokens, output_tokens });
        }
        if let Some((used_tokens, window_tokens)) = self.turn_context.take() {
            out.push(AgentEvent::Context { used_tokens, window_tokens, model: None });
        }
        out.push(AgentEvent::TurnEnded { outcome });
        self.last_finished_turn = str_at(p, "/turn/id").map(str::to_string).or(self.turn_id.take());
        self.turn_id = None;
        self.turn_errored = false;
        self.tools.clear();
        self.approvals.clear();
        out
    }

    fn item_started(&mut self, item: &Value) -> Vec<AgentEvent> {
        let Some((name, input)) = tool_of(item) else {
            return Vec::new();
        };
        let Some(id) = str_at(item, "/id") else {
            return Vec::new();
        };
        self.tools.insert(id.to_string(), (name.clone(), input.clone()));
        vec![AgentEvent::ToolCall { call_id: id.to_string(), name, input }]
    }

    fn item_completed(&mut self, item: &Value) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        if item["type"] == "agentMessage" {
            if let Some(text) = str_at(item, "/text").filter(|t| !t.is_empty()) {
                out.push(AgentEvent::AssistantMessage { text: text.to_string() });
            }
            return out;
        }
        let Some((name, input)) = tool_of(item) else {
            return out;
        };
        let Some(id) = str_at(item, "/id") else {
            return out;
        };
        // A tool item that completed without `item/started` still gets its call.
        if self.tools.remove(id).is_none() {
            out.push(AgentEvent::ToolCall { call_id: id.to_string(), name, input });
        }
        let (output, is_error) = tool_result(item);
        out.push(AgentEvent::ToolResult { call_id: id.to_string(), output, is_error });
        out
    }

    /// Map a server request. `Err` carries the error message to answer unsupported requests with.
    fn on_server_request(
        &mut self,
        rpc_id: Value,
        method: &str,
        p: &Value,
    ) -> Result<Vec<AgentEvent>, String> {
        let (kind, approval_id, tool, input) = match method {
            "item/commandExecution/requestApproval" => {
                let id = str_at(p, "/approvalId").or(str_at(p, "/itemId")).unwrap_or_default();
                let mut input = obj(&[("command", &p["command"]), ("cwd", &p["cwd"])]);
                add_reason(&mut input, p);
                (ApprovalKind::Command, id, "command".to_string(), input)
            }
            "item/fileChange/requestApproval" => {
                let id = str_at(p, "/itemId").unwrap_or_default();
                let (tool, mut input) = self
                    .tools
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| ("file_change".into(), json!({})));
                add_reason(&mut input, p);
                if let Some(root) = p.get("grantRoot").filter(|v| !v.is_null()) {
                    input["grantRoot"] = root.clone();
                }
                (ApprovalKind::FileChange, id, tool, input)
            }
            "item/permissions/requestApproval" => {
                let id = str_at(p, "/itemId").unwrap_or_default();
                let mut input = obj(&[("permissions", &p["permissions"]), ("cwd", &p["cwd"])]);
                add_reason(&mut input, p);
                (ApprovalKind::Permissions, id, "permissions".to_string(), input)
            }
            "execCommandApproval" => {
                let id = str_at(p, "/approvalId").or(str_at(p, "/callId")).unwrap_or_default();
                let command = match &p["command"] {
                    Value::Array(argv) => {
                        json!(argv.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                    }
                    other => other.clone(),
                };
                let mut input = obj(&[("command", &command), ("cwd", &p["cwd"])]);
                add_reason(&mut input, p);
                (ApprovalKind::Legacy, id, "command".to_string(), input)
            }
            "applyPatchApproval" => {
                let id = str_at(p, "/callId").unwrap_or_default();
                let mut input = obj(&[("changes", &p["fileChanges"])]);
                add_reason(&mut input, p);
                (ApprovalKind::Legacy, id, "file_change".to_string(), input)
            }
            // Only the channel tool's approval (an elicitation with no fields to fill) becomes a
            // card; any other elicitation is refused as before.
            "mcpServer/elicitation/request"
                if str_at(p, "/serverName") == Some(crate::a2a::CHANNEL_MCP_SERVER)
                    && p.pointer("/requestedSchema/properties")
                        .and_then(Value::as_object)
                        .is_some_and(|m| m.is_empty()) =>
            {
                let mut input = json!({
                    "server": crate::a2a::CHANNEL_MCP_SERVER,
                    "message": str_at(p, "/message").unwrap_or_default(),
                    // No per-session answer exists, and the call must not be remembered.
                    "allow_always": false,
                });
                if self.channel_unverified {
                    input["note"] = json!(CHANNEL_UNVERIFIED_NOTE);
                    input["log_reason"] = json!(CHANNEL_UNVERIFIED_REASON);
                }
                let mut approval_id = format!("elicitation#{rpc_id}");
                if self.approvals.contains_key(&approval_id) {
                    approval_id = format!("{approval_id}#{}", self.approvals.len());
                }
                self.approvals.insert(
                    approval_id.clone(),
                    PendingApproval { rpc_id, kind: ApprovalKind::Elicitation, params: p.clone() },
                );
                // `needs_person`: approve-everything does not answer it, since Codex asks only when
                // the auto-approval was left out (the server name is unverified).
                return Ok(vec![AgentEvent::ApprovalRequested {
                    approval_id,
                    tool: crate::a2a::CHANNEL_POST_TOOL.to_string(),
                    input,
                    needs_person: true,
                    no_allow_once: false,
                }]);
            }
            other => return Err(format!("ember does not handle {other}")),
        };
        let mut approval_id = approval_id.to_string();
        if approval_id.is_empty() || self.approvals.contains_key(&approval_id) {
            approval_id = format!("{approval_id}#{rpc_id}");
        }
        self.approvals
            .insert(approval_id.clone(), PendingApproval { rpc_id, kind, params: p.clone() });
        Ok(vec![AgentEvent::ApprovalRequested { approval_id, tool, input, needs_person: false, no_allow_once: false }])
    }

    /// The app-server exited without being asked to.
    fn on_exit(&mut self) -> Vec<AgentEvent> {
        let mut out = vec![AgentEvent::Error { message: "codex app-server exited".into() }];
        if self.turn_id.take().is_some() {
            out.push(AgentEvent::TurnEnded { outcome: TurnOutcome::Failed });
        }
        self.approvals.clear();
        out
    }
}

/// The result object answering an approval request.
fn approval_response(a: &PendingApproval, decision: ApprovalDecision) -> Value {
    match a.kind {
        ApprovalKind::Command | ApprovalKind::FileChange => {
            // Newer servers list what they accept; respect it when present.
            let offered = |d: &str| match a.params.get("availableDecisions") {
                Some(Value::Array(list)) => list.iter().any(|v| v == d),
                _ => true,
            };
            let decision = match decision {
                ApprovalDecision::AllowOnce => "accept",
                ApprovalDecision::AllowAlways if offered("acceptForSession") => "acceptForSession",
                ApprovalDecision::AllowAlways => "accept",
                ApprovalDecision::Deny if offered("decline") => "decline",
                ApprovalDecision::Deny => "cancel",
            };
            json!({ "decision": decision })
        }
        ApprovalKind::Permissions => match decision {
            ApprovalDecision::Deny => json!({ "permissions": {}, "scope": "turn" }),
            allow => {
                let scope = if allow == ApprovalDecision::AllowAlways { "session" } else { "turn" };
                json!({ "permissions": strip_nulls(&a.params["permissions"]), "scope": scope })
            }
        },
        // Elicitation has no per-session answer: always counts as once.
        ApprovalKind::Elicitation => match decision {
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => json!({ "action": "accept", "content": {} }),
            ApprovalDecision::Deny => json!({ "action": "decline" }),
        },
        ApprovalKind::Legacy => match decision {
            ApprovalDecision::AllowOnce => json!({ "decision": "approved" }),
            ApprovalDecision::AllowAlways => json!({ "decision": "approved_for_session" }),
            ApprovalDecision::Deny => {
                json!({ "decision": { "denied": { "rejection": "Denied by the user in Ember." } } })
            }
        },
    }
}

/// Tool name and input for a tool-like `ThreadItem`, or `None` for other items.
fn tool_of(item: &Value) -> Option<(String, Value)> {
    match item["type"].as_str()? {
        "commandExecution" => {
            Some(("command".into(), obj(&[("command", &item["command"]), ("cwd", &item["cwd"])])))
        }
        "fileChange" => Some(("file_change".into(), obj(&[("changes", &item["changes"])]))),
        "mcpToolCall" => Some((
            format!("mcp__{}__{}", str_at(item, "/server")?, str_at(item, "/tool")?),
            item["arguments"].clone(),
        )),
        "dynamicToolCall" => Some((str_at(item, "/tool")?.to_string(), item["arguments"].clone())),
        _ => None,
    }
}

/// Output and error flag of a completed tool item.
fn tool_result(item: &Value) -> (String, bool) {
    let status = str_at(item, "/status").unwrap_or("completed");
    match item["type"].as_str() {
        Some("commandExecution") => {
            let exit_ok = item["exitCode"].as_i64().is_none_or(|c| c == 0);
            let output = match str_at(item, "/aggregatedOutput") {
                Some(o) => o.to_string(),
                None if status == "declined" => "declined".to_string(),
                None => String::new(),
            };
            (output, status != "completed" || !exit_ok)
        }
        Some("fileChange") => {
            let lines: Vec<String> = item["changes"]
                .as_array()
                .map(|cs| {
                    cs.iter()
                        .map(|c| {
                            let kind = str_at(c, "/kind/type").unwrap_or("update");
                            format!("{kind} {}", str_at(c, "/path").unwrap_or("?"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut output = lines.join("\n");
            if status != "completed" {
                output = format!("{status}\n{output}").trim_end().to_string();
            }
            (output, status != "completed")
        }
        Some("mcpToolCall") => match str_at(item, "/error/message") {
            Some(message) => (message.to_string(), true),
            None => (content_text(&item["result"]["content"]), status != "completed"),
        },
        Some("dynamicToolCall") => (
            content_text(&item["contentItems"]),
            item["success"] == json!(false) || status == "failed",
        ),
        _ => (String::new(), false),
    }
}

/// Text of MCP / dynamic tool content items; non-text items as JSON.
fn content_text(content: &Value) -> String {
    content
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|c| c["text"].as_str().map(str::to_string).unwrap_or_else(|| c.to_string()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

fn u64_at(v: &Value, ptr: &str) -> u64 {
    v.pointer(ptr).and_then(Value::as_u64).unwrap_or(0)
}

/// An object of the non-null fields given.
fn obj(fields: &[(&str, &Value)]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.to_string(), (*v).clone()))
            .collect(),
    )
}

fn add_reason(input: &mut Value, p: &Value) {
    if let (Some(reason), Some(map)) = (str_at(p, "/reason"), input.as_object_mut()) {
        map.insert("reason".into(), json!(reason));
    }
}

fn strip_nulls(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), strip_nulls(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fork_turn_id_picks_the_nth_completed_turn() {
        let list = json!({ "data": [
            { "id": "t1", "status": "completed" },
            { "id": "t2", "status": "interrupted" },
            { "id": "t3", "status": "completed" },
        ] });
        assert_eq!(fork_turn_id(&list, 1).as_deref(), Some("t1"));
        assert_eq!(fork_turn_id(&list, 2).as_deref(), Some("t3"));
        assert_eq!(fork_turn_id(&list, 3), None);
        assert_eq!(fork_turn_id(&list, 0), None);
    }

    use super::*;

    /// One fixture line: `{"dir": "in" | "out" | "note", "msg": …}`.
    fn fixture(text: &str) -> Vec<(String, Value)> {
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                (v["dir"].as_str().unwrap().to_string(), v["msg"].clone())
            })
            .collect()
    }

    #[test]
    fn mcp_servers_become_config_overrides() {
        assert_eq!(app_server_args(&StartRequest::default()), ["app-server"]);
        let req = StartRequest {
            mcp_servers: vec![crate::agents::McpServer {
                name: "ember-browser".into(),
                command: "/opt/bin/npx".into(),
                args: vec!["-y".into(), "@playwright/mcp@latest".into(), "--cdp-endpoint=ws://h/c".into()],
                startup_timeout_secs: Some(60),
                always_load: false,
                env: Vec::new(),
            }],
            ..Default::default()
        };
        assert_eq!(
            app_server_args(&req),
            [
                "app-server",
                "-c",
                "mcp_servers.ember-browser.command=\"/opt/bin/npx\"",
                "-c",
                "mcp_servers.ember-browser.args=[\"-y\", \"@playwright/mcp@latest\", \"--cdp-endpoint=ws://h/c\"]",
                "-c",
                "mcp_servers.ember-browser.startup_timeout_sec=60",
            ]
        );
    }

    /// FR-A7: registry environment reaches the MCP server through Codex's process environment
    /// and `env_vars`; values never appear in the arguments.
    #[test]
    fn mcp_env_is_forwarded_by_name_not_value() {
        let server = |name: &str, val: &str| crate::agents::McpServer {
            name: name.into(),
            command: "gh-mcp".into(),
            args: vec![],
            startup_timeout_secs: None,
            always_load: false,
            env: vec![("GITHUB_TOKEN".into(), val.into()), ("LOG".into(), "1".into())],
        };
        let req = StartRequest {
            mcp_servers: vec![server("github", "ghp_SECRET1"), server("other", "ghp_SECRET2")],
            ..Default::default()
        };
        let args = app_server_args(&req);
        assert!(args.contains(&"mcp_servers.github.env_vars=[\"GITHUB_TOKEN\", \"LOG\"]".to_string()), "{args:?}");
        assert!(!args.join(" ").contains("SECRET"), "{args:?}");
        assert!(!args.iter().any(|a| a.starts_with("mcp_servers.other.")), "clashing server left out");
        let (env, skipped) = mcp_process_env(&req);
        assert_eq!(env, [("GITHUB_TOKEN".to_string(), "ghp_SECRET1".to_string()), ("LOG".into(), "1".into())]);
        assert_eq!(skipped, ["other".to_string()]);
    }

    #[test]
    fn instructions_become_developer_instructions() {
        let req = StartRequest { instructions: Some("use ember-a2a".into()), ..Default::default() };
        let p = CodexAdapter::new("codex").thread_params(&req);
        assert_eq!(p.get("developerInstructions"), Some(&json!("use ember-a2a")));
        let p = CodexAdapter::new("codex").thread_params(&StartRequest::default());
        assert!(!p.contains_key("developerInstructions"));
    }

    #[test]
    fn remote_computer_params_follow_the_experimental_schema() {
        let remote = RemoteExec {
            environment_id: "ember-pi".into(),
            exec_server_url: "ws://127.0.0.1:4100/s3cret".into(),
        };
        // InitializeCapabilities: both non-optional fields present.
        assert_eq!(
            initialize_params()["capabilities"],
            json!({ "experimentalApi": true, "requestAttestation": false })
        );
        assert_eq!(
            environment_add_params(&remote),
            json!({ "environmentId": "ember-pi", "execServerUrl": "ws://127.0.0.1:4100/s3cret" })
        );
        assert_eq!(
            environments_param(&remote, std::path::Path::new("/home/pi/proj")),
            json!([{ "environmentId": "ember-pi", "cwd": "/home/pi/proj" }])
        );
    }

    const SESSION: &str = include_str!("../../tests/fixtures/codex/session.jsonl");
    const SYNTHETIC: &str = include_str!("../../tests/fixtures/codex/synthetic.jsonl");

    /// Feed every inbound notification and server request to a mapper, the way `read_loop` does.
    fn replay(m: &mut Mapper, lines: &[(String, Value)]) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        for (dir, msg) in lines {
            if dir != "in" {
                continue;
            }
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
                (Some(method), Some(id)) => {
                    out.extend(m.on_server_request(id.clone(), method, &params).unwrap())
                }
                (Some(method), None) => out.extend(m.on_notification(method, &params)),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn fr_l18_12_codex_token_usage_reports_context() {
        let mut m = Mapper::default();
        let update = |last: u64, window: Value| {
            json!({"tokenUsage": {"total": {"totalTokens": last}, "last": {"totalTokens": last, "inputTokens": last, "outputTokens": 0}, "modelContextWindow": window}})
        };
        m.on_notification("thread/tokenUsage/updated", &update(100, json!(1000)));
        m.on_notification("thread/tokenUsage/updated", &update(300, json!(1000)));
        let end = m.on_notification("turn/completed", &json!({"turn": {"id": "t", "status": "completed"}}));
        assert!(end.contains(&AgentEvent::Context { used_tokens: 300, window_tokens: 1000, model: None }));
        // Without a window nothing is reported.
        m.on_notification("thread/tokenUsage/updated", &update(400, Value::Null));
        let end = m.on_notification("turn/completed", &json!({"turn": {"id": "u", "status": "completed"}}));
        assert!(!end.iter().any(|e| matches!(e, AgentEvent::Context { .. })));
    }

    #[test]
    fn real_session_maps_to_normalised_events() {
        let lines = fixture(SESSION);
        let mut m = Mapper::default();
        let events = replay(&mut m, &lines);

        let deltas: String = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::AssistantDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let rest: Vec<_> =
            events.iter().filter(|e| !matches!(e, AgentEvent::AssistantDelta { .. })).collect();

        let exec = "exec-d6b5efae-7bce-469f-923d-bc77b68f6961";
        let command = "/bin/zsh -lc \"printf 'hi' > hello.txt && cat hello.txt | tee copy.txt\"";
        let input = json!({ "command": command, "cwd": "/tmp/ember-codex-work" });
        let message = "Created `hello.txt` with `hi` and copied it to `copy.txt` using `tee`.";
        assert_eq!(
            rest,
            vec![
                &AgentEvent::ToolCall {
                    call_id: exec.into(),
                    name: "command".into(),
                    input: input.clone()
                },
                &AgentEvent::ApprovalRequested {
                    approval_id: exec.into(),
                    tool: "command".into(),
                    input,
                    needs_person: false,
                    no_allow_once: false,
                },
                &AgentEvent::ToolResult {
                    call_id: exec.into(),
                    output: "hi".into(),
                    is_error: false
                },
                &AgentEvent::AssistantMessage { text: message.into() },
                &AgentEvent::Usage { input_tokens: 16_394 + 16_464, output_tokens: 46 + 25 },
                &AgentEvent::Context { used_tokens: 16_489, window_tokens: 258_400, model: None },
                &AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
            ]
        );
        assert_eq!(deltas, message);
        // The approval was resolved by `serverRequest/resolved`, then the turn ended.
        assert!(m.approvals.is_empty());
        assert!(m.turn_id.is_none());
    }

    /// A native fork in a fresh app-server whose tools run through an exec-server (codex-cli
    /// 0.167.0, recorded): `thread/fork` takes no `environments`, and the fork's turn, which
    /// carries them, ran its command on the executor.
    #[test]
    fn fr_s5_a_fork_on_an_executor_runs_its_tools_there() {
        let lines = fixture(include_str!("../../tests/fixtures/codex/fork-remote.jsonl"));
        let out: Vec<&Value> = lines.iter().filter(|(d, _)| d == "out").map(|(_, m)| m).collect();
        let remote = RemoteExec { environment_id: "ember-probe".into(), exec_server_url: "ws://127.0.0.1:47391".into() };
        assert_eq!(out[0]["params"], environment_add_params(&remote));
        assert_eq!(out[1]["method"], "thread/fork");
        assert!(out[1]["params"].get("environments").is_none());
        let fork = lines.iter().find(|(_, m)| m["id"] == 2 && m.get("result").is_some()).unwrap().1["result"]["thread"].clone();
        assert!(fork["environments"].as_array().unwrap().iter().any(|e| e["environmentId"] == "ember-probe"));
        let fork_id = fork["id"].as_str().unwrap();
        let text = out[2]["params"]["input"][0]["text"].as_str().unwrap();
        let envs = environments_param(&remote, std::path::Path::new("/w"));
        // The recording probe sent its input without `text_elements`, so the turn is compared on
        // the thread and the executor, which are what route the fork's tools.
        let sent = turn_start_params(fork_id, text, &envs, None);
        assert_eq!(out[2]["params"]["threadId"], sent["threadId"]);
        assert_eq!(out[2]["params"]["environments"], sent["environments"]);
        let ran = lines.iter().find(|(_, m)| m["method"] == "item/completed").unwrap().1["params"]["item"].clone();
        assert_eq!((ran["type"].as_str(), ran["exitCode"].as_i64()), (Some("commandExecution"), Some(0)));
    }

    #[test]
    fn real_session_requests_match_what_the_adapter_sends() {
        let lines = fixture(SESSION);
        let out: Vec<&Value> = lines.iter().filter(|(d, _)| d == "out").map(|(_, m)| m).collect();
        // The client info (version aside) and the approval answer are what the server accepted;
        // the capabilities are the experimental ones `remote_computer_params_follow_the_experimental_schema` checks.
        let mut init = initialize_params();
        init["clientInfo"]["version"] = json!("0.1");
        assert_eq!(out[0]["method"], "initialize");
        assert_eq!(out[0]["params"]["clientInfo"], init["clientInfo"]);
        assert_eq!(*out[1], json!({ "method": "initialized" }));
        assert_eq!(
            out[3]["params"]["input"],
            text_input(out[3]["params"]["input"][0]["text"].as_str().unwrap())
        );

        let request = lines
            .iter()
            .find(|(_, m)| m["method"] == "item/commandExecution/requestApproval")
            .map(|(_, m)| m.clone())
            .unwrap();
        let pending = PendingApproval {
            rpc_id: request["id"].clone(),
            kind: ApprovalKind::Command,
            params: request["params"].clone(),
        };
        let answer = out.iter().find(|m| m.get("result").is_some()).unwrap();
        assert_eq!(answer["result"], approval_response(&pending, ApprovalDecision::AllowOnce));

        // thread/start and thread/resume responses carry the native session id.
        let ids: Vec<String> = lines
            .iter()
            .filter(|(d, m)| d == "in" && m.pointer("/result/thread").is_some())
            .map(|(_, m)| thread_id_of(&m["result"]).unwrap())
            .collect();
        assert_eq!(ids, vec!["01a0feb1-8ab6-7a33-ad47-036d4b6560de"; 2]);
    }

    #[test]
    fn file_change_mcp_interrupt_and_failure() {
        let lines = fixture(SYNTHETIC);
        let mut m = Mapper::default();
        let events = replay(&mut m, &lines);
        let changes = json!([{
            "path": "/tmp/w/hello.txt",
            "kind": { "type": "update", "move_path": null },
            "diff": "-hi\n+hello\n",
        }]);
        assert_eq!(
            events,
            vec![
                AgentEvent::ToolCall {
                    call_id: "call_fc1".into(),
                    name: "file_change".into(),
                    input: json!({ "changes": changes }),
                },
                AgentEvent::ApprovalRequested {
                    approval_id: "call_fc1".into(),
                    tool: "file_change".into(),
                    input: json!({ "changes": changes }),
                    needs_person: false,
                    no_allow_once: false,
                },
                AgentEvent::ToolResult {
                    call_id: "call_fc1".into(),
                    output: "update /tmp/w/hello.txt".into(),
                    is_error: false,
                },
                AgentEvent::ToolCall {
                    call_id: "call_m1".into(),
                    name: "mcp__docs__search".into(),
                    input: json!({ "q": "x" }),
                },
                AgentEvent::ToolResult {
                    call_id: "call_m1".into(),
                    output: "found".into(),
                    is_error: false
                },
                AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted },
                AgentEvent::Error { message: "usage limit reached".into() },
                AgentEvent::TurnEnded { outcome: TurnOutcome::Failed },
            ]
        );
    }

    #[test]
    fn fr_l16a_turn_start_carries_the_effort() {
        let envs = json!([{ "environmentId": "ember-local", "cwd": "/w" }]);
        let p = turn_start_params("t", "hi", &envs, Some("Medium"));
        assert_eq!(p["effort"], "medium");
        assert_eq!(p["threadId"], "t");
        assert_eq!(p["environments"], envs);
        let none = turn_start_params("t", "hi", &envs, None);
        assert!(none.get("effort").is_none(), "no effort: Codex keeps its own");
    }

    #[test]
    fn fr_l20d_codex_rate_limits_report_usage() {
        let mut m = Mapper::default();
        // The fullest window wins; a window without `usedPercent` is not a figure.
        let two = json!({"rateLimits": {
            "primary": {"usedPercent": 30, "windowDurationMins": 300, "resetsAt": 1_000},
            "secondary": {"usedPercent": 72.6, "windowDurationMins": 10080, "resetsAt": 2_000}}});
        assert_eq!(
            m.on_notification("account/rateLimits/updated", &two),
            [AgentEvent::AccountUsage { used_percent: 73, resets_at: Some(2_000_000) }]
        );
        let none = json!({"rateLimits": {"primary": {"windowDurationMins": 300}}});
        assert!(m.on_notification("account/rateLimits/updated", &none).is_empty());
    }

    #[test]
    fn rate_limits_and_usage_limit_errors_become_rate_limited() {
        let mut m = Mapper::default();
        let below = json!({"rateLimits": {"primary": {"usedPercent": 80, "windowDurationMins": 300, "resetsAt": 1_790_990_000}}});
        let usage = |p: u8| AgentEvent::AccountUsage { used_percent: p, resets_at: Some(1_790_990_000_000) };
        assert_eq!(m.on_notification("account/rateLimits/updated", &below), [usage(80)]);
        let full = json!({"rateLimits": {"primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1_790_990_000}, "rateLimitReachedType": "rate_limit_reached"}});
        let limited = AgentEvent::RateLimited {
            resets_at: Some(1_790_990_000_000),
            message: "Codex rate_limit_reached".into(),
        };
        assert_eq!(m.on_notification("account/rateLimits/updated", &full), [usage(100), limited]);
        // The limit is reported once per exhaustion; the usage every time.
        assert_eq!(m.on_notification("account/rateLimits/updated", &full), [usage(100)]);
        let err = json!({"threadId": "t", "turnId": "u", "willRetry": false,
            "error": {"message": "You've hit your usage limit.", "codexErrorInfo": "usageLimitExceeded"}});
        assert_eq!(
            m.on_notification("error", &err),
            [
                AgentEvent::RateLimited {
                    resets_at: Some(1_790_990_000_000),
                    message: "You've hit your usage limit.".into(),
                },
                AgentEvent::Error { message: "You've hit your usage limit.".into() },
            ]
        );
        let other = json!({"threadId": "t", "turnId": "u", "willRetry": false,
            "error": {"message": "bad", "codexErrorInfo": "badRequest"}});
        assert_eq!(m.on_notification("error", &other), [AgentEvent::Error { message: "bad".into() }]);
    }

    #[test]
    fn approval_decisions_map_to_codex_responses() {
        let pending = |kind, params: Value| PendingApproval { rpc_id: json!(1), kind, params };
        let cmd = pending(ApprovalKind::Command, json!({}));
        assert_eq!(
            approval_response(&cmd, ApprovalDecision::AllowOnce),
            json!({"decision": "accept"})
        );
        assert_eq!(
            approval_response(&cmd, ApprovalDecision::AllowAlways),
            json!({"decision": "acceptForSession"})
        );
        assert_eq!(approval_response(&cmd, ApprovalDecision::Deny), json!({"decision": "decline"}));

        // As seen live: the server offered only accept / execpolicy amendment / cancel.
        let narrow = pending(
            ApprovalKind::Command,
            json!({ "availableDecisions": ["accept", {"acceptWithExecpolicyAmendment": {}}, "cancel"] }),
        );
        assert_eq!(
            approval_response(&narrow, ApprovalDecision::AllowAlways),
            json!({"decision": "accept"})
        );
        assert_eq!(
            approval_response(&narrow, ApprovalDecision::Deny),
            json!({"decision": "cancel"})
        );

        let file = pending(ApprovalKind::FileChange, json!({}));
        assert_eq!(
            approval_response(&file, ApprovalDecision::AllowAlways),
            json!({"decision": "acceptForSession"})
        );

        let perms = pending(
            ApprovalKind::Permissions,
            json!({ "permissions": { "network": { "enabled": true }, "fileSystem": null } }),
        );
        assert_eq!(
            approval_response(&perms, ApprovalDecision::AllowAlways),
            json!({ "permissions": { "network": { "enabled": true } }, "scope": "session" })
        );
        assert_eq!(
            approval_response(&perms, ApprovalDecision::Deny),
            json!({ "permissions": {}, "scope": "turn" })
        );

        let legacy = pending(ApprovalKind::Legacy, json!({}));
        assert_eq!(
            approval_response(&legacy, ApprovalDecision::AllowOnce),
            json!({"decision": "approved"})
        );
        assert_eq!(
            approval_response(&legacy, ApprovalDecision::AllowAlways),
            json!({"decision": "approved_for_session"})
        );
        assert!(
            approval_response(&legacy, ApprovalDecision::Deny)["decision"]["denied"].is_object()
        );
    }

    #[test]
    fn unknown_traffic_is_ignored_or_refused() {
        let mut m = Mapper::default();
        assert!(m.on_notification("something/new", &json!({"x": 1})).is_empty());
        assert!(m.on_server_request(json!(3), "item/tool/requestUserInput", &json!({})).is_err());
        assert!(m.approvals.is_empty());
    }

    #[test]
    fn late_turn_start_response_does_not_revive_a_finished_turn() {
        let mut m = Mapper::default();
        m.on_notification("turn/started", &json!({ "turn": { "id": "t1" } }));
        m.on_notification(
            "turn/completed",
            &json!({ "turn": { "id": "t1", "status": "completed" } }),
        );
        m.turn_accepted("t1");
        assert!(m.turn_id.is_none());
        m.turn_accepted("t2");
        assert_eq!(m.turn_id.as_deref(), Some("t2"));
    }

    #[test]
    fn exit_mid_turn_fails_the_turn() {
        let mut m = Mapper::default();
        m.on_notification("turn/started", &json!({ "turn": { "id": "t1" } }));
        assert_eq!(
            m.on_exit(),
            vec![
                AgentEvent::Error { message: "codex app-server exited".into() },
                AgentEvent::TurnEnded { outcome: TurnOutcome::Failed },
            ]
        );
    }

    #[test]
    fn version_is_parsed() {
        assert_eq!(parse_version("codex-cli 0.155.1\n").as_deref(), Some("0.155.1"));
        assert_eq!(parse_version(""), None);
    }

    // ---- FR-T12 (#380 c): the `channel_post` MCP tool for a Codex session ----

    /// The request as the A2A start-config hook leaves it for a Codex session.
    fn channel_request() -> StartRequest {
        StartRequest {
            mcp_servers: vec![crate::agents::McpServer {
                name: "ember-channels".into(),
                command: "/opt/ember/ember-a2a".into(),
                args: vec!["mcp".into()],
                startup_timeout_secs: Some(10),
                always_load: false,
                env: vec![
                    ("EMBER_URL".into(), "http://127.0.0.1:8740".into()),
                    ("EMBER_RUNTIME_TOKEN".into(), "tok-SECRET".into()),
                ],
            }],
            allowed_tools: vec!["mcp__ember-channels__channel_post".into()],
            ..Default::default()
        }
    }

    fn approvals(req: &StartRequest) -> Vec<String> {
        app_server_args(req).into_iter().filter(|a| a.contains("approval_mode")).collect()
    }

    /// Recorded on codex-cli 0.167.0 in an isolated `CODEX_HOME`, without a model turn:
    /// `codex -c … mcp get ember-channels --json` with exactly the overrides below.
    const MCP_GET: &str = include_str!("../../tests/fixtures/codex/mcp_get_ember_channels_0.167.0.json");
    /// Recorded on codex-cli 0.167.0: the reply to `mcpServerStatus/list` after `thread/start`,
    /// with a stand-in MCP server that lists the tool `channel_post`.
    const MCP_STATUS: &str = include_str!("../../tests/fixtures/codex/mcp_server_status_0.167.0.json");

    #[test]
    fn fr_t12_codex_overrides_are_the_ones_the_recorded_cli_resolved_to_one_stdio_server() {
        let recorded: Value = serde_json::from_str(MCP_GET).unwrap();
        let t = &recorded["transport"];
        assert_eq!(recorded["name"], "ember-channels");
        assert_eq!(recorded["enabled"], true);
        assert_eq!(t["type"], "stdio");
        assert!(t["env"].is_null(), "the configuration holds no value, only the names in env_vars");
        let args = app_server_args(&channel_request());
        let has = |a: String| assert!(args.contains(&a), "{a} not in {args:?}");
        // `Value`'s display of a string is the quoted form, which is also the TOML basic string here.
        has(format!("mcp_servers.ember-channels.command={}", t["command"]));
        has(format!("mcp_servers.ember-channels.args={}", t["args"]));
        let names: Vec<String> = t["env_vars"].as_array().unwrap().iter().map(Value::to_string).collect();
        assert_eq!(names, ["\"EMBER_URL\"", "\"EMBER_RUNTIME_TOKEN\""]);
        has(format!("mcp_servers.ember-channels.env_vars=[{}]", names.join(", ")));
        assert_eq!(recorded["startup_timeout_sec"], 10.0);
        has("mcp_servers.ember-channels.startup_timeout_sec=10".to_string());
    }

    #[test]
    fn fr_t12_codex_token_is_in_the_process_environment_and_never_an_argument() {
        let req = channel_request();
        let args = app_server_args(&req);
        assert!(!args.join("\n").contains("SECRET"), "{args:?}");
        assert!(!args.join("\n").contains("127.0.0.1"), "values stay out of the arguments: {args:?}");
        let (env, skipped) = mcp_process_env(&req);
        assert!(skipped.is_empty());
        assert_eq!(
            env,
            [
                ("EMBER_URL".to_string(), "http://127.0.0.1:8740".to_string()),
                ("EMBER_RUNTIME_TOKEN".to_string(), "tok-SECRET".to_string()),
            ]
        );
    }

    #[test]
    fn fr_t12_codex_approval_override_names_the_one_tool_the_recorded_server_lists() {
        let recorded: Value = serde_json::from_str(MCP_STATUS).unwrap();
        let server = &recorded["result"]["data"][0];
        let tools: Vec<&str> = server["tools"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(tools, ["channel_post"]);
        let rule = format!("mcp__{}__{}", server["name"].as_str().unwrap(), tools[0]);
        assert_eq!(rule, crate::a2a::CHANNEL_POST_TOOL);
        assert_eq!(
            approvals(&channel_request()),
            [format!(
                "mcp_servers.{}.tools.{}.approval_mode=\"approve\"",
                server["name"].as_str().unwrap(),
                tools[0]
            )]
        );
    }

    #[test]
    fn fr_t12_codex_allow_rule_is_one_exact_tool_of_a_server_this_request_registers() {
        let mut req = channel_request();
        assert_eq!(approvals(&req), ["mcp_servers.ember-channels.tools.channel_post.approval_mode=\"approve\""]);
        // Never a server-wide default.
        assert!(!app_server_args(&req).iter().any(|a| a.contains("default_tools_approval_mode")));
        // No rule, no override.
        req.allowed_tools.clear();
        assert!(approvals(&req).is_empty());
        for bad in [
            "mcp__other__channel_post",
            "mcp__ember-channels__*",
            "mcp__ember-channels__",
            "mcp__ember-channels__a b",
            "mcp__ember-channels__a.b",
            "mcp__ember-channels__a\"b",
            "mcp__ember-channels",
            "ember-channels__channel_post",
            "mcp__*",
            "Bash",
        ] {
            req.allowed_tools = vec![bad.to_string()];
            assert!(approvals(&req).is_empty(), "{bad}");
        }
        // The same rule twice is one override.
        req.allowed_tools = vec!["mcp__ember-channels__channel_post".to_string(); 2];
        assert_eq!(approvals(&req).len(), 1);
        // A server left out (its variable clashes with an earlier server's) gets none either.
        let mut clash = channel_request();
        let mut first = clash.mcp_servers[0].clone();
        first.name = "first".into();
        first.env = vec![("EMBER_URL".into(), "http://other".into())];
        clash.mcp_servers.insert(0, first);
        assert!(approvals(&clash).is_empty());
        assert!(!app_server_args(&clash).iter().any(|a| a.starts_with("mcp_servers.ember-channels.")));
    }

    /// The elicitation Codex sends for an MCP tool call it was not told to approve, in the shape
    /// of `McpServerElicitationRequestParams` (codex-cli 0.155.1 schema; not recorded on 0.167.0).
    fn channel_elicitation(server: &str) -> Value {
        json!({
            "threadId": "th", "turnId": "tu", "serverName": server,
            "mode": "form", "message": "Allow the ember-channels MCP server to run tool \"channel_post\"?",
            "requestedSchema": { "type": "object", "properties": {} },
            "_meta": { "codex_approval_kind": "mcp_tool_call" },
        })
    }

    #[test]
    fn fr_t12_codex_layer_session_is_marked_unverified_only_without_the_rule() {
        let mut req = channel_request();
        assert!(!channel_post_unverified(&req), "the rule is there: Codex does not ask");
        req.allowed_tools.clear();
        assert!(channel_post_unverified(&req));
        assert!(approvals(&req).is_empty(), "no auto-approve argument");
        req.mcp_servers.clear();
        assert!(!channel_post_unverified(&req), "no server, nothing to ask about");
    }

    #[test]
    fn fr_t12_codex_layer_channel_elicitation_becomes_an_allow_once_card_with_the_note() {
        let mut m = Mapper { channel_unverified: true, ..Mapper::default() };
        let out = m.on_server_request(json!(7), "mcpServer/elicitation/request", &channel_elicitation("ember-channels")).unwrap();
        let [AgentEvent::ApprovalRequested { approval_id, tool, input, needs_person, .. }] = out.as_slice() else {
            panic!("{out:?}");
        };
        assert_eq!(tool, crate::a2a::CHANNEL_POST_TOOL);
        assert!(*needs_person, "approve-everything does not answer it");
        assert_eq!(input["allow_always"], json!(false));
        assert_eq!(input["note"], json!(CHANNEL_UNVERIFIED_NOTE));
        assert_eq!(input["log_reason"], json!(CHANNEL_UNVERIFIED_REASON));
        assert_eq!(input["server"], json!("ember-channels"));
        let pending = m.approvals.get(approval_id.as_str()).unwrap().clone();
        assert_eq!(pending.kind, ApprovalKind::Elicitation);
        assert_eq!(approval_response(&pending, ApprovalDecision::AllowOnce), json!({"action": "accept", "content": {}}));
        assert_eq!(
            approval_response(&pending, ApprovalDecision::AllowAlways),
            json!({"action": "accept", "content": {}}),
            "there is no per-session answer: allow once"
        );
        assert_eq!(approval_response(&pending, ApprovalDecision::Deny), json!({"action": "decline"}));

        // A session with the rule that is asked anyway gets the card without the note.
        let mut m = Mapper::default();
        let out = m.on_server_request(json!(8), "mcpServer/elicitation/request", &channel_elicitation("ember-channels")).unwrap();
        let [AgentEvent::ApprovalRequested { input, .. }] = out.as_slice() else { panic!() };
        assert!(input.get("note").is_none());
        assert_eq!(input["allow_always"], json!(false));
        // Another server's elicitation is still refused.
        assert!(m.on_server_request(json!(9), "mcpServer/elicitation/request", &channel_elicitation("other")).is_err());
        // A form that asks for values is not an approval.
        let mut form = channel_elicitation("ember-channels");
        form["requestedSchema"]["properties"] = json!({ "x": { "type": "string" } });
        assert!(m.on_server_request(json!(10), "mcpServer/elicitation/request", &form).is_err());
        assert!(!CHANNEL_UNVERIFIED_NOTE.contains('\u{2014}'));
    }
}
