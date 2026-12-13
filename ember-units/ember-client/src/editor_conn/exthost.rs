//! Extension-host connection: bootstrap and the typed minimal subset of `extHost.protocol.ts`.
//!
//! **Bootstrap** (`remoteExtensionHost.ts` L146-180, `extensionHostProcess.ts` L330-394):
//! after the `ExtensionHost` handshake the server hands the socket to a freshly spawned Node
//! extension host. It sends the 1-byte regular message `Ready` (2); the renderer answers with the
//! JSON `IExtensionHostInitData`; the extension host answers `Initialized` (1). From then on every
//! regular message is an RPC message ([`crate::editor_conn::rpc`]). `Terminate` (3) asks it to exit
//! (`extensionHostProtocol.ts` L123-143).
//!
//! The extension host then blocks extension activation until the renderer has called
//! `ExtHostWorkspace.$initializeWorkspace` (`extHostExtensionService.ts` L218) and
//! `ExtHostConfiguration.$initializeConfiguration` (barrier in `extHostConfiguration.ts` L107-131,
//! awaited in `api/node/extHostExtensionService.ts` L179). Upstream those calls come from the
//! `MainThreadWorkspace` / `MainThreadConfiguration` constructors; here from [`bootstrap_calls`].
//!
//! **Minimal subset**: what Ember's editor core needs for SPEC FR-E2..E4 (diagnostics, CodeLens,
//! hover, inline completions) plus what the extension host needs to run at all. See the table in
//! `docs/design/EDITOR-CONNECTION.md` §4.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

use crate::editor_conn::connection::{ConnEvent, Connection};
use crate::editor_conn::management::{extension_id, RemoteAgentEnvironment};
use crate::editor_conn::rpc::{Arg, Reply, RpcEvent, RpcPeer};
use crate::editor_conn::uri::UriComponents;
use crate::editor_conn::{Error, Result};

/// `MessageType` bytes of `createMessageOfType` (extensionHostProtocol.ts L129-139).
pub const MSG_INITIALIZED: u8 = 1;
pub const MSG_READY: u8 = 2;
pub const MSG_TERMINATE: u8 = 3;

/// Proxy identifier names used below (resolved to numbers by [`crate::editor_conn::rpc_ids`]).
pub mod proxy {
    pub const EXT_HOST_COMMANDS: &str = "ExtHostCommands";
    pub const EXT_HOST_CONFIGURATION: &str = "ExtHostConfiguration";
    pub const EXT_HOST_DOCUMENTS_AND_EDITORS: &str = "ExtHostDocumentsAndEditors";
    pub const EXT_HOST_DOCUMENTS: &str = "ExtHostDocuments";
    pub const EXT_HOST_EDITORS: &str = "ExtHostEditors";
    pub const EXT_HOST_LANGUAGE_FEATURES: &str = "ExtHostLanguageFeatures";
    pub const EXT_HOST_EXTENSION_SERVICE: &str = "ExtHostExtensionService";
    pub const EXT_HOST_WORKSPACE: &str = "ExtHostWorkspace";
    pub const EXT_HOST_FILE_SYSTEM_INFO: &str = "ExtHostFileSystemInfo";
    pub const EXT_HOST_SEARCH: &str = "ExtHostSearch";
    pub const EXT_HOST_STORAGE: &str = "ExtHostStorage";
    pub const EXT_HOST_SECRET_STATE: &str = "ExtHostSecretState";
    pub const EXT_HOST_THEMING: &str = "ExtHostTheming";

    pub const MAIN_THREAD_COMMANDS: &str = "MainThreadCommands";
    pub const MAIN_THREAD_DIAGNOSTICS: &str = "MainThreadDiagnostics";
    pub const MAIN_THREAD_LANGUAGE_FEATURES: &str = "MainThreadLanguageFeatures";
    pub const MAIN_THREAD_STORAGE: &str = "MainThreadStorage";
    pub const MAIN_THREAD_WINDOW: &str = "MainThreadWindow";
    pub const MAIN_THREAD_WORKSPACE: &str = "MainThreadWorkspace";
    pub const MAIN_THREAD_EXTENSION_SERVICE: &str = "MainThreadExtensionService";
    pub const MAIN_THREAD_OUTPUT_SERVICE: &str = "MainThreadOutputService";
    pub const MAIN_THREAD_MESSAGE_SERVICE: &str = "MainThreadMessageService";
    pub const MAIN_THREAD_SEARCH: &str = "MainThreadSearch";
}

// ---- init data ------------------------------------------------------------------------------

/// Inputs for `IExtensionHostInitData` (extensionHostProtocol.ts L28-63), as
/// `RemoteExtensionHost._createExtHostInitData` (remoteExtensionHost.ts L206-262) fills it.
#[derive(Debug, Clone)]
pub struct InitDataParams {
    pub version: String,
    pub quality: Option<String>,
    /// Leave `None` unless it is the server's exact commit (the value returned by
    /// [`crate::editor_conn::handshake::verify_server`], i.e. [`crate::editor_conn::PINNED_COMMIT`]): on mismatch the
    /// extension host exits with `VersionMismatch` (extensionHostProcess.ts L340-347).
    pub commit: Option<String>,
    pub remote_authority: String,
    pub env: RemoteAgentEnvironment,
    pub workspace: Option<WorkspaceData>,
    /// `scanExtensions` result, passed through untouched.
    pub extensions: Vec<Value>,
    pub app_language: String,
    pub session_id: String,
    pub machine_id: String,
    /// `LogLevel`: 0 Off, 1 Trace, 2 Debug, 3 Info, 4 Warning, 5 Error.
    pub log_level: u8,
}

impl InitDataParams {
    pub fn to_json(&self) -> Value {
        let ids: Vec<Value> = self
            .extensions
            .iter()
            .filter_map(extension_id)
            .map(|id| json!({ "value": id, "_lower": id.to_lowercase() }))
            .collect();
        let mut init = json!({
            "version": self.version,
            "quality": self.quality,
            "parentPid": self.env.pid,
            "environment": {
                "isExtensionDevelopmentDebug": false,
                "appName": "Ember",
                "appHost": "desktop",
                "appRoot": self.env.app_root,
                "appLanguage": self.app_language,
                "isExtensionTelemetryLoggingOnly": false,
                "appUriScheme": "ember",
                "globalStorageHome": self.env.global_storage_home,
                "workspaceStorageHome": self.env.workspace_storage_home,
                "extensionLogLevel": [],
            },
            "workspace": self.workspace.as_ref().map(WorkspaceData::static_json),
            "extensions": {
                "versionId": 1,
                "allExtensions": self.extensions,
                "myExtensions": ids,
                "activationEvents": activation_events_map(&self.extensions),
            },
            "telemetryInfo": {
                "sessionId": self.session_id,
                "machineId": self.machine_id,
                "sqmId": "",
                "devDeviceId": self.machine_id,
                "firstSessionDate": "",
            },
            "logLevel": self.log_level,
            "loggers": [],
            "logsLocation": self.env.extension_host_logs_path,
            "autoStart": true,
            "remote": {
                "isRemote": true,
                "authority": self.remote_authority,
                "connectionData": null,
            },
            "consoleForward": { "includeStack": false, "logNative": false },
            // UIKind.Desktop = 1, Web = 2. Ember is a native client.
            "uiKind": 1,
        });
        if let Some(c) = &self.commit {
            init["commit"] = Value::from(c.as_str());
        }
        init
    }
}

