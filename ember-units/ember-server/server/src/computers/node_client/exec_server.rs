//! Client side of the node's `/exec-server` (SPEC FR-X5, #1047): a byte stream to a fresh codex
//! exec-server on the node. It came from ember-node's `exec_server` module in #1182.

use super::{ClientError, NodeClient, NodeIo};

/// Client side of `/exec-server`: a byte stream to a fresh codex exec-server on the node.
/// Over TCP or the transport alike ([`NodeIo`]).
pub type ExecServerStream = tokio_tungstenite::WebSocketStream<NodeIo>;

impl NodeClient {
    /// Open `/exec-server`. Send newline-delimited JSON-RPC as Binary (or Text) frames; codex's
    /// stdout and the node's refusals arrive as Binary frames.
    pub async fn exec_server(&self) -> Result<ExecServerStream, ClientError> {
        self.websocket("/exec-server").await
    }
}
