//! Claude Code adapter (SPEC FR-A1, FR-A2, FR-A5).
//!
//! Drives the unmodified `claude` CLI through its own headless protocol, one long-lived process
//! per session:
//!
//! ```text
//! claude --print --input-format stream-json --output-format stream-json --verbose \
//!        --include-partial-messages --permission-prompt-tool stdio [--model M] [--resume ID]
//! ```
//!
//! # Protocol sources
//!
//! Verified against Claude Code 2.1.288 (`claude --help`, plus a recorded real session in
//! `tests/fixtures/claude/`) and the Claude Agent SDK for Python
//! (`claude_agent_sdk/_internal/query.py` and `transport/subprocess_cli.py`), which drives the
//! same CLI the same way. `--permission-prompt-tool` is hidden from `--help` but referenced by
//! `--permission-prompts`; the SDK passes `stdio` to receive permission prompts as control
//! requests on stdout.
//!
//! * stdin, user message (SDK `client.py`, confirmed by the recorded run):
//!   `{"type":"user","message":{"role":"user","content":"…"},"parent_tool_use_id":null,"session_id":""}`
//! * stdout, permission prompt (recorded):
//!   `{"type":"control_request","request_id":"<uuid>","request":{"subtype":"can_use_tool",
//!   "tool_name":"Write","input":{…},"permission_suggestions":[…],"tool_use_id":"toolu_…"}}`
//! * stdin, answer (SDK `query.py`, confirmed by the recorded run):
//!   `{"type":"control_response","response":{"subtype":"success","request_id":"<id>",
//!   "response":{"behavior":"allow","updatedInput":{…}}}}` or
//!   `…"response":{"behavior":"deny","message":"…"}`; unsupported requests get
//!   `{"type":"control_response","response":{"subtype":"error","request_id":"<id>","error":"…"}}`.
//! * stdin, interrupt (SDK `query.py`):
//!   `{"type":"control_request","request_id":"<ours>","request":{"subtype":"interrupt"}}`; the CLI
//!   answers with a `control_response` (`{"subtype":"success","response":{"still_queued":[]}}`
//!   observed with 2.1.288) and ends the turn with a `result` of subtype `error_during_execution`,
//!   which the adapter reports as `TurnEnded { Interrupted }` without an `Error`.
//! * stdin, a message for the running turn (FR-T3 mid-turn delivery, #997; read from the protocol
//!   schema embedded in `claude` 2.1.336): the same user frame with a top-level `"uuid"`. The CLI
//!   queues a user message that arrives while a turn runs and folds it into that turn between tool
//!   rounds; the turn's assistant and `result` frames then list it in `user_message_uuids` ("client
//!   uuids of every user message whose prompt this turn has consumed so far"), which is the
//!   acceptance. One still queued when the turn's `result` arrives is withdrawn with
//!   `{"type":"control_request","request_id":"ember_steer_<uuid>","request":{"subtype":
//!   "cancel_async_message","message_uuid":"<uuid>"}}`; the answer's `response.cancelled` is `true`
//!   when it was still queued (dropped) and `false` when the CLI already took it for a turn of its
//!   own, which counts as accepted.
//! * stdout, `control_cancel_request` `{"request_id": …}` withdraws a pending permission prompt
//!   (SDK `query.py`). The adapter drops the approval or question it holds and emits
//!   `PromptWithdrawn { prompt_id }`; for an id it does not hold it emits nothing.
//!
//! # Approvals
//!
//! Every `can_use_tool` request becomes `ApprovalRequested` with `approval_id` = the CLI's
//! `request_id`. `AllowAlways` remembers the tool name for the lifetime of this process; later
//! requests for that tool are answered `allow` by the adapter immediately and emit **no** event
//! (the tool call itself is still visible as `ToolCall`/`ToolResult`). Requests that were already
//! pending when `AllowAlways` was given stay pending until answered. Which tools may be
//! remembered is [`approval_policy`]; the frame's `requires_user_interaction: true` (measured on
//! 2.1.319, absent on ordinary tools) becomes `needs_person`.
//!
//! # Questions
//!
//! `AskUserQuestion` (measured on 2.1.319, fixtures `question_*_2.1.319.jsonl`) arrives as a
//! `can_use_tool` request with `input.questions[{question, header, options[{label, description}],
//! multiSelect}]` and becomes `QuestionAsked` (`question_id` = the request id, question ids `q0`,
//! `q1`, ...). The reply is an `allow` whose `updatedInput` is the original input plus `answers`
//! keyed by the question text (a multi-select question joins its values with ", "). An `allow`
//! without `answers` makes Claude Code tell the model "The user did not answer the questions."
//! (skipping a question). A question waits for a person without end: this adapter times nothing
//! out. An input that does not parse stays an `ApprovalRequested` with `needs_person`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};

use super::proc::{spawn_agent, AgentCommand, AgentStdin, AgentStdout, ProcHandle};
use super::{AgentAdapter, AgentKind, AgentRun, Detected, NativeFork, StartRequest};
use crate::events::{
    approval_policy, validate_question_answers, AgentEvent, AnswerInvalid, ApprovalDecision, Question,
    QuestionAnswer, QuestionOption, TurnOutcome,
};

/// How long to wait for a `result` after the interrupt control request before sending SIGINT.
const INTERRUPT_GRACE: Duration = Duration::from_secs(10);
/// How long to wait for the process to exit after stdin is closed before killing it.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

pub struct ClaudeCodeAdapter {
    bin: PathBuf,
}

impl ClaudeCodeAdapter {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        ClaudeCodeAdapter { bin: bin.into() }
    }

    /// The binary from `EMBER_CLAUDE_BIN`, else `claude` on `PATH`.
    pub fn from_env() -> Self {
        Self::new(std::env::var_os("EMBER_CLAUDE_BIN").unwrap_or_else(|| "claude".into()))
    }

    #[cfg(test)]
    fn args(req: &StartRequest) -> Vec<String> {
        Self::args_with(req, None)
    }

    /// The CLI arguments; `mcp_file` is a private file holding the `--mcp-config` JSON, used
    /// instead of the inline JSON when an MCP server has environment (possibly secrets, which
    /// must not appear on a command line other local users can read).
    pub(crate) fn args_with(req: &StartRequest, mcp_file: Option<&std::path::Path>) -> Vec<String> {
        let mut args: Vec<String> = [
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        // FR-A11: deny its file tools on the agent sandbox's directories (none in tests).
        let sandbox = crate::sandbox::claude_settings(crate::sandbox::denied_dirs());
        match (&req.skill_gate, sandbox) {
            (None, Some(settings)) => args.push(format!("--settings={settings}")),
            (None, None) => {}
            // FR-S18: the `Skill` tool's `PreToolUse` hook rides on the same `--settings`.
            (Some(hook), sandbox) => {
                let mut settings = sandbox.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()).unwrap_or_else(|| serde_json::json!({}));
                settings["hooks"] = crate::skills::gate_settings(hook)["hooks"].clone();
                args.push(format!("--settings={settings}"));
            }
        }
        for dir in &req.plugin_dirs {
            args.push(format!("--plugin-dir={}", dir.display()));
        }
        if let Some(model) = &req.model {
            args.push("--model".into());
            args.push(model.clone());
        }
        // FR-L16a: plan mode, `--permission-mode plan` (claude 2.1.332 `--help`: choices
        // acceptEdits, auto, bypassPermissions, manual, dontAsk, plan). The other modes are the
        // server's: edits and bypass answer the permission prompts this process sends.
        if req.plan {
            args.push("--permission-mode".into());
            args.push("plan".into());
        }
        // FR-L16a: `--effort <level>` (claude 2.1.332 `--help`: low, medium, high, xhigh, max).
        if let Some(effort) = &req.effort {
            args.push("--effort".into());
            args.push(effort.to_ascii_lowercase());
        }
        if let Some(text) = &req.instructions {
            // Equals form, so instructions starting with "-" are never read as a flag.
            args.push(format!("--append-system-prompt={text}"));
        }
        if let Some(id) = &req.resume_native_id {
            // Equals form, as the SDK does, so an id can never be read as a flag.
            args.push(format!("--resume={id}"));
        } else if let Some(fork) = &req.fork_from {
            // FR-S5: `--fork-session` makes the resume a copy under a new session id, which the
            // init event announces like any other.
            args.push(format!("--resume={}", fork.native_id));
            args.push("--fork-session".into());
        }
        // `--allowedTools <tools...>` is variadic: it must be followed by another flag or by the
        // end of the arguments, never by a positional. It stays right before `--mcp-config=` (or
        // last). Measured on claude 2.1.319 (FR-T12): the call of an MCP tool is denied in `-p`
        // mode without the rule and passes with the exact tool name.
        let allowed: Vec<&String> = req.allowed_tools.iter().filter(|t| allowed_tool_ok(t, &req.mcp_servers)).collect();
        if !allowed.is_empty() {
            args.push("--allowedTools".into());
            args.extend(allowed.into_iter().cloned());
        }
        // `--mcp-config <configs...>` takes JSON files or strings (claude 2.1.288 --help) and is
        // variadic: the equals form keeps it to exactly this one value. Without
        // `--strict-mcp-config` the user's own MCP servers stay.
        if let Some(path) = mcp_file {
            args.push(format!("--mcp-config={}", path.display()));
        } else if let Some(config) = mcp_config(&req.mcp_servers) {
            args.push(format!("--mcp-config={config}"));
        }
        args
    }
}

/// Whether `tool` may be passed as an `--allowedTools` rule: one exact MCP tool name, or
/// `mcp__<server>__*` (every tool of one server, the form the permissions documentation gives:
/// "Allow rules accept tool-name globs only after a literal `mcp__<server>__` prefix") for a server
/// this request registers, which the MCP gateway puts in front of each registry server (FR-S14):
/// Ember decides each of its calls, so Claude Code need not ask again. Any other wildcard,
/// whitespace (which would split into several rules) or a non-MCP rule (`Bash`, ...) is refused,
/// so this field can never widen what the agent may do unasked.
fn allowed_tool_ok(tool: &str, servers: &[super::McpServer]) -> bool {
    let whole_server = tool
        .strip_prefix("mcp__")
        .and_then(|rest| rest.strip_suffix("__*"))
        .is_some_and(|server| !server.contains('*') && servers.iter().any(|s| s.name == server));
    let ok = tool.starts_with("mcp__")
        && tool.len() > "mcp__".len()
        && (whole_server || !tool.contains('*'))
        && !tool.chars().any(char::is_whitespace);
    if !ok {
        tracing::warn!(len = tool.len(), "ignoring an allowed tool that is not one exact MCP tool name");
    }
    ok
}

/// Whether any MCP server in `req` carries environment (which goes through a private file).
pub(crate) fn mcp_needs_file(req: &StartRequest) -> bool {
    req.mcp_servers.iter().any(|s| !s.env.is_empty())
}

/// A `--mcp-config` file readable only by this user, removed when dropped (with the run).
pub(crate) struct PrivateConfigFile(PathBuf);

