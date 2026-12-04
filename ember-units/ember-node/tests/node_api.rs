//! In-process integration tests: the daemon on an ephemeral port, driven through the client.
//! Covers health, the node API's one route. Files, search, commands, terminals, the computer's
//! environment and metrics, jobs and node events run over the work wire
//! (`tests/fr_x9j_file_work.rs`, `tests/fr_x9b_work_client.rs`, `tests/terms.rs`,
//! `tests/fr_x9n_environment_work.rs`, `tests/fr_x7_metrics_work.rs`, `tests/fr_x9m_job_work.rs`);
//! no terminal, job or metrics route is left (FR-X7, FR-X9b, FR-X9m).

use std::time::Duration;

use ember_node::api::{self, Node};
use ember_network::node_proto::client::NodeClient;
use ember_node::config::NodeConfig;
use ember_network::node_proto::*;

const TOKEN: &str = "test-token";

struct Fixture {
    base: String,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base_dir = dir.path().canonicalize().unwrap();
    let root = base_dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root])).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(api::serve(listener, node));
    Fixture { base, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    // Generous: the suite runs in parallel with many shells, and a slow machine must not turn
    // that into a failure. A hang still ends the test.
    tokio::time::timeout(Duration::from_secs(90), fut).await.expect("timed out")
}

/// FR-X7: the computer's metrics are work (`tests/fr_x7_metrics_work.rs`); the node serves no
/// `/metrics` route, with or without the token, and `/health` stays open.
#[tokio::test]
async fn fr_x7_the_node_serves_no_metrics_route() {
    let f = start().await;
    let http = reqwest::Client::new();
    for path in ["/metrics", "/metrics?top=0"] {
        let r = within(http.get(format!("{}{path}", f.base)).bearer_auth(TOKEN).send()).await.unwrap();
        assert_eq!(r.status(), 404, "GET {path} with the token");
        let r = within(http.get(format!("{}{path}", f.base)).send()).await.unwrap();
        assert_eq!(r.status(), 404, "GET {path} without the token");
    }
    assert!(within(NodeClient::new(&f.base, "wrong").unwrap().health()).await.unwrap().ok);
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
