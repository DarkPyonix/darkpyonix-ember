use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::{
    api::{integration_cards::Provisioning, integrations::GithubStatus, tools},
    auth::{self, ServerAuth},
    mcp::McpRegistry,
    owner::{Claimant, Owner, Presence, OWNER_HEADER},
    store::Store,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const REGISTER: &str = "/api/tools/integrations";
const METRICS: &str = "/api/tools/integrations/work-calendar/metrics";
const TOKEN: &str = "server-test-token";
const CREDENTIAL: &str = "provider-test-credential";
const PROVISIONED: &str = r#"{
    "office-private": {
        "provider": "calendar",
        "refresh": {"client_id": "client", "client_secret": "provider-test-credential", "refresh_token": "provider-test-credential"},
        "calendar_id": "primary", "time_zone": "Asia/Seoul"
    }
}"#;

fn router(db: &std::path::Path, provisioned: &str) -> (Router, String) {
    router_with_github(db, provisioned, GithubStatus::default())
}

fn router_with_github(db: &std::path::Path, provisioned: &str, github: GithubStatus) -> (Router, String) {
    let store = Arc::new(Store::open(db).unwrap());
    let mcp = McpRegistry::open(store.clone(), db.parent().unwrap()).unwrap();
    let owner = Owner::new(Presence::Enforce);
    let key = owner.grant(
        owner.next_claim(),
        Claimant {
            pid: 1,
            exe: "ember".into(),
            name: "Owner".into(),
        },
    );
    let auth = ServerAuth::new(TOKEN.into(), "127.0.0.1:0".parse().unwrap(), []);
    let config = Provisioning::from_json(provisioned).unwrap();
    (
        auth::protect_with_owner(
            tools::router_with_integrations(store, mcp, config, github),
            auth,
            owner,
        ),
        key,
    )
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    authenticated: bool,
    owner: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1")
        .header("content-type", "application/json");
    if authenticated {
        builder = builder.header("authorization", format!("Bearer {TOKEN}"));
    }
    if let Some(owner) = owner {
        builder = builder.header(OWNER_HEADER, owner);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let data = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&data)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&data).into_owned()));
    assert!(!body.to_string().contains(CREDENTIAL));
    (status, body)
}

fn calendar() -> Value {
    json!({"id": "work-calendar", "name": "Work calendar", "provider": "calendar",
           "connection": "office-private"})
}

