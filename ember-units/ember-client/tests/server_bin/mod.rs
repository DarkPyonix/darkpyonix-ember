//! The real `ember-server` binary as a subprocess for the client's tests (SPEC FR-D1 test hooks,
//! #1183): the client never links the server; it talks to it over HTTP and the transport.
//!
//! `EMBER_SERVER_BIN` names the binary (CI builds it with the `local-node` and `scripted-agent`
//! features and exports it). Without it a test is skipped with a message, except in CI (`CI` set), where it fails.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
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
    /// The lines the server printed on standard output so far, when started with
    /// [`Options::stdout`] (e.g. the owner door's console code).
    pub stdout: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The data dir holds the owner door socket, so it stays inside the repository (FR-D3a).
    _dir: ember_platform::test_support::ScratchSocketDir,
    /// `EMBER_SOCKET_DIR` for the binary: its sockets stay inside the repository (FR-D3a).
    sockets: ember_platform::test_support::ScratchSocketDir,
    /// The `darkpyonix` its local node makes terminals with (`DARKPYONIX_BIN`, FR-P9).
    darkpyonix: PathBuf,
    /// The test's own keepers when [`Options::darkpyonix`] names none; ends every keeper the test
    /// made.
    _keepers: Option<ember_platform::test_support::CoreKeepers>,
}

/// How to start the server.
#[derive(Default, Clone)]
pub struct Options {
    /// Also bind the transport on loopback (`EMBER_TRANSPORT=1`).
    pub transport: bool,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
    /// Listen on this address instead of a free port, e.g. one a client already dials.
    pub listen: Option<SocketAddr>,
    /// Start with this server token (written to `<data dir>/server-token`, mode 0600, before
    /// start; the server keeps a token it finds), e.g. one a client already holds.
    pub token: Option<String>,
    /// Keep the server's standard output in [`Server::stdout`] instead of dropping it.
    pub stdout: bool,
    /// The `darkpyonix` its local node runs, e.g. the core manager binary whose keepers another
    /// program (the OSE editor, FR-P9) made; give its `DARKPYONIX_HOME` in [`Options::env`]. None:
    /// the test's own [`CoreKeepers`](ember_platform::test_support::CoreKeepers).
    pub darkpyonix: Option<PathBuf>,
}

/// The binary, or `None` (with a message) when a local run has no `EMBER_SERVER_BIN`. In CI a
/// missing variable fails the test.
pub fn binary() -> Option<PathBuf> {
    match std::env::var_os(BIN_ENV).filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None if std::env::var_os("CI").is_some() => panic!("{BIN_ENV} is not set in CI: build ember-server and export its path"),
        None => {
            eprintln!("skipped: set {BIN_ENV} to an ember-server binary built with the local-node and scripted-agent features");
            None
        }
    }
}

/// Starts the server, or `None` when [`binary`] gives none. Use as
/// `let Some(server) = server_bin::start(Options::default()).await else { return };`.
pub async fn start(opts: Options) -> Option<Server> {
    start_on(opts, free_port).await
}

/// [`start`] on the ports `port` gives: the HTTP one, then the transport's. Another program can take
/// a port before the server binds it; then the server ends, and it is started again on new ones.
pub async fn start_on(opts: Options, mut port: impl FnMut() -> u16) -> Option<Server> {
    binary()?;
    let dir = ember_platform::test_support::ScratchSocketDir::new();
    let sockets = ember_platform::test_support::ScratchSocketDir::new();
    let keepers = opts.darkpyonix.is_none().then(ember_platform::test_support::CoreKeepers::new);
    let darkpyonix = opts.darkpyonix.clone().unwrap_or_else(|| keepers.as_ref().expect("own keepers").bin().to_path_buf());
    let data_dir = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    if let Some(token) = &opts.token {
        write_token(&data_dir, token);
    }
    let mut attempt = 1;
    let (child, addr, transport, stdout, token) = loop {
        let addr = opts.listen.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], port())));
        let transport = opts.transport.then(|| SocketAddr::from(([127, 0, 0, 1], port())));
        let (mut child, stdout, stderr) = spawn(&opts, addr, transport, &data_dir, &home, sockets.path(), &darkpyonix);
        match wait_ready(&mut child, addr, &data_dir).await {
            Ok(token) => break (child, addr, transport, stdout, token),
            Err(status) => {
                let said = stderr.join().unwrap();
                assert!(said.contains(&port_taken()) && attempt < 5, "ember-server ended at start ({status}): {said}");
                attempt += 1;
            }
        }
    };
    Some(Server { child, addr, url: format!("http://{addr}"), token, transport, data_dir, stdout, _dir: dir, sockets, darkpyonix, _keepers: keepers })
}

