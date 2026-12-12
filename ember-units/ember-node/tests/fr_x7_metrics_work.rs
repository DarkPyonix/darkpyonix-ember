//! The node samples its computer as metrics work on the work wire (SPEC `FR-X7`).

use std::time::Duration;

use ember_network::transport::{mem::MemNetwork, Dialer, PeerGate, Transport};
use ember_network::work::client::WorkClient;
use ember_node::api::Node;
use ember_node::config::NodeConfig;

const TOKEN: &str = "test-token";

struct Fixture {
    work: WorkClient,
    _node_transport: Transport,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root])).unwrap();
    let net = MemNetwork::new();
    let (server, node_transport) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server.peer_id()]);
    gate.attach(&node_transport);
    tokio::spawn(ember_node::work::serve(&node_transport, node, gate).unwrap());
    let work = WorkClient::new(Dialer::new(server), node_transport.peer_id());
    Fixture { work, _node_transport: node_transport, _net: net, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    // The first sample waits for the CPU counters; a loaded runner is slow.
    tokio::time::timeout(Duration::from_secs(90), fut).await.expect("timed out")
}

#[tokio::test]
async fn fr_x7_metrics_work_answers_one_sample_with_at_most_top_processes() {
    let f = start().await;
    let s = within(f.work.metrics(Some(3))).await.unwrap();
    assert!(!s.cpu.cores.is_empty());
    assert!(s.memory.as_ref().is_some_and(|m| m.total_bytes > 0));
    assert!(s.processes.len() <= 3);
    assert!(s.process_count > 0);
    assert_eq!(s.gpu.devices.is_empty(), s.gpu.reason.is_some());
    assert!(s.sessions.is_empty(), "the node does not know the sessions");

    // Without `top` the default list length applies, and `top` is capped.
    let default = within(f.work.metrics(None)).await.unwrap();
    assert!(default.processes.len() <= 20);
    let big = within(f.work.metrics(Some(100_000))).await.unwrap();
    assert!(big.processes.len() <= 200);
    let none = within(f.work.metrics(Some(0))).await.unwrap();
    assert!(none.processes.is_empty());
}

