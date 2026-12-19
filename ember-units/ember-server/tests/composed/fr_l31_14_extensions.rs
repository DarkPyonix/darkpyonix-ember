//! FR-L31.14 (#446): the extension gallery search the server proxies, and the uninstall route.
//!
//! The gallery is a loopback axum server that records what it was asked and answers what the test
//! set; `tests/fixtures/open_vsx/search.json` is an answer recorded from
//! `https://open-vsx.org/api/-/search?query=rust-analyzer&size=2` on 2026-11-13. No real gallery
//! is contacted. An uninstall goes to the computer's node, the local computer's too (SPEC FR-D1);
//! the node's route is tested in `fr_w4c_node_ose_relay.rs`.
#![cfg(unix)]

#[path = "mem_node/mod.rs"]
mod mem_node;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use ember_server::api::ide_extensions::{
    self, parse_search, search_query, Gallery, SEARCH_BODY_CAP, SEARCH_OFFSET_MAX, SEARCH_PAGE, SEARCH_QUERY_MAX,
};
use ember_server::auth::{self, ServerAuth};
use ember_server::computers::{self, Computers, Registry};
use mem_node::{nobody, MemNet};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";
const RECORDED: &str = include_str!("../fixtures/open_vsx/search.json");

/// What the fake gallery answers next, and what it was asked.
/// A fake gallery answer: status, headers and body.
type Answer = (u16, Vec<(String, String)>, Vec<u8>);

#[derive(Clone)]
struct Upstream {
    answer: Arc<Mutex<Answer>>,
    seen: Arc<Mutex<Vec<(String, HeaderMap)>>>,
}

async fn upstream_search(State(u): State<Upstream>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    u.seen.lock().unwrap().push((query.unwrap_or_default(), headers));
    let (status, extra, body) = u.answer.lock().unwrap().clone();
    let mut res = (StatusCode::from_u16(status).unwrap(), body).into_response();
    for (k, v) in extra {
        res.headers_mut().insert(
            axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            axum::http::HeaderValue::from_str(&v).unwrap(),
        );
    }
    res
}

struct Fx {
    app: Router,
    token: String,
    upstream: Upstream,
    /// Holds the server token's directory for the test.
    _dir: tempfile::TempDir,
    computers: Arc<Computers>,
    /// The server's transport network, kept alive for the test.
    _mem: MemNet,
}

/// A router with a fake gallery (answering `RECORDED` until told otherwise).
async fn fx() -> Fx {
    let upstream = Upstream {
        answer: Arc::new(Mutex::new((200, Vec::new(), RECORDED.as_bytes().to_vec()))),
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let gallery_app = Router::new().route("/api/-/search", get(upstream_search)).with_state(upstream.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, gallery_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mem = MemNet::new();
    let computers = mem.computers(Registry::new(store));
    let router = ide_extensions::router_with_gallery(computers.clone(), Gallery::with_base(&base));
    let token = auth::load_or_create_token(dir.path()).unwrap();
    let a = ServerAuth::new(token.clone(), LISTEN.parse().unwrap(), []);
    Fx { app: auth::protect(router, a), token, upstream, _dir: dir, computers, _mem: mem }
}

fn set_answer(f: &Fx, status: u16, headers: &[(&str, &str)], body: &[u8]) {
    *f.upstream.answer.lock().unwrap() =
        (status, headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body.to_vec());
}

async fn call(f: &Fx, method: Method, uri: &str, authorized: bool) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri).header("host", LISTEN);
    if authorized {
        b = b.header("authorization", format!("Bearer {}", f.token));
    }
    let r = f.app.clone().oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
    let status = r.status();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn search(f: &Fx, query: &str) -> (StatusCode, Value) {
    call(f, Method::GET, &format!("/api/ide/extensions/search?{query}"), true).await
}

async fn uninstall(f: &Fx, computer: &str, id: &str) -> (StatusCode, Value) {
    call(f, Method::DELETE, &format!("/api/computers/{computer}/ide/extensions/{id}"), true).await
}

// ---- parsing ----

#[test]
fn fr_l31_14_a_recorded_open_vsx_answer_is_rebuilt_into_fixed_fields() {
    let page = parse_search(RECORDED.as_bytes()).unwrap();
    assert_eq!(page.offset, 0);
    assert_eq!(page.total, 566);
    assert_eq!(page.extensions.len(), 2);
    let first = &page.extensions[0];
    assert_eq!(first.id, "rust-lang.rust-analyzer");
    assert_eq!(first.namespace, "rust-lang");
    assert_eq!(first.name, "rust-analyzer");
    assert_eq!(first.display_name, "rust-analyzer");
    assert_eq!(first.description, "Rust language support for Visual Studio Code");
    assert_eq!(first.version, "0.4.3116");
    assert_eq!(first.downloads, 7_713_255);
    assert!(first.verified && !first.deprecated);
    // No URL of the gallery is passed on to the client. A description is the publisher's own text
    // and may name a link (the recorded second row does), so the check is on the gallery's host.
    let out = serde_json::to_string(&page).unwrap();
    assert!(!out.contains("open-vsx.org"), "{out}");
    assert!(!out.contains("files") && !out.contains("icon"));
}

#[test]
fn fr_l31_14_text_is_capped_and_an_id_the_install_route_refuses_is_dropped() {
    let long = "가".repeat(2000);
    let body = json!({
        "offset": 30, "totalSize": 99,
        "extensions": [
            { "namespace": "ok", "name": "one", "version": "1.0.0", "description": long, "displayName": "a\nb\u{0007}c" },
            { "namespace": "--flag", "name": "x", "version": "1.0.0" },
            { "namespace": "a", "name": "b c", "version": "1.0.0" },
            { "namespace": "a/..", "name": "b", "version": "1.0.0" },
            { "namespace": "", "name": "b" },
            { "name": "only-name" },
            "not an object",
            { "namespace": "ok", "name": "two", "downloadCount": -5, "verified": "yes", "version": "9".repeat(500) }
        ]
    });
    let page = parse_search(body.to_string().as_bytes()).unwrap();
    let ids: Vec<&str> = page.extensions.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["ok.one", "ok.two"]);
    assert_eq!((page.offset, page.total), (30, 99));
    assert_eq!(page.extensions[0].description.chars().count(), 400);
    assert_eq!(page.extensions[0].display_name, "a b c", "control characters become spaces");
    let two = &page.extensions[1];
    assert_eq!(two.display_name, "two", "no displayName falls back to the name");
    assert_eq!((two.downloads, two.verified, two.deprecated), (0, false, false));
    assert_eq!(two.version.len(), 64);
}

