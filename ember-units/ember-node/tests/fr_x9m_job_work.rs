//! Job and event work on the node (SPEC `FR-X9m`, `FR-X4`): background jobs and the node's event
//! log against a real node over the in-memory transport, through the server's work client
//! (`ember_network::work::client`).
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, Transport};
use ember_network::work::client::{NodeEventStream, WorkClient, WorkError};
use ember_network::work::*;
use ember_node::api::{self, Node};
use ember_node::config::NodeConfig;
use ember_node::work as node_work;
use ember_platform::test_support::CoreKeepers;
use tokio::io::AsyncWriteExt;

const TOKEN: &str = "test-token";

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    /// A directory beside the root, outside every allowed root.
    outside: PathBuf,
    /// The same node's loopback HTTP listener, which still serves its other routes.
    base: String,
    server_t: Transport,
    node_t: Transport,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
    // Last, so it outlives the node: dropping it ends every keeper the terminals ran in.
    _keepers: CoreKeepers,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base_dir = dir.path().canonicalize().unwrap();
    let (root, outside) = (base_dir.join("root"), base_dir.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    // Terminals are keepers of the core darkpyonix package (FR-P9).
    let keepers = CoreKeepers::new();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap().with_darkpyonix_bin(keepers.bin());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(api::serve(listener, node.clone()));
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    Fixture { client, root, outside, base, server_t, node_t, _net: net, _dir: dir, _keepers: keepers }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    // Generous: the suite runs in parallel with many shells. A hang still ends the test.
    tokio::time::timeout(Duration::from_secs(90), future).await.expect("timed out")
}

fn shell(command: &str, cwd: &std::path::Path, label: Option<&str>) -> JobStart {
    JobStart {
        program: Some(job_start::Program::Shell(command.into())),
        cwd: cwd.display().to_string(),
        label: label.map(str::to_owned),
        ..Default::default()
    }
}

fn code<T: std::fmt::Debug>(result: Result<T, WorkError>) -> RefusalCode {
    match result {
        Err(error @ WorkError::Refused { .. }) => error.code().unwrap(),
        other => panic!("not a refusal: {other:?}"),
    }
}

async fn next_event(events: &mut NodeEventStream) -> NodeEvent {
    within(events.next()).await.unwrap().expect("an event before the end of the stream")
}

/// Unary work sent on a raw stream of its own, for a kind the work client has no call for.
async fn raw_unary(f: &Fixture, kind: work::Kind) -> output::Kind {
    within(async {
        let conn = f.server_t.connect(f.node_t.peer_id(), SERVICE).await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap().into_split();
        write_frame(&mut send, &Work { kind: Some(kind), ..Default::default() }).await.unwrap();
        send.flush().await.unwrap();
        let output: Output = read_frame(&mut recv).await.unwrap().expect("an answer");
        output.kind.expect("an output kind")
    })
    .await
}

#[tokio::test]
async fn fr_x9m_a_job_outlives_its_event_stream_and_reports_completion() {
    let f = start().await;
    within(async {
        // Subscribe, start a job, then drop the subscription mid-job (the server moved away).
        let mut events = f.client.node_events(None, 0).await.unwrap();
        let job = f
            .client
            .job_start(shell("echo building; sleep 1; echo done; exit 4", &f.root, Some("session-1")))
            .await
            .unwrap();
        assert_eq!(job.state(), JobState::Running);
        assert!(job.pid.is_some());
        assert_eq!(job.label.as_deref(), Some("session-1"));
        let started = next_event(&mut events).await;
        assert!(
            matches!(&started.kind, Some(node_event::Kind::JobStarted(j)) if j.id == job.id),
            "{started:?}"
        );
        let last_seen = started.seq;
        drop(events);

        // Still running and listed.
        let listed = f.client.jobs().await.unwrap();
        assert!(listed.iter().any(|j| j.id == job.id && j.state() == JobState::Running), "{listed:?}");

        // Subscribe again later and receive the completion that happened while away.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut events = f.client.node_events(Some(&started.boot_id), last_seen).await.unwrap();
        let finished = next_event(&mut events).await;
        assert!(finished.seq > last_seen);
        assert_eq!(finished.boot_id, started.boot_id);
        match finished.kind {
            Some(node_event::Kind::JobFinished(JobFinished { job: Some(done), tail })) => {
                assert_eq!(done.id, job.id);
                assert_eq!(done.state(), JobState::Exited);
                assert_eq!(done.exit, Some(ExitStatus { code: Some(4), signal: None }));
                assert_eq!(done.label.as_deref(), Some("session-1"));
                assert_eq!(done.pid, None);
                assert!(done.finished_ms.is_some());
                assert_eq!(tail, "building\ndone\n");
            }
            other => panic!("expected job_finished, got {other:?}"),
        }
        events.cancel().await.unwrap();

        let detail = f.client.job(&job.id, Some(5)).await.unwrap();
        assert_eq!(detail.tail, "done\n");
        assert_eq!(detail.job.as_ref().unwrap().output_bytes, 14);
        f.client.job_remove(&job.id).await.unwrap();
        assert_eq!(code(f.client.job(&job.id, None).await), RefusalCode::NotFound);
    })
    .await;
}

