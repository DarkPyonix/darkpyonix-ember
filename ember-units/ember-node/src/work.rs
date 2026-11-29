//! The node's work receiver (SPEC `FR-X9a`, `FR-X9b`).
//!
//! The server opens one transport stream per unit of work on service [`ember_network::work::SERVICE`].
//! The first frame names the work. The node checks it, carries it out with the same code the
//! HTTP routes use, and answers with `Output` frames. Exec and terminals are the first kinds;
//! the rest of the node still answers over HTTP until its callers move (`docs/design/NODE-WORK.md`).
//!
//! Only peers the gate admits reach this: the server this node is enrolled to (`FR-N3`).
//!
//! The `Work` frame is always plain protobuf. It names the encoding of every frame after it on
//! the stream (`FR-X9f`): one [`wire::FrameWriter`] carries every `Output` and one
//! [`wire::FrameReader`] every `Input` of that stream.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;

use ember_network::transport::{PeerGate, Transport};
use ember_network::work as wire;
use ember_network::work::{input, output, work, RefusalCode};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::api::Node;
use crate::exec::{self, kill_group};
use crate::policy::PolicyError;
use crate::proto;

/// Starts listening on [`ember_network::work::SERVICE`] now and returns the future that takes work from
/// peers `gate` admits, until it is dropped or the transport closes. `transport` is unused
/// beyond the listen.
pub fn serve(
    transport: &Transport,
    node: Node,
    gate: PeerGate,
) -> io::Result<impl Future<Output = ()> + Send + 'static> {
    let mut listener = transport.listen(wire::SERVICE).map_err(io::Error::other)?;
    // The gate is attached to the transport once, by `transport::serve`, which still serves the
    // HTTP routes beside this; it moves here with the last of them.
    Ok(async move {
        while let Some(conn) = listener.accept().await {
            // A peer that is not on the allow-list is closed here, before any frame is read.
            let Some(conn) = gate.admit(conn) else { continue };
            let node = node.clone();
            tokio::spawn(async move {
                while let Ok(stream) = conn.accept_bi().await {
                    tokio::spawn(handle(node.clone(), stream));
                }
            });
        }
    })
}

/// Carries out the one unit of work `stream` holds, then finishes the stream.
pub async fn handle<S>(node: Node, stream: S)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let first = match wire::read_frame::<_, wire::Work>(&mut reader).await {
        Ok(Some(first)) => first,
        Ok(None) => return,
        Err(error) => return refuse_plain(writer, &error.refusal()).await,
    };
    let kind = match wire::work_kind(&first) {
        Ok(kind) => kind.clone(),
        Err(refusal) => return refuse_plain(writer, &refusal).await,
    };
    // Until the encoding is known to be one this node speaks, answers go plain.
    let compression = match wire::compression(&first, &kind) {
        Ok(compression) => compression,
        Err(refusal) => return refuse_plain(writer, &refusal).await,
    };
    let (frames, input_frames) = match (wire::FrameWriter::new(compression), wire::FrameReader::new(compression)) {
        (Ok(frames), Ok(input_frames)) => (frames, input_frames),
        (Err(error), _) | (_, Err(error)) => {
            return refuse_plain(writer, &wire::refused(RefusalCode::Internal, error.to_string())).await
        }
    };
    let mut out = Out { writer, frames };
    match kind {
        work::Kind::Exec(start) => {
            let (mut inputs, reading) = read_inputs(reader, input_frames);
            exec_work(&node, start, &mut inputs, &mut out).await;
            reading.abort();
        }
        work::Kind::TermAttach(attach) => {
            let (mut inputs, reading) = read_inputs(reader, input_frames);
            attach_work(&node, attach, &mut inputs, &mut out).await;
            reading.abort();
        }
        unary => {
            let answer = unary_work(&node, unary).await;
            let _ = out.send(&answer).await;
        }
    }
    let _ = out.writer.shutdown().await;
}

/// Answers a stream whose `Work` frame was not taken, in plain protobuf, and finishes it.
async fn refuse_plain<W: AsyncWrite + Unpin>(mut writer: W, refusal: &wire::Output) {
    let _ = wire::write_frame(&mut writer, refusal).await;
    let _ = writer.flush().await;
    let _ = writer.shutdown().await;
}

