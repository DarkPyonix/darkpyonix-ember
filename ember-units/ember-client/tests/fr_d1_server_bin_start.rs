//! SPEC FR-D1: how the client's tests start the real server binary (`tests/server_bin/`). A free
//! port is picked before the server binds it, so another program can take it in between; the server
//! then ends at once, and the tests must neither wait for it nor fail for it.

use crate::server_bin;

use std::time::{Duration, Instant};

/// Well under the time a started server gets to answer.
const AT_ONCE: Duration = Duration::from_secs(10);

/// The ports are the HTTP port and the transport's, in this order.
async fn starts_when_taken(taken: usize) {
    if server_bin::binary().is_none() {
        return;
    }
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let held = other.local_addr().unwrap().port();
    let mut asked = 0;
    let begun = Instant::now();
    let server = server_bin::start_on(server_bin::transport_options(), || {
        asked += 1;
        if asked == taken { held } else { server_bin::free_port() }
    })
    .await
    .unwrap();
    assert!(begun.elapsed() < AT_ONCE, "{:?}", begun.elapsed());
    assert_ne!(server.addr.port(), held);
    assert_ne!(server.transport.unwrap().port(), held);
    let answer = server.request(reqwest::Method::GET, "/api/projects").send().await.unwrap();
    assert!(answer.status().is_success(), "{}", answer.status());
}

#[tokio::test]
async fn fr_d1_a_taken_http_port_is_replaced() {
    starts_when_taken(1).await;
}

#[tokio::test]
async fn fr_d1_a_taken_transport_port_is_replaced() {
    starts_when_taken(2).await;
}

#[tokio::test]
async fn fr_d1_a_server_that_ends_at_start_fails_the_test_at_once() {
    if server_bin::binary().is_none() {
        return;
    }
    let mut options = server_bin::transport_options();
    options.env.push(("EMBER_TRANSPORT_LISTEN".into(), "no address".into()));
    let begun = Instant::now();
    let failed = tokio::spawn(server_bin::start(options)).await.err().expect("it cannot start");
    assert!(failed.is_panic());
    assert!(begun.elapsed() < AT_ONCE, "{:?}", begun.elapsed());
}
