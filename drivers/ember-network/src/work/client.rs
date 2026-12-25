//! The server's side of the work wire (SPEC `FR-X9a`, `FR-X9b`): a [`WorkClient`] sends units of
//! work to one node and reads what the node answers.
//!
//! A client reaches the node one of two ways, behind the same API:
//!
//! - **Transport** ([`WorkClient::new`]): each unit of work opens its own stream on service
//!   [`SERVICE`] of one cached connection to the node ([`Dialer`]).
//! - **Given streams** ([`WorkClient::over_streams`]): each unit of work runs on a stream that an
//!   [`OpenStream`] opens, such as the `ember-exec` shim's connection to the server's bridge,
//!   which forwards it to the node (SPEC `FR-X9i`).
//! - **In process** ([`WorkClient::in_process`]): the node composed into the same binary (SPEC
//!   `FR-D1` process structure). Each unit of work goes to its [`WorkHandler`] as values over
//!   channels: nothing is encoded, framed or compressed.
//!
//!  The first frame is the [`Work`]; it carries a fresh 16-byte work id
//! (`FR-X9c`) and names [`Encoding::Zstd`] only when the node's [`NodeDescription`] lists it, so
//! an older node gets plain frames (`FR-X9f`). The description is asked once per client and kept;
//! clones share it.
//!
//! File work (`FR-X9j`) is one call per operation: [`WorkClient::fs_stat`], [`WorkClient::fs_read`],
//! [`WorkClient::fs_write`] and the rest. A read collects the chunks that follow its head; a write
//! sends its bytes as chunk inputs. The data kinds open bulk streams (`FR-X9g`).
//!
//! Terminal work (`FR-X9b`) is one call per kind ([`WorkClient::term_create`],
//! [`WorkClient::term_list`] and the rest); an attach ([`WorkClient::term_attach`]) is a live
//! handle like an exec's.
//!
//! Jobs (`FR-X9m`) are one call per operation: [`WorkClient::job_start`], [`WorkClient::jobs`],
//! [`WorkClient::job`], [`WorkClient::job_kill`] and [`WorkClient::job_remove`];
//! [`WorkClient::node_events`] follows the node's event log.
//!
//! File transfers to a node's receiver (`FR-X9d`) are one call per kind as well:
//! [`WorkClient::transfer_offer`], [`WorkClient::transfer_write`] (its bytes as chunk inputs on a
//! bulk stream), [`WorkClient::transfer_complete`] and the rest.
//!
//! An exec ([`WorkClient::exec`]) is a live handle: its events come from [`ExecEvents`], and
//! stdin, resize, signals and `Cancel` go through [`ExecSender`]. Both halves hold the stream's
//! connection, because dropping a connection closes its streams. Only [`ExecSender::cancel`]
//! cancels: a handle dropped without it leaves the command detached on the node, which kills it
//! after its grace period (`FR-X9c`).
//!
//! A client may carry the server's [`ProcessHook`] ([`WorkClient::with_process_hook`]): each `ExecStart` and `TermCreate` goes out with the `server_clis` the hook offers,
//! and the hook hears when that exec's events end or that terminal exits.

use std::sync::{Arc, Mutex};

use futures::{future::BoxFuture, FutureExt};
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::editor_config::{ApplyReport, EditorSettingsState, NodeEditorSettings};

use crate::transport::{CloseReason, Connection, Dialer, PeerAddr, RecvHalf, SendHalf, TransportError};

mod jobs;
mod manager;
pub use manager::ManagerForward;
#[cfg(feature = "node-proto")]
mod metrics;
mod ose;
mod term;
pub use jobs::NodeEventStream;
pub use ose::{OseRelay, OseRelayEvents, OseRelaySender};
mod transfer;
pub use term::{TermAttachment, TermEvents, TermSender};

use super::handler::{self, WorkHandler, DEPTH};
use super::{
    carries_chunks, chunks, compression, exec_event, exec_input, fs_write, input, output, work, write_frame, Cancel,
    Compression, Describe, DirListing, Empty, Encoding, ExecInput, ExecStart, FileChunk, FileReadHead, FileStat,
    FileWritten, FrameError, FrameReader, FrameWriter, FsGlob, FsGrep, FsList, FsLstat, FsMkdir, FsPwrite, FsRead,
    FsReadlink, FsRemove, FsRename, FsSetattr, FsStat, FsSymlink, FsWatch, FsWrite, GlobMatches, GrepMatches, Input,
    LinkTarget, NodeDescription, Output, ProcessEnd, ProcessHook, ProcessWork, PtySize, RefusalCode, Sandbox,
    ServerClis, Work, WorkContext, ENCODINGS, MAX_WRITE, SERVICE,
};

/// Why a unit of work did not go as asked.
#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    /// The node could not be reached, or the stream failed.
    #[error("transport: {0}")]
    Transport(String),
    /// The node transport's peer gate refused this server.
    #[error("the node refused this server's transport peer")]
    Unauthorized,
    /// A frame could not be written or read.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The node refused the work.
    #[error("refused ({code:?}): {message}")]
    Refused { code: RefusalCode, message: String, errno: String, actual_sha256: Option<String> },
    /// The command did not start, or the terminal did not attach (the first event of the exec
    /// or the attach was its error).
    #[error("the command did not start: {0}")]
    NotStarted(String),
    /// The node answered something the schema does not allow here.
    #[error("protocol: {0}")]
    Protocol(String),
    /// The node finished the stream before the answer.
    #[error("the node closed the stream before answering")]
    Closed,
}

