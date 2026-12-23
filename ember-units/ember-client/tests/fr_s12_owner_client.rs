//! FR-S12: owner presence on the client (INTENT D37 "Owner presence", #784): the owner key is
//! sent on owner routes only, a 403 `owner_required` is reported once, and a claim over the
//! server's real claim door (`owner.sock` on unix, the named pipe on Windows) yields a key the
//! server accepts. The server is never linked (SPEC FR-D1): its names and routes come from
//! `ember-units/ember-server/vectors/owner/owner_vectors.json`, which the server's own test
//! `fr_s12_owner_vectors_match_the_server` checks, and the claim runs against the real binary.

#[path = "server_bin/mod.rs"]
mod server_bin;

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, Method, StatusCode, Uri};
use ember_client::core::api::Api;
use ember_client::core::owner::{self, OwnerKey};
use ember_client::core::wire::ApprovalDecision;

/// The server's owner vectors.
fn vectors() -> serde_json::Value {
    serde_json::from_str(include_str!("../../ember-server/vectors/owner/owner_vectors.json")).unwrap()
}

fn sample(template: &str) -> String {
    template.replace("{*", "").replace(['{', '}'], "")
}

/// The client's list is the server's: every `owner` row, and nothing else of the server's
/// routes, counts as an owner route here.
#[test]
fn fr_s12_client_owner_routes_match_the_server() {
    let v = vectors();
    let routes: Vec<(String, String, String)> = v["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let f = |k: &str| r[k].as_str().unwrap().to_string();
            (f("method"), f("template"), f("class"))
        })
        .collect();
    let server: Vec<(&str, &str)> =
        routes.iter().filter(|(_, _, c)| c == "owner").map(|(m, t, _)| (m.as_str(), t.as_str())).collect();
    assert_eq!(owner::OWNER_ROUTES, server.as_slice(), "ember-units/ember-client/src/core/owner.rs OWNER_ROUTES is out of date");
    for (m, template, class) in &routes {
        let method = Method::from_bytes(m.as_bytes()).unwrap();
        let path = sample(template);
        assert_eq!(owner::owner_route(&method, &path), class == "owner", "{m} {path}");
    }
    assert_eq!(owner::OWNER_HEADER, v["owner_header"]);
    assert_eq!(owner::SOCKET_FILE, v["socket_file"]);
    assert_eq!(owner::PIPE_PREFIX, v["pipe_prefix"]);
}

/// The client finds the server's Windows pipe by the same name the server creates. Run on every
/// platform: the name is only a hash.
#[test]
fn fr_s12_client_pipe_name_matches_the_server() {
    for p in vectors()["pipe_names"].as_array().unwrap() {
        let canonical = p["canonical"].as_str().unwrap();
        assert_eq!(owner::pipe_name_of(canonical), p["pipe"].as_str().unwrap(), "{canonical}");
    }
    // The server names the pipe of a folder after its canonical path.
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(owner::pipe_name(dir.path()), owner::pipe_name_of(&canonical.to_string_lossy()));
}

