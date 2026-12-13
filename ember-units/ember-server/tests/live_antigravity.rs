//! The real Antigravity end to end (SPEC FR-A2 acceptance: read, edit, run a command; native
//! resume, FR-S2; approvals through the hook, FR-A5; an interrupt). Uses a signed-in Antigravity
//! account, which CI does not have, so it is built only with the feature `live-cli`:
//! `cargo test --locked --features live-cli --test live_antigravity -- --nocapture`
//! (`EMBER_AGY_BIN` picks the binary, `EMBER_E2E_AGY_MODEL` the model; default
//! `gemini-3.8-flash-low`).
// SPEC FR-A2 wait: a signed-in Antigravity account for a CI runner (#1430).
#![cfg(feature = "live-cli")]

use std::sync::Arc;
use std::time::Duration;

use ember_server::agents::antigravity::{self, AntigravityAdapter, HookBroker};
use ember_server::agents::{AgentAdapter, AgentRun, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, TurnOutcome};
use tokio::sync::mpsc;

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

/// Collect events until `TurnEnded`, answering approvals with `decide`.
async fn run_turn(
    run: &mut Box<dyn AgentRun>,
    rx: &mut mpsc::Receiver<AgentEvent>,
    decide: ApprovalDecision,
) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    loop {
        let ev = next(rx, 300).await;
        if !matches!(ev, AgentEvent::AssistantDelta { .. }) {
            eprintln!("event: {ev:?}");
        }
        if let AgentEvent::ApprovalRequested { approval_id, .. } = &ev {
            run.answer(approval_id, decide).await.unwrap();
        }
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        seen.push(ev);
        if done {
            return seen;
        }
    }
}

#[tokio::test]
async fn real_agy_read_edit_run_then_resume_and_interrupt() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("ember::agy=debug")
        .with_test_writer()
        .try_init();
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::write(cwd.join("notes.txt"), "colour: alpha\n").unwrap();
    let adapter = AntigravityAdapter::new(
        std::env::var_os("EMBER_AGY_BIN").unwrap_or_else(|| "agy".into()),
        home.path(),
        serve_hooks().await,
    );
    assert!(adapter.detect().await.installed, "agy not installed");
    let model = std::env::var("EMBER_E2E_AGY_MODEL").unwrap_or_else(|_| "gemini-3.8-flash-low".into());
    let req = |resume: Option<String>| StartRequest {
        cwd: cwd.clone(),
        resume_native_id: resume,
        model: Some(model.clone()),
        instructions: Some("When you finish a reply, end it with the word EMBERCHECK.".into()),
        ..Default::default()
    };

    // Turn 1: read, edit, run a command; edits and commands ask through the hook.
    let (tx, mut rx) = mpsc::channel(1024);
    let mut run = adapter.start(req(None), tx).await.unwrap();
    run.send(
        "Read notes.txt, change alpha to beta in it, then run the shell command \
         `grep -c beta notes.txt` and tell me its output. Reply briefly.",
    )
    .await
    .unwrap();
    let events = run_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce).await;
    let native_id = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::NativeSession { native_id } => Some(native_id.clone()),
            _ => None,
        })
        .expect("native session id");
    let calls: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCall { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert!(calls.contains(&"run_command"), "{calls:?}");
    assert!(events.iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { tool, .. } if tool == "run_command")));
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Notice { .. })), "nothing soft-denied");
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Usage { .. })));
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AssistantMessage { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains("EMBERCHECK"), "instructions reached the agent: {text}");
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    assert!(std::fs::read_to_string(cwd.join("notes.txt")).unwrap().contains("beta"));
    run.shutdown().await.unwrap();

    // Turn 2, a new process: native resume remembers; a denied command does not run.
    let (tx, mut rx) = mpsc::channel(1024);
    let mut run = adapter.start(req(Some(native_id.clone())), tx).await.unwrap();
    run.send(
        "Which word did you replace alpha with? Then run the shell command `touch denied.txt`.",
    )
    .await
    .unwrap();
    let events = run_turn(&mut run, &mut rx, ApprovalDecision::Deny).await;
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AssistantMessage { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.to_lowercase().contains("beta"), "resumed reply: {text}");
    assert!(!cwd.join("denied.txt").exists(), "a denied command ran");

    // Turn 3, same run: interrupt a long command.
    run.send("Run the shell command `sleep 120` (not in the background). Do nothing else.")
        .await
        .unwrap();
    loop {
        let ev = next(&mut rx, 300).await;
        eprintln!("event: {ev:?}");
        match ev {
            AgentEvent::ApprovalRequested { approval_id, .. } => {
                run.answer(&approval_id, ApprovalDecision::AllowOnce).await.unwrap();
                tokio::time::sleep(Duration::from_secs(3)).await;
                run.interrupt().await.unwrap();
            }
            AgentEvent::TurnEnded { outcome } => {
                assert_eq!(outcome, TurnOutcome::Interrupted);
                break;
            }
            _ => {}
        }
    }
    run.shutdown().await.unwrap();
}
