//! Where the server's calls are made: a work client that carries a process hook
//! offers it every exec and terminal it starts, sends the work with the `server_clis` it answers,
//! and tells it when that process ended. A dialer hands the streams a node opens back on a
//! connection it dialed to the handler of that service.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerAddr, PeerId};
use ember_network::work::client::WorkClient;
use ember_network::work::{
    exec_event, input, node_event, output, work, ExecEvent, ExecStart, ExitStatus, Inputs, NodeEvent, Output, Outputs,
    ProcessHook, ProcessWork, RefusalCode, ServerClis, TermCreate, TermCreated, TermInfo, TermState, Work, WorkHandler,
};
use futures::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

const TERM: &str = "t1";

/// Records what it was offered and what ended; offers `gh` in `/work/app` for every work.
#[derive(Default)]
#[expect(clippy::type_complexity, reason = "one tuple per offer: work id, shell, working folder")]
struct Hook {
    offered: Mutex<Vec<(Vec<u8>, String, Option<String>)>>,
    ended: Mutex<Vec<Vec<u8>>>,
}

impl ProcessHook for Hook {
    fn offer(&self, work: &ProcessWork<'_>) -> Option<ServerClis> {
        self.offered.lock().unwrap().push((work.work_id.to_vec(), work.session.to_string(), work.project.map(str::to_owned)));
        Some(ServerClis { commands: vec!["gh".into()], project_root: "/work/app".into() })
    }

    fn ended(&self, work_id: &[u8]) {
        self.ended.lock().unwrap().push(work_id.to_vec());
    }
}

impl Hook {
    fn ends(&self) -> Vec<Vec<u8>> {
        self.ended.lock().unwrap().clone()
    }

    async fn wait_ended(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.ends().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the hook heard the end");
    }
}

/// A node that records the `server_clis` of each work: an exec of `refuse` is refused, any other
/// starts and exits when its stdin closes; a terminal is created (a key of `running` returns the
/// running one) and exits when `exit` is sent `true`.
struct Node {
    clis: Arc<Mutex<Vec<Option<ServerClis>>>>,
    exited: watch::Receiver<bool>,
}

fn out(kind: output::Kind) -> Output {
    Output { kind: Some(kind) }
}

fn term(state: TermState) -> TermInfo {
    TermInfo { id: TERM.into(), state: state as i32, ..Default::default() }
}

impl WorkHandler for Node {
    fn handle(&self, work: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        let clis = self.clis.clone();
        let mut exited = self.exited.clone();
        Box::pin(async move {
            match work.kind {
                Some(work::Kind::Exec(start)) => {
                    clis.lock().unwrap().push(start.server_clis.clone());
                    if start.cwd == "refuse" {
                        let _ = outputs.send(&ember_network::work::refused(RefusalCode::ForbiddenPath, "no")).await;
                        return;
                    }
                    let event = |kind| out(output::Kind::Exec(ExecEvent { kind: Some(kind) }));
                    let _ = outputs.send(&event(exec_event::Kind::Started(1))).await;
                    while let Some(Ok(given)) = inputs.recv().await {
                        if matches!(given.kind, Some(input::Kind::Exec(_))) {
                            break;
                        }
                    }
                    let _ = outputs.send(&event(exec_event::Kind::Exit(ExitStatus { code: Some(0), signal: None }))).await;
                }
                Some(work::Kind::TermCreate(create)) => {
                    clis.lock().unwrap().push(create.server_clis.clone());
                    let created = create.key.as_deref() != Some("running");
                    let answer = TermCreated { created, term: Some(term(TermState::Running)) };
                    let _ = outputs.send(&out(output::Kind::TermCreated(answer))).await;
                }
                Some(work::Kind::TermGet(_)) => {
                    let state = if *exited.borrow() { TermState::Exited } else { TermState::Running };
                    let _ = outputs.send(&out(output::Kind::Term(term(state)))).await;
                }
                Some(work::Kind::NodeEvents(_)) => {
                    let _ = exited.wait_for(|exited| *exited).await;
                    let event = NodeEvent { seq: 1, boot_id: "b".into(), kind: Some(node_event::Kind::TermFinished(term(TermState::Exited))) };
                    let _ = outputs.send(&out(output::Kind::NodeEvent(event))).await;
                    while inputs.recv().await.is_some() {}
                }
                _ => {
                    let _ = outputs.send(&ember_network::work::refused(RefusalCode::UnknownKind, "unknown")).await;
                }
            }
        })
    }
}

struct Fixture {
    hook: Arc<Hook>,
    clis: Arc<Mutex<Vec<Option<ServerClis>>>>,
    exit: watch::Sender<bool>,
    client: WorkClient,
}

fn fixture() -> Fixture {
    let hook = Arc::new(Hook::default());
    let clis = Arc::new(Mutex::new(Vec::new()));
    let (exit, exited) = watch::channel(false);
    let node = Node { clis: clis.clone(), exited };
    let client = WorkClient::in_process(Arc::new(node)).serving("agent", "s1").with_process_hook(hook.clone());
    Fixture { hook, clis, exit, client }
}

fn offered_clis() -> Option<ServerClis> {
    Some(ServerClis { commands: vec!["gh".into()], project_root: "/work/app".into() })
}

