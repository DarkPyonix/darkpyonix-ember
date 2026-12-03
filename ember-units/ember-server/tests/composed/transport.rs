//! ember server on the in-memory fake transport (SPEC FR-N1, FR-N3, FR-N5): a real ember node
//! registered by peer and reached through the server's dialer (health, env; commands and a
//! terminal attach over the work wire, FR-X9b, and through the shim's bridge, FR-X9i), and the server's
//! own API served to allowed devices only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use ember_node::api::Node;
use ember_network::work::client::{ExecEvents, WorkClient};
use ember_network::work::{
    exec_event, exec_start, term_create, term_event, Argv, ExecStart, ExitStatus, PtySize, TermAttach, TermCreate, TermOrigin,
};
use ember_node::config::NodeConfig;
use ember_platform::test_support::CoreKeepers;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, StartRequest};
use ember_server::computers::{self, Computers, Registry};
use ember_server::devices::Devices;
use ember_server::events::SessionStatus;
use ember_server::session::Sessions;
use ember_server::store::{SessionRecord, Store};
use ember_server::transport::{self as server_transport, ServerTransport, SERVER_SERVICE};
use ember_network::transport::http::http1_handshake;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerAddr, PeerGate, Transport};
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "node-token";

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut).await.expect("timed out")
}

async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    // A body axum refuses before the handler (an unknown field) answers plain text.
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, value)
}

struct NodeFixture {
    node_t: Transport,
    gate: PeerGate,
    root: PathBuf,
    _dir: tempfile::TempDir,
    /// The node's terminals (FR-P9); ends every keeper the test made.
    _keepers: CoreKeepers,
}

/// A real ember node on `net` that admits only `server`.
fn start_node(net: &MemNetwork, server: &Transport) -> NodeFixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let keepers = CoreKeepers::new();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap().with_darkpyonix_bin(keepers.bin());
    let node_t = net.transport();
    let gate = PeerGate::allow_list([server.peer_id()]);
    tokio::spawn(ember_node::transport::serve(&node_t, node.clone(), gate.clone()).unwrap());
    tokio::spawn(ember_node::work::serve(&node_t, node, gate.clone()).unwrap());
    NodeFixture { node_t, gate, root, _dir: dir, _keepers: keepers }
}

struct ServerFixture {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
    st: ServerTransport,
    /// The runtime dir, where the shim bridge's socket goes.
    runtime: tempfile::TempDir,
}

fn start_server(server_t: Transport) -> ServerFixture {
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(ScriptedAdapter)];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), adapters);
    let st = ServerTransport::new(server_t);
    let computers = Computers::with_transport(
        Registry::new(store),
        computers::connector(Some(st.dialer.clone())),
        Some("/opt/ember/bin/ember-exec".into()),
        Some(st.dialer.clone()),
    );
    computers.install(&sessions);
    let runtime = tempfile::tempdir().unwrap();
    computers.set_runtime_dir(runtime.path().to_path_buf());
    ServerFixture { sessions, computers, st, runtime }
}

fn record(id: &str, agent: AgentKind) -> SessionRecord {
    SessionRecord {
        id: id.into(),
        project: "acme".into(),
        agent,
        cwd: "/tmp".into(),
        model: None,
        native_id: None,
        status: SessionStatus::Idle,
        title: "t".into(),
        created_at: 0,
        updated_at: 0,
        last_seq: 0,
        account_id: None,
        account_reason: None,
        pinned: false,
        archived: false,
        chat_mode: ember_server::store::ChatMode::Agent,
    }
}

fn term_req(root: &Path) -> TermCreate {
    let mut env = std::collections::HashMap::new();
    env.insert("PS1".to_string(), "$ ".to_string());
    TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: vec!["/bin/sh".into()] })),
        cwd: root.display().to_string(),
        env,
        size: Some(PtySize { rows: 24, cols: 80 }),
        origin: TermOrigin::IdeVscode as i32,
        ..Default::default()
    }
}

