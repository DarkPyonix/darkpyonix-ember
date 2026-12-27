//! Provider connections for the Tools catalogue. Provisioning never travels through the API.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use reqwest::Url;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub mod discord_bridge;
mod providers;
pub mod slack;
pub(crate) use providers::gmail_summary::MIGRATION as GMAIL_SUMMARY_MIGRATION;
pub(super) use providers::Metrics;
pub(crate) use providers::gmail_summary::plain_mail;
pub(crate) use providers::{
    discord_request, github_request, read_body, slack_error_state, AgentConnection, GoogleAccount, Provider, State as ConnectionState,
};

/// The Slack Web API every Slack connection talks to unless [`Provisioning::with_slack_api`] says
/// otherwise.
const SLACK_API: &str = "https://slack.com/api/";

pub(crate) const MIGRATION: &str = "
CREATE TABLE tool_integrations (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    provider    TEXT NOT NULL CHECK (provider IN ('calendar', 'slack', 'discord', 'gmail')),
    connection  TEXT NOT NULL UNIQUE
);
";

/// A server-held GitHub connection can be registered (FR-S14c), and each use of an integration's
/// agent tool set is recorded for its card. SQLite cannot change a CHECK, so the table is rebuilt.
pub(crate) const GITHUB_MIGRATION: &str = "
CREATE TABLE tool_integrations_next (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    provider    TEXT NOT NULL CHECK (provider IN ('calendar', 'slack', 'discord', 'gmail', 'github')),
    connection  TEXT NOT NULL UNIQUE
);
INSERT INTO tool_integrations_next (id, name, provider, connection)
    SELECT id, name, provider, connection FROM tool_integrations;
DROP TABLE tool_integrations;
ALTER TABLE tool_integrations_next RENAME TO tool_integrations;
CREATE TABLE tool_integration_activity (
    seq          INTEGER PRIMARY KEY,
    integration  TEXT NOT NULL,
    session_id   TEXT NOT NULL,
    tool         TEXT NOT NULL,
    outcome      TEXT NOT NULL CHECK (outcome IN ('allowed', 'held', 'refused', 'failed')),
    at           INTEGER NOT NULL
);
CREATE INDEX tool_integration_activity_by_integration ON tool_integration_activity (integration, seq);
";

/// Starts the Gmail weekly summary scheduler (SPEC FR-S14g) when a Gmail connection has a
/// schedule. `None` when nothing is scheduled.
pub fn spawn_weekly_summaries(
    provisioning: std::sync::Arc<Provisioning>,
    store: std::sync::Arc<crate::store::Store>,
) -> Option<tokio::task::JoinHandle<()>> {
    providers::gmail_summary::spawn(provisioning, store)
}

/// The credential file belongs to the operator, and is never passed to an agent or node.
pub struct Provisioning {
    connections: BTreeMap<String, providers::ProvisionedConnection>,
    http: reqwest::Client,
    slack_api: Url,
    /// Discord's REST base, `https://discord.com/api/v10` outside tests.
    discord_api: String,
    google: providers::google::GoogleApi,
}

/// Discord's REST API version 10, the version the Discord calls are written against.
pub const DISCORD_API: &str = "https://discord.com/api/v10";

