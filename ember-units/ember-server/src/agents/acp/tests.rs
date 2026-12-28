//! ACP adapter tests against the in-process fake agent ([`super::fake_agent`]) and unit tests of
//! the pieces (configuration, mapping, file slicing, terminal output).

use std::path::Path;
use std::time::Duration;

use super::fake_agent::{self, FakeOptions};
use super::*;

type Events = mpsc::Receiver<AgentEvent>;

fn setup(cwd: &Path) -> Setup {
    Setup {
        cwd: cwd.to_path_buf(),
        resume_native_id: None,
        fork_from: None,
        mcp_servers: Vec::new(),
        computer: None,
        runs: None,
        prepend_instructions: None,
        agent: "acp".into(),
    }
}

async fn start(opts: FakeOptions, setup: Setup) -> anyhow::Result<(AcpRun, Events)> {
    let (client, agent) = tokio::io::duplex(1 << 20);
    tokio::spawn(fake_agent::run(agent, opts));
    let (r, w) = tokio::io::split(client);
    let (tx, rx) = mpsc::channel(1024);
    let run = connect(r, w, None, setup, tx).await?;
    Ok((run, rx))
}

async fn next(rx: &mut Events) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("event channel closed")
}

/// Send `text` and collect events through `TurnEnded`, answering approvals with `decision`.
async fn turn(run: &mut AcpRun, rx: &mut Events, text: &str, decision: ApprovalDecision) -> Vec<AgentEvent> {
    run.send(text).await.unwrap();
    collect_turn(run, rx, decision).await
}

async fn collect_turn(run: &mut AcpRun, rx: &mut Events, decision: ApprovalDecision) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    loop {
        let ev = next(rx).await;
        if let AgentEvent::ApprovalRequested { approval_id, .. } = &ev {
            run.answer(approval_id, decision).await.unwrap();
        }
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        out.push(ev);
        if done {
            return out;
        }
    }
}

fn messages(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AssistantMessage { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn last_message(events: &[AgentEvent]) -> String {
    messages(events).pop().unwrap_or_default()
}

async fn new_session(opts: FakeOptions, cwd: &Path) -> (AcpRun, Events) {
    let (run, mut rx) = start(opts, setup(cwd)).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    (run, rx)
}

#[tokio::test]
async fn prompt_streams_a_message_with_usage() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "hello", ApprovalDecision::AllowOnce).await;
    assert_eq!(
        events,
        vec![
            AgentEvent::AssistantDelta { text: "Hi ".into() },
            AgentEvent::AssistantDelta { text: "there".into() },
            AgentEvent::AssistantMessage { text: "Hi there".into() },
            AgentEvent::Usage { input_tokens: 10, output_tokens: 5 },
            AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
        ]
    );
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn allowed_tool_call_reads_and_writes_the_file_here() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "alpha\n").unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, &format!("edit {}", file.display()), ApprovalDecision::AllowOnce).await;

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\nbeta\n");
    // The message before the tool call is finished before the call is shown.
    assert_eq!(messages(&events), vec!["Editing.".to_string(), "chosen allow-once".to_string()]);
    let path = file.to_string_lossy().into_owned();
    let call = events.iter().position(|e| matches!(e, AgentEvent::ToolCall { .. })).unwrap();
    assert_eq!(
        events[call],
        AgentEvent::ToolCall {
            call_id: "t1".into(),
            name: "edit".into(),
            input: json!({ "title": format!("Edit {path}"), "kind": "edit",
                           "input": { "path": path }, "locations": [{ "path": path }] }),
        }
    );
    assert!(matches!(&events[call + 1], AgentEvent::ApprovalRequested { tool, .. } if tool == "edit"));
    let result = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult { call_id, output, is_error } if call_id == "t1" => Some((output.clone(), *is_error)),
            _ => None,
        })
        .unwrap();
    assert!(!result.1);
    assert!(result.0.contains("+beta"), "diff rendered: {}", result.0);
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn always_allow_and_deny_pick_options_by_kind() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt");
    std::fs::write(&file, "alpha\n").unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;

    let events = turn(&mut run, &mut rx, &format!("edit {}", file.display()), ApprovalDecision::AllowAlways).await;
    assert_eq!(last_message(&events), "chosen allow-always");

    let events = turn(&mut run, &mut rx, &format!("edit {}", file.display()), ApprovalDecision::Deny).await;
    assert_eq!(last_message(&events), "chosen reject-once");
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::ToolResult { output, is_error: true, .. } if output == "rejected")));
    // Allowed once, then denied: one `beta` line only.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\nbeta\n");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn read_text_file_honours_line_and_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lines.txt");
    std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, &format!("readlines {}", file.display()), ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "two\n");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_runs_a_command_and_reports_its_output_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "run", ApprovalDecision::AllowOnce).await;
    let msg = last_message(&events);
    assert!(msg.starts_with("exit 3 output "), "{msg}");
    assert!(msg.contains("out") && msg.contains("err"), "{msg}");
    // The tool result embeds the (released) terminal's output.
    let output = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult { call_id, output, .. } if call_id == "t2" => Some(output.clone()),
            _ => None,
        })
        .unwrap();
    assert!(output.contains("out") && output.contains("err"), "{output}");
    run.shutdown().await.unwrap();
}

