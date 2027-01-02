//! FR-L41.6 (#1243): the page of a phone's web screen on its loopback port, asked as a web view
//! asks, against a small main server on another port.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use ember_client::app::window_port::PORTS;
use ember_client::core::api::Api;
use ember_client::web_window::local::LocalPage;
use ember_client::web_window::page::{offline_policy, Source};
use ember_platform::app_entry::{AppMode, InstallRecord};
use ember_platform::app_install::{list_apps, record_path_in, snapshot_dir_in};

/// Each request the main server gets: its line, its `Authorization` and `Cookie`, and its body.
type Log = Arc<Mutex<Vec<(String, Option<String>, Option<String>, String)>>>;

async fn serve(State(log): State<Log>, method: Method, uri: Uri, headers: HeaderMap, body: String) -> Response {
    let text = |name| headers.get(name).map(|v| v.to_str().unwrap().to_owned());
    log.lock().unwrap().push((format!("{method} {uri}"), text(header::AUTHORIZATION), text(header::COOKIE), body.clone()));
    let to = |target: &'static str| (StatusCode::SEE_OTHER, [(header::LOCATION, target)]).into_response();
    match uri.path() {
        "/api/web/w1/" => ([(header::CONTENT_TYPE, "text/html"), (header::SET_COOKIE, "a=b")], "<p>hi").into_response(),
        "/api/web/w1/form" => body.into_response(),
        "/api/web/w1/save" => to("/done?x=1#end"),
        "/api/web/w1/away" => to("http://127.0.0.1:1/x"),
        "/api/web/w1/down" => {
            (StatusCode::BAD_GATEWAY, axum::Json(serde_json::json!({"error": "no answer", "code": "unreachable"}))).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn main_server() -> (Source, Log) {
    let log: Log = Arc::default();
    let app = Router::new().route("/{*rest}", any(serve)).with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Source::Online(Api::with_token(&url, Some("tok".into())).unwrap()), log)
}

fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn view() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

/// The page's origin and the cookie its first address gives.
async fn enter(page: &LocalPage) -> (String, String) {
    let first = view().get(page.url()).send().await.unwrap();
    assert_eq!(first.status(), 302);
    let origin = format!("http://127.0.0.1:{}", page.port());
    assert_eq!(first.headers()["location"], format!("{origin}/"), "the address without its token");
    let cookie = first.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    (origin, cookie)
}

/// An installed app's folder, as an install leaves it.
fn app(apps: &Path, id: &str, mode: AppMode) -> InstallRecord {
    let rec = InstallRecord {
        id: id.into(),
        screen: "w1".into(),
        mode,
        title: id.into(),
        entry: Some("report.html".into()),
        icon: None,
        paths: vec![],
        port: None,
    };
    let snapshot = snapshot_dir_in(apps, id);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("report.html"), "<p>r").unwrap();
    std::fs::write(record_path_in(apps, id), rec.to_json()).unwrap();
    rec
}

fn read(apps: &Path, id: &str) -> InstallRecord {
    list_apps(apps).into_iter().find(|a| a.id == id).unwrap()
}

/// SPEC FR-L41.6 (3): another program of the phone reaches the port but not the page, and the
/// main server gets this client's credential, never the page's cookie.
#[tokio::test]
async fn fr_l41_6_a_request_without_the_token_is_refused() {
    let (source, log) = main_server().await;
    let page = LocalPage::open(source, "w1").await.unwrap();
    let (origin, cookie) = enter(&page).await;
    for bare in [format!("{origin}/"), format!("{origin}/?egw=0"), format!("{origin}/api/sessions")] {
        assert_eq!(view().get(&bare).send().await.unwrap().status(), 403, "{bare}");
    }
    let wrong = view().get(format!("{origin}/")).header("cookie", format!("{cookie}0")).send().await.unwrap();
    assert_eq!(wrong.status(), 403);
    assert!(log.lock().unwrap().is_empty());

    let right = view().get(format!("{origin}/")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!((right.status().as_u16(), right.headers().get("set-cookie")), (200, None));
    assert_eq!(right.headers()["content-type"], "text/html");
    assert_eq!(right.text().await.unwrap(), "<p>hi");
    assert_eq!(*log.lock().unwrap(), [("GET /api/web/w1/".to_owned(), Some("Bearer tok".to_owned()), None, String::new())]);
}

/// SPEC FR-L41.6 (2): a form arrives with its body, and the answer that sends the page on does so
/// at the page's own address.
#[tokio::test]
async fn fr_l41_6_a_form_reaches_the_screens_route_with_its_body() {
    let (source, log) = main_server().await;
    let page = LocalPage::open(source, "w1").await.unwrap();
    let (origin, cookie) = enter(&page).await;
    let post = |path: &str| view().post(format!("{origin}{path}")).header("cookie", &cookie).body("name=가&n=1").send();
    assert_eq!(post("/form?a=b").await.unwrap().text().await.unwrap(), "name=가&n=1");
    let saved = post("/save").await.unwrap();
    assert_eq!(saved.status(), 303);
    assert_eq!(saved.headers()["location"], format!("{origin}/done?x=1#end"));
    let lines: Vec<String> = log.lock().unwrap().iter().map(|r| r.0.clone()).collect();
    assert_eq!(lines, ["POST /api/web/w1/form?a=b", "POST /api/web/w1/save"]);
}

/// SPEC FR-L41.6 (2): a climbing path sends nothing, a path that names another screen stays below
/// this one, and a redirect out is not passed on.
#[tokio::test]
async fn fr_l41_6_the_page_reaches_only_its_own_screen() {
    let (source, log) = main_server().await;
    let page = LocalPage::open(source, "w1").await.unwrap();
    let (origin, cookie) = enter(&page).await;
    // A URL library resolves a climbing path itself, so the request is written by hand.
    for path in ["/../w2/", "/%2e%2e/w2/", "/a/%2E%2E/%2e%2e/w2/"] {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", page.port())).await.unwrap();
        let head = format!("GET {path} HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n");
        tcp.write_all(head.as_bytes()).await.unwrap();
        let mut answer = String::new();
        tcp.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 403"), "{path}: {answer}");
    }
    assert!(log.lock().unwrap().is_empty());

    let get = |path: &str| view().get(format!("{origin}{path}")).header("cookie", &cookie).send();
    assert_eq!(get("/api/web/w2/").await.unwrap().status(), 404);
    let away = get("/away").await.unwrap();
    assert_eq!((away.status().as_u16(), away.headers().get("location")), (403, None));
    let lines: Vec<String> = log.lock().unwrap().iter().map(|r| r.0.clone()).collect();
    assert_eq!(lines, ["GET /api/web/w1/api/web/w2/", "GET /api/web/w1/away"]);
}

/// SPEC FR-L41.6 (2), (3): an offline page comes from its folder, may load nothing else, and has no
/// server to ask.
#[tokio::test]
async fn fr_l41_6_an_offline_page_opens_no_connection() {
    let dir = scratch();
    let rec = app(dir.path(), "board", AppMode::OfflinePage);
    let page = LocalPage::open_app(Source::of_offline_app(dir.path(), &rec), dir.path(), &rec, &HashSet::new()).await.unwrap();
    let (origin, cookie) = enter(&page).await;
    let get = |path: &str| view().get(format!("{origin}{path}")).header("cookie", &cookie).send();
    let first = get("/").await.unwrap();
    let policy = first.headers()["content-security-policy"].to_str().unwrap().to_owned();
    assert_eq!(policy, offline_policy(&origin));
    assert!(!policy.contains("ember-web"), "{policy}");
    assert_eq!(first.text().await.unwrap(), "<p>r");
    assert_eq!(get("/none.js").await.unwrap().status(), 404);
    assert_eq!(get("/..%2Fapp.json").await.unwrap().status(), 403);
}

/// SPEC FR-L41.6 (4): the page's storage belongs to its port, so an app comes back on it. While
/// another program holds it, the app gets one that no other app keeps.
#[tokio::test]
async fn fr_l41_6_an_app_gets_its_port_again_or_a_new_one() {
    let dir = scratch();
    let apps = dir.path();
    let (one, two) = (app(apps, "one", AppMode::OfflinePage), app(apps, "two", AppMode::OfflinePage));
    let open = |rec: InstallRecord| async move { LocalPage::open_app(Source::of_offline_app(apps, &rec), apps, &rec, &HashSet::new()).await.unwrap() };
    let page = open(one).await;
    let port = page.port();
    assert!(PORTS.contains(&port), "{port}");
    assert_eq!(read(apps, "one").port, Some(port));
    page.close().await;
    for _ in 0..2 {
        let page = open(read(apps, "one")).await;
        assert_eq!(page.port(), port);
        page.close().await;
    }

    let other = open(two).await;
    assert_ne!(other.port(), port, "a port another app keeps");
    let held = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let page = open(read(apps, "one")).await;
    assert!(page.port() != port && page.port() != other.port());
    assert_eq!(read(apps, "one").port, Some(page.port()), "and keeps the new one");

    let three = app(apps, "three", AppMode::OfflinePage);
    let taken: HashSet<u16> = PORTS.collect();
    assert!(LocalPage::open_app(Source::of_offline_app(apps, &three), apps, &three, &taken).await.is_err(), "a VS Code page's port");
    drop(held);
}

/// SPEC FR-L41.6 (4): what the web view keeps for a port was another page's, unless the app had the
/// port before; and no page leaves a service worker on it.
#[tokio::test]
async fn fr_l41_6_a_new_port_starts_with_no_storage() {
    let dir = scratch();
    let clears = |page: &LocalPage| {
        let url = page.url();
        async move { view().get(url).send().await.unwrap().headers().get("clear-site-data").map(|v| v.to_str().unwrap().to_owned()) }
    };
    let source = |rec: &InstallRecord| Source::of_offline_app(dir.path(), rec);
    let rec = app(dir.path(), "board", AppMode::OfflinePage);
    let page = LocalPage::open(source(&rec), "w1").await.unwrap();
    assert_eq!(clears(&page).await.as_deref(), Some("\"storage\""));

    let page = LocalPage::open_app(source(&rec), dir.path(), &rec, &HashSet::new()).await.unwrap();
    assert_eq!(clears(&page).await.as_deref(), Some("\"storage\""));
    assert_eq!(clears(&page).await, None, "a view made again finds what the page kept");
    page.close().await;
    let rec = read(dir.path(), "board");
    let page = LocalPage::open_app(source(&rec), dir.path(), &rec, &HashSet::new()).await.unwrap();
    assert_eq!(clears(&page).await, None, "the app's own storage");

    let (origin, cookie) = enter(&page).await;
    let worker = view().get(format!("{origin}/report.html")).header("cookie", &cookie).header("service-worker", "script");
    assert_eq!(worker.send().await.unwrap().status(), 403);
}

/// SPEC FR-L41.6 (3): the page's place shows the line the desktop window shows; something the page
/// loads keeps the server's own answer.
#[tokio::test]
async fn fr_l41_6_a_page_without_an_answer_says_why() {
    let (source, _) = main_server().await;
    let page = LocalPage::open(source, "w1").await.unwrap();
    let (origin, cookie) = enter(&page).await;
    let down = |dest: &str| view().get(format!("{origin}/down")).header("cookie", &cookie).header("sec-fetch-dest", dest).send();
    let shown = down("document").await.unwrap();
    assert_eq!(shown.status(), 502);
    assert!(shown.text().await.unwrap().contains("CLI가 응답하지 않습니다"));
    assert!(down("empty").await.unwrap().text().await.unwrap().contains("\"code\":\"unreachable\""));
}

/// SPEC FR-L41.6 (3): nothing answers once the screen is closed, an open connection included.
#[tokio::test]
async fn fr_l41_6_the_port_closes_with_the_screen() {
    use tokio::io::AsyncReadExt;
    let (source, _) = main_server().await;
    let page = LocalPage::open(source, "w1").await.unwrap();
    let port = page.port();
    let (origin, cookie) = enter(&page).await;
    assert_eq!(view().get(format!("{origin}/")).header("cookie", &cookie).send().await.unwrap().status(), 200);
    let mut kept = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    page.close().await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
    let mut rest = Vec::new();
    // The end of the stream, or a reset when the connection was not accepted yet.
    let ended = tokio::time::timeout(std::time::Duration::from_secs(10), kept.read_to_end(&mut rest)).await;
    assert!(ended.is_ok() && rest.is_empty(), "{rest:?}");
}

/// SPEC FR-L41.6 (9): an http(s) link the user pressed opens in the browser, and nothing else does.
#[tokio::test]
async fn fr_l41_6_a_pressed_link_out_opens_in_the_browser() {
    let (source, _) = main_server().await;
    let page = LocalPage::open(source, "w1").await.unwrap();
    assert!(page.opens_in_browser("https://example.com/a", true));
    assert!(page.opens_in_browser("HTTP://example.com/", true));
    assert!(!page.opens_in_browser("https://example.com/a", false), "the page went there by itself");
    for other in ["tel:1", "intent://x#Intent;end", "file:///etc/hosts", "javascript:alert(1)", "about:blank"] {
        assert!(!page.opens_in_browser(other, true), "{other}");
    }
    let own = format!("http://127.0.0.1:{}", page.port());
    assert!(!page.opens_in_browser(&own, true) && !page.opens_in_browser(&format!("{own}/next"), true));
}
