//! SPEC FR-N9.1 (#879): the editor window's byte stream to the OSE through the server's relay
//! route (`GET /api/computers/{computer}/ide/relay/{launch_id}`, `FR-W4`). The app's own dial
//! (`ember_client::app::editor_reach`) against the real ember-server binary (FR-D1 test hooks),
//! whose composed local node has a fake DARKPYONIX manager (`DARKPYONIX_MANAGER_URL`,
//! `DARKPYONIX_TOKEN`) that answers the launch and records and echoes every relay connection:
//! over the transport (an allowed device's [`TermReach::Peer`]) and over plain HTTP with the server
//! token. The editor server sits behind the DarkPyonix manager with no connection token (`FR-W4c`
//! (1), INTENT D55): the relay carries the bytes unchanged, the upgrade goes below the manager's
//! path with the ticket cookie, and the `auth` message carries the "no token" value.

#[path = "server_bin/mod.rs"]
mod server_bin;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ember_client::app::device_link::{DeviceLink, NOT_ALLOWED, UNREACHABLE};
use ember_client::app::editor_reach::{self, RelayStream};
use ember_client::app::terminal_stream::TermReach;
use ember_client::app::ui::device_scope::SCOPE_DENIED;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The manager's master token the launch is registered with. It stays on the server: the editor
/// never sends it, so it must not appear in what reaches the manager.
const REAL_TOKEN: &str = "1111111111111111222222222222222233333333333333334444444444444444";

/// The manager's ticket the editor sends as its cookie.
const TICKET: &str = "tk-fr-n9";

const WAIT: Duration = Duration::from_secs(30);

/// The start of the manager's launch request (`POST /api/editor/{runtime}/launch`).
const LAUNCH_REQUEST: &[u8] = b"POST /api/editor/";

/// The node's question at its start, whether the manager has an OSE (`GET /api/editor`, FR-W4
/// step 6).
const STATUS_REQUEST: &[u8] = b"GET /api/editor HTTP/1.1\r\n";

/// The answer to a request of the node itself, which carries the manager's token; `None` for
/// anything else, so a request without the token counts as relay bytes and fails the tests.
/// The status names an installed OSE, so the node installs none.
fn manager_answer(request: &[u8]) -> Option<String> {
    let body = if request.starts_with(LAUNCH_REQUEST) {
        format!("{{\"ticket\":\"{TICKET}\",\"path\":\"/ide/ose/\"}}")
    } else if request.starts_with(STATUS_REQUEST) {
        serde_json::json!({ "runtimes": [{ "runtime": "ose", "state": "running", "path": "/ide/ose/" }], "default_runtime": "ose", "autostart": true })
            .to_string()
    } else {
        return None;
    };
    let head = String::from_utf8_lossy(request);
    let has_token = head.lines().filter_map(|l| l.split_once(':')).any(|(name, value)| {
        name.eq_ignore_ascii_case("authorization") && value.trim() == format!("Bearer {REAL_TOKEN}")
    });
    has_token.then_some(body)
}

/// A fake DARKPYONIX manager: the node's own requests ([`manager_answer`]) get a launch with
/// [`TICKET`] at `/ide/ose/` or the editor status; every other connection (a relay) has its bytes
/// appended to the returned log and echoed back.
async fn start_recording_manager() -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_bg = log.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let log = log_bg.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32 * 1024];
                let mut first = true;
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Some(body) = manager_answer(&buf[..n]).filter(|_| first) {
                                let answer = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = s.write_all(answer.as_bytes()).await;
                                let _ = s.shutdown().await;
                                break;
                            }
                            first = false;
                            log.lock().unwrap().extend_from_slice(&buf[..n]);
                            if s.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    (addr, log)
}

/// The binary with its local node's manager a fresh fake, and one launch on the local computer
/// made through its IDE route: the server, the launch's relay path and the fake's log.
struct Launch {
    server: server_bin::Server,
    relay: String,
    log: Arc<Mutex<Vec<u8>>>,
}

