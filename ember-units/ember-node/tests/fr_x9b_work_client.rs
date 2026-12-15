//! The server's work client (`ember_network::work::client`, SPEC `FR-X9a`, `FR-X9b`, `FR-X9f`)
//! against this node's real work receiver, over the in-memory transport. The client lives in the
//! network driver, so these tests need no other unit (SPEC `FR-D1`).
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Connection, Dialer, PeerGate, RecvHalf, SendHalf, Transport};
use ember_network::work::client::{OpenStream, WorkClient, WorkError};
use ember_network::work::{exec_event, exec_start, Argv, Encoding, ExecStart, ExitStatus, VERSION};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::work as node_work;

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    server_t: Transport,
    node_t: Transport,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new("test-token", vec![root.clone()])).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id()).serving("test-agent", "test-session");
    Fixture { client, root, server_t, node_t, _net: net, _dir: dir }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

fn exec(root: &std::path::Path, args: &[&str]) -> ExecStart {
    ExecStart {
        program: Some(exec_start::Program::Argv(Argv { args: args.iter().map(|a| a.to_string()).collect() })),
        cwd: root.display().to_string(),
        ..Default::default()
    }
}

/// Reads events to the last one: (stdout, stderr, exit), checking that the exit comes last.
async fn run_to_exit(events: &mut ember_network::work::client::ExecEvents) -> (Vec<u8>, Vec<u8>, ExitStatus) {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    loop {
        match within(events.recv()).await.unwrap().expect("an event before the end") {
            exec_event::Kind::Stdout(output) => stdout.extend(output.data),
            exec_event::Kind::Stderr(output) => stderr.extend(output.data),
            exec_event::Kind::Exit(status) => {
                assert!(within(events.recv()).await.unwrap().is_none(), "the exit is the last event");
                return (stdout, stderr, status);
            }
            exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
            exec_event::Kind::Started(_) => panic!("a second started event"),
        }
    }
}