type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// A server that records each path with the owner header it carried and answers `status` with
/// `body`.
async fn recorder(status: StatusCode, body: &'static str) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let log = log.clone();
        async move {
            let key = headers.get(owner::OWNER_HEADER).and_then(|v| v.to_str().ok()).map(str::to_string);
            log.lock().unwrap().push((uri.path().to_string(), key));
            (status, [("content-type", "application/json")], body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn fr_s12_client_sends_the_key_on_owner_routes_only() {
    let (url, seen) = recorder(StatusCode::ACCEPTED, "[]").await;
    let api = Api::with_token(&url, Some("server-token".into())).unwrap();
    let clone = api.clone();

    // No key yet: no header anywhere.
    api.answer("s1", "a1", ApprovalDecision::Deny).await.unwrap();
    assert!(!api.has_owner_key());

    assert!(api.set_owner_key(Some(&OwnerKey::new("eok_abc"))));
    assert!(clone.has_owner_key(), "clones share the key");
    clone.answer("s1", "a1", ApprovalDecision::Deny).await.unwrap();
    api.set_approve_all("s1", true).await.unwrap();
    let _ = api.sessions(None).await;
    api.interrupt("s1").await.unwrap();

    assert!(api.set_owner_key(None));
    api.answer("s1", "a1", ApprovalDecision::Deny).await.unwrap();

    let seen = seen.lock().unwrap().clone();
    let key = Some("eok_abc".to_string());
    assert_eq!(
        seen,
        vec![
            ("/api/sessions/s1/approvals/a1".to_string(), None),
            ("/api/sessions/s1/approvals/a1".to_string(), key.clone()),
            ("/api/sessions/s1/approve-all".to_string(), key),
            ("/api/sessions".to_string(), None),
            ("/api/sessions/s1/interrupt".to_string(), None),
            ("/api/sessions/s1/approvals/a1".to_string(), None),
        ]
    );
    assert!(!format!("{api:?}").contains("eok_abc"), "the key is not in debug output");
}

#[tokio::test]
async fn fr_s12_owner_required_is_reported_and_not_retried() {
    let (url, seen) = recorder(StatusCode::FORBIDDEN, r#"{"code":"owner_required","error":"needs owner presence"}"#).await;
    let api = Api::with_token(&url, Some("server-token".into())).unwrap();
    let err = api.answer("s1", "a1", ApprovalDecision::AllowOnce).await.unwrap_err();
    assert!(err.is_owner_required(), "{err:?}");
    assert!(!err.is_scope_denied());
    assert_eq!(seen.lock().unwrap().len(), 1, "a refused owner call is sent once");

    let (url, _) = recorder(StatusCode::FORBIDDEN, r#"{"code":"scope_denied","error":"scope"}"#).await;
    let api = Api::with_token(&url, None).unwrap();
    let err = api.answer("s1", "a1", ApprovalDecision::AllowOnce).await.unwrap_err();
    assert!(err.is_scope_denied() && !err.is_owner_required(), "{err:?}");
}

/// The key goes only where the server token goes: a loopback or listed host.
#[test]
fn fr_s12_the_key_is_not_kept_for_a_remote_host() {
    let api = Api::with_token("http://192.0.2.1:8740", None).unwrap();
    assert!(!api.set_owner_key(Some(&OwnerKey::new("eok_abc"))));
    assert!(!api.has_owner_key());
    // A value that cannot be a header is refused too.
    let local = Api::with_token("http://127.0.0.1:1", None).unwrap();
    assert!(!local.set_owner_key(Some(&OwnerKey::new("eok_\n"))));
    assert!(!local.has_owner_key());
}

/// Against the real server binary and its real claim door (the socket on unix, the pipe on
/// Windows), owner presence enforced: no key, 403; claim, confirm with the console code, then the
/// same call reaches the handler; drop the link, 403 again.
#[cfg(any(unix, windows))]
#[tokio::test]
async fn fr_s12_client_claims_a_key_the_server_accepts() {
    use ember_client::core::owner::{OwnerLink, OwnerMessage};

    let opts = server_bin::Options {
        env: vec![("EMBER_OWNER_PRESENCE".into(), "enforce".into())],
        stdout: true,
        ..Default::default()
    };
    let Some(server) = server_bin::start(opts).await else { return };
    // The code the server prints on its console for the latest claim.
    let printed = |n: usize| {
        let lines = server.stdout.lock().unwrap();
        let codes: Vec<String> = lines
            .iter()
            .filter_map(|l| l.strip_prefix("ember owner code: "))
            .filter_map(|rest| rest.split_whitespace().next())
            .map(str::to_string)
            .collect();
        (codes.len() >= n).then(|| codes.last().cloned().unwrap())
    };

    let api = Api::with_token(&server.url, Some(server.token.clone())).unwrap();
    // The server token alone: refused, and reported as owner_required.
    let err = api.set_approve_all("nope", true).await.unwrap_err();
    assert!(err.is_owner_required(), "{err:?}");
    // A normal route works with the token alone.
    assert!(api.sessions(None).await.unwrap().is_empty());

    let endpoint = owner::OwnerEndpoint::for_dir(Some(&server.data_dir), None).unwrap();
    #[cfg(unix)]
    assert_eq!(endpoint, owner::OwnerEndpoint::Socket(server.data_dir.join(owner::SOCKET_FILE)));
    #[cfg(windows)]
    assert_eq!(endpoint, owner::OwnerEndpoint::Pipe(owner::pipe_name(&server.data_dir)));
    // The door is bound shortly after the listener: retry the connect for a while.
    let mut link = None;
    for _ in 0..200 {
        match OwnerLink::claim(&endpoint, "Ember").await {
            Ok(l) => {
                link = Some(l);
                break;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(25)).await,
        }
    }
    let mut link = link.expect("the server's owner door did not open");
    let Some(OwnerMessage::Confirm { holders: 0, .. }) = link.next().await.unwrap() else {
        panic!("the first claim must ask for the console code");
    };
    link.confirm("WRONG-CODE").await.unwrap();
    assert_eq!(link.next().await.unwrap(), Some(OwnerMessage::WrongCode { left: 2 }));
    let mut code = None;
    for _ in 0..200 {
        code = printed(1);
        if code.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let code = code.expect("the server printed no owner code");
    link.confirm(&code).await.unwrap();
    let Some(OwnerMessage::Granted { key, .. }) = link.next().await.unwrap() else {
        panic!("the right code must grant the key");
    };
    assert!(api.set_owner_key(Some(&key)));

    // The owner layer lets the call through: the handler answers that the session is unknown.
    let err = api.set_approve_all("nope", true).await.unwrap_err();
    assert!(!err.is_owner_required(), "{err:?}");
    assert!(matches!(err, ember_client::core::api::ApiError::Status { status: 404, .. }), "{err:?}");

    // The key dies with the link: the server voids it, so the same call is refused again.
    drop(link);
    let mut voided = false;
    for _ in 0..200 {
        if api.set_approve_all("nope", true).await.unwrap_err().is_owner_required() {
            voided = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(voided, "the server did not void the key");
    let err = api.set_approve_all("nope", true).await.unwrap_err();
    assert!(err.is_owner_required(), "{err:?}");
}

/// The app finds the claim door in the folder the server made, with or without `HOME`: a
/// Windows app started from the Start menu has only `USERPROFILE` (#1042).
#[test]
fn fr_s12_client_and_server_agree_on_the_data_folder() {
    use std::ffi::OsString;
    for d in vectors()["data_dirs"].as_array().unwrap() {
        let vars: Vec<(String, String)> = serde_json::from_value(d["vars"].clone()).unwrap();
        let var = |name: &str| vars.iter().find(|(k, _)| k == name).map(|(_, v)| OsString::from(v));
        let parts: Vec<String> = serde_json::from_value(d["data_dir_parts"].clone()).unwrap();
        let server: std::path::PathBuf = parts.iter().collect();
        assert_eq!(
            owner::OwnerEndpoint::for_vars(var),
            owner::OwnerEndpoint::for_dir(Some(&server), None),
            "{vars:?}"
        );
    }
}
