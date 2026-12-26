//! The Slack tool set (FR-S14h).
//!
//! | Tool | Write | Slack Web API method |
//! | ---- | ----- | -------------------- |
//! | `list_channels` | no | `conversations.list` |
//! | `list_messages` `{channel, limit?}` | no | `conversations.history` |
//! | `send_message` `{channel, text}` | yes | `chat.postMessage` |

use reqwest::{Client, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::tools::{answer, limit, limit_schema, text, Failure, Tool};
use crate::api::integration_cards::slack_error_state;

pub(super) static TOOLS: [Tool; 3] = [
    Tool {
        name: "list_channels",
        description: "List the workspace's public channels, at most 200.",
        write: false,
        input_schema: || json!({"type": "object", "properties": {}}),
    },
    Tool {
        name: "list_messages",
        description: "Read a channel's latest messages, newest first.",
        write: false,
        input_schema: || {
            json!({"type": "object", "properties": {
                "channel": {"type": "string", "description": "Channel id, from list_channels"},
                "limit": limit_schema(),
            }, "required": ["channel"]})
        },
    },
    Tool {
        name: "send_message",
        description: "Send a message to a channel. It notifies nobody by name.",
        write: true,
        input_schema: || {
            json!({"type": "object", "properties": {
                "channel": {"type": "string", "description": "Channel id, from list_channels"},
                "text": {"type": "string"},
            }, "required": ["channel", "text"]})
        },
    },
];

/// The fields of the three methods' answers; each method fills its own.
#[derive(Deserialize)]
struct Answer {
    ok: bool,
    error: Option<String>,
    #[serde(default)]
    channels: Vec<Channel>,
    #[serde(default)]
    messages: Vec<Message>,
    response_metadata: Option<Next>,
    ts: Option<String>,
}

#[derive(Deserialize)]
struct Channel {
    id: String,
    name: String,
    #[serde(default)]
    is_member: bool,
}

#[derive(Deserialize)]
struct Message {
    ts: String,
    user: Option<String>,
    username: Option<String>,
    bot_id: Option<String>,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct Next {
    #[serde(default)]
    next_cursor: String,
}

/// A channel's id. A direct message's (`D`) and a person's (`U`) are refused: the tools are for
/// channels.
fn channel(args: &Value) -> Result<&str, Failure> {
    let id = text(args, "channel", 32)?;
    let ok = id.starts_with('C') && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    ok.then_some(id).ok_or(Failure::Arguments)
}

/// Slack reads `<!channel>` and `<@U1>` in a text as mentions; escaped, they are plain characters.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

async fn send(request: RequestBuilder, token: &str) -> Result<Answer, Failure> {
    let response = request.bearer_auth(token).send().await.map_err(|_| Failure::Unreachable)?;
    let answer: Answer = answer(response).await?;
    if answer.ok {
        return Ok(answer);
    }
    match Failure::from(slack_error_state(answer.error.as_deref().unwrap_or_default())) {
        Failure::Reconnect => Err(Failure::Reconnect),
        _ => Err(Failure::Refused),
    }
}

pub(super) async fn call(http: &Client, api: &Url, token: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    let method = |name: &str| api.join(name).map_err(|_| Failure::Unreachable);
    match tool {
        "list_channels" => {
            let request = http.get(method("conversations.list")?).query(&[
                ("types", "public_channel"),
                ("exclude_archived", "true"),
                ("limit", "200"),
            ]);
            let answer = send(request, token).await?;
            let channels: Vec<Value> =
                answer.channels.into_iter().map(|c| json!({"id": c.id, "name": c.name, "member": c.is_member})).collect();
            let more = answer.response_metadata.is_some_and(|next| !next.next_cursor.is_empty());
            Ok(json!({"channels": channels, "more": more}))
        }
        "list_messages" => {
            let query = [("channel", channel(args)?.to_owned()), ("limit", limit(args)?.to_string())];
            let answer = send(http.get(method("conversations.history")?).query(&query), token).await?;
            let messages: Vec<Value> = answer
                .messages
                .into_iter()
                .map(|m| json!({"id": m.ts, "from": m.username.or(m.user).or(m.bot_id), "text": m.text}))
                .collect();
            Ok(json!({"messages": messages}))
        }
        "send_message" => {
            let body = json!({"channel": channel(args)?, "text": escaped(text(args, "text", 12_000)?)});
            let answer = send(http.post(method("chat.postMessage")?).json(&body), token).await?;
            Ok(json!({"id": answer.ts}))
        }
        _ => Err(Failure::Arguments),
    }
}
