//! The node describes its computer as `Describe` work on the work wire (SPEC `FR-X9n`), and
//! announces its OS and the kinds of work it takes there (SPEC `FR-X10a`).

use std::path::PathBuf;
use std::time::Duration;

use ember_network::transport::{mem::MemNetwork, Dialer, PeerGate, Transport};
use ember_network::work::client::WorkClient;
use ember_node::api::Node;
use ember_node::config::NodeConfig;

const TOKEN: &str = "test-token";

struct Fixture {
    work: WorkClient,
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
    let net = MemNetwork::new();
    let (server, node_transport) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server.peer_id()]);
    gate.attach(&node_transport);
    tokio::spawn(ember_node::work::serve(&node_transport, node, gate).unwrap());
    let work = WorkClient::new(Dialer::new(server), node_transport.peer_id());
    Fixture { work, root, _node_transport: node_transport, _net: net, _dir: dir }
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

/// FR-X10a: the description, asked anew for the server's health probe, names the OS, its name and
/// version where the node can read them, the architecture and `common_agent`, and nothing else.
#[tokio::test]
async fn fr_x10a_describe_announces_the_os_and_kinds() {
    let f = start().await;
    let description = within(f.work.describe_now()).await.unwrap();
    assert_eq!(description.os, std::env::consts::OS);
    assert_eq!(description.arch, std::env::consts::ARCH);
    assert_eq!(description.kinds, vec![ember_network::work::NodeKind::CommonAgent as i32]);
    let (os_name, os_version) = ember_platform::machine::os_name_version();
    assert_eq!((description.os_name.clone(), description.os_version.clone()), (os_name, os_version));
    if ember_platform::os::current() == ember_platform::os::Os::MacOs {
        assert_eq!(description.os_name.as_deref(), Some("macOS"));
    }
    assert!(description.environment.is_none(), "a plain Describe carries no environment");
}
