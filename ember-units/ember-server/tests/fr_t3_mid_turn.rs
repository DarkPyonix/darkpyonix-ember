//! FR-T3 mid-turn delivery (#997): A2A messages to a busy session reach its running turn at the
//! next tool round where the harness takes input mid-turn, batched, and are marked delivered only
//! once the harness accepted them. The harness here is the scripted agent with a steer that
//! answers at the next tool round (the approval answer), as Claude Code folds a queued message in
//! between tool rounds. A harness without steering keeps turn-end batching
//! (`messages_to_a_busy_session_wait_for_the_turn_boundary` in `tests/a2a_flow.rs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, SessionStatus};
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tower::ServiceExt;

/// What the steering harness of every session does with a handed batch at the next tool round.
#[derive(Clone, Default)]
struct Harness {
    /// Runtime tokens by session id.
    tokens: Arc<Mutex<HashMap<String, String>>>,
    /// Every text handed to a running turn, in order.
    handed: Arc<Mutex<Vec<String>>>,
    /// Refuse instead of accepting.
    refuse: Arc<Mutex<bool>>,
}

#[async_trait]
impl AgentAdapter for Harness {
    fn kind(&self) -> AgentKind {
        AgentKind::Scripted
    }
    async fn detect(&self) -> Detected {
        ScriptedAdapter.detect().await
    }
    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        let env = |k: &str| req.env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        if let (Some(id), Some(token)) = (env("EMBER_SESSION_ID"), env("EMBER_RUNTIME_TOKEN")) {
            self.tokens.lock().unwrap().insert(id, token);
        }
        let inner = ScriptedAdapter.start(req, events.clone()).await?;
        Ok(Box::new(SteerRun { inner, harness: self.clone(), events, active: false, held: Vec::new() }))
    }
}

/// The scripted run, plus a steer answered at the next tool round.
struct SteerRun {
    inner: Box<dyn AgentRun>,
    harness: Harness,
    events: mpsc::Sender<AgentEvent>,
    /// A turn runs (the scripted turn ends inside `answer`).
    active: bool,
    /// The batches handed over and not answered yet, with their text.
    held: Vec<(String, oneshot::Sender<bool>)>,
}

#[async_trait]
impl AgentRun for SteerRun {
    async fn send(&mut self, text: &str) -> anyhow::Result<()> {
        self.active = true;
        self.inner.send(text).await
    }
    async fn steer(&mut self, text: &str) -> anyhow::Result<Option<oneshot::Receiver<bool>>> {
        if !self.active {
            return Ok(None);
        }
        self.harness.handed.lock().unwrap().push(text.to_string());
        let (tx, rx) = oneshot::channel();
        self.held.push((text.to_string(), tx));
        Ok(Some(rx))
    }
    async fn answer(&mut self, approval_id: &str, decision: ApprovalDecision) -> anyhow::Result<()> {
        // The tool round: the held batches are taken in (or refused) before the turn goes on.
        let accept = !*self.harness.refuse.lock().unwrap();
        for (text, tx) in self.held.drain(..) {
            // An accepted batch enters the session's events before the turn goes on and ends.
            if accept {
                self.events.send(AgentEvent::UserMessage { text }).await?;
            }
            let _ = tx.send(accept);
        }
        let r = self.inner.answer(approval_id, decision).await;
        self.active = false;
        r
    }
    async fn interrupt(&mut self) -> anyhow::Result<()> {
        self.inner.interrupt().await
    }
    async fn shutdown(&mut self) -> anyhow::Result<()> {
        self.inner.shutdown().await
    }
}

struct World {
    sessions: Arc<Sessions>,
    a2a: Arc<A2a>,
    harness: Harness,
    app: Router,
}

fn world() -> World {
    let harness = Harness::default();
    let sessions = Sessions::new(
        Arc::new(Store::open_in_memory().unwrap()),
        vec![Arc::new(harness.clone()) as Arc<dyn AgentAdapter>],
    );
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), A2aConfig::new("http://127.0.0.1:1"));
    a2a.install();
    let app = ember_server::api::router(sessions.clone()).merge(ember_server::a2a::api::router(a2a.clone()));
    World { sessions, a2a, harness, app }
}

fn new_session(s: &Sessions, title: &str) -> String {
    s.create(NewSession {
        project: "acme".into(),
        agent: AgentKind::Scripted,
        cwd: std::env::temp_dir(),
        model: None,
        title: title.into(),
        chat_mode: ember_server::store::ChatMode::Agent,
    })
    .unwrap()
    .id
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

async fn wait_status(s: &Sessions, id: &str, want: SessionStatus) {
    wait_for(&format!("{id} to be {want:?}"), || s.store().session(id).unwrap().unwrap().status == want).await;
}

fn user_messages(s: &Sessions, id: &str) -> Vec<String> {
    s.store()
        .events_after(id, 0)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.event {
            AgentEvent::UserMessage { text } => Some(text),
            _ => None,
        })
        .collect()
}

