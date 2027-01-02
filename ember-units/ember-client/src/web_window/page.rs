//! What a web screen's page may reach (SPEC `FR-L41.4` (2), (3)). The page is
//! `ember-web://<screen id>/`; the window answers its requests here, from the main server or from
//! an offline app's snapshot, so the page holds no credential and sees no other screen.

use std::path::{Path, PathBuf};

use http::{header, HeaderMap, HeaderName, Method, StatusCode};
use hyper::body::Bytes;

use ember_platform::app_entry::InstallRecord;
use ember_platform::app_install::snapshot_dir_in;

use crate::core::api::{Api, WebAnswer, WebRequest, WebRequestError};

/// The page's URL scheme.
pub const SCHEME: &str = "ember-web";

/// Redirects one request may take inside its screen, as browsers allow.
const MAX_REDIRECTS: usize = 20;

/// What an offline page may load: its own files, which are at `own` (`ember-web:` or the page's
/// origin), and what it makes itself.
pub fn offline_policy(own: &str) -> String {
    format!("default-src {own} data: blob: 'unsafe-inline' 'unsafe-eval'; form-action {own}; base-uri {own}")
}

/// The page's first address.
pub fn page_url(screen: &str) -> String {
    format!("{SCHEME}://{screen}/")
}

/// The path and query of `url` inside `screen`, still encoded; `None` for any other address.
pub fn page_path<'a>(url: &'a str, screen: &str) -> Option<&'a str> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = rest.split_once('#').map_or(rest, |(r, _)| r);
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    // A web view may lower the case of a host.
    host.eq_ignore_ascii_case(screen).then(|| path.strip_prefix('/').unwrap_or(path))
}

/// Where an address the page goes to opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Go {
    /// In this window.
    Here,
    /// In the system browser.
    Browser,
    /// Nowhere.
    Stop,
}

/// Decides a navigation, or a window the page asks for: the screen's own pages stay, an http(s)
/// address the user pressed opens in the browser, and everything else is stopped.
pub fn go(url: &str, screen: &str, by_user: bool) -> Go {
    if page_path(url, screen).is_some() {
        return Go::Here;
    }
    match url.split_once("://") {
        Some((scheme, _)) if by_user && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) => Go::Browser,
        _ => Go::Stop,
    }
}

/// One request of the page.
#[derive(Debug, Clone)]
pub struct PageRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The page itself, not something it loads.
    pub document: bool,
}

/// What the page gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageAnswer {
    pub status: u16,
    pub mime: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Why a request has no answer. The page sees a network error; the text is the window's line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageError {
    /// Another screen, a path that climbs, or a redirect out of the screen.
    Refused,
    NotFound,
    /// The CLI that serves the page does not answer.
    CliUnreachable,
    Failed(String),
}

impl std::fmt::Display for PageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PageError::Refused => f.write_str("페이지가 이 웹 화면 밖의 주소를 요청해 막았습니다."),
            PageError::NotFound => f.write_str("웹 화면이나 그 파일이 더 이상 없습니다."),
            PageError::CliUnreachable => f.write_str("이 화면을 제공하는 CLI가 응답하지 않습니다. CLI가 실행 중인지 확인하세요."),
            PageError::Failed(why) => write!(f, "페이지를 불러오지 못했습니다: {why}"),
        }
    }
}

/// Where the page comes from.
#[derive(Debug, Clone)]
pub enum Source {
    /// The main server's screen.
    Online(Api),
    /// An installed offline app's snapshot folder and its first page.
    Offline { root: PathBuf, entry: String },
}

impl Source {
    /// Answers `request` of the page of `screen`. Offline files are read on this thread.
    pub async fn answer(&self, screen: &str, request: PageRequest) -> Result<PageAnswer, PageError> {
        match self {
            Source::Online(api) => online(api, screen, request).await.map(|(_, answer)| answer),
            Source::Offline { root, entry } => offline(root, entry, screen, &request, "ember-web:"),
        }
    }

