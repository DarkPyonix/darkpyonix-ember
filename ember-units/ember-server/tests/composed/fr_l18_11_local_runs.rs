//! FR-L18.11: a Claude Code or Codex session on this server's own computer runs its shell tool
//! through the node composed into the server (FR-W4), so its commands are recorded as runs like
//! a remote session's.

#[path = "compose/mod.rs"]
mod compose;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ember_network::work::client::WorkClient;
use ember_network::work::{exec_start, exec_event, Argv, ExecStart};
use ember_server::agents::{AgentKind, StartRequest};
use ember_server::computers::{self, Computers, Registry};
use ember_server::events::SessionStatus;
use ember_server::runs::{RunState, Runs};
use ember_server::store::{SessionRecord, Store};

fn record(id: &str, agent: AgentKind) -> SessionRecord {
    SessionRecord {
        id: id.into(),
        project: "acme".into(),
        agent,
        agent_unknown: false,
        cwd: "/tmp".into(),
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

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("timed out")
}

#[cfg(unix)]
#[tokio::test]
async fn fr_l18_11_a_local_claude_code_command_runs_on_the_local_node_and_is_recorded() {
    let sockets = ember_platform::test_support::ScratchSocketDir::new();
    let c = compose::composed(
        Computers::with_shim(
            Registry::new(Arc::new(Store::open_in_memory().unwrap())),
            computers::default_connector(),
            Some("/opt/ember/bin/ember-exec".into()),
        ),
        Default::default(),
    );
    c.set_runtime_dir(sockets.path().to_path_buf());
    let runs: Arc<Runs> = Runs::open_in_memory().unwrap();
    c.set_runs(runs.clone());

    // A session that never switched computer is on this server's: the shim is set all the same.
    let mut req = StartRequest::default();
    c.configure_start(&record("s-claude", AgentKind::ClaudeCode), &mut req).unwrap();
    let env: BTreeMap<_, _> = req.env.iter().cloned().collect();
    assert_eq!(env["CLAUDE_CODE_SHELL_PREFIX"], "/opt/ember/bin/ember-exec");
    let streams = computers::shim::BridgeStreams {
        address: env[computers::shim::ENV_BRIDGE].clone(),
        secret: env[computers::shim::ENV_SECRET].clone(),
    };

    // What the shim sends, in its default shell, for Claude Code's `eval 'echo local-$((6*7))'`.
    let string = computers::shim::remote_command("source s 2>/dev/null || true && eval 'echo local-$((6*7))'");
    let start = ExecStart {
        program: Some(exec_start::Program::Argv(Argv { args: vec!["bash".into(), "-l".into(), "-c".into(), string] })),
        cwd: std::env::var("HOME").expect("HOME is set"),
        ..Default::default()
    };
    let (_, mut events) = within(WorkClient::over_streams(streams).exec(start)).await.unwrap().into_split();
    let mut stdout = Vec::new();
    let status = within(async {
        loop {
            match events.recv().await.unwrap().expect("an event before the exit") {
                exec_event::Kind::Stdout(out) => stdout.extend(out.data),
                exec_event::Kind::Exit(status) => return status,
                exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
                _ => {}
            }
        }
    })
    .await;
    assert_eq!(stdout, b"local-42\n");
    assert_eq!(status.code, Some(0));

    let run = within(async {
        loop {
            let list = runs.list("s-claude").unwrap();
            if let Some(run) = list.into_iter().find(|r| r.state == RunState::Exited) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert_eq!(run.command, vec!["echo local-$((6*7))"]);
    assert_eq!(run.exit_code, Some(0));
    assert_eq!(compose::local_starts(&c), 1, "the composed node served it");

    // Codex on this server gets an executor too, on the local node.
    let mut req = StartRequest::default();
    c.configure_start(&record("s-codex", AgentKind::Codex), &mut req).unwrap();
    let remote = req.remote.expect("an executor on this server's computer");
    assert_eq!(remote.environment_id, format!("ember-{}", computers::LOCAL));
    assert!(remote.exec_server_url.starts_with("ws://127.0.0.1:"), "{}", remote.exec_server_url);
}
