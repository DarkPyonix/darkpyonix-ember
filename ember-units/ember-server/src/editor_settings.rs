//! Editor server presets in the server's settings, inherited and overridden per computer (SPEC
//! FR-W7, FR-W7a, FR-W7b, `INTENT.md` D56, #1121).
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | GET | `/api/editor/settings` | none | the server record [`EditorSettings`] |
//! | PUT | `/api/editor/settings` (owner) | the full record | the saved record; 400 for a bad value |
//! | GET | `/api/computers/{id}/editor/settings` | none | `{overrides, effective, applied, reachable}` |
//! | PUT | `/api/computers/{id}/editor/settings` (owner) | [`EditorOverrides`] | the GET body; 400 for a bad value or `local` |
//!
//! **The record.** `editor_server` (`code_ose` by default, `vscode`, `manual_script` with its
//! `script`), `vscode_license_accepted` (required for `vscode`; the server records who accepted
//! it and when, in `vscode_license_accepted_by` and `vscode_license_accepted_at`, and ignores
//! those two fields when a client sends them), `extensions`, `theme` (`DarkPyonix Dark`),
//! `default_ide` (`ember`, `vscode`, `gateway`) and `settings` (later editor defaults). A fresh
//! server has [`EditorSettings::default`].
//!
//! **The DarkPyonix theme is always in the set** (SPEC FR-W6 (1), #1235). `extensions` holds
//! [`THEME_EXTENSION`] on a fresh server, and every record the server reads, saves, makes
//! effective for a computer or keeps as a computer's override has it, first
//! ([`with_theme_extension`]): a stored record, a save or an override without it gets it back.
//! The owner picks another colour theme with `theme`, and a user with the workbench's own setting.
//!
//! **The theme VSIX** (SPEC FR-W6 (2), (3)). `build.rs` packs `extensions/vscode-darkpyonix-theme`
//! into a VSIX that this crate embeds ([`theme_vsix`]), so every build carries the same file.
//! What a node is sent ([`node_settings`]) names the theme by that VSIX's SHA-256, and the
//! file goes to the node before the settings when the node lacks it ([`deliver`]); the node stores it
//! in its DarkPyonix manager, which installs it into `vsc` and `ose`. A record or overrides arriving
//! through the API never carry a VSIX: a `vsix` field, at the top or in an extension, is 400.
//!
//! **Per computer.** A registered computer has [`EditorOverrides`]: the same fields, each absent
//! or `null` to inherit. Its effective record is the server record with its present fields on top
//! ([`effective`]). The local computer (`local`, this server's own machine) has no overrides.
//!
//! **Apply.** Saving the server record applies it, in the background, to every computer whose
//! effective record changed (apart from `default_ide`, which is Ember's alone); saving a
//! computer's overrides applies to that computer. A computer gets `EditorSettingsPut` work on its
//! node, which applies through its DarkPyonix manager; the local computer's node, which the
//! composing binary hands this server (SPEC FR-D1), gets the same work. The report is kept
//! (`computer_editor_settings.applied`). The GET of a node asks the node for a fresher report
//! (short timeout) and falls back to the kept one, with `reachable: false` when the node does not
//! answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::{client::{WorkClient, WorkError}, RefusalCode};
use ember_network::editor_config::{
    validate_parts, with_theme_extension, ApplyReport, BundledVsix, EditorExtension, EditorServer, FieldReport, NodeEditorSettings,
    THEME_EXTENSION,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::computers::{Computers, LOCAL};
use crate::store::{now_ms, Store};

/// Store migration: the server record (one row) and each computer's overrides and last report.
pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS editor_settings (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS computer_editor_settings (
    computer_id TEXT PRIMARY KEY,
    overrides   TEXT,
    applied     TEXT,
    applied_at  INTEGER
);
";

/// The default colour theme (SPEC FR-W6).
pub const DEFAULT_THEME: &str = "DarkPyonix Dark";
/// The theme VSIX `build.rs` packed (`build/theme_vsix.rs`).
const THEME_VSIX_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/darkpyonix-theme.vsix"));
/// Longest wait for a node's apply: an install downloads the editor server (the node's CLI
/// limit is 10 minutes).
pub const NODE_APPLY_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// Longest wait for a node's fresher report on GET.
pub const NODE_REPORT_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a computer's PUT waits for its apply before it answers the report kept so far (the
/// apply goes on).
pub const PUT_APPLY_WAIT: Duration = Duration::from_secs(30);
/// The caller recorded when the server knows no name for it.
pub const UNKNOWN_CALLER: &str = "owner";

/// The IDE the "Open IDE" button launches for a project with no pick (SPEC FR-W7b).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultIde {
    #[default]
    Ember,
    Vscode,
    Gateway,
}

/// The server's editor settings record (SPEC FR-W7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub editor_server: EditorServer,
    pub script: Option<String>,
    pub vscode_license_accepted: bool,
    /// Who accepted the licence (set by the server).
    pub vscode_license_accepted_by: Option<String>,
    /// When the licence was accepted, ms since the epoch (set by the server).
    pub vscode_license_accepted_at: Option<i64>,
    pub extensions: Vec<EditorExtension>,
    pub theme: String,
    pub default_ide: DefaultIde,
    pub settings: Map<String, Value>,
}

