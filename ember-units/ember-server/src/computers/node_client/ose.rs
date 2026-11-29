//! Client side of the node's editor routes, `POST /ide/ose` and its relay (SPEC FR-W4b,
//! `INTENT.md` D55). It came from ember-node's `ose_api` module in #1182.

use std::path::Path as FsPath;

use ember_network::node_proto::editor::{OseLaunchRequest, OseLaunchResponse, OseTarget};

use super::{ClientError, NodeClient, NodeIo};

/// Client side of `/ide/ose/{launch_id}/relay`: the byte stream of one editor socket, as binary
/// frames, over TCP or the transport alike ([`NodeIo`]).
pub type OseRelayStream = tokio_tungstenite::WebSocketStream<NodeIo>;

impl NodeClient {
    /// A launch of the editor server for `folder` on the node (`POST /ide/ose`), for the Ember
    /// target. The node's refusal is [`ClientError::Api`] with its status: 403 outside the roots,
    /// 404 for a missing folder, 503 `manager_not_installed` or `ose_not_installed`, 502
    /// `manager_unreachable` or `manager_error`.
    pub async fn ide_ose(&self, folder: impl AsRef<FsPath>) -> Result<OseLaunchResponse, ClientError> {
        self.ide_ose_for(folder, OseTarget::Ember).await
    }

    /// Like [`NodeClient::ide_ose`] for one target. Both targets use the manager's `ose` runtime
    /// (D55). A node older than D55 answers an `endpoint` and a `connection_token` and no
    /// `ticket`, which the caller can tell by the empty `ticket`.
    pub async fn ide_ose_for(&self, folder: impl AsRef<FsPath>, target: OseTarget) -> Result<OseLaunchResponse, ClientError> {
        self.post("/ide/ose", &OseLaunchRequest { folder: folder.as_ref().into(), target }).await
    }

    /// Open the relay of a launch. Send the editor's bytes as Binary frames; the manager's bytes
    /// arrive as Binary frames. An unknown launch is [`ClientError::Api`] 404, a full relay 429.
    pub async fn ide_ose_relay(&self, launch_id: &str) -> Result<OseRelayStream, ClientError> {
        self.websocket(&format!("/ide/ose/{launch_id}/relay")).await
    }
}
