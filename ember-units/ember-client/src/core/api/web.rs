//! Web screens (FR-S21, #1243): the pages the PWA window (FR-L41) opens, on [`Api`]. Shapes
//! mirror the server's `GET /api/web` records. [`Api::web_request`] is the call the window's
//! `ember-web://` scheme handler makes (FR-L41.4), so the page never holds a server credential.

use std::sync::OnceLock;

use http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use serde::{Deserialize, Serialize};

use super::{peer_err, seg, Api, ApiError, ApiResult, Reach, PEER_HOST, SERVER_SERVICE};

/// Where a web screen's page comes from (server `WebSource`, tagged by `kind`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WebSource {
    /// A page an agent showed from a conversation: `entry` below the folder `root` on
    /// `computer`.
    Files { computer: String, root: String, entry: String },
    /// The page a registered CLI serves (FR-S21 (2)).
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

/// The `web` of a registered CLI in `GET /api/tools` (FR-S21 (2)): the loopback port and path
/// where the CLI serves its page, and the screen to open, present only while the port listens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliWeb {
    pub port: u16,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

/// One request of a screen's page (FR-L41.4 (2)). `path` is the page's own, still percent-encoded
/// as the page sent it, and may carry a query string.
#[derive(Debug, Clone)]
pub struct WebRequest {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl WebRequest {
    /// A `GET` of `path` with no headers.
    pub fn get(path: impl Into<String>) -> WebRequest {
        WebRequest { method: Method::GET, path: path.into(), headers: Vec::new(), body: Bytes::new() }
    }
}

/// The server's answer to a [`WebRequest`]: any status, the page's own errors and its redirects
/// included, is the page's answer. A redirect is not followed here (FR-L41.4 (2)).
#[derive(Debug, Clone)]
pub struct WebAnswer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl WebAnswer {
    /// A header's value as text.
    pub fn header(&self, name: HeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// Why a page's request was not answered.
#[derive(Debug, thiserror::Error)]
pub enum WebRequestError {
    /// The path has a `.` or `..` part, or a character a URL drops or turns into `/`. A URL
    /// resolves those before it is sent, so the request would leave the screen for another
    /// `/api` route with the client's credential; nothing is sent.
    #[error("the path leaves its web screen")]
    Refused,
    #[error(transparent)]
    Api(#[from] ApiError),
}

/// Why taking a screen's snapshot failed.
#[derive(Debug, thiserror::Error)]
pub enum WebSnapshotError {
    /// 409 `needs_server`: the page needs its server (a CLI's), so it cannot be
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

/// What a page loses in a native app, by kind (`FR-L41.1` (5)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LostKind {
    DroppedElement,
    DroppedAttribute,
    UnsupportedCss,
    UnsupportedImage,
    ScriptLost,
    MissingUrl,
    /// A kind from a newer server.
    #[serde(other)]
    Unknown,
}

/// One kind of loss: how often, and its first instances.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Lost {
    pub kind: LostKind,
    pub count: usize,
    pub first: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeVerdict {
    /// Nothing lost.
    Full,
    /// Only scripts lost.
    Static,
    /// Something of the page's look lost.
    Partial,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeReport {
    pub verdict: NativeVerdict,
    pub items: Vec<Lost>,
}

/// What goes into the app (`FR-L41.1` (5)): the page's words, hidden ones too, cut to what an
/// answer shows, with the count of all.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeContents {
    pub title: String,
    pub text: String,
    pub chars: usize,
    pub images: usize,
}

/// A page as its window captured it (`FR-L41.1` (4)). `base` is the page's path in the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedPage {
    pub base: String,
    pub html: String,
}

/// Why the server cannot build the app (`FR-L41.5` (2)).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeReason {
    pub code: String,
    pub error: String,
}

/// Where the server's build stands.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum NativeBuild {
    None,
    Building,
    Done,
    Failed { error: String },
}

/// The server's answer about a screen's native app (`GET /api/web-native/{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeStatus {
    pub contents: NativeContents,
    pub report: NativeReport,
    pub reason: Option<NativeReason>,
    pub build: NativeBuild,
}