async fn send(w: &World, from: &str, to: &str, text: &str) -> Value {
    let token = w.harness.tokens.lock().unwrap().get(from).cloned().expect("sender started");
    let req = Request::builder()
        .method("POST")
        .uri("/api/a2a/messages")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({ "to": to, "text": text }).to_string()))
        .unwrap();
    let res = w.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn delivered(w: &World, id: &str) -> bool {
    w.a2a.store().message(id).unwrap().is_some_and(|m| m.delivered_at.is_some())
}

/// Two sessions, both in the middle of a turn waiting on an approval.
async fn busy_pair(w: &World) -> (String, String) {
    let a = new_session(&w.sessions, "alpha");
    let b = new_session(&w.sessions, "beta");
    w.sessions.send(&a, "start").await.unwrap();
    wait_status(&w.sessions, &a, SessionStatus::WaitingForApproval).await;
    w.sessions.send(&b, "busy work").await.unwrap();
    wait_status(&w.sessions, &b, SessionStatus::WaitingForApproval).await;
    (a, b)
}

#[tokio::test]
async fn fr_t3_mid_turn_messages_reach_a_steerable_turn_batched() {
    let w = world();
    let (a, b) = busy_pair(&w).await;

    // The first message is handed to the running turn at once, but is not delivered yet.
    let r1 = send(&w, &a, &b, "first").await;
    assert_eq!(r1["status"], "queued");
    let id1 = r1["id"].as_str().unwrap().to_string();
    wait_for("the first batch handed over", || w.harness.handed.lock().unwrap().len() == 1).await;
    assert!(w.harness.handed.lock().unwrap()[0].contains("first"));
    assert!(w.harness.handed.lock().unwrap()[0].contains(&id1));
    assert!(!delivered(&w, &id1));
    assert_eq!(user_messages(&w.sessions, &b), vec!["busy work".to_string()]);

    // While that batch waits for the tool round, more queue and are not handed over.
    let id2 = send(&w, &a, &b, "second").await["id"].as_str().unwrap().to_string();
    let id3 = send(&w, &a, &b, "third").await["id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.harness.handed.lock().unwrap().len(), 1);

    // The tool round takes the first batch in: it is delivered and recorded in the session once.
    w.sessions.answer(&b, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    wait_for("first delivered", || delivered(&w, &id1)).await;
    wait_for("first recorded", || user_messages(&w.sessions, &b).iter().any(|m| m.contains(&id1))).await;

    // The two that queued meanwhile follow together in one text.
    wait_for("second and third delivered", || delivered(&w, &id2) && delivered(&w, &id3)).await;
    let got = user_messages(&w.sessions, &b);
    assert_eq!(got.iter().filter(|m| m.contains(&id1)).count(), 1);
    let both: Vec<&String> = got.iter().filter(|m| m.contains(&id2)).collect();
    assert_eq!(both.len(), 1);
    assert!(both[0].contains(&id3), "second and third batched: {got:?}");
    assert!(w.a2a.store().pending_for(&b).unwrap().is_empty());
    // The first batch was recorded inside its turn: the follow-up found the session between turns
    // and started one, which now waits on its approval.
    let first = got.iter().position(|m| m.contains(&id1)).unwrap();
    let follow_up = got.iter().position(|m| m.contains(&id2)).unwrap();
    assert!(first < follow_up, "{got:?}");
    wait_status(&w.sessions, &b, SessionStatus::WaitingForApproval).await;
}

#[tokio::test]
async fn fr_t3_mid_turn_refused_batch_waits_for_the_turn_end() {
    let w = world();
    let (a, b) = busy_pair(&w).await;
    *w.harness.refuse.lock().unwrap() = true;

    let id = send(&w, &a, &b, "first").await["id"].as_str().unwrap().to_string();
    wait_for("the batch handed over", || w.harness.handed.lock().unwrap().len() == 1).await;
    w.sessions.answer(&b, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();

    // Refused at the tool round: it stays queued and the turn end delivers it as a new turn.
    wait_for("turn-end delivery", || delivered(&w, &id)).await;
    wait_for("recorded", || user_messages(&w.sessions, &b).len() == 2).await;
    let got = user_messages(&w.sessions, &b);
    assert_eq!(got.iter().filter(|m| m.contains(&id)).count(), 1, "{got:?}");
    assert!(got[1].contains("first"));
    wait_status(&w.sessions, &b, SessionStatus::WaitingForApproval).await;
}