/// `ImplicitActivationEvents.createActivationEventsMap` for the contribution points that matter
/// most. Upstream ~20 extension points register generators in the renderer
/// (`implicitActivationEvents.ts` L38-75); this covers commands, languages and views. Extensions
/// without `main`/`browser` get no entry.
pub fn activation_events_map(extensions: &[Value]) -> Value {
    let mut map = Map::new();
    for desc in extensions {
        if desc.get("main").is_none() && desc.get("browser").is_none() {
            continue;
        }
        let Some(id) = extension_id(desc) else { continue };
        let key = id.to_lowercase();
        let mut events: Vec<String> = desc
            .get("activationEvents")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        for e in events.iter_mut() {
            if e == "onUri" {
                *e = format!("onUri:{key}");
            }
        }
        if let Some(c) = desc.get("contributes") {
            for cmd in c.get("commands").map(as_list).unwrap_or_default() {
                if let Some(id) = cmd.get("command").and_then(Value::as_str) {
                    events.push(format!("onCommand:{id}"));
                }
            }
            for lang in c.get("languages").map(as_list).unwrap_or_default() {
                if let Some(id) = lang.get("id").and_then(Value::as_str) {
                    events.push(format!("onLanguage:{id}"));
                }
            }
            if let Some(views) = c.get("views").and_then(Value::as_object) {
                for list in views.values() {
                    for v in as_list(list) {
                        if let Some(id) = v.get("id").and_then(Value::as_str) {
                            events.push(format!("onView:{id}"));
                        }
                    }
                }
            }
        }
        if !events.is_empty() {
            map.insert(key, Value::from(events));
        }
    }
    Value::Object(map)
}

fn as_list(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

/// Wait for `Ready`, send the init data, wait for `Initialized`, then hand the connection to an
/// [`RpcPeer`]. Upstream allows 60 s for `Ready`.
pub async fn initialize(conn: Connection, init: &Value) -> Result<(RpcPeer, mpsc::UnboundedReceiver<RpcEvent>)> {
    let Connection { handle, mut events } = conn;
    let init_bytes = serde_json::to_vec(init)?;
    let fut = async {
        loop {
            match events.recv().await {
                Some(ConnEvent::Message(m)) if m == [MSG_READY] => handle.send(init_bytes.clone()),
                Some(ConnEvent::Message(m)) if m == [MSG_INITIALIZED] => return Ok(()),
                Some(ConnEvent::Message(m)) => {
                    tracing::warn!("editor-conn exthost: unexpected {}-byte message during init", m.len());
                }
                Some(ConnEvent::Lost(_)) | Some(ConnEvent::Disconnected) | None => return Err(Error::Closed),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), fut)
        .await
        .map_err(|_| Error::Timeout("extension host ready/initialized"))??;
    Ok(RpcPeer::start(handle, events))
}

/// Send `MSG_TERMINATE` without closing the socket yet so the extension host can finish
/// `deactivate()` (for example persisting storage updates) before disconnecting.
pub fn send_terminate(peer_conn: &crate::editor_conn::connection::ConnectionHandle) {
    peer_conn.send(vec![MSG_TERMINATE]);
}

/// Ask the extension host to exit (`RemoteExtensionHost.disconnect`) and close the socket.
pub fn terminate(peer_conn: &crate::editor_conn::connection::ConnectionHandle) {
    send_terminate(peer_conn);
    peer_conn.close();
}

// ---- shared DTOs ----------------------------------------------------------------------------

/// `IRange`: 1-based lines, 1-based UTF-16 columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Range {
    pub start_line_number: u32,
    pub start_column: u32,
    pub end_line_number: u32,
    pub end_column: u32,
}

/// `IPosition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub line_number: u32,
    pub column: u32,
}

/// `ISelection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub selection_start_line_number: u32,
    pub selection_start_column: u32,
    pub position_line_number: u32,
    pub position_column: u32,
}

/// `IWorkspaceData` (extHost.protocol.ts L112): `IStaticWorkspaceData` + folders.
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceData {
    pub id: String,
    pub name: String,
    pub folders: Vec<WorkspaceFolder>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceFolder {
    pub uri: UriComponents,
    pub name: String,
    pub index: u32,
}

impl WorkspaceData {
    /// The `IStaticWorkspaceData` part used in the init data.
    pub fn static_json(&self) -> Value {
        json!({ "id": self.id, "name": self.name, "configuration": null })
    }
}

/// `IMarkerData` (platform/markers/common/markers.ts). Severity: 1 Hint, 2 Info, 4 Warning, 8 Error.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkerData {
    #[serde(default)]
    pub code: Option<Value>,
    pub severity: u8,
    pub message: String,
    #[serde(default)]
    pub source: Option<String>,
    pub start_line_number: u32,
    pub start_column: u32,
    pub end_line_number: u32,
    pub end_column: u32,
    #[serde(default)]
    pub model_version_id: Option<i64>,
    #[serde(default)]
    pub related_information: Option<Value>,
    /// `MarkerTag`: 1 Unnecessary, 2 Deprecated.
    #[serde(default)]
    pub tags: Option<Vec<u8>>,
}

/// `IDocumentFilterDto` (extHost.protocol.ts L438-446).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFilter {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub scheme: Option<String>,
    /// `string | IRelativePattern` (`{ baseUri, pattern }`).
    #[serde(default)]
    pub pattern: Option<Value>,
    #[serde(default)]
    pub exclusive: Option<bool>,
    #[serde(default)]
    pub notebook_type: Option<String>,
}

/// `SemanticTokensLegend` (`languages.ts`, sent with `$registerDocumentSemanticTokensProvider`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokensLegend {
    #[serde(default)]
    pub token_types: Vec<String>,
    #[serde(default)]
    pub token_modifiers: Vec<String>,
}

// ---- Ember → extension host -----------------------------------------------------------------

/// One outgoing call: target proxy, method, positional args, whether a cancellation token is
/// implied (`…WithCancellation` message type).
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub proxy: &'static str,
    pub method: &'static str,
    pub args: Vec<Arg>,
    pub cancellable: bool,
}

impl Call {
    pub(crate) fn new(proxy: &'static str, method: &'static str, args: Vec<Arg>) -> Self {
        Self { proxy, method, args, cancellable: false }
    }
    pub(crate) fn cancellable(mut self) -> Self {
        self.cancellable = true;
        self
    }

    pub fn start(self, peer: &RpcPeer) -> Result<crate::editor_conn::rpc::PendingCall> {
        peer.start_call(self.proxy, self.method, self.args, self.cancellable)
    }
}

