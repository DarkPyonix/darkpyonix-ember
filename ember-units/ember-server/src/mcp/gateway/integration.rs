//! `ember-a2a mcp gateway --integration <id>`: the gateway in front of an integration's tool set
//! (SPEC FR-S14c, #1371). There is no MCP server process behind it: ember-server answers the
//! tools ([`crate::integrations::calls`]) with the connection it holds, so this process never has
//! the provider credential.
//!
//! It speaks MCP over newline-delimited JSON-RPC itself: `initialize`, `ping`, `tools/list`
//! (`GET /api/a2a/integrations/{id}/tools`) and `tools/call` (`POST /api/a2a/integrations/calls`,
//! held while an approval waits, like the server-backed gateway). A refused call is a tool result
//! with `isError: true` and the gateway's fixed sentence ([`super::sentence_for_code`]);
//! `notifications/cancelled` for a waiting call withdraws its approval
//! (`DELETE /api/a2a/mcp/calls/{call}`) and no answer is sent for it. A batch is refused with
//! `-32600` for each request in it, and any other method with `-32601`.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::{decision_from_response, denied_result, new_call_id, rpc_error, trim_eol, write_frame, Decision, Held, HeldCalls, Out, CALLS_PATH, UNREACHABLE};
use crate::a2a::client::Client;

/// The route that lists an integration's tools (runtime token).
pub const TOOLS_PATH: &str = "/api/a2a/integrations";
/// The route that decides and answers one integration tool call (runtime token).
pub const INTEGRATION_CALLS_PATH: &str = "/api/a2a/integrations/calls";
/// A batch sent to an integration tool set.
pub const BATCH_NOT_ACCEPTED: &str = "The Ember MCP gateway does not accept JSON-RPC batches for an integration.";
/// The protocol revision answered when the agent names none.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// What the gateway asks ember-server; the real one is [`HttpIntegration`], tests inject a fake.
pub trait Integration: Send + Sync {
    /// The tools as the server lists them (`{tools: [...]}`), or `None` when it cannot be asked.
    fn tools(&self) -> Option<Value>;
    /// The MCP tool result of `tool` with `arguments` for the call `call`; blocks while an
    /// approval waits.
    fn call(&self, call: &str, tool: &str, arguments: &Value) -> Value;
    /// The agent cancelled `call` while it waited: withdraw its approval.
    fn cancel(&self, call: &str);
}

/// The tool result for an answer of `POST /api/a2a/integrations/calls`: the server's `result`
/// when allowed, else the fixed sentence of its deny code (only `decision`, `code` and `result`
/// are read).
pub fn result_from_response(status: u16, body: &Value) -> Value {
    let refused = |sentence: &str| json!({ "content": [{ "type": "text", "text": sentence }], "isError": true });
    match decision_from_response(status, body) {
        Decision::Allow => match body.get("result") {
            Some(result) if result.is_object() => result.clone(),
            _ => refused(UNREACHABLE),
        },
        Decision::Deny(sentence) => refused(&sentence),
    }
}

/// The real integration: the session's runtime token against the server's routes.
pub struct HttpIntegration {
    client: Client,
    id: String,
}

impl HttpIntegration {
    pub fn new(client: Client, id: impl Into<String>) -> HttpIntegration {
        HttpIntegration { client, id: id.into() }
    }
}

impl Integration for HttpIntegration {
    fn tools(&self) -> Option<Value> {
        match self.client.request("GET", &format!("{TOOLS_PATH}/{}/tools", self.id), None) {
            Ok((200, body)) => Some(body),
            _ => None,
        }
    }

    fn call(&self, call: &str, tool: &str, arguments: &Value) -> Value {
        let body = json!({ "integration": self.id, "call": call, "tool": tool, "arguments": arguments });
        // No read timeout: an ask waits for a person; the agent's cancel ends the wait.
        match self.client.request_waiting("POST", INTEGRATION_CALLS_PATH, Some(&body), None) {
            Ok((status, body)) => result_from_response(status, &body),
            Err(_) => result_from_response(503, &Value::Null),
        }
    }

