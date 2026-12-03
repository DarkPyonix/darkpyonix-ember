//! Web screens: the pages the PWA window opens (SPEC `FR-S20`, for `FR-L41`; #1243).
//!
//! A screen is a row of `web_screens` in the server's store, `{id, title, source, session,
//! created_at}`, with one of three sources ([`Source`]):
//!
//! - `{kind: "files", computer, root, entry}`: a page an agent showed with the `web_screen_show`
//!   tool of `ember-channels` (`a2a/mcp.rs`). `root` is the page's folder on that computer, as
//!   the node resolved it (symlinks resolved), and `entry` the file in it that the empty path
//!   serves.
//! - `{kind: "port", computer, port}`: a listening port the computer's node lists.
//! - `{kind: "cli", cli}`: the page a registered CLI serves on this server (`web` of its record,
//!   [`super::tools`]); its id is `cli-<cli id>`.
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | POST   | `/api/a2a/web-screens` | `{path, title}` → 201 `Screen` (the agent route, runtime token) |
//! | GET    | `/api/web` | → `[Screen]`, newest first |
//! | POST   | `/api/web` | `{computer, port, title}` → 201 `Screen`; 404 when the node does not list the port |
//! | GET    | `/api/web/{screen}` | → `Screen` |
//! | DELETE | `/api/web/{screen}` | → 204 |
//! | any    | `/api/web/{screen}/` and `/api/web/{screen}/{*path}` | the file, or the proxied response |
//! | GET    | `/api/web-snapshots/{screen}` | → the `files` screen's folder as `application/x-tar`; 409 `needs_server` otherwise |
//!
//! Errors are `{error, code}`. The agent route checks the session's runtime token itself (it is
//! under `/api/a2a/`, `auth::token_exempt`); every other route sits in the main router behind
//! `auth::protect`, so it needs the server token or a device key (`FR-S11`) and passes the
//! Origin and Host rule (`FR-S10`).
//!
//! **Paths.** `web_screen_show` takes a path relative to the session's working folder (or an
//! absolute one inside it) on the session's computer. A `..` segment is refused before anything
//! is asked; then the node resolves the working folder and the path (`FsStat` gives the canonical
//! path, symlinks resolved) and the server refuses a result outside the folder. Serving does the
//! same against `root`: the node resolves `root/<path>` and a result outside `root` is a 404, so
//! neither `..` nor a symlink leaves it. The node still refuses anything outside its own roots.
//!
//! **Proxy.** A port or CLI screen is fetched over HTTP/1.1 on loopback of its machine: a node
//! port through the node's egress work (`EgressOpen`, a SOCKS5 CONNECT to `127.0.0.1:<port>` run
//! on the node, the in-process node for `local`), a CLI's port on this server directly. The
//! method, the body, the query and the headers pass through, except `Authorization`, `Cookie`,
//! Ember's owner key (`x-ember-owner`) and the hop-by-hop headers; `Host` names the loopback
//! port. The response comes back with its hop-by-hop headers removed.

mod tar;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri, Version};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::socks5::{self, Target};
use ember_network::work::{FileKind, FileStat, FsRead, RefusalCode};
use hyper_util::rt::TokioIo;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::a2a::{A2a, A2aError};
use crate::computers::{ComputerError, Computers, LOCAL};
use crate::events::AgentEvent;
use crate::session::Sessions;
use crate::store::{now_ms, Store};

pub(crate) const MIGRATION: &str = "
CREATE TABLE web_screens (
    id          TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    source_json TEXT NOT NULL,
    session     TEXT,
    created_at  INTEGER NOT NULL
);
";

/// Longest screen title, in characters.
pub const MAX_TITLE_CHARS: usize = 200;
/// Longest path `web_screen_show` takes, in bytes.
pub const MAX_PATH_BYTES: usize = 4096;
/// Largest file served from a `files` screen.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest snapshot (the archive, headers included).
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;
/// How long opening the loopback connection of a port or CLI screen may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where a screen's page comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    Files { computer: String, root: String, entry: String },
    Port { computer: String, port: u16 },
    Cli { cli: String },
}

/// One web screen.
#[derive(Clone, Debug, Serialize)]
pub struct Screen {
    pub id: String,
    pub title: String,
    pub source: Source,
    /// The conversation that made it (`web_screen_show`), else `None`.
    pub session: Option<String>,
    pub created_at: i64,
}