async fn launch() -> Option<Launch> {
    let (manager_addr, log) = start_recording_manager().await;
    let mut opts = server_bin::transport_options();
    opts.env.extend([
        ("DARKPYONIX_MANAGER_URL".to_string(), format!("http://{manager_addr}")),
        ("DARKPYONIX_TOKEN".to_string(), REAL_TOKEN.to_string()),
    ]);
    let server = server_bin::start(opts).await?;
    let folder = server.home().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let r = server
        .request(reqwest::Method::POST, "/api/sessions")
        .json(&serde_json::json!({ "project": "acme", "agent": "scripted", "cwd": folder, "title": "ide", "chat_mode": "agent" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);
    let id = r.json::<serde_json::Value>().await.unwrap()["id"].as_str().unwrap().to_string();
    let r = server.request(reqwest::Method::POST, &format!("/api/sessions/{id}/ide/vscode")).send().await.unwrap();
    let status = r.status();
    let v: serde_json::Value = r.json().await.unwrap();
    assert!(status.is_success(), "the launch: {status} {v}");
    assert_eq!(v["ose"]["ticket"], serde_json::json!(TICKET), "{v}");
    let relay = v["ose"]["relay"].as_str().expect("a relay path").to_string();
    assert!(relay.starts_with("/api/computers/local/ide/relay/"), "{relay}");
    let seen = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    assert!(seen.is_empty(), "the node's own requests are not a relay: {seen}");
    Some(Launch { server, relay, log })
}

/// What the editor's first socket writes: its upgrade request below the manager's path with the
/// ticket cookie (as `ember_client::editor_conn` builds it), then an `auth` message with no token.
fn first_writes() -> (Vec<u8>, Vec<u8>) {
    let mut opts = ember_client::editor_conn::handshake::ConnectOptions::new("localhost");
    opts.path = "/ide/ose/".into();
    opts.ticket = ember_client::editor_conn::handshake::Ticket::new(TICKET);
    let upgrade = ember_client::editor_conn::handshake::upgrade_request(&opts, false);
    assert!(upgrade.starts_with("GET /ide/ose/?reconnectionToken="), "{upgrade}");
    let no_token = ember_client::editor_conn::handshake::NO_CONNECTION_TOKEN;
    (upgrade.into_bytes(), format!("{{\"type\":\"auth\",\"auth\":\"{no_token}\",\"data\":\"d\"}}").into_bytes())
}

/// Writes the two buffers (each one `write_all`, then a flush), reads the echo of both back and
/// checks the fake OSE saw exactly those bytes: the relay rewrites nothing, and no token appears.
async fn round_trip(stream: &mut RelayStream, l: &Launch) {
    let (a, b) = first_writes();
    stream.write_all(&a).await.unwrap();
    stream.flush().await.unwrap();
    stream.write_all(&b).await.unwrap();
    stream.flush().await.unwrap();

    let mut expected = a.clone();
    expected.extend_from_slice(&b);
    let mut echo = vec![0u8; expected.len()];
    tokio::time::timeout(WAIT, stream.read_exact(&mut echo)).await.expect("the echo came back in time").unwrap();
    assert_eq!(String::from_utf8_lossy(&echo), String::from_utf8_lossy(&expected));

    let seen = String::from_utf8(l.log.lock().unwrap().clone()).unwrap();
    assert_eq!(seen.as_bytes(), expected.as_slice(), "the bytes reach the OSE unchanged");
    assert!(seen.contains(&format!("\r\nCookie: dpx-editor={TICKET}\r\n")), "{seen}");
    assert!(!seen.contains(REAL_TOKEN), "no connection token is ever sent: {seen}");
}

/// Shutting the stream down closes the relay; reading then ends without an error.
async fn ends_cleanly(mut stream: RelayStream) {
    tokio::time::timeout(WAIT, stream.shutdown()).await.expect("shutdown in time").unwrap();
    let mut rest = Vec::new();
    let r = tokio::time::timeout(WAIT, stream.read_to_end(&mut rest)).await.expect("the stream ended in time");
    assert!(r.is_ok(), "the end of the relay is EOF, not an error: {r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_a_device_editor_stream_reaches_the_ose_through_the_relay_over_the_transport() {
    let Some(l) = launch().await else { return };
    let server = l.server.transport_info().await.addr;
    let (device_t, stranger_t, narrow_t) =
        (server_bin::letify_device().await, server_bin::letify_device().await, server_bin::letify_device().await);
    l.server.add_device(&device_t.peer_id(), "phone").await;
    l.server.add_device(&narrow_t.peer_id(), "tablet").await;
    l.server.set_device_scope(&narrow_t.peer_id(), "chat_only").await;

    // The app's reach for a device: the `Api` over the transport.
    let api = DeviceLink::new(device_t.clone(), server.clone()).api();
    let reach = TermReach::select(api.base_url(), &api);
    assert!(reach.is_peer(), "{reach:?}");

    let mut stream = tokio::time::timeout(WAIT, editor_reach::dial(&reach, &l.relay)).await.unwrap().unwrap();
    round_trip(&mut stream, &l).await;
    ends_cleanly(stream).await;

    // `dial` is the closure `EditorSession::connect` calls three times: each call is a new relay.
    let again = tokio::time::timeout(WAIT, editor_reach::dial(&reach, &l.relay)).await.unwrap();
    assert!(again.is_ok(), "a second dial opens a second relay: {:?}", again.err());

    // A device that is not on the allow-list is refused with the device sentence.
    let stranger = DeviceLink::new(stranger_t.clone(), server.clone()).api();
    let refused = tokio::time::timeout(WAIT, editor_reach::dial(&TermReach::select(stranger.base_url(), &stranger), &l.relay))
        .await
        .unwrap()
        .err()
        .expect("an unregistered device is refused");
    let text = refused.to_string();
    assert!(text == NOT_ALLOWED || text == UNREACHABLE, "{text}");

    // A device whose scope has no IDE gets the FR-N8 sentence.
    let narrow = DeviceLink::new(narrow_t.clone(), server.clone()).api();
    let denied = tokio::time::timeout(WAIT, editor_reach::dial(&TermReach::select(narrow.base_url(), &narrow), &l.relay))
        .await
        .unwrap()
        .err()
        .expect("a chat_only device is refused");
    assert_eq!(denied.to_string(), SCOPE_DENIED);
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_the_editor_stream_reaches_the_ose_through_the_relay_over_http_with_the_server_token() {
    let Some(l) = launch().await else { return };
    let (addr, token) = (l.server.addr, l.server.token.clone());
    let base = l.server.url.clone();
    assert_eq!(editor_reach::relay_url(&base, &l.relay).unwrap(), format!("ws://{addr}{}", l.relay));

    // Without the token the protected listener refuses the upgrade.
    let refused = tokio::time::timeout(WAIT, editor_reach::dial_http(&base, &l.relay, None)).await.unwrap();
    assert!(refused.is_err(), "no token, no relay");
    assert!(l.log.lock().unwrap().is_empty(), "a refused upgrade dials nothing");

    let mut stream =
        tokio::time::timeout(WAIT, editor_reach::dial_http(&base, &l.relay, Some(&token))).await.unwrap().unwrap();
    round_trip(&mut stream, &l).await;
    ends_cleanly(stream).await;

    // A `peer:<id>` base without a transport is never dialed as a URL.
    let peer = tokio::time::timeout(WAIT, editor_reach::dial(&TermReach::Http("peer:abc".into()), &l.relay)).await.unwrap();
    assert_eq!(peer.err().map(|e| e.to_string()).as_deref(), Some(UNREACHABLE));
}

/// SPEC FR-L7, FR-W5b, INTENT D55 (#1064): the `ember-app --vscode-window` helper's gateway works
/// on a server reached over the transport (`peer:`). Its dial is the app's own reach
/// ([`editor_reach::ReachDial`] on [`TermReach::Peer`]), so a connection the window opens to the
/// gateway's loopback port, with the per-launch cookie, reaches the OSE through the relay with the
/// device key and no server token; the first-load URL answers 302 with the cookie, and a request
/// without the token is refused before any relay is opened.
#[tokio::test(flavor = "multi_thread")]
async fn fr_l7_vscode_window_works_on_a_peer_server() {
    let Some(l) = launch().await else { return };
    let server = l.server.transport_info().await.addr;
    let device_t = server_bin::letify_device().await;
    l.server.add_device(&device_t.peer_id(), "laptop").await;
    let api = DeviceLink::new(device_t.clone(), server).api();

    // The helper's reach for a `peer:` server is the app's `Api` over the transport.
    assert!(api.base_url().starts_with("peer:"), "{}", api.base_url());
    let reach = TermReach::select(api.base_url(), &api);
    assert!(reach.is_peer(), "{reach:?}");
    let gateway = ember_client::gateway::Gateway::start_with(editor_reach::ReachDial::new(reach, l.relay.clone())).await.unwrap();
    let token = gateway.token().to_owned();

    // No token: 403, and the OSE sees nothing.
    let mut tcp = tokio::net::TcpStream::connect(gateway.addr()).await.unwrap();
    tcp.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(WAIT, tcp.read_to_end(&mut answer)).await.unwrap().unwrap();
    assert!(answer.starts_with(b"HTTP/1.1 403"), "{}", String::from_utf8_lossy(&answer));
    assert!(l.log.lock().unwrap().is_empty());

    // The first-load URL under the manager's path: 302 with the cookie, keeping the ticket.
    let page = ember_client::gateway::page_url_at(gateway.addr(), &token, "/ide/ose/", &[("folder", "/work/repo"), ("dpx-ticket", TICKET)]);
    let path = page.strip_prefix(&gateway.origin()).unwrap().to_owned();
    let mut tcp = tokio::net::TcpStream::connect(gateway.addr()).await.unwrap();
    tcp.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(WAIT, tcp.read_to_end(&mut answer)).await.unwrap().unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    assert!(answer.starts_with("HTTP/1.1 302"), "{answer}");
    assert!(answer.contains(&ember_client::gateway::set_cookie(gateway.addr().port(), &token)), "{answer}");
    assert!(answer.contains(&format!("\r\nLocation: /ide/ose/?folder=%2Fwork%2Frepo&dpx-ticket={TICKET}\r\n")), "{answer}");

    // With the cookie the request goes through the relay to the manager (the fake echoes it),
    // the manager's ticket query included.
    let head = format!(
        "GET /ide/ose/?folder=%2Fwork%2Frepo&dpx-ticket={TICKET} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: {}={token}\r\n\r\n",
        ember_client::gateway::cookie_name(gateway.addr().port())
    );
    let mut tcp = tokio::net::TcpStream::connect(gateway.addr()).await.unwrap();
    tcp.write_all(head.as_bytes()).await.unwrap();
    let mut echo = vec![0u8; head.len()];
    tokio::time::timeout(WAIT, tcp.read_exact(&mut echo)).await.expect("the echo came back in time").unwrap();
    assert_eq!(String::from_utf8_lossy(&echo), head);
    let seen = String::from_utf8(l.log.lock().unwrap().clone()).unwrap();
    assert_eq!(seen, head, "the OSE got the request as the window sent it");
}