    fn cancel(&self, call: &str) {
        // The error may name the server's address, so it is not printed.
        if self.client.request("DELETE", &format!("{CALLS_PATH}/{call}"), None).is_err() {
            eprintln!("ember-a2a mcp gateway: withdrawing a cancelled call failed");
        }
    }
}

fn answer(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn method_not_found(id: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } })
}

/// `tools/list`'s result: each tool with its schema, and a write tool marked as not read-only.
fn listing(tools: &Value) -> Value {
    let tools: Vec<Value> = tools
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|t| {
            let write = t.get("write").and_then(Value::as_bool).unwrap_or(true);
            json!({
                "name": t.get("name").cloned().unwrap_or(Value::Null),
                "description": t.get("description").cloned().unwrap_or(Value::Null),
                "inputSchema": t.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object"})),
                "annotations": { "readOnlyHint": !write },
            })
        })
        .collect();
    json!({ "tools": tools })
}

/// Answer the agent (`agent_in`, `agent_out`) for the integration `name` (its tool set's MCP
/// name) until the agent closes its input.
pub fn serve<AI, AO>(mut agent_in: AI, agent_out: AO, name: &str, integration: Arc<dyn Integration>)
where
    AI: BufRead,
    AO: Write + Send + 'static,
{
    let agent_out: Box<dyn Write + Send> = Box::new(agent_out);
    let out: Out = Arc::new(Mutex::new(agent_out));
    let held: HeldCalls = Arc::new(Mutex::new(HashMap::new()));
    let mut line = Vec::new();
    loop {
        line.clear();
        match agent_in.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let frame = trim_eol(&line);
        if frame.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let msg = match serde_json::from_slice::<Value>(frame) {
            Ok(Value::Array(items)) => {
                let errors: Vec<Value> = items
                    .iter()
                    .filter(|i| i.get("method").is_some())
                    .filter_map(|i| i.get("id").filter(|id| !id.is_null()))
                    .map(|id| rpc_error(id, BATCH_NOT_ACCEPTED))
                    .collect();
                if !errors.is_empty() {
                    write_frame(&out, Value::Array(errors).to_string().as_bytes());
                }
                continue;
            }
            Ok(msg) => msg,
            Err(_) => continue,
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
        let id = msg.get("id").filter(|id| !id.is_null()).cloned();
        let Some(id) = id else {
            // A notification: only a cancellation of a waiting call does anything.
            if method == "notifications/cancelled" {
                let key = msg.pointer("/params/requestId").map(Value::to_string);
                let call = key.and_then(|k| {
                    let mut held = held.lock().unwrap();
                    held.get_mut(&k).map(|h| {
                        h.cancelled = true;
                        h.call.clone()
                    })
                });
                if let Some(call) = call {
                    let integration = integration.clone();
                    std::thread::spawn(move || integration.cancel(&call));
                }
            }
            continue;
        };
        let reply = match method {
            "initialize" => {
                let version = msg.pointer("/params/protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION);
                answer(
                    &id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": name, "version": env!("CARGO_PKG_VERSION") },
                    }),
                )
            }
            "ping" => answer(&id, json!({})),
            "tools/list" => match integration.tools() {
                Some(tools) => answer(&id, listing(&tools)),
                None => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": UNREACHABLE } }),
            },
            "tools/call" => {
                hold_call(msg, id, &held, &out, &integration);
                continue;
            }
            _ => method_not_found(&id),
        };
        write_frame(&out, reply.to_string().as_bytes());
    }
}

