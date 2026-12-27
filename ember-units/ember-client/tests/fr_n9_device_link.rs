//! SPEC FR-N9: the app joins a main server as a device over the transport. The app's own
//! connection code (`ember_client::app::device_link`) against the real ember-server binary on
//! loopback letify (FR-D1 test hooks): an allowed device gets normal answers through the client
//! `Api`, the app's own calls included; a device not on the allow-list is refused; a revoked
//! device is refused afterwards; each refusal reads as a Korean sentence.

#[path = "server_bin/mod.rs"]
mod server_bin;

use std::time::Duration;

use ember_client::app::device_link::{self, DeviceLink, PeerSetting, NOT_ALLOWED, UNREACHABLE};
use ember_client::core::{Client, ClientConfig, ConnectionState};
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{PeerAddr, SecretKey};
use ember_network::Network;

const WAIT: Duration = Duration::from_secs(10);

/// The start of the device line the binary prints (and serves on its transport hook).
const DEVICE_LINE_PREFIX: &str = "ember server device address: ";

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn scratch() -> tempfile::TempDir {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}

fn is_refusal_sentence(t: &str) -> bool {
    t == NOT_ALLOWED || t == UNREACHABLE
}

/// A free TCP port on loopback (bound and released at once).
fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The app's own start (`device_link::network_config` with the device key from the data dir),
/// on loopback with the short dial timeout.
async fn letify_device(key: SecretKey, setting: &PeerSetting) -> DeviceLink {
    let mut config = device_link::network_config(key, setting);
    config.letify.connect_timeout = Duration::from_secs(2);
    config.listen = Some("127.0.0.1:0".parse().unwrap());
    DeviceLink::new(Network::start(config).await.unwrap(), setting.addr.clone())
}