/// The node's half of a stream: every `Output` after the `Work` frame, in the stream's encoding.
struct Out<W> {
    writer: W,
    frames: wire::FrameWriter,
}

impl<W: AsyncWrite + Unpin> Out<W> {
    async fn send(&mut self, output: &wire::Output) -> Result<(), wire::FrameError> {
        self.frames.write(&mut self.writer, output).await?;
        self.writer.flush().await?;
        Ok(())
    }
}

/// The server's inputs on a streaming kind, read by a task of their own so that a frame is never
/// cut in half when an event is sent first. The channel ends when the server finishes or drops
/// its half; a frame that does not read is the last item.
type Inputs = mpsc::Receiver<Result<wire::Input, wire::FrameError>>;

fn read_inputs<R>(mut reader: R, mut frames: wire::FrameReader) -> (Inputs, tokio::task::JoinHandle<()>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let (sender, inputs) = mpsc::channel(16);
    let reading = tokio::spawn(async move {
        loop {
            match frames.read::<_, wire::Input>(&mut reader).await {
                Ok(Some(input)) => {
                    if sender.send(Ok(input)).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(error) => {
                    let _ = sender.send(Err(error)).await;
                    return;
                }
            }
        }
    });
    (inputs, reading)
}

fn out(kind: output::Kind) -> wire::Output {
    wire::Output { kind: Some(kind) }
}

fn policy_refusal(error: &PolicyError) -> wire::Output {
    let code = match error {
        PolicyError::NotAbsolute(_) => RefusalCode::BadRequest,
        PolicyError::Outside(_) => RefusalCode::ForbiddenPath,
        PolicyError::Io(_, io) if io.kind() == io::ErrorKind::NotFound => RefusalCode::NotFound,
        PolicyError::Io(..) => RefusalCode::BadRequest,
    };
    wire::refused(code, error.to_string())
}

fn no_term(id: &str) -> wire::Output {
    wire::refused(RefusalCode::NotFound, format!("no terminal session {id}"))
}

/// The kinds that get one answer.
async fn unary_work(node: &Node, kind: work::Kind) -> wire::Output {
    match kind {
        work::Kind::Describe(_) => out(output::Kind::Description(wire::NodeDescription {
            versions: vec![wire::VERSION.into()],
            kinds: vec![wire::NodeKind::CommonAgent as i32],
            node_version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            encodings: wire::ENCODINGS.iter().map(|encoding| *encoding as i32).collect(),
        })),
        work::Kind::TermCreate(create) => {
            let request = term_create_request(create);
            let cwd = match node.policy().resolve_existing(&request.cwd) {
                Ok(cwd) => cwd,
                Err(error) => return policy_refusal(&error),
            };
            let terms = node.terms().clone();
            // Spawning forks and may start a keeper: keep it off the async workers.
            match tokio::task::spawn_blocking(move || terms.create(&request, cwd)).await {
                Ok(Ok(created)) => out(output::Kind::TermCreated(wire::TermCreated {
                    created: created.created,
                    term: Some(term_info(&created.term)),
                })),
                Ok(Err(error)) => match error.downcast_ref::<crate::term::TermLimit>() {
                    Some(_) => wire::refused(RefusalCode::Conflict, format!("{error:#}")),
                    None => wire::refused(RefusalCode::BadRequest, format!("{error:#}")),
                },
                Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
            }
        }
        work::Kind::TermList(list) => {
            let query = proto::TermListQuery {
                project: list.project,
                origin: list.origin.and_then(term_origin),
                running: list.running,
            };
            out(output::Kind::TermList(wire::TermInfoList {
                terms: node.terms().list(&query).iter().map(term_info).collect(),
            }))
        }
        work::Kind::TermGet(get) => match node.terms().get(&get.id) {
            Some(session) => out(output::Kind::Term(term_info(&session.info()))),
            None => no_term(&get.id),
        },
        work::Kind::TermSnapshot(get) => match node.terms().get(&get.id) {
            Some(session) => match session.snapshot() {
                Some(snapshot) => out(output::Kind::TermSnapshot(term_snapshot(&snapshot))),
                None => wire::refused(
                    RefusalCode::Conflict,
                    "this session has no screen (lost, or finished before the node restarted)",
                ),
            },
            None => no_term(&get.id),
        },
        work::Kind::TermControl(control) => match node.terms().get(&control.id) {
            Some(session) => match session.control(control.client, control.take) {
                Ok(()) => out(output::Kind::Done(wire::Done {})),
                Err(message) => wire::refused(RefusalCode::Conflict, message),
            },
            None => no_term(&control.id),
        },
        work::Kind::TermKill(kill) => {
            if node.terms().kill(&kill.id, signal(kill.signal)) {
                out(output::Kind::Done(wire::Done {}))
            } else {
                no_term(&kill.id)
            }
        }
        work::Kind::Exec(_) | work::Kind::TermAttach(_) => unreachable!("streaming kinds are handled apart"),
    }
}

/// Runs a command and streams it, as `GET /exec` does. A server that drops the stream kills the
/// command: a foreground command does not outlive the one that started it.
async fn exec_work<W>(node: &Node, start: wire::ExecStart, inputs: &mut Inputs, writer: &mut Out<W>)
where
    W: AsyncWrite + Unpin,
{
    let request = exec_request(start);
    let started = node
        .policy()
        .resolve_existing(&request.command.cwd)
        .map_err(|e| anyhow::anyhow!("cwd: {e}"))
        .and_then(|cwd| match request.pty {
            Some(size) => exec::spawn_pty(&request.command, &cwd, size),
            None => exec::spawn_pipes(&request.command, &cwd, true),
        });
    let mut running = match started {
        Ok(running) => running,
        Err(error) => {
            let _ = writer.send(&exec_event(proto::ExecEvent::Error { message: format!("{error:#}") })).await;
            return;
        }
    };
    let pid = running.pid;
    if writer.send(&exec_event(proto::ExecEvent::Started { pid })).await.is_err() {
        kill_group(pid, exec::SIGKILL);
        return;
    }
    let stream_kind = work::Kind::Exec(wire::ExecStart::default());
    let mut finished = false;
    loop {
        tokio::select! {
            event = running.events.recv() => {
                let Some(event) = event else { finished = true; break };
                let last = matches!(event, proto::ExecEvent::Exit { .. } | proto::ExecEvent::Error { .. });
                if !send_exec_event(writer, event).await {
                    break;
                }
                if last {
                    finished = true;
                    break;
                }
            }
            frame = inputs.recv() => {
                let input = match frame {
                    Some(Ok(input)) => input,
                    // The server finished or dropped its half: it is gone.
                    None => break,
                    Some(Err(error)) => {
                        let _ = writer.send(&error.refusal()).await;
                        break;
                    }
                };
                let kind = match wire::input_for(&stream_kind, &input) {
                    Ok(input::Kind::Exec(input)) => input.kind,
                    // An explicit cancel: the command is killed below.
                    Ok(input::Kind::Cancel(_)) => break,
                    Ok(_) => None,
                    Err(refusal) => {
                        let _ = writer.send(&refusal).await;
                        break;
                    }
                };
                let result = match kind {
                    Some(wire::exec_input::Kind::Stdin(data)) => running.control.write_stdin(data).await,
                    Some(wire::exec_input::Kind::CloseStdin(_)) => { running.control.close_stdin(); Ok(()) }
                    Some(wire::exec_input::Kind::Resize(size)) => running.control.resize(pty_size(size)),
                    Some(wire::exec_input::Kind::Kill(sig)) => { kill_group(pid, signal(sig).unwrap_or(exec::SIGTERM)); Ok(()) }
                    None => Ok(()),
                };
                if let Err(error) = result {
                    tracing::debug!(pid, "exec input: {error:#}");
                }
            }
        }
    }
    if !finished {
        tracing::debug!(pid, "exec stream closed; killing process group");
        kill_group(pid, exec::SIGKILL);
    }
}

/// Sends one exec event, its output cut into chunks of [`ember_network::work::MAX_CHUNK`].
async fn send_exec_event<W: AsyncWrite + Unpin>(writer: &mut Out<W>, event: proto::ExecEvent) -> bool {
    match event {
        proto::ExecEvent::Stdout { data } => {
            for chunk in wire::chunks(&data) {
                if writer.send(&exec_event(proto::ExecEvent::Stdout { data: chunk.to_vec() })).await.is_err() {
                    return false;
                }
            }
            true
        }
        proto::ExecEvent::Stderr { data } => {
            for chunk in wire::chunks(&data) {
                if writer.send(&exec_event(proto::ExecEvent::Stderr { data: chunk.to_vec() })).await.is_err() {
                    return false;
                }
            }
            true
        }
        other => writer.send(&exec_event(other)).await.is_ok(),
    }
}

/// Attaches to a terminal session and streams it, as `GET /terms/{id}/attach` does. A server
/// that drops the stream detaches; the session keeps running.
async fn attach_work<W>(node: &Node, attach: wire::TermAttach, inputs: &mut Inputs, writer: &mut Out<W>)
where
    W: AsyncWrite + Unpin,
{
    let id = attach.id.clone();
    let Some(session) = node.terms().get(&id) else {
        let _ = writer.send(&term_event(proto::TermEvent::Error { message: format!("no terminal session {id}") })).await;
        return;
    };
    let (client, mut events) = match session.attach(term_hello(attach)) {
        Ok(attached) => attached,
        Err(message) => {
            let _ = writer.send(&term_event(proto::TermEvent::Error { message })).await;
            return;
        }
    };
    let stream_kind = work::Kind::TermAttach(wire::TermAttach::default());
    let mut saw_last = false;
    let mut dropped = false;
    loop {
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else { dropped = true; break };
                let last = matches!(event, proto::TermEvent::Exit { .. } | proto::TermEvent::Error { .. });
                if !send_term_event(writer, event).await {
                    break;
                }
                if last {
                    saw_last = true;
                    break;
                }
            }
            frame = inputs.recv() => {
                let input = match frame {
                    Some(Ok(input)) => input,
                    None => break,
                    Some(Err(error)) => {
                        let _ = writer.send(&error.refusal()).await;
                        break;
                    }
                };
                let kind = match wire::input_for(&stream_kind, &input) {
                    Ok(input::Kind::Term(input)) => input.kind,
                    // Cancelling an attach detaches; the session keeps running.
                    Ok(input::Kind::Cancel(_)) => break,
                    Ok(_) => None,
                    Err(refusal) => {
                        let _ = writer.send(&refusal).await;
                        break;
                    }
                };
                match kind {
                    Some(wire::term_input::Kind::Input(data)) => session.input(client, data),
                    Some(wire::term_input::Kind::Resize(size)) => session.resize(client, pty_size(size)),
                    Some(wire::term_input::Kind::TakeControl(_)) => {
                        if let Err(error) = session.control(client, true) {
                            tracing::debug!(term = %id, client, "take control: {error}");
                        }
                    }
                    Some(wire::term_input::Kind::ReleaseControl(_)) => {
                        let _ = session.control(client, false);
                    }
                    Some(wire::term_input::Kind::Kill(sig)) => session.kill(signal(sig)),
                    Some(wire::term_input::Kind::Detach(_)) => break,
                    None => {}
                }
            }
        }
    }
    // Detach only: the session and its process belong to the node, not to this stream.
    session.detach(client);
    if !saw_last && dropped && session.is_running() {
        let message = "dropped: this client fell behind; re-attach for a fresh snapshot".to_string();
        let _ = writer.send(&term_event(proto::TermEvent::Error { message })).await;
    }
}

