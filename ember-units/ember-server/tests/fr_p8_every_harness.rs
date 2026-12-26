//! SPEC FR-P8 acceptance (1), #1259: a machine that goes down kills the server, every session
//! shim and every agent at once. The next server start lists each session as resumed, with its
//! harness and the same native session id, and the session answers its next message in that same
//! native session. One session per harness, and for ACP one per way to resume.
//!
//! The stand-in CLIs (`fixtures/reboot`) keep their conversation on disk under its id, as the
//! real ones do, and answer with the number of the message in it: a second message answered as
//! number 2 was answered by the old conversation. Not modelled: the real CLIs, and a real reboot
//! (by hand, #1259).
#![cfg(unix)]

mod shim_guard;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ember_platform::test_support::ScratchSocketDir;
use ember_server::agents::acp::{AcpAdapter, AcpConfig, EnvPolicy};
use ember_server::agents::antigravity::{AntigravityAdapter, HookBroker};
use ember_server::agents::claude_code::ClaudeCodeAdapter;
use ember_server::agents::codex::CodexAdapter;
use ember_server::agents::proc::{clear_runtime, install_runtime, ShimRuntime};
use ember_server::agents::{AgentAdapter, AgentKind, RemoteExec, StartRequest};
use ember_server::events::{AgentEvent, TurnOutcome};
use ember_server::session::Sessions;
use ember_server::session_shim::{pid_alive, scan};
use ember_server::store::{SessionRecord, Store};
use shim_guard::ShimGuard;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reboot").join(name)
}

fn acp(name: &str, caps: &str) -> Arc<dyn AgentAdapter> {
    let config = AcpConfig {
        name: name.into(),
        command: fixture("acp.sh"),
        args: vec!["--caps".into(), caps.into()],
        model_args: Vec::new(),
        instructions_args: Vec::new(),
        version_args: vec!["--version".into()],
        env: Vec::new(),
        env_policy: EnvPolicy::Inherit,
    };
    Arc::new(AcpAdapter::new(config).unwrap())
}

/// Every harness, as one server start builds them.
fn harnesses(agy_home: &Path) -> Vec<Arc<dyn AgentAdapter>> {
    let hooks = HookBroker::new();
    hooks.set_base_url("http://127.0.0.1:1");
    vec![
        Arc::new(ClaudeCodeAdapter::new(fixture("claude.sh"))),
        Arc::new(CodexAdapter::new(fixture("codex.sh"))),
        acp("fr-p8-resume", "resume"),
        acp("fr-p8-load", "load"),
        Arc::new(AntigravityAdapter::new(fixture("agy.sh"), agy_home, hooks)),
    ]
}

/// The address of the Codex executor of the `server`th server start.
fn executor_url(server: usize) -> String {
    format!("ws://127.0.0.1:9/server-{server}")
}

/// Gives each Codex launch an executor of this server start, as `Computers::install` does before
/// a start resumes any session (FR-L18.11). The stand-in never dials it.
fn with_codex_executor(sessions: &Sessions, server: usize) {
    sessions.add_start_config_hook(Arc::new(move |rec: &SessionRecord, req: &mut StartRequest| {
        if rec.agent == AgentKind::Codex {
            req.remote = Some(RemoteExec { environment_id: "ember-local".into(), exec_server_url: executor_url(server) });
        }
        Ok(())
    }));
}

fn events_of(store: &Store, id: &str) -> Vec<AgentEvent> {
    store.events_after(id, 0).unwrap().into_iter().map(|e| e.event).collect()
}

/// The messages the agent of `id` completed.
fn answers(store: &Store, id: &str) -> Vec<String> {
    events_of(store, id)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::AssistantMessage { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn completed_turns(store: &Store, id: &str) -> usize {
    events_of(store, id)
        .iter()
        .filter(|e| matches!(e, AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }))
        .count()
}

async fn wait_for(what: &str, store: &Store, id: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..600 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}: {:?}", events_of(store, id));
}

