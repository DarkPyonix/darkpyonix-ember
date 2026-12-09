//! Run a CLI registered in the Tools section on the server, for a call made in a node terminal
//! (SPEC `FR-X8`).
//!
//! A registered CLI is installed and logged in once, on the server. The node puts a shim for
//! each registered name in front of the PATH of the terminals and commands the server sends it
//! (`ExecStart.server_clis`, `TermCreate.server_clis`, made by [`ServerClis::offer`]); calling one
//! opens a `server_cli` stream on the node's work connection (`docs/design/NODE-WORK.md`, "Calls
//! from the node"). This module serves that stream:
//!
//! 1. It finds where the call comes from in the server's own record of the work that started the
//!    calling process ([`CallOrigins`]), never in what the node says.
//! 2. It applies the CLI's Tools access (`FR-S14`): deny refuses; ask waits for the person (the
//!    session's approval, or, for work of no session, a yes or no question at the calling
//!    terminal); allow runs.
//! 3. It opens the project folder of the work on this server ([`ProjectFiles`]: the project
//!    mount, which reaches the node's files through its file work) and starts the server's binary
//!    in the caller's directory there, under a PTY when the caller has a terminal.
//! 4. It relays input, output, resize and the exit status until the process ends or the node
//!    hangs up.
//!
//! Where the calls are made: the work client of each computer carries [`ServerClis::hook`] as its
//! process hook, so every exec and terminal the server starts there is offered and its origin
//! forgotten when it ends; the `ember-exec` bridge offers the execs it relays the same way; the
//! streams a node opens on the connection the server dialed come to [`ServerClis::incoming`]; and
//! the node composed into the server's process calls through [`ServerClis::local_calls`].

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use ember_network::transport::{BiStream, IncomingStreams};
use ember_network::work::{
    self as wire, exec_event, exec_input, input, output, ExecEvent as WireEvent, ExecOutput, ExitStatus,
    FrameReader, FrameWriter, Input, Output, ProcessHook, ProcessWork, RefusalCode, ServerCliAsk, ServerCliCall, Work,
};
use futures::future::BoxFuture;
use ember_platform::exec::{self, Running};
use ember_platform::types::{CommandSpec, ExecEvent, Program, PtySize};
use tokio::io::{AsyncRead, AsyncWrite};

use super::access::{self, AccessMode, ToolKind};
use super::{list_clis, RegisteredCli};
use crate::events::ApprovalDecision;
use crate::store::Store;

/// Where a call came from, as the server recorded it when it sent the work whose process made
/// the call. Never taken from the node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    /// The Ember session the work serves; its project and agent come from the session record.
    pub session: Option<String>,
    /// The project id, for work that serves a project but no session (a user's terminal).
    pub project: Option<String>,
    /// The project folder on the node (absolute). The call works in it, as the project mount
    /// shows it on this server.
    pub project_root: PathBuf,
}

/// The work the server sent each node with `server_clis`, by node (computer id) and work id, so
/// a call names its origin by work id and the server looks the session up itself (`FR-X8`).
#[derive(Default)]
pub struct CallOrigins {
    sent: Mutex<HashMap<(String, Vec<u8>), Origin>>,
}

impl CallOrigins {
    /// Record work sent to `node` with `server_clis`.
    pub fn record(&self, node: &str, work_id: &[u8], origin: Origin) {
        self.sent.lock().unwrap().insert((node.to_string(), work_id.to_vec()), origin);
    }

    /// Forget work that ended (the exec exited, the terminal was closed).
    pub fn forget(&self, node: &str, work_id: &[u8]) {
        self.sent.lock().unwrap().remove(&(node.to_string(), work_id.to_vec()));
    }

    /// The origin of work `work_id` sent to `node`, until it is forgotten.
    pub fn get(&self, node: &str, work_id: &[u8]) -> Option<Origin> {
        self.sent.lock().unwrap().get(&(node.to_string(), work_id.to_vec())).cloned()
    }
}

