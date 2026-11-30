//! Messages for launching the editor on a node.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------------------------
// `POST /ide/ose`

/// The client a launch serves (SPEC FR-W4b, D55): the Ember editor or VS Code Web in the IDE
/// window. Both reach the same editor server; the value is kept so a request names its client.
/// The JSON value is `"ember"` or `"vscode"`; a request without one is the Ember target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OseTarget {
    #[default]
    Ember,
    Vscode,
}

impl OseTarget {
    /// True for the default target (`skip_serializing_if`).
    pub fn is_ember(&self) -> bool {
        *self == OseTarget::Ember
    }
}

/// Body of `POST /ide/ose`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OseLaunchRequest {
    /// The project folder, absolute, inside the node's allowed roots.
    pub folder: PathBuf,
    /// The client the launch serves; absent is the Ember target (D55).
    #[serde(default, skip_serializing_if = "OseTarget::is_ember")]
    pub target: OseTarget,
}

/// Answer of `POST /ide/ose`: `{launch_id, path, ticket, ose_commit?}`.
///
/// `path` and `ticket` default to empty so the answer of a node older than D55 (which had
/// `endpoint` and `connection_token` instead) still decodes, and the caller tells it by the empty
/// ticket.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OseLaunchResponse {
    /// 32 hex characters: the `{launch_id}` of the relay route.
    pub launch_id: String,
    /// `/ide/<runtime>/`: where the manager serves the editor server, behind the relay.
    #[serde(default)]
    pub path: String,
    /// The manager's launch ticket (`?dpx-ticket=` on the first page, or `Cookie: dpx-editor=`).
    #[serde(default)]
    pub ticket: String,
    /// The Code-OSS commit of the manager's editor server (SPEC FR-E10, #32), when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ose_commit: Option<String>,
}

impl std::fmt::Debug for OseLaunchResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OseLaunchResponse")
            .field("launch_id", &self.launch_id)
            .field("path", &self.path)
            .field("ticket", &"[REDACTED]")
            .field("ose_commit", &self.ose_commit)
            .finish()
    }
}
