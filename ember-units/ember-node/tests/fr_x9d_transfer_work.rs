//! The node's file receiver as transfer work (SPEC `FR-X9d` criterion 5, `FR-F13`, `FR-F15`,
//! `FR-F16`): a real node over the in-memory transport, through the server's work client.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, Transport};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::{transfer_offered, RefusalCode, TransferFile, TransferOffer, TransferStatus, MAX_CHUNK};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::transfers::ReceivePolicy;
use ember_node::work as node_work;
use sha2::{Digest, Sha256};

struct Fixture {
    client: WorkClient,
    node: Node,
    state: PathBuf,
    _node_t: Transport,
    _server_t: Transport,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn start(receive: ReceivePolicy) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, state) = (base.join("root"), base.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig { state_dir: Some(state.clone()), receive, ..NodeConfig::new("test-token", vec![root]) }).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node.clone(), gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    Fixture { client, node, state, _node_t: node_t, _server_t: server_t, _net: net, _dir: dir }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

fn hex256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Bytes that do not repeat within a chunk, so a chunk out of place shows.
fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + i / 251) % 256) as u8).collect()
}

fn offer(name: &str, size: u64, sha256: Option<String>, owner: bool) -> TransferOffer {
    TransferOffer { from: "MacBook".into(), peer_id: None, files: vec![TransferFile { name: name.into(), size, sha256 }], owner }
}

fn code<T: std::fmt::Debug>(result: Result<T, WorkError>) -> RefusalCode {
    match result {
        Err(error @ WorkError::Refused { .. }) => error.code().unwrap(),
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn fr_x9d_a_node_receives_a_transfer_as_work() {
    let f = start(ReceivePolicy::Owner).await;
    // Larger than three chunks of the wire, so one write arrives in several FileChunk inputs.
    let data = payload(3 * MAX_CHUNK + 1234);
    let kind = within(f.client.transfer_offer(offer("film.mov", data.len() as u64, Some(hex256(&data)), true))).await.unwrap();
    let transfer_offered::Kind::Accepted(row) = kind else { panic!("an owner offer is accepted at once: {kind:?}") };
    assert!(row.id.starts_with("tr-"));
    assert_eq!(row.state, TransferStatus::Sending as i32);
    let id = row.id;

    // Write half, as a sender does before a dropped connection, then ask where to continue.
    let half = data.len() / 2;
    let written = within(f.client.transfer_write(&id, 0, 0, &data[..half])).await.unwrap();
    assert_eq!(written.done, half as u64);
    assert_eq!(within(f.client.transfer_resume_offset(&id, 0)).await.unwrap(), half as u64);

    // A write that does not continue at the committed offset changes nothing.
    assert_eq!(code(within(f.client.transfer_write(&id, 0, 0, &data[..10])).await), RefusalCode::Conflict);
    assert_eq!(within(f.client.transfer_resume_offset(&id, 0)).await.unwrap(), half as u64);

    within(f.client.transfer_write(&id, 0, half as u64, &data[half..])).await.unwrap();
    let stored = within(f.client.transfer_complete(&id)).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].sha256, hex256(&data));
    let path = f.state.join("received/film.mov");
    assert_eq!(std::fs::read(&path).unwrap(), data);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o644);
    }

    let state = within(f.client.transfer_state()).await.unwrap();
    assert!(state.transfers.is_empty());
    assert_eq!(state.received[0].name, "film.mov");
    assert_eq!(state.history[0].id, id);
    within(f.client.transfer_clear_history()).await.unwrap();
    assert!(within(f.client.transfer_state()).await.unwrap().history.is_empty());
    assert!(path.exists(), "clearing the history keeps the files");
}

#[tokio::test]
async fn fr_x9d_a_wrong_whole_file_hash_stores_nothing() {
    let f = start(ReceivePolicy::Owner).await;
    let data = payload(1000);
    let kind = within(f.client.transfer_offer(offer("a.bin", 1000, Some(hex256(b"not the file")), true))).await.unwrap();
    let transfer_offered::Kind::Accepted(row) = kind else { panic!("{kind:?}") };
    within(f.client.transfer_write(&row.id, 0, 0, &data)).await.unwrap();
    let refused = within(f.client.transfer_complete(&row.id)).await;
    assert!(matches!(&refused, Err(WorkError::Refused { message, .. }) if message.contains("SHA-256 mismatch")), "{refused:?}");
    assert_eq!(code(refused), RefusalCode::BadRequest);
    assert!(!f.state.join("received/a.bin").exists());
}

#[tokio::test]
async fn fr_x9d_receiver_refusals_are_typed() {
    // An offer without the owner mark waits; it is answered through work.
    let f = start(ReceivePolicy::Owner).await;
    let kind = within(f.client.transfer_offer(offer("a", 1, None, false))).await.unwrap();
    let transfer_offered::Kind::Offered(pending) = kind else { panic!("{kind:?}") };
    assert_eq!(code(within(f.client.transfer_write(&pending.id, 0, 0, b"x")).await), RefusalCode::NotFound);
    let record = within(f.client.transfer_decline(&pending.id)).await.unwrap();
    assert_eq!(record.id, pending.id);
    assert_eq!(code(within(f.client.transfer_accept(&pending.id)).await), RefusalCode::NotFound);
    assert_eq!(code(within(f.client.transfer_cancel("tr-unknown")).await), RefusalCode::NotFound);

    // Too little free space, before any byte.
    f.node.transfers().set_free_space(Arc::new(|_| Some(0)));
    let refused = within(f.client.transfer_offer(offer("a", 5, None, true))).await;
    assert!(matches!(&refused, Err(WorkError::Refused { message, .. }) if message.contains("NoSpace")), "{refused:?}");
    assert_eq!(code(refused), RefusalCode::NoSpace);

    // Receive mode off.
    let off = start(ReceivePolicy::Off).await;
    let refused = within(off.client.transfer_offer(offer("a", 1, None, true))).await;
    assert!(matches!(&refused, Err(WorkError::Refused { message, .. }) if message.contains("ReceiveOff")), "{refused:?}");
    assert_eq!(code(refused), RefusalCode::ReceiveOff);

    // A node without a state folder receives nothing.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bare = Node::new(NodeConfig::new("test-token", vec![root])).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, bare, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    assert_eq!(code(within(client.transfer_state()).await), RefusalCode::Conflict);
}

#[tokio::test]
async fn fr_x9d_node_router_has_no_transfer_http_route() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let cfg = NodeConfig { state_dir: Some(base.join("state")), ..NodeConfig::new("test-token", vec![base.clone()]) };
    let node = Node::new(cfg).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ember_node::api::serve(listener, node));
    let http = reqwest::Client::new();
    let get = http.get(format!("http://{address}/transfers")).bearer_auth("test-token").send().await.unwrap();
    let offer = http
        .post(format!("http://{address}/transfers/offers"))
        .bearer_auth("test-token")
        .json(&serde_json::json!({ "from": "MacBook", "files": [{ "name": "a", "size": 1 }] }))
        .send()
        .await
        .unwrap();
    server.abort();
    assert_eq!(get.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(offer.status(), reqwest::StatusCode::NOT_FOUND);
}