/// The screen id of CLI `cli`'s page.
pub fn cli_screen_id(cli: &str) -> String {
    format!("cli-{cli}")
}

// ---- store ---------------------------------------------------------------------------------

fn screen_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<Screen> {
    let source: String = row.get(2)?;
    let source = serde_json::from_str(&source)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(Screen { id: row.get(0)?, title: row.get(1)?, source, session: row.get(3)?, created_at: row.get(4)? })
}

fn insert(store: &Store, screen: &Screen) -> anyhow::Result<()> {
    store.conn().execute(
        "INSERT INTO web_screens (id, title, source_json, session, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![screen.id, screen.title, serde_json::to_string(&screen.source)?, screen.session, screen.created_at],
    )?;
    Ok(())
}

fn get_screen(store: &Store, id: &str) -> rusqlite::Result<Option<Screen>> {
    store
        .conn()
        .query_row(
            "SELECT id, title, source_json, session, created_at FROM web_screens WHERE id = ?1",
            [id],
            screen_of,
        )
        .optional()
}

fn list_screens(store: &Store) -> rusqlite::Result<Vec<Screen>> {
    let conn = store.conn();
    let mut query = conn.prepare(
        "SELECT id, title, source_json, session, created_at FROM web_screens ORDER BY created_at DESC, id",
    )?;
    let rows = query.query_map([], screen_of)?;
    rows.collect()
}

fn delete_screen(store: &Store, id: &str) -> rusqlite::Result<bool> {
    Ok(store.conn().execute("DELETE FROM web_screens WHERE id = ?1", [id])? > 0)
}

/// Keep the screen of CLI `cli` (FR-S20 (2)), titled after the CLI; called by `GET /api/tools`
/// while the CLI's port listens. An existing row keeps its id and creation time.
pub(crate) fn upsert_cli_screen(conn: &Connection, cli: &str, title: &str) -> rusqlite::Result<()> {
    let source = serde_json::to_string(&Source::Cli { cli: cli.to_string() })
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    conn.execute(
        "INSERT INTO web_screens (id, title, source_json, session, created_at) VALUES (?1, ?2, ?3, NULL, ?4)
         ON CONFLICT(id) DO UPDATE SET title = excluded.title, source_json = excluded.source_json",
        params![cli_screen_id(cli), title, source, now_ms()],
    )?;
    Ok(())
}

// ---- errors --------------------------------------------------------------------------------

/// A refused or failed call: the status and the `{error, code}` body.
#[derive(Debug)]
struct WebError {
    status: StatusCode,
    code: &'static str,
    error: String,
}

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.error, "code": self.code }))).into_response()
    }
}

fn fail(status: StatusCode, code: &'static str, error: impl Into<String>) -> WebError {
    WebError { status, code, error: error.into() }
}

fn internal(e: impl std::fmt::Display) -> WebError {
    tracing::error!("web screens: {e}");
    fail(StatusCode::INTERNAL_SERVER_ERROR, "internal", "the web screen store failed")
}

fn not_found() -> WebError {
    fail(StatusCode::NOT_FOUND, "not_found", "no such web screen or page")
}

fn computer_error(e: ComputerError) -> WebError {
    match e {
        ComputerError::NotFound(_) | ComputerError::BadRequest(_) => {
            fail(StatusCode::NOT_FOUND, "not_found", format!("{e:#}"))
        }
        ComputerError::Unreachable(..) => fail(StatusCode::BAD_GATEWAY, "unreachable", format!("{e:#}")),
        other => internal(other),
    }
}

fn unreachable(e: impl std::fmt::Display) -> WebError {
    fail(StatusCode::BAD_GATEWAY, "unreachable", format!("the page's machine did not answer: {e}"))
}

/// A failed file work while serving: a path the node does not have or refuses is a 404 (the page
/// asked for something that is not there), anything else a 502.
fn serve_error(e: WorkError) -> WebError {
    match e.code() {
        Some(RefusalCode::NotFound | RefusalCode::ForbiddenPath) => not_found(),
        _ => unreachable(e),
    }
}

// ---- router --------------------------------------------------------------------------------

