//! Extension management for the Ember editor's OSE (SPEC FR-W4, #459, EDITOR-PARITY task 6; search
//! and uninstall: SPEC FR-L31.14, #446).
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | POST | `/api/computers/{id}/ide/extensions` | `{"id":"publisher.name","version":"1.2.3","market":"<id>"}` | 200 `{installed,id,output}` |
//! | DELETE | `/api/computers/{id}/ide/extensions/{publisher.name}` | none | 200 `{uninstalled,id,output}` |
//! | GET | `/api/ide/extensions/search?q=<text>&offset=<n>&market=<id>` | none | 200 `{offset,total,extensions}` |
//!
//! Every computer's OSE runs on its node, the local computer's on the node the composing binary
//! hands this server (SPEC FR-D1): install and uninstall use the node work protocol, and the
//! manager's status and body are returned unchanged (502 when the node does not answer; a node
//! that refuses this server, not the caller, is 502 `node_auth_failed`). An unknown computer is
//! 404. The id and version are checked against a strict pattern
//! (`ember_network::editor_config::extension_spec`): no VSIX paths, no URLs, nothing
//! that starts with `-`. The OSE binary runs directly (no shell) with the computer's data dir;
//! at most one install or uninstall per computer runs at a time (a second answers 409); a run is
//! killed after 120 s (child and process group). The OSE child gets a cleared environment
//! (allowlist only). A failed run answers 502 with what it printed (at most 16 KiB).
//!
//! **Search goes through this server, never from the client** (FR-L31.14). The gallery host is
//! the constant [`OPEN_VSX`]; a request supplies only the query text and an offset, so the route
//! cannot be pointed at another host. The upstream request carries no Ember credential, follows no
//! redirect, times out after [`SEARCH_TIMEOUT`] and reads at most [`SEARCH_BODY_CAP`] bytes. The
//! answer is rebuilt into fixed fields with capped text; URL fields are dropped, so a client never
//! fetches a third-party URL; an entry whose id the install route would refuse is dropped.
//!
//! **Install from a user market** (FR-L31.14a (4)): the server downloads the file and hands it to
//! the node (`market_vsix`). From Open VSX the OSE downloads it itself.
//!
//! There is no list route: the installed list is the scan the editor session reads on the OSE
//! management connection. The routes sit in the token-protected router and are not exempt; the
//! guest door never serves them.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::ide_markets::{Markets, Resolve, OPEN_VSX_ID};
use super::market_vsix::MarketError;
use crate::computers::{Computers, LOCAL};
use crate::computers::valid_computer_id;
use ember_network::editor_config::extension_spec;

/// The gallery the OSE installs from (`.github/scripts/ose/README.md`, `extensionsGallery`).
pub const OPEN_VSX: &str = "https://open-vsx.org";
/// Longest wait for one gallery search.
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The most bytes read from one gallery answer.
pub const SEARCH_BODY_CAP: usize = 1024 * 1024;
/// Results asked for per page.
pub const SEARCH_PAGE: usize = 30;
/// The longest query text, in characters.
pub const SEARCH_QUERY_MAX: usize = 200;
/// The largest offset a request may ask for.
pub const SEARCH_OFFSET_MAX: u64 = 10_000;
const NAME_MAX: usize = 120;
const DESCRIPTION_MAX: usize = 400;
const VERSION_MAX: usize = 64;

/// One search result as the client gets it. No URL of the gallery is passed on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GalleryExtension {
    /// `namespace.name`: what the install route takes.
    pub id: String,
    pub name: String,
    pub namespace: String,
    pub display_name: String,
    pub description: String,
    pub version: String,
    pub downloads: u64,
    pub verified: bool,
    pub deprecated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchPage {
    pub offset: u64,
    /// How many extensions match in all (`totalSize`).
    pub total: u64,
    pub extensions: Vec<GalleryExtension>,
}

/// Text from the gallery: control characters become spaces, the ends are trimmed, and at most
/// `max` characters are kept.
fn clean(v: Option<&Value>, max: usize) -> String {
    let text = v.and_then(Value::as_str).unwrap_or_default();
    let flat: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    flat.trim().chars().take(max).collect::<String>().trim_end().to_string()
}

