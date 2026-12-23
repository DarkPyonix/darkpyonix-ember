//! The client against the real ember-server binary over its transport on loopback (SPEC FR-N1,
//! FR-N3, PR-1, FR-D1 test hooks): HTTP calls and the push socket run on transport streams; a
//! revoked device loses its push connection and cannot reconnect.

#[path = "server_bin/mod.rs"]
mod server_bin;

use std::time::Duration;

use ember_client::core::api::Api;
use ember_client::core::transcript::TranscriptItem;
use ember_client::core::wire::{self, ApprovalDecision, NewSession};
use ember_client::core::{Client, ClientConfig, ConnectionState};
use ember_network::transport::Dialer;

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn config() -> ClientConfig {
    // `base_url` is unused with `Client::with_api`.
    let mut c = ClientConfig::new("http://unused.invalid");
    c.lease_interval = Duration::from_millis(50);
    c.backoff_min = Duration::from_millis(20);
    c.backoff_max = Duration::from_millis(200);
    c.resync_settle = Duration::from_millis(50);
    c.cache_debounce = Duration::from_millis(10);
    c
}

fn pending_approval(c: &Client, id: &str) -> Option<String> {
    c.read(|st| {
        st.transcript(id)?.pending_approvals().next().and_then(|i| match i {
            TranscriptItem::Approval { approval_id, .. } => Some(approval_id.clone()),
            _ => None,
        })
    })
}

/// The status of session `id` as the server stores it (`GET /api/sessions/{id}` on its TCP
/// listener).
async fn server_status(server: &server_bin::Server, id: &str) -> String {
    let r = server.request(reqwest::Method::GET, &format!("/api/sessions/{id}")).send().await.unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    v["session"]["status"].as_str().unwrap_or_default().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn client_syncs_over_the_transport_and_revocation_cuts_it_off() {
    let Some(server) = server_bin::start(server_bin::transport_options()).await else { return };
    let info = server.transport_info().await;
    let device_t = server_bin::letify_device().await;
    server.add_device(&device_t.peer_id(), "phone").await;

    let api = Api::over_transport(Dialer::new(device_t.clone()), info.addr.clone());
    assert!(api.base_url().starts_with("peer:"));
    assert!(tokio::time::timeout(Duration::from_secs(10), api.health()).await.unwrap().unwrap().ok);

    let c = Client::with_api(config(), api).await;
    c.start();
    until("connected", || c.read(|st| *st.connection() == ConnectionState::Connected)).await;

    // HTTP over the transport.
    let a = c
        .create_session(&NewSession {
            project: "acme".into(),
            agent: "scripted".into(),
            cwd: std::env::temp_dir().to_string_lossy().into(),
            model: None,
            title: Some("A".into()),
            chat_mode: wire::ChatMode::Agent,
            agent_profile: None,
            account: None,
            mode: None,
            effort: None,
        })
        .await
        .unwrap()
        .id;
    // Push over the transport: a session created on the server side (its TCP listener) arrives.
    let r = server
        .request(reqwest::Method::POST, "/api/sessions")
        .json(&serde_json::json!({
            "project": "acme", "agent": "scripted", "cwd": std::env::temp_dir(), "title": "B", "chat_mode": "agent",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    let b = r.json::<serde_json::Value>().await.unwrap()["id"].as_str().unwrap().to_string();
    until("B pushed", || c.read(|st| st.session(&b).is_some())).await;

    // A turn with an approval, observed through push.
    c.open_session(&a);
    c.send_message(&a, "hello").await.unwrap();
    until("approval shown", || pending_approval(&c, &a).is_some()).await;
    let approval = pending_approval(&c, &a).unwrap();
    c.answer(&a, &approval, ApprovalDecision::AllowOnce).await.unwrap();
    let mut finished = false;
    for _ in 0..500 {
        if server_status(&server, &a).await == "finished" {
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(finished, "timed out waiting for finished on server");
    until("finished pushed", || {
        c.read(|st| st.session(&a).map(|v| v.record.status) == Some(wire::SessionStatus::Finished))
    })
    .await;

    // Revoke the device: the push connection drops and reconnects keep failing.
    assert!(server.remove_device(&device_t.peer_id()).await >= 1);
    until("push lost", || {
        c.read(|st| matches!(st.connection(), ConnectionState::Reconnecting { .. } | ConnectionState::Connecting { .. }))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!c.read(|st| *st.connection() == ConnectionState::Connected));
    assert!(tokio::time::timeout(Duration::from_secs(10), c.api().health()).await.unwrap().is_err());
    c.stop();
    device_t.close().await;
}