impl WorkError {
    /// True when the node never answered (it is unreachable or the stream broke), as opposed to
    /// having refused the work.
    pub fn is_transport(&self) -> bool {
        matches!(self, WorkError::Transport(_) | WorkError::Closed | WorkError::Unauthorized)
            || matches!(self, WorkError::Frame(FrameError::Io(_) | FrameError::Truncated))
    }

    /// The refusal code, when the node refused.
    pub fn code(&self) -> Option<RefusalCode> {
        match self {
            WorkError::Refused { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// The portable name of the OS error of a refused file operation (`ENOENT`, `EACCES`, ...).
    pub fn errno(&self) -> Option<&str> {
        match self {
            WorkError::Refused { errno, .. } if !errno.is_empty() => Some(errno),
            _ => None,
        }
    }

    /// For a refused write whose precondition failed: the file's current hash, `None` inside when
    /// the file is absent.
    pub fn precondition_actual(&self) -> Option<Option<&str>> {
        match self {
            WorkError::Refused { code: RefusalCode::PreconditionFailed, actual_sha256, .. } => Some(actual_sha256.as_deref()),
            _ => None,
        }
    }

    fn refused(refused: super::Refused) -> Self {
        WorkError::Refused {
            code: RefusalCode::try_from(refused.code).unwrap_or(RefusalCode::Unspecified),
            message: refused.message,
            errno: refused.errno,
            actual_sha256: refused.actual_sha256,
        }
    }
}

fn transport_err(error: impl std::fmt::Display) -> WorkError {
    WorkError::Transport(error.to_string())
}

fn gate_denied(reason: &CloseReason) -> bool {
    use crate::transport::gate::{CLOSE_NOT_ALLOWED, CLOSE_REVOKED};
    matches!(reason, CloseReason::Remote { code: CLOSE_NOT_ALLOWED | CLOSE_REVOKED, .. })
}

fn peer_error(error: TransportError) -> WorkError {
    match error {
        TransportError::Closed(ref reason) if gate_denied(reason) => WorkError::Unauthorized,
        error => transport_err(error),
    }
}

fn stream_error(connection: Option<&Connection>, error: WorkError) -> WorkError {
    if connection.and_then(|conn| conn.closed().now_or_never()).as_ref().is_some_and(gate_denied) {
        WorkError::Unauthorized
    } else {
        error
    }
}

pub type Result<T, E = WorkError> = std::result::Result<T, E>;

/// Opens one stream to a node's work service for each unit of work, for a client that does not
/// dial the node itself ([`WorkClient::over_streams`]).
pub trait OpenStream: Send + Sync {
    /// A new stream, ready for the `Work` frame.
    fn open(&self) -> BoxFuture<'_, std::io::Result<(SendHalf, RecvHalf)>>;
}

/// How a [`WorkClient`] reaches its node.
#[derive(Clone)]
enum Reach {
    Peer { dialer: Dialer, addr: PeerAddr },
    Streams(Arc<dyn OpenStream>),
    InProcess(Arc<dyn WorkHandler>),
}

/// Sends work to one node. Cheap to clone; clones share the dialer's connection and the node's
/// description.
#[derive(Clone)]
pub struct WorkClient {
    reach: Reach,
    agent: String,
    session: String,
    /// The sandbox every unit of work this client sends stays in (`FR-X9l`).
    scope: Option<Sandbox>,
    /// Offered every exec and terminal this client starts.
    hook: Option<Arc<dyn ProcessHook>>,
    description: Arc<Mutex<Option<NodeDescription>>>,
}

impl std::fmt::Debug for WorkClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.reach {
            Reach::Peer { addr, .. } => write!(f, "WorkClient(peer:{})", addr.peer),
            Reach::Streams(_) => f.write_str("WorkClient(streams)"),
            Reach::InProcess(_) => f.write_str("WorkClient(in process)"),
        }
    }
}

impl WorkClient {
    /// A client for the node at `addr`, dialed through `dialer` for [`SERVICE`].
    pub fn new(dialer: Dialer, addr: impl Into<PeerAddr>) -> Self {
        Self::with_reach(Reach::Peer { dialer, addr: addr.into() })
    }

    /// A client whose every unit of work runs on a stream `opener` opens.
    pub fn over_streams(opener: impl OpenStream + 'static) -> Self {
        Self::with_reach(Reach::Streams(Arc::new(opener)))
    }

    /// A client of the node composed into this process: every unit of work is handed to
    /// `handler` as values (SPEC `FR-D1`).
    pub fn in_process(handler: Arc<dyn WorkHandler>) -> Self {
        Self::with_reach(Reach::InProcess(handler))
    }

    fn with_reach(reach: Reach) -> Self {
        Self { reach, agent: String::new(), session: String::new(), scope: None, hook: None, description: Arc::default() }
    }

    /// A client whose every `ExecStart` and `TermCreate` is offered to `hook` first and goes out
    /// with the `server_clis` it answers; the hook hears when each of those processes ends.
    pub fn with_process_hook(mut self, hook: Arc<dyn ProcessHook>) -> Self {
        self.hook = Some(hook);
        self
    }

    /// For a client of the node composed into this process: a byte stream to that node, served
    /// as a transport stream is (the `Work` frame first, then frames in its encoding), for a relay
    /// that speaks the frames itself (the server's exec bridge, SPEC `FR-X9i`). `None` for a
    /// client that reaches its node another way.
    pub fn in_process_stream(&self) -> Option<tokio::io::DuplexStream> {
        let Reach::InProcess(handler) = &self.reach else { return None };
        let (client, node) = tokio::io::duplex(2 * super::MAX_FRAME);
        tokio::spawn(handler::serve_stream(handler.clone(), node));
        Some(client)
    }

