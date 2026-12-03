//! In-process integration tests: the daemon on an ephemeral port, driven through the client.
//! Covers FR-X4 (jobs and completion events), the path policy for jobs, and authentication.
//! Files, search, commands and terminals run over the work wire (`tests/fr_x9j_file_work.rs`,
//! `tests/fr_x9b_work_client.rs`, `tests/terms.rs`); no terminal route is left (FR-X9b).

use std::path::PathBuf;
use std::time::Duration;

use ember_node::api::{self, Node};
use ember_network::node_proto::client::{shell, ClientError, NodeClient};
use ember_node::config::NodeConfig;
use ember_network::node_proto::*;

const TOKEN: &str = "test-token";

struct Fixture {
    client: NodeClient,
    base: String,
    /// Allowed root (canonical).
    root: PathBuf,
    /// A sibling directory outside the root.
    outside: PathBuf,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base_dir = dir.path().canonicalize().unwrap();
    let root = base_dir.join("root");
    let outside = base_dir.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(api::serve(listener, node));
    Fixture { client: NodeClient::new(&base, TOKEN).unwrap(), base, root, outside, _dir: dir }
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
        let e = bad.env().await.unwrap_err();
        assert!(matches!(&e, ClientError::Api { status: 401, .. }), "{e:?}");
        assert_eq!(e.code(), Some(ErrorCode::Unauthorized));
        // WebSocket upgrades are refused too.
        let e = bad.events(0).await.err().unwrap();
        assert!(matches!(e, ClientError::Api { status: 401, .. }), "{e:?}");
    }

    // Raw request without any Authorization header.
    let r = reqwest::Client::new().get(format!("{}/jobs", f.base)).send().await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(f.client.env().await.is_ok());
}

#[tokio::test]
async fn background_job_outlives_its_connection_and_reports_completion() {
    let f = start().await;
    within(async {
        // Subscribe, start a job, then drop the subscription mid-job (the server moved away).
        let mut events = f.client.events(0).await.unwrap();
        let job = f
            .client
            .start_job(&JobRequest {
                command: shell("echo building; sleep 1; echo done; exit 4", &f.root),
                label: Some("session-1".into()),
            })
            .await
            .unwrap();
        assert_eq!(job.state, JobState::Running);
        let ev = events.recv().await.unwrap().unwrap();
        assert!(matches!(&ev.kind, NodeEventKind::JobStarted { job: j } if j.id == job.id));
        let last_seen = ev.seq;
        drop(events);

        // Still running and visible in the listing.
        let listed = f.client.jobs().await.unwrap();
        assert!(listed.iter().any(|j| j.id == job.id && j.state == JobState::Running));

        // Reconnect later and receive the completion that happened while disconnected.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut events = f.client.events(last_seen).await.unwrap();
        let ev = events.recv().await.unwrap().unwrap();
        assert!(ev.seq > last_seen);
        match ev.kind {
            NodeEventKind::JobFinished { job: done, tail } => {
                assert_eq!(done.id, job.id);
                assert_eq!(done.state, JobState::Exited);
                assert_eq!(done.exit_code, Some(4));
                assert_eq!(done.label.as_deref(), Some("session-1"));
                assert_eq!(tail, "building\ndone\n");
            }
            other => panic!("expected JobFinished, got {other:?}"),
        }

        let detail = f.client.job(&job.id, Some(5)).await.unwrap();
        assert_eq!(detail.tail, "done\n");
        assert_eq!(detail.info.output_bytes, 14);
        f.client.remove_job(&job.id).await.unwrap();
        assert_eq!(f.client.job(&job.id, None).await.unwrap_err().code(), Some(ErrorCode::NotFound));
    })
    .await;
}

#[tokio::test]
async fn running_job_can_be_killed_and_completion_is_pushed_live() {
    let f = start().await;
    within(async {
        let mut events = f.client.events(0).await.unwrap();
        let job = f.client.start_job(&JobRequest { command: shell("sleep 30", &f.root), label: None }).await.unwrap();
        // A running job cannot be removed.
        assert!(matches!(f.client.remove_job(&job.id).await.unwrap_err(), ClientError::Api { status: 409, .. }));
        f.client.kill_job(&job.id, None).await.unwrap();
        loop {
            let ev = events.recv().await.unwrap().unwrap();
            if let NodeEventKind::JobFinished { job: done, .. } = ev.kind {
                assert_eq!(done.id, job.id);
                assert_eq!(done.state, JobState::Signaled);
                assert_eq!(done.signal, Some(15));
                break;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn jobs_may_not_start_outside_the_roots() {
    let f = start().await;
    let e = f.client.start_job(&JobRequest { command: shell("pwd", &f.outside), label: None }).await.unwrap_err();
    assert_eq!(e.code(), Some(ErrorCode::ForbiddenPath));
}

#[tokio::test]
async fn env_describes_the_computer() {
    let f = start().await;
    let e = f.client.env().await.unwrap();
    assert_eq!(e.os, std::env::consts::OS);
    assert_eq!(e.arch, std::env::consts::ARCH);
    assert!(!e.hostname.is_empty());
    assert_eq!(e.roots, vec![f.root.clone()]);
    assert!(e.kernel.is_some());
    // `sh` is not probed, but every test machine has git.
    let git = e.toolchains.get("git").expect("git on PATH");
    assert!(git.version.as_deref().unwrap_or("").starts_with("git version"), "{git:?}");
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