/// Sends one terminal event, its output cut into chunks of [`ember_network::work::MAX_CHUNK`].
async fn send_term_event<W: AsyncWrite + Unpin>(writer: &mut Out<W>, event: proto::TermEvent) -> bool {
    match event {
        proto::TermEvent::Output { data } => {
            for chunk in wire::chunks(&data) {
                if writer.send(&term_event(proto::TermEvent::Output { data: chunk.to_vec() })).await.is_err() {
                    return false;
                }
            }
            true
        }
        other => writer.send(&term_event(other)).await.is_ok(),
    }
}

// ---------------------------------------------------------------------------------------------
// Between the wire messages and the node's own types

/// A signal number from the wire, where 0 is the kind's default.
fn signal(value: i32) -> Option<i32> {
    (value != 0).then_some(value)
}

fn pty_size(size: wire::PtySize) -> proto::PtySize {
    let clamp = |value: u32| u16::try_from(value).unwrap_or(u16::MAX);
    proto::PtySize { rows: clamp(size.rows), cols: clamp(size.cols) }
}

fn wire_size(size: proto::PtySize) -> wire::PtySize {
    wire::PtySize { rows: size.rows.into(), cols: size.cols.into() }
}

fn env(map: std::collections::HashMap<String, String>) -> BTreeMap<String, String> {
    map.into_iter().collect()
}

