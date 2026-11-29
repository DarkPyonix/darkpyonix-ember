//! SPEC `FR-X8`: a registered CLI called in a node terminal runs on the server. The node's side
//! of the stream is a fake (an in-memory duplex speaking the work frames); the server side is
//! the real launcher with a scripted CLI.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use ember_network::work::{exec_start, ExecInput as WireInput, ExecStart, PtySize as WirePty, WorkContext};
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

use super::*;
use crate::agents::AgentKind;
use crate::api::tools::access::AccessChange;
use crate::session::Sessions;

const NODE: &str = "node-a";
const ORIGIN: [u8; 16] = [5; 16];

/// Records each ask and answers with a fixed decision.
struct FakeApprovals {
    decision: ApprovalDecision,
    asked: Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl Approvals for FakeApprovals {
    async fn ask(&self, session: &str, tool: &str, _input: serde_json::Value) -> anyhow::Result<ApprovalDecision> {
        self.asked.lock().unwrap().push((session.to_string(), tool.to_string()));
        Ok(self.decision)
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    session: String,
    approvals: Arc<FakeApprovals>,
    clis: Arc<ServerClis>,
    /// A file the scripted CLI creates when it runs.
    ran: PathBuf,
}

/// A store with `ember-test-tool` registered, its server binary a script that touches
/// `ran`, then runs `body`; a session of project `alpha`; and the session's origin recorded for
/// [`NODE`] and [`ORIGIN`].
fn fixture(body: &str, decision: ApprovalDecision) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    let script = dir.path().join("server-tool");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n{body}\n", ran.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    store
        .conn()
        .execute(
            "INSERT INTO tool_clis (id, name, command, server_path) VALUES ('tool', 'Test tool', 'ember-test-tool', ?1)",
            [script.to_str().unwrap()],
        )
        .unwrap();
    let rec = store.create_session("alpha", AgentKind::Scripted, "/work", None, "Fixture").unwrap();
    let origins = Arc::new(CallOrigins::default());
    origins.record(NODE, &ORIGIN, Origin { session: Some(rec.id.clone()), project: None });
    let approvals = Arc::new(FakeApprovals { decision, asked: Mutex::new(Vec::new()) });
    let clis = Arc::new(ServerClis::new(store.clone(), origins, approvals.clone(), dir.path().join("calls")));
    Fixture { dir, store, session: rec.id, approvals, clis, ran }
}

fn set(f: &Fixture, change: AccessChange) {
    access::update(&f.store, ToolKind::Cli, "tool", change, "test").unwrap();
}

fn call_work(command: &str, args: &[&str], pty: Option<WirePty>, origin: &[u8]) -> Work {
    Work {
        kind: Some(wire::work::Kind::ServerCli(ServerCliCall {
            command: command.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            pty,
            origin: origin.to_vec(),
            node_cwd: "/home/me/app".into(),
        })),
        context: Some(WorkContext { work_id: vec![1; 16], ..WorkContext::default() }),
        encoding: wire::Encoding::None as i32,
    }
}

/// The node's half of one call stream, with the server serving the other half.
struct NodeSide {
    reader: ReadHalf<DuplexStream>,
    writer: WriteHalf<DuplexStream>,
    served: tokio::task::JoinHandle<()>,
}

async fn open(clis: &Arc<ServerClis>, work: Work) -> NodeSide {
    let (node, server) = tokio::io::duplex(1 << 20);
    let (server_reader, server_writer) = tokio::io::split(server);
    let clis = clis.clone();
    let served = tokio::spawn(async move { clis.serve(NODE, server_reader, server_writer).await });
    let (reader, mut writer) = tokio::io::split(node);
    wire::write_frame(&mut writer, &work).await.unwrap();
    NodeSide { reader, writer, served }
}

async fn send(node: &mut NodeSide, kind: exec_input::Kind) {
    let frame = Input { kind: Some(input::Kind::Exec(WireInput { kind: Some(kind) })) };
    wire::write_frame(&mut node.writer, &frame).await.unwrap();
}

async fn next(node: &mut NodeSide) -> Option<Output> {
    tokio::time::timeout(Duration::from_secs(10), wire::read_frame(&mut node.reader)).await.expect("an answer in time").unwrap()
}

fn refusal(output: Option<Output>) -> RefusalCode {
    match output.and_then(|o| o.kind) {
        Some(output::Kind::Refused(refused)) => refused.code(),
        other => panic!("not a refusal: {other:?}"),
    }
}

/// Reads to the end of the call: (stdout and stderr in order, exit status).
async fn run_to_exit(node: &mut NodeSide) -> (Vec<u8>, Vec<u8>, ExitStatus) {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut offset = 0;
    loop {
        let Some(Output { kind: Some(output::Kind::Exec(WireEvent { kind: Some(kind) })) }) = next(node).await else {
            panic!("the call ended without an exit status")
        };
        match kind {
            exec_event::Kind::Started(_) => {}
            exec_event::Kind::Stdout(out) => {
                assert_eq!(out.offset, offset, "offsets count stdout and stderr together");
                offset += out.data.len() as u64;
                stdout.extend(out.data);
            }
            exec_event::Kind::Stderr(out) => {
                assert_eq!(out.offset, offset);
                offset += out.data.len() as u64;
                stderr.extend(out.data);
            }
            exec_event::Kind::Exit(status) => return (stdout, stderr, status),
            exec_event::Kind::Error(error) => panic!("the call failed: {error}"),
        }
    }
}

#[tokio::test]
async fn fr_x8_an_allowed_call_runs_the_server_binary_and_relays_input_output_and_exit() {
    let f = fixture(
        "read -r line\nprintf 'server-account:%s:%s' \"$1\" \"$line\"\nprintf 'server stderr' >&2\nexit 7",
        ApprovalDecision::Deny,
    );
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    let mut node = open(&f.clis, call_work("ember-test-tool", &["arg"], None, &ORIGIN)).await;
    send(&mut node, exec_input::Kind::Stdin(b"typed on the node\n".to_vec())).await;
    send(&mut node, exec_input::Kind::CloseStdin(wire::Empty {})).await;
    let (stdout, stderr, status) = run_to_exit(&mut node).await;
    assert_eq!(stdout, b"server-account:arg:typed on the node");
    assert_eq!(stderr, b"server stderr");
    assert_eq!(status, ExitStatus { code: Some(7), signal: None });
    assert!(f.ran.exists(), "the server's binary ran");
    assert!(f.approvals.asked.lock().unwrap().is_empty(), "allow asks nobody");
    assert!(next(&mut node).await.is_none(), "the exit status is the last frame");
}

#[tokio::test]
async fn fr_x8_a_terminal_call_runs_under_a_server_pty_that_follows_resize() {
    let f = fixture("read -r line\nstty size\nprintf 'got:%s' \"$line\"\nexit 9", ApprovalDecision::Deny);
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    let pty = Some(WirePty { rows: 24, cols: 80 });
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], pty, &ORIGIN)).await;
    let Some(Output { kind: Some(output::Kind::Exec(WireEvent { kind: Some(exec_event::Kind::Started(_)) })) }) =
        next(&mut node).await
    else {
        panic!("no started event")
    };
    send(&mut node, exec_input::Kind::Resize(WirePty { rows: 43, cols: 112 })).await;
    send(&mut node, exec_input::Kind::Stdin(b"relay input\n".to_vec())).await;
    let (stdout, _, status) = run_to_exit(&mut node).await;
    let seen = String::from_utf8_lossy(&stdout);
    assert!(seen.contains("43 112"), "{seen:?}");
    assert!(seen.contains("got:relay input"), "{seen:?}");
    assert_eq!(status.code, Some(9));
}