    /// The session this client serves; empty when it serves none.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// Offers the process work of `context` to the hook: sets `server_clis` to its answer and
    /// returns what tells it the process ended. Without a hook, `server_clis` is left as it is.
    fn offer_process(
        &self,
        context: &WorkContext,
        session: &str,
        project: Option<&str>,
        cwd: &str,
        server_clis: &mut Option<ServerClis>,
    ) -> ProcessEnd {
        let Some(hook) = &self.hook else { return ProcessEnd::none() };
        let work = ProcessWork { work_id: &context.work_id, session, project, cwd };
        *server_clis = hook.offer(&work);
        ProcessEnd::new(hook.clone(), context.work_id.clone())
    }

    /// The agent and the session the work serves, sent in each work's context for the node's log.
    pub fn serving(mut self, agent: impl Into<String>, session: impl Into<String>) -> Self {
        self.agent = agent.into();
        self.session = session.into();
        self
    }

    /// A client sending the same work, each unit in `scope`'s file scope: the node refuses file
    /// work that reads or changes a path the sandbox does not allow (`FR-X9l`).
    pub fn scoped(&self, scope: Option<Sandbox>) -> Self {
        Self { scope, ..self.clone() }
    }

    /// The node's transport address, when the client dials the node itself.
    pub fn peer(&self) -> Option<&PeerAddr> {
        match &self.reach {
            Reach::Peer { addr, .. } => Some(addr),
            Reach::Streams(_) | Reach::InProcess(_) => None,
        }
    }

    /// The listening TCP ports owned by this node's running terminals and jobs.
    pub async fn list_ports(&self) -> Result<super::PortList> {
        let encoding = self.encoding().await?;
        let kind = work::Kind::ListPorts(super::ListPorts {});
        let work = Work { kind: Some(kind.clone()), context: Some(self.context()), encoding: encoding as i32 };
        let compression = compression(&work, &kind).map_err(refusal_error)?;
        let mut stream = self.open(work, compression).await?;
        match stream.read().await? {
            output::Kind::PortList(list) => Ok(list),
            other => Err(WorkError::Protocol(format!("expected a port list, got {other:?}"))),
        }
    }

    /// The node's description (`Describe`), asked on first use and kept.
    pub async fn describe(&self) -> Result<NodeDescription> {
        let kept = self.description.lock().unwrap().clone();
        if let Some(description) = kept {
            return Ok(description);
        }
        self.describe_now().await
    }

    /// The node's description asked anew (`Describe`), which reaches the node on every call: the
    /// server's health probe (SPEC `FR-X10a`). It replaces the kept description.
    pub async fn describe_now(&self) -> Result<NodeDescription> {
        let work = Work { kind: Some(work::Kind::Describe(Describe::default())), ..Default::default() };
        let mut stream = self.open(work, Compression::None).await?;
        let description = match stream.read().await? {
            output::Kind::Description(description) => description,
            other => return Err(WorkError::Protocol(format!("expected a description, got {other:?}"))),
        };
        *self.description.lock().unwrap() = Some(description.clone());
        Ok(description)
    }

    /// The node's description with its environment (`Describe { environment: true }`, SPEC
    /// `FR-X9n`), asked anew on every call and never kept: the node probes its toolchains for it.
    pub async fn environment(&self) -> Result<NodeDescription> {
        let work = Work { kind: Some(work::Kind::Describe(Describe { environment: true, editor: false })), ..Default::default() };
        let mut stream = self.open(work, Compression::None).await?;
        match stream.read().await? {
            output::Kind::Description(description) if description.environment.is_some() => Ok(description),
            other => Err(WorkError::Protocol(format!("expected a description with the environment, got {other:?}"))),
        }
    }

    /// The node's description with its OSE's version (`Describe { editor: true }`, SPEC
    /// `FR-L31.14a` (4)), asked anew on every call and never kept: the node asks its manager.
    pub async fn with_editor(&self) -> Result<NodeDescription> {
        let work = Work { kind: Some(work::Kind::Describe(Describe { environment: false, editor: true })), ..Default::default() };
        let mut stream = self.open(work, Compression::None).await?;
        match stream.read().await? {
            output::Kind::Description(description) => Ok(description),
            other => Err(WorkError::Protocol(format!("expected a description, got {other:?}"))),
        }
    }

    /// The encoding for the frames after a `Work`: zstd when both sides speak it.
    async fn encoding(&self) -> Result<Encoding> {
        if matches!(self.reach, Reach::InProcess(_)) {
            // Nothing is encoded in process, so nothing is compressed.
            return Ok(Encoding::None);
        }
        let description = self.describe().await?;
        let zstd = description.encodings.contains(&(Encoding::Zstd as i32)) && ENCODINGS.contains(&Encoding::Zstd);
        Ok(if zstd { Encoding::Zstd } else { Encoding::None })
    }

    /// A fresh context: a random 16-byte work id and whom the work serves.
    fn context(&self) -> WorkContext {
        let mut work_id = vec![0u8; 16];
        getrandom::fill(&mut work_id).expect("the OS random source");
        WorkContext {
            work_id,
            agent: self.agent.clone(),
            session: self.session.clone(),
            scope: self.scope.clone(),
            ..Default::default()
        }
    }