fn program(argv: Option<wire::Argv>, shell: Option<String>) -> Option<proto::Program> {
    match (argv, shell) {
        (Some(argv), _) => Some(proto::Program::Argv(argv.args)),
        (None, Some(shell)) => Some(proto::Program::Shell(shell)),
        (None, None) => None,
    }
}

fn exec_request(start: wire::ExecStart) -> proto::ExecRequest {
    let (argv, shell) = match start.program {
        Some(wire::exec_start::Program::Argv(argv)) => (Some(argv), None),
        Some(wire::exec_start::Program::Shell(shell)) => (None, Some(shell)),
        None => (None, None),
    };
    proto::ExecRequest {
        command: proto::CommandSpec {
            // An exec with no program runs nothing: an empty argv fails to spawn with a message.
            program: program(argv, shell).unwrap_or(proto::Program::Argv(Vec::new())),
            cwd: PathBuf::from(start.cwd),
            env: env(start.env),
            env_clear: start.env_clear,
        },
        pty: start.pty.map(pty_size),
    }
}

fn term_origin(value: i32) -> Option<proto::TermOrigin> {
    match wire::TermOrigin::try_from(value).ok()? {
        wire::TermOrigin::IdeVscode => Some(proto::TermOrigin::IdeVscode),
        wire::TermOrigin::IdeEmber => Some(proto::TermOrigin::IdeEmber),
        wire::TermOrigin::Agent => Some(proto::TermOrigin::Agent),
        wire::TermOrigin::User => Some(proto::TermOrigin::User),
        wire::TermOrigin::Unspecified => None,
    }
}

