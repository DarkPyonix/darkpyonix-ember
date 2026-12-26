//! SPEC FR-L38 (#1181) follow-ups: the Tools screen's 연동 추가, MCP 서버 추가 and an integration
//! card's numbers, through the client's `Api` against a mock of the server's routes as built
//! (`POST /api/tools/integrations`, `POST /api/mcp`, `GET /api/tools/integrations/{id}/metrics`).
//! The mock records each request's method, path and body and answers as the server does.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use axum::response::IntoResponse;
use ember_client::core::api::{Api, ApiError, RegisterIntegration, RegisterMcp};
use serde_json::{json, Value};

type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

async fn server() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
        let log = log.clone();
        async move {
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            log.lock().unwrap().push((method.to_string(), uri.path().to_string(), body.clone()));
            match (method.as_str(), uri.path()) {
                ("POST", "/api/tools/integrations") if body["connection"] == "taken" => (
                    StatusCode::CONFLICT,
                    axum::Json(json!({ "error": "Integration ID or connection already registered", "code": "conflict" })),
                )
                    .into_response(),
                ("POST", "/api/tools/integrations") => (
                    StatusCode::CREATED,
                    axum::Json(json!({
                        "id": body["id"], "name": body["name"], "provider": body["provider"],
                        "status_path": format!("/api/tools/integrations/{}/metrics", body["id"].as_str().unwrap()),
                    })),
                )
                    .into_response(),
                ("POST", "/api/mcp") => (
                    StatusCode::CREATED,
                    axum::Json(json!({
                        "id": "m1", "name": body["name"], "command": body["command"], "transport": body["transport"],
                        "args": body["args"], "env_keys": [], "enabled": true, "scope": "all",
                    })),
                )
                    .into_response(),
                ("GET", "/api/tools/integrations/team-cal/metrics") => axum::Json(json!({
                    "provider": "calendar", "state": "connected", "checked_at": 1_764_800_000_000_i64,
                    "account": "team@example.com", "time_zone": "Asia/Seoul", "day": "2026-12-04",
                    "meeting_count": 3, "focus_minutes": 150,
                    "timeline": [{ "start": "2026-12-04T10:00:00+09:00", "end": "2026-12-04T11:00:00+09:00", "kind": "meeting", "title": "standup" }],
                }))
                .into_response(),
                ("GET", "/api/tools/integrations/ops-slack/metrics") => axum::Json(json!({
                    "provider": "slack", "state": "reauth_required", "checked_at": 1_764_800_000_000_i64,
                    "channels": ["#ops", "#ci"], "notifications_delivered": 41, "approvals_completed": 0,
                }))
                .into_response(),
                ("GET", "/api/tools/integrations/mail/metrics") => axum::Json(json!({
                    "provider": "gmail", "state": "connected", "checked_at": 1_764_800_000_000_i64,
                    "account": "me@example.com",
                    "summary": {
                        "weekday": "mon", "hour": 9, "time_zone": "Asia/Seoul", "next_at": 1_798_416_000_000_i64,
                        "last_sent_at": null, "last_failure": { "at": 1_797_811_200_000_i64, "code": "reauth_required" },
                    },
                }))
                .into_response(),
                ("GET", "/api/sessions/s%201/outputs") => axum::Json(json!({
                    "session_id": "s 1", "source": "relay",
                    "outputs": [{ "number": 7, "title": "Add a card", "url": "https://github.com/o/r/pull/7", "state": null, "head": null, "created_at": 5 }],
                }))
                .into_response(),
                _ => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": "Integration not found", "code": "not_found" }))).into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn fr_l38_register_integration_posts_the_registration_and_reads_the_row() {
    let (url, seen) = server().await;
    let api = Api::with_token(&url, Some("t".into())).unwrap();
    let body = RegisterIntegration { id: "team-cal".into(), name: "팀 캘린더".into(), provider: "calendar".into(), connection: "team".into() };
    let row = api.register_integration(&body).await.unwrap();
    assert_eq!(row.id, "team-cal");
    assert_eq!(row.status_path.as_deref(), Some("/api/tools/integrations/team-cal/metrics"));
    let last = seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!((last.0.as_str(), last.1.as_str()), ("POST", "/api/tools/integrations"));
    assert_eq!(last.2, json!({ "id": "team-cal", "name": "팀 캘린더", "provider": "calendar", "connection": "team" }));

    // A taken connection is the server's 409, passed on.
    let taken = RegisterIntegration { connection: "taken".into(), ..body };
    match api.register_integration(&taken).await {
        Err(ApiError::Status { status: 409, .. }) => {}
        other => panic!("a taken connection is a 409: {other:?}"),
    }
}

#[tokio::test]
async fn fr_l38_register_mcp_posts_a_stdio_or_http_server() {
    let (url, seen) = server().await;
    let api = Api::with_token(&url, Some("t".into())).unwrap();
    let stdio = RegisterMcp::stdio("Playwright", "npx", vec!["@playwright/mcp".into()]);
    api.register_mcp(&stdio).await.unwrap();
    let http = RegisterMcp::http("Docs", "https://mcp.example.com/mcp");
    api.register_mcp(&http).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!((seen[0].0.as_str(), seen[0].1.as_str()), ("POST", "/api/mcp"));
    assert_eq!(seen[0].2, json!({ "name": "Playwright", "transport": "stdio", "command": "npx", "args": ["@playwright/mcp"] }));
    assert_eq!(seen[1].2, json!({ "name": "Docs", "transport": "http", "url": "https://mcp.example.com/mcp" }));
}

#[tokio::test]
async fn fr_l38_integration_metrics_reads_the_cards_numbers() {
    let (url, seen) = server().await;
    let api = Api::with_token(&url, Some("t".into())).unwrap();
    let cal = api.integration_metrics("team-cal").await.unwrap();
    assert_eq!((cal.provider.as_str(), cal.state.as_str()), ("calendar", "connected"));
    assert_eq!(cal.account.as_deref(), Some("team@example.com"));
    assert_eq!((cal.meeting_count, cal.focus_minutes), (Some(3), Some(150)));
    assert_eq!(cal.timeline.len(), 1);
    assert_eq!(cal.timeline[0].kind, "meeting");
    let slack = api.integration_metrics("ops-slack").await.unwrap();
    assert_eq!(slack.state, "reauth_required");
    assert_eq!(slack.channels, vec!["#ops".to_string(), "#ci".to_string()]);
    assert!(slack.timeline.is_empty() && slack.meeting_count.is_none());
    assert_eq!((slack.notifications_delivered, slack.approvals_completed), (Some(41), Some(0)));
    assert!(cal.summary.is_none() && cal.notifications_delivered.is_none() && cal.approvals_completed.is_none());
    let summary = api.integration_metrics("mail").await.unwrap().summary.unwrap();
    assert_eq!((summary.weekday.as_str(), summary.hour, summary.time_zone.as_str()), ("mon", 9, "Asia/Seoul"));
    assert_eq!((summary.next_at, summary.last_sent_at), (Some(1_798_416_000_000), None));
    assert_eq!(summary.last_failure.unwrap().code, "reauth_required");
    assert_eq!(seen.lock().unwrap()[0].1, "/api/tools/integrations/team-cal/metrics");
    match api.integration_metrics("gone").await {
        Err(ApiError::Status { status: 404, .. }) => {}
        other => panic!("an unknown integration is a 404: {other:?}"),
    }
}

#[tokio::test]
async fn fr_l18_13_session_outputs_reads_the_pull_requests() {
    let (url, _) = server().await;
    let api = Api::with_token(&url, Some("t".into())).unwrap();
    let got = api.session_outputs("s 1").await.unwrap();
    assert_eq!((got.session_id.as_str(), got.source.as_str(), got.outputs.len()), ("s 1", "relay", 1));
    let pr = &got.outputs[0];
    assert_eq!((pr.number, pr.title.as_str(), pr.url.as_str()), (7, "Add a card", "https://github.com/o/r/pull/7"));
    assert_eq!((pr.state.as_deref(), pr.created_at), (None, 5));
}
