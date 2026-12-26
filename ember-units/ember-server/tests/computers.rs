//! Computers registry and switching a session between computers (FR-X3, FR-S7 v0), against the
//! scripted agent and fake nodes: no network, no agent CLI. Computers are registered by peer id
//! (FR-X9h) on a server with an in-memory transport that the fakes never dial.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use ember_network::node_proto::Health;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerAddr, SecretKey};
use ember_platform::types::EnvInfo;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::computers::{
    self, observations::FileState, Computer, ComputerError, Computers, Connector, NodeApi, Registry, LOCAL,
};
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::session::{NewSession, Sessions};
use ember_server::store::{SessionRecord, Store};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tower::ServiceExt;

// ---------------------------------------------------------------------------------------------
// Fakes

fn env_for(host: &str) -> EnvInfo {
    EnvInfo {
        os: "linux".into(),
        os_version: Some(format!("{host}-os 1.0")),
        kernel: Some("6.12".into()),
        arch: "aarch64".into(),
        hostname: host.into(),
        user: Some("me".into()),
        home: Some(format!("/home/{host}").into()),
        shell: Some("/bin/zsh".into()),
        roots: vec![format!("/home/{host}").into()],
        toolchains: BTreeMap::new(),
    }
}

/// A transport dialer on a network of its own: registration needs a transport (FR-X9h); the
/// fakes answer every call, so nothing is dialed.
fn dialer() -> Dialer {
    Dialer::new(MemNetwork::new().transport())
}

/// A fresh peer id to register a computer by.
fn peer() -> PeerAddr {
    PeerAddr::new(SecretKey::generate().peer_id())
}

/// A node that answers from memory; computers named with "down" are unreachable.
struct FakeNode {
    up: bool,
    env: EnvInfo,
}

#[async_trait]
impl NodeApi for FakeNode {
    async fn health(&self) -> anyhow::Result<Health> {
        anyhow::ensure!(self.up, "connection refused");
        Ok(Health { ok: true, version: "test".into(), ..Default::default() })
    }

    async fn env(&self) -> anyhow::Result<EnvInfo> {
        Ok(self.env.clone())
    }
}

fn fake_connector() -> Connector {
    Arc::new(|c: Option<&Computer>| -> anyhow::Result<Arc<dyn NodeApi>> {
        Ok(match c {
            None => Arc::new(FakeNode { up: true, env: env_for("server") }),
            Some(c) => Arc::new(FakeNode { up: !c.name.contains("down"), env: env_for(&c.name) }),
        })
    })
}

/// The scripted agent, recording every start request.
struct Capturing {
    starts: Arc<Mutex<Vec<StartRequest>>>,
}

#[async_trait]
impl AgentAdapter for Capturing {
    fn kind(&self) -> AgentKind {
        AgentKind::Scripted
    }

    async fn detect(&self) -> Detected {
        ScriptedAdapter.detect().await
    }

    async fn start(
        &self,
        req: StartRequest,
        events: mpsc::Sender<AgentEvent>,
    ) -> anyhow::Result<Box<dyn AgentRun>> {
        self.starts.lock().unwrap().push(req.clone());
        ScriptedAdapter.start(req, events).await
    }
}

struct Fixture {
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
    starts: Arc<Mutex<Vec<StartRequest>>>,
}

fn fixture() -> Fixture {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(Capturing { starts: starts.clone() })];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), adapters);
    let computers = Computers::with_transport(
        Registry::new(store),
        fake_connector(),
        Some("/opt/ember/bin/ember-exec".into()),
        Some(dialer()),
    );
    computers.install(&sessions);
    Fixture { sessions, computers, starts }
}

fn new_session(s: &Sessions) -> String {
    s.create(NewSession {
        project: "acme".into(),
        agent: AgentKind::Scripted,
        cwd: std::env::temp_dir(),
        model: None,
        title: "t".into(),
        chat_mode: ember_server::store::ChatMode::Agent,
    })
    .unwrap()
    .id
}

async fn wait_status(s: &Sessions, id: &str, want: SessionStatus) {
    for _ in 0..400 {
        if s.store().session(id).unwrap().unwrap().status == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("session {id} never reached {want:?}");
}

/// One full scripted turn: send, approve, finish. Returns the events it stored.
async fn turn(s: &Arc<Sessions>, id: &str, text: &str) -> Vec<AgentEvent> {
    let before = s.store().session(id).unwrap().unwrap().last_seq;
    s.send(id, text).await.unwrap();
    wait_status(s, id, SessionStatus::WaitingForApproval).await;
    let approval = s
        .store()
        .events_after(id, before)
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|e| match e.event {
            AgentEvent::ApprovalRequested { approval_id, .. } => Some(approval_id),
            _ => None,
        })
        .unwrap();
    s.answer(id, &approval, ApprovalDecision::AllowOnce).await.unwrap();
    wait_status(s, id, SessionStatus::Finished).await;
    s.store().events_after(id, before).unwrap().into_iter().map(|e| e.event).collect()
}

fn assistant_text(events: &[AgentEvent]) -> String {
    events
        .iter()
        .find_map(|e| match e {
            AgentEvent::AssistantMessage { text } => Some(text.clone()),
            _ => None,
        })
        .unwrap()
}

// Hash responses are keyed by computer name and path. An absent response simulates a read failure.
struct HashNode {
    name: String,
    states: Arc<BTreeMap<(String, String), FileState>>,
    calls: Arc<Mutex<Vec<(String, String)>>>,
}

#[async_trait]
impl NodeApi for HashNode {
    async fn health(&self) -> anyhow::Result<Health> {
        Ok(Health { ok: true, version: "test".into(), ..Default::default() })
    }

