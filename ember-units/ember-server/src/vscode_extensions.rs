//! The extensions of the user's VS Code, resolved once on the main server (SPEC FR-L31.14b (3),
//! #1484).
//!
//! The owner picks the computer whose VS Code is read ([`VscodeExtensions::set_source`]; by
//! default this server's own machine, [`LOCAL`]). Its node returns only ids and versions
//! ([`InstalledExtension`]). Each id resolves, in this order, to Open VSX, to a `.vsix` on the
//! GitHub releases the CI index lists (used only after the owner confirms it once), to the
//! alternative the index maps it to, or to 'VS Code only'. What resolved joins the server
//! record's extensions (FR-W7, [`VscodeExtensions::extensions`]), so nodes inherit it with no
//! question; a GitHub `.vsix` is downloaded once, kept here, and reaches a node with its SHA-256
//! as the theme's does ([`VscodeExtensions::vsix`]), so a node needs no route to GitHub.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use ember_network::editor_config::{BundledVsix, EditorExtension};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

pub use ember_network::editor_config::InstalledExtension;

use crate::computers::LOCAL;
use crate::store::{now_ms, Store};

/// The CI-built index (SPEC FR-L31.14b (4)), on the guide's Pages site.
pub const INDEX_URL: &str = "https://darkpyonix.dev/darkpyonix-ember/extension-index.json";

/// Store migration: the resolution state (one row) and the cached `.vsix` files.
pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS vscode_extensions (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS vscode_extension_vsix (
    sha256 TEXT PRIMARY KEY,
    ext_id TEXT NOT NULL,
    data   BLOB NOT NULL
);
";

/// Reads a computer's VS Code list through its node.
#[async_trait]
pub trait ListSource: Send + Sync {
    async fn read(&self, computer: &str) -> anyhow::Result<Vec<InstalledExtension>>;
}

/// Open VSX, the CI index and `.vsix` downloads.
#[async_trait]
pub trait Lookup: Send + Sync {
    /// The latest Open VSX version of `id`, `None` when Open VSX does not have it.
    async fn open_vsx(&self, id: &str) -> anyhow::Result<Option<String>>;
    async fn index(&self) -> anyhow::Result<ExtensionIndex>;
    async fn download(&self, url: &str) -> anyhow::Result<Vec<u8>>;
}

/// The CI index file (SPEC FR-L31.14b (4)).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionIndex {
    #[serde(default)]
    pub extensions: Vec<IndexEntry>,
    /// A VS Code-only id to the id used instead (for example Pylance to basedpyright).
    #[serde(default)]
    pub alternatives: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub id: String,
    pub repo: String,
    pub version: String,
    pub vsix_url: String,
    pub license: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    OpenVsx,
    Github,
    Alternative,
    VscodeOnly,
}

/// One resolved id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    /// The version in the user's VS Code.
    pub installed: String,
    pub source: Source,
    /// The pinned version installed on nodes.
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub vsix_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub alternative: Option<String>,
    #[serde(default)]
    pub confirmed_by: Option<String>,
    #[serde(default)]
    pub confirmed_at: Option<i64>,
}

/// What `GET /api/editor/vscode-extensions` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub source_computer: String,
    #[serde(default)]
    pub read_at: Option<i64>,
    #[serde(default)]
    pub read_error: Option<String>,
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Repositories the owner confirmed; a newer release of one is followed with no question.
    #[serde(default)]
    pub confirmed_repos: Vec<String>,
    /// Extensions the owner removed from the server record; a read never adds them back.
    #[serde(default)]
    pub excluded: Vec<Excluded>,
}

/// One extension the owner removed (leader decision 2026-12-19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Excluded {
    pub id: String,
    pub removed_by: String,
    pub removed_at: i64,
}

impl Default for State {
    fn default() -> Self {
        State {
            source_computer: LOCAL.into(),
            read_at: None,
            read_error: None,
            entries: vec![],
            confirmed_repos: vec![],
            excluded: vec![],
        }
    }
}

pub struct VscodeExtensions {
    store: Arc<Store>,
    nodes: Arc<dyn ListSource>,
    web: Arc<dyn Lookup>,
    /// One refresh or confirmation at a time.
    lock: tokio::sync::Mutex<()>,
}

