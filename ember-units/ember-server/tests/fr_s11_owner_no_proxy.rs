//! SPEC FR-S11 (#1537): `ember-server owner` calls its own server with the server token and the owner
//! key, and never through the proxy of `HTTP_PROXY`.
#![cfg(any(unix, windows))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A plain HTTP server on loopback that answers every request `200 {}` and keeps its head.
fn recorder() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                head.push(byte[0]);
            }
            log.lock().unwrap().push(String::from_utf8_lossy(&head).into_owned());
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    (url, seen)
}

/// Makes `proxy` this process's proxy for everything. Each file is its own process with one test,
/// so no other test reads the environment meanwhile.
fn use_proxy(proxy: &str) {
    for name in ["NO_PROXY", "no_proxy", "REQUEST_METHOD"] {
        std::env::remove_var(name);
    }
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        std::env::set_var(name, proxy);
    }
}

#[tokio::test]
async fn fr_s11_the_owner_call_uses_no_proxy() {
    let (proxy, at_proxy) = recorder();
    let (server, at_server) = recorder();
    use_proxy(&proxy);

    ember_server::owner::cli::http_client().unwrap().get(&server).bearer_auth("server-secret").send().await.unwrap();

    assert!(at_proxy.lock().unwrap().is_empty(), "{at_proxy:?}");
    assert_eq!(at_server.lock().unwrap().len(), 1, "{at_server:?}");
}
