//! The page of a phone's web screen on a loopback port (SPEC `FR-L41.6` (2) to (4), #1243).
//!
//! The toolkit's web screen on Android runs in a process of its own and shows an `http` address of
//! this device only. So this process listens on `127.0.0.1`, on a port for one page, and answers it
//! with the code of the desktop window ([`super::page`]). Any program of the device can reach the
//! port, so a request needs the token of this opening, which the first address carries and a cookie
//! carries from then on, as at the IDE's gateway ([`crate::gateway`], `FR-W5b`).

use std::collections::HashSet;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ember_platform::app_entry::InstallRecord;
use ember_platform::app_install::{keep_port, list_apps};
use http::{header, HeaderName, HeaderValue, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

use super::page::{go, page_url, Go, PageError, PageRequest, Source};
use crate::app::window_port::{listen_anywhere, listen_new, listen_on, PORTS};
use crate::gateway::{access_to, new_token, page_url_at, set_cookie, Access};

/// The largest body of one request, which is held in memory. The server has a limit of its own.
const MAX_BODY: usize = 16 * 1024 * 1024;
const TEXT: &str = "text/plain; charset=utf-8";

struct Shared {
    source: Source,
    screen: String,
    port: u16,
    origin: String,
    token: String,
    /// Set while the first answer on a port the page did not have before is still to come: what the
    /// web view keeps for that port is another page's. A view that is made again loads the first
    /// address again, and the storage is this page's own by then.
    clears_storage: AtomicBool,
}

/// One page on its port. Dropping it closes the port and every connection to it.
pub struct LocalPage {
    addr: SocketAddr,
    token: String,
    task: JoinHandle<()>,
}

impl LocalPage {
    /// The page of `screen` on any free port.
    pub async fn open(source: Source, screen: &str) -> io::Result<LocalPage> {
        LocalPage::start(listen_anywhere().await?, source, screen, true)
    }

    /// The page of the installed `app` on the port its record keeps. Without one, or while another
    /// program holds it, the page gets a port no other app under `apps` keeps, and the record keeps
    /// that one.
    pub async fn open_app(source: Source, apps: &Path, app: &InstallRecord) -> io::Result<LocalPage> {
        if let Some(port) = app.port.filter(|port| PORTS.contains(port))
            && let Some(listener) = listen_on(port).await?
        {
            return LocalPage::start(listener, source, &app.screen, false);
        }
        let (folder, id) = (apps.to_path_buf(), app.id.clone());
        let others: HashSet<u16> = blocking(move || Ok(list_apps(&folder).into_iter().filter(|a| a.id != id).filter_map(|a| a.port).collect())).await?;
        let (listener, port) = listen_new(&others).await?;
        let (folder, id) = (apps.to_path_buf(), app.id.clone());
        blocking(move || keep_port(&folder, &id, port)).await?;
        LocalPage::start(listener, source, &app.screen, true)
    }

    fn start(listener: TcpListener, source: Source, screen: &str, new_port: bool) -> io::Result<LocalPage> {
        let addr = listener.local_addr()?;
        let token = new_token()?;
        let shared = Arc::new(Shared {
            source,
            screen: screen.to_owned(),
            port: addr.port(),
            origin: format!("http://{addr}"),
            token: token.clone(),
            clears_storage: AtomicBool::new(new_port),
        });
        Ok(LocalPage { addr, token, task: tokio::spawn(accept(listener, shared)) })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The address the web screen opens first. It carries the token.
    pub fn url(&self) -> String {
        page_url_at(self.addr, &self.token, "/", &[])
    }

    /// Whether an address the web screen stopped opens in the browser: an http(s) one the user
    /// pressed, as in the desktop window. The page's own address does not: it asked for a second
    /// window, and the browser has no token for this port.
    pub fn opens_in_browser(&self, url: &str, by_user: bool) -> bool {
        let own = reqwest::Url::parse(url).is_ok_and(|u| u.origin().ascii_serialization() == format!("http://{}", self.addr));
        !own && go(url, "", by_user) == Go::Browser
    }

    /// Closes the port. After it, another page can have the port.
    pub async fn close(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for LocalPage {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(io::Error::other)?
}

/// Accepts until it is aborted, which ends its connections with it.
async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((tcp, _)) => {
                    let _ = tcp.set_nodelay(true);
                    open.spawn(connection(tcp, shared.clone()));
                }
                Err(e) => {
                    tracing::warn!("a web screen's port could not accept a connection: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            },
            Some(_) = open.join_next() => {}
        }
    }
}

async fn connection(tcp: TcpStream, shared: Arc<Shared>) {
    let service = service_fn(move |request| {
        let shared = shared.clone();
        async move { Ok::<_, Infallible>(answer(&shared, request).await) }
    });
    if let Err(e) = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tcp), service).await {
        tracing::debug!("a connection of a web screen's page ended: {e}");
    }
}

async fn answer(shared: &Shared, request: Request<Incoming>) -> Response<Full<Bytes>> {
    let (head, body) = request.into_parts();
    // An address with a host of its own is for a proxy, which this is not.
    let target = match head.uri.path_and_query() {
        Some(target) if head.uri.authority().is_none() => target.as_str(),
        _ => return text(StatusCode::FORBIDDEN, "forbidden\n"),
    };
    let cookies = head.headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok());
    match access_to(target, cookies, shared.port, &shared.token) {
        Access::Refused => return text(StatusCode::FORBIDDEN, "forbidden\n"),
        Access::Redirect(path) => return first(shared, &path),
        Access::Join => {}
    }
    // A service worker would stay after its page and answer for the next one on this port.
    if head.headers.contains_key("service-worker") {
        return text(StatusCode::FORBIDDEN, "a web screen has no service worker\n");
    }
    let Ok(body) = Limited::new(body, MAX_BODY).collect().await else {
        return text(StatusCode::PAYLOAD_TOO_LARGE, "the request is too large or was cut off\n");
    };
    let page = PageRequest {
        method: head.method.as_str().to_owned(),
        url: format!("{}{}", page_url(&shared.screen), target.strip_prefix('/').unwrap_or(target)),
        headers: head
            .headers
            .iter()
            .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())))
            .collect(),
        body: body.to_bytes().to_vec(),
        document: head.headers.get("sec-fetch-dest").is_some_and(|dest| dest == "document"),
    };
    match shared.source.answer_at(&shared.origin, &shared.screen, page).await {
        Ok(answer) => {
            let status = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut response = respond(status, &answer.mime, answer.body);
            for (name, value) in &answer.headers {
                if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) {
                    response.headers_mut().append(name, value);
                }
            }
            response
        }
        Err(why) => {
            tracing::warn!("a request of a web screen's page has no answer: {why}");
            let status = match why {
                PageError::Refused => StatusCode::FORBIDDEN,
                PageError::NotFound => StatusCode::NOT_FOUND,
                PageError::CliUnreachable | PageError::Failed(_) => StatusCode::BAD_GATEWAY,
            };
            text(status, &format!("{why}\n"))
        }
    }
}

/// The answer to the address with the token: the same address without it, and the cookie.
fn first(shared: &Shared, path: &str) -> Response<Full<Bytes>> {
    let mut response = text(StatusCode::FOUND, "");
    let headers = response.headers_mut();
    if let (Ok(to), Ok(cookie)) = (
        HeaderValue::from_str(&format!("{}{path}", shared.origin)),
        HeaderValue::from_str(&set_cookie(shared.port, &shared.token)),
    ) {
        headers.insert(header::LOCATION, to);
        headers.insert(header::SET_COOKIE, cookie);
    }
    if shared.clears_storage.swap(false, Ordering::Relaxed) {
        headers.insert("clear-site-data", HeaderValue::from_static("\"storage\""));
    }
    response
}

/// A line of Ember's own, which the web view does not keep.
fn text(status: StatusCode, line: &str) -> Response<Full<Bytes>> {
    let mut response = respond(status, TEXT, line.as_bytes().to_vec());
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn respond(status: StatusCode, mime: &str, body: Vec<u8>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    if let Ok(mime) = HeaderValue::from_str(mime) {
        response.headers_mut().insert(header::CONTENT_TYPE, mime);
    }
    response
}