pub(crate) fn j<T: Serialize>(v: &T) -> Arg {
    Arg::Json(serde_json::to_value(v).unwrap_or(Value::Null))
}

/// Calls that must precede extension activation (see module docs):
/// `ExtHostConfigurationShape.$initializeConfiguration(data)` (extHost.protocol.ts L2378),
/// `ExtHostWorkspaceShape.$initializeWorkspace(workspace | null, trusted)` (L2510) and the colour
/// theme kind `MainThreadTheming`'s constructor sends (FR-L31.43).
pub fn bootstrap_calls(workspace: Option<&WorkspaceData>, trusted: bool, configuration: &Value, color_theme_dark: bool) -> Vec<Call> {
    vec![
        Call::new(proxy::EXT_HOST_CONFIGURATION, "$initializeConfiguration", vec![Arg::Json(configuration.clone())]),
        Call::new(
            proxy::EXT_HOST_WORKSPACE,
            "$initializeWorkspace",
            vec![workspace.map(j).unwrap_or(Arg::Json(Value::Null)), Arg::Json(Value::Bool(trusted))],
        ),
        color_theme_call(color_theme_dark),
    ]
}

/// The theme type selector Code-OSS's `getThemeTypeSelector` gives a dark or a light colour
/// theme (FR-L31.43).
pub fn theme_kind(dark: bool) -> &'static str {
    if dark { "vs-dark" } else { "vs" }
}

/// `ExtHostThemingShape.$onColorThemeChange(kind)`: what `MainThreadTheming` sends when it is made
/// and at each theme change (FR-L31.43).
pub fn color_theme_call(dark: bool) -> Call {
    Call::new(proxy::EXT_HOST_THEMING, "$onColorThemeChange", vec![Arg::Json(Value::String(theme_kind(dark).into()))])
}

/// One language override block of a settings file: `"[rust]": { "editor.tabSize": 2 }`, or
/// `"[javascript][typescript]"` with two identifiers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigOverride {
    pub identifiers: Vec<String>,
    /// Dotted keys and their values inside the block.
    pub values: Vec<(String, Value)>,
}

/// The settings of one scope (defaults, user, remote or workspace) as dotted keys, plus its
/// language override blocks. It becomes one `IConfigurationModel` (configuration.ts L209-220).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConfigModel {
    pub values: Vec<(String, Value)>,
    pub overrides: Vec<ConfigOverride>,
}

impl ConfigModel {
    /// A model of plain keys with no override blocks.
    pub fn from_values(values: Vec<(String, Value)>) -> Self {
        Self { values, overrides: Vec::new() }
    }

    /// The key Code-OSS writes an override block under: `[rust]`, `[javascript][typescript]`.
    pub fn override_key(identifiers: &[String]) -> String {
        identifiers.iter().map(|i| format!("[{i}]")).collect()
    }

    /// `IConfigurationModel`: `contents` nests dotted keys (as `toValuesTree` does), `keys` lists
    /// them flat, and every override block appears three times as upstream's parser leaves it: its
    /// own key in `keys`, its raw object in `contents`, and a nested entry in `overrides`
    /// (`configurationModels.ts` `ConfigurationModelParser.doParseRaw` and `toOverrides`).
    pub fn to_json(&self) -> Value {
        let mut contents = nested_contents(&self.values);
        let mut keys: Vec<String> = self.values.iter().map(|(k, _)| k.clone()).collect();
        let mut overrides = Vec::new();
        for o in &self.overrides {
            let key = Self::override_key(&o.identifiers);
            let raw: Map<String, Value> = o.values.iter().cloned().collect();
            contents.insert(key.clone(), Value::Object(raw));
            keys.push(key);
            let inner_keys: Vec<&str> = o.values.iter().map(|(k, _)| k.as_str()).collect();
            overrides.push(json!({
                "identifiers": o.identifiers,
                "keys": inner_keys,
                "contents": nested_contents(&o.values),
            }));
        }
        json!({ "contents": contents, "keys": keys, "overrides": overrides })
    }
}

fn insert_path(obj: &mut Map<String, Value>, parts: &[&str], v: Value) {
    match parts {
        [] => {}
        [last] => {
            obj.insert((*last).to_owned(), v);
        }
        [head, rest @ ..] => {
            let child = obj.entry((*head).to_owned()).or_insert_with(|| Value::Object(Map::new()));
            if !child.is_object() {
                *child = Value::Object(Map::new());
            }
            if let Some(m) = child.as_object_mut() {
                insert_path(m, rest, v);
            }
        }
    }
}

/// Dotted keys as the nested object `ConfigurationModel.contents` holds.
fn nested_contents(entries: &[(String, Value)]) -> Map<String, Value> {
    let mut contents = Map::new();
    for (k, v) in entries {
        let parts: Vec<&str> = k.split('.').collect();
        insert_path(&mut contents, &parts, v.clone());
    }
    contents
}

/// `IConfigurationInitData` (extHost.protocol.ts L116) from defaults + user settings. Values are
/// nested objects keyed by dotted paths split on `.` (as `ConfigurationModel.contents`).
pub fn configuration_init_data(defaults: &[(String, Value, Option<u8>)], user: &[(String, Value)]) -> Value {
    let default_entries: Vec<(String, Value)> = defaults.iter().map(|(k, v, _)| (k.clone(), v.clone())).collect();
    let scopes: Vec<(String, Option<u8>)> = defaults.iter().map(|(k, _, s)| (k.clone(), *s)).collect();
    configuration_data(
        &ConfigModel::from_values(default_entries),
        &scopes,
        &ConfigModel::from_values(user.to_vec()),
        &ConfigModel::default(),
        &ConfigModel::default(),
    )
}

/// `IConfigurationInitData` with every scope Ember fills (FR-L31.17): `defaults` (contributed and
/// Ember's own), `userLocal` (the client's settings.json), `userRemote` (the server's Machine
/// settings.json) and `workspace` (`.vscode/settings.json`). `policy`, `application` and `folders`
/// stay empty: Ember has no policy file, no application-scoped profile and one workspace folder,
/// whose settings are the workspace model. The extension host merges them itself in upstream's
/// order (`Configuration.parse`, configurationModels.ts L1163).
pub fn configuration_data(
    defaults: &ConfigModel,
    scopes: &[(String, Option<u8>)],
    user_local: &ConfigModel,
    user_remote: &ConfigModel,
    workspace: &ConfigModel,
) -> Value {
    let empty = ConfigModel::default().to_json();
    let scopes: Vec<Value> = scopes.iter().map(|(k, s)| json!([k, s])).collect();
    json!({
        "defaults": defaults.to_json(),
        "policy": empty,
        "application": empty,
        "userLocal": user_local.to_json(),
        "userRemote": user_remote.to_json(),
        "workspace": workspace.to_json(),
        "folders": [],
        "configurationScopes": scopes,
    })
}