    /// Answers `request` of a page that is at `origin`, an `http` origin of this device
    /// (`FR-L41.6` (2)). A browser follows a redirect of such a page itself, so one inside the
    /// screen is passed on with its address below `origin`.
    pub async fn answer_at(&self, origin: &str, screen: &str, request: PageRequest) -> Result<PageAnswer, PageError> {
        let api = match self {
            Source::Online(api) => api,
            Source::Offline { root, entry } => return offline(root, entry, screen, &request, origin),
        };
        let method = Method::from_bytes(request.method.as_bytes()).map_err(|_| PageError::Refused)?;
        match ask(api, screen, &method, &request.url, &request.headers, Bytes::from(request.body)).await? {
            Asked::Answer(answer) => finish(answer, request.document),
            Asked::Moved(url, status) => {
                let path = page_path(&url, screen).ok_or(PageError::Refused)?;
                let part = url.split_once('#').map(|(_, part)| format!("#{part}")).unwrap_or_default();
                Ok(PageAnswer {
                    status: status.as_u16(),
                    mime: "text/plain; charset=utf-8".to_owned(),
                    headers: vec![
                        ("Location".to_owned(), format!("{origin}/{path}{part}")),
                        ("Cache-Control".to_owned(), "no-store".to_owned()),
                    ],
                    body: Vec::new(),
                })
            }
        }
    }

    /// The page of the installed offline app `app`, from its folder under `apps`.
    pub fn of_offline_app(apps: &Path, app: &InstallRecord) -> Source {
        Source::Offline {
            root: snapshot_dir_in(apps, &app.id),
            entry: app.entry.clone().unwrap_or_else(|| "index.html".to_owned()),
        }
    }
}

/// What the main server says to one request.
enum Asked {
    Answer(WebAnswer),
    /// A redirect to this address, which is inside the screen.
    Moved(String, StatusCode),
}

async fn ask(
    api: &Api,
    screen: &str,
    method: &Method,
    url: &str,
    headers: &[(String, String)],
    body: Bytes,
) -> Result<Asked, PageError> {
    let path = page_path(url, screen).ok_or(PageError::Refused)?.to_owned();
    let asked = WebRequest { method: method.clone(), path, headers: headers.to_vec(), body };
    let answer = api.web_request(screen, asked).await.map_err(|e| match e {
        WebRequestError::Refused => PageError::Refused,
        WebRequestError::Api(e) => PageError::Failed(e.to_string()),
    })?;
    let Some(target) = redirect(&answer) else { return Ok(Asked::Answer(answer)) };
    let to = resolve(url, target).filter(|u| page_path(u, screen).is_some()).ok_or(PageError::Refused)?;
    Ok(Asked::Moved(to, answer.status))
}

/// A `GET` of `url` of the live page of `screen`, with the address its redirects ended at, which
/// the answer's own links are read against.
pub async fn get(api: &Api, screen: &str, url: &str) -> Result<(String, PageAnswer), PageError> {
    let request = PageRequest { method: "GET".to_owned(), url: url.to_owned(), headers: Vec::new(), body: Vec::new(), document: false };
    online(api, screen, request).await
}

async fn online(api: &Api, screen: &str, request: PageRequest) -> Result<(String, PageAnswer), PageError> {
    let mut method = Method::from_bytes(request.method.as_bytes()).map_err(|_| PageError::Refused)?;
    let mut body = Bytes::from(request.body);
    let mut url = request.url;
    for _ in 0..=MAX_REDIRECTS {
        let status = match ask(api, screen, &method, &url, &request.headers, body.clone()).await? {
            Asked::Answer(answer) => return finish(answer, request.document).map(|answer| (url, answer)),
            Asked::Moved(to, status) => {
                url = to;
                status
            }
        };
        let keeps = matches!(status, StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT);
        if !keeps && method != Method::HEAD {
            method = Method::GET;
            body = Bytes::new();
        }
        // The page's address must become the target's, or its relative links would be read
        // against the old one: the page itself goes there.
        if request.document && !keeps {
            let page = moved(&url);
            return Ok((url, page));
        }
    }
    Err(PageError::Failed("리디렉션이 끝나지 않습니다".to_owned()))
}

/// The target of a redirect answer.
fn redirect(answer: &WebAnswer) -> Option<&str> {
    matches!(answer.status.as_u16(), 301 | 302 | 303 | 307 | 308).then(|| answer.header(header::LOCATION)).flatten()
}

/// `target` read against `base`.
pub(crate) fn resolve(base: &str, target: &str) -> Option<String> {
    reqwest::Url::parse(base).ok()?.join(target).ok().map(String::from)
}

