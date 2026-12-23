//! The work ember-server sends to ember-node, and what the node answers (SPEC `FR-X9a`).
//!
//! One transport stream on service [`SERVICE`] carries one unit of work: one [`Work`] frame
//! from the server, then [`Input`] frames from the server and [`Output`] frames from the node.
//! A frame is a varint length followed by a body. The [`Work`] frame's body is always the plain
//! protobuf message ([`write_frame`], [`read_frame`]); the frames after it are encoded as the
//! `Work` names ([`compression`], [`FrameWriter`], [`FrameReader`], SPEC `FR-X9f`). The schema
//! is the crate's `proto/work.proto`; `docs/design/NODE-WORK.md` has the rules.
//!
//! The schema belongs to neither unit: both reach it through this driver (SPEC `FR-X9`,
//! `FR-D1`).

use std::io::Write;

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The generated schema, package `ember.work.v1`. The two lints are about the shape prost
/// generates from the schema (a oneof's variants, a field named `len`), which is not written here.
#[allow(clippy::large_enum_variant, clippy::len_without_is_empty)]
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/ember.work.v1.rs"));
}

pub use v1::*;

impl std::fmt::Debug for OseLaunched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OseLaunched")
            .field("launch_id", &self.launch_id)
            .field("path", &self.path)
            .field("ticket", &"[REDACTED]")
            .field("ose_commit", &self.ose_commit)
            .finish()
    }
}

/// A terminal's environment values never reach a log through `{:?}`, only its keys (FR-S13).
impl std::fmt::Debug for TermCreate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut env_keys: Vec<&String> = self.env.keys().collect();
        env_keys.sort();
        f.debug_struct("TermCreate")
            .field("program", &self.program)
            .field("cwd", &self.cwd)
            .field("env_keys", &env_keys)
            .field("env_clear", &self.env_clear)
            .field("size", &self.size)
            .field("origin", &self.origin)
            .field("project", &self.project)
            .field("title", &self.title)
            .field("key", &self.key)
            .field("tags", &self.tags)
            .field("session", &self.session)
            .field("server_clis", &self.server_clis)
            .finish()
    }
}

/// The bytes are left out: a VSIX is large and says nothing in a log.
impl std::fmt::Debug for EditorVsix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorVsix")
            .field("id", &self.id)
            .field("sha256", &self.sha256)
            .field("data_len", &self.data.len())
            .finish()
    }
}

/// `skip_debug` on `TermCreate` reaches its `program` oneof too; the program is not secret.
impl std::fmt::Debug for term_create::Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            term_create::Program::Argv(argv) => f.debug_tuple("Argv").field(argv).finish(),
            term_create::Program::Shell(shell) => f.debug_tuple("Shell").field(shell).finish(),
        }
    }
}

/// The server's side: sends work to a node and reads its answers.
pub mod client;
pub mod git;
pub mod pipe;
pub mod socks5;

/// Converts persistent editor settings and reports to and from work frames.
pub mod editor_settings;

/// Converts the node's environment description to and from its work frame (SPEC `FR-X9n`).
#[cfg(feature = "node-proto")]
pub mod environment;

/// Converts the computer's metrics sample to and from its work frame (SPEC `FR-X7`).
#[cfg(feature = "node-proto")]
pub mod metrics;

/// The node's side as values, and the framed adapter that carries it over a stream.
pub mod handler;

pub use handler::{serve_stream, Inputs, Outputs, WorkHandler};

/// A fake node for unit tests (SPEC FR-D1).
#[cfg(feature = "fake")]
pub mod fake;

/// The schema package this crate speaks, as [`NodeDescription::versions`] lists it.
pub const VERSION: &str = "ember.work.v1";

/// The transport service a node takes work on.
pub const SERVICE: &str = "ember-work";

/// The largest frame either side sends or accepts, in bytes.
pub const MAX_FRAME: usize = 1 << 20;

/// The largest byte payload (output, input, file data) one frame carries; longer payloads are
/// cut into chunks of this size ([`chunks`]). A frame of one chunk and its fields fits one
/// data frame of the transport, which carries at most 48 KiB.
pub const MAX_CHUNK: usize = 48 * 1024 - 64;

/// The most bytes one [`FsRead`] returns (SPEC `FR-X9j`).
pub const MAX_READ: u64 = 16 * 1024 * 1024;

/// The most bytes one [`FsWrite`], [`FsPwrite`] or [`OseVsixPut`] carries (SPEC `FR-X9j`).
pub const MAX_WRITE: u64 = 64 * 1024 * 1024;

