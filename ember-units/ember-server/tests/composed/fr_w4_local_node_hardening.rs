//! FR-W4 (#474): follow-ups of the local node review. The token is 32 random bytes, a WebSocket
//! upgrade on the loopback listener needs the Bearer token whatever the Origin, a terminal attach
//! (work in memory, FR-X9b) in flight outlives the dropped `Computers` (the listener closes), and
//! an attach aborted half way leaves the session usable. Terminals are real core keepers (FR-P9).
#![cfg(unix)]

#[path = "compose/mod.rs"]
mod compose;

use std::sync::Arc;
use std::time::Duration;

use compose::local_node::new_token;
use ember_network::work::client::TermAttachment;
use ember_network::work::{term_create, term_event, term_input, Argv, PtySize, TermAttach, TermCreate, TermOrigin, TermState};
use ember_platform::test_support::CoreKeepers;
use ember_server::computers::{self, Computers, Registry};
use ember_server::store::Store;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn computers(keepers: &CoreKeepers) -> Arc<Computers> {
    compose::composed_with_keepers(
        Computers::new(Registry::new(Arc::new(Store::open_in_memory().unwrap())), computers::default_connector()),
        Default::default(),
        keepers,
    )
}

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("timed out")
}

fn create_req() -> TermCreate {
    let home = std::env::var("HOME").expect("HOME is set");
    let mut env = std::collections::HashMap::new();
    env.insert("PS1".to_string(), "$ ".to_string());
    TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: vec!["/bin/sh".into()] })),
        cwd: home.clone(),
        env,
        size: Some(PtySize { rows: 24, cols: 80 }),
        origin: TermOrigin::IdeEmber as i32,
        project: Some(home),
        ..Default::default()
    }
}

fn hello(id: &str) -> TermAttach {
    TermAttach { id: id.into(), device: "t".into(), kind: Some("test".into()), active: true, ..Default::default() }
}

/// Type `line` every 3 s until `needle` shows up (a starting shell can drop early input).
async fn type_until(a: &mut TermAttachment, line: &str, needle: &str) {
    let mut out = String::new();
    loop {
        a.sender().input(line.as_bytes()).await.unwrap();
        let round = tokio::time::Instant::now() + Duration::from_secs(3);
        while !out.contains(needle) {
            match tokio::time::timeout_at(round, a.recv()).await {
                Err(_) => break,
                Ok(Ok(Some(term_event::Kind::Output(output)))) => out.push_str(&String::from_utf8_lossy(&output.data)),
                Ok(Ok(Some(term_event::Kind::Snapshot(snapshot)))) => out.push_str(&String::from_utf8_lossy(&snapshot.data)),
                Ok(Ok(Some(_))) => {}
                Ok(other) => panic!("attachment ended waiting for {needle:?}: {other:?}; output {out:?}"),
            }
        }
        if out.contains(needle) {
            return;
        }
    }
}

#[test]
fn fr_w4_local_node_token_is_32_random_bytes() {
    let a = new_token().unwrap();
    let b = new_token().unwrap();
    assert_eq!(a.len(), 64, "{a}");
    assert!(a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{a}");
    assert_ne!(a, b);
}

#[tokio::test]
async fn fr_w4_local_node_websocket_upgrade_needs_the_token_whatever_the_origin() {
    let keepers = CoreKeepers::new();
    within(async {
        let c = computers(&keepers);
        c.local_node_client().unwrap();
        let addr = compose::local_addr(&c).unwrap();
        // The listener's one WebSocket route; terminals, jobs and node events have none
        // (FR-X9b, FR-X9m).
        let url = format!("ws://{addr}/exec-server");

        let status = |r: Result<_, tokio_tungstenite::tungstenite::Error>| match r {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => resp.status().as_u16(),
            Err(e) => panic!("unexpected error {e:?}"),
            Ok(_) => panic!("the upgrade must be refused"),
        };
        // No token.
        assert_eq!(status(tokio_tungstenite::connect_async(url.as_str()).await.map(drop)), 401);
        // A foreign Origin (a web page) without the token: a browser cannot add Authorization to
        // a WebSocket upgrade, so the token alone is the gate.
        let mut req = url.as_str().into_client_request().unwrap();
        req.headers_mut().insert("Origin", "https://evil.example".parse().unwrap());
        assert_eq!(status(tokio_tungstenite::connect_async(req).await.map(drop)), 401);
        // A foreign Origin with a wrong token.
        let mut req = url.as_str().into_client_request().unwrap();
        req.headers_mut().insert("Origin", "https://evil.example".parse().unwrap());
        req.headers_mut().insert("Authorization", "Bearer local".parse().unwrap());
        assert_eq!(status(tokio_tungstenite::connect_async(req).await.map(drop)), 401);
    })
    .await;
}

#[tokio::test]
async fn fr_w4_local_node_attach_in_flight_outlives_dropped_computers() {
    let keepers = CoreKeepers::new();
    within(async {
        let c = computers(&keepers);
        let work = c.work(computers::LOCAL).unwrap();
        let made = work.term_create(create_req()).await.unwrap().term.unwrap();
        let mut a = work.term_attach(hello(&made.id)).await.unwrap();
        let addr = compose::local_addr(&c).unwrap();
        drop(work);
        drop(c);
        // The listener closes...
        let mut closed = false;
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(addr).await.is_err() {
                closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(closed, "the loopback port is closed after Computers is dropped");
        // ...but the attach, work in memory, keeps working until it ends (documented in SPEC).
        type_until(&mut a, "echo inflight-$((40+2))\n", "inflight-42").await;
        a.sender().send(term_input::Kind::Kill(0)).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_w4_local_node_attach_aborted_in_flight_leaves_the_session_usable() {
    let keepers = CoreKeepers::new();
    within(async {
        let c = computers(&keepers);
        let work = c.work(computers::LOCAL).unwrap();
        let made = work.term_create(create_req()).await.unwrap().term.unwrap();
        // Abort attaches at several points before their first event.
        for us in [0u64, 100, 1000, 5000] {
            let _ = tokio::time::timeout(Duration::from_micros(us), work.term_attach(hello(&made.id))).await;
        }
        let info = work.term_get(&made.id).await.unwrap();
        assert_eq!(info.state(), TermState::Running);
        let mut a = work.term_attach(hello(&made.id)).await.unwrap();
        type_until(&mut a, "echo after-$((40+2))\n", "after-42").await;
        work.term_kill(&made.id, None).await.unwrap();
    })
    .await;
}