fn wire_origin(origin: proto::TermOrigin) -> i32 {
    (match origin {
        proto::TermOrigin::IdeVscode => wire::TermOrigin::IdeVscode,
        proto::TermOrigin::IdeEmber => wire::TermOrigin::IdeEmber,
        proto::TermOrigin::Agent => wire::TermOrigin::Agent,
        proto::TermOrigin::User => wire::TermOrigin::User,
    }) as i32
}

fn term_create_request(create: wire::TermCreate) -> proto::TermCreateRequest {
    let (argv, shell) = match create.program {
        Some(wire::term_create::Program::Argv(argv)) => (Some(argv), None),
        Some(wire::term_create::Program::Shell(shell)) => (None, Some(shell)),
        None => (None, None),
    };
    proto::TermCreateRequest {
        program: program(argv, shell),
        cwd: PathBuf::from(create.cwd),
        env: env(create.env),
        env_clear: create.env_clear,
        size: create.size.map(pty_size),
        // A create that names no origin was started by hand.
        origin: term_origin(create.origin).unwrap_or(proto::TermOrigin::User),
        project: create.project,
        title: create.title,
        key: create.key,
        tags: env(create.tags),
    }
}

fn term_hello(attach: wire::TermAttach) -> proto::TermHello {
    proto::TermHello {
        device: attach.device,
        kind: attach.kind,
        pid: attach.pid,
        size: attach.size.map(pty_size),
        active: attach.active,
        read_only: attach.read_only,
        snapshot: attach.snapshot.unwrap_or(true),
    }
}

fn exit_status(code: Option<i32>, signal: Option<i32>) -> wire::ExitStatus {
    wire::ExitStatus { code, signal }
}