/// The encodings this crate reads and writes besides [`Encoding::None`], as
/// [`NodeDescription::encodings`] lists them.
pub const ENCODINGS: &[Encoding] = &[Encoding::Zstd];

const ZSTD_LEVEL: i32 = 3;
/// A 256 KiB window keeps a zstd stream's memory small on a phone.
const ZSTD_WINDOW_LOG: u32 = 18;

/// Why a frame could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("a frame of {0} bytes is over the {MAX_FRAME} byte limit")]
    TooLarge(u64),
    #[error("the frame length is not a valid varint")]
    BadLength,
    #[error("the stream ended inside a frame")]
    Truncated,
    #[error("the frame does not decode: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("the frame does not decompress: {0}")]
    Compression(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl FrameError {
    /// The answer the node gives a stream whose frame it could not read: `BAD_FRAME` for
    /// anything the peer sent, `INTERNAL` for a failure of the stream itself.
    pub fn refusal(&self) -> Output {
        match self {
            FrameError::Io(error) => refused(RefusalCode::Internal, error.to_string()),
            other => refused(RefusalCode::BadFrame, other.to_string()),
        }
    }
}

/// Writes `message` as one frame.
pub async fn write_frame<W, M>(writer: &mut W, message: &M) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    M: Message,
{
    let length = message.encoded_len();
    if length > MAX_FRAME {
        return Err(FrameError::TooLarge(length as u64));
    }
    let mut frame = Vec::with_capacity(length + 10);
    message
        .encode_length_delimited(&mut frame)
        .expect("a Vec grows to hold any message");
    writer.write_all(&frame).await?;
    Ok(())
}

/// Reads one frame. `None` when the stream ended cleanly between frames.
pub async fn read_frame<R, M>(reader: &mut R) -> Result<Option<M>, FrameError>
where
    R: AsyncRead + Unpin,
    M: Message + Default,
{
    match read_body(reader).await? {
        Some(body) => Ok(Some(M::decode(body.as_slice())?)),
        None => Ok(None),
    }
}

/// Reads one frame's body. `None` when the stream ended cleanly between frames.
async fn read_body<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    let mut length: u64 = 0;
    let mut shift = 0;
    loop {
        let mut byte = [0u8; 1];
        if reader.read(&mut byte).await? == 0 {
            return if shift == 0 { Ok(None) } else { Err(FrameError::Truncated) };
        }
        length |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift >= 64 {
            return Err(FrameError::BadLength);
        }
    }
    if length > MAX_FRAME as u64 {
        return Err(FrameError::TooLarge(length));
    }
    let mut body = vec![0u8; length as usize];
    reader.read_exact(&mut body).await.map_err(|error| match error.kind() {
        std::io::ErrorKind::UnexpectedEof => FrameError::Truncated,
        _ => FrameError::Io(error),
    })?;
    Ok(Some(body))
}

/// How the frames after the [`Work`] frame are encoded on a stream (SPEC `FR-X9f`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// Plain protobuf messages.
    None,
    /// One zstd stream per direction, flushed at every frame: kinds of small messages, whose
    /// frames repeat one another.
    ZstdStream,
    /// Each frame compressed on its own after a flag byte, and sent raw when that does not make
    /// it smaller: kinds that carry byte chunks, which stay independent for resumption.
    ZstdChunks,
}

/// The encoding of the frames after `work` on its stream, or the refusal for an encoding this
/// node does not support. `kind` is `work`'s kind ([`work_kind`]).
pub fn compression(work: &Work, kind: &work::Kind) -> Result<Compression, Box<Output>> {
    match Encoding::try_from(work.encoding) {
        Ok(Encoding::None) => Ok(Compression::None),
        Ok(Encoding::Zstd) if carries_chunks(kind) => Ok(Compression::ZstdChunks),
        Ok(Encoding::Zstd) => Ok(Compression::ZstdStream),
        Err(_) => Err(Box::new(refused(
            RefusalCode::UnsupportedEncoding,
            format!("this node does not support encoding {}", work.encoding),
        ))),
    }
}