impl PrivateConfigFile {
    /// Write `contents` to a new `0600` file in `dir`.
    pub(crate) fn create(dir: &std::path::Path, contents: &str) -> anyhow::Result<PrivateConfigFile> {
        use std::io::Write;
        let path = dir.join(format!("ember-mcp-{}.json", uuid::Uuid::new_v4().simple()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&path)
            .map_err(|e| anyhow::anyhow!("creating MCP config file {}: {e}", path.display()))?;
        let file = PrivateConfigFile(path);
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        Ok(file)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for PrivateConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Remove `ember-mcp-<32 hex>.json` files that a crashed server left in `dir` (they hold env
/// values such as the runtime token). Called once at server start. A file goes only when it is a
/// regular file (not a symlink) owned by this user with mode exactly 0600, last modified before
/// `started` (this process's start) and at least one hour ago: an agent that survived the previous
/// server run (FR-S8) may still re-read its MCP servers from a recent file. Removal errors are
/// ignored (one debug line). Returns the number removed; logs it at info when above zero.
pub fn cleanup_stale_mcp_files(dir: &std::path::Path, started: std::time::SystemTime) -> usize {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        const MIN_AGE: Duration = Duration::from_secs(3600);

        /// Whether `name` is exactly `ember-mcp-` + 32 lowercase hex digits + `.json`, the name
        /// [`PrivateConfigFile::create`] gives (a simple v4 UUID).
        fn is_mcp_file_name(name: &str) -> bool {
            name.strip_prefix("ember-mcp-")
                .and_then(|r| r.strip_suffix(".json"))
                .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        }

        let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
        let now = std::time::SystemTime::now();
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let mut removed = 0;
        for entry in entries.flatten() {
            if !entry.file_name().to_str().is_some_and(is_mcp_file_name) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if !meta.file_type().is_file() || meta.uid() != me || meta.mode() & 0o777 != 0o600 {
                continue;
            }
            let Ok(modified) = meta.modified() else { continue };
            let old_enough = now.duration_since(modified).is_ok_and(|age| age >= MIN_AGE);
            if modified >= started || !old_enough {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) => tracing::debug!("removing stale MCP config file failed: {e}"),
            }
        }
        if removed > 0 {
            tracing::info!("removed {removed} stale MCP config file(s) from a previous run");
        }
        removed
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, started);
        0
    }
}

/// `MCP_TIMEOUT` (milliseconds, Claude Code's MCP server start timeout) from the longest
/// `startup_timeout_secs`, unless the server's environment already sets it. Overridden by the
/// request's own `env`.
fn mcp_timeout_env(req: &StartRequest) -> Option<(String, String)> {
    let secs = req.mcp_servers.iter().filter_map(|s| s.startup_timeout_secs).max()?;
    if std::env::var_os("MCP_TIMEOUT").is_some() {
        return None;
    }
    Some(("MCP_TIMEOUT".into(), (u64::from(secs) * 1000).to_string()))
}

/// The `--mcp-config` JSON for `servers` (`{"mcpServers": {name: {type, command, args, env?,
/// alwaysLoad?}}}`), or `None` when there are none. With `env` it may hold secrets: write it to a
/// [`PrivateConfigFile`], never onto the command line. `alwaysLoad: true` (FR-T2, #1045) keeps the
/// server's tools in the prompt instead of behind tool search; the field is in the stdio entry's
/// schema of the claude 2.1.332 binary ("When true, all tools from this server are always included
/// in the prompt and never deferred behind tool search"). It is written only when set, so every
/// other server's entry is unchanged.
pub fn mcp_config(servers: &[super::McpServer]) -> Option<String> {
    if servers.is_empty() {
        return None;
    }
    let map: serde_json::Map<String, Value> = servers
        .iter()
        .map(|s| {
            let mut server =
                serde_json::json!({ "type": "stdio", "command": s.command, "args": s.args });
            if !s.env.is_empty() {
                let env: serde_json::Map<String, Value> =
                    s.env.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
                server["env"] = Value::Object(env);
            }
            if s.always_load {
                server["alwaysLoad"] = Value::Bool(true);
            }
            (s.name.clone(), server)
        })
        .collect();
    Some(serde_json::json!({ "mcpServers": map }).to_string())
}

#[async_trait]
impl AgentAdapter for ClaudeCodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::ClaudeCode
    }

    /// `--resume <id> --fork-session` forks the whole session (FR-S5).
    fn native_fork(&self) -> NativeFork {
        NativeFork::Latest
    }

    fn rejoins_shim(&self) -> bool {
        true
    }

    fn binary(&self) -> Option<PathBuf> {
        Some(self.bin.clone())
    }

    /// FR-L20e: the `--model` aliases of `claude --help`; Claude Code has no list command.
    async fn models(&self) -> anyhow::Result<Vec<super::catalog::ModelInfo>> {
        Ok(super::catalog::claude_models())
    }

    async fn detect(&self) -> Detected {
        let out = Command::new(&self.bin)
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(Duration::from_secs(15), out).await;
        match out {
            Ok(Ok(o)) if o.status.success() => Detected {
                kind: AgentKind::ClaudeCode,
                installed: true,
                // "2.1.288 (Claude Code)" -> "2.1.288"
                version: String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .next()
                    .and_then(super::version_token),
            },
            _ => Detected { kind: AgentKind::ClaudeCode, installed: false, version: None },
        }
    }

    async fn start(
        &self,
        req: StartRequest,
        events: mpsc::Sender<AgentEvent>,
    ) -> anyhow::Result<Box<dyn AgentRun>> {
        // On another computer, Bash runs there through the `ember-exec` shim and Read/Edit/
        // Write/Glob/Grep use this server's disk, where the project mount
        // (`crate::computers::mount`) has put the node's directory at the same path when a
        // mount mechanism is enabled; otherwise the path must exist here as well.
        anyhow::ensure!(
            req.cwd.is_dir(),
            "working directory {} does not exist on the ember server (on another computer it is \
             mounted here when the project mount is enabled; see EMBER_MOUNT)",
            req.cwd.display()
        );
        // MCP servers with environment (FR-A7): the config goes into a private file that lives
        // as long as the run.
        let mcp_file = match (mcp_needs_file(&req), mcp_config(&req.mcp_servers)) {
            (true, Some(config)) => Some(PrivateConfigFile::create(&std::env::temp_dir(), &config)?),
            _ => None,
        };
        let mut env: Vec<(String, String)> = mcp_timeout_env(&req).into_iter().collect();
        env.extend(req.env.iter().cloned());
        let proc = spawn_agent(AgentCommand {
            program: self.bin.clone(),
            args: Self::args_with(&req, mcp_file.as_ref().map(PrivateConfigFile::path)),
            env,
            cwd: req.cwd.clone(),
            // stream-json has no handshake state, so a running agent can be rejoined (FR-S8).
            reattachable: true,
            mem_limit_mb: req.mem_limit_mb,
            os_sandbox: true,
        })
        .await?;
        let pid = proc.pid;
        let reattached = proc.reattached;
        let stdin: SharedStdin = Arc::new(Mutex::new(Some(proc.stdin)));
        let stdout = proc.stdout;
        let stderr = proc.stderr;
        let state = Arc::new(StdMutex::new(RunState::default()));

        if let Some(stderr) = stderr {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::warn!(target: "ember::claude", pid, "stderr: {line}");
                }
            });
        }

        let (ended_tx, ended) = tokio::sync::watch::channel(false);
        {
            let (stdin, state) = (stdin.clone(), state.clone());
            tokio::spawn(async move {
                read_stdout(stdout, stdin, state, events).await;
                let _ = ended_tx.send(true);
            });
        }

        Ok(Box::new(ClaudeRun {
            child: Arc::new(Mutex::new(Some(proc.handle))),
            pid,
            stdin,
            state,
            request_counter: 0,
            reattached,
            ended,
            _mcp_file: mcp_file,
        }))
    }
}

/// Drop the approval or question `request_id` from `st`; whether the adapter held one.
fn withdraw_prompt(st: &mut RunState, request_id: &str) -> bool {
    let approval = st.pending.remove(request_id).is_some();
    let question = st.pending_questions.remove(request_id).is_some();
    approval || question
}

/// State shared between the run handle and its stdout reader.
#[derive(Default)]
struct RunState {
    /// Permission prompts waiting on the user: request_id -> (tool name, original input,
    /// whether the request carried `requires_user_interaction`).
    pending: HashMap<String, (String, Value, bool)>,
    /// Questions waiting on the user: request_id -> the original input and the parsed questions.
    pending_questions: HashMap<String, PendingQuestion>,
    /// Tools the user allowed for the rest of this session.
    always_allowed: HashSet<String>,
    /// A user message was sent and its `result` has not arrived yet.
    turn_active: bool,
    /// Bumped on every user message, so a stale interrupt watchdog does nothing.
    turn_seq: u64,
    interrupt_requested: bool,
    shutting_down: bool,
    /// Messages handed to the running turn (#997) by the uuid sent with them, until the CLI
    /// consumes them or a withdrawal answers.
    steers: HashMap<String, Steer>,
}

/// One message handed to the running turn (#997): its text, recorded in the session when the
/// CLI takes it in, and where the caller hears whether it was taken.
#[derive(Debug)]
struct Steer {
    text: String,
    taken: tokio::sync::oneshot::Sender<bool>,
}

impl Steer {
    /// The CLI took the message in: it enters the session's events here, in the reader's order
    /// (before the end of the turn that consumed it), and then the caller hears. False when the
    /// session no longer reads events.
    async fn accept(self, events: &mpsc::Sender<AgentEvent>) -> bool {
        let sent = events.send(AgentEvent::UserMessage { text: self.text }).await.is_ok();
        let _ = self.taken.send(sent);
        sent
    }

    /// The message stays with the caller.
    fn refuse(self) {
        let _ = self.taken.send(false);
    }
}

/// Request id prefix of the `cancel_async_message` that withdraws an unconsumed steer (#997).
const STEER_CANCEL_PREFIX: &str = "ember_steer_";

/// The stdin frame of a user message; `uuid` is set for a message handed to a running turn.
fn user_frame(text: &str, uuid: Option<&str>) -> Value {
    let mut msg = json!({
        "type": "user",
        "message": { "role": "user", "content": text },
        "parent_tool_use_id": null,
        "session_id": "",
    });
    if let Some(uuid) = uuid {
        msg["uuid"] = json!(uuid);
    }
    msg
}

/// The `cancel_async_message` control request that withdraws the queued message `uuid`.
fn steer_cancel_request(uuid: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": format!("{STEER_CANCEL_PREFIX}{uuid}"),
        "request": { "subtype": "cancel_async_message", "message_uuid": uuid },
    })
}

/// The steers among `uuids`, which the CLI consumed, taken out of the state in that order.
fn take_consumed(state: &StdMutex<RunState>, uuids: &[String]) -> Vec<Steer> {
    let mut st = state.lock().unwrap();
    uuids.iter().filter_map(|uuid| st.steers.remove(uuid)).collect()
}

/// A question request kept until it is answered or skipped.
#[derive(Clone)]
struct PendingQuestion {
    /// The request's input as the CLI sent it; the reply repeats it.
    input: Value,
    questions: Vec<Question>,
}

type SharedStdin = Arc<Mutex<Option<AgentStdin>>>;

