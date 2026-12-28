//! ember server and the darkpyonix.dev hub (SPEC FR-N2), against the in-process fake hub and the
//! in-memory transport: the server registers to the account through a device link (token sealed
//! at rest), adds a computer by picking it from the account's device list (no address pasted),
//! approves a node's user code, syncs the devices allow-list, and notices when the hub removes it.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use ember_network::hub::fake::FakeHub;
use ember_network::hub::{DeviceLink, HubConfig, Role};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_server::accounts::secrets::SecretBox;
use ember_server::accounts::Accounts;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::AgentAdapter;
use ember_server::computers::{self, Computers, Registry};
use ember_server::auth::{self, ServerAuth};
use ember_server::devices::{Devices, Scope};
use ember_server::hub::ServerHub;
use ember_server::owner::{Claimant, Owner, Presence, OWNER_HEADER};
use ember_server::session::Sessions;
use ember_server::store::Store;
use ember_server::transport::{self as server_transport, SERVER_SERVICE};
use ember_network::transport::http::http1_handshake;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerAddr, SecretKey};
use ember_network::Network;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "node-token";

async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
    (status, value)
}

struct Fixture {
    hub: FakeHub,
    server_hub: Arc<ServerHub>,
    computers: Arc<Computers>,
    devices: Arc<Devices>,
    app: axum::Router,
    net: MemNetwork,
    server_t: Network,
    store: Arc<Store>,
    accounts: Arc<Accounts>,
    key: SecretKey,
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let hub = FakeHub::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("ember.db")).unwrap());
    let accounts = Accounts::with_secrets(store.clone(), &dir.path().join("accounts"), SecretBox::ephemeral()).unwrap();
    let devices = Devices::open(store.clone()).unwrap();
    let net = MemNetwork::new();
    let key = SecretKey::generate();
    let server_t = Network::in_memory_with_key(&net, key.clone());
    devices.feed(server_t.gate()).unwrap();
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(ScriptedAdapter)];
    let sessions = Sessions::new(store.clone(), adapters);
    let computers = Computers::with_transport(
        Registry::new(store.clone()),
        computers::connector(Some(server_t.clone())),
        None,
        Some(server_t.clone()),
    );
    computers.install(&sessions);
    let mut server_hub =
        ServerHub::new(HubConfig::new(hub.url()), store.clone(), accounts.clone(), key.clone(), devices.clone());
    server_hub.set_poll_interval(Duration::from_millis(50));
    server_hub.attach_network(server_t.clone());
    let app = ember_server::hub::api::router(Some(server_hub.clone()), computers.clone())
        .merge(ember_server::hub::api::admin_router(Some(server_hub.clone()), computers.clone()))
        .merge(computers::api::router(computers.clone(), sessions.clone()));
    Fixture { hub, server_hub, computers, devices, app, net, server_t, store, accounts, key, _dir: dir }
}

async fn register_server(f: &Fixture) {
    let (st, pending) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "home server" }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{pending}");
    let code = pending["user_code"].as_str().unwrap().to_string();
    assert!(pending["verification_uri_complete"].as_str().unwrap().ends_with(&code));
    // The status tells every reader that the server waits and until when, and nothing else: with
    // the code, a reader could approve the server into an account of its own (FR-N2).
    let (_, status) = call(&f.app, Method::GET, "/api/hub", None).await;
    assert_eq!(status["pending"], json!({ "expires_at": pending["expires_at"] }));
    assert!(!status.to_string().contains(&code), "{status}");
    // The owner reads the same code again.
    let (st, again) = call(&f.app, Method::GET, "/api/hub/link", None).await;
    assert_eq!((st, &again), (StatusCode::OK, &pending));
    assert_eq!(status["registered"], false);

    // The person approves it in the browser.
    assert!(f.hub.approve(&code));
    let approved = std::time::Instant::now();
    let deadline = approved + Duration::from_secs(10);
    loop {
        let (_, status) = call(&f.app, Method::GET, "/api/hub", None).await;
        if status["registered"] == true && status["long_poll"] == true {
            assert_eq!(status["device"]["role"], "main_server");
            assert_eq!(status["device"]["name"], "home server");
            assert!(status["pending"].is_null());
            let (st, none) = call(&f.app, Method::GET, "/api/hub/link", None).await;
            assert_eq!((st, &none["code"]), (StatusCode::NOT_FOUND, &json!("not_found")), "{none}");
            break;
        }
        assert!(status["last_error"].is_null(), "after {:?}: {status}", approved.elapsed());
        assert!(
            std::time::Instant::now() < deadline,
            "registration not complete {:?} after approval: {status}",
            approved.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A real ember node on the fake network that admits only `server`.
fn start_node(net: &MemNetwork, server: &Network) -> (Network, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root])).unwrap();
    let network = Network::in_memory(net);
    network.gate().allow(server.peer_id());
    tokio::spawn(ember_node::work::serve(&network, node).unwrap());
    (network, dir)
}

