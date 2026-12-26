//! SPEC FR-P8 (1), #1259: after a reboot (the server stopped without stopping its agents, and no
//! shim survived), the next server start relaunches every agent that was live, with its harness
//! and native resume id, mid-turn sessions first, at most 4 at a time; a turn cut off by the
//! reboot is stored as interrupted and not sent again; each relaunched session stores `Resumed`.
//! An agent stopped on purpose (`release`) and a session that never started are not relaunched.
//!
//! The reboot is modelled by dropping the first `Sessions` without releasing anything and opening
//! a second one on the same database with shims off (`recover_after_restart(None)`): no agent
//! survives. Not modelled: a real machine reboot (recorded by hand in #1259).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind, AgentRun, Detected, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, TurnOutcome};
use ember_server::session::{Sessions, RELAUNCH_AT_ONCE, RELAUNCH_RETRY_FIRST};
use ember_server::store::Store;
use tokio::sync::mpsc;

/// Every start, `(cwd, resume native id)`, in start order.
type Starts = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// The scripted agent, recording every start.
#[derive(Default)]
struct Recording {
    starts: Starts,
}

#[async_trait]
impl AgentAdapter for Recording {
    fn kind(&self) -> AgentKind {
        AgentKind::Scripted
    }

    async fn detect(&self) -> Detected {
        ScriptedAdapter.detect().await
    }

    async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
        self.starts.lock().unwrap().push((req.cwd.to_string_lossy().into_owned(), req.resume_native_id.clone()));
        ScriptedAdapter.start(req, events).await
    }
}

fn native(store: &Store, id: &str) -> String {
    store.session(id).unwrap().unwrap().native_id.expect("a native id")
}

fn events_of(store: &Store, id: &str) -> Vec<AgentEvent> {
    store.events_after(id, 0).unwrap().into_iter().map(|e| e.event).collect()
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The approval id the scripted agent asked for last in `id`.
fn pending_approval(store: &Store, id: &str) -> String {
    events_of(store, id)
        .into_iter()
        .rev()
        .find_map(|e| match e {
            AgentEvent::ApprovalRequested { approval_id, .. } => Some(approval_id),
            _ => None,
        })
        .expect("an approval was asked")
}

#[tokio::test]
async fn fr_p8_a_reboot_relaunches_every_live_agent_mid_turn_first_with_its_native_id() {
    assert_eq!(RELAUNCH_AT_ONCE, 4);
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("ember.db");
    let dir = |name: &str| {
        let d = data.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        d.to_string_lossy().into_owned()
    };

    // The first server: four sessions.
    let store = Arc::new(Store::open(&db).unwrap());
    let first = Recording::default();
    let sessions = Sessions::new(store.clone(), vec![Arc::new(first) as Arc<dyn AgentAdapter>]);
    let new = |name: &str| store.create_session("p", AgentKind::Scripted, &dir(name), None, name).unwrap().id;
    let (idle, waiting, released, never) = (new("idle"), new("waiting"), new("released"), new("never"));

    // `idle`: one finished turn, its agent still live.
    sessions.send(&idle, "hi").await.unwrap();
    wait_for("idle asks", || events_of(&store, &idle).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { .. }))).await;
    sessions.answer(&idle, &pending_approval(&store, &idle), ApprovalDecision::AllowOnce).await.unwrap();
    wait_for("idle ends its turn", || {
        events_of(&store, &idle).iter().any(|e| matches!(e, AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }))
    })
    .await;
    // `waiting`: mid-turn, waiting for an approval when the machine goes down.
    sessions.send(&waiting, "hello").await.unwrap();
    wait_for("waiting asks", || {
        events_of(&store, &waiting).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { .. }))
    })
    .await;
    // `released`: its agent was stopped on purpose (the idle reap).
    sessions.send(&released, "hey").await.unwrap();
    wait_for("released asks", || {
        events_of(&store, &released).iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { .. }))
    })
    .await;
    sessions.release(&released).await.unwrap();

    let (idle_native, waiting_native) = (native(&store, &idle), native(&store, &waiting));

    // The reboot: the server is gone without stopping anything, and no shim survived.
    drop(sessions);
    drop(store);
    let store = Arc::new(Store::open(&db).unwrap());
    let second = Recording::default();
    let starts = second.starts.clone();
    let sessions = Sessions::new(store.clone(), vec![Arc::new(second) as Arc<dyn AgentAdapter>]);
    let recovery = sessions.recover_after_restart(None).await.unwrap();

    // Mid-turn first, then the rest; the released and the never started are not relaunched.
    assert_eq!(recovery.relaunching, vec![waiting.clone(), idle.clone()]);
    wait_for("both agents relaunched", || starts.lock().unwrap().len() == 2).await;
    let got = starts.lock().unwrap().clone();
    assert_eq!(got, vec![(dir("waiting"), Some(waiting_native.clone())), (dir("idle"), Some(idle_native.clone()))]);
    for id in [&waiting, &idle] {
        wait_for("the resumed event", || events_of(&store, id).iter().any(|e| matches!(e, AgentEvent::Resumed {}))).await;
        assert!(sessions.is_live(id).await, "{id} is live again");
    }
    assert_eq!(native(&store, &waiting), waiting_native, "the same native session");

    // The cut-off turn is stored as interrupted, once, and nothing was sent again.
    let waiting_events = events_of(&store, &waiting);
    let interrupted =
        waiting_events.iter().filter(|e| matches!(e, AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted })).count();
    assert_eq!(interrupted, 1, "{waiting_events:?}");
    let messages = waiting_events.iter().filter(|e| matches!(e, AgentEvent::UserMessage { .. })).count();
    assert_eq!(messages, 1, "the cut-off turn is not sent again");
    // The finished session has no interrupted turn.
    assert!(!events_of(&store, &idle).iter().any(|e| matches!(e, AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted })));

    for id in [&released, &never] {
        assert!(!sessions.is_live(id).await, "{id} is not relaunched");
        assert!(!events_of(&store, id).iter().any(|e| matches!(e, AgentEvent::Resumed {})));
    }

    // A second reboot relaunches them again: the record stays until a deliberate stop.
    drop(sessions);
    drop(store);
    let store = Arc::new(Store::open(&db).unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(Recording::default()) as Arc<dyn AgentAdapter>]);
    let recovery = sessions.recover_after_restart(None).await.unwrap();
    assert_eq!(recovery.relaunching.len(), 2, "{:?}", recovery.relaunching);
}

