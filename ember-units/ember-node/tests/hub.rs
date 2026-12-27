//! ember node and the darkpyonix.dev hub (SPEC FR-N2), against the in-process fake hub:
//! registering through a device link (token in a 0600 file), what the node then gives its network
//! (`ember_network::HubEnrolment`), admitting the account's servers (opt-in) and noticing removal on the hub.

use std::time::{Duration, Instant};

use ember_network::hub::fake::FakeHub;
use ember_network::hub::{HubConfig, RegistrationStore, Role};
use ember_node::hub;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::SecretKey;
use ember_network::Network;

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn register_stores_a_private_registration_and_enrols_the_network() {
    let fake = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::generate();
    let config = HubConfig::new(fake.url());

    // The person approves the code as soon as it is shown.
    let (code_tx, code_rx) = tokio::sync::oneshot::channel::<String>();
    let browser = fake.browser();
    let approver = tokio::spawn(async move {
        let code = code_rx.await.unwrap();
        browser.decide_link_code(&code, true).await.unwrap();
    });
    let mut shown = None;
    let reg = hub::register(dir.path(), &key, &config, "gpu box", Some(Duration::from_millis(50)), |p| {
        shown = Some(p.clone());
        code_tx.send(p.user_code.clone()).unwrap();
    })
    .await
    .unwrap();
    approver.await.unwrap();
    let shown = shown.unwrap();
    assert!(shown.verification_uri_complete.contains(&shown.user_code));
    assert_eq!(reg.endpoint_id(), key.peer_id());
    assert_eq!(reg.device.role, Role::Computer);

    // Stored 0600, with the token.
    let file = hub::registration_file(dir.path());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(file.load().unwrap().unwrap(), reg);
    // Registering again is a no-op.
    let again = hub::register(dir.path(), &key, &config, "x", None, |_| panic!("no new link")).await.unwrap();
    assert_eq!(again, reg);

    // It has the read-only resolve token, which is the one that may go in a URL (NFR-H2).
    assert!(reg.resolve_token.as_deref().is_some_and(|t| t.starts_with("dpr_")));

    // The node's network then uses that hub with that registration. Not enrolled to a server yet.
    let enrolment = hub::enrolment(dir.path()).unwrap().expect("a registered node uses its hub");
    assert_eq!(enrolment.hub.url, reg.hub_url);
    assert_eq!(enrolment.registration.expect("the registration file").load().unwrap().unwrap(), reg);
    assert_eq!(enrolment.main_server, None);
    // The node reported its app with its own token (FR-H10).
    let app = fake.devices().into_iter().find(|d| d.endpoint_id == key.peer_id()).unwrap().app.expect("app");
    assert_eq!((app.kind.as_str(), app.services.clone()), ("ember-node", vec!["ember-work".to_string()]));

}

#[tokio::test]
async fn removal_on_the_hub_is_detected_and_hub_servers_are_admitted_until_then() {
    let fake = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let net = MemNetwork::new();
    let key = SecretKey::generate();
    let network = Network::in_memory_with_key(&net, key.clone());
    let gate = network.gate().clone();

    // Registered (shortcut) and stored as `ember-node hub register` would.
    let token = fake.register(key.peer_id(), "node", Role::Computer);
    let reg = ember_network::hub::Registration {
        hub_url: fake.url().to_string(),
        device: fake.devices().into_iter().find(|d| d.endpoint_id == key.peer_id()).unwrap(),
        device_token: token,
        // A registration from before resolve tokens: the watch / transport fetch one.
        resolve_token: None,
        registered_at: ember_network::hub::now_secs(),
        revoked_at: None,
    };
    hub::registration_file(dir.path()).save(&reg).unwrap();

    let pinned = SecretKey::generate().peer_id(); // from allowed-peers
    let server = SecretKey::generate().peer_id();
    fake.register(server, "home server", Role::MainServer);
    gate.allow(pinned);
    let task = hub::spawn_watch(dir.path(), network, vec![pinned], true, Duration::from_millis(30));

    // The account's main server is admitted without being copied into allowed-peers.
    eventually("hub server admitted", || gate.is_allowed(&server)).await;
    assert!(gate.is_allowed(&pinned));

    // The owner removes the node on the hub.
    assert!(fake.remove(&key.peer_id()));
    tokio::time::timeout(Duration::from_secs(10), task).await.unwrap().unwrap();
    let stored = hub::registration_file(dir.path()).load().unwrap().unwrap();
    assert!(stored.is_revoked(), "revocation recorded in hub.json");
    assert!(hub::active_registration(dir.path()).unwrap().is_none());
    let after = hub::enrolment(dir.path()).unwrap();
    assert!(after.is_none_or(|e| e.registration.is_none()), "a removed node starts without its registration");
    assert!(!gate.is_allowed(&server), "servers admitted through the hub are dropped");
    assert!(gate.is_allowed(&pinned), "allowed-peers entries stay");

    // A revoked key cannot register again until the owner re-admits it.
    let err = hub::register(dir.path(), &key, &HubConfig::new(fake.url()), "again", None, |_| {}).await.unwrap_err();
    assert!(err.to_string().contains("removed") && err.to_string().contains("re-admit"), "{err}");

    // Re-admitted: the same key links again; the person approves in the browser.
    assert!(fake.readmit(&key.peer_id()));
    let browser = fake.browser();
    let reg = hub::register(dir.path(), &key, &HubConfig::new(fake.url()), "again", Some(Duration::from_millis(50)), |p| {
        let (browser, code) = (browser.clone(), p.user_code.clone());
        tokio::spawn(async move { browser.decide_link_code(&code, true).await.unwrap() });
    })
    .await
    .unwrap();
    assert!(!reg.is_revoked());
    assert!(hub::active_registration(dir.path()).unwrap().is_some());
}