/// Asks the person in a session to approve one use of a tool (`FR-S14` ask).
#[async_trait::async_trait]
pub trait Approvals: Send + Sync {
    async fn ask(&self, session: &str, tool: &str, input: serde_json::Value) -> anyhow::Result<ApprovalDecision>;
}

#[async_trait::async_trait]
impl Approvals for Arc<crate::session::Sessions> {
    /// Through the one path of approvals Ember waits on itself (FR-A5): ended only when the call
    /// goes away, never by the end of an agent run. A withdrawn approval is an error.
    async fn ask(&self, session: &str, tool: &str, input: serde_json::Value) -> anyhow::Result<ApprovalDecision> {
        let key = format!("server-cli:{}", uuid::Uuid::new_v4());
        let mut prompt =
            self.hold_approval(session, &key, tool.to_string(), input, crate::session::HoldEnds::WithCaller)?;
        prompt.decision().await.ok_or_else(|| anyhow::anyhow!("approval {} was withdrawn", prompt.approval_id()))
    }
}

/// The project folder of a call on this server (`FR-X8`): the node's folder served by the
/// project mount over the node's file work, at the same path (macOS, Linux) or in a directory of
/// the mount's own (Windows).
#[async_trait::async_trait]
pub trait ProjectFiles: Send + Sync {
    /// Make `root` on computer `node` readable and writable here for the call `call`, and return
    /// where it is on this server.
    async fn open(&self, call: &str, node: &str, root: &Path) -> Result<PathBuf, String>;
    /// The call ended.
    async fn close(&self, call: &str);
}

/// [`ProjectFiles`] through the server's project mounts
/// ([`crate::computers::mount::ProjectMounts`]): NFS on a macOS server (feature `mount-nfs`),
/// FUSE on a Linux server (feature `mount-fuse`), a ProjFS projection on a Windows server
/// (feature `mount-projfs`). A server built without one refuses a call with `NO_PROJECT_FILES`.
/// The local computer is this server's own machine, so its folder is opened where it is.
pub struct MountedProjects {
    /// Held weakly: the computers hold the server CLIs that hold this.
    computers: Weak<crate::computers::Computers>,
}

impl MountedProjects {
    pub fn new(computers: &Arc<crate::computers::Computers>) -> Self {
        Self { computers: Arc::downgrade(computers) }
    }
}

#[async_trait::async_trait]
impl ProjectFiles for MountedProjects {
    async fn open(&self, call: &str, node: &str, root: &Path) -> Result<PathBuf, String> {
        if node == crate::computers::LOCAL {
            return Ok(root.to_path_buf());
        }
        let computers = self.computers.upgrade().ok_or_else(|| "the server is shutting down".to_string())?;
        let Some(mounts) = computers.mounts() else {
            return Err("this server has no project mount (mount-nfs on macOS, mount-fuse on Linux, mount-projfs on Windows), so a server CLI cannot see the project's files".into());
        };
        let computer = computers
            .registry()
            .get(node)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("computer {node} is not registered"))?;
        let user = format!("{}{call}", crate::computers::mount::CALL_USER_PREFIX);
        // The node's folder at the same path, or where the mount placed it (Windows).
        mounts.acquire(&user, &computer, root).await.map_err(|e| e.to_string())
    }

    async fn close(&self, call: &str) {
        let Some(computers) = self.computers.upgrade() else { return };
        if let Some(mounts) = computers.mounts() {
            mounts.release(&format!("{}{call}", crate::computers::mount::CALL_USER_PREFIX)).await;
        }
    }
}

/// What a call may do, from the registry and the Tools access of its origin.
enum Decision {
    Run(RegisteredCli),
    AskSession { cli: RegisteredCli, session: String },
    AskTerminal(RegisteredCli),
    Refuse(RefusalCode, String),
}

/// Why a call ended before its process started: the refusal to send, if any.
type Refusal = (RefusalCode, String);

/// Opens a stream to this server's [`ServerClis`] for a call of the node composed into its
/// process: the opener that node's shims use.
pub type LocalCalls = Arc<dyn Fn() -> BoxFuture<'static, std::io::Result<BiStream>> + Send + Sync>;