/// Everything of the machine but its disk ends at once.
async fn power_cut(shims: &Path) {
    let pids: Vec<u32> = scan(shims).into_iter().flat_map(|m| [m.shim_pid, m.agent_pid]).collect();
    assert!(!pids.is_empty(), "the agents ran under shims");
    for pid in &pids {
        // SAFETY: kill(2) on a process this test started.
        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
    }
    for _ in 0..200 {
        if !pids.iter().any(|p| pid_alive(*p)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("a killed process still runs");
}

#[tokio::test]
async fn fr_p8_every_harness_answers_in_its_old_native_session_after_everything_was_killed() {
    std::env::remove_var("EMBER_SESSION_SHIM");
    let shims = tempfile::tempdir().unwrap();
    let sockets = ScratchSocketDir::new();
    let _guard = ShimGuard::new(&[shims.path()]);
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("ember.db");
    let agy_home = data.path().join("agy");
    let runtime = |store: &Arc<Store>| ShimRuntime {
        bin: PathBuf::from(env!("CARGO_BIN_EXE_ember-shim")),
        dir: shims.path().to_path_buf(),
        sockets: Some(sockets.path().to_path_buf()),
        store: store.clone(),
    };

    // The first server, on a runtime of its own that ends with it: one answered message in a
    // session of every harness, every agent still live.
    let ids: Vec<(String, AgentKind, String)> = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                let ids = rt.block_on(async {
                    let store = Arc::new(Store::open(&db).unwrap());
                    install_runtime(runtime(&store));
                    let adapters = harnesses(&agy_home);
                    let kinds: Vec<AgentKind> = adapters.iter().map(|a| a.kind()).collect();
                    let sessions = Sessions::new(store.clone(), adapters);
                    with_codex_executor(&sessions, 1);
                    let mut ids = Vec::new();
                    for (i, kind) in kinds.into_iter().enumerate() {
                        let cwd = data.path().join(format!("project-{i}"));
                        std::fs::create_dir_all(&cwd).unwrap();
                        let id = store.create_session("p", kind, cwd.to_str().unwrap(), None, "t").unwrap().id;
                        sessions.send(&id, "first").await.unwrap();
                        wait_for("the first answer", &store, &id, || completed_turns(&store, &id) == 1).await;
                        let native = store.session(&id).unwrap().unwrap().native_id.expect("a native session id");
                        assert_eq!(answers(&store, &id), [format!("{native}: message 1")], "{kind:?}");
                        ids.push((id, kind, native));
                    }
                    power_cut(shims.path()).await;
                    ids
                });
                rt.shutdown_background();
                ids
            })
            .join()
            .unwrap()
    });
    clear_runtime();

    // The machine is up again: a new server on the same data folder.
    let store = Arc::new(Store::open(&db).unwrap());
    install_runtime(runtime(&store));
    let sessions = Sessions::new(store.clone(), harnesses(&agy_home));
    with_codex_executor(&sessions, 2);
    let recovery = sessions.recover_after_restart(Some(&runtime(&store))).await.unwrap();
    assert!(recovery.rejoined.is_empty() && recovery.draining.is_empty(), "nothing survived");
    assert_eq!(recovery.relaunching.len(), ids.len());

    for (id, kind, native) in &ids {
        wait_for("the resumed session", &store, id, || store.session(id).unwrap().unwrap().resumed).await;
        let rec = store.session(id).unwrap().unwrap();
        assert_eq!((rec.agent, rec.native_id.as_ref()), (*kind, Some(native)), "the same harness and native session");
        sessions.send(id, "second").await.unwrap();
        wait_for("the second answer", &store, id, || completed_turns(&store, id) == 2).await;
        assert_eq!(
            answers(&store, id),
            [format!("{native}: message 1"), format!("{native}: message 2")],
            "{kind:?} answered in the old native session"
        );
        assert_eq!(store.session(id).unwrap().unwrap().native_id.as_ref(), Some(native));
        if *kind == AgentKind::Codex {
            // The resumed agent runs its tools on the new server's executor, not the dead one's.
            let given = std::fs::read_to_string(Path::new(&rec.cwd).join("executors")).unwrap();
            assert_eq!(given.lines().collect::<Vec<_>>(), [executor_url(1), executor_url(2)]);
        }
    }
    for (id, _, _) in &ids {
        sessions.release(id).await.unwrap();
    }
    _guard.settle().await;
    clear_runtime();
}