impl Default for EditorSettings {
    fn default() -> Self {
        EditorSettings {
            editor_server: EditorServer::CodeOse,
            script: None,
            vscode_license_accepted: false,
            vscode_license_accepted_by: None,
            vscode_license_accepted_at: None,
            extensions: with_theme_extension(Vec::new()),
            theme: DEFAULT_THEME.to_string(),
            default_ide: DefaultIde::Ember,
            settings: Map::new(),
        }
    }
}

/// One computer's overrides: a present field replaces the server's, an absent or `null` one
/// inherits it (SPEC FR-W7a).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_server: Option<EditorServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vscode_license_accepted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vscode_license_accepted_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vscode_license_accepted_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Vec<EditorExtension>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ide: Option<DefaultIde>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Map<String, Value>>,
}

/// The DarkPyonix theme VSIX this build carries (SPEC FR-W6 (2)), for extension
/// [`THEME_EXTENSION`], with its SHA-256.
pub fn theme_vsix() -> BundledVsix {
    bundled_theme().clone()
}

fn bundled_theme() -> &'static BundledVsix {
    static VSIX: OnceLock<BundledVsix> = OnceLock::new();
    VSIX.get_or_init(|| BundledVsix::from_bytes(THEME_EXTENSION, THEME_VSIX_BYTES.to_vec()))
}

/// The server record with the present fields of `o` on top. The licence's `by` and `at` come
/// from wherever the licence value comes from. The extensions keep the DarkPyonix theme
/// ([`with_theme_extension`]).
pub fn effective(server: &EditorSettings, o: &EditorOverrides) -> EditorSettings {
    let mut e = server.clone();
    if let Some(v) = o.editor_server {
        e.editor_server = v;
    }
    if let Some(v) = &o.script {
        e.script = Some(v.clone());
    }
    if let Some(v) = o.vscode_license_accepted {
        e.vscode_license_accepted = v;
        e.vscode_license_accepted_by = o.vscode_license_accepted_by.clone();
        e.vscode_license_accepted_at = o.vscode_license_accepted_at;
    }
    if let Some(v) = &o.extensions {
        e.extensions = v.clone();
    }
    e.extensions = with_theme_extension(std::mem::take(&mut e.extensions));
    if let Some(v) = &o.theme {
        e.theme = v.clone();
    }
    if let Some(v) = o.default_ide {
        e.default_ide = v;
    }
    if let Some(v) = &o.settings {
        e.settings = v.clone();
    }
    e
}

/// What a node keeps: the effective record without `default_ide` and the licence bookkeeping.
/// The theme extension names the embedded VSIX by its SHA-256 (the VSIX fixes the version, so an
/// owner's version for it is not sent); the file goes before it ([`deliver`]).
pub fn node_settings(e: &EditorSettings) -> NodeEditorSettings {
    let sha256 = &bundled_theme().sha256;
    let extensions = with_theme_extension(e.extensions.clone())
        .into_iter()
        .map(|mut x| {
            if x.id == THEME_EXTENSION {
                x.version = None;
                x.vsix = Some(sha256.clone());
            }
            x
        })
        .collect();
    NodeEditorSettings {
        editor_server: e.editor_server,
        script: e.script.clone(),
        vscode_license_accepted: e.vscode_license_accepted,
        extensions,
        theme: Some(e.theme.clone()),
        settings: e.settings.clone(),
    }
}

/// Sends `body` to a node (SPEC FR-W6 (3)): asks which of the VSIX files it names the node lacks,
/// sends those, then the settings. A file that cannot be sent does not stop the settings: the node
/// leaves that extension out, and the reason here joins the extensions field.
async fn deliver(store: &Store, node: &WorkClient, body: &NodeEditorSettings) -> Result<ApplyReport, WorkError> {
    let mut named: Vec<(&str, &str)> = Vec::new();
    for x in &body.extensions {
        if let Some(sha) = x.vsix.as_deref().filter(|sha| named.iter().all(|(_, s)| s != sha)) {
            named.push((x.id.as_str(), sha));
        }
    }
    let missing = node.missing_editor_vsix(named.iter().map(|(_, sha)| sha.to_string()).collect()).await?;
    let mut unsent = Vec::new();
    for (id, sha) in named.into_iter().filter(|(_, sha)| missing.iter().any(|m| m == sha)) {
        let reason = match vsix_file(store, sha) {
            Ok(Some(data)) => match node.put_editor_vsix(sha, &data).await {
                Ok(()) => continue,
                Err(WorkError::Refused { message, .. }) => message,
                Err(error) => return Err(error),
            },
            Ok(None) => "메인 서버에 파일이 없습니다".to_string(),
            Err(error) => format!("메인 서버에서 파일을 읽을 수 없습니다: {error:#}"),
        };
        unsent.push(format!("{id}의 VSIX를 보내지 못했습니다: {reason}"));
    }
    let mut report = node.put_editor_settings(body).await?;
    if !unsent.is_empty() {
        unsent.extend(report.fields.extensions.reason.take());
        report.fields.extensions = FieldReport::failed(unsent.join("; "));
    }
    Ok(report)
}