#[derive(Clone)]
struct Web {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
    a2a: Arc<A2a>,
}

impl Web {
    fn store(&self) -> &Store {
        self.sessions.store()
    }
}

pub fn router(sessions: Arc<Sessions>, computers: Arc<Computers>, a2a: Arc<A2a>) -> Router {
    Router::new()
        .route("/api/a2a/web-screens", axum::routing::post(show))
        .route("/api/web", get(list).post(make_port_screen))
        .route("/api/web/{screen}", get(one).delete(remove))
        .route("/api/web/{screen}/", get(page_entry).post(page_entry).put(page_entry).patch(page_entry).delete(page_entry))
        .route("/api/web/{screen}/{*path}", get(page).post(page).put(page).patch(page).delete(page))
        .route("/api/web-snapshots/{screen}", get(snapshot))
        .with_state(Web { sessions, computers, a2a })
}

// ---- (1) web_screen_show -------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShowBody {
    path: String,
    title: String,
}

fn valid_title(title: &str) -> Result<String, WebError> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS || title.chars().any(char::is_control) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            format!("the title needs 1 to {MAX_TITLE_CHARS} characters and no control characters"),
        ));
    }
    Ok(title.to_string())
}

/// `POST /api/a2a/web-screens`: the agent route behind `web_screen_show`.
async fn show(State(w): State<Web>, headers: HeaderMap, Json(b): Json<ShowBody>) -> Result<impl IntoResponse, WebError> {
    let session = crate::a2a::api::caller(&w.a2a, &headers).map_err(|e| match e {
        A2aError::Unauthorized => fail(StatusCode::UNAUTHORIZED, "unauthorized", "the runtime token was not accepted"),
        other => internal(other),
    })?;
    let title = valid_title(&b.title)?;
    let rec = w.store().session(&session).map_err(internal)?.ok_or_else(not_found)?;
    let computer = w
        .computers
        .registry()
        .session_computer(&session)
        .map_err(internal)?
        .map_or_else(|| LOCAL.to_string(), |c| c.computer_id);
    let node = w.computers.work(&computer).map_err(computer_error)?;
    let (root, entry) = resolve_page(&node, &rec.cwd, &b.path).await?;
    let screen = Screen {
        id: uuid::Uuid::new_v4().to_string(),
        title,
        source: Source::Files { computer, root, entry },
        session: Some(session.clone()),
        created_at: now_ms(),
    };
    insert(w.store(), &screen).map_err(internal)?;
    let card = AgentEvent::WebScreen { screen: screen.id.clone(), title: screen.title.clone() };
    w.sessions.record_event(&session, &card).map_err(internal)?;
    Ok((StatusCode::CREATED, Json(screen)))
}

fn outside() -> WebError {
    fail(StatusCode::FORBIDDEN, "outside_working_folder", "the path is outside the session's working folder")
}

fn not_a_page() -> WebError {
    fail(StatusCode::BAD_REQUEST, "not_a_page", "the path is neither an .html file nor a folder with index.html")
}

/// The path of a page a session shows, resolved on its computer: `(root, entry)`.
async fn resolve_page(node: &WorkClient, cwd: &str, path: &str) -> Result<(String, String), WebError> {
    if path.trim().is_empty() || path.len() > MAX_PATH_BYTES || path.chars().any(char::is_control) {
        return Err(fail(StatusCode::BAD_REQUEST, "bad_request", "the path must be a non-empty file or folder path"));
    }
    if segments(path).any(|s| s == "..") {
        return Err(outside());
    }
    let target = if is_absolute(path) { path.to_string() } else { join(cwd, path) };
    let folder = node.fs_stat(cwd.to_string()).await.map_err(|e| match e.code() {
        Some(RefusalCode::NotFound | RefusalCode::ForbiddenPath) => {
            fail(StatusCode::CONFLICT, "no_working_folder", "the session's working folder is not readable on its computer")
        }
        _ => unreachable(e),
    })?;
    if folder.kind() != FileKind::Dir {
        return Err(fail(StatusCode::CONFLICT, "no_working_folder", "the session's working folder is not a folder"));
    }
    let found = node.fs_stat(target).await.map_err(|e| match e.code() {
        Some(RefusalCode::NotFound) => fail(StatusCode::NOT_FOUND, "not_found", "nothing is at that path"),
        Some(RefusalCode::ForbiddenPath) => outside(),
        _ => unreachable(e),
    })?;
    if !inside(&folder.path, &found.path) {
        return Err(outside());
    }
    match found.kind() {
        FileKind::File if is_html(&found.path) => {
            let (root, entry) = split_parent(&found.path).ok_or_else(not_a_page)?;
            Ok((root, entry))
        }
        FileKind::Dir => {
            let index = node.fs_stat(join(&found.path, "index.html")).await.map_err(|e| match e.code() {
                Some(RefusalCode::NotFound) => not_a_page(),
                Some(RefusalCode::ForbiddenPath) => outside(),
                _ => unreachable(e),
            })?;
            if !inside(&found.path, &index.path) {
                return Err(outside());
            }
            if index.kind() != FileKind::File {
                return Err(not_a_page());
            }
            Ok((found.path, "index.html".to_string()))
        }
        _ => Err(not_a_page()),
    }
}