/// FR-L18.11: a `terminal/create` is recorded as one run of the session with its command, output
/// and exit, while the agent's own result stays as without the record.
#[tokio::test]
async fn fr_l18_11_a_terminal_create_records_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let runs = crate::runs::Runs::open_in_memory().unwrap();
    let setup = Setup { runs: Some(runs.recorder("s1")), ..setup(dir.path()) };
    let (mut run, mut rx) = start(FakeOptions::default(), setup).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    let events = turn(&mut run, &mut rx, "run", ApprovalDecision::AllowOnce).await;
    let msg = last_message(&events);
    assert!(msg.starts_with("exit 3 output "), "{msg}");
    let list = runs.list("s1").unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    let r = &list[0];
    assert_eq!(r.command, vec!["sh", "-c", "printf out; printf err 1>&2; exit 3"]);
    assert_eq!((r.state, r.exit_code), (crate::runs::RunState::Exited, Some(3)));
    let listed = serde_json::to_value(r).unwrap();
    assert_eq!(listed["cwd"], dir.path().display().to_string().as_str());
    run.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_kill_stops_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "kill", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "signal SIGKILL");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn plan_appears_as_a_plan_tool_call() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "plan", ApprovalDecision::AllowOnce).await;
    assert!(matches!(&events[0], AgentEvent::ToolCall { name, .. } if name == "Plan"));
    assert!(matches!(&events[1],
        AgentEvent::ToolResult { output, is_error: false, .. } if output == "[completed] Read\n[pending] Edit"));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupt_cancels_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    run.send("slow").await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::ToolCall { .. }));
    run.interrupt().await.unwrap();
    let events = collect_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce).await;
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted }));
    // The session goes on.
    let events = turn(&mut run, &mut rx, "hello", ApprovalDecision::AllowOnce).await;
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupt_answers_pending_permissions_with_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    run.send("slow-permission").await.unwrap();
    let approval = loop {
        if let AgentEvent::ApprovalRequested { approval_id, tool, .. } = next(&mut rx).await {
            assert_eq!(tool, "delete");
            break approval_id;
        }
    };
    run.interrupt().await.unwrap();
    let mut events = Vec::new();
    loop {
        let ev = next(&mut rx).await;
        let done = matches!(ev, AgentEvent::TurnEnded { .. });
        events.push(ev);
        if done {
            break;
        }
    }
    assert_eq!(last_message(&events), "permission cancelled");
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted }));
    assert!(run.answer(&approval, ApprovalDecision::AllowOnce).await.is_err());
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn messages_sent_mid_turn_are_queued() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    run.send("echo first").await.unwrap();
    run.send("echo second").await.unwrap();
    let a = collect_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce).await;
    let b = collect_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&a), "echo first");
    assert_eq!(last_message(&b), "echo second");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn instructions_without_an_argument_go_in_front_of_the_first_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.prepend_instructions = Some("RULES".into());
    let (mut run, mut rx) = start(FakeOptions::default(), s).await.unwrap();
    next(&mut rx).await; // NativeSession
    // Only the first prompt of the process carries the instructions.
    run.send("hi").await.unwrap();
    let _ = collect_turn(&mut run, &mut rx, ApprovalDecision::AllowOnce).await;
    let events = turn(&mut run, &mut rx, "echo again", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "echo again");
    run.shutdown().await.unwrap();

    let mut s = setup(dir.path());
    s.prepend_instructions = Some("echo RULES".into());
    let (mut run, mut rx) = start(FakeOptions::default(), s).await.unwrap();
    next(&mut rx).await;
    let events = turn(&mut run, &mut rx, "hi", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "echo RULES\n\nhi");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn mcp_servers_are_passed_to_session_new() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.mcp_servers = vec![McpServer {
        name: "ember-browser".into(),
        command: "/usr/bin/npx".into(),
        args: vec!["-y".into(), "x".into()],
        startup_timeout_secs: None,
        always_load: false,
        env: vec![],
    }];
    let (mut run, mut rx) = start(FakeOptions::default(), s).await.unwrap();
    next(&mut rx).await;
    let events = turn(&mut run, &mut rx, "mcp?", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "mcp=ember-browser");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn load_resumes_natively_without_re_emitting_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.resume_native_id = Some("old-1".into());
    let (mut run, mut rx) = start(FakeOptions { load: true, ..Default::default() }, s).await.unwrap();
    // The replay (a message and a tool call) is dropped: the native id comes first.
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "old-1".into() });
    let events = turn(&mut run, &mut rx, "setup?", ApprovalDecision::AllowOnce).await;
    assert_eq!(
        events,
        vec![
            AgentEvent::AssistantDelta { text: "setup=load".into() },
            AgentEvent::AssistantMessage { text: "setup=load".into() },
            AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
        ]
    );
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn resume_is_preferred_over_load() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.resume_native_id = Some("old-2".into());
    let (mut run, mut rx) = start(FakeOptions { load: true, resume: true, ..Default::default() }, s).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "old-2".into() });
    let events = turn(&mut run, &mut rx, "setup?", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "setup=resume");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fork_uses_session_fork_and_announces_the_new_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.fork_from = Some(ForkFrom { native_id: "parent-1".into(), keep_turns: None });
    let (mut run, mut rx) = start(FakeOptions { fork: true, ..Default::default() }, s).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "parent-1-fork".into() });
    let events = turn(&mut run, &mut rx, "setup?", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "setup=fork");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fork_without_the_capability_fails_so_the_copy_can_take_over() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.fork_from = Some(ForkFrom { native_id: "parent-1".into(), keep_turns: None });
    let err = start(FakeOptions::default(), s).await.err().expect("must fail");
    assert!(format!("{err:#}").contains("session/fork"), "{err:#}");
}

#[tokio::test]
async fn an_agent_that_cannot_resume_starts_a_new_session_with_a_notice() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.resume_native_id = Some("old-3".into());
    let (mut run, mut rx) = start(FakeOptions::default(), s).await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::Notice { message } if message.contains("old-3")));
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    let events = turn(&mut run, &mut rx, "setup?", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "setup=new");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn another_protocol_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let err = start(FakeOptions { version: 2, ..Default::default() }, setup(dir.path())).await.err().unwrap();
    assert!(format!("{err:#}").contains("protocol version"), "{err:#}");
}

#[tokio::test]
async fn unsupported_agent_requests_get_method_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "elicit", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "elicitation error -32601");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn agent_exit_mid_turn_fails_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "exit", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "bye");
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Error { .. })));
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Failed }));
}

// ---------------------------------------------------------------------------------------------
// Units