/// `ExtHostConfigurationShape.$acceptConfigurationChanged(data, change)` (extHost.protocol.ts
/// L2379). `data` is the whole new `IConfigurationInitData`; `change` is `IConfigurationChange`
/// (configuration.ts L63-66): the plain keys that changed, and per language identifier the keys
/// that changed inside its override blocks. The extension host replaces its configuration with
/// `data` and fires `onDidChangeConfiguration` from `change` (extHostConfiguration.ts L160-165).
pub fn accept_configuration_changed(data: &Value, keys: &[String], overrides: &[(String, Vec<String>)]) -> Call {
    let overrides: Vec<Value> = overrides.iter().map(|(id, keys)| json!([id, keys])).collect();
    Call::new(
        proxy::EXT_HOST_CONFIGURATION,
        "$acceptConfigurationChanged",
        vec![Arg::Json(data.clone()), Arg::Json(json!({ "keys": keys, "overrides": overrides }))],
    )
}

/// `ExtHostStorageShape.$acceptValue(shared, extensionId, value)` (extHost.protocol.ts L3596).
/// Pushes a storage update from another window/session into this extension host's memento cache.
pub fn accept_storage_value(shared: bool, extension_id: &str, value: &str) -> Call {
    Call::new(
        proxy::EXT_HOST_STORAGE,
        "$acceptValue",
        vec![
            Arg::Json(Value::Bool(shared)),
            Arg::Json(Value::String(extension_id.to_owned())),
            Arg::Json(Value::String(value.to_owned())),
        ],
    )
}

/// `ExtHostSecretStateShape.$onDidChangePassword({ extensionId, key })` (extHost.protocol.ts L2589).
/// Tells the extension host that a secret changed, which fires `context.secrets.onDidChange`.
pub fn secret_changed(extension_id: &str, key: &str) -> Call {
    Call::new(
        proxy::EXT_HOST_SECRET_STATE,
        "$onDidChangePassword",
        vec![Arg::Json(json!({ "extensionId": extension_id, "key": key }))],
    )
}

/// Collect `(key, default, scope)` from extensions' `contributes.configuration`.
/// `ConfigurationScope`: 1 application, 2 machine, 3 application-machine, 4 window (default),
/// 5 resource, 6 language-overridable, 7 machine-overridable.
pub fn contributed_configuration_defaults(extensions: &[Value]) -> Vec<(String, Value, Option<u8>)> {
    let mut out = Vec::new();
    for desc in extensions {
        let Some(cfg) = desc.get("contributes").and_then(|c| c.get("configuration")) else { continue };
        for section in as_list(cfg) {
            let Some(props) = section.get("properties").and_then(Value::as_object) else { continue };
            for (key, schema) in props {
                let scope = schema.get("scope").and_then(Value::as_str).map(|s| match s {
                    "application" => 1,
                    "machine" => 2,
                    "application-machine" => 3,
                    "resource" => 5,
                    "language-overridable" => 6,
                    "machine-overridable" => 7,
                    _ => 4,
                });
                let default = schema.get("default").cloned().unwrap_or(Value::Null);
                out.push((key.clone(), default, scope));
            }
        }
    }
    out
}

/// `ExtHostExtensionService.$activateByEvent(activationEvent, ActivationKind.Normal)`
/// (extHost.protocol.ts L2609; `ActivationKind.Normal = 0`, `services/extensions/common/extensions.ts` L383-386).
/// Ember must send `onLanguage:<id>` when a document of that language opens and
/// `onCommand:<id>` before executing a contributed command (upstream: `languageService.ts` L289,
/// `abstractExtensionService.activateByEvent`).
pub fn activate_by_event(event: &str) -> Call {
    Call::new(proxy::EXT_HOST_EXTENSION_SERVICE, "$activateByEvent", vec![Arg::Json(event.into()), Arg::Json(0.into())])
}

/// `IModelAddedData` (extHost.protocol.ts L2390-2398).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelAddedData {
    pub uri: UriComponents,
    pub version_id: u64,
    pub lines: Vec<String>,
    #[serde(rename = "EOL")]
    pub eol: String,
    pub language_id: String,
    pub is_dirty: bool,
    pub encoding: String,
}

/// `ITextEditorAddData` (extHost.protocol.ts L2411-2418). `options` is
/// `IResolvedTextEditorConfiguration`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextEditorAddData {
    pub id: String,
    pub document_uri: UriComponents,
    pub options: Value,
    pub selections: Vec<Selection>,
    pub visible_ranges: Vec<Range>,
    /// `EditorGroupColumn`: 0-based view column, or `None`.
    pub editor_position: Option<i32>,
}

/// `IDocumentsAndEditorsDelta` (extHost.protocol.ts L2453-2459).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentsAndEditorsDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_documents: Option<Vec<UriComponents>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_documents: Option<Vec<ModelAddedData>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_editors: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_editors: Option<Vec<TextEditorAddData>>,
    /// `Some(None)` = no active editor; `None` = unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_active_editor: Option<Option<String>>,
}

/// `$acceptDocumentsAndEditorsDelta(delta)` (extHost.protocol.ts L2462).
pub fn accept_documents_and_editors_delta(delta: &DocumentsAndEditorsDelta) -> Call {
    Call::new(proxy::EXT_HOST_DOCUMENTS_AND_EDITORS, "$acceptDocumentsAndEditorsDelta", vec![j(delta)])
}

/// `ITextEditorConfiguration` defaults for `TextEditorAddData::options`.
pub fn default_editor_options(tab_size: u32, insert_spaces: bool) -> Value {
    // TextEditorCursorStyle.Line = 1, RenderLineNumbersType.On = 1
    editor_options(tab_size, tab_size, insert_spaces)
}

/// The resolved options of an editor with its own tab size, indent size and `insertSpaces`
/// (`IResolvedTextEditorConfiguration`).
pub fn editor_options(tab_size: u32, indent_size: u32, insert_spaces: bool) -> Value {
    json!({ "tabSize": tab_size, "indentSize": indent_size, "originalIndentSize": indent_size, "insertSpaces": insert_spaces, "cursorStyle": 1, "lineNumbers": 1 })
}

/// `ExtHostEditors.$acceptEditorPropertiesChanged(id, { options, selections: null, visibleRanges: null })`
/// (extHost.protocol.ts L2437, L2448): the editor's options changed, as when the person picks another
/// indentation.
pub fn accept_editor_options_changed(editor_id: &str, options: Value) -> Call {
    let data = json!({ "options": options, "selections": null, "visibleRanges": null });
    Call::new(proxy::EXT_HOST_EDITORS, "$acceptEditorPropertiesChanged", vec![Arg::Json(editor_id.into()), Arg::Json(data)])
}

/// `ExtHostDocuments.$acceptModelChanged(uri, ISerializedModelContentChangedEvent, isDirty)`
/// (extHost.protocol.ts L2404; `ExtHostDocumentsShape` L2399-2405 also holds the three below).
pub fn accept_model_changed(uri: &UriComponents, event: &crate::editor_conn::document::ModelContentChangedEvent, is_dirty: bool) -> Call {
    Call::new(
        proxy::EXT_HOST_DOCUMENTS,
        "$acceptModelChanged",
        vec![j(uri), j(event), Arg::Json(Value::Bool(is_dirty))],
    )
}

