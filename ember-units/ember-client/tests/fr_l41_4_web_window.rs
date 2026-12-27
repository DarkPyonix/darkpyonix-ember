//! FR-L41.4 (#1243): the web screen window's requests against a small server on a loopback
//! listener, and the app's side of the window's life with a shell script in its place.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

use ember_client::app::open_windows::{WindowEntry, WindowKind, forget_in, load, record_in};
use ember_client::app::web_window::Target;
use ember_client::core::api::Api;
use ember_client::web_window::page::{PageError, PageRequest, Source, page_url};

type Log = Arc<Mutex<Vec<String>>>;

async fn serve(State(log): State<Log>, method: Method, uri: Uri) -> Response {
    log.lock().unwrap().push(format!("{method} {uri}"));
    let to = |status: StatusCode, target: &'static str| (status, [(header::LOCATION, target)]).into_response();
    match uri.path() {
        "/api/web/w1/" => {
            ([(header::CONTENT_TYPE, "text/html"), (header::SET_COOKIE, "a=b"), (header::CACHE_CONTROL, "no-cache")], "<p>hi").into_response()
        }
        "/api/web/w1/old" => to(StatusCode::FOUND, "/new/"),
        "/api/web/w1/new/" => ([(header::CONTENT_TYPE, "text/html")], "<p>new").into_response(),
        "/api/web/w1/keep" => to(StatusCode::TEMPORARY_REDIRECT, "kept"),
        "/api/web/w1/kept" => method.to_string().into_response(),
        "/api/web/w1/steal" => to(StatusCode::FOUND, "../../sessions"),
        "/api/web/w1/away" => to(StatusCode::FOUND, "http://127.0.0.1:1/x"),
        "/api/web/w1/other" => to(StatusCode::FOUND, "ember-web://w2/"),
        "/api/web/w1/loop" => to(StatusCode::FOUND, "loop"),
        _ => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({"error": "no such screen", "code": "not_found"}))).into_response(),
    }
}

async fn mock() -> (Source, Log) {
    let log: Log = Arc::default();
    let app = Router::new().route("/{*rest}", any(serve)).with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Source::Online(Api::with_token(&url, Some("tok".into())).unwrap()), log)
}

fn ask(path: &str, document: bool) -> PageRequest {
    PageRequest { method: "GET".into(), url: format!("{}{path}", page_url("w1")), headers: vec![], body: vec![], document }
}

/// SPEC FR-P8 (3) (#1612): both programs that ask in another process of their own take that
/// process's argument. An unreadable question ends it before any window.
#[cfg(feature = "web-window")]
#[test]
fn fr_p8_windows_each_program_that_asks_takes_the_question() {
    for program in [env!("CARGO_BIN_EXE_ember-app"), env!("CARGO_BIN_EXE_ember-web-window")] {
        let out = std::process::Command::new(program)
            .arg(ember_client::app::question::ASK_ARG)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{program}: {said}");
        assert!(said.contains("the question cannot be read"), "{program}: {said}");
    }
}

/// SPEC FR-L41.4 (2): the page is the server's answer, without its cookies.
#[tokio::test]
async fn fr_l41_4_the_page_is_the_servers_answer() {
    let (source, log) = mock().await;
    let page = source.answer("w1", ask("", true)).await.unwrap();
    assert_eq!((page.status, page.mime.as_str(), &page.body[..]), (200, "text/html", &b"<p>hi"[..]));
    assert!(page.headers.iter().any(|(n, _)| n == "cache-control"), "{:?}", page.headers);
    assert!(!page.headers.iter().any(|(n, _)| n == "set-cookie"), "{:?}", page.headers);
    assert_eq!(*log.lock().unwrap(), ["GET /api/web/w1/"]);
}

/// SPEC FR-L41.4 (2): a redirect inside the screen is followed there, by the page itself when it
/// is the page that moves.
#[tokio::test]
async fn fr_l41_4_a_redirect_inside_the_screen() {
    let (source, _) = mock().await;
    let moved = String::from_utf8(source.answer("w1", ask("old", true)).await.unwrap().body).unwrap();
    assert!(moved.contains("url=ember-web://w1/new/\""), "{moved}");
    assert_eq!(source.answer("w1", ask("old", false)).await.unwrap().body, b"<p>new");
    let post = PageRequest { method: "POST".into(), ..ask("keep", true) };
    assert_eq!(source.answer("w1", post).await.unwrap().body, b"POST");
}