#[tokio::test]
async fn fr_x9m_a_running_job_is_killed_and_its_end_is_streamed() {
    let f = start().await;
    within(async {
        let mut events = f.client.node_events(None, 0).await.unwrap();
        let job = f.client.job_start(shell("sleep 30", &f.root, None)).await.unwrap();
        // A running job cannot be removed.
        assert_eq!(code(f.client.job_remove(&job.id).await), RefusalCode::Conflict);
        f.client.job_kill(&job.id, 0).await.unwrap();
        loop {
            let event = next_event(&mut events).await;
            if let Some(node_event::Kind::JobFinished(JobFinished { job: Some(done), .. })) = event.kind {
                assert_eq!(done.id, job.id);
                assert_eq!(done.state(), JobState::Signaled);
                assert_eq!(done.exit.and_then(|exit| exit.signal), Some(15));
                break;
            }
        }
        f.client.job_remove(&job.id).await.unwrap();
    })
    .await;
}

// An `after` names the run it counts in: with the node's own boot_id it holds, with another one
// (the node restarted since) the stream starts at the node's first event, so nothing is skipped.
#[tokio::test]
async fn fr_x9m_an_after_from_another_boot_id_starts_at_the_first_event() {
    let f = start().await;
    within(async {
        let mut events = f.client.node_events(None, 0).await.unwrap();
        let job = f.client.job_start(shell("sleep 30", &f.root, None)).await.unwrap();
        let started = next_event(&mut events).await;
        assert_eq!(started.seq, 1);
        drop(events);

        let mut same_run = f.client.node_events(Some(&started.boot_id), 1000).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), same_run.next()).await.is_err(),
            "an after beyond every held event of this run sends nothing"
        );
        drop(same_run);

        let mut other_run = f.client.node_events(Some("another-run"), 1000).await.unwrap();
        let first = next_event(&mut other_run).await;
        assert_eq!((first.seq, first.boot_id.as_str()), (1, started.boot_id.as_str()));
        assert!(matches!(&first.kind, Some(node_event::Kind::JobStarted(j)) if j.id == job.id), "{first:?}");
        other_run.cancel().await.unwrap();
        f.client.job_kill(&job.id, 0).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_x9m_job_work_refusals() {
    let f = start().await;
    within(async {
        assert_eq!(code(f.client.job_start(shell("pwd", &f.outside, None)).await), RefusalCode::ForbiddenPath);
        assert_eq!(code(f.client.job_start(shell("pwd", &f.root.join("missing"), None)).await), RefusalCode::NotFound);
        let no_program = JobStart { cwd: f.root.display().to_string(), ..Default::default() };
        assert_eq!(code(f.client.job_start(no_program).await), RefusalCode::BadRequest);
        assert_eq!(code(f.client.job("nope", None).await), RefusalCode::NotFound);
        assert_eq!(code(f.client.job_kill("nope", 0).await), RefusalCode::NotFound);
        assert_eq!(code(f.client.job_remove("nope").await), RefusalCode::NotFound);
        assert!(f.client.jobs().await.unwrap().is_empty(), "no refused start left a job behind");
    })
    .await;
}

#[tokio::test]
async fn fr_x9m_terminal_start_and_finish_are_node_events() {
    let f = start().await;
    within(async {
        let mut events = f.client.node_events(None, 0).await.unwrap();
        let create = TermCreate {
            program: Some(term_create::Program::Argv(Argv { args: vec!["/bin/sh".into()] })),
            cwd: f.root.display().to_string(),
            size: Some(PtySize { rows: 24, cols: 80 }),
            origin: TermOrigin::Agent as i32,
            ..Default::default()
        };
        let id = match raw_unary(&f, work::Kind::TermCreate(create)).await {
            output::Kind::TermCreated(TermCreated { term: Some(term), .. }) => term.id,
            other => panic!("expected a created terminal, got {other:?}"),
        };
        let started = next_event(&mut events).await;
        assert!(matches!(&started.kind, Some(node_event::Kind::TermStarted(t)) if t.id == id), "{started:?}");

        let killed = raw_unary(&f, work::Kind::TermKill(TermKill { id: id.clone(), signal: 9 })).await;
        assert!(matches!(killed, output::Kind::Done(_)), "{killed:?}");
        let finished = next_event(&mut events).await;
        assert!(finished.seq > started.seq);
        match finished.kind {
            Some(node_event::Kind::TermFinished(term)) => {
                assert_eq!(term.id, id);
                assert_ne!(term.state(), TermState::Running);
            }
            other => panic!("expected term_finished, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn fr_x9m_the_node_has_no_job_or_event_route() {
    let f = start().await;
    let http = reqwest::Client::new();
    for (method, path) in [
        (reqwest::Method::GET, "/jobs"),
        (reqwest::Method::POST, "/jobs"),
        (reqwest::Method::GET, "/jobs/x"),
        (reqwest::Method::DELETE, "/jobs/x"),
        (reqwest::Method::POST, "/jobs/x/kill"),
        (reqwest::Method::GET, "/events"),
        (reqwest::Method::GET, "/metrics?top=1"),
    ] {
        let response = within(http.request(method.clone(), format!("{}{path}", f.base)).bearer_auth(TOKEN).send())
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND, "{method} {path}");
    }
    // The route the node still serves (`GET /health`) answers; metrics became work (FR-X7) and
    // `/env` Describe work (FR-X9n).
    let health = within(http.get(format!("{}/health", f.base)).send()).await.unwrap();
    assert_eq!(health.status(), reqwest::StatusCode::OK);
}
