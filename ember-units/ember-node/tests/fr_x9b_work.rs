//! Work sent to the node over `ember-work` (SPEC `FR-X9a`, `FR-X9b`): exec and terminals, the
//! refusals, and the allow-list, over the in-memory transport.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use ember_node::api::Node;
use ember_platform::test_support::CoreKeepers;
use ember_node::config::NodeConfig;
use ember_node::term::model::TermListQuery;
use ember_node::work as node_work;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Connection, PeerGate, RecvHalf, SendHalf, Transport};
use ember_network::work::*;

struct Fixture {
    node: Node,
    node_t: Transport,
    server_t: Transport,
    net: MemNetwork,
    root: PathBuf,
    _dir: tempfile::TempDir,
    // Last, so it outlives the node: dropping it ends every keeper the terminals ran in.
    _keepers: CoreKeepers,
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
    start_with(node_work::WorkTimes::default()).await
}

async fn start_with(times: node_work::WorkTimes) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    // Terminals are keepers of the core darkpyonix package (FR-P9).
    let keepers = CoreKeepers::new();
    let node = Node::new(NodeConfig::new("test-token", vec![root.clone()])).unwrap().with_darkpyonix_bin(keepers.bin());
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve_with(&node_t, node.clone(), gate, times).unwrap());
    Fixture { node, node_t, server_t, net, root, _dir: dir, _keepers: keepers }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

/// The server's end of one unit of work: the stream and the codec of its encoding.
struct Stream {
    // Dropping a connection closes its streams, so the stream keeps its connection.
    _conn: Connection,
    send: SendHalf,
    recv: RecvHalf,
    writer: FrameWriter,
    reader: FrameReader,
}

impl Stream {
    /// The next output frame, or `None` when the node finished the stream.
    async fn frame(&mut self) -> Option<Output> {
        within(self.frame_untimed()).await
    }

    /// As [`Stream::frame`], with no timeout.
    async fn frame_untimed(&mut self) -> Option<Output> {
        self.reader.read(&mut self.recv).await.unwrap()
    }
}

/// One unit of work: a stream from `from` to the node, with its first frame sent.
async fn open(from: &Transport, node: &Transport, kind: work::Kind) -> Stream {
    open_work(from, node, Work { kind: Some(kind), ..Default::default() }).await
}

/// As [`open`], with the whole `Work` frame given.
async fn open_work(from: &Transport, node: &Transport, work: Work) -> Stream {
    within(open_untimed(from, node, work)).await
}

/// As [`open_work`], with no timeout: a test on a paused clock must not have a timer pending.
async fn open_untimed(from: &Transport, node: &Transport, work: Work) -> Stream {
    let conn = from.connect(node.peer_id(), SERVICE).await.unwrap();
    let (mut send, recv) = conn.open_bi().await.unwrap().into_split();
    write_frame(&mut send, &work).await.unwrap();
    let kind = work.kind.clone().unwrap_or(work::Kind::Describe(Describe::default()));
    let compression = compression(&work, &kind).unwrap_or(Compression::None);
    Stream { _conn: conn, send, recv, writer: FrameWriter::new(compression).unwrap(), reader: FrameReader::new(compression).unwrap() }
}

async fn next(stream: &mut Stream) -> output::Kind {
    stream.frame().await.expect("an output frame").kind.expect("an output kind")
}

async fn input(stream: &mut Stream, kind: input::Kind) {
    let Stream { send, writer, .. } = stream;
    writer.write(send, &Input { kind: Some(kind) }).await.unwrap();
}

fn argv(args: &[&str]) -> Option<exec_start::Program> {
    Some(exec_start::Program::Argv(Argv { args: args.iter().map(|a| a.to_string()).collect() }))
}

fn exec(root: &std::path::Path, args: &[&str]) -> work::Kind {
    work::Kind::Exec(ExecStart { program: argv(args), cwd: root.display().to_string(), ..Default::default() })
}

