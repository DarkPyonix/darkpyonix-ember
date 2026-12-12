//! The node's work receiver: an exec whose work names `server_clis` gets the shims
//! in front of its `PATH`; a call goes back to the server on the connection the work came in on;
//! the shims go when the command ends. The server is this test's dialer, which takes the streams
//! the node opens on the connection it dialed.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, PeerId};
use ember_network::work::client::{ExecEvents, WorkClient};
use ember_network::work::{
    self as wire, exec_event, exec_start, output, ExecEvent, ExecOutput, ExecStart, ExitStatus, Output, ServerClis, Work,
};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::server_cli::ServerCliShims;
use ember_node::work as node_work;
use ember_platform::test_support::ScratchSocketDir;

const TOOL: &str = "ember-wired-tool";

/// What the test's server saw of each call: the node that opened it and the work id it names.
type Calls = Arc<Mutex<Vec<(PeerId, Vec<u8>)>>>;

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    shims_dir: PathBuf,
    node_peer: PeerId,
    calls: Calls,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
    _sockets: ScratchSocketDir,
}

fn out(kind: exec_event::Kind) -> Output {
    Output { kind: Some(output::Kind::Exec(ExecEvent { kind: Some(kind) })) }
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    // Each work's socket is bound in `<shims dir>/<32 hex>/`: a short directory in the
    // repository keeps it within `sun_path` under a deep `TMPDIR` (FR-D3a).
    let sockets = ScratchSocketDir::new();
    let shims_dir = sockets.path().to_path_buf();
    let shims = ServerCliShims::new(shims_dir.clone(), PathBuf::from(env!("CARGO_BIN_EXE_ember-server-cli")));
    let node = Node::new(NodeConfig::new("test-token", vec![root.clone()])).unwrap().with_server_cli_shims(shims);
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node, gate).unwrap());

    let dialer = Dialer::new(server_t);
    let calls: Calls = Arc::default();
    let seen = calls.clone();
    dialer.accept_incoming(
        wire::SERVICE,
        Arc::new(move |peer, stream| {
            let seen = seen.clone();
            tokio::spawn(async move {
                let (mut send, mut recv) = stream.into_split();
                let work: Work = wire::read_frame(&mut recv).await.unwrap().unwrap();
                let Some(wire::work::Kind::ServerCli(call)) = work.kind else { panic!("{work:?}") };
                seen.lock().unwrap().push((peer, call.origin.clone()));
                let said = format!("server ran {} {}", call.command, call.args.join(" "));
                for frame in [
                    out(exec_event::Kind::Started(1)),
                    out(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: said.into_bytes() })),
                    out(exec_event::Kind::Exit(ExitStatus { code: Some(4), signal: None })),
                ] {
                    wire::write_frame(&mut send, &frame).await.unwrap();
                }
                use tokio::io::AsyncWriteExt;
                let _ = send.shutdown().await;
            });
        }),
    );
    let client = WorkClient::new(dialer, node_t.peer_id());
    Fixture { client, root, shims_dir, node_peer: node_t.peer_id(), calls, _net: net, _dir: dir, _sockets: sockets }
}

fn shell(root: &Path, script: &str, clis: Option<ServerClis>) -> ExecStart {
    ExecStart {
        program: Some(exec_start::Program::Shell(script.into())),
        cwd: root.display().to_string(),
        server_clis: clis,
        ..Default::default()
    }
}

async fn run_to_exit(events: &mut ExecEvents) -> (String, ExitStatus) {
    let mut stdout = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        match event.expect("an event before the end") {
            exec_event::Kind::Stdout(output) | exec_event::Kind::Stderr(output) => stdout.extend(output.data),
            exec_event::Kind::Exit(status) => return (String::from_utf8_lossy(&stdout).into_owned(), status),
            exec_event::Kind::Error(message) => panic!("{message}"),
            exec_event::Kind::Started(_) => {}
        }
    }
}

#[tokio::test]
async fn fr_x8_an_exec_with_server_clis_calls_the_server_on_its_connection_and_drops_the_shims_at_its_end() {
    let f = start().await;
    let clis = ServerClis { commands: vec![TOOL.into()], project_root: f.root.display().to_string() };
    let exec = f.client.exec(shell(&f.root, &format!("{TOOL} pr create; echo \"status=$?\""), Some(clis))).await.unwrap();
    let work_id = exec.work_id().to_vec();
    let (_sender, mut events) = exec.into_split();
    let (output, status) = run_to_exit(&mut events).await;
    assert!(output.contains(&format!("server ran {TOOL} pr create")), "{output}");
    assert!(output.contains("status=4"), "the server's exit status: {output}");
    assert_eq!(status.code, Some(0));
    assert_eq!(f.calls.lock().unwrap().clone(), vec![(f.node_peer, work_id)], "on the connection the work came in on");
    let mut left = 1;
    for _ in 0..100 {
        left = std::fs::read_dir(&f.shims_dir).map(|dir| dir.count()).unwrap_or(0);
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(left, 0, "the shims went with the command");
}

#[tokio::test]
async fn fr_x8_an_exec_without_server_clis_gets_no_shims() {
    let f = start().await;
    let exec = f.client.exec(shell(&f.root, &format!("command -v {TOOL} || echo none; echo \"socket=$EMBER_SERVER_CLI_SOCKET\""), None)).await.unwrap();
    let (_sender, mut events) = exec.into_split();
    let (output, _) = run_to_exit(&mut events).await;
    assert!(output.contains("none") && output.contains("socket=\n"), "{output}");
    assert!(f.calls.lock().unwrap().is_empty());
}