/// The VSIX `sha256` names: the theme's of this build, else a confirmed GitHub extension's.
fn vsix_file(store: &Store, sha256: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let theme = bundled_theme();
    if theme.sha256 == sha256 {
        return Ok(Some(theme.data.clone()));
    }
    Ok(crate::vscode_extensions::stored_vsix(store, sha256)?.map(|v| v.data))
}

/// A record or overrides from the API carry no VSIX at the top; one in an extension is refused by
/// [`validate_parts`] (SPEC FR-W6 (2): the server sends only its own build).
fn refuse_vsix(v: &Value) -> Result<(), String> {
    if v.get("vsix").is_some() {
        return Err("vsix is not accepted: the server sends its own build of the DarkPyonix theme".into());
    }
    Ok(())
}

/// A record the server keeps: the node's checks ([`validate_parts`]) and the licence for
/// `vscode`.
pub fn validate(e: &EditorSettings) -> Result<(), String> {
    validate_parts(e.editor_server, e.script.as_deref(), &e.extensions, Some(&e.theme))?;
    if e.editor_server == EditorServer::Vscode && !e.vscode_license_accepted {
        return Err("vscode needs vscode_license_accepted: the VS Code Server licence (https://code.visualstudio.com/license/server)".into());
    }
    Ok(())
}

/// The licence's `by` and `at` after a save: kept while it stays accepted, set to `caller` and
/// `now` when it turns accepted, cleared when it is not accepted.
fn stamp(
    was: bool,
    was_by: Option<String>,
    was_at: Option<i64>,
    accepted: bool,
    caller: &str,
    now: i64,
) -> (Option<String>, Option<i64>) {
    match (was, accepted) {
        (_, false) => (None, None),
        (true, true) => (was_by, was_at),
        (false, true) => (Some(caller.to_string()), Some(now)),
    }
}

// ---------------------------------------------------------------------------------------------
// Store

/// The server record; the defaults when none was saved. Its extensions always have the
/// DarkPyonix theme ([`with_theme_extension`]), also when it was stored without it.
pub fn load(store: &Store) -> anyhow::Result<EditorSettings> {
    let conn = store.conn();
    let text: Option<String> =
        conn.query_row("SELECT json FROM editor_settings WHERE id = 1", [], |r| r.get(0)).optional()?;
    let mut e: EditorSettings = match text {
        Some(t) => serde_json::from_str(&t)?,
        None => EditorSettings::default(),
    };
    e.extensions = with_theme_extension(std::mem::take(&mut e.extensions));
    Ok(e)
}

/// Keeps the server record, with the DarkPyonix theme in its extensions.
pub fn save(store: &Store, e: &EditorSettings) -> anyhow::Result<()> {
    let mut e = e.clone();
    e.extensions = with_theme_extension(std::mem::take(&mut e.extensions));
    let text = serde_json::to_string(&e)?;
    store.conn().execute(
        "INSERT INTO editor_settings (id, json) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET json = excluded.json",
        params![text],
    )?;
    Ok(())
}

/// The overrides of computer `id`; none when it has no row.
pub fn overrides(store: &Store, id: &str) -> anyhow::Result<EditorOverrides> {
    let conn = store.conn();
    let text: Option<Option<String>> = conn
        .query_row("SELECT overrides FROM computer_editor_settings WHERE computer_id = ?1", params![id], |r| r.get(0))
        .optional()?;
    Ok(match text.flatten() {
        Some(t) => serde_json::from_str(&t)?,
        None => EditorOverrides::default(),
    })
}

/// Keeps computer `id`'s overrides; an extensions override has the DarkPyonix theme.
pub fn save_overrides(store: &Store, id: &str, o: &EditorOverrides) -> anyhow::Result<()> {
    let mut o = o.clone();
    o.extensions = o.extensions.map(with_theme_extension);
    let text = serde_json::to_string(&o)?;
    store.conn().execute(
        "INSERT INTO computer_editor_settings (computer_id, overrides) VALUES (?1, ?2)
         ON CONFLICT(computer_id) DO UPDATE SET overrides = excluded.overrides",
        params![id, text],
    )?;
    Ok(())
}

/// The last report kept for computer `id`.
pub fn applied(store: &Store, id: &str) -> anyhow::Result<Option<ApplyReport>> {
    let conn = store.conn();
    let text: Option<Option<String>> = conn
        .query_row("SELECT applied FROM computer_editor_settings WHERE computer_id = ?1", params![id], |r| r.get(0))
        .optional()?;
    Ok(match text.flatten() {
        Some(t) => Some(serde_json::from_str(&t)?),
        None => None,
    })
}

