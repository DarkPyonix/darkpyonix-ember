//! Editor defaults, their persisted apply results, and extension identifier validation.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The DarkPyonix theme extension (`extensions/vscode-darkpyonix-theme`, `publisher.name`). It is
/// in every extension set the server reads, saves or sends ([`with_theme_extension`], SPEC FR-W6).
pub const THEME_EXTENSION: &str = "DarkPyonix.vscode-darkpyonix-theme";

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
        && nums.iter().all(|n| !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit()));
    let rest_ok = rest.is_none_or(|r| {
        !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    });
    if v.len() > 64 || !nums_ok || !rest_ok {
        return Err("version must look like 1.2.3 or 1.2.3-pre.1".into());
    }
    Ok(format!("{id}@{v}"))
}

/// One extension of the manager's presets (`EditorExtension`): `publisher.name`, an optional
/// version, and the VSIX it installs from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorExtension {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The lower-case hex SHA-256 of a VSIX stored in the manager that this extension installs
    /// from (core FR-M10). Only the server sets it, for a node; a record from the API never
    /// carries one ([`validate_parts`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vsix: Option<String>,
}

/// `extensions` with [`THEME_EXTENSION`] first, exactly once (SPEC FR-W6: the theme cannot be
/// removed). The first entry naming the theme (ids compare without case) keeps its version and
/// VSIX; later entries naming it are dropped. The order of the others is kept.
pub fn with_theme_extension(extensions: Vec<EditorExtension>) -> Vec<EditorExtension> {
    let mut theme: Option<EditorExtension> = None;
    let mut rest = Vec::with_capacity(extensions.len());
    for extension in extensions {
        if extension.id.eq_ignore_ascii_case(THEME_EXTENSION) {
            if theme.is_none() {
                theme = Some(extension);
            }
        } else {
            rest.push(extension);
        }
    }
    let mut theme = theme.unwrap_or(EditorExtension { id: String::new(), version: None, vsix: None });
    theme.id = THEME_EXTENSION.to_string();
    let mut out = Vec::with_capacity(rest.len() + 1);
    out.push(theme);
    out.extend(rest);
    out
}

/// True for 64 lower-case hex digits, the form a SHA-256 takes on the wire and in the manager.
fn sha256_hex_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A VSIX the server sends a node with its settings (SPEC FR-W6 (3)): the extension id, the
/// lower-case hex SHA-256 of the bytes and the bytes. The node stores it in the DarkPyonix
/// manager (`PUT /api/editor/vsix/{sha256}`, core FR-M10).
#[derive(Clone, PartialEq, Eq)]
pub struct BundledVsix {
    pub id: String,
    pub sha256: String,
    pub data: Vec<u8>,
}

impl BundledVsix {
    /// `data` for extension `id`, with its SHA-256 computed.
    pub fn from_bytes(id: impl Into<String>, data: Vec<u8>) -> Self {
        let sha256 = hex::encode(Sha256::digest(&data));
        BundledVsix { id: id.into(), sha256, data }
    }

    /// Checks that the data is not empty, that `sha256` is 64 lower-case hex digits and that it
    /// is the SHA-256 of the data.
    pub fn verify(&self) -> Result<(), String> {
        if self.data.is_empty() {
            return Err(format!("{}: the VSIX is empty", self.id));
        }
        if !sha256_hex_ok(&self.sha256) {
            return Err(format!("{}: the VSIX hash must be 64 lower-case hex digits", self.id));
        }
        if hex::encode(Sha256::digest(&self.data)) != self.sha256 {
            return Err(format!("{}: the VSIX does not match its SHA-256 {}", self.id, self.sha256));
        }
        Ok(())
    }
}

/// The bytes are left out: a VSIX is large and says nothing in a log.
impl std::fmt::Debug for BundledVsix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BundledVsix")
            .field("id", &self.id)
            .field("sha256", &self.sha256)
            .field("data_len", &self.data.len())
            .finish()
    }
}

// ---------------------------------------------------------------------------------------------
// Settings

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
    /// The VSIX files sent with the settings (SPEC FR-W6 (3)). They travel on the work wire
    /// only (`EditorSettingsRecord.vsix`), never in JSON: the node stores them in the manager
    /// and keeps only the hashes its extensions name.
    #[serde(skip)]
    pub vsix: Vec<BundledVsix>,
}

