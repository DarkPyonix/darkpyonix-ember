//! Antigravity adapter: process and approval-hook plumbing against a fake CLI (the hook really
//! goes through `curl` to the hook route). The end-to-end run against the real `agy` is
//! `tests/live_antigravity.rs` (feature `live-cli`, SPEC FR-A2 release run).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ember_server::agents::antigravity::{self, AntigravityAdapter, HookBroker};
use ember_server::agents::{AgentAdapter, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, TurnOutcome};
use tokio::sync::mpsc;

fn fake_bin() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/fake-agy.sh")
}

/// A hook broker whose route is served on an ephemeral loopback port.
async fn serve_hooks() -> Arc<HookBroker> {
    let broker = HookBroker::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    broker.set_base_url(&format!("http://{}", listener.local_addr().unwrap()));
    let app = antigravity::router(broker.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    broker
}

async fn next(rx: &mut mpsc::Receiver<AgentEvent>, secs: u64) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(secs), rx.recv())
        .await
        .expect("timed out waiting for an agent event")
        .expect("agent event channel closed")
}

/// Events up to the next approval request: `(approval id, events before it)`.
async fn until_approval(rx: &mut mpsc::Receiver<AgentEvent>) -> (String, Vec<AgentEvent>) {
    let mut before = Vec::new();
    loop {
        match next(rx, 20).await {
            AgentEvent::ApprovalRequested { approval_id, tool, input, .. } => {
                assert_eq!(tool, "run_command");
                assert_eq!(input["CommandLine"], "echo hi");
                return (approval_id, before);
            }
            other => before.push(other),
        }
    }
}

#[tokio::test]
async fn detect_reports_version_or_not_installed() {
    let home = tempfile::tempdir().unwrap();
    let d = AntigravityAdapter::new(fake_bin(), home.path(), HookBroker::new()).detect().await;
    assert!(d.installed);
    assert_eq!(d.version.as_deref(), Some(antigravity::PINNED_VERSION));
    let d = AntigravityAdapter::new("/nonexistent/agy", home.path(), HookBroker::new()).detect().await;
    assert!(!d.installed);
}

#[tokio::test]
async fn fake_cli_turns_with_hook_approvals_resume_and_interrupt() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let broker = serve_hooks().await;
    let adapter = AntigravityAdapter::new(fake_bin(), home.path(), broker);
    let (tx, mut rx) = mpsc::channel(64);
    let mut run = adapter
        .start(
            StartRequest {
                cwd: cwd.path().to_path_buf(),
                model: Some("m1".into()),
                instructions: Some("Use ember-a2a.".into()),
                ..Default::default()
            },
            tx,
        )
        .await
        .unwrap();

    // Turn 1: the hook asks Ember, which waits for the answer. The tool call (stdout) and the
    // approval request (hook route) race, so their order is not asserted.
    run.send("hello").await.unwrap();
    let (approval_id, before) = until_approval(&mut rx).await;
    assert_eq!(approval_id, "fake-conv:2");
    run.answer(&approval_id, ApprovalDecision::AllowOnce).await.unwrap();
    let mut rest = before;
    loop {
        let ev = next(&mut rx, 20).await;
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        rest.push(ev);
        if done {
            break;
        }
    }
    assert!(rest.contains(&AgentEvent::NativeSession { native_id: "fake-conv".into() }));
    assert!(rest.iter().any(|e| matches!(e,
        AgentEvent::ToolCall { call_id, name, .. } if call_id == "fake-conv:2" && name == "run_command")));
    let tail: Vec<&AgentEvent> = rest
        .iter()
        .filter(|e| !matches!(e, AgentEvent::ToolCall { .. } | AgentEvent::NativeSession { .. }))
        .collect();
    assert_eq!(
        tail,
        [
            &AgentEvent::ToolResult { call_id: "fake-conv:2".into(), output: "hi\n".into(), is_error: false },
            // Per-turn usage from the steps (output + thinking), not the conversation total.
            &AgentEvent::Usage { input_tokens: 3, output_tokens: 5 },
            &AgentEvent::AssistantMessage { text: "done".into() },
            &AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
        ]
    );

    // Turn 2 resumes the conversation natively; the user denies.
    run.send("again").await.unwrap();
    let (approval_id, _) = until_approval(&mut rx).await;
    run.answer(&approval_id, ApprovalDecision::Deny).await.unwrap();
    loop {
        if let AgentEvent::TurnEnded { outcome } = next(&mut rx, 20).await {
            assert_eq!(outcome, TurnOutcome::Completed);
            break;
        }
    }

    // Turn 3: allowed always, then interrupted while running.
    run.send("slow").await.unwrap();
    let (approval_id, _) = until_approval(&mut rx).await;
    run.answer(&approval_id, ApprovalDecision::AllowAlways).await.unwrap();
    while !matches!(next(&mut rx, 20).await, AgentEvent::ToolResult { .. }) {}
    run.interrupt().await.unwrap();
    assert_eq!(next(&mut rx, 20).await, AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted });

    // Turn 4: run_command is now allowed without asking.
    run.send("fourth").await.unwrap();
    loop {
        match next(&mut rx, 20).await {
            AgentEvent::ApprovalRequested { .. } => panic!("AllowAlways should have covered this"),
            AgentEvent::TurnEnded { outcome } => {
                assert_eq!(outcome, TurnOutcome::Completed);
                break;
            }
            _ => {}
        }
    }
    run.shutdown().await.unwrap();

    // The hook check runs before every turn (INTENT D14 condition 4).
    let args = std::fs::read_to_string(cwd.path().join("args.log")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(lines.len(), 8, "a hook check before each of 4 turns: {args}");
    for pair in lines.chunks(2) {
        assert!(pair[0].starts_with("-p /hooks --output-format json --add-dir "), "{args}");
        assert!(pair[1].contains("--output-format stream-json"), "{args}");
        assert!(pair[1].contains("--dangerously-skip-permissions")  && !pair[1].contains("--sandbox"), "{args}");
    }
    assert!(lines[1].contains("--model m1") && !lines[1].contains("--conversation"), "{args}");
    for l in [lines[3], lines[5], lines[7]] {
        assert!(l.contains("--conversation=fake-conv"), "{args}");
    }
    let decisions = std::fs::read_to_string(cwd.path().join("decisions.log")).unwrap();
    let decisions: Vec<serde_json::Value> =
        decisions.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let words: Vec<&str> = decisions.iter().map(|d| d["decision"].as_str().unwrap()).collect();
    assert_eq!(words, ["allow", "deny", "allow", "allow"]);
}