#[tokio::test]
async fn node_registered_by_peer_is_reached_over_the_transport() {
    let net = MemNetwork::new();
    let server_t = net.transport();
    let n = start_node(&net, &server_t);
    let s = start_server(server_t.clone());
    let app = computers::api::router(s.computers.clone(), s.sessions.clone());

    // Register by peer id (FR-X9h) …
    let (st, gpu) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "gpu", "peer": n.node_t.peer_id().to_string() }))).await;
    assert_eq!(st, StatusCode::CREATED, "{gpu}");
    assert!(gpu.get("token").is_none());
    assert!(gpu.get("url").is_none(), "{gpu}");
    let gpu_id = gpu["id"].as_str().unwrap().to_string();
    // … another peer (the same peer id twice is refused, C5); a url field, and a full address
    // object, are refused.
    let other_peer = ember_network::transport::SecretKey::generate().peer_id().to_string();
    let (st, _) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "gpu2", "peer": other_peer }))).await;
    assert_eq!(st, StatusCode::CREATED);
    // The node's own peer id is already registered as "gpu": a second computer with it is a 400.
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "gpu3", "peer": n.node_t.peer_id().to_string() }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("already registered"), "{body}");
    let (st, _) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "x", "url": "http://x:1", "peer": ember_network::transport::SecretKey::generate().peer_id().to_string() }))).await;
    assert!(st.is_client_error() && st != StatusCode::CREATED, "{st}");
    let full = serde_json::to_value(n.node_t.local_addr()).unwrap();
    let (st, _) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "y", "peer": full }))).await;
    assert!(st.is_client_error(), "{st}");
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "z" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "peer_id_missing", "{body}");

    // Health, and the environment as Describe work (FR-X9n), through the registry's probe.
    let (st, status) = within(call(&app, Method::GET, &format!("/api/computers/{gpu_id}"), None)).await;
    assert_eq!(st, StatusCode::OK, "{status}");
    assert_eq!(status["reachable"], true, "{status}");
    assert_eq!(status["peer"], n.node_t.peer_id().to_string());
    assert_eq!(status["env"]["roots"][0], n.root.display().to_string());

    // A command over the work wire, through the work client the server uses (FR-X9b).
    let c = s.computers.registry().get(&gpu_id).unwrap().unwrap();
    let work = computers::work_client(&c, Some(&s.st.dialer)).unwrap();
    let (stdout, status) = within(run(&work, "echo from-$((6*7))", &n.root)).await;
    assert_eq!(stdout, b"from-42\n");
    assert_eq!(status.code, Some(0));

    // A terminal attach through the same work client (FR-X9b).
    let term = within(work.term_create(term_req(&n.root))).await.unwrap().term.unwrap();
    let hello = TermAttach { id: term.id.clone(), device: "server-test".into(), active: true, ..Default::default() };
    let mut a = within(work.term_attach(hello)).await.unwrap();
    a.sender().input(b"echo attached-$((1+1))\n").await.unwrap();
    let mut seen = String::new();
    within(async {
        while !seen.contains("attached-2") {
            match a.recv().await.unwrap() {
                Some(term_event::Kind::Output(output)) => seen.push_str(&String::from_utf8_lossy(&output.data)),
                Some(term_event::Kind::Snapshot(snapshot)) => seen.push_str(&String::from_utf8_lossy(&snapshot.data)),
                Some(term_event::Kind::Exit(_)) | None => panic!("terminal ended: {seen:?}"),
                Some(_) => {}
            }
        }
    })
    .await;
    drop(a);
    within(work.term_kill(&term.id, Some(9))).await.unwrap();

    // The node's HTTP API, which the server still uses for the route groups not yet on the work wire.
    let client = s.computers.client(&gpu_id).unwrap();

    // Claude Code on a peer node: the shim gets the server bridge's address and a secret, and
    // runs its command through the bridge (FR-X9i criteria 1 and 4).
    let env = ember_network::work::environment::decode(within(work.environment()).await.unwrap()).unwrap();
    s.computers.registry().set_session_computer("s-claude", &gpu_id, Some(&env), None).unwrap();
    let mut req = StartRequest::default();
    s.computers.configure_start(&record("s-claude", AgentKind::ClaudeCode), &mut req).unwrap();
    let env: BTreeMap<_, _> = req.env.iter().cloned().collect();
    assert_no_node_credentials(&env);
    let streams = computers::shim::BridgeStreams {
        address: env[computers::shim::ENV_BRIDGE].clone(),
        secret: env[computers::shim::ENV_SECRET].clone(),
    };
    let (stdout, status) = within(run(&WorkClient::over_streams(streams), "echo bridged; exit 5", &n.root)).await;
    assert_eq!(stdout, b"bridged\n");
    assert_eq!(status.code, Some(5));

    // Codex: its executor (FR-X9l) is created for the peer node too.
    let mut req = StartRequest::default();
    s.computers.registry().set_session_computer("s-codex", &gpu_id, None, None).unwrap();
    s.computers.configure_start(&record("s-codex", AgentKind::Codex), &mut req).unwrap();
    assert!(req.remote.unwrap().exec_server_url.starts_with("ws://127.0.0.1:"));
}

