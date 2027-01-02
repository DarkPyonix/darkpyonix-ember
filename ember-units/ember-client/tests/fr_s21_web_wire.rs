//! FR-S21 (#1243): the client's side of web screens. The wire types decode the server's literal
//! JSON, and every `Api` call reaches its route with the right method, path and body, against a
//! small axum server on a loopback listener.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::json;

use ember_client::app::installed_apps::{error_text, AppError, NATIVE_NEEDS_SERVER};
use ember_client::app::native_app;
use ember_client::core::api::{
    Api, CapturedPage, CliWeb, LostKind, NativeBuild, NativeStatus, NativeVerdict, ToolsCatalog, WebRequest, WebScreen, WebSnapshotError,
    WebSource,
};
use ember_client::core::transcript::{Transcript, TranscriptItem};
use ember_client::core::wire::{AgentEvent, StoredEvent};

// ---- wire types -----------------------------------------------------------------------------

#[test]
fn fr_s21_web_screen_event_round_trips() {
    let raw = json!({"kind": "web_screen", "screen": "w1", "title": "매출 대시보드"});
    let ev: AgentEvent = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(ev, AgentEvent::WebScreen { screen: "w1".into(), title: "매출 대시보드".into() });
    assert_eq!(serde_json::to_value(&ev).unwrap(), raw);
}

#[test]
fn fr_s21_web_screen_event_does_not_fall_into_unknown() {
    let stored: StoredEvent = serde_json::from_value(json!({
        "session_id": "s", "seq": 1, "at": 0,
        "event": {"kind": "web_screen", "screen": "w1", "title": "t"}
    }))
    .unwrap();
    assert!(matches!(stored.event, AgentEvent::WebScreen { .. }));
}

#[test]
fn fr_s20_transcript_keeps_the_web_screen() {
    let mut t = Transcript::new();
    let ev = |seq, event| StoredEvent { session_id: "s".into(), seq, at: 0, event };
    t.apply(&ev(1, AgentEvent::AssistantDelta { text: "만들었".into() }));
    t.apply(&ev(2, AgentEvent::WebScreen { screen: "w1".into(), title: "대시보드".into() }));
    t.apply(&ev(3, AgentEvent::AssistantDelta { text: "습니다".into() }));
    assert_eq!(t.items[1], TranscriptItem::WebScreen { seq: 2, screen: "w1".into(), title: "대시보드".into() });
    // Like a notice, the card does not end a streaming reply.
    assert!(matches!(&t.items[0], TranscriptItem::Assistant { text, streaming: true, .. } if text == "만들었습니다"));
    assert_eq!(t.items.len(), 2);
}

#[test]
fn fr_s21_web_screen_of_each_source_round_trips() {
    let cases = [
        (
            json!({"id": "w1", "title": "대시보드", "session": "s1", "created_at": 1700000000,
                   "source": {"kind": "files", "computer": "local", "root": "/work/site", "entry": "index.html"}}),
            WebScreen {
                id: "w1".into(),
                title: "대시보드".into(),
                source: WebSource::Files { computer: "local".into(), root: "/work/site".into(), entry: "index.html".into() },
                session: Some("s1".into()),
                created_at: 1_700_000_000,
            },
        ),
        (
            json!({"id": "w3", "title": "jupyter", "session": null, "created_at": 6,
                   "source": {"kind": "cli", "cli": "jupyter"}}),
            WebScreen {
                id: "w3".into(),
                title: "jupyter".into(),
                source: WebSource::Cli { cli: "jupyter".into() },
                session: None,
                created_at: 6,
            },
        ),
    ];
    for (raw, want) in cases {
        let got: WebScreen = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(got, want);
        assert_eq!(serde_json::to_value(&got).unwrap(), raw);
    }
    // A screen without `session` reads as none.
    let no_session: WebScreen = serde_json::from_value(json!({
        "id": "w", "title": "t", "created_at": 1, "source": {"kind": "cli", "cli": "x"}
    }))
    .unwrap();
    assert_eq!(no_session.session, None);
    // A source kind from a newer server still decodes, so one screen does not fail the list.
    let later: WebScreen = serde_json::from_value(json!({
        "id": "w", "title": "t", "created_at": 1, "source": {"kind": "artifact", "x": 1}
    }))
    .unwrap();
    assert_eq!(later.source, WebSource::Unknown);
    // The server always sends `id`, `title`, `source` and `created_at`.
    assert!(serde_json::from_value::<WebScreen>(json!({"id": "w", "title": "t", "source": {"kind": "cli", "cli": "x"}})).is_err());
}

