//! The bodies of the node's editor routes: `POST /ide/ose` (SPEC FR-W4b, `INTENT.md` D55) and
//! `/editor/settings` (SPEC FR-W7a, D56), with the checks both the server and the node run on
//! them.
//!
//! They came from ember-node's `ose_api`, `editor_settings`, `editor_manager` and `ose` modules in
//! #1182, which re-export them. Their JSON is unchanged.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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

// ---------------------------------------------------------------------------------------------
// Extension ids

fn slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

/// Checks `publisher.name` (`^[A-Za-z0-9][A-Za-z0-9-]*\.[A-Za-z0-9][A-Za-z0-9-]*$`, at most 128 bytes) and an
/// optional `major.minor.patch[-+suffix]` version, and returns the argument for
/// `--install-extension` (`publisher.name` or `publisher.name@version`). Paths, URLs and
/// anything starting with `-` fail the pattern.
pub fn extension_spec(id: &str, version: Option<&str>) -> Result<String, String> {
    let ok_id = id.len() <= 128
        && matches!(id.split_once('.'), Some((p, n)) if slug_ok(p) && slug_ok(n));
    if !ok_id {
        return Err("extension id must look like publisher.name (letters, digits, '-')".into());
    }
    let Some(v) = version else { return Ok(id.to_string()) };
    let (core, rest) = match v.find(['-', '+']) {
        Some(i) => (&v[..i], Some(&v[i + 1..])),
        None => (v, None),
    };
    let nums: Vec<&str> = core.split('.').collect();
    let nums_ok = nums.len() == 3
        && nums.iter().all(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()));
    let rest_ok = rest.is_none_or(|r| {
        !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    });
    if v.len() > 64 || !nums_ok || !rest_ok {
        return Err("version must look like 1.2.3 or 1.2.3-pre.1".into());
    }
    Ok(format!("{id}@{v}"))
}

/// One extension of the manager's presets (`EditorExtension`): `publisher.name` and an optional
/// version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorExtension {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// `/editor/settings`

/// The longest script kept.
pub const SCRIPT_MAX: usize = 64 * 1024;
/// The most extensions in one record.
pub const EXTENSIONS_MAX: usize = 200;
/// The longest theme name.
pub const THEME_MAX: usize = 256;

/// The editor server of a record (`editor_server`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorServer {
    /// OSE from the pinned release (the default).
    #[default]
    CodeOse,
    /// The user's own Microsoft `code serve-web` (D10).
    Vscode,
    /// The owner's script, run once by the manager, naming a `serve-web`-compatible server.
    ManualScript,
}

impl EditorServer {
    /// The manager's runtime for this editor server.
    pub fn runtime(self) -> &'static str {
        match self {
            EditorServer::CodeOse => "ose",
            EditorServer::Vscode => "vsc",
            EditorServer::ManualScript => "script",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EditorServer::CodeOse => "code_ose",
            EditorServer::Vscode => "vscode",
            EditorServer::ManualScript => "manual_script",
        }
    }
}

/// What the server sends a node: the effective record without `default_ide`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeEditorSettings {
    pub editor_server: EditorServer,
    /// The owner's script; required for `manual_script`.
    #[serde(default)]
    pub script: Option<String>,
    /// The owner accepted the VS Code Server licence; required to install `vscode`.
    #[serde(default)]
    pub vscode_license_accepted: bool,
    #[serde(default)]
    pub extensions: Vec<EditorExtension>,
    /// `workbench.colorTheme` (SPEC FR-W6).
    #[serde(default)]
    pub theme: Option<String>,
    /// Further editor defaults, passed as the presets' `settings`.
    #[serde(default)]
    pub settings: Map<String, Value>,
}

/// Checks the parts of a record both the server and the node refuse: extension ids and versions,
/// the theme's length and characters, a script for `manual_script` and its size.
pub fn validate_parts(
    editor_server: EditorServer,
    script: Option<&str>,
    extensions: &[EditorExtension],
    theme: Option<&str>,
) -> Result<(), String> {
    if extensions.len() > EXTENSIONS_MAX {
        return Err(format!("at most {EXTENSIONS_MAX} extensions"));
    }
    for e in extensions {
        extension_spec(&e.id, e.version.as_deref()).map_err(|m| format!("{}: {m}", e.id))?;
    }
    if let Some(t) = theme {
        if t.trim().is_empty() || t.chars().count() > THEME_MAX || t.chars().any(char::is_control) {
            return Err(format!("theme must be 1 to {THEME_MAX} characters without control characters"));
        }
    }
    if let Some(s) = script {
        if s.len() > SCRIPT_MAX {
            return Err(format!("script must be at most {SCRIPT_MAX} bytes"));
        }
    }
    if editor_server == EditorServer::ManualScript && script.is_none_or(|s| s.trim().is_empty()) {
        return Err("manual_script needs a script".into());
    }
    Ok(())
}

impl NodeEditorSettings {
    /// See [`validate_parts`].
    pub fn validate(&self) -> Result<(), String> {
        validate_parts(self.editor_server, self.script.as_deref(), &self.extensions, self.theme.as_deref())
    }
}

/// Whether one field was applied, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldReport {
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl FieldReport {
    pub fn ok() -> Self {
        FieldReport { applied: true, reason: None }
    }

    pub fn failed(reason: impl Into<String>) -> Self {
        FieldReport { applied: false, reason: Some(reason.into()) }
    }
}

/// The fields of an [`ApplyReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyFields {
    pub editor_server: FieldReport,
    pub extensions: FieldReport,
    pub theme: FieldReport,
    pub settings: FieldReport,
}

/// What one apply did: when (ms since the epoch) and per field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub applied_at: i64,
    pub fields: ApplyFields,
}

impl ApplyReport {
    /// Every field failed with `reason`.
    pub fn all_failed(reason: impl Into<String>) -> Self {
        let r = FieldReport::failed(reason);
        ApplyReport {
            applied_at: now_ms(),
            fields: ApplyFields { editor_server: r.clone(), extensions: r.clone(), theme: r.clone(), settings: r },
        }
    }

    /// True when every field was applied.
    pub fn all_applied(&self) -> bool {
        let f = &self.fields;
        f.editor_server.applied && f.extensions.applied && f.theme.applied && f.settings.applied
    }
}

/// The answer of `GET /editor/settings`, and what the node's `editor-settings.json` holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorSettingsState {
    #[serde(default)]
    pub settings: Option<NodeEditorSettings>,
    #[serde(default)]
    pub applied: Option<ApplyReport>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