pub fn save_applied(store: &Store, id: &str, report: &ApplyReport) -> anyhow::Result<()> {
    let text = serde_json::to_string(report)?;
    store.conn().execute(
        "INSERT INTO computer_editor_settings (computer_id, applied, applied_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(computer_id) DO UPDATE SET applied = excluded.applied, applied_at = excluded.applied_at",
        params![id, text, report.applied_at],
    )?;
    Ok(())
}

/// The effective record of computer `id` (`local` and an unknown id have no overrides).
pub fn effective_for(store: &Store, id: &str) -> anyhow::Result<EditorSettings> {
    let server = load(store)?;
    let o = if id == LOCAL { EditorOverrides::default() } else { overrides(store, id)? };
    Ok(effective(&server, &o))
}

/// The effective `default_ide` of computer `id` (SPEC FR-W7b): the node's override, else the
/// server's; `ember` when the store cannot be read.
pub fn effective_default_ide(store: &Store, id: &str) -> DefaultIde {
    match effective_for(store, id) {
        Ok(e) => e.default_ide,
        Err(e) => {
            tracing::warn!("could not read the editor settings of {id}: {e:#}");
            DefaultIde::Ember
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Apply

/// Applies the effective settings to computers and keeps their reports.
pub struct EditorSettingsService {
    store: Arc<Store>,
    computers: Arc<Computers>,
    /// One apply per computer at a time; each reads the effective record when it starts, so the
    /// last one applies the latest record.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl EditorSettingsService {
    pub fn new(store: Arc<Store>, computers: Arc<Computers>) -> Self {
        EditorSettingsService { store, computers, locks: Mutex::new(HashMap::new()) }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn lock_of(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_string()).or_default().clone()
    }

    /// The ids of every computer: `local` first, then the registry.
    fn all_ids(&self) -> anyhow::Result<Vec<String>> {
        let mut ids = vec![LOCAL.to_string()];
        ids.extend(self.computers.registry().list().map_err(|e| anyhow::anyhow!("{e:#}"))?.into_iter().map(|c| c.id));
        Ok(ids)
    }

    /// Applies the effective record of computer `id` now and keeps the report.
    pub async fn apply_to(&self, id: &str) -> ApplyReport {
        let lock = self.lock_of(id);
        let _one = lock.lock().await;
        let body = match effective_for(&self.store, id) {
            Ok(e) => {
                let mut body = node_settings(&e);
                match crate::vscode_extensions::name_vsix(&self.store, &mut body) {
                    Ok(()) => body,
                    Err(e) => return ApplyReport::all_failed(format!("VS Code 확장 목록을 읽을 수 없습니다: {e:#}")),
                }
            }
            Err(e) => return ApplyReport::all_failed(format!("에디터 설정을 읽을 수 없습니다: {e:#}")),
        };
        let report = {
            match self.computers.work(id) {
                Ok(node) => match tokio::time::timeout(NODE_APPLY_TIMEOUT, deliver(&self.store, &node, &body)).await {
                    Ok(Ok(report)) => report,
                    Ok(Err(WorkError::Refused { code: RefusalCode::UnknownKind, .. })) => ApplyReport::all_failed(
                        "이 컴퓨터의 ember-node가 에디터 설정을 받지 못합니다. ember-node를 업데이트해야 합니다",
                    ),
                    Ok(Err(WorkError::Refused { message, .. })) => ApplyReport::all_failed(message),
                    Ok(Err(error)) => ApplyReport::all_failed(format!("노드에 연결할 수 없습니다: {error}")),
                    Err(_) => ApplyReport::all_failed("노드의 에디터 설정 적용 시간이 초과되었습니다"),
                },
                Err(error) => ApplyReport::all_failed(format!("노드에 연결할 수 없습니다: {error:#}")),
            }
        };
        // A computer removed meanwhile keeps no row.
        let known = id == LOCAL || matches!(self.computers.registry().get(id), Ok(Some(_)));
        if known {
            if let Err(e) = save_applied(&self.store, id, &report) {
                tracing::warn!("could not keep the editor settings report of {id}: {e:#}");
            }
        }
        if !report.all_applied() {
            tracing::info!(computer = id, "editor settings not fully applied");
        }
        report
    }

    /// Applies the effective record to every computer registered from now on (by url or by peer,
    /// the API and the enrol registrar alike), in the background, so an enrolled node gets its
    /// settings without a save (FR-W7a). The listener holds the service weakly.
    pub fn apply_on_registration(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.computers.add_register_listener(Arc::new(move |id: &str| {
            let Some(service) = weak.upgrade() else { return };
            // Registration outside a Tokio runtime (a synchronous caller) applies nothing.
            if tokio::runtime::Handle::try_current().is_ok() {
                service.apply_in_background(id);
            } else {
                tracing::warn!(computer = id, "registered outside a runtime: editor settings not applied");
            }
        }));
    }

    /// Adds the extensions resolved from the user's VS Code (SPEC FR-L31.14b (3)) that the server
    /// record does not have yet, by id, and applies to every computer whose record changed. It only
    /// adds: an extension the owner removed comes back at the next read of the VS Code list.
    pub fn add_extensions(self: &Arc<Self>, list: &[EditorExtension]) -> anyhow::Result<()> {
        let prev = load(&self.store)?;
        let mut new = prev.clone();
        for x in list {
            if !new.extensions.iter().any(|e| e.id.eq_ignore_ascii_case(&x.id)) {
                new.extensions.push(EditorExtension { id: x.id.clone(), version: x.version.clone(), vsix: None });
            }
        }
        if new.extensions == prev.extensions {
            return Ok(());
        }
        validate(&new).map_err(anyhow::Error::msg)?;
        let mut before = Vec::new();
        for id in self.all_ids()? {
            let o = if id == LOCAL { EditorOverrides::default() } else { overrides(&self.store, &id)? };
            before.push((id, o));
        }
        save(&self.store, &new)?;
        for (id, o) in before {
            if node_settings(&effective(&prev, &o)) != node_settings(&effective(&new, &o)) {
                self.apply_in_background(&id);
            }
        }
        Ok(())
    }

    /// [`Self::apply_to`] in the background.
    pub fn apply_in_background(self: &Arc<Self>, id: &str) -> tokio::task::JoinHandle<ApplyReport> {
        let this = self.clone();
        let id = id.to_string();
        tokio::spawn(async move { this.apply_to(&id).await })
    }

    /// The GET body of computer `id`: `{overrides, effective, applied, reachable}`. With `refresh`,
    /// a node is asked for a fresher report.
    async fn computer_body(&self, id: &str, refresh: bool) -> anyhow::Result<Value> {
        let o = if id == LOCAL { EditorOverrides::default() } else { overrides(&self.store, id)? };
        let e = effective(&load(&self.store)?, &o);
        let mut report = applied(&self.store, id)?;
        let mut reachable = true;
        if refresh {
            let fresh = match self.computers.work(id) {
                Ok(node) => tokio::time::timeout(NODE_REPORT_TIMEOUT, node.editor_settings())
                    .await
                    .ok()
                    .and_then(Result::ok),
                Err(_) => None,
            };
            match fresh {
                Some(state) => {
                    if let Some(r) = state.applied {
                        if report.as_ref().is_none_or(|kept| r.applied_at > kept.applied_at) {
                            let _ = save_applied(&self.store, id, &r);
                            report = Some(r);
                        }
                    }
                }
                None => reachable = false,
            }
        }
        Ok(json!({ "overrides": o, "effective": e, "applied": report, "reachable": reachable }))
    }
}

// ---------------------------------------------------------------------------------------------
// Routes

pub fn router(service: Arc<EditorSettingsService>) -> Router {
    Router::new()
        .route("/api/editor/settings", get(get_server).put(put_server))
        .route("/api/computers/{id}/editor/settings", get(get_computer).put(put_computer))
        .with_state(service)
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

fn internal(e: impl std::fmt::Display) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

/// The name the server knows the caller by: the owner key's claimant on the local listener, the
/// device over the transport, else [`UNKNOWN_CALLER`].
pub fn caller_name(ext: &Extensions) -> String {
    if let Some(o) = ext.get::<crate::owner::OwnerCaller>() {
        if !o.name.trim().is_empty() {
            return o.name.clone();
        }
    }
    if let Some(c) = ext.get::<crate::devices::scope::Caller>() {
        return format!("device {}", c.peer.fmt_short());
    }
    UNKNOWN_CALLER.to_string()
}

// An axum Response is the natural error for a handler helper; its size does not matter here.
#[allow(clippy::result_large_err)]
async fn read_body(req: Request) -> Result<(Extensions, Bytes), Response> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|e| error(StatusCode::BAD_REQUEST, format!("bad request body: {e}")))?;
    Ok((parts.extensions, bytes))
}

async fn get_server(State(s): State<Arc<EditorSettingsService>>) -> Response {
    match load(&s.store) {
        Ok(e) => Json(e).into_response(),
        Err(e) => internal(e),
    }
}

async fn put_server(State(s): State<Arc<EditorSettingsService>>, req: Request) -> Response {
    let (ext, bytes) = match read_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let new: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("bad editor settings: {e}")),
    };
    if let Err(m) = refuse_vsix(&new) {
        return error(StatusCode::BAD_REQUEST, m);
    }
    let mut new: EditorSettings = match serde_json::from_value(new) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("bad editor settings: {e}")),
    };
    // Checked as sent (an extension with `vsix` is refused, also a second theme entry that
    // putting the theme back would drop), then with the theme back (the extensions limit).
    if let Err(m) = validate(&new) {
        return error(StatusCode::BAD_REQUEST, m);
    }
    new.extensions = with_theme_extension(std::mem::take(&mut new.extensions));
    if let Err(m) = validate(&new) {
        return error(StatusCode::BAD_REQUEST, m);
    }
    let prev = match load(&s.store) {
        Ok(p) => p,
        Err(e) => return internal(e),
    };
    (new.vscode_license_accepted_by, new.vscode_license_accepted_at) = stamp(
        prev.vscode_license_accepted,
        prev.vscode_license_accepted_by.clone(),
        prev.vscode_license_accepted_at,
        new.vscode_license_accepted,
        &caller_name(&ext),
        now_ms(),
    );
    // What each computer is sent before and after, to apply only where it changed.
    let ids = match s.all_ids() {
        Ok(ids) => ids,
        Err(e) => return internal(e),
    };
    let mut before = Vec::with_capacity(ids.len());
    for id in &ids {
        let o = if id == LOCAL { Ok(EditorOverrides::default()) } else { overrides(&s.store, id) };
        match o {
            Ok(o) => before.push((id.clone(), o)),
            Err(e) => return internal(e),
        }
    }
    if let Err(e) = save(&s.store, &new) {
        return internal(e);
    }
    // An extension the VS Code resolution added and the owner removed stays out (FR-L31.14b (3)).
    if let Err(e) = crate::vscode_extensions::record_removals(&s.store, &prev.extensions, &new.extensions, &caller_name(&ext)) {
        tracing::warn!("VS Code extension removals not recorded: {e:#}");
    }
    for (id, o) in before {
        if node_settings(&effective(&prev, &o)) != node_settings(&effective(&new, &o)) {
            s.apply_in_background(&id);
        }
    }
    tracing::info!(editor_server = new.editor_server.as_str(), "editor settings saved");
    Json(new).into_response()
}