/// The device setting checks against the binary's transport, with the app's `DeviceLink` over a
/// bound letify endpoint. The bare peer id the owner types is parsed as the app parses it; the
/// dial uses the binary's served peer address, since a bare id needs an address directory the
/// loopback test does not run.
#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_app_device_link_over_the_in_memory_transport() {
    let Some(srv) = server_bin::start(server_bin::transport_options()).await else { return };
    let info = srv.transport_info().await;
    let device_t = server_bin::letify_device().await;
    let stranger_t = server_bin::letify_device().await;
    srv.add_device(&device_t.peer_id(), "phone").await;

    // The address as the owner types it in 설정: the bare peer id.
    let setting = PeerSetting::parse(&info.peer.to_string(), None).unwrap();
    assert_eq!(setting.addr.peer, info.peer);
    let link = DeviceLink::new(device_t.clone(), info.addr.clone());
    assert_eq!(link.peer_id(), device_t.peer_id());
    let api = link.api();
    assert_eq!(api.base_url(), setting.base_url());

    // Allowed: normal answers through the client `Api`, the app's own calls included.
    assert!(tokio::time::timeout(WAIT, api.health()).await.unwrap().unwrap().ok);
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap(), Ok(()));
    assert!(tokio::time::timeout(WAIT, api.projects()).await.unwrap().unwrap().is_empty());
    let server = link.api();
    let defaults = tokio::time::timeout(WAIT, server.agent_defaults()).await.unwrap();
    assert!(defaults.is_ok(), "{defaults:?}");
    assert!(tokio::time::timeout(WAIT, server.agent_settings()).await.unwrap().is_ok());

    // The client the app builds over it syncs and opens its push connection.
    let mut config = ClientConfig::new(setting.base_url());
    config.lease_interval = Duration::from_millis(50);
    config.backoff_min = Duration::from_millis(20);
    config.backoff_max = Duration::from_millis(200);
    let client = Client::with_api(config, link.api()).await;
    client.start();
    until("push connected", || client.read(|st| *st.connection() == ConnectionState::Connected)).await;

    // Not on the allow-list: refused, and the refusal reads in Korean.
    let stranger = DeviceLink::new(stranger_t.clone(), info.addr.clone()).api();
    assert!(tokio::time::timeout(WAIT, stranger.health()).await.unwrap().is_err());
    let text = tokio::time::timeout(WAIT, device_link::check(&stranger)).await.unwrap().unwrap_err();
    assert!(is_refusal_sentence(text), "{text}");
    let refused = tokio::time::timeout(WAIT, stranger.agent_defaults()).await.unwrap();
    assert!(matches!(refused, Err(ember_client::core::api::ApiError::Peer(_))), "{refused:?}");

    // Revoked: later calls fail, with the same sentence.
    assert!(srv.remove_device(&device_t.peer_id()).await >= 1);
    let mut failed = None;
    for _ in 0..100 {
        if let Err(t) = tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap() {
            failed = Some(t);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let text = failed.expect("a revoked device is refused");
    assert!(is_refusal_sentence(text), "{text}");
    assert!(tokio::time::timeout(WAIT, server.agent_defaults()).await.unwrap().is_err());
    client.stop();
    device_t.close().await;
    stranger_t.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_app_device_link_over_loopback_letify() {
    let Some(srv) = server_bin::start(server_bin::transport_options()).await else { return };
    let info = srv.transport_info().await;
    let data = scratch();
    let key = device_link::load_key(data.path()).unwrap();
    srv.add_device(&key.peer_id(), "phone").await;

    // The address as the server prints it at start (`ember server peer addr: {...}`), no relay.
    let printed = serde_json::to_string(&info.addr).unwrap();
    let setting = PeerSetting::parse(&printed, Some("none")).unwrap();
    let link = letify_device(key, &setting).await;
    let api = link.api();
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap(), Ok(()));
    let server = link.api();
    assert!(tokio::time::timeout(WAIT, server.agent_defaults()).await.unwrap().is_ok());

    // A device whose key is not on the list.
    let other = scratch();
    let stranger = letify_device(device_link::load_key(other.path()).unwrap(), &setting).await;
    let text = tokio::time::timeout(WAIT, device_link::check(&stranger.api())).await.unwrap().unwrap_err();
    assert!(is_refusal_sentence(text), "{text}");

    // Revoked.
    assert!(srv.remove_device(&link.peer_id()).await >= 1);
    let mut failed = None;
    for _ in 0..40 {
        if let Err(t) = tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap() {
            failed = Some(t);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let text = failed.expect("a revoked device is refused");
    assert!(is_refusal_sentence(text), "{text}");

    link.network.close().await;
    stranger.network.close().await;
}

/// #863: with a fixed transport port (`EMBER_TRANSPORT_LISTEN`), the line the binary prints is
/// the device's saved setting, and it still reaches the server after the binary restarts with the
/// same key (its data dir) and port: through a fresh app bind (as after an app restart) and
/// through the same live one.
#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_a_device_keeps_the_server_on_a_fixed_port_after_a_restart() {
    let opts = server_bin::transport_options();
    let Some(mut srv) = server_bin::start(opts.clone()).await else { return };
    let listen = srv.transport.expect("a fixed transport port");
    let info = srv.transport_info().await;
    let data = scratch();
    let key = device_link::load_key(data.path()).unwrap();
    srv.add_device(&key.peer_id(), "phone").await;

    // The line the server prints at start, pasted as printed.
    let id = info.peer;
    let line = info.device_line.expect("a device line with a fixed port");
    assert_eq!(line, format!("{DEVICE_LINE_PREFIX}{id}@{listen}"));
    let setting = PeerSetting::parse(&line, Some("none")).unwrap();
    assert_eq!(setting.addr.peer, id);
    assert_eq!(setting.addr.direct, vec![listen]);

    let link = letify_device(key.clone(), &setting).await;
    let api = link.api();
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap(), Ok(()));
    let server = link.api();
    assert!(tokio::time::timeout(WAIT, server.agent_defaults()).await.unwrap().is_ok());

    // The server restarts: the same key on the same port. The device list is in its data dir.
    srv.restart(&opts).await;
    let after = srv.transport_info().await;
    assert_eq!(after.peer, id);
    assert_eq!(after.device_line.as_deref(), Some(line.as_str()));

    // A fresh bind of the app side with the unchanged setting, as after an app restart.
    let again = letify_device(key, &setting).await;
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&again.api())).await.unwrap(), Ok(()));

    // The same live app transport: its session to the old server ended, and the next calls dial
    // the same address again.
    let mut live = Err(UNREACHABLE);
    for _ in 0..20 {
        live = tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap();
        if live.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(live, Ok(()), "the live app transport reaches the restarted server");
    assert!(tokio::time::timeout(WAIT, server.agent_defaults()).await.unwrap().is_ok());

    link.network.close().await;
    again.network.close().await;
}