/// Serves `server_cli` calls from nodes.
pub struct ServerClis {
    store: Arc<Store>,
    origins: Arc<CallOrigins>,
    approvals: Arc<dyn Approvals>,
    files: Arc<dyn ProjectFiles>,
}

impl ServerClis {
    pub fn new(
        store: Arc<Store>,
        origins: Arc<CallOrigins>,
        approvals: Arc<dyn Approvals>,
        files: Arc<dyn ProjectFiles>,
    ) -> Self {
        Self { store, origins, approvals, files }
    }

    pub fn origins(&self) -> &Arc<CallOrigins> {
        &self.origins
    }

    /// The process hook of the work client of computer `computer`: it offers every exec
    /// and terminal sent there with the origin of the work, and forgets the origin when the
    /// process ends.
    pub fn hook(self: &Arc<Self>, computer: &str) -> Arc<dyn ProcessHook> {
        Arc::new(ServerCliHook { clis: self.clone(), computer: computer.to_string() })
    }

    /// The opener of the node composed into this server's process: each call is served here
    /// over an in-memory stream, as computer [`crate::computers::LOCAL`].
    pub fn local_calls(self: &Arc<Self>) -> LocalCalls {
        let clis = self.clone();
        Arc::new(move || {
            let clis = clis.clone();
            Box::pin(async move {
                let (node, server) = tokio::io::duplex(2 * wire::MAX_CHUNK);
                let (reader, writer) = tokio::io::split(server);
                tokio::spawn(async move { clis.serve(crate::computers::LOCAL, reader, writer).await });
                let (from_server, to_server) = tokio::io::split(node);
                Ok(BiStream::new(to_server, from_server))
            })
        })
    }

    /// The handler of the streams nodes open on the work connections the server dialed: each is
    /// served as a call of the computer registered with that peer id; a stream of a peer no
    /// computer has is closed.
    pub fn incoming(self: &Arc<Self>, computers: Weak<crate::computers::Computers>) -> IncomingStreams {
        let clis = self.clone();
        Arc::new(move |peer, stream| {
            let Some(computers) = computers.upgrade() else { return };
            let found = computers.registry().list().map(|all| {
                all.into_iter().find(|c| c.peer.as_ref().is_some_and(|addr| addr.peer == peer)).map(|c| c.id)
            });
            let computer = match found {
                Ok(Some(computer)) => computer,
                Ok(None) => {
                    tracing::warn!(peer = %peer.fmt_short(), "a stream from a peer that is no registered computer was closed");
                    return;
                }
                Err(error) => {
                    tracing::warn!(peer = %peer.fmt_short(), "a node's stream was closed: {error}");
                    return;
                }
            };
            let clis = clis.clone();
            tokio::spawn(async move {
                let (writer, reader) = stream.into_split();
                clis.serve(&computer, reader, writer).await;
            });
        })
    }

    /// The origin of process work sent to `computer`: the session it serves, else the project a
    /// terminal of no session serves, with that session's or project's folder on that computer.
    /// `None` when the work has neither, or the folder is not on that computer.
    fn origin_of(&self, computer: &str, work: &ProcessWork<'_>) -> anyhow::Result<Option<Origin>> {
        let registry = crate::computers::Registry::new(self.store.clone());
        let on_computer = |session: &str| -> anyhow::Result<bool> {
            let at = registry.session_computer(session)?.map(|sc| sc.computer_id);
            Ok(at.as_deref().unwrap_or(crate::computers::LOCAL) == computer)
        };
        let folder = |cwd: &str| Some(PathBuf::from(cwd)).filter(|path| path.is_absolute());
        if !work.session.is_empty() {
            let Some(rec) = self.store.session(work.session)? else { return Ok(None) };
            if !on_computer(&rec.id)? {
                return Ok(None);
            }
            return Ok(folder(&rec.cwd).map(|project_root| Origin { session: Some(rec.id), project: None, project_root }));
        }
        let Some(project) = work.project.filter(|project| !project.is_empty()) else { return Ok(None) };
        // The project's folder on that computer: where its latest session there works (the
        // sessions come latest first).
        for rec in self.store.sessions(Some(project))? {
            if let (true, Some(project_root)) = (on_computer(&rec.id)?, folder(&rec.cwd)) {
                return Ok(Some(Origin { session: None, project: Some(project.to_string()), project_root }));
            }
        }
        Ok(None)
    }

