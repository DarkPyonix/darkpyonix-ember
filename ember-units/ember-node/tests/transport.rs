//! The node on the in-memory fake transport (SPEC FR-N1, FR-N3, FR-N5, FR-X9, FR-X9h): it serves
//! work to allow-listed peers with no bearer token, refuses unknown and revoked peers, and serves
//! no HTTP at all.

use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerAddr, PeerGate, Transport};
use ember_network::work::client::WorkClient;
use ember_network::work::NodeDescription;
use ember_node::api::Node;
use ember_node::config::NodeConfig;

struct Fixture {
    net: MemNetwork,
    node_t: Transport,
    server_t: Transport,
    gate: PeerGate,
    client: WorkClient,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new("test-token", vec![root])).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    // The node admits only the server.
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    tokio::spawn(ember_node::work::serve(&node_t, node, gate.clone()).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    Fixture { net, node_t, server_t, gate, client, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut).await.expect("timed out")
}

/// The first description (retried briefly, though the listener is registered synchronously).
async fn wait_up(c: &WorkClient) -> NodeDescription {
    for _ in 0..200 {
        if let Ok(d) = c.describe_now().await {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("node never came up over the transport");
}

/// FR-X9h (4): an allow-listed peer is served work with no token, and the node listens on no
/// `ember-node` service: there is no HTTP to reach.
#[tokio::test]
async fn fr_x9h_the_node_serves_work_and_no_http_service() {
    let f = start().await;
    let d = within(wait_up(&f.client)).await;
    assert_eq!(d.os, std::env::consts::OS);

    let dialer = Dialer::new(f.server_t.clone());
    let addr = PeerAddr::from(f.node_t.peer_id());
    assert!(within(dialer.connection(&addr, "ember-node")).await.is_err(), "the node serves no ember-node service");
}

/// FR-N3: a peer that is not on the allow-list is refused; revoking the server closes its
/// connection, and allowing it again restores access.
#[tokio::test]
async fn fr_n3_unknown_peers_are_refused_and_revocation_disconnects() {
    let f = start().await;
    within(wait_up(&f.client)).await;

    let stranger = WorkClient::new(Dialer::new(f.net.transport()), f.node_t.peer_id());
    assert!(within(stranger.describe_now()).await.is_err());

    assert_eq!(f.gate.revoke(&f.server_t.peer_id()), 1);
    assert!(within(f.client.describe_now()).await.is_err());

    f.gate.allow(f.server_t.peer_id());
    within(wait_up(&f.client)).await;
}

/// FR-X9 criterion 1: ember-node depends on no HTTP server framework. Only its dev-dependencies
/// may (the stand-in enrol door of the `ember-node enrol` unit tests).
#[test]
fn fr_x9_node_depends_on_no_http_server_framework() {
    const SERVERS: &[&str] = &["axum", "hyper", "hyper-util", "tower-http", "actix-web", "warp"];
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let mut non_dev = false;
    let mut found = Vec::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            non_dev = line.ends_with("dependencies]") && !line.ends_with("dev-dependencies]");
            continue;
        }
        if !non_dev || line.starts_with('#') {
            continue;
        }
        let name = line.split(['=', '.', ' ']).next().unwrap_or_default().trim_matches('"');
        if SERVERS.contains(&name) {
            found.push(name.to_string());
        }
    }
    assert!(found.is_empty(), "ember-node depends on an HTTP server framework: {found:?}");
}
