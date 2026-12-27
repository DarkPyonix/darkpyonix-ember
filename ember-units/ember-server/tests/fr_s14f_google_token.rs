//! FR-S14f (#1271): a Google connection holds a refresh token, and the server renews the access
//! token itself.
//!
//! A fake Google answers the token endpoint, the Calendar API and the Gmail API. Nothing here talks
//! to Google, and no real account has been tried.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ember_server::api::integration_cards::Provisioning;
use ember_server::mcp::McpRegistry;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const REFRESH_TOKEN: &str = "refresh-token-of-the-test";
const CLIENT_SECRET: &str = "client-secret-of-the-test";

/// What the fake token endpoint answers next, and what it and the two APIs were asked.
#[derive(Default)]
struct Google {
    /// Seconds each access token lasts.
    lasts: u64,
    refusal: Option<(u16, &'static str)>,
    /// Access tokens the APIs answer 401 to.
    revoked: Vec<String>,
    grants: Vec<String>,
    /// The authorization of each API call.
    calls: Vec<String>,
}

type Shared = Arc<Mutex<Google>>;

async fn token(State(g): State<Shared>, body: String) -> Response {
    let mut g = g.lock().unwrap();
    g.grants.push(body);
    if let Some((status, error)) = g.refusal {
        return (StatusCode::from_u16(status).unwrap(), Json(json!({"error": error}))).into_response();
    }
    let n = g.grants.len();
    Json(json!({"access_token": format!("access-{n}"), "expires_in": g.lasts, "token_type": "Bearer"})).into_response()
}

async fn api(g: &Shared, headers: &HeaderMap, answer: Value) -> Response {
    let mut g = g.lock().unwrap();
    let auth = headers["authorization"].to_str().unwrap().to_owned();
    let revoked = g.revoked.iter().any(|t| auth == format!("Bearer {t}"));
    g.calls.push(auth);
    if revoked {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"code": 401}}))).into_response();
    }
    Json(answer).into_response()
}

async fn events(State(g): State<Shared>, headers: HeaderMap) -> Response {
    api(&g, &headers, json!({"summary": "Team", "items": []})).await
}

async fn profile(State(g): State<Shared>, headers: HeaderMap) -> Response {
    api(&g, &headers, json!({"emailAddress": "team@example.test"})).await
}

struct World {
    google: Shared,
    app: Router,
    _dir: tempfile::TempDir,
}