    /// The `server_clis` of exec or terminal work the server sends `node` as `work_id`, with
    /// the origin recorded for the calls it makes; `None` when no CLI is registered.
    pub fn offer(&self, node: &str, work_id: &[u8], origin: Origin) -> anyhow::Result<Option<wire::ServerClis>> {
        let commands: Vec<String> = list_clis(&self.store)?.into_iter().map(|cli| cli.command).collect();
        if commands.is_empty() {
            return Ok(None);
        }
        let project_root = origin.project_root.to_string_lossy().into_owned();
        self.origins.record(node, work_id, origin);
        Ok(Some(wire::ServerClis { commands, project_root }))
    }

    /// Read the registry and the access of `command` for a call from `origin`, now: each call is
    /// a use (`FR-S14`), so a change made before the call applies to it.
    fn decide(&self, command: &str, origin: &Origin) -> anyhow::Result<Decision> {
        let Some(cli) = list_clis(&self.store)?.into_iter().find(|cli| cli.command == command) else {
            return Ok(Decision::Refuse(
                RefusalCode::NotFound,
                format!("{command} is not a CLI registered on the server"),
            ));
        };
        let (project, agent) = match &origin.session {
            Some(session) => match self.store.session(session)? {
                Some(rec) => (Some(rec.project), Some(rec.agent.as_str().to_string())),
                None => {
                    return Ok(Decision::Refuse(
                        RefusalCode::UnknownOrigin,
                        format!("the session {session} that started this terminal no longer exists"),
                    ))
                }
            },
            None => (origin.project.clone(), None),
        };
        let policy = access::read(&self.store.conn(), ToolKind::Cli, &cli.id)?;
        // An absent level is an id no rule names, so it takes no part (FR-S14).
        let mode = policy.effective(
            project.as_deref().unwrap_or(""),
            agent.as_deref().unwrap_or(""),
            origin.session.as_deref().unwrap_or(""),
        );
        Ok(match (mode, &origin.session) {
            (AccessMode::Allow, _) => Decision::Run(cli),
            (AccessMode::Ask, Some(session)) => Decision::AskSession { cli, session: session.clone() },
            (AccessMode::Ask, None) => Decision::AskTerminal(cli),
            (AccessMode::Deny, _) => Decision::Refuse(
                RefusalCode::AccessDenied,
                format!("Tools access denies {command} for this project, agent or session"),
            ),
        })
    }

