//! The node API over the in-memory fake transport (SPEC FR-N1, FR-N3, FR-N5, FR-X9h): the same
//! routes and the same `NodeClient` API as over TCP, reached by peer id with no bearer token;
//! unknown and revoked peers are refused.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ember_node::api::Node;
use ember_network::node_proto::client::{ClientError, NodeClient};
use ember_node::config::NodeConfig;
use ember_network::node_proto::*;
use ember_platform::types::{Program, PtySize};
use ember_node::transport;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, Transport};

const TOKEN: &str = "test-token";

struct Fixture {
    net: MemNetwork,
    node_t: Transport,
    server_t: Transport,
    gate: PeerGate,
    client: NodeClient,
    /// The same node's loopback TCP listener, which keeps its bearer token.
    tcp_url: String,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp_url = format!("http://{}", tcp.local_addr().unwrap());
    tokio::spawn(ember_node::api::serve(tcp, node.clone()));

    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    // The node admits only the server.
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    tokio::spawn(transport::serve(&node_t, node, gate.clone()).unwrap());

    let client = NodeClient::over_transport(Dialer::new(server_t.clone()), node_t.peer_id());
    Fixture { net, node_t, server_t, gate, client, tcp_url, root, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut).await.expect("timed out")
}

/// The first health check (retried briefly, though the listener is registered synchronously).
async fn wait_up(c: &NodeClient) -> Health {
    for _ in 0..200 {
        if let Ok(h) = c.health().await {
            return h;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("node never came up over the transport");
}

#[tokio::test]
async fn http_and_websockets_work_over_the_transport() {
    let f = start().await;
    let h = within(wait_up(&f.client)).await;
    assert!(h.ok);
    assert!(f.client.peer().is_some());
    assert!(f.client.to_string().starts_with("peer:"));

    // A plain request. Files and commands run over the work wire, not this API
    // (tests/fr_x9j_file_work.rs, tests/fr_x9b_work_client.rs).
    let env = within(f.client.env()).await.unwrap();
    assert_eq!(env.roots, vec![f.root.clone()]);

    // Query strings survive the trip (terms listing).
    let none = within(f.client.terms(&TermListQuery { running: Some(true), ..Default::default() }))
        .await
        .unwrap();
    assert!(none.is_empty());
}

#[tokio::test]
async fn fr_x9h_the_transport_checks_no_bearer_token_and_loopback_tcp_still_does() {
    let f = start().await;
    within(wait_up(&f.client)).await;

    // The client over the transport sends no Authorization header; the allow-listed peer id is
    // the identity, so every route answers.
    let env = within(f.client.env()).await.unwrap();
    assert_eq!(env.roots, vec![f.root.clone()]);

    // The same node's loopback TCP listener refuses a wrong token and accepts its own.
    let wrong = NodeClient::new(&f.tcp_url, "wrong").unwrap();
    let e = within(wrong.env()).await.unwrap_err();
    assert!(matches!(e, ClientError::Api { status: 401, .. }), "{e:?}");
    let right = NodeClient::new(&f.tcp_url, TOKEN).unwrap();
    assert_eq!(within(right.env()).await.unwrap().roots, vec![f.root.clone()]);
}

fn term_req(root: &Path) -> TermCreateRequest {
    let mut env = std::collections::BTreeMap::new();
    env.insert("PS1".to_string(), "$ ".to_string());
    TermCreateRequest {
        program: Some(Program::Argv(vec!["/bin/sh".into()])),
        cwd: root.to_path_buf(),
        env,
        env_clear: false,
        size: Some(PtySize { rows: 24, cols: 80 }),
        origin: TermOrigin::IdeVscode,
        project: Some(root.display().to_string()),
        title: None,
        key: None,
        tags: Default::default(),
        session: None,
    }
}

#[tokio::test]
async fn terminal_attach_over_the_transport() {
    let f = start().await;
    within(wait_up(&f.client)).await;
    let created = within(f.client.term_create(&term_req(&f.root))).await.unwrap();
    let id = created.term.id.clone();
    let hello = TermHello {
        device: "transport-test".into(),
        kind: Some("test".into()),
        pid: None,
        size: Some(PtySize { rows: 24, cols: 80 }),
        active: true,
        read_only: false,
        snapshot: true,
    };
    let mut a = within(f.client.term_attach(&id, &hello)).await.unwrap();
    assert_eq!(a.term.id, id);
    a.tx.input(b"echo over-$((40+2))\n".to_vec()).await.unwrap();
    let mut out = String::new();
    within(async {
        while !out.contains("over-42") {
            match a.recv().await.unwrap() {
                Some(TermEvent::Output { data }) | Some(TermEvent::Snapshot { data, .. }) => {
                    out.push_str(&String::from_utf8_lossy(&data))
                }
                Some(TermEvent::Exit { .. }) | None => panic!("terminal ended: {out:?}"),
                Some(_) => {}
            }
        }
    })
    .await;
    let (tx, _rx) = a.into_split();
    tx.detach().await.unwrap();
    within(f.client.term_kill(&id, Some(9))).await.unwrap();
}

#[tokio::test]
async fn unknown_peers_are_refused_and_revocation_disconnects() {
    let f = start().await;
    within(wait_up(&f.client)).await;

    // A peer that is not on the node's allow-list cannot even read /health.
    let stranger = f.net.transport();
    let s = NodeClient::over_transport(Dialer::new(stranger), f.node_t.peer_id());
    assert!(within(s.health()).await.is_err());

    // A long-lived stream (a terminal attach) is cut when the server is revoked, and new
    // requests fail.
    let created = within(f.client.term_create(&term_req(&f.root))).await.unwrap();
    let hello = TermHello {
        device: "revocation-test".into(),
        kind: None,
        pid: None,
        size: None,
        active: false,
        read_only: true,
        snapshot: false,
    };
    let mut attached = within(f.client.term_attach(&created.term.id, &hello)).await.unwrap();
    assert_eq!(f.gate.revoke(&f.server_t.peer_id()), 1);
    let ended = within(async {
        while let Ok(Some(_)) = attached.recv().await {}
    });
    ended.await;
    assert!(within(f.client.health()).await.is_err());

    // Re-allowing restores access.
    f.gate.allow(f.server_t.peer_id());
    within(wait_up(&f.client)).await;
    within(f.client.term_kill(&created.term.id, Some(9))).await.unwrap();
}

#[tokio::test]
async fn deadlines_bound_requests_over_the_transport() {
    let f = start().await;
    within(wait_up(&f.client)).await;

    // A deadline does not get in the way of a healthy node. `/health` answers at once; `/env`
    // probes the installed tools and can take longer than 5 s on a loaded CI runner.
    let bounded = f.client.clone().with_deadline(Duration::from_secs(5));
    assert_eq!(bounded.deadline(), Some(Duration::from_secs(5)));
    assert!(within(bounded.health()).await.unwrap().ok);

    // A peer that accepts streams for the node service but never answers.
    let stuck = f.net.transport();
    let mut listener = stuck.listen(ember_network::node_proto::NODE_SERVICE).unwrap();
    let held = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let h = held.clone();
    tokio::spawn(async move {
        while let Some(conn) = listener.accept().await {
            let h = h.clone();
            tokio::spawn(async move {
                while let Ok(s) = conn.accept_bi().await {
                    h.lock().unwrap().push(s);
                }
            });
        }
    });
    let dialer = Dialer::new(f.server_t.clone());
    let unbounded = NodeClient::over_transport(dialer, stuck.peer_id());
    assert!(tokio::time::timeout(Duration::from_millis(300), unbounded.health()).await.is_err(), "no deadline: waits");

    let bounded = unbounded.with_deadline(Duration::from_millis(200));
    let started = std::time::Instant::now();
    let e = within(bounded.env()).await.unwrap_err();
    assert!(matches!(e, ClientError::Timeout(d) if d == Duration::from_millis(200)), "{e:?}");
    assert!(e.is_timeout() && e.is_transport());
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    drop(held);
}