/// Runs `script` with `sh -c` on the node through `work`: its stdout and exit status.
async fn run(work: &WorkClient, script: &str, root: &Path) -> (Vec<u8>, ExitStatus) {
    let start = ExecStart {
        program: Some(exec_start::Program::Shell(script.into())),
        cwd: root.display().to_string(),
        ..Default::default()
    };
    let (_, mut events) = work.exec(start).await.unwrap().into_split();
    to_exit(&mut events).await
}

async fn to_exit(events: &mut ExecEvents) -> (Vec<u8>, ExitStatus) {
    let mut stdout = Vec::new();
    loop {
        match events.recv().await.unwrap().expect("an event before the exit") {
            exec_event::Kind::Stdout(out) => stdout.extend(out.data),
            exec_event::Kind::Exit(status) => return (stdout, status),
            exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
            _ => {}
        }
    }
}

/// FR-X9i criterion 4: the shim's environment names the bridge, never the node.
fn assert_no_node_credentials(env: &BTreeMap<String, String>) {
    for (name, value) in env {
        assert!(!name.contains("NODE_URL") && !name.contains("NODE_TOKEN"), "{name} reaches the shim");
        assert_ne!(value, TOKEN, "{name} carries the node token");
        assert!(!value.starts_with("http://") && !value.starts_with("https://"), "{name}={value} is a URL");
    }
    assert!(env.contains_key(computers::shim::ENV_BRIDGE));
    assert_eq!(env[computers::shim::ENV_SECRET].len(), computers::bridge::SECRET_LEN);
}

/// FR-X9i criteria 2 and 3: the bridge socket is the server user's only, and a connection
/// without the right secret is closed before any frame is read.
#[cfg(unix)]
#[tokio::test]
async fn fr_x9i_bridge_socket_is_private_and_refuses_a_wrong_secret() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let net = MemNetwork::new();
    let server_t = net.transport();
    let n = start_node(&net, &server_t);
    let s = start_server(server_t.clone());
    let gpu = s.computers.register("gpu", &PeerAddr::new(n.node_t.peer_id())).unwrap();
    s.computers.registry().set_session_computer("s-claude", &gpu.id, None, None).unwrap();
    let mut req = StartRequest::default();
    s.computers.configure_start(&record("s-claude", AgentKind::ClaudeCode), &mut req).unwrap();
    let env: BTreeMap<_, _> = req.env.iter().cloned().collect();
    assert_no_node_credentials(&env);
    let socket = PathBuf::from(&env[computers::shim::ENV_BRIDGE]);
    assert!(socket.starts_with(s.runtime.path()), "{} is not in the runtime dir", socket.display());

    // Mode 0600, in a folder only the server's user can enter.
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "socket mode {mode:o}");
    let dir_mode = std::fs::metadata(socket.parent().unwrap()).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "socket folder mode {dir_mode:o}");

    // A Describe frame, which the node would answer if it got it.
    let mut describe = Vec::new();
    {
        let work = ember_network::work::Work {
            kind: Some(ember_network::work::work::Kind::Describe(ember_network::work::Describe::default())),
            ..Default::default()
        };
        ember_network::work::write_frame(&mut describe, &work).await.unwrap();
    }
    let wrong = "0".repeat(computers::bridge::SECRET_LEN);
    for first in [wrong.into_bytes(), Vec::new()] {
        let mut conn = tokio::net::UnixStream::connect(&socket).await.unwrap();
        conn.write_all(&first).await.unwrap();
        // With no secret at all, the frame itself is short of a secret: the bridge waits for
        // the rest, then closes.
        let _ = conn.write_all(&describe).await;
        let mut answer = Vec::new();
        let read = within(conn.read_to_end(&mut answer)).await;
        assert!(read.is_err() || answer.is_empty(), "the bridge answered {answer:?}");
    }

    // The granted secret gets the node's description.
    let streams = computers::shim::BridgeStreams { address: env[computers::shim::ENV_BRIDGE].clone(), secret: env[computers::shim::ENV_SECRET].clone() };
    let described = within(WorkClient::over_streams(streams).describe()).await.unwrap();
    assert!(!described.versions.is_empty());
}