async fn world(google: Google) -> World {
    let google = Arc::new(Mutex::new(google));
    let fake = Router::new()
        .route("/token", post(token))
        .route("/calendar/v3/calendars/{id}/events", get(events))
        .route("/gmail/v1/users/me/profile", get(profile))
        .with_state(google.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

    let refresh = json!({"client_id": "client", "client_secret": CLIENT_SECRET, "refresh_token": REFRESH_TOKEN});
    let provisioned = json!({
        "cal": {"provider": "calendar", "refresh": refresh, "calendar_id": "primary", "time_zone": "Asia/Seoul"},
        "mail": {"provider": "gmail", "refresh": refresh},
    });
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let provisioning = Provisioning::from_json(&provisioned.to_string()).unwrap().with_google_api(&base);
    let app = ember_server::api::tools::router_with_integrations(store, mcp, provisioning, Default::default())
        .layer(axum::Extension(ember_server::owner::OwnerCaller { name: "owner".into() }));
    let w = World { google, app, _dir: dir };
    for (id, provider) in [("cal", "calendar"), ("mail", "gmail")] {
        let body = json!({"id": id, "name": id, "provider": provider, "connection": id});
        let (status, answer) = w.request("POST", "/api/tools/integrations", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
    }
    w
}

impl World {
    async fn request(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let response = self.app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        for secret in [REFRESH_TOKEN, CLIENT_SECRET, "access-"] {
            assert!(!text.contains(secret), "a credential is never in an answer: {text}");
        }
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn state(&self, id: &str) -> Value {
        let (status, card) = self.request("GET", &format!("/api/tools/integrations/{id}/metrics"), None).await;
        assert_eq!(status, StatusCode::OK, "{card}");
        card["state"].clone()
    }

    fn grants(&self) -> usize {
        self.google.lock().unwrap().grants.len()
    }

    fn calls(&self) -> Vec<String> {
        self.google.lock().unwrap().calls.clone()
    }
}

#[tokio::test]
async fn fr_s14f_an_access_token_is_asked_for_once_while_it_lasts() {
    let w = world(Google { lasts: 3599, ..Default::default() }).await;
    assert_eq!(w.state("cal").await, "connected");
    assert_eq!(w.state("cal").await, "connected");
    assert_eq!(w.grants(), 1);
    assert_eq!(w.calls(), ["Bearer access-1", "Bearer access-1"]);
    let form = w.google.lock().unwrap().grants[0].clone();
    let fields: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(form.as_bytes()).into_owned().collect();
    assert_eq!(fields["grant_type"], "refresh_token");
    assert_eq!(fields["client_id"], "client");
    assert_eq!(fields["client_secret"], CLIENT_SECRET);
    assert_eq!(fields["refresh_token"], REFRESH_TOKEN);
}

#[tokio::test]
async fn fr_s14f_an_ended_access_token_is_renewed() {
    // A token that lasts a minute is already due: it is renewed a minute early.
    let w = world(Google { lasts: 60, ..Default::default() }).await;
    for id in ["cal", "mail"] {
        w.google.lock().unwrap().calls.clear();
        let before = w.grants();
        assert_eq!(w.state(id).await, "connected");
        assert_eq!(w.state(id).await, "connected");
        assert_eq!(w.grants(), before + 2);
        assert_eq!(w.calls(), [format!("Bearer access-{}", before + 1), format!("Bearer access-{}", before + 2)]);
    }
}

#[tokio::test]
async fn fr_s14f_a_token_google_ends_early_is_renewed_and_the_call_sent_again() {
    let w = world(Google { lasts: 3599, revoked: vec!["access-1".into()], ..Default::default() }).await;
    assert_eq!(w.state("mail").await, "connected");
    assert_eq!(w.calls(), ["Bearer access-1", "Bearer access-2"]);

    // Google refuses the new one too: the owner is asked, and the call is not sent a third time.
    let w = world(Google { lasts: 3599, revoked: vec!["access-1".into(), "access-2".into()], ..Default::default() }).await;
    assert_eq!(w.state("mail").await, "reauth_required");
    assert_eq!(w.calls().len(), 2);
}

#[tokio::test]
async fn fr_s14f_a_refused_renewal_asks_the_owner_to_connect_again() {
    for (refusal, state) in [
        ((400, "invalid_grant"), "reauth_required"),
        ((401, "invalid_client"), "reauth_required"),
        ((400, "admin_policy_enforced"), "reauth_required"),
        ((503, "temporarily_unavailable"), "unavailable"),
    ] {
        let w = world(Google { lasts: 3599, refusal: Some(refusal), ..Default::default() }).await;
        assert_eq!(w.state("cal").await, state, "{refusal:?}");
        assert_eq!(w.state("mail").await, state, "{refusal:?}");
        assert!(w.calls().is_empty(), "no call goes out without a token");
    }
}

#[test]
fn fr_s14f_a_bare_google_token_is_refused_with_where_to_read() {
    for google in [
        json!({"provider": "gmail", "token": "an-access-token"}),
        json!({"provider": "calendar", "token": "an-access-token", "calendar_id": "primary", "time_zone": "UTC"}),
    ] {
        let error = Provisioning::from_json(&json!({"google": google}).to_string()).err().expect("refused").to_string();
        assert!(error.contains("docs/tools-integrations.md"), "{error}");
        assert!(!error.contains("an-access-token"), "{error}");
    }
}
