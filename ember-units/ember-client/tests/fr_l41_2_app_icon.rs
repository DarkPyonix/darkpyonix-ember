//! SPEC FR-L41.2 (2c) (#1243): which of a page's icons an installed app takes, against a small
//! server on a loopback listener.

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

use ember_client::app::app_icon::of_screen;
use ember_client::core::api::Api;

type Files = Vec<(&'static str, Vec<u8>)>;
type Asked = Arc<Mutex<Vec<String>>>;

/// A PNG whose side says which file it is.
fn png(side: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::new(side, side).write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

async fn serve(State((files, asked)): State<(Arc<Files>, Asked)>, uri: Uri) -> Response {
    asked.lock().unwrap().push(uri.to_string());
    let Some(path) = uri.path().strip_prefix("/api/web/w1/") else { return StatusCode::NOT_FOUND.into_response() };
    match files.iter().find(|(name, _)| *name == path) {
        Some((_, body)) if body.starts_with(b"-> ") => {
            (StatusCode::FOUND, [(header::LOCATION, String::from_utf8_lossy(&body[3..]).into_owned())]).into_response()
        }
        Some((_, body)) => body.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The side of the icon taken from `files`, and what was asked.
async fn taken(files: Files) -> (Option<u32>, Vec<String>) {
    let asked = Asked::default();
    let app = Router::new().route("/{*rest}", any(serve)).with_state((Arc::new(files), asked.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = Api::with_token(&format!("http://{}", listener.local_addr().unwrap()), Some("tok".into())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let side = of_screen(&api, "w1").await.map(|i| i.width());
    let asked = asked.lock().unwrap().clone();
    (side, asked)
}

#[tokio::test]
async fn fr_l41_2_the_manifest_icon_comes_first_read_against_the_manifest() {
    let (side, _) = taken(vec![
        // The page moves, so its links are read against where it ended.
        ("", b"-> /ui/".to_vec()),
        ("ui/", br#"<link rel=icon href=f.png><link rel=manifest href="pwa/m.json">"#.to_vec()),
        ("ui/pwa/m.json", br#"{"icons":[{"src":"s.png","sizes":"48x48"},{"src":"xl.png","sizes":"1024x1024"},{"src":"l.png","sizes":"512x512"}]}"#.to_vec()),
        ("ui/pwa/s.png", png(48)),
        ("ui/pwa/l.png", png(51)),
        ("ui/pwa/xl.png", png(102)),
        ("ui/f.png", png(16)),
    ])
    .await;
    assert_eq!(side, Some(51), "the 512 icon, the nearest that needs no stretching");
}

#[tokio::test]
async fn fr_l41_2_an_icon_that_cannot_be_used_gives_way_to_the_next() {
    let page = br#"<link rel=manifest href=m.json><link rel=icon href=v.svg><link rel=icon sizes=32x32 href=f.png>"#.to_vec();
    let manifest = br#"{"icons":[{"src":"gone.png","sizes":"512x512"},{"src":"broken.png"}]}"#.to_vec();
    let (side, _) = taken(vec![
        ("", page),
        ("m.json", manifest),
        ("broken.png", b"\x89PNG\r\n\x1a\nno".to_vec()),
        ("v.svg", b"<svg".to_vec()),
        ("f.png", png(32)),
    ])
    .await;
    assert_eq!(side, Some(32));
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1 1'><path d='M0 0h1v1z'/></svg>".to_vec();
    let page = br#"<link rel=icon sizes=32x32 href=f.png><link rel=icon href="v.svg?v=2">"#.to_vec();
    assert_eq!(taken(vec![("", page), ("v.svg", svg), ("f.png", png(32))]).await.0, Some(512), "an SVG needs no stretching");
    assert_eq!(taken(vec![("", b"<p>hi".to_vec()), ("favicon.ico", png(24))]).await.0, Some(24));
    assert_eq!(taken(vec![("", b"<p>hi".to_vec())]).await.0, None, "Ember's icon then");
    assert_eq!(taken(vec![]).await.0, None, "a page that does not answer");
}

#[tokio::test]
async fn fr_l41_2_an_icon_outside_the_screen_is_never_asked() {
    let page = br#"<link rel=icon href="http://127.0.0.1:1/x.png"><link rel=icon href="ember-web://w2/x.png">
        <link rel=icon href="file:///etc/passwd"><link rel=icon href="../../../sessions">"#.to_vec();
    let (side, asked) = taken(vec![("", page)]).await;
    assert_eq!(side, None);
    assert!(asked.iter().all(|u| u.starts_with("/api/web/w1/")), "{asked:?}");
}