#[test]
fn fr_s20_registered_cli_carries_its_web_screen() {
    let c: ToolsCatalog = serde_json::from_value(json!({
        "clis": [
            {"id": "jupyter", "name": "jupyter", "web": {"port": 8888, "path": "/lab", "screen": "w3"}},
            {"id": "streamlit", "name": "streamlit", "web": {"port": 8501, "path": "/"}},
            {"id": "gh", "name": "gh"}
        ]
    }))
    .unwrap();
    assert_eq!(c.clis[0].web, Some(CliWeb { port: 8888, path: "/lab".into(), screen: Some("w3".into()) }));
    // The port does not listen: no screen to open.
    assert_eq!(c.clis[1].web, Some(CliWeb { port: 8501, path: "/".into(), screen: None }));
    assert_eq!(c.clis[2].web, None);
    let web = CliWeb { port: 8888, path: "/lab".into(), screen: Some("w3".into()) };
    assert_eq!(serde_json::to_value(&web).unwrap(), json!({"port": 8888, "path": "/lab", "screen": "w3"}));
    let idle = CliWeb { port: 8501, path: "/".into(), screen: None };
    assert_eq!(serde_json::to_value(&idle).unwrap(), json!({"port": 8501, "path": "/"}));
}

// ---- Api calls against a mock server --------------------------------------------------------

/// What the mock server saw: method, path with query, body and `Authorization`.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    method: Method,
    uri: String,
    body: String,
    auth: Option<String>,
}

type Log = Arc<Mutex<Vec<Seen>>>;

fn screen_json(id: &str) -> serde_json::Value {
    json!({"id": id, "title": "jupyter", "session": null, "created_at": 9,
           "source": {"kind": "cli", "cli": "jupyter"}})
}

async fn record(State(log): State<Log>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).map(str::to_string);
    let path_q = uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
    log.lock().unwrap().push(Seen { method: method.clone(), uri: path_q.clone(), body: String::from_utf8_lossy(&body).into(), auth });
    let path = uri.path();
    match (method, path) {
        (Method::GET, "/api/web") => Json(json!([screen_json("w1"), screen_json("w2")])).into_response(),
        (Method::GET, "/api/web/w1") => Json(screen_json("w1")).into_response(),
        (Method::GET, "/api/web/gone") => {
            (StatusCode::NOT_FOUND, Json(json!({"error": "no such screen", "code": "not_found"}))).into_response()
        }
        (Method::DELETE, "/api/web/w1") => StatusCode::NO_CONTENT.into_response(),
        (Method::GET, "/api/web-snapshots/w1") => {
            ([(header::CONTENT_TYPE, "application/x-tar")], Bytes::from_static(b"tar bytes")).into_response()
        }
        (Method::GET, "/api/web-snapshots/w2") => {
            (StatusCode::CONFLICT, Json(json!({"error": "needs_server", "code": "needs_server"}))).into_response()
        }
        (Method::GET, "/api/web/w1/assets/app%20main.js") => {
            ([(header::CONTENT_TYPE, "text/javascript")], Bytes::from_static(b"console.log(1)")).into_response()
        }
        (Method::GET, "/api/web/w1/missing.png") => {
            (StatusCode::NOT_FOUND, [(header::CONTENT_TYPE, "text/html")], Bytes::from_static(b"<h1>404</h1>")).into_response()
        }
        (Method::GET, "/api/web/w1/away") => (StatusCode::FOUND, [(header::LOCATION, "/api/web")]).into_response(),
        // A build that has ended at the third question, one that fails, and two refusals.
        (Method::POST, "/api/web-native/w1" | "/api/web-native/bad") => {
            (StatusCode::ACCEPTED, Json(native_json(json!({"state": "building"})))).into_response()
        }
        (Method::GET, "/api/web-native/w1") => {
            let asked = log.lock().unwrap().iter().filter(|s| s.method == Method::GET).count();
            Json(native_json(json!({"state": if asked < 3 { "building" } else { "done" }}))).into_response()
        }
        (Method::POST, "/api/web-native/w1/page") => (StatusCode::CREATED, Json(json!({"page": "p1"}))).into_response(),
        (Method::GET, "/api/web-native/w1/app") => Bytes::from_static(b"program").into_response(),
        (Method::GET, "/api/web-native/bad") => {
            Json(native_json(json!({"state": "failed", "error": "error: linking failed"}))).into_response()
        }
        (Method::POST, "/api/web-native/cli") => {
            (StatusCode::CONFLICT, Json(json!({"error": "needs_server", "code": "needs_server"}))).into_response()
        }
        (Method::POST, "/api/web-native/old") => {
            (StatusCode::CONFLICT, Json(json!({"error": "cargo 1.80", "code": "old_rust"}))).into_response()
        }
        _ => StatusCode::IM_A_TEAPOT.into_response(),
    }
}

