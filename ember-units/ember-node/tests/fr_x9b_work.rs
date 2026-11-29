//! Work sent to the node over `ember-work` (SPEC `FR-X9a`, `FR-X9b`): exec and terminals, the
//! refusals, and the allow-list, over the in-memory transport.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::proto::TermListQuery;
use ember_node::work;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{PeerGate, RecvHalf, SendHalf, Transport};
use ember_network::work::*;

struct Fixture {
    node: Node,
    node_t: Transport,
    server_t: Transport,
    net: MemNetwork,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let terms = self.node.terms();
        for term in terms.list(&TermListQuery::default()) {
            terms.kill(&term.id, Some(9));
        }
    }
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
    tokio::spawn(work::serve(&node_t, node.clone(), gate).unwrap());
    Fixture { node, node_t, server_t, net, root, _dir: dir }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

/// One unit of work: a stream from `from` to the node, with its first frame sent.
async fn open(from: &Transport, node: &Transport, kind: work::Kind) -> (SendHalf, RecvHalf) {
    let conn = within(from.connect(node.peer_id(), SERVICE)).await.unwrap();
    let (mut send, recv) = within(conn.open_bi()).await.unwrap().into_split();
    write_frame(&mut send, &Work { kind: Some(kind) }).await.unwrap();
    (send, recv)
}

async fn next(recv: &mut RecvHalf) -> output::Kind {
    let frame: Output = within(read_frame(recv)).await.unwrap().expect("an output frame");
    frame.kind.expect("an output kind")
}

async fn input(send: &mut SendHalf, kind: input::Kind) {
    write_frame(send, &Input { kind: Some(kind) }).await.unwrap();
}

fn argv(args: &[&str]) -> Option<exec_start::Program> {
    Some(exec_start::Program::Argv(Argv { args: args.iter().map(|a| a.to_string()).collect() }))
}

fn exec(root: &std::path::Path, args: &[&str]) -> work::Kind {
    work::Kind::Exec(ExecStart { program: argv(args), cwd: root.display().to_string(), ..Default::default() })
}

/// Reads exec events to the last one: (pid, stdout, stderr, exit).
async fn run_to_exit(recv: &mut RecvHalf) -> (u32, String, String, ExitStatus) {
    let mut pid = 0;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    loop {
        match next(recv).await {
            output::Kind::Exec(ExecEvent { kind: Some(kind) }) => match kind {
                exec_event::Kind::Started(p) => pid = p,
                exec_event::Kind::Stdout(data) => stdout.extend(data),
                exec_event::Kind::Stderr(data) => stderr.extend(data),
                exec_event::Kind::Exit(status) => {
                    return (pid, String::from_utf8_lossy(&stdout).into(), String::from_utf8_lossy(&stderr).into(), status)
                }
                exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
            },
            other => panic!("not an exec event: {other:?}"),
        }
    }
}

fn refusal_code(kind: output::Kind) -> RefusalCode {
    match kind {
        output::Kind::Refused(refused) => refused.code(),
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn fr_x9a_describe_names_the_schema_and_the_common_agent_kind() {
    let f = start().await;
    let (_send, mut recv) = open(&f.server_t, &f.node_t, work::Kind::Describe(Describe {})).await;
    let output::Kind::Description(description) = next(&mut recv).await else { panic!("not a description") };
    assert_eq!(description.versions, [VERSION]);
    assert_eq!(description.kinds, [NodeKind::CommonAgent as i32]);
    assert!(within(read_frame::<_, Output>(&mut recv)).await.unwrap().is_none(), "a unary kind answers once");
}

#[tokio::test]
async fn fr_x9b_exec_streams_output_and_the_exit_status() {
    let f = start().await;
    let (_send, mut recv) = open(&f.server_t, &f.node_t, exec(&f.root, &["sh", "-c", "echo out; echo err >&2; exit 3"])).await;
    let (pid, stdout, stderr, status) = run_to_exit(&mut recv).await;
    assert!(pid > 0);
    assert_eq!(stdout, "out\n");
    assert_eq!(stderr, "err\n");
    assert_eq!(status.code, Some(3));
    assert!(within(read_frame::<_, Output>(&mut recv)).await.unwrap().is_none(), "exit is the last frame");
}

#[tokio::test]
async fn fr_x9b_exec_takes_stdin_until_it_is_closed() {
    let f = start().await;
    let (mut send, mut recv) = open(&f.server_t, &f.node_t, exec(&f.root, &["cat"])).await;
    input(&mut send, input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::Stdin(b"hello\n".to_vec())) })).await;
    input(&mut send, input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::CloseStdin(Empty {})) })).await;
    let (_, stdout, _, status) = run_to_exit(&mut recv).await;
    assert_eq!(stdout, "hello\n");
    assert_eq!(status.code, Some(0));
}

#[tokio::test]
async fn fr_x9b_an_exec_the_server_drops_is_killed() {
    let f = start().await;
    let (send, mut recv) = open(&f.server_t, &f.node_t, exec(&f.root, &["sleep", "30"])).await;
    let output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Started(pid)) }) = next(&mut recv).await else {
        panic!("no started event")
    };
    drop(send);
    drop(recv);
    let gone = within(async {
        loop {
            // SAFETY: signal 0 only checks that the process exists.
            if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(gone, "pid {pid} outlived its stream");
}

#[tokio::test]
async fn fr_x9b_an_exec_outside_the_roots_does_not_start() {
    let f = start().await;
    let (_send, mut recv) = open(&f.server_t, &f.node_t, exec(std::path::Path::new("/"), &["true"])).await;
    let output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Error(message)) }) = next(&mut recv).await else {
        panic!("an exec outside the roots started")
    };
    assert!(message.contains("cwd"), "{message}");
}