/// `local`, or a registered computer; else the 404 to answer.
#[allow(clippy::result_large_err)]
fn known_computer(s: &EditorSettingsService, id: &str) -> Result<(), Response> {
    if id == LOCAL {
        return Ok(());
    }
    match s.computers.registry().get(id) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(error(StatusCode::NOT_FOUND, format!("unknown computer: {id}"))),
        Err(e) => Err(internal(e)),
    }
}

async fn get_computer(State(s): State<Arc<EditorSettingsService>>, Path(id): Path<String>) -> Response {
    if let Err(r) = known_computer(&s, &id) {
        return r;
    }
    match s.computer_body(&id, true).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal(e),
    }
}

async fn put_computer(State(s): State<Arc<EditorSettingsService>>, Path(id): Path<String>, req: Request) -> Response {
    if id == LOCAL {
        return error(StatusCode::BAD_REQUEST, "the local computer has no overrides: change the server's editor settings");
    }
    if let Err(r) = known_computer(&s, &id) {
        return r;
    }
    let (ext, bytes) = match read_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let new: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("bad editor overrides: {e}")),
    };
    if let Err(m) = refuse_vsix(&new) {
        return error(StatusCode::BAD_REQUEST, m);
    }
    let mut new: EditorOverrides = match serde_json::from_value(new) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("bad editor overrides: {e}")),
    };
    // An extension with `vsix` is refused (validate_parts) before the theme is put back.
    if let Some(list) = &new.extensions {
        if let Err(m) = validate_parts(EditorServer::CodeOse, None, list, None) {
            return error(StatusCode::BAD_REQUEST, m);
        }
    }
    new.extensions = new.extensions.map(with_theme_extension);
    let (server, prev) = match (load(&s.store), overrides(&s.store, &id)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return internal(e),
    };
    if new.vscode_license_accepted.is_some() {
        (new.vscode_license_accepted_by, new.vscode_license_accepted_at) = stamp(
            prev.vscode_license_accepted == Some(true),
            prev.vscode_license_accepted_by.clone(),
            prev.vscode_license_accepted_at,
            new.vscode_license_accepted == Some(true),
            &caller_name(&ext),
            now_ms(),
        );
    } else {
        (new.vscode_license_accepted_by, new.vscode_license_accepted_at) = (None, None);
    }
    // Each present field on its own (a theme or an id the server would refuse), then the record
    // it makes.
    if let Some(t) = &new.theme {
        if let Err(m) = validate_parts(EditorServer::CodeOse, None, &[], Some(t)) {
            return error(StatusCode::BAD_REQUEST, m);
        }
    }
    if let Err(m) = validate(&effective(&server, &new)) {
        return error(StatusCode::BAD_REQUEST, m);
    }
    if let Err(e) = save_overrides(&s.store, &id, &new) {
        return internal(e);
    }
    let mut task = s.apply_in_background(&id);
    let _ = tokio::time::timeout(PUT_APPLY_WAIT, &mut task).await;
    match s.computer_body(&id, true).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal(e),
    }
}