/// The segments of a node path, split on `/` and `\` (a node may be Windows), empty ones dropped.
fn segments(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\']).filter(|s| !s.is_empty())
}

/// Whether a node path is absolute: `/…`, `\…`, or a drive `C:\` / `C:/`.
fn is_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(['/', '\\'])
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
}

fn join(dir: &str, rel: &str) -> String {
    if dir.ends_with(['/', '\\']) {
        format!("{dir}{rel}")
    } else {
        format!("{dir}/{rel}")
    }
}

/// Whether canonical `path` is `root` or below it, segment by segment.
fn inside(root: &str, path: &str) -> bool {
    let root: Vec<&str> = segments(root).collect();
    let path: Vec<&str> = segments(path).collect();
    path.len() >= root.len() && path[..root.len()] == root[..]
}

/// `(folder, file name)` of a canonical file path.
fn split_parent(path: &str) -> Option<(String, String)> {
    let at = path.rfind(['/', '\\'])?;
    let (dir, name) = (&path[..at], &path[at + 1..]);
    let dir = if dir.is_empty() || dir.ends_with(':') { &path[..=at] } else { dir };
    (!name.is_empty()).then(|| (dir.to_string(), name.to_string()))
}

fn extension(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default()
}

fn is_html(path: &str) -> bool {
    extension(path) == "html"
}

// ---- (3) a node port -----------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PortBody {
    computer: String,
    port: u16,
    title: String,
}

async fn make_port_screen(State(w): State<Web>, Json(b): Json<PortBody>) -> Result<impl IntoResponse, WebError> {
    let title = valid_title(&b.title)?;
    let node = w.computers.work(&b.computer).map_err(computer_error)?;
    let listed = node.list_ports().await.map_err(unreachable)?;
    if !listed.ports.iter().any(|p| p.port == u32::from(b.port)) {
        return Err(fail(StatusCode::NOT_FOUND, "port_not_listed", "the computer lists no such listening port"));
    }
    let screen = Screen {
        id: uuid::Uuid::new_v4().to_string(),
        title,
        source: Source::Port { computer: b.computer, port: b.port },
        session: None,
        created_at: now_ms(),
    };
    insert(w.store(), &screen).map_err(internal)?;
    Ok((StatusCode::CREATED, Json(screen)))
}

// ---- reading and removing ------------------------------------------------------------------

async fn list(State(w): State<Web>) -> Result<Json<Vec<Screen>>, WebError> {
    Ok(Json(list_screens(w.store()).map_err(internal)?))
}

async fn one(State(w): State<Web>, Path(id): Path<String>) -> Result<Json<Screen>, WebError> {
    Ok(Json(get_screen(w.store(), &id).map_err(internal)?.ok_or_else(not_found)?))
}

async fn remove(State(w): State<Web>, Path(id): Path<String>) -> Result<StatusCode, WebError> {
    if delete_screen(w.store(), &id).map_err(internal)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}

// ---- (4) serving ---------------------------------------------------------------------------

async fn page_entry(State(w): State<Web>, Path(id): Path<String>, req: Request) -> Response {
    serve(&w, &id, req).await.unwrap_or_else(IntoResponse::into_response)
}