#[tokio::test]
async fn fr_s14_owner_registers_only_provisioned_connections_without_exporting_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let (app, owner) = router(&db, PROVISIONED);

    for (token, key, status) in [
        (false, Some(owner.as_str()), StatusCode::UNAUTHORIZED),
        (true, None, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            request(&app, Method::POST, REGISTER, token, key, calendar())
                .await
                .0,
            status
        );
    }
    for (field, value, status) in [
        ("id", "../calendar", StatusCode::BAD_REQUEST),
        ("connection", "missing", StatusCode::BAD_REQUEST),
        ("provider", "slack", StatusCode::BAD_REQUEST),
        ("id", "github", StatusCode::CONFLICT),
        ("token", CREDENTIAL, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let mut body = calendar();
        body[field] = json!(value);
        assert_eq!(
            request(&app, Method::POST, REGISTER, true, Some(&owner), body)
                .await
                .0,
            status
        );
    }

    let (status, entry) =
        request(&app, Method::POST, REGISTER, true, Some(&owner), calendar()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        entry,
        json!({
            "id": "work-calendar", "name": "Work calendar", "provider": "calendar", "status_path": METRICS
        })
    );

    let mut duplicate = calendar();
    duplicate["id"] = json!("other-calendar");
    for body in [calendar(), duplicate] {
        assert_eq!(
            request(&app, Method::POST, REGISTER, true, Some(&owner), body)
                .await
                .0,
            StatusCode::CONFLICT
        );
    }

    let (status, _) = request(
        &app,
        Method::PUT,
        "/api/tools/integrations/work-calendar/access",
        true,
        Some(&owner),
        json!({"scope": "project", "id": "alpha", "mode": "deny"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    drop(app);

    let (app, _) = router(&db, "{}");
    let (status, catalogue) =
        request(&app, Method::GET, "/api/tools", true, None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let integrations = catalogue["integrations"].as_array().unwrap();
    assert_eq!(integrations.len(), 2);
    assert_eq!(integrations[0]["status_path"], "/api/integrations/github");
    assert_eq!(integrations[1]["id"], "work-calendar");
    assert_eq!(integrations[1]["provider"], "calendar");
    assert_eq!(integrations[1]["access"]["projects"]["alpha"], "deny");
    assert!(!catalogue.to_string().contains("office-private"));

    assert_eq!(
        request(&app, Method::GET, METRICS, false, None, Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, data) = request(&app, Method::GET, METRICS, true, None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data["provider"], "calendar");
    assert_eq!(data["state"], "disconnected");
    assert!(data["checked_at"].is_i64());
    assert!(data.get("meeting_count").is_none());
    assert!(data.get("timeline").is_none());
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/api/tools/integrations/missing/metrics",
            true,
            None,
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

/// The catalogue gives each registered integration a card state from its server-held connection,
/// the same check the metrics endpoint and an agent call make first (FR-S14c): a provisioned
/// connection is `on`, a connection that is gone is `off`. No provider is called for it.
#[tokio::test]
async fn fr_s14c_catalogue_states_registered_integrations_from_their_connection() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let provisioned = r#"{
        "office-private": {
            "provider": "calendar",
        "refresh": {"client_id": "client", "client_secret": "provider-test-credential", "refresh_token": "provider-test-credential"},
            "calendar_id": "primary", "time_zone": "Asia/Seoul"
        },
        "team-chat": {"provider": "slack", "token": "provider-test-credential", "channels": []}
    }"#;
    let (app, owner) = router(&db, provisioned);
    let slack = json!({"id": "team-slack", "name": "Team Slack", "provider": "slack",
                       "connection": "team-chat"});
    for body in [calendar(), slack] {
        let (status, _) = request(&app, Method::POST, REGISTER, true, Some(&owner), body).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    drop(app);

    // The calendar's connection stays; the Slack one is gone from the provisioning file.
    let only_calendar = r#"{
        "office-private": {
            "provider": "calendar",
        "refresh": {"client_id": "client", "client_secret": "provider-test-credential", "refresh_token": "provider-test-credential"},
            "calendar_id": "primary", "time_zone": "Asia/Seoul"
        }
    }"#;
    let (app, _) = router(&db, only_calendar);
    let (status, catalogue) =
        request(&app, Method::GET, "/api/tools", true, None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let integrations = catalogue["integrations"].as_array().unwrap();
    let state = |id: &str| {
        integrations
            .iter()
            .find(|row| row["id"] == id)
            .map(|row| row.get("state").cloned())
            .unwrap()
    };
    assert_eq!(state("work-calendar"), Some(json!("on")));
    assert_eq!(state("team-slack"), Some(json!("off")));
    // The built-in GitHub card keeps reading its state from its own status path.
    assert_eq!(state("github"), None);
}

/// The built-in GitHub entry's catalogue state is the state of the last `GET
/// /api/integrations/github` answer, the one its card shows; nothing cached yet leaves it out.
/// The catalogue never asks GitHub or a node for it (FR-S14c).
#[tokio::test]
async fn fr_s14c_catalogue_states_github_from_its_cached_status() {
    let dir = tempfile::tempdir().unwrap();
    let github = GithubStatus::default();
    let (app, _) = router_with_github(&dir.path().join("ember.db"), "{}", github.clone());
    let github_state = |c: &Value| {
        assert_eq!(c["integrations"][0]["id"], "github");
        c["integrations"][0].get("state").cloned()
    };
    let (status, catalogue) =
        request(&app, Method::GET, "/api/tools", true, None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(github_state(&catalogue), None, "nothing cached yet");
    for state in ["on", "warn", "off"] {
        github.put(json!({"state": state, "account": "octo"}), std::time::Duration::from_secs(90));
        let (_, catalogue) =
            request(&app, Method::GET, "/api/tools", true, None, Value::Null).await;
        assert_eq!(github_state(&catalogue), Some(json!(state)));
    }
    // An answer past its lifetime still states the entry: the card shows it until it reloads.
    github.put(json!({"state": "on"}), std::time::Duration::ZERO);
    let (_, catalogue) = request(&app, Method::GET, "/api/tools", true, None, Value::Null).await;
    assert_eq!(github_state(&catalogue), Some(json!("on")));
}