/// Rebuilds an Open VSX `/api/-/search` answer (`{offset,totalSize,extensions:[{namespace,name,
/// version,displayName,description,downloadCount,verified,deprecated,...}]}`) into a
/// [`SearchPage`]. An entry without a namespace or a name, or whose `namespace.name` is not an id
/// the install route accepts, is dropped. Anything that is not that JSON object is an error.
pub fn parse_search(body: &[u8]) -> Result<SearchPage, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("the gallery answer is not JSON: {e}"))?;
    let list = v
        .get("extensions")
        .and_then(Value::as_array)
        .ok_or_else(|| "the gallery answer has no extensions list".to_string())?;
    let extensions: Vec<GalleryExtension> = list
        .iter()
        .take(SEARCH_PAGE)
        .filter_map(|e| {
            let namespace = clean(e.get("namespace"), NAME_MAX);
            let name = clean(e.get("name"), NAME_MAX);
            let id = format!("{namespace}.{name}");
            extension_spec(&id, None).ok()?;
            let display = clean(e.get("displayName"), NAME_MAX);
            Some(GalleryExtension {
                display_name: if display.is_empty() { name.clone() } else { display },
                description: clean(e.get("description"), DESCRIPTION_MAX),
                version: clean(e.get("version"), VERSION_MAX),
                downloads: e.get("downloadCount").and_then(Value::as_u64).unwrap_or(0),
                verified: e.get("verified").and_then(Value::as_bool).unwrap_or(false),
                deprecated: e.get("deprecated").and_then(Value::as_bool).unwrap_or(false),
                id,
                name,
                namespace,
            })
        })
        .collect();
    Ok(SearchPage {
        offset: v.get("offset").and_then(Value::as_u64).unwrap_or(0),
        total: v.get("totalSize").and_then(Value::as_u64).unwrap_or(extensions.len() as u64),
        extensions,
    })
}

/// The query text a search may send: trimmed, 1 to [`SEARCH_QUERY_MAX`] characters, no control
/// characters.
pub fn search_query(q: &str) -> Result<String, String> {
    let q = q.trim();
    if q.is_empty() {
        return Err("q must not be empty".into());
    }
    if q.chars().count() > SEARCH_QUERY_MAX {
        return Err(format!("q must be at most {SEARCH_QUERY_MAX} characters"));
    }
    if q.chars().any(char::is_control) {
        return Err("q must not contain control characters".into());
    }
    Ok(q.to_string())
}

/// The extension gallery the search asks. Production uses [`Gallery::open_vsx`]; a test names a
/// loopback fake with [`Gallery::with_base`]. There is no environment override.
#[derive(Clone)]
pub struct Gallery {
    base: String,
    http: reqwest::Client,
}

impl Gallery {
    pub fn open_vsx() -> Gallery {
        Gallery::with_base(OPEN_VSX)
    }

    /// A gallery at `base` (scheme and host, no trailing path). Its HTTP client is separate from
    /// every other client of the server: no default headers, so no credential can ride along; no
    /// redirects, so the fixed host cannot send the server elsewhere.
    pub fn with_base(base: &str) -> Gallery {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(SEARCH_TIMEOUT)
            .connect_timeout(SEARCH_TIMEOUT)
            .user_agent("ember-server")
            .build()
            .expect("the gallery HTTP client builds from constants");
        Gallery { base: base.trim_end_matches('/').to_string(), http }
    }

    /// One page of search results. Errors are messages for a 502.
    pub async fn search(&self, q: &str, offset: u64) -> Result<SearchPage, String> {
        let size = SEARCH_PAGE.to_string();
        let offset = offset.to_string();
        let mut res = self
            .http
            .get(format!("{}/api/-/search", self.base))
            .query(&[
                ("query", q),
                ("size", size.as_str()),
                ("offset", offset.as_str()),
                ("sortBy", "relevance"),
                ("sortOrder", "desc"),
            ])
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("the extension gallery cannot be reached: {}", e.without_url()))?;
        let status = res.status();
        if !status.is_success() {
            return Err(format!("the extension gallery answered {status}"));
        }
        let mut body: Vec<u8> = Vec::new();
        loop {
            match res.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > SEARCH_BODY_CAP {
                        return Err("the extension gallery answer is too large".into());
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => return Err(format!("the extension gallery answer was cut off: {}", e.without_url())),
            }
        }
        parse_search(&body)
    }
}

