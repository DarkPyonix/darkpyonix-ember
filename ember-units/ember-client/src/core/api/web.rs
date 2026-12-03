//! Web screens (FR-S20, #1243): the pages the PWA window (FR-L41) opens, on [`Api`]. Shapes
//! mirror the server's `GET /api/web` records. The window itself waits on the toolkit WebView;
//! [`Api::web_resource`] is the call its `ember-web://` scheme handler makes, so the page never
//! holds a server credential.

use http::{header, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{peer_err, seg, Api, ApiError, ApiResult, Reach, PEER_HOST, SERVER_SERVICE};

/// Where a web screen's page comes from (server `WebSource`, tagged by `kind`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WebSource {
    /// A page an agent showed from a conversation: `entry` below the folder `root` on
    /// `computer`.
    Files { computer: String, root: String, entry: String },
    /// A listening port of a computer (the session bar's 웹 페이지 menu, FR-L18).
    Port { computer: String, port: u16 },
    /// The page a registered CLI serves (FR-S20 (2)).
    Cli { cli: String },
    /// A source kind from a newer server: the screen still lists, and one unknown screen does
    /// not fail the whole list.
    #[serde(other)]
    Unknown,
}

/// One web screen (`GET /api/web`, `GET /api/web/{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebScreen {
    pub id: String,
    pub title: String,
    pub source: WebSource,
    /// The session that showed it, when one did.
    #[serde(default)]
    pub session: Option<String>,
    /// Unix seconds.
    pub created_at: i64,
}

/// The `web` of a registered CLI in `GET /api/tools` (FR-S20 (2)): the loopback port and path
/// where the CLI serves its page, and the screen to open, present only while the port listens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliWeb {
    pub port: u16,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

/// A page resource as the server answered it: any status, the page's own errors included, is
/// the page's answer and goes to the window as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebResource {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Bytes,
}

/// Why fetching a page resource failed.
#[derive(Debug, thiserror::Error)]
pub enum WebResourceError {
    /// The path has a `.` or `..` part. A URL resolves those before it is sent, so the request
    /// would leave the screen for another `/api` route with the client's credential; nothing is
    /// sent.
    #[error("the path leaves its web screen")]
    Refused,
    #[error(transparent)]
    Api(#[from] ApiError),
}

/// Why taking a screen's snapshot failed.
#[derive(Debug, thiserror::Error)]
pub enum WebSnapshotError {
    /// 409 `needs_server`: the page needs its server (a CLI's or a node port's), so it cannot be
    /// installed as an offline page (FR-L41).
    #[error("the web screen needs its server")]
    NeedsServer,
    #[error(transparent)]
    Api(#[from] ApiError),
}

impl WebSnapshotError {
    fn from_api(e: ApiError) -> WebSnapshotError {
        match &e {
            ApiError::Status { status: 409, message, code }
                if code.as_deref() == Some("needs_server") || message == "needs_server" =>
            {
                WebSnapshotError::NeedsServer
            }
            _ => WebSnapshotError::Api(e),
        }
    }
}

/// Path of `GET /web/{id}/{path}` (below `/api`): each part of `path` encoded, a leading `/`
/// dropped, the query string kept as it is. `None` when a part is `.` or `..`.
pub(crate) fn web_resource_path(id: &str, path: &str) -> Option<String> {
    let (path, query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.split('/').any(|p| p == "." || p == "..") {
        return None;
    }
    let parts: Vec<String> = path.split('/').map(seg).collect();
    let mut out = format!("/web/{}/{}", seg(id), parts.join("/"));
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    Some(out)
}

impl Api {
    /// Every web screen on the server.
    pub async fn web_screens(&self) -> ApiResult<Vec<WebScreen>> {
        self.get("/web").await
    }

    /// One web screen; 404 when it is gone.
    pub async fn web_screen(&self, id: &str) -> ApiResult<WebScreen> {
        self.get(&format!("/web/{}", seg(id))).await
    }

    /// Make a screen of a computer's listening port (FR-S20 (3)). A port the computer does not
    /// list is a 404.
    pub async fn open_port_screen(&self, computer: &str, port: u16, title: &str) -> ApiResult<WebScreen> {
        Self::decode(self.post("/web", json!({ "computer": computer, "port": port, "title": title })).await?)
    }

    /// Remove a web screen.
    pub async fn delete_web_screen(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &format!("/web/{}", seg(id)), None).await?)?;
        Ok(())
    }

