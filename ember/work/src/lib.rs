//! The work ember-server sends to ember-node, and what the node answers (SPEC `FR-X9a`).
//!
//! One transport stream on service [`SERVICE`] carries one unit of work: one [`Work`] frame
//! from the server, then [`Input`] frames from the server and [`Output`] frames from the node.
//! A frame is a varint length followed by the protobuf message ([`write_frame`],
//! [`read_frame`]). The schema is `proto/work.proto`; `docs/design/NODE-WORK.md` has the
//! rules.
//!
//! This crate belongs to neither unit. It sits in `ember/work/` until the network driver
//! exists (`FR-D2`), and then moves there.

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The generated schema, package `ember.work.v1`.
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/ember.work.v1.rs"));
}

pub use v1::*;

/// The schema package this crate speaks, as [`NodeDescription::versions`] lists it.
pub const VERSION: &str = "ember.work.v1";

/// The transport service a node takes work on.
pub const SERVICE: &str = "ember-work";

/// The largest frame either side sends or accepts, in bytes.
pub const MAX_FRAME: usize = 1 << 20;

/// The largest byte payload (output, input, file data) one frame carries; longer payloads are
/// cut into chunks of this size ([`chunks`]).
pub const MAX_CHUNK: usize = 64 * 1024;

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
    Ok(Some(M::decode(body.as_slice())?))
}

/// An [`Output`] refusing the work.
pub fn refused(code: RefusalCode, message: impl Into<String>) -> Output {
    Output {
        kind: Some(output::Kind::Refused(Refused {
            code: code as i32,
            message: message.into(),
            errno: String::new(),
        })),
    }
}

/// The kind a [`Work`] frame names, or the refusal for one whose kind this schema does not
/// have. A kind added to a newer schema decodes here with `kind` unset.
pub fn work_kind(work: &Work) -> Result<&work::Kind, Output> {
    work.kind
        .as_ref()
        .ok_or_else(|| refused(RefusalCode::UnknownKind, "this node does not know that kind of work"))
}

/// The input an [`Input`] frame carries, or the refusal for one that does not belong to the
/// stream's work: an input of another kind, or any input to a kind that takes none.
pub fn input_for<'a>(work: &work::Kind, input: &'a Input) -> Result<&'a input::Kind, Output> {
    let wrong = || refused(RefusalCode::WrongInput, format!("{} takes no such input", work_name(work)));
    match (work, input.kind.as_ref().ok_or_else(wrong)?) {
        (work::Kind::Exec(_), kind @ input::Kind::Exec(_)) => Ok(kind),
        (work::Kind::TermAttach(_), kind @ input::Kind::Term(_)) => Ok(kind),
        _ => Err(wrong()),
    }
}

/// The schema name of a kind of work, for messages and logs.
pub fn work_name(work: &work::Kind) -> &'static str {
    match work {
        work::Kind::Describe(_) => "describe",
        work::Kind::Exec(_) => "exec",
        work::Kind::TermCreate(_) => "term_create",
        work::Kind::TermList(_) => "term_list",
        work::Kind::TermGet(_) => "term_get",
        work::Kind::TermSnapshot(_) => "term_snapshot",
        work::Kind::TermAttach(_) => "term_attach",
        work::Kind::TermControl(_) => "term_control",
        work::Kind::TermKill(_) => "term_kill",
    }
}

/// `data` cut into payloads of at most [`MAX_CHUNK`] bytes; nothing for empty data.
pub fn chunks(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.chunks(MAX_CHUNK)
}