    async fn env(&self) -> anyhow::Result<EnvInfo> {
        Ok(env_for(&self.name))
    }

    async fn file_state(&self, path: &str) -> anyhow::Result<FileState> {
        self.calls.lock().unwrap().push((self.name.clone(), path.into()));
        self.states.get(&(self.name.clone(), path.into())).cloned()
            .ok_or_else(|| anyhow::anyhow!("hash failed"))
    }
}

/// The calls a hash fixture recorded.
type Calls = Arc<Mutex<Vec<(String, String)>>>;

fn hash_fixture(states: BTreeMap<(String, String), FileState>) -> (Fixture, Calls) {
    let states = Arc::new(states);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let connector: Connector = Arc::new(move |c: Option<&Computer>| {
        Ok(Arc::new(HashNode {
            name: c.map(|c| c.name.as_str()).unwrap_or("server").into(),
            states: states.clone(),
            calls: recorded.clone(),
        }) as Arc<dyn NodeApi>)
    });
    let starts = Arc::new(Mutex::new(Vec::new()));
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(Capturing { starts: starts.clone() })];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), adapters);
    let computers = Computers::with_transport(Registry::new(store), connector, None, Some(dialer()));
    computers.install(&sessions);
    (Fixture { sessions, computers, starts }, calls)
}

fn observe(s: &Sessions, id: &str, tool: &str, input: Value) {
    s.record_event(id, &AgentEvent::ToolCall {
        call_id: format!("call-{tool}"), name: tool.into(), input,
    }).unwrap();
}

#[tokio::test]
async fn fr_s7_switch_compares_observed_files_and_delivers_notice() {
    let mut states = BTreeMap::new();
    for (computer, path, hash) in [
        ("alpha", "/same", "same"), ("beta", "/same", "same"),
        ("alpha", "/different", "old"), ("beta", "/different", "new"),
        ("alpha", "/missing", "old"), ("alpha", "/failed", "old"),
    ] {
        states.insert((computer.into(), path.into()), FileState::Hash(hash.into()));
    }
    states.insert(("beta".into(), "/missing".into()), FileState::Missing);
    let (f, calls) = hash_fixture(states);
    let (s, c) = (&f.sessions, &f.computers);
    let a = c.register("alpha", &peer()).unwrap();
    let b = c.register("beta", &peer()).unwrap();
    let id = new_session(s);
    c.switch(s, &id, &a.id).await.unwrap();
    turn(s, &id, "hello").await;
    observe(s, &id, "Read", json!({"file_path": "/same"}));
    observe(s, &id, "Edit", json!({"file_path": "/different"}));
    observe(s, &id, "Write", json!({"file_path": "/missing"}));
    observe(s, &id, "NotebookEdit", json!({"notebook_path": "/failed"}));
    observe(s, &id, "Bash", json!({"file_path": "/ignored"}));

    let notice = c.switch(s, &id, &b.id).await.unwrap().notice.unwrap();
    assert!(notice.contains("moved from \"alpha\""), "{notice}");
    for path in ["/different", "/missing", "/failed"] {
        assert!(notice.contains(path), "{notice}");
    }
    assert!(!notice.contains("/same") && !notice.contains("/ignored"), "{notice}");
    assert!(notice.contains("other 1 file(s)"), "{notice}");
    let mut actual = calls.lock().unwrap().clone();
    actual.sort();
    let mut expected: Vec<_> = ["alpha", "beta"].iter().flat_map(|computer| {
        ["/same", "/different", "/missing", "/failed"].iter()
            .map(move |path| (computer.to_string(), path.to_string()))
    }).collect();
    expected.sort();
    assert_eq!(actual, expected);
    let events = turn(s, &id, "continue").await;
    assert!(events.contains(&AgentEvent::SystemNotice { text: notice.clone() }));
    assert_eq!(assistant_text(&events), format!("echo: {notice}\n\ncontinue"));
    assert!(!c.current(s, &id).unwrap().notice_pending);
}

#[tokio::test]
async fn fr_s7_pending_notice_uses_general_fallback_without_hashing_again() {
    let mut states = BTreeMap::new();
    for computer in ["alpha", "beta", "gamma"] {
        states.insert((computer.into(), "/same".into()), FileState::Hash("same".into()));
    }
    let (f, calls) = hash_fixture(states);
    let (s, c) = (&f.sessions, &f.computers);
    let a = c.register("alpha", &peer()).unwrap();
    let b = c.register("beta", &peer()).unwrap();
    let g = c.register("gamma", &peer()).unwrap();
    let id = new_session(s);
    c.switch(s, &id, &a.id).await.unwrap();
    turn(s, &id, "hello").await;
    observe(s, &id, "MultiEdit", json!({"file_path": "/same"}));
    let first = c.switch(s, &id, &b.id).await.unwrap().notice.unwrap();
    assert!(first.contains("need no re-read"), "{first}");
    calls.lock().unwrap().clear();
    let notice = c.switch(s, &id, &g.id).await.unwrap().notice.unwrap();
    assert_eq!(notice, computers::switch_notice("alpha", "gamma"));
    assert!(calls.lock().unwrap().is_empty());
    let events = turn(s, &id, "continue").await;
    assert_eq!(assistant_text(&events), format!("echo: {notice}\n\ncontinue"));
}

// ---------------------------------------------------------------------------------------------
// Switching