/// Reads exec events to the last one: (pid, stdout, stderr, exit).
async fn run_to_exit(stream: &mut Stream) -> (u32, String, String, ExitStatus) {
    let mut pid = 0;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    loop {
        match next(stream).await {
            output::Kind::Exec(ExecEvent { kind: Some(kind) }) => match kind {
                exec_event::Kind::Started(p) => pid = p,
                exec_event::Kind::Stdout(output) => stdout.extend(output.data),
                exec_event::Kind::Stderr(output) => stderr.extend(output.data),
                exec_event::Kind::Exit(status) => {
                    return (pid, String::from_utf8_lossy(&stdout).into(), String::from_utf8_lossy(&stderr).into(), status)
                }
                exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
            },
            other => panic!("not an exec event: {other:?}"),
        }
    }
}

/// A `Work` of `kind` carrying work id `id`.
fn with_id(kind: work::Kind, id: u8) -> Work {
    let context = WorkContext { work_id: vec![id; 16], agent: "test".into(), ..Default::default() };
    Work { kind: Some(kind), context: Some(context), ..Default::default() }
}

/// A command that writes a line every 100 ms: a stream that is gone shows when a write fails.
const TICKING: &[&str] = &["sh", "-c", "while :; do echo tick; sleep 0.1; done"];

fn stdin(data: &[u8]) -> input::Kind {
    input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::Stdin(data.to_vec())) })
}

/// Reads the `started` event and returns the pid.
async fn started(stream: &mut Stream) -> u32 {
    match next(stream).await {
        output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Started(pid)) }) => pid,
        other => panic!("no started event: {other:?}"),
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

fn refusal_code(kind: output::Kind) -> RefusalCode {
    match kind {
        output::Kind::Refused(refused) => refused.code(),
        other => panic!("not a refusal: {other:?}"),
    }
}

#[tokio::test]
async fn fr_x9a_describe_names_the_schema_and_the_common_agent_kind() {
    let f = start().await;
    let mut stream = open(&f.server_t, &f.node_t, work::Kind::Describe(Describe::default())).await;
    let output::Kind::Description(description) = next(&mut stream).await else { panic!("not a description") };
    assert_eq!(description.versions, [VERSION]);
    assert_eq!(description.kinds, [NodeKind::CommonAgent as i32]);
    assert_eq!(description.encodings, [Encoding::Zstd as i32]);
    assert!(stream.frame().await.is_none(), "a unary kind answers once");
}

#[tokio::test]
async fn fr_x9b_exec_streams_output_and_the_exit_status() {
    let f = start().await;
    let mut stream = open(&f.server_t, &f.node_t, exec(&f.root, &["sh", "-c", "echo out; echo err >&2; exit 3"])).await;
    let (pid, stdout, stderr, status) = run_to_exit(&mut stream).await;
    assert!(pid > 0);
    assert_eq!(stdout, "out\n");
    assert_eq!(stderr, "err\n");
    assert_eq!(status.code, Some(3));
    assert!(stream.frame().await.is_none(), "exit is the last frame");
}

#[tokio::test]
async fn fr_x9b_exec_takes_stdin_until_it_is_closed() {
    let f = start().await;
    let mut stream = open(&f.server_t, &f.node_t, exec(&f.root, &["cat"])).await;
    input(&mut stream, stdin(b"hello\n")).await;
    input(&mut stream, input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::CloseStdin(Empty {})) })).await;
    let (_, stdout, _, status) = run_to_exit(&mut stream).await;
    assert_eq!(stdout, "hello\n");
    assert_eq!(status.code, Some(0));
}

#[tokio::test]
async fn fr_x9b_an_exec_the_server_drops_is_killed() {
    let f = start().await;
    let mut stream = open(&f.server_t, &f.node_t, exec(&f.root, TICKING)).await;
    let pid = started(&mut stream).await;
    drop(stream);
    assert!(gone(pid).await, "pid {pid} outlived its stream");
}