#[tokio::test]
async fn a_hook_that_was_not_loaded_fails_the_turn() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    // A checked-in fake that lists no hooks. The test must not write the script itself: a script
    // written and exec'd at once fails with ETXTBSY ("Text file busy") when another test thread
    // forks while the write fd is open, and the turn then fails with that error, not the hook one.
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/fake-agy-without-hooks.sh");
    let adapter = AntigravityAdapter::new(&bin, home.path(), serve_hooks().await);
    let (tx, mut rx) = mpsc::channel(16);
    let mut run =
        adapter.start(StartRequest { cwd: cwd.path().into(), ..Default::default() }, tx).await.unwrap();
    run.send("hello").await.unwrap();
    // It prints no version either, so the run is read-only, but it does not run at all.
    assert!(matches!(next(&mut rx, 20).await, AgentEvent::Notice { message } if message.contains("read-only")));
    assert!(matches!(next(&mut rx, 20).await, AgentEvent::Error { message } if message.contains("approval hook")));
    assert_eq!(next(&mut rx, 20).await, AgentEvent::TurnEnded { outcome: TurnOutcome::Failed });
    let args = std::fs::read_to_string(cwd.path().join("args.log")).unwrap();
    assert!(args.lines().any(|l| l.starts_with("-p /hooks --output-format json")), "{args}");
    assert!(!args.contains("stream-json"), "no turn ran: {args}");
}

#[tokio::test]
async fn another_agy_version_runs_read_only() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let adapter = AntigravityAdapter::new(fake_bin(), home.path(), serve_hooks().await);
    let (tx, mut rx) = mpsc::channel(64);
    let mut run = adapter
        .start(
            StartRequest {
                cwd: cwd.path().to_path_buf(),
                env: vec![("FAKE_AGY_VERSION".into(), "9.9.9".into())],
                ..Default::default()
            },
            tx,
        )
        .await
        .unwrap();
    run.send("hello").await.unwrap();
    let mut seen = Vec::new();
    loop {
        let ev = next(&mut rx, 20).await;
        assert!(!matches!(ev, AgentEvent::ApprovalRequested { .. }), "read-only never asks");
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        seen.push(ev);
        if done {
            break;
        }
    }
    assert!(matches!(&seen[0], AgentEvent::Notice { message } if message.contains("9.9.9") && message.contains("read-only")));
    assert!(seen.iter().any(|e| matches!(e, AgentEvent::ToolResult { is_error: true, .. })));
    run.shutdown().await.unwrap();
    let decisions = std::fs::read_to_string(cwd.path().join("decisions.log")).unwrap();
    let d: serde_json::Value = serde_json::from_str(decisions.trim()).unwrap();
    assert_eq!(d["decision"], "deny");
    assert!(d["reason"].as_str().unwrap().contains("read-only"));
    let args = std::fs::read_to_string(cwd.path().join("args.log")).unwrap();
    assert!(!args.contains("--dangerously-skip-permissions"), "agy's own gate stays on: {args}");
}

#[tokio::test]
async fn a_hook_call_after_the_run_ended_is_denied_by_the_hook() {
    // The token is revoked with the run: the route answers 401 and the hook script prints deny.
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let adapter = AntigravityAdapter::new(fake_bin(), home.path(), serve_hooks().await);
    let (tx, _rx) = mpsc::channel(64);
    let mut run = adapter.start(StartRequest { cwd: cwd.path().to_path_buf(), ..Default::default() }, tx).await.unwrap();
    run.shutdown().await.unwrap();
    let script = std::fs::read_dir(home.path().join("sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(".agents/ember-hook.sh");
    let mut child = std::process::Command::new("sh")
        .arg(&script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"conversationId":"c","stepIdx":1,"toolCall":{"name":"run_command","args":{}}}"#)
            .unwrap();
    }
    let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap()).await.unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["decision"], "deny");
}
