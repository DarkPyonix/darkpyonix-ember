//! FR-X4 (#1285): a node job started for a session is followed by the server and its end is
//! reported into that session. A fake node (job work and `NodeEvents` of FR-X9m, in memory) stands
//! in for each computer, so no other unit is named (FR-D1); a puppet agent ends each turn at once,
//! or holds it open on `hold` until the test releases it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use ember_network::work::client::WorkClient;
use ember_network::work::{
    input, job_info, job_start, node_event, output, refused, work as kind, Argv, ExitStatus, Inputs, JobDetail, JobFinished, JobInfo,
    JobInfoList, JobStart, JobState, NodeDescription, NodeEvent, Output, Outputs, RefusalCode, Work, WorkHandler,
};
use ember_server::a2a::report::ReportTimes;
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus, TurnOutcome};
use ember_server::jobs::{JobComputers, JobTimes, SessionJobs};
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use futures::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, watch, Notify};
use tower::ServiceExt;

// ---------------------------------------------------------------------------------------------
// The fake node.

#[derive(Default)]
struct NodeState {
    boot: String,
    jobs: Vec<JobInfo>,
    tails: HashMap<String, String>,
    events: Vec<NodeEvent>,
    started: Vec<JobStart>,
    afters: Vec<u64>,
    /// The `boot_id` each subscription named, in order.
    boots: Vec<Option<String>>,
    /// `std::env::consts::OS` of the node, as its description gives it.
    os: String,
    next_id: u32,
}

struct NodeInner {
    state: Mutex<NodeState>,
    live: broadcast::Sender<NodeEvent>,
    ends: watch::Sender<u64>,
    refuse_events: std::sync::atomic::AtomicBool,
}

#[derive(Clone)]
struct FakeNode(Arc<NodeInner>);

fn out(kind: output::Kind) -> Output {
    Output { kind: Some(kind) }
}