#[test]
fn configs_parse_presets_overrides_and_custom_agents() {
    let configs = parse_configs(
        r#"["omp", {"name": "gemini", "command": "gemini", "args": ["--experimental-acp"],
                    "env": {"A": "1"}}]"#,
        |name| (name == "omp").then(|| PathBuf::from("/opt/omp")),
    )
    .unwrap();
    assert_eq!(configs[0], AcpConfig::preset("omp", Some("/opt/omp".into())).unwrap());
    assert_eq!(configs[0].command, PathBuf::from("/opt/omp"));
    assert_eq!(configs[0].args, ["acp"]);
    assert_eq!(configs[1].name, "gemini");
    assert_eq!(configs[1].args, ["--experimental-acp"]);
    assert_eq!(configs[1].version_args, ["--version"]);
    assert_eq!(configs[1].env, [("A".to_string(), "1".to_string())]);
    // The override keeps the preset's other fields (the Gemini model template, FR-A10e).
    assert_eq!(configs[1].model_args, ["-m", "{model}"]);

    // An object named like a preset overrides only what it sets.
    let c = parse_configs(r#"[{"name": "omp", "args": ["acp", "--no-lsp"]}]"#, |_| None).unwrap();
    assert_eq!(c[0].command, PathBuf::from("omp"));
    assert_eq!(c[0].args, ["acp", "--no-lsp"]);
    assert_eq!(c[0].model_args, ["--model", "{model}"]);

    assert!(parse_configs(r#"["nope"]"#, |_| None).is_err());
    assert!(parse_configs(r#"[{"name": "x"}]"#, |_| None).is_err(), "command required");
    assert!(parse_configs(r#"["omp", "omp"]"#, |_| None).is_err(), "duplicate");
    assert!(parse_configs(r#"[{"name": "codex", "command": "c"}]"#, |_| None).is_err(), "built-in name");
    assert!(parse_configs(r#"[{"name": "antigravity", "command": "c"}]"#, |_| None).is_err(), "built-in name");
    assert!(parse_configs(r#"[{"name": "a", "command": "c", "typo": 1}]"#, |_| None).is_err());
    assert!(parse_configs("{}", |_| None).is_err());
}

#[test]
fn omp_process_args_carry_model_and_instructions() {
    let omp = AcpConfig::preset("omp", None).unwrap();
    assert_eq!(omp.process_args(&StartRequest::default()), ["acp"]);
    let req = StartRequest {
        model: Some("sonnet".into()),
        instructions: Some("use ember-a2a".into()),
        ..Default::default()
    };
    assert_eq!(
        omp.process_args(&req),
        ["acp", "--model", "sonnet", "--append-system-prompt", "use ember-a2a"]
    );
}

#[tokio::test]
async fn adapter_registers_its_kind_and_detects_a_missing_binary() {
    let mut config = AcpConfig::preset("omp", Some("/nonexistent/omp-for-ember-test".into())).unwrap();
    config.name = "omp-test-missing".into();
    let adapter = AcpAdapter::new(config).unwrap();
    assert_eq!(adapter.kind().as_str(), "omp-test-missing");
    assert_eq!(AgentKind::parse("omp-test-missing"), Some(adapter.kind()));
    let d = adapter.detect().await;
    assert!(!d.installed);
    assert_eq!(d.version, None);
}

#[test]
fn versions_are_the_last_word_of_the_first_line() {
    assert_eq!(parse_version("omp 18.5.0\n").as_deref(), Some("18.5.0"));
    assert_eq!(parse_version("\n18.5.0\n").as_deref(), Some("18.5.0"));
    assert_eq!(parse_version(""), None);
}

#[test]
fn line_slicing_is_one_based_and_keeps_newlines() {
    let t = "a\nb\nc";
    assert_eq!(slice_lines(t, None, None), t);
    assert_eq!(slice_lines(t, Some(2), None), "b\nc");
    assert_eq!(slice_lines(t, Some(1), Some(2)), "a\nb\n");
    assert_eq!(slice_lines(t, Some(9), Some(1)), "");
    assert_eq!(slice_lines(t, None, Some(1)), "a\n");
}

#[test]
fn terminal_output_truncates_from_the_front_at_a_char_boundary() {
    let mut b = OutputBuf::new(5);
    b.push("ab".as_bytes());
    assert_eq!((b.text().as_str(), b.truncated), ("ab", false));
    b.push("cdé".as_bytes()); // 6 bytes in all: `a` goes
    assert_eq!((b.text().as_str(), b.truncated), ("bcdé", true));
    let mut b = OutputBuf::new(2);
    b.push("xéy".as_bytes()); // x, 0xC3, 0xA9, y: keeps 0xA9 y; the orphan byte is skipped
    assert_eq!(b.text(), "y");
}

/// FR-A5: an agent that can only be allowed for good says so with the request; "once" sends it no
/// allow, and "always" sends its option.
#[tokio::test]
async fn fr_a5_an_agent_without_allow_once_is_marked_and_never_allowed_for_good_by_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    for (decision, said) in [
        (ApprovalDecision::AllowOnce, "outcome cancelled"),
        (ApprovalDecision::AllowAlways, "outcome for-good"),
    ] {
        let events = turn(&mut run, &mut rx, "always-only", decision).await;
        assert!(
            events.iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { no_allow_once: true, .. })),
            "{events:?}"
        );
        assert_eq!(last_message(&events), said);
    }
    run.shutdown().await.unwrap();
}

#[test]
fn fr_a5_options_are_chosen_by_kind_and_once_never_becomes_always() {
    let all = vec![
        json!({ "optionId": "a1", "kind": "allow_once" }),
        json!({ "optionId": "a2", "kind": "allow_always" }),
        json!({ "optionId": "r1", "kind": "reject_once" }),
        json!({ "optionId": "r2", "kind": "reject_always" }),
    ];
    assert_eq!(choose_option(&all, ApprovalDecision::AllowOnce).as_deref(), Some("a1"));
    assert_eq!(choose_option(&all, ApprovalDecision::AllowAlways).as_deref(), Some("a2"));
    assert_eq!(choose_option(&all, ApprovalDecision::Deny).as_deref(), Some("r1"));
    let only_always = vec![json!({ "optionId": "x", "kind": "allow_always" })];
    assert_eq!(choose_option(&only_always, ApprovalDecision::AllowOnce), None);
    assert_eq!(choose_option(&only_always, ApprovalDecision::AllowAlways).as_deref(), Some("x"));
    assert_eq!(choose_option(&only_always, ApprovalDecision::Deny), None);
    assert!(no_allow_once(&only_always));
    // The narrower option may stand in for the wider one.
    let only_once = vec![json!({ "optionId": "o", "kind": "allow_once" })];
    assert_eq!(choose_option(&only_once, ApprovalDecision::AllowAlways).as_deref(), Some("o"));
    // An agent with neither allows nothing at all; that is not "only for good".
    for options in [all, only_once, vec![json!({ "optionId": "r", "kind": "reject_once" })], Vec::new()] {
        assert!(!no_allow_once(&options), "{options:?}");
    }
}

#[test]
fn stop_reasons_map_to_turn_outcomes() {
    let end = |r: Value, c| turn_end_events(&r, c).pop().unwrap();
    assert_eq!(end(json!({"stopReason": "end_turn"}), false), AgentEvent::TurnEnded { outcome: TurnOutcome::Completed });
    assert_eq!(end(json!({"stopReason": "cancelled"}), false), AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted });
    assert_eq!(end(json!({"stopReason": "end_turn"}), true), AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted });
    let refusal = turn_end_events(&json!({"stopReason": "refusal"}), false);
    assert!(matches!(&refusal[0], AgentEvent::Notice { message } if message.contains("refused")));
    assert_eq!(refusal[1], AgentEvent::TurnEnded { outcome: TurnOutcome::Completed });
}

#[test]
fn message_ids_split_messages() {
    let host = Host::new("/".into(), None, None);
    let mut m = Mapper::default();
    let chunk = |id: &str, t: &str| json!({ "sessionUpdate": "agent_message_chunk", "messageId": id,
                                             "content": { "type": "text", "text": t } });
    let mut out = m.on_update(&chunk("a", "one"), &host);
    out.extend(m.on_update(&chunk("b", "two"), &host));
    out.extend(m.end_turn());
    assert_eq!(
        out,
        vec![
            AgentEvent::AssistantDelta { text: "one".into() },
            AgentEvent::AssistantMessage { text: "one".into() },
            AgentEvent::AssistantDelta { text: "two".into() },
            AgentEvent::AssistantMessage { text: "two".into() },
        ]
    );
}

fn chunk(text: &str) -> String {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{
        "sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":text}}}})
    .to_string()
}

#[test]
fn fr_s8_drain_ends_on_the_prompt_response_or_an_unanswerable_request() {
    assert!(!drain_ends_turn(&chunk("a")));
    assert!(!drain_ends_turn("not json"));
    assert!(drain_ends_turn(r#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}"#));
    assert!(drain_ends_turn(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32603,"message":"x"}}"#));
    assert!(drain_ends_turn(r#"{"jsonrpc":"2.0","id":9,"method":"session/request_permission","params":{}}"#));
    assert!(drain_ends_turn(r#"{"jsonrpc":"2.0","id":9,"method":"fs/read_text_file","params":{}}"#));
}

#[test]
fn fr_s8_drained_acp_turn_becomes_deltas_a_message_usage_and_the_turn_end() {
    let lines = vec![
        chunk("tick 1 "),
        chunk("tick 2 "),
        r#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":4}}}"#
            .to_string(),
    ];
    let out = translate_drained_lines(&lines);
    assert_eq!(
        out,
        vec![
            AgentEvent::AssistantDelta { text: "tick 1 ".into() },
            AgentEvent::AssistantDelta { text: "tick 2 ".into() },
            AgentEvent::AssistantMessage { text: "tick 1 tick 2 ".into() },
            AgentEvent::Usage { input_tokens: 3, output_tokens: 4 },
            AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
        ]
    );
}

#[test]
fn fr_s8_drained_acp_turn_without_an_end_flushes_the_message_and_leaves_the_turn_open() {
    let lines = vec![
        chunk("half "),
        r#"{"jsonrpc":"2.0","id":9,"method":"session/request_permission","params":{"toolCall":{}}}"#.to_string(),
        chunk("never read"),
    ];
    let out = translate_drained_lines(&lines);
    assert_eq!(
        out,
        vec![
            AgentEvent::AssistantDelta { text: "half ".into() },
            AgentEvent::AssistantMessage { text: "half ".into() },
        ]
    );
}

#[test]
fn fr_s8_drained_acp_error_response_fails_the_turn() {
    let lines = vec![r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32603,"message":"boom"}}"#.to_string()];
    let out = translate_drained_lines(&lines);
    assert_eq!(
        out,
        vec![
            AgentEvent::Error { message: "ACP session/prompt failed: boom".into() },
            AgentEvent::TurnEnded { outcome: TurnOutcome::Failed },
        ]
    );
}

/// A `session/update` line carrying `update`, as drained from a surviving agent.
fn update_line(update: Value) -> String {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":update}}).to_string()
}

fn text_content(text: &str) -> Value {
    json!([{ "type": "content", "content": { "type": "text", "text": text } }])
}

fn stored_call(id: &str) -> AgentEvent {
    AgentEvent::ToolCall {
        call_id: id.into(),
        name: "execute".into(),
        input: json!({ "title": "build", "kind": "execute" }),
    }
}

const PROMPT_DONE: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}"#;

/// #310: the call was announced and stored before the crash; its updates are drained. The fresh
/// mapper must not announce it a second time, and the final update becomes its result.
#[test]
fn fr_s8_drain_applies_an_update_to_a_stored_tool_call_without_repeating_it() {
    let stored = vec![AgentEvent::UserMessage { text: "go".into() }, stored_call("t1")];
    let lines = vec![
        update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "in_progress" })),
        update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
            "content": text_content("done") })),
        PROMPT_DONE.to_string(),
    ];
    assert_eq!(
        translate_drained_lines_after(&lines, &stored),
        vec![
            AgentEvent::ToolResult { call_id: "t1".into(), output: "done".into(), is_error: false },
            AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
        ]
    );
}

/// #310: a failed final status reaches the stored call as an error result.
#[test]
fn fr_s8_drain_applies_a_failed_status_to_a_stored_tool_call() {
    let stored = vec![stored_call("t1")];
    let lines = vec![update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
        "status": "failed", "content": text_content("exit 1") }))];
    assert_eq!(
        translate_drained_lines_after(&lines, &stored),
        vec![AgentEvent::ToolResult { call_id: "t1".into(), output: "exit 1".into(), is_error: true }]
    );
}

