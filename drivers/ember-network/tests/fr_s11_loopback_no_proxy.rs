//! SPEC FR-S11 (#1537): a call to a loopback address never goes to the proxy of `HTTP_PROXY`, and a
//! call to any other address still does.
#![cfg(any(feature = "hub", feature = "letify"))]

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
async fn fr_s11_a_loopback_call_skips_the_proxy_and_others_use_it() {
    let (proxy, at_proxy) = recorder();
    let (server, at_server) = recorder();
    use_proxy(&proxy);

    // Without the rule the token reaches the proxy: this is what the rule is for, and it shows
    // that the proxy of this test is in use.
    reqwest::Client::new().get(&server).bearer_auth("secret-1").send().await.unwrap();
    assert!(at_proxy.lock().unwrap().iter().any(|r| r.contains("secret-1")), "{at_proxy:?}");
    assert!(at_server.lock().unwrap().is_empty(), "{at_server:?}");
    at_proxy.lock().unwrap().clear();

    let client = ember_network::http_client::client(&server).unwrap();
    client.get(format!("{server}/api/x")).bearer_auth("secret-2").send().await.unwrap();
    assert!(at_proxy.lock().unwrap().is_empty(), "{at_proxy:?}");
    assert!(at_server.lock().unwrap().iter().any(|r| r.contains("secret-2")), "{at_server:?}");

    let other = "http://ember-test.invalid";
    ember_network::http_client::client(other).unwrap().get(other).send().await.unwrap();
    assert_eq!(at_proxy.lock().unwrap().len(), 1, "another address keeps the user's proxy: {at_proxy:?}");
}