    /// One resource of a screen's page (`GET /api/web/{id}/{path}`), with the client's own
    /// credential: the call the PWA window's `ember-web://` scheme handler makes. `path` may
    /// carry a query string. Every status the server answers is returned, not raised.
    pub async fn web_resource(&self, id: &str, path: &str) -> Result<WebResource, WebResourceError> {
        let path = web_resource_path(id, path).ok_or(WebResourceError::Refused)?;
        let (status, content_type, body) = self.get_typed(&path).await?;
        Ok(WebResource { status: status.as_u16(), content_type, body })
    }

    /// A `files` screen's folder as a tar (`GET /api/web-snapshots/{id}`), for the offline-page
    /// install (FR-L41). A screen that needs its server is [`WebSnapshotError::NeedsServer`].
    pub async fn web_snapshot(&self, id: &str) -> Result<Bytes, WebSnapshotError> {
        let raw = self
            .send(Method::GET, &format!("/web-snapshots/{}", seg(id)), None)
            .await
            .map_err(WebSnapshotError::Api)?;
        Ok(Self::check(raw).map_err(WebSnapshotError::from_api)?.body)
    }

    /// `GET <path>` (below `/api`) answered with its status, `Content-Type` and body, whatever
    /// the status.
    async fn get_typed(&self, path: &str) -> ApiResult<(StatusCode, Option<String>, Bytes)> {
        let content_type = |h: &http::HeaderMap| h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_string);
        match &self.reach {
            Reach::Http(http) => {
                let url = format!("{}/api{path}", self.base);
                let request = |auth: Option<header::HeaderMap>| {
                    let mut req = http.get(&url);
                    if let Some(headers) = auth {
                        req = req.headers(headers);
                    }
                    req.send()
                };
                let mut res = request(self.auth_headers()).await?;
                // A rotated server token (#369): re-read it once and retry when it changed.
                if res.status() == StatusCode::UNAUTHORIZED && self.reload_token() {
                    res = request(self.auth_headers()).await?;
                }
                let status = res.status();
                let ty = content_type(res.headers());
                Ok((status, ty, res.bytes().await?))
            }
            Reach::Peer { dialer, addr } => {
                let stream = dialer.open_bi(addr, SERVER_SERVICE).await.map_err(peer_err)?;
                let mut sender =
                    ember_network::transport::http::http1_handshake::<Full<Bytes>>(stream).await.map_err(peer_err)?;
                let req = hyper::Request::builder()
                    .method(Method::GET)
                    .uri(format!("http://{PEER_HOST}/api{path}"))
                    .header(header::HOST, PEER_HOST)
                    .body(Full::default())
                    .map_err(peer_err)?;
                let resp = sender.send_request(req).await.map_err(peer_err)?;
                let status = resp.status();
                let ty = content_type(resp.headers());
                let body = resp.into_body().collect().await.map_err(peer_err)?.to_bytes();
                Ok((status, ty, body))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_s20_resource_path_encodes_parts_and_keeps_the_query() {
        assert_eq!(web_resource_path("w1", "index.html").as_deref(), Some("/web/w1/index.html"));
        assert_eq!(web_resource_path("w1", "/a b/c.js?v=1&x=2").as_deref(), Some("/web/w1/a%20b/c.js?v=1&x=2"));
        assert_eq!(web_resource_path("w 1", "").as_deref(), Some("/web/w%201/"));
        assert_eq!(web_resource_path("w1", "%2e%2e/x").as_deref(), Some("/web/w1/%252e%252e/x"));
        for bad in ["..", "../x", "a/../b", "./a", "a/.", "a/..?q=1"] {
            assert_eq!(web_resource_path("w1", bad), None, "{bad}");
        }
    }

    #[test]
    fn fr_s20_snapshot_409_needs_server_is_typed() {
        let e = ApiError::Status { status: 409, message: "needs_server".into(), code: Some("needs_server".into()) };
        assert!(matches!(WebSnapshotError::from_api(e), WebSnapshotError::NeedsServer));
        let e = ApiError::Status { status: 409, message: "needs_server".into(), code: None };
        assert!(matches!(WebSnapshotError::from_api(e), WebSnapshotError::NeedsServer));
        let e = ApiError::Status { status: 409, message: "busy".into(), code: Some("busy".into()) };
        assert!(matches!(WebSnapshotError::from_api(e), WebSnapshotError::Api(_)));
        let e = ApiError::Status { status: 404, message: "x".into(), code: None };
        assert!(matches!(WebSnapshotError::from_api(e), WebSnapshotError::Api(_)));
    }
}
