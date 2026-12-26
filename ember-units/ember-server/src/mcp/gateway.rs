//! `ember-a2a mcp gateway`: the Ember MCP gateway in front of a Tools-section MCP server
//! (SPEC FR-S14, #1231).
//!
//! The registry's start hook ([`super::McpRegistry::servers_for`]) hands every agent each allowed
//! or asked MCP server as `ember-a2a mcp gateway <server id> -- <command> <args...>`, under the
//! server's own name. The gateway starts the real server with the environment it was given minus
//! the Ember variables ([`GATEWAY_ENV`]), and forwards newline-delimited JSON-RPC both ways
//! unchanged, with three exceptions:
//!
//! - a `tools/call` request is held until Ember decides ([`Decider`]): `POST /api/a2a/mcp/calls`
//!   reads the session's effective mode at that moment and, for ask, raises an approval in the
//!   session and answers once a person did. Allowed, the original frame goes to the server;
//!   denied, the agent gets a tool result with `isError: true` and a fixed sentence
//!   ([`sentence_for_code`]), never the server's text;
//! - `notifications/cancelled` for a held call withdraws its approval and is not forwarded (the
//!   server never saw the call), and no answer is sent for it;
//! - a JSON-RPC batch holding a `tools/call` is refused with `-32600` for each request in it, so
//!   no call can pass unchecked (batches left the protocol in 2025-06-18; Claude Code and Codex
//!   send single frames).
//!
//! With `--integration <id>` there is no server process: the gateway answers an integration's
//! tool set itself through ember-server ([`integration`], FR-S14c).
//!
//! Stdout carries protocol frames only. Diagnostics go to stderr and never contain the token or
//! the URL.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::a2a::client::Client;

pub mod integration;

/// `ember-a2a mcp <SUBCOMMAND>`.
pub const SUBCOMMAND: &str = "gateway";
/// `ember-a2a mcp gateway <INTEGRATION_FLAG> <integration id>`: an integration's tool set (FR-S14c).
pub const INTEGRATION_FLAG: &str = "--integration";
/// The route that decides one call (runtime token).
pub const CALLS_PATH: &str = "/api/a2a/mcp/calls";
/// What the gateway reads and the server it starts never gets: the session's runtime token is
/// Ember's credential, not the MCP server's.
pub const GATEWAY_ENV: [&str; 3] = ["EMBER_URL", "EMBER_RUNTIME_TOKEN", "EMBER_SESSION_ID"];

/// Denied by the Tools access (`code: access`).
pub const DENIED_ACCESS: &str = "Ember's Tools access does not allow this MCP tool in this session.";
/// Denied by the person who answered the approval (`code: person`).
pub const DENIED_PERSON: &str = "The person declined this MCP tool call in Ember.";
/// The integration's server-held connection is missing (`code: not_connected`, FR-S14c).
pub const NOT_CONNECTED: &str = "Not connected: ask the owner to connect this integration on the server.";
/// The server is gone, off or out of scope, or the session's agent run ended (`code: unavailable`).
pub const UNAVAILABLE: &str = "This MCP server is not available to this session in Ember.";
/// The server could not be asked.
pub const UNREACHABLE: &str = "Could not reach the Ember server to check this MCP tool call.";
/// A batch with a `tools/call` in it.
pub const BATCH_REFUSED: &str = "The Ember MCP gateway does not accept tools/call inside a JSON-RPC batch.";
/// A second held `tools/call` with the id of one still held.
pub const DUPLICATE_ID: &str = "A tools/call with this id is already waiting in the Ember MCP gateway.";

const USAGE: &str = "usage: ember-a2a mcp gateway (<server-id> (--http | -- <command> [args...]) | --integration <integration-id>)";

/// Ember's answer for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// The sentence the agent reads.
    Deny(String),
}

/// Asks Ember about one call; the real one calls the server, tests inject a fake.
pub trait Decider: Send + Sync {
    /// Blocks until Ember decides `tool` with `arguments` for the call `call` (a gateway-made id).
    fn decide(&self, call: &str, tool: &str, arguments: &Value) -> Decision;
    /// The agent cancelled `call` while it waited: withdraw its approval. `decide` then returns.
    fn cancel(&self, call: &str);
}

/// The fixed sentence for a deny `code` of `POST /api/a2a/mcp/calls`.
pub fn sentence_for_code(code: Option<&str>) -> &'static str {
    match code {
        Some("access") => DENIED_ACCESS,
        Some("person") => DENIED_PERSON,
        Some("not_connected") => NOT_CONNECTED,
        _ => UNAVAILABLE,
    }
}

