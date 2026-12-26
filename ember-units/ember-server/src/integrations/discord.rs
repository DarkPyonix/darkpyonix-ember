//! The Discord tool set (FR-S14h), inside the connection's guild and, when it names any, its
//! channels.
//!
//! | Tool | Write | Discord REST call |
//! | ---- | ----- | ----------------- |
//! | `list_channels` | no | `GET /guilds/{guild}/channels` |
//! | `list_messages` `{channel, limit?}` | no | `GET /channels/{channel}/messages` |
//! | `send_message` `{channel, text}` | yes | `POST /channels/{channel}/messages` |

use reqwest::header::HeaderValue;
use reqwest::{Client, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::tools::{answer, limit, limit_schema, text, Failure, Tool};
use crate::api::integration_cards::discord_request;

/// Discord's limit for a message's text.
const MAX_CONTENT_CHARS: usize = 2000;

pub(super) static TOOLS: [Tool; 3] = [
    Tool {
        name: "list_channels",
        description: "List the server's text channels.",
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
        description: "Send a message of at most 2000 characters to a channel. It notifies nobody by name.",
        write: true,
        input_schema: || {
            json!({"type": "object", "properties": {
                "channel": {"type": "string", "description": "Channel id, from list_channels"},
                "text": {"type": "string"},
            }, "required": ["channel", "text"]})
        },
    },
];

#[derive(Deserialize)]
struct Channel {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: u8,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    timestamp: String,
    author: Author,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct Author {
    username: String,
    global_name: Option<String>,
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

/// The connection's guild, and the channels of it the owner named (all of them when none is).
pub(super) struct Guild<'a> {
    pub(super) http: &'a Client,
    pub(super) api: &'a str,
    pub(super) auth: HeaderValue,
    pub(super) id: &'a str,
    pub(super) channel_ids: &'a [String],
}

impl Guild<'_> {
    async fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, Failure> {
        answer(discord_request(request, &self.auth).send().await.map_err(|_| Failure::Unreachable)?).await
    }

    /// The guild's text (0) and announcement (5) channels the connection covers.
    async fn channels(&self) -> Result<Vec<Channel>, Failure> {
        let all: Vec<Channel> = self.send(self.http.get(format!("{}/guilds/{}/channels", self.api, self.id))).await?;
        let covered = |c: &Channel| matches!(c.kind, 0 | 5) && (self.channel_ids.is_empty() || self.channel_ids.contains(&c.id));
        Ok(all.into_iter().filter(covered).collect())
    }

    /// The messages address of the `channel` argument. The bot may be in other guilds too, so a
    /// channel outside this connection is refused before it is read or written.
    async fn messages(&self, args: &Value) -> Result<String, Failure> {
        let id = text(args, "channel", 20)?;
        if !id.bytes().all(|b| b.is_ascii_digit()) || !self.channels().await?.iter().any(|c| c.id == id) {
            return Err(Failure::Arguments);
        }
        Ok(format!("{}/channels/{id}/messages", self.api))
    }

    pub(super) async fn call(&self, tool: &str, args: &Value) -> Result<Value, Failure> {
        match tool {
            "list_channels" => {
                let channels: Vec<Value> =
                    self.channels().await?.into_iter().map(|c| json!({"id": c.id, "name": c.name})).collect();
                Ok(json!({"channels": channels}))
            }
            "list_messages" => {
                let limit = limit(args)?;
                let url = self.messages(args).await?;
                let messages: Vec<Message> = self.send(self.http.get(url).query(&[("limit", limit)])).await?;
                let messages: Vec<Value> = messages
                    .into_iter()
                    .map(|m| {
                        let from = m.author.global_name.unwrap_or(m.author.username);
                        json!({"id": m.id, "at": m.timestamp, "from": from, "text": m.content})
                    })
                    .collect();
                Ok(json!({"messages": messages}))
            }
            "send_message" => {
                let content = text(args, "text", 4 * MAX_CONTENT_CHARS)?;
                if content.chars().count() > MAX_CONTENT_CHARS {
                    return Err(Failure::Arguments);
                }
                let url = self.messages(args).await?;
                let body = json!({"content": content, "allowed_mentions": {"parse": []}});
                let created: Created = self.send(self.http.post(url).json(&body)).await?;
                Ok(json!({"id": created.id}))
            }
            _ => Err(Failure::Arguments),
        }
    }
}
