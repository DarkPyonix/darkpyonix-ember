//! Node OSE work against a fake manager and a TCP echo endpoint.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post, put};
use axum::{Json, Router};
use ember_node::api::Node;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, Transport};
use ember_network::work::{ose_relay_event, OseTarget, RefusalCode};
use ember_network::work::client::{OseRelay, WorkClient};
use ember_node::config::NodeConfig;
use ember_node::editor_manager::{EditorRelays, ManagerEndpoint, ManagerSource};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "node-token";
const MANAGER_TOKEN: &str = "manager-master-token-0123456789";
const TICKET: &str = "ticket-abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdef";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const WAIT: Duration = Duration::from_secs(20);

/// A VSIX the manager stored: the hash in the path and the bytes.
type StoredVsix = (String, Vec<u8>);

/// What the fake manager answers to a launch, and what it saw.
#[derive(Clone)]
struct FakeManager {
    /// The status of `launch`: 200 answers a ticket, anything else `{code, error}`.
    launch_status: Arc<Mutex<u16>>,
    /// The status and body of `extensions`.
    install_answer: Arc<Mutex<(u16, Value)>>,
    launches: Arc<AtomicUsize>,
    /// `(runtime, path, body)` of every control request.
    seen: Arc<Mutex<Vec<(String, String, Value)>>>,
    /// The VSIX files stored, by the hash in the path.
    stored: Arc<Mutex<Vec<StoredVsix>>>,
}

impl FakeManager {
    fn new() -> Self {
        FakeManager {
            launch_status: Arc::new(Mutex::new(200)),
            install_answer: Arc::new(Mutex::new((200, json!({ "installed": true, "id": "a.b", "output": "ok" })))),
            launches: Arc::new(AtomicUsize::new(0)),
            seen: Arc::new(Mutex::new(Vec::new())),
            stored: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

fn bearer_ok(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {MANAGER_TOKEN}"))
}

async fn fake_launch(State(m): State<FakeManager>, AxPath(runtime): AxPath<String>, headers: HeaderMap) -> Response {
    if !bearer_ok(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": "unauthorized", "error": "bad token" }))).into_response();
    }
    m.launches.fetch_add(1, Ordering::SeqCst);
    m.seen.lock().unwrap().push((runtime.clone(), "launch".into(), Value::Null));
    let status = *m.launch_status.lock().unwrap();
    match status {
        200 => Json(json!({
            "ticket": TICKET, "path": format!("/ide/{runtime}/"), "commit": COMMIT, "version": "1.139.1"
        }))
        .into_response(),
        409 => (
            StatusCode::CONFLICT,
            Json(json!({ "code": "editor_not_installed", "error": "the ose editor server is not installed" })),
        )
            .into_response(),
        other => (StatusCode::from_u16(other).unwrap(), Json(json!({ "code": "boom", "error": "manager trouble" })))
            .into_response(),
    }
}

async fn fake_extensions(
    State(m): State<FakeManager>,
    AxPath(runtime): AxPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !bearer_ok(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": "unauthorized", "error": "bad token" }))).into_response();
    }
    m.seen.lock().unwrap().push((runtime, "extensions".into(), body));
    let (status, body) = m.install_answer.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
}

async fn fake_uninstall(
    State(m): State<FakeManager>,
    AxPath((runtime, extension)): AxPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !bearer_ok(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": "unauthorized", "error": "bad token" }))).into_response();
    }
    m.seen.lock().unwrap().push((runtime, "uninstall".into(), Value::String(extension)));
    let (status, body) = m.install_answer.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
}

async fn fake_status(headers: HeaderMap) -> Response {
    if !bearer_ok(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": "unauthorized", "error": "bad token" }))).into_response();
    }
    Json(json!({ "runtimes": [
        { "runtime": "vsc", "version": "1.150.0" },
        { "runtime": "ose", "version": "1.139.1" },
    ] }))
    .into_response()
}

async fn fake_put_vsix(
    State(m): State<FakeManager>,
    AxPath(sha256): AxPath<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !bearer_ok(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "code": "unauthorized", "error": "bad token" }))).into_response();
    }
    m.stored.lock().unwrap().push((sha256, body.to_vec()));
    StatusCode::CREATED.into_response()
}