#[tokio::test]
async fn fr_x8_an_exec_goes_out_with_the_hooks_server_clis_and_its_end_is_told() {
    let f = fixture();
    let exec = f.client.exec(ExecStart { cwd: "/work/app".into(), ..Default::default() }).await.unwrap();
    let work_id = exec.work_id().to_vec();
    assert_eq!(f.hook.offered.lock().unwrap().clone(), vec![(work_id.clone(), "s1".to_string(), None)]);
    assert_eq!(f.clis.lock().unwrap().clone(), vec![offered_clis()]);
    assert!(f.hook.ends().is_empty(), "the exec still runs");

    let (sender, mut events) = exec.into_split();
    sender.close_stdin().await.unwrap();
    assert!(matches!(events.recv().await.unwrap(), Some(exec_event::Kind::Exit(_))));
    assert_eq!(f.hook.ends(), vec![work_id], "the exit ends the work");
    assert_eq!(events.recv().await.unwrap(), None);
    drop(events);
    assert_eq!(f.hook.ends().len(), 1, "told once");
}

#[tokio::test]
async fn fr_x8_an_exec_that_does_not_start_or_is_dropped_is_told_ended() {
    let f = fixture();
    assert!(f.client.exec(ExecStart { cwd: "refuse".into(), ..Default::default() }).await.is_err());
    assert_eq!(f.hook.ends().len(), 1, "a refused exec ran nothing");

    let exec = f.client.exec(ExecStart { cwd: "/work/app".into(), ..Default::default() }).await.unwrap();
    let work_id = exec.work_id().to_vec();
    drop(exec);
    assert_eq!(f.hook.ends()[1], work_id, "no one reads a dropped exec's end");
}

#[tokio::test]
async fn fr_x8_a_client_without_a_hook_sends_the_work_as_given() {
    let clis = Arc::new(Mutex::new(Vec::new()));
    let (_exit, exited) = watch::channel(false);
    let client = WorkClient::in_process(Arc::new(Node { clis: clis.clone(), exited }));
    let given = Some(ServerClis { commands: vec!["own".into()], project_root: "/p".into() });
    let exec = client.exec(ExecStart { cwd: "/p".into(), server_clis: given.clone(), ..Default::default() }).await.unwrap();
    drop(exec);
    assert_eq!(clis.lock().unwrap().clone(), vec![given]);
}

#[tokio::test]
async fn fr_x8_a_terminal_goes_out_with_the_hooks_server_clis_and_its_exit_is_told() {
    let f = fixture();
    let create = TermCreate { project: Some("alpha".into()), session: None, ..Default::default() };
    let created = f.client.term_create(create).await.unwrap();
    assert!(created.created);
    let (work_id, session, project) = f.hook.offered.lock().unwrap()[0].clone();
    assert_eq!((session.as_str(), project.as_deref()), ("s1", Some("alpha")), "the client's session, and the project");
    assert_eq!(f.clis.lock().unwrap().clone(), vec![offered_clis()]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.hook.ends().is_empty(), "the terminal still runs");

    f.exit.send(true).unwrap();
    f.hook.wait_ended(1).await;
    assert_eq!(f.hook.ends(), vec![work_id]);
}

#[tokio::test]
async fn fr_x8_a_terminals_own_session_is_its_origin_and_a_running_one_returned_ends_at_once() {
    let f = fixture();
    let create = TermCreate { session: Some("s2".into()), key: Some("running".into()), ..Default::default() };
    let created = f.client.term_create(create).await.unwrap();
    assert!(!created.created);
    assert_eq!(f.hook.offered.lock().unwrap()[0].1, "s2");
    assert_eq!(f.hook.ends().len(), 1, "a running terminal returned for its key started no process");
}

#[tokio::test]
async fn fr_x8_a_dialer_hands_the_streams_a_peer_opens_back_to_the_services_handler() {
    let net = MemNetwork::new();
    let (server, node) = (net.transport(), net.transport());
    let mut listener = node.listen("svc").unwrap();
    let dialer = Dialer::new(server);
    let (got, mut taken) = tokio::sync::mpsc::unbounded_channel::<(PeerId, Vec<u8>)>();
    dialer.accept_incoming(
        "svc",
        Arc::new(move |peer, stream| {
            let got = got.clone();
            tokio::spawn(async move {
                let (_send, mut recv) = stream.into_split();
                let mut bytes = vec![0u8; 5];
                recv.read_exact(&mut bytes).await.unwrap();
                got.send((peer, bytes)).unwrap();
            });
        }),
    );
    let dialed = dialer.connection(&PeerAddr::new(node.peer_id()), "svc").await.unwrap();
    let accepted = listener.accept().await.unwrap();
    let (mut send, _recv) = accepted.open_bi().await.unwrap().into_split();
    send.write_all(b"hello").await.unwrap();
    send.flush().await.unwrap();
    let (peer, bytes) = tokio::time::timeout(Duration::from_secs(5), taken.recv()).await.unwrap().unwrap();
    assert_eq!((peer, bytes.as_slice()), (node.peer_id(), b"hello".as_slice()));
    drop(dialed);
}
