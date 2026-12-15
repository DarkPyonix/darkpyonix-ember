//! The real Claude Code end to end (SPEC FR-A2 acceptance: read, edit, run a command; then native
//! resume, FR-S2; then an interrupt). Uses the real `claude` CLI and an Anthropic credential, which
//! CI does not have, so it is built only with the feature `live-cli`:
//! `cargo test --locked --features live-cli --test live_claude_code -- --nocapture`
//! (`EMBER_CLAUDE_BIN` picks the binary).
// SPEC FR-A2 wait: the Anthropic credential for a CI runner (#1426).
#![cfg(feature = "live-cli")]

use std::time::Duration;

use ember_server::agents::claude_code::ClaudeCodeAdapter;
use ember_server::agents::{AgentAdapter, AgentRun, StartRequest};
use ember_server::events::{AgentEvent, ApprovalDecision, TurnOutcome};
use tokio::sync::mpsc;

async fn next(rx: &mut mpsc::Receiver<AgentEvent>, secs: u64) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(secs), rx.recv())
        .await
        .expect("timed out waiting for an agent event")
        .expect("agent event channel closed")
}

/// Collect events until `TurnEnded`, answering approvals with `decide`; interrupt shortly after
/// the first call of `interrupt_on_tool`.
async fn run_turn(
    run: &mut Box<dyn AgentRun>,
    rx: &mut mpsc::Receiver<AgentEvent>,
    decide: ApprovalDecision,
    interrupt_on_tool: Option<&str>,
) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    loop {
        let ev = next(rx, 240).await;
        if !matches!(ev, AgentEvent::AssistantDelta { .. }) {
            eprintln!("event: {ev:?}");
        }
        match &ev {
            AgentEvent::ApprovalRequested { approval_id, .. } => {
                run.answer(approval_id, decide).await.unwrap();
            }
            AgentEvent::ToolCall { name, .. } if Some(name.as_str()) == interrupt_on_tool => {
                seen.push(ev);
                let id = approval_pending_or_running(rx, run, decide, &mut seen).await;
                if matches!(seen.last(), Some(AgentEvent::TurnEnded { .. })) {
                    return seen;
                }
                eprintln!("interrupting after {id}");
                run.interrupt().await.unwrap();
                continue;
            }
            _ => {}
        }
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        seen.push(ev);
        if done {
            return seen;
        }
    }
}

/// After a tool call we want to interrupt: answer its approval if one comes, then give the tool
/// two seconds to be running.
async fn approval_pending_or_running(
    rx: &mut mpsc::Receiver<AgentEvent>,
    run: &mut Box<dyn AgentRun>,
    decide: ApprovalDecision,
    seen: &mut Vec<AgentEvent>,
) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut what = "tool call".to_string();
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        eprintln!("event: {ev:?}");
        if let AgentEvent::ApprovalRequested { approval_id, .. } = &ev {
            run.answer(approval_id, decide).await.unwrap();
            what = format!("approval {approval_id}");
        }
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        seen.push(ev);
        if done {
            break;
        }
    }
    what
}

#[tokio::test]
async fn real_claude_read_edit_run_then_resume() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("ember::claude=debug")
        .with_test_writer()
        .try_init();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::write(cwd.join("notes.txt"), "colour: alpha\n").unwrap();
    let adapter = ClaudeCodeAdapter::from_env();
    assert!(adapter.detect().await.installed, "claude not installed");
    let req = |resume: Option<String>| StartRequest {
        cwd: cwd.clone(),
        resume_native_id: resume,
        model: Some("haiku".into()),
        env: Vec::new(),
        instructions: None,
        remote: None,
        mcp_servers: Vec::new(),
        computer: None,
        runs: None,
        fork_from: None,
        mem_limit_mb: None,
        allowed_tools: Vec::new(),
        sandbox: None,
        plan: false,
        effort: None,
        plugin_dirs: Vec::new(),
        skill_gate: None,
    };

    // Turn 1: read, edit (needs approval in the default permission mode), run a command.
    let (tx, mut rx) = mpsc::channel(1024);
    let mut run = adapter.start(req(None), tx).await.unwrap();
    run.send(
        "Use the Read tool on notes.txt, then use the Edit tool to change alpha to beta in it, \
         then run the shell command `grep -c beta notes.txt` with the Bash tool. Reply briefly.",
    )
    .await
    .unwrap();
    let events = run_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce, None).await;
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
    for tool in ["Read", "Edit", "Bash"] {
        assert!(calls.contains(&tool), "missing {tool} in {calls:?}");
    }
    assert!(events.iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { .. })));
    let results = events.iter().filter(|e| matches!(e, AgentEvent::ToolResult { .. })).count();
    assert!(results >= 3, "{results} tool results");
    assert!(events.iter().any(|e| matches!(e, AgentEvent::AssistantDelta { .. })));
    assert!(events.iter().any(|e| matches!(e, AgentEvent::AssistantMessage { .. })));
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Usage { .. })));
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    assert!(std::fs::read_to_string(cwd.join("notes.txt")).unwrap().contains("beta"));
    run.shutdown().await.unwrap();

    // Turn 2: native resume remembers the conversation.
    let (tx, mut rx) = mpsc::channel(1024);
    let mut run = adapter.start(req(Some(native_id.clone())), tx).await.unwrap();
    run.send("Which word did you replace alpha with? Answer with that one word only.")
        .await
        .unwrap();
    let events = run_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce, None).await;
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AssistantMessage { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.to_lowercase().contains("beta"), "resumed reply: {text}");
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));

    // Turn 3, same process: interrupt a long-running command.
    run.send(
        "Run the shell command `ping -c 60 127.0.0.1` with the Bash tool (not in the background). \
         Do nothing else.",
    )
    .await
    .unwrap();
    let events = run_turn(&mut run, &mut rx, ApprovalDecision::AllowAlways, Some("Bash")).await;
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted }));
    run.shutdown().await.unwrap();
}