#[tokio::test]
async fn forget_leaves_the_account_and_local_forget_does_not() {
    let fake = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::generate();
    let token = fake.register(key.peer_id(), "node", Role::Computer);
    let reg = ember_network::hub::Registration {
        hub_url: fake.url().to_string(),
        device: fake.devices().into_iter().find(|d| d.endpoint_id == key.peer_id()).unwrap(),
        device_token: token,
        resolve_token: None,
        registered_at: ember_network::hub::now_secs(),
        revoked_at: None,
    };
    hub::registration_file(dir.path()).save(&reg).unwrap();

    // forget --local keeps the device on the hub; forget removes it there.
    assert!(hub::leave(dir.path(), true).await.unwrap());
    assert!(fake.devices().iter().any(|d| d.endpoint_id == key.peer_id()));
    hub::registration_file(dir.path()).save(&reg).unwrap();
    assert!(hub::leave(dir.path(), false).await.unwrap());
    assert!(fake.devices().iter().all(|d| d.endpoint_id != key.peer_id()), "removed on the hub with its own token");
    assert!(hub::registration_file(dir.path()).load().unwrap().is_none());
}

#[tokio::test]
async fn a_register_interrupted_while_waiting_resumes_the_same_link() {
    let fake = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::generate();
    let config = HubConfig::new(fake.url());

    // The first run shows a code and is interrupted before approval.
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let first = {
        let (dir, key, config) = (dir.path().to_path_buf(), key.clone(), config.clone());
        tokio::spawn(async move {
            hub::register(&dir, &key, &config, "pi", Some(Duration::from_millis(50)), |p| {
                tx.send(p.user_code.clone()).unwrap();
            })
            .await
        })
    };
    let code = rx.await.unwrap();
    first.abort();
    let _ = first.await;
    assert!(dir.path().join(hub::PENDING_LINK_FILE).exists());

    // The second run shows the same code (no new link) and completes on approval.
    let browser = fake.browser();
    let reg = hub::register(dir.path(), &key, &config, "pi", Some(Duration::from_millis(50)), |p| {
        assert_eq!(p.user_code, code, "resumed, not restarted");
        let (browser, code) = (browser.clone(), p.user_code.clone());
        tokio::spawn(async move { browser.decide_link_code(&code, true).await.unwrap() });
    })
    .await
    .unwrap();
    assert_eq!(reg.endpoint_id(), key.peer_id());
    assert_eq!(fake.pending_codes().len(), 0);
    assert!(!dir.path().join(hub::PENDING_LINK_FILE).exists());
}

/// FR-N2, INTENT D36 (#1402): an enrolled, registered node names its main server, whose own relay
/// the network then prefers to the hub's (`fr_d2_relay_order_is_configured_then_main_server_then_hub`
/// in the driver).
#[tokio::test]
async fn fr_n2_an_enrolled_node_names_its_main_server_to_the_network() {
    let fake = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::generate();
    let token = fake.register(key.peer_id(), "gpu box", Role::Computer);
    hub::registration_file(dir.path())
        .save(&ember_network::hub::Registration {
            hub_url: fake.url().to_string(),
            device: fake.devices().into_iter().find(|d| d.endpoint_id == key.peer_id()).unwrap(),
            device_token: token,
            resolve_token: None,
            registered_at: ember_network::hub::now_secs(),
            revoked_at: None,
        })
        .unwrap();
    let main_server = |dir: &std::path::Path| hub::enrolment(dir).unwrap().expect("a hub").main_server;
    assert_eq!(main_server(dir.path()), None, "not enrolled yet");

    let server = SecretKey::generate().peer_id();
    let enrol = serde_json::json!({
        "server": "http://127.0.0.1:1",
        "node_token": "node-token",
        "server_peer_id": server.to_string(),
        "name": "gpu box",
        "computer_id": "c1",
        "enrolled_ms": 0,
    });
    let path = dir.path().join(ember_node::enrol::ENROL_FILE);
    std::fs::write(&path, enrol.to_string()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(main_server(dir.path()), Some(server));
}

/// FR-D2, FR-N2: the hub says that it removed this node while the node's network fetches a resolve
/// token. `hub.json` records it at once, before any watch runs, and the next start does not use
/// the registration.
#[tokio::test]
async fn fr_d2_a_removal_seen_while_joining_the_hub_is_written_to_hub_json() {
    let fake = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::generate();
    let token = fake.register(key.peer_id(), "node", Role::Computer);
    let file = hub::registration_file(dir.path());
    file.save(&ember_network::hub::Registration {
        hub_url: fake.url().to_string(),
        device: fake.devices().into_iter().find(|d| d.endpoint_id == key.peer_id()).unwrap(),
        device_token: token,
        resolve_token: None,
        registered_at: ember_network::hub::now_secs(),
        revoked_at: None,
    })
    .unwrap();
    let enrolment = hub::enrolment(dir.path()).unwrap().expect("a registered node uses its hub");
    assert!(fake.remove(&key.peer_id()));

    let network = Network::in_memory_with_key(&MemNetwork::new(), key);
    network.join_hub(&enrolment).await.unwrap();
    assert!(file.load().unwrap().unwrap().is_revoked(), "recorded in hub.json");
    let next = hub::enrolment(dir.path()).unwrap();
    assert!(next.is_none_or(|e| e.registration.is_none()), "the next start does not use it");
}