    /// Opens one stream and sends `work` as its first frame. A kind that carries byte chunks opens
    /// a bulk stream (`FR-X9g`).
    async fn open(&self, work: Work, compression: Compression) -> Result<WorkStream> {
        let bulk = work.kind.as_ref().is_some_and(carries_chunks);
        let (dialer, addr) = match &self.reach {
            Reach::Peer { dialer, addr } => (dialer, addr),
            Reach::Streams(opener) => {
                let halves = opener.open().await.map_err(transport_err)?;
                return WorkStream::start(None, halves, &work, compression).await;
            }
            Reach::InProcess(handler) => return Ok(WorkStream::in_process(handler, work)),
        };
        let open_on = |conn: Connection| async move {
            let stream = if bulk { conn.open_bi_bulk().await } else { conn.open_bi().await };
            (conn, stream)
        };
        let (mut conn, stream) = open_on(dialer.connection(addr, SERVICE).await.map_err(peer_error)?).await;
        let stream = match stream {
            Ok(stream) => stream,
            Err(TransportError::Closed(ref reason)) if gate_denied(reason) => return Err(WorkError::Unauthorized),
            Err(error) => {
                tracing::debug!(peer = %addr.peer.fmt_short(), "work stream open failed ({error}); re-dialing");
                dialer.forget(&addr.peer, SERVICE);
                let (again, stream) = open_on(dialer.connection(addr, SERVICE).await.map_err(peer_error)?).await;
                conn = again;
                stream.map_err(peer_error)?
            }
        };
        WorkStream::start(Some(conn), stream.into_split(), &work, compression).await
    }

    /// Reads the node's saved editor settings and last apply report.
    pub async fn editor_settings(&self) -> Result<EditorSettingsState> {
        let kind = work::Kind::EditorSettingsGet(Empty {});
        match self.start(kind).await?.read().await? {
            output::Kind::EditorSettings(state) => super::editor_settings::decode_state(state).map_err(WorkError::Protocol),
            _ => Err(WorkError::Protocol("expected editor settings".into())),
        }
    }

    /// Applies the effective editor settings on the node and returns its per-field report.
    pub async fn put_editor_settings(&self, settings: &NodeEditorSettings) -> Result<ApplyReport> {
        let record = super::editor_settings::encode_settings(settings).map_err(WorkError::Protocol)?;
        match self.start(work::Kind::EditorSettingsPut(record)).await?.read().await? {
            output::Kind::EditorApplyResult(report) => super::editor_settings::decode_report(report).map_err(WorkError::Protocol),
            _ => Err(WorkError::Protocol("expected an editor apply report".into())),
        }
    }

    /// The ids and versions of the user's VS Code extensions on the node (SPEC FR-L31.14b (3)).
    pub async fn vscode_extensions(&self) -> Result<Vec<crate::editor_config::InstalledExtension>> {
        match self.start(work::Kind::VscodeExtensionsRead(Empty {})).await?.read().await? {
            output::Kind::VscodeExtensions(list) => Ok(list
                .extensions
                .into_iter()
                .map(|e| crate::editor_config::InstalledExtension { id: e.id, version: e.version })
                .collect()),
            _ => Err(WorkError::Protocol("expected a VS Code extension list".into())),
        }
    }

    /// Opens one SOCKS5 byte tunnel to the selected computer.
    pub async fn open_egress(&self) -> Result<Pipe> {
        let mut stream = self.start(work::Kind::Egress(super::EgressOpen {})).await?;
        match stream.read().await? {
            output::Kind::PipeReady(_) => Ok(Pipe(stream)),
            other => Err(WorkError::Protocol(format!("expected the tunnel to be ready, got {other:?}"))),
        }
    }

    /// Opens one byte tunnel to the selected computer's DarkPyonix manager (SPEC `FR-X12`).
    pub async fn open_manager(&self) -> Result<Pipe> {
        let mut stream = self.start(work::Kind::ManagerOpen(super::ManagerOpen {})).await?;
        match stream.read().await? {
            output::Kind::PipeReady(_) => Ok(Pipe(stream)),
            other => Err(WorkError::Protocol(format!("expected the tunnel to be ready, got {other:?}"))),
        }
    }

    /// Sends a bounded Git request and reads its protobuf reply.
    pub async fn git(&self, request: super::git::Request) -> Result<(u16, serde_json::Value)> {
        use super::{GitReply, GitStart};
        use super::git::{self, MAX_REPLY, MAX_REQUEST};

        let payload = request.arguments.encode_to_vec();
        if payload.len() > MAX_REQUEST {
            return Err(WorkError::Protocol("Git arguments exceed the work limit".into()));
        }
        let encoding = self.encoding().await?;
        let kind = work::Kind::Git(GitStart { operation: request.operation as i32, repo: request.repo });
        let work = Work { kind: Some(kind.clone()), context: Some(self.context()), encoding: encoding as i32 };
        let compression = compression(&work, &kind).map_err(refusal_error)?;
        let mut stream = self.open(work, compression).await?;
        for chunk in git::payload_chunks(&payload) {
            stream.sending.write(Input { kind: Some(input::Kind::Git(chunk)) }).await?;
        }
        stream.sending.flush().await?;

        let mut payload = Vec::new();
        loop {
            let output::Kind::Git(chunk) = stream.read().await? else {
                return Err(WorkError::Protocol("expected a Git reply chunk".into()));
            };
            if git::append_chunk(&mut payload, chunk, MAX_REPLY)? {
                let reply = GitReply::decode(payload.as_slice()).map_err(FrameError::Decode)?;
                return git::response(reply);
            }
        }
    }