impl FakeNode {
    fn new() -> FakeNode {
        let state = NodeState { boot: "boot-1".into(), os: "linux".into(), ..Default::default() };
        FakeNode(Arc::new(NodeInner {
            state: Mutex::new(state),
            live: broadcast::channel(256).0,
            ends: watch::channel(0).0,
            refuse_events: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    fn push_event(&self, st: &mut NodeState, kind: node_event::Kind) {
        let seq = st.events.iter().filter(|e| e.boot_id == st.boot).count() as u64 + 1;
        let event = NodeEvent { seq, boot_id: st.boot.clone(), kind: Some(kind) };
        st.events.push(event.clone());
        let _ = self.0.live.send(event);
    }

    /// Ends job `id` with an exit code or a signal and the given output.
    fn finish(&self, id: &str, code: Option<i32>, signal: Option<i32>, tail: &str) {
        let mut st = self.0.state.lock().unwrap();
        let job = st.jobs.iter_mut().find(|j| j.id == id).expect("a job of this node");
        job.state = if signal.is_some() { JobState::Signaled } else { JobState::Exited } as i32;
        job.exit = Some(ExitStatus { code, signal });
        job.pid = None;
        job.finished_ms = Some(job.started_ms + 3_000);
        job.output_bytes = tail.len() as u64;
        let info = job.clone();
        st.tails.insert(id.to_string(), tail.to_string());
        self.push_event(&mut st, node_event::Kind::JobFinished(JobFinished { job: Some(info), tail: tail.into() }));
    }

    /// Ends every live `NodeEvents` stream (a lost link, or a subscriber that fell behind).
    fn end_streams(&self) {
        self.0.ends.send_modify(|g| *g += 1);
    }

    /// A node restart: its jobs end with it, and `seq` counts from 1 under a new boot id.
    fn restart(&self) {
        {
            let mut st = self.0.state.lock().unwrap();
            st.boot = format!("{}-again", st.boot);
            st.jobs.clear();
            st.tails.clear();
        }
        self.end_streams();
    }

    /// While set, the node answers no job list, job read or event subscription (a link that is
    /// down), so nothing can be learnt about its jobs.
    fn refuse_events(&self, refuse: bool) {
        self.0.refuse_events.store(refuse, std::sync::atomic::Ordering::SeqCst);
    }

    fn set_os(&self, os: &str) {
        self.0.state.lock().unwrap().os = os.to_string();
    }

    fn boots(&self) -> Vec<Option<String>> {
        self.0.state.lock().unwrap().boots.clone()
    }

    fn afters(&self) -> Vec<u64> {
        self.0.state.lock().unwrap().afters.clone()
    }

    fn started(&self) -> Vec<JobStart> {
        self.0.state.lock().unwrap().started.clone()
    }

    fn last_seq(&self) -> u64 {
        let st = self.0.state.lock().unwrap();
        st.events.iter().filter(|e| e.boot_id == st.boot).map(|e| e.seq).max().unwrap_or(0)
    }

    fn start_job(&self, start: JobStart) -> Output {
        if start.cwd == "/forbidden" {
            return refused(RefusalCode::ForbiddenPath, "outside the allowed roots");
        }
        let mut st = self.0.state.lock().unwrap();
        st.next_id += 1;
        let program = match start.program.clone() {
            Some(job_start::Program::Shell(s)) => Some(job_info::Program::Shell(s)),
            Some(job_start::Program::Argv(Argv { args })) => Some(job_info::Program::Argv(Argv { args })),
            None => return refused(RefusalCode::BadRequest, "no program"),
        };
        let info = JobInfo {
            id: format!("job-{}", st.next_id),
            label: start.label.clone(),
            program,
            cwd: start.cwd.clone(),
            pid: Some(4242),
            state: JobState::Running as i32,
            started_ms: 1_000_000,
            ..Default::default()
        };
        st.jobs.push(info.clone());
        st.started.push(start);
        self.push_event(&mut st, node_event::Kind::JobStarted(info.clone()));
        out(output::Kind::Job(info))
    }

    /// `NodeEvents` as FR-X9m says: an `after` counted in another run starts at the first event.
    async fn events(self, after: u64, boot_id: Option<String>, mut inputs: Inputs, mut outputs: Outputs) {
        let mut live = self.0.live.subscribe();
        let mut ends = self.0.ends.subscribe();
        let (after, history): (u64, Vec<NodeEvent>) = {
            let mut st = self.0.state.lock().unwrap();
            st.afters.push(after);
            st.boots.push(boot_id.clone());
            let after = match boot_id {
                Some(b) if b != st.boot => 0,
                _ => after,
            };
            (after, st.events.iter().filter(|e| e.boot_id == st.boot && e.seq > after).cloned().collect())
        };
        let mut last = after;
        for e in history {
            last = e.seq;
            if outputs.send(&out(output::Kind::NodeEvent(e))).await.is_err() {
                return;
            }
        }
        loop {
            tokio::select! {
                e = live.recv() => match e {
                    Ok(e) if e.seq > last => {
                        last = e.seq;
                        if outputs.send(&out(output::Kind::NodeEvent(e))).await.is_err() {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => return,
                },
                _ = ends.changed() => return,
                given = inputs.recv() => match given {
                    Some(Ok(i)) if !matches!(i.kind, Some(input::Kind::Cancel(_))) => {}
                    _ => return,
                },
            }
        }
    }
}

impl WorkHandler for FakeNode {
    fn handle(&self, work: Work, inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        let node = self.clone();
        Box::pin(async move {
            let cut_off = node.0.refuse_events.load(std::sync::atomic::Ordering::SeqCst);
            let answer = match work.kind {
                Some(kind::Kind::JobList(_) | kind::Kind::JobGet(_) | kind::Kind::NodeEvents(_)) if cut_off => {
                    refused(RefusalCode::Internal, "the node is cut off")
                }
                Some(kind::Kind::JobStart(start)) => node.start_job(start),
                Some(kind::Kind::JobList(_)) => {
                    let jobs = node.0.state.lock().unwrap().jobs.clone();
                    out(output::Kind::JobList(JobInfoList { jobs }))
                }
                Some(kind::Kind::JobGet(get)) => {
                    let st = node.0.state.lock().unwrap();
                    match st.jobs.iter().find(|j| j.id == get.id) {
                        Some(job) => {
                            let tail = st.tails.get(&get.id).cloned().unwrap_or_default();
                            out(output::Kind::JobDetail(JobDetail { job: Some(job.clone()), tail }))
                        }
                        None => refused(RefusalCode::NotFound, "no such job"),
                    }
                }
                Some(kind::Kind::NodeEvents(n)) => return node.events(n.after, n.boot_id, inputs, outputs).await,
                Some(kind::Kind::Describe(_)) => {
                    let os = node.0.state.lock().unwrap().os.clone();
                    out(output::Kind::Description(NodeDescription { versions: vec!["ember.work.v1".into()], os, ..Default::default() }))
                }
                _ => refused(RefusalCode::UnknownKind, "not a job kind"),
            };
            let _ = outputs.send(&answer).await;
        })
    }
}

/// The computers of a test: each id is a fake node; sessions are on `pi-a` unless moved.
#[derive(Default)]
struct FakeComputers {
    nodes: Mutex<HashMap<String, FakeNode>>,
    current: Mutex<HashMap<String, String>>,
    removed: Mutex<HashSet<String>>,
    down: std::sync::atomic::AtomicBool,
}

impl FakeComputers {
    fn node(&self, id: &str) -> FakeNode {
        self.nodes.lock().unwrap().entry(id.to_string()).or_insert_with(FakeNode::new).clone()
    }

    fn move_session(&self, session: &str, computer: &str) {
        self.current.lock().unwrap().insert(session.to_string(), computer.to_string());
    }
}

impl JobComputers for FakeComputers {
    fn current(&self, session_id: &str) -> Result<(String, String), String> {
        let id = self.current.lock().unwrap().get(session_id).cloned().unwrap_or_else(|| "pi-a".into());
        let name = format!("{id} box");
        Ok((id, name))
    }

    fn work(&self, computer_id: &str) -> Result<Option<WorkClient>, String> {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("the server is down".into());
        }
        if self.removed.lock().unwrap().contains(computer_id) {
            return Ok(None);
        }
        Ok(Some(WorkClient::in_process(Arc::new(self.node(computer_id)))))
    }
}

// ---------------------------------------------------------------------------------------------
// The puppet agent.

#[derive(Clone, Default)]
struct Puppet {
    starts: Arc<Mutex<HashMap<String, StartRequest>>>,
    release: Arc<Notify>,
}

struct PuppetRun {
    events: mpsc::Sender<AgentEvent>,
    release: Arc<Notify>,
}

#[async_trait]
impl AgentAdapter for Puppet {
    fn kind(&self) -> AgentKind {
        AgentKind::Scripted
    }
    async fn detect(&self) -> Detected {
        Detected { kind: AgentKind::Scripted, installed: true, version: Some("puppet".into()) }
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        let id = req.env.iter().find(|(k, _)| k == "EMBER_SESSION_ID").map(|(_, v)| v.clone()).unwrap_or_default();
        self.starts.lock().unwrap().insert(id, req);
        events.send(AgentEvent::NativeSession { native_id: uuid::Uuid::new_v4().to_string() }).await?;
        Ok(Box::new(PuppetRun { events, release: self.release.clone() }))
    }
}

impl Puppet {
    fn token(&self, session: &str) -> Option<String> {
        let seen = self.starts.lock().unwrap();
        seen.get(session)?.env.iter().find(|(k, _)| k == "EMBER_RUNTIME_TOKEN").map(|(_, v)| v.clone())
    }
}

#[async_trait]
impl AgentRun for PuppetRun {
    async fn send(&mut self, text: &str) -> anyhow::Result<()> {
        let ev = self.events.clone();
        if text.lines().last().unwrap_or("").trim() == "hold" {
            let release = self.release.clone();
            tokio::spawn(async move {
                release.notified().await;
                let _ = ev.send(AgentEvent::AssistantMessage { text: "released".into() }).await;
                let _ = ev.send(AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }).await;
            });
            return Ok(());
        }
        ev.send(AgentEvent::AssistantMessage { text: "ok".into() }).await?;
        ev.send(AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }).await?;
        Ok(())
    }

    async fn answer(&mut self, _approval_id: &str, _decision: ApprovalDecision) -> anyhow::Result<()> {
        Ok(())
    }

    async fn interrupt(&mut self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn shutdown(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// The world.

struct World {
    sessions: Arc<Sessions>,
    a2a: Arc<A2a>,
    jobs: Arc<SessionJobs>,
    computers: Arc<FakeComputers>,
    agents: Puppet,
    app: Router,
}

const SETTLE: Duration = Duration::from_millis(100);

fn fast() -> JobTimes {
    JobTimes { reconcile: Duration::from_secs(30), retry: Duration::from_millis(50) }
}

fn world_on(store: Arc<Store>, a2a_store: A2aStore, computers: Arc<FakeComputers>, times: JobTimes) -> World {
    let agents = Puppet::default();
    let sessions = Sessions::new(store, vec![Arc::new(agents.clone()) as Arc<dyn AgentAdapter>]);
    let mut config = A2aConfig::new("http://127.0.0.1:1");
    config.reports = ReportTimes { settle: SETTLE, batch: SETTLE, stall: Duration::from_secs(600), stall_check: Duration::from_secs(60) };
    let a2a = A2a::new(sessions.clone(), a2a_store, config);
    a2a.install();
    let jobs = SessionJobs::new(a2a.clone(), sessions.clone(), computers.clone(), times);
    jobs.start();
    let app = ember_server::api::router(sessions.clone())
        .merge(ember_server::jobs::api::router(jobs.clone(), a2a.clone()))
        .merge(ember_server::a2a::api::router(a2a.clone()));
    World { sessions, a2a, jobs, computers, agents, app }
}

fn world() -> World {
    world_on(Arc::new(Store::open_in_memory().unwrap()), A2aStore::open_in_memory().unwrap(), Arc::default(), fast())
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn status(w: &World, id: &str) -> SessionStatus {
    w.sessions.store().session(id).unwrap().unwrap().status
}

/// A started session between turns, so its agent holds a runtime token.
async fn session(w: &World, title: &str) -> String {
    let id = w
        .sessions
        .create(NewSession {
            project: "acme".into(),
            agent: AgentKind::Scripted,
            cwd: std::env::temp_dir(),
            model: None,
            title: title.into(),
            chat_mode: ember_server::store::ChatMode::Agent,
        })
        .unwrap()
        .id;
    w.sessions.send(&id, "start").await.unwrap();
    wait_for("the first turn", || status(w, &id) == SessionStatus::Finished).await;
    id
}

/// The job reports delivered into `id` so far.
fn job_reports(w: &World, id: &str) -> Vec<String> {
    w.sessions
        .store()
        .events_after(id, 0)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.event {
            AgentEvent::UserMessage { text } => Some(text),
            _ => None,
        })
        .flat_map(|m| m.split("\n\n---\n\n").map(String::from).collect::<Vec<_>>())
        .filter(|p| p.starts_with("[ember a2a] Job report "))
        .collect()
}

async fn call(w: &World, token: Option<&str>, method: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri("/api/a2a/jobs");
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = w.app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (st, if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() })
}

/// Starts `command` for `session` through the agent route; answers the job id.
async fn start_job(w: &World, session: &str, body: Value) -> String {
    let token = w.agents.token(session).expect("the session's runtime token");
    let (st, v) = call(w, Some(&token), "POST", Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v["id"].as_str().unwrap().to_string()
}

/// Waits until `computer` has a live subscription (its `NodeEvents` count grew past `before`).
async fn subscribed(w: &World, computer: &str, before: usize) {
    let node = w.computers.node(computer);
    wait_for("a node event subscription", || node.afters().len() > before).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
}

// ---------------------------------------------------------------------------------------------
// The tests.

// FR-X4 (1): a job started through the route on the session's computer and finished there is
// reported into the idle session once, with its exit status, label and tail; the turn it wakes
// sends no report back to the job (a job is not a delegator, FR-T8).
#[tokio::test]
async fn fr_x4_a_finished_job_is_reported_into_its_session_once() {
    let w = world();
    let s = session(&w, "builder").await;
    let job = start_job(&w, &s, json!({ "command": "make all", "cwd": "build", "label": "nightly" })).await;
    let node = w.computers.node("pi-a");
    let started = node.started();
    assert_eq!(started.len(), 1);
    let build_dir = std::env::temp_dir().join("build").to_string_lossy().into_owned();
    assert_eq!((started[0].cwd.as_str(), started[0].label.as_deref()), (build_dir.as_str(), Some("nightly")));
    assert!(matches!(&started[0].program, Some(job_start::Program::Shell(c)) if c == "make all"));
    let token = w.agents.token(&s).unwrap();
    let (st, listed) = call(&w, Some(&token), "GET", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(listed[0]["id"], json!(job));
    assert_eq!(listed[0]["computer"], json!("pi-a"));
    assert!(listed[0]["reported_at"].is_null(), "{listed}");

    subscribed(&w, "pi-a", 0).await;
    node.finish(&job, Some(3), None, "compiling\nerror: boom\n");
    wait_for("the job report", || !job_reports(&w, &s).is_empty()).await;
    tokio::time::sleep(SETTLE * 5).await;
    let got = job_reports(&w, &s);
    assert_eq!(got.len(), 1, "{got:?}");
    let r = &got[0];
    for part in [
        "No reply is needed",
        &format!("Job {job} on computer pi-a box exited with status 3.\n"),
        "Label: nightly\n",
        "Command: make all\n",
        &format!("Directory: {build_dir}\n"),
        "Ran for: 3 s\n",
        "error: boom",
    ] {
        assert!(r.contains(part), "{part:?} missing: {r}");
    }
    let (_, listed) = call(&w, Some(&token), "GET", None).await;
    assert!(listed[0]["reported_at"].is_i64(), "{listed}");
    wait_for("the woken turn to end", || status(&w, &s) == SessionStatus::Finished).await;
    tokio::time::sleep(SETTLE * 4).await;
    assert!(w.a2a.store().pending_for(&format!("job:pi-a:{job}")).unwrap().is_empty(), "a report went to the job");
    assert!(w.a2a.store().open_jobs("pi-a").unwrap().is_empty());
}

// FR-X4 (2): the job belongs to the computer it started on: after the session moves to B, the end
// of the job on A is still reported.
#[tokio::test]
async fn fr_x4_the_report_follows_the_job_not_the_session_computer() {
    let w = world();
    let s = session(&w, "mover").await;
    let job = start_job(&w, &s, json!({ "argv": ["cargo", "build", "--release"] })).await;
    subscribed(&w, "pi-a", 0).await;
    w.computers.move_session(&s, "pi-b");
    w.computers.node("pi-a").finish(&job, Some(0), None, "Finished release\n");
    wait_for("the job report", || !job_reports(&w, &s).is_empty()).await;
    let r = &job_reports(&w, &s)[0];
    assert!(r.contains(&format!("Job {job} on computer pi-a box exited with status 0.")), "{r}");
    assert!(r.contains("Command: cargo build --release"), "{r}");
    assert!(w.computers.node("pi-b").started().is_empty());
}

// FR-X4 (3): a busy session gets the report at its turn end, not in the middle of the turn.
#[tokio::test]
async fn fr_x4_a_busy_session_gets_the_report_at_its_turn_end() {
    let w = world();
    let s = session(&w, "busy").await;
    let job = start_job(&w, &s, json!({ "command": "sleep 100" })).await;
    subscribed(&w, "pi-a", 0).await;
    w.sessions.send(&s, "hold").await.unwrap();
    wait_for("the held turn", || status(&w, &s) == SessionStatus::Running).await;
    w.computers.node("pi-a").finish(&job, None, Some(15), "");
    wait_for("the queued report", || !w.a2a.store().pending_for(&s).unwrap().is_empty()).await;
    tokio::time::sleep(SETTLE).await;
    assert!(job_reports(&w, &s).is_empty(), "delivered mid-turn");
    w.agents.release.notify_one();
    wait_for("the report after the turn end", || !job_reports(&w, &s).is_empty()).await;
    let r = &job_reports(&w, &s)[0];
    assert!(r.contains("was ended by signal 15") && r.contains("Output: none kept"), "{r}");
}

// FR-X4 (4): a job that finishes while the event stream is down is reported after the server
// subscribes again, and it subscribes from the last `seq` it handled.
#[tokio::test]
async fn fr_x4_a_dropped_event_stream_is_followed_again_from_the_last_seq() {
    let w = world();
    let s = session(&w, "dropped").await;
    let job = start_job(&w, &s, json!({ "command": "make test" })).await;
    let node = w.computers.node("pi-a");
    subscribed(&w, "pi-a", 0).await;
    let handled = node.last_seq();
    wait_for("the start event to be handled", || {
        w.a2a.store().job_event_offset("pi-a").unwrap().map(|(_, s)| s) == Some(handled)
    })
    .await;
    node.refuse_events(true);
    node.end_streams();
    tokio::time::sleep(Duration::from_millis(150)).await;
    node.finish(&job, Some(1), None, "1 failed\n");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(job_reports(&w, &s).is_empty(), "reported while the stream was down");
    let before = node.afters().len();
    node.refuse_events(false);
    wait_for("the job report", || !job_reports(&w, &s).is_empty()).await;
    let afters = node.afters();
    assert!(afters.len() > before, "{afters:?}");
    assert_eq!(*afters.last().unwrap(), handled, "subscribed again from the last seq handled: {afters:?}");
    assert!(job_reports(&w, &s)[0].contains("exited with status 1"), "{:?}", job_reports(&w, &s));
}

// FR-X4 (5): a job that finished while the server was down is reported after the restart, from
// the node's job list, once.
#[tokio::test]
async fn fr_x4_a_job_finished_during_a_server_restart_is_reported_after_it() {
    let dir = tempfile::Builder::new().prefix("fr-x4-").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = dir.path().join("ember.db");
    let nodes = Arc::new(FakeComputers::default());
    let first = world_on(Arc::new(Store::open(&db).unwrap()), A2aStore::open(&db).unwrap(), nodes.clone(), fast());
    let s = session(&first, "survivor").await;
    let job = start_job(&first, &s, json!({ "command": "./deploy.sh" })).await;
    subscribed(&first, "pi-a", 0).await;
    // The first server goes away: its follower can no longer reach anything.
    nodes.down.store(true, std::sync::atomic::Ordering::SeqCst);
    nodes.node("pi-a").end_streams();
    tokio::time::sleep(Duration::from_millis(100)).await;
    nodes.node("pi-a").finish(&job, Some(0), None, "deployed\n");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(job_reports(&first, &s).is_empty());

    let up = Arc::new(FakeComputers::default());
    up.nodes.lock().unwrap().insert("pi-a".into(), nodes.node("pi-a"));
    let second = world_on(Arc::new(Store::open(&db).unwrap()), A2aStore::open(&db).unwrap(), up, fast());
    wait_for("the report after the restart", || !job_reports(&second, &s).is_empty()).await;
    tokio::time::sleep(SETTLE * 3).await;
    let got = job_reports(&second, &s);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains(&format!("Job {job} on computer pi-a box exited with status 0.")) && got[0].contains("deployed"), "{}", got[0]);
    assert_eq!(second.jobs.list(&s).unwrap().len(), 1);
}

// FR-X4 (6): a job the node no longer lists (its node restarted) is reported lost.
#[tokio::test]
async fn fr_x4_a_job_the_node_no_longer_has_is_reported_lost() {
    let w = world();
    let s = session(&w, "lost").await;
    let job = start_job(&w, &s, json!({ "command": "make" })).await;
    subscribed(&w, "pi-a", 0).await;
    w.computers.node("pi-a").restart();
    wait_for("the lost report", || !job_reports(&w, &s).is_empty()).await;
    let r = &job_reports(&w, &s)[0];
    assert!(r.contains(&format!("Job {job} on computer pi-a box is lost: the computer no longer has this job")), "{r}");
}

// FR-X4 (6): the unreported jobs of a removed computer are reported lost.
#[tokio::test]
async fn fr_x4_the_jobs_of_a_removed_computer_are_reported_lost() {
    let w = world();
    let s = session(&w, "removed").await;
    let job = start_job(&w, &s, json!({ "command": "make" })).await;
    subscribed(&w, "pi-a", 0).await;
    w.computers.removed.lock().unwrap().insert("pi-a".into());
    w.computers.node("pi-a").end_streams();
    wait_for("the lost report", || !job_reports(&w, &s).is_empty()).await;
    let r = &job_reports(&w, &s)[0];
    assert!(r.contains(&format!("Job {job} on computer pi-a box is lost: the computer was removed from Ember")), "{r}");
}

// FR-X4 (7): the route's refusals.
#[tokio::test]
async fn fr_x4_job_start_refusals() {
    let w = world();
    let s = session(&w, "refused").await;
    let token = w.agents.token(&s).unwrap();
    let (st, v) = call(&w, None, "POST", Some(json!({ "command": "make" }))).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("unauthorized")));
    let (st, _) = call(&w, Some("ember_rt_wrong"), "GET", None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    for body in [json!({}), json!({ "command": "  " }), json!({ "argv": [] }), json!({ "command": "a", "argv": ["b"] })] {
        let (st, v) = call(&w, Some(&token), "POST", Some(body.clone())).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")), "{body}");
    }
    let (st, v) = call(&w, Some(&token), "POST", Some(json!({ "command": "make", "cwd": "/forbidden" }))).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{v}");
    assert!(w.jobs.list(&s).unwrap().is_empty(), "a refused job is not recorded");
}

// FR-X4 (4a): after a node restart, a job of the new run whose end has a seq below the stored one
// is reported once and at once: the subscription names the stored boot_id, so the restarted node
// starts at its first event. The reconcile interval is 30 s here, so a report through it would
// time out.
#[tokio::test]
async fn fr_x4_a_node_restart_with_a_new_boot_id_is_followed_from_its_first_event() {
    let w = world();
    let s = session(&w, "restarted").await;
    let node = w.computers.node("pi-a");
    let first = start_job(&w, &s, json!({ "command": "make one" })).await;
    let second = start_job(&w, &s, json!({ "command": "make two" })).await;
    subscribed(&w, "pi-a", 0).await;
    node.finish(&first, Some(0), None, "one\n");
    wait_for("the first report", || job_reports(&w, &s).len() == 1).await;
    wait_for("seq 3 of the first run to be stored", || {
        w.a2a.store().job_event_offset("pi-a").unwrap() == Some(("boot-1".into(), 3))
    })
    .await;

    // The node restarts: the second job ends with the old run and is reported lost.
    node.restart();
    wait_for("the lost report", || job_reports(&w, &s).iter().any(|r| r.contains(&format!("Job {second} ")) && r.contains("is lost"))).await;

    // With no open job left the follower ends; the next job starts a new one, which subscribes
    // from the stored boot-1 seq 3. The new run's job starts at seq 1 and ends at seq 2, both below.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = node.afters().len();
    let third = start_job(&w, &s, json!({ "command": "make three" })).await;
    subscribed(&w, "pi-a", before).await;
    assert_eq!(node.afters().last(), Some(&3));
    assert_eq!(node.boots().last().cloned().flatten().as_deref(), Some("boot-1"), "the subscription names the stored run");
    wait_for("the new run's first event to be handled", || {
        w.a2a.store().job_event_offset("pi-a").unwrap() == Some(("boot-1-again".into(), 1))
    })
    .await;
    node.finish(&third, Some(7), None, "three\n");
    assert_eq!(node.last_seq(), 2);
    wait_for("the third report", || job_reports(&w, &s).iter().any(|r| r.contains(&format!("Job {third} ")))).await;
    tokio::time::sleep(SETTLE * 4).await;
    let got = job_reports(&w, &s);
    assert_eq!(got.iter().filter(|r| r.contains(&format!("Job {third} "))).count(), 1, "{got:?}");
    assert!(got.iter().any(|r| r.contains(&format!("Job {third} on computer pi-a box exited with status 7."))), "{got:?}");
    assert_eq!(got.len(), 3, "{got:?}");
}

// FR-X4 (8): a Windows node's path is judged by the node's OS, not the server's: `C:\work` is sent
// unchanged and a relative directory is joined to the session directory with `\`.
#[tokio::test]
async fn fr_x4_a_windows_node_path_is_judged_by_the_node_os() {
    let w = world();
    let s = session(&w, "windows").await;
    w.computers.node("pi-w").set_os("windows");
    w.computers.move_session(&s, "pi-w");
    start_job(&w, &s, json!({ "command": "msbuild", "cwd": r"C:\work" })).await;
    start_job(&w, &s, json!({ "command": "msbuild", "cwd": "build" })).await;
    let started = w.computers.node("pi-w").started();
    assert_eq!(started[0].cwd, r"C:\work");
    let base = std::env::temp_dir().to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    assert_eq!(started[1].cwd, format!("{base}\\build"));
    assert!(w.computers.node("pi-a").started().is_empty());
    // Drive-relative paths are refused with the reason and start no job.
    let token = w.agents.token(&s).unwrap();
    for (cwd, reason) in [
        (r"\work", r"cwd \work names no drive; give C:\work or a relative path"),
        ("/work", "cwd /work names no drive; give C:/work or a relative path"),
        ("C:work", r"cwd C:work has a drive but no root; give C:\work or a relative path"),
    ] {
        let (st, v) = call(&w, Some(&token), "POST", Some(json!({ "command": "msbuild", "cwd": cwd }))).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")), "{cwd}: {v}");
        assert_eq!(v["error"].as_str(), Some(reason), "{cwd}");
    }
    assert_eq!(w.computers.node("pi-w").started().len(), 2, "a refused directory started a job");
    assert_eq!(w.jobs.list(&s).unwrap().len(), 2);
}
