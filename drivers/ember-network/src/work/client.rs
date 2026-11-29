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
//! An exec ([`WorkClient::exec`]) is a live handle: its events come from [`ExecEvents`], and
//! stdin, resize, signals and `Cancel` go through [`ExecSender`]. Both halves hold the stream's
//! connection, because dropping a connection closes its streams. Only [`ExecSender::cancel`]
//! cancels: a handle dropped without it leaves the command detached on the node, which kills it
//! after its grace period (`FR-X9c`).

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use tokio::io::AsyncWriteExt;

use crate::transport::{Connection, Dialer, PeerAddr, RecvHalf, SendHalf};

use super::handler::{self, WorkHandler, DEPTH};
use super::{
    compression, exec_event, exec_input, input, output, work, write_frame, Cancel, Compression, Describe, Empty,
    Encoding, ExecInput, ExecStart, FrameError, FrameReader, FrameWriter, Input, NodeDescription, Output, PtySize,
    RefusalCode, Work, WorkContext, ENCODINGS, SERVICE,
};

/// Why a unit of work did not go as asked.
#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    /// The node could not be reached, or the stream failed.
    #[error("transport: {0}")]
    Transport(String),
    /// A frame could not be written or read.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The node refused the work.
    #[error("refused ({code:?}): {message}")]
    Refused { code: RefusalCode, message: String, errno: String },
    /// The command did not start (an exec's first event was its error).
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
        matches!(self, WorkError::Transport(_) | WorkError::Closed)
            || matches!(self, WorkError::Frame(FrameError::Io(_) | FrameError::Truncated))
    }

    /// The refusal code, when the node refused.
    pub fn code(&self) -> Option<RefusalCode> {
        match self {
            WorkError::Refused { code, .. } => Some(*code),
            _ => None,
        }
    }

    fn refused(refused: super::Refused) -> Self {
        WorkError::Refused {
            code: RefusalCode::try_from(refused.code).unwrap_or(RefusalCode::Unspecified),
            message: refused.message,
            errno: refused.errno,
        }
    }
}

fn transport_err(error: impl std::fmt::Display) -> WorkError {
    WorkError::Transport(error.to_string())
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
        Self { reach, agent: String::new(), session: String::new(), description: Arc::default() }
    }

    /// The agent and the session the work serves, sent in each work's context for the node's log.
    pub fn serving(mut self, agent: impl Into<String>, session: impl Into<String>) -> Self {
        self.agent = agent.into();
        self.session = session.into();
        self
    }

    /// The node's transport address, when the client dials the node itself.
    pub fn peer(&self) -> Option<&PeerAddr> {
        match &self.reach {
            Reach::Peer { addr, .. } => Some(addr),
            Reach::Streams(_) | Reach::InProcess(_) => None,
        }
    }

    /// The node's description (`Describe`), asked on first use and kept.
    pub async fn describe(&self) -> Result<NodeDescription> {
        let kept = self.description.lock().unwrap().clone();
        if let Some(description) = kept {
            return Ok(description);
        }
        let work = Work { kind: Some(work::Kind::Describe(Describe {})), ..Default::default() };
        let mut stream = self.open(work, Compression::None).await?;
        let description = match stream.read().await? {
            output::Kind::Description(description) => description,
            other => return Err(WorkError::Protocol(format!("expected a description, got {other:?}"))),
        };
        *self.description.lock().unwrap() = Some(description.clone());
        Ok(description)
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
            ..Default::default()
        }
    }

    /// Opens one stream and sends `work` as its first frame.
    async fn open(&self, work: Work, compression: Compression) -> Result<WorkStream> {
        let (dialer, addr) = match &self.reach {
            Reach::Peer { dialer, addr } => (dialer, addr),
            Reach::Streams(opener) => {
                let halves = opener.open().await.map_err(transport_err)?;
                return WorkStream::start(None, halves, &work, compression).await;
            }
            Reach::InProcess(handler) => return Ok(WorkStream::in_process(handler, work)),
        };
        let mut conn = dialer.connection(addr, SERVICE).await.map_err(transport_err)?;
        let stream = match conn.open_bi().await {
            Ok(stream) => stream,
            Err(error) => {
                // A cached connection that cannot open a stream is gone: dial once more.
                tracing::debug!(peer = %addr.peer.fmt_short(), "work stream open failed ({error}); re-dialing");
                dialer.forget(&addr.peer, SERVICE);
                conn = dialer.connection(addr, SERVICE).await.map_err(transport_err)?;
                conn.open_bi().await.map_err(transport_err)?
            }
        };
        WorkStream::start(Some(conn), stream.into_split(), &work, compression).await
    }

    /// Starts a command on the node and returns its live handle once the node reports it started.
    pub async fn exec(&self, start: ExecStart) -> Result<Exec> {
        let encoding = self.encoding().await?;
        let kind = work::Kind::Exec(start);
        let work = Work { kind: Some(kind.clone()), context: Some(self.context()), encoding: encoding as i32 };
        let compression = compression(&work, &kind).map_err(refusal_error)?;
        let work_id = work.context.as_ref().map(|context| context.work_id.clone()).unwrap_or_default();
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
        let events = ExecEvents { receiving, done: false, _conn: conn };
        Ok(Exec { pid, work_id, sender, events })
    }
}

/// An [`Output`] that is a refusal, as an error.
fn refusal_error(output: Output) -> WorkError {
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
        write_frame(&mut send, work).await?;
        send.flush().await.map_err(transport_err)?;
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
        self.receiving.next().await?.ok_or(WorkError::Closed)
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

/// The input half of an exec. Cheap to clone; clones send on the same stream, one frame at a
/// time.
#[derive(Clone)]
pub struct ExecSender {
    inner: Arc<tokio::sync::Mutex<Sending>>,
    _conn: Option<Connection>,
}

impl ExecSender {
    async fn input(&self, kind: input::Kind) -> Result<()> {
        let mut sending = self.inner.lock().await;
        match &mut *sending {
            Sending::Framed { send, writer } => {
                writer.write(send, &Input { kind: Some(kind) }).await?;
                send.flush().await.map_err(transport_err)?;
            }
            Sending::InProcess(inputs) => {
                inputs.send(Ok(Input { kind: Some(kind) })).await.map_err(|_| WorkError::Closed)?;
            }
        }
        Ok(())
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

/// The event half of an exec.
pub struct ExecEvents {
    receiving: Receiving,
    done: bool,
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
                self.done = true;
                return Ok(None);
            }
            Err(error) => {
                self.done = true;
                return Err(error);
            }
        };
        if matches!(kind, exec_event::Kind::Exit(_) | exec_event::Kind::Error(_)) {
            self.done = true;
        }
        Ok(Some(kind))
    }
}