/// The packer `build.rs` runs, packed again by the tests (SPEC FR-W6 (2)).
#[cfg(test)]
#[path = "../build/theme_vsix.rs"]
mod theme_vsix_pack;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::path::PathBuf;

    fn ext(id: &str, version: Option<&str>) -> EditorExtension {
        EditorExtension { id: id.into(), version: version.map(String::from), vsix: None }
    }

    fn theme_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(theme_vsix_pack::THEME_DIR)
    }

    fn sha256_hex(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn entry(zip: &mut zip::ZipArchive<std::io::Cursor<Vec<u8>>>, name: &str) -> String {
        let mut text = String::new();
        zip.by_name(name).unwrap_or_else(|e| panic!("{name}: {e}")).read_to_string(&mut text).unwrap();
        text
    }

    /// SPEC FR-W6 (2): the embedded VSIX is a valid VSIX of the theme: a zip with
    /// `[Content_Types].xml`, `extension.vsixmanifest` naming the theme's publisher, name and
    /// version, and the theme's files under `extension/` with the same `package.json`.
    #[test]
    fn fr_w6_the_embedded_vsix_is_the_theme() {
        let v = theme_vsix();
        assert_eq!(v.id, THEME_EXTENSION);
        assert_eq!(v.sha256, sha256_hex(&v.data));
        assert!(v.verify().is_ok());
        let package: Value = serde_json::from_slice(&std::fs::read(theme_dir().join("package.json")).unwrap()).unwrap();
        let version = package["version"].as_str().unwrap();
        assert_eq!(format!("{}.{}", package["publisher"].as_str().unwrap(), package["name"].as_str().unwrap()), THEME_EXTENSION);

        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(v.data.clone())).unwrap();
        let manifest = entry(&mut zip, "extension.vsixmanifest");
        assert!(
            manifest.contains(&format!(r#"Id="vscode-darkpyonix-theme" Version="{version}" Publisher="DarkPyonix""#)),
            "{manifest}"
        );
        assert!(manifest.contains(r#"Path="extension/package.json""#), "{manifest}");
        let types = entry(&mut zip, "[Content_Types].xml");
        assert!(types.contains(r#"Extension=".vsixmanifest""#) && types.contains(r#"Extension=".json""#), "{types}");
        let packed: Value = serde_json::from_str(&entry(&mut zip, "extension/package.json")).unwrap();
        assert_eq!(packed["version"], version);
        assert_eq!(packed, package);
        for name in ["extension/themes/DarkPyonix Dark-color-theme.json", "extension/themes/DarkPyonix Light-color-theme.json"] {
            let theme: Value = serde_json::from_str(&entry(&mut zip, name)).unwrap();
            assert!(theme.is_object(), "{name}");
        }
        for name in ["extension/readme.md", "extension/changelog.md", "extension/LICENSE.txt"] {
            zip.by_name(name).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        assert!(zip.file_names().all(|n| n == "extension.vsixmanifest" || n == "[Content_Types].xml" || n.starts_with("extension/")));
        assert!(zip.by_name("extension/vsc-extension-quickstart.md").is_err(), "the quickstart is not part of the theme");
    }

    /// SPEC FR-W6 (2): packing is deterministic, so the hash a node is sent changes only with the
    /// theme: the theme packed twice now is the same bytes as the file this build embedded.
    #[test]
    fn fr_w6_the_vsix_hash_is_stable() {
        let a = theme_vsix_pack::pack(&theme_dir()).unwrap();
        let b = theme_vsix_pack::pack(&theme_dir()).unwrap();
        assert!(a == b, "two packs differ");
        assert!(a == THEME_VSIX_BYTES, "the embedded VSIX is not the theme as it is now");
        assert_eq!(theme_vsix().sha256, sha256_hex(&a));
        assert_eq!(theme_vsix().sha256, theme_vsix().sha256);
    }

    /// SPEC FR-W6 (2): the file `build.rs` writes under its name is the one the binary embeds, so
    /// the build script and `include_bytes!` cannot name different files.
    #[test]
    fn fr_w6_the_embedded_vsix_is_the_file_the_build_script_wrote() {
        let written = std::fs::read(PathBuf::from(env!("OUT_DIR")).join(theme_vsix_pack::FILE_NAME)).unwrap();
        assert!(written == THEME_VSIX_BYTES, "build.rs and include_bytes! name different files");
    }

    /// SPEC FR-W6 (1): the theme is in every set: a fresh record, a set without it (first), a set
    /// with it (kept, with its version), and the effective record of a computer whose override or
    /// server record leaves it out.
    #[test]
    fn fr_w6_the_theme_extension_is_always_in_the_set() {
        assert_eq!(EditorSettings::default().extensions, [ext(THEME_EXTENSION, None)]);
        assert_eq!(
            with_theme_extension(vec![ext("redhat.vscode-yaml", None)]),
            [ext(THEME_EXTENSION, None), ext("redhat.vscode-yaml", None)]
        );
        let o = EditorOverrides { extensions: Some(vec![ext("redhat.vscode-yaml", None)]), ..Default::default() };
        let e = effective(&EditorSettings::default(), &o);
        assert_eq!(e.extensions, [ext(THEME_EXTENSION, None), ext("redhat.vscode-yaml", None)]);
        let server = EditorSettings { extensions: vec![], ..EditorSettings::default() };
        assert_eq!(effective(&server, &EditorOverrides::default()).extensions, [ext(THEME_EXTENSION, None)]);
        let o = EditorOverrides { extensions: Some(vec![]), ..Default::default() };
        assert_eq!(effective(&server, &o).extensions, [ext(THEME_EXTENSION, None)]);
    }

    /// SPEC FR-W6 (1), (3): the store puts the theme back on save and on read, for an old record
    /// stored without it and for a computer's override without it.
    #[test]
    fn fr_w6_the_store_keeps_the_theme() {
        let store = Store::open_in_memory().unwrap();
        let old = EditorSettings { extensions: vec![ext("redhat.vscode-yaml", None)], ..EditorSettings::default() };
        store
            .conn()
            .execute("INSERT INTO editor_settings (id, json) VALUES (1, ?1)", params![serde_json::to_string(&old).unwrap()])
            .unwrap();
        assert_eq!(load(&store).unwrap().extensions, [ext(THEME_EXTENSION, None), ext("redhat.vscode-yaml", None)]);
        save(&store, &EditorSettings { extensions: vec![], ..EditorSettings::default() }).unwrap();
        let text: String = store.conn().query_row("SELECT json FROM editor_settings WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<EditorSettings>(&text).unwrap().extensions, [ext(THEME_EXTENSION, None)]);
        save_overrides(&store, "c1", &EditorOverrides { extensions: Some(vec![]), ..Default::default() }).unwrap();
        assert_eq!(overrides(&store, "c1").unwrap().extensions, Some(vec![ext(THEME_EXTENSION, None)]));
        assert_eq!(effective_for(&store, "c1").unwrap().extensions, [ext(THEME_EXTENSION, None)]);
    }

    /// SPEC FR-W6 (3): what a node is sent names the theme by the embedded VSIX's SHA-256; an
    /// owner's version for it is not sent.
    #[test]
    fn fr_w6_a_node_is_sent_the_theme_by_hash() {
        let named = EditorExtension { id: THEME_EXTENSION.into(), version: None, vsix: Some(theme_vsix().sha256) };
        let sent = node_settings(&EditorSettings::default());
        assert_eq!(sent.extensions, std::slice::from_ref(&named));
        assert!(sent.validate().is_ok(), "{:?}", sent.validate());

        let pinned = EditorSettings {
            extensions: vec![ext("redhat.vscode-yaml", None), ext("darkpyonix.VSCODE-darkpyonix-theme", Some("0.0.1"))],
            ..EditorSettings::default()
        };
        assert_eq!(node_settings(&pinned).extensions, [named, ext("redhat.vscode-yaml", None)]);
    }

    /// SPEC FR-W6 (2): a record from the API never carries a VSIX: not in an extension
    /// ([`validate`]) and not at the top ([`refuse_vsix`]).
    #[test]
    fn fr_w6_a_record_with_a_vsix_is_refused() {
        let mut e = EditorSettings::default();
        e.extensions[0].vsix = Some(theme_vsix().sha256);
        assert!(validate(&e).is_err());
        e.extensions = vec![EditorExtension { vsix: Some("ab".repeat(32)), ..ext("redhat.vscode-yaml", None) }];
        assert!(validate(&e).is_err());
        assert!(validate(&EditorSettings::default()).is_ok());
        assert!(refuse_vsix(&json!({ "vsix": [] })).is_err());
        assert!(refuse_vsix(&json!({ "theme": "T" })).is_ok());
    }

    #[test]
    fn fr_w7_defaults_hold_and_overrides_inherit_when_absent_or_null() {
        let d = EditorSettings::default();
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            json!({
                "editor_server": "code_ose", "script": null, "vscode_license_accepted": false,
                "vscode_license_accepted_by": null, "vscode_license_accepted_at": null,
                "extensions": [{ "id": "DarkPyonix.vscode-darkpyonix-theme" }], "theme": "DarkPyonix Dark",
                "default_ide": "ember", "settings": {}
            })
        );
        let o: EditorOverrides = serde_json::from_value(json!({ "theme": null, "default_ide": "gateway" })).unwrap();
        let e = effective(&d, &o);
        assert_eq!(e.theme, DEFAULT_THEME);
        assert_eq!(e.default_ide, DefaultIde::Gateway);
        assert_eq!(serde_json::to_value(EditorOverrides::default()).unwrap(), json!({}));
    }

    #[test]
    fn fr_w7_licence_stamp_is_set_kept_and_cleared() {
        assert_eq!(stamp(false, None, None, true, "me", 5), (Some("me".into()), Some(5)));
        assert_eq!(stamp(true, Some("a".into()), Some(1), true, "me", 5), (Some("a".into()), Some(1)));
        assert_eq!(stamp(true, Some("a".into()), Some(1), false, "me", 5), (None, None));
    }

    #[test]
    fn fr_w7a_node_body_leaves_out_the_ide_choice() {
        let mut a = EditorSettings::default();
        let mut b = a.clone();
        b.default_ide = DefaultIde::Vscode;
        assert_eq!(node_settings(&a), node_settings(&b), "only default_ide differs: nothing to apply");
        a.theme = "Other".into();
        assert_ne!(node_settings(&a), node_settings(&b));
        let v = serde_json::to_value(node_settings(&b)).unwrap();
        assert!(v.get("default_ide").is_none() && v.get("vscode_license_accepted_by").is_none(), "{v}");
    }
}