#[tokio::test]
async fn fr_x9b_an_exec_outside_the_roots_does_not_start() {
    let f = start().await;
    let mut stream = open(&f.server_t, &f.node_t, exec(std::path::Path::new("/"), &["true"])).await;
    let output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Error(message)) }) = next(&mut stream).await else {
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
    let mut stream = open(&f.server_t, &f.node_t, create).await;
    let output::Kind::TermCreated(created) = next(&mut stream).await else { panic!("not created") };
    assert!(created.created);
    let term = created.term.unwrap();
    assert_eq!(term.origin, TermOrigin::Agent as i32);
    assert_eq!(term.state, TermState::Running as i32);

    let attach = work::Kind::TermAttach(TermAttach { id: term.id.clone(), device: "test".into(), active: true, ..Default::default() });
    let mut stream = open(&f.server_t, &f.node_t, attach).await;
    let output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Attached(attached)) }) = next(&mut stream).await else {
        panic!("attached is not the first event")
    };
    assert_eq!(attached.term.unwrap().id, term.id);
    input(&mut stream, input::Kind::Term(TermInput { kind: Some(term_input::Kind::Input(b"echo hi-$((40+2))\n".to_vec())) })).await;
    let mut screen = Vec::new();
    within(async {
        while !String::from_utf8_lossy(&screen).contains("hi-42") {
            if let output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Output(output)) }) = next(&mut stream).await {
                screen.extend(output.data);
            }
        }
    })
    .await;
    drop(stream);

    // Dropping the attach stream detaches; the session keeps running.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermGet(TermGet { id: term.id.clone() })).await;
    let output::Kind::Term(info) = next(&mut stream).await else { panic!("not a term") };
    assert_eq!(info.state, TermState::Running as i32);
    assert!(info.clients.is_empty(), "the dropped stream is still attached: {:?}", info.clients);

    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermList(TermList::default())).await;
    let output::Kind::TermList(list) = next(&mut stream).await else { panic!("not a list") };
    assert!(list.terms.iter().any(|t| t.id == term.id));

    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermSnapshot(TermSnapshotGet { id: term.id.clone() })).await;
    let output::Kind::TermSnapshot(snapshot) = next(&mut stream).await else { panic!("not a snapshot") };
    assert!(snapshot.text.contains("hi-42"), "{}", snapshot.text);

    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermKill(TermKill { id: term.id.clone(), signal: 9 })).await;
    assert!(matches!(next(&mut stream).await, output::Kind::Done(_)));

    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermGet(TermGet { id: "no-such".into() })).await;
    assert_eq!(refusal_code(next(&mut stream).await), RefusalCode::NotFound);
}

#[tokio::test]
async fn fr_x9a_a_kind_the_node_lacks_and_a_wrong_input_are_refused() {
    let f = start().await;
    let conn = within(f.server_t.connect(f.node_t.peer_id(), SERVICE)).await.unwrap();
    let (mut send, mut recv) = within(conn.open_bi()).await.unwrap().into_split();
    // Field 1000, length-delimited and empty: a kind a newer schema might add.
    tokio::io::AsyncWriteExt::write_all(&mut send, &[3, 0xc2, 0x3e, 0x00]).await.unwrap();
    let frame: Output = within(read_frame(&mut recv)).await.unwrap().expect("a refusal");
    assert_eq!(refusal_code(frame.kind.unwrap()), RefusalCode::UnknownKind);

    let mut stream = open(&f.server_t, &f.node_t, exec(&f.root, &["sleep", "30"])).await;
    assert!(matches!(next(&mut stream).await, output::Kind::Exec(_)), "started");
    input(&mut stream, input::Kind::Term(TermInput { kind: Some(term_input::Kind::Detach(Empty {})) })).await;
    assert_eq!(refusal_code(next(&mut stream).await), RefusalCode::WrongInput);
}

#[tokio::test]
async fn fr_x9a_a_peer_not_on_the_allow_list_gets_no_answer() {
    let f = start().await;
    let stranger = f.net.transport();
    let answered = tokio::time::timeout(Duration::from_secs(3), async {
        let conn = stranger.connect(f.node_t.peer_id(), SERVICE).await.ok()?;
        let (mut send, mut recv) = conn.open_bi().await.ok()?.into_split();
        write_frame(&mut send, &Work { kind: Some(work::Kind::Describe(Describe::default())), ..Default::default() }).await.ok()?;
        read_frame::<_, Output>(&mut recv).await.ok().flatten()
    })
    .await
    .ok()
    .flatten();
    assert!(answered.is_none(), "a stranger was answered: {answered:?}");
}