#[test]
fn fr_l31_14_at_most_one_page_of_results_is_kept_and_other_json_is_an_error() {
    let many: Vec<Value> = (0..100).map(|i| json!({ "namespace": "p", "name": format!("e{i}"), "version": "1.0.0" })).collect();
    let page = parse_search(json!({ "extensions": many }).to_string().as_bytes()).unwrap();
    assert_eq!(page.extensions.len(), SEARCH_PAGE);
    assert_eq!(page.total, SEARCH_PAGE as u64, "no totalSize reads as what was kept");
    for bad in ["", "<html>", "[]", "{}", r#"{"extensions":"x"}"#, r#"{"error":"down"}"#] {
        assert!(parse_search(bad.as_bytes()).is_err(), "{bad:?}");
    }
}

#[test]
fn fr_l31_14_the_query_text_is_trimmed_and_bounded() {
    assert_eq!(search_query("  rust analyzer ").unwrap(), "rust analyzer");
    assert_eq!(search_query("한글 확장").unwrap(), "한글 확장");
    assert!(search_query("").is_err());
    assert!(search_query("   ").is_err());
    assert!(search_query("a\nb").is_err());
    assert!(search_query("a\u{0000}b").is_err());
    assert!(search_query(&"x".repeat(SEARCH_QUERY_MAX)).is_ok());
    assert!(search_query(&"x".repeat(SEARCH_QUERY_MAX + 1)).is_err());
    assert!(search_query(&"가".repeat(SEARCH_QUERY_MAX)).is_ok(), "the bound counts characters, not bytes");
}

// ---- the search route ----

#[tokio::test]
async fn fr_l31_14_search_asks_the_gallery_with_fixed_parameters_and_no_credential() {
    let f = fx().await;
    let (st, body) = search(&f, "q=rust%20analyzer%26size%3D999&offset=30").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 566);
    assert_eq!(body["extensions"][0]["id"], "rust-lang.rust-analyzer");
    assert_eq!(body["extensions"][1]["id"], "loong-vsx.rust-analyzer");
    assert!(body["extensions"][0].get("files").is_none());

    let seen = f.upstream.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (query, headers) = &seen[0];
    // The client's text is one encoded value: it cannot add or override a parameter.
    assert_eq!(query, "query=rust+analyzer%26size%3D999&size=30&offset=30&sortBy=relevance&sortOrder=desc");
    assert!(headers.get("authorization").is_none(), "the server token never goes to the gallery");
    assert!(headers.get("cookie").is_none());
    assert!(!format!("{headers:?}").contains(&f.token));
}