    /// Opens a stream for `kind` with a fresh context and the negotiated encoding.
    async fn start(&self, kind: work::Kind) -> Result<WorkStream> {
        self.start_in(self.context(), kind).await
    }

    /// Opens a stream for `kind` with `context` and the negotiated encoding.
    async fn start_in(&self, context: WorkContext, kind: work::Kind) -> Result<WorkStream> {
        let encoding = self.encoding().await?;
        let work = Work { kind: Some(kind.clone()), context: Some(context), encoding: encoding as i32 };
        let compression = compression(&work, &kind).map_err(refusal_error)?;
        self.open(work, compression).await
    }

    /// Sends a kind that gets one answer and returns it.
    async fn unary(&self, kind: work::Kind) -> Result<output::Kind> {
        self.start(kind).await?.read().await
    }

    /// The status of `path`, following symbolic links (`FR-X9j`).
    pub async fn fs_stat(&self, path: impl Into<String>) -> Result<FileStat> {
        file_stat(self.unary(work::Kind::FsStat(FsStat { path: path.into() })).await?)
    }

    /// The status of `path` itself, not following a final symbolic link.
    pub async fn fs_lstat(&self, path: impl Into<String>) -> Result<FileStat> {
        file_stat(self.unary(work::Kind::FsLstat(FsLstat { path: path.into() })).await?)
    }

    /// The entries of the directory `path`, sorted by name.
    pub async fn fs_list(&self, path: impl Into<String>) -> Result<DirListing> {
        match self.unary(work::Kind::FsList(FsList { path: path.into() })).await? {
            output::Kind::DirListing(listing) => Ok(listing),
            other => Err(unexpected("a directory listing", other)),
        }
    }

    /// The target of the symbolic link `path`, as stored.
    pub async fn fs_readlink(&self, path: impl Into<String>) -> Result<LinkTarget> {
        match self.unary(work::Kind::FsReadlink(FsReadlink { path: path.into() })).await? {
            output::Kind::LinkTarget(link) => Ok(link),
            other => Err(unexpected("a link target", other)),
        }
    }

    /// Reads the range `read` names: the head, then its bytes from the chunks that follow.
    pub async fn fs_read(&self, read: FsRead) -> Result<FileRead> {
        let mut stream = self.start(work::Kind::FsRead(read)).await?;
        let head = match stream.read().await? {
            output::Kind::FileRead(head) => head,
            other => return Err(unexpected("a read head", other)),
        };
        let mut data = Vec::with_capacity(head.len.min(super::MAX_READ) as usize);
        while (data.len() as u64) < head.len {
            match stream.read().await? {
                output::Kind::FileChunk(chunk)
                    if chunk.offset == head.offset + data.len() as u64
                        && (data.len() + chunk.data.len()) as u64 <= head.len =>
                {
                    data.extend_from_slice(&chunk.data)
                }
                output::Kind::FileChunk(chunk) => {
                    return Err(WorkError::Protocol(format!(
                        "a chunk of {} bytes at offset {} does not follow the {} bytes read from offset {}",
                        chunk.data.len(),
                        chunk.offset,
                        data.len(),
                        head.offset
                    )))
                }
                other => return Err(unexpected("a file chunk", other)),
            }
        }
        Ok(FileRead { head, data })
    }

    /// Writes `data` as the whole file `write.path`, atomically, under `write`'s precondition;
    /// `write.size` is set from `data`.
    pub async fn fs_write(&self, mut write: FsWrite, data: &[u8]) -> Result<FileWritten> {
        write.size = data_size(data)?;
        let mut stream = self.start(work::Kind::FsWrite(write)).await?;
        let sent = stream.send_chunks(0, data).await;
        match stream.answer_after(sent).await? {
            output::Kind::FileWritten(written) => Ok(written),
            other => Err(unexpected("a written file", other)),
        }
    }

    /// Creates the empty file `path`; `EEXIST` (a refused precondition) when it exists.
    pub async fn fs_create_new(&self, path: impl Into<String>) -> Result<FileWritten> {
        let write = FsWrite { path: path.into(), expect: Some(fs_write::Expect::Absent(Empty {})), ..Default::default() };
        self.fs_write(write, &[]).await
    }

    /// Writes `data` at `offset` into the existing regular file `path`, in place.
    pub async fn fs_pwrite(&self, path: impl Into<String>, offset: u64, data: &[u8]) -> Result<FileStat> {
        let pwrite = FsPwrite { path: path.into(), offset, size: data_size(data)? };
        let mut stream = self.start(work::Kind::FsPwrite(pwrite)).await?;
        let sent = stream.send_chunks(offset, data).await;
        file_stat(stream.answer_after(sent).await?)
    }

    /// Creates a directory and returns its status.
    pub async fn fs_mkdir(&self, mkdir: FsMkdir) -> Result<FileStat> {
        file_stat(self.unary(work::Kind::FsMkdir(mkdir)).await?)
    }

    /// Removes a file, a symbolic link or a directory (`recursive` for one that is not empty).
    pub async fn fs_remove(&self, path: impl Into<String>, recursive: bool) -> Result<()> {
        done(self.unary(work::Kind::FsRemove(FsRemove { path: path.into(), recursive })).await?)
    }

    /// Renames within the roots.
    pub async fn fs_rename(&self, rename: FsRename) -> Result<()> {
        done(self.unary(work::Kind::FsRename(rename)).await?)
    }

    /// Creates the symbolic link `path` pointing to `target` and returns its status.
    pub async fn fs_symlink(&self, path: impl Into<String>, target: impl Into<String>) -> Result<FileStat> {
        file_stat(self.unary(work::Kind::FsSymlink(FsSymlink { path: path.into(), target: target.into() })).await?)
    }