#[tokio::test]
async fn fr_x9f_an_exec_round_trips_with_zstd_frames() {
    let f = start().await;
    let work = Work { kind: Some(exec(&f.root, &["cat"])), encoding: Encoding::Zstd as i32, ..Default::default() };
    let mut stream = open_work(&f.server_t, &f.node_t, work).await;
    let text = "a line that repeats, a line that repeats\n".repeat(50);
    input(&mut stream, stdin(text.as_bytes())).await;
    input(&mut stream, input::Kind::Exec(ExecInput { kind: Some(exec_input::Kind::CloseStdin(Empty {})) })).await;
    let (_, stdout, _, status) = run_to_exit(&mut stream).await;
    assert_eq!(stdout, text);
    assert_eq!(status.code, Some(0));
    assert!(stream.frame().await.is_none(), "exit is the last frame");
}

#[tokio::test]
async fn fr_x9f_an_encoding_the_node_lacks_is_refused() {
    let f = start().await;
    let work = Work { kind: Some(exec(&f.root, &["true"])), encoding: 99, ..Default::default() };
    let mut stream = open_work(&f.server_t, &f.node_t, work).await;
    // The refusal is plain: the node does not speak the encoding the server named.
    let frame: Output = within(read_frame(&mut stream.recv)).await.unwrap().expect("a refusal");
    assert_eq!(refusal_code(frame.kind.unwrap()), RefusalCode::UnsupportedEncoding);
}

#[tokio::test]
async fn fr_x9c_an_exec_sent_twice_with_one_id_runs_once() {
    let f = start().await;
    // Each start of the command appends a line to `starts`.
    let command = exec(&f.root, &["sh", "-c", "echo started >> starts; sleep 1; echo done"]);
    let mut first = open_work(&f.server_t, &f.node_t, with_id(command.clone(), 1)).await;
    let pid = started(&mut first).await;
    let mut second = open_work(&f.server_t, &f.node_t, with_id(command, 1)).await;
    let (again, stdout, _, status) = run_to_exit(&mut second).await;
    assert_eq!(again, pid, "the second Work re-attached to the first process");
    assert_eq!(stdout, "done\n");
    assert_eq!(status.code, Some(0));
    let starts = std::fs::read_to_string(f.root.join("starts")).unwrap();
    assert_eq!(starts.lines().count(), 1, "{starts}");
    // The first stream was replaced by the second: it ends without the exit.
    while let Some(frame) = first.frame().await {
        assert!(!matches!(frame.kind, Some(output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Exit(_)) }))));
    }
}

#[tokio::test]
async fn fr_x9c_an_exec_whose_stream_is_dropped_keeps_running_and_re_attaches() {
    let f = start().await;
    let command = exec(&f.root, &["sh", "-c", "echo one; sleep 1; echo two"]);
    let mut first = open_work(&f.server_t, &f.node_t, with_id(command.clone(), 2)).await;
    let pid = started(&mut first).await;
    let output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Stdout(output)) }) = next(&mut first).await else {
        panic!("no output")
    };
    assert_eq!(output.data, b"one\n");
    drop(first);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // SAFETY: signal 0 only checks that the process exists.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0, "a dropped exec with an id was killed");

    let mut second = open_work(&f.server_t, &f.node_t, with_id(command, 2)).await;
    let (again, stdout, _, status) = run_to_exit(&mut second).await;
    assert_eq!(again, pid);
    assert!(stdout.ends_with("two\n"), "{stdout:?}");
    assert_eq!(status.code, Some(0), "{status:?}");

    // Sent again after it finished, it replays the kept tail and the exit without running.
    let mut third = open_work(&f.server_t, &f.node_t, with_id(exec(&f.root, &["false"]), 2)).await;
    let (again, stdout, _, status) = run_to_exit(&mut third).await;
    assert_eq!(again, pid);
    assert_eq!(stdout, "one\ntwo\n");
    assert_eq!(status.code, Some(0));
}