#[tokio::test]
async fn register_then_add_a_computer_from_the_hub_device_list() {
    let f = fixture().await;

    // Before registering, hub calls say so.
    let (st, _) = call(&f.app, Method::GET, "/api/hub/devices", None).await;
    assert_eq!(st, StatusCode::CONFLICT);

    register_server(&f).await;
    // The token is sealed at rest: the raw row does not contain it.
    let reg = f.server_hub.registration().unwrap().unwrap();
    // A second connection to the same database file, as anything reading the disk would see it.
    let raw: Vec<u8> = rusqlite::Connection::open(f._dir.path().join("ember.db"))
        .unwrap()
        .query_row("SELECT token_ciphertext FROM hub_registration", [], |r| r.get(0))
        .unwrap();
    assert!(!raw.windows(reg.device_token.len()).any(|w| w == reg.device_token.as_bytes()));
    // Registering twice is refused.
    let (st, _) = call(&f.app, Method::POST, "/api/hub/link", None).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // A node joins the account (registered on its own; see ember-units/ember-node/tests/hub.rs for its link).
    let (node_t, _node_dir) = start_node(&f.net, &f.server_t);
    f.hub.register(node_t.peer_id(), "gpu box", Role::Computer);

    let (st, list) = call(&f.app, Method::GET, "/api/hub/devices", None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 2);
    let me = list.iter().find(|d| d["this_server"] == true).unwrap();
    assert_eq!(me["endpoint_id"], f.server_t.peer_id().to_string());
    let gpu = list.iter().find(|d| d["name"] == "gpu box").unwrap();
    assert!(gpu["computer_id"].is_null());

    // Pick it: only the endpoint id (from the list) and the node's API token.
    let node_id = node_t.peer_id().to_string();
    let (st, c) = call(&f.app, Method::POST, &format!("/api/hub/devices/{node_id}/computer"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::CREATED, "{c}");
    assert_eq!(c["name"], "gpu box");
    assert_eq!(c["peer"]["peer"], node_id);
    // FR-X9h: a computer carries no URL.
    assert!(c.get("url").is_none(), "{c}");
    let cid = c["id"].as_str().unwrap().to_string();

    // It is reachable over the transport by peer id alone.
    let (st, status) = call(&f.app, Method::GET, &format!("/api/computers/{cid}"), None).await;
    assert_eq!(st, StatusCode::OK, "{status}");
    assert_eq!(status["reachable"], true, "{status}");

    // FR-C2 (#1290): adding it again is refused with the typed code the client's sheet reads.
    let (st, body) = call(&f.app, Method::POST, &format!("/api/hub/devices/{node_id}/computer"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "peer_already_registered", "{body}");

    // The list now shows the computer; this server itself and unknown devices are refused.
    let (_, list) = call(&f.app, Method::GET, "/api/hub/devices", None).await;
    assert_eq!(list.as_array().unwrap().iter().find(|d| d["name"] == "gpu box").unwrap()["computer_id"], cid);
    let me = f.server_t.peer_id().to_string();
    let (st, _) = call(&f.app, Method::POST, &format!("/api/hub/devices/{me}/computer"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let stranger = SecretKey::generate().peer_id().to_string();
    let (st, _) = call(&f.app, Method::POST, &format!("/api/hub/devices/{stranger}/computer"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(f.computers.registry().list().unwrap().len(), 1);
}

#[tokio::test]
async fn the_server_approves_a_nodes_user_code() {
    let f = fixture().await;
    register_server(&f).await;

    let node_key = SecretKey::generate();
    let link = DeviceLink::start(&f.hub.client(), &node_key, "pi", Role::Computer)
        .await
        .unwrap()
        .with_poll_interval(Duration::from_millis(50));
    let code = link.user_code().to_string();

    let (st, info) = call(&f.app, Method::GET, &format!("/api/hub/link-codes/{code}"), None).await;
    assert_eq!(st, StatusCode::OK, "{info}");
    assert_eq!(info["endpoint_id"], node_key.peer_id().to_string());
    assert_eq!(info["role"], "computer");
    let (st, _) = call(&f.app, Method::POST, &format!("/api/hub/link-codes/{code}"), Some(json!({ "approve": true }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let reg = tokio::time::timeout(Duration::from_secs(10), link.wait()).await.unwrap().unwrap();
    assert_eq!(reg.device.name, "pi");
    // Decided codes are gone.
    let (st, _) = call(&f.app, Method::GET, &format!("/api/hub/link-codes/{code}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn devices_allow_list_syncs_from_the_hub() {
    let f = fixture().await;
    register_server(&f).await;
    let phone = SecretKey::generate().peer_id();
    let laptop = SecretKey::generate().peer_id();
    f.hub.register(phone, "phone", Role::Computer);
    f.hub.register(laptop, "laptop", Role::Computer);

    let (st, report) = call(&f.app, Method::POST, "/api/hub/sync-devices", None).await;
    assert_eq!(st, StatusCode::OK, "{report}");
    assert_eq!(report["added"].as_array().unwrap().len(), 2);
    assert!(f.server_t.gate().is_allowed(&phone) && f.server_t.gate().is_allowed(&laptop));
    assert!(!f.server_t.gate().is_allowed(&f.server_t.peer_id()), "the server is not its own device");

    // Removed on the hub (through the server) → revoked here.
    let (st, _) = call(&f.app, Method::PUT, "/api/hub/sync-devices", Some(json!({ "enabled": true }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = call(&f.app, Method::DELETE, &format!("/api/hub/devices/{phone}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!f.server_t.gate().is_allowed(&phone));
    assert!(f.server_t.gate().is_allowed(&laptop));

    // Removed in the browser → the next sync revokes it.
    assert!(f.hub.remove(&laptop));
    let (_, report) = call(&f.app, Method::POST, "/api/hub/sync-devices", None).await;
    assert_eq!(report["removed"], json!([laptop.to_string()]));
    assert!(!f.server_t.gate().is_allowed(&laptop));
}

/// FR-S20: linking names the owner by the hub account's GitHub login; a name a person set
/// survives the next check.
#[tokio::test]
async fn fr_s20_linking_names_the_owner_by_the_hub_accounts_login() {
    use ember_server::owner::profile::{self, OwnerProfile, Source};
    let f = fixture().await;
    assert_eq!(profile::load(&f.store).unwrap(), OwnerProfile::default(), "no name before the link");
    register_server(&f).await;
    assert_eq!(
        profile::load(&f.store).unwrap(),
        OwnerProfile { name: Some("octocat".into()), source: Some(Source::Hub) },
        "the link's own check names the owner"
    );
    profile::set_name(&f.store, "이름").unwrap().unwrap();
    let (_, state) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(state["state"], "active");
    assert_eq!(profile::load(&f.store).unwrap().name.as_deref(), Some("이름"));
    // The set name removed: the next check names the owner by the login again.
    profile::clear_set_name(&f.store).unwrap();
    let (_, state) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(state["state"], "active");
    assert_eq!(profile::load(&f.store).unwrap().source, Some(Source::Hub));
}

#[tokio::test]
async fn revocation_on_the_hub_is_detected_and_surfaced() {
    let f = fixture().await;
    register_server(&f).await;
    let (_, state) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(state["state"], "active");
    assert_eq!(state["github_login"], "octocat");
    // The status names the account, so a person sees whose it is (FR-C2).
    let (_, status) = call(&f.app, Method::GET, "/api/hub", None).await;
    assert_eq!(status["account"], "octocat", "{status}");

    // The owner removes the server in the browser.
    assert!(f.hub.remove(&f.server_t.peer_id()));
    let (_, state) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(state["state"], "revoked");
    let (_, status) = call(&f.app, Method::GET, "/api/hub", None).await;
    assert_eq!(status["revoked"], true);
    assert_eq!(status["registered"], false);
    assert!(status["revoked_at"].is_i64());
    // Calls needing the token answer 410 Gone with the reason.
    let (st, body) = call(&f.app, Method::GET, "/api/hub/devices", None).await;
    assert_eq!(st, StatusCode::GONE, "{body}");
    assert!(body["error"].as_str().unwrap().contains("removed"));
    // A removed key cannot simply link again: the hub refuses until the owner re-admits it.
    let (st, body) = call(&f.app, Method::POST, "/api/hub/link", None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn revocation_is_noticed_by_any_hub_call_and_by_the_watcher() {
    let f = fixture().await;
    register_server(&f).await;
    assert!(f.hub.remove(&f.server_t.peer_id()));
    // A device-list call gets 401 and records the revocation.
    let (st, _) = call(&f.app, Method::GET, "/api/hub/devices", None).await;
    assert_eq!(st, StatusCode::GONE);
    assert!(f.server_hub.status().unwrap().revoked);

    // The watcher stops on a revoked registration.
    let task = f.server_hub.spawn_watch(Duration::from_millis(20));
    tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap();
}

#[tokio::test]
async fn long_poll_watcher_sees_removal_at_once_and_syncs_devices() {
    let f = fixture().await;
    register_server(&f).await;
    // Registration asked the hub's /config: the fake offers the long-poll.
    let (_, status) = call(&f.app, Method::GET, "/api/hub", None).await;
    assert_eq!(status["long_poll"], true, "{status}");
    assert_eq!(status["pkarr_url"], format!("{}/pkarr", f.hub.url()));
    assert_eq!(status["relay_source"], "derived");

    f.server_hub.set_sync_devices(true);
    let requests_before = f.hub.device_list_requests();
    // A one-minute period: only the long-poll can be this quick.
    let task = f.server_hub.spawn_watch(Duration::from_secs(60));
    // Wait for the watcher's first unheld `GET /devices` and its first held `?wait=` request to
    // reach the hub, so registering `node` wakes the held long-poll rather than racing with the
    // initial snapshot.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while f.hub.device_list_requests() < requests_before + 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "initial held long-poll request did not reach the hub (device_list_requests = {})",
            f.hub.device_list_requests()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let node = SecretKey::generate().peer_id();
    f.hub.register(node, "gpu box", Role::Computer);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !f.devices.list().unwrap().iter().any(|d| d.peer_id == node) {
        assert!(std::time::Instant::now() < deadline, "device list change not synced by the long-poll");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wait until the next held `?wait=` request reaches the hub after syncing `node`, then remove
    // this server there.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while f.hub.device_list_requests() < requests_before + 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "held long-poll request did not reach the hub (device_list_requests = {})",
            f.hub.device_list_requests()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let t0 = std::time::Instant::now();
    assert!(f.hub.remove(&f.server_t.peer_id()));
    tokio::time::timeout(Duration::from_secs(2), task).await.expect("watcher stops on removal").unwrap();
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert!(f.server_hub.status().unwrap().revoked);
}

#[tokio::test]
async fn a_rejected_token_is_not_a_revocation() {
    let f = fixture().await;
    register_server(&f).await;
    // `401 {code: invalid_credentials}` (a token the hub does not know) does not revoke.
    let e = f.hub.client().with_token("dpd_unknown").devices().await.unwrap_err();
    assert!(!e.is_revocation(), "{e:?}");
    let (st, body) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["state"], "active");
    // `401 {code: device_removed}` does.
    assert!(f.hub.remove(&f.server_t.peer_id()));
    let (_, body) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(body["state"], "revoked");
    assert!(f.server_hub.status().unwrap().revoked);
}

#[tokio::test]
async fn registration_keeps_a_sealed_resolve_token_and_reports_the_app() {
    let f = fixture().await;
    register_server(&f).await;
    let me = f.server_t.peer_id();
    // The directory resolves with the resolve token, never the device token (NFR-H2).
    let resolve = f.server_hub.registration().unwrap().and_then(|r| r.directory_token()).expect("resolve token stored");
    assert!(resolve.starts_with("dpr_"));
    assert_eq!(Some(resolve.clone()), f.hub.resolve_token(&me));
    // Stored sealed (with the server's secret.key) and read back after a "restart".
    let devices = Devices::open(f.store.clone()).unwrap();
    let again = ServerHub::new(HubConfig::new(f.hub.url()), f.store.clone(), f.accounts.clone(), f.key.clone(), devices);
    assert_eq!(again.registration().unwrap().and_then(|r| r.directory_token()), Some(resolve));
    // The app record (FR-H10) was published with the server's own token.
    // `registered` turns true when the registration is saved; the app record follows from a
    // spawned task (`follow_link`), so wait for it instead of reading it at once (#312).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let device = loop {
        let device = f.hub.devices().into_iter().find(|d| d.endpoint_id == me).unwrap();
        if device.app.is_some() || std::time::Instant::now() >= deadline {
            break device;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let app = device.app.expect("app reported");
    assert_eq!(app.kind, "ember-server");
    assert_eq!(app.services, vec!["ember-server"]);
}

#[tokio::test]
async fn a_main_server_code_is_approved_in_the_browser_not_by_the_server() {
    let f = fixture().await;
    register_server(&f).await;
    let link = DeviceLink::start(&f.hub.client(), &SecretKey::generate(), "second", Role::MainServer).await.unwrap();
    let code = link.user_code().to_string();
    let (st, body) =
        call(&f.app, Method::POST, &format!("/api/hub/link-codes/{code}"), Some(json!({ "approve": true }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert!(body["error"].as_str().unwrap().contains("/link?code="), "{body}");
    // Denying is allowed.
    let (st, _) =
        call(&f.app, Method::POST, &format!("/api/hub/link-codes/{code}"), Some(json!({ "approve": false }))).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!f.server_hub.status().unwrap().revoked, "a 403 is not a revocation");
}

/// FR-C2 (#1290): the refusals of linking and approving carry typed codes, which the client's
/// add-computer sheet reads instead of the text.
#[tokio::test]
async fn fr_c2_hub_link_refusals_carry_typed_codes() {
    let f = fixture().await;

    // Not linked yet: a code cannot be looked up or decided.
    let (st, body) = call(&f.app, Method::GET, "/api/hub/link-codes/BCDF-GHJK", None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "hub_not_linked", "{body}");
    let (st, body) =
        call(&f.app, Method::POST, "/api/hub/link-codes/BCDF-GHJK", Some(json!({ "approve": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "hub_not_linked", "{body}");

    register_server(&f).await;
    // Linking again while linked.
    let (st, body) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "again" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "already_linked", "{body}");

    // A code nobody started is not found, whether it is looked up or decided.
    let (st, body) = call(&f.app, Method::GET, "/api/hub/link-codes/BCDF-GHJK", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found", "{body}");
    let (st, body) =
        call(&f.app, Method::POST, "/api/hub/link-codes/BCDF-GHJK", Some(json!({ "approve": false }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found", "{body}");

    // A main server's code is approved in the browser only.
    let link = DeviceLink::start(&f.hub.client(), &SecretKey::generate(), "second", Role::MainServer).await.unwrap();
    let code = link.user_code().to_string();
    let (st, info) = call(&f.app, Method::GET, &format!("/api/hub/link-codes/{code}"), None).await;
    assert_eq!(st, StatusCode::OK, "{info}");
    assert_eq!(info["role"], "main_server");
    let (st, body) =
        call(&f.app, Method::POST, &format!("/api/hub/link-codes/{code}"), Some(json!({ "approve": true }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "browser_approval_required", "{body}");

    // The hub removes this server: hub calls are gone, and linking again waits for re-admission.
    assert!(f.hub.remove(&f.server_t.peer_id()));
    let (st, _) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call(&f.app, Method::GET, &format!("/api/hub/link-codes/{code}"), None).await;
    assert_eq!(st, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "hub_revoked", "{body}");
    let (st, body) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "home" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "readmit_required", "{body}");
}

#[tokio::test]
async fn leaving_removes_the_server_on_the_hub() {
    let f = fixture().await;
    register_server(&f).await;
    let me = f.server_t.peer_id();
    let (from_account, by_hand) = (SecretKey::generate().peer_id(), SecretKey::generate().peer_id());
    f.devices.add(by_hand, "mine").unwrap();
    f.devices.sync_from_hub(&[(from_account, "theirs".into())]).unwrap();
    let (st, _) = call(&f.app, Method::DELETE, "/api/hub/registration", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // What the account's list let in goes with the account.
    assert_eq!(f.devices.list().unwrap().iter().map(|d| d.peer_id).collect::<Vec<_>>(), [by_hand]);
    assert_eq!(f.server_hub.status().unwrap().account, None);
    assert!(f.hub.devices().iter().all(|d| d.endpoint_id != me), "removed on the hub with its own token");
    assert!(!f.server_hub.status().unwrap().registered);

    // `?local=1` only forgets here.
    let f = fixture().await;
    register_server(&f).await;
    let (st, _) = call(&f.app, Method::DELETE, "/api/hub/registration?local=1", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(f.hub.devices().iter().any(|d| d.endpoint_id == f.server_t.peer_id()));
}

/// An answer's status and its whole body as text, to search it for a value that must not be there.
async fn text(resp: axum::response::Response) -> (StatusCode, String) {
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// FR-N2, FR-N8, FR-S12: whoever approves a pending code chooses the account the server joins, so
/// the code reaches the owner alone. No admitted device gets it whatever its scope, and neither
/// does a local program that holds only the server token.
#[tokio::test]
async fn fr_n2_only_the_owner_reads_a_pending_links_code() {
    let f = fixture().await;
    let (st, pending) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "home" }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{pending}");
    let code = pending["user_code"].as_str().unwrap().to_string();
    let reads = ["/api/hub", "/api/hub/link", "/api/hub/devices"];

    // The transport door serves the shared routes, as `main.rs` does.
    let shared = ember_server::hub::api::router(Some(f.server_hub.clone()), f.computers.clone());
    tokio::spawn(server_transport::serve_scoped(&f.server_t, shared, f.devices.clone()).unwrap());
    for scope in [Scope::ReadOnly, Scope::ChatOnly, Scope::Full] {
        let t = f.net.transport();
        let peer = t.peer_id();
        f.devices.add(peer, "phone").unwrap();
        f.devices.set_scope(&peer, scope).unwrap();
        let device = Dialer::new(t);
        for path in reads {
            let stream = device.open_bi(&PeerAddr::new(f.server_t.peer_id()), SERVER_SERVICE).await.unwrap();
            let mut http = http1_handshake::<Body>(stream).await.unwrap();
            let req = Request::builder().uri(format!("http://ember-server{path}")).body(Body::empty()).unwrap();
            let (st, body) = text(http.send_request(req).await.unwrap().map(Body::new)).await;
            assert!(!body.contains(&code), "{scope:?} {path}: {body}");
            match path {
                "/api/hub/link" => assert!(!st.is_success(), "{scope:?} {path}: {st} {body}"),
                "/api/hub" if scope != Scope::ChatOnly => assert_eq!(st, StatusCode::OK, "{scope:?}: {body}"),
                _ => {}
            }
        }
    }

    // The local listener: the server token, then the token with a live owner key.
    let dir = tempfile::tempdir().unwrap();
    let token = auth::load_or_create_token(dir.path()).unwrap();
    let owner = Owner::new(Presence::Enforce);
    let local = auth::protect_with_owner(
        f.app.clone(),
        ServerAuth::new(token.clone(), "127.0.0.1:8740".parse().unwrap(), []),
        owner.clone(),
    );
    let get = |path: &str, key: Option<&str>| {
        let mut req = Request::builder()
            .uri(path)
            .header("host", "127.0.0.1:8740")
            .header("authorization", format!("Bearer {token}"));
        if let Some(k) = key {
            req = req.header(OWNER_HEADER, k);
        }
        local.clone().oneshot(req.body(Body::empty()).unwrap())
    };
    for path in reads {
        let (st, body) = text(get(path, None).await.unwrap()).await;
        assert!(!body.contains(&code), "token only, {path}: {body}");
        if path == "/api/hub/link" {
            assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
            assert!(body.contains("owner_required"), "{body}");
        }
    }
    let key = owner.grant(owner.next_claim(), Claimant { pid: 1, exe: "app".into(), name: "test".into() });
    let (st, body) = text(get("/api/hub/link", Some(&key)).await.unwrap()).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), pending);
}

#[tokio::test]
async fn a_link_pending_at_restart_is_resumed() {
    let f = fixture().await;
    let (st, pending) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "home" }))).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let code = pending["user_code"].as_str().unwrap().to_string();

    // "Restart": a new ServerHub on the same store finds the link and follows it.
    let devices = Devices::open(f.store.clone()).unwrap();
    let mut again = ServerHub::new(HubConfig::new(f.hub.url()), f.store.clone(), f.accounts.clone(), f.key.clone(), devices);
    again.set_poll_interval(Duration::from_millis(50));
    let view = again.resume_link().await.unwrap().expect("pending link resumed");
    assert_eq!(view.user_code, code);
    assert!(f.hub.approve(&code));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !again.status().unwrap().registered {
        assert!(std::time::Instant::now() < deadline, "resumed link never completed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Nothing left to resume.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(again.resume_link().await.unwrap().is_none());
}

#[tokio::test]
async fn a_removed_server_relinks_after_readmission() {
    let f = fixture().await;
    register_server(&f).await;
    let me = f.server_t.peer_id();
    assert!(f.hub.remove(&me));
    let (st, _) = call(&f.app, Method::POST, "/api/hub/check", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(f.server_hub.status().unwrap().revoked);

    // Not re-admitted: 409 with the advice.
    let (st, body) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "home" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("re-admit"), "{body}");

    // The owner re-admits it, the server links again, the person approves in the browser.
    assert!(f.hub.readmit(&me));
    let (st, pending) = call(&f.app, Method::POST, "/api/hub/link", Some(json!({ "name": "home" }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{pending}");
    assert!(f.hub.approve(pending["user_code"].as_str().unwrap()));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = f.server_hub.status().unwrap();
        if st.registered && !st.revoked {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "re-admitted link never completed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// FR-D2, FR-N2: only a registered server starts its network with the hub.
#[tokio::test]
async fn fr_d2_the_network_uses_the_hub_once_the_server_is_registered() {
    let f = fixture().await;
    let config = || ember_server::transport::network_config(f.key.clone(), Some(&f.server_hub)).unwrap();
    assert!(config().hub.is_none(), "an unregistered server does not contact the hub");
    register_server(&f).await;
    let hub = config().hub.expect("the hub");
    assert!(hub.registration.is_some() && hub.main_server.is_none());
}

/// FR-D2, FR-N2: the driver reads and updates the sealed registration through the server's store,
/// and a removal the hub reports while a token is fetched is recorded there.
#[tokio::test]
async fn fr_d2_the_driver_updates_the_sealed_registration() {
    let f = fixture().await;
    register_server(&f).await;
    let enrolment = f.server_hub.enrolment();
    let stored = enrolment.registration.clone().expect("the server's registration");
    let without_token = || {
        let mut reg = stored.load().unwrap().unwrap();
        reg.resolve_token = None;
        stored.save(&reg).unwrap();
    };

    without_token();
    f.server_t.join_hub(&enrolment).await.unwrap();
    assert_eq!(stored.load().unwrap().unwrap().resolve_token, f.hub.resolve_token(&f.server_t.peer_id()));

    without_token();
    assert!(f.hub.remove(&f.server_t.peer_id()));
    f.server_t.join_hub(&enrolment).await.unwrap();
    assert!(f.server_hub.status().unwrap().revoked);
}

#[tokio::test]
async fn hub_off_answers_503() {
    let net = MemNetwork::new();
    let network = Network::in_memory(&net);
    let computers = Computers::with_transport(
        Registry::open_in_memory().unwrap(),
        computers::connector(Some(network.clone())),
        None,
        Some(network.clone()),
    );
    let app = ember_server::hub::api::router(None, computers);
    let (st, body) = call(&app, Method::GET, "/api/hub", None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["error"].as_str().unwrap().contains("EMBER_TRANSPORT"));
    // FR-C2 (#1290): the client's sheet reads the typed code.
    assert_eq!(body["code"], "hub_off", "{body}");
}
