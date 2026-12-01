//! Egress work carries SOCKS5 CONNECT, preserves half-close and enforces node policy.

use std::net::SocketAddr;
use std::time::Duration;

use ember_node::api::{self, Node};
use ember_network::transport::{mem::MemNetwork, Dialer, PeerGate, Transport};
use ember_network::work::{client::{PipeIo, WorkClient}, RefusalCode};
use ember_node::config::NodeConfig;
use ember_network::work::socks5::{client_connect, reply, Target};
use ember_node::egress::EgressPolicy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "egress-token";

struct Fixture {
    work: WorkClient,
    base: String,
    _node: Transport,
    _net: MemNetwork,
}

async fn node(policy: EgressPolicy) -> Fixture {
    let dir = std::env::temp_dir();
    let mut cfg = NodeConfig::new(TOKEN, vec![dir]);
    cfg.egress = policy;
    let node = Node::new(cfg).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let net = MemNetwork::new();
    let (remote, server) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server.peer_id()]);
    gate.attach(&remote);
    tokio::spawn(ember_node::work::serve(&remote, node.clone(), gate).unwrap());
    let work = WorkClient::new(Dialer::new(server), remote.peer_id());
    tokio::spawn(api::serve(listener, node));
    Fixture { work, base, _node: remote, _net: net }
}

/// Echoes everything, then closes its write side once the client half-closed.
async fn echo() -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
                let _ = w.shutdown().await;
            });
        }
    });
    addr
}

async fn egress_stream(client: &WorkClient) -> PipeIo {
    client.open_egress().await.unwrap().into_io()
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut).await.expect("timed out")
}

#[tokio::test]
async fn fr_x6_egress_work_preserves_bytes_and_half_close() {
    let fixture = node(EgressPolicy::default()).await;
    let target = echo().await;
    let client = fixture.work;
    within(async {
        // IPv4 CONNECT, data both ways.
        let mut s = egress_stream(&client).await;
        assert_eq!(client_connect(&mut s, &Target::Ip(target), None).await.unwrap(), reply::SUCCEEDED);
        s.write_all(b"hello through the node").await.unwrap();
        let mut got = vec![0u8; 22];
        s.read_exact(&mut got).await.unwrap();
        assert_eq!(got, b"hello through the node");

        // Half-close: our EOF reaches the target, the target's EOF comes back, the rest arrives.
        s.write_all(b"tail").await.unwrap();
        s.shutdown().await.unwrap();
        let mut rest = Vec::new();
        s.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"tail");

        // Domain CONNECT, resolved on the node.
        let mut s = egress_stream(&client).await;
        let t = Target::Domain("localhost".into(), target.port());
        assert_eq!(client_connect(&mut s, &t, None).await.unwrap(), reply::SUCCEEDED);
        s.write_all(b"x").await.unwrap();
        let mut one = [0u8; 1];
        s.read_exact(&mut one).await.unwrap();
        assert_eq!(&one, b"x");
    })
    .await;
}

#[tokio::test]
async fn fr_x6_disabled_or_denied_egress_and_no_http_route() {
    let fixture = node(EgressPolicy::with_deny_list("loopback").unwrap()).await;
    let target = echo().await;
    let response = reqwest::Client::new().get(format!("{}/egress", fixture.base))
        .bearer_auth(TOKEN).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    within(async {
        let mut s = egress_stream(&fixture.work).await;
        assert_eq!(client_connect(&mut s, &Target::Ip(target), None).await.unwrap(), reply::NOT_ALLOWED);
    }).await;

    let off = node(EgressPolicy { enabled: false, deny: Vec::new() }).await;
    let Err(error) = off.work.open_egress().await else { panic!("expected refusal") };
    assert_eq!(error.code(), Some(RefusalCode::ForbiddenPath));
}