    /// Serve one `server_cli` stream that `node` (its computer id) opened. The first frame is
    /// the plain `Work`; the frames after it are in the encoding it names. Returns when the call
    /// has ended; the server-side process never outlives the stream.
    pub async fn serve<R, W>(&self, node: &str, mut reader: R, mut writer: W)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send,
    {
        let work: Work = match wire::read_frame(&mut reader).await {
            Ok(Some(work)) => work,
            Ok(None) => return,
            Err(error) => {
                let _ = wire::write_frame(&mut writer, &error.refusal()).await;
                return;
            }
        };
        let kind = match wire::work_kind(&work) {
            Ok(kind) => kind.clone(),
            Err(refusal) => {
                let _ = wire::write_frame(&mut writer, &refusal).await;
                return;
            }
        };
        let wire::work::Kind::ServerCli(call) = &kind else {
            let refusal = wire::refused(
                RefusalCode::WrongDirection,
                format!("the server does not carry out {} work", wire::work_name(&kind)),
            );
            let _ = wire::write_frame(&mut writer, &refusal).await;
            return;
        };
        // The refusal is boxed so the codec result stays small (clippy::result_large_err).
        let codec = wire::compression(&work, &kind).map_err(Box::new).and_then(|c| {
            match (FrameReader::new(c), FrameWriter::new(c)) {
                (Ok(r), Ok(w)) => Ok((r, w)),
                _ => Err(Box::new(wire::refused(RefusalCode::Internal, "the frame codec could not start"))),
            }
        });
        let (mut frames_in, mut frames_out) = match codec {
            Ok(codec) => codec,
            Err(refusal) => {
                let _ = wire::write_frame(&mut writer, &*refusal).await;
                return;
            }
        };
        let call_id = uuid::Uuid::new_v4().to_string();
        let admitted = self.admit(node, call, &kind, &mut reader, &mut frames_in, &mut writer, &mut frames_out).await;
        let started = match admitted {
            Ok((cli, origin)) => self.start(&call_id, node, call, &cli, &origin).await,
            Err(refusal) => Err(refusal),
        };
        let running = match started {
            Ok(running) => running,
            Err((code, message)) => {
                tracing::info!(node, command = %call.command, ?code, "server CLI call refused: {message}");
                let _ = frames_out.write(&mut writer, &wire::refused(code, message)).await;
                self.files.close(&call_id).await;
                return;
            }
        };
        tracing::info!(node, command = %call.command, node_cwd = %call.node_cwd, "server CLI call started");
        let inputs = read_inputs(frames_in, reader);
        relay(&kind, running, inputs, &mut frames_out, &mut writer).await;
        self.files.close(&call_id).await;
    }

    /// Find the call's origin and apply its Tools access, asking the person when it says ask.
    #[allow(clippy::too_many_arguments)]
    async fn admit<R, W>(
        &self,
        node: &str,
        call: &ServerCliCall,
        kind: &wire::work::Kind,
        reader: &mut R,
        frames_in: &mut FrameReader,
        writer: &mut W,
        frames_out: &mut FrameWriter,
    ) -> Result<(RegisteredCli, Origin), Refusal>
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send,
    {
        let internal = |error: anyhow::Error| (RefusalCode::Internal, error.to_string());
        let origin = self.origins.get(node, &call.origin).ok_or_else(|| {
            (RefusalCode::UnknownOrigin, "the call names work the server did not send to this node".to_string())
        })?;
        let denied = || (RefusalCode::AccessDenied, format!("{} was denied", call.command));
        let cli = match self.decide(&call.command, &origin).map_err(internal)? {
            Decision::Run(cli) => cli,
            Decision::Refuse(code, message) => return Err((code, message)),
            Decision::AskSession { cli, session } => {
                let input = serde_json::json!({
                    "command": call.command,
                    "args": call.args,
                    "runs_on": "server",
                    "node_cwd": call.node_cwd,
                });
                match self.approvals.ask(&session, &cli.command, input).await.map_err(internal)? {
                    // Ask means each use waits for a fresh approval: allow-always is this one use.
                    ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => cli,
                    ApprovalDecision::Deny => return Err(denied()),
                }
            }
            Decision::AskTerminal(cli) => {
                let mut line = call.command.clone();
                for arg in &call.args {
                    line.push(' ');
                    line.push_str(arg);
                }
                let prompt = format!("Run `{line}` on the Ember server with its login?");
                let ask = Output { kind: Some(output::Kind::ServerCliAsk(ServerCliAsk { prompt })) };
                frames_out.write(writer, &ask).await.map_err(|e| (RefusalCode::Internal, e.to_string()))?;
                if !terminal_answer(kind, reader, frames_in).await {
                    return Err(denied());
                }
                cli
            }
        };
        Ok((cli, origin))
    }

    /// Open the project folder and start the server's binary in the caller's directory there.
    async fn start(
        &self,
        call_id: &str,
        node: &str,
        call: &ServerCliCall,
        cli: &RegisteredCli,
        origin: &Origin,
    ) -> Result<Running, Refusal> {
        let relative = project_cwd(&call.project_cwd)
            .ok_or_else(|| (RefusalCode::ForbiddenPath, format!("{:?} is not a directory inside the project", call.project_cwd)))?;
        let root = self
            .files
            .open(call_id, node, &origin.project_root)
            .await
            .map_err(|message| (RefusalCode::NoProjectFiles, message))?;
        launch(cli, call.args.clone(), &root.join(relative), call.pty.map(pty_size))
    }
}

