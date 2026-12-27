//! SPEC FR-N1 and FR-N5: the server reaches a real node over letify on loopback.

use std::time::Duration;

use ember_node::api::Node;
use ember_network::work::{exec_event, exec_start, ExecStart, FsRead, FsWrite, SERVICE};
use ember_node::config::NodeConfig;
use ember_network::transport::SecretKey;
use ember_network::{Network, NetworkConfig};

/// A network of its own on a loopback port.
async fn on_loopback() -> Network {
    let config =
        NetworkConfig { listen: Some("127.0.0.1:0".parse().unwrap()), ..NetworkConfig::new(SecretKey::generate()) };
    Network::start(config).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_n1_server_node_over_real_letify_transport() {
    let (server, node_network) = (on_loopback().await, on_loopback().await);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let node = Node::new(NodeConfig::new("node-token", vec![root.clone()])).unwrap();
    node_network.gate().allow(server.peer_id());
    let work_task = tokio::spawn(ember_node::work::serve(&node_network, node).unwrap());

    let addr = node_network.local_addr();
    let work = server.work(addr.clone());
    tokio::time::timeout(Duration::from_secs(20), async {
        // The node's description (FR-X10a).
        assert_eq!(work.describe_now().await.unwrap().os, std::env::consts::OS);
        // A file over the work wire (FR-X9j).
        let path = root.join("hello.txt").display().to_string();
        work.fs_write(FsWrite { path: path.clone(), ..Default::default() }, b"over letify").await.unwrap();
        let read = work.fs_read(FsRead { path, offset: 0, len: None, hash: false }).await.unwrap();
        assert_eq!(read.data, b"over letify");
        // A command over the work wire (FR-X9b).
        let start = ExecStart {
            program: Some(exec_start::Program::Shell("printf 'node-42'".into())),
            cwd: root.display().to_string(),
            ..Default::default()
        };
        let (_, mut events) = work.exec(start).await.unwrap().into_split();
        let mut stdout = Vec::new();
        let status = loop {
            match events.recv().await.unwrap().expect("an event before the exit") {
                exec_event::Kind::Stdout(out) => stdout.extend(out.data),
                exec_event::Kind::Exit(status) => break status,
                exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
                _ => {}
            }
        };
        assert_eq!(stdout, b"node-42");
        assert_eq!(status.code, Some(0));
        let conn = server.connection(&addr, SERVICE).await.unwrap();
        assert!(conn.path_state().is_direct(), "expected direct TCP, got {}", conn.path_state());
    })
    .await
    .expect("node operations timed out");

    server.close().await;
    node_network.close().await;
    work_task.abort();
}
