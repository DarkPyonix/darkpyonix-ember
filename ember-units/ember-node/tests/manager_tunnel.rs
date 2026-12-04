//! A node's DarkPyonix manager is reached from another machine over the work wire (SPEC
//! `FR-X12`, D62): a loopback port there carries each connection over one `ManagerOpen` tunnel,
//! and the manager's own token auth is unchanged.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ember_network::transport::{mem::MemNetwork, Dialer, PeerGate, Transport};
use ember_network::work::client::{ManagerForward, WorkClient};
use ember_network::work::RefusalCode;
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::editor_manager::{EditorRelays, ManagerSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const NODE_TOKEN: &str = "node-token";
const MANAGER_TOKEN: &str = "manager-master-token";

struct Fixture {
    work: WorkClient,
    _node: Transport,
    _net: MemNetwork,
}

fn node(source: ManagerSource) -> Fixture {
    let cfg = NodeConfig::new(NODE_TOKEN, vec![std::env::temp_dir()]);
    let node = Node::with_editor(cfg, Arc::new(EditorRelays::new(source))).unwrap();
    let net = MemNetwork::new();
    let (remote, server) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server.peer_id()]);
    gate.attach(&remote);
    tokio::spawn(ember_node::work::serve(&remote, node, gate).unwrap());
    let work = WorkClient::new(Dialer::new(server), remote.peer_id());
    Fixture { work, _node: remote, _net: net }
}

/// A manager stand-in: reads a whole request (the client half-closes after it), answers 200
/// with the request's length when it carries the manager's Bearer token, else 401.
async fn manager() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                if stream.read_to_end(&mut request).await.is_err() {
                    return;
                }
                let request = String::from_utf8_lossy(&request);
                let bearer = format!("authorization: bearer {MANAGER_TOKEN}\r\n");
                let answer = if request.to_ascii_lowercase().contains(&bearer) {
                    let body = format!("{{\"received\":{}}}", request.len());
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

/// Sends `request` to `addr`, half-closes, and reads the whole answer.
async fn exchange(addr: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    String::from_utf8(answer).unwrap()
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut).await.expect("timed out")
}

fn get(token: Option<&str>) -> String {
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    format!("GET /api/kernels HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Connection: close\r\n\r\n")
}

#[tokio::test]
async fn fr_x12_loopback_port_reaches_the_nodes_manager_with_its_own_token() {
    let manager = manager().await;
    let fixture = node(ManagerSource::fixed(format!("http://{manager}"), MANAGER_TOKEN));
    let forward = ManagerForward::bind(fixture.work.clone(), 0).await.unwrap();
    assert!(forward.local_addr().ip().is_loopback());
    within(async {
        let request = get(Some(MANAGER_TOKEN));
        let answer = exchange(forward.local_addr(), &request).await;
        let body = format!("{{\"received\":{}}}", request.len());
        assert_eq!(answer, format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()));

        // The node does not add its copy of the manager token: without one the manager refuses.
        let answer = exchange(forward.local_addr(), &get(None)).await;
        assert_eq!(answer, "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
        let answer = exchange(forward.local_addr(), &get(Some(NODE_TOKEN))).await;
        assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");
    })
    .await;
}

#[tokio::test]
async fn fr_x12_node_without_a_manager_refuses_the_tunnel() {
    let fixture = node(ManagerSource::none());
    let Err(error) = within(fixture.work.open_manager()).await else { panic!("expected a refusal") };
    assert_eq!(error.code(), Some(RefusalCode::ManagerNotInstalled));
}

#[tokio::test]
async fn fr_x12_closed_manager_port_refuses_the_tunnel() {
    // A port that was free a moment ago and has no listener now.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let fixture = node(ManagerSource::fixed(format!("http://{closed}"), MANAGER_TOKEN));
    let Err(error) = within(fixture.work.open_manager()).await else { panic!("expected a refusal") };
    assert_eq!(error.code(), Some(RefusalCode::ManagerUnreachable));
}
