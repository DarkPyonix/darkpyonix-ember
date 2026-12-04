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
pub(crate) use providers::gmail_summary::MIGRATION as GMAIL_SUMMARY_MIGRATION;
pub mod slack;
pub(super) use providers::{Metrics, Provider};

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
                    "Invalid integration provisioning JSON at line {}, column {}",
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
        })
    }

    /// Send every Slack Web API call to `base` (it ends in `/`, like `https://slack.com/api/`).
    pub fn with_slack_api(self, base: Url) -> Self {
        Self {
            slack_api: base,
            ..self
        }
    }

    pub(super) fn contains(&self, alias: &str, provider: Provider) -> bool {
        self.connections
            .get(alias)
            .is_some_and(|row| row.provider() == provider)
    }

    pub(super) async fn metrics(&self, row: RegisteredIntegration) -> Metrics {
        match self.connections.get(&row.connection) {
            Some(connection) if connection.provider() == row.provider => {
                providers::metrics(&self.http, &self.slack_api, &self.discord_api, connection).await
            }
            _ => Metrics::disconnected(row.provider),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisteredIntegration {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) provider: Provider,
    pub(super) connection: String,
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
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(RegisteredIntegration {
        id: row.get(0)?,
        name: row.get(1)?,
        provider,
        connection: row.get(3)?,
    })
}

pub(super) fn get(conn: &Connection, id: &str) -> rusqlite::Result<Option<RegisteredIntegration>> {
    conn.query_row(
        "SELECT id, name, provider, connection FROM tool_integrations WHERE id = ?1",
        [id],
        registration,
    )
    .optional()
}

pub(super) fn list(conn: &Connection) -> rusqlite::Result<Vec<RegisteredIntegration>> {
    let mut query =
        conn.prepare("SELECT id, name, provider, connection FROM tool_integrations ORDER BY id")?;
    let rows = query.query_map([], registration)?;
    rows.collect()
}