fn hold_call(msg: Value, id: Value, held: &HeldCalls, out: &Out, integration: &Arc<dyn Integration>) {
    let key = id.to_string();
    let call = new_call_id();
    {
        let mut held = held.lock().unwrap();
        if held.contains_key(&key) {
            write_frame(out, rpc_error(&id, super::DUPLICATE_ID).to_string().as_bytes());
            return;
        }
        held.insert(key.clone(), Held { call: call.clone(), cancelled: false });
    }
    let (held, out, integration) = (held.clone(), out.clone(), integration.clone());
    std::thread::spawn(move || {
        let tool = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or_default();
        let arguments = msg.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
        let result = integration.call(&call, tool, &arguments);
        let mut held = held.lock().unwrap();
        if held.remove(&key).is_none_or(|h| h.cancelled) {
            return;
        }
        write_frame(&out, answer(&id, result).to_string().as_bytes());
    });
}

/// Entry point of `ember-a2a mcp gateway --integration <id>`; returns the process exit code.
pub fn run(id: &str) -> i32 {
    let client = match Client::from_env() {
        Ok(c) => c,
        Err(_) => {
            eprintln!("ember-a2a mcp gateway: EMBER_URL and EMBER_RUNTIME_TOKEN must be set by Ember");
            return 2;
        }
    };
    let integration: Arc<dyn Integration> = Arc::new(HttpIntegration::new(client, id));
    let name = crate::integrations::tool_set_name(id);
    serve(std::io::BufReader::new(std::io::stdin()), std::io::stdout(), &name, integration);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl Integration for Fake {
        fn tools(&self) -> Option<Value> {
            Some(json!({"tools": [
                {"name": "list_pull_requests", "description": "d", "write": false, "inputSchema": {"type": "object"}},
                {"name": "create_issue_comment", "description": "d", "write": true, "inputSchema": {"type": "object"}},
            ]}))
        }
        fn call(&self, _call: &str, tool: &str, arguments: &Value) -> Value {
            self.calls.lock().unwrap().push((tool.to_string(), arguments.clone()));
            json!({"content": [{"type": "text", "text": "ok"}], "isError": false})
        }
        fn cancel(&self, _call: &str) {}
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn frames(sink: &Sink) -> Vec<Value> {
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn fr_s14c_integration_gateway_answers_initialize_list_and_call() {
        let fake = Arc::new(Fake::default());
        let sink = Sink::default();
        let input = [
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_pull_requests", "arguments": {"owner": "a", "repo": "b"}}}),
        ]
        .iter()
        .map(|v| format!("{v}\n"))
        .collect::<String>();
        serve(Cursor::new(input.into_bytes()), sink.clone(), "ember-acme", fake.clone());
        for _ in 0..500 {
            if frames(&sink).len() == 4 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let got = frames(&sink);
        let by_id = |id: i64| got.iter().find(|f| f["id"] == id).unwrap_or_else(|| panic!("no answer for {id}: {got:?}"));
        assert_eq!(by_id(0)["result"]["serverInfo"]["name"], "ember-acme");
        let tools = by_id(1)["result"]["tools"].as_array().unwrap();
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[1]["annotations"]["readOnlyHint"], false);
        assert_eq!(by_id(2)["error"]["code"], -32601);
        assert_eq!(by_id(3)["result"]["content"][0]["text"], "ok");
        assert_eq!(fake.calls.lock().unwrap()[0].0, "list_pull_requests");
    }

    #[test]
    fn fr_s14c_integration_gateway_reads_only_decision_code_and_result() {
        let result = json!({"content": [{"type": "text", "text": "x"}], "isError": false});
        assert_eq!(result_from_response(200, &json!({"decision": "allow", "result": result})), result);
        let refused = result_from_response(200, &json!({"decision": "deny", "code": "access", "error": "secret"}));
        assert_eq!(refused["isError"], true);
        assert_eq!(refused["content"][0]["text"], super::super::DENIED_ACCESS);
        assert_eq!(result_from_response(200, &json!({"decision": "allow"}))["content"][0]["text"], UNREACHABLE);
    }
}