#[tokio::test]
async fn fr_x8_a_deny_at_any_level_refuses_with_a_typed_error_and_runs_nothing() {
    let f = fixture("exit 0", ApprovalDecision::AllowOnce);
    let levels = [
        AccessChange::Project { id: "alpha".into(), mode: Some(AccessMode::Deny) },
        AccessChange::Agent { id: AgentKind::Scripted.as_str().into(), mode: Some(AccessMode::Deny) },
        AccessChange::Session { id: f.session.clone(), mode: Some(AccessMode::Deny) },
    ];
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    for (i, level) in levels.into_iter().enumerate() {
        set(&f, level);
        let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &ORIGIN)).await;
        assert_eq!(refusal(next(&mut node).await), RefusalCode::AccessDenied, "level {i}");
        assert!(next(&mut node).await.is_none(), "the refusal is the last frame");
    }
    assert!(!f.ran.exists(), "a denied call starts no process");
    assert!(f.approvals.asked.lock().unwrap().is_empty(), "deny asks nobody");
}

#[tokio::test]
async fn fr_x8_ask_waits_for_the_person_on_each_use_then_runs_or_refuses() {
    let allowed = fixture("printf ok", ApprovalDecision::AllowAlways);
    set(&allowed, AccessChange::Session { id: allowed.session.clone(), mode: Some(AccessMode::Ask) });
    for _ in 0..2 {
        let mut node = open(&allowed.clis, call_work("ember-test-tool", &[], None, &ORIGIN)).await;
        send(&mut node, exec_input::Kind::CloseStdin(wire::Empty {})).await;
        let (stdout, _, status) = run_to_exit(&mut node).await;
        assert_eq!((stdout.as_slice(), status.code), (&b"ok"[..], Some(0)));
    }
    let asked = allowed.approvals.asked.lock().unwrap().clone();
    let expected = (allowed.session.clone(), "ember-test-tool".to_string());
    assert_eq!(asked, vec![expected.clone(), expected], "allow-always still asks again on the next use");

    let denied = fixture("printf ok", ApprovalDecision::Deny);
    set(&denied, AccessChange::Project { id: "alpha".into(), mode: Some(AccessMode::Ask) });
    set(&denied, AccessChange::Agent { id: AgentKind::Scripted.as_str().into(), mode: Some(AccessMode::Allow) });
    let mut node = open(&denied.clis, call_work("ember-test-tool", &[], None, &ORIGIN)).await;
    assert_eq!(refusal(next(&mut node).await), RefusalCode::AccessDenied);
    assert!(!denied.ran.exists(), "a call the person denied starts no process");
    assert_eq!(denied.approvals.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn fr_x8_ask_without_a_session_is_refused() {
    let f = fixture("exit 0", ApprovalDecision::AllowOnce);
    let terminal: [u8; 16] = [6; 16];
    f.clis.origins().record(NODE, &terminal, Origin { session: None, project: Some("alpha".into()) });
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &terminal)).await;
    assert_eq!(refusal(next(&mut node).await), RefusalCode::AccessDenied, "the default for a CLI is ask");
    assert!(!f.ran.exists());

    set(&f, AccessChange::Project { id: "alpha".into(), mode: Some(AccessMode::Allow) });
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &terminal)).await;
    send(&mut node, exec_input::Kind::CloseStdin(wire::Empty {})).await;
    assert_eq!(run_to_exit(&mut node).await.2.code, Some(0), "the project's allow applies to its terminal");
}