/// The decision in an answer of `POST /api/a2a/mcp/calls`. Only `decision` and the machine
/// `code` are read; any other field, the server's `error` text included, never reaches the agent.
pub fn decision_from_response(status: u16, body: &Value) -> Decision {
    let code = body.get("code").and_then(Value::as_str);
    if !(200..300).contains(&status) {
        let sentence = if status >= 500 { UNREACHABLE } else { sentence_for_code(code) };
        return Decision::Deny(sentence.to_string());
    }
    match body.get("decision").and_then(Value::as_str) {
        Some("allow") => Decision::Allow,
        Some("deny") => Decision::Deny(sentence_for_code(code).to_string()),
        _ => Decision::Deny(UNREACHABLE.to_string()),
    }
}

/// The real decider: the session's runtime token against the server's call route.
pub struct HttpDecider {
    client: Client,
    server: String,
}

impl HttpDecider {
    pub fn new(client: Client, server: impl Into<String>) -> HttpDecider {
        HttpDecider { client, server: server.into() }
    }
}

impl Decider for HttpDecider {
    fn decide(&self, call: &str, tool: &str, arguments: &Value) -> Decision {
        let body = json!({ "server": self.server, "call": call, "tool": tool, "arguments": arguments });
        // No read timeout: an ask waits for a person. The agent bounds the wait with its own tool
        // timeout and cancels, which withdraws the approval and ends this request.
        match self.client.request_waiting("POST", CALLS_PATH, Some(&body), None) {
            Ok((status, body)) => decision_from_response(status, &body),
            Err(_) => Decision::Deny(UNREACHABLE.to_string()),
        }
    }

    fn cancel(&self, call: &str) {
        // The error may name the server's address, so it is not printed.
        if self.client.request("DELETE", &format!("{CALLS_PATH}/{call}"), None).is_err() {
            eprintln!("ember-a2a mcp gateway: withdrawing a cancelled call failed");
        }
    }
}

/// A fresh call id: 32 hex digits, safe in a path segment.
fn new_call_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

type Out = Arc<Mutex<Box<dyn Write + Send>>>;
type ToServer = Arc<Mutex<Option<Box<dyn Write + Send>>>>;

/// One held call: its gateway id, and whether the agent cancelled it.
struct Held {
    call: String,
    cancelled: bool,
}

/// The held calls by JSON-RPC id (its JSON text, so `1` and `"1"` stay apart).
type HeldCalls = Arc<Mutex<HashMap<String, Held>>>;

fn write_frame(out: &Out, frame: &[u8]) {
    let mut w = out.lock().unwrap();
    // A closed stdout ends the agent's side; the read loops notice on their own.
    let _ = w.write_all(frame).and_then(|_| w.write_all(b"\n")).and_then(|_| w.flush());
}

fn to_server(server: &ToServer, frame: &[u8]) {
    if let Some(w) = server.lock().unwrap().as_mut() {
        let _ = w.write_all(frame).and_then(|_| w.write_all(b"\n")).and_then(|_| w.flush());
    }
}

/// The MCP result of a denied call: a tool error the model reads, with the request's id.
pub fn denied_result(id: &Value, sentence: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "content": [{ "type": "text", "text": sentence }], "isError": true },
    })
}

fn rpc_error(id: &Value, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32600, "message": message } })
}

fn is_tools_call(v: &Value) -> bool {
    v.get("method").and_then(Value::as_str) == Some("tools/call") && v.get("id").is_some_and(|id| !id.is_null())
}

/// Forward frames between the agent (`agent_in`, `agent_out`) and the MCP server (`server_in`,
/// `server_out`), asking `decider` before each `tools/call`. Returns when the server's output
/// ends; the agent's end of input closes the server's input.
pub fn serve<AI, AO, SI, SO>(agent_in: AI, agent_out: AO, server_in: SI, mut server_out: SO, decider: Arc<dyn Decider>)
where
    AI: BufRead + Send + 'static,
    AO: Write + Send + 'static,
    SI: Write + Send + 'static,
    SO: BufRead,
{
    let agent_out: Box<dyn Write + Send> = Box::new(agent_out);
    let server_in: Box<dyn Write + Send> = Box::new(server_in);
    let out: Out = Arc::new(Mutex::new(agent_out));
    let server: ToServer = Arc::new(Mutex::new(Some(server_in)));
    {
        let (out, server) = (out.clone(), server.clone());
        std::thread::spawn(move || agent_loop(agent_in, out, server, decider));
    }
    let mut line = Vec::new();
    loop {
        line.clear();
        match server_out.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let frame = trim_eol(&line);
                if !frame.is_empty() {
                    write_frame(&out, frame);
                }
            }
        }
    }
}