/// #310: the line that finished the call was stored but not acknowledged, so the shim replays it
/// (or the agent repeats the announcement). Nothing of it is stored again.
#[test]
fn fr_s8_drain_drops_a_repeated_announcement_and_a_repeated_result() {
    let stored = vec![
        stored_call("t1"),
        AgentEvent::ToolResult { call_id: "t1".into(), output: "done".into(), is_error: false },
    ];
    let lines = vec![
        update_line(json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "build",
            "kind": "execute", "status": "pending" })),
        update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
            "content": text_content("done") })),
    ];
    assert_eq!(translate_drained_lines_after(&lines, &stored), Vec::<AgentEvent>::new());
}

/// #310: a call that starts during the drain is stored once, beside a stored one.
#[test]
fn fr_s8_drain_stores_a_new_tool_call_once() {
    let stored = vec![stored_call("t1")];
    let lines = vec![
        update_line(json!({ "sessionUpdate": "tool_call", "toolCallId": "t2", "title": "list",
            "kind": "read", "status": "pending" })),
        update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "in_progress" })),
        update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "completed",
            "content": text_content("two") })),
    ];
    assert_eq!(
        translate_drained_lines_after(&lines, &stored),
        vec![
            AgentEvent::ToolCall {
                call_id: "t2".into(),
                name: "read".into(),
                input: json!({ "title": "list", "kind": "read" }),
            },
            AgentEvent::ToolResult { call_id: "t2".into(), output: "two".into(), is_error: false },
        ]
    );
}

/// #310: the agent announced the call before the crash but the announcement was never stored.
/// Whether the drain sees the replayed `tool_call` or only an update, the call is stored once.
#[test]
fn fr_s8_drain_stores_a_call_whose_announcement_was_not_stored() {
    let expected = vec![
        AgentEvent::ToolCall {
            call_id: "t3".into(),
            name: "execute".into(),
            input: json!({ "title": "build", "kind": "execute" }),
        },
        AgentEvent::ToolResult { call_id: "t3".into(), output: "three".into(), is_error: false },
    ];
    let replayed = vec![
        update_line(json!({ "sessionUpdate": "tool_call", "toolCallId": "t3", "title": "build",
            "kind": "execute", "status": "pending" })),
        update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t3", "status": "completed",
            "content": text_content("three") })),
    ];
    assert_eq!(translate_drained_lines_after(&replayed, &[]), expected);
    let update_only = vec![update_line(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t3",
        "title": "build", "kind": "execute", "status": "completed", "content": text_content("three") }))];
    assert_eq!(translate_drained_lines_after(&update_only, &[]), expected);
}

/// #310: ids are compared within the turn in flight. A call of an earlier, ended turn with the
/// same id (an agent that restarts its ids each turn) does not swallow the new call.
#[test]
fn fr_s8_drain_compares_tool_call_ids_within_the_turn_in_flight() {
    let stored = vec![
        stored_call("t1"),
        AgentEvent::ToolResult { call_id: "t1".into(), output: "first".into(), is_error: false },
        AgentEvent::TurnEnded { outcome: TurnOutcome::Completed },
        AgentEvent::UserMessage { text: "again".into() },
    ];
    let lines = vec![update_line(json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "build",
        "kind": "execute", "status": "completed", "content": text_content("second") }))];
    assert_eq!(
        translate_drained_lines_after(&lines, &stored),
        vec![
            stored_call("t1"),
            AgentEvent::ToolResult { call_id: "t1".into(), output: "second".into(), is_error: false },
        ]
    );
}

/// #310: plan calls get ids from a counter. It continues after the stored plans of the turn, so
/// a plan drained later is a new call and not the stored `acp-plan-1`.
#[test]
fn fr_s8_drain_numbers_a_plan_after_the_stored_plans() {
    let stored = vec![
        AgentEvent::ToolCall { call_id: "acp-plan-1".into(), name: "Plan".into(), input: json!({ "entries": [] }) },
        AgentEvent::ToolResult { call_id: "acp-plan-1".into(), output: String::new(), is_error: false },
    ];
    let lines = vec![update_line(json!({ "sessionUpdate": "plan",
        "entries": [{ "content": "ship", "status": "pending", "priority": "high" }] }))];
    let out = translate_drained_lines_after(&lines, &stored);
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(matches!(&out[0], AgentEvent::ToolCall { call_id, name, .. } if call_id == "acp-plan-2" && name == "Plan"), "{out:?}");
    assert_eq!(
        out[1],
        AgentEvent::ToolResult { call_id: "acp-plan-2".into(), output: "[pending] ship".into(), is_error: false }
    );
}

/// Without stored events the drain maps as before (#284).
#[test]
fn fr_s8_drain_without_stored_events_maps_like_the_plain_translation() {
    let lines = vec![chunk("tick 1 "), PROMPT_DONE.to_string()];
    assert_eq!(translate_drained_lines_after(&lines, &[]), translate_drained_lines(&lines));
}

#[test]
fn fr_s8_acp_adapter_drains_a_surviving_agent_and_does_not_rejoin_it() {
    let adapter = AcpAdapter::new(AcpConfig::preset("omp", None).unwrap()).unwrap();
    assert!(adapter.drains_shim());
    assert!(!adapter.rejoins_shim());
}

// ---------------------------------------------------------------------------------------------
// Gemini CLI preset (FR-A10..FR-A10f); the real CLI is not available, so the agent is the fake.

const GEMINI_AUTH_TEXT: &str =
    "sign in needed: set GEMINI_API_KEY (individual Google accounts are no longer served by the Gemini CLI, use Antigravity)";

fn gemini_setup(cwd: &Path) -> Setup {
    Setup { agent: "gemini".into(), ..setup(cwd) }
}

fn typed(events: &[AgentEvent]) -> Option<(String, String)> {
    events.iter().find_map(|e| match e {
        AgentEvent::TurnError { code, message } => Some((code.clone(), message.clone())),
        _ => None,
    })
}