#[derive(Clone)]
struct St {
    computers: Arc<Computers>,
    /// The Open VSX gallery (a loopback fake in tests).
    gallery: Gallery,
    /// The user's markets (FR-L31.14a); none in the tests that name only Open VSX.
    markets: Option<Arc<Markets>>,
}

pub fn router(computers: Arc<Computers>, markets: Arc<Markets>) -> Router {
    routes(St { computers, gallery: Gallery::open_vsx(), markets: Some(markets) })
}

/// Like [`router`] with the Open VSX gallery given and no user markets (tests name a loopback
/// fake).
pub fn router_with_gallery(computers: Arc<Computers>, gallery: Gallery) -> Router {
    routes(St { computers, gallery, markets: None })
}

fn routes(st: St) -> Router {
    Router::new()
        .route("/api/computers/{id}/ide/extensions", post(install))
        .route("/api/computers/{id}/ide/extensions/{extension}", delete(uninstall))
        .route("/api/ide/extensions/search", get(search))
        .with_state(st)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallRequest {
    id: String,
    version: Option<String>,
    /// A market id (FR-L31.14a); Open VSX when absent. Never a host.
    market: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchParams {
    q: String,
    #[serde(default)]
    offset: u64,
    /// A market id (FR-L31.14a); Open VSX when absent. Never a host.
    #[serde(default)]
    market: Option<String>,
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// Where the OSE of a computer is.
enum Place {
    /// The node of a registered computer (SPEC FR-W4c).
    Node,
    /// Nowhere: the answer to give.
    Refused(Response),
}

fn place(st: &St, computer: &str) -> Place {
    if !valid_computer_id(computer) {
        return Place::Refused(error(StatusCode::BAD_REQUEST, "invalid computer id"));
    }
    if computer == LOCAL {
        return Place::Node;
    }
    match st.computers.registry().get(computer) {
        Ok(Some(_)) => Place::Node,
        Ok(None) => Place::Refused(error(StatusCode::NOT_FOUND, format!("unknown computer: {computer}"))),
        Err(e) => Place::Refused(error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))),
    }
}

/// Longest wait for a forwarded install: the node's own 120 s run limit plus the round trip.
const NODE_INSTALL_TIMEOUT: Duration = Duration::from_secs(150);

fn node_response(
    computer: &str,
    res: Result<Result<(u16, Vec<u8>), ember_network::work::client::WorkError>, tokio::time::error::Elapsed>,
) -> Response {
    use ember_network::work::{client::WorkError, RefusalCode};

    match res {
        Ok(Ok((status, _))) if super::ide::node_refused_server(status) => super::ide::node_auth_failed(computer),
        Ok(Ok((status, bytes))) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            bytes,
        ).into_response(),
        Ok(Err(WorkError::Unauthorized)) => super::ide::node_auth_failed(computer),
        Ok(Err(WorkError::Refused { code, message, .. })) => {
            let (status, code) = match code {
                RefusalCode::BadRequest => (StatusCode::BAD_REQUEST, "bad_request"),
                RefusalCode::ManagerNotInstalled => (StatusCode::SERVICE_UNAVAILABLE, super::ide::MANAGER_NOT_INSTALLED),
                RefusalCode::OseNotInstalled => (StatusCode::SERVICE_UNAVAILABLE, super::ide::OSE_NOT_INSTALLED),
                RefusalCode::ManagerUnreachable => (StatusCode::BAD_GATEWAY, super::ide::MANAGER_UNREACHABLE),
                RefusalCode::ManagerError => (StatusCode::BAD_GATEWAY, super::ide::MANAGER_ERROR),
                _ => (StatusCode::BAD_GATEWAY, super::ide::NODE_ERROR),
            };
            (status, Json(json!({ "code": code, "error": message }))).into_response()
        }
        Ok(Err(e)) => error(StatusCode::BAD_GATEWAY, format!("node unreachable: {e}")),
        Err(_) => error(StatusCode::BAD_GATEWAY, "node unreachable: the extension request timed out"),
    }
}