/// The query naming this device, which the app is for, and the captured page it is built from.
fn wanted(page: Option<&str>) -> String {
    let page = page.map(|p| format!("&page={}", seg(p))).unwrap_or_default();
    format!("os={}&arch={}{page}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The bytes of `part` with `%XX` decoded; a bad escape stays as it is.
fn decoded(part: &str) -> Vec<u8> {
    let b = part.as_bytes();
    let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], hex(b.get(i + 1)), hex(b.get(i + 2))) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// `path` with `%XX` decoded, as a file path; `None` when it is not UTF-8.
pub fn decode_web_path(path: &str) -> Option<String> {
    String::from_utf8(decoded(path)).ok()
}

/// Path of `/web/{id}/{path}` (below `/api`) for a page's own `path`, which keeps the encoding
/// and the query the page gave it. `None` when the path would not stay below the screen: a part
/// that is `.` or `..`, encoded or not, or a character that is not visible ASCII, `\` or `#`.
pub(crate) fn web_request_path(id: &str, path: &str) -> Option<String> {
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.bytes().any(|b| !b.is_ascii_graphic() || b == b'\\' || b == b'#') {
        return None;
    }
    let parts = path.split_once('?').map_or(path, |(p, _)| p);
    if parts.split('/').any(|p| matches!(decoded(p).as_slice(), b"." | b"..")) {
        return None;
    }
    Some(format!("/web/{}/{path}", seg(id)))
}

/// Headers a page's request does not carry to the server (FR-L41.4 (2)): credentials, what names
/// the page's origin, and those of one connection. `Accept-Encoding` too, because the page's
/// scheme answers bytes as they are and nothing would decode them.
const NOT_SENT: &[&str] = &[
    "authorization",
    "cookie",
    "host",
    "origin",
    "referer",
    crate::core::owner::OWNER_HEADER,
    "accept-encoding",
    "content-length",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The page's headers that go to the server. One that is no valid header is left out.
fn sent_headers(headers: &[(String, String)]) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) else { continue };
        if !NOT_SENT.iter().any(|n| name.as_str().eq_ignore_ascii_case(n)) {
            out.append(name, value);
        }
    }
    out
}

