use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::{
    api::{integration_cards::Provisioning, tools},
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
        "provider": "calendar", "token": "provider-test-credential",
        "calendar_id": "primary", "time_zone": "Asia/Seoul"
    }
}"#;

fn router(db: &std::path::Path, provisioned: &str) -> (Router, String) {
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
            tools::router_with_integrations(store, mcp, Arc::new(config)),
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
