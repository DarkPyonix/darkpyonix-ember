//! FR-D5: the CLI endpoint, run against a fake server on a loopback port.

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use ember_client::cli::{self, Context};

/// A server whose `/api/sessions` accepts only `Bearer good` (an empty list) and answers 401 otherwise.
async fn server() -> String {
    let sessions = |headers: HeaderMap| async move {
        let ok = headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer good");
        if ok {
            axum::Json(serde_json::json!([])).into_response()
        } else {
            (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({"error": "bad token", "code": "unauthorized"})))
                .into_response()
        }
    };
    let app = axum::Router::new()
        .route("/api/health", get(|| async { axum::Json(serde_json::json!({"ok": true})) }))
        .route("/api/sessions", get(sessions));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn a(s: &[&str]) -> Vec<String> {
    s.iter().map(|s| s.to_string()).collect()
}

fn ctx(url: &str, token: Option<&str>) -> Context {
    Context { server_url: url.to_string(), token: token.map(str::to_string) }
}

#[tokio::test]
async fn fr_d5_1_help_and_version_need_no_server() {
    let c = ctx("http://127.0.0.1:1", None);
    let help = cli::run(&a(&["--help"]), &c).await;
    assert_eq!((help.code, help.stderr.as_str()), (0, ""));
    assert!(help.stdout.contains("USAGE") && help.stdout.contains("status") && help.stdout.contains("--json"));
    let ver = cli::run(&a(&["--version"]), &c).await;
    assert_eq!(ver.code, 0);
    assert_eq!(ver.stdout, format!("ember {}\n", env!("CARGO_PKG_VERSION")));
}

#[tokio::test]
async fn fr_d5_2_status_reads_the_server_with_the_token() {
    let url = server().await;
    let out = cli::run(&a(&["status"]), &ctx(&url, Some("good"))).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("reachable: yes") && out.stdout.contains("authenticated: yes") && out.stdout.contains("sessions: 0"));
    assert_eq!(out.stderr, "");
}

#[tokio::test]
async fn fr_d5_3_status_json_is_one_object() {
    let url = server().await;
    let out = cli::run(&a(&["status", "--json"]), &ctx(&url, Some("good"))).await;
    assert_eq!(out.code, 0);
    let v: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(v["reachable"], true);
    assert_eq!(v["authenticated"], true);
    assert_eq!(v["sessions"], 0);
    assert_eq!(v["server"], url.as_str());
}

#[tokio::test]
async fn fr_d5_4_exit_codes() {
    let url = server().await;
    // Token refused.
    let out = cli::run(&a(&["status"]), &ctx(&url, Some("wrong"))).await;
    assert_eq!(out.code, cli::EXIT_AUTH, "{out:?}");
    assert!(out.stdout.contains("authenticated: no"));
    // Unreachable: bind a port and drop it.
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let out = cli::run(&a(&["status", "--json"]), &ctx(&dead, None)).await;
    assert_eq!(out.code, cli::EXIT_FAILED);
    let v: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(v["reachable"], false);
    // Wrong arguments.
    let out = cli::run(&a(&["frobnicate"]), &ctx(&url, None)).await;
    assert_eq!(out.code, cli::EXIT_USAGE);
    assert!(out.stderr.contains("unknown command"));
}

#[tokio::test]
async fn fr_d5_5_server_flag_overrides_the_context() {
    let url = server().await;
    let out = cli::run(&a(&["status", "--server", &url]), &ctx("http://127.0.0.1:1", Some("good"))).await;
    assert_eq!(out.code, 0, "{out:?}");
}