/// SPEC FR-N9.2 (#1260): after the server is killed without closing its sessions (a crash, a
/// SIGKILL, a power loss) and starts again on the same key and port, the device's live link
/// reaches it within 3 s: the restarted server refuses a rejoin of a session it never had with a
/// signed reply (the transport's refusal of FR-N9.2), the device ends that session and dials a new one.
#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_a_live_device_link_reaches_the_server_within_3_s_after_a_hard_kill() {
    let opts = server_bin::transport_options();
    let Some(mut srv) = server_bin::start(opts.clone()).await else { return };
    let info = srv.transport_info().await;
    let data = scratch();
    let key = device_link::load_key(data.path()).unwrap();
    srv.add_device(&key.peer_id(), "phone").await;
    let line = info.device_line.expect("a device line with a fixed port");
    let setting = PeerSetting::parse(&line, Some("none")).unwrap();
    let link = letify_device(key, &setting).await;
    let api = link.api();
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap(), Ok(()));

    srv.kill_restart(&opts).await;
    let start = std::time::Instant::now();
    let mut live = Err(UNREACHABLE);
    while start.elapsed() < Duration::from_secs(3) {
        if let Ok(r) = tokio::time::timeout(Duration::from_secs(3), device_link::check(&api)).await {
            live = r;
        }
        if live.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(live, Ok(()), "the live link reaches the hard-killed and restarted server within 3 s");
    link.network.close().await;
}

/// The binary as the main server with its relay role on `relay_port` (`EMBER_SERVER_RELAY_PORT`;
/// the address observer on a free loopback UDP port, so it does not need the relay's port free on
/// UDP too) and no fixed transport port, so its direct port is random. It advertises loopback
/// (`EMBER_LETIFY_ADVERTISE`, a closed port), so the line it prints names `127.0.0.1` for the relay
/// instead of the `<host>` placeholder a server bound on `0.0.0.0` with no known address prints.
fn main_server_options(relay_port: u16) -> server_bin::Options {
    let mut opts = server_bin::transport_options();
    opts.env.extend([
        ("EMBER_LETIFY_ADVERTISE".to_string(), format!("127.0.0.1:{}", free_tcp_port())),
        ("EMBER_SERVER_RELAY".to_string(), "on".to_string()),
        ("EMBER_SERVER_RELAY_PORT".to_string(), relay_port.to_string()),
        ("EMBER_LETIFY_QAD_LISTEN".to_string(), "127.0.0.1:0".to_string()),
        ("EMBER_TRANSPORT_LISTEN".to_string(), String::new()),
    ]);
    opts
}

