//! Run a CLI registered in the Tools section on the server, for a call made in a node terminal
//! (SPEC `FR-X8`).
//!
//! A registered CLI is installed and logged in once, on the server. The node puts a shim for
//! each registered name in front of the PATH of the terminals and commands the server sends it
//! (`ExecStart.server_clis`, `TermCreate.server_clis`); calling one opens a `server_cli` stream
//! on the node's work connection (`docs/design/NODE-WORK.md`, "Calls from the node"). This
//! module serves that stream: it finds the session the call belongs to from the server's own
//! record of the work that started the calling process ([`CallOrigins`]), applies the session's
//! Tools access (`FR-S14`: deny refuses, ask waits for the person, allow runs), starts the
//! server's binary (under a PTY when the caller has a terminal) and relays input, output, resize
//! and the exit status until the process ends or the node hangs up.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ember_network::work::{
    self as wire, exec_event, exec_input, input, output, ExecEvent as WireEvent, ExecOutput, ExitStatus,
    FrameReader, FrameWriter, Input, Output, RefusalCode, ServerCliCall, Work,
};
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
}

/// The work the server sent each node with `server_clis`, by node and work id, so a call names
/// its origin by work id and the server looks the session up itself (`FR-X8`).
#[derive(Default)]
pub struct CallOrigins {
    sent: Mutex<HashMap<(String, Vec<u8>), Origin>>,
}

impl CallOrigins {
    /// Record work sent to `node` with a non-empty `server_clis` list.
    pub fn record(&self, node: &str, work_id: &[u8], origin: Origin) {
        self.sent.lock().unwrap().insert((node.to_string(), work_id.to_vec()), origin);
    }

    /// Forget work that ended (the exec exited, the terminal was closed).
    pub fn forget(&self, node: &str, work_id: &[u8]) {
        self.sent.lock().unwrap().remove(&(node.to_string(), work_id.to_vec()));
    }

    fn get(&self, node: &str, work_id: &[u8]) -> Option<Origin> {
        self.sent.lock().unwrap().get(&(node.to_string(), work_id.to_vec())).cloned()
    }
}

/// Asks the person in a session to approve one use of a tool (`FR-S14` ask).
#[async_trait::async_trait]
pub trait Approvals: Send + Sync {
    async fn ask(&self, session: &str, tool: &str, input: serde_json::Value) -> anyhow::Result<ApprovalDecision>;
}

#[async_trait::async_trait]
impl Approvals for crate::session::Sessions {
    async fn ask(&self, session: &str, tool: &str, input: serde_json::Value) -> anyhow::Result<ApprovalDecision> {
        self.ask_server_approval(session, tool, input).await
    }
}

/// What a call may do, from the registry and the Tools access of its origin.
enum Decision {
    Run(RegisteredCli),
    Ask { cli: RegisteredCli, session: String },
    Refuse(RefusalCode, String),
}

/// Serves `server_cli` calls from nodes.
pub struct ServerClis {
    store: Arc<Store>,
    origins: Arc<CallOrigins>,
    approvals: Arc<dyn Approvals>,
    /// The parent of each session's working directory for server CLIs.
    workdir: PathBuf,
}

impl ServerClis {
    /// `workdir` is a server directory (under the data directory) that holds one working
    /// directory per session for the CLIs it calls.
    pub fn new(store: Arc<Store>, origins: Arc<CallOrigins>, approvals: Arc<dyn Approvals>, workdir: PathBuf) -> Self {
        Self { store, origins, approvals, workdir }
    }

    pub fn origins(&self) -> &Arc<CallOrigins> {
        &self.origins
    }

    /// The registered command names, for `ExecStart.server_clis` and `TermCreate.server_clis`.
    pub fn commands(&self) -> anyhow::Result<Vec<String>> {
        Ok(list_clis(&self.store)?.into_iter().map(|cli| cli.command).collect())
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
            (AccessMode::Ask, Some(session)) => Decision::Ask { cli, session: session.clone() },
            (AccessMode::Ask, None) => Decision::Refuse(
                RefusalCode::AccessDenied,
                format!("{command} asks for approval on each use, and this terminal belongs to no session to ask in"),
            ),
            (AccessMode::Deny, _) => Decision::Refuse(
                RefusalCode::AccessDenied,
                format!("Tools access denies {command} for this project, agent or session"),
            ),
        })
    }

    /// Serve one `server_cli` stream that `node` opened. The first frame is the plain `Work`;
    /// the frames after it are in the encoding it names. Returns when the call has ended; the
    /// server-side process never outlives the stream.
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
        let codec = wire::compression(&work, &kind)
            .and_then(|c| match (FrameReader::new(c), FrameWriter::new(c)) {
                (Ok(r), Ok(w)) => Ok((r, w)),
                _ => Err(wire::refused(RefusalCode::Internal, "the frame codec could not start")),
            });
        let (frames_in, mut frames_out) = match codec {
            Ok(codec) => codec,
            Err(refusal) => {
                let _ = wire::write_frame(&mut writer, &refusal).await;
                return;
            }
        };
        let running = match self.start(node, call).await {
            Ok(running) => running,
            Err((code, message)) => {
                tracing::info!(node, command = %call.command, ?code, "server CLI call refused: {message}");
                let _ = frames_out.write(&mut writer, &wire::refused(code, message)).await;
                return;
            }
        };
        tracing::info!(node, command = %call.command, node_cwd = %call.node_cwd, "server CLI call started");
        let inputs = read_inputs(frames_in, reader);
        relay(&kind, running, inputs, &mut frames_out, &mut writer).await;
    }

    /// Check the call and start the server's binary for it.
    async fn start(&self, node: &str, call: &ServerCliCall) -> Result<Running, (RefusalCode, String)> {
        let internal = |error: anyhow::Error| (RefusalCode::Internal, error.to_string());
        let origin = self.origins.get(node, &call.origin).ok_or_else(|| {
            (RefusalCode::UnknownOrigin, "the call names work the server did not send to this node".to_string())
        })?;
        let cli = match self.decide(&call.command, &origin).map_err(internal)? {
            Decision::Run(cli) => cli,
            Decision::Refuse(code, message) => return Err((code, message)),
            Decision::Ask { cli, session } => {
                let input = serde_json::json!({
                    "command": call.command,
                    "args": call.args,
                    "runs_on": "server",
                    "node_cwd": call.node_cwd,
                });
                match self.approvals.ask(&session, &cli.command, input).await.map_err(internal)? {
                    // Ask means each use waits for a fresh approval: allow-always is this one use.
                    ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => cli,
                    ApprovalDecision::Deny => {
                        return Err((RefusalCode::AccessDenied, format!("{} was denied in the session", call.command)))
                    }
                }
            }
        };
        let cwd = self.session_dir(&origin).map_err(internal)?;
        launch(&cli, call.args.clone(), &cwd, call.pty.map(pty_size))
    }

    /// The server working directory of a session's CLI calls (`FR-X8`, provisional: the
    /// server-side process does not see the node's files).
    fn session_dir(&self, origin: &Origin) -> anyhow::Result<PathBuf> {
        let name = origin.session.as_deref().or(origin.project.as_deref()).unwrap_or("no-session");
        let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let dir = self.workdir.join(safe);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }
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
                    let input::Kind::Exec(wire::ExecInput { kind: Some(input) }) = input else {
                        // Cancel, or an exec input of a kind this schema lacks: the call ends.
                        return;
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
