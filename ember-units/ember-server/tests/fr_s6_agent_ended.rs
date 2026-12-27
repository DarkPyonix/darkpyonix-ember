//! FR-S6 (#1543): an agent process that ends by itself between turns does not leave its session
//! unusable. The run is put away and the next message starts the agent again, for each harness
//! with a long-lived process, started directly and under `ember-shim`.
#![cfg(unix)]

mod shim_guard;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ember_platform::test_support::ScratchSocketDir;
use ember_server::agents::acp::{AcpAdapter, AcpConfig, EnvPolicy};
use ember_server::agents::claude_code::ClaudeCodeAdapter;
use ember_server::agents::codex::CodexAdapter;
use ember_server::agents::proc::{clear_runtime, install_runtime, ShimRuntime};
use ember_server::agents::{AgentAdapter, RemoteExec, StartRequest};
use ember_server::events::{AgentEvent, SessionStatus, TurnOutcome};
use ember_server::session::Sessions;
use ember_server::session_shim::scan;
use ember_server::store::{SessionRecord, Store};
use shim_guard::ShimGuard;

/// The runtime and `EMBER_SESSION_SHIM` are process-wide: one test at a time.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(path)
}

fn claude() -> Arc<dyn AgentAdapter> {
    Arc::new(ClaudeCodeAdapter::new(fixture("claude/fake-claude-turns.sh")))
}

fn codex() -> Arc<dyn AgentAdapter> {
    Arc::new(CodexAdapter::new(fixture("codex/fake-app-server.sh")))
}

fn acp() -> Arc<dyn AgentAdapter> {
    let config = AcpConfig {
        name: "fake-acp-s6".into(),
        command: fixture("acp/fake-acp-agent.sh"),
        args: Vec::new(),
        model_args: Vec::new(),
        instructions_args: Vec::new(),
        version_args: vec!["--version".into()],
        env: Vec::new(),
        env_policy: EnvPolicy::Inherit,
    };
    Arc::new(AcpAdapter::new(config).unwrap())
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..600 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
}

/// One session of `adapter`; `run_ends` counts the run-end hook.
struct Bench {
    sessions: Arc<Sessions>,
    store: Arc<Store>,
    id: String,
    work: tempfile::TempDir,
    run_ends: Arc<AtomicUsize>,
}

impl Bench {
    fn new(adapter: Arc<dyn AgentAdapter>, store: Arc<Store>) -> Bench {
        let work = tempfile::tempdir().unwrap();
        let id = store
            .create_session("p", adapter.kind(), work.path().to_str().unwrap(), None, "t")
            .unwrap()
            .id;
        let sessions = Sessions::new(store.clone(), vec![adapter]);
        sessions.add_start_config_hook(Arc::new(|_: &SessionRecord, req: &mut StartRequest| {
            req.env.push(("FAKE_TICKS".into(), "1".into()));
            // Codex needs an executor; the fake never dials it.
            req.remote = Some(RemoteExec {
                environment_id: "ember-local".into(),
                exec_server_url: "ws://127.0.0.1:9/fake".into(),
            });
            Ok(())
        }));
        let run_ends = Arc::new(AtomicUsize::new(0));
        let count = run_ends.clone();
        sessions.add_run_end_hook(Arc::new(move |_: &str| {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        Bench { sessions, store, id, work, run_ends }
    }

    fn events(&self) -> Vec<AgentEvent> {
        self.store.events_after(&self.id, 0).unwrap().into_iter().map(|e| e.event).collect()
    }

    fn outcomes(&self) -> Vec<TurnOutcome> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::TurnEnded { outcome } => Some(outcome),
                _ => None,
            })
            .collect()
    }

