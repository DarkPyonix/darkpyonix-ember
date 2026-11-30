//! Bounded work frames for byte tunnels with independent half-closes. Both ends use these
//! helpers whether the frames go over a stream or over the in-process channels.

use std::io;

use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::{pipe_frame, Empty, PipeFrame, MAX_CHUNK};

/// The frame for `data` read from a local byte stream: an empty read is that side's EOF.
pub fn frame(data: &[u8]) -> PipeFrame {
    let kind = if data.is_empty() { pipe_frame::Kind::Eof(Empty {}) } else { pipe_frame::Kind::Data(data.to_vec()) };
    PipeFrame { kind: Some(kind) }
}

/// Writes one received frame to the local byte stream. `Ok(true)` once the peer's EOF shut the
/// local side down; `None` (the tunnel ended without an EOF) or a frame out of bounds is an
/// error.
pub async fn deliver(write: &mut (impl AsyncWrite + Unpin), frame: Option<PipeFrame>) -> io::Result<bool> {
    match frame.and_then(|frame| frame.kind) {
        Some(pipe_frame::Kind::Data(data)) if !data.is_empty() && data.len() <= MAX_CHUNK => {
            write.write_all(&data).await?;
            Ok(false)
        }
        Some(pipe_frame::Kind::Eof(_)) => {
            write.shutdown().await?;
            Ok(true)
        }
        None => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "node work tunnel closed")),
        Some(_) => Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected node work tunnel frame")),
    }
}
