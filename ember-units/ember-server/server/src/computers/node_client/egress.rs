//! Client side of the node's `/egress` (SPEC FR-R1): one raw SOCKS5 byte stream to the node per
//! proxied TCP connection. It came from ember-node's `egress` module in #1182.
//!
//! The WebSocket carries the bytes in Binary frames (Text frames are treated as bytes too). An
//! empty Binary frame means "no more bytes in this direction" (TCP FIN); a side that has both
//! sent and received one closes the WebSocket.

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{ClientError, NodeClient, NodeIo};

/// Buffer between the WebSocket and the local connection.
const PIPE_BUF: usize = 64 * 1024;

/// Client side of `/egress`: one raw SOCKS5 byte stream to the node.
pub type EgressStream = tokio_tungstenite::WebSocketStream<NodeIo>;

impl NodeClient {
    /// Open `/egress`. Bytes go both ways as Binary frames; see the module docs.
    pub async fn egress(&self) -> Result<EgressStream, ClientError> {
        self.websocket("/egress").await
    }
}

/// Copy bytes between `io` (e.g. a TCP connection from Chrome) and an `/egress` stream until
/// both directions are done or either side closes. ember server's loopback SOCKS listener calls
/// this once per accepted connection.
pub async fn bridge<IO: AsyncRead + AsyncWrite>(io: IO, ws: EgressStream) -> anyhow::Result<()> {
    use tokio_tungstenite::tungstenite::Message as TMessage;
    let (mut sink, mut stream) = ws.split();
    let (mut rd, mut wr) = tokio::io::split(io);
    let mut buf = vec![0u8; PIPE_BUF];
    let (mut in_eof, mut out_eof) = (false, false);
    loop {
        if in_eof && out_eof {
            let _ = sink.send(TMessage::Close(None)).await;
            break;
        }
        tokio::select! {
            m = stream.next() => {
                let bytes: Vec<u8> = match m {
                    Some(Ok(TMessage::Binary(b))) => b.to_vec(),
                    Some(Ok(TMessage::Text(t))) => t.as_str().as_bytes().to_vec(),
                    Some(Ok(TMessage::Ping(_) | TMessage::Pong(_) | TMessage::Frame(_))) => continue,
                    Some(Ok(TMessage::Close(_))) | None => break,
                    Some(Err(e)) => return Err(e.into()),
                };
                if bytes.is_empty() {
                    in_eof = true;
                    let _ = wr.shutdown().await;
                } else if !in_eof {
                    wr.write_all(&bytes).await?;
                }
            }
            r = rd.read(&mut buf), if !out_eof => match r {
                Ok(0) | Err(_) => {
                    out_eof = true;
                    sink.send(TMessage::binary(Vec::<u8>::new())).await?;
                }
                Ok(n) => sink.send(TMessage::binary(buf[..n].to_vec())).await?,
            },
        }
    }
    let _ = sink.close().await;
    Ok(())
}