pub fn accept_model_saved(uri: &UriComponents) -> Call {
    Call::new(proxy::EXT_HOST_DOCUMENTS, "$acceptModelSaved", vec![j(uri)])
}

pub fn accept_dirty_state_changed(uri: &UriComponents, is_dirty: bool) -> Call {
    Call::new(proxy::EXT_HOST_DOCUMENTS, "$acceptDirtyStateChanged", vec![j(uri), Arg::Json(is_dirty.into())])
}

/// `$acceptModelLanguageChanged(strURL, newLanguageId)` (extHost.protocol.ts L2400): the extension
/// host treats it as remove + add of the document under the new language id.
pub fn accept_model_language_changed(uri: &UriComponents, language_id: &str) -> Call {
    Call::new(proxy::EXT_HOST_DOCUMENTS, "$acceptModelLanguageChanged", vec![j(uri), Arg::Json(language_id.into())])
}

/// `$acceptEncodingChanged(strURL, encoding)` (extHost.protocol.ts L2403), `encoding` a Code-OSS
/// encoding id such as `utf16le`.
pub fn accept_encoding_changed(uri: &UriComponents, encoding: &str) -> Call {
    Call::new(proxy::EXT_HOST_DOCUMENTS, "$acceptEncodingChanged", vec![j(uri), Arg::Json(encoding.into())])
}

/// `$provideHover(handle, resource, position, context | undefined, token)` → `HoverWithId | undefined`
/// (extHost.protocol.ts L2963; `$releaseHover(handle, id)` L2964).
pub fn provide_hover(handle: i64, uri: &UriComponents, pos: Position) -> Call {
    Call::new(proxy::EXT_HOST_LANGUAGE_FEATURES, "$provideHover", vec![Arg::Json(handle.into()), j(uri), j(&pos), Arg::Undefined])
        .cancellable()
}

/// `$provideEvaluatableExpression(handle, resource, position, token)` →
/// `IEvaluatableExpression | undefined` (`{ range: IRange, expression?: string }`), the debug
/// hover's expression (FR-L31.42).
pub fn provide_evaluatable_expression(handle: i64, uri: &UriComponents, pos: Position) -> Call {
    Call::new(proxy::EXT_HOST_LANGUAGE_FEATURES, "$provideEvaluatableExpression", vec![Arg::Json(handle.into()), j(uri), j(&pos)])
        .cancellable()
}

pub fn release_hover(handle: i64, id: i64) -> Call {
    Call::new(proxy::EXT_HOST_LANGUAGE_FEATURES, "$releaseHover", vec![Arg::Json(handle.into()), Arg::Json(id.into())])
}

/// `$provideCodeLenses(handle, resource, token)` → `ICodeLensListDto | undefined`
/// (extHost.protocol.ts L2956; `$resolveCodeLens` L2957, `$releaseCodeLenses` L2958).
pub fn provide_code_lenses(handle: i64, uri: &UriComponents) -> Call {
    Call::new(proxy::EXT_HOST_LANGUAGE_FEATURES, "$provideCodeLenses", vec![Arg::Json(handle.into()), j(uri)]).cancellable()
}

/// `$resolveCodeLens(handle, ICodeLensDto, token)`; pass the lens exactly as received (with its
/// `cacheId`).
pub fn resolve_code_lens(handle: i64, lens: &Value) -> Call {
    Call::new(proxy::EXT_HOST_LANGUAGE_FEATURES, "$resolveCodeLens", vec![Arg::Json(handle.into()), Arg::Json(lens.clone())])
        .cancellable()
}

/// `$releaseCodeLenses(handle, cacheId)`: required, or the extension host leaks the list.
pub fn release_code_lenses(handle: i64, cache_id: i64) -> Call {
    Call::new(proxy::EXT_HOST_LANGUAGE_FEATURES, "$releaseCodeLenses", vec![Arg::Json(handle.into()), Arg::Json(cache_id.into())])
}

/// `$provideFoldingRanges(handle, resource, context, token)` → `IFoldingRangeDto[] | undefined`
/// (extHost.protocol.ts, `Eb.from` converts 0-based provider lines to 1-based `{ start, end, kind? }`).
pub fn provide_folding_ranges(handle: i64, uri: &UriComponents) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$provideFoldingRanges",
        vec![Arg::Json(handle.into()), j(uri), Arg::Json(json!({}))],
    )
    .cancellable()
}

/// `$provideDocumentSemanticTokens(handle, resource, previousResultId, token)` → `VSBuffer | null`
/// (`Reply::Buffer`, little-endian u32 words: `id`, `kind` (`1` = full), `data_len`, then 5-tuples).
pub fn provide_document_semantic_tokens(handle: i64, uri: &UriComponents, previous_result_id: i64) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$provideDocumentSemanticTokens",
        vec![Arg::Json(handle.into()), j(uri), Arg::Json(previous_result_id.into())],
    )
    .cancellable()
}

/// `$releaseDocumentSemanticTokens(handle, semanticColoringResultId)` to free the previous result in the extension host.
pub fn release_document_semantic_tokens(handle: i64, result_id: i64) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$releaseDocumentSemanticTokens",
        vec![Arg::Json(handle.into()), Arg::Json(result_id.into())],
    )
}

/// `InlineCompletionContext` (languages.ts L767-795).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineCompletionContext {
    /// 0 Automatic, 1 Explicit.
    pub trigger_kind: u8,
    pub selected_suggestion_info: Option<Value>,
    pub request_uuid: String,
    pub include_inline_edits: bool,
    pub include_inline_completions: bool,
    pub request_issued_date_time: f64,
    pub earliest_shown_date_time: f64,
}

/// `$provideInlineCompletions(handle, resource, position, context, token)` (extHost.protocol.ts
/// L2995; `$handleInlineCompletionDidShow` L2996, `…EndOfLifetime` L2998, `$freeInlineCompletionsList` L3000) →
/// `IdentifiableInlineCompletions | undefined` (`{ items: [{ insertText, range?, command?, pid,
/// idx, … }], pid, languageId, … }`).
pub fn provide_inline_completions(handle: i64, uri: &UriComponents, pos: Position, ctx: &InlineCompletionContext) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$provideInlineCompletions",
        vec![Arg::Json(handle.into()), j(uri), j(&pos), j(ctx)],
    )
    .cancellable()
}

pub fn handle_inline_completion_did_show(handle: i64, pid: i64, idx: i64, updated_insert_text: &str) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$handleInlineCompletionDidShow",
        vec![Arg::Json(handle.into()), Arg::Json(pid.into()), Arg::Json(idx.into()), Arg::Json(updated_insert_text.into())],
    )
}

