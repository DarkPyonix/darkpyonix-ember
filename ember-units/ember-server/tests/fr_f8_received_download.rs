//! FR-F8 (#1221): a received file's bytes over `GET /api/transfers/received/{*path}`, for an app
//! whose receiving computer is another device.
//!
//! The router is `transfers::router` alone, as `main.rs` merges it; the token test wraps it in
//! `auth::protect` the way the local listener is wrapped. Files are put in the received folder
//! directly: the route serves what is in the folder, however it got there.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use ember_server::auth::{self, ServerAuth};
use ember_server::transfers::{self, TransferManager};
use http_body_util::BodyExt;
use tower::ServiceExt;

const LISTEN: &str = "127.0.0.1:8740";

struct Fx {
    app: Router,
    dir: tempfile::TempDir,
}

impl Fx {
    fn new() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let mgr = TransferManager::new(dir.path(), None, None);
        Fx { app: transfers::router(mgr), dir }
    }

    fn received(&self) -> std::path::PathBuf {
        self.dir.path().join("received")
    }

    fn put(&self, name: &str, bytes: &[u8]) {
        let path = self.received().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

async fn get(app: &Router, uri: &str, headers: &[(&str, &str)]) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method("GET").uri(uri);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = app.clone().oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

#[tokio::test]
async fn fr_f8_received_file_is_served_with_its_length() {
    let f = Fx::new();
    f.put("notes.txt", b"hello from the phone\n");
    f.put("photos/a b.png", b"\x89PNG....");
    f.put("스크린샷 (1).png", b"korean");

    let (st, h, body) = get(&f.app, "/api/transfers/received/notes.txt", &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, b"hello from the phone\n");
    assert_eq!(h[header::CONTENT_LENGTH], "21");
    assert_eq!(h[header::CONTENT_TYPE], "application/octet-stream");

    let (st, _, body) = get(&f.app, "/api/transfers/received/photos/a%20b.png", &[]).await;
    assert_eq!(st, StatusCode::OK, "a folder offer's nested path is served");
    assert_eq!(body, b"\x89PNG....");

    let (st, _, body) =
        get(&f.app, "/api/transfers/received/%EC%8A%A4%ED%81%AC%EB%A6%B0%EC%83%B7%20(1).png", &[]).await;
    assert_eq!(st, StatusCode::OK, "a percent-encoded name is decoded");
    assert_eq!(body, b"korean");
}

#[tokio::test]
async fn fr_f8_received_large_file_streams_intact() {
    let f = Fx::new();
    // Several read chunks long, and not a multiple of the chunk size.
    let data: Vec<u8> = (0..(1_000_003u32)).map(|i| (i % 251) as u8).collect();
    f.put("big.bin", &data);
    let (st, h, body) = get(&f.app, "/api/transfers/received/big.bin", &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h[header::CONTENT_LENGTH], data.len().to_string().as_str());
    assert_eq!(body.len(), data.len());
    assert!(body == data, "the streamed bytes equal the file");
}

#[tokio::test]
async fn fr_f8_received_path_never_leaves_the_folder() {
    let f = Fx::new();
    std::fs::write(f.dir.path().join("secret.txt"), b"data dir secret").unwrap();
    std::fs::write(f.dir.path().join("transfers-history.json"), b"[]").unwrap();
    f.put(".partial/tr-1/0.part", b"partial bytes");
    f.put(".hidden", b"hidden");

    for uri in [
        "/api/transfers/received/../secret.txt",
        "/api/transfers/received/..%2Fsecret.txt",
        "/api/transfers/received/a/..%2F..%2Fsecret.txt",
        "/api/transfers/received/%2E%2E/secret.txt",
        "/api/transfers/received/./notes.txt",
        "/api/transfers/received/a//b",
        "/api/transfers/received/..%5Csecret.txt",
        "/api/transfers/received/a%00b",
        "/api/transfers/received/.partial/tr-1/0.part",
        "/api/transfers/received/.hidden",
        "/api/transfers/received/C:%2Fsecret.txt",
    ] {
        let (st, _, body) = get(&f.app, uri, &[]).await;
        assert!(
            st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND,
            "{uri}: {st}"
        );
        assert_ne!(body, b"data dir secret", "{uri}");
        assert_ne!(body, b"partial bytes", "{uri}");
        assert_ne!(body, b"hidden", "{uri}");
    }
    // The ones the route itself sees are refused as bad paths, not looked up.
    for uri in [
        "/api/transfers/received/..%2Fsecret.txt",
        "/api/transfers/received/.partial/tr-1/0.part",
        "/api/transfers/received/.hidden",
        "/api/transfers/received/..%5Csecret.txt",
    ] {
        let (st, _, _) = get(&f.app, uri, &[]).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}");
    }
}

