//! Bounded work frames for byte tunnels with independent half-closes.

use std::io;

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    input, output, pipe_frame, Empty, FrameReader, FrameWriter, Input, Output, PipeFrame, MAX_CHUNK,
};

pub(crate) async fn send_input(
    read: impl AsyncRead + Unpin,
    send: impl AsyncWrite + Unpin,
    writer: FrameWriter,
) -> io::Result<()> {
    send_frames(read, send, writer, |frame| Input {
        kind: Some(input::Kind::Pipe(frame)),
    })
    .await
}

pub async fn send_output(
    read: impl AsyncRead + Unpin,
    send: impl AsyncWrite + Unpin,
    writer: FrameWriter,
) -> io::Result<()> {
    send_frames(read, send, writer, |frame| Output {
        kind: Some(output::Kind::Pipe(frame)),
    })
    .await
}

async fn send_frames<M: Message>(
    mut read: impl AsyncRead + Unpin,
    mut send: impl AsyncWrite + Unpin,
    mut writer: FrameWriter,
    wrap: impl Fn(PipeFrame) -> M,
) -> io::Result<()> {
    let mut buf = vec![0; MAX_CHUNK];
    loop {
        let n = read.read(&mut buf).await?;
        let kind = if n == 0 {
            pipe_frame::Kind::Eof(Empty {})
        } else {
            pipe_frame::Kind::Data(buf[..n].to_vec())
        };
        writer
            .write(&mut send, &wrap(PipeFrame { kind: Some(kind) }))
            .await
            .map_err(io::Error::other)?;
        send.flush().await?;
        if n == 0 {
            return Ok(());
        }
    }
}

pub(crate) async fn receive_output(
    recv: impl AsyncRead + Unpin,
    write: impl AsyncWrite + Unpin,
    reader: FrameReader,
) -> io::Result<()> {
    receive_frames(recv, write, reader, |frame: Output| match frame.kind {
        Some(output::Kind::Pipe(frame)) => Some(frame),
        _ => None,
    })
    .await
}

pub async fn receive_input(
    recv: impl AsyncRead + Unpin,
    write: impl AsyncWrite + Unpin,
    reader: FrameReader,
) -> io::Result<()> {
    receive_frames(recv, write, reader, |frame: Input| match frame.kind {
        Some(input::Kind::Pipe(frame)) => Some(frame),
        _ => None,
    })
    .await
}

async fn receive_frames<M: Message + Default>(
    mut recv: impl AsyncRead + Unpin,
    mut write: impl AsyncWrite + Unpin,
    mut reader: FrameReader,
    unwrap: impl Fn(M) -> Option<PipeFrame>,
) -> io::Result<()> {
    loop {
        let frame = reader
            .read(&mut recv)
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "node work tunnel closed")
            })?;
        match unwrap(frame).and_then(|frame| frame.kind) {
            Some(pipe_frame::Kind::Data(data)) if !data.is_empty() && data.len() <= MAX_CHUNK => {
                write.write_all(&data).await?;
            }
            Some(pipe_frame::Kind::Eof(_)) => return write.shutdown().await,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected node work tunnel frame",
                ))
            }
        }
    }
}