/// The fake manager on a loopback port: its url and its state.
async fn start_manager() -> (String, FakeManager) {
    let m = FakeManager::new();
    let app = Router::new()
        .route("/api/editor", axum::routing::get(fake_status))
        .route("/api/editor/{runtime}/launch", post(fake_launch))
        .route("/api/editor/{runtime}/extensions", post(fake_extensions))
        .route("/api/editor/{runtime}/extensions/{extension}", delete(fake_uninstall))
        .route("/api/editor/vsix/{sha256}", put(fake_put_vsix).layer(axum::extract::DefaultBodyLimit::disable()))
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, m)
}

/// What the echoing endpoint saw: every byte, and how many connections are open now.
#[derive(Clone, Default)]
struct Echo {
    received: Arc<Mutex<Vec<u8>>>,
    live: Arc<AtomicUsize>,
    /// The bytes of each read, in order (a client message arrives as one write).
    reads: Arc<Mutex<Vec<Vec<u8>>>>,
}

/// A loopback TCP "manager endpoint" that records what it receives and echoes it back.
async fn start_echo() -> (SocketAddr, Echo) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let echo = Echo::default();
    let bg = echo.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let echo = bg.clone();
            echo.live.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            echo.received.lock().unwrap().extend_from_slice(&buf[..n]);
                            echo.reads.lock().unwrap().push(buf[..n].to_vec());
                            if s.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                echo.live.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    (addr, echo)
}

struct Fx {
    client: WorkClient,
    node_transport: Transport,
    net: MemNetwork,
    root: PathBuf,
    outside: PathBuf,
    editor: Arc<EditorRelays>,
    _dir: tempfile::TempDir,
}

/// A work receiver backed by `editor`.
async fn start(editor: EditorRelays) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let base_dir = dir.path().canonicalize().unwrap();
    let root = base_dir.join("root");
    let outside = base_dir.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let editor = Arc::new(editor);
    let node = Node::with_editor(NodeConfig::new(TOKEN, vec![root.clone()]), editor.clone()).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(ember_node::work::serve(&node_t, node, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t), node_t.peer_id());
    Fx { client, node_transport: node_t, net, root, outside, editor, _dir: dir }
}

async fn read_bytes(relay: &mut OseRelay, want: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < want {
        match tokio::time::timeout(WAIT, relay.next()).await.unwrap().unwrap() {
            Some(ose_relay_event::Kind::Data(data)) => out.extend_from_slice(&data),
            other => panic!("the relay ended after {} of {want} bytes: {other:?}", out.len()),
        }
    }
    out
}

#[tokio::test]
async fn fr_w4b_launch_asks_the_manager_and_answers_path_and_ticket() {
    let (url, m) = start_manager().await;
    let f = start(EditorRelays::new(ManagerSource::fixed(url, MANAGER_TOKEN))).await;

    let bad = WorkClient::new(Dialer::new(f.net.transport()), f.node_transport.peer_id());
    let error = bad.ide_ose(&f.root).await.unwrap_err();
    assert!(matches!(error, ember_network::work::client::WorkError::Unauthorized), "{error}");
    assert_eq!(m.launches.load(Ordering::SeqCst), 0);

    for target in [OseTarget::Ember, OseTarget::Vscode] {
        let launch = f.client.ide_ose_for(&f.root, target).await.unwrap();
        assert_eq!(launch.launch_id.len(), 32);
        assert!(launch.launch_id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(launch.path, "/ide/ose/");
        assert_eq!(launch.ticket, TICKET);
        assert_eq!(launch.ose_commit.as_deref(), Some(COMMIT));
        assert!(!format!("{launch:?}").contains(TICKET), "the ticket is printed");
    }
    assert!(m.seen.lock().unwrap().iter().all(|(runtime, _, _)| runtime == "ose"), "both targets use ose");

    // Each launch is its own id.
    let a = f.client.ide_ose(&f.root).await.unwrap();
    let b = f.client.ide_ose(&f.root).await.unwrap();
    assert_ne!(a.launch_id, b.launch_id);

    // Folder checks are the node's, before the manager.
    let before = m.launches.load(Ordering::SeqCst);
    let e = f.client.ide_ose(&f.outside).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ForbiddenPath));
    let e = f.client.ide_ose(f.root.join("missing")).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::NotFound));
    let e = f.client.ide_ose("relative/folder").await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::BadRequest));
    let file = f.root.join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let e = f.client.ide_ose(&file).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::BadRequest));
    assert_eq!(m.launches.load(Ordering::SeqCst), before, "a refused folder reached the manager");
}

