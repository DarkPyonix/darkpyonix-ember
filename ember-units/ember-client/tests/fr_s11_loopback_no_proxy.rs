//! SPEC FR-S11 (#1537): the app's calls to a server on its own computer, which carry the server
//! token, never go to the proxy of `HTTP_PROXY`.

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
        unsafe { std::env::remove_var(name) };
    }
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        unsafe { std::env::set_var(name, proxy) };
    }
}

#[tokio::test]
async fn fr_s11_the_server_token_never_reaches_the_proxy() {
    let (proxy, at_proxy) = recorder();
    let (server, at_server) = recorder();
    use_proxy(&proxy);
    unsafe { std::env::set_var("EMBER_SERVER_TOKEN", "server-secret") };

    // The answer `{}` fits none of these calls; only where each request went matters here.
    let api = ember_client::core::api::Api::with_token(&server, Some("server-secret".into())).unwrap();
    let _ = api.web_screens().await;
    let _ = api.web_request("screen", ember_client::core::api::WebRequest::get("index.html")).await;
    let _ = ember_client::app::terminal_list::list(&server, "local", "p").await;
    let _ = ember_client::app::terminal_list::kill(&server, "local", "t").await;

    assert!(at_proxy.lock().unwrap().is_empty(), "{at_proxy:?}");
    let at_server = at_server.lock().unwrap();
    assert_eq!(at_server.len(), 5, "{at_server:?}");
    assert!(at_server.iter().all(|r| r.contains("Bearer server-secret")), "{at_server:?}");
}