#[test]
fn fr_a10_gemini_preset_fields() {
    let g = AcpConfig::preset("gemini", None).unwrap();
    assert_eq!(g.name, "gemini");
    assert_eq!(g.command, PathBuf::from("gemini"));
    assert_eq!(g.args, ["--acp"]);
    assert_eq!(g.version_args, ["--version"]);
    assert_eq!(g.model_args, ["-m", "{model}"]);
    assert!(g.instructions_args.is_empty(), "instructions go in front of the first prompt (FR-A10f)");
    assert_eq!(AcpConfig::preset("gemini", Some("/opt/g".into())).unwrap().command, PathBuf::from("/opt/g"));
}

#[test]
fn fr_a10_gemini_process_args_carry_the_model_and_no_instructions_flag() {
    let g = AcpConfig::preset("gemini", None).unwrap();
    assert_eq!(g.process_args(&StartRequest::default()), ["--acp"]);
    let req = StartRequest { model: Some("gemini-2.5-pro".into()), instructions: Some("x".into()), ..Default::default() };
    assert_eq!(g.process_args(&req), ["--acp", "-m", "gemini-2.5-pro"]);
    assert_eq!(g.process_args_with(&["--experimental-acp".to_string()], &req), ["--experimental-acp", "-m", "gemini-2.5-pro"]);
}

#[test]
fn fr_a10_gemini_is_opt_in_like_omp_and_overridable() {
    let c = parse_configs(r#"["gemini"]"#, |n| (n == "gemini").then(|| PathBuf::from("/opt/g"))).unwrap();
    assert_eq!(c, [AcpConfig::preset("gemini", Some("/opt/g".into())).unwrap()]);
    let o = parse_configs(r#"[{"name": "gemini", "args": ["--experimental-acp"], "model_args": []}]"#, |_| None).unwrap();
    assert_eq!(o[0].args, ["--experimental-acp"]);
    assert!(o[0].model_args.is_empty());
    assert_eq!(o[0].fallback_args(), None, "an overridden argument list is never retried");
    assert_eq!(c[0].fallback_args(), Some(vec!["--experimental-acp".to_string()]));
    assert_eq!(AcpConfig::preset("omp", None).unwrap().fallback_args(), None);
}

#[test]
fn fr_a10_flag_rejection_is_decided_from_the_output() {
    for rejected in [
        "Unknown argument: acp\n",
        "error: unknown option '--acp'",
        "gemini: unrecognized option `--acp'",
        "Unrecognised flag --acp",
        "Invalid argument: --acp",
        "\nUsage: gemini [options]\nUnknown arguments: acp, a\n",
    ] {
        assert!(rejects_acp_flag(rejected), "{rejected:?}");
    }
    for other in [
        "",
        "Error: GEMINI_API_KEY is not set",
        "listening on stdio",
        "ECONNREFUSED 127.0.0.1:443",
        "Authentication required",
    ] {
        assert!(!rejects_acp_flag(other), "{other:?}");
    }
}

#[test]
fn fr_a10_rpc_errors_are_classified_by_a_heuristic() {
    let e = |code: i64, m: &str| RpcError::new(code, m);
    use ErrorClass::*;
    assert_eq!(classify_rpc_error(&e(-32000, "Authentication required")), Some(AuthRequired));
    assert_eq!(classify_rpc_error(&e(-32603, "Please set an Auth method in your settings")), None);
    assert_eq!(classify_rpc_error(&e(-32603, "Failed to login. API key not valid")), Some(AuthRequired));
    assert_eq!(classify_rpc_error(&e(-32603, "request failed with status 401")), Some(AuthRequired));
    assert_eq!(classify_rpc_error(&e(-32603, "RESOURCE_EXHAUSTED: Quota exceeded")), Some(QuotaExceeded));
    assert_eq!(classify_rpc_error(&e(-32603, "[429 Too Many Requests]")), Some(QuotaExceeded));
    assert_eq!(classify_rpc_error(&e(-32603, "You have exhausted your quota")), Some(QuotaExceeded));
    assert_eq!(classify_rpc_error(&e(-32000, "API key quota exceeded")), Some(QuotaExceeded), "quota wins");
    let with_data = RpcError { data: Some("{\"status\":\"RESOURCE_EXHAUSTED\"}".into()), ..e(-32603, "Internal error") };
    assert_eq!(classify_rpc_error(&with_data), Some(QuotaExceeded), "the data is read too");
    assert_eq!(classify_rpc_error(&e(-32603, "boom")), None);
    assert_eq!(classify_rpc_error(&e(-32603, "error 4290 in parser")), None, "429 only as a whole number");
}

#[tokio::test]
async fn fr_a10b_an_authentication_error_on_a_prompt_is_the_typed_auth_required_and_the_session_lives() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = start(FakeOptions::default(), gemini_setup(dir.path())).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    let events = turn(&mut run, &mut rx, "auth-fail", ApprovalDecision::AllowOnce).await;
    assert_eq!(typed(&events), Some(("auth_required".into(), GEMINI_AUTH_TEXT.into())));
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Failed }));
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Error { .. })));
    let events = turn(&mut run, &mut rx, "echo again", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "echo again");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10b_another_agent_gets_the_generic_sign_in_text() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = new_session(FakeOptions::default(), dir.path()).await;
    let events = turn(&mut run, &mut rx, "auth-fail", ApprovalDecision::AllowOnce).await;
    let (code, message) = typed(&events).unwrap();
    assert_eq!(code, "auth_required");
    assert!(message.starts_with("sign in needed:") && !message.contains("GEMINI"), "{message}");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10b_session_new_asking_for_authentication_calls_authenticate_with_the_listed_key_method() {
    let dir = tempfile::tempdir().unwrap();
    let opts = FakeOptions { require_auth: true, key_ok: true, ..Default::default() };
    let (mut run, mut rx) = start(opts, gemini_setup(dir.path())).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    let events = turn(&mut run, &mut rx, "hello", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "Hi there");
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10b_without_a_key_the_session_start_does_not_crash_and_every_turn_says_auth_required() {
    let dir = tempfile::tempdir().unwrap();
    let opts = FakeOptions { require_auth: true, key_ok: false, ..Default::default() };
    let (mut run, mut rx) = start(opts, gemini_setup(dir.path())).await.unwrap();
    for _ in 0..2 {
        let events = turn(&mut run, &mut rx, "hello", ApprovalDecision::AllowOnce).await;
        assert_eq!(typed(&events), Some(("auth_required".into(), GEMINI_AUTH_TEXT.into())));
        assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Failed }));
        assert!(!events.iter().any(|e| matches!(e, AgentEvent::NativeSession { .. })));
    }
    // Interrupting before a session exists is harmless.
    run.interrupt().await.unwrap();
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10b_other_start_failures_still_fail_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let err = start(FakeOptions { version: 2, ..Default::default() }, gemini_setup(dir.path())).await.err().unwrap();
    assert!(format!("{err:#}").contains("protocol version"));
}

#[tokio::test]
async fn fr_a10c_a_quota_error_ends_the_turn_typed_and_the_next_turn_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = start(FakeOptions::default(), gemini_setup(dir.path())).await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::NativeSession { .. }));
    let events = turn(&mut run, &mut rx, "quota", ApprovalDecision::AllowOnce).await;
    let (code, message) = typed(&events).expect("a typed error");
    assert_eq!(code, "quota_exceeded");
    assert!(message.contains("RESOURCE_EXHAUSTED"), "the agent's own message is kept: {message}");
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Failed }));
    let events = turn(&mut run, &mut rx, "echo next", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "echo next");
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10c_an_unclassified_error_stays_a_plain_error() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = start(FakeOptions::default(), gemini_setup(dir.path())).await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::NativeSession { .. }));
    let events = turn(&mut run, &mut rx, "boom", ApprovalDecision::AllowOnce).await;
    assert!(typed(&events).is_none());
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Error { message } if message.contains("boom"))));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10d_usage_is_reported_only_when_the_agent_reports_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = start(FakeOptions::default(), gemini_setup(dir.path())).await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::NativeSession { .. }));
    let silent = turn(&mut run, &mut rx, "echo quiet", ApprovalDecision::AllowOnce).await;
    assert!(!silent.iter().any(|e| matches!(e, AgentEvent::Usage { .. })), "no invented usage: {silent:?}");
    let reported = turn(&mut run, &mut rx, "hello", ApprovalDecision::AllowOnce).await;
    assert!(reported.contains(&AgentEvent::Usage { input_tokens: 10, output_tokens: 5 }));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10f_instructions_go_in_front_of_the_first_prompt_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = gemini_setup(dir.path());
    s.prepend_instructions = Some("echo INSTR".into());
    let (mut run, mut rx) = start(FakeOptions::default(), s).await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::NativeSession { .. }));
    let first = turn(&mut run, &mut rx, "one", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&first), "echo INSTR\n\none");
    let second = turn(&mut run, &mut rx, "echo two", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&second), "echo two");
    run.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------------------------
