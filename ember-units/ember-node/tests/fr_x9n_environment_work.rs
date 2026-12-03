//! The node describes its computer as `Describe` work on the work wire, and serves no `/env`
//! route (SPEC `FR-X9n`).

use std::path::PathBuf;
use std::time::Duration;

use ember_network::transport::{mem::MemNetwork, Dialer, PeerGate, Transport};
use ember_network::work::client::WorkClient;
use ember_node::api::{self, Node};
use ember_node::config::NodeConfig;

const TOKEN: &str = "test-token";

struct Fixture {
    work: WorkClient,
    base: String,
    root: PathBuf,
    _node_transport: Transport,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let net = MemNetwork::new();
    let (server, node_transport) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server.peer_id()]);
    gate.attach(&node_transport);
    tokio::spawn(ember_node::work::serve(&node_transport, node.clone(), gate).unwrap());
    let work = WorkClient::new(Dialer::new(server), node_transport.peer_id());
    tokio::spawn(api::serve(listener, node));
    Fixture { work, base, root, _node_transport: node_transport, _net: net, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    // Probing the toolchains runs each tool's version command; a loaded runner is slow.
    tokio::time::timeout(Duration::from_secs(90), fut).await.expect("timed out")
}

#[tokio::test]
async fn fr_x9n_describe_carries_the_environment_on_request() {
    let f = start().await;

    // The plain description, which the client keeps for negotiation, carries no environment.
    let plain = within(f.work.describe()).await.unwrap();
    assert!(plain.environment.is_none(), "{plain:?}");

    let description = within(f.work.environment()).await.unwrap();
    assert_eq!(description.os, std::env::consts::OS);
    assert_eq!(description.arch, std::env::consts::ARCH);
    let environment = description.environment.clone().expect("an environment");
    assert!(!environment.hostname.is_empty());
    assert_eq!(environment.roots, vec![f.root.display().to_string()]);
    assert!(environment.kernel.is_some());
    // `sh` is not probed, but every test machine has git.
    let git = environment.toolchains.get("git").expect("git on PATH");
    assert!(git.version.as_deref().unwrap_or("").starts_with("git version"), "{git:?}");

    // The server reads it back as the same environment the agent's block is built from.
    let env = ember_network::work::environment::decode(description).expect("an environment");
    assert_eq!(env.os, std::env::consts::OS);
    assert_eq!(env.roots, vec![f.root.clone()]);
    assert_eq!(env.hostname, environment.hostname);
    assert_eq!(env.toolchains["git"].path, PathBuf::from(&git.path));
}

#[tokio::test]
async fn fr_x9n_node_serves_no_env_route() {
    let f = start().await;
    let response = reqwest::Client::new().get(format!("{}/env", f.base)).bearer_auth(TOKEN).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}
