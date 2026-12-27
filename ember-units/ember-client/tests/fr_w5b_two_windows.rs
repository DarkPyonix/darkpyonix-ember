//! SPEC FR-W5b (#1599): two real VS Code windows on one data folder, each on its own gateway.
//!
//! On Windows the windows of one data folder share their cookies, and a cookie does not know its
//! port. Each window's page asks its gateway again every half second on a new connection. What the
//! gateway lets through reaches that window's relay, so a window that lost its token stops
//! being counted there.

use std::path::Path;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ember_client::gateway::{Gateway, RelayTarget};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

const PAGE: &str = "<!doctype html><title>t</title><script>setInterval(()=>fetch('/ping').catch(()=>{}),500)</script>";

/// A window's gateway, and how many of its page's requests came through it.
struct Site {
    gateway: Gateway,
    pings: Arc<AtomicUsize>,
}

/// A relay that answers one HTTP request per stream: the page, or `ok` to a `/ping`.
async fn site() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let pings = Arc::new(AtomicUsize::new(0));
    let count = pings.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let count = count.clone();
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else { return };
                let Some(Ok(Message::Binary(head))) = ws.next().await else { return };
                let ping = head.starts_with(b"GET /ping ");
                if ping {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                let body = if ping { "ok" } else { PAGE };
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = ws.send(Message::Binary(answer.into_bytes().into())).await;
                let _ = ws.close(None).await;
            });
        }
    });
    let relay_path = "/api/computers/c/ide/relay/l".to_owned();
    let gateway = Gateway::start(RelayTarget { server_url, relay_path, token: None }).await.unwrap();
    Site { gateway, pings }
}

/// A window program that ends with the test, passed or failed.
struct Window(Child);

impl Window {
    fn open(site: &Site, data: &Path) -> Window {
        let child = Command::new(env!("CARGO_BIN_EXE_ember-ide-webview"))
            .env("EMBER_IDE_WEBVIEW_URL", site.gateway.page_url("/w"))
            .arg("--data-dir")
            .arg(data)
            .args(["--smoke-exit-ms", "120000"])
            .spawn()
            .unwrap();
        Window(child)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until `n` more requests of the window's page came through its gateway.
async fn more_pings(what: &str, site: &Site, n: usize) {
    let (from, end) = (site.pings.load(Ordering::SeqCst), Instant::now() + Duration::from_secs(30));
    while site.pings.load(Ordering::SeqCst) < from + n {
        let got = site.pings.load(Ordering::SeqCst) - from;
        assert!(Instant::now() < end, "{what}: {got} of {n} requests came through in 30 s");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens two windows; test-window-cookies.yml runs it on Windows"]
async fn fr_w5b_two_windows_on_one_data_folder_both_stay_signed_in() {
    let data = tempfile::tempdir().unwrap();
    let (one, two) = (site().await, site().await);
    let _first = Window::open(&one, data.path());
    more_pings("the first window alone", &one, 4).await;
    let _second = Window::open(&two, data.path());
    more_pings("the second window", &two, 4).await;
    more_pings("the first window after the second opened", &one, 6).await;
}
