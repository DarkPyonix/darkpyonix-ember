//! Mid-turn delivery to the real Codex (SPEC FR-T3, #997): text handed to a running turn reaches
//! the model at the turn's next tool round, and a turn that has ended takes none. The model is a
//! small server in this process, so the test needs the `codex` CLI but no login and no credits:
//! `cargo test --locked --features live-cli --test live_codex_steer -- --nocapture`
//! (`EMBER_CODEX_BIN` picks the binary).
// SPEC FR-T3 wait: the `codex` CLI on a CI runner (#1427).
#![cfg(feature = "live-cli")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use ember_server::agents::codex::CodexAdapter;
use ember_server::agents::{AgentAdapter, StartRequest};
use ember_server::events::{AgentEvent, TurnOutcome};
use serde_json::{Value, json};
use tokio::sync::mpsc;

type Requests = Arc<Mutex<Vec<Value>>>;

/// The model: its first answer runs a command that takes 3 s, every later one is a short reply.
async fn respond(State(requests): State<Requests>, Json(body): Json<Value>) -> impl IntoResponse {
    let n = {
        let mut seen = requests.lock().unwrap();
        seen.push(body);
        seen.len()
    };
    let item = if n == 1 {
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "exec_command",
            "arguments": json!({"cmd": "sleep 3; echo done", "yield_time_ms": 10000}).to_string()})
    } else {
        json!({"type": "message", "id": format!("msg_{n}"), "role": "assistant",
            "content": [{"type": "output_text", "text": format!("reply {n}")}]})
    };
    let id = format!("resp_{n}");
    let usage = json!({"input_tokens": 1, "output_tokens": 1, "total_tokens": 2});
    let stream: String = [
        json!({"type": "response.created", "response": {"id": id}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": {"id": id, "usage": usage}}),
    ]
    .iter()
    .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
    .collect();
    ([(CONTENT_TYPE, "text/event-stream")], stream)
}

async fn next(rx: &mut mpsc::Receiver<AgentEvent>) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(30), rx.recv())
        .await
        .expect("Codex went quiet")
        .expect("agent channel closed")
}

#[tokio::test]
async fn fr_t3_codex_takes_a_message_into_the_running_turn_at_its_next_tool_round() {
    let requests = Requests::default();
    let app = Router::new().route("/v1/responses", post(respond)).with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::Builder::new()
        .prefix("ember-codex-steer")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    // A Codex home of its own: the person's login and configuration are not read.
    let (home, work) = (dir.path().join("home"), dir.path().join("work"));
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&work).unwrap();
    let config = format!(
        "model = \"local\"\nmodel_provider = \"local\"\n[model_providers.local]\nname = \"local\"\n\
         base_url = \"http://127.0.0.1:{port}/v1\"\nwire_api = \"responses\"\n"
    );
    std::fs::write(home.join("config.toml"), config).unwrap();

    let adapter =
        CodexAdapter::from_env().with_approval_policy("never").with_sandbox("danger-full-access");
    let detected = adapter.detect().await;
    assert!(detected.installed, "codex not installed");
    eprintln!("codex {:?}", detected.version);
    let (tx, mut rx) = mpsc::channel(1024);
    let req = StartRequest {
        cwd: work,
        resume_native_id: None,
        model: None,
        env: vec![("CODEX_HOME".into(), home.to_string_lossy().into_owned())],
        instructions: None,
        remote: None,
        mcp_servers: Vec::new(),
        computer: None,
        fork_from: None,
        mem_limit_mb: None,
        allowed_tools: Vec::new(),
        sandbox: None,
        plan: false,
        effort: None,
        plugin_dirs: Vec::new(),
        skill_gate: None,
        runs: None,
    };
    let mut run = adapter.start(req, tx).await.unwrap();

    run.send("first").await.unwrap();
    while !matches!(next(&mut rx).await, AgentEvent::ToolCall { .. }) {}
    // The command is running: the turn takes the text now and shows it to the model after it.
    let accepted = run.steer("from a teammate").await.unwrap().expect("the running turn takes it");
    assert!(accepted.await.unwrap(), "Codex accepted it");

    let mut events = Vec::new();
    while !matches!(events.last(), Some(AgentEvent::TurnEnded { .. })) {
        events.push(next(&mut rx).await);
    }
    assert_eq!(events.last(), Some(&AgentEvent::TurnEnded { outcome: TurnOutcome::Completed }));
    assert!(
        events.contains(&AgentEvent::UserMessage { text: "from a teammate".into() }),
        "recorded before the end of the turn that took it: {events:?}"
    );

    let seen = requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "one turn: the command, then the answer");
    let input = seen[1]["input"].as_array().unwrap();
    let output = input.iter().position(|i| i["type"] == "function_call_output").unwrap();
    let steered = input.iter().position(|i| i["content"][0]["text"] == "from a teammate").unwrap();
    assert!(output < steered, "the model reads it after the tool's output: {input:?}");

    assert!(run.steer("late").await.unwrap().is_none(), "a turn that has ended takes nothing");
}