fn native_json(build: serde_json::Value) -> serde_json::Value {
    json!({
        "contents": {"title": "T", "text": "", "chars": 0, "images": 0},
        "report": {"verdict": "full", "items": []}, "reason": null, "build": build
    })
}

async fn mock() -> (Api, Log) {
    let log: Log = Arc::default();
    let app = Router::new()
        .route("/api/web", any(record))
        .route("/api/web/{*rest}", any(record))
        .route("/api/web-snapshots/{id}", any(record))
        .route("/api/web-native/{*rest}", any(record))
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Api::with_token(&url, Some("tok".into())).unwrap(), log)
}

fn last(log: &Log) -> Seen {
    log.lock().unwrap().last().cloned().expect("a request reached the mock")
}

#[tokio::test]
async fn fr_s21_web_screens_lists_and_gets_one() {
    let (api, log) = mock().await;
    let list = api.web_screens().await.unwrap();
    assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["w1", "w2"]);
    assert_eq!(last(&log).method, Method::GET);
    assert_eq!(last(&log).uri, "/api/web");
    assert_eq!(last(&log).auth.as_deref(), Some("Bearer tok"));

    let one = api.web_screen("w1").await.unwrap();
    assert_eq!(one.source, WebSource::Cli { cli: "jupyter".into() });
    assert_eq!(last(&log).uri, "/api/web/w1");

    let err = api.web_screen("gone").await.unwrap_err();
    assert_eq!(err.status(), Some(404));
}

#[tokio::test]
async fn fr_s20_delete_web_screen() {
    let (api, log) = mock().await;
    api.delete_web_screen("w1").await.unwrap();
    let seen = last(&log);
    assert_eq!((seen.method, seen.uri.as_str()), (Method::DELETE, "/api/web/w1"));
}

#[tokio::test]
async fn fr_s21_web_request_answers_status_type_and_bytes() {
    let (api, log) = mock().await;
    let r = api.web_request("w1", WebRequest::get("assets/app%20main.js")).await.unwrap();
    assert_eq!((r.status, r.header(header::CONTENT_TYPE), &r.body[..]), (StatusCode::OK, Some("text/javascript"), &b"console.log(1)"[..]));
    let seen = last(&log);
    assert_eq!((seen.method, seen.uri.as_str()), (Method::GET, "/api/web/w1/assets/app%20main.js"));
    assert_eq!(seen.auth.as_deref(), Some("Bearer tok"), "the client's credential goes on the fetch");

    // The page's own 404 is the page's answer, not a failed call.
    let r = api.web_request("w1", WebRequest::get("/missing.png")).await.unwrap();
    assert_eq!((r.status, r.header(header::CONTENT_TYPE), &r.body[..]), (StatusCode::NOT_FOUND, Some("text/html"), &b"<h1>404</h1>"[..]));
    assert_eq!(last(&log).uri, "/api/web/w1/missing.png");

    // A query string reaches the server as it is.
    let _ = api.web_request("w1", WebRequest::get("assets/app%20main.js?v=3")).await.unwrap();
    assert_eq!(last(&log).uri, "/api/web/w1/assets/app%20main.js?v=3");
}

/// SPEC FR-L41.4 (2): the method, the body and the page's own headers go through; the page's
/// credential does not replace the client's.
#[tokio::test]
async fn fr_l41_4_web_request_carries_method_and_body() {
    let (api, log) = mock().await;
    let request = WebRequest {
        method: Method::POST,
        path: "api/save".into(),
        headers: vec![("Content-Type".into(), "application/json".into()), ("Authorization".into(), "Bearer page".into())],
        body: Bytes::from_static(b"{\"a\":1}"),
    };
    let r = api.web_request("w1", request).await.unwrap();
    assert_eq!(r.status, StatusCode::IM_A_TEAPOT);
    let seen = last(&log);
    assert_eq!((seen.method, seen.uri.as_str(), seen.body.as_str()), (Method::POST, "/api/web/w1/api/save", "{\"a\":1}"));
    assert_eq!(seen.auth.as_deref(), Some("Bearer tok"));
}