/// The HTTP client of page requests, which follows no redirect: a page's server chooses the
/// target, and following it would read any other `/api` route with the client's credential. A
/// server on this computer has its own client, which uses no proxy (FR-S11, #1537).
fn page_client(base: &str) -> ApiResult<&'static reqwest::Client> {
    static LOOPBACK: OnceLock<reqwest::Client> = OnceLock::new();
    static OTHER: OnceLock<reqwest::Client> = OnceLock::new();
    let cell = if ember_network::http_client::is_loopback(base) { &LOOPBACK } else { &OTHER };
    if let Some(client) = cell.get() {
        return Ok(client);
    }
    let client = ember_network::http_client::builder(base).redirect(reqwest::redirect::Policy::none()).build()?;
    Ok(cell.get_or_init(|| client))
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

    /// Remove a web screen.
    pub async fn delete_web_screen(&self, id: &str) -> ApiResult<()> {
        Self::check(self.send(Method::DELETE, &format!("/web/{}", seg(id)), None).await?)?;
        Ok(())
    }

    /// One request of a screen's page (`/api/web/{id}/{path}`), with the client's own credential:
    /// the call the window's `ember-web://` scheme handler makes. Every status the server answers
    /// is returned, not raised, and a redirect is returned, not followed.
    pub async fn web_request(&self, id: &str, request: WebRequest) -> Result<WebAnswer, WebRequestError> {
        let path = web_request_path(id, &request.path).ok_or(WebRequestError::Refused)?;
        let headers = sent_headers(&request.headers);
        Ok(self.send_page(request.method, &path, headers, request.body).await?)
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

    /// What a native app of the screen would lose, why the server cannot build it for this device,
    /// and where its build stands (`FR-L41.5`). `page` is the name [`native_page`](Self::native_page)
    /// gave, here and below; without it the app is built from the screen's file.
    pub async fn native_status(&self, id: &str, page: Option<&str>) -> ApiResult<NativeStatus> {
        self.get(&format!("/web-native/{}?{}", seg(id), wanted(page))).await
    }

    /// Hand over the page a window captured; its name.
    pub async fn native_page(&self, id: &str, page: &CapturedPage) -> ApiResult<String> {
        #[derive(Deserialize)]
        struct Named {
            page: String,
        }
        let body = serde_json::json!({ "base": page.base, "html": page.html });
        let named: Named = Self::decode(self.post(&format!("/web-native/{}/page", seg(id)), body).await?)?;
        Ok(named.page)
    }

    /// Start building the screen's native app for this device.
    pub async fn native_build(&self, id: &str, page: Option<&str>) -> ApiResult<NativeStatus> {
        let body = serde_json::json!({ "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "page": page });
        Self::decode(self.post(&format!("/web-native/{}", seg(id)), body).await?)
    }

    /// The built program.
    pub async fn native_app(&self, id: &str, page: Option<&str>) -> ApiResult<Bytes> {
        let path = format!("/web-native/{}/app?{}", seg(id), wanted(page));
        Ok(Self::check(self.send(Method::GET, &path, None).await?)?.body)
    }

    async fn send_page(&self, method: Method, path: &str, headers: HeaderMap, body: Bytes) -> ApiResult<WebAnswer> {
        match &self.reach {
            Reach::Http(_) => {
                let client = page_client(&self.base)?;
                let url = format!("{}/api{path}", self.base);
                let request = |auth: Option<HeaderMap>| {
                    client
                        .request(method.clone(), &url)
                        .headers(headers.clone())
                        .headers(auth.unwrap_or_default())
                        .body(body.clone())
                        .send()
                };
                let mut res = request(self.auth_headers()).await?;
                // A rotated server token (#369): re-read it once and retry when it changed.
                if res.status() == StatusCode::UNAUTHORIZED && self.reload_token() {
                    res = request(self.auth_headers()).await?;
                }
                let (status, headers) = (res.status(), res.headers().clone());
                Ok(WebAnswer { status, headers, body: res.bytes().await? })
            }
            Reach::Peer { network, addr } => {
                let stream = network.open(addr, SERVER_SERVICE).await.map_err(peer_err)?;
                let mut sender =
                    ember_network::transport::http::http1_handshake::<Full<Bytes>>(stream).await.map_err(peer_err)?;
                let mut req = hyper::Request::builder()
                    .method(method)
                    .uri(format!("http://{PEER_HOST}/api{path}"))
                    .body(Full::new(body))
                    .map_err(peer_err)?;
                *req.headers_mut() = headers;
                req.headers_mut().insert(header::HOST, HeaderValue::from_static(PEER_HOST));
                let resp = sender.send_request(req).await.map_err(peer_err)?;
                let (parts, body) = resp.into_parts();
                let body = body.collect().await.map_err(peer_err)?.to_bytes();
                Ok(WebAnswer { status: parts.status, headers: parts.headers, body })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC FR-L41.4 (2): a page's path keeps its own encoding and query, and one that would leave
    /// the screen, encoded or not, is refused.
    #[test]
    fn fr_l41_4_request_path_stays_below_its_screen() {
        assert_eq!(web_request_path("w1", "index.html").as_deref(), Some("/web/w1/index.html"));
        assert_eq!(web_request_path("w1", "/a%20b/c@2.js?v=1&x=../y").as_deref(), Some("/web/w1/a%20b/c@2.js?v=1&x=../y"));
        assert_eq!(web_request_path("w 1", "").as_deref(), Some("/web/w%201/"));
        assert_eq!(web_request_path("w1", "a%2F..%2Fb").as_deref(), Some("/web/w1/a%2F..%2Fb"));
        for bad in
            ["..", "../x", "a/../b", "./a", "a/.", "a/..?q=1", "%2e%2e/x", ".%2E/x", "%2E", "a\\..\\b", "a\t/b", "a b", "x#y", "가"]
        {
            assert_eq!(web_request_path("w1", bad), None, "{bad:?}");
        }
    }

    /// SPEC FR-L41.4 (2): the page's credentials and origin do not reach the server.
    #[test]
    fn fr_l41_4_request_headers_leave_credentials_out() {
        let h = |n: &str, v: &str| (n.to_string(), v.to_string());
        let sent = sent_headers(&[
            h("Accept", "text/html"),
            h("Authorization", "Bearer page"),
            h("Cookie", "a=b"),
            h("Origin", "ember-web://w1"),
            h("Referer", "ember-web://w1/"),
            h("X-Ember-Owner", "key"),
            h("Connection", "upgrade"),
            h("X-CSRF", "1"),
            h("bad name", "x"),
        ]);
        let names: Vec<&str> = sent.keys().map(|n| n.as_str()).collect();
        assert_eq!(names, ["accept", "x-csrf"]);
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