/// Whether process `pid` is gone within the test timeout.
async fn gone(pid: u32) -> bool {
    within(async {
        loop {
            // SAFETY: signal 0 only checks that the process exists.
            if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
}

#[tokio::test]
async fn fr_x9f_client_describes_the_node_once_and_keeps_it() {
    let f = start().await;
    let description = within(f.client.describe()).await.unwrap();
    assert_eq!(description.versions, [VERSION]);
    assert!(description.encodings.contains(&(Encoding::Zstd as i32)));
    // A clone shares the kept description.
    assert_eq!(within(f.client.clone().describe()).await.unwrap(), description);
}

#[tokio::test]
async fn fr_x9b_client_exec_takes_stdin_and_returns_output_and_the_exit_status() {
    let f = start().await;
    let script = "read line; echo got:$line; echo err >&2; wc -c | tr -d ' '; exit 3";
    let run = within(f.client.exec(exec(&f.root, &["sh", "-c", script]))).await.unwrap();
    assert!(run.pid() > 0);
    assert_eq!(run.work_id().len(), 16);
    let (sender, mut events) = run.into_split();
    // More than one chunk, so the input is cut into several frames.
    let rest = vec![b'x'; 3 * ember_network::work::MAX_CHUNK + 5];
    let mut input = b"hello\n".to_vec();
    input.extend_from_slice(&rest);
    within(sender.stdin(&input)).await.unwrap();
    within(sender.close_stdin()).await.unwrap();
    let (stdout, stderr, status) = run_to_exit(&mut events).await;
    assert_eq!(String::from_utf8_lossy(&stdout), format!("got:hello\n{}\n", rest.len()));
    assert_eq!(stderr, b"err\n");
    assert_eq!(status.code, Some(3));
}

#[tokio::test]
async fn fr_x9b_client_signal_reaches_the_process_group() {
    let f = start().await;
    let run = within(f.client.exec(exec(&f.root, &["sleep", "30"]))).await.unwrap();
    let (sender, mut events) = run.into_split();
    within(sender.signal(9)).await.unwrap();
    let (_, _, status) = run_to_exit(&mut events).await;
    assert_eq!(status.signal, Some(9));
}

#[tokio::test]
async fn fr_x9b_client_cancel_kills_the_command_and_ends_the_stream() {
    let f = start().await;
    let run = within(f.client.exec(exec(&f.root, &["sleep", "30"]))).await.unwrap();
    let pid = run.pid();
    let (sender, mut events) = run.into_split();
    within(sender.cancel()).await.unwrap();
    assert!(within(events.recv()).await.unwrap().is_none(), "a cancelled exec ends its stream");
    assert!(gone(pid).await, "pid {pid} outlived its cancel");
}

#[tokio::test]
async fn fr_x9b_client_exec_outside_the_roots_does_not_start() {
    let f = start().await;
    match within(f.client.exec(exec(std::path::Path::new("/"), &["true"]))).await {
        Err(WorkError::NotStarted(message)) => assert!(message.contains("cwd"), "{message}"),
        Err(other) => panic!("not a start error: {other}"),
        Ok(_) => panic!("an exec outside the roots started"),
    }
}

#[tokio::test]
async fn fr_x9b_client_runs_execs_side_by_side_on_one_connection() {
    let f = start().await;
    let (a, b) = tokio::join!(
        f.client.exec(exec(&f.root, &["sh", "-c", "echo a"])),
        f.client.exec(exec(&f.root, &["sh", "-c", "echo b"]))
    );
    let (_, mut a) = a.unwrap().into_split();
    let (_, mut b) = b.unwrap().into_split();
    assert_eq!(run_to_exit(&mut a).await.0, b"a\n");
    assert_eq!(run_to_exit(&mut b).await.0, b"b\n");
}

/// Opens each unit of work's stream on a connection of its own, as a bridge would.
struct OwnStreams {
    from: Transport,
    node: Transport,
    conns: std::sync::Mutex<Vec<Connection>>,
}

impl OpenStream for OwnStreams {
    fn open(&self) -> futures::future::BoxFuture<'_, std::io::Result<(SendHalf, RecvHalf)>> {
        Box::pin(async move {
            let conn = self.from.connect(self.node.peer_id(), ember_network::work::SERVICE).await.map_err(std::io::Error::other)?;
            let stream = conn.open_bi().await.map_err(std::io::Error::other)?;
            // Dropping a connection closes its streams: keep it for the test.
            self.conns.lock().unwrap().push(conn);
            Ok(stream.into_split())
        })
    }
}

#[tokio::test]
async fn fr_x9i_client_runs_work_over_given_streams() {
    let f = start().await;
    let client = WorkClient::over_streams(OwnStreams { from: f.server_t.clone(), node: f.node_t.clone(), conns: Default::default() });
    assert!(client.peer().is_none());
    let (_, mut events) = within(client.exec(exec(&f.root, &["sh", "-c", "echo given; exit 4"]))).await.unwrap().into_split();
    let (stdout, _, status) = run_to_exit(&mut events).await;
    assert_eq!(stdout, b"given\n");
    assert_eq!(status.code, Some(4));
}

// Ported from the HTTP exec tests of `tests/node_api.rs` (the `/exec` route is gone, FR-X9b).

#[tokio::test]
async fn fr_x9b_client_exec_passes_env_and_cwd_and_streams_output_as_it_comes() {
    let f = start().await;
    let mut start = exec(&f.root, &["sh", "-c", "echo out; echo err >&2; printf '%s' \"$EMBER_X\"; pwd; exit 3"]);
    start.env.insert("EMBER_X".into(), "from-env\n".into());
    let (_, mut events) = within(f.client.exec(start)).await.unwrap().into_split();
    let (stdout, stderr, status) = run_to_exit(&mut events).await;
    assert_eq!(String::from_utf8_lossy(&stdout), format!("out\nfrom-env\n{}\n", f.root.display()));
    assert_eq!(stderr, b"err\n");
    assert_eq!((status.code, status.signal), (Some(3), None));

    // Output arrives as it is produced, not only at exit.
    let (_, mut events) =
        within(f.client.exec(exec(&f.root, &["sh", "-c", "echo first; sleep 0.5; echo second"]))).await.unwrap().into_split();
    let t0 = std::time::Instant::now();
    match within(events.recv()).await.unwrap() {
        Some(exec_event::Kind::Stdout(output)) => assert_eq!(output.data, b"first\n"),
        other => panic!("not the first line: {other:?}"),
    }
    assert!(t0.elapsed() < Duration::from_millis(400), "the first line was not streamed");
    let (rest, _, status) = run_to_exit(&mut events).await;
    assert_eq!(rest, b"second\n");
    assert_eq!(status.code, Some(0));
}

#[tokio::test]
async fn fr_x9b_client_signal_zero_is_sigterm_and_a_missing_program_is_reported() {
    let f = start().await;
    let (sender, mut events) = within(f.client.exec(exec(&f.root, &["sleep", "30"]))).await.unwrap().into_split();
    within(sender.signal(0)).await.unwrap();
    let (_, _, status) = run_to_exit(&mut events).await;
    assert_eq!((status.code, status.signal), (None, Some(15)));

    match within(f.client.exec(exec(&f.root, &["/nonexistent/bin"]))).await {
        Err(WorkError::NotStarted(message)) => assert!(message.contains("spawn"), "{message}"),
        Err(other) => panic!("not a start error: {other}"),
        Ok(_) => panic!("a missing program started"),
    }
}

#[tokio::test]
async fn fr_x9b_client_pty_echoes_input_resizes_and_reports_a_tty() {
    let f = start().await;
    let mut start = exec(&f.root, &["/bin/sh"]);
    start.pty = Some(ember_network::work::PtySize { rows: 24, cols: 80 });
    let (sender, mut events) = within(f.client.exec(start)).await.unwrap().into_split();
    let mut out = String::new();
    // Collects PTY output until `needle` appears.
    async fn until(events: &mut ember_network::work::client::ExecEvents, out: &mut String, needle: &str) {
        while !out.contains(needle) {
            match within(events.recv()).await.unwrap() {
                Some(exec_event::Kind::Stdout(output)) => out.push_str(&String::from_utf8_lossy(&output.data)),
                other => panic!("unexpected {other:?} while waiting for {needle:?}; output so far {out:?}"),
            }
        }
    }
    // `IS_A_''TTY` in the typed line, so the terminal's echo of it cannot satisfy the wait.
    within(sender.stdin(b"stty size; test -t 0 && echo IS_A_''TTY\n")).await.unwrap();
    until(&mut events, &mut out, "24 80").await;
    until(&mut events, &mut out, "IS_A_TTY\r\n").await;

    within(sender.resize(40, 100)).await.unwrap();
    within(sender.stdin(b"stty size\n")).await.unwrap();
    until(&mut events, &mut out, "40 100").await;

    // The terminal echoes typed input back, as an interactive program expects.
    out.clear();
    within(sender.stdin(b"echo he''llo\n")).await.unwrap();
    until(&mut events, &mut out, "echo he''llo").await;
    until(&mut events, &mut out, "hello\r\n").await;

    within(sender.stdin(b"exit 7\n")).await.unwrap();
    let (_, _, status) = run_to_exit(&mut events).await;
    assert_eq!(status.code, Some(7));
}
