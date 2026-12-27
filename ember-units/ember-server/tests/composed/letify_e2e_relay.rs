//! SPEC FR-N2 and FR-N5: client and node traffic crosses the main server relay.

use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use ember_node::api::Node;
use ember_network::work::{FsRead, FsWrite, SERVICE};
use ember_node::config::NodeConfig;
use ember_server::transport::with_main_server_roles;
use ember_network::transport::{LetifyConfig, MemorySignalHub, PathState, RelayConfig, SecretKey};
use ember_network::{Network, NetworkConfig};

#[tokio::test(flavor = "multi_thread")]
async fn fr_n2_client_node_traffic_relayed_through_main_server() {
    let signals = MemorySignalHub::new();
    let node_key = SecretKey::generate();
    let client_key = SecretKey::generate();
    let node_id = node_key.peer_id();
    let client_id = client_key.peer_id();

    let relay_role = LetifyConfig {
        relay_listen: Some("127.0.0.1:0".parse().unwrap()),
        qad_listen: Some("127.0.0.1:0".parse().unwrap()),
        ..LetifyConfig::default()
    };
    let server = Network::start(NetworkConfig {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        letify: with_main_server_roles(relay_role, 0),
        ..NetworkConfig::new(SecretKey::generate())
    })
    .await
    .unwrap();
    server.gate().set_allowed([node_id, client_id]);
    let relay_url = server.local_addr().relays.into_iter().next().expect("main server relay URL");

    // Reserve both advertised ports without accepting connections, blocking direct sessions.
    let blocked_node = TcpListener::bind("127.0.0.1:0").unwrap();
    let blocked_client = TcpListener::bind("127.0.0.1:0").unwrap();
    let relay = RelayConfig::Custom(vec![relay_url]);
    let letify = |key: &SecretKey, blocked: SocketAddr| LetifyConfig {
        signal: Some(signals.channel(key.peer_id())),
        advertise: vec![blocked],
        connect_timeout: Duration::from_secs(20),
        ..LetifyConfig::default()
    };
    let node_network = Network::start(NetworkConfig {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        relay: Some(relay.clone()),
        letify: letify(&node_key, blocked_node.local_addr().unwrap()),
        ..NetworkConfig::new(node_key)
    })
    .await
    .unwrap();
    let client_letify = letify(&client_key, blocked_client.local_addr().unwrap());
    let client = Network::start(NetworkConfig {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        relay: Some(relay),
        letify: client_letify,
        ..NetworkConfig::new(client_key)
    })
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let node = Node::new(NodeConfig::new("node-token", vec![root.clone()])).unwrap();
    node_network.gate().allow(client_id);
    let work_task = tokio::spawn(ember_node::work::serve(&node_network, node).unwrap());

    let addr = node_network.local_addr();
    let work = client.work(addr.clone());
    tokio::time::timeout(Duration::from_secs(30), async {
        assert_eq!(work.describe_now().await.unwrap().os, std::env::consts::OS);
        // 2 MiB of file data over the work wire's bulk streams (FR-X9j, FR-X9g).
        let path = root.join("relay.txt").display().to_string();
        let data = vec![42u8; 2 << 20];
        work.fs_write(FsWrite { path: path.clone(), ..Default::default() }, &data).await.unwrap();
        assert_eq!(work.fs_read(FsRead { path, offset: 0, len: None, hash: false }).await.unwrap().data, data);
        let conn = client.connection(&addr, SERVICE).await.unwrap();
        assert!(matches!(conn.path_state(), PathState::Relayed { .. }), "expected relayed path, got {}", conn.path_state());
    })
    .await
    .expect("relayed node operations timed out");

    client.close().await;
    node_network.close().await;
    server.close().await;
    work_task.abort();
}