/// What this system says when a port is taken, as the server prints it.
fn port_taken() -> String {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::net::TcpListener::bind(held.local_addr().unwrap()).unwrap_err().to_string()
}

/// Starts the binary for [`start_on`]. The thread passes its standard error on and answers all of it
/// when the binary has ended.
fn spawn(
    opts: &Options,
    addr: SocketAddr,
    transport: Option<SocketAddr>,
    data_dir: &Path,
    home: &Path,
    sockets: &Path,
    darkpyonix: &Path,
) -> (Child, std::sync::Arc<std::sync::Mutex<Vec<String>>>, std::thread::JoinHandle<String>) {
    use std::io::BufRead;
    let bin = binary().expect("checked by start_on");
    let mut cmd = Command::new(&bin);
    cmd.env("EMBER_DATA_DIR", data_dir)
        .env(ember_platform::test_support::ScratchSocketDir::ENV, sockets)
        .env("HOME", home)
        .env("EMBER_LISTEN", addr.to_string())
        .env("EMBER_TEST_HOOKS", "1")
        .env("EMBER_SESSION_SHIM", "off")
        .env("EMBER_OWNER_PRESENCE", "warn")
        .env("DARKPYONIX_BIN", darkpyonix)
        .env("EMBER_KEYSTORE", "file")
        .stdin(Stdio::null())
        .stdout(if opts.stdout { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::piped());
    if let Some(t) = transport {
        cmd.env("EMBER_TRANSPORT", "1").env("EMBER_TRANSPORT_LISTEN", t.to_string());
    }
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("cannot start {}: {e}", bin.display()));
    let stdout = std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default();
    if let Some(out) = child.stdout.take() {
        let lines = stdout.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                lines.lock().unwrap().push(line);
            }
        });
    }
    let err = child.stderr.take().unwrap();
    let stderr = std::thread::spawn(move || {
        let mut said = String::new();
        for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
            eprintln!("{line}");
            said.push_str(&line);
            said.push('\n');
        }
        said
    });
    (child, stdout, stderr)
}