/// FR-W4b (D55): the relay joins the client's bytes to the manager's endpoint and back, one write
/// per client message (`FR-N9.1`), with nothing replaced; an unknown launch is 404 before the
/// relay opens, the limit is a conflict, and closing the client closes the
/// connection to the manager.
#[tokio::test]
async fn fr_w4b_relay_joins_the_manager_endpoint_without_replacement() {
    let (addr, echo) = start_echo().await;
    let endpoint = ManagerEndpoint { url: format!("http://{addr}"), token: MANAGER_TOKEN.into() };
    let f = start(EditorRelays::new(ManagerSource::fixed(endpoint.url.clone(), MANAGER_TOKEN)).with_relay_limits(1, 64)).await;
    let launch_id = f.editor.register_launch_for_test(endpoint);

    let e = f.client.ide_ose_relay("0123456789abcdef0123456789abcdef").await.err().unwrap();
    assert_eq!(e.code(), Some(RefusalCode::NotFound));
    assert_eq!(echo.live.load(Ordering::SeqCst), 0, "an unknown launch must dial nothing");

    let mut ws = f.client.ide_ose_relay(&launch_id).await.unwrap();
    // A 64-character token-like value and the ticket cookie pass unchanged.
    let token_like = "p".repeat(64);
    let mut first = format!(
        "GET /ide/ose/?folder=/w&dpx-ticket={TICKET}&tkn={token_like} HTTP/1.1\r\nCookie: dpx-editor={TICKET}\r\n\r\n"
    )
    .into_bytes();
    first.resize(9000, b'x');
    ws.send_bytes(&first).await.unwrap();
    assert_eq!(read_bytes(&mut ws, first.len()).await, first);
    let second = b"second message".to_vec();
    ws.send_bytes(&second).await.unwrap();
    assert_eq!(read_bytes(&mut ws, second.len()).await, second);
    let seen = echo.received.lock().unwrap().clone();
    assert_eq!(seen, [first.clone(), second.clone()].concat(), "the manager got other bytes than the client sent");
    assert!(!seen.windows(MANAGER_TOKEN.len()).any(|w| w == MANAGER_TOKEN.as_bytes()), "the relay added the manager token");

    // The limit of one relay per launch.
    let e = f.client.ide_ose_relay(&launch_id).await.err().unwrap();
    assert_eq!(e.code(), Some(RefusalCode::Conflict));

    drop(ws);
    let deadline = std::time::Instant::now() + WAIT;
    while echo.live.load(Ordering::SeqCst) != 0 {
        assert!(std::time::Instant::now() < deadline, "the connection to the manager stayed open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A manager that is gone: the relay closes with 1011.
    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone_url = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    let dead = f.editor.register_launch_for_test(ManagerEndpoint { url: gone_url, token: MANAGER_TOKEN.into() });
    let mut ws = f.client.ide_ose_relay(&dead).await.unwrap();
    let event = tokio::time::timeout(WAIT, ws.next()).await.unwrap().unwrap();
    assert_eq!(event, Some(ose_relay_event::Kind::ManagerUnavailable(ember_network::work::Empty {})));
}

/// FR-W4b (D55): with no manager known, a launch is 503 `manager_not_installed` and an install
/// is the same.
#[tokio::test]
async fn fr_w4b_no_manager_refuses_launch_and_install() {
    let f = start(EditorRelays::new(ManagerSource::none())).await;
    let e = f.client.ide_ose(&f.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ManagerNotInstalled));
    let error = f.client.install_ose_extension("a.b", None).await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::ManagerNotInstalled));
}