// Redaction of upstream text (FR-A10), the env allow-list, the flag probe

const FAKE_KEY: &str = "AIzaSyD-FAKEFAKEFAKEFAKEFAKEFAKEFAKE123";

#[test]
fn fr_a10_redact_a_google_api_key() {
    assert_eq!(FAKE_KEY.len(), 39);
    let out = redact_upstream(&format!("request failed for key {FAKE_KEY}, retry"));
    assert_eq!(out, "request failed for key [redacted], retry");
    // Letters only: the generic rule (it needs a digit) cannot be what caught it.
    let letters = format!("AIza{}", "a".repeat(35));
    assert_eq!(redact_upstream(&format!("key={letters}")), "key=[redacted]");
    // One character short is not a key.
    let short = format!("AIza{}", "a".repeat(34));
    assert_eq!(redact_upstream(&short), short);
}

#[test]
fn fr_a10_redact_bearer_and_authorization_values() {
    let out = redact_upstream("401 with header Authorization: Bearer abc.def.ghi and more");
    assert!(!out.contains("abc.def.ghi") && out.contains("Authorization:") && out.contains("and more"), "{out}");
    let out = redact_upstream("sent bearer sometoken123 to server");
    assert_eq!(out, "sent [redacted] to server");
    let out = redact_upstream(r#"{"Authorization":"Basic dXNlcjpwYXNz"}"#);
    assert!(!out.contains("dXNlcjpwYXNz"), "{out}");
    let out = redact_upstream("authorization = Token plainsecret");
    assert!(!out.contains("plainsecret"), "{out}");
}

#[test]
fn fr_a10_redact_an_email_address() {
    let out = redact_upstream("quota for dev.person+x@mail.example.co.uk is exhausted.");
    assert_eq!(out, "quota for [redacted] is exhausted.");
    assert_eq!(redact_upstream("a @ b and user@localhost"), "a @ b and user@localhost");
}

#[test]
fn fr_a10_redact_a_long_hex_like_secret() {
    let hex = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b";
    assert_eq!(hex.len(), 40);
    assert_eq!(redact_upstream(&format!("token {hex} rejected")), "token [redacted] rejected");
    // 32 letters only, or 31 mixed characters, are left alone (known gap and known limit).
    let letters = "a".repeat(32);
    assert_eq!(redact_upstream(&letters), letters);
    let short = format!("{}1", "a".repeat(30));
    assert_eq!(redact_upstream(&short), short);
}

#[test]
fn fr_a10_redact_prefixed_tokens() {
    for secret in ["sk-proj-abcdEFGH1234", "ghp_abcdefghijklmnopqrstuvwxyz0123456789", "ya29.a0AfH6SMBxyz-123_abc"] {
        let out = redact_upstream(&format!("bad credential {secret} used"));
        assert_eq!(out, "bad credential [redacted] used", "{secret}");
    }
    assert_eq!(redact_upstream("the task-based flow"), "the task-based flow");
}

#[test]
fn fr_a10_redact_leaves_a_normal_sentence_unchanged() {
    for s in [
        "RESOURCE_EXHAUSTED: Quota exceeded for quota metric 'requests per minute'",
        "Authentication required (-32000)",
        "boom",
        "Request failed with status 429 Too Many Requests; retry in 30 seconds.",
    ] {
        assert_eq!(redact_upstream(s), s);
    }
}

#[test]
fn fr_a10_redact_caps_a_long_message_at_300_characters_with_an_ellipsis() {
    let out = redact_upstream(&"word ".repeat(200));
    assert_eq!(out.chars().count(), 300);
    assert!(out.ends_with("..."));
    let exact = "x".repeat(300);
    assert_eq!(redact_upstream(&exact), exact, "300 characters fit");
    assert_eq!(redact_upstream(&"y ".repeat(1000)).chars().count(), 300);
}

#[test]
fn fr_a10_redact_removes_newlines_and_control_characters() {
    let out = redact_upstream("line one\nline two\r\n\ttabbed\u{0}\u{1b}[31mred\u{7}\u{2028}end");
    assert!(!out.chars().any(|c| c.is_control()), "{out:?}");
    assert!(!out.contains('\u{2028}'));
    assert_eq!(out, "line one line two tabbed [31mred end");
}

#[test]
fn fr_a10_redact_a_multibyte_character_at_the_cap_boundary_does_not_panic() {
    for lead in [0, 1, 2, 3] {
        let text = format!("{}{}", "a".repeat(296 + lead), "한".repeat(50));
        let out = redact_upstream(&text);
        assert_eq!(out.chars().count(), 300, "{lead}");
        assert!(out.ends_with("..."));
    }
    let out = redact_upstream(&"🙂".repeat(400));
    assert_eq!(out.chars().count(), 300);
}

#[test]
fn fr_a10_redact_rpc_error_display_and_debug_hide_the_secret() {
    let e = RpcError { data: Some(format!("{{\"key\":\"{FAKE_KEY}\"}}")), ..RpcError::new(-32603, format!("bad {FAKE_KEY}")) };
    assert!(!e.to_string().contains("FAKEFAKE") && !format!("{e:?}").contains("FAKEFAKE"));
    assert!(!format!("{:#}", anyhow::Error::new(AcpRequestError { method: "m".into(), rpc: e.clone() })).contains("FAKEFAKE"));
    // The fields stay raw for the classifier.
    assert_eq!(classify_rpc_error(&RpcError::new(-32603, "RESOURCE_EXHAUSTED AIza")), Some(ErrorClass::QuotaExceeded));
}

#[test]
fn fr_a10_redact_the_failure_events_carry_no_raw_upstream_text() {
    let e = RpcError::new(-32603, format!("RESOURCE_EXHAUSTED for dev.person@example.com {FAKE_KEY}"));
    let events = turn_failure_events("gemini", &e);
    let AgentEvent::TurnError { code, message } = &events[0] else { panic!("{events:?}") };
    assert_eq!(code, "quota_exceeded");
    assert_eq!(message, "RESOURCE_EXHAUSTED for [redacted] [redacted]");
    let plain = turn_failure_events("gemini", &RpcError::new(-32603, format!("boom {FAKE_KEY}")));
    let AgentEvent::Error { message } = &plain[0] else { panic!("{plain:?}") };
    assert!(!message.contains("FAKEFAKE"), "{message}");
    let empty = RpcError { data: Some("429".into()), ..RpcError::new(-32603, "  ") };
    let AgentEvent::TurnError { message, .. } = turn_failure_events("gemini", &empty).remove(0) else { panic!() };
    assert_eq!(message, "quota or rate limit reached");
}

#[tokio::test]
async fn fr_a10_redact_a_quota_error_through_the_fake_agent_has_neither_key_nor_email() {
    let dir = tempfile::tempdir().unwrap();
    let (mut run, mut rx) = start(FakeOptions::default(), gemini_setup(dir.path())).await.unwrap();
    assert!(matches!(next(&mut rx).await, AgentEvent::NativeSession { .. }));
    let events = turn(&mut run, &mut rx, "quota-secret", ApprovalDecision::AllowOnce).await;
    let (code, message) = typed(&events).expect("a typed error");
    assert_eq!(code, "quota_exceeded");
    assert!(message.contains("RESOURCE_EXHAUSTED"), "{message}");
    assert!(!message.contains("AIza") && !message.contains("example.com"), "{message}");
    run.shutdown().await.unwrap();
}

#[test]
fn fr_a10_env_only_gemini_has_an_allow_list_and_omp_inherits() {
    assert_eq!(AcpConfig::preset("omp", None).unwrap().env_policy, EnvPolicy::Inherit);
    let g = AcpConfig::preset("gemini", None).unwrap();
    assert_eq!(g.env_policy, EnvPolicy::Allowlist(GEMINI_ENV_ALLOW));
    let o = parse_configs(r#"[{"name": "gemini", "env": {"X": "1"}}]"#, |_| None).unwrap();
    assert_eq!(o[0].env_policy, EnvPolicy::Allowlist(GEMINI_ENV_ALLOW), "an override keeps the policy");
    let c = parse_configs(r#"[{"name": "mine", "command": "/bin/x"}]"#, |_| None).unwrap();
    assert_eq!(c[0].env_policy, EnvPolicy::Inherit);
    // Nothing the server holds for another purpose is on the list.
    assert!(!GEMINI_ENV_ALLOW.iter().any(|n| n.starts_with("EMBER_") || n.starts_with("CARGO_")));
}

#[test]
fn fr_a10_env_child_env_starts_clear_and_keeps_only_allowed_variables() {
    // cargo sets CARGO_MANIFEST_DIR for every test: a stand-in for a server secret.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let mut g = AcpConfig::preset("gemini", None).unwrap();
    g.env = vec![("EXTRA".into(), "1".into())];
    let env = g.child_env();
    assert_eq!(env[0].0, ENV_CLEAR);
    assert!(!env.iter().any(|(k, _)| k == "CARGO_MANIFEST_DIR"));
    assert!(env.iter().any(|(k, _)| k == "PATH"));
    assert_eq!(env.last(), Some(&("EXTRA".to_string(), "1".to_string())));
    let omp = AcpConfig::preset("omp", None).unwrap();
    assert!(omp.child_env().is_empty(), "omp inherits: nothing is cleared or listed");
}

#[test]
fn fr_a10_flag_rejection_needs_the_flag_and_not_just_an_invalid_option() {
    assert!(!rejects_acp_flag("Error: invalid API key option"));
    assert!(!rejects_acp_flag("bad argument in request body"));
    assert!(!rejects_acp_flag("unknown option '--model'"));
    assert!(!rejects_acp_flag("Invalid argument: --experimental-acp-foo\nunknown flag"));
    assert!(rejects_acp_flag("error: unknown option '--acp'"));
    assert!(rejects_acp_flag("Unknown argument: acp"));
}

fn probe_adapter(script_body: &str) -> (tempfile::TempDir, AcpAdapter) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe.sh");
    // Written, probed for ETXTBSY and renamed into place by the shared helper (#546, #555).
    crate::test_exec::write_exec_ready(&path, &format!("#!/bin/sh\n{script_body}\n"));
    let mut config = AcpConfig::preset("gemini", Some(path)).unwrap();
    config.env_policy = EnvPolicy::Inherit;
    (dir, AcpAdapter::new(config).unwrap())
}

#[tokio::test]
async fn fr_a10_probe_a_script_that_exits_at_once_is_reaped_and_reported() {
    let (_dir, a) = probe_adapter("echo 'Unknown argument: acp' >&2; exit 1");
    let outcome = a.probe_start_args().await;
    match &outcome {
        ProbeOutcome::Exited { ok, text } => assert!(!ok && rejects_acp_flag(text), "{outcome:?}"),
        _ => panic!("expected Exited, got {outcome:?}"),
    }
    let (_dir, a) = probe_adapter("exit 0");
    let outcome = a.probe_start_args().await;
    assert!(matches!(outcome, ProbeOutcome::Exited { ok: true, .. }), "{outcome:?}");
}

#[tokio::test]
async fn fr_a10_probe_a_script_that_keeps_running_is_killed_after_the_window() {
    let (dir, a) = probe_adapter(&format!("echo $$ > {}/pid; exec sleep 30", "$(dirname \"$0\")"));
    let began = std::time::Instant::now();
    let outcome = a.probe_start_args().await;
    assert!(
        matches!(outcome, ProbeOutcome::StillRunning),
        "still running after the window: the flag is accepted; got {outcome:?}"
    );
    assert!(began.elapsed() < Duration::from_secs(10));
    let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap().trim().to_string();
    let alive = std::process::Command::new("kill").args(["-0", &pid]).stderr(Stdio::null()).status().unwrap().success();
    assert!(!alive, "the probe child {pid} was left running");
}

#[tokio::test]
async fn fr_a10b_an_omp_authentication_error_on_session_new_is_auth_required_with_the_generic_text() {
    let dir = tempfile::tempdir().unwrap();
    let opts = FakeOptions { require_auth: true, key_ok: false, ..Default::default() };
    let setup = Setup { agent: "omp".into(), ..setup(dir.path()) };
    let (mut run, mut rx) = start(opts, setup).await.expect("the start no longer fails on an auth error");
    let events = turn(&mut run, &mut rx, "hello", ApprovalDecision::AllowOnce).await;
    assert_eq!(
        typed(&events),
        Some(("auth_required".into(), "sign in needed: the omp agent reported that authentication is missing or failed".into()))
    );
    assert!(!typed(&events).unwrap().1.contains("GEMINI_API_KEY"));
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Failed }));
    run.shutdown().await.unwrap();
}

