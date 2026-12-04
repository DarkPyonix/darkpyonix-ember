//! SPEC FR-N1, FR-N3 and FR-N5: client sync, push and revocation over letify, against the real
//! ember-server binary on loopback (FR-D1 test hooks).

#[path = "server_bin/mod.rs"]
mod server_bin;

use std::time::Duration;

use ember_client::core::api::Api;
use ember_client::core::{Client, ClientConfig, ConnectionState};
use ember_network::transport::gate::CLOSE_REVOKED;
use ember_network::transport::{CloseReason, Dialer};

/// The transport service the binary serves its API on to allowed devices (`ember-server`, as
/// its start documents and logs it).
const SERVER_SERVICE: &str = "ember-server";

async fn until(what: &str, mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Creates a session on the server's TCP listener, as another client would; answers its id.
async fn new_session(server: &server_bin::Server, title: &str, cwd: &std::path::Path) -> String {
    let r = server
        .request(reqwest::Method::POST, "/api/sessions")
        .json(&serde_json::json!({ "project": "acme", "agent": "scripted", "cwd": cwd, "title": title, "chat_mode": "agent" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    r.json::<serde_json::Value>().await.unwrap()["id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_n1_fr_n3_client_server_sync_and_revocation_over_letify() {
    let Some(server) = server_bin::start(server_bin::transport_options()).await else { return };
    let info = server.transport_info().await;
    let device = server_bin::letify_device().await;
    let dir = tempfile::tempdir().unwrap();
    server.add_device(&device.peer_id(), "phone").await;
    let initial = new_session(&server, "initial", dir.path()).await;

    let addr = info.addr.clone();
    let dialer = Dialer::new(device.clone());
    let api = Api::over_transport(dialer.clone(), addr.clone());
    assert!(tokio::time::timeout(Duration::from_secs(10), api.health()).await.unwrap().unwrap().ok);
    let connection = dialer.connection(&addr, SERVER_SERVICE).await.unwrap();
    let mut config = ClientConfig::new("http://unused.invalid");
    config.lease_interval = Duration::from_millis(50);
    config.backoff_min = Duration::from_millis(20);
    config.backoff_max = Duration::from_millis(200);
    config.resync_settle = Duration::from_millis(50);
    let client = Client::with_api(config, api).await;
    client.start();
    until("initial sync", || client.read(|s| s.session(&initial).is_some())).await;
    until("push connected", || client.read(|s| *s.connection() == ConnectionState::Connected)).await;
    let pushed = new_session(&server, "pushed", dir.path()).await;
    until("session push", || client.read(|s| s.session(&pushed).is_some())).await;

    assert!(server.remove_device(&device.peer_id()).await >= 1);
    let reason = tokio::time::timeout(Duration::from_secs(1), connection.closed())
        .await
        .expect("revoked connection stayed open for one second");
    assert!(matches!(reason, CloseReason::Remote { code: CLOSE_REVOKED, .. }), "{reason:?}");
    until("push disconnected", || {
        client.read(|s| matches!(s.connection(), ConnectionState::Reconnecting { .. } | ConnectionState::Connecting { .. }))
    })
    .await;
    assert!(tokio::time::timeout(Duration::from_secs(10), client.api().health()).await.unwrap().is_err());

    client.stop();
    device.close().await;
}