/// The user market `id` names with its checked address, `None` for Open VSX (named or not), or
/// the answer: 404 for a market the server does not have, 403 for a refused one.
fn user_market(st: &St, id: Option<&str>) -> Result<Option<(Arc<Markets>, String)>, Box<Response>> {
    let id = id.unwrap_or(OPEN_VSX_ID);
    if id == OPEN_VSX_ID {
        return Ok(None);
    }
    let unknown = || Err(Box::new(error(StatusCode::NOT_FOUND, format!("no market {id:?}"))));
    let Some(markets) = &st.markets else { return unknown() };
    match markets.resolve(id) {
        Ok(Resolve::Url(base)) => Ok(Some((markets.clone(), base))),
        Ok(Resolve::Unknown) => unknown(),
        Ok(Resolve::Refused(r)) => Err(Box::new(error(StatusCode::FORBIDDEN, r.to_string()))),
        Err(e) => Err(Box::new(error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))),
    }
}

async fn install_on_node(st: &St, computer: &str, body: &[u8]) -> Response {
    let request: InstallRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("bad request body: {e}")),
    };
    let market = match user_market(st, request.market.as_deref()) {
        Ok(market) => market,
        Err(answer) => return *answer,
    };
    let node = match st.computers.work(computer) {
        Ok(node) => node,
        Err(e) => return error(StatusCode::BAD_GATEWAY, format!("node unreachable: {e:#}")),
    };
    if let Some((markets, base)) = market {
        if let Err(m) = extension_spec(&request.id, request.version.as_deref()) {
            return error(StatusCode::BAD_REQUEST, m);
        }
        let installed = super::market_vsix::install(
            markets.probe(), &base, &node, &request.id, request.version.as_deref(), NODE_INSTALL_TIMEOUT,
        )
        .await;
        return match installed {
            Ok(answer) => node_response(computer, Ok(Ok(answer))),
            Err(MarketError::Node(e)) => node_response(computer, Ok(Err(e))),
            Err(e @ (MarketError::NoFile(_) | MarketError::NoVersion(_))) => error(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()),
            Err(e) => error(StatusCode::BAD_GATEWAY, e.to_string()),
        };
    }
    node_response(computer, tokio::time::timeout(
        NODE_INSTALL_TIMEOUT, node.install_ose_extension(&request.id, request.version.as_deref())
    ).await)
}

async fn uninstall_on_node(st: &St, computer: &str, extension: &str) -> Response {
    if let Err(m) = extension_spec(extension, None) {
        return error(StatusCode::BAD_REQUEST, m);
    }
    let node = match st.computers.work(computer) {
        Ok(node) => node,
        Err(e) => return error(StatusCode::BAD_GATEWAY, format!("node unreachable: {e:#}")),
    };
    node_response(computer, tokio::time::timeout(NODE_INSTALL_TIMEOUT, node.remove_ose_extension(extension)).await)
}

async fn install(State(st): State<St>, Path(computer): Path<String>, body: Bytes) -> Response {
    match place(&st, &computer) {
        Place::Node => install_on_node(&st, &computer, &body).await,
        Place::Refused(answer) => answer,
    }
}

async fn uninstall(State(st): State<St>, Path((computer, extension)): Path<(String, String)>) -> Response {
    match place(&st, &computer) {
        Place::Node => uninstall_on_node(&st, &computer, &extension).await,
        Place::Refused(answer) => answer,
    }
}

async fn search(State(st): State<St>, params: Result<Query<SearchParams>, QueryRejection>) -> Response {
    let Query(params) = match params {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("bad query: {e}")),
    };
    let q = match search_query(&params.q) {
        Ok(q) => q,
        Err(m) => return error(StatusCode::BAD_REQUEST, m),
    };
    if params.offset > SEARCH_OFFSET_MAX {
        return error(StatusCode::BAD_REQUEST, format!("offset must be at most {SEARCH_OFFSET_MAX}"));
    }
    let other;
    let gallery = match user_market(&st, params.market.as_deref()) {
        Ok(None) => &st.gallery,
        Ok(Some((_, base))) => {
            other = Gallery::with_base(&base);
            &other
        }
        Err(answer) => return *answer,
    };
    match gallery.search(&q, params.offset).await {
        Ok(page) => Json(page).into_response(),
        Err(m) => error(StatusCode::BAD_GATEWAY, m),
    }
}