async fn write_line(stdin: &SharedStdin, msg: &Value) -> anyhow::Result<()> {
    let mut guard = stdin.lock().await;
    let pipe = guard.as_mut().ok_or_else(|| anyhow::anyhow!("claude stdin is closed"))?;
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    pipe.write_all(line.as_bytes()).await?;
    pipe.flush().await?;
    Ok(())
}

fn allow_response(request_id: &str, input: &Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": { "behavior": "allow", "updatedInput": input },
        },
    })
}

/// The input of a question request rebuilt from the stored questions, for a question restored
/// after a rejoin (the stored event keeps the parsed questions, not the raw input).
fn input_from_questions(questions: &[Question]) -> Value {
    let list: Vec<Value> = questions
        .iter()
        .map(|q| {
            let options: Vec<Value> = q
                .options
                .iter()
                .map(|o| match &o.description {
                    Some(d) => json!({ "label": o.label, "description": d }),
                    None => json!({ "label": o.label }),
                })
                .collect();
            let mut v = json!({ "question": q.text, "options": options, "multiSelect": q.multi_select });
            if let Some(h) = &q.header {
                v["header"] = json!(h);
            }
            v
        })
        .collect();
    json!({ "questions": list })
}

/// The `control_response` that answers a question request (measured on 2.1.319): `allow` with the
/// original input plus `answers`, keyed by question text, a multi-select question's values joined
/// with ", ". Validates `answers` against `questions` first.
fn question_reply(
    request_id: &str,
    input: &Value,
    questions: &[Question],
    answers: &[QuestionAnswer],
) -> Result<Value, AnswerInvalid> {
    validate_question_answers(questions, answers)?;
    let mut by_text = serde_json::Map::new();
    for q in questions {
        let a = answers.iter().find(|a| a.question_id == q.id).ok_or(AnswerInvalid::MissingAnswer)?;
        let values: Vec<&str> = a.values.iter().map(|v| v.trim()).collect();
        by_text.insert(q.text.clone(), Value::String(values.join(", ")));
    }
    let mut updated = if input.is_object() { input.clone() } else { json!({}) };
    if let Some(o) = updated.as_object_mut() {
        o.insert("answers".into(), Value::Object(by_text));
    }
    Ok(allow_response(request_id, &updated))
}

/// The questions of an `AskUserQuestion` input, or `None` when it does not parse: a non-empty
/// `questions` array of objects with a string `question`, optional string `header`, optional
/// `options` array of objects with a string `label` (and optional string `description`), optional
/// bool `multiSelect`. Two questions with the same text are refused too, because the reply is
/// keyed by the text.
fn parse_questions(input: &Value) -> Option<Vec<Question>> {
    use crate::events::clean_question_text;
    let list = input.get("questions")?.as_array()?;
    if list.is_empty() {
        return None;
    }
    let mut out: Vec<Question> = Vec::new();
    for (i, q) in list.iter().enumerate() {
        let text = clean_question_text(q.get("question")?.as_str()?);
        if text.is_empty() || out.iter().any(|o| o.text == text) {
            return None;
        }
        let header = q
            .get("header")
            .and_then(Value::as_str)
            .map(clean_question_text)
            .filter(|h| !h.is_empty());
        let mut options = Vec::new();
        if let Some(opts) = q.get("options") {
            for o in opts.as_array()? {
                let label = clean_question_text(o.get("label")?.as_str()?);
                if label.is_empty() {
                    return None;
                }
                options.push(QuestionOption {
                    label,
                    description: o
                        .get("description")
                        .and_then(Value::as_str)
                        .map(clean_question_text)
                        .filter(|d| !d.is_empty()),
                });
            }
        }
        out.push(Question {
            id: format!("q{i}"),
            header,
            text,
            options,
            multi_select: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
            secret: false,
            allow_other: true,
        });
    }
    Some(out)
}

fn deny_response(request_id: &str, message: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": { "behavior": "deny", "message": message },
        },
    })
}

fn error_response(request_id: &str, error: &str) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request_id, "error": error },
    })
}

/// Read stdout until the process closes it, translating each line.
async fn read_stdout(
    stdout: AgentStdout,
    stdin: SharedStdin,
    state: Arc<StdMutex<RunState>>,
    events: mpsc::Sender<AgentEvent>,
) {
    let mut parser = LineParser::default();
    let mut lines = BufReader::new(stdout).lines();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) => {
                tracing::warn!(target: "ember::claude", "reading stdout failed: {e}");
                break;
            }
        };
        tracing::trace!(target: "ember::claude", "stdout: {line}");
        for out in parser.parse(&line) {
            let event = match out {
                Parsed::Event(e) => e,
                Parsed::QuestionRequest { request_id, input, questions } => {
                    state.lock().unwrap().pending_questions.insert(
                        request_id.clone(),
                        PendingQuestion { input, questions: questions.clone() },
                    );
                    AgentEvent::QuestionAsked { question_id: request_id, questions }
                }
                Parsed::PermissionRequest { request_id, tool, input, needs_person } => {
                    let auto = {
                        let mut st = state.lock().unwrap();
                        // A tool that needs a person is never answered from the memory.
                        if approval_policy(&tool, needs_person).remember_always && st.always_allowed.contains(&tool) {
                            true
                        } else {
                            st.pending.insert(request_id.clone(), (tool.clone(), input.clone(), needs_person));
                            false
                        }
                    };
                    if auto {
                        if let Err(e) =
                            write_line(&stdin, &allow_response(&request_id, &input)).await
                        {
                            tracing::warn!(target: "ember::claude", "auto-allow failed: {e:#}");
                        }
                        continue;
                    }
                    AgentEvent::ApprovalRequested { approval_id: request_id, tool, input, needs_person, no_allow_once: false }
                }
                Parsed::CancelRequest { request_id } => {
                    // The CLI withdrew the prompt: say so, or the feed and the API keep showing
                    // it as pending until the turn ends. An id this adapter does not hold (it was
                    // answered already) emits nothing.
                    let removed = withdraw_prompt(&mut state.lock().unwrap(), &request_id);
                    if !removed {
                        continue;
                    }
                    AgentEvent::PromptWithdrawn { prompt_id: request_id }
                }
                Parsed::UnsupportedRequest { request_id, subtype } => {
                    tracing::warn!(target: "ember::claude", "unsupported control request {subtype}");
                    let msg = error_response(&request_id, &format!("unsupported: {subtype}"));
                    let _ = write_line(&stdin, &msg).await;
                    continue;
                }
                Parsed::Consumed { uuids } => {
                    for steer in take_consumed(&state, &uuids) {
                        if !steer.accept(&events).await {
                            return;
                        }
                    }
                    continue;
                }
                Parsed::SteerWithdrawn { uuid, cancelled } => {
                    let steer = {
                        let mut st = state.lock().unwrap();
                        let steer = st.steers.remove(&uuid);
                        // Not cancelled: the CLI took it for a turn of its own, which runs now.
                        if steer.is_some() && !cancelled {
                            st.turn_active = true;
                        }
                        steer
                    };
                    match steer {
                        Some(steer) if cancelled => steer.refuse(),
                        Some(steer) => {
                            if !steer.accept(&events).await {
                                return;
                            }
                        }
                        None => {}
                    }
                    continue;
                }
                Parsed::TurnEnd { error } => {
                    let (interrupted, unconsumed) = {
                        let mut st = state.lock().unwrap();
                        let interrupted = st.interrupt_requested;
                        st.interrupt_requested = false;
                        st.turn_active = false;
                        st.pending.clear();
                        st.pending_questions.clear();
                        let unconsumed: Vec<String> = st.steers.keys().cloned().collect();
                        (interrupted, unconsumed)
                    };
                    // #997: a message the turn did not take in is withdrawn, so the turn-end
                    // delivery carries it instead of a turn the CLI would start by itself.
                    for uuid in unconsumed {
                        if let Err(e) = write_line(&stdin, &steer_cancel_request(&uuid)).await {
                            tracing::warn!(target: "ember::claude", "withdrawing a mid-turn message failed: {e:#}");
                            let steer = state.lock().unwrap().steers.remove(&uuid);
                            if let Some(steer) = steer {
                                steer.refuse();
                            }
                        }
                    }
                    // An interrupted turn ends with an error `result`
                    // (`error_during_execution`, observed with 2.1.288); that is not a failure.
                    let outcome = match error {
                        _ if interrupted => TurnOutcome::Interrupted,
                        Some(message) => {
                            if events.send(AgentEvent::Error { message }).await.is_err() {
                                return;
                            }
                            TurnOutcome::Failed
                        }
                        None => TurnOutcome::Completed,
                    };
                    AgentEvent::TurnEnded { outcome }
                }
            };
            if events.send(event).await.is_err() {
                return;
            }
        }
    }
    // The process closed stdout. A turn cut short by anything but our own shutdown is reported.
    let (active, interrupted, shutting_down) = {
        let mut st = state.lock().unwrap();
        // Messages handed to the turn and not consumed stay with the caller (#997).
        for (_, steer) in st.steers.drain() {
            steer.refuse();
        }
        (st.turn_active, st.interrupt_requested, st.shutting_down)
    };
    if active && !shutting_down {
        let outcome = if interrupted {
            TurnOutcome::Interrupted
        } else {
            let _ = events
                .send(AgentEvent::Error { message: "claude exited during a turn".into() })
                .await;
            TurnOutcome::Failed
        };
        let _ = events.send(AgentEvent::TurnEnded { outcome }).await;
    }
}

struct ClaudeRun {
    child: Arc<Mutex<Option<ProcHandle>>>,
    pid: Option<u32>,
    stdin: SharedStdin,
    state: Arc<StdMutex<RunState>>,
    request_counter: u64,
    /// The agent was already running (FR-S8): its prompts may be waiting for an answer.
    reattached: bool,
    /// `true` once the CLI closed its stdout and the reader reported everything.
    ended: tokio::sync::watch::Receiver<bool>,
    /// The private `--mcp-config` file, removed with the run.
    _mcp_file: Option<PrivateConfigFile>,
}

#[async_trait]
impl AgentRun for ClaudeRun {
    async fn send(&mut self, text: &str) -> anyhow::Result<()> {
        {
            let mut st = self.state.lock().unwrap();
            st.turn_active = true;
            st.turn_seq += 1;
            st.interrupt_requested = false;
        }
        write_line(&self.stdin, &user_frame(text, None)).await
    }

    /// FR-T3 mid-turn delivery (#997): written on stdin with its own uuid while the turn runs; the
    /// reader settles it from `user_message_uuids` or the withdrawal at the turn end, and emits
    /// its `UserMessage` when the CLI took it.
    async fn steer(&mut self, text: &str) -> anyhow::Result<Option<tokio::sync::oneshot::Receiver<bool>>> {
        let uuid = uuid::Uuid::new_v4().to_string();
        let (taken, rx) = tokio::sync::oneshot::channel();
        {
            let mut st = self.state.lock().unwrap();
            if !st.turn_active || st.interrupt_requested {
                return Ok(None);
            }
            st.steers.insert(uuid.clone(), Steer { text: text.to_string(), taken });
        }
        if let Err(e) = write_line(&self.stdin, &user_frame(text, Some(&uuid))).await {
            self.state.lock().unwrap().steers.remove(&uuid);
            return Err(e);
        }
        Ok(Some(rx))
    }

