//! The node's work receiver (SPEC `FR-X9a`, `FR-X9b`, `FR-X9j`).
//!
//! The server opens one transport stream per unit of work on service [`ember_network::work::SERVICE`].
//! The first frame names the work. The node checks it, carries it out, and answers with `Output`
//! frames. Exec, terminals, files, Git, file transfers to the receiver (`FR-X9d`),
//! listening-port queries, the node's description with its environment (`FR-X9n`), background
//! jobs, the node's event log (`FR-X9m`) and the computer's metrics (`FR-X7`) run on this service; the node has no HTTP route for
//! any of them (`docs/design/NODE-WORK.md`).
//!
//! Only peers the gate admits reach this: the server this node is enrolled to (`FR-N3`).
//!
//! The `Work` frame is always plain protobuf. It names the encoding of every frame after it on
//! the stream (`FR-X9f`): one [`wire::FrameWriter`] carries every `Output` and one
//! [`wire::FrameReader`] every `Input` of that stream.
//!
//! An `ExecStart` or `TermCreate` that names `server_clis` gets the node's shims for
//! those names in its process's environment ([`crate::server_cli::ServerCliShims::prepare`]),
//! whose calls go back on the connection the work came in on, and they are released when that
//! process ends.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ember_network::work as wire;
use ember_network::Network;
use ember_network::work::{input, output, work, RefusalCode};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::api::Node;
use crate::jobs::{NodeEventKind, Removal};
use crate::server_cli::{OpenCall, ServerCliShims};
use ember_platform::exec::{self, kill_group};
use ember_platform::types::{ListeningPort, PortOwner, PortOwnerKind, PortScope};
use crate::policy::PolicyError;

mod git;
mod files;
mod jobs;
mod ose;
mod sandbox;
mod transfers;

/// The node's own model of exec and terminals, which the work wire is converted from and to.
mod proto {
    pub use crate::term::model::*;
    pub use ember_platform::types::*;
}

/// How long work outlives its stream (SPEC `FR-X9c`).
#[derive(Clone, Copy, Debug)]
pub struct WorkTimes {
    /// A running exec whose stream was lost without `Cancel` is killed after this long with no
    /// stream attached.
    pub detach_grace: Duration,
    /// A finished unit of work is kept this long, so a `Work` sent again with its id gets the
    /// kept result instead of running again.
    pub keep_finished: Duration,
}

impl Default for WorkTimes {
    fn default() -> Self {
        Self { detach_grace: Duration::from_secs(600), keep_finished: Duration::from_secs(600) }
    }
}

/// Starts listening on [`ember_network::work::SERVICE`] now and returns the future that takes work
/// from the peers the network's gate admits, until it is dropped or the network closes.
pub fn serve(network: &Network, node: Node) -> io::Result<impl Future<Output = ()> + Send + 'static> {
    serve_with(network, node, WorkTimes::default())
}

/// As [`serve`], with the times work outlives its stream (tests shorten them).
pub fn serve_with(
    network: &Network,
    node: Node,
    times: WorkTimes,
) -> io::Result<impl Future<Output = ()> + Send + 'static> {
    let mut listener = network.listen(wire::SERVICE).map_err(io::Error::other)?;
    let works = Arc::new(Works::new(times));
    Ok(async move {
        while let Some(conn) = listener.accept().await {
            // The work of this connection calls the server back on it.
            let calls = Some(crate::server_cli::opener(conn.clone()));
            let handler: Arc<dyn wire::WorkHandler> = Arc::new(NodeWork { node: node.clone(), works: works.clone(), calls });
            tokio::spawn(async move {
                while let Ok(stream) = conn.accept_bi().await {
                    tokio::spawn(wire::serve_stream(handler.clone(), stream));
                }
            });
        }
    })
}

/// This node as a [`wire::WorkHandler`]: what a binary that composes the server and the node in
/// one process hands the server (SPEC `FR-D1` process structure), and what [`serve`] carries
/// over the network.
pub fn handler(node: Node) -> Arc<dyn wire::WorkHandler> {
    handler_with(node, WorkTimes::default())
}

/// As [`handler`], with the times work outlives its stream.
pub fn handler_with(node: Node, times: WorkTimes) -> Arc<dyn wire::WorkHandler> {
    Arc::new(NodeWork { node, works: Arc::new(Works::new(times)), calls: None })
}

/// As [`handler`], for the node composed into the server's process: the calls of its shims go
/// to the server through `calls`.
pub fn handler_calling(node: Node, calls: OpenCall) -> Arc<dyn wire::WorkHandler> {
    Arc::new(NodeWork { node, works: Arc::new(Works::new(WorkTimes::default())), calls: Some(calls) })
}

struct NodeWork {
    node: Node,
    works: Arc<Works>,
    /// How the shims of this work reach the server that sent it; `None`: no shims.
    calls: Option<OpenCall>,
}

impl wire::WorkHandler for NodeWork {
    fn handle(&self, first: wire::Work, inputs: Inputs, out: Outputs) -> futures::future::BoxFuture<'static, ()> {
        Box::pin(handle(self.node.clone(), self.works.clone(), self.calls.clone(), first, inputs, out))
    }
}

type Inputs = wire::Inputs;
type Outputs = wire::Outputs;

