//! The Discord bridge of a registered Discord integration (SPEC FR-L38a).
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/tools/integrations/{id}/discord/bridges` | → `{bridges, outcomes}` |
//! | PUT    | `/api/tools/integrations/{id}/discord/bridges` | `{bridges: [{discord_channel_id, channel}]}` → `{bridges, outcomes}` |
//! | POST   | `/api/tools/integrations/{id}/discord/sync` | → `{outcomes}` of this sync |
//!
//! A bridge pairs one provisioned Discord channel with one Ember channel. A sync sends the Ember
//! messages after the bridge's `delivered_seq` to Discord (Create Message) and brings the Discord
//! messages after `imported_after` into Ember (Get Channel Messages). Every attempt is stored as
//! an outcome of the integration. A failure other than Discord refusing one message (400) stops
//! that direction with its cursor kept, so the next sync retries in order.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::header::HeaderValue;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::providers::{discord_auth, discord_request, Provider};
use super::Provisioning;
use crate::channels::{Message, INTEGRATION_PREFIX, SYSTEM};
use crate::session::{Push, Sessions};
use crate::store::{now_ms, Store};

pub(crate) const MIGRATION: &str = "
CREATE TABLE discord_bridges (
    integration     TEXT NOT NULL,
    discord_channel TEXT NOT NULL,
    channel         TEXT NOT NULL,
    delivered_seq   INTEGER NOT NULL,
    imported_after  TEXT NOT NULL,
    PRIMARY KEY (integration, discord_channel),
    UNIQUE (integration, channel)
);
CREATE TABLE discord_bridge_outcomes (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    integration     TEXT NOT NULL,
    discord_channel TEXT NOT NULL,
    channel         TEXT NOT NULL,
    direction       TEXT NOT NULL CHECK (direction IN ('deliver', 'import')),
    seq             INTEGER,
    discord_message TEXT,
    outcome         TEXT NOT NULL,
    at              INTEGER NOT NULL
);
CREATE INDEX discord_bridge_outcomes_sent ON discord_bridge_outcomes (integration, discord_message);
";

/// How often the server syncs every bridge, unless `EMBER_DISCORD_SYNC_SECS` says otherwise.
pub const SYNC_SECS: u64 = 30;
/// Discord's limit on a message's `content`.
const MAX_CONTENT_CHARS: usize = 2000;
/// Discord's largest page of Get Channel Messages.
const PAGE: usize = 100;
/// Pages read per bridge and sync; the rest waits for the next sync.
const MAX_PAGES: usize = 10;
/// Ember messages sent per bridge and sync.
const MAX_DELIVERIES: i64 = 100;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Outcomes listed by `GET` and kept per integration.
const LISTED_OUTCOMES: i64 = 50;
const KEPT_OUTCOMES: i64 = 1000;
/// Discord's epoch (2015-01-01T00:00:00Z) in Unix milliseconds, for snowflakes.
const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
/// Discord message types that carry a person's text: DEFAULT and REPLY.
const TEXT_TYPES: [u8; 2] = [0, 19];

/// The bridge state shared by the routes and the periodic sync.
pub struct DiscordBridge {
    store: Arc<Store>,
    sessions: Arc<Sessions>,
    provisioning: Arc<Provisioning>,
    /// One sync at a time, so cursors move in order.
    running: tokio::sync::Mutex<()>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BridgeSpec {
    discord_channel_id: String,
    channel: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BridgesBody {
    bridges: Vec<BridgeSpec>,
}

#[derive(Debug, Clone, Serialize)]
struct Bridge {
    discord_channel_id: String,
    channel: String,
    delivered_seq: i64,
    imported_after: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    direction: &'static str,
    discord_channel_id: String,
    channel: String,
    seq: Option<i64>,
    discord_message_id: Option<String>,
    outcome: String,
    at: i64,
}

#[derive(Deserialize)]
struct DiscordAuthor {
    username: String,
    global_name: Option<String>,
}

#[derive(Deserialize)]
struct DiscordMessage {
    id: String,
    #[serde(rename = "type")]
    kind: u8,
    #[serde(default)]
    content: String,
    author: DiscordAuthor,
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

/// Why a Discord call did not succeed, as the outcome names it.
fn failure(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "rejected",
        401 => "reauth_required",
        403 => "forbidden",
        404 => "not_found",
        429 => "rate_limited",
        _ => "unavailable",
    }
}

fn snowflake_at(ms: i64) -> String {
    (((ms - DISCORD_EPOCH_MS).max(0) as u64) << 22).to_string()
}

fn valid_snowflake(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// `text` cut to `max` characters.
fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn error(status: StatusCode, code: &'static str, msg: &str) -> Response {
    (status, Json(json!({ "code": code, "error": msg }))).into_response()
}

fn storage(_: impl std::fmt::Display) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Storage error")
}

/// Bounded body read; `None` on a network error or a body past the limit.
async fn body(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

impl DiscordBridge {
    pub fn new(store: Arc<Store>, sessions: Arc<Sessions>, provisioning: Arc<Provisioning>) -> Arc<Self> {
        Arc::new(Self { store, sessions, provisioning, running: tokio::sync::Mutex::new(()) })
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/api/tools/integrations/{id}/discord/bridges", get(list_route).put(set_route))
            .route("/api/tools/integrations/{id}/discord/sync", post(sync_route))
            .with_state(self)
    }

    /// Sync every bridge now and then every `every` (FR-L38a).
    pub fn spawn(self: Arc<Self>, every: Duration) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if let Err(err) = self.sync_all().await {
                    tracing::warn!("discord bridge sync failed: {err:#}");
                }
            }
        })
    }

    /// The period from `EMBER_DISCORD_SYNC_SECS` (at least 1), else [`SYNC_SECS`].
    pub fn period_from_env() -> Duration {
        let secs = std::env::var("EMBER_DISCORD_SYNC_SECS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(SYNC_SECS);
        Duration::from_secs(secs.max(1))
    }

    /// Sync every Discord integration that has a bridge.
    pub async fn sync_all(&self) -> anyhow::Result<()> {
        let ids: Vec<String> = {
            let conn = self.store.conn();
            let mut stmt = conn.prepare("SELECT DISTINCT integration FROM discord_bridges ORDER BY integration")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in ids {
            self.sync(&id).await?;
        }
        Ok(())
    }

    /// The bot token and provisioned channels of a registered Discord integration; `Ok(None)` when
    /// the integration is unknown or not Discord.
    fn connection(&self, id: &str) -> rusqlite::Result<Option<Option<(HeaderValue, Vec<String>)>>> {
        let Some(row) = super::get(&self.store.conn(), id)? else { return Ok(None) };
        if row.provider != Provider::Discord {
            return Ok(None);
        }
        let connection = self
            .provisioning
            .connections
            .get(&row.connection)
            .and_then(|c| c.discord())
            .and_then(|(token, channels)| Some((discord_auth(token.as_str())?, channels.to_vec())));
        Ok(Some(connection))
    }

    fn bridges(&self, id: &str) -> rusqlite::Result<Vec<Bridge>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare(
            "SELECT discord_channel, channel, delivered_seq, imported_after FROM discord_bridges
             WHERE integration = ?1 ORDER BY discord_channel",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(Bridge { discord_channel_id: r.get(0)?, channel: r.get(1)?, delivered_seq: r.get(2)?, imported_after: r.get(3)? })
        })?;
        rows.collect()
    }

    fn outcomes(&self, id: &str) -> rusqlite::Result<Vec<Outcome>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare(
            "SELECT direction, discord_channel, channel, seq, discord_message, outcome, at
             FROM discord_bridge_outcomes WHERE integration = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![id, LISTED_OUTCOMES], |r| {
            let direction: String = r.get(0)?;
            Ok(Outcome {
                direction: if direction == "deliver" { "deliver" } else { "import" },
                discord_channel_id: r.get(1)?,
                channel: r.get(2)?,
                seq: r.get(3)?,
                discord_message_id: r.get(4)?,
                outcome: r.get(5)?,
                at: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    fn record(&self, id: &str, bridge: &Bridge, direction: &'static str, seq: Option<i64>, message: Option<&str>, outcome: &str) -> rusqlite::Result<Outcome> {
        let at = now_ms();
        let conn = self.store.conn();
        conn.execute(
            "INSERT INTO discord_bridge_outcomes (integration, discord_channel, channel, direction, seq, discord_message, outcome, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, bridge.discord_channel_id, bridge.channel, direction, seq, message, outcome, at],
        )?;
        // Only the newest outcomes are kept. The echo check needs a delivery only until the
        // import cursor passes it, which happens in the same sync.
        conn.execute(
            "DELETE FROM discord_bridge_outcomes WHERE integration = ?1 AND id <= (
                 SELECT id FROM discord_bridge_outcomes WHERE integration = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![id, KEPT_OUTCOMES],
        )?;
        Ok(Outcome {
            direction,
            discord_channel_id: bridge.discord_channel_id.clone(),
            channel: bridge.channel.clone(),
            seq,
            discord_message_id: message.map(String::from),
            outcome: outcome.to_owned(),
            at,
        })
    }

    /// Replace the integration's bridges. A bridge set again unchanged keeps its cursors; a new
    /// one starts now in both directions.
    fn set(&self, id: &str, specs: &[BridgeSpec]) -> rusqlite::Result<()> {
        let existing = self.bridges(id)?;
        let mut conn = self.store.conn();
        let tx = conn.transaction()?;
        for old in &existing {
            let kept = specs.iter().any(|s| s.discord_channel_id == old.discord_channel_id && s.channel == old.channel);
            if !kept {
                tx.execute(
                    "DELETE FROM discord_bridges WHERE integration = ?1 AND discord_channel = ?2",
                    params![id, old.discord_channel_id],
                )?;
            }
        }
        let now = now_ms();
        for spec in specs {
            let seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM channel_messages WHERE channel_id = ?1",
                [&spec.channel],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO discord_bridges (integration, discord_channel, channel, delivered_seq, imported_after)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (integration, discord_channel) DO NOTHING",
                params![id, spec.discord_channel_id, spec.channel, seq, snowflake_at(now)],
            )?;
        }
        tx.commit()
    }

    /// One sync of one integration's bridges. `Ok(None)` when the integration is unknown or not
    /// Discord; an unprovisioned connection syncs nothing.
    pub async fn sync(&self, id: &str) -> anyhow::Result<Option<Vec<Outcome>>> {
        let _running = self.running.lock().await;
        let Some(connection) = self.connection(id)? else { return Ok(None) };
        let Some((auth, provisioned)) = connection else { return Ok(Some(Vec::new())) };
        let mut outcomes = Vec::new();
        for bridge in self.bridges(id)? {
            // A channel no longer provisioned is no longer granted to Ember.
            if !provisioned.contains(&bridge.discord_channel_id) {
                continue;
            }
            self.deliver(id, &auth, &bridge, &mut outcomes).await?;
            self.import(id, &auth, &bridge, &mut outcomes).await?;
        }
        Ok(Some(outcomes))
    }

    fn channel_url(&self, bridge: &Bridge) -> String {
        format!("{}/channels/{}/messages", self.provisioning.discord_api, bridge.discord_channel_id)
    }

    async fn deliver(&self, id: &str, auth: &HeaderValue, bridge: &Bridge, outcomes: &mut Vec<Outcome>) -> anyhow::Result<()> {
        let messages: Vec<Message> = match self.store.channel_messages_after(&bridge.channel, bridge.delivered_seq, Some(MAX_DELIVERIES), false) {
            Ok(messages) => messages,
            Err(_) => {
                outcomes.push(self.record(id, bridge, "deliver", None, None, "channel_failed")?);
                return Ok(());
            }
        };
        for message in messages {
            // The server's own notes and messages an integration brought in are not sent out.
            let send = message.from != SYSTEM && !message.from.starts_with(INTEGRATION_PREFIX);
            if send {
                let content = cut(&format!("{}: {}", message.author_name, message.text), MAX_CONTENT_CHARS);
                let request = discord_request(self.provisioning.http.post(self.channel_url(bridge)), auth)
                    .json(&json!({ "content": content, "allowed_mentions": { "parse": [] } }));
                let (outcome, sent) = match request.send().await {
                    Ok(response) if response.status().is_success() => {
                        match body(response).await.and_then(|b| serde_json::from_slice::<Created>(&b).ok()) {
                            Some(created) => ("delivered", Some(created.id)),
                            None => ("unavailable", None),
                        }
                    }
                    Ok(response) => (failure(response.status()), None),
                    Err(_) => ("unavailable", None),
                };
                outcomes.push(self.record(id, bridge, "deliver", Some(message.seq), sent.as_deref(), outcome)?);
                if outcome != "delivered" && outcome != "rejected" {
                    return Ok(());
                }
            }
            self.store.conn().execute(
                "UPDATE discord_bridges SET delivered_seq = ?3 WHERE integration = ?1 AND discord_channel = ?2",
                params![id, bridge.discord_channel_id, message.seq],
            )?;
        }
        Ok(())
    }

    async fn import(&self, id: &str, auth: &HeaderValue, bridge: &Bridge, outcomes: &mut Vec<Outcome>) -> anyhow::Result<()> {
        let mut after = bridge.imported_after.clone();
        for _ in 0..MAX_PAGES {
            let request = discord_request(self.provisioning.http.get(self.channel_url(bridge)), auth)
                .query(&[("after", after.as_str()), ("limit", "100")]);
            let page: Option<Vec<DiscordMessage>> = match request.send().await {
                Ok(response) if response.status().is_success() => {
                    match body(response).await.and_then(|b| serde_json::from_slice(&b).ok()) {
                        Some(page) => Some(page),
                        None => {
                            outcomes.push(self.record(id, bridge, "import", None, None, "unavailable")?);
                            None
                        }
                    }
                }
                Ok(response) => {
                    let outcome = match failure(response.status()) {
                        "rejected" => "unavailable",
                        other => other,
                    };
                    outcomes.push(self.record(id, bridge, "import", None, None, outcome)?);
                    None
                }
                Err(_) => {
                    outcomes.push(self.record(id, bridge, "import", None, None, "unavailable")?);
                    None
                }
            };
            let Some(mut page) = page else { return Ok(()) };
            let full = page.len() >= PAGE;
            // Discord returns newest first; ids are snowflakes, so their numbers order them.
            page.retain(|m| valid_snowflake(&m.id));
            page.sort_by_key(|m| m.id.parse::<u64>().unwrap_or(0));
            for message in page {
                if !self.sent_by_bridge(id, &message.id)? && TEXT_TYPES.contains(&message.kind) {
                    if message.content.trim().is_empty() {
                        outcomes.push(self.record(id, bridge, "import", None, Some(&message.id), "skipped_empty")?);
                    } else {
                        let name = message.author.global_name.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&message.author.username);
                        let text = format!("{name}: {}", message.content);
                        match self.store.post_channel_integration_message(&bridge.channel, id, &text) {
                            Ok(posted) => {
                                let seq = posted.seq;
                                self.sessions.publish(Push::ChannelMessage { channel_id: bridge.channel.clone(), message: posted });
                                outcomes.push(self.record(id, bridge, "import", Some(seq), Some(&message.id), "imported")?);
                            }
                            Err(_) => {
                                outcomes.push(self.record(id, bridge, "import", None, Some(&message.id), "channel_failed")?);
                                return Ok(());
                            }
                        }
                    }
                }
                self.store.conn().execute(
                    "UPDATE discord_bridges SET imported_after = ?3 WHERE integration = ?1 AND discord_channel = ?2",
                    params![id, bridge.discord_channel_id, message.id],
                )?;
                after = message.id;
            }
            if !full {
                break;
            }
        }
        Ok(())
    }

    fn sent_by_bridge(&self, id: &str, message: &str) -> rusqlite::Result<bool> {
        self.store
            .conn()
            .query_row(
                "SELECT 1 FROM discord_bridge_outcomes WHERE integration = ?1 AND discord_message = ?2 AND direction = 'deliver' LIMIT 1",
                params![id, message],
                |_| Ok(()),
            )
            .optional()
            .map(|row| row.is_some())
    }

    fn listing(&self, id: &str) -> Result<Response, Response> {
        let bridges = self.bridges(id).map_err(storage)?;
        let outcomes = self.outcomes(id).map_err(storage)?;
        Ok(Json(json!({ "bridges": bridges, "outcomes": outcomes })).into_response())
    }
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "Discord integration not found")
}

async fn list_route(State(bridge): State<Arc<DiscordBridge>>, Path(id): Path<String>) -> Response {
    match bridge.connection(&id) {
        Ok(None) => not_found(),
        Ok(Some(_)) => bridge.listing(&id).unwrap_or_else(|e| e),
        Err(e) => storage(e),
    }
}

async fn set_route(State(bridge): State<Arc<DiscordBridge>>, Path(id): Path<String>, Json(body): Json<BridgesBody>) -> Response {
    let provisioned = match bridge.connection(&id) {
        Ok(None) => return not_found(),
        Ok(Some(connection)) => connection.map(|(_, channels)| channels).unwrap_or_default(),
        Err(e) => return storage(e),
    };
    let specs = body.bridges;
    let mut seen_discord = std::collections::HashSet::new();
    let mut seen_channel = std::collections::HashSet::new();
    for spec in &specs {
        let valid = provisioned.contains(&spec.discord_channel_id)
            && seen_discord.insert(spec.discord_channel_id.as_str())
            && seen_channel.insert(spec.channel.as_str())
            && bridge.store.channel_name(&spec.channel).is_some();
        if !valid {
            return error(StatusCode::BAD_REQUEST, "bad_request", "Discord channel not provisioned, repeated, or Ember channel not found");
        }
    }
    // Wait for a running sync, so it does not move a cursor of a bridge being replaced.
    let _running = bridge.running.lock().await;
    if let Err(e) = bridge.set(&id, &specs) {
        return storage(e);
    }
    bridge.listing(&id).unwrap_or_else(|e| e)
}

async fn sync_route(State(bridge): State<Arc<DiscordBridge>>, Path(id): Path<String>) -> Response {
    match bridge.sync(&id).await {
        Ok(None) => not_found(),
        Ok(Some(outcomes)) => Json(json!({ "outcomes": outcomes })).into_response(),
        Err(e) => storage(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l38a_snowflake_of_a_time_orders_after_earlier_messages() {
        assert_eq!(snowflake_at(DISCORD_EPOCH_MS), "0");
        assert_eq!(snowflake_at(DISCORD_EPOCH_MS + 1), (1u64 << 22).to_string());
        assert!(valid_snowflake("175928847299117063"));
        assert!(!valid_snowflake("12a"));
    }

    #[test]
    fn fr_l38a_failures_name_the_discord_status() {
        for (code, outcome) in [(400, "rejected"), (401, "reauth_required"), (403, "forbidden"), (404, "not_found"), (429, "rate_limited"), (500, "unavailable")] {
            assert_eq!(failure(StatusCode::from_u16(code).unwrap()), outcome);
        }
        assert_eq!(cut(&"x".repeat(2500), MAX_CONTENT_CHARS).chars().count(), 2000);
    }
}