/// [`ServerClis`] as the process hook of one computer's work client.
struct ServerCliHook {
    clis: Arc<ServerClis>,
    computer: String,
}

impl ProcessHook for ServerCliHook {
    fn offer(&self, work: &ProcessWork<'_>) -> Option<wire::ServerClis> {
        let offered = self
            .clis
            .origin_of(&self.computer, work)
            .and_then(|origin| match origin {
                Some(origin) => self.clis.offer(&self.computer, work.work_id, origin),
                None => Ok(None),
            });
        match offered {
            Ok(offered) => offered,
            Err(error) => {
                tracing::warn!(computer = %self.computer, "the server CLIs were not offered: {error:#}");
                None
            }
        }
    }

    fn ended(&self, work_id: &[u8]) {
        self.clis.origins.forget(&self.computer, work_id);
    }
}

/// The node's answer to a terminal ask: the next input frame must be the answer; anything else,
/// the end of the stream included, is no.
async fn terminal_answer<R>(kind: &wire::work::Kind, reader: &mut R, frames_in: &mut FrameReader) -> bool
where
    R: AsyncRead + Unpin + Send,
{
    match frames_in.read::<_, Input>(reader).await {
        Ok(Some(frame)) => matches!(
            wire::input_for(kind, &frame),
            Ok(input::Kind::ServerCliAnswer(wire::ServerCliAnswer { allow: true }))
        ),
        _ => false,
    }
}

/// `project_cwd` as a path of plain names below the project root; `None` when it climbs out or
/// is absolute.
fn project_cwd(relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    path.components().all(|c| matches!(c, Component::Normal(_))).then(|| path.to_path_buf())
}

fn pty_size(size: wire::PtySize) -> PtySize {
    PtySize { rows: size.rows.clamp(1, u16::MAX as u32) as u16, cols: size.cols.clamp(1, u16::MAX as u32) as u16 }
}

/// Start the registered CLI's server binary with the caller's arguments, under a PTY on every OS
/// the server runs on (`portable-pty`: ConPTY on Windows) when the caller has a terminal.
fn launch(cli: &RegisteredCli, args: Vec<String>, cwd: &Path, pty: Option<PtySize>) -> Result<Running, (RefusalCode, String)> {
    let bin = Path::new(cli.server_path.as_deref().unwrap_or(&cli.command));
    let bin = crate::agents::resolve_executable(bin)
        .ok_or_else(|| (RefusalCode::NotFound, format!("{} is not installed on the server", cli.command)))?;
    let bin = std::path::absolute(&bin)
        .ok()
        .and_then(|bin| bin.into_os_string().into_string().ok())
        .ok_or_else(|| (RefusalCode::Internal, format!("the server path of {} is not UTF-8", cli.command)))?;
    let spec = CommandSpec {
        program: Program::Argv(std::iter::once(bin).chain(args).collect()),
        cwd: cwd.to_owned(),
        env_clear: false,
        env: Default::default(),
    };
    let started = match pty {
        Some(size) => exec::spawn_pty(&spec, cwd, size),
        None => exec::spawn_pipes(&spec, cwd, true),
    };
    started.map_err(|error| (RefusalCode::Internal, format!("{} could not start on the server: {error}", cli.command)))
}

/// Kills the process group when the relay ends before the process did.
struct Foreground(Option<u32>);

impl Drop for Foreground {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            exec::kill_group(pid, exec::SIGKILL);
        }
    }
}

fn event(kind: exec_event::Kind) -> Output {
    Output { kind: Some(output::Kind::Exec(WireEvent { kind: Some(kind) })) }
}

/// What the input task passes on: a frame, the node finishing its half (`None`), or a stream
/// that failed (`Err`).
type InputFrame = Result<Option<Input>, ()>;

/// Aborts the input task when the relay ends.
struct InputTask(tokio::task::JoinHandle<()>, tokio::sync::mpsc::Receiver<InputFrame>);