/// More live agents than the cap: every one is relaunched, in order, and never more than
/// [`RELAUNCH_AT_ONCE`] start at once.
#[tokio::test]
async fn fr_p8_relaunch_starts_at_most_four_at_a_time_in_order() {
    struct Slow {
        running: Arc<Mutex<(usize, usize)>>,
        order: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait]
    impl AgentAdapter for Slow {
        fn kind(&self) -> AgentKind {
            AgentKind::Scripted
        }
        async fn detect(&self) -> Detected {
            ScriptedAdapter.detect().await
        }
        async fn start(&self, req: StartRequest, events: mpsc::Sender<AgentEvent>) -> anyhow::Result<Box<dyn AgentRun>> {
            {
                let mut r = self.running.lock().unwrap();
                r.0 += 1;
                r.1 = r.1.max(r.0);
            }
            self.order.lock().unwrap().push(req.cwd.to_string_lossy().into_owned());
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.running.lock().unwrap().0 -= 1;
            ScriptedAdapter.start(req, events).await
        }
    }

    let data = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&data.path().join("ember.db")).unwrap());
    let ids: Vec<String> = (0..9)
        .map(|i| {
            let id = store.create_session("p", AgentKind::Scripted, &format!("/w/{i}"), None, "t").unwrap().id;
            store.set_agent_live(&id).unwrap();
            std::thread::sleep(Duration::from_millis(2));
            id
        })
        .collect();
    let (running, order) = (Arc::new(Mutex::new((0, 0))), Arc::new(Mutex::new(Vec::new())));
    let adapter = Slow { running: running.clone(), order: order.clone() };
    let sessions = Sessions::new(store.clone(), vec![Arc::new(adapter) as Arc<dyn AgentAdapter>]);

    let relaunching = store.live_agent_sessions().unwrap();
    assert_eq!(relaunching, ids, "oldest start first when none is mid-turn");
    let started = sessions.relaunch(relaunching).await;
    assert_eq!(started, ids);
    assert_eq!(*order.lock().unwrap(), (0..9).map(|i| format!("/w/{i}")).collect::<Vec<_>>());
    let peak = running.lock().unwrap().1;
    assert!((1..=RELAUNCH_AT_ONCE).contains(&peak), "peak {peak}");
}

