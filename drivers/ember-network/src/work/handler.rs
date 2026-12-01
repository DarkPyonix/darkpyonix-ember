//! The node's side of the work interface as values (SPEC `FR-D1` process structure, `FR-X9a`).
//!
//! A [`WorkHandler`] takes one unit of work as values: the [`Work`], a channel of [`Input`]s and
//! a sink for [`Output`]s. Two paths reach it:
//!
//! - **Framed** ([`serve_stream`]): a transport stream from a server on another machine. The
//!   frames are decoded here and the handler sees the same values.
//! - **In memory** ([`super::client::WorkClient::in_process`]): the server and the node composed
//!   in one process. The values move over channels and are never encoded.

use std::sync::Arc;

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use super::{compression, read_frame, work_kind, write_frame, FrameError, FrameReader, FrameWriter, Input, Output, Work};

/// How many values wait in either direction before the sender waits: the flow control of the
/// in-memory path, as the transport's is of the framed path.
pub const DEPTH: usize = 16;

/// The inputs of one unit of work, in order. The channel ends when the server finishes or drops
/// its half; a frame that does not read (framed path only) is the last item.
pub type Inputs = mpsc::Receiver<Result<Input, FrameError>>;

/// Where the handler sends the outputs of one unit of work.
pub struct Outputs {
    sender: mpsc::Sender<Output>,
}

impl Outputs {
    /// Sends one output. An error means the server is gone (the stream was lost).
    pub async fn send(&mut self, output: &Output) -> Result<(), FrameError> {
        self.sender
            .send(output.clone())
            .await
            .map_err(|_| FrameError::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the server is gone")))
    }
}

/// A new pair of channel ends for one unit of work: the handler's [`Outputs`] and the receiver
/// the server (or the framed adapter) reads.
pub fn outputs() -> (Outputs, mpsc::Receiver<Output>) {
    let (sender, receiver) = mpsc::channel(DEPTH);
    (Outputs { sender }, receiver)
}

/// Carries out units of work given as values. The node implements it; tests use fakes.
pub trait WorkHandler: Send + Sync + 'static {
    /// Carries out `work`, reading `inputs` and sending to `outputs`. The unit of work ends when
    /// the future ends; dropping `outputs` finishes the server's side.
    fn handle(&self, work: Work, inputs: Inputs, outputs: Outputs) -> BoxFuture<'static, ()>;
}

/// Carries out the one unit of work `stream` holds through `handler`: the framed path. The
/// `Work` frame is plain protobuf; it names the encoding of every frame after it (`FR-X9f`).
pub async fn serve_stream<S>(handler: Arc<dyn WorkHandler>, stream: S)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let first = match read_frame::<_, Work>(&mut reader).await {
        Ok(Some(first)) => first,
        Ok(None) => return,
        Err(error) => return refuse_plain(writer, &error.refusal()).await,
    };
    let kind = match work_kind(&first) {
        Ok(kind) => kind.clone(),
        Err(refusal) => return refuse_plain(writer, &refusal).await,
    };
    // Until the encoding is known to be one this side speaks, answers go plain.
    let compression = match compression(&first, &kind) {
        Ok(compression) => compression,
        Err(refusal) => return refuse_plain(writer, &refusal).await,
    };
    let (mut frames, input_frames) = match (FrameWriter::new(compression), FrameReader::new(compression)) {
        (Ok(frames), Ok(input_frames)) => (frames, input_frames),
        (Err(error), _) | (_, Err(error)) => {
            return refuse_plain(writer, &super::refused(super::RefusalCode::Internal, error.to_string())).await
        }
    };
    let (inputs, reading) = read_inputs(reader, input_frames);
    let (outs, mut produced) = outputs();
    let work = tokio::spawn(handler.handle(first, inputs, outs));
    while let Some(output) = produced.recv().await {
        let sent = async {
            frames.write(&mut writer, &output).await?;
            writer.flush().await?;
            Ok::<_, FrameError>(())
        };
        if sent.await.is_err() {
            // The stream is lost: the handler sees its next send fail.
            break;
        }
    }
    drop(produced);
    let _ = work.await;
    reading.abort();
    let _ = writer.shutdown().await;
}

/// Answers a stream whose `Work` frame was not taken, in plain protobuf, and finishes it.
async fn refuse_plain<W: AsyncWrite + Unpin>(mut writer: W, refusal: &Output) {
    let _ = write_frame(&mut writer, refusal).await;
    let _ = writer.flush().await;
    let _ = writer.shutdown().await;
}

/// The inputs read by a task of their own, so that a frame is never cut in half when an output
/// is sent first.
fn read_inputs<R>(mut reader: R, mut frames: FrameReader) -> (Inputs, tokio::task::JoinHandle<()>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let (sender, inputs) = mpsc::channel(DEPTH);
    let reading = tokio::spawn(async move {
        loop {
            match frames.read::<_, Input>(&mut reader).await {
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