    async fn answer(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> anyhow::Result<()> {
        let (tool, input) = {
            let mut st = self.state.lock().unwrap();
            let (tool, input, needs_person) = st
                .pending
                .remove(approval_id)
                .ok_or_else(|| anyhow::anyhow!("unknown approval {approval_id}"))?;
            // "Allow always" on a tool that needs a person (a question, a plan) is an allow-once:
            // the next one asks again.
            if decision == ApprovalDecision::AllowAlways && approval_policy(&tool, needs_person).remember_always {
                st.always_allowed.insert(tool.clone());
            }
            (tool, input)
        };
        let msg = match decision {
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => {
                allow_response(approval_id, &input)
            }
            ApprovalDecision::Deny => {
                deny_response(approval_id, &format!("The user denied {tool} in Ember."))
            }
        };
        write_line(&self.stdin, &msg).await
    }

    async fn answer_question(&mut self, question_id: &str, answers: &[QuestionAnswer]) -> anyhow::Result<()> {
        let msg = {
            let mut st = self.state.lock().unwrap();
            let pq = st
                .pending_questions
                .get(question_id)
                .ok_or_else(|| anyhow::anyhow!("unknown question {question_id}"))?;
            let msg = question_reply(question_id, &pq.input, &pq.questions, answers)?;
            st.pending_questions.remove(question_id);
            msg
        };
        write_line(&self.stdin, &msg).await
    }

    async fn decline_question(&mut self, question_id: &str) -> anyhow::Result<()> {
        let msg = {
            let mut st = self.state.lock().unwrap();
            let pq = st
                .pending_questions
                .remove(question_id)
                .ok_or_else(|| anyhow::anyhow!("unknown question {question_id}"))?;
            allow_response(question_id, &pq.input)
        };
        write_line(&self.stdin, &msg).await
    }

    async fn restore_pending_questions(&mut self, pending: Vec<(String, Vec<Question>)>) {
        if !self.reattached || pending.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap();
        for (id, questions) in pending {
            let input = input_from_questions(&questions);
            st.pending_questions.entry(id).or_insert(PendingQuestion { input, questions });
        }
        st.turn_active = true;
    }

    /// A rejoined CLI may be blocked on a permission prompt whose request line this process never
    /// saw (it was stored by the previous server). Rebuild the entry, so the answer can go out.
    async fn restore_pending_approvals(
        &mut self,
        pending: Vec<(String, String, Value, bool)>,
    ) {
        if !self.reattached || pending.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap();
        for (id, tool, input, needs_person) in pending {
            // The stored flag is kept: a flagged tool the CLI marked as needing a person must not
            // lose that safety net (approval_policy) across a server restart.
            st.pending.entry(id).or_insert((tool, input, needs_person));
        }
        st.turn_active = true;
    }

    async fn interrupt(&mut self) -> anyhow::Result<()> {
        let seq = {
            let mut st = self.state.lock().unwrap();
            if !st.turn_active {
                return Ok(());
            }
            st.interrupt_requested = true;
            st.turn_seq
        };
        self.request_counter += 1;
        let msg = json!({
            "type": "control_request",
            "request_id": format!("ember_{}_{}", self.request_counter, uuid::Uuid::new_v4().simple()),
            "request": { "subtype": "interrupt" },
        });
        let sent = write_line(&self.stdin, &msg).await;
        // The reader emits TurnEnded{Interrupted} when the CLI's `result` arrives. If it never
        // does (or the request could not be written), fall back to SIGINT.
        let state = self.state.clone();
        let pid = self.pid;
        let delay = if sent.is_ok() { INTERRUPT_GRACE } else { Duration::ZERO };
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let still_running = {
                let st = state.lock().unwrap();
                st.turn_active && st.turn_seq == seq && st.interrupt_requested
            };
            if still_running {
                if let Some(pid) = pid {
                    tracing::warn!(target: "ember::claude", pid, "interrupt not acknowledged; SIGINT");
                    sigint(pid);
                }
            }
        });
        Ok(())
    }

    async fn shutdown(&mut self) -> anyhow::Result<()> {
        self.state.lock().unwrap().shutting_down = true;
        // Closing stdin ends the CLI's input stream; it exits after the current work.
        self.stdin.lock().await.take();
        if let Some(handle) = self.child.lock().await.take() {
            if let Err(e) = handle.shutdown(SHUTDOWN_GRACE).await {
                tracing::warn!(target: "ember::claude", "claude shutdown: {e:#}");
                return Err(e);
            }
        }
        Ok(())
    }

    fn ended(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.ended.clone())
    }
}

#[cfg(unix)]
fn sigint(pid: u32) {
    // SAFETY: plain kill(2) on a pid we spawned.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGINT);
    }
}

#[cfg(not(unix))]
fn sigint(_pid: u32) {}

/// One translated stdout line.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Event(AgentEvent),
    /// `control_request` / `can_use_tool`.
    PermissionRequest {
        request_id: String,
        tool: String,
        input: Value,
        /// `requires_user_interaction: true` on the frame (absent on ordinary tools).
        needs_person: bool,
    },
    /// `control_request` / `can_use_tool` for `AskUserQuestion` whose input parses.
    QuestionRequest {
        request_id: String,
        input: Value,
        questions: Vec<Question>,
    },
    /// `control_cancel_request`: a pending permission prompt or question was withdrawn.
    CancelRequest {
        request_id: String,
    },
    /// A control request this adapter does not implement; answered with an error.
    UnsupportedRequest {
        request_id: String,
        subtype: String,
    },
    /// `result`: the turn ended, with the CLI's error message if it reported one.
    TurnEnd {
        error: Option<String>,
    },
    /// `user_message_uuids` on an assistant or `result` frame: the user messages the turn has
    /// consumed so far (#997).
    Consumed {
        uuids: Vec<String>,
    },
    /// The answer to our `cancel_async_message` for a steer: `cancelled` is whether it was
    /// dropped from the queue (#997).
    SteerWithdrawn {
        uuid: String,
        cancelled: bool,
    },
}

/// Translates Claude Code stream-json stdout lines into [`Parsed`] items. Unknown or malformed
/// lines yield nothing.
#[derive(Debug, Default)]
pub struct LineParser {
    native_id: Option<String>,
    /// Task ids started as sub-agents (FR-S16): only their updates are sub-agent events.
    sub_agents: std::collections::HashSet<String>,
    /// The main model named by the `init` line; its `modelUsage` entry gives the window.
    model: Option<String>,
}

impl LineParser {
    pub fn parse(&mut self, line: &str) -> Vec<Parsed> {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            if !line.trim().is_empty() {
                tracing::debug!(target: "ember::claude", "ignoring non-JSON line: {line}");
            }
            return Vec::new();
        };
        let mut out = Vec::new();
        // #997: before the frame's own items, so a `result` settles its messages before its end.
        if let Some(list) = v["user_message_uuids"].as_array() {
            let uuids: Vec<String> = list.iter().filter_map(Value::as_str).map(str::to_string).collect();
            if !uuids.is_empty() {
                out.push(Parsed::Consumed { uuids });
            }
        }
        match v["type"].as_str().unwrap_or_default() {
            // FR-S16: sub-agent threads, recorded from 2.1.332. `task_started` names the thread
            // (only one with `subagent_type` is a sub-agent; a background command has none),
            // `task_updated` and `task_notification` change its status. The `Agent` tool's own
            // result comes back at once and says nothing about the thread's end.
            "system" if v["subtype"] == "task_started" => {
                if let (Some(task_id), Some(agent_type)) = (v["task_id"].as_str(), v["subagent_type"].as_str()) {
                    self.sub_agents.insert(task_id.to_string());
                    out.push(Parsed::Event(AgentEvent::SubAgent {
                        task_id: task_id.to_string(),
                        call_id: v["tool_use_id"].as_str().map(str::to_string),
                        agent_type: Some(agent_type.to_string()),
                        description: v["description"].as_str().map(str::to_string),
                        status: "running".into(),
                    }));
                }
            }
            "system" if v["subtype"] == "task_updated" || v["subtype"] == "task_notification" => {
                let status = if v["subtype"] == "task_updated" { &v["patch"]["status"] } else { &v["status"] };
                let task_id = v["task_id"].as_str().filter(|t| self.sub_agents.contains(*t));
                if let (Some(task_id), Some(status)) = (task_id, status.as_str()) {
                    out.push(Parsed::Event(AgentEvent::SubAgent {
                        task_id: task_id.to_string(),
                        call_id: v["tool_use_id"].as_str().map(str::to_string),
                        agent_type: None,
                        description: None,
                        status: status.to_string(),
                    }));
                }
            }
            "system" if v["subtype"] == "init" => {
                if let Some(model) = v["model"].as_str() {
                    self.model = Some(model.to_string());
                }
                if let Some(id) = v["session_id"].as_str() {
                    if self.native_id.as_deref() != Some(id) {
                        self.native_id = Some(id.to_string());
                        out.push(Parsed::Event(AgentEvent::NativeSession {
                            native_id: id.to_string(),
                        }));
                    }
                }
            }
            "stream_event" => {
                let ev = &v["event"];
                if ev["type"] == "content_block_delta" && ev["delta"]["type"] == "text_delta" {
                    if let Some(text) = ev["delta"]["text"].as_str() {
                        if !text.is_empty() {
                            out.push(Parsed::Event(AgentEvent::AssistantDelta {
                                text: text.to_string(),
                            }));
                        }
                    }
                }
            }
            "assistant" => {
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().unwrap_or_default();
                            if !text.is_empty() {
                                out.push(Parsed::Event(AgentEvent::AssistantMessage {
                                    text: text.to_string(),
                                }));
                            }
                        }
                        Some("tool_use") => out.push(Parsed::Event(AgentEvent::ToolCall {
                            call_id: block["id"].as_str().unwrap_or_default().to_string(),
                            name: block["name"].as_str().unwrap_or_default().to_string(),
                            input: block["input"].clone(),
                        })),
                        _ => {}
                    }
                }
            }
            "user" => {
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        out.push(Parsed::Event(AgentEvent::ToolResult {
                            call_id: block["tool_use_id"].as_str().unwrap_or_default().to_string(),
                            output: tool_result_text(&block["content"]),
                            is_error: block["is_error"].as_bool().unwrap_or(false),
                        }));
                    }
                }
            }
            "result" => {
                tracing::debug!(
                    target: "ember::claude",
                    "result: subtype={} is_error={}",
                    v["subtype"],
                    v["is_error"]
                );
                let u = &v["usage"];
                let n = |k: &str| u[k].as_u64().unwrap_or(0);
                if u.is_object() {
                    out.push(Parsed::Event(AgentEvent::Usage {
                        // Total prompt tokens the turn processed, cached or not.
                        input_tokens: n("input_tokens")
                            + n("cache_creation_input_tokens")
                            + n("cache_read_input_tokens"),
                        output_tokens: n("output_tokens"),
                    }));
                }
                if let Some(context) = self.context(&v) {
                    out.push(Parsed::Event(context));
                }
                let failed = v["is_error"].as_bool().unwrap_or(false)
                    || v["subtype"].as_str().is_some_and(|s| s.starts_with("error"));
                let error = failed.then(|| {
                    let errors: Vec<&str> = v["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    match v["result"].as_str() {
                        Some(r) if !r.is_empty() => r.to_string(),
                        _ if !errors.is_empty() => errors.join("\n"),
                        _ => format!(
                            "claude turn failed ({})",
                            v["subtype"].as_str().unwrap_or("unknown")
                        ),
                    }
                });
                out.push(Parsed::TurnEnd { error });
            }
            "control_request" => {
                let request_id = v["request_id"].as_str().unwrap_or_default().to_string();
                let req = &v["request"];
                match req["subtype"].as_str().unwrap_or_default() {
                    "can_use_tool" => {
                        let tool = req["tool_name"].as_str().unwrap_or_default().to_string();
                        let input = req["input"].clone();
                        let questions = if tool == "AskUserQuestion" { parse_questions(&input) } else { None };
                        match questions {
                            Some(questions) => {
                                out.push(Parsed::QuestionRequest { request_id, input, questions })
                            }
                            None => out.push(Parsed::PermissionRequest {
                                request_id,
                                tool,
                                input,
                                needs_person: req["requires_user_interaction"].as_bool() == Some(true),
                            }),
                        }
                    }
                    other => out.push(Parsed::UnsupportedRequest {
                        request_id,
                        subtype: other.to_string(),
                    }),
                }
            }
            // `{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":<unix s>,
            // "rateLimitType":"five_hour",…}}` (recorded with 2.1.288). `status` is `allowed`,
            // `allowed_warning` or `rejected` (Agent SDK `SDKRateLimitEvent`); only a rejection
            // means the account is out of quota (FR-U3).
            "rate_limit_event" => {
                let info = &v["rate_limit_info"];
                // FR-L20d: `unifiedWindows.<window>.utilization` (0 to 1, recorded with 2.1.288);
                // the fullest window is the account's usage for the profile threshold.
                if let Some(windows) = info["unifiedWindows"].as_object() {
                    let top = windows
                        .values()
                        .filter_map(|w| Some((w["utilization"].as_f64()?, w["resetsAt"].as_i64())))
                        .max_by(|a, b| a.0.total_cmp(&b.0));
                    if let Some((u, resets)) = top {
                        out.push(Parsed::Event(AgentEvent::AccountUsage {
                            used_percent: (u * 100.0).round().clamp(0.0, 100.0) as u8,
                            resets_at: resets.map(|s| s * 1000),
                        }));
                    }
                }
                if info["status"] == "rejected" {
                    let kind = info["rateLimitType"].as_str().unwrap_or("usage");
                    out.push(Parsed::Event(AgentEvent::RateLimited {
                        resets_at: info["resetsAt"].as_i64().map(|s| s * 1000),
                        message: format!("Claude {kind} limit reached"),
                    }));
                }
            }
            "control_response" => {
                let r = &v["response"];
                match r["request_id"].as_str().and_then(|id| id.strip_prefix(STEER_CANCEL_PREFIX)) {
                    // An error answer (a CLI without the request) cancelled nothing.
                    Some(uuid) => out.push(Parsed::SteerWithdrawn {
                        uuid: uuid.to_string(),
                        cancelled: r["subtype"] == "success" && r["response"]["cancelled"] == true,
                    }),
                    None => tracing::debug!(target: "ember::claude", "control_response: {r}"),
                }
            }
            "control_cancel_request" => {
                if let Some(id) = v["request_id"].as_str() {
                    out.push(Parsed::CancelRequest { request_id: id.to_string() });
                }
            }
            _ => {}
        }
        out
    }
}