async fn page(State(w): State<Web>, Path((id, _)): Path<(String, String)>, req: Request) -> Response {
    serve(&w, &id, req).await.unwrap_or_else(IntoResponse::into_response)
}

/// The page path of `uri` under `/api/web/<id>/`, still percent-encoded as the client sent it.
fn raw_page_path<'a>(uri: &'a Uri, id: &str) -> Option<&'a str> {
    uri.path().strip_prefix("/api/web/")?.strip_prefix(id)?.strip_prefix('/')
}

async fn serve(w: &Web, id: &str, req: Request) -> Result<Response, WebError> {
    let screen = get_screen(w.store(), id).map_err(internal)?.ok_or_else(not_found)?;
    // A screen id is a UUID or `cli-<cli id>`, which percent-encoding leaves as it is.
    let raw = raw_page_path(req.uri(), id).ok_or_else(not_found)?.to_string();
    match screen.source {
        Source::Files { computer, root, entry } => {
            if req.method() != Method::GET && req.method() != Method::HEAD {
                return Err(fail(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "a files screen is read with GET"));
            }
            let rel = percent_decode(&raw).ok_or_else(not_found)?;
            serve_file(w, &computer, &root, if rel.is_empty() { &entry } else { &rel }).await
        }
        Source::Port { computer, port } => {
            let target = target_of(&raw, "/", req.uri());
            let node = w.computers.work(&computer).map_err(computer_error)?;
            let io = open_node_port(&node, port).await?;
            proxy(io, port, &target, req).await
        }
        Source::Cli { cli } => {
            let (port, path) = super::tools::cli_web(w.store(), &cli).map_err(internal)?.ok_or_else(not_found)?;
            let target = target_of(&raw, &path, req.uri());
            let io = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(("127.0.0.1", port)))
                .await
                .map_err(|_| unreachable("timed out"))?
                .map_err(unreachable)?;
            proxy(io, port, &target, req).await
        }
    }
}

/// The request target on the page's server: `/<raw>` (the entry path for an empty one) and the
/// query.
fn target_of(raw: &str, entry: &str, uri: &Uri) -> String {
    let path = if raw.is_empty() { entry.to_string() } else { format!("/{raw}") };
    match uri.query() {
        Some(q) => format!("{path}?{q}"),
        None => path,
    }
}