impl VscodeExtensions {
    pub fn new(store: Arc<Store>, nodes: Arc<dyn ListSource>, web: Arc<dyn Lookup>) -> Self {
        VscodeExtensions { store, nodes, web, lock: tokio::sync::Mutex::new(()) }
    }

    pub async fn state(&self) -> anyhow::Result<State> {
        load(&self.store)
    }

    /// Picks the computer whose VS Code is read, and reads it.
    pub async fn set_source(&self, computer: &str) -> anyhow::Result<State> {
        {
            let _g = self.lock.lock().await;
            let mut st = load(&self.store)?;
            if st.source_computer != computer {
                st.source_computer = computer.into();
                st.entries.clear();
                st.read_at = None;
                st.read_error = None;
                save(&self.store, &st)?;
            }
        }
        self.refresh().await
    }

    /// Reads the source computer's list again and resolves each id. An unreachable node leaves
    /// the last resolution in place, with the error.
    pub async fn refresh(&self) -> anyhow::Result<State> {
        let _g = self.lock.lock().await;
        let mut st = load(&self.store)?;
        let list = match self.nodes.read(&st.source_computer).await {
            Ok(list) => list,
            Err(e) => {
                st.read_error = Some(format!("{e:#}"));
                save(&self.store, &st)?;
                return Ok(st);
            }
        };
        let index = self.web.index().await.unwrap_or_default();
        let previous: HashMap<String, Entry> = st.entries.drain(..).map(|e| (e.id.to_lowercase(), e)).collect();
        let mut entries = Vec::with_capacity(list.len());
        for item in list {
            entries.push(self.resolve(&item, &index, previous.get(&item.id.to_lowercase()), &st.confirmed_repos).await?);
        }
        st.entries = entries;
        st.read_at = Some(now_ms());
        st.read_error = None;
        save(&self.store, &st)?;
        Ok(st)
    }

    async fn resolve(
        &self,
        item: &InstalledExtension,
        index: &ExtensionIndex,
        previous: Option<&Entry>,
        confirmed_repos: &[String],
    ) -> anyhow::Result<Entry> {
        let mut e = Entry {
            id: item.id.clone(),
            installed: item.version.clone(),
            source: Source::VscodeOnly,
            version: None,
            repo: None,
            vsix_url: None,
            sha256: None,
            alternative: None,
            confirmed_by: None,
            confirmed_at: None,
        };
        if let Some(v) = self.web.open_vsx(&item.id).await? {
            e.source = Source::OpenVsx;
            e.version = Some(v);
        } else if let Some(gh) = index.extensions.iter().find(|x| x.id.eq_ignore_ascii_case(&item.id)) {
            e.source = Source::Github;
            e.version = Some(gh.version.clone());
            e.repo = Some(gh.repo.clone());
            e.vsix_url = Some(gh.vsix_url.clone());
            if let Some(p) = previous.filter(|p| p.repo.as_deref() == Some(gh.repo.as_str()) && p.confirmed_by.is_some()) {
                e.confirmed_by.clone_from(&p.confirmed_by);
                e.confirmed_at = p.confirmed_at;
                // The same release keeps its file; a newer one of a confirmed repository is fetched.
                if p.version == e.version && p.sha256.is_some() {
                    e.sha256.clone_from(&p.sha256);
                }
            }
            if e.confirmed_by.is_some() && e.sha256.is_none() && confirmed_repos.contains(&gh.repo) {
                match (self.fetch(&item.id, &gh.vsix_url).await, previous) {
                    (Ok(sha), _) => e.sha256 = Some(sha),
                    // A release that cannot be used (over the limit, not reachable) does not stop
                    // the read: the last one that was fetched stays.
                    (Err(error), Some(p)) if p.sha256.is_some() => {
                        tracing::warn!("{} {} not taken, keeping {:?}: {error:#}", e.id, gh.version, p.version);
                        e = Entry { installed: e.installed, ..p.clone() };
                    }
                    (Err(error), _) => return Err(error),
                }
            }
        } else if let Some(alt) = alternative(index, &item.id) {
            e.source = Source::Alternative;
            e.alternative = Some(alt);
        }
        Ok(e)
    }