/// Checks the parts of a record both the server and the node refuse: extension ids and versions,
/// the theme's length and characters, a script for `manual_script` and its size. An extension
/// with `vsix` set is refused: a record from the API never names a stored VSIX, only the server
/// does for a node ([`NodeEditorSettings::validate`]).
pub fn validate_parts(
    editor_server: EditorServer,
    script: Option<&str>,
    extensions: &[EditorExtension],
    theme: Option<&str>,
) -> Result<(), String> {
    if let Some(e) = extensions.iter().find(|e| e.vsix.is_some()) {
        return Err(format!("{}: vsix is set by the server only, not in a saved record", e.id));
    }
    check_parts(editor_server, script, extensions, theme)
}

/// [`validate_parts`] without the `vsix` refusal.
fn check_parts(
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
    /// What a node checks in the settings the server sent: [`validate_parts`], except that an
    /// extension may name a stored VSIX (the server sets it, SPEC FR-W6), whose hash must be 64
    /// lower-case hex digits; and every carried VSIX must match its hash.
    pub fn validate(&self) -> Result<(), String> {
        for e in &self.extensions {
            if e.vsix.as_deref().is_some_and(|h| !sha256_hex_ok(h)) {
                return Err(format!("{}: vsix must be 64 lower-case hex digits", e.id));
            }
        }
        for v in &self.vsix {
            v.verify()?;
        }
        check_parts(self.editor_server, self.script.as_deref(), &self.extensions, self.theme.as_deref())
    }
}

/// Whether one field was applied, and why not. `pending` marks a field kept to apply later (SPEC
/// FR-W6 (4): the VS Code server was never started, so the settings wait for its next launch,
/// shown as 대기); a pending field is not applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldReport {
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Left out of the JSON when false, so a report from before the field reads and writes the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

impl FieldReport {
    pub fn ok() -> Self {
        FieldReport { applied: true, reason: None, pending: false }
    }

    pub fn failed(reason: impl Into<String>) -> Self {
        FieldReport { applied: false, reason: Some(reason.into()), pending: false }
    }