/// SPEC FR-L41.4 (2): a redirect out of the screen is refused, and its target is never asked.
#[tokio::test]
async fn fr_l41_4_a_redirect_out_of_the_screen_is_refused() {
    let (source, log) = mock().await;
    for path in ["away", "other"] {
        for document in [true, false] {
            assert_eq!(source.answer("w1", ask(path, document)).await, Err(PageError::Refused), "{path}");
        }
    }
    // A climbing target stays below the screen: `/sessions` of the page, not of `/api`.
    assert!(source.answer("w1", ask("steal", false)).await.is_ok());
    assert!(matches!(source.answer("w1", ask("loop", false)).await, Err(PageError::Failed(_))));
    let asked = log.lock().unwrap();
    assert!(asked.iter().all(|r| r.starts_with("GET /api/web/w1/")), "{asked:?}");
}

/// SPEC FR-L41.4 (2), (4): another screen's address sends nothing, and a page the server refuses
/// is the window's line.
#[tokio::test]
async fn fr_l41_4_other_addresses_and_refusals() {
    let (source, log) = mock().await;
    let other = PageRequest { url: page_url("w2"), ..ask("", true) };
    assert_eq!(source.answer("w1", other).await, Err(PageError::Refused));
    assert_eq!(source.answer("w1", ask("%2e%2e/w2/", true)).await, Err(PageError::Refused));
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(source.answer("w1", ask("gone", true)).await, Err(PageError::NotFound));
    // Something the page loads keeps the server's own answer.
    assert_eq!(source.answer("w1", ask("gone", false)).await.unwrap().status, 404);
}

/// SPEC FR-L41.4 (5), FR-P8: a web window's record names the screen, its title and conversation.
#[test]
fn fr_l41_4_the_window_is_recorded_as_web() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("open-windows.json");
    let entry = WindowEntry::of_web(&Target { screen: "w1".into(), title: "대시보드".into(), session: Some("s1".into()) }, 7);
    record_in(&path, entry.clone()).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"kind\": \"web\""));
    let read = load(&path).windows;
    assert_eq!(read, std::slice::from_ref(&entry));
    assert_eq!((read[0].kind, read[0].folder.as_str(), read[0].project.as_str(), read[0].session.as_str()), (WindowKind::Web, "w1", "대시보드", "s1"));
    forget_in(&path, &entry.key()).unwrap();
    assert!(load(&path).windows.is_empty());
}

#[cfg(unix)]
mod life {
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    use ember_client::app::web_window::Windows;

    fn window(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    const WAIT: Duration = Duration::from_secs(20);

    /// SPEC FR-L41.4 (5): a second open brings the window forward, the link reaches the app, and
    /// code 3 is the user's close.
    #[test]
    fn fr_l41_4_one_window_per_screen() {
        let windows = Windows::default();
        let (said, heard) = mpsc::channel();
        let (ended, end) = mpsc::channel();
        // Says the link when it is told to come forward, then ends as a closed window does.
        let script = "read line; [ \"$line\" = focus ] && echo conversation; exit 3";
        let first = windows.start("w1", window(script), move || said.send(()).unwrap(), move |closed| ended.send(closed).unwrap());
        assert!(first.unwrap());
        assert!(!windows.start("w1", window("exit 9"), || {}, |_| panic!("no second window")).unwrap());
        heard.recv_timeout(WAIT).expect("the link");
        assert_eq!(end.recv_timeout(WAIT), Ok(true));

        // Ended: the screen opens again, and another end is not the user's close.
        let (ended, end) = mpsc::channel();
        assert!(windows.start("w1", window("exit 0"), || {}, move |closed| ended.send(closed).unwrap()).unwrap());
        assert_eq!(end.recv_timeout(WAIT), Ok(false));
    }

    /// SPEC FR-L41.4 (5): the window's stdin ends when the app lets it go, so it goes with the app.
    #[test]
    fn fr_l41_4_the_window_ends_with_the_app() {
        let (ended, end) = mpsc::channel();
        let windows = Windows::default();
        windows.start("w1", window("cat > /dev/null; exit 0"), || {}, move |closed| ended.send(closed).unwrap()).unwrap();
        assert!(end.recv_timeout(Duration::from_millis(300)).is_err(), "open while the app holds it");
        windows.let_go();
        assert_eq!(end.recv_timeout(WAIT), Ok(false));
    }

    /// A window that does not start leaves no claim.
    #[test]
    fn fr_l41_4_a_failed_start_leaves_no_claim() {
        let windows = Windows::default();
        for _ in 0..2 {
            assert!(windows.start("w1", Command::new("/nonexistent/ember-web-window"), || {}, |_| {}).is_err());
        }
    }
}