/// FR-W4b (D55): the manager's 409 is 503 `ose_not_installed` with its reason and the install
/// step (FR-W4 step 6), another refusal
/// (here a wrong manager token, 401) is 502 `manager_error`, and a manager that does not answer is
/// 502 `manager_unreachable`.
#[tokio::test]
async fn fr_w4b_manager_refusal_maps_to_codes() {
    let (url, m) = start_manager().await;
    let f = start(EditorRelays::new(ManagerSource::fixed(url.clone(), MANAGER_TOKEN))).await;

    *m.launch_status.lock().unwrap() = 409;
    let e = f.client.ide_ose(&f.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::OseNotInstalled));
    assert!(e.to_string().contains("the ose editor server is not installed"));
    assert!(e.to_string().contains("OSE is not installed on this computer"), "{e}");
    let step = format!("darkpyonix editor install --runtime ose --release {}", ember_node::editor_manager::OSE_RELEASE);
    assert!(e.to_string().contains(&step), "the refusal names the install step: {e}");

    *m.launch_status.lock().unwrap() = 500;
    let e = f.client.ide_ose(&f.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ManagerError));

    let wrong = start(EditorRelays::new(ManagerSource::fixed(url, "not-the-master-token"))).await;
    let e = wrong.client.ide_ose(&wrong.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ManagerError));

    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone_url = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    let dead = start(EditorRelays::new(ManagerSource::fixed(gone_url, MANAGER_TOKEN))).await;
    let e = dead.client.ide_ose(&dead.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ManagerUnreachable));
    let error = dead.client.install_ose_extension("a.b", None).await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::ManagerUnreachable));
}

/// FR-W4b (3) (D55): an install is checked (400 for a bad body or id, nothing forwarded) and then
/// forwarded to the manager's `POST /api/editor/ose/extensions`, whose status and body come back
/// unchanged.
#[tokio::test]
async fn fr_w4b_extensions_forward_to_the_manager() {
    let (url, m) = start_manager().await;
    let f = start(EditorRelays::new(ManagerSource::fixed(url, MANAGER_TOKEN))).await;

    let (status, body) = f.client.install_ose_extension("redhat.vscode-yaml", Some("2.0.0")).await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({ "installed": true, "id": "a.b", "output": "ok" }));
    {
        let seen = m.seen.lock().unwrap();
        let (runtime, what, sent) = seen.last().unwrap();
        assert_eq!((runtime.as_str(), what.as_str()), ("ose", "extensions"));
        assert_eq!(*sent, json!({ "id": "redhat.vscode-yaml", "version": "2.0.0" }));
    }

    // A refusal of the manager keeps its status and body.
    *m.install_answer.lock().unwrap() = (409, json!({ "code": "busy", "error": "an install is already running" }));
    let (status, body) = f.client.install_ose_extension("a.b", None).await.unwrap();
    assert_eq!(status, 409);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({ "code": "busy", "error": "an install is already running" }));
    *m.install_answer.lock().unwrap() = (502, json!({ "error": "install failed", "output": "x", "installed": false }));
    let (status, body) = f.client.install_ose_extension("a.b", None).await.unwrap();
    assert_eq!(status, 502);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["output"], "x");

    let before = m.seen.lock().unwrap().len();
    let error = f.client.install_ose_extension("../../etc", None).await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::BadRequest));
    assert_eq!(m.seen.lock().unwrap().len(), before);
}