/// Whether a kind's frames are mostly byte chunks (files, relayed bytes) rather than small
/// messages. These kinds also open bulk streams (SPEC `FR-X9g`). A new kind has to answer here.
pub fn carries_chunks(kind: &work::Kind) -> bool {
    match kind {
        work::Kind::Egress(_) | work::Kind::ManagerOpen(_) | work::Kind::OseRelay(_) => true,
        work::Kind::Git(_) => true,
        work::Kind::FsRead(_) | work::Kind::FsWrite(_) | work::Kind::FsPwrite(_) => true,
        work::Kind::TransferWrite(_) | work::Kind::OseVsixPut(_) => true,
        work::Kind::ListPorts(_)
        | work::Kind::Describe(_)
        | work::Kind::Exec(_)
        | work::Kind::TermCreate(_)
        | work::Kind::TermList(_)
        | work::Kind::TermGet(_)
        | work::Kind::TermSnapshot(_)
        | work::Kind::TermAttach(_)
        | work::Kind::TermControl(_)
        | work::Kind::TermKill(_)
        | work::Kind::TermRemove(_)
        | work::Kind::OseLaunch(_)
        | work::Kind::OseExtensionInstall(_)
        | work::Kind::OseExtensionRemove(_)
        | work::Kind::EditorSettingsGet(_)
        | work::Kind::EditorSettingsPut(_)
        | work::Kind::VscodeExtensionsRead(_)
        | work::Kind::FsStat(_)
        | work::Kind::FsLstat(_)
        | work::Kind::FsList(_)
        | work::Kind::FsMkdir(_)
        | work::Kind::FsRemove(_)
        | work::Kind::FsRename(_)
        | work::Kind::FsSymlink(_)
        | work::Kind::FsReadlink(_)
        | work::Kind::FsSetattr(_)
        | work::Kind::FsGlob(_)
        | work::Kind::FsGrep(_)
        | work::Kind::FsWatch(_)
        | work::Kind::ServerCli(_)
        | work::Kind::JobStart(_)
        | work::Kind::JobList(_)
        | work::Kind::JobGet(_)
        | work::Kind::JobKill(_)
        | work::Kind::JobRemove(_)
        | work::Kind::NodeEvents(_)
        | work::Kind::Metrics(_)
        | work::Kind::TransferState(_)
        | work::Kind::TransferOffer(_)
        | work::Kind::TransferAnswer(_)
        | work::Kind::TransferResumeOffset(_)
        | work::Kind::TransferControl(_)
        | work::Kind::TransferHistoryClear(_) => false,
    }
}

fn zstd_error(error: impl std::fmt::Display) -> FrameError {
    FrameError::Compression(error.to_string())
}

/// Writes the frames after the [`Work`] frame on one stream, in its [`Compression`].
pub struct FrameWriter {
    compression: Compression,
    stream: Option<zstd::stream::write::Encoder<'static, Vec<u8>>>,
}

impl FrameWriter {
    pub fn new(compression: Compression) -> Result<Self, FrameError> {
        let stream = match compression {
            Compression::ZstdStream => {
                let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
                encoder.window_log(ZSTD_WINDOW_LOG)?;
                Some(encoder)
            }
            Compression::None | Compression::ZstdChunks => None,
        };
        Ok(Self { compression, stream })
    }

    /// `message` as one frame: the varint length, then the encoded body.
    pub fn frame<M: Message>(&mut self, message: &M) -> Result<Vec<u8>, FrameError> {
        let length = message.encoded_len();
        if length > MAX_FRAME {
            return Err(FrameError::TooLarge(length as u64));
        }
        let plain = message.encode_to_vec();
        let body = match self.compression {
            Compression::None => plain,
            Compression::ZstdStream => {
                let encoder = self.stream.as_mut().expect("a zstd stream for ZstdStream");
                encoder.write_all(&plain)?;
                encoder.flush()?;
                std::mem::take(encoder.get_mut())
            }
            Compression::ZstdChunks => {
                let packed = zstd::bulk::compress(&plain, ZSTD_LEVEL)?;
                let (flag, bytes) = if packed.len() < plain.len() { (1, packed) } else { (0, plain) };
                let mut body = Vec::with_capacity(bytes.len() + 1);
                body.push(flag);
                body.extend_from_slice(&bytes);
                body
            }
        };
        if body.len() > MAX_FRAME {
            return Err(FrameError::TooLarge(body.len() as u64));
        }
        let mut frame = Vec::with_capacity(body.len() + 10);
        prost::encoding::encode_varint(body.len() as u64, &mut frame);
        frame.extend_from_slice(&body);
        Ok(frame)
    }

    /// Writes `message` as one frame.
    pub async fn write<W, M>(&mut self, writer: &mut W, message: &M) -> Result<(), FrameError>
    where
        W: AsyncWrite + Unpin,
        M: Message,
    {
        let frame = self.frame(message)?;
        writer.write_all(&frame).await?;
        Ok(())
    }
}

/// Collects a zstd stream's output, refusing more than one frame's worth, so a small frame
/// cannot decompress into a large allocation.
struct Bounded(Vec<u8>);

impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + bytes.len() > MAX_FRAME {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "decompresses past the frame limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Reads the frames after the [`Work`] frame on one stream, in its [`Compression`].
pub struct FrameReader {
    compression: Compression,
    stream: Option<zstd::stream::write::Decoder<'static, Bounded>>,
}

impl FrameReader {
    pub fn new(compression: Compression) -> Result<Self, FrameError> {
        let stream = match compression {
            Compression::ZstdStream => Some(zstd::stream::write::Decoder::new(Bounded(Vec::new()))?),
            Compression::None | Compression::ZstdChunks => None,
        };
        Ok(Self { compression, stream })
    }

    /// Reads one frame. `None` when the stream ended cleanly between frames.
    pub async fn read<R, M>(&mut self, reader: &mut R) -> Result<Option<M>, FrameError>
    where
        R: AsyncRead + Unpin,
        M: Message + Default,
    {
        let Some(body) = read_body(reader).await? else { return Ok(None) };
        Ok(Some(M::decode(self.decode(body)?.as_slice())?))
    }

    /// A frame's body as the plain protobuf message.
    pub fn decode(&mut self, body: Vec<u8>) -> Result<Vec<u8>, FrameError> {
        match self.compression {
            Compression::None => Ok(body),
            Compression::ZstdStream => {
                let decoder = self.stream.as_mut().expect("a zstd stream for ZstdStream");
                decoder.write_all(&body).map_err(zstd_error)?;
                decoder.flush().map_err(zstd_error)?;
                Ok(std::mem::take(&mut decoder.get_mut().0))
            }
            Compression::ZstdChunks => match body.split_first() {
                Some((0, raw)) => Ok(raw.to_vec()),
                Some((1, packed)) => zstd::bulk::decompress(packed, MAX_FRAME).map_err(zstd_error),
                _ => Err(FrameError::Compression("the flag byte is neither 0 nor 1".into())),
            },
        }
    }
}

/// The bytes `output` takes encoded: what a node counts against the bound on the answers it keeps
/// by work id (SPEC FR-X9c).
pub fn encoded_len(output: &Output) -> usize {
    output.encoded_len()
}

/// An [`Output`] refusing the work.
pub fn refused(code: RefusalCode, message: impl Into<String>) -> Output {
    Output {
        kind: Some(output::Kind::Refused(Refused {
            code: code as i32,
            message: message.into(),
            errno: String::new(),
            actual_sha256: None,
        })),
    }
}

/// An [`Output`] refusing a file operation, with the portable name of its OS error.
pub fn refused_errno(code: RefusalCode, message: impl Into<String>, errno: Option<&str>) -> Output {
    let mut output = refused(code, message);
    if let (Some(output::Kind::Refused(refused)), Some(errno)) = (output.kind.as_mut(), errno) {
        refused.errno = errno.to_string();
    }
    output
}

/// The kind a [`Work`] frame names, or the refusal for one whose kind this schema does not
/// have. A kind added to a newer schema decodes here with `kind` unset.
pub fn work_kind(work: &Work) -> Result<&work::Kind, Box<Output>> {
    work.kind
        .as_ref()
        .ok_or_else(|| Box::new(refused(RefusalCode::UnknownKind, "this node does not know that kind of work")))
}

/// The input an [`Input`] frame carries, or the refusal for one that does not belong to the
/// stream's work: an input of another kind, or any input to a kind that takes none.
pub fn input_for<'a>(work: &work::Kind, input: &'a Input) -> Result<&'a input::Kind, Box<Output>> {
    let wrong = || Box::new(refused(RefusalCode::WrongInput, format!("{} takes no such input", work_name(work))));
    match (work, input.kind.as_ref().ok_or_else(wrong)?) {
        (
            work::Kind::Exec(_)
            | work::Kind::TermAttach(_)
            | work::Kind::FsWatch(_)
            | work::Kind::ServerCli(_)
            | work::Kind::NodeEvents(_),
            kind @ input::Kind::Cancel(_),
        ) => Ok(kind),
        (work::Kind::Exec(_) | work::Kind::ServerCli(_), kind @ input::Kind::Exec(_)) => Ok(kind),
        (work::Kind::ServerCli(_), kind @ input::Kind::ServerCliAnswer(_)) => Ok(kind),
        (work::Kind::TermAttach(_), kind @ input::Kind::Term(_)) => Ok(kind),
        (work::Kind::Egress(_) | work::Kind::ManagerOpen(_), kind @ input::Kind::Pipe(_)) => Ok(kind),
        (work::Kind::Git(_), kind @ input::Kind::Git(_)) => Ok(kind),
        (
            work::Kind::FsWrite(_) | work::Kind::FsPwrite(_) | work::Kind::TransferWrite(_) | work::Kind::OseVsixPut(_),
            kind @ (input::Kind::FileChunk(_) | input::Kind::Cancel(_)),
        ) => Ok(kind),
        (work::Kind::OseRelay(_), kind @ input::Kind::OseRelay(_)) => Ok(kind),
        _ => Err(wrong()),
    }
}

