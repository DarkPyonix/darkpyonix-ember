//! FR-P7: typed work lists the listening TCP ports of processes under node-owned jobs and
//! terminals. A listener opened by the test process itself
//! is not a node-owned descendant and must never be listed.

use std::path::PathBuf;
use std::time::Duration;

use ember_node::api::{self, Node};
use ember_network::transport::{mem::MemNetwork, Dialer, PeerGate, Transport};
use ember_network::work::{client::WorkClient, job_start, JobStart, JobState, ListeningPortOwner, ListeningPortScope};
use ember_node::config::NodeConfig;

const TOKEN: &str = "test-token";

struct Fixture {
    work: WorkClient,
    _node_transport: Transport,
    _net: MemNetwork,
    base: String,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let net = MemNetwork::new();
    let (server, node_transport) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server.peer_id()]);
    gate.attach(&node_transport);
    tokio::spawn(ember_node::work::serve(&node_transport, node.clone(), gate).unwrap());
    let work = WorkClient::new(Dialer::new(server), node_transport.peer_id());
    tokio::spawn(api::serve(listener, node));
    Fixture { work, _node_transport: node_transport, _net: net, base, root, _dir: dir }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(90), fut).await.expect("timed out")
}

fn python_available() -> bool {
    std::process::Command::new("python3").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

const LISTENER: &str = "python3 -c 'import socket,time;s=socket.socket();s.bind((\"127.0.0.1\",0));s.listen();print(s.getsockname()[1],flush=True);time.sleep(60)'";

#[tokio::test]
async fn fr_p7_node_has_no_ports_http_route() {
    let f = start().await;
    let response = reqwest::Client::new().get(format!("{}/ports", f.base))
        .bearer_auth(TOKEN).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fr_p7_no_sessions_means_no_ports() {
    let f = start().await;
    // A listener of the test process itself: not under any node-owned session.
    let mine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let my_port = mine.local_addr().unwrap().port();
    let ports = within(f.work.list_ports()).await.unwrap().ports;
    assert!(ports.is_empty(), "{ports:?}");
    assert!(ports.iter().all(|p| p.port != u32::from(my_port)));
}

#[tokio::test]
async fn fr_p7_a_job_listener_is_listed_with_its_owner_and_the_test_process_is_not() {
    if !python_available() {
        eprintln!("python3 is missing: skipping fr_p7_a_job_listener_is_listed_with_its_owner_and_the_test_process_is_not");
        return;
    }
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        eprintln!("ports are only read on Linux and macOS: skipping");
        return;
    }
    let f = start().await;
    within(async {
        // The test process holds its own listener: it is not a descendant of a node job.
        let mine = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let my_port = mine.local_addr().unwrap().port();

        let start = JobStart {
            program: Some(job_start::Program::Shell(LISTENER.into())),
            cwd: f.root.display().to_string(),
            ..Default::default()
        };
        let job = f.work.job_start(start).await.unwrap();
        let port: u16 = loop {
            let d = f.work.job(&job.id, Some(4096)).await.unwrap();
            if let Some(p) = d.tail.lines().next().and_then(|l| l.trim().parse().ok()) {
                break p;
            }
            let state = d.job.as_ref().map(|j| j.state());
            assert_eq!(state, Some(JobState::Running), "the listener job ended early: {}", d.tail);
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        let ports = f.work.list_ports().await.unwrap().ports;
        let mine_listed = ports.iter().find(|p| p.port == u32::from(port)).unwrap_or_else(|| panic!("{port} not in {ports:?}"));
        assert_eq!(mine_listed.owner_kind, ListeningPortOwner::Job as i32);
        assert_eq!(mine_listed.owner_id, job.id);
        assert_eq!(mine_listed.scope, ListeningPortScope::Loopback as i32);
        assert_eq!(mine_listed.address.as_deref(), Some("127.0.0.1"));
        assert!(mine_listed.process.to_lowercase().contains("python"), "{}", mine_listed.process);

        // Security: the test process's own listener is absent.
        assert!(ports.iter().all(|p| p.port != u32::from(my_port)), "{ports:?}");

        // No command line text anywhere in the decoded work reply.
        let raw = format!("{ports:?}");
        assert!(!raw.contains("socket"), "{raw}");
        assert!(!raw.contains("pid:"), "no pid in the response: {raw}");
        assert!(!raw.contains("time.sleep"), "{raw}");
        assert!(!raw.contains("127.0.0.1\",0"), "{raw}");

        f.work.job_kill(&job.id, 0).await.unwrap();
        drop(mine);
    })
    .await;
}