    fn user_messages(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::UserMessage { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn status(&self) -> SessionStatus {
        self.store.session(&self.id).unwrap().unwrap().status
    }

    fn starts(&self) -> Vec<String> {
        lines(&self.work.path().join("agent.pids"))
    }

    /// End the agent process from outside, as a crash would.
    fn kill_agent(&self) {
        let pid: i32 = self.starts().last().expect("the agent started").trim().parse().unwrap();
        // SAFETY: plain kill(2) on the fixture this test started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "kill {pid}");
    }

    async fn wait_run_put_away(&self) {
        for _ in 0..600 {
            if !self.sessions.is_live(&self.id).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the ended run is still on the live list");
    }
}

/// Run `body` once with direct children and once under the shim.
async fn both_ways<F, Fut>(body: F)
where
    F: Fn(Arc<Store>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let _g = LOCK.lock().await;
    std::env::remove_var("EMBER_SESSION_SHIM");
    clear_runtime();
    body(Arc::new(Store::open_in_memory().unwrap())).await;

    let shims = tempfile::tempdir().unwrap();
    let sockets = ScratchSocketDir::new();
    let _guard = ShimGuard::new(&[shims.path()]);
    let store = Arc::new(Store::open_in_memory().unwrap());
    install_runtime(ShimRuntime {
        bin: PathBuf::from(env!("CARGO_BIN_EXE_ember-shim")),
        dir: shims.path().to_path_buf(),
        sockets: Some(sockets.path().to_path_buf()),
        store: store.clone(),
    });
    body(store).await;
    assert!(scan(shims.path()).is_empty(), "the released agents left no shim record");
    clear_runtime();
}

async fn ended_between_turns(adapter: Arc<dyn AgentAdapter>, store: Arc<Store>) -> Bench {
    let b = Bench::new(adapter, store);
    b.sessions.send(&b.id, "first").await.unwrap();
    wait_for("the first turn", || b.outcomes().len() == 1).await;
    b.kill_agent();
    b.wait_run_put_away().await;
    assert_eq!(b.run_ends.load(Ordering::SeqCst), 1, "the run-end hooks ran");
    assert_eq!(b.status(), SessionStatus::Finished, "the finished turn stays finished");

    b.sessions.send(&b.id, "second").await.unwrap();
    wait_for("the second turn", || b.outcomes().len() == 2).await;
    assert_eq!(b.outcomes(), [TurnOutcome::Completed, TurnOutcome::Completed]);
    assert_eq!(b.user_messages(), ["first", "second"], "each message is recorded once");
    assert_eq!(b.starts().len(), 2, "the agent was started again");
    b.sessions.release(&b.id).await.unwrap();
    b
}

#[tokio::test]
async fn fr_s6_claude_ended_between_turns_is_started_again() {
    both_ways(|store| async move {
        let b = ended_between_turns(claude(), store).await;
        let args = lines(&b.work.path().join("args.log"));
        assert!(args[1].split_whitespace().any(|a| a == "--resume=fake-session"), "{args:?}");
        let got = lines(&b.work.path().join("stdin.log"));
        assert_eq!(got.len(), 2, "each message was delivered once: {got:?}");
        assert!(got[1].contains("second"), "{got:?}");
    })
    .await;
}

#[tokio::test]
async fn fr_s6_codex_ended_between_turns_is_started_again() {
    both_ways(|store| async move {
        ended_between_turns(codex(), store).await;
    })
    .await;
}

#[tokio::test]
async fn fr_s6_acp_ended_between_turns_is_started_again() {
    both_ways(|store| async move {
        ended_between_turns(acp(), store).await;
    })
    .await;
}

/// A message sent in the moment the agent ends, before the server noticed: its turn runs or ends
/// as failed, and the session takes the next message either way.
#[tokio::test]
async fn fr_s6_a_message_sent_while_the_agent_ends_does_not_leave_the_session_running() {
    both_ways(|store| async move {
        for adapter in [claude(), codex(), acp()] {
            let b = Bench::new(adapter, store.clone());
            b.sessions.send(&b.id, "first").await.unwrap();
            wait_for("the first turn", || b.outcomes().len() == 1).await;
            b.kill_agent();
            let _ = b.sessions.send(&b.id, "second").await;
            wait_for("an end of the second turn", || {
                matches!(b.status(), SessionStatus::Finished | SessionStatus::Failed) && b.outcomes().len() >= 2
            })
            .await;
            if b.outcomes().last() == Some(&TurnOutcome::Failed) {
                b.wait_run_put_away().await;
            }
            let before = b.outcomes().len();
            b.sessions.send(&b.id, "third").await.unwrap();
            wait_for("the third turn", || b.outcomes().len() == before + 1).await;
            assert_eq!(b.outcomes().last(), Some(&TurnOutcome::Completed));
            assert_eq!(b.status(), SessionStatus::Finished);
            assert_eq!(b.user_messages(), ["first", "second", "third"]);
            b.sessions.release(&b.id).await.unwrap();
        }
    })
    .await;
}