    /// Changes the attributes `setattr` names and returns the status after the change.
    pub async fn fs_setattr(&self, setattr: FsSetattr) -> Result<FileStat> {
        file_stat(self.unary(work::Kind::FsSetattr(setattr)).await?)
    }

    /// Files under `glob.root` matching `glob.pattern`.
    pub async fn fs_glob(&self, glob: FsGlob) -> Result<GlobMatches> {
        match self.unary(work::Kind::FsGlob(glob)).await? {
            output::Kind::GlobMatches(matches) => Ok(matches),
            other => Err(unexpected("glob matches", other)),
        }
    }

    /// Lines under `grep.root` matching `grep.pattern`.
    pub async fn fs_grep(&self, grep: FsGrep) -> Result<GrepMatches> {
        match self.unary(work::Kind::FsGrep(grep)).await? {
            output::Kind::GrepMatches(matches) => Ok(matches),
            other => Err(unexpected("grep matches", other)),
        }
    }

    /// Watches `watch.path` and returns the stream of its changes once the node reports the
    /// watch started. The watch ends on [`FsWatchStream::cancel`] or when the stream is dropped.
    pub async fn fs_watch(&self, watch: FsWatch) -> Result<FsWatchStream> {
        let mut stream = self.start(work::Kind::FsWatch(watch)).await?;
        match stream.read().await? {
            output::Kind::FsWatchEvent(super::FsWatchEvent { kind: Some(super::fs_watch_event::Kind::Watching(root)) }) => {
                Ok(FsWatchStream { root, stream })
            }
            other => Err(unexpected("the watch to start", other)),
        }
    }

    /// Starts a command on the node and returns its live handle once the node reports it started.
    /// With a process hook, the command goes out with the `server_clis` the hook offers for the
    /// session this client serves, and the hook hears when the exec's events end.
    pub async fn exec(&self, mut start: ExecStart) -> Result<Exec> {
        let encoding = self.encoding().await?;
        let context = self.context();
        let ending = self.offer_process(&context, &self.session, None, "", &mut start.server_clis);
        let work_id = context.work_id.clone();
        let kind = work::Kind::Exec(start);
        let work = Work { kind: Some(kind.clone()), context: Some(context), encoding: encoding as i32 };
        let compression = compression(&work, &kind).map_err(refusal_error)?;
        let mut stream = self.open(work, compression).await?;
        let pid = match stream.read().await? {
            output::Kind::Exec(super::ExecEvent { kind: Some(exec_event::Kind::Started(pid)) }) => pid,
            output::Kind::Exec(super::ExecEvent { kind: Some(exec_event::Kind::Error(message)) }) => {
                return Err(WorkError::NotStarted(message))
            }
            other => return Err(WorkError::Protocol(format!("expected the exec to start, got {other:?}"))),
        };
        let WorkStream { conn, sending, receiving } = stream;
        let sender = ExecSender { inner: Arc::new(tokio::sync::Mutex::new(sending)), _conn: conn.clone() };
        let events = ExecEvents { receiving, done: false, ending: Some(ending), _conn: conn };
        Ok(Exec { pid, work_id, sender, events })
    }
}

/// A path watched on the node ([`WorkClient::fs_watch`]). Dropping it ends the watch.
pub struct FsWatchStream {
    root: String,
    stream: WorkStream,
}

impl FsWatchStream {
    /// The canonical path watched; event paths are below it.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The next changes or overflow. `None` when the node ended the stream. Not cancel safe: a
    /// stream whose `next` was dropped mid-frame is only good for [`FsWatchStream::cancel`].
    pub async fn next(&mut self) -> Result<Option<super::fs_watch_event::Kind>> {
        match self.stream.receiving.next().await? {
            None => Ok(None),
            Some(output::Kind::FsWatchEvent(super::FsWatchEvent { kind: Some(kind) })) => Ok(Some(kind)),
            Some(other) => Err(unexpected("a watch event", other)),
        }
    }

    /// Ends the watch on the node.
    pub async fn cancel(mut self) -> Result<()> {
        self.stream.sending.send(Input { kind: Some(input::Kind::Cancel(Cancel {})) }).await
    }
}

/// A range of a file read by [`WorkClient::fs_read`]: its head and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRead {
    pub head: FileReadHead,
    pub data: Vec<u8>,
}

fn unexpected(wanted: &str, got: output::Kind) -> WorkError {
    WorkError::Protocol(format!("expected {wanted}, got {got:?}"))
}

fn file_stat(kind: output::Kind) -> Result<FileStat> {
    match kind {
        output::Kind::FileStat(stat) => Ok(stat),
        other => Err(unexpected("a file status", other)),
    }
}

fn done(kind: output::Kind) -> Result<()> {
    match kind {
        output::Kind::Done(_) => Ok(()),
        other => Err(unexpected("done", other)),
    }
}

/// The size a write names for `data`, which the node takes only up to [`MAX_WRITE`].
fn data_size(data: &[u8]) -> Result<u64> {
    let size = data.len() as u64;
    if size > MAX_WRITE {
        return Err(WorkError::Refused {
            code: RefusalCode::TooLarge,
            message: format!("a write of {size} bytes is over the {MAX_WRITE} byte limit"),
            errno: "EFBIG".into(),
            actual_sha256: None,
        });
    }
    Ok(size)
}