#[tokio::test]
async fn switch_replaces_environment_and_injects_the_notice_once() {
    let f = fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let mac = c.register("mac", &peer()).unwrap();
    let id = new_session(s);

    // Before any message: implicit local, no instructions at start.
    let cur = c.current(s, &id).unwrap();
    assert!(cur.implicit);
    assert_eq!(cur.computer.id, LOCAL);

    // A session that never ran gets the computer but no notice.
    let out = c.switch(s, &id, &pi.id).await.unwrap();
    assert!(out.changed);
    assert_eq!(out.notice, None);
    assert!(out.env_description.contains("\"pi\" (hostname pi)"));

    let first = turn(s, &id, "hello").await;
    assert!(!first.iter().any(|e| matches!(e, AgentEvent::SystemNotice { .. })));
    assert_eq!(assistant_text(&first), "echo: hello");
    {
        let starts = f.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        let instr = starts[0].instructions.as_deref().unwrap();
        assert!(instr.contains("\"pi\" (hostname pi)"), "{instr}");
        assert!(starts[0].env.contains(&("EMBER_COMPUTER_ID".to_string(), pi.id.clone())));
        // The scripted agent is neither Claude Code nor Codex: no shim, no remote executor.
        assert!(starts[0].remote.is_none());
        assert!(!starts[0].env.iter().any(|(k, _)| k == "CLAUDE_CODE_SHELL_PREFIX"));
    }
    assert!(s.is_live(&id).await);

    // Switch: the agent is released and a notice waits for the next message.
    let out = c.switch(s, &id, &mac.id).await.unwrap();
    assert!(out.changed);
    assert_eq!(out.previous.id, pi.id);
    assert_eq!(out.computer.id, mac.id);
    let notice = out.notice.clone().expect("notice for a session that already ran");
    assert!(notice.contains("now working on \"mac\" (moved from \"pi\")"), "{notice}");
    assert!(!s.is_live(&id).await, "agent released so the next start uses the new computer");
    let cur = c.current(s, &id).unwrap();
    assert_eq!(cur.computer.id, mac.id);
    assert!(cur.notice_pending);

    let second = turn(s, &id, "again").await;
    // Stored: the notice, then the user's own words, separately.
    let pos = second.iter().position(|e| matches!(e, AgentEvent::SystemNotice { .. })).unwrap();
    assert_eq!(second[pos], AgentEvent::SystemNotice { text: notice.clone() });
    assert_eq!(second[pos + 1], AgentEvent::UserMessage { text: "again".into() });
    // The agent received the notice in front of the message.
    assert_eq!(assistant_text(&second), format!("echo: {notice}\n\nagain"));
    {
        let starts = f.starts.lock().unwrap();
        assert_eq!(starts.len(), 2);
        // Native resume, with the environment block replaced (not appended).
        assert!(starts[1].resume_native_id.is_some());
        let instr = starts[1].instructions.as_deref().unwrap();
        assert!(instr.contains("\"mac\" (hostname mac)"), "{instr}");
        assert!(!instr.contains("hostname pi"), "{instr}");
        assert_eq!(instr.matches("# Current computer").count(), 1);
    }

    // Delivered once.
    let third = turn(s, &id, "third").await;
    assert!(!third.iter().any(|e| matches!(e, AgentEvent::SystemNotice { .. })));
    assert_eq!(assistant_text(&third), "echo: third");
    assert!(!c.current(s, &id).unwrap().notice_pending);

    // Switching to where it already is changes nothing.
    let out = c.switch(s, &id, &mac.id).await.unwrap();
    assert!(!out.changed);
    assert_eq!(out.notice, None);
    assert!(s.is_live(&id).await);

    // Back to this server: described too, with a notice.
    let out = c.switch(s, &id, LOCAL).await.unwrap();
    assert!(out.env_description.contains("\"this server\" (hostname server)"));
    assert!(out.notice.unwrap().contains("now working on \"this server\" (moved from \"mac\")"));
}

#[tokio::test]
async fn chained_switches_before_a_message_keep_the_computer_the_agent_observed() {
    let f = fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let a = c.register("alpha", &peer()).unwrap();
    let b = c.register("beta", &peer()).unwrap();
    let g = c.register("gamma", &peer()).unwrap();
    let id = new_session(s);
    c.switch(s, &id, &a.id).await.unwrap();
    turn(s, &id, "hello").await;

    // A -> B -> C with no message between: the agent last observed A.
    c.switch(s, &id, &b.id).await.unwrap();
    let out = c.switch(s, &id, &g.id).await.unwrap();
    let notice = out.notice.expect("notice kept");
    assert!(notice.contains("now working on \"gamma\" (moved from \"alpha\")"), "{notice}");
    let ev = turn(s, &id, "go").await;
    assert_eq!(assistant_text(&ev), format!("echo: {notice}\n\ngo"));
    let instr = f.starts.lock().unwrap().last().unwrap().instructions.clone().unwrap();
    assert!(instr.contains("hostname gamma") && !instr.contains("hostname alpha"), "{instr}");

    // C -> A -> C with no message between: what it observed is valid again, no notice.
    c.switch(s, &id, &a.id).await.unwrap();
    assert!(c.current(s, &id).unwrap().notice_pending);
    let out = c.switch(s, &id, &g.id).await.unwrap();
    assert_eq!(out.notice, None);
    assert!(!c.current(s, &id).unwrap().notice_pending);
}