#[tokio::test]
async fn fr_x9b_a_terminal_is_created_attached_typed_into_and_outlives_its_stream() {
    let f = start().await;
    let create = work::Kind::TermCreate(TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: vec!["sh".into()] })),
        cwd: f.root.display().to_string(),
        origin: TermOrigin::Agent as i32,
        title: Some("work".into()),
        ..Default::default()
    });
    let (_send, mut recv) = open(&f.server_t, &f.node_t, create).await;
    let output::Kind::TermCreated(created) = next(&mut recv).await else { panic!("not created") };
    assert!(created.created);
    let term = created.term.unwrap();
    assert_eq!(term.origin, TermOrigin::Agent as i32);
    assert_eq!(term.state, TermState::Running as i32);

    let attach = work::Kind::TermAttach(TermAttach { id: term.id.clone(), device: "test".into(), active: true, ..Default::default() });
    let (mut send, mut recv) = open(&f.server_t, &f.node_t, attach).await;
    let output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Attached(attached)) }) = next(&mut recv).await else {
        panic!("attached is not the first event")
    };
    assert_eq!(attached.term.unwrap().id, term.id);
    input(&mut send, input::Kind::Term(TermInput { kind: Some(term_input::Kind::Input(b"echo hi-$((40+2))\n".to_vec())) })).await;
    let mut screen = Vec::new();
    within(async {
        while !String::from_utf8_lossy(&screen).contains("hi-42") {
            if let output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Output(data)) }) = next(&mut recv).await {
                screen.extend(data);
            }
        }
    })
    .await;
    drop(send);
    drop(recv);

    // Dropping the attach stream detaches; the session keeps running.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_send, mut recv) = open(&f.server_t, &f.node_t, work::Kind::TermGet(TermGet { id: term.id.clone() })).await;
    let output::Kind::Term(info) = next(&mut recv).await else { panic!("not a term") };
    assert_eq!(info.state, TermState::Running as i32);
    assert!(info.clients.is_empty(), "the dropped stream is still attached: {:?}", info.clients);

    let (_send, mut recv) = open(&f.server_t, &f.node_t, work::Kind::TermList(TermList::default())).await;
    let output::Kind::TermList(list) = next(&mut recv).await else { panic!("not a list") };
    assert!(list.terms.iter().any(|t| t.id == term.id));

    let (_send, mut recv) = open(&f.server_t, &f.node_t, work::Kind::TermSnapshot(TermSnapshotGet { id: term.id.clone() })).await;
    let output::Kind::TermSnapshot(snapshot) = next(&mut recv).await else { panic!("not a snapshot") };
    assert!(snapshot.text.contains("hi-42"), "{}", snapshot.text);

    let (_send, mut recv) = open(&f.server_t, &f.node_t, work::Kind::TermKill(TermKill { id: term.id.clone(), signal: 9 })).await;
    assert!(matches!(next(&mut recv).await, output::Kind::Done(_)));

    let (_send, mut recv) = open(&f.server_t, &f.node_t, work::Kind::TermGet(TermGet { id: "no-such".into() })).await;
    assert_eq!(refusal_code(next(&mut recv).await), RefusalCode::NotFound);
}

#[tokio::test]
async fn fr_x9a_a_kind_the_node_lacks_and_a_wrong_input_are_refused() {
    let f = start().await;
    let conn = within(f.server_t.connect(f.node_t.peer_id(), SERVICE)).await.unwrap();
    let (mut send, mut recv) = within(conn.open_bi()).await.unwrap().into_split();
    // Field 99, length-delimited and empty: a kind a newer schema might add.
    tokio::io::AsyncWriteExt::write_all(&mut send, &[3, 0x9a, 0x06, 0x00]).await.unwrap();
    assert_eq!(refusal_code(next(&mut recv).await), RefusalCode::UnknownKind);

    let (mut send, mut recv) = open(&f.server_t, &f.node_t, exec(&f.root, &["sleep", "30"])).await;
    assert!(matches!(next(&mut recv).await, output::Kind::Exec(_)), "started");
    input(&mut send, input::Kind::Term(TermInput { kind: Some(term_input::Kind::Detach(Empty {})) })).await;
    assert_eq!(refusal_code(next(&mut recv).await), RefusalCode::WrongInput);
}

#[tokio::test]
async fn fr_x9a_a_peer_not_on_the_allow_list_gets_no_answer() {
    let f = start().await;
    let stranger = f.net.transport();
    let answered = tokio::time::timeout(Duration::from_secs(3), async {
        let conn = stranger.connect(f.node_t.peer_id(), SERVICE).await.ok()?;
        let (mut send, mut recv) = conn.open_bi().await.ok()?.into_split();
        write_frame(&mut send, &Work { kind: Some(work::Kind::Describe(Describe {})) }).await.ok()?;
        read_frame::<_, Output>(&mut recv).await.ok().flatten()
    })
    .await
    .ok()
    .flatten();
    assert!(answered.is_none(), "a stranger was answered: {answered:?}");
}