#[tokio::test]
async fn fr_x8_an_origin_the_server_did_not_send_is_refused() {
    let f = fixture("exit 0", ApprovalDecision::AllowOnce);
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &[9; 16])).await;
    assert_eq!(refusal(next(&mut node).await), RefusalCode::UnknownOrigin);

    // The same work id from another node is not that node's origin.
    let other = f.clis.clone();
    let (node_end, server) = tokio::io::duplex(1 << 16);
    let (server_reader, server_writer) = tokio::io::split(server);
    let served = tokio::spawn(async move { other.serve("node-b", server_reader, server_writer).await });
    let (mut reader, mut writer) = tokio::io::split(node_end);
    wire::write_frame(&mut writer, &call_work("ember-test-tool", &[], None, &ORIGIN)).await.unwrap();
    let answer: Option<Output> = wire::read_frame(&mut reader).await.unwrap();
    assert_eq!(refusal(answer), RefusalCode::UnknownOrigin);
    served.await.unwrap();

    f.clis.origins().forget(NODE, &ORIGIN);
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &ORIGIN)).await;
    assert_eq!(refusal(next(&mut node).await), RefusalCode::UnknownOrigin, "forgotten work");
    assert!(!f.ran.exists());
}

#[tokio::test]
async fn fr_x8_an_unregistered_name_and_node_work_are_refused() {
    let f = fixture("exit 0", ApprovalDecision::AllowOnce);
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    let mut node = open(&f.clis, call_work("not-registered", &[], None, &ORIGIN)).await;
    assert_eq!(refusal(next(&mut node).await), RefusalCode::NotFound);

    let exec = Work {
        kind: Some(wire::work::Kind::Exec(ExecStart {
            program: Some(exec_start::Program::Shell("true".into())),
            ..ExecStart::default()
        })),
        ..Work::default()
    };
    let mut node = open(&f.clis, exec).await;
    assert_eq!(refusal(next(&mut node).await), RefusalCode::WrongDirection);
    assert!(!f.ran.exists());
}