/// `%XX` decoded; `None` for a bad escape or a result that is not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// File `rel` of a `files` screen, read through the node's file work and never outside `root`.
async fn serve_file(w: &Web, computer: &str, root: &str, rel: &str) -> Result<Response, WebError> {
    // An empty segment (`a//b`, a leading `/`), `..`, `.` or a drive letter never names a file in
    // the folder; the canonical check below would refuse them too.
    if rel.split(['/', '\\']).any(|s| s.is_empty() || s == ".." || s == "." || s.contains(':')) || rel.contains('\0') {
        return Err(not_found());
    }
    let node = w.computers.work(computer).map_err(computer_error)?;
    let root = node.fs_stat(root.to_string()).await.map_err(serve_error)?.path;
    let mut file = node.fs_stat(join(&root, rel)).await.map_err(serve_error)?;
    if file.kind() == FileKind::Dir {
        file = node.fs_stat(join(&file.path, "index.html")).await.map_err(serve_error)?;
    }
    if !inside(&root, &file.path) || file.kind() != FileKind::File {
        return Err(not_found());
    }
    if file.size > MAX_FILE_BYTES {
        return Err(fail(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the file is too large to serve"));
    }
    let data = read_all(&node, &file).await.map_err(serve_error)?;
    Ok((
        [
            (header::CONTENT_TYPE, content_type(&file.path)),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        data,
    )
        .into_response())
}

/// The whole of `file`, in the node's read ranges.
async fn read_all(node: &WorkClient, file: &FileStat) -> Result<Vec<u8>, WorkError> {
    let mut data = Vec::with_capacity(file.size.min(MAX_FILE_BYTES) as usize);
    loop {
        let read = node.fs_read(FsRead { path: file.path.clone(), offset: data.len() as u64, ..Default::default() }).await?;
        data.extend_from_slice(&read.data);
        if read.head.eof || read.data.is_empty() {
            return Ok(data);
        }
        if data.len() as u64 > MAX_FILE_BYTES {
            return Err(WorkError::Refused {
                code: RefusalCode::TooLarge,
                message: "the file grew past the serving limit".into(),
                errno: "EFBIG".into(),
                actual_sha256: None,
            });
        }
    }
}

/// The `Content-Type` for a file name's extension.
fn content_type(path: &str) -> &'static str {
    match extension(path).as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// A TCP connection to `127.0.0.1:port` of the node, opened by the node (its egress work).
async fn open_node_port(node: &WorkClient, port: u16) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + 'static, WebError> {
    let open = async {
        let mut io = node.open_egress().await.map_err(unreachable)?.into_io();
        let target = Target::Ip(SocketAddr::from(([127, 0, 0, 1], port)));
        let reply = socks5::client_connect(&mut io, &target, None).await.map_err(unreachable)?;
        if reply != socks5::reply::SUCCEEDED {
            return Err(unreachable(format!("nothing accepted a connection on port {port}")));
        }
        Ok(io)
    };
    tokio::time::timeout(CONNECT_TIMEOUT, open).await.map_err(|_| unreachable("timed out"))?
}

/// Headers that belong to one connection (RFC 9110 7.6.1) and never pass a proxy.
const HOP_BY_HOP: &[&str] =
    &["connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

/// `headers` without the hop-by-hop ones, those `Connection` names, and `also`.
fn passed(headers: &HeaderMap, also: &[&str]) -> HeaderMap {
    let named: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .collect();
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n) || also.contains(&n) || named.iter().any(|c| c == n) {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out
}

/// Send `req` to the page's server on `io` as `target` and return its answer.
async fn proxy<IO>(io: IO, port: u16, target: &str, req: Request) -> Result<Response, WebError>
where
    IO: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (parts, body) = req.into_parts();
    let dropped = ["authorization", "cookie", "host", crate::owner::OWNER_HEADER];
    let mut headers = passed(&parts.headers, &dropped);
    let host = HeaderValue::from_str(&format!("127.0.0.1:{port}")).map_err(internal)?;
    headers.insert(header::HOST, host);
    let mut out = axum::http::Request::builder().method(parts.method).uri(target).body(body).map_err(|e| {
        fail(StatusCode::BAD_REQUEST, "bad_request", format!("the page request cannot be forwarded: {e}"))
    })?;
    *out.headers_mut() = headers;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Body>(TokioIo::new(io)).await.map_err(unreachable)?;
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::debug!("web screen proxy connection ended: {e}");
        }
    });
    let answer = sender.send_request(out).await.map_err(unreachable)?;
    let (mut parts, body) = answer.into_parts();
    parts.headers = passed(&parts.headers, &[]);
    // The page's server may answer HTTP/1.0; the client's connection is ours.
    parts.version = Version::HTTP_11;
    Ok(Response::from_parts(parts, Body::new(body)))
}

// ---- (5) snapshot --------------------------------------------------------------------------

fn needs_server() -> Response {
    (StatusCode::CONFLICT, Json(json!({ "error": "needs_server", "code": "needs_server" }))).into_response()
}