#[tokio::test]
async fn fr_a10b_a_normal_omp_turn_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let setup = Setup { agent: "omp".into(), ..setup(dir.path()) };
    let (mut run, mut rx) = start(FakeOptions::default(), setup).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    let events = turn(&mut run, &mut rx, "echo plain", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "echo plain");
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    assert!(typed(&events).is_none());
    run.shutdown().await.unwrap();
}

#[test]
fn fr_a10_probe_is_busy_only_for_etxtbsy() {
    assert!(is_busy(&std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy)));
    #[cfg(unix)]
    assert!(is_busy(&std::io::Error::from_raw_os_error(26)), "errno 26 is ETXTBSY");
    assert!(!is_busy(&std::io::Error::from(std::io::ErrorKind::NotFound)));
    assert!(!is_busy(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)));
}

#[tokio::test]
async fn fr_a10_probe_a_missing_command_is_spawn_failed_quickly_and_never_still_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = AcpConfig::preset("gemini", Some(dir.path().join("no-such-command"))).unwrap();
    config.env_policy = EnvPolicy::Inherit;
    let a = AcpAdapter::new(config).unwrap();
    let began = std::time::Instant::now();
    let outcome = a.probe_start_args().await;
    assert!(
        matches!(outcome, ProbeOutcome::SpawnFailed(std::io::ErrorKind::NotFound, _)),
        "expected SpawnFailed(NotFound), got {outcome:?}"
    );
    assert!(began.elapsed() < Duration::from_secs(1), "no window wait and no busy retry: {:?}", began.elapsed());
}

// ---- FR-T12 (#380 c): the `channel_post` MCP tool for an ACP session ----

