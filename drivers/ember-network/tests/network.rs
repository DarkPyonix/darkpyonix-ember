//! The driver's one type for a unit, `Network` (SPEC FR-D2), on the in-memory network: its
//! listener hands out admitted peers only, and nobody is admitted until the unit names them.

use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{BiStream, PeerAddr, SecretKey, TransportError};
use ember_network::Network;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SERVICE: &str = "network-test/1";

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), fut).await.expect("timed out")
}

/// Answers every stream of every admitted connection with what it read.
fn echo(network: &Network) {
    let mut listener = network.listen(SERVICE).unwrap();
    tokio::spawn(async move {
        while let Some(conn) = listener.accept().await {
            tokio::spawn(async move {
                while let Ok(mut stream) = conn.accept_bi().await {
                    let mut said = Vec::new();
                    if stream.read_to_end(&mut said).await.is_ok() {
                        let _ = stream.write_all(&said).await;
                        let _ = stream.shutdown().await;
                    }
                }
            });
        }
    });
}

async fn say(from: &Network, to: &Network, text: &str) -> Result<String, String> {
    let mut stream: BiStream =
        from.open(&PeerAddr::new(to.peer_id()), SERVICE).await.map_err(|e| e.to_string())?;
    stream.write_all(text.as_bytes()).await.map_err(|e| e.to_string())?;
    stream.shutdown().await.map_err(|e| e.to_string())?;
    let mut back = String::new();
    stream.read_to_string(&mut back).await.map_err(|e| e.to_string())?;
    // A refused connection may end the stream cleanly, with nothing read.
    if back.is_empty() { Err("closed without an answer".into()) } else { Ok(back) }
}

/// FR-D2 (2): a unit's listener serves a peer its gate admits, and refuses any other.
#[tokio::test]
async fn fr_d2_only_an_admitted_peer_reaches_the_listener() {
    let net = MemNetwork::new();
    let (unit, peer, stranger) = (Network::in_memory(&net), Network::in_memory(&net), Network::in_memory(&net));
    unit.gate().allow(peer.peer_id());
    echo(&unit);

    assert_eq!(within(say(&peer, &unit, "hello")).await.unwrap(), "hello");
    assert!(within(say(&stranger, &unit, "hello")).await.is_err());
    assert_eq!(unit.gate().live_connections(&stranger.peer_id()), 0);

    // The refusal does not end the listener, and a later permission is enough.
    unit.gate().allow(stranger.peer_id());
    assert_eq!(within(say(&stranger, &unit, "again")).await.unwrap(), "again");
}

/// FR-D2: a new network admits nobody, so a unit that forgets to name its peers serves no one.
#[tokio::test]
async fn fr_d2_a_new_network_admits_nobody() {
    let net = MemNetwork::new();
    let (unit, peer) = (Network::in_memory(&net), Network::in_memory(&net));
    assert_eq!(unit.gate().allowed(), Some(Vec::new()), "a closed list, not an open gate");
    echo(&unit);
    assert!(within(say(&peer, &unit, "hello")).await.is_err());
}

/// FR-N3 through the driver: revoking a peer closes its connections and refuses new ones.
#[tokio::test]
async fn fr_d2_revoking_a_peer_cuts_it_off() {
    let net = MemNetwork::new();
    let (unit, peer) = (Network::in_memory(&net), Network::in_memory(&net));
    unit.gate().allow(peer.peer_id());
    echo(&unit);
    within(say(&peer, &unit, "hello")).await.unwrap();

    assert_eq!(unit.gate().revoke(&peer.peer_id()), 1);
    assert!(within(say(&peer, &unit, "hello")).await.is_err());
}

/// A service has one listener, and an identity given by the caller is the network's identity.
#[tokio::test]
async fn fr_d2_one_listener_per_service_and_a_given_key() {
    let key = SecretKey::generate();
    let unit = Network::in_memory_with_key(&MemNetwork::new(), key.clone());
    assert_eq!(unit.peer_id(), key.peer_id());
    let first = unit.listen(SERVICE).unwrap();
    assert!(matches!(unit.listen(SERVICE), Err(TransportError::AlreadyListening(_))));
    drop(first);
    unit.listen(SERVICE).unwrap();
}

/// FR-D2: a peer that is removed loses the connection opened to it. Adding a peer to open
/// connections to does not admit it.
#[tokio::test]
async fn fr_d2_removing_a_peer_closes_the_connection_opened_to_it() {
    let net = MemNetwork::new();
    let (unit, peer) = (Network::in_memory(&net), Network::in_memory(&net));
    peer.gate().allow(unit.peer_id());
    echo(&peer);
    let addr = PeerAddr::new(peer.peer_id());
    unit.add_peer(&addr);
    assert!(!unit.gate().is_allowed(&peer.peer_id()));

    let conn = within(unit.connection(&addr, SERVICE)).await.unwrap();
    unit.remove_peer(&peer.peer_id());
    within(conn.closed()).await;
}