/// Carries out one unit of work given as values.
async fn handle(node: Node, works: Arc<Works>, calls: Option<OpenCall>, first: wire::Work, mut inputs: Inputs, mut out: Outputs) {
    let kind = match wire::work_kind(&first) {
        Ok(kind) => kind.clone(),
        Err(refusal) => {
            let _ = out.send(&refusal).await;
            return;
        }
    };
    // File work under a sandbox stays in its scope (FR-X9l).
    let scope = match sandbox::scope(first.context.as_ref()) {
        Ok(scope) => scope,
        Err(refusal) => {
            let _ = out.send(&refusal).await;
            return;
        }
    };
    if let Some(refusal) = scope.as_ref().and_then(|scope| sandbox::check(scope, node.policy(), &kind)) {
        let _ = out.send(&refusal).await;
        return;
    }
    // A Work without an id is never matched with another.
    let id = first.context.as_ref().map(|context| context.work_id.clone()).filter(|id| !id.is_empty());
    match kind {
        work::Kind::Exec(start) => match works.exec(&node, calls.as_ref(), id.as_deref(), start) {
            Found::Exec(job) => {
                let resume = first.context.as_ref().and_then(|context| context.resume_offset);
                stream_exec(&job, works.times, id.is_some(), resume, &mut inputs, &mut out).await;
            }
            Found::Answer(answer) => {
                let _ = out.send(&answer).await;
            }
        },
        // An attach is never deduplicated: re-attaching resumes by output offset instead.
        work::Kind::TermAttach(attach) => attach_work(&node, attach, &mut inputs, &mut out).await,
        work::Kind::OseRelay(request) => ose::relay(&node, &request.launch_id, &mut inputs, &mut out).await,
        work::Kind::ManagerOpen(_) => ose::tunnel(&node, &mut inputs, &mut out).await,
        work::Kind::Egress(_) => {
            let policy = node.egress_policy().clone();
            if !policy.enabled {
                let _ = out.send(&wire::refused(RefusalCode::ForbiddenPath,
                    "egress is disabled on this node (EMBER_NODE_EGRESS)")).await;
            } else if out.send(&self::out(output::Kind::PipeReady(wire::PipeReady {}))).await.is_ok() {
                run_egress(policy, &mut inputs, &mut out).await;
            }
        }
        work::Kind::Git(start) => {
            let mut payload = Vec::new();
            let args = loop {
                match inputs.recv().await {
                    Some(Ok(wire::Input { kind: Some(input::Kind::Git(chunk)) })) => {
                        match wire::git::append_chunk(&mut payload, chunk, wire::git::MAX_REQUEST) {
                            Ok(false) => continue,
                            Ok(true) => break wire::git::decode_arguments(&payload).map_err(|e| e.to_string()),
                            Err(error) => break Err(error.to_string()),
                        }
                    }
                    Some(Ok(_)) | None => break Err("expected another Git request chunk".into()),
                    Some(Err(error)) => break Err(error.to_string()),
                }
            };

            let answer = match args {
                Ok(args) => once(&works, id, async {
                    let payload = wire::git::encode_reply(git::dispatch(&node, start, args).await);
                    if payload.len() > wire::git::MAX_REPLY {
                        wire::refused(RefusalCode::TooLarge, "Git reply exceeds the work limit")
                    } else {
                        // Cache the logical result as one value and frame it at the send boundary.
                        self::out(output::Kind::Git(wire::GitChunk { data: payload, last: true }))
                    }
                }).await,
                Err(error) => wire::refused(RefusalCode::BadFrame, error),
            };
            if let Some(output::Kind::Git(chunk)) = &answer.kind {
                for chunk in wire::git::payload_chunks(&chunk.data) {
                    if out.send(&self::out(output::Kind::Git(chunk))).await.is_err() {
                        break;
                    }
                }
            } else {
                let _ = out.send(&answer).await;
            }
        }
        // A watch is never deduplicated: it lives as long as its stream (FR-X9j).
        work::Kind::FsWatch(watch) => files::watch(&node, watch, &mut inputs, &mut out).await,
        // Nor is an event stream: it lives as long as its stream (FR-X9m).
        work::Kind::NodeEvents(request) => jobs::events(&node, request, &mut inputs, &mut out).await,
        // A read is not kept by its work id: it is read again (FR-X9j).
        work::Kind::FsRead(read) => match files::read(&node, read).await {
            Ok((head, data)) => {
                let mut at = head.offset;
                if out.send(&self::out(output::Kind::FileRead(head))).await.is_ok() {
                    for chunk in wire::chunks(&data) {
                        let frame = self::out(output::Kind::FileChunk(wire::FileChunk { offset: at, data: chunk.to_vec() }));
                        if out.send(&frame).await.is_err() {
                            break;
                        }
                        at += chunk.len() as u64;
                    }
                }
            }
            Err(refusal) => {
                let _ = out.send(&refusal).await;
            }
        },
        // A write takes its bytes first, then runs once per work id like unary work.
        write @ (work::Kind::FsWrite(_) | work::Kind::FsPwrite(_)) => {
            let answer = match files::receive(&write, &mut inputs).await {
                Ok(data) => once(&works, id, files::write(&node, write, data)).await,
                Err(refusal) => *refusal,
            };
            let _ = out.send(&answer).await;
        }
        // A transfer write takes its bytes first, then runs once per work id (FR-X9d).
        work::Kind::TransferWrite(write) => {
            let answer = match files::receive(&work::Kind::TransferWrite(write.clone()), &mut inputs).await {
                Ok(data) => once(&works, id, transfers::write(&node, write, data)).await,
                Err(refusal) => *refusal,
            };
            let _ = out.send(&answer).await;
        }
        // A VSIX takes its bytes first, then is stored once per work id (FR-L31.14a (4)).
        work::Kind::OseVsixPut(put) => {
            let answer = match files::receive(&work::Kind::OseVsixPut(put.clone()), &mut inputs).await {
                Ok(data) => once(&works, id, ose::put_vsix(&node, put, data)).await,
                Err(refusal) => *refusal,
            };
            let _ = out.send(&answer).await;
        }
        // A terminal gets its process's shims, so it is told the connection's calls.
        work::Kind::TermCreate(create) => {
            let answer = once(&works, id.clone(), term_create(&node, calls.as_ref(), id.as_deref(), create)).await;
            let answer = match &scope {
                Some(scope) => sandbox::filter(scope, answer),
                None => answer,
            };
            let _ = out.send(&answer).await;
        }
        unary => {
            let answer = once(&works, id, unary_work(&node, unary)).await;
            let answer = match &scope {
                Some(scope) => sandbox::filter(scope, answer),
                None => answer,
            };
            let _ = out.send(&answer).await;
        }
    }
}

/// Bridges the tunnel's pipe frames to a SOCKS5 service on this node (`FR-X6`).
async fn run_egress(policy: Arc<crate::egress::EgressPolicy>, inputs: &mut Inputs, out: &mut Outputs) {
    let (near, socks) = tokio::io::duplex(2 * wire::MAX_CHUNK);
    let (mut read, mut write) = tokio::io::split(near);
    let bridge = bridge_pipe(&mut read, &mut write, inputs, out);
    let service = async move { crate::egress::serve_socks5(socks, crate::egress::SocksAuth::None, policy).await };
    tokio::pin!(bridge, service);
    tokio::select! {
        _ = &mut bridge => {}
        result = &mut service => {
            // Drain the reply even after a SOCKS refusal.
            if let Err(error) = result {
                tracing::debug!("egress work: {error:#}");
            }
            let _ = bridge.await;
        }
    }
}

