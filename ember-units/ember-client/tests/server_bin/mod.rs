//! The real `ember-server` binary as a subprocess for the client's tests (SPEC FR-D1 test hooks,
//! #1183): the client never links the server; it talks to it over HTTP and the transport.
//!
//! `EMBER_SERVER_BIN` names the binary (CI builds it with the `local-node` feature and exports
//! it). Without it a test is skipped with a message, except in CI (`CI` set), where it fails.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The variable naming the server binary.
pub const BIN_ENV: &str = "EMBER_SERVER_BIN";

/// A running server binary with its own data dir; killed when dropped.
pub struct Server {
    child: Child,
    pub addr: SocketAddr,
    pub url: String,
    pub token: String,
    /// The transport's loopback address, when started with [`Options::transport`].
    pub transport: Option<SocketAddr>,
    pub data_dir: PathBuf,
    _dir: tempfile::TempDir,
}

/// How to start the server.
#[derive(Default, Clone)]
pub struct Options {
    /// Also bind the transport on loopback (`EMBER_TRANSPORT=1`).
    pub transport: bool,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
}

/// The binary, or `None` (with a message) when a local run has no `EMBER_SERVER_BIN`. In CI a
/// missing variable fails the test.
pub fn binary() -> Option<PathBuf> {
    match std::env::var_os(BIN_ENV).filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None if std::env::var_os("CI").is_some() => panic!("{BIN_ENV} is not set in CI: build ember-server and export its path"),
        None => {
            eprintln!("skipped: set {BIN_ENV} to an ember-server binary built with the local-node feature");
            None
        }
    }
}