/// An [`Output`] that is a refusal, as an error.
fn refusal_error(output: Box<Output>) -> WorkError {
    match output.kind {
        Some(output::Kind::Refused(refused)) => WorkError::refused(refused),
        other => WorkError::Protocol(format!("expected a refusal, got {other:?}")),
    }
}

/// One unit of work: a stream with the codec of its encoding, or the channels to a handler in
/// this process. `conn` keeps a dialed stream's connection open.
struct WorkStream {
    conn: Option<Connection>,
    sending: Sending,
    receiving: Receiving,
}

impl WorkStream {
    async fn start(conn: Option<Connection>, (mut send, recv): (SendHalf, RecvHalf), work: &Work, compression: Compression) -> Result<Self> {
        write_frame(&mut send, work).await.map_err(|error| stream_error(conn.as_ref(), error.into()))?;
        send.flush().await.map_err(|error| stream_error(conn.as_ref(), transport_err(error)))?;
        Ok(Self {
            conn,
            sending: Sending::Framed { send, writer: FrameWriter::new(compression)? },
            receiving: Receiving::Framed { recv, reader: FrameReader::new(compression)? },
        })
    }

    /// Hands `work` to `handler` as a value; its inputs and outputs go over channels.
    fn in_process(handler: &Arc<dyn WorkHandler>, work: Work) -> Self {
        let (inputs, taken) = tokio::sync::mpsc::channel(DEPTH);
        let (outputs, produced) = handler::outputs();
        tokio::spawn(handler.handle(work, taken, outputs));
        Self { conn: None, sending: Sending::InProcess(inputs), receiving: Receiving::InProcess(produced) }
    }

    /// The next output; a refusal is an error and the end of the stream is [`WorkError::Closed`].
    async fn read(&mut self) -> Result<output::Kind> {
        self.receiving
            .next()
            .await
            .and_then(|output| output.ok_or(WorkError::Closed))
            .map_err(|error| stream_error(self.conn.as_ref(), error))
    }

    /// The answer to a write whose inputs went out as `sent` says: the node's refusal wins over a
    /// failed send, since a node that refuses early ends the stream under the sender.
    async fn answer_after(&mut self, sent: Result<()>) -> Result<output::Kind> {
        match (self.read().await, sent) {
            (Ok(kind), _) => Ok(kind),
            (Err(refused @ WorkError::Refused { .. }), _) => Err(refused),
            (Err(error), Ok(())) => Err(error),
            (Err(_), Err(sent)) => Err(sent),
        }
    }

    /// Sends `data` as file chunk inputs, the first at file offset `offset`.
    async fn send_chunks(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        let mut at = offset;
        for chunk in chunks(data) {
            let input = Input { kind: Some(input::Kind::FileChunk(FileChunk { offset: at, data: chunk.to_vec() })) };
            self.sending.write(input).await?;
            at += chunk.len() as u64;
        }
        self.sending.flush().await
    }
}

/// Where the outputs of one unit of work come from.
enum Receiving {
    Framed { recv: RecvHalf, reader: FrameReader },
    InProcess(tokio::sync::mpsc::Receiver<Output>),
}

impl Receiving {
    /// The next output, `None` when the node finished. A refusal is an error.
    async fn next(&mut self) -> Result<Option<output::Kind>> {
        let output = match self {
            Receiving::Framed { recv, reader } => reader.read::<_, Output>(recv).await?,
            Receiving::InProcess(produced) => produced.recv().await,
        };
        match output {
            None => Ok(None),
            Some(Output { kind: Some(output::Kind::Refused(refused)) }) => Err(WorkError::refused(refused)),
            Some(Output { kind: Some(kind) }) => Ok(Some(kind)),
            Some(Output { kind: None }) => Err(WorkError::Protocol("an output with no kind".into())),
        }
    }
}

/// One admitted byte tunnel. Dropping it closes the work stream.
pub struct Pipe(WorkStream);

impl Pipe {
    /// Copy both directions concurrently, translating each local EOF into a typed half-close.
    pub async fn bridge<IO: tokio::io::AsyncRead + tokio::io::AsyncWrite>(self, io: IO) -> std::io::Result<()> {
        let (mut read, mut write) = tokio::io::split(io);
        let WorkStream { conn: _connection, mut sending, mut receiving } = self.0;
        let send = async move {
            let mut buf = vec![0; super::MAX_CHUNK];
            loop {
                let n = read.read(&mut buf).await?;
                let input = Input { kind: Some(input::Kind::Pipe(super::pipe::frame(&buf[..n]))) };
                sending.send(input).await.map_err(std::io::Error::other)?;
                if n == 0 {
                    return Ok::<_, std::io::Error>(());
                }
            }
        };
        let receive = async move {
            loop {
                let frame = match receiving.next().await.map_err(std::io::Error::other)? {
                    Some(output::Kind::Pipe(frame)) => Some(frame),
                    Some(_) => {
                        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unexpected node work tunnel frame"))
                    }
                    None => None,
                };
                if super::pipe::deliver(&mut write, frame).await? {
                    return Ok(());
                }
            }
        };
        tokio::try_join!(send, receive)?;
        Ok(())
    }

    /// Exposes the tunnel as a byte stream and closes it when that stream is dropped.
    pub fn into_io(self) -> PipeIo {
        let (io, remote) = tokio::io::duplex(2 * super::MAX_CHUNK);
        let task = tokio::spawn(async move {
            if let Err(error) = self.bridge(remote).await {
                tracing::debug!("node work tunnel ended: {error}");
            }
        });
        PipeIo { io, task }
    }
}