/// The `session/new` request of the Agent Client Protocol with the channel server, written from
/// the protocol (https://agentclientprotocol.com/protocol/session-setup): `McpServerStdio` is
/// `{name, command, args, env: [{name, value}]}`.
const SESSION_NEW_CHANNEL: &str = include_str!("../../../tests/fixtures/acp/session_new_channel_post.json");

fn channel_server(token: &str) -> McpServer {
    McpServer {
        name: "ember-channels".into(),
        command: "/opt/ember/ember-a2a".into(),
        args: vec!["mcp".into()],
        startup_timeout_secs: Some(10),
        always_load: false,
        env: vec![
            ("EMBER_URL".into(), "http://127.0.0.1:8740".into()),
            ("EMBER_RUNTIME_TOKEN".into(), token.into()),
        ],
    }
}

#[test]
fn fr_t12_acp_mcp_servers_param_is_the_protocol_shape_with_the_session_credentials_only() {
    let fixture: Value = serde_json::from_str(SESSION_NEW_CHANNEL).unwrap();
    assert_eq!(fixture["method"], "session/new");
    let want = &fixture["params"]["mcpServers"];
    assert_eq!(&mcp_servers_param(&[channel_server("<runtime token>")]), want);
    // Exactly the protocol's four fields and the two variables: no timeout, no extra key.
    let entry = want[0].as_object().unwrap();
    let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["args", "command", "env", "name"]);
    assert_eq!(want[0]["env"].as_array().unwrap().len(), 2);
    assert_eq!(mcp_servers_param(&[]), json!([]));
}

#[tokio::test]
async fn fr_t12_acp_channel_server_reaches_session_new() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = setup(dir.path());
    s.mcp_servers = vec![channel_server("tok-SECRET")];
    let (mut run, mut rx) = start(FakeOptions::default(), s).await.unwrap();
    next(&mut rx).await;
    let events = turn(&mut run, &mut rx, "mcp?", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "mcp=ember-channels");
    run.shutdown().await.unwrap();
}

/// A command a [`FakeComputer`] was given: its argv and working folder.
type Ran = (Vec<String>, String);

/// A computer that holds one file in memory and pretends to run commands; it records the kind of
/// each unit of work, and each command with its working folder.
#[derive(Default)]
struct FakeComputer {
    file: Arc<Mutex<(String, Vec<u8>)>>,
    works: Arc<Mutex<Vec<&'static str>>>,
    execs: Arc<Mutex<Vec<Ran>>>,
}

impl wire::WorkHandler for FakeComputer {
    fn handle(
        &self,
        work: wire::Work,
        mut inputs: wire::Inputs,
        mut outputs: wire::Outputs,
    ) -> futures::future::BoxFuture<'static, ()> {
        use wire::{exec_event, exec_input, input, output, work::Kind};
        let (file, execs) = (self.file.clone(), self.execs.clone());
        let kind = work.kind.expect("a kind of work");
        self.works.lock().unwrap().push(wire::work_name(&kind));
        Box::pin(async move {
            let out = |kind| wire::Output { kind: Some(kind) };
            let event = |kind| out(output::Kind::Exec(wire::ExecEvent { kind: Some(kind) }));
            match kind {
                Kind::FsRead(read) => {
                    let (path, data) = file.lock().unwrap().clone();
                    assert_eq!(read.path, path);
                    let len = data.len() as u64;
                    let head = wire::FileReadHead { path, size: len, len, eof: true, ..Default::default() };
                    let _ = outputs.send(&out(output::Kind::FileRead(head))).await;
                    let _ = outputs.send(&out(output::Kind::FileChunk(wire::FileChunk { offset: 0, data }))).await;
                }
                Kind::FsWrite(write) => {
                    let mut data = Vec::new();
                    while (data.len() as u64) < write.size {
                        let Some(Ok(wire::Input { kind: Some(input::Kind::FileChunk(chunk)) })) = inputs.recv().await else {
                            panic!("expected a file chunk");
                        };
                        data.extend(chunk.data);
                    }
                    *file.lock().unwrap() = (write.path.clone(), data);
                    let written = wire::FileWritten { path: write.path, size: write.size, sha256: String::new() };
                    let _ = outputs.send(&out(output::Kind::FileWritten(written))).await;
                }
                Kind::Exec(start) => {
                    let Some(wire::exec_start::Program::Argv(argv)) = start.program else { panic!("expected an argv") };
                    let ends_alone = argv.args[0] == "sh";
                    execs.lock().unwrap().push((argv.args, start.cwd));
                    let _ = outputs.send(&event(exec_event::Kind::Started(7))).await;
                    let status = if ends_alone {
                        let stdout = wire::ExecOutput { offset: 0, data: b"from the computer".to_vec() };
                        let _ = outputs.send(&event(exec_event::Kind::Stdout(stdout))).await;
                        wire::ExitStatus { code: Some(5), signal: None }
                    } else {
                        // Runs until it is killed.
                        loop {
                            let Some(Ok(given)) = inputs.recv().await else { return };
                            if let Some(input::Kind::Exec(wire::ExecInput { kind: Some(exec_input::Kind::Kill(_)) })) = given.kind {
                                break wire::ExitStatus { code: None, signal: Some(15) };
                            }
                        }
                    };
                    let _ = outputs.send(&event(exec_event::Kind::Exit(status))).await;
                }
                other => panic!("unexpected work {}", wire::work_name(&other)),
            }
        })
    }
}

/// A session on a computer: what it runs on, and the session.
async fn session_on(computer: FakeComputer, cwd: &Path) -> (AcpRun, Events) {
    let remote = crate::agents::RemoteComputer { work: WorkClient::in_process(Arc::new(computer)) };
    let (run, mut rx) = start(FakeOptions::default(), Setup { computer: Some(remote), ..setup(cwd) }).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::NativeSession { native_id: "fake-session-1".into() });
    (run, rx)
}

/// INTENT Q6, FR-A3: the file exists only on the session's computer.
#[tokio::test]
async fn fr_a3_acp_file_requests_go_to_the_sessions_computer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    let computer = FakeComputer::default();
    let (file, works) = (computer.file.clone(), computer.works.clone());
    *file.lock().unwrap() = (path.display().to_string(), b"alpha\n".to_vec());
    let (mut run, mut rx) = session_on(computer, dir.path()).await;
    let events = turn(&mut run, &mut rx, &format!("edit {}", path.display()), ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "chosen allow-once");
    assert_eq!(*file.lock().unwrap(), (path.display().to_string(), b"alpha\nbeta\n".to_vec()));
    assert_eq!(*works.lock().unwrap(), ["fs_read", "fs_write"]);
    assert!(!path.exists(), "nothing is written on this server");
    run.shutdown().await.unwrap();
}

/// INTENT Q6, FR-A3: the output and the exit code are the computer's (the real `sh` would exit 3).
#[tokio::test]
async fn fr_a3_acp_terminal_requests_go_to_the_sessions_computer() {
    let dir = tempfile::tempdir().unwrap();
    let computer = FakeComputer::default();
    let execs = computer.execs.clone();
    let (mut run, mut rx) = session_on(computer, dir.path()).await;
    let events = turn(&mut run, &mut rx, "run", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "exit 5 output from the computer");
    let events = turn(&mut run, &mut rx, "kill", ApprovalDecision::AllowOnce).await;
    assert_eq!(last_message(&events), "signal SIGTERM");
    let cwd = std::path::absolute(dir.path()).unwrap().display().to_string();
    let argv = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    assert_eq!(
        *execs.lock().unwrap(),
        [
            (argv(&["sh", "-c", "printf out; printf err 1>&2; exit 3"]), cwd.clone()),
            (argv(&["sleep", "30"]), cwd),
        ]
    );
    run.shutdown().await.unwrap();
}
