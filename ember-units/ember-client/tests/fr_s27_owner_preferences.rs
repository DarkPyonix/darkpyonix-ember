//! FR-S27: the owner preferences on the wire. A mock server records what the client sends
//! (method, path, owner key, body) and answers the server's GET body; the client reads it and
//! sends the owner key on both routes.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use ember_client::core::api::{Api, OwnerLanguage, OwnerPreferences, OwnerPreferencesPut};
use ember_client::core::owner::{self, OwnerKey};

type Seen = Arc<Mutex<Vec<(Method, String, Option<String>, String)>>>;

async fn server(status: StatusCode, body: &'static str) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, sent: Bytes| {
        let log = log.clone();
        async move {
            let key = headers.get(owner::OWNER_HEADER).and_then(|v| v.to_str().ok()).map(str::to_string);
            log.lock().unwrap().push((method, uri.path().to_string(), key, String::from_utf8_lossy(&sent).into_owned()));
            (status, [("content-type", "application/json")], body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn fr_s27_client_reads_and_sets_the_owner_preferences() {
    let (url, seen) = server(
        StatusCode::OK,
        r#"{"time_zone":null,"language":"ko","display_name":"Brew","effective_time_zone":"Asia/Seoul","server_time_zone":"Asia/Seoul"}"#,
    )
    .await;
    let api = Api::with_token(&url, Some("server-token".into())).unwrap();
    assert!(api.set_owner_key(Some(&OwnerKey::new("eok_prefs"))));

    let got = api.owner_preferences().await.unwrap();
    assert_eq!(
        got,
        OwnerPreferences {
            time_zone: None,
            language: OwnerLanguage::Ko,
            display_name: Some("Brew".into()),
            effective_time_zone: "Asia/Seoul".into(),
            server_time_zone: "Asia/Seoul".into(),
        }
    );
    api.put_owner_preferences(&OwnerPreferencesPut {
        time_zone: Some("Asia/Tokyo".into()),
        language: OwnerLanguage::En,
        display_name: Some("Brew".into()),
    })
    .await
    .unwrap();
    api.put_owner_preferences(&OwnerPreferencesPut { time_zone: None, language: OwnerLanguage::Ko, display_name: None })
        .await
        .unwrap();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    let key = Some("eok_prefs".to_string());
    for (_, path, k, _) in &seen {
        assert_eq!(path, "/api/owner/preferences");
        assert_eq!(k, &key, "an owner route carries the key");
    }
    assert_eq!(seen[0].0, Method::GET);
    assert_eq!((&seen[1].0, &seen[2].0), (&Method::PUT, &Method::PUT));
    let body = |i: usize| serde_json::from_str::<serde_json::Value>(&seen[i].3).unwrap();
    assert_eq!(body(1), serde_json::json!({"time_zone": "Asia/Tokyo", "language": "en", "display_name": "Brew"}));
    assert_eq!(body(2), serde_json::json!({"time_zone": null, "language": "ko", "display_name": null}));
}

#[tokio::test]
async fn fr_s27_client_reports_the_servers_refusal() {
    let (url, _) = server(StatusCode::BAD_REQUEST, r#"{"error":"time_zone \"Mars/Olympus\" is not an IANA time zone"}"#).await;
    let api = Api::with_token(&url, None).unwrap();
    let err = api
        .put_owner_preferences(&OwnerPreferencesPut {
            time_zone: Some("Mars/Olympus".into()),
            language: OwnerLanguage::Ko,
            display_name: None,
        })
        .await
        .unwrap_err();
    assert!(format!("{err}").contains("Mars/Olympus"), "{err}");
}

/// An answer without a field the server always sends does not decode.
#[tokio::test]
async fn fr_s27_client_requires_every_field() {
    let (url, _) = server(StatusCode::OK, r#"{"language":"ko","display_name":null,"effective_time_zone":"UTC","server_time_zone":"UTC"}"#).await;
    let api = Api::with_token(&url, None).unwrap();
    assert!(api.owner_preferences().await.is_err(), "no time_zone");
    let (url, _) = server(StatusCode::OK, r#"{"time_zone":null,"language":"ko","effective_time_zone":"UTC","server_time_zone":"UTC"}"#).await;
    let api = Api::with_token(&url, None).unwrap();
    assert!(api.owner_preferences().await.is_err(), "no display_name");
}