/// Writes `token` as the server's token file, mode 0600 as the server keeps it.
fn write_token(data_dir: &Path, token: &str) {
    std::fs::create_dir_all(data_dir).unwrap();
    let path = data_dir.join("server-token");
    std::fs::write(&path, format!("{token}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// A port that was free a moment ago.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Waits until the server answers on `addr` and its token file exists; answers the token, or how the
/// server ended before that.
async fn wait_ready(child: &mut Child, addr: SocketAddr, data_dir: &Path) -> Result<String, ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Err(status);
        }
        let token = std::fs::read_to_string(data_dir.join("server-token")).ok().map(|t| t.trim().to_string());
        if let Some(token) = token.filter(|t| !t.is_empty())
            && tokio::net::TcpStream::connect(addr).await.is_ok() {
                return Ok(token);
            }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ember-server did not start on {addr} within 30 s");
        }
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

impl Server {
    /// Stops the binary as a service manager does: SIGTERM, so it closes its transport sessions
    /// and a device's live link learns at once, then a kill if it has not exited in 10 s. Windows
    /// has no SIGTERM for a child: a kill.
    fn stop(&mut self) {
        #[cfg(unix)]
        {
            let _ = Command::new("kill").arg("-TERM").arg(self.child.id().to_string()).status();
            for _ in 0..100 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the binary printed for devices at start (`GET /api/test-hooks/transport`, SPEC FR-D1 test
/// hooks): its peer id, its peer address and the device line.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct TransportInfo {
    pub peer: ember_network::transport::PeerId,
    pub addr: ember_network::transport::PeerAddr,
    pub device_line: Option<String>,
}

/// The environment of a transport test: no public relay (`EMBER_RELAY_URL=none`), no hub
/// (`EMBER_HUB_URL=off`) and no relay role (`EMBER_SERVER_RELAY=off`), so nothing leaves
/// loopback and no fixed relay port is taken.
pub fn transport_options() -> Options {
    Options {
        transport: true,
        env: vec![
            ("EMBER_RELAY_URL".into(), "none".into()),
            ("EMBER_HUB_URL".into(), "off".into()),
            ("EMBER_SERVER_RELAY".into(), "off".into()),
        ],
        ..Default::default()
    }
}

/// A device's own network on loopback with a fresh key and no relay; dials give up after
/// two seconds, so a refused handshake fails well inside a test's timeouts.
pub async fn letify_device() -> ember_network::Network {
    letify_device_with(ember_network::transport::SecretKey::generate()).await
}

/// [`letify_device`] with `key`.
pub async fn letify_device_with(key: ember_network::transport::SecretKey) -> ember_network::Network {
    use ember_network::transport::{LetifyConfig, RelayConfig};
    use ember_network::{Network, NetworkConfig};
    let letify = LetifyConfig { connect_timeout: Duration::from_secs(2), ..LetifyConfig::default() };
    let config = NetworkConfig {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        relay: Some(RelayConfig::Disabled),
        letify,
        ..NetworkConfig::new(key)
    };
    Network::start(config).await.unwrap()
}

impl Server {
    /// What the binary printed for devices (needs the transport on).
    pub async fn transport_info(&self) -> TransportInfo {
        let r = self.request(reqwest::Method::GET, "/api/test-hooks/transport").send().await.unwrap();
        assert!(r.status().is_success(), "transport hook: {}", r.status());
        r.json().await.unwrap()
    }

    /// `POST /api/devices {peer_id, name}`.
    pub async fn add_device(&self, peer: &ember_network::transport::PeerId, name: &str) {
        let r = self
            .request(reqwest::Method::POST, "/api/devices")
            .json(&serde_json::json!({ "peer_id": peer.to_string(), "name": name }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 201, "add device: {}", r.text().await.unwrap_or_default());
    }

    /// `PATCH /api/devices/{peer} {scope}` (`full`, `read_only` or `chat_only`).
    pub async fn set_device_scope(&self, peer: &ember_network::transport::PeerId, scope: &str) {
        let r = self
            .request(reqwest::Method::PATCH, &format!("/api/devices/{peer}"))
            .json(&serde_json::json!({ "scope": scope }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "set scope: {}", r.text().await.unwrap_or_default());
    }

    /// `DELETE /api/devices/{peer}`; answers how many connections were closed.
    pub async fn remove_device(&self, peer: &ember_network::transport::PeerId) -> u64 {
        let r = self.request(reqwest::Method::DELETE, &format!("/api/devices/{peer}")).send().await.unwrap();
        assert!(r.status().is_success(), "remove device: {}", r.status());
        let v: serde_json::Value = r.json().await.unwrap();
        v["closed"].as_u64().expect("closed is a count")
    }

    /// The server's `HOME`, canonical, so paths compare equal to the ones its local node reports.
    pub fn home(&self) -> PathBuf {
        self._dir.path().join("home").canonicalize().expect("the server home exists")
    }

    /// Stops the binary and starts it again on the same data dir (so the same transport key),
    /// the same HTTP address and, with `opts.transport`, the same transport port as before;
    /// `opts.env` is applied after that, as in [`start`].
    pub async fn restart(&mut self, opts: &Options) {
        self.stop();
        self.respawn(opts).await;
    }

    /// Kills the binary at once (SIGKILL on Unix, TerminateProcess on Windows), as a crash or a
    /// power loss would end it: nothing closes its transport sessions. Then starts it again on
    /// the same data dir, key and ports (SPEC FR-N9.2).
    pub async fn kill_restart(&mut self, opts: &Options) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.respawn(opts).await;
    }

    /// Starts the binary again on the same data dir, listen address and transport port, and
    /// waits until it answers.
    async fn respawn(&mut self, opts: &Options) {
        let bin = binary().expect("a binary, since the server ran");
        let mut cmd = Command::new(&bin);
        cmd.env("EMBER_DATA_DIR", &self.data_dir)
        .env(ember_platform::test_support::ScratchSocketDir::ENV, self.sockets.path())
            .env("HOME", self.home())
            .env("EMBER_LISTEN", self.addr.to_string())
                        .env("EMBER_TEST_HOOKS", "1")
            .env("EMBER_SESSION_SHIM", "off")
            .env("EMBER_OWNER_PRESENCE", "warn")
            .env("DARKPYONIX_BIN", &self.darkpyonix)
            .env("EMBER_KEYSTORE", "file")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if opts.transport {
            let t = self.transport.expect("the server ran with the transport");
            cmd.env("EMBER_TRANSPORT", "1").env("EMBER_TRANSPORT_LISTEN", t.to_string());
        }
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        // The old token file stays; wait until the new process answers.
        self.child = cmd.spawn().unwrap_or_else(|e| panic!("cannot start {}: {e}", bin.display()));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(r) = self.request(reqwest::Method::GET, "/api/health").send().await
                && r.status().is_success() {
                    break;
                }
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("ember-server ended at its restart on {} ({status})", self.addr);
            }
            assert!(Instant::now() < deadline, "ember-server did not restart on {} within 30 s", self.addr);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.token = std::fs::read_to_string(self.data_dir.join("server-token")).unwrap().trim().to_string();
    }
}

// ---- Transport identity, the home folder and a second node (FR-F14, FR-W4d, #1183) ----

impl Server {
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
    /// `EMBER_SOCKET_DIR` for the node: its sockets stay inside the repository (FR-D3a).
    _sockets: ember_platform::test_support::ScratchSocketDir,
    /// The node's terminals (`DARKPYONIX_BIN`, FR-P9).
    _keepers: ember_platform::test_support::CoreKeepers,
}

/// Starts the node binary admitting only `server` over the transport, or `None` when
/// [`node_binary`] gives none.
pub async fn start_node(server: ember_network::transport::PeerId) -> Option<NodeProc> {
    use std::io::BufRead;
    let bin = node_binary()?;
    let dir = tempfile::tempdir().expect("a temp dir");
    let home = dir.path().join("home");
    let state_dir = dir.path().join("state");
    let sockets = ember_platform::test_support::ScratchSocketDir::new();
    let keepers = ember_platform::test_support::CoreKeepers::new();
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(&bin)
        .env("HOME", &home)
        .env(ember_platform::test_support::ScratchSocketDir::ENV, sockets.path())
        .env("EMBER_NODE_ROOTS", &home)
        .env("EMBER_NODE_STATE_DIR", &state_dir)
        .env("EMBER_NODE_ALLOWED_PEERS", server.to_string())
        .env("EMBER_NODE_TRANSPORT_LISTEN", format!("127.0.0.1:{}", free_port()))
        .env("EMBER_RELAY_URL", "none")
        .env("DARKPYONIX_BIN", keepers.bin())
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
    Some(NodeProc { child, addr, home, state_dir, _dir: dir, _sockets: sockets, _keepers: keepers })
}

impl Drop for NodeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
