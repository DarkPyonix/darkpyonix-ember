//! Client side of the node's `/editor/settings` (SPEC FR-W7a, `INTENT.md` D56). It came from
//! ember-node's `editor_settings` module in #1182.

use ember_network::node_proto::editor::{ApplyReport, EditorSettingsState, NodeEditorSettings};

use super::{ClientError, NodeClient};

impl NodeClient {
    /// `GET /editor/settings`: the node's last settings and report.
    pub async fn editor_settings(&self) -> Result<EditorSettingsState, ClientError> {
        self.get("/editor/settings").await
    }

    /// `PUT /editor/settings`: applies `s` on the node and answers its report. An install can take
    /// minutes: give the client a deadline to match.
    pub async fn put_editor_settings(&self, s: &NodeEditorSettings) -> Result<ApplyReport, ClientError> {
        self.put("/editor/settings", s).await
    }
}
