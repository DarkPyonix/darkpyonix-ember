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
    /// The lines the server printed on standard output so far, when started with
    /// [`Options::stdout`] (e.g. the owner door's console code).
    pub stdout: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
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
    if let Some(token) = &opts.token {
        write_token(&data_dir, token);
    }
    let addr: SocketAddr = opts.listen.unwrap_or_else(|| format!("127.0.0.1:{}", free_port()).parse().unwrap());
    let mut cmd = Command::new(&bin);
    cmd.env("EMBER_DATA_DIR", &data_dir)
        .env("HOME", &home)
        .env("EMBER_LISTEN", addr.to_string())
        .env("EMBER_SCRIPTED_AGENT", "1")
        .env("EMBER_TEST_HOOKS", "1")
        .env("EMBER_SESSION_SHIM", "off")
        .env("EMBER_OWNER_PRESENCE", "warn")
        .env("EMBER_NODE_KEEP_PTY", "0")
        .stdin(Stdio::null())
        .stdout(if opts.stdout { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::inherit());
    let transport = opts.transport.then(|| {
        let t: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
        cmd.env("EMBER_TRANSPORT", "1").env("EMBER_TRANSPORT_LISTEN", t.to_string());
        t
    });
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("cannot start {}: {e}", bin.display()));
    let stdout = std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default();
    if let Some(out) = child.stdout.take() {
        let lines = stdout.clone();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                lines.lock().unwrap().push(line);
            }
        });
    }
    let token = wait_ready(addr, &data_dir).await;
    Some(Server { child, addr, url: format!("http://{addr}"), token, transport, data_dir, stdout, _dir: dir })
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