#[tokio::test]
async fn fr_f8_received_missing_file_or_folder_is_404() {
    let f = Fx::new();
    f.put("photos/a.png", b"a");
    let (st, _, _) = get(&f.app, "/api/transfers/received/gone.txt", &[]).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = get(&f.app, "/api/transfers/received/photos", &[]).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "a folder is not a received file");
}

#[cfg(unix)]
#[tokio::test]
async fn fr_f8_received_symlink_out_of_the_folder_is_refused() {
    let f = Fx::new();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("passwd"), b"outside secret").unwrap();
    std::os::unix::fs::symlink(outside.path().join("passwd"), f.received().join("link.txt")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.received().join("dirlink")).unwrap();
    std::os::unix::fs::symlink(f.dir.path().join("transfers-history.json"), f.received().join("hist")).unwrap();
    std::fs::write(f.dir.path().join("transfers-history.json"), b"[]").unwrap();

    for uri in [
        "/api/transfers/received/link.txt",
        "/api/transfers/received/dirlink/passwd",
        "/api/transfers/received/hist",
    ] {
        let (st, _, body) = get(&f.app, uri, &[]).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{uri}");
        assert_ne!(body, b"outside secret", "{uri}");
    }

    // A symlink that stays inside the folder is the file it names.
    f.put("real.txt", b"inside");
    std::os::unix::fs::symlink(f.received().join("real.txt"), f.received().join("alias.txt")).unwrap();
    let (st, _, body) = get(&f.app, "/api/transfers/received/alias.txt", &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, b"inside");
}

#[tokio::test]
async fn fr_f8_received_follows_the_changed_received_dir() {
    let f = Fx::new();
    // A folder outside the data folder (`FR-F12` refuses one inside it).
    let elsewhere = tempfile::tempdir().unwrap();
    let other = elsewhere.path().to_path_buf();
    std::fs::write(other.join("moved.txt"), b"new folder").unwrap();
    f.put("old.txt", b"old folder");
    let req = Request::builder()
        .method("PUT")
        .uri("/api/transfers/settings")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&serde_json::json!({ "received_dir": other })).unwrap()))
        .unwrap();
    let resp = f.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (st, _, body) = get(&f.app, "/api/transfers/received/moved.txt", &[]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, b"new folder");
    let (st, _, _) = get(&f.app, "/api/transfers/received/old.txt", &[]).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "only the current folder is served");
}

#[tokio::test]
async fn fr_f8_received_needs_the_server_token() {
    let f = Fx::new();
    f.put("notes.txt", b"hello");
    let token = auth::load_or_create_token(f.dir.path()).unwrap();
    let app = auth::protect(f.app.clone(), ServerAuth::new(token.clone(), LISTEN.parse().unwrap(), []));

    let (st, _, body) = get(&app, "/api/transfers/received/notes.txt", &[("host", LISTEN)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_ne!(body, b"hello");
    let (st, _, body) =
        get(&app, "/api/transfers/received/notes.txt", &[("host", LISTEN), ("authorization", "Bearer nope")]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_ne!(body, b"hello");

    let bearer = format!("Bearer {token}");
    let (st, _, body) =
        get(&app, "/api/transfers/received/notes.txt", &[("host", LISTEN), ("authorization", bearer.as_str())]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, b"hello");
}

#[test]
fn fr_f8_received_route_is_a_token_route_closed_to_narrow_scopes() {
    use axum::http::Method;
    use ember_server::devices::scope::Scope;
    use ember_server::owner::{classify, RouteClass};
    let path = "/api/transfers/received/photos/a.png";
    assert_eq!(classify(&Method::GET, path), Some(RouteClass::Token));
    assert!(Scope::Full.allows(&Method::GET, path));
    assert!(!Scope::ReadOnly.allows(&Method::GET, path), "file contents, like the fs routes");
    assert!(!Scope::ChatOnly.allows(&Method::GET, path));
    // The transfer list stays readable to `read_only`.
    assert!(Scope::ReadOnly.allows(&Method::GET, "/api/transfers"));
}