#[tokio::test]
async fn fr_x9c_a_detached_exec_is_killed_after_the_grace_period() {
    let times = node_work::WorkTimes { detach_grace: Duration::from_millis(500), ..Default::default() };
    let f = start_with(times).await;
    let mut stream = open_work(&f.server_t, &f.node_t, with_id(exec(&f.root, TICKING), 3)).await;
    let pid = started(&mut stream).await;
    drop(stream);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // SAFETY: signal 0 only checks that the process exists.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0, "killed before the grace period");
    assert!(gone(pid).await, "pid {pid} outlived the grace period");
}

#[tokio::test]
async fn fr_x9c_cancel_kills_an_exec_at_once() {
    let f = start().await;
    let mut stream = open_work(&f.server_t, &f.node_t, with_id(exec(&f.root, &["sleep", "30"]), 4)).await;
    let pid = started(&mut stream).await;
    input(&mut stream, input::Kind::Cancel(Cancel {})).await;
    assert!(gone(pid).await, "pid {pid} outlived its cancel");
    while let Some(frame) = stream.frame().await {
        assert!(matches!(frame.kind, Some(output::Kind::Exec(_))), "{frame:?}");
    }
}

#[tokio::test]
async fn fr_x9c_a_finished_unary_work_sent_again_returns_the_kept_result() {
    let f = start().await;
    let create = work::Kind::TermCreate(TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: vec!["sh".into()] })),
        cwd: f.root.display().to_string(),
        ..Default::default()
    });
    let mut stream = open_work(&f.server_t, &f.node_t, with_id(create.clone(), 5)).await;
    let first = next(&mut stream).await;
    let mut stream = open_work(&f.server_t, &f.node_t, with_id(create, 5)).await;
    let second = next(&mut stream).await;
    assert_eq!(first, second, "the kept result");
    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermList(TermList::default())).await;
    let output::Kind::TermList(list) = next(&mut stream).await else { panic!("not a list") };
    assert_eq!(list.terms.len(), 1, "the create ran twice");
}

/// Creates a terminal session running `script` with `/bin/sh -c`; returns its id.
async fn create_term(f: &Fixture, script: &str) -> String {
    let create = work::Kind::TermCreate(TermCreate {
        program: Some(term_create::Program::Shell(script.into())),
        cwd: f.root.display().to_string(),
        ..Default::default()
    });
    let mut stream = open(&f.server_t, &f.node_t, create).await;
    let output::Kind::TermCreated(created) = next(&mut stream).await else { panic!("not created") };
    created.term.unwrap().id
}

/// An attach to terminal `id`, resuming from `from`, an (epoch, offset) pair, if given.
fn attach_term(id: &str, from: Option<(u64, u64)>, snapshot: Option<bool>) -> work::Kind {
    work::Kind::TermAttach(TermAttach {
        id: id.into(),
        device: "test".into(),
        from_epoch: from.map(|(epoch, _)| epoch),
        from_offset: from.map(|(_, offset)| offset),
        snapshot,
        ..Default::default()
    })
}

/// What one attach received.
#[derive(Default)]
struct Received {
    /// Output bytes in order.
    data: Vec<u8>,
    /// The offset of the first output byte, and the offset one past the last.
    start: Option<u64>,
    end: u64,
    snapshot: bool,
    /// The epoch the attached event named.
    epoch: Option<u64>,
}

/// Reads terminal events until `done` holds for what was received. Every output must start where
/// the one before ended, and no frame may carry the session's id.
async fn receive_until(stream: &mut Stream, id: &str, received: &mut Received, done: impl Fn(&Received) -> bool) {
    within(async {
        while !done(received) {
            match next(stream).await {
                output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Output(output)) }) => {
                    let frame = Output { kind: Some(output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Output(output.clone())) })) };
                    let bytes = FrameWriter::new(Compression::None).unwrap().frame(&frame).unwrap();
                    assert!(!bytes.windows(id.len()).any(|w| w == id.as_bytes()), "an output frame names the terminal");
                    if received.start.is_none() {
                        received.start = Some(output.offset);
                    } else {
                        assert_eq!(output.offset, received.end, "a gap or a repeat in the output");
                    }
                    received.end = output.offset + output.data.len() as u64;
                    received.data.extend(output.data);
                }
                output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Snapshot(_)) }) => received.snapshot = true,
                output::Kind::TermEvent(TermEvent { kind: Some(term_event::Kind::Attached(attached)) }) => {
                    received.epoch = Some(attached.epoch)
                }
                output::Kind::TermEvent(_) => {}
                other => panic!("not a terminal event: {other:?}"),
            }
        }
    })
    .await
}