/// Reads stdout until the scripted CLI has printed its pid.
async fn pid_of(node: &mut NodeSide) -> i32 {
    loop {
        match next(node).await.and_then(|o| o.kind) {
            Some(output::Kind::Exec(WireEvent { kind: Some(exec_event::Kind::Stdout(out)) })) => {
                if let Some(pid) = String::from_utf8_lossy(&out.data).lines().next().and_then(|l| l.trim().parse().ok()) {
                    return pid;
                }
            }
            Some(output::Kind::Exec(_)) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

async fn assert_gone(pid: i32) {
    for _ in 0..50 {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the server-side process {pid} outlived the call");
}

#[tokio::test]
async fn fr_x8_cancel_or_a_lost_stream_ends_the_server_process() {
    // Cancel: the node's shim was interrupted or its terminal closed.
    let f = fixture("echo $$\nexec sleep 60", ApprovalDecision::Deny);
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &ORIGIN)).await;
    let pid = pid_of(&mut node).await;
    wire::write_frame(&mut node.writer, &Input { kind: Some(input::Kind::Cancel(wire::Cancel {})) }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), node.served).await.expect("the call ends on cancel").unwrap();
    assert_gone(pid).await;

    // A lost stream: the next output cannot be delivered, and the call ends with it.
    let f = fixture("echo $$\nwhile :; do echo tick; sleep 0.1; done", ApprovalDecision::Deny);
    set(&f, AccessChange::Default { mode: AccessMode::Allow });
    let mut node = open(&f.clis, call_work("ember-test-tool", &[], None, &ORIGIN)).await;
    let pid = pid_of(&mut node).await;
    let NodeSide { reader, writer, served } = node;
    drop((reader, writer));
    tokio::time::timeout(Duration::from_secs(10), served).await.expect("the call ends with its stream").unwrap();
    assert_gone(pid).await;
}

#[tokio::test]
async fn fr_x8_commands_lists_the_registered_names_for_node_work() {
    let f = fixture("exit 0", ApprovalDecision::Deny);
    assert_eq!(f.clis.commands().unwrap(), vec!["ember-test-tool".to_string()]);
    let _ = &f.dir;
}

#[tokio::test]
async fn fr_x8_a_session_asks_the_person_and_an_answer_resolves_the_server_approval() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let rec = store.create_session("alpha", AgentKind::Scripted, "/work", None, "Ask").unwrap();
    let sessions = Sessions::new(store.clone(), Vec::new());
    let asking = {
        let sessions = sessions.clone();
        let id = rec.id.clone();
        tokio::spawn(async move { sessions.ask(&id, "gh", serde_json::json!({"command": "gh"})).await })
    };
    let approval_id = loop {
        let asked = store.events_after(&rec.id, 0).unwrap().into_iter().find_map(|e| match e.event {
            crate::events::AgentEvent::ApprovalRequested { approval_id, tool, needs_person, .. } => {
                assert_eq!(tool, "gh");
                assert!(needs_person, "no automatic mode answers a server CLI approval");
                Some(approval_id)
            }
            _ => None,
        });
        if let Some(id) = asked {
            break id;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(sessions.answer("another-session", &approval_id, ApprovalDecision::AllowOnce).await.is_err());
    sessions.answer(&rec.id, &approval_id, ApprovalDecision::Deny).await.unwrap();
    let decision = tokio::time::timeout(Duration::from_secs(5), asking).await.unwrap().unwrap().unwrap();
    assert_eq!(decision, ApprovalDecision::Deny);
    let resolved = store.events_after(&rec.id, 0).unwrap().into_iter().any(|e| {
        matches!(e.event, crate::events::AgentEvent::ApprovalResolved { approval_id: ref id, decision: ApprovalDecision::Deny } if *id == approval_id)
    });
    assert!(resolved, "the answer is in the transcript");
}

#[tokio::test]
async fn fr_x8_a_call_that_hangs_up_while_asking_withdraws_the_approval() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let rec = store.create_session("alpha", AgentKind::Scripted, "/work", None, "Ask").unwrap();
    let sessions = Sessions::new(store.clone(), Vec::new());
    let waited = tokio::time::timeout(Duration::from_millis(200), sessions.ask(&rec.id, "gh", serde_json::json!({}))).await;
    assert!(waited.is_err(), "nobody answered");
    let withdrawn = store
        .events_after(&rec.id, 0)
        .unwrap()
        .into_iter()
        .any(|e| matches!(e.event, crate::events::AgentEvent::PromptWithdrawn { .. }));
    assert!(withdrawn, "the dropped wait withdraws its approval");
}