#[tokio::test]
async fn node_refuses_a_revoked_server() {
    let net = MemNetwork::new();
    let server_t = net.transport();
    let n = start_node(&net, &server_t);
    let s = start_server(server_t.clone());
    let gpu = s.computers.register("gpu", &PeerAddr::new(n.node_t.peer_id())).unwrap();
    assert_eq!(s.st.dialer.transport().peer_id(), server_t.peer_id());
    let client = s.computers.client(&gpu.id).unwrap();
    assert!(within(client.health()).await.unwrap().ok);

    // The node revokes the server: its connection is closed and new ones are refused.
    n.gate.revoke(&server_t.peer_id());
    assert!(within(client.health()).await.is_err());
    let status = within(s.computers.status(&gpu.id)).await.unwrap();
    assert_eq!(status.reachable, Some(false));

    // Another server (unknown peer) is refused too.
    let other = start_server(net.transport());
    let gpu = other.computers.register("gpu", &PeerAddr::new(n.node_t.peer_id())).unwrap();
    assert!(within(other.computers.client(&gpu.id).unwrap().health()).await.is_err());
}

#[tokio::test]
async fn fr_x9h_registering_needs_a_transport() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let c = Computers::with_shim(Registry::new(store), computers::default_connector(), None);
    let peer = MemNetwork::new().transport().peer_id();
    assert!(c.register("gpu", &PeerAddr::new(peer)).is_err());
}

/// GET `/api/health` over the server's transport service, as a device.
async fn device_health(device: &Dialer, server: &Transport) -> Result<Value, String> {
    let fut = async {
        let stream = device
            .open_bi(&PeerAddr::new(server.peer_id()), SERVER_SERVICE)
            .await
            .map_err(|e| e.to_string())?;
        let mut http = http1_handshake::<Full<hyper::body::Bytes>>(stream).await.map_err(|e| e.to_string())?;
        let req = hyper::Request::get("http://ember-server/api/health").body(Full::default()).unwrap();
        let resp = http.send_request(req).await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("status {}", resp.status()));
        }
        let body = resp.into_body().collect().await.map_err(|e| e.to_string())?.to_bytes();
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    };
    tokio::time::timeout(Duration::from_secs(5), fut).await.map_err(|_| "timed out".to_string())?
}