/// Starts the server, or `None` when [`binary`] gives none. Use as
/// `let Some(server) = server_bin::start(Options::default()).await else { return };`.
pub async fn start(opts: Options) -> Option<Server> {
    let bin = binary()?;
    let dir = tempfile::tempdir().expect("a temp dir");
    let data_dir = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let port = free_port();
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut cmd = Command::new(&bin);
    cmd.env("EMBER_DATA_DIR", &data_dir)
        .env("HOME", &home)
        .env("EMBER_LISTEN", addr.to_string())
        .env("EMBER_SCRIPTED_AGENT", "1")
        .env("EMBER_TEST_HOOKS", "1")
        .env("EMBER_SESSION_SHIM", "off")
        .env("EMBER_OWNER_PRESENCE", "warn")
        .env("EMBER_NODE_KEEP_PTY", "0")
        .env("EMBER_KEYSTORE", "file")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let transport = opts.transport.then(|| {
        let t: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
        cmd.env("EMBER_TRANSPORT", "1").env("EMBER_TRANSPORT_LISTEN", t.to_string());
        t
    });
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    let child = cmd.spawn().unwrap_or_else(|e| panic!("cannot start {}: {e}", bin.display()));
    let token = wait_ready(addr, &data_dir).await;
    Some(Server { child, addr, url: format!("http://{addr}"), token, transport, data_dir, _dir: dir })
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Waits until the server answers on `addr` and its token file exists; answers the token.
async fn wait_ready(addr: SocketAddr, data_dir: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let token = std::fs::read_to_string(data_dir.join("server-token")).ok().map(|t| t.trim().to_string());
        if let Some(token) = token.filter(|t| !t.is_empty()) {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                return token;
            }
        }
        assert!(Instant::now() < deadline, "ember-server did not start on {addr} within 30 s");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Server {
    /// A request builder for `path` with the server token.
    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new().request(method, format!("{}{path}", self.url)).bearer_auth(&self.token)
    }

    /// Records one agent event in session `id` (`POST /api/test-hooks/sessions/{id}/events`).
    pub async fn record_event(&self, id: &str, event: serde_json::Value) {
        let r = self.request(reqwest::Method::POST, &format!("/api/test-hooks/sessions/{id}/events")).json(&event).send().await.unwrap();
        assert!(r.status().is_success(), "record_event: {}", r.status());
    }

    /// Releases agent runs idle for `idle` and answers their session ids.
    pub async fn reap_idle(&self, idle: Duration) -> Vec<String> {
        let r = self
            .request(reqwest::Method::POST, "/api/test-hooks/reap-idle")
            .json(&serde_json::json!({ "idle_ms": idle.as_millis() as u64 }))
            .send()
            .await
            .unwrap();
        let v: serde_json::Value = r.json().await.unwrap();
        serde_json::from_value(v["released"].clone()).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---- Transport identity, the home folder and a second node (FR-F14, FR-W4d, #1183) ----

impl Server {
    /// The server's `HOME`, which its local node is rooted at (canonical, so paths compare equal
    /// to the ones the node reports).
    pub fn home(&self) -> PathBuf {
        self._dir.path().join("home").canonicalize().expect("the server home exists")
    }

    /// The server's transport address (identity from `<data dir>/transport.key`, direct address
    /// the loopback listener), once the listener accepts. Needs [`Options::transport`].
    pub async fn transport_peer(&self) -> ember_network::transport::PeerAddr {
        use ember_network::transport::{PeerAddr, SecretKey};
        let direct = self.transport.expect("start the server with Options { transport: true, .. }");
        let key_file = self.data_dir.join("transport.key");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if key_file.exists() && tokio::net::TcpStream::connect(direct).await.is_ok() {
                let peer = SecretKey::load_or_generate(&key_file).expect("the server's transport key").peer_id();
                return PeerAddr { peer, relays: Vec::new(), direct: vec![direct] };
            }
            assert!(Instant::now() < deadline, "the server's transport did not come up on {direct} within 30 s");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Registers a node as a computer by its peer id (FR-X9h) and answers the computer's id.
    pub async fn register_computer(&self, name: &str, node: &NodeProc) -> String {
        let r = self
            .request(reqwest::Method::POST, "/api/computers")
            .json(&serde_json::json!({ "name": name, "peer": node.addr.peer, "addrs": node.addr.direct }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201, "register {name}: {}", r.text().await.unwrap_or_default());
        let v: serde_json::Value = r.json().await.unwrap();
        v["id"].as_str().expect("the computer's id").to_string()
    }
}

/// The variable naming the node binary.
pub const NODE_BIN_ENV: &str = "EMBER_NODE_BIN";

/// The node binary, or `None` (with a message) when a local run has no `EMBER_NODE_BIN`. In CI a
/// missing variable fails the test.
pub fn node_binary() -> Option<PathBuf> {
    match std::env::var_os(NODE_BIN_ENV).filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None if std::env::var_os("CI").is_some() => panic!("{NODE_BIN_ENV} is not set in CI: build ember-node and export its path"),
        None => {
            eprintln!("skipped: set {NODE_BIN_ENV} to an ember-node binary");
            None
        }
    }
}

/// A running `ember-node` binary on the transport, with its own state dir and home; killed when
/// dropped.
pub struct NodeProc {
    child: Child,
    /// Its transport identity and the addresses printed at start (with a loopback twin of each
    /// direct port).
    pub addr: ember_network::transport::PeerAddr,
    pub home: PathBuf,
    pub state_dir: PathBuf,
    _dir: tempfile::TempDir,
}

/// Starts the node binary admitting only `server` over the transport, or `None` when
/// [`node_binary`] gives none.
pub async fn start_node(server: ember_network::transport::PeerId) -> Option<NodeProc> {
    use std::io::BufRead;
    let bin = node_binary()?;
    let dir = tempfile::tempdir().expect("a temp dir");
    let home = dir.path().join("home");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(&bin)
        .env("HOME", &home)
        .env("EMBER_NODE_ROOTS", &home)
        .env("EMBER_NODE_STATE_DIR", &state_dir)
        .env("EMBER_NODE_LISTEN", format!("127.0.0.1:{}", free_port()))
        .env("EMBER_NODE_ALLOWED_PEERS", server.to_string())
        .env("EMBER_NODE_KEEP_PTY", "0")
        .env("EMBER_KEYSTORE", "file")
        .env("EMBER_HUB_URL", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot start {}: {e}", bin.display()));
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    // Keeps draining after the address line, so the node never meets a closed pipe.
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(json) = line.strip_prefix("ember node peer addr: ") {
                let _ = tx.send(json.to_string());
            }
        }
    });
    let json = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(60)))
        .await
        .unwrap()
        .expect("ember-node printed no peer addr within 60 s");
    let mut addr: ember_network::transport::PeerAddr = serde_json::from_str(&json).expect("the node's peer addr");
    let loopback: Vec<SocketAddr> = addr.direct.iter().map(|a| SocketAddr::from(([127, 0, 0, 1], a.port()))).collect();
    for a in loopback {
        if !addr.direct.contains(&a) {
            addr.direct.push(a);
        }
    }
    Some(NodeProc { child, addr, home, state_dir, _dir: dir })
}

impl Drop for NodeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