impl Drop for InputTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Read the node's input frames on a task of their own, because reading a frame is not
/// cancel-safe and the relay waits on input and output at once.
fn read_inputs<R>(mut frames: FrameReader, mut reader: R) -> InputTask
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let task = tokio::spawn(async move {
        loop {
            let frame = frames.read::<_, Input>(&mut reader).await.map_err(|_| ());
            let last = !matches!(frame, Ok(Some(_)));
            if tx.send(frame).await.is_err() || last {
                return;
            }
        }
    });
    InputTask(task, rx)
}

/// Relay one running call: the node's input to the process, the process's events to the node.
/// Ends after the exit or error event, or when the node hangs up or cancels (the process group
/// is killed then).
async fn relay<W>(
    kind: &wire::work::Kind,
    mut running: Running,
    mut inputs: InputTask,
    frames_out: &mut FrameWriter,
    writer: &mut W,
) where
    W: AsyncWrite + Unpin + Send,
{
    let mut group = Foreground(Some(running.pid));
    if frames_out.write(writer, &event(exec_event::Kind::Started(running.pid))).await.is_err() {
        return;
    }
    let mut offset = 0u64;
    let mut input_open = true;
    loop {
        tokio::select! {
            frame = inputs.1.recv(), if input_open => match frame {
                Some(Ok(Some(frame))) => {
                    let input = match wire::input_for(kind, &frame) {
                        Ok(input) => input.clone(),
                        Err(refusal) => {
                            let _ = frames_out.write(writer, &refusal).await;
                            return;
                        }
                    };
                    let input = match input {
                        input::Kind::Exec(wire::ExecInput { kind: Some(input) }) => input,
                        input::Kind::Cancel(_) => return,
                        // A late answer to a terminal ask, or an exec input of a kind this
                        // schema lacks: nothing to do.
                        _ => continue,
                    };
                    let applied = match input {
                        exec_input::Kind::Stdin(data) => running.control.write_stdin(data).await,
                        exec_input::Kind::CloseStdin(_) => {
                            running.control.close_stdin();
                            Ok(())
                        }
                        exec_input::Kind::Resize(size) => running.control.resize(pty_size(size)),
                        exec_input::Kind::Kill(signal) => {
                            exec::kill_group(running.pid, if signal == 0 { exec::SIGTERM } else { signal });
                            Ok(())
                        }
                    };
                    if let Err(error) = applied {
                        tracing::debug!("server CLI input not applied: {error}");
                    }
                }
                // The node finished its half: no more input, the call keeps running.
                Some(Ok(None)) => input_open = false,
                // The stream is gone: the call ends with it.
                Some(Err(())) | None => return,
            },
            next = running.events.recv() => {
                let Some(next) = next else { return };
                let (frames, last) = match next {
                    ExecEvent::Started { .. } => continue,
                    ExecEvent::Stdout { data } => (output_frames(&mut offset, &data, exec_event::Kind::Stdout), false),
                    ExecEvent::Stderr { data } => (output_frames(&mut offset, &data, exec_event::Kind::Stderr), false),
                    ExecEvent::Exit { code, signal } => {
                        group.0 = None;
                        (vec![event(exec_event::Kind::Exit(ExitStatus { code, signal }))], true)
                    }
                    ExecEvent::Error { message } => (vec![event(exec_event::Kind::Error(message))], true),
                };
                for frame in frames {
                    if frames_out.write(writer, &frame).await.is_err() {
                        return;
                    }
                }
                if last {
                    return;
                }
            }
        }
    }
}

/// Output cut into frames of at most one chunk each (`FR-X9a`), with the offset of each chunk
/// in the call's output, stdout and stderr counted together.
fn output_frames(offset: &mut u64, data: &[u8], wrap: fn(ExecOutput) -> exec_event::Kind) -> Vec<Output> {
    wire::chunks(data)
        .map(|chunk| {
            let frame = event(wrap(ExecOutput { offset: *offset, data: chunk.to_vec() }));
            *offset += chunk.len() as u64;
            frame
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests;