/// Joins a tunnel's pipe frames to a local byte stream until both directions ended (`FR-X6`,
/// `FR-X12`): each side's EOF is a typed half-close, the other direction stays open.
async fn bridge_pipe(
    read: &mut (impl tokio::io::AsyncRead + Unpin),
    write: &mut (impl tokio::io::AsyncWrite + Unpin),
    inputs: &mut Inputs,
    out: &mut Outputs,
) -> io::Result<()> {
    use tokio::io::AsyncReadExt;

    let receive = async {
        loop {
            let frame = match inputs.recv().await {
                Some(Ok(wire::Input { kind: Some(input::Kind::Pipe(frame)) })) => Some(frame),
                Some(Ok(_)) => return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected node work tunnel frame")),
                Some(Err(error)) => return Err(io::Error::other(error)),
                None => None,
            };
            if wire::pipe::deliver(&mut *write, frame).await? {
                return Ok(());
            }
        }
    };
    let send = async {
        let mut buf = vec![0; wire::MAX_CHUNK];
        loop {
            let n = read.read(&mut buf).await?;
            out.send(&self::out(output::Kind::Pipe(wire::pipe::frame(&buf[..n])))).await.map_err(io::Error::other)?;
            if n == 0 {
                return Ok::<_, io::Error>(());
            }
        }
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}

/// The answer of work that gets one: carried out once per work id (`FR-X9c`). With an id the node
/// already holds, the kept result, or the result of the same work running for another stream.
async fn once(works: &Works, id: Option<Vec<u8>>, run: impl Future<Output = wire::Output>) -> wire::Output {
    let Some(id) = id else { return run.await };
    match works.begin(id) {
        Unary::Run(running) => {
            let answer = run.await;
            running.finish(answer.clone());
            answer
        }
        Unary::Done(answer) => *answer,
        // The same work is running for another stream: its result is this one's.
        Unary::Wait(mut result) => match result.wait_for(Option::is_some).await {
            Ok(answer) => answer.clone().expect("waited for a result"),
            Err(_) => wire::refused(RefusalCode::Internal, "the work with this id ended without a result"),
        },
        Unary::Exec => wire::refused(RefusalCode::Conflict, "this work id belongs to an exec"),
    }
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

/// Gather only the roots that belong to live node-managed processes.
async fn list_ports(node: &Node) -> wire::PortList {
    use ember_platform::ports::{listening, ports_supported, Root};

    let mut roots = Vec::new();
    for term in node.terms().list(&proto::TermListQuery::default()) {
        if let (Some(pid), proto::TermState::Running) = (term.pid, term.state) {
            roots.push(Root { pid, owner: PortOwner { kind: PortOwnerKind::Term, id: term.id } });
        }
    }
    for job in node.jobs().list() {
        if let (Some(pid), crate::jobs::JobState::Running) = (job.pid, job.state) {
            roots.push(Root { pid, owner: PortOwner { kind: PortOwnerKind::Job, id: job.id } });
        }
    }
    let ports = listening(roots).await.into_iter().map(port_entry).collect();
    wire::PortList { ports, supported: ports_supported() }
}

fn port_entry(port: ListeningPort) -> wire::ListeningPortEntry {
    let scope = match port.scope {
        PortScope::Loopback => wire::ListeningPortScope::Loopback,
        PortScope::Lan => wire::ListeningPortScope::Lan,
        PortScope::Any => wire::ListeningPortScope::Any,
    };
    let owner = match port.owner.kind {
        PortOwnerKind::Term => wire::ListeningPortOwner::Term,
        PortOwnerKind::Job => wire::ListeningPortOwner::Job,
    };
    wire::ListeningPortEntry {
        port: u32::from(port.port),
        scope: scope as i32,
        process: port.process,
        owner_kind: owner as i32,
        owner_id: port.owner.id,
        address: port.address,
    }
}

/// One sample of this computer (`FR-X7`), with at most `top` processes: the default without
/// one, never more than [`crate::metrics::MAX_TOP`]. Sampling blocks, so it runs off the async
/// workers.
async fn metrics(get: wire::MetricsGet) -> wire::Output {
    let top = get.top.map_or(crate::metrics::DEFAULT_TOP, |top| top as usize).min(crate::metrics::MAX_TOP);
    match tokio::task::spawn_blocking(move || crate::metrics::sample(top)).await {
        Ok(sample) => out(output::Kind::Metrics(wire::metrics::encode(&sample))),
        Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
    }
}

fn no_term(id: &str) -> wire::Output {
    wire::refused(RefusalCode::NotFound, format!("no terminal session {id}"))
}

/// The kinds that get one answer.
async fn unary_work(node: &Node, kind: work::Kind) -> wire::Output {
    match kind {
        work::Kind::Describe(describe) => {
            let (os_name, os_version) = crate::metrics::os_about();
            out(output::Kind::Description(wire::NodeDescription {
                versions: vec![wire::VERSION.into()],
                kinds: vec![wire::NodeKind::CommonAgent as i32],
                node_version: env!("CARGO_PKG_VERSION").into(),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                encodings: wire::ENCODINGS.iter().map(|encoding| *encoding as i32).collect(),
                environment: if describe.environment {
                    let env = ember_platform::envinfo::describe(node.policy().roots()).await;
                    Some(wire::environment::encode(&env))
                } else {
                    None
                },
                os_name,
                os_version,
                ose_version: if describe.editor { ose::version(node).await } else { None },
            }))
        }
        work::Kind::ListPorts(_) => out(output::Kind::PortList(list_ports(node).await)),
        work::Kind::Metrics(get) => metrics(get).await,
        work::Kind::EditorSettingsGet(_) => {
            match wire::editor_settings::encode_state(&node.editor_settings().state()) {
                Ok(state) => out(output::Kind::EditorSettings(state)),
                Err(error) => wire::refused(RefusalCode::Internal, error),
            }
        }
        work::Kind::EditorSettingsPut(record) => {
            let settings = match wire::editor_settings::decode_settings(record) {
                Ok(settings) => settings,
                Err(error) => return wire::refused(RefusalCode::BadRequest, error),
            };
            if let Err(error) = settings.validate() {
                return wire::refused(RefusalCode::BadRequest, error);
            }
            let report = node.editor_settings().apply(node.editor().source(), settings).await;
            out(output::Kind::EditorApplyResult(wire::editor_settings::encode_report(&report)))
        }
        work::Kind::EditorVsixMissing(asked) => ose::missing_vsix(node, asked).await,
        work::Kind::VscodeExtensionsRead(_) => match read_vscode_extensions(vscode_extensions_json().as_deref()) {
            Ok(list) => out(output::Kind::VscodeExtensions(wire::VscodeExtensionList {
                extensions: list.into_iter().map(|e| wire::VscodeExtension { id: e.id, version: e.version }).collect(),
            })),
            Err(error) => wire::refused(RefusalCode::Internal, error),
        },
        work::Kind::OseLaunch(request) => ose::launch(node, request).await,
        work::Kind::OseExtensionInstall(request) => ose::install(node, request).await,
        work::Kind::OseExtensionRemove(request) => ose::remove(node, &request.id).await,
        work::Kind::TermList(list) => {
            let query = proto::TermListQuery {
                project: list.project,
                origin: list.origin.and_then(term_origin),
                running: list.running,
                session: list.session,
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
        work::Kind::TermRemove(remove) => {
            let terms = node.terms().clone();
            let id = remove.id.clone();
            // Removing waits until the keeper has gone: keep it off the async workers.
            match tokio::task::spawn_blocking(move || terms.remove(&id)).await {
                Ok(Ok(Removal::Removed)) => out(output::Kind::Done(wire::Done {})),
                Ok(Ok(Removal::StillRunning)) => {
                    wire::refused(RefusalCode::Conflict, format!("terminal session {} is still running", remove.id))
                }
                Ok(Ok(Removal::Unknown)) => no_term(&remove.id),
                Ok(Err(error)) => {
                    wire::refused(RefusalCode::Internal, format!("terminal session {} was not removed: {error}", remove.id))
                }
                Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
            }
        }
        file @ (work::Kind::FsStat(_)
        | work::Kind::FsLstat(_)
        | work::Kind::FsList(_)
        | work::Kind::FsMkdir(_)
        | work::Kind::FsRemove(_)
        | work::Kind::FsRename(_)
        | work::Kind::FsSymlink(_)
        | work::Kind::FsReadlink(_)
        | work::Kind::FsSetattr(_)
        | work::Kind::FsGlob(_)
        | work::Kind::FsGrep(_)) => files::unary(node, file).await,
        work::Kind::JobStart(start) => jobs::start(node, start),
        work::Kind::JobList(_) => jobs::list(node),
        work::Kind::JobGet(get) => jobs::get(node, get),
        work::Kind::JobKill(kill) => jobs::kill(node, kill),
        work::Kind::JobRemove(remove) => jobs::remove(node, remove),
        transfer @ (work::Kind::TransferState(_)
        | work::Kind::TransferOffer(_)
        | work::Kind::TransferAnswer(_)
        | work::Kind::TransferResumeOffset(_)
        | work::Kind::TransferControl(_)
        | work::Kind::TransferHistoryClear(_)) => transfers::unary(node, transfer).await,
        work::Kind::Exec(_)
        | work::Kind::TermCreate(_)
        | work::Kind::TermAttach(_)
        | work::Kind::Git(_)
        | work::Kind::Egress(_)
        | work::Kind::ManagerOpen(_)
        | work::Kind::OseRelay(_)
        | work::Kind::FsRead(_)
        | work::Kind::FsWrite(_)
        | work::Kind::FsPwrite(_)
        | work::Kind::FsWatch(_)
        | work::Kind::NodeEvents(_)
        | work::Kind::OseVsixPut(_)
        | work::Kind::TransferWrite(_) => unreachable!("streaming kinds are handled apart"),
        // A server CLI call goes from the node to the server (FR-X8), never the other way.
        work::Kind::ServerCli(_) => {
            wire::refused(RefusalCode::WrongDirection, "the node does not carry out server_cli work".to_string())
        }
    }
}

/// Starts a terminal session, or returns the running one its key names. A new session gets the
/// shims of the work's `server_clis`, released when it exits; a running one returned
/// started nothing, so the shims made for it go at once.
async fn term_create(node: &Node, calls: Option<&OpenCall>, id: Option<&[u8]>, create: wire::TermCreate) -> wire::Output {
    let clis = create.server_clis.clone();
    let mut request = term_create_request(create);
    let cwd = match node.policy().resolve_existing(&request.cwd) {
        Ok(cwd) => cwd,
        Err(error) => return policy_refusal(&error),
    };
    // The keeper inherits this node's environment, so that is the PATH it would have.
    let path = request.env.get("PATH").map(std::ffi::OsString::from).or_else(|| std::env::var_os("PATH"));
    let shims = match CliShims::prepare(node, calls, id, clis.as_ref(), path) {
        Ok(Some((shims, env))) => {
            request.env.extend(env);
            Some(shims)
        }
        Ok(None) => None,
        Err(error) => return CliShims::refusal(&error),
    };
    let terms = node.terms().clone();
    // Spawning forks and may start a keeper: keep it off the async workers.
    match tokio::task::spawn_blocking(move || terms.create(&request, cwd)).await {
        Ok(Ok(created)) => {
            if let (Some(shims), true) = (shims, created.created) {
                shims.release_on_exit(node, created.term.id.clone());
            }
            out(output::Kind::TermCreated(wire::TermCreated { created: created.created, term: Some(term_info(&created.term)) }))
        }
        Ok(Err(error)) => match error.downcast_ref::<crate::term::TermLimit>() {
            Some(_) => wire::refused(RefusalCode::Conflict, format!("{error:#}")),
            None => wire::refused(RefusalCode::BadRequest, format!("{error:#}")),
        },
        Err(error) => wire::refused(RefusalCode::Internal, error.to_string()),
    }
}

/// The shims one process holds: released when this is dropped.
struct CliShims {
    shims: Arc<ServerCliShims>,
    work_id: Vec<u8>,
}

impl CliShims {
    /// The shims for the process that work `id` starts, and the variables to add to its
    /// environment, when the work names `server_clis` and this node makes shims; `path` is the
    /// `PATH` the process would have had. Work without an id cannot be named by a call, so it
    /// gets none.
    fn prepare(
        node: &Node,
        calls: Option<&OpenCall>,
        id: Option<&[u8]>,
        clis: Option<&wire::ServerClis>,
        path: Option<std::ffi::OsString>,
    ) -> io::Result<Option<(CliShims, BTreeMap<String, String>)>> {
        let (Some(shims), Some(calls), Some(id), Some(clis)) = (node.server_cli_shims(), calls, id, clis) else {
            return Ok(None);
        };
        let env = shims.prepare(id, clis, path, calls.clone())?;
        Ok(Some((CliShims { shims: shims.clone(), work_id: id.to_vec() }, env)))
    }

    /// The refusal for shims that could not be made.
    fn refusal(error: &io::Error) -> wire::Output {
        wire::refused(RefusalCode::Internal, format!("the server CLI shims could not be made: {error}"))
    }

    /// Keeps the shims until the node's terminal `term` is no longer running.
    fn release_on_exit(self, node: &Node, term: String) {
        let node = node.clone();
        tokio::spawn(async move {
            // Subscribed before the state is read, so an exit in between is in the log.
            let (backlog, mut later) = node.jobs().subscribe(0);
            let finished = |kind: &NodeEventKind| matches!(kind, NodeEventKind::TermFinished { term: info } if info.id == term);
            if backlog.iter().any(|event| finished(&event.kind)) || !term_running(&node, &term).await {
                drop(self);
                return;
            }
            loop {
                match later.recv().await {
                    Ok(event) if finished(&event.kind) => break,
                    Ok(_) => {}
                    // Events were missed: the terminal's state says whether its exit was one.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if !term_running(&node, &term).await {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            drop(self);
        });
    }
}

impl Drop for CliShims {
    fn drop(&mut self) {
        self.shims.release(&self.work_id);
    }
}

/// Whether the node's terminal `term` runs; finding it may list the keepers, so off the async
/// workers.
async fn term_running(node: &Node, term: &str) -> bool {
    let (terms, term) = (node.terms().clone(), term.to_string());
    tokio::task::spawn_blocking(move || terms.get(&term).is_some_and(|session| session.is_running())).await.unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------
// Work ids and detached exec (FR-X9c)

/// The most output bytes a running exec keeps for a stream that re-attaches; older output is
/// dropped first. Its start and its exit are always kept.
const EXEC_BUFFER: usize = 4 << 20;

/// The most finished unary results the node keeps by work id (SPEC FR-X9c, owner 2026-12-04):
/// past it the oldest is dropped first.
const KEPT_ANSWERS: usize = 4096;

/// The most bytes (encoded) the kept results of finished unary work take together; past it the
/// oldest is dropped first.
const KEPT_BYTES: usize = 32 << 20;

/// A result larger than this keeps only its id (FR-X9c): the work runs again on a repeat.
const LARGE_ANSWER: usize = 64 << 10;

/// The work this node holds by work id: running execs and the results of finished work.
struct Works {
    times: WorkTimes,
    entries: Mutex<Table>,
}

/// The entries by work id, with the finished unary ones in the order they finished, so the oldest
/// goes first when a bound is passed.
#[derive(Default)]
struct Table {
    map: HashMap<Vec<u8>, Entry>,
    /// Finished unary work by id and finish time, oldest first. An item whose entry has gone or
    /// was replaced (its time differs) is skipped.
    order: VecDeque<(Vec<u8>, Instant)>,
    /// The encoded bytes of the kept answers.
    bytes: usize,
}

enum Entry {
    Exec(Arc<ExecJob>),
    /// Unary work being carried out; its result arrives on the channel.
    Running(watch::Receiver<Option<wire::Output>>),
    /// Boxed: an answer is far larger than the other variants.
    Answer { output: Box<wire::Output>, at: Instant, bytes: usize },
    /// Finished unary work whose result was large or reads state (a listing, Git): only its id
    /// is kept, and the same work sent again runs again.
    Forgotten { at: Instant },
}

/// Whether a result keeps only its id: kinds that read state (listings, matches, Git, snapshots),
/// which a repeat may read again, and any result over [`LARGE_ANSWER`]. Changes (writes, control,
/// kill) and refusals stay kept, so they are not carried out twice.
fn keeps_only_id(output: &wire::Output, bytes: usize) -> bool {
    bytes > LARGE_ANSWER
        || matches!(
            output.kind,
            Some(
                output::Kind::Git(_)
                    | output::Kind::DirListing(_)
                    | output::Kind::GlobMatches(_)
                    | output::Kind::GrepMatches(_)
                    | output::Kind::PortList(_)
                    | output::Kind::TermList(_)
                    | output::Kind::TermSnapshot(_)
                    | output::Kind::Description(_)
            )
        )
}

impl Table {
    /// Keeps the result of finished unary work `id`, then drops the oldest kept results while
    /// more than [`KEPT_ANSWERS`] or [`KEPT_BYTES`] are kept.
    fn finish(&mut self, id: Vec<u8>, output: wire::Output) {
        let at = Instant::now();
        let bytes = wire::encoded_len(&output);
        let entry = if keeps_only_id(&output, bytes) {
            Entry::Forgotten { at }
        } else {
            self.bytes += bytes;
            Entry::Answer { output: Box::new(output), at, bytes }
        };
        self.order.push_back((id.clone(), at));
        if let Some(old) = self.map.insert(id, entry) {
            self.forget(&old);
        }
        while self.order.len() > KEPT_ANSWERS || self.bytes > KEPT_BYTES {
            let Some((id, at)) = self.order.pop_front() else { break };
            self.remove_finished(&id, at);
        }
    }

    /// Removes the finished entry `id` if it is the one that finished at `at`.
    fn remove_finished(&mut self, id: &[u8], at: Instant) {
        let current = match self.map.get(id) {
            Some(Entry::Answer { at: kept, .. } | Entry::Forgotten { at: kept }) => *kept == at,
            _ => false,
        };
        if current {
            if let Some(old) = self.map.remove(id) {
                self.forget(&old);
            }
        }
    }

    /// Takes a removed entry's bytes off the count.
    fn forget(&mut self, entry: &Entry) {
        if let Entry::Answer { bytes, .. } = entry {
            self.bytes -= bytes;
        }
    }
}

/// What to do with unary work that carries an id.
enum Unary<'a> {
    /// Carry it out and finish it with the result.
    Run(RunningUnary<'a>),
    /// It finished before: this is its result.
    Done(Box<wire::Output>),
    /// It is running for another stream: wait for its result.
    Wait(watch::Receiver<Option<wire::Output>>),
    /// The id names an exec.
    Exec,
}

/// Unary work this stream carries out. Dropped without a result, it leaves the table, and the
/// streams waiting for it are told it ended.
struct RunningUnary<'a> {
    works: &'a Works,
    id: Vec<u8>,
    result: Option<watch::Sender<Option<wire::Output>>>,
}

impl RunningUnary<'_> {
    fn finish(mut self, output: wire::Output) {
        self.works.entries.lock().unwrap().finish(self.id.clone(), output.clone());
        if let Some(result) = self.result.take() {
            result.send_replace(Some(output));
        }
    }
}

impl Drop for RunningUnary<'_> {
    fn drop(&mut self) {
        if self.result.is_some() {
            let mut entries = self.works.entries.lock().unwrap();
            if matches!(entries.map.get(&self.id), Some(Entry::Running(_))) {
                entries.map.remove(&self.id);
            }
        }
    }
}

/// What a work id names.
enum Found {
    Exec(Arc<ExecJob>),
    Answer(Box<wire::Output>),
}

impl Works {
    fn new(times: WorkTimes) -> Self {
        Self { times, entries: Mutex::new(Table::default()) }
    }

    /// Forgets finished work kept longer than [`WorkTimes::keep_finished`].
    fn purge(&self, entries: &mut Table) {
        let keep = self.times.keep_finished;
        entries.map.retain(|_, entry| match entry {
            Entry::Exec(job) => job.finished_at().is_none_or(|at| at.elapsed() < keep),
            Entry::Running(_) => true,
            Entry::Answer { at, .. } | Entry::Forgotten { at } => at.elapsed() < keep,
        });
        entries.bytes = entries
            .map
            .values()
            .map(|entry| match entry {
                Entry::Answer { bytes, .. } => *bytes,
                _ => 0,
            })
            .sum();
        while entries.order.front().is_some_and(|(_, at)| at.elapsed() >= keep) {
            entries.order.pop_front();
        }
    }

    /// The exec `id` names, or a new one started from `start`. With no id the exec is never
    /// shared. A start that fails is answered with its error, kept like any other result.
    fn exec(&self, node: &Node, calls: Option<&OpenCall>, id: Option<&[u8]>, start: wire::ExecStart) -> Found {
        let Some(id) = id else {
            return match ExecJob::start(node, calls, None, start) {
                Ok(job) => Found::Exec(job),
                Err(answer) => Found::Answer(answer),
            };
        };
        let mut entries = self.entries.lock().unwrap();
        self.purge(&mut entries);
        match entries.map.get(id) {
            Some(Entry::Exec(job)) => return Found::Exec(job.clone()),
            Some(Entry::Answer { output, .. }) => return Found::Answer(output.clone()),
            Some(Entry::Running(_)) => {
                return Found::Answer(Box::new(wire::refused(RefusalCode::Conflict, "this work id belongs to other running work")))
            }
            // A start error kept by id only starts again.
            Some(Entry::Forgotten { .. }) | None => {}
        }
        // Started under the lock, so the same Work sent twice at once starts one process.
        match ExecJob::start(node, calls, Some(id), start) {
            Ok(job) => {
                entries.map.insert(id.to_vec(), Entry::Exec(job.clone()));
                Found::Exec(job)
            }
            Err(answer) => {
                entries.finish(id.to_vec(), (*answer).clone());
                Found::Answer(answer)
            }
        }
    }

    /// Unary work with `id`: recorded as running before it runs, so the same work sent again
    /// meanwhile waits for this result instead of running twice.
    fn begin(&self, id: Vec<u8>) -> Unary<'_> {
        let mut entries = self.entries.lock().unwrap();
        self.purge(&mut entries);
        match entries.map.get(&id) {
            Some(Entry::Exec(_)) => Unary::Exec,
            Some(Entry::Running(result)) => Unary::Wait(result.clone()),
            Some(Entry::Answer { output, .. }) => Unary::Done(output.clone()),
            // Only the id was kept: the work runs again.
            Some(Entry::Forgotten { .. }) | None => {
                let (result, receiver) = watch::channel(None);
                entries.map.insert(id.clone(), Entry::Running(receiver));
                Unary::Run(RunningUnary { works: self, id, result: Some(result) })
            }
        }
    }
}

/// A running (or finished) command, owned by the node rather than by a stream, so it outlives
/// a lost stream and a new stream can re-attach to it.
struct ExecJob {
    pid: u32,
    control: tokio::sync::Mutex<exec::Control>,
    log: Mutex<ExecLog>,
    /// Bumped on every new event and every change of the attached stream.
    changed: watch::Sender<u64>,
}

/// One kept event: its sequence number and, for output, the offset of its first byte in the
/// command's output (stdout and stderr counted together).
#[derive(Clone)]
struct Logged {
    seq: u64,
    offset: u64,
    event: proto::ExecEvent,
}

struct ExecLog {
    /// The events in order: the start, the output that fits in [`EXEC_BUFFER`], and the exit
    /// once it came.
    events: VecDeque<Logged>,
    next: u64,
    /// The bytes of output kept in `events`.
    output_bytes: usize,
    /// The bytes of output so far: the offset one past the last byte.
    output_end: u64,
    finished_at: Option<Instant>,
    /// The stream attached now, by its attach number; 0 when none is.
    attached: u64,
    /// The number of the latest attach.
    attaches: u64,
}

/// Why a stream stopped streaming its exec.
enum Ending {
    /// The exit (or the start error) was sent.
    Finished,
    /// The server cancelled the exec.
    Cancelled,
    /// The stream was lost, or it sent something it should not have.
    Lost,
    /// Another stream with the same work id attached.
    Replaced,
}

fn is_last(event: &proto::ExecEvent) -> bool {
    matches!(event, proto::ExecEvent::Exit { .. } | proto::ExecEvent::Error { .. })
}

impl ExecJob {
    /// Starts the command, or the error event to answer with when it does not start. A start
    /// with a sandbox runs under this OS's enforcer or is refused (FR-X9l). A start of work `id`
    /// that names `server_clis` gets their shims, released when the command ends.
    fn start(node: &Node, calls: Option<&OpenCall>, id: Option<&[u8]>, mut start: wire::ExecStart) -> Result<Arc<Self>, Box<wire::Output>> {
        let (confine, env_policy, clis) = (start.sandbox.take(), start.env_policy.take(), start.server_clis.take());
        let mut request = exec_request(start);
        let path = match request.command.env.get("PATH") {
            Some(path) => Some(std::ffi::OsString::from(path)),
            None if request.command.env_clear => None,
            None => std::env::var_os("PATH"),
        };
        let shims = match CliShims::prepare(node, calls, id, clis.as_ref(), path).map_err(|error| Box::new(CliShims::refusal(&error)))? {
            Some((shims, env)) => {
                request.command.env.extend(env);
                Some(shims)
            }
            None => None,
        };
        let run = ember_platform::sandbox::RunContext { terminal: request.pty.is_some(), state_dir: node.state_dir() };
        sandbox::prepare(&mut request.command, &run, confine.as_ref(), env_policy.as_ref())?;
        let started = node
            .policy()
            .resolve_existing(&request.command.cwd)
            .map_err(|e| anyhow::anyhow!("cwd: {e}"))
            .and_then(|cwd| match request.pty {
                Some(size) => exec::spawn_pty(&request.command, &cwd, size),
                None => exec::spawn_pipes(&request.command, &cwd, true),
            });
        let running = started.map_err(|error| Box::new(exec_event(proto::ExecEvent::Error { message: format!("{error:#}") })))?;
        let pid = running.pid;
        let job = Arc::new(ExecJob {
            pid,
            control: tokio::sync::Mutex::new(running.control),
            log: Mutex::new(ExecLog {
                events: VecDeque::from([Logged { seq: 0, offset: 0, event: proto::ExecEvent::Started { pid } }]),
                next: 1,
                output_bytes: 0,
                output_end: 0,
                finished_at: None,
                attached: 0,
                attaches: 0,
            }),
            changed: watch::channel(0).0,
        });
        // The events are taken whether or not a stream is attached, so a detached command never
        // blocks on its output.
        let mut events = running.events;
        let taker = job.clone();
        tokio::spawn(async move {
            // The shims go when the command ends.
            let _shims = shims;
            while let Some(event) = events.recv().await {
                let last = is_last(&event);
                taker.push(event);
                if last {
                    return;
                }
            }
            taker.push(proto::ExecEvent::Error { message: "the command's output ended without an exit".into() });
        });
        Ok(job)
    }

    fn push(&self, event: proto::ExecEvent) {
        {
            let mut log = self.log.lock().unwrap();
            if log.finished_at.is_some() {
                return;
            }
            let offset = log.output_end;
            if let proto::ExecEvent::Stdout { data } | proto::ExecEvent::Stderr { data } = &event {
                log.output_bytes += data.len();
                log.output_end += data.len() as u64;
            }
            if is_last(&event) {
                log.finished_at = Some(Instant::now());
            }
            let seq = log.next;
            log.next += 1;
            log.events.push_back(Logged { seq, offset, event });
            // Drop the oldest output past the bound; the start and the exit stay.
            while log.output_bytes > EXEC_BUFFER {
                let Some(at) = log.events.iter().position(|logged| {
                    matches!(logged.event, proto::ExecEvent::Stdout { .. } | proto::ExecEvent::Stderr { .. })
                }) else {
                    break;
                };
                if let Some(Logged { event: proto::ExecEvent::Stdout { data } | proto::ExecEvent::Stderr { data }, .. }) =
                    log.events.remove(at)
                {
                    log.output_bytes -= data.len();
                }
            }
        }
        self.changed.send_modify(|version| *version += 1);
    }

    fn finished_at(&self) -> Option<Instant> {
        self.log.lock().unwrap().finished_at
    }

    /// Attaches a stream, replacing the one attached before; returns its attach number.
    fn attach(&self) -> u64 {
        let number = {
            let mut log = self.log.lock().unwrap();
            log.attaches += 1;
            log.attached = log.attaches;
            log.attached
        };
        self.changed.send_modify(|version| *version += 1);
        number
    }

    /// The events from sequence number `from` on, or `None` when stream `number` was replaced.
    fn since(&self, from: u64, number: u64) -> Option<Vec<Logged>> {
        let log = self.log.lock().unwrap();
        if log.attached != number {
            return None;
        }
        Some(log.events.iter().filter(|logged| logged.seq >= from).cloned().collect())
    }

    /// Stream `number` is gone. Returns whether the command is still running with no stream.
    fn detach(&self, number: u64) -> bool {
        let mut log = self.log.lock().unwrap();
        if log.attached != number {
            return false;
        }
        log.attached = 0;
        log.finished_at.is_none()
    }

    /// Whether the command is still running and no stream attached since stream `number` left.
    fn still_detached(&self, number: u64) -> bool {
        let log = self.log.lock().unwrap();
        log.attached == 0 && log.attaches == number && log.finished_at.is_none()
    }

    fn kill(&self) {
        kill_group(self.pid, exec::SIGKILL);
    }
}

/// Streams an exec to one stream: the buffered events, then the live ones,
/// then the exit. With `resume`, output up to that offset is not sent again; the start and the
/// exit always are. Only `Cancel` kills the command. A server that finishes its send half is not
/// gone: the stream keeps the output. A stream lost without `Cancel` (reading an input fails, or
/// writing an output does) detaches the command,
/// which a stream with the same work id can re-attach to within [`WorkTimes::detach_grace`];
/// a command without a work id cannot be re-attached and is killed at once.
async fn stream_exec(
    job: &Arc<ExecJob>,
    times: WorkTimes,
    has_id: bool,
    resume: Option<u64>,
    inputs: &mut Inputs,
    writer: &mut Outputs,
) {
    let skip = resume.unwrap_or(0);
    let number = job.attach();
    let mut changes = job.changed.subscribe();
    let stream_kind = work::Kind::Exec(wire::ExecStart::default());
    let mut cursor = 0;
    let mut merge = Merge::new();
    let mut inputs_open = true;
    let ending = 'stream: loop {
        let _ = changes.borrow_and_update();
        let Some(events) = job.since(cursor, number) else { break 'stream Ending::Replaced };
        for Logged { seq, offset, event } in events {
            cursor = seq + 1;
            let (pipe, data) = match event {
                proto::ExecEvent::Stdout { data } => (Pipe::Stdout, data),
                proto::ExecEvent::Stderr { data } => (Pipe::Stderr, data),
                other => {
                    let last = is_last(&other);
                    if !flush_exec(writer, &mut merge).await || !send_exec_event(writer, other).await {
                        break 'stream Ending::Lost;
                    }
                    merge.sent();
                    if last {
                        break 'stream Ending::Finished;
                    }
                    continue;
                }
            };
            // Output the server already has is not sent again.
            let end = offset + data.len() as u64;
            if end <= skip {
                continue;
            }
            let (offset, data) = if offset < skip { (skip, data[(skip - offset) as usize..].to_vec()) } else { (offset, data) };
            // Waiting output that does not continue into this goes first, so the order holds.
            if let Some(earlier) = merge.push(pipe, offset, data) {
                if !send_exec_output(writer, earlier).await {
                    break 'stream Ending::Lost;
                }
                merge.sent();
            }
        }
        if merge.ready() && !flush_exec(writer, &mut merge).await {
            break 'stream Ending::Lost;
        }
        let due = merge.due();
        tokio::select! {
            _ = changes.changed() => {}
            _ = tokio::time::sleep_until(due), if merge.waiting() => {
                if !flush_exec(writer, &mut merge).await {
                    break 'stream Ending::Lost;
                }
            }
            frame = inputs.recv(), if inputs_open => {
                let input = match frame {
                    Some(Ok(input)) => input,
                    // The server finished its send half: it sends nothing more, but still reads.
                    None => {
                        inputs_open = false;
                        continue 'stream;
                    }
                    Some(Err(error)) => {
                        let _ = writer.send(&error.refusal()).await;
                        break 'stream Ending::Lost;
                    }
                };
                let kind = match wire::input_for(&stream_kind, &input) {
                    Ok(input::Kind::Exec(input)) => input.kind.clone(),
                    Ok(input::Kind::Cancel(_)) => break 'stream Ending::Cancelled,
                    Ok(_) => None,
                    Err(refusal) => {
                        let _ = writer.send(&refusal).await;
                        break 'stream Ending::Lost;
                    }
                };
                let pid = job.pid;
                let result = match kind {
                    Some(wire::exec_input::Kind::Stdin(data)) => job.control.lock().await.write_stdin(data).await,
                    Some(wire::exec_input::Kind::CloseStdin(_)) => { job.control.lock().await.close_stdin(); Ok(()) }
                    Some(wire::exec_input::Kind::Resize(size)) => job.control.lock().await.resize(pty_size(size)),
                    Some(wire::exec_input::Kind::Kill(sig)) => { kill_group(pid, signal(sig).unwrap_or(exec::SIGTERM)); Ok(()) }
                    None => Ok(()),
                };
                if let Err(error) = result {
                    tracing::debug!(pid, "exec input: {error:#}");
                }
            }
        }
    };
    match ending {
        Ending::Finished | Ending::Replaced => {}
        Ending::Cancelled => {
            tracing::debug!(pid = job.pid, "exec cancelled; killing process group");
            job.kill();
        }
        Ending::Lost => {
            if !job.detach(number) {
                return;
            }
            if !has_id {
                tracing::debug!(pid = job.pid, "exec stream closed; killing process group");
                job.kill();
                return;
            }
            tracing::debug!(pid = job.pid, "exec stream lost; detached");
            let job = job.clone();
            tokio::spawn(async move {
                tokio::time::sleep(times.detach_grace).await;
                if job.still_detached(number) {
                    tracing::debug!(pid = job.pid, "detached exec not re-attached; killing process group");
                    job.kill();
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Merging output while busy (FR-X9f)

/// Output produced within this long of the last frame sent waits for the rest of this window
/// and goes as one frame; output after a longer idle gap goes at once.
const MERGE_WINDOW: Duration = Duration::from_millis(20);

/// Which output of an exec.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pipe {
    Stdout,
    Stderr,
}

/// Output waiting to be sent, all of one kind `K`, starting at `offset`.
struct Pending<K> {
    kind: K,
    offset: u64,
    data: Vec<u8>,
}

/// Merges output only while a stream is busy: a frame sent less than [`MERGE_WINDOW`] ago holds
/// new output back until the window has passed (or a chunk is full); after an idle gap, output
/// goes at once. Each frame saves the transport's fixed cost of a record.
struct Merge<K> {
    pending: Option<Pending<K>>,
    last_sent: Option<Instant>,
}

impl<K: Copy + PartialEq> Merge<K> {
    fn new() -> Self {
        Self { pending: None, last_sent: None }
    }

    /// Adds output of `kind` starting at `offset`. Returns waiting output that it does not
    /// continue (another kind, or a gap), which must be sent first.
    fn push(&mut self, kind: K, offset: u64, data: Vec<u8>) -> Option<Pending<K>> {
        match &mut self.pending {
            Some(pending) if pending.kind == kind && pending.offset + pending.data.len() as u64 == offset => {
                pending.data.extend(data);
                None
            }
            _ => self.pending.replace(Pending { kind, offset, data }),
        }
    }

    /// Whether output is waiting.
    fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// When waiting output is due: the end of the window after the last frame sent.
    fn due(&self) -> Instant {
        self.last_sent.map_or_else(Instant::now, |sent| sent + MERGE_WINDOW)
    }

    /// Whether the waiting output goes now: the stream was idle, or a chunk is full.
    fn ready(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.data.len() >= wire::MAX_CHUNK || Instant::now() >= self.due())
    }

    fn take(&mut self) -> Option<Pending<K>> {
        self.pending.take()
    }

    /// A frame went out now.
    fn sent(&mut self) {
        self.last_sent = Some(Instant::now());
    }
}

/// Sends the waiting exec output, if any.
async fn flush_exec(writer: &mut Outputs, merge: &mut Merge<Pipe>) -> bool {
    let Some(pending) = merge.take() else { return true };
    let sent = send_exec_output(writer, pending).await;
    merge.sent();
    sent
}

/// Sends the waiting terminal output, if any.
async fn flush_term(writer: &mut Outputs, merge: &mut Merge<()>) -> bool {
    let Some(pending) = merge.take() else { return true };
    let mut offset = pending.offset;
    let mut sent = true;
    for chunk in wire::chunks(&pending.data) {
        if writer.send(&term_output(offset, chunk.to_vec())).await.is_err() {
            sent = false;
            break;
        }
        offset += chunk.len() as u64;
    }
    merge.sent();
    sent
}

/// Sends exec output cut into chunks of [`ember_network::work::MAX_CHUNK`], each with its offset.
async fn send_exec_output(writer: &mut Outputs, pending: Pending<Pipe>) -> bool {
    let mut offset = pending.offset;
    for chunk in wire::chunks(&pending.data) {
        if writer.send(&exec_output(pending.kind, offset, chunk.to_vec())).await.is_err() {
            return false;
        }
        offset += chunk.len() as u64;
    }
    true
}

/// Sends one exec event other than output.
async fn send_exec_event(writer: &mut Outputs, event: proto::ExecEvent) -> bool {
    writer.send(&exec_event(event)).await.is_ok()
}

/// Attaches to a terminal session and streams it, as `GET /terms/{id}/attach` does. A server
/// that drops the stream detaches; the session keeps running. Output carries the offset of its
/// first byte in the session's output (`FR-X9e`); an attach that names an offset the session
/// still holds, in the session's current epoch, resumes from it with no snapshot.
async fn attach_work(node: &Node, attach: wire::TermAttach, inputs: &mut Inputs, writer: &mut Outputs) {
    let id = attach.id.clone();
    let Some(session) = node.terms().get(&id) else {
        let _ = writer.send(&term_event(proto::TermEvent::Error { message: format!("no terminal session {id}") })).await;
        return;
    };
    let from = attach.from_offset.zip(attach.from_epoch).map(|(offset, epoch)| (epoch, offset));
    let (client, mut events, mut offset, epoch) = match session.attach_at(term_hello(attach), from) {
        Ok(attached) => (attached.client, attached.events, attached.offset, attached.epoch),
        Err(message) => {
            let _ = writer.send(&term_event(proto::TermEvent::Error { message })).await;
            return;
        }
    };
    let stream_kind = work::Kind::TermAttach(wire::TermAttach::default());
    let mut saw_last = false;
    let mut dropped = false;
    let mut merge = Merge::new();
    loop {
        let due = merge.due();
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else { dropped = true; break };
                if let proto::TermEvent::Output { data } = event {
                    let at = offset;
                    offset += data.len() as u64;
                    // The session's output is contiguous, so nothing waits ahead of it.
                    let _ = merge.push((), at, data);
                    if merge.ready() && !flush_term(writer, &mut merge).await {
                        break;
                    }
                    continue;
                }
                let last = matches!(event, proto::TermEvent::Exit { .. } | proto::TermEvent::Error { .. });
                if !flush_term(writer, &mut merge).await || writer.send(&term_event_in(event, epoch)).await.is_err() {
                    break;
                }
                merge.sent();
                if last {
                    saw_last = true;
                    break;
                }
            }
            _ = tokio::time::sleep_until(due), if merge.waiting() => {
                if !flush_term(writer, &mut merge).await {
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
                    Ok(input::Kind::Term(input)) => input.kind.clone(),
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

/// What an `ExecStart` asks the node to run: the command, and the PTY size when it runs under one.
struct ExecRequest {
    command: proto::CommandSpec,
    pty: Option<proto::PtySize>,
}

fn exec_request(start: wire::ExecStart) -> ExecRequest {
    let (argv, shell) = match start.program {
        Some(wire::exec_start::Program::Argv(argv)) => (Some(argv), None),
        Some(wire::exec_start::Program::Shell(shell)) => (None, Some(shell)),
        None => (None, None),
    };
    ExecRequest {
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
        session: create.session,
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
        session: info.session.clone(),
    }
}

fn term_snapshot(snapshot: &proto::TermSnapshot) -> wire::TermSnapshot {
    wire::TermSnapshot { size: Some(wire_size(snapshot.size)), data: snapshot.data.clone(), text: snapshot.text.clone() }
}

fn exec_event(event: proto::ExecEvent) -> wire::Output {
    use wire::exec_event::Kind;
    let kind = match event {
        proto::ExecEvent::Started { pid } => Kind::Started(pid),
        proto::ExecEvent::Stdout { .. } | proto::ExecEvent::Stderr { .. } => {
            unreachable!("output is sent with its offset, by exec_output")
        }
        proto::ExecEvent::Exit { code, signal } => Kind::Exit(exit_status(code, signal)),
        proto::ExecEvent::Error { message } => Kind::Error(message),
    };
    out(output::Kind::Exec(wire::ExecEvent { kind: Some(kind) }))
}

/// Exec output whose first byte is at `offset` in the command's output.
fn exec_output(pipe: Pipe, offset: u64, data: Vec<u8>) -> wire::Output {
    use wire::exec_event::Kind;
    let chunk = wire::ExecOutput { offset, data };
    let kind = match pipe {
        Pipe::Stdout => Kind::Stdout(chunk),
        Pipe::Stderr => Kind::Stderr(chunk),
    };
    out(output::Kind::Exec(wire::ExecEvent { kind: Some(kind) }))
}

/// Terminal output whose first byte is at `offset` in the session's output.
fn term_output(offset: u64, data: Vec<u8>) -> wire::Output {
    let kind = wire::term_event::Kind::Output(wire::TermOutput { offset, data });
    out(output::Kind::TermEvent(wire::TermEvent { kind: Some(kind) }))
}

fn term_event(event: proto::TermEvent) -> wire::Output {
    term_event_in(event, 0)
}

/// A terminal event of an attach whose output offsets count in `epoch`.
fn term_event_in(event: proto::TermEvent, epoch: u64) -> wire::Output {
    use wire::term_event::Kind;
    let kind = match event {
        proto::TermEvent::Attached { client, term } => {
            Kind::Attached(wire::TermAttached { client, term: Some(term_info(&term)), epoch })
        }
        proto::TermEvent::Snapshot { size, data } => {
            Kind::Snapshot(wire::TermSnapshot { size: Some(wire_size(size)), data, text: String::new() })
        }
        proto::TermEvent::Output { .. } => unreachable!("output is sent with its offset, by term_output"),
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

#[cfg(test)]
mod kept_work_tests {
    //! FR-X5 against FR-X9c: the results the node keeps by work id must not grow with the number
    //! of sessions. Every `WorkClient` request carries a fresh random work id, and `once` keeps
    //! each unary answer (write, stat, list, Git) for `keep_finished` (10 minutes), with no bound
    //! on count or bytes, so the FR-X5 recorder grows by the kept answers of every session (#81).
    //! These tests count the kept entries directly, so they need no RSS measurement.

    use super::*;

    /// A plausible answer of one `fs_list` over the recorder's root: eight files.
    fn listing() -> wire::Output {
        let entries = (0..8)
            .map(|n| wire::DirEntry { name: format!("s{n}.txt"), size: 64 * 1024, ..Default::default() })
            .collect();
        out(output::Kind::DirListing(wire::DirListing { path: "/root".into(), entries }))
    }

    fn work_id(n: usize) -> Vec<u8> {
        let mut id = vec![0u8; 16];
        id[..8].copy_from_slice(&(n as u64).to_le_bytes());
        id
    }

    fn kept(works: &Works) -> usize {
        works.entries.lock().unwrap().map.len()
    }

    fn kept_bytes(works: &Works) -> usize {
        works
            .entries
            .lock()
            .unwrap()
            .map
            .values()
            .map(|entry| match entry {
                Entry::Answer { output, .. } => match &output.kind {
                    Some(output::Kind::Git(chunk)) => chunk.data.len(),
                    _ => 0,
                },
                _ => 0,
            })
            .sum()
    }

    /// 10,000 requests of unary work, each with a fresh id as `WorkClient::context` sends, inside
    /// the 10-minute window. The kept answers must stay under a fixed count, not one per request.
    #[tokio::test]
    async fn kept_answers_do_not_grow_with_sessions() {
        let works = Works::new(WorkTimes::default());
        for n in 0..10_000 {
            let answer = once(&works, Some(work_id(n)), async { listing() }).await;
            assert!(matches!(answer.kind, Some(output::Kind::DirListing(_))));
        }
        let kept = kept(&works);
        assert!(kept <= 4096, "the node keeps {kept} answers after 10,000 requests; FR-X5 needs a bound");
    }

    /// Git answers are kept whole, up to `MAX_REPLY` (64 MiB) each. 64 answers of 1 MiB must not
    /// all stay resident.
    #[tokio::test]
    async fn kept_answer_bytes_are_bounded() {
        let works = Works::new(WorkTimes::default());
        for n in 0..64 {
            let data = vec![b'g'; 1 << 20];
            once(&works, Some(work_id(n)), async move { out(output::Kind::Git(wire::GitChunk { data, last: true })) })
                .await;
        }
        let bytes = kept_bytes(&works);
        assert!(bytes <= 32 << 20, "the node keeps {bytes} bytes of Git answers; FR-X5 needs a bound");
    }

    /// A write's answer, small and a change: kept so a repeat does not write again.
    fn written(n: usize) -> wire::Output {
        out(output::Kind::FileWritten(wire::FileWritten { size: n as u64, ..Default::default() }))
    }

    /// A bound must not break FR-X9c (5): a write's result sent again with its id soon after is
    /// the kept one, and the write does not run again.
    #[tokio::test]
    async fn recent_answer_is_still_returned_by_id() {
        let works = Works::new(WorkTimes::default());
        for n in 0..100 {
            once(&works, Some(work_id(n)), async move { written(n) }).await;
        }
        let again = once(&works, Some(work_id(99)), async {
            if true {
                panic!("ran twice");
            }
            written(0)
        })
        .await;
        assert_eq!(again, written(99));
    }

    /// Owner, 2026-12-04: a listing or Git answer keeps only its id; the same id sent again runs
    /// the work again.
    #[tokio::test]
    async fn large_kinds_keep_only_the_id_and_run_again() {
        let works = Works::new(WorkTimes::default());
        once(&works, Some(work_id(1)), async { listing() }).await;
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let again = once(&works, Some(work_id(1)), async {
            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            listing()
        })
        .await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(matches!(again.kind, Some(output::Kind::DirListing(_))));
        assert!(matches!(works.entries.lock().unwrap().map.get(&work_id(1)), Some(Entry::Forgotten { .. })));
    }

    /// Small answers past the count bound: the oldest go first, the newest stay.
    #[tokio::test]
    async fn the_oldest_answers_go_first() {
        let works = Works::new(WorkTimes::default());
        for n in 0..KEPT_ANSWERS + 10 {
            once(&works, Some(work_id(n)), async move { written(n) }).await;
        }
        let table = works.entries.lock().unwrap();
        assert_eq!(table.map.len(), KEPT_ANSWERS);
        assert!(!table.map.contains_key(&work_id(9)));
        assert!(table.map.contains_key(&work_id(10)));
        assert!(table.map.contains_key(&work_id(KEPT_ANSWERS + 9)));
    }

    /// Answers just under the large size fill the byte bound; the kept bytes stay under it and
    /// match what the entries hold.
    #[tokio::test]
    async fn kept_bytes_stay_under_the_byte_bound() {
        let works = Works::new(WorkTimes::default());
        let message = "x".repeat(LARGE_ANSWER - 64);
        for n in 0..1024 {
            let message = message.clone();
            once(&works, Some(work_id(n)), async move { wire::refused(RefusalCode::Internal, message) }).await;
        }
        let table = works.entries.lock().unwrap();
        let held: usize = table
            .map
            .values()
            .map(|entry| match entry {
                Entry::Answer { output, .. } => wire::encoded_len(output),
                _ => 0,
            })
            .sum();
        assert_eq!(held, table.bytes);
        assert!(table.bytes <= KEPT_BYTES, "kept {} bytes", table.bytes);
        assert!(table.map.len() < 1024);
    }
}

/// VS Code's list of installed extensions in the user's home (SPEC FR-L31.14b (3)).
fn vscode_extensions_json() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".vscode").join("extensions").join("extensions.json"))
}

/// The ids and versions in `path`; no file (VS Code not installed, or no home) is an empty list.
fn read_vscode_extensions(path: Option<&std::path::Path>) -> Result<Vec<ember_network::editor_config::InstalledExtension>, String> {
    let Some(path) = path else { return Ok(vec![]) };
    match std::fs::read_to_string(path) {
        Ok(text) => ember_network::editor_config::parse_extensions_json(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[cfg(test)]
mod vscode_extensions_tests {
    use super::*;

    #[test]
    fn fr_l31_14b_a_node_without_vs_code_reports_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_vscode_extensions(Some(&dir.path().join("extensions.json"))).unwrap().is_empty());
        assert!(read_vscode_extensions(None).unwrap().is_empty());
    }

    #[test]
    fn fr_l31_14b_a_node_reads_only_ids_and_versions() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("extensions.json");
        std::fs::write(&p, r#"[{"identifier":{"id":"a.b"},"version":"1.0.0","location":{"path":"/secret"}}]"#).unwrap();
        let list = read_vscode_extensions(Some(&p)).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].id.as_str(), list[0].version.as_str()), ("a.b", "1.0.0"));
    }
}