    async fn fetch(&self, id: &str, url: &str) -> anyhow::Result<String> {
        let data = self.web.download(url).await?;
        anyhow::ensure!(
            data.len() <= MAX_VSIX_BYTES,
            "{id}의 .vsix가 {}MiB를 넘어 설치할 수 없습니다: {url}",
            MAX_VSIX_BYTES / 1024 / 1024
        );
        let v = BundledVsix::from_bytes(id, data);
        self.store.conn().execute(
            "INSERT INTO vscode_extension_vsix (sha256, ext_id, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(sha256) DO NOTHING",
            params![v.sha256, v.id, v.data],
        )?;
        Ok(v.sha256)
    }

    /// The owner's one confirmation of a GitHub entry: its `.vsix` is downloaded and kept, and
    /// its repository is followed from then on.
    pub async fn confirm(&self, id: &str, by: &str) -> anyhow::Result<State> {
        let _g = self.lock.lock().await;
        let mut st = load(&self.store)?;
        let i = st
            .entries
            .iter()
            .position(|e| e.id.eq_ignore_ascii_case(id) && e.source == Source::Github)
            .ok_or_else(|| anyhow::anyhow!("{id} is not a GitHub release extension of the current list"))?;
        let (ext_id, url, repo) = {
            let e = &st.entries[i];
            (e.id.clone(), e.vsix_url.clone().unwrap_or_default(), e.repo.clone().unwrap_or_default())
        };
        let sha = self.fetch(&ext_id, &url).await?;
        let e = &mut st.entries[i];
        e.sha256 = Some(sha);
        e.confirmed_by = Some(by.into());
        e.confirmed_at = Some(now_ms());
        if !st.confirmed_repos.contains(&repo) {
            st.confirmed_repos.push(repo);
        }
        save(&self.store, &st)?;
        Ok(st)
    }

    /// What joins the server record's extensions: Open VSX entries, confirmed GitHub entries
    /// (with their SHA-256) and the ids alternatives name, without the excluded ones.
    pub async fn extensions(&self) -> anyhow::Result<Vec<EditorExtension>> {
        Ok(resolved(&load(&self.store)?))
    }

    /// See [`record_removals`].
    pub async fn record_removals(&self, prev: &[EditorExtension], new: &[EditorExtension], by: &str) -> anyhow::Result<()> {
        let _g = self.lock.lock().await;
        record_removals(&self.store, prev, new, by)
    }

    /// Lifts the exclusion of `id` (the settings screen's 제외 해제); the next publish adds it again.
    pub async fn unexclude(&self, id: &str) -> anyhow::Result<State> {
        let _g = self.lock.lock().await;
        let mut st = load(&self.store)?;
        st.excluded.retain(|x| !x.id.eq_ignore_ascii_case(id));
        save(&self.store, &st)?;
        Ok(st)
    }

    /// A kept `.vsix` by its SHA-256, for a node.
    pub async fn vsix(&self, sha256: &str) -> anyhow::Result<Option<BundledVsix>> {
        stored_vsix(&self.store, sha256)
    }
}

/// [`VscodeExtensions::extensions`] of a state.
fn resolved(st: &State) -> Vec<EditorExtension> {
    let mut out: Vec<EditorExtension> = Vec::new();
    for e in &st.entries {
        let ext = match e.source {
            Source::OpenVsx => EditorExtension { id: e.id.clone(), version: e.version.clone(), vsix: None },
            Source::Github if e.confirmed_by.is_some() && e.sha256.is_some() => {
                EditorExtension { id: e.id.clone(), version: e.version.clone(), vsix: e.sha256.clone() }
            }
            Source::Alternative => match &e.alternative {
                Some(alt) => EditorExtension { id: alt.clone(), version: None, vsix: None },
                None => continue,
            },
            _ => continue,
        };
        let excluded = st.excluded.iter().any(|x| x.id.eq_ignore_ascii_case(&ext.id));
        if !excluded && !out.iter().any(|o| o.id.eq_ignore_ascii_case(&ext.id)) {
            out.push(ext);
        }
    }
    out
}

/// The owner saved the server record from `prev` to `new`: each id this resolution adds that
/// the save dropped goes on the exclusion list (leader decision 2026-12-19), so a later read
/// does not add it back. Ids the resolution never added are not listed.
pub fn record_removals(store: &Store, prev: &[EditorExtension], new: &[EditorExtension], by: &str) -> anyhow::Result<()> {
    let mut st = load(store)?;
    let ours = resolved(&State { excluded: vec![], ..st.clone() });
    let now = now_ms();
    let mut changed = false;
    for p in prev {
        let dropped = !new.iter().any(|n| n.id.eq_ignore_ascii_case(&p.id));
        let from_us = ours.iter().any(|o| o.id.eq_ignore_ascii_case(&p.id));
        let listed = st.excluded.iter().any(|x| x.id.eq_ignore_ascii_case(&p.id));
        if dropped && from_us && !listed {
            st.excluded.push(Excluded { id: p.id.clone(), removed_by: by.into(), removed_at: now });
            changed = true;
        }
    }
    if changed {
        save(store, &st)?;
    }
    Ok(())
}