    /// Kept to apply later, with why.
    pub fn pending(reason: impl Into<String>) -> Self {
        FieldReport { applied: false, reason: Some(reason.into()), pending: true }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(id: &str, version: Option<&str>, vsix: Option<&str>) -> EditorExtension {
        EditorExtension { id: id.into(), version: version.map(Into::into), vsix: vsix.map(Into::into) }
    }

    /// A version part goes up to VS Code's own limit, 2147483647: redhat.vscode-yaml on Open VSX is
    /// 2.1.2026122208 (seen 2026-12-23).
    #[test]
    fn fr_w4_a_version_part_may_have_ten_digits() {
        assert!(extension_spec("redhat.vscode-yaml", Some("2.1.2026122208")).is_ok());
        assert!(extension_spec("a.b", Some("1.2.12345678901")).is_err());
    }

    #[test]
    fn fr_w6_bundled_vsix_hashes_and_verifies() {
        let v = BundledVsix::from_bytes(THEME_EXTENSION, b"abc".to_vec());
        // SHA-256("abc").
        assert_eq!(v.sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(v.id, THEME_EXTENSION);
        assert!(v.verify().is_ok());

        let debug = format!("{v:?}");
        assert!(debug.contains(&v.sha256) && debug.contains("data_len: 3"), "{debug}");
        assert!(!debug.contains("[97"), "the bytes are not printed: {debug}");
    }

    #[test]
    fn fr_w6_bundled_vsix_refuses_a_wrong_hash() {
        let mut v = BundledVsix::from_bytes("a.b", b"abc".to_vec());
        v.data = b"abd".to_vec();
        assert!(v.verify().unwrap_err().contains("does not match"));
    }

    #[test]
    fn fr_w6_bundled_vsix_refuses_bad_hex_and_empty_data() {
        let good = BundledVsix::from_bytes("a.b", b"abc".to_vec());
        let upper = BundledVsix { sha256: good.sha256.to_uppercase(), ..good.clone() };
        assert!(upper.verify().unwrap_err().contains("lower-case hex"));
        let short = BundledVsix { sha256: good.sha256[..63].to_string(), ..good.clone() };
        assert!(short.verify().unwrap_err().contains("lower-case hex"));
        let not_hex = BundledVsix { sha256: "g".repeat(64), ..good.clone() };
        assert!(not_hex.verify().unwrap_err().contains("lower-case hex"));
        let empty = BundledVsix::from_bytes("a.b", Vec::new());
        assert!(empty.verify().unwrap_err().contains("empty"));
    }

    #[test]
    fn fr_w6_theme_extension_is_added_first_when_missing() {
        let out = with_theme_extension(vec![ext("a.b", None, None)]);
        assert_eq!(out, vec![ext(THEME_EXTENSION, None, None), ext("a.b", None, None)]);
        assert_eq!(with_theme_extension(Vec::new()), vec![ext(THEME_EXTENSION, None, None)]);
    }

    #[test]
    fn fr_w6_theme_extension_keeps_a_given_version_and_vsix_and_moves_it_first() {
        let sha = "a".repeat(64);
        let out = with_theme_extension(vec![
            ext("a.b", None, None),
            ext("darkpyonix.VSCODE-darkpyonix-theme", Some("0.0.2"), Some(&sha)),
            ext("c.d", Some("1.0.0"), None),
        ]);
        assert_eq!(
            out,
            vec![
                ext(THEME_EXTENSION, Some("0.0.2"), Some(&sha)),
                ext("a.b", None, None),
                ext("c.d", Some("1.0.0"), None),
            ]
        );
    }

    #[test]
    fn fr_w6_theme_extension_appears_exactly_once() {
        let out = with_theme_extension(vec![
            ext(THEME_EXTENSION, Some("0.0.2"), None),
            ext("a.b", None, None),
            ext(THEME_EXTENSION, Some("0.0.1"), None),
            ext("DARKPYONIX.vscode-darkpyonix-theme", None, None),
        ]);
        assert_eq!(out, vec![ext(THEME_EXTENSION, Some("0.0.2"), None), ext("a.b", None, None)]);
        assert_eq!(with_theme_extension(out.clone()), out);
    }

    #[test]
    fn fr_w6_validate_parts_refuses_an_extension_with_vsix() {
        let sha = "a".repeat(64);
        let err = validate_parts(EditorServer::CodeOse, None, &[ext("a.b", None, Some(&sha))], None).unwrap_err();
        assert!(err.contains("a.b") && err.contains("vsix"), "{err}");
        assert!(validate_parts(EditorServer::CodeOse, None, &[ext("a.b", None, None)], None).is_ok());
    }

    #[test]
    fn fr_w6_node_settings_may_name_a_vsix_the_server_sent() {
        let bundle = BundledVsix::from_bytes(THEME_EXTENSION, b"vsix".to_vec());
        let mut s = NodeEditorSettings {
            extensions: vec![ext(THEME_EXTENSION, None, Some(&bundle.sha256))],
            vsix: vec![bundle.clone()],
            ..Default::default()
        };
        assert!(s.validate().is_ok());

        s.extensions[0].vsix = Some("XYZ".into());
        assert!(s.validate().is_err());

        s.extensions[0].vsix = Some(bundle.sha256.clone());
        s.vsix[0].data = b"other".to_vec();
        assert!(s.validate().unwrap_err().contains("does not match"));
    }

    #[test]
    fn fr_w6_vsix_never_travels_in_json() {
        let s = NodeEditorSettings {
            vsix: vec![BundledVsix::from_bytes("a.b", b"abc".to_vec())],
            ..Default::default()
        };
        let json = serde_json::to_value(&s).unwrap();
        assert!(json.get("vsix").is_none(), "{json}");
        let back: NodeEditorSettings = serde_json::from_value(json).unwrap();
        assert!(back.vsix.is_empty());
    }

    #[test]
    fn fr_w6_pending_is_not_applied() {
        let p = FieldReport::pending("applied when VS Code next starts");
        assert!(!p.applied && p.pending);
        assert_eq!(p.reason.as_deref(), Some("applied when VS Code next starts"));
        assert!(!FieldReport::ok().pending && !FieldReport::failed("x").pending);

        let report = ApplyReport {
            applied_at: 1,
            fields: ApplyFields { editor_server: FieldReport::ok(), extensions: p, theme: FieldReport::ok(), settings: FieldReport::ok() },
        };
        assert!(!report.all_applied());

        // A report saved before `pending` existed reads as not pending.
        let old: FieldReport = serde_json::from_str(r#"{"applied":false,"reason":"x"}"#).unwrap();
        assert!(!old.pending);
    }
}

/// One extension of the user's VS Code, as its node reports it (SPEC FR-L31.14b (3)): the id and
/// version only, never the code, settings or install path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledExtension {
    pub id: String,
    pub version: String,
}

/// The ids and versions in VS Code's `~/.vscode/extensions/extensions.json` (an array of
/// `{identifier: {id}, version, location, ...}`); every other field is dropped.
pub fn parse_extensions_json(text: &str) -> serde_json::Result<Vec<InstalledExtension>> {
    #[derive(Deserialize)]
    struct Identifier {
        id: String,
    }
    #[derive(Deserialize)]
    struct Entry {
        identifier: Identifier,
        version: String,
    }
    let entries: Vec<Entry> = serde_json::from_str(text)?;
    Ok(entries.into_iter().map(|e| InstalledExtension { id: e.identifier.id, version: e.version }).collect())
}