/// The schema name of a kind of work, for messages and logs.
pub fn work_name(work: &work::Kind) -> &'static str {
    match work {
        work::Kind::Describe(_) => "describe",
        work::Kind::ListPorts(_) => "list_ports",
        work::Kind::Egress(_) => "egress",
        work::Kind::ManagerOpen(_) => "manager_open",
        work::Kind::Exec(_) => "exec",
        work::Kind::TermCreate(_) => "term_create",
        work::Kind::TermList(_) => "term_list",
        work::Kind::TermGet(_) => "term_get",
        work::Kind::TermSnapshot(_) => "term_snapshot",
        work::Kind::TermAttach(_) => "term_attach",
        work::Kind::TermControl(_) => "term_control",
        work::Kind::TermKill(_) => "term_kill",
        work::Kind::TermRemove(_) => "term_remove",
        work::Kind::FsStat(_) => "fs_stat",
        work::Kind::FsLstat(_) => "fs_lstat",
        work::Kind::FsList(_) => "fs_list",
        work::Kind::FsRead(_) => "fs_read",
        work::Kind::FsWrite(_) => "fs_write",
        work::Kind::FsPwrite(_) => "fs_pwrite",
        work::Kind::FsMkdir(_) => "fs_mkdir",
        work::Kind::FsRemove(_) => "fs_remove",
        work::Kind::FsRename(_) => "fs_rename",
        work::Kind::FsSymlink(_) => "fs_symlink",
        work::Kind::FsReadlink(_) => "fs_readlink",
        work::Kind::FsSetattr(_) => "fs_setattr",
        work::Kind::FsGlob(_) => "fs_glob",
        work::Kind::FsGrep(_) => "fs_grep",
        work::Kind::FsWatch(_) => "fs_watch",
        work::Kind::Git(_) => "git",
        work::Kind::EditorSettingsGet(_) => "editor_settings_get",
        work::Kind::EditorSettingsPut(_) => "editor_settings_put",
        work::Kind::VscodeExtensionsRead(_) => "vscode_extensions_read",
        work::Kind::OseLaunch(_) => "ose_launch",
        work::Kind::OseRelay(_) => "ose_relay",
        work::Kind::OseExtensionInstall(_) => "ose_extension_install",
        work::Kind::OseExtensionRemove(_) => "ose_extension_remove",
        work::Kind::OseVsixPut(_) => "ose_vsix_put",
        work::Kind::ServerCli(_) => "server_cli",
        work::Kind::JobStart(_) => "job_start",
        work::Kind::JobList(_) => "job_list",
        work::Kind::JobGet(_) => "job_get",
        work::Kind::JobKill(_) => "job_kill",
        work::Kind::JobRemove(_) => "job_remove",
        work::Kind::NodeEvents(_) => "node_events",
        work::Kind::Metrics(_) => "metrics",
        work::Kind::TransferState(_) => "transfer_state",
        work::Kind::TransferOffer(_) => "transfer_offer",
        work::Kind::TransferAnswer(_) => "transfer_answer",
        work::Kind::TransferWrite(_) => "transfer_write",
        work::Kind::TransferResumeOffset(_) => "transfer_resume_offset",
        work::Kind::TransferControl(_) => "transfer_control",
        work::Kind::TransferHistoryClear(_) => "transfer_history_clear",
    }
}

/// `data` cut into payloads of at most [`MAX_CHUNK`] bytes; nothing for empty data.
pub fn chunks(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.chunks(MAX_CHUNK)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-S13: a terminal's environment values never reach a log through `{:?}`, only its keys.
    #[test]
    fn fr_s13_debug_never_prints_term_create_env() {
        let secret = "sk-term-0123456789";
        let r = TermCreate {
            cwd: "/w".into(),
            env: [("API_KEY".to_string(), secret.to_string())].into_iter().collect(),
            ..Default::default()
        };
        let text = format!("{r:?}");
        assert!(!text.contains(secret), "{text}");
        assert!(text.contains("API_KEY"), "{text}");
    }
}