fn alternative(index: &ExtensionIndex, id: &str) -> Option<String> {
    index.alternatives.iter().find(|(k, _)| k.eq_ignore_ascii_case(id)).map(|(_, v)| v.clone())
}

fn load(store: &Store) -> anyhow::Result<State> {
    let text: Option<String> = store
        .conn()
        .query_row("SELECT json FROM vscode_extensions WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    Ok(match text {
        Some(t) => serde_json::from_str(&t)?,
        None => State::default(),
    })
}

fn save(store: &Store, st: &State) -> anyhow::Result<()> {
    store.conn().execute(
        "INSERT INTO vscode_extensions (id, json) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET json = excluded.json",
        params![serde_json::to_string(st)?],
    )?;
    Ok(())
}

/// The kept `.vsix` whose SHA-256 is `sha256`.
pub fn stored_vsix(store: &Store, sha256: &str) -> anyhow::Result<Option<BundledVsix>> {
    let row: Option<(String, Vec<u8>)> = store
        .conn()
        .query_row("SELECT ext_id, data FROM vscode_extension_vsix WHERE sha256 = ?1", params![sha256], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    Ok(row.map(|(id, data)| BundledVsix { id, sha256: sha256.into(), data }))
}

/// Names, in what a node is sent (`EditorSettingsPut`), the kept `.vsix` of each confirmed GitHub
/// extension it lists at the resolved version, as the theme's is named (SPEC FR-W6 (3)), so the
/// node installs it with no route to GitHub.
pub fn name_vsix(store: &Store, body: &mut ember_network::editor_config::NodeEditorSettings) -> anyhow::Result<()> {
    let st = load(store)?;
    for x in body.extensions.iter_mut().filter(|x| x.vsix.is_none()) {
        let Some(e) = st.entries.iter().find(|e| {
            e.source == Source::Github
                && e.confirmed_by.is_some()
                && e.id.eq_ignore_ascii_case(&x.id)
                && (x.version.is_none() || x.version == e.version)
        }) else {
            continue;
        };
        if e.sha256.is_some() {
            x.version.clone_from(&e.version);
            x.vsix.clone_from(&e.sha256);
        }
    }
    Ok(())
}

/// Reads a computer's list through its node's work client.
pub struct NodeLists(pub Arc<crate::computers::Computers>);

#[async_trait]
impl ListSource for NodeLists {
    async fn read(&self, computer: &str) -> anyhow::Result<Vec<InstalledExtension>> {
        let node = self.0.work(computer)?;
        Ok(tokio::time::timeout(NODE_READ_TIMEOUT, node.vscode_extensions()).await??)
    }
}

/// How long a node has to answer with its list.
pub const NODE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Open VSX, the CI index at [`INDEX_URL`] and `.vsix` downloads over HTTPS. The Microsoft
/// Marketplace is never called.
pub struct Web {
    http: reqwest::Client,
}

impl Web {
    pub fn new() -> anyhow::Result<Self> {
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).build()?;
        Ok(Web { http })
    }
}

/// The largest `.vsix` kept: what one work item carries to a node and the manager stores (SPEC
/// FR-W6 (3)).
pub const MAX_VSIX_BYTES: usize = ember_network::work::MAX_WRITE as usize;

#[async_trait]
impl Lookup for Web {
    async fn open_vsx(&self, id: &str) -> anyhow::Result<Option<String>> {
        let Some((ns, name)) = id.split_once('.') else { return Ok(None) };
        let r = self.http.get(format!("https://open-vsx.org/api/{ns}/{name}")).send().await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let v: serde_json::Value = r.error_for_status()?.json().await?;
        Ok(v.get("version").and_then(|v| v.as_str()).map(String::from))
    }

    async fn index(&self) -> anyhow::Result<ExtensionIndex> {
        Ok(self.http.get(INDEX_URL).send().await?.error_for_status()?.json().await?)
    }