#[tokio::test]
async fn fr_l31_14_search_refuses_bad_input_without_asking_the_gallery() {
    let f = fx().await;
    let too_long = format!("q={}", "x".repeat(SEARCH_QUERY_MAX + 1));
    let too_far = format!("q=a&offset={}", SEARCH_OFFSET_MAX + 1);
    for query in [
        "", "q=", "q=%20%20", "offset=3", "q=a&offset=-1", "q=a&offset=x", "q=a%0Ab", too_long.as_str(), too_far.as_str(),
        "q=a&url=http://127.0.0.1/", "q=a&size=500", "q=a&host=evil.example",
    ] {
        let (st, body) = search(&f, query).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{query:?}: {body}");
        assert!(body["error"].is_string(), "{query:?}");
    }
    assert!(f.upstream.seen.lock().unwrap().is_empty(), "a refused request never reaches the gallery");
    let (st, _) = search(&f, &format!("q=a&offset={SEARCH_OFFSET_MAX}")).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn fr_l31_14_a_failing_gallery_is_502_and_a_redirect_is_not_followed() {
    let f = fx().await;
    set_answer(&f, 500, &[], b"down");
    let (st, body) = search(&f, "q=a").await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("500"));

    // A redirect would send the server to a host the gallery chose: it is an error instead.
    let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/api/-/search", elsewhere.local_addr().unwrap());
    set_answer(&f, 302, &[("location", &target)], b"");
    let (st, body) = search(&f, "q=a").await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    let accepted = tokio::time::timeout(Duration::from_millis(300), elsewhere.accept()).await;
    assert!(accepted.is_err(), "the redirect target must never be dialled");

    set_answer(&f, 200, &[], b"<html>maintenance</html>");
    let (st, _) = search(&f, "q=a").await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);

    let huge = vec![b' '; SEARCH_BODY_CAP + 1];
    set_answer(&f, 200, &[], &huge);
    let (st, body) = search(&f, "q=a").await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("too large"));
}

#[tokio::test]
async fn fr_l31_14_an_unreachable_gallery_is_502() {
    // A port nothing listens on: bound, read, released.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let computers = Computers::new(Registry::new(store), computers::default_connector());
    let app = ide_extensions::router_with_gallery(computers, Gallery::with_base(&format!("http://127.0.0.1:{port}")));
    let req = Request::builder().uri("/api/ide/extensions/search?q=a").body(Body::empty()).unwrap();
    let r = app.oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("cannot be reached"), "{message}");
    assert!(!message.contains("127.0.0.1"), "the upstream URL is not echoed: {message}");
}

#[tokio::test]
async fn fr_l31_14_search_and_uninstall_need_the_server_token() {
    let f = fx().await;
    let (st, _) = call(&f, Method::GET, "/api/ide/extensions/search?q=a", false).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&f, Method::DELETE, "/api/computers/local/ide/extensions/a.b", false).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(f.upstream.seen.lock().unwrap().is_empty());
}

// ---- the uninstall route ----

#[tokio::test]
async fn fr_l31_14_uninstall_refuses_bad_ids_before_asking_any_node() {
    let f = fx().await;
    for id in ["x", "a.b.c", "--force.x", "a.b%401.2.3", "a%20b.c", "..%2Fa.b", "a.b%0A--force", "%24(id).x", "-a.b"] {
        let (st, body) = uninstall(&f, "local", id).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{id:?}: {body}");
    }
}

#[tokio::test]
async fn fr_l31_14_uninstall_on_the_local_computer_goes_to_its_node() {
    // This server has no local node composed: the answer is the node's absence, not a local run.
    let f = fx().await;
    let (st, body) = uninstall(&f, "local", "a.b").await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("without the local computer's node"), "{body}");
}

#[tokio::test]
async fn fr_l31_14_uninstall_on_an_unreachable_computer_is_502_and_an_unknown_one_404() {
    let f = fx().await;
    let (st, _) = uninstall(&f, "nope", "a.b").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let c = f.computers.registry().insert_peer("peer", &nobody()).unwrap();
    let (st, body) = uninstall(&f, &c.id, "a.b").await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["error"].as_str().unwrap().starts_with("node unreachable"), "{body}");
}

// ---- markets (FR-L31.14a, #1483) ----

#[tokio::test]
async fn fr_l31_14a_a_search_names_a_market_by_id_never_by_host() {
    let f = fx().await;
    // A host or URL is not a parameter the route takes.
    for q in ["q=rust&host=marketplace.visualstudio.com", "q=rust&url=https%3A%2F%2Fevil.example"] {
        let (status, _) = search(&f, q).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{q}");
    }
    // Open VSX by name is the default market.
    let (status, _) = search(&f, "q=rust&market=openvsx").await;
    assert_eq!(status, StatusCode::OK);
    // A market the server does not have is 404, and the gallery is not asked.
    let before = f.upstream.seen.lock().unwrap().len();
    let (status, body) = search(&f, "q=rust&market=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(f.upstream.seen.lock().unwrap().len(), before);
}
