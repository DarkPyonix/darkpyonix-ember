//! In-process integration tests: the daemon on an ephemeral port, driven through the client.
//! Covers authentication, metrics and health. Files, search, commands, terminals, the computer's
//! environment, jobs and node events run over the work wire (`tests/fr_x9j_file_work.rs`,
//! `tests/fr_x9b_work_client.rs`, `tests/terms.rs`, `tests/fr_x9n_environment_work.rs`,
//! `tests/fr_x9m_job_work.rs`); no terminal or job route is left (FR-X9b, FR-X9m).

use std::path::PathBuf;
use std::time::Duration;

use ember_node::api::{self, Node};
use ember_network::node_proto::client::{ClientError, NodeClient};
use ember_node::config::NodeConfig;
use ember_network::node_proto::*;

const TOKEN: &str = "test-token";

struct Fixture {
    client: NodeClient,
    base: String,
    /// Allowed root (canonical).
    root: PathBuf,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base_dir = dir.path().canonicalize().unwrap();
    let root = base_dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(api::serve(listener, node));
    Fixture { client: NodeClient::new(&base, TOKEN).unwrap(), base, root, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    // Generous: the suite runs in parallel with many shells, and a slow machine must not turn
    // that into a failure. A hang still ends the test.
    tokio::time::timeout(Duration::from_secs(90), fut).await.expect("timed out")
}

#[tokio::test]
async fn health_is_open_but_everything_else_needs_the_token() {
    let f = start().await;
    let h = NodeClient::new(&f.base, "wrong").unwrap().health().await.unwrap();
    assert!(h.ok);

    for token in ["wrong", ""] {
        let bad = NodeClient::new(&f.base, token).unwrap();
        let e = bad.metrics(Some(0)).await.unwrap_err();
        assert!(matches!(&e, ClientError::Api { status: 401, .. }), "{e:?}");
        assert_eq!(e.code(), Some(ErrorCode::Unauthorized));
        // WebSocket upgrades are refused too.
        let e = bad.exec_server().await.err().unwrap();
        assert!(matches!(e, ClientError::Api { status: 401, .. }), "{e:?}");
    }

    // Raw request without any Authorization header.
    let r = reqwest::Client::new().get(format!("{}/metrics?top=0", f.base)).send().await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(f.client.metrics(Some(0)).await.is_ok());
}

#[tokio::test]
async fn fr_x7_metrics_sample_over_the_api_and_needs_the_token() {
    let f = start().await;
    let s = within(f.client.metrics(Some(3))).await.unwrap();
    assert!(!s.cpu.cores.is_empty());
    assert!(s.memory.as_ref().is_some_and(|m| m.total_bytes > 0));
    assert!(s.processes.len() <= 3);
    assert_eq!(s.gpu.devices.is_empty(), s.gpu.reason.is_some());
    // The default list length applies without `top`, and `top` is capped.
    let d = within(f.client.metrics(None)).await.unwrap();
    assert!(d.processes.len() <= 20);
    let big = within(f.client.metrics(Some(100_000))).await.unwrap();
    assert!(big.processes.len() <= 200);

    let e = NodeClient::new(&f.base, "wrong").unwrap().metrics(None).await.unwrap_err();
    assert!(matches!(&e, ClientError::Api { status: 401, .. }), "{e:?}");
}

/// FR-X10a: the health answer, open without the token, announces the OS and the kinds of work.
#[tokio::test]
async fn fr_x10a_health_over_the_api_announces_the_os_and_kinds() {
    let f = start().await;
    let h = within(NodeClient::new(&f.base, "wrong").unwrap().health()).await.unwrap();
    assert!(h.ok);
    assert_eq!(h.os.as_deref(), Some(std::env::consts::OS));
    assert_eq!(h.arch.as_deref(), Some(std::env::consts::ARCH));
    assert_eq!(h.kinds, vec![NodeKind::CommonAgent]);
}

/// FR-X9b (3): terminals are work only; no `/terms` path of the node API exists, for any method,
/// even with the right token.
#[tokio::test]
async fn fr_x9b_the_node_serves_no_terminal_route() {
    let f = start().await;
    let http = reqwest::Client::new();
    let routes = [
        (reqwest::Method::GET, "/terms"),
        (reqwest::Method::POST, "/terms"),
        (reqwest::Method::GET, "/terms/t1"),
        (reqwest::Method::DELETE, "/terms/t1"),
        (reqwest::Method::GET, "/terms/t1/snapshot"),
        (reqwest::Method::GET, "/terms/t1/attach"),
        (reqwest::Method::POST, "/terms/t1/control"),
        (reqwest::Method::POST, "/terms/t1/kill"),
    ];
    for (method, path) in routes {
        let r = within(http.request(method.clone(), format!("{}{path}", f.base)).bearer_auth(TOKEN).send()).await.unwrap();
        assert_eq!(r.status(), 404, "{method} {path}");
    }
}