fn term_client(client: &proto::TermClient) -> wire::TermClient {
    wire::TermClient {
        client: client.client,
        device: client.device.clone(),
        kind: client.kind.clone(),
        pid: client.pid,
        read_only: client.read_only,
        size: client.size.map(wire_size),
        attached_ms: client.attached_ms,
    }
}

fn term_info(info: &proto::TermInfo) -> wire::TermInfo {
    wire::TermInfo {
        id: info.id.clone(),
        key: info.key.clone(),
        title: info.title.clone(),
        origin: wire_origin(info.origin),
        project: info.project.clone(),
        argv: info.argv.clone(),
        cwd: info.cwd.to_string_lossy().into_owned(),
        pid: info.pid,
        state: (match info.state {
            proto::TermState::Running => wire::TermState::Running,
            proto::TermState::Exited => wire::TermState::Exited,
            proto::TermState::Lost => wire::TermState::Lost,
        }) as i32,
        exit: (info.exit_code.is_some() || info.signal.is_some()).then(|| exit_status(info.exit_code, info.signal)),
        size: Some(wire_size(info.size)),
        created_ms: info.created_ms,
        finished_ms: info.finished_ms,
        last_activity_ms: info.last_activity_ms,
        tags: info.tags.clone().into_iter().collect(),
        clients: info.clients.iter().map(term_client).collect(),
        controller: info.controller.as_ref().map(term_client),
        survives_node_restart: info.survives_node_restart,
        adopted: info.adopted,
        has_screen: info.has_screen,
    }
}

fn term_snapshot(snapshot: &proto::TermSnapshot) -> wire::TermSnapshot {
    wire::TermSnapshot { size: Some(wire_size(snapshot.size)), data: snapshot.data.clone(), text: snapshot.text.clone() }
}

fn exec_event(event: proto::ExecEvent) -> wire::Output {
    use wire::exec_event::Kind;
    let kind = match event {
        proto::ExecEvent::Started { pid } => Kind::Started(pid),
        proto::ExecEvent::Stdout { data } => Kind::Stdout(data),
        proto::ExecEvent::Stderr { data } => Kind::Stderr(data),
        proto::ExecEvent::Exit { code, signal } => Kind::Exit(exit_status(code, signal)),
        proto::ExecEvent::Error { message } => Kind::Error(message),
    };
    out(output::Kind::Exec(wire::ExecEvent { kind: Some(kind) }))
}

fn term_event(event: proto::TermEvent) -> wire::Output {
    use wire::term_event::Kind;
    let kind = match event {
        proto::TermEvent::Attached { client, term } => {
            Kind::Attached(wire::TermAttached { client, term: Some(term_info(&term)) })
        }
        proto::TermEvent::Snapshot { size, data } => {
            Kind::Snapshot(wire::TermSnapshot { size: Some(wire_size(size)), data, text: String::new() })
        }
        proto::TermEvent::Output { data } => Kind::Output(wire::TermOutput { offset: 0, data }),
        proto::TermEvent::Resized { size } => Kind::Resized(wire_size(size)),
        proto::TermEvent::Control { controller } => {
            Kind::Control(wire::TermControlChanged { controller: controller.as_ref().map(term_client) })
        }
        proto::TermEvent::Refused { reason, controller } => Kind::Refused(wire::TermInputRefused {
            reason: (match reason {
                proto::TermRefusal::Controlled => wire::TermRefusal::Controlled,
                proto::TermRefusal::ReadOnly => wire::TermRefusal::ReadOnly,
                proto::TermRefusal::NotRunning => wire::TermRefusal::NotRunning,
            }) as i32,
            controller: controller.as_ref().map(term_client),
        }),
        proto::TermEvent::Clients { clients } => {
            Kind::Clients(wire::TermClients { clients: clients.iter().map(term_client).collect() })
        }
        proto::TermEvent::Title { title } => Kind::Title(wire::TermTitle { title }),
        proto::TermEvent::Exit { code, signal } => Kind::Exit(exit_status(code, signal)),
        proto::TermEvent::Error { message } => Kind::Error(message),
    };
    out(output::Kind::TermEvent(wire::TermEvent { kind: Some(kind) }))
}