#[tokio::test]
async fn server_api_over_the_transport_admits_only_devices() {
    let net = MemNetwork::new();
    let (server_t, phone_t, stranger_t) = (net.transport(), net.transport(), net.transport());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let devices = Devices::open(store.clone()).unwrap();
    let sessions = Sessions::new(store, vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let app = ember_server::api::router(sessions);
    tokio::spawn(server_transport::serve(&server_t, app, devices.gate().clone()).unwrap());

    let phone = Dialer::new(phone_t.clone());
    // Not yet a device: refused at accept.
    assert!(device_health(&phone, &server_t).await.is_err());

    // Added through the local devices API.
    let admin = ember_server::devices::api::router(devices.clone());
    let (st, d) = call(&admin, Method::POST, "/api/devices", Some(json!({ "peer_id": phone_t.peer_id().to_string(), "name": "phone" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    let h = device_health(&phone, &server_t).await.unwrap();
    assert_eq!(h["ok"], true);

    // A stranger is still refused.
    assert!(device_health(&Dialer::new(stranger_t), &server_t).await.is_err());

    // Revoke: the phone's open connection is closed at once, and it cannot reconnect.
    let conn = phone.connection(&PeerAddr::new(server_t.peer_id()), SERVER_SERVICE).await.unwrap();
    let (st, out) = call(&admin, Method::DELETE, &format!("/api/devices/{}", phone_t.peer_id()), None).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["closed"], 1);
    within(conn.closed()).await;
    assert!(device_health(&phone, &server_t).await.is_err());
    let (st, _) = call(&admin, Method::DELETE, &format!("/api/devices/{}", phone_t.peer_id()), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// FR-A12: Codex can read a file and execute a command on a node with just the work service.
#[tokio::test]
async fn fr_a12_codex_uses_exec_and_file_work_without_a_node_http_service() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let net = MemNetwork::new();
    let server_t = net.transport();
    let node_t = net.transport();
    let server = start_server(server_t.clone());
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    std::fs::write(root.join("node-only.txt"), b"hello from work").unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(ember_node::work::serve(&node_t, node, gate).unwrap());
    let computer = server.computers.registry().insert_peer("work-only", &node_t.local_addr()).unwrap();
    let mut session = record("codex-work", AgentKind::Codex);
    session.cwd = root.to_str().unwrap().into();
    server.computers.registry().set_session_computer(&session.id, &computer.id, None, None).unwrap();
    let mut start = StartRequest::default();
    server.computers.configure_start(&session, &mut start).unwrap();

    let (mut socket, _) = within(tokio_tungstenite::connect_async(start.remote.unwrap().exec_server_url)).await.unwrap();
    for request in [
        json!({ "id": 1, "method": "initialize", "params": { "clientName": "ember-test" } }),
        json!({ "id": 2, "method": "fs/readFile", "params": { "path": reqwest::Url::from_file_path(root.join("node-only.txt")).unwrap().as_str() } }),
        json!({ "id": 3, "method": "process/start", "params": {
            "processId": "work-process", "cwd": reqwest::Url::from_directory_path(&root).unwrap().as_str(),
            "argv": ["/bin/sh", "-c", "printf remote-work"], "env": {}, "tty": false
        } }),
    ] {
        socket.send(Message::text(request.to_string())).await.unwrap();
        let reply = loop {
            let text = within(socket.next()).await.unwrap().unwrap().into_text().unwrap();
            let reply: Value = serde_json::from_str(&text).unwrap();
            if reply["id"] == request["id"] {
                break reply;
            }
        };
        assert!(reply.get("error").is_none(), "{reply}");
        match request["id"].as_u64().unwrap() {
            1 => assert!(reply["result"]["sessionId"].is_string(), "{reply}"),
            2 => assert_eq!(reply["result"]["dataBase64"], "aGVsbG8gZnJvbSB3b3Jr"),
            _ => assert_eq!(reply["result"]["processId"], "work-process"),
        }
        if request["id"] == 1 {
            socket.send(Message::text(json!({ "method": "initialized" }).to_string())).await.unwrap();
        }
    }
    let mut output = String::new();
    loop {
        let text = within(socket.next()).await.unwrap().unwrap().into_text().unwrap();
        let event: Value = serde_json::from_str(&text).unwrap();
        match event["method"].as_str() {
            Some("process/output") => output.push_str(event["params"]["chunk"].as_str().unwrap()),
            Some("process/exited") => {
                assert_eq!(event["params"]["exitCode"], 0, "{event}");
                break;
            }
            other => panic!("unexpected event {other:?}: {event}"),
        }
    }
    assert_eq!(output, "cmVtb3RlLXdvcms=");
}