/// #898: a device whose whole setting is the server's peer id and the server's own relay (the
/// line the server prints, pasted as printed) reaches `/api/health` with no direct address, no
/// hub and no rendezvous, and again after the binary restarts with the same key and relay port
/// and a new direct port. An unregistered device and a wrong relay port read as the refusal
/// sentences.
///
/// What this models: real TCP on loopback, the real relay and the real binary. Not modelled: a
/// NAT or a router between the device and the relay port, and a phone.
#[tokio::test(flavor = "multi_thread")]
async fn fr_n9_a_device_with_only_the_relay_line_reaches_the_server() {
    let relay_port = free_tcp_port();
    let opts = main_server_options(relay_port);
    let Some(mut srv) = server_bin::start(opts.clone()).await else { return };
    let info = srv.transport_info().await;
    let data = scratch();
    let key = device_link::load_key(data.path()).unwrap();
    srv.add_device(&key.peer_id(), "phone").await;

    // The line the server prints at start (no fixed transport port), pasted in one go.
    let id = info.peer;
    let line = info.device_line.clone().expect("relay role on");
    let start = format!("{DEVICE_LINE_PREFIX}{id} relay letify://{id}@");
    assert!(line.starts_with(&start) && line.ends_with(&format!(":{relay_port}")), "{line}");
    let setting = PeerSetting::parse(&line, None).unwrap();
    assert_eq!(setting.addr.peer, id);
    assert!(setting.addr.direct.is_empty(), "no direct address is saved: {setting:?}");
    assert!(setting.addr.relays.is_empty());
    let relay_url = line.strip_prefix(&format!("{DEVICE_LINE_PREFIX}{id} relay ")).unwrap().to_string();
    assert_eq!(setting.relay, Some(ember_network::transport::RelayConfig::Custom(vec![relay_url])));

    let link = letify_device(key.clone(), &setting).await;
    let api = link.api();
    assert!(tokio::time::timeout(WAIT, api.health()).await.unwrap().unwrap().ok);
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap(), Ok(()));
    let server = link.api();
    assert!(tokio::time::timeout(WAIT, server.agent_defaults()).await.unwrap().is_ok());

    // A device whose key is not on the list: refused as before.
    let other = scratch();
    let stranger = letify_device(device_link::load_key(other.path()).unwrap(), &setting).await;
    let text = tokio::time::timeout(WAIT, device_link::check(&stranger.api())).await.unwrap().unwrap_err();
    assert!(is_refusal_sentence(text), "{text}");

    // The right peer id with a relay port where nothing listens: the server cannot be reached.
    let wrong_line = format!("{id} relay letify://{id}@127.0.0.1:{}", free_tcp_port());
    let wrong = PeerSetting::parse(&wrong_line, None).unwrap();
    let lost = letify_device(key.clone(), &wrong).await;
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&lost.api())).await.unwrap(), Err(UNREACHABLE));

    // The server restarts: same key, same relay port, and a random direct port again (it
    // advertises the fixed loopback address, so its reported address does not show the port).
    srv.restart(&opts).await;
    let after = srv.transport_info().await;
    assert_eq!(after.peer, id);
    assert_eq!(after.device_line.as_deref(), Some(line.as_str()), "the same line after a restart");

    // A fresh bind of the app side with the unchanged setting, as after an app restart.
    let again = letify_device(key, &setting).await;
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&again.api())).await.unwrap(), Ok(()));
    // The same live app transport: its session to the old server ended, and the next calls dial
    // the relay again.
    let mut live = Err(UNREACHABLE);
    for _ in 0..20 {
        live = tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap();
        if live.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(live, Ok(()), "the live app transport reaches the restarted server through its relay");

    link.network.close().await;
    again.network.close().await;
    stranger.network.close().await;
    lost.network.close().await;
}

/// FR-D2 (2): the app's calls run over an injected in-memory network. A server that admits this
/// device answers its call; a server that does not is refused with the app's sentence.
#[tokio::test]
async fn fr_d2_the_app_calls_its_server_over_an_injected_network() {
    let net = MemNetwork::new();
    let (server, device, stranger) = (Network::in_memory(&net), Network::in_memory(&net), Network::in_memory(&net));
    server.gate().allow(device.peer_id());
    let mut listener = server.listen("ember-server").unwrap();
    tokio::spawn(async move {
        // Each connection on its own task, as the server does: a connection is refused when it is
        // accepted, and the first device's stays open while the stranger calls.
        while let Some(conn) = listener.accept().await {
            tokio::spawn(async move {
                while let Ok(mut stream) = conn.accept_bi().await {
                    answer_health(&mut stream).await;
                }
            });
        }
    });

    let addr = PeerAddr::new(server.peer_id());
    let api = DeviceLink::new(device, addr.clone()).api();
    assert_eq!(tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap(), Ok(()));

    let api = DeviceLink::new(stranger, addr).api();
    let text = tokio::time::timeout(WAIT, device_link::check(&api)).await.unwrap().unwrap_err();
    assert!(is_refusal_sentence(text), "{text}");
}

/// Reads one request and answers it as `GET /api/health` is answered.
async fn answer_health(stream: &mut ember_network::transport::BiStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut request, mut byte) = (Vec::new(), [0u8; 1]);
    while !request.ends_with(b"\r\n\r\n") {
        if stream.read_exact(&mut byte).await.is_err() {
            return;
        }
        request.push(byte[0]);
    }
    // The app names the server in the request line (`GET http://ember-server/...`), as it always has
    // over the transport; a server takes that form and the bare path alike.
    let request = String::from_utf8(request).unwrap();
    let mut line = request.split(' ');
    let (method, target) = (line.next().unwrap(), line.next().unwrap());
    let path = target.strip_prefix("http://ember-server").unwrap_or(target);
    assert_eq!((method, path), ("GET", "/api/health"), "{request}");
    let body = r#"{"ok":true}"#;
    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n", body.len());
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}