fn too_large() -> WebError {
    fail(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the screen's folder is too large to snapshot")
}

/// `GET /api/web-snapshots/{screen}`: a `files` screen's folder as a tar, for the offline-page
/// install (FR-L41). A folder inside it is walked; a symlink is kept as the file it points to
/// only when that file is inside the folder, and left out otherwise, so the archive holds exactly
/// the folder.
async fn snapshot(State(w): State<Web>, Path(id): Path<String>) -> Response {
    let screen = match get_screen(w.store(), &id) {
        Ok(Some(s)) => s,
        Ok(None) => return not_found().into_response(),
        Err(e) => return internal(e).into_response(),
    };
    let Source::Files { computer, root, .. } = screen.source else {
        return needs_server();
    };
    match archive(&w, &computer, &root).await {
        Ok(data) => ([(header::CONTENT_TYPE, "application/x-tar")], data).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn archive(w: &Web, computer: &str, root: &str) -> Result<Vec<u8>, WebError> {
    let node = w.computers.work(computer).map_err(computer_error)?;
    let root = node.fs_stat(root.to_string()).await.map_err(serve_error)?.path;
    let mut tar = tar::Tar::default();
    let mut folders = vec![String::new()];
    while let Some(rel) = folders.pop() {
        let at = if rel.is_empty() { root.clone() } else { join(&root, &rel) };
        let listing = node.fs_list(at).await.map_err(serve_error)?;
        for entry in listing.entries {
            if entry.name.is_empty() || entry.name == "." || entry.name == ".." || entry.name.contains(['/', '\\']) {
                continue;
            }
            let child = if rel.is_empty() { entry.name.clone() } else { format!("{rel}/{}", entry.name) };
            let file = match entry.kind() {
                FileKind::Dir => {
                    tar.dir(&child);
                    folders.push(child);
                    continue;
                }
                FileKind::File | FileKind::Symlink => match node.fs_stat(join(&root, &child)).await {
                    Ok(st) if st.kind() == FileKind::File && inside(&root, &st.path) => st,
                    Ok(_) => continue,
                    Err(e) if matches!(e.code(), Some(RefusalCode::NotFound | RefusalCode::ForbiddenPath)) => continue,
                    Err(e) => return Err(unreachable(e)),
                },
                _ => continue,
            };
            if tar.size() as u64 + file.size > MAX_SNAPSHOT_BYTES as u64 {
                return Err(too_large());
            }
            let data = read_all(&node, &file).await.map_err(serve_error)?;
            tar.file(&child, &data);
        }
        if tar.size() > MAX_SNAPSHOT_BYTES {
            return Err(too_large());
        }
    }
    Ok(tar.finish())
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderName;

    use super::*;

    #[test]
    fn fr_s20_paths_compare_by_segment() {
        assert!(inside("/w", "/w"));
        assert!(inside("/w", "/w/page/index.html"));
        assert!(!inside("/w", "/work/x.html"));
        assert!(!inside("/w/page", "/w"));
        assert!(inside(r"C:\w", r"C:\w\a.html"));
        assert!(!inside(r"C:\w", r"D:\w\a.html"));
        assert!(inside("/", "/w/a.html"));
        assert!(is_absolute("/a") && is_absolute(r"C:\a") && is_absolute("C:/a") && !is_absolute("a/b"));
        assert_eq!(split_parent("/w/a.html"), Some(("/w".into(), "a.html".into())));
        assert_eq!(split_parent("/a.html"), Some(("/".into(), "a.html".into())));
        assert_eq!(split_parent(r"C:\a.html"), Some((r"C:\".into(), "a.html".into())));
    }

    #[test]
    fn fr_s20_percent_decoding_and_targets() {
        assert_eq!(percent_decode("a%20b/%2E%2E").as_deref(), Some("a b/.."));
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("%ff"), None);
        let uri: Uri = "/api/web/cli-x/api/save?draft=1".parse().unwrap();
        assert_eq!(raw_page_path(&uri, "cli-x"), Some("api/save"));
        assert_eq!(target_of("api/save", "/ui", &uri), "/api/save?draft=1");
        let uri: Uri = "/api/web/cli-x/".parse().unwrap();
        assert_eq!(raw_page_path(&uri, "cli-x"), Some(""));
        assert_eq!(target_of("", "/ui", &uri), "/ui");
        assert_eq!(raw_page_path(&"/api/web/cli-xy/a".parse().unwrap(), "cli-x"), None);
    }

    #[test]
    fn fr_s20_hop_by_hop_and_credentials_are_dropped() {
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("authorization", "Bearer t"),
            ("cookie", "a=1"),
            ("x-ember-owner", "k"),
            ("connection", "keep-alive, x-private"),
            ("x-private", "1"),
            ("transfer-encoding", "chunked"),
            ("x-page", "kept"),
        ] {
            h.append(HeaderName::from_static(k), HeaderValue::from_static(v));
        }
        let out = passed(&h, &["authorization", "cookie", "host", crate::owner::OWNER_HEADER]);
        let names: Vec<&str> = out.keys().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-page"]);
    }

    #[test]
    fn fr_s20_content_types_follow_the_extension() {
        assert_eq!(content_type("/w/index.HTML"), "text/html; charset=utf-8");
        assert_eq!(content_type("/w/app.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("/w/logo.svg"), "image/svg+xml");
        assert_eq!(content_type("/w/noext"), "application/octet-stream");
    }
}