fn trim_eol(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn agent_loop(mut agent_in: impl BufRead, out: Out, server: ToServer, decider: Arc<dyn Decider>) {
    let held: HeldCalls = Arc::new(Mutex::new(HashMap::new()));
    let mut line = Vec::new();
    loop {
        line.clear();
        match agent_in.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let frame = trim_eol(&line).to_vec();
        if frame.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(&frame) {
            Ok(msg) if is_tools_call(&msg) => hold_call(msg, frame, &held, &out, &server, &decider),
            Ok(msg) if msg.get("method").and_then(Value::as_str) == Some("notifications/cancelled") => {
                let key = msg.pointer("/params/requestId").map(Value::to_string);
                let call = key.and_then(|k| {
                    let mut held = held.lock().unwrap();
                    held.get_mut(&k).map(|h| {
                        h.cancelled = true;
                        h.call.clone()
                    })
                });
                match call {
                    // The server never saw the call: withdraw it here, and do not forward.
                    Some(call) => {
                        let decider = decider.clone();
                        std::thread::spawn(move || decider.cancel(&call));
                    }
                    None => to_server(&server, &frame),
                }
            }
            Ok(Value::Array(items)) if items.iter().any(is_tools_call) => {
                let errors: Vec<Value> = items
                    .iter()
                    .filter(|i| i.get("method").is_some())
                    .filter_map(|i| i.get("id").filter(|id| !id.is_null()))
                    .map(|id| rpc_error(id, BATCH_REFUSED))
                    .collect();
                if !errors.is_empty() {
                    write_frame(&out, Value::Array(errors).to_string().as_bytes());
                }
            }
            // Everything else, unparsable text included, is the server's to answer.
            _ => to_server(&server, &frame),
        }
    }
    // The agent closed its side: close the server's input so it exits.
    server.lock().unwrap().take();
}

fn hold_call(msg: Value, frame: Vec<u8>, held: &HeldCalls, out: &Out, server: &ToServer, decider: &Arc<dyn Decider>) {
    let id = msg["id"].clone();
    let key = id.to_string();
    let call = new_call_id();
    {
        let mut held = held.lock().unwrap();
        if held.contains_key(&key) {
            write_frame(out, rpc_error(&id, DUPLICATE_ID).to_string().as_bytes());
            return;
        }
        held.insert(key.clone(), Held { call: call.clone(), cancelled: false });
    }
    let (held, out, server, decider) = (held.clone(), out.clone(), server.clone(), decider.clone());
    std::thread::spawn(move || {
        let tool = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or_default();
        let arguments = msg.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
        let decision = decider.decide(&call, tool, &arguments);
        // Under the lock, so a cancellation read meanwhile either finds the call held (and is
        // not forwarded) or finds it gone with the call already written to the server.
        let mut held = held.lock().unwrap();
        let cancelled = held.remove(&key).is_none_or(|h| h.cancelled);
        if cancelled {
            return;
        }
        match decision {
            Decision::Allow => to_server(&server, &frame),
            Decision::Deny(sentence) => write_frame(&out, denied_result(&id, &sentence).to_string().as_bytes()),
        }
    });
}

/// Entry point of `ember-a2a mcp gateway`; returns the process exit code.
pub fn run_stdio(args: &[String]) -> i32 {
    if let [first, second] = args {
        if second == "--http" {
            return super::http::run(first);
        }
        if first == INTEGRATION_FLAG && !second.is_empty() {
            return integration::run(second);
        }
    }
    let (server_id, command, rest) = match args {
        [server, sep, command, rest @ ..] if sep == "--" && !server.is_empty() => (server, command, rest),
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    let client = match Client::from_env() {
        Ok(c) => c,
        Err(_) => {
            eprintln!("ember-a2a mcp gateway: EMBER_URL and EMBER_RUNTIME_TOKEN must be set by Ember");
            return 2;
        }
    };
    // Resolved like the OS would, with Windows' `.cmd` and `.bat` shims (`npx`).
    let program = crate::agents::resolve_executable(Path::new(command)).unwrap_or_else(|| command.into());
    let mut cmd = Command::new(program);
    cmd.args(rest).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    for name in GATEWAY_ENV {
        cmd.env_remove(name);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ember-a2a mcp gateway: the MCP server {command:?} did not start: {e}");
            return 1;
        }
    };
    let (Some(server_in), Some(server_out)) = (child.stdin.take(), child.stdout.take()) else {
        eprintln!("ember-a2a mcp gateway: the MCP server's pipes are missing");
        let _ = child.kill();
        return 1;
    };
    let decider: Arc<dyn Decider> = Arc::new(HttpDecider::new(client, server_id.clone()));
    serve(BufReader::new(io::stdin()), io::stdout(), server_in, BufReader::new(server_out), decider);
    match child.wait() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::Duration;

    /// One end of an in-memory pipe: bytes written on the writer are read on the reader.
    struct PipeWriter(mpsc::Sender<Vec<u8>>);
    struct PipeReader {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: Vec<u8>,
        /// The test's own ends give up after a while, so a broken test fails instead of hanging.
        timeout: Option<Duration>,
    }

    fn pipe() -> (PipeWriter, BufReader<PipeReader>) {
        let (tx, rx) = mpsc::channel();
        (PipeWriter(tx), BufReader::new(PipeReader { rx, buf: Vec::new(), timeout: None }))
    }

    fn test_pipe() -> (PipeWriter, BufReader<PipeReader>) {
        let (w, mut r) = pipe();
        r.get_mut().timeout = Some(Duration::from_secs(5));
        (w, r)
    }

    impl Write for PipeWriter {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.send(b.to_vec()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Read for PipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                let got = match self.timeout {
                    Some(t) => self.rx.recv_timeout(t).map_err(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => Some(io::Error::from(io::ErrorKind::TimedOut)),
                        mpsc::RecvTimeoutError::Disconnected => None,
                    }),
                    None => self.rx.recv().map_err(|_| None),
                };
                match got {
                    Ok(b) => self.buf = b,
                    Err(Some(e)) => return Err(e),
                    Err(None) => return Ok(0),
                }
            }
            let n = out.len().min(self.buf.len());
            out[..n].copy_from_slice(&self.buf[..n]);
            self.buf.drain(..n);
            Ok(n)
        }
    }

    /// Answers from a script; a `None` waits until the call is cancelled.
    struct Fake {
        answers: Mutex<HashMap<String, Option<Decision>>>,
        asked: Mutex<Vec<(String, Value)>>,
        cancelled: Mutex<Vec<String>>,
        wake: std::sync::Condvar,
    }

    impl Fake {
        fn new(answers: &[(&str, Option<Decision>)]) -> Arc<Fake> {
            Arc::new(Fake {
                answers: Mutex::new(answers.iter().map(|(t, d)| (t.to_string(), d.clone())).collect()),
                asked: Mutex::new(Vec::new()),
                cancelled: Mutex::new(Vec::new()),
                wake: std::sync::Condvar::new(),
            })
        }
    }

    impl Decider for Fake {
        fn decide(&self, call: &str, tool: &str, arguments: &Value) -> Decision {
            self.asked.lock().unwrap().push((tool.to_string(), arguments.clone()));
            match self.answers.lock().unwrap().get(tool).cloned().flatten() {
                Some(d) => d,
                None => {
                    let mut cancelled = self.cancelled.lock().unwrap();
                    while !cancelled.iter().any(|c| c == call) {
                        cancelled = self.wake.wait(cancelled).unwrap();
                    }
                    Decision::Deny(UNAVAILABLE.into())
                }
            }
        }
        fn cancel(&self, call: &str) {
            self.cancelled.lock().unwrap().push(call.to_string());
            self.wake.notify_all();
        }
    }

    struct Rig {
        agent: PipeWriter,
        from_gateway: BufReader<PipeReader>,
        server_reads: BufReader<PipeReader>,
        server: PipeWriter,
    }

    fn rig(decider: Arc<dyn Decider>) -> Rig {
        let (agent, agent_in) = pipe();
        let (agent_out, from_gateway) = test_pipe();
        let (server_in, server_reads) = test_pipe();
        let (server, server_out) = pipe();
        std::thread::spawn(move || serve(agent_in, agent_out, server_in, server_out, decider));
        Rig { agent, from_gateway, server_reads, server }
    }

    fn send(w: &mut PipeWriter, v: Value) {
        w.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    /// The next frame on `r` (a test end: it fails after 5 s without one).
    fn next(r: &mut BufReader<PipeReader>) -> Value {
        let mut line = String::new();
        r.read_line(&mut line).expect("no frame within 5 s");
        serde_json::from_str(&line).unwrap()
    }

    fn call(id: Value, tool: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": {"q": tool}}})
    }

    #[test]
    fn fr_s14_gateway_forwards_other_frames_both_ways_unchanged() {
        let fake = Fake::new(&[]);
        let mut r = rig(fake.clone());
        let init = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}});
        send(&mut r.agent, init.clone());
        assert_eq!(next(&mut r.server_reads), init);
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
        send(&mut r.agent, list.clone());
        assert_eq!(next(&mut r.server_reads), list);
        // The server's own requests (roots, sampling) and answers reach the agent as they are.
        let roots = json!({"jsonrpc": "2.0", "id": "s1", "method": "roots/list"});
        send(&mut r.server, roots.clone());
        assert_eq!(next(&mut r.from_gateway), roots);
        // A cancellation of a call the gateway does not hold is the server's.
        let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}});
        send(&mut r.agent, cancel.clone());
        assert_eq!(next(&mut r.server_reads), cancel);
        assert!(fake.asked.lock().unwrap().is_empty(), "nothing but tools/call is checked");
    }

    #[test]
    fn fr_s14_gateway_forwards_an_allowed_call_and_answers_a_denied_one_itself() {
        let fake = Fake::new(&[
            ("read", Some(Decision::Allow)),
            ("write", Some(Decision::Deny(DENIED_PERSON.into()))),
        ]);
        let mut r = rig(fake.clone());
        send(&mut r.agent, call(json!(7), "write"));
        assert_eq!(next(&mut r.from_gateway), denied_result(&json!(7), DENIED_PERSON));
        send(&mut r.agent, call(json!("a"), "read"));
        // The denied call never reached the server: the first frame it reads is the allowed one.
        assert_eq!(next(&mut r.server_reads), call(json!("a"), "read"));
        let result = json!({"jsonrpc": "2.0", "id": "a", "result": {"content": [{"type": "text", "text": "ok"}]}});
        send(&mut r.server, result.clone());
        assert_eq!(next(&mut r.from_gateway), result);
        let asked = fake.asked.lock().unwrap().clone();
        assert_eq!(asked, [("write".to_string(), json!({"q": "write"})), ("read".to_string(), json!({"q": "read"}))]);
    }

    #[test]
    fn fr_s14_gateway_withdraws_a_cancelled_held_call_and_sends_nothing_for_it() {
        let fake = Fake::new(&[("slow", None), ("read", Some(Decision::Allow))]);
        let mut r = rig(fake.clone());
        send(&mut r.agent, call(json!(1), "slow"));
        for _ in 0..500 {
            if !fake.asked.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        send(&mut r.agent, json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}));
        // The next frames: the server gets the later call, not the cancellation or the held call,
        // and the agent gets the later call's answer, not one for the cancelled call.
        send(&mut r.agent, call(json!(2), "read"));
        assert_eq!(next(&mut r.server_reads), call(json!(2), "read"));
        let result = json!({"jsonrpc": "2.0", "id": 2, "result": {"content": []}});
        send(&mut r.server, result.clone());
        assert_eq!(next(&mut r.from_gateway), result);
        assert_eq!(fake.cancelled.lock().unwrap().len(), 1);
    }

    #[test]
    fn fr_s14_gateway_refuses_a_batch_holding_a_tools_call() {
        let fake = Fake::new(&[("read", Some(Decision::Allow))]);
        let mut r = rig(fake.clone());
        let batch = json!([call(json!(1), "read"), {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}, {"jsonrpc": "2.0", "method": "notifications/initialized"}]);
        send(&mut r.agent, batch);
        assert_eq!(next(&mut r.from_gateway), json!([rpc_error(&json!(1), BATCH_REFUSED), rpc_error(&json!(2), BATCH_REFUSED)]));
        // A batch without one is the server's.
        let plain = json!([{"jsonrpc": "2.0", "id": 3, "method": "tools/list"}]);
        send(&mut r.agent, plain.clone());
        assert_eq!(next(&mut r.server_reads), plain);
        assert!(fake.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn fr_s14_gateway_reads_only_the_decision_and_code_of_the_server() {
        assert_eq!(decision_from_response(200, &json!({"decision": "allow"})), Decision::Allow);
        for (status, body, sentence) in [
            (200, json!({"decision": "deny", "code": "access", "error": "secret text"}), DENIED_ACCESS),
            (200, json!({"decision": "deny", "code": "person"}), DENIED_PERSON),
            (200, json!({"decision": "deny", "code": "unavailable"}), UNAVAILABLE),
            (200, json!({"decision": "deny", "code": "not_connected"}), NOT_CONNECTED),
            (200, json!({"decision": "maybe"}), UNREACHABLE),
            (401, json!({"code": "unauthorized", "error": "x"}), UNAVAILABLE),
            (500, json!({"error": "boom"}), UNREACHABLE),
        ] {
            assert_eq!(decision_from_response(status, &body), Decision::Deny(sentence.into()), "{status} {body}");
        }
    }
}