/// The epoch of terminal `id`, from an attach that takes no snapshot.
async fn term_epoch(f: &Fixture, id: &str) -> u64 {
    let mut stream = open(&f.server_t, &f.node_t, attach_term(id, None, Some(false))).await;
    let mut received = Received::default();
    receive_until(&mut stream, id, &mut received, |r| r.epoch.is_some()).await;
    received.epoch.unwrap()
}

fn contains(received: &Received, needle: &str) -> bool {
    String::from_utf8_lossy(&received.data).contains(needle)
}

#[tokio::test]
async fn fr_x9e_re_attaching_at_the_last_offset_yields_exactly_the_following_bytes() {
    let f = start().await;
    // The script waits before writing, so the first attach (with no snapshot) sees all output.
    let id = create_term(&f, "sleep 0.5; printf 'first\\n'; sleep 1; printf 'second\\n'; sleep 30").await;
    let mut stream = open(&f.server_t, &f.node_t, attach_term(&id, None, Some(false))).await;
    let mut before = Received::default();
    receive_until(&mut stream, &id, &mut before, |r| contains(r, "first\r\n")).await;
    assert_eq!(before.start, Some(0), "the first output of the session starts at 0");
    let epoch = before.epoch.expect("the attached event");
    drop(stream);

    // "second" is written while nothing is attached.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut stream = open(&f.server_t, &f.node_t, attach_term(&id, Some((epoch, before.end)), None)).await;
    let mut after = Received::default();
    receive_until(&mut stream, &id, &mut after, |r| contains(r, "second\r\n")).await;
    assert!(!after.snapshot, "a resumed attach sends no snapshot");
    assert_eq!(after.start, Some(before.end));
    assert_eq!(after.data, b"second\r\n");
    let whole = [before.data, after.data].concat();
    assert_eq!(whole, b"first\r\nsecond\r\n");
}