/// `tool_result.content` is either a string or a list of content blocks.
fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

impl LineParser {
    /// FR-L18.12: the context of the turn's last model call (`usage.iterations`, last entry: its
    /// prompt and output tokens) against the main model's `modelUsage.<model>.contextWindow`.
    /// Nothing when the `init` line named no model or the result lacks either figure.
    fn context(&self, result: &Value) -> Option<AgentEvent> {
        let model = self.model.as_deref()?;
        let window_tokens = result["modelUsage"][model]["contextWindow"].as_u64().filter(|w| *w > 0)?;
        let last = result["usage"]["iterations"].as_array()?.last()?;
        let n = |k: &str| last[k].as_u64().unwrap_or(0);
        let used_tokens = n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens") + n("output_tokens");
        Some(AgentEvent::Context { used_tokens, window_tokens, model: Some(model.to_string()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORDED: &str = include_str!("../../tests/fixtures/claude/write_then_bash.jsonl");

    fn parse_all(text: &str) -> Vec<Parsed> {
        let mut p = LineParser::default();
        text.lines().flat_map(|l| p.parse(l)).collect()
    }

    #[test]
    fn recorded_turn_translates_in_order() {
        let out = parse_all(RECORDED);
        // Everything but deltas, in order.
        let shape: Vec<String> = out
            .iter()
            .filter(|p| {
                !matches!(p, Parsed::Event(AgentEvent::AssistantDelta { .. } | AgentEvent::AccountUsage { .. }))
            })
            .map(|p| match p {
                Parsed::Event(AgentEvent::NativeSession { .. }) => "native".into(),
                Parsed::Event(AgentEvent::ToolCall { name, .. }) => format!("call:{name}"),
                Parsed::Event(AgentEvent::ToolResult { output, is_error, .. }) => {
                    format!("result:{}:{is_error}", output.len().min(2))
                }
                Parsed::PermissionRequest { tool, .. } => format!("perm:{tool}"),
                Parsed::Event(AgentEvent::AssistantMessage { .. }) => "message".into(),
                Parsed::Event(AgentEvent::Usage { .. }) => "usage".into(),
                Parsed::Event(AgentEvent::Context { .. }) => "context".into(),
                Parsed::TurnEnd { error } => format!("end:{}", error.is_some()),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "native",
                "call:Write",
                "perm:Write",
                "result:2:false",
                "call:Bash",
                "result:2:false",
                "message",
                "usage",
                "context",
                "end:false"
            ]
        );
        let deltas: String = out
            .iter()
            .filter_map(|p| match p {
                Parsed::Event(AgentEvent::AssistantDelta { text }) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let message = out.iter().find_map(|p| match p {
            Parsed::Event(AgentEvent::AssistantMessage { text }) => Some(text.clone()),
            _ => None,
        });
        assert_eq!(Some(deltas), message, "deltas add up to the final message");
    }

    #[test]
    fn recorded_details() {
        let out = parse_all(RECORDED);
        assert!(out.contains(&Parsed::Event(AgentEvent::NativeSession {
            native_id: "64224439-15e9-4763-942c-be8d6e8a9723".into()
        })));
        let perm = out.iter().find_map(|p| match p {
            Parsed::PermissionRequest { request_id, tool, input, .. } => {
                Some((request_id.clone(), tool.clone(), input.clone()))
            }
            _ => None,
        });
        let (id, tool, input) = perm.unwrap();
        assert_eq!(id, "376da9ed-f58a-4d20-b4b3-5fd7a994d06d");
        assert_eq!(tool, "Write");
        assert_eq!(input["content"], "hi");
        assert!(out.contains(&Parsed::Event(AgentEvent::ToolResult {
            call_id: "toolu_01SRMcmwcLNpvYY359wUViKS".into(),
            output: "hi".into(),
            is_error: false,
        })));
        assert!(out.contains(&Parsed::Event(AgentEvent::Usage {
            input_tokens: 18 + 12378 + 38098,
            output_tokens: 297,
        })));
    }

    #[test]
    fn fr_l18_12_claude_result_reports_context() {
        let out = parse_all(RECORDED);
        // write_then_bash.jsonl: the last iteration is 8 + 3902 + 23287 prompt and 63 output
        // tokens, and the init model's window is 200000.
        assert!(out.contains(&Parsed::Event(AgentEvent::Context {
            used_tokens: 8 + 3902 + 23287 + 63,
            window_tokens: 200_000,
            model: Some("claude-haiku-4-5-20251001".into()),
        })));
    }

    #[test]
    fn fr_l18_12_claude_result_without_a_window_reports_no_context() {
        let mut p = LineParser::default();
        p.parse(r#"{"type":"system","subtype":"init","session_id":"s","model":"m"}"#);
        let out = p.parse(r#"{"type":"result","subtype":"success","usage":{"input_tokens":1,"output_tokens":1,"iterations":[{"input_tokens":1,"output_tokens":1}]},"modelUsage":{"other":{"contextWindow":100}}}"#);
        assert!(!out.iter().any(|p| matches!(p, Parsed::Event(AgentEvent::Context { .. }))));
    }

    /// Claude Code 2.1.332 running one `Agent` sub-agent in the background (FR-S16).
    const AGENT_TASK: &str = include_str!("../../tests/fixtures/claude/agent_task_2.1.332.jsonl");

    #[test]
    fn fr_s16_recorded_sub_agent_becomes_running_then_completed() {
        let subs: Vec<AgentEvent> = parse_all(AGENT_TASK)
            .into_iter()
            .filter_map(|p| match p {
                Parsed::Event(e @ AgentEvent::SubAgent { .. }) => Some(e),
                _ => None,
            })
            .collect();
        let task = "ad6ae729860590bfc";
        assert_eq!(
            subs,
            [
                AgentEvent::SubAgent {
                    task_id: task.into(),
                    call_id: Some("toolu_01QAfTXToA3emvsbXa3ioPeV".into()),
                    agent_type: Some("general-purpose".into()),
                    description: Some("Say hello".into()),
                    status: "running".into(),
                },
                AgentEvent::SubAgent {
                    task_id: task.into(),
                    call_id: None,
                    agent_type: None,
                    description: None,
                    status: "completed".into(),
                },
                AgentEvent::SubAgent {
                    task_id: task.into(),
                    call_id: Some("toolu_01QAfTXToA3emvsbXa3ioPeV".into()),
                    agent_type: None,
                    description: None,
                    status: "completed".into(),
                },
            ]
        );
        // The tool call itself is the `Agent` tool, and its result comes back at once.
        let out = parse_all(AGENT_TASK);
        assert!(out.iter().any(|p| matches!(p, Parsed::Event(AgentEvent::ToolCall { name, .. }) if name == "Agent")));
    }

    #[test]
    fn fr_s16_a_task_without_a_sub_agent_type_is_not_a_sub_agent() {
        let mut p = LineParser::default();
        let started = r#"{"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"t1","description":"npm test","task_type":"local_bash"}"#;
        let updated = r#"{"type":"system","subtype":"task_updated","task_id":"b1","patch":{"status":"completed"}}"#;
        assert!(p.parse(started).is_empty());
        assert!(p.parse(updated).is_empty());
    }

    const QUESTION_ANSWERED: &str = include_str!("../../tests/fixtures/claude/question_answered_2.1.319.jsonl");
    const QUESTION_UNANSWERED: &str = include_str!("../../tests/fixtures/claude/question_unanswered_2.1.319.jsonl");

    /// The recorded lines of one direction, as the `msg` objects.
    fn recorded(text: &str, dir: &str) -> Vec<Value> {
        text.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|l| l["dir"] == dir)
            .map(|l| l["msg"].clone())
            .collect()
    }

    /// The recorded `control_request` line (compact JSON) and the parsed result.
    fn recorded_question() -> (String, String, Vec<Question>, Value) {
        let line = recorded(QUESTION_ANSWERED, "in")
            .into_iter()
            .find(|m| m["type"] == "control_request")
            .unwrap()
            .to_string();
        match LineParser::default().parse(&line).remove(0) {
            Parsed::QuestionRequest { request_id, input, questions } => (line, request_id, questions, input),
            other => panic!("not a question: {other:?}"),
        }
    }

    /// Measured on Claude Code 2.1.319: the recorded AskUserQuestion request becomes one question.
    #[test]
    fn fr_a5_recorded_ask_user_question_becomes_a_question() {
        let (_, id, questions, _) = recorded_question();
        assert_eq!(id, "364602b5-0a1e-4b36-9dc1-8910841b10ac");
        assert_eq!(
            questions,
            vec![Question {
                id: "q0".into(),
                header: Some("Colour".into()),
                text: "Which colour do you prefer?".into(),
                options: vec![
                    QuestionOption { label: "Red".into(), description: Some("Choose red".into()) },
                    QuestionOption { label: "Blue".into(), description: Some("Choose blue".into()) },
                ],
                multi_select: false,
                secret: false,
                allow_other: true,
            }]
        );
    }

    /// Measured: the answer reply equals the recorded outgoing frame.
    #[test]
    fn fr_a5_question_reply_equals_the_recorded_answer_frame() {
        let (_, id, questions, input) = recorded_question();
        let want = recorded(QUESTION_ANSWERED, "out")
            .into_iter()
            .find(|m| m["type"] == "control_response")
            .unwrap();
        let answers = [QuestionAnswer { question_id: "q0".into(), values: vec!["blue".into()] }];
        let got = question_reply(&id, &input, &questions, &answers).unwrap();
        assert_eq!(got, want);
        assert_eq!(got["response"]["response"]["updatedInput"]["answers"], json!({"Which colour do you prefer?": "blue"}));
        // Only the request id differs for another request.
        let mut other = want.clone();
        other["response"]["request_id"] = json!("another");
        assert_eq!(question_reply("another", &input, &questions, &answers).unwrap(), other);
    }

    /// Measured: skipping a question replies allow with the original input (no `answers`).
    #[test]
    fn fr_a5_declining_a_question_equals_the_recorded_unanswered_frame() {
        let line = recorded(QUESTION_UNANSWERED, "in")
            .into_iter()
            .find(|m| m["type"] == "control_request")
            .unwrap()
            .to_string();
        let Parsed::QuestionRequest { request_id, input, .. } = LineParser::default().parse(&line).remove(0) else {
            panic!("not a question")
        };
        let want = recorded(QUESTION_UNANSWERED, "out")
            .into_iter()
            .find(|m| m["type"] == "control_response")
            .unwrap();
        assert_eq!(allow_response(&request_id, &input), want);
        assert!(want["response"]["response"]["updatedInput"].get("answers").is_none());
    }

    #[test]
    fn fr_a5_question_reply_validates_and_joins_multi_select() {
        let (_, id, _, _) = recorded_question();
        let input = json!({"questions": [
            {"question": "Pick one", "options": [{"label": "a"}]},
            {"question": "Pick many", "multiSelect": true, "options": [{"label": "x"}, {"label": "y"}]},
        ]});
        let questions = parse_questions(&input).unwrap();
        assert_eq!(questions.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(), ["q0", "q1"]);
        assert!(!questions[0].multi_select && questions[1].multi_select);
        let ans = |q: &str, v: &[&str]| QuestionAnswer {
            question_id: q.into(),
            values: v.iter().map(|s| s.to_string()).collect(),
        };
        let reply = |a: &[QuestionAnswer]| question_reply(&id, &input, &questions, a);
        // A multi-select question joins its values with ", ".
        let ok = reply(&[ans("q0", &["a"]), ans("q1", &["x", "y"])]).unwrap();
        assert_eq!(
            ok["response"]["response"]["updatedInput"]["answers"],
            json!({"Pick one": "a", "Pick many": "x, y"})
        );
        assert_eq!(ok["response"]["response"]["updatedInput"]["questions"], input["questions"]);
        // Free text is passed as it is (trimmed).
        let free = reply(&[ans("q0", &["  something else "]), ans("q1", &["z"])]).unwrap();
        assert_eq!(free["response"]["response"]["updatedInput"]["answers"]["Pick one"], "something else");
        // Validation.
        assert_eq!(reply(&[ans("q0", &["a"])]).unwrap_err(), AnswerInvalid::MissingAnswer);
        assert_eq!(
            reply(&[ans("q0", &["a"]), ans("q1", &["x"]), ans("q7", &["x"])]).unwrap_err(),
            AnswerInvalid::UnknownQuestion
        );
        assert_eq!(reply(&[ans("q0", &[]), ans("q1", &["x"])]).unwrap_err(), AnswerInvalid::ValueCount);
        assert_eq!(reply(&[ans("q0", &["a"]), ans("q1", &["v"; 9])]).unwrap_err(), AnswerInvalid::ValueCount);
        let long = "x".repeat(1001);
        assert_eq!(reply(&[ans("q0", &[long.as_str()]), ans("q1", &["x"])]).unwrap_err(), AnswerInvalid::ValueLength);
        assert_eq!(
            reply(&[ans("q0", &["a", "b"]), ans("q1", &["x"])]).unwrap_err(),
            AnswerInvalid::SingleSelect
        );
    }

    #[test]
    fn fr_a5_unparsable_question_input_stays_an_approval_that_needs_a_person() {
        let frame = |input: Value| {
            json!({"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool",
                "tool_name":"AskUserQuestion","input":input,"requires_user_interaction":true}})
            .to_string()
        };
        for bad in [
            json!({}),
            json!({"questions": []}),
            json!({"questions": "x"}),
            json!({"questions": [{"header": "no text"}]}),
            json!({"questions": [{"question": "q", "options": [{"description": "no label"}]}]}),
            json!({"questions": [{"question": "same"}, {"question": "same"}]}),
        ] {
            assert_eq!(
                LineParser::default().parse(&frame(bad.clone())),
                [Parsed::PermissionRequest {
                    request_id: "r".into(),
                    tool: "AskUserQuestion".into(),
                    input: bad,
                    needs_person: true
                }]
            );
        }
    }

    #[test]
    fn fr_a5_needs_person_is_the_frames_flag_and_absent_means_false() {
        let mut p = LineParser::default();
        let flagged = r#"{"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"p"},"requires_user_interaction":true}}"#;
        let plain = r#"{"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":"Write","input":{}}}"#;
        let falsy = r#"{"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":"Write","input":{},"requires_user_interaction":false}}"#;
        let mut np = |l: &str| match p.parse(l).remove(0) {
            Parsed::PermissionRequest { needs_person, .. } => needs_person,
            other => panic!("{other:?}"),
        };
        assert!(np(flagged));
        assert!(!np(plain));
        assert!(!np(falsy));
    }

    #[test]
    fn fr_a5_restored_question_input_has_the_recorded_shape() {
        let (_, _, questions, input) = recorded_question();
        assert_eq!(input_from_questions(&questions), input);
    }

    #[test]
    fn unknown_and_malformed_lines_are_ignored() {
        let mut p = LineParser::default();
        assert!(p.parse("").is_empty());
        assert!(p.parse("not json").is_empty());
        assert!(p.parse(r#"{"type":"rate_limit_event"}"#).is_empty());
        assert!(p.parse(r#"{"type":"system","subtype":"status"}"#).is_empty());
        assert!(p.parse(r#"{"no_type":1}"#).is_empty());
    }

    // The following lines are hand-written (not recorded) in the shapes documented above.

    #[test]
    fn fr_l20d_claude_rate_limit_event_reports_usage() {
        // The recorded line: five_hour 0.23, seven_day 0.67.
        let usage: Vec<Parsed> = parse_all(RECORDED)
            .into_iter()
            .filter(|p| matches!(p, Parsed::Event(AgentEvent::AccountUsage { .. })))
            .collect();
        assert_eq!(
            usage,
            [Parsed::Event(AgentEvent::AccountUsage { used_percent: 67, resets_at: Some(1_790_996_400_000) })]
        );
        let mut p = LineParser::default();
        assert!(p.parse(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#).is_empty());
    }

    #[test]
    fn rejected_rate_limit_event_reports_the_reset() {
        let mut p = LineParser::default();
        let allowed = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1790982600,"rateLimitType":"five_hour"}}"#;
        assert!(p.parse(allowed).is_empty());
        let rejected = allowed.replace("\"allowed\"", "\"rejected\"");
        assert_eq!(
            p.parse(&rejected),
            [Parsed::Event(AgentEvent::RateLimited {
                resets_at: Some(1_790_982_600_000),
                message: "Claude five_hour limit reached".into(),
            })]
        );
    }

    #[test]
    fn error_result_fails_the_turn() {
        let mut p = LineParser::default();
        let out = p.parse(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"usage":{"input_tokens":1,"output_tokens":2}}"#,
        );
        assert_eq!(out[0], Parsed::Event(AgentEvent::Usage { input_tokens: 1, output_tokens: 2 }));
        assert_eq!(
            out[1],
            Parsed::TurnEnd { error: Some("claude turn failed (error_during_execution)".into()) }
        );
        // Shape observed after an interrupt with 2.1.288.
        let out = p.parse(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["boom"]}"#,
        );
        assert_eq!(out, [Parsed::TurnEnd { error: Some("boom".into()) }]);
    }

    #[test]
    fn native_id_announced_once_per_id() {
        let mut p = LineParser::default();
        let init = r#"{"type":"system","subtype":"init","session_id":"abc"}"#;
        assert_eq!(p.parse(init).len(), 1);
        assert!(p.parse(init).is_empty());
    }

    #[test]
    fn fr_a5_a_cancel_request_withdraws_the_approval_or_question_it_names() {
        let mut st = RunState::default();
        st.pending.insert("a1".into(), ("Bash".into(), json!({}), false));
        st.pending_questions.insert("q1".into(), PendingQuestion { input: json!({}), questions: Vec::new() });
        assert!(withdraw_prompt(&mut st, "a1"));
        assert!(st.pending.is_empty() && st.pending_questions.len() == 1);
        assert!(withdraw_prompt(&mut st, "q1"));
        assert!(st.pending_questions.is_empty());
        // An id the adapter does not hold (answered already, or never seen) emits nothing.
        assert!(!withdraw_prompt(&mut st, "q1"));
        assert!(!withdraw_prompt(&mut st, "nope"));
        // The frame parses to the cancel item the reader turns into `PromptWithdrawn`.
        assert_eq!(
            LineParser::default().parse(r#"{"type":"control_cancel_request","request_id":"q1"}"#),
            [Parsed::CancelRequest { request_id: "q1".into() }]
        );
        assert!(LineParser::default().parse(r#"{"type":"control_cancel_request"}"#).is_empty());
    }

    #[test]
    fn control_lines() {
        let mut p = LineParser::default();
        assert_eq!(
            p.parse(r#"{"type":"control_cancel_request","request_id":"r1"}"#),
            [Parsed::CancelRequest { request_id: "r1".into() }]
        );
        assert_eq!(
            p.parse(r#"{"type":"control_request","request_id":"r2","request":{"subtype":"mcp_message"}}"#),
            [Parsed::UnsupportedRequest { request_id: "r2".into(), subtype: "mcp_message".into() }]
        );
        assert!(p
            .parse(
                r#"{"type":"control_response","response":{"subtype":"success","request_id":"x"}}"#
            )
            .is_empty());
    }

    #[test]
    fn tool_result_block_list_is_joined() {
        let mut p = LineParser::default();
        let out = p.parse(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],"is_error":true}]}}"#,
        );
        assert_eq!(
            out,
            [Parsed::Event(AgentEvent::ToolResult {
                call_id: "t".into(),
                output: "a\nb".into(),
                is_error: true
            })]
        );
    }

    #[test]
    fn args_cover_model_and_resume() {
        let req = StartRequest {
            cwd: ".".into(),
            resume_native_id: Some("abc".into()),
            model: Some("haiku".into()),
            env: Vec::new(),
            instructions: Some("use ember-a2a".into()),
            remote: None,
            mcp_servers: Vec::new(),
            computer: None,
            runs: None,
            fork_from: None,
            mem_limit_mb: None,
            allowed_tools: Vec::new(),
            sandbox: None,
            plan: false,
            effort: None,
            plugin_dirs: Vec::new(),
            skill_gate: None,
        };
        let args = ClaudeCodeAdapter::args(&req);
        assert!(!args.iter().any(|a| a.starts_with("--mcp-config")));
        assert!(args.contains(&"--append-system-prompt=use ember-a2a".to_string()));
        assert!(args.windows(2).any(|w| w == ["--permission-prompt-tool", "stdio"]));
        assert!(args.windows(2).any(|w| w == ["--model", "haiku"]));
        assert!(args.contains(&"--resume=abc".to_string()));
    }

    #[test]
    fn fr_l16a_plan_mode_adds_the_permission_flag() {
        let plain = StartRequest { cwd: ".".into(), ..StartRequest::default() };
        assert!(!ClaudeCodeAdapter::args(&plain).iter().any(|a| a == "--permission-mode"));
        let plan = StartRequest { cwd: ".".into(), plan: true, ..StartRequest::default() };
        let args = ClaudeCodeAdapter::args(&plan);
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "plan"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--permission-prompt-tool", "stdio"]), "plan still asks through stdio");
    }

    #[test]
    fn fr_l16a_effort_adds_the_effort_flag() {
        let plain = StartRequest { cwd: ".".into(), ..StartRequest::default() };
        assert!(!ClaudeCodeAdapter::args(&plain).iter().any(|a| a == "--effort"));
        let high = StartRequest { cwd: ".".into(), effort: Some("High".into()), ..StartRequest::default() };
        let args = ClaudeCodeAdapter::args(&high);
        assert!(args.windows(2).any(|w| w == ["--effort", "high"]), "{args:?}");
    }

    #[test]
    fn fork_resumes_the_parent_as_a_new_session() {
        let req = StartRequest {
            cwd: ".".into(),
            fork_from: Some(crate::agents::ForkFrom { native_id: "parent".into(), keep_turns: None }),
            ..Default::default()
        };
        let args = ClaudeCodeAdapter::args(&req);
        assert!(args.contains(&"--resume=parent".to_string()));
        assert!(args.contains(&"--fork-session".to_string()));
        let plain = ClaudeCodeAdapter::args(&StartRequest { cwd: ".".into(), ..Default::default() });
        assert!(!plain.contains(&"--fork-session".to_string()));
    }

    #[test]
    fn args_include_the_browser_mcp_config_when_enabled() {
        let req = StartRequest {
            cwd: ".".into(),
            mcp_servers: vec![crate::agents::McpServer {
                name: "ember-browser".into(),
                command: "/usr/local/bin/npx".into(),
                args: vec!["-y".into(), "chrome-devtools-mcp@latest".into(), "--wsEndpoint=ws://x/cdp".into()],
                startup_timeout_secs: Some(60),
                always_load: false,
                env: Vec::new(),
            }],
            ..Default::default()
        };
        let args = ClaudeCodeAdapter::args(&req);
        let flag = args.iter().find_map(|a| a.strip_prefix("--mcp-config=")).expect("--mcp-config");
        let v: Value = serde_json::from_str(flag).unwrap();
        let server = &v["mcpServers"]["ember-browser"];
        assert_eq!(server["type"], "stdio");
        assert_eq!(server["command"], "/usr/local/bin/npx");
        assert_eq!(server["args"][2], "--wsEndpoint=ws://x/cdp");
        assert!(!args.contains(&"--strict-mcp-config".to_string()), "the user's servers stay");
    }

    /// FR-A7: registry servers with secret environment go through a private file, never argv.
    #[test]
    fn mcp_env_goes_through_a_private_file_not_the_command_line() {
        let req = StartRequest {
            cwd: ".".into(),
            mcp_servers: vec![crate::agents::McpServer {
                name: "github".into(),
                command: "/usr/local/bin/gh-mcp".into(),
                args: vec!["--stdio".into()],
                startup_timeout_secs: None,
                always_load: false,
                env: vec![("GITHUB_TOKEN".into(), "ghp_SECRET123".into())],
            }],
            ..Default::default()
        };
        assert!(mcp_needs_file(&req));
        let config = mcp_config(&req.mcp_servers).unwrap();
        let v: Value = serde_json::from_str(&config).unwrap();
        assert_eq!(v["mcpServers"]["github"]["env"]["GITHUB_TOKEN"], "ghp_SECRET123");

        let dir = tempfile::tempdir().unwrap();
        let file = PrivateConfigFile::create(dir.path(), &config).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let args = ClaudeCodeAdapter::args_with(&req, Some(file.path()));
        let joined = args.join(" ");
        assert!(!joined.contains("ghp_SECRET123"), "{joined}");
        assert!(args.contains(&format!("--mcp-config={}", file.path().display())));
        assert!(!format!("{req:?}").contains("ghp_SECRET123"), "Debug redacts MCP env");
        let path = file.path().to_path_buf();
        drop(file);
        assert!(!path.exists(), "removed with the run");
    }

    /// FR-S18: a staged skills directory is a `--plugin-dir`, and the `Skill` tool's gate rides on
    /// `--settings` as a `PreToolUse` hook.
    #[test]
    fn fr_s18_plugin_dirs_and_the_skill_gate_are_arguments() {
        let plain = StartRequest { cwd: ".".into(), ..StartRequest::default() };
        let args = ClaudeCodeAdapter::args(&plain);
        assert!(!args.iter().any(|a| a.starts_with("--plugin-dir")), "{args:?}");
        assert!(!args.iter().any(|a| a.contains("PreToolUse")), "{args:?}");
        let req = StartRequest {
            cwd: ".".into(),
            plugin_dirs: vec!["/run/skills/s1".into()],
            skill_gate: Some("\"/bin/ember-a2a\" skill gate".into()),
            ..StartRequest::default()
        };
        let args = ClaudeCodeAdapter::args(&req);
        assert!(args.contains(&"--plugin-dir=/run/skills/s1".to_string()), "{args:?}");
        let settings = args.iter().find_map(|a| a.strip_prefix("--settings=")).expect("--settings");
        let v: serde_json::Value = serde_json::from_str(settings).unwrap();
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Skill");
        assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "\"/bin/ember-a2a\" skill gate");
    }

    /// FR-T12: without allowed tools there is no `--allowedTools` (byte-for-byte as before).
    #[test]
    fn fr_t12_no_allowed_tools_means_no_flag() {
        let args = ClaudeCodeAdapter::args(&StartRequest { cwd: ".".into(), ..Default::default() });
        assert!(!args.iter().any(|a| a.starts_with("--allowedTools")), "{args:?}");
    }

    /// FR-T12: the flag, then exactly the one tool, then a flag (it is variadic) or the end.
    #[test]
    fn fr_t12_allowed_tools_is_the_flag_then_the_one_tool_then_a_flag_or_the_end() {
        let tool = "mcp__ember-channels__channel_post".to_string();
        let mut req = StartRequest {
            cwd: ".".into(),
            instructions: Some("hello".into()),
            resume_native_id: Some("abc".into()),
            allowed_tools: vec![tool.clone()],
            ..Default::default()
        };
        let args = ClaudeCodeAdapter::args(&req);
        let i = args.iter().position(|a| a == "--allowedTools").expect("--allowedTools");
        assert_eq!(args[i + 1], tool);
        assert_eq!(args.len(), i + 2, "last argument when there is no MCP config: {args:?}");
        req.mcp_servers = vec![crate::agents::McpServer {
            name: "ember-channels".into(),
            command: "/bin/ember-a2a".into(),
            args: vec!["mcp".into()],
            startup_timeout_secs: Some(10),
            always_load: false,
            env: Vec::new(),
        }];
        let args = ClaudeCodeAdapter::args(&req);
        let i = args.iter().position(|a| a == "--allowedTools").unwrap();
        assert_eq!(args[i + 1], tool);
        assert!(args[i + 2].starts_with("--"), "a flag follows the tools: {args:?}");
    }

    /// FR-T12: a wildcard or a non-MCP rule never reaches the command line.
    #[test]
    fn fr_t12_allowed_tools_rejects_wildcards_and_non_mcp_rules() {
        for bad in [
            "mcp__*",
            "*",
            "Bash",
            "Bash(rm -rf /)",
            "mcp__ember-channels__*",
            "mcp__a b",
            "mcp__a\tb",
            "mcp__",
            "",
            "--dangerously-skip-permissions",
        ] {
            let req = StartRequest {
                cwd: ".".into(),
                allowed_tools: vec![bad.to_string()],
                ..Default::default()
            };
            let args = ClaudeCodeAdapter::args(&req);
            assert!(!args.iter().any(|a| a == "--allowedTools"), "{bad:?} gave {args:?}");
            assert!(!args.iter().any(|a| a == bad && !bad.is_empty()), "{bad:?} reached argv");
        }
        let req = StartRequest {
            cwd: ".".into(),
            allowed_tools: vec!["Bash".into(), "mcp__ember-channels__channel_post".into(), "mcp__x*".into()],
            ..Default::default()
        };
        let args = ClaudeCodeAdapter::args(&req);
        let i = args.iter().position(|a| a == "--allowedTools").unwrap();
        assert_eq!(args[i..], ["--allowedTools", "mcp__ember-channels__channel_post"]);
    }

    /// FR-S14: every tool of a server this request registers (the MCP gateway decides its calls)
    /// is one documented rule, `mcp__<server>__*`; for a server it does not register, or with a
    /// glob in the server name, the rule never reaches the command line.
    #[test]
    fn fr_s14_a_registered_gateway_server_gets_its_whole_server_rule() {
        let server = |name: &str| crate::agents::McpServer {
            name: name.into(),
            command: "/opt/ember/ember-a2a".into(),
            args: vec!["mcp".into(), "gateway".into(), "id".into(), "--".into(), "gh-mcp".into()],
            startup_timeout_secs: None,
            always_load: false,
            env: Vec::new(),
        };
        let req = StartRequest {
            cwd: ".".into(),
            mcp_servers: vec![server("github")],
            allowed_tools: vec![
                "mcp__github__*".into(),
                "mcp__other__*".into(),
                "mcp__git*__*".into(),
                "mcp__*__*".into(),
            ],
            ..Default::default()
        };
        let args = ClaudeCodeAdapter::args(&req);
        let i = args.iter().position(|a| a == "--allowedTools").expect("--allowedTools");
        assert_eq!(args[i + 1], "mcp__github__*");
        assert!(args[i + 2].starts_with("--mcp-config="), "{args:?}");
        for refused in ["mcp__other__*", "mcp__git*__*", "mcp__*__*"] {
            assert!(!args.iter().any(|a| a == refused), "{refused} reached argv: {args:?}");
        }
    }

    #[cfg(unix)]
    mod stale_mcp_files {
        use super::super::cleanup_stale_mcp_files;
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::time::{Duration, SystemTime};

        const HEX: &str = "0123456789abcdef0123456789abcdef";

        fn name(hex: &str) -> String {
            format!("ember-mcp-{hex}.json")
        }

        fn make(dir: &std::path::Path, file: &str, mode: u32, age: Duration) -> std::path::PathBuf {
            let p = dir.join(file);
            std::fs::write(&p, "{}").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(SystemTime::now() - age).unwrap();
            p
        }

        const DAY: Duration = Duration::from_secs(86_400);

        #[test]
        fn fr_t12_cleanup_removes_an_old_matching_private_file_and_counts_it() {
            let d = tempfile::tempdir().unwrap();
            let a = make(d.path(), &name(HEX), 0o600, DAY);
            let b = make(d.path(), &name(&"f".repeat(32)), 0o600, 2 * DAY);
            let started = SystemTime::now() - Duration::from_secs(60);
            assert_eq!(cleanup_stale_mcp_files(d.path(), started), 2);
            assert!(!a.exists() && !b.exists());
            assert_eq!(cleanup_stale_mcp_files(d.path(), started), 0);
        }

        #[test]
        fn fr_t12_cleanup_keeps_a_file_newer_than_the_server_start() {
            let d = tempfile::tempdir().unwrap();
            // Two hours old, but the server started three hours ago.
            let p = make(d.path(), &name(HEX), 0o600, Duration::from_secs(2 * 3600));
            let started = SystemTime::now() - Duration::from_secs(3 * 3600);
            assert_eq!(cleanup_stale_mcp_files(d.path(), started), 0);
            assert!(p.exists());
        }

        #[test]
        fn fr_t12_cleanup_keeps_a_file_younger_than_one_hour() {
            let d = tempfile::tempdir().unwrap();
            let p = make(d.path(), &name(HEX), 0o600, Duration::from_secs(30 * 60));
            assert_eq!(cleanup_stale_mcp_files(d.path(), SystemTime::now()), 0);
            assert!(p.exists());
        }

        #[test]
        fn fr_t12_cleanup_keeps_a_file_with_another_mode() {
            let d = tempfile::tempdir().unwrap();
            let p = make(d.path(), &name(HEX), 0o644, DAY);
            assert_eq!(cleanup_stale_mcp_files(d.path(), SystemTime::now()), 0);
            assert!(p.exists());
        }

        #[test]
        fn fr_t12_cleanup_keeps_a_symlink_and_its_target() {
            let d = tempfile::tempdir().unwrap();
            let target = make(d.path(), "target.txt", 0o600, DAY);
            let link = d.path().join(name(HEX));
            symlink(&target, &link).unwrap();
            assert_eq!(cleanup_stale_mcp_files(d.path(), SystemTime::now()), 0);
            assert!(link.symlink_metadata().is_ok());
            assert!(target.exists());
        }

        #[test]
        fn fr_t12_cleanup_keeps_a_directory_with_a_matching_name() {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join(name(HEX));
            std::fs::create_dir(&p).unwrap();
            assert_eq!(cleanup_stale_mcp_files(d.path(), SystemTime::now()), 0);
            assert!(p.is_dir());
        }

        #[test]
        fn fr_t12_cleanup_keeps_names_that_do_not_match_exactly() {
            let d = tempfile::tempdir().unwrap();
            let names = [
                name(&HEX.to_uppercase()),
                name(&HEX[..31]),
                name(&format!("{HEX}0")),
                format!("{}.bak", name(HEX)),
                name(&"g".repeat(32)),
                "ember-mcp-.json".to_string(),
                "unrelated.json".to_string(),
            ];
            let paths: Vec<_> = names.iter().map(|n| make(d.path(), n, 0o600, DAY)).collect();
            assert_eq!(cleanup_stale_mcp_files(d.path(), SystemTime::now()), 0);
            assert!(paths.iter().all(|p| p.exists()));
        }

        #[test]
        fn fr_t12_cleanup_of_a_missing_directory_is_zero() {
            let d = tempfile::tempdir().unwrap();
            assert_eq!(cleanup_stale_mcp_files(&d.path().join("nope"), SystemTime::now()), 0);
        }
    }

    // FR-T3 mid-turn delivery (#997). Shapes from the protocol schema embedded in `claude`
    // 2.1.336: the client uuid on the user frame, `user_message_uuids` on the reply frames, and
    // `cancel_async_message` with its `cancelled` answer.
    #[test]
    fn fr_t3_claude_steer_frame_carries_its_uuid() {
        let steered = user_frame("hi", Some("u-1"));
        assert_eq!(steered["type"], "user");
        assert_eq!(steered["message"]["content"], "hi");
        assert_eq!(steered["uuid"], "u-1");
        assert!(user_frame("hi", None).get("uuid").is_none());
        let cancel = steer_cancel_request("u-1");
        assert_eq!(cancel["type"], "control_request");
        assert_eq!(cancel["request_id"], "ember_steer_u-1");
        assert_eq!(cancel["request"]["subtype"], "cancel_async_message");
        assert_eq!(cancel["request"]["message_uuid"], "u-1");
    }

    #[test]
    fn fr_t3_claude_steer_is_accepted_by_user_message_uuids() {
        let mut p = LineParser::default();
        let assistant = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]},"user_message_uuids":["u-0","u-1"]}"#;
        let out = p.parse(assistant);
        assert_eq!(out[0], Parsed::Consumed { uuids: vec!["u-0".into(), "u-1".into()] });
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","user_message_uuids":["u-1"]}"#;
        let out = p.parse(result);
        assert_eq!(out.first(), Some(&Parsed::Consumed { uuids: vec!["u-1".into()] }));
        assert_eq!(out.last(), Some(&Parsed::TurnEnd { error: None }));
        // A frame without the list settles nothing.
        assert!(!p
            .parse(r#"{"type":"assistant","message":{"content":[]}}"#)
            .iter()
            .any(|o| matches!(o, Parsed::Consumed { .. })));

        let state = StdMutex::new(RunState::default());
        let (taken, mut rx) = tokio::sync::oneshot::channel();
        state.lock().unwrap().steers.insert("u-1".into(), Steer { text: "queued".into(), taken });
        assert!(take_consumed(&state, &["u-9".to_string()]).is_empty());
        assert!(rx.try_recv().is_err(), "another uuid settles nothing");
        let took = take_consumed(&state, &["u-0".to_string(), "u-1".to_string()]);
        assert_eq!(took.len(), 1);
        assert!(state.lock().unwrap().steers.is_empty());
        // Accepted: the message is in the session's events, and then the caller hears.
        let (events, mut seen) = mpsc::channel(4);
        for steer in took {
            assert!(futures::executor::block_on(steer.accept(&events)));
        }
        assert!(matches!(seen.try_recv(), Ok(AgentEvent::UserMessage { text }) if text == "queued"));
        assert_eq!(rx.try_recv(), Ok(true));
    }

    #[test]
    fn fr_t3_claude_steer_withdrawal_answer_says_whether_it_was_dropped() {
        let mut p = LineParser::default();
        let answer = |body: &str| {
            format!(r#"{{"type":"control_response","response":{{"request_id":"ember_steer_u-1",{body}}}}}"#)
        };
        assert_eq!(
            p.parse(&answer(r#""subtype":"success","response":{"cancelled":true,"message_uuid":"u-1"}"#)),
            vec![Parsed::SteerWithdrawn { uuid: "u-1".into(), cancelled: true }]
        );
        assert_eq!(
            p.parse(&answer(r#""subtype":"success","response":{"cancelled":false}"#)),
            vec![Parsed::SteerWithdrawn { uuid: "u-1".into(), cancelled: false }]
        );
        // A CLI that does not know the request cancelled nothing: the message runs on its own.
        assert_eq!(
            p.parse(&answer(r#""subtype":"error","error":"unsupported""#)),
            vec![Parsed::SteerWithdrawn { uuid: "u-1".into(), cancelled: false }]
        );
        // Other control responses are not steers.
        assert!(p
            .parse(r#"{"type":"control_response","response":{"subtype":"success","request_id":"ember_1_x","response":{}}}"#)
            .is_empty());
    }

    /// A real Claude Code 2.1.336 session (stream-json, paths scrubbed): a turn started without a
    /// uuid runs `sleep 8`; 4 s in, a user message with uuid 93d928fe-... is written to stdin and
    /// folded into the same turn.
    #[test]
    fn fr_t3_claude_steer_recorded_fold_is_accepted_and_the_turn_ends_once() {
        const STEERED: &str = "93d928fe-6c02-4cb7-a944-be91cadb535e";
        let out = parse_all(include_str!("../../tests/fixtures/claude/mid_turn_steer_2.1.336.jsonl"));
        let ends: Vec<usize> =
            out.iter().enumerate().filter(|(_, p)| matches!(p, Parsed::TurnEnd { .. })).map(|(i, _)| i).collect();
        assert_eq!(ends.len(), 1, "one turn: {out:?}");
        assert_eq!(out[ends[0]], Parsed::TurnEnd { error: None });
        let first_consumed = out
            .iter()
            .position(|p| matches!(p, Parsed::Consumed { uuids } if uuids.iter().any(|u| u == STEERED)))
            .expect("the steered uuid is listed as consumed");
        assert!(first_consumed < ends[0], "accepted before the turn ends");

        let state = StdMutex::new(RunState::default());
        let (taken, mut rx) = tokio::sync::oneshot::channel();
        state.lock().unwrap().steers.insert(STEERED.to_string(), Steer { text: "steered".into(), taken });
        let (events, mut seen) = mpsc::channel(4);
        for p in &out {
            if let Parsed::Consumed { uuids } = p {
                for steer in take_consumed(&state, uuids) {
                    assert!(futures::executor::block_on(steer.accept(&events)));
                }
            }
        }
        assert!(matches!(seen.try_recv(), Ok(AgentEvent::UserMessage { text }) if text == "steered"));
        assert!(seen.try_recv().is_err(), "recorded once");
        assert_eq!(rx.try_recv(), Ok(true));
    }
}