    async fn download(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(url.starts_with("https://github.com/"), "a .vsix is downloaded only from GitHub releases: {url}");
        let mut res = self.http.get(url).send().await?.error_for_status()?;
        let mut data = Vec::new();
        // One byte over the limit is enough for `fetch` to refuse the file.
        while let Some(chunk) = res.chunk().await? {
            data.extend_from_slice(&chunk);
            if data.len() > MAX_VSIX_BYTES {
                break;
            }
        }
        Ok(data)
    }
}

// ---------------------------------------------------------------------------------------------
// API

/// | Method | Path | Body | Answer |
/// | ------ | ---- | ---- | ------ |
/// | GET | `/api/editor/vscode-extensions` | none | [`State`] |
/// | PUT | `/api/editor/vscode-extensions/source` (owner) | `{computer}` | [`State`] after a read |
/// | POST | `/api/editor/vscode-extensions/refresh` (owner) | none | [`State`] after a read |
/// | POST | `/api/editor/vscode-extensions/{id}/confirm` (owner) | none | [`State`]; 404 for an id that is not a GitHub entry |
/// | DELETE | `/api/editor/vscode-extensions/excluded/{id}` (owner) | none | [`State`]; the id is added again |
pub fn router(vx: Arc<VscodeExtensions>, editor: Arc<crate::editor_settings::EditorSettingsService>) -> axum::Router {
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route("/api/editor/vscode-extensions", get(get_state))
        .route("/api/editor/vscode-extensions/source", put(put_source))
        .route("/api/editor/vscode-extensions/refresh", post(post_refresh))
        .route("/api/editor/vscode-extensions/{id}/confirm", post(post_confirm))
        .route("/api/editor/vscode-extensions/excluded/{id}", axum::routing::delete(delete_excluded))
        .with_state(Api { vx, editor })
}

#[derive(Clone)]
struct Api {
    vx: Arc<VscodeExtensions>,
    editor: Arc<crate::editor_settings::EditorSettingsService>,
}

#[derive(Deserialize)]
struct SourceBody {
    computer: String,
}

type Answer = Result<axum::Json<State>, (axum::http::StatusCode, axum::Json<serde_json::Value>)>;

fn fail(status: axum::http::StatusCode, e: impl std::fmt::Display) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    (status, axum::Json(serde_json::json!({ "error": format!("{e:#}") })))
}

/// Puts what resolved into the server record (FR-W7) after a read or a confirmation.
async fn publish(api: &Api, st: State) -> Answer {
    let list = api.vx.extensions().await.map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    api.editor.add_extensions(&list).map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(axum::Json(st))
}

async fn get_state(axum::extract::State(api): axum::extract::State<Api>) -> Answer {
    api.vx.state().await.map(axum::Json).map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))
}

async fn put_source(axum::extract::State(api): axum::extract::State<Api>, axum::Json(body): axum::Json<SourceBody>) -> Answer {
    let computer = body.computer.trim();
    if computer.is_empty() {
        return Err(fail(axum::http::StatusCode::BAD_REQUEST, "computer is required"));
    }
    let st = api.vx.set_source(computer).await.map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    publish(&api, st).await
}

async fn post_refresh(axum::extract::State(api): axum::extract::State<Api>) -> Answer {
    let st = api.vx.refresh().await.map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    publish(&api, st).await
}

async fn post_confirm(
    axum::extract::State(api): axum::extract::State<Api>,
    axum::extract::Path(id): axum::extract::Path<String>,
    req: axum::extract::Request,
) -> Answer {
    let by = crate::editor_settings::caller_name(req.extensions());
    let current = api.vx.state().await.map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !current.entries.iter().any(|e| e.id.eq_ignore_ascii_case(&id) && e.source == Source::Github) {
        return Err(fail(axum::http::StatusCode::NOT_FOUND, format!("{id} is not a GitHub release extension of the current list")));
    }
    let st = api.vx.confirm(&id, &by).await.map_err(|e| fail(axum::http::StatusCode::BAD_GATEWAY, e))?;
    publish(&api, st).await
}

async fn delete_excluded(
    axum::extract::State(api): axum::extract::State<Api>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Answer {
    let st = api.vx.unexclude(&id).await.map_err(|e| fail(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    publish(&api, st).await
}