/// A document that goes to `url`: a web view does not follow a redirect of an app's scheme.
fn moved(url: &str) -> PageAnswer {
    let url = url.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    PageAnswer {
        status: 200,
        mime: "text/html; charset=utf-8".to_owned(),
        headers: vec![("Cache-Control".to_owned(), "no-store".to_owned())],
        body: format!("<!DOCTYPE html><meta http-equiv=\"refresh\" content=\"0;url={url}\">").into_bytes(),
    }
}

/// Headers of an answer the page does not get: cookies, those of one connection, and those the
/// answer carries on its own.
const NOT_GIVEN: &[HeaderName] = &[
    header::SET_COOKIE,
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONNECTION,
    header::TRANSFER_ENCODING,
    header::TRAILER,
    header::UPGRADE,
];

fn given_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !NOT_GIVEN.contains(name))
        .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())))
        .collect()
}

/// The page's answer of `answer`. When the page itself is one of Ember's own refusals (JSON with
/// a `code`), that is the window's line to show, not a page.
fn finish(answer: WebAnswer, document: bool) -> Result<PageAnswer, PageError> {
    let mime = answer.header(header::CONTENT_TYPE).unwrap_or("application/octet-stream").to_owned();
    if document
        && answer.status.as_u16() >= 400
        && mime.starts_with("application/json")
        && let Ok(refusal) = serde_json::from_slice::<serde_json::Value>(&answer.body)
        && let (Some(code), Some(why)) = (refusal["code"].as_str(), refusal["error"].as_str())
    {
        return Err(match code {
            "not_found" => PageError::NotFound,
            "unreachable" => PageError::CliUnreachable,
            _ => PageError::Failed(why.to_owned()),
        });
    }
    Ok(PageAnswer { status: answer.status.as_u16(), mime, headers: given_headers(&answer.headers), body: answer.body.to_vec() })
}

fn offline(root: &Path, entry: &str, screen: &str, request: &PageRequest, own: &str) -> Result<PageAnswer, PageError> {
    if request.method != "GET" && request.method != "HEAD" {
        return Ok(PageAnswer { status: 405, mime: "text/plain; charset=utf-8".to_owned(), headers: Vec::new(), body: Vec::new() });
    }
    let path = page_path(&request.url, screen).ok_or(PageError::Refused)?;
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    let path = crate::core::api::decode_web_path(path).ok_or(PageError::Refused)?;
    let file = snapshot_file(root, if path.is_empty() { entry } else { &path })?;
    let body = std::fs::read(&file).map_err(|e| PageError::Failed(e.to_string()))?;
    Ok(PageAnswer {
        status: 200,
        mime: mime_of(&file),
        headers: vec![
            ("Content-Security-Policy".to_owned(), offline_policy(own)),
            ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        ],
        body,
    })
}

/// The file `path` names below `root`; a folder is its `index.html`. A link that leaves `root`
/// is refused.
fn snapshot_file(root: &Path, path: &str) -> Result<PathBuf, PageError> {
    let mut file = root.to_path_buf();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if matches!(part, "." | "..") || part.contains(['\\', ':', '\0']) {
            return Err(PageError::Refused);
        }
        file.push(part);
    }
    if file.is_dir() {
        file.push("index.html");
    }
    let real = file.canonicalize().map_err(|_| PageError::NotFound)?;
    let root = root.canonicalize().map_err(|_| PageError::NotFound)?;
    if !real.starts_with(&root) {
        return Err(PageError::Refused);
    }
    if real.is_file() { Ok(real) } else { Err(PageError::NotFound) }
}