pub struct PipeIo {
    io: tokio::io::DuplexStream,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for PipeIo {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl AsyncRead for PipeIo {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for PipeIo {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// A command running on the node. Use [`Exec::into_split`] to send and receive from separate
/// tasks.
pub struct Exec {
    pid: u32,
    work_id: Vec<u8>,
    sender: ExecSender,
    events: ExecEvents,
}

impl Exec {
    /// The process id on the node.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The work id the exec was sent with (`FR-X9c`).
    pub fn work_id(&self) -> &[u8] {
        &self.work_id
    }

    /// The next event; see [`ExecEvents::recv`].
    pub async fn recv(&mut self) -> Result<Option<exec_event::Kind>> {
        self.events.recv().await
    }

    /// The input half.
    pub fn sender(&self) -> &ExecSender {
        &self.sender
    }

    pub fn into_split(self) -> (ExecSender, ExecEvents) {
        (self.sender, self.events)
    }
}

/// Where the inputs of one unit of work go.
enum Sending {
    Framed { send: SendHalf, writer: FrameWriter },
    InProcess(tokio::sync::mpsc::Sender<std::result::Result<Input, FrameError>>),
}

impl Sending {
    /// Sends one input; a framed input waits in the stream until [`Sending::flush`].
    async fn write(&mut self, input: Input) -> Result<()> {
        match self {
            Sending::Framed { send, writer } => Ok(writer.write(send, &input).await?),
            Sending::InProcess(inputs) => inputs.send(Ok(input)).await.map_err(|_| WorkError::Closed),
        }
    }

    /// Pushes the inputs written so far to the node.
    async fn flush(&mut self) -> Result<()> {
        match self {
            Sending::Framed { send, .. } => send.flush().await.map_err(transport_err),
            Sending::InProcess(_) => Ok(()),
        }
    }

    /// Sends one input and flushes it.
    async fn send(&mut self, input: Input) -> Result<()> {
        self.write(input).await?;
        self.flush().await
    }

    /// Ends the inputs: a framed stream half-closes, the in-process channel drops.
    async fn close(self) -> Result<()> {
        match self {
            Sending::Framed { mut send, .. } => send.shutdown().await.map_err(transport_err),
            Sending::InProcess(_) => Ok(()),
        }
    }
}

/// The input half of an exec. Cheap to clone; clones send on the same stream, one frame at a
/// time.
#[derive(Clone)]
pub struct ExecSender {
    inner: Arc<tokio::sync::Mutex<Sending>>,
    _conn: Option<Connection>,
}

impl ExecSender {
    async fn input(&self, kind: input::Kind) -> Result<()> {
        self.inner.lock().await.send(Input { kind: Some(kind) }).await
    }

    async fn exec_input(&self, kind: exec_input::Kind) -> Result<()> {
        self.input(input::Kind::Exec(ExecInput { kind: Some(kind) })).await
    }

    /// Writes `data` to the command's stdin, cut into chunks of [`super::MAX_CHUNK`].
    pub async fn stdin(&self, data: &[u8]) -> Result<()> {
        if matches!(&*self.inner.lock().await, Sending::InProcess(_)) {
            // In process nothing is framed, so the bytes go as one value.
            return self.exec_input(exec_input::Kind::Stdin(data.to_vec())).await;
        }
        for chunk in super::chunks(data) {
            self.exec_input(exec_input::Kind::Stdin(chunk.to_vec())).await?;
        }
        Ok(())
    }

    /// Closes the command's stdin (pipes; under a PTY send 0x04 instead).
    pub async fn close_stdin(&self) -> Result<()> {
        self.exec_input(exec_input::Kind::CloseStdin(Empty {})).await
    }

    /// Resizes the command's PTY.
    pub async fn resize(&self, rows: u32, cols: u32) -> Result<()> {
        self.exec_input(exec_input::Kind::Resize(PtySize { rows, cols })).await
    }

    /// Sends `signal` to the command's process group; 0 is SIGTERM.
    pub async fn signal(&self, signal: i32) -> Result<()> {
        self.exec_input(exec_input::Kind::Kill(signal)).await
    }

    /// Cancels the exec: the node kills the command's process group at once and ends the stream.
    pub async fn cancel(&self) -> Result<()> {
        self.input(input::Kind::Cancel(Cancel {})).await
    }
}

/// The event half of an exec. When its events end, or it is dropped, the client's process hook
/// hears that the exec ended.
pub struct ExecEvents {
    receiving: Receiving,
    done: bool,
    ending: Option<ProcessEnd>,
    _conn: Option<Connection>,
}

impl ExecEvents {
    /// The next event: output in the order the node sent it, then the exit (or the error) last.
    /// `None` after the last event, or when the node ended the stream (after a cancel). A refusal
    /// is an error.
    pub async fn recv(&mut self) -> Result<Option<exec_event::Kind>> {
        if self.done {
            return Ok(None);
        }
        let kind = match self.receiving.next().await {
            Ok(Some(output::Kind::Exec(super::ExecEvent { kind: Some(kind) }))) => kind,
            Ok(Some(other)) => return Err(WorkError::Protocol(format!("expected an exec event, got {other:?}"))),
            Ok(None) => {
                self.finish();
                return Ok(None);
            }
            Err(error) => {
                self.finish();
                return Err(error);
            }
        };
        if matches!(kind, exec_event::Kind::Exit(_) | exec_event::Kind::Error(_)) {
            self.finish();
        }
        Ok(Some(kind))
    }

    /// No event follows: the process hook hears the exec ended.
    fn finish(&mut self) {
        self.done = true;
        self.ending = None;
    }
}