/// After a power cut the server is up before another computer: the sessions of that computer are
/// tried again until it answers, one try per absent computer at a time, while the sessions on
/// this computer do not wait. One stopped meanwhile stays stopped.
#[tokio::test(start_paused = true)]
async fn fr_p8_a_session_whose_computer_is_not_up_yet_is_relaunched_when_it_answers() {
    use ember_server::computers::mount::MountError;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let store = Arc::new(Store::open_in_memory().unwrap());
    let new = |cwd: &str| {
        let id = store.create_session("p", AgentKind::Scripted, cwd, None, "t").unwrap().id;
        store.set_agent_live(&id).unwrap();
        id
    };
    let (first, second, stopped, here) = (new("/away/1"), new("/away/2"), new("/away/3"), new("/here"));
    let recording = Recording::default();
    let starts = recording.starts.clone();
    let sessions = Sessions::new(store.clone(), vec![Arc::new(recording) as Arc<dyn AgentAdapter>]);
    let (up, tries) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    sessions.add_prepare_hook({
        let (up, tries) = (up.clone(), tries.clone());
        Arc::new(move |rec| {
            let away = rec.cwd.starts_with("/away");
            if away {
                tries.fetch_add(1, Ordering::SeqCst);
            }
            let absent = away && !up.load(Ordering::SeqCst);
            Box::pin(async move {
                if absent {
                    return Err(MountError::Unreachable { computer: "studio".into(), error: "no answer".into() }.into());
                }
                Ok(None)
            })
        })
    });

    let recovery = sessions.recover_after_restart(None).await.unwrap();
    assert_eq!(recovery.relaunching.len(), 4);
    wait_for("the first pass", || tries.load(Ordering::SeqCst) == 3 && starts.lock().unwrap().len() == 1).await;
    assert!(sessions.is_live(&here).await, "a session on this computer does not wait for another");
    sessions.release(&stopped).await.unwrap();

    tokio::time::sleep(RELAUNCH_RETRY_FIRST + Duration::from_secs(1)).await;
    assert_eq!(tries.load(Ordering::SeqCst), 4, "one try for the absent computer, not one per session");
    assert!(!sessions.is_live(&first).await);

    up.store(true, Ordering::SeqCst);
    tokio::time::sleep(RELAUNCH_RETRY_FIRST * 2).await;
    for id in [&first, &second] {
        assert!(sessions.is_live(id).await, "{id} came back with its computer");
        assert!(events_of(&store, id).iter().any(|e| matches!(e, AgentEvent::Resumed {})));
    }
    assert!(!sessions.is_live(&stopped).await, "an agent stopped while it waited stays stopped");
    assert_eq!(starts.lock().unwrap().len(), 3);
}

/// The session record says `resumed` from the stored events: a `Resumed` event sets it and the
/// next user message clears it, so a client that loads the list shows the badge (FR-P8).
#[tokio::test]
async fn fr_p8_the_session_record_is_resumed_until_the_next_user_message() {
    let store = Store::open_in_memory().unwrap();
    let id = store.create_session("p", AgentKind::Scripted, "/w", None, "t").unwrap().id;
    assert!(!store.session(&id).unwrap().unwrap().resumed);
    store.append(&id, &AgentEvent::UserMessage { text: "hi".into() }).unwrap();
    store.append(&id, &AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted }).unwrap();
    store.append(&id, &AgentEvent::Resumed {}).unwrap();
    assert!(store.session(&id).unwrap().unwrap().resumed);
    assert!(store.sessions(Some("p")).unwrap().iter().any(|s| s.id == id && s.resumed));
    store.append(&id, &AgentEvent::UserMessage { text: "again".into() }).unwrap();
    assert!(!store.session(&id).unwrap().unwrap().resumed);
}