/// FR-W4c (D55): an uninstall is checked (400 for a bad id, nothing forwarded) and then forwarded
/// to the manager's `DELETE /api/editor/ose/extensions/{extension}`, whose status and body come
/// back unchanged; with no manager it is 503 like an install.
#[tokio::test]
async fn fr_w4c_uninstall_forwards_to_the_manager() {
    let (url, m) = start_manager().await;
    let f = start(EditorRelays::new(ManagerSource::fixed(url, MANAGER_TOKEN))).await;
    let del = |client: WorkClient, ext: &'static str| async move {
        client.remove_ose_extension(ext).await
    };

    *m.install_answer.lock().unwrap() = (200, json!({ "uninstalled": true, "id": "redhat.vscode-yaml", "output": "ok" }));
    let (status, body) = del(f.client.clone(), "redhat.vscode-yaml").await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["uninstalled"], true);
    {
        let seen = m.seen.lock().unwrap();
        let (runtime, what, sent) = seen.last().unwrap();
        assert_eq!((runtime.as_str(), what.as_str()), ("ose", "uninstall"));
        assert_eq!(*sent, json!("redhat.vscode-yaml"));
    }

    // A refusal of the manager keeps its status and body.
    *m.install_answer.lock().unwrap() = (409, json!({ "code": "busy", "error": "an install is already running" }));
    let (status, body) = del(f.client.clone(), "a.b").await.unwrap();
    assert_eq!(status, 409);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "busy");

    // Bad ids never reach the manager.
    let before = m.seen.lock().unwrap().len();
    for bad in ["-a.b", "a.b%401.2.3", "nodot"] {
        let error = del(f.client.clone(), bad).await.unwrap_err();
        assert_eq!(error.code(), Some(RefusalCode::BadRequest), "{bad}");
    }
    assert_eq!(m.seen.lock().unwrap().len(), before);

    let none = start(EditorRelays::new(ManagerSource::none())).await;
    let error = del(none.client.clone(), "a.b").await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::ManagerNotInstalled));
}

/// FR-L31.14a (4): the node tells the version of its OSE, by which the server chooses an
/// extension's version. A node whose manager does not answer tells none.
#[tokio::test]
async fn fr_l31_14a_the_node_tells_its_ose_version_when_asked() {
    let (url, _m) = start_manager().await;
    let f = start(EditorRelays::new(ManagerSource::fixed(url, MANAGER_TOKEN))).await;
    assert_eq!(f.client.with_editor().await.unwrap().ose_version.as_deref(), Some("1.139.1"));
    assert_eq!(f.client.describe_now().await.unwrap().ose_version, None, "only when asked");

    let f = start(EditorRelays::new(ManagerSource::fixed("http://127.0.0.1:1", MANAGER_TOKEN))).await;
    assert_eq!(f.client.with_editor().await.unwrap().ose_version, None);
}

/// FR-L31.14a (4) (#1483): a VSIX larger than one work frame reaches the manager's store in
/// chunks, checked against its size and SHA-256, and an install that names the hash asks the
/// manager for that file.
#[tokio::test]
async fn fr_l31_14a_a_vsix_from_the_server_is_stored_and_installed_by_hash() {
    use sha2::{Digest, Sha256};
    let (url, m) = start_manager().await;
    let f = start(EditorRelays::new(ManagerSource::fixed(url, MANAGER_TOKEN))).await;
    let data: Vec<u8> = (0..3 * ember_network::work::MAX_FRAME).map(|i| (i % 251) as u8).collect();
    let sha: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();

    f.client.put_ose_vsix(&sha, &data).await.unwrap();
    {
        let stored = m.stored.lock().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].0, sha);
        assert!(stored[0].1 == data, "the manager has the same bytes");
    }
    let (status, _) = f.client.install_ose_vsix("acme.tool", "1.2.0", &sha).await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(m.seen.lock().unwrap().last().unwrap().2, json!({ "id": "acme.tool", "version": "1.2.0", "vsix": sha }));

    // A wrong hash and a hash that is no hash are refused, and the manager is not asked.
    let before = m.seen.lock().unwrap().len();
    for bad in ["ab".repeat(32), "../../etc".into(), sha.to_uppercase()] {
        let error = f.client.put_ose_vsix(&bad, &data).await.unwrap_err();
        assert_eq!(error.code(), Some(RefusalCode::BadRequest), "{bad}: {error}");
    }
    let error = f.client.install_ose_vsix("acme.tool", "1.2.0", "../x.vsix").await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::BadRequest));
    assert_eq!(m.stored.lock().unwrap().len(), 1);
    assert_eq!(m.seen.lock().unwrap().len(), before);
}