/// `$handleInlineCompletionEndOfLifetime(handle, pid, idx, reason)`; `reason.kind`: 0 Accepted
/// (`alternativeAction`), 1 Rejected, 2 Ignored (`userTypingDisagreed`, `supersededBy?`).
pub fn handle_inline_completion_end_of_lifetime(handle: i64, pid: i64, idx: i64, reason: Value) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$handleInlineCompletionEndOfLifetime",
        vec![Arg::Json(handle.into()), Arg::Json(pid.into()), Arg::Json(idx.into()), Arg::Json(reason)],
    )
}

/// `$freeInlineCompletionsList(handle, pid, { kind })`, kind ∈ lostRace | tokenCancellation |
/// other | empty | notTaken. Required to release the list in the extension host.
pub fn free_inline_completions_list(handle: i64, pid: i64, kind: &str) -> Call {
    Call::new(
        proxy::EXT_HOST_LANGUAGE_FEATURES,
        "$freeInlineCompletionsList",
        vec![Arg::Json(handle.into()), Arg::Json(pid.into()), Arg::Json(json!({ "kind": kind }))],
    )
}

/// `ExtHostCommands.$executeContributedCommand(id, ...args)` (extHost.protocol.ts L2373), e.g. the `command` of an accepted
/// inline completion or a clicked CodeLens.
pub fn execute_contributed_command(id: &str, args: &[Value]) -> Call {
    let mut a = vec![Arg::Json(id.into())];
    a.extend(args.iter().cloned().map(Arg::Json));
    Call::new(proxy::EXT_HOST_COMMANDS, "$executeContributedCommand", a)
}

// ---- extension host → Ember -----------------------------------------------------------------

pub(crate) fn arg_json(args: &[Arg], i: usize) -> Value {
    args.get(i).and_then(Arg::as_json).cloned().unwrap_or(Value::Null)
}

/// The reply or rejection of a request: what [`RpcPeer::respond`] takes.
pub type ReplyResult = std::result::Result<Reply, Option<Value>>;