/// SPEC FR-L41.4 (2): a redirect the page's server answers is not followed, so its target is
/// never asked with the client's credential.
#[tokio::test]
async fn fr_l41_4_web_request_follows_no_redirect() {
    let (api, log) = mock().await;
    let r = api.web_request("w1", WebRequest::get("away")).await.unwrap();
    assert_eq!((r.status, r.header(header::LOCATION)), (StatusCode::FOUND, Some("/api/web")));
    assert_eq!(log.lock().unwrap().iter().map(|s| s.uri.clone()).collect::<Vec<_>>(), ["/api/web/w1/away"]);
}

#[tokio::test]
async fn fr_s21_web_request_never_climbs_out_of_its_screen() {
    let (api, log) = mock().await;
    let before = log.lock().unwrap().len();
    for path in ["../w2/index.html", "a/../../sessions", "./x", "a/./b", "..", "%2e%2e/w2/", "..\\w2"] {
        assert!(api.web_request("w1", WebRequest::get(path)).await.is_err(), "{path} is refused");
    }
    assert_eq!(log.lock().unwrap().len(), before, "a refused path sends nothing");
}

#[tokio::test]
async fn fr_s21_web_snapshot_bytes_and_needs_server() {
    let (api, log) = mock().await;
    let tar = api.web_snapshot("w1").await.unwrap();
    assert_eq!(&tar[..], b"tar bytes");
    assert_eq!(last(&log).uri, "/api/web-snapshots/w1");

    let err = api.web_snapshot("w2").await.unwrap_err();
    assert!(matches!(err, WebSnapshotError::NeedsServer), "{err:?}");
}

// ---- the native app (FR-L41.5) --------------------------------------------------------------

/// The server's own test writes the same file.
#[test]
fn fr_l41_5_the_servers_answer_decodes() {
    let s: NativeStatus = serde_json::from_str(include_str!("../../ember-server/vectors/web_native/answer.json")).unwrap();
    assert_eq!((s.contents.text.as_str(), s.contents.chars, s.contents.images), ("Seoul 42\nBusan 17", 17, 1));
    assert_eq!(s.report.verdict, NativeVerdict::Partial);
    assert_eq!(s.report.items[1].kind, LostKind::ScriptLost);
    assert_eq!((s.report.items[1].count, s.report.items[1].first.len()), (2, 2));
    assert_eq!(s.reason.unwrap().code, "no_rust");
    assert_eq!(s.build, NativeBuild::Failed { error: "error: linking failed".into() });
}

#[tokio::test]
async fn fr_l41_5_the_client_waits_for_the_build_and_takes_the_program() {
    let (api, log) = mock().await;
    let now = std::time::Duration::from_millis(1);
    let program = native_app::program(&api, "w1", None, now).await.unwrap();
    assert_eq!(&program[..], b"program");
    let seen = log.lock().unwrap().clone();
    let device: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(device, json!({"os": std::env::consts::OS, "arch": std::env::consts::ARCH, "page": null}));
    let query = format!("?os={}&arch={}", std::env::consts::OS, std::env::consts::ARCH);
    assert_eq!(seen[1].uri, format!("/api/web-native/w1{query}"));
    assert_eq!(seen.last().unwrap().uri, format!("/api/web-native/w1/app{query}"));

    let failed = native_app::program(&api, "bad", None, now).await.unwrap_err();
    assert!(matches!(&failed, AppError::Native(t) if t.contains("error: linking failed")), "{failed:?}");
    let cli = native_app::program(&api, "cli", None, now).await.unwrap_err();
    assert_eq!(error_text(&cli), NATIVE_NEEDS_SERVER);
    let old = native_app::program(&api, "old", None, now).await.unwrap_err();
    assert!(error_text(&old).contains("rustup update"), "{old:?}");
}

/// FR-L41.1 (4): the captured page goes to the server first, and every later call names it.
#[tokio::test]
async fn fr_l41_1_the_captured_page_is_named_in_every_call() {
    let (api, log) = mock().await;
    let page = CapturedPage { base: "a.html".into(), html: "<p>서울".into() };
    let (_, name) = native_app::check_captured(&api, "w1", &page).await.unwrap();
    assert_eq!(name, "p1");
    native_app::program(&api, "w1", Some(&name), std::time::Duration::from_millis(1)).await.unwrap();
    let seen = log.lock().unwrap().clone();
    assert_eq!((&seen[0].method, seen[0].uri.as_str()), (&Method::POST, "/api/web-native/w1/page"));
    let body: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(body, json!({"base": "a.html", "html": "<p>서울"}));
    for call in &seen[1..] {
        assert!(call.uri.ends_with("&page=p1") || call.body.contains("\"page\":\"p1\""), "{call:?}");
    }
}