#[tokio::test]
async fn fr_x9e_an_offset_the_ring_no_longer_holds_yields_a_snapshot_then_live_output() {
    let f = start().await;
    let id = create_term(&f, "head -c 1200000 /dev/zero | tr '\\0' x; printf END; read line; echo got-$line; sleep 30").await;
    // Wait until the session has written more than its ring holds.
    within(async {
        loop {
            let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermSnapshot(TermSnapshotGet { id: id.clone() })).await;
            if let output::Kind::TermSnapshot(snapshot) = next(&mut stream).await {
                if snapshot.text.contains("END") {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    let epoch = term_epoch(&f, &id).await;
    let mut stream = open(&f.server_t, &f.node_t, attach_term(&id, Some((epoch, 0)), None)).await;
    let mut again = Received::default();
    receive_until(&mut stream, &id, &mut again, |r| r.snapshot).await;
    assert!(again.data.is_empty(), "output before the snapshot");
    input(&mut stream, input::Kind::Term(TermInput { kind: Some(term_input::Kind::Input(b"z\n".to_vec())) })).await;
    receive_until(&mut stream, &id, &mut again, |r| contains(r, "got-z")).await;
    assert!(again.start.unwrap() >= 1_200_000, "live output continues the session's offsets");
}

/// The terminal event an output frame carries.
fn term_kind(frame: Option<Output>) -> term_event::Kind {
    match frame.and_then(|frame| frame.kind) {
        Some(output::Kind::TermEvent(TermEvent { kind: Some(kind) })) => kind,
        other => panic!("not a terminal event: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn fr_x9f_a_keystroke_echo_after_an_idle_gap_is_sent_without_waiting() {
    let f = start().await;
    let create = work::Kind::TermCreate(TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: vec!["cat".into()] })),
        cwd: f.root.display().to_string(),
        ..Default::default()
    });
    let mut stream = open_untimed(&f.server_t, &f.node_t, Work { kind: Some(create), ..Default::default() }).await;
    let Some(output::Kind::TermCreated(created)) = stream.frame_untimed().await.and_then(|frame| frame.kind) else {
        panic!("not created")
    };
    let id = created.term.unwrap().id;
    let attach = Work { kind: Some(attach_term(&id, None, None)), ..Default::default() };
    let mut stream = open_untimed(&f.server_t, &f.node_t, attach).await;
    // `cat` writes nothing until it reads: the attach is done once the client list arrives.
    while !matches!(term_kind(stream.frame_untimed().await), term_event::Kind::Clients(_)) {}

    tokio::time::advance(Duration::from_millis(100)).await;
    let typed = tokio::time::Instant::now();
    input(&mut stream, input::Kind::Term(TermInput { kind: Some(term_input::Kind::Input(b"k".to_vec())) })).await;
    let echo = loop {
        if let term_event::Kind::Output(output) = term_kind(stream.frame_untimed().await) {
            break output;
        }
    };
    assert_eq!(echo.data, b"k");
    // The clock only moves when the node waits on a timer: an echo held for merging would have
    // moved it by the merge window.
    assert!(typed.elapsed() < Duration::from_millis(20), "the echo waited {:?}", typed.elapsed());
}

#[tokio::test]
async fn fr_x9f_a_burst_of_small_chunks_arrives_as_a_few_frames() {
    let f = start().await;
    let burst = "i=0; while [ $i -lt 100 ]; do printf '%03d,' $i; i=$((i+1)); done";
    let mut stream = open(&f.server_t, &f.node_t, exec(&f.root, &["sh", "-c", burst])).await;
    let (mut frames, mut stdout) = (0, Vec::new());
    loop {
        match next(&mut stream).await {
            output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Stdout(output)) }) => {
                frames += 1;
                assert_eq!(output.offset, stdout.len() as u64, "a gap or a repeat in the output");
                stdout.extend(output.data);
            }
            output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Exit(_)) }) => break,
            output::Kind::Exec(_) => {}
            other => panic!("not an exec event: {other:?}"),
        }
    }
    let expected: String = (0..100).map(|i| format!("{i:03},")).collect();
    assert_eq!(String::from_utf8(stdout).unwrap(), expected);
    assert!(frames <= 8, "100 writes took {frames} frames");
}

#[tokio::test]
async fn fr_x9e_an_offset_of_another_epoch_yields_a_snapshot() {
    let f = start().await;
    let id = create_term(&f, "printf hello; sleep 30").await;
    let epoch = term_epoch(&f, &id).await;
    // Wait until the output is in the ring: resuming at 0 in the right epoch replays it.
    within(async {
        loop {
            let mut stream = open(&f.server_t, &f.node_t, attach_term(&id, Some((epoch, 0)), None)).await;
            let mut received = Received::default();
            receive_until(&mut stream, &id, &mut received, |r| r.epoch.is_some()).await;
            assert!(!received.snapshot, "a resume in the session's epoch sends no snapshot");
            if tokio::time::timeout(Duration::from_millis(500), receive_until(&mut stream, &id, &mut received, |r| contains(r, "hello")))
                .await
                .is_ok()
            {
                assert_eq!(received.start, Some(0));
                return;
            }
        }
    })
    .await;

    let mut stream = open(&f.server_t, &f.node_t, attach_term(&id, Some((epoch ^ 1, 0)), None)).await;
    let mut received = Received::default();
    receive_until(&mut stream, &id, &mut received, |r| r.snapshot).await;
    assert!(received.data.is_empty(), "output of the stale offset before the snapshot");
    assert_eq!(received.epoch, Some(epoch), "the attached event names the session's own epoch");
}