#[tokio::test]
async fn switch_is_refused_mid_turn_unreachable_or_unknown() {
    let f = fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let down = c.register("down", &peer()).unwrap();
    let id = new_session(s);

    s.send(&id, "hello").await.unwrap();
    wait_status(s, &id, SessionStatus::WaitingForApproval).await;
    assert!(matches!(c.switch(s, &id, &pi.id).await, Err(ComputerError::Busy(_))));
    s.answer(&id, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    wait_status(s, &id, SessionStatus::Finished).await;

    let err = c.switch(s, &id, &down.id).await.unwrap_err();
    assert!(matches!(&err, ComputerError::Unreachable(name, msg) if name == "down" && msg.contains("refused")), "{err:?}");
    assert!(c.current(s, &id).unwrap().implicit, "a failed switch changes nothing");
    assert!(s.is_live(&id).await, "and keeps the agent");

    assert!(matches!(c.switch(s, &id, "nope").await, Err(ComputerError::NotFound(_))));
    assert!(matches!(c.switch(s, "no-session", &pi.id).await, Err(ComputerError::SessionNotFound(_))));

    c.switch(s, &id, &pi.id).await.unwrap();
    assert!(matches!(c.remove(&pi.id), Err(ComputerError::InUse(_, 1))));
    assert!(matches!(c.remove(LOCAL), Err(ComputerError::BadRequest(_))));
    c.remove(&down.id).unwrap();
    assert!(matches!(c.remove(&down.id), Err(ComputerError::NotFound(_))));
}

#[tokio::test]
async fn registration_is_validated() {
    let f = fixture();
    let c = &f.computers;
    // FR-X9h: at most MAX_ADDRS transport addresses.
    let mut many = peer();
    many.direct = (0..=computers::MAX_ADDRS as u16).map(|p| std::net::SocketAddr::from(([10, 0, 0, 1], 7000 + p))).collect();
    assert!(matches!(c.register("pi", &many), Err(ComputerError::BadRequest(_))));
    assert!(matches!(c.register("local", &peer()), Err(ComputerError::BadRequest(_))));
    assert!(matches!(c.register("  ", &peer()), Err(ComputerError::BadRequest(_))));
    c.register("pi", &peer()).unwrap();
    assert!(matches!(c.register("pi", &peer()), Err(ComputerError::BadRequest(_))));
    // Without a transport no computer can be registered.
    let none = Computers::new(Registry::open_in_memory().unwrap(), fake_connector());
    assert!(matches!(none.register("pi", &peer()), Err(ComputerError::BadRequest(_))));
}

// ---------------------------------------------------------------------------------------------
// Start configuration per agent

fn record(id: &str, agent: AgentKind) -> SessionRecord {
    SessionRecord {
        id: id.into(),
        project: "acme".into(),
        agent,
        agent_unknown: false,
        cwd: "/home/pi/proj".into(),
        model: None,
        native_id: None,
        status: SessionStatus::Idle,
        title: "t".into(),
        created_at: 0,
        updated_at: 0,
        last_seq: 0,
        account_id: None,
        account_reason: None,
        pinned: false,
        archived: false,
        chat_mode: ember_server::store::ChatMode::Agent,
        resumed: false,
    }
}

#[tokio::test]
async fn fr_x9i_claude_code_on_a_node_gets_the_shim_and_the_bridge_but_no_node_credentials() {
    let net = ember_network::transport::mem::MemNetwork::new();
    let node_dialer = ember_network::transport::Dialer::new(net.transport());
    let c = Computers::with_transport(
        Registry::open_in_memory().unwrap(),
        fake_connector(),
        Some("/opt/ember/bin/ember-exec".into()),
        Some(node_dialer),
    );
    let sockets = ember_platform::test_support::ScratchSocketDir::new();
    c.set_socket_dir(sockets.path().to_path_buf());
    let node = ember_network::transport::PeerAddr::new(net.transport().peer_id());
    let pi = c.register("pi", &node).unwrap();
    c.registry().set_session_computer("s-claude", &pi.id, Some(&env_for("pi")), None).unwrap();

    let mut req = StartRequest { cwd: "/home/pi/proj".into(), ..Default::default() };
    c.configure_start(&record("s-claude", AgentKind::ClaudeCode), &mut req).unwrap();
    let env: BTreeMap<_, _> = req.env.iter().cloned().collect();
    assert_eq!(env["CLAUDE_CODE_SHELL_PREFIX"], "/opt/ember/bin/ember-exec");
    assert!(env[computers::shim::ENV_BRIDGE].starts_with(&*sockets.path().join("agent").to_string_lossy()), "{env:?}");
    assert_eq!(env[computers::shim::ENV_SECRET].len(), computers::bridge::SECRET_LEN);
    assert_eq!(env[computers::shim::ENV_REMOTE_SHELL], "/bin/zsh");
    // No node URL or token reaches the shim (FR-X9i criterion 4).
    assert!(env.keys().all(|k| !k.contains("NODE_URL") && !k.contains("NODE_TOKEN")), "{env:?}");
    assert!(env.values().all(|v| v != "tok"), "{env:?}");
    // Each launch gets a secret of its own.
    let mut again = StartRequest::default();
    c.configure_start(&record("s-claude", AgentKind::ClaudeCode), &mut again).unwrap();
    let again: BTreeMap<_, _> = again.env.iter().cloned().collect();
    assert_ne!(again[computers::shim::ENV_SECRET], env[computers::shim::ENV_SECRET]);
    assert!(req.remote.is_none());
    // The environment block is an instructions hook, not part of configure_start.
    assert!(req.instructions.is_none());
    let instr = c.instructions(&record("s-claude", AgentKind::ClaudeCode)).unwrap().unwrap();
    assert!(instr.contains("hostname pi"), "{instr}");

    // Without a shim the start fails rather than silently running Bash on the server.
    let no_shim = Computers::with_transport(Registry::open_in_memory().unwrap(), fake_connector(), None, Some(dialer()));
    let pi2 = no_shim.register("pi", &peer()).unwrap();
    no_shim.registry().set_session_computer("s", &pi2.id, Some(&env_for("pi")), None).unwrap();
    let mut req = StartRequest::default();
    assert!(no_shim.configure_start(&record("s", AgentKind::ClaudeCode), &mut req).is_err());
}

#[tokio::test]
async fn codex_on_a_node_gets_a_loopback_exec_server() {
    let f = fixture();
    let c = &f.computers;
    let pi = c.register("pi", &peer()).unwrap();
    c.registry().set_session_computer("s-codex", &pi.id, Some(&env_for("pi")), None).unwrap();

    let mut req = StartRequest { cwd: "/home/pi/proj".into(), ..Default::default() };
    c.configure_start(&record("s-codex", AgentKind::Codex), &mut req).unwrap();
    let remote = req.remote.clone().unwrap();
    assert_eq!(remote.environment_id, format!("ember-{}", pi.id));
    assert!(remote.exec_server_url.starts_with("ws://127.0.0.1:"), "{}", remote.exec_server_url);
    assert!(!req.env.iter().any(|(k, _)| k == "CLAUDE_CODE_SHELL_PREFIX"));

    // Each launch gets a fresh executor of the session's own (FR-X9l), which replaces the
    // earlier one (`fr_x9l_each_codex_session_gets_an_executor_of_its_own_...`).
    let mut again = StartRequest::default();
    c.configure_start(&record("s-codex", AgentKind::Codex), &mut again).unwrap();
    let again = again.remote.unwrap();
    assert_eq!(again.environment_id, remote.environment_id);
    assert_ne!(again.exec_server_url, remote.exec_server_url);

    // On this server, or with no recorded computer, Codex's tools run on this server's node too
    // (FR-L18.11); a server without that node fails the start rather than letting codex run
    // them as its own child processes.
    c.registry().set_session_computer("s-local", LOCAL, Some(&env_for("server")), None).unwrap();
    let mut local = StartRequest::default();
    assert!(c.configure_start(&record("s-local", AgentKind::Codex), &mut local).is_err());
    let instr = c.instructions(&record("s-local", AgentKind::Codex)).unwrap().unwrap();
    assert!(instr.contains("\"this server\""), "{instr}");
    let mut none = StartRequest::default();
    assert!(c.configure_start(&record("s-none", AgentKind::Codex), &mut none).is_err());
    assert!(c.instructions(&record("s-none", AgentKind::Codex)).unwrap().is_none());
}

// ---------------------------------------------------------------------------------------------
// HTTP

async fn call(app: &axum::Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
    (status, value)
}

#[tokio::test]
async fn http_register_list_and_switch() {
    let f = fixture();
    let app = ember_server::api::router(f.sessions.clone())
        .merge(computers::api::router(f.computers.clone(), f.sessions.clone()));

    let (st, pi) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "pi", "peer": peer().peer.to_string() }))).await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(pi.get("token").is_none(), "token never returned: {pi}");
    let pi_id = pi["id"].as_str().unwrap().to_string();
    call(&app, Method::POST, "/api/computers", Some(json!({ "name": "down", "peer": peer().peer.to_string() }))).await;

    let (st, list) = call(&app, Method::GET, "/api/computers", None).await;
    assert_eq!(st, StatusCode::OK);
    let list = list.as_array().unwrap();
    assert_eq!(list[0]["id"], LOCAL);
    assert_eq!(list[0]["reachable"], true);
    let by_name = |n: &str| list.iter().find(|c| c["name"] == n).unwrap().clone();
    assert_eq!(by_name("pi")["reachable"], true);
    assert_eq!(by_name("down")["reachable"], false);
    let (_, unprobed) = call(&app, Method::GET, "/api/computers?probe=false", None).await;
    assert!(unprobed.as_array().unwrap().iter().all(|c| c["reachable"].is_null()));

    let (st, one) = call(&app, Method::GET, &format!("/api/computers/{pi_id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["env"]["hostname"], "pi");

    let id = new_session(&f.sessions);
    let (st, out) = call(&app, Method::PUT, &format!("/api/sessions/{id}/computer"), Some(json!({ "computer_id": pi_id }))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out["computer"]["name"], "pi");
    assert_eq!(out["changed"], true);
    let (_, cur) = call(&app, Method::GET, &format!("/api/sessions/{id}/computer"), None).await;
    assert_eq!(cur["computer"]["id"], pi_id.as_str());
    assert_eq!(cur["implicit"], false);

    let down_id = by_name("down")["id"].as_str().unwrap().to_string();
    let (st, _) = call(&app, Method::PUT, &format!("/api/sessions/{id}/computer"), Some(json!({ "computer_id": down_id }))).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    let (st, _) = call(&app, Method::DELETE, &format!("/api/computers/{pi_id}"), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = call(&app, Method::DELETE, &format!("/api/computers/{down_id}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = call(&app, Method::GET, "/api/sessions/nope/computer", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

fn api_app(f: &Fixture) -> axum::Router {
    ember_server::api::router(f.sessions.clone()).merge(computers::api::router(f.computers.clone(), f.sessions.clone()))
}

/// FR-X9h criterion 2: a registration without a peer id is refused with a typed error.
#[tokio::test]
async fn fr_x9h_registering_without_a_peer_id_is_400_peer_id_missing() {
    let f = fixture();
    let app = api_app(&f);
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "pi" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "peer_id_missing");
    assert!(body["error"].as_str().unwrap().contains("peer id"), "{body}");
    assert!(f.computers.registry().list().unwrap().is_empty());
}

/// FR-C2 (#1290): the refusals of a registration carry typed codes, which the client's add
/// sheet reads instead of the text: a peer id already registered, a name in use, a peer id that
/// is not a device key, and a server without the transport.
#[tokio::test]
async fn fr_c2_add_computer_refusals_carry_typed_codes() {
    let f = fixture();
    let app = api_app(&f);
    let pi = peer().peer.to_string();
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "pi", "peer": pi }))).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");

    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "pi two", "peer": pi }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "peer_already_registered", "{body}");

    let other = peer().peer.to_string();
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "pi", "peer": other }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "name_taken", "{body}");

    let (st, _) = call_raw(&app, "/api/computers", json!({ "name": "bad", "peer": "zz" })).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Another refusal keeps no code.
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": LOCAL, "peer": other }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.get("code").is_none(), "{body}");
    assert_eq!(f.computers.registry().list().unwrap().len(), 1);

    // A server with no transport reaches no computer.
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), Vec::new());
    let computers = Computers::with_transport(Registry::new(store), fake_connector(), Some("/opt/ember/bin/ember-exec".into()), None);
    let app = computers::api::router(computers, sessions);
    let (st, body) = call(&app, Method::POST, "/api/computers", Some(json!({ "name": "pi", "peer": other }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "transport_off", "{body}");
}

/// FR-X9h: there is no `url` field; a body that carries one is refused, with or without a peer.
#[tokio::test]
async fn fr_x9h_a_url_in_the_registration_is_refused() {
    let f = fixture();
    let app = api_app(&f);
    for body in [
        json!({ "name": "pi", "url": "http://pi:8741" }),
        json!({ "name": "pi", "url": "http://pi:8741", "peer": peer().peer.to_string() }),
    ] {
        let (st, _) = call_raw(&app, "/api/computers", body).await;
        assert!(st.is_client_error(), "{st}");
    }
    assert!(f.computers.registry().list().unwrap().is_empty());
}

/// FR-X9h: registration takes no token; a body that carries one is refused as an unknown field,
/// and the registry has no token column to put it in.
#[tokio::test]
async fn fr_x9h_a_token_in_the_registration_is_refused() {
    let f = fixture();
    let app = api_app(&f);
    let body = json!({ "name": "pi", "peer": peer().peer.to_string(), "token": "node-secret" });
    let (st, _) = call_raw(&app, "/api/computers", body).await;
    assert!(st.is_client_error(), "{st}");
    assert!(f.computers.registry().list().unwrap().is_empty());
}

/// FR-X9h: `addrs` are the node's transport addresses, dialed as `PeerAddr::direct`; the
/// address clients see is the IP of the first one (FR-L18), never a port.
#[tokio::test]
async fn fr_x9h_addrs_become_direct_dial_hints_and_the_client_address() {
    let f = fixture();
    let app = api_app(&f);
    let id = peer().peer.to_string();
    let (st, created) = call(
        &app,
        Method::POST,
        "/api/computers",
        Some(json!({ "name": "lan", "peer": id, "addrs": ["192.168.0.9:7000", "[fd00::9]:7000"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{created}");
    assert!(created.get("url").is_none() && created.get("token").is_none(), "{created}");
    let stored = f.computers.registry().get(created["id"].as_str().unwrap()).unwrap().unwrap();
    let addr = stored.peer.unwrap();
    assert_eq!(addr.peer.to_string(), id);
    assert_eq!(
        addr.direct,
        vec!["192.168.0.9:7000".parse::<std::net::SocketAddr>().unwrap(), "[fd00::9]:7000".parse().unwrap()]
    );
    let (_, list) = call(&app, Method::GET, "/api/computers?probe=false", None).await;
    let lan = list.as_array().unwrap().iter().find(|c| c["name"] == "lan").unwrap().clone();
    assert_eq!(lan["address"], json!({ "kind": "host", "host": "192.168.0.9" }));
    assert_eq!(lan["peer"], id.as_str());
    assert!(lan.get("url").is_none(), "{lan}");
    // With the colon a port always follows in JSON or an address: a random peer id can hold the digits.
    assert!(!lan.to_string().contains(":7000"), "{lan}");
}

/// FR-X9h: more than `MAX_ADDRS` transport addresses is a bad request.
#[tokio::test]
async fn fr_x9h_more_than_eight_addrs_is_400() {
    let f = fixture();
    let app = api_app(&f);
    let addrs: Vec<String> = (0..=computers::MAX_ADDRS).map(|i| format!("10.0.0.1:{}", 7000 + i)).collect();
    assert_eq!(addrs.len(), 9);
    let (st, body) = call(
        &app,
        Method::POST,
        "/api/computers",
        Some(json!({ "name": "many", "peer": peer().peer.to_string(), "addrs": addrs })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(f.computers.registry().list().unwrap().is_empty());
}

/// A POST whose answer may not be JSON (axum's rejection of an unknown field is plain text).
async fn call_raw(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------------------------------------
// Fallback to the main server (FR-X3, FR-S7, INTENT D20)

fn flaky_fixture() -> (Fixture, Arc<Mutex<Vec<String>>>) {
    let down: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let d = down.clone();
    let connector: Connector = Arc::new(move |c: Option<&Computer>| -> anyhow::Result<Arc<dyn NodeApi>> {
        Ok(match c {
            None => Arc::new(FakeNode { up: true, env: env_for("server") }),
            Some(c) => Arc::new(FakeNode { up: !d.lock().unwrap().contains(&c.name), env: env_for(&c.name) }),
        })
    });
    let starts = Arc::new(Mutex::new(Vec::new()));
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(Capturing { starts: starts.clone() })];
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), adapters);
    let computers = Computers::with_transport(Registry::new(store), connector, None, Some(dialer()));
    computers.install(&sessions);
    computers.set_debounce(1);
    (Fixture { sessions, computers, starts }, down)
}

#[tokio::test]
async fn fr_x3_disconnect_moves_to_main_server_with_a_moved_notice() {
    let (f, down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    c.designate(&id, Some(&pi.id)).unwrap();
    let out = c.reconcile(s, &id).await.unwrap().expect("moves onto the designated computer");
    assert_eq!(out.computer.id, pi.id);
    turn(s, &id, "hello").await;

    down.lock().unwrap().push("pi".into());
    let out = c.reconcile(s, &id).await.unwrap().expect("falls back");
    assert_eq!(out.computer.id, LOCAL);
    let notice = out.notice.expect("moved notice");
    assert!(notice.contains("now working on \"this server\" (moved from \"pi\")"), "{notice}");
    assert_eq!(c.current(s, &id).unwrap().computer.id, LOCAL);
    // Stays put while the computer stays down.
    assert!(c.reconcile(s, &id).await.unwrap().is_none());
}

// FR-T7 (#82): every move the watcher makes reaches the move listeners, marked as a fall back or
// not, and `placement` names the designated and the current computer.
#[tokio::test]
async fn fr_t7_move_listeners_hear_the_fall_back_and_the_return() {
    let (f, down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let heard: Arc<Mutex<Vec<(String, String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let h = heard.clone();
    c.on_move(Arc::new(move |out: &ember_server::computers::SwitchOutcome, fell_back: bool| {
        h.lock().unwrap().push((out.previous.name.clone(), out.computer.name.clone(), fell_back));
    }));
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    assert_eq!(c.placement(&id), (None, None));
    c.designate(&id, Some(&pi.id)).unwrap();
    c.reconcile(s, &id).await.unwrap().expect("moves onto the designated computer");
    assert_eq!(c.placement(&id), (Some(pi.id.clone()), Some(pi.id.clone())));
    turn(s, &id, "hello").await;

    down.lock().unwrap().push("pi".into());
    c.reconcile(s, &id).await.unwrap().expect("falls back");
    assert_eq!(c.placement(&id), (Some(pi.id.clone()), Some(LOCAL.to_string())));
    assert!(c.reconcile(s, &id).await.unwrap().is_none(), "no move, nothing heard");
    down.lock().unwrap().clear();
    c.reconcile(s, &id).await.unwrap().expect("returns");

    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 3, "{heard:?}");
    assert_eq!(heard[1], ("pi".to_string(), "this server".to_string(), true));
    assert_eq!(heard[2], ("this server".to_string(), "pi".to_string(), false));
    assert!(!heard[0].2, "moving onto the designated computer is not a fall back");
}

#[tokio::test]
async fn fr_x3_reconnect_moves_back_with_a_notice() {
    let (f, down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    c.designate(&id, Some(&pi.id)).unwrap();
    c.reconcile(s, &id).await.unwrap();
    turn(s, &id, "hello").await;
    down.lock().unwrap().push("pi".into());
    c.reconcile(s, &id).await.unwrap().unwrap();
    turn(s, &id, "on main").await;

    down.lock().unwrap().clear();
    let out = c.reconcile(s, &id).await.unwrap().expect("returns");
    assert_eq!(out.computer.id, pi.id);
    let notice = out.notice.expect("notice on return");
    assert!(notice.contains("now working on \"pi\" (moved from \"this server\")"), "{notice}");
    let ev = turn(s, &id, "back").await;
    assert_eq!(assistant_text(&ev), format!("echo: {notice}\n\nback"));
}

#[tokio::test]
async fn fr_s7_moved_notice_never_says_invalid() {
    let (f, down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    c.designate(&id, Some(&pi.id)).unwrap();
    c.reconcile(s, &id).await.unwrap();
    turn(s, &id, "hello").await;
    down.lock().unwrap().push("pi".into());
    let n1 = c.reconcile(s, &id).await.unwrap().unwrap().notice.unwrap();
    down.lock().unwrap().clear();
    turn(s, &id, "x").await;
    let n2 = c.reconcile(s, &id).await.unwrap().unwrap().notice.unwrap();
    for n in [n1, n2] {
        assert!(!n.to_lowercase().contains("invalid"), "{n}");
        assert!(n.contains("(moved"), "{n}");
    }
}

#[tokio::test]
async fn fr_x3_no_designated_computer_means_no_move() {
    let (f, down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    // Manually switched, never designated: losing the computer does not move the session.
    c.switch(s, &id, &pi.id).await.unwrap();
    down.lock().unwrap().push("pi".into());
    assert!(c.reconcile(s, &id).await.unwrap().is_none());
    assert_eq!(c.current(s, &id).unwrap().computer.id, pi.id);
}

#[tokio::test]
async fn fr_x3_short_blips_do_not_flap_the_session() {
    let (f, down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    c.set_debounce(2);
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    c.designate(&id, Some(&pi.id)).unwrap();
    assert!(c.reconcile(s, &id).await.unwrap().is_none(), "first sighting waits");
    assert!(c.reconcile(s, &id).await.unwrap().is_some());
    down.lock().unwrap().push("pi".into());
    assert!(c.reconcile(s, &id).await.unwrap().is_none(), "one failed probe is a blip");
    down.lock().unwrap().clear();
    assert!(c.reconcile(s, &id).await.unwrap().is_none());
    assert_eq!(c.current(s, &id).unwrap().computer.id, pi.id);
    down.lock().unwrap().push("pi".into());
    c.reconcile(s, &id).await.unwrap();
    assert!(c.reconcile(s, &id).await.unwrap().is_some(), "two in a row fall back");
}

#[tokio::test]
async fn fr_x3_current_computer_exposes_the_designated_computer() {
    let (f, _down) = flaky_fixture();
    let (s, c) = (&f.sessions, &f.computers);
    let pi = c.register("pi", &peer()).unwrap();
    let id = new_session(s);
    assert_eq!(c.current(s, &id).unwrap().designated_computer_id, None);
    c.designate(&id, Some(&pi.id)).unwrap();
    assert_eq!(c.current(s, &id).unwrap().designated_computer_id.as_deref(), Some(pi.id.as_str()));
}

#[test]
fn fr_x3_fallback_probes_and_interval_are_configurable() {
    assert_eq!(computers::parse_fallback(None, None), (2, 10));
    assert_eq!(computers::parse_fallback(Some("5"), Some("3")), (5, 3));
    assert_eq!(computers::parse_fallback(Some("0"), Some("x")), (2, 10), "invalid values keep the defaults");
}

/// FR-X7b: a switched session is listed under its computer, a session never switched is not
/// (it runs on `local`), and the switch is pushed as `session_computer`.
#[tokio::test]
async fn fr_x7b_a_switch_is_listed_in_placements_and_pushed() {
    let f = fixture();
    let app = computers::api::router(f.computers.clone(), f.sessions.clone());
    let pi = f.computers.register("pi", &peer()).unwrap();
    let moved = new_session(&f.sessions);
    let stays = new_session(&f.sessions);

    let (st, v) = call(&app, Method::GET, "/api/computers/placements", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v, json!({ "default": LOCAL, "sessions": {} }));

    let mut pushes = f.sessions.subscribe();
    f.computers.switch(&f.sessions, &moved, &pi.id).await.unwrap();
    let (_, v) = call(&app, Method::GET, "/api/computers/placements", None).await;
    assert_eq!(v["sessions"][moved.as_str()], pi.id.as_str());
    assert!(v["sessions"].get(stays.as_str()).is_none(), "{v}");

    let pushed: Vec<Value> = std::iter::from_fn(|| pushes.try_recv().ok())
        .map(|p| serde_json::to_value(p).unwrap())
        .filter(|p| p["type"] == "session_computer")
        .collect();
    assert_eq!(pushed, [json!({ "type": "session_computer", "session_id": moved, "computer_id": pi.id })]);
}

/// FR-X10a: a probed computer carries what its node announced; the fake node sends nothing, so
/// nothing is listed for it.
#[tokio::test]
async fn fr_x10a_a_probe_lists_no_announcement_the_node_did_not_send() {
    let f = fixture();
    let app = computers::api::router(f.computers.clone(), f.sessions.clone());
    f.computers.register("pi", &peer()).unwrap();
    let (_, list) = call(&app, Method::GET, "/api/computers", None).await;
    let pi = list.as_array().unwrap().iter().find(|c| c["name"] == "pi").unwrap().clone();
    assert_eq!(pi["reachable"], true);
    for key in ["os", "os_name", "os_version", "arch", "kinds"] {
        assert!(pi.get(key).is_none(), "{key} in {pi}");
    }
}

/// Whether something accepts TCP connections at the `ws://host:port/...` of a Codex executor,
/// waiting up to two seconds for a stopped one to close its listener.
async fn executor_listening(url: &str, expect: bool) -> bool {
    let addr = url.trim_start_matches("ws://").split('/').next().unwrap().to_string();
    for _ in 0..40 {
        let up = tokio::net::TcpStream::connect(&addr).await.is_ok();
        if up == expect {
            return up;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    !expect
}

#[tokio::test]
async fn fr_x9l_each_codex_session_gets_an_executor_of_its_own_which_its_next_launch_or_the_computers_removal_stops() {
    let net = MemNetwork::new();
    let c = Computers::with_transport(
        Registry::open_in_memory().unwrap(),
        fake_connector(),
        None,
        Some(Dialer::new(net.transport())),
    );
    let node = PeerAddr::new(net.transport().peer_id());
    let pi = c.register("pi", &node).unwrap();
    for s in ["s-a", "s-b"] {
        c.registry().set_session_computer(s, &pi.id, Some(&env_for("pi")), None).unwrap();
    }
    let launch = |session: &str| {
        let mut req = StartRequest::default();
        c.configure_start(&record(session, AgentKind::Codex), &mut req).unwrap();
        req.remote.expect("a Codex session on a node gets a remote executor").exec_server_url
    };
    let (a, b) = (launch("s-a"), launch("s-b"));
    assert_ne!(a, b, "two sessions on one computer get two executors");
    assert!(executor_listening(&a, true).await && executor_listening(&b, true).await);

    // The session's next launch replaces its executor; the other session's stays.
    let a2 = launch("s-a");
    assert_ne!(a2, a);
    assert!(!executor_listening(&a, false).await, "the replaced executor stopped");
    assert!(executor_listening(&a2, true).await && executor_listening(&b, true).await);

    // Removing the computer stops every executor that sends work to it. A computer sessions
    // still point at cannot be removed, so the links go first, in the registry only: that is
    // not a switch, so the executors are still running until the removal.
    for s in ["s-a", "s-b"] {
        c.registry().set_session_computer(s, LOCAL, None, None).unwrap();
    }
    assert!(executor_listening(&a2, true).await && executor_listening(&b, true).await);
    c.remove(&pi.id).unwrap();
    assert!(!executor_listening(&a2, false).await);
    assert!(!executor_listening(&b, false).await);
}