impl Provisioning {
    pub fn from_data_dir(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join("integration-connections.json");
        if !path.try_exists()? {
            return Self::from_json("{}");
        }
        crate::accounts::secrets::check_private(&path)?;
        let text = Zeroizing::new(
            std::fs::read_to_string(&path)
                .with_context(|| format!("Could not read {}", path.display()))?,
        );
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> anyhow::Result<Self> {
        Self::from_json_with_discord_api(text, DISCORD_API)
    }

    /// As [`Self::from_json`], with Discord's REST base at `discord_api` (tests use a mock server).
    pub fn from_json_with_discord_api(text: &str, discord_api: &str) -> anyhow::Result<Self> {
        let connections: BTreeMap<String, providers::ProvisionedConnection> =
            serde_json::from_str(text).map_err(|err| {
                anyhow::anyhow!(
                    "Invalid integration-connections.json at line {}, column {} (its format is in docs/tools-integrations.md)",
                    err.line(),
                    err.column()
                )
            })?;
        anyhow::ensure!(
            connections.keys().all(|alias| valid_id(alias)),
            "Invalid integration connection alias"
        );
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            connections,
            http,
            slack_api: Url::parse(SLACK_API)?,
            discord_api: discord_api.trim_end_matches('/').to_owned(),
            google: Default::default(),
        })
    }

    /// Send every Slack Web API call to `base` (it ends in `/`, like `https://slack.com/api/`).
    pub fn with_slack_api(self, base: Url) -> Self {
        Self {
            slack_api: base,
            ..self
        }
    }

    /// Send every Google call to `base`: its token endpoint at `/token`, the Calendar API at
    /// `/calendar/v3` and the Gmail API at `/gmail/v1`.
    pub fn with_google_api(self, base: &str) -> Self {
        Self {
            google: providers::google::GoogleApi::at(base),
            ..self
        }
    }

    pub(super) fn contains(&self, alias: &str, provider: Provider) -> bool {
        self.connections
            .get(alias)
            .is_some_and(|row| row.provider() == provider)
    }

    /// The API root and token of the GitHub connection `alias`, for the server's own calls
    /// (FR-S14c); `None` when it is not provisioned or not GitHub.
    pub(crate) fn github(&self, alias: &str) -> Option<(&str, &str)> {
        self.connections.get(alias)?.github()
    }

    /// The connection `row` names, for an agent's tools; `None` when the server no longer holds it.
    pub(crate) fn agent_connection(&self, row: &RegisteredIntegration) -> Option<AgentConnection<'_>> {
        let connection = self.connections.get(&row.connection).filter(|c| c.provider() == row.provider)?;
        connection.agent(&self.slack_api, &self.discord_api, &self.google)
    }

    /// The client every provider call uses: no redirects, short timeouts.
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub(super) async fn metrics(&self, row: RegisteredIntegration) -> Metrics {
        match self.connections.get(&row.connection) {
            Some(connection) if connection.provider() == row.provider => {
                providers::metrics(&self.http, &self.slack_api, &self.discord_api, &self.google, connection).await
            }
            _ => Metrics::disconnected(row.provider),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegisteredIntegration {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) provider: Provider,
    pub(crate) connection: String,
}

impl RegisteredIntegration {
    pub(super) fn validate(&mut self) -> bool {
        self.name = self.name.trim().to_owned();
        valid_id(&self.id)
            && (1..=100).contains(&self.name.chars().count())
            && !self.name.chars().any(char::is_control)
    }

    pub(super) fn insert(&self, conn: &Connection) -> rusqlite::Result<bool> {
        conn.execute(
            "INSERT INTO tool_integrations (id, name, provider, connection)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            params![self.id, self.name, self.provider.as_str(), self.connection],
        )
        .map(|rows| rows == 1)
    }

    pub(super) fn into_public(self) -> Integration {
        let status_path = format!("/api/tools/integrations/{}/metrics", self.id);
        Integration {
            id: self.id,
            name: self.name,
            provider: Some(self.provider),
            status_path,
        }
    }
}

fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'0'..=b'9'))
        && id.len() <= 64
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

#[derive(Serialize)]
pub(super) struct Integration {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) provider: Option<Provider>,
    pub(super) status_path: String,
}

impl Integration {
    pub(super) fn github() -> Self {
        Self {
            id: "github".into(),
            name: "GitHub".into(),
            provider: None,
            status_path: "/api/integrations/github".into(),
        }
    }
}

fn registration(row: &rusqlite::Row<'_>) -> rusqlite::Result<RegisteredIntegration> {
    let provider = match row
        .get_ref(2)?
        .as_str()
        .map_err(|_| rusqlite::Error::InvalidQuery)?
    {
        "calendar" => Provider::Calendar,
        "slack" => Provider::Slack,
        "discord" => Provider::Discord,
        "gmail" => Provider::Gmail,
        "github" => Provider::Github,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(RegisteredIntegration {
        id: row.get(0)?,
        name: row.get(1)?,
        provider,
        connection: row.get(3)?,
    })
}

pub(crate) fn get(conn: &Connection, id: &str) -> rusqlite::Result<Option<RegisteredIntegration>> {
    conn.query_row(
        "SELECT id, name, provider, connection FROM tool_integrations WHERE id = ?1",
        [id],
        registration,
    )
    .optional()
}

/// The most uses of an integration's tool set the card reads (FR-S14c).
pub(crate) const ACTIVITY_LIMIT: i64 = 20;

/// One use of an integration's agent tool set.
#[derive(Serialize)]
pub(crate) struct ActivityRow {
    session_id: String,
    tool: String,
    outcome: String,
    at: i64,
}

/// The latest uses of integration `id`'s tool set, newest first.
pub(crate) fn activity(conn: &Connection, id: &str) -> rusqlite::Result<Vec<ActivityRow>> {
    let mut query = conn.prepare(
        "SELECT session_id, tool, outcome, at FROM tool_integration_activity
         WHERE integration = ?1 ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = query.query_map(params![id, ACTIVITY_LIMIT], |row| {
        Ok(ActivityRow { session_id: row.get(0)?, tool: row.get(1)?, outcome: row.get(2)?, at: row.get(3)? })
    })?;
    rows.collect()
}

pub(crate) fn list(conn: &Connection) -> rusqlite::Result<Vec<RegisteredIntegration>> {
    let mut query =
        conn.prepare("SELECT id, name, provider, connection FROM tool_integrations ORDER BY id")?;
    let rows = query.query_map([], registration)?;
    rows.collect()
}