#[tokio::test]
async fn fr_x9c_an_exec_re_attached_with_its_resume_offset_gets_exactly_the_following_bytes() {
    let f = start().await;
    let command = exec(&f.root, &["sh", "-c", "echo one; sleep 1; echo two; echo three >&2"]);
    let mut first = open_work(&f.server_t, &f.node_t, with_id(command.clone(), 6)).await;
    let pid = started(&mut first).await;
    let output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Stdout(output)) }) = next(&mut first).await else {
        panic!("no output")
    };
    assert_eq!((output.offset, output.data.as_slice()), (0, &b"one\n"[..]));
    let received = output.offset + output.data.len() as u64;
    drop(first);

    let mut work = with_id(command, 6);
    work.context.as_mut().unwrap().resume_offset = Some(received);
    let mut second = open_work(&f.server_t, &f.node_t, work).await;
    assert_eq!(started(&mut second).await, pid);
    let mut end = received;
    let mut bytes = Vec::new();
    loop {
        match next(&mut second).await {
            output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Stdout(output) | exec_event::Kind::Stderr(output)) }) => {
                assert_eq!(output.offset, end, "a gap or a repeat in the output");
                end += output.data.len() as u64;
                bytes.extend(output.data);
            }
            output::Kind::Exec(ExecEvent { kind: Some(exec_event::Kind::Exit(status)) }) => {
                assert_eq!(status.code, Some(0));
                break;
            }
            other => panic!("not an exec event: {other:?}"),
        }
    }
    assert_eq!(bytes, b"two\nthree\n");
}

#[tokio::test]
async fn fr_x9b_an_exec_whose_server_finishes_its_send_half_keeps_its_stream() {
    let f = start().await;
    let mut stream = open(&f.server_t, &f.node_t, exec(&f.root, &["sh", "-c", "sleep 0.3; echo late"])).await;
    tokio::io::AsyncWriteExt::shutdown(&mut stream.send).await.unwrap();
    let (pid, stdout, _, status) = run_to_exit(&mut stream).await;
    assert!(pid > 0);
    assert_eq!(stdout, "late\n");
    assert_eq!(status.code, Some(0), "the exec was killed: {status:?}");
    assert!(stream.frame().await.is_none(), "exit is the last frame");
}

#[tokio::test]
async fn fr_x9c_unary_work_sent_twice_at_once_runs_once() {
    let f = start().await;
    let create = work::Kind::TermCreate(TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: vec!["sh".into()] })),
        cwd: f.root.display().to_string(),
        ..Default::default()
    });
    let (mut a, mut b) = tokio::join!(
        open_work(&f.server_t, &f.node_t, with_id(create.clone(), 7)),
        open_work(&f.server_t, &f.node_t, with_id(create, 7)),
    );
    let (first, second) = tokio::join!(next(&mut a), next(&mut b));
    assert!(matches!(first, output::Kind::TermCreated(_)), "{first:?}");
    assert_eq!(first, second, "one result for both");
    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermList(TermList::default())).await;
    let output::Kind::TermList(list) = next(&mut stream).await else { panic!("not a list") };
    assert_eq!(list.terms.len(), 1, "the create ran twice");
}

#[tokio::test]
async fn fr_x9b_term_list_filters_by_session_and_each_term_reports_its_session() {
    let f = start().await;
    let mut ids = Vec::new();
    for session in ["session-a", "session-b"] {
        let create = work::Kind::TermCreate(TermCreate {
            program: Some(term_create::Program::Argv(Argv { args: vec!["sh".into()] })),
            cwd: f.root.display().to_string(),
            session: Some(session.into()),
            ..Default::default()
        });
        let mut stream = open(&f.server_t, &f.node_t, create).await;
        let output::Kind::TermCreated(created) = next(&mut stream).await else { panic!("not created") };
        let term = created.term.unwrap();
        assert_eq!(term.session.as_deref(), Some(session));
        ids.push(term.id);
    }
    let list = work::Kind::TermList(TermList { session: Some("session-a".into()), ..Default::default() });
    let mut stream = open(&f.server_t, &f.node_t, list).await;
    let output::Kind::TermList(list) = next(&mut stream).await else { panic!("not a list") };
    assert_eq!(list.terms.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [ids[0].as_str()]);
    assert_eq!(list.terms[0].session.as_deref(), Some("session-a"));

    let mut stream = open(&f.server_t, &f.node_t, work::Kind::TermGet(TermGet { id: ids[1].clone() })).await;
    let output::Kind::Term(info) = next(&mut stream).await else { panic!("not a term") };
    assert_eq!(info.session.as_deref(), Some("session-b"));
}