/// The reply Ember gives to `MainThread*` calls it does not implement, chosen per method from the
/// coverage ledger (SPEC FR-E9, Q-E8 (c), [`crate::editor_conn::coverage::answer`]): the ledger's `answer` (for
/// example `MainThreadWindow.$getInitialState`, `MainThreadWorkspace.$checkExists` when no session
/// searches, the `MainThreadPower` constants of Code-OSS's browser power service), its `error` as a
/// rejected call (`MainThreadAuthentication.$getSession`, as Code-OSS rejects for a provider that is
/// not registered), else `[]` for a declared array result and `undefined` otherwise. A request with
/// no known proxy is answered `undefined`.
pub fn default_reply(proxy: Option<&str>, method: &str) -> ReplyResult {
    match proxy.map_or(crate::editor_conn::coverage::Answer::Undefined, |p| crate::editor_conn::coverage::answer(p, method)) {
        crate::editor_conn::coverage::Answer::Undefined => Ok(Reply::Empty),
        crate::editor_conn::coverage::Answer::Value(v) => Ok(Reply::Json(v)),
        crate::editor_conn::coverage::Answer::Error(message) => Err(Some(crate::editor_conn::rpc::js_error("Error", &message))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l31_43_theme_kind_is_vs_dark_or_vs() {
        assert_eq!(theme_kind(true), "vs-dark");
        assert_eq!(theme_kind(false), "vs");
        let call = color_theme_call(true);
        assert_eq!((call.proxy, call.method), ("ExtHostTheming", "$onColorThemeChange"));
        assert_eq!(call.args, vec![Arg::Json(Value::String("vs-dark".into()))]);
    }

    #[test]
    fn fr_l31_43_bootstrap_tells_the_host_the_colour_theme() {
        for dark in [true, false] {
            let calls = bootstrap_calls(None, true, &Value::Null, dark);
            let names: Vec<_> = calls.iter().map(|c| c.method).collect();
            assert_eq!(names, vec!["$initializeConfiguration", "$initializeWorkspace", "$onColorThemeChange"]);
            assert_eq!(calls[2], color_theme_call(dark));
        }
    }
    use crate::editor_conn::rpc::IncomingRequest;

    fn req(proxy: &'static str, method: &str, args: Value) -> IncomingRequest {
        IncomingRequest {
            req: 1,
            rpc_id: crate::editor_conn::rpc_ids::id_of(proxy).unwrap(),
            proxy: Some(proxy),
            method: method.into(),
            args: args.as_array().unwrap().iter().cloned().map(Arg::Json).collect(),
            cancellable: false,
        }
    }

    // FR-L31.7: the language and encoding changes are the ExtHostDocuments calls of the pinned commit.
    #[test]
    fn fr_l31_7_language_and_encoding_change_calls() {
        let uri = UriComponents::remote("h", "/w/a.txt");
        let c = accept_model_language_changed(&uri, "markdown");
        assert_eq!((c.proxy, c.method), ("ExtHostDocuments", "$acceptModelLanguageChanged"));
        assert_eq!(c.args[0].as_json().unwrap()["path"], "/w/a.txt");
        assert_eq!(c.args[1], Arg::Json(json!("markdown")));
        let c = accept_encoding_changed(&uri, "utf16le");
        assert_eq!((c.proxy, c.method), ("ExtHostDocuments", "$acceptEncodingChanged"));
        assert_eq!(c.args[1], Arg::Json(json!("utf16le")));
        assert!(crate::editor_conn::rpc_ids::id_of(c.proxy).is_some());
    }

    fn decode_selector(v: Vec<Value>) -> Vec<DocumentFilter> {
        serde_json::from_value(Value::Array(v)).unwrap()
    }

    #[test]
    fn parses_change_many() {
        use crate::editor_conn::actors::generated::main_thread_diagnostics::ChangeManyArgs;
        let r = req(
            proxy::MAIN_THREAD_DIAGNOSTICS,
            "$changeMany",
            json!(["rustc", [[{"$mid":1,"scheme":"vscode-remote","authority":"h","path":"/w/a.rs"},
                [{"severity":8,"message":"mismatched types","startLineNumber":3,"startColumn":5,"endLineNumber":3,"endColumn":9,"source":"rustc"}]],
                [{"$mid":1,"scheme":"vscode-remote","authority":"h","path":"/w/b.rs"}, null]]]),
        );
        let args = ChangeManyArgs::decode(&r.args).unwrap();
        let entries: Vec<(UriComponents, Option<Vec<MarkerData>>)> = serde_json::from_value(Value::Array(args.entries)).unwrap();
        assert_eq!(args.owner, "rustc");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].1.as_ref().unwrap()[0].start_column, 5);
        assert!(entries[1].1.is_none());
    }

    #[test]
    fn parses_hover_registration() {
        use crate::editor_conn::actors::generated::main_thread_language_features::RegisterHoverProviderArgs;
        let r = req(
            proxy::MAIN_THREAD_LANGUAGE_FEATURES,
            "$registerHoverProvider",
            json!([4, [{"$serialized":true,"language":"rust","scheme":"vscode-remote"}]]),
        );
        let args = RegisterHoverProviderArgs::decode(&r.args).unwrap();
        assert_eq!(args.handle, 4);
        assert_eq!(
            decode_selector(args.selector),
            vec![DocumentFilter {
                language: Some("rust".into()),
                scheme: Some("vscode-remote".into()),
                pattern: None,
                exclusive: None,
                notebook_type: None,
            }]
        );
    }

    #[test]
    fn fr_e7_parses_text_search_registration_and_matches() {
        use crate::editor_conn::actors::generated::main_thread_search::{HandleTextMatchArgs, RegisterTextSearchProviderArgs, UnregisterProviderArgs};
        let r = req(proxy::MAIN_THREAD_SEARCH, "$registerTextSearchProvider", json!([1, "vscode-remote"]));
        let args = RegisterTextSearchProviderArgs::decode(&r.args).unwrap();
        assert_eq!((args.handle, args.scheme.as_str()), (1, "vscode-remote"));
        let r = req(proxy::MAIN_THREAD_SEARCH, "$unregisterProvider", json!([1]));
        assert_eq!(UnregisterProviderArgs::decode(&r.args).unwrap().handle, 1);
        let r = req(
            proxy::MAIN_THREAD_SEARCH,
            "$handleTextMatch",
            json!([1, 3, [{"resource": {"$mid": 1, "scheme": "vscode-remote", "authority": "h", "path": "/w/a.rs"},
                "results": [{"previewText": "foo", "rangeLocations": [{
                    "source": {"startLineNumber": 0, "startColumn": 0, "endLineNumber": 0, "endColumn": 3},
                    "preview": {"startLineNumber": 0, "startColumn": 0, "endLineNumber": 0, "endColumn": 3}}]}]}]]),
        );
        let args = HandleTextMatchArgs::decode(&r.args).unwrap();
        let matches = crate::editor_conn::search::parse_file_matches(&Value::Array(args.data)).unwrap();
        assert_eq!((args.handle, args.session), (1, 3));
        assert_eq!(matches[0].matches[0].preview_text, "foo");
    }

    #[test]
    fn hover_call_is_cancellable_with_undefined_context() {
        let c = provide_hover(4, &UriComponents::remote("h", "/w/a.rs"), Position { line_number: 1, column: 2 });
        assert!(c.cancellable);
        assert_eq!(c.args.len(), 4);
        assert_eq!(c.args[3], Arg::Undefined);
    }

    #[test]
    fn activation_events_include_implicit_ones() {
        let exts = vec![json!({
            "identifier": {"value": "Pub.Ext", "_lower": "pub.ext"},
            "main": "./out/main.js",
            "activationEvents": ["onStartupFinished", "onUri"],
            "contributes": {
                "commands": [{"command": "ext.run", "title": "Run"}],
                "languages": [{"id": "foo"}],
                "views": {"explorer": [{"id": "ext.view", "name": "V"}]}
            }
        }), json!({"identifier": {"value": "theme.only"}, "contributes": {}})];
        let m = activation_events_map(&exts);
        assert_eq!(
            m,
            json!({"pub.ext": ["onStartupFinished", "onUri:pub.ext", "onCommand:ext.run", "onLanguage:foo", "onView:ext.view"]})
        );
    }

    #[test]
    fn fr_l31_17_configuration_payload_carries_every_scope_and_override() {
        let defaults = ConfigModel::from_values(vec![("editor.tabSize".into(), json!(4))]);
        let user = ConfigModel {
            values: vec![("editor.tabSize".into(), json!(2)), ("files.autoSave".into(), json!("afterDelay"))],
            overrides: vec![ConfigOverride {
                identifiers: vec!["rust".into(), "toml".into()],
                values: vec![("editor.tabSize".into(), json!(8))],
            }],
        };
        let remote = ConfigModel::from_values(vec![("terminal.integrated.shell".into(), json!("/bin/zsh"))]);
        let workspace = ConfigModel::from_values(vec![("editor.insertSpaces".into(), json!(false))]);
        let data = configuration_data(&defaults, &[("editor.tabSize".into(), Some(6))], &user, &remote, &workspace);
        assert_eq!(data["defaults"]["contents"]["editor"]["tabSize"], 4);
        assert_eq!(data["userLocal"]["contents"]["editor"]["tabSize"], 2);
        assert_eq!(data["userLocal"]["contents"]["files"]["autoSave"], "afterDelay");
        // An override block is listed under its own key, kept raw in contents and nested in overrides.
        assert_eq!(data["userLocal"]["keys"], json!(["editor.tabSize", "files.autoSave", "[rust][toml]"]));
        assert_eq!(data["userLocal"]["contents"]["[rust][toml]"], json!({ "editor.tabSize": 8 }));
        assert_eq!(
            data["userLocal"]["overrides"],
            json!([{ "identifiers": ["rust", "toml"], "keys": ["editor.tabSize"], "contents": { "editor": { "tabSize": 8 } } }])
        );
        assert_eq!(data["userRemote"]["contents"]["terminal"]["integrated"]["shell"], "/bin/zsh");
        assert_eq!(data["workspace"]["contents"]["editor"]["insertSpaces"], false);
        assert_eq!(data["workspace"]["overrides"], json!([]));
        assert_eq!(data["policy"]["keys"], json!([]));
        assert_eq!(data["application"]["keys"], json!([]));
        assert_eq!(data["folders"], json!([]));
        assert_eq!(data["configurationScopes"], json!([["editor.tabSize", 6]]));
    }

    #[test]
    fn fr_l31_17_configuration_change_call_shape() {
        let data = configuration_data(
            &ConfigModel::default(),
            &[],
            &ConfigModel::from_values(vec![("editor.tabSize".into(), json!(2))]),
            &ConfigModel::default(),
            &ConfigModel::default(),
        );
        let call = accept_configuration_changed(&data, &["editor.tabSize".into()], &[("rust".into(), vec!["editor.tabSize".into()])]);
        assert_eq!(call.proxy, proxy::EXT_HOST_CONFIGURATION);
        assert_eq!(call.method, "$acceptConfigurationChanged");
        assert_eq!(call.args.len(), 2);
        match (&call.args[0], &call.args[1]) {
            (Arg::Json(sent), Arg::Json(change)) => {
                assert_eq!(sent, &data);
                assert_eq!(change, &json!({ "keys": ["editor.tabSize"], "overrides": [["rust", ["editor.tabSize"]]] }));
            }
            _ => panic!("both arguments are JSON"),
        }
    }

    #[test]
    fn configuration_model_nests_dotted_keys() {
        let data = configuration_init_data(
            &[("editor.tabSize".into(), json!(4), Some(6)), ("rust-analyzer.check.command".into(), json!("check"), None)],
            &[],
        );
        assert_eq!(data["defaults"]["contents"]["editor"]["tabSize"], json!(4));
        assert_eq!(data["defaults"]["contents"]["rust-analyzer"]["check"]["command"], json!("check"));
        assert_eq!(data["configurationScopes"][0], json!(["editor.tabSize", 6]));
        assert_eq!(data["configurationScopes"][1], json!(["rust-analyzer.check.command", null]));
    }

    #[test]
    fn storage_init_defaults_to_undefined() {
        assert_eq!(default_reply(Some(proxy::MAIN_THREAD_STORAGE), "$initializeExtensionStorage"), Ok(Reply::Empty));
        assert_eq!(
            default_reply(Some(proxy::MAIN_THREAD_WINDOW), "$getInitialState"),
            Ok(Reply::Json(json!({"isFocused": true, "isActive": true})))
        );
    }

    // Q-E8 (c): the fallback reply follows the ledger per method, including a rejection.
    #[test]
    fn fr_e9_default_reply_follows_the_ledger_per_method() {
        assert_eq!(default_reply(Some("MainThreadPower"), "$isOnBatteryPower"), Ok(Reply::Json(json!(false))));
        assert_eq!(default_reply(Some("MainThreadPower"), "$getCurrentThermalState"), Ok(Reply::Json(json!("unknown"))));
        assert_eq!(default_reply(Some(proxy::MAIN_THREAD_WORKSPACE), "$checkExists"), Ok(Reply::Json(json!(false))));
        assert_eq!(default_reply(Some(proxy::MAIN_THREAD_WORKSPACE), "$isResourceTrusted"), Ok(Reply::Json(json!(true))));
        assert_eq!(default_reply(Some(proxy::MAIN_THREAD_WORKSPACE), "$requestWorkspaceTrust"), Ok(Reply::Json(json!(true))));
        let rejected = Err(Some(crate::editor_conn::rpc::js_error("Error", "No authentication provider is currently registered.")));
        assert_eq!(default_reply(Some("MainThreadAuthentication"), "$getSession"), rejected);
        assert_eq!(default_reply(Some("MainThreadAuthentication"), "$getAccounts"), rejected);
        assert_eq!(default_reply(Some("MainThreadSecretState"), "$getPassword"), Ok(Reply::Empty));
    }

    #[test]
    fn fr_e1_unimplemented_methods_returning_an_array_default_to_an_empty_list() {
        for (p, m) in [
            ("MainThreadWorkspace", "$loadCertificates"),
            ("MainThreadLanguageModels", "$selectChatModels"),
            ("MainThreadLanguageModelTools", "$getTools"),
            ("MainThreadSecretState", "$getKeys"),
            ("MainThreadFileSystem", "$readdir"),
        ] {
            assert_eq!(default_reply(Some(p), m), Ok(Reply::Json(json!([]))), "{p}.{m}");
        }
        assert_eq!(default_reply(Some("MainThreadStatusBar"), "$setEntry"), Ok(Reply::Empty));
        assert_eq!(default_reply(Some("MainThreadWorkspace"), "$nope"), Ok(Reply::Empty));
        assert_eq!(default_reply(None, "$loadCertificates"), Ok(Reply::Empty));
    }

    // `$append` and `$clear` are not methods of MainThreadOutputService at the pinned commit
    // (output arrives through `$update` and the channel's file), so only the pinned methods are
    // decoded here. `$register` carries a file URI there: the case with `null` is no longer decodable.
    #[test]
    fn parses_output_and_message_service_calls() {
        use crate::editor_conn::actors::generated::main_thread_message_service::ShowMessageArgs;
        use crate::editor_conn::actors::generated::main_thread_output_service::{DisposeArgs, RegisterArgs, RevealArgs};
        let r1 = req(
            proxy::MAIN_THREAD_OUTPUT_SERVICE,
            "$register",
            json!(["Git", {"$mid":1,"scheme":"output","path":"/git"}, "git", "vscode.git"]),
        );
        let a = RegisterArgs::decode(&r1.args).unwrap();
        assert_eq!(a.label, "Git");
        assert_eq!(a.file.path, "/git");
        assert_eq!(a.language_id.as_deref(), Some("git"));
        assert_eq!(a.extension_id, "vscode.git");

        let r4 = req(proxy::MAIN_THREAD_OUTPUT_SERVICE, "$reveal", json!(["ember-output-1", true]));
        let a = RevealArgs::decode(&r4.args).unwrap();
        assert_eq!((a.channel_id.as_str(), a.preserve_focus), ("ember-output-1", true));

        let r5 = req(proxy::MAIN_THREAD_OUTPUT_SERVICE, "$dispose", json!(["ember-output-1"]));
        assert_eq!(DisposeArgs::decode(&r5.args).unwrap().channel_id, "ember-output-1");

        let r6 = req(
            proxy::MAIN_THREAD_MESSAGE_SERVICE,
            "$showMessage",
            json!([3, "Build failed", {"source": "Rust Analyzer"}, []]),
        );
        let a = ShowMessageArgs::decode(&r6.args).unwrap();
        assert_eq!(a.severity.as_i64(), Some(3));
        assert_eq!(a.message, "Build failed");
        assert_eq!(a.options["source"], "Rust Analyzer");
        assert!(a.commands.is_empty());
    }

    #[test]
    fn fr_e6_parses_folding_and_semantic_tokens_registrations() {
        use crate::editor_conn::actors::generated::main_thread_language_features::*;
        let filter = |language: &str| DocumentFilter {
            language: Some(language.into()),
            scheme: None,
            pattern: None,
            exclusive: None,
            notebook_type: None,
        };
        let rf = req(
            proxy::MAIN_THREAD_LANGUAGE_FEATURES,
            "$registerFoldingRangeProvider",
            json!([11, [{"language": "rust"}], {"value": "rust-lang.rust-analyzer"}, 12]),
        );
        let a = RegisterFoldingRangeProviderArgs::decode(&rf.args).unwrap();
        assert_eq!((a.handle, a.event_handle), (11, Some(12)));
        assert_eq!(decode_selector(a.selector), vec![filter("rust")]);
        let ef = req(proxy::MAIN_THREAD_LANGUAGE_FEATURES, "$emitFoldingRangeEvent", json!([12]));
        assert_eq!(EmitFoldingRangeEventArgs::decode(&ef.args).unwrap().event_handle, 12);

        let rs = req(
            proxy::MAIN_THREAD_LANGUAGE_FEATURES,
            "$registerDocumentSemanticTokensProvider",
            json!([21, [{"language": "rust"}], {"tokenTypes": ["namespace", "type", "function"], "tokenModifiers": ["declaration"]}, 22]),
        );
        let a = RegisterDocumentSemanticTokensProviderArgs::decode(&rs.args).unwrap();
        assert_eq!((a.handle, a.event_handle), (21, Some(22)));
        assert_eq!(decode_selector(a.selector), vec![filter("rust")]);
        assert_eq!(
            serde_json::from_value::<SemanticTokensLegend>(a.legend).unwrap(),
            SemanticTokensLegend {
                token_types: vec!["namespace".into(), "type".into(), "function".into()],
                token_modifiers: vec!["declaration".into()],
            }
        );
        let es = req(proxy::MAIN_THREAD_LANGUAGE_FEATURES, "$emitDocumentSemanticTokensEvent", json!([22]));
        assert_eq!(EmitDocumentSemanticTokensEventArgs::decode(&es.args).unwrap().event_handle, 22);
    }
}