fn mime_of(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let mime = match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("avif") => "image/avif",
        Some("csv") => "text/csv",
        Some("pdf") => "application/pdf",
        Some("webmanifest") => "application/manifest+json",
        _ => crate::editor::webview::resource::mime_type(&name),
    };
    if mime.starts_with("text/") { format!("{mime}; charset=utf-8") } else { mime.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str) -> PageRequest {
        PageRequest { method: "GET".into(), url: url.into(), headers: vec![], body: vec![], document: true }
    }

    /// SPEC FR-L41.4 (2): only the screen's own host is the page's.
    #[test]
    fn fr_l41_4_page_path_is_of_its_own_screen() {
        assert_eq!(page_path(&page_url("w1"), "w1"), Some(""));
        assert_eq!(page_path("ember-web://W1/a/b.js?v=1#top", "w1"), Some("a/b.js?v=1"));
        assert_eq!(page_path("ember-web://w1?q=/x", "w1"), Some("?q=/x"));
        assert_eq!(page_path("ember-web://w1", "w1"), Some(""));
        for other in ["ember-web://w2/", "ember-web://w1.evil/", "ember-web://w1@w2/", "ember-web://w1:80/", "https://w1/", "about:blank", "ember-web:/w1/"] {
            assert_eq!(page_path(other, "w1"), None, "{other}");
        }
    }

    /// SPEC FR-L41.4 (3): inside stays, a pressed http(s) link opens in the browser, the rest
    /// is stopped.
    #[test]
    fn fr_l41_4_navigation() {
        assert_eq!(go("ember-web://w1/next", "w1", false), Go::Here);
        assert_eq!(go("https://example.com/", "w1", true), Go::Browser);
        assert_eq!(go("HTTP://example.com/", "w1", true), Go::Browser);
        for (url, by_user) in [
            ("https://example.com/", false),
            ("ember-web://w2/", true),
            ("file:///etc/passwd", true),
            ("about:blank", true),
            ("javascript:alert(1)", true),
            ("jetbrains-gateway://x", true),
        ] {
            assert_eq!(go(url, "w1", by_user), Go::Stop, "{url}");
        }
    }

    /// SPEC FR-L41.4 (4): the snapshot's files with their types and the policy, and nothing
    /// outside it.
    #[test]
    fn fr_l41_4_offline_serves_the_snapshot_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("snapshot");
        std::fs::create_dir_all(root.join("sub dir")).unwrap();
        std::fs::write(root.join("report.html"), "<p>r").unwrap();
        std::fs::write(root.join("sub dir/index.html"), "<p>s").unwrap();
        std::fs::write(root.join("data.pdf"), "%PDF").unwrap();
        std::fs::write(dir.path().join("app.json"), "{}").unwrap();
        let ask = |url: &str| offline(&root, "report.html", "w1", &get(url), "ember-web:");

        let page = ask("ember-web://w1/").unwrap();
        assert_eq!((page.status, page.mime.as_str(), &page.body[..]), (200, "text/html; charset=utf-8", &b"<p>r"[..]));
        assert!(page.headers.contains(&("Content-Security-Policy".into(), offline_policy("ember-web:"))));
        assert!(!offline_policy("ember-web:").contains("http"));
        assert_eq!(ask("ember-web://w1/sub%20dir/?x=1").unwrap().body, b"<p>s");
        assert_eq!(ask("ember-web://w1/data.pdf").unwrap().mime, "application/pdf");

        assert_eq!(ask("ember-web://w1/none.js"), Err(PageError::NotFound));
        for out in ["ember-web://w1/../app.json", "ember-web://w1/%2e%2e/app.json", "ember-web://w1/..%2Fapp.json", "ember-web://w1/..%5Capp.json", "ember-web://w2/"] {
            assert_eq!(ask(out), Err(PageError::Refused), "{out}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("app.json"), root.join("link.json")).unwrap();
            assert_eq!(ask("ember-web://w1/link.json"), Err(PageError::Refused));
        }
        let post = PageRequest { method: "POST".into(), ..get("ember-web://w1/") };
        assert_eq!(offline(&root, "report.html", "w1", &post, "ember-web:").unwrap().status, 405);
    }

    /// SPEC FR-L41.4 (2): the page goes to a redirect's target by itself, and the target cannot
    /// write into the document.
    #[test]
    fn fr_l41_4_a_moved_page_escapes_its_target() {
        let body = String::from_utf8(moved("ember-web://w1/a?x=1&y=\"><script>").body).unwrap();
        assert!(body.ends_with("content=\"0;url=ember-web://w1/a?x=1&amp;y=&quot;>&lt;script>\">"), "{body}");
        assert_eq!(resolve("ember-web://w1/a/b", "../c?d").as_deref(), Some("ember-web://w1/c?d"));
        assert_eq!(resolve("ember-web://w1/a/b", "/login").as_deref(), Some("ember-web://w1/login"));
        assert_eq!(resolve("ember-web://w1/a/b", "//w2/x").as_deref(), Some("ember-web://w2/x"));
    }
}
