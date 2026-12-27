//! What the providers' tool sets share: a tool, the reasons a call fails, and reading arguments and
//! answers (FR-S14c, FR-S14h).

use reqwest::{Client, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::{calendar, discord, github, gmail, slack};
use crate::api::integration_cards::{read_body, AgentConnection, ConnectionState, Provider};

/// One tool of a set.
pub(crate) struct Tool {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    /// Changes something at the provider: refused unless a project, agent or session level of the
    /// integration's access allows it (the default alone never does).
    pub(crate) write: bool,
    pub(super) input_schema: fn() -> Value,
}

impl Tool {
    /// The tool as `tools/list` and `GET /api/a2a/integrations/{id}/tools` give it.
    pub(crate) fn listing(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "write": self.write,
            "inputSchema": (self.input_schema)(),
        })
    }
}

/// The tools of a provider's integrations.
pub(crate) fn tools_of(provider: Provider) -> &'static [Tool] {
    match provider {
        Provider::Github => &github::TOOLS,
        Provider::Calendar => &calendar::TOOLS,
        Provider::Slack => &slack::TOOLS,
        Provider::Discord => &discord::TOOLS,
        Provider::Gmail => &gmail::TOOLS,
    }
}

/// Calls the provider for `tool` with the connection the server holds.
pub(crate) async fn call(http: &Client, connection: AgentConnection<'_>, tool: &str, args: &Value) -> Result<Value, Failure> {
    match connection {
        AgentConnection::Github { api_url, token } => github::call(http, api_url, token, tool, args).await,
        AgentConnection::Calendar { google, calendar_id } => calendar::call(http, google, calendar_id, tool, args).await,
        AgentConnection::Slack { api, token } => slack::call(http, api, token, tool, args).await,
        AgentConnection::Discord { api, auth, guild_id, channel_ids } => {
            discord::Guild { http, api, auth, id: guild_id, channel_ids }.call(tool, args).await
        }
        AgentConnection::Gmail { google } => gmail::call(http, google, tool, args).await,
    }
}

/// Why a call did not give a result; each is a fixed sentence for the agent, never the provider's
/// text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Arguments,
    /// The provider no longer takes the server's credential.
    Reconnect,
    Provider(u16),
    /// Slack's `ok: false`, whose HTTP status is 200.
    Refused,
    Unreachable,
}

impl Failure {
    pub(crate) fn sentence(&self, provider: Provider) -> String {
        let name = provider.title();
        match self {
            Self::Arguments => format!("The arguments of this {name} tool are missing or invalid."),
            Self::Reconnect => format!("{name} no longer accepts the server's connection. The owner has to connect it again."),
            Self::Provider(status) => format!("{name} answered this call with HTTP {status}."),
            Self::Refused => format!("{name} refused this call."),
            Self::Unreachable => format!("Could not reach {name} for this call."),
        }
    }
}

impl From<ConnectionState> for Failure {
    fn from(state: ConnectionState) -> Self {
        match state {
            ConnectionState::ReauthRequired => Self::Reconnect,
            _ => Self::Unreachable,
        }
    }
}

/// The JSON of a provider's successful answer.
pub(super) async fn answer<T: DeserializeOwned>(mut response: Response) -> Result<T, Failure> {
    match response.status() {
        StatusCode::UNAUTHORIZED => return Err(Failure::Reconnect),
        status if !status.is_success() => return Err(Failure::Provider(status.as_u16())),
        _ => {}
    }
    let bytes = read_body(&mut response).await.ok_or(Failure::Unreachable)?;
    serde_json::from_slice(&bytes).map_err(|_| Failure::Unreachable)
}

/// A required text of at most `max` bytes that is not blank.
pub(super) fn text<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str, Failure> {
    let text = args.get(key).and_then(Value::as_str).ok_or(Failure::Arguments)?;
    (!text.trim().is_empty() && text.len() <= max).then_some(text).ok_or(Failure::Arguments)
}

/// [`text`], when it is given.
pub(super) fn optional_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, Failure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => text(args, key, max).map(Some),
    }
}

/// How many entries a list tool answers: 1 to 50, 20 by default.
pub(super) fn limit(args: &Value) -> Result<u64, Failure> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(20),
        Some(n) => n.as_u64().filter(|n| (1..=50).contains(n)).ok_or(Failure::Arguments),
    }
}

pub(super) fn limit_schema() -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": 50, "description": "How many, 20 by default"})
}
