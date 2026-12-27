//! The Discord bridge of a registered Discord integration (SPEC FR-L38a).
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/tools/integrations/{id}/discord/bridges` | → `{bridges, outcomes}` |
//! | PUT    | `/api/tools/integrations/{id}/discord/bridges` | `{bridges: [{discord_channel_id, channel}]}` → `{bridges, outcomes}` |
//!
//! A bridge pairs one provisioned Discord channel with one Ember channel. Outbound, every Ember
//! channel message the server pushes (`channel_message`) sends the bridged channel's messages after
//! `delivered_seq` to Discord with Create Message. Inbound, a Discord Gateway connection per
//! integration ([`gateway`]) brings `MESSAGE_CREATE` events of bridged channels into Ember. After
//! a fresh session (`READY`, not a resume) the messages after `imported_after` are read once with
//! Get Channel Messages, because Discord replays missed events only on a resume. Every attempt is
//! stored as an outcome of the integration. A failure other than Discord refusing one message
//! (400) stops that direction with its cursor kept: the next Ember message, a rate limit's
//! `retry_after`, or the next gateway `READY`/`RESUMED` retries in order.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use reqwest::header::HeaderValue;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use zeroize::Zeroizing;

use super::providers::{discord_auth, discord_request, Provider};
use super::Provisioning;
use crate::channels::{Message, INTEGRATION_PREFIX, SYSTEM, USER};
use crate::session::{Push, Sessions};
use crate::store::{now_ms, Store};

mod gateway;

pub(crate) const MIGRATION: &str = "
CREATE TABLE discord_bridge_settings (
    integration     TEXT PRIMARY KEY,
    owner_name      TEXT NOT NULL
);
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

/// Discord's limit on a message's `content`.
const MAX_CONTENT_CHARS: usize = 2000;
/// Discord's largest page of Get Channel Messages.
const PAGE: usize = 100;
/// Pages read per bridge after a fresh gateway session; the rest is not brought in.
const MAX_PAGES: usize = 10;
/// Ember messages sent per bridge in one delivery run.
const MAX_DELIVERIES: i64 = 100;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Outcomes listed by `GET` and kept per integration.
const LISTED_OUTCOMES: i64 = 50;
const KEPT_OUTCOMES: i64 = 1000;
/// Discord's epoch (2015-01-01T00:00:00Z) in Unix milliseconds, for snowflakes.
const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
/// Discord message types that carry a person's text: DEFAULT and REPLY.
const TEXT_TYPES: [u8; 2] = [0, 19];
/// The longest wait a rate limit's `retry_after` is honoured with.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);

/// The bridge state shared by the routes, the push listener and the gateway connections.
pub struct DiscordBridge {
    store: Arc<Store>,
    sessions: Arc<Sessions>,
    provisioning: Arc<Provisioning>,
    /// One delivery run at a time, so Ember messages reach Discord in order.
    delivering: tokio::sync::Mutex<()>,
    /// The gateway connection task of each integration.
    gateways: std::sync::Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BridgeSpec {
    discord_channel_id: String,
    channel: String,
}

/// The bridge kept an owner name of its own for each integration until the server had one owner
/// profile (SPEC `FR-S20`, #1560). The first such name becomes the profile's, cut to its 64
/// characters, unless a person set one there; it replaces a name that came from the hub, because a
/// person typed it.
pub(crate) const OWNER_NAME_MIGRATION: &str = "
INSERT INTO owner_profile (id, name, source)
SELECT 1, trim(substr(owner_name, 1, 64)), 'set' FROM discord_bridge_settings
WHERE trim(owner_name) <> '' ORDER BY rowid LIMIT 1
ON CONFLICT (id) DO UPDATE SET name = excluded.name, source = excluded.source
WHERE owner_profile.source <> 'set';
DROP TABLE discord_bridge_settings;
";

/// The author of the owner's messages on Discord while the server has no owner name.
const UNNAMED_OWNER: &str = "Owner";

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
    id: String,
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

#[derive(Deserialize)]
struct RateLimited {
    retry_after: f64,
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

fn snowflake(id: &str) -> Option<u64> {
    if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    id.parse().ok()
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

/// What a registered Discord integration can use: the REST header and the raw bot token for the
/// gateway's Identify and Resume.
struct Credentials {
    auth: HeaderValue,
    token: Zeroizing<String>,
    channels: Vec<String>,
}

impl DiscordBridge {
    pub fn new(store: Arc<Store>, sessions: Arc<Sessions>, provisioning: Arc<Provisioning>) -> Arc<Self> {
        Arc::new(Self {
            store,
            sessions,
            provisioning,
            delivering: tokio::sync::Mutex::new(()),
            gateways: std::sync::Mutex::new(HashMap::new()),
        })
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/api/tools/integrations/{id}/discord/bridges", get(list_route).put(set_route))
            .with_state(self)
    }

    /// Listen for Ember channel messages and connect the gateway of every bridged integration.
    pub fn start(self: Arc<Self>) {
        let listener = self.clone();
        let mut pushes = self.sessions.subscribe();
        tokio::spawn(async move {
            // Messages written while the server was down go out first.
            listener.deliver_all().await;
            loop {
                match pushes.recv().await {
                    Ok(Push::ChannelMessage { channel_id, .. }) => listener.deliver_channel(&channel_id).await,
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => listener.deliver_all().await,
                    Err(RecvError::Closed) => break,
                }
            }
        });
        match self.bridged_integrations() {
            Ok(ids) => ids.iter().for_each(|id| self.ensure_gateway(id)),
            Err(err) => tracing::warn!("discord bridges could not be read: {err}"),
        }
    }

    /// Start the integration's gateway connection unless it is running.
    fn ensure_gateway(self: &Arc<Self>, id: &str) {
        let mut gateways = self.gateways.lock().unwrap_or_else(|e| e.into_inner());
        if gateways.get(id).is_some_and(|task| !task.is_finished()) {
            return;
        }
        gateways.insert(id.to_owned(), tokio::spawn(gateway::run(self.clone(), id.to_owned())));
    }

    fn bridged_integrations(&self) -> rusqlite::Result<Vec<String>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT integration FROM discord_bridges ORDER BY integration")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }

    /// `Ok(None)` when the integration is unknown or not Discord; `Ok(Some(None))` when its
    /// connection is not provisioned (any more).
    fn credentials(&self, id: &str) -> rusqlite::Result<Option<Option<Credentials>>> {
        let Some(row) = super::get(&self.store.conn(), id)? else { return Ok(None) };
        if row.provider != Provider::Discord {
            return Ok(None);
        }
        let credentials = self
            .provisioning
            .connections
            .get(&row.connection)
            .and_then(|c| c.discord())
            .and_then(|(token, channels)| {
                Some(Credentials {
                    auth: discord_auth(token.as_str())?,
                    token: Zeroizing::new(token.as_str().to_owned()),
                    channels: channels.to_vec(),
                })
            });
        Ok(Some(credentials))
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

    fn bridge(&self, id: &str, discord_channel: &str) -> rusqlite::Result<Option<Bridge>> {
        Ok(self.bridges(id)?.into_iter().find(|b| b.discord_channel_id == discord_channel))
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

    fn record(&self, id: &str, bridge: &Bridge, direction: &'static str, seq: Option<i64>, message: Option<&str>, outcome: &str) -> rusqlite::Result<()> {
        let conn = self.store.conn();
        conn.execute(
            "INSERT INTO discord_bridge_outcomes (integration, discord_channel, channel, direction, seq, discord_message, outcome, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, bridge.discord_channel_id, bridge.channel, direction, seq, message, outcome, now_ms()],
        )?;
        // Only the newest outcomes are kept.
        conn.execute(
            "DELETE FROM discord_bridge_outcomes WHERE integration = ?1 AND id <= (
                 SELECT id FROM discord_bridge_outcomes WHERE integration = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![id, KEPT_OUTCOMES],
        )?;
        Ok(())
    }

    /// Record `outcome` on the import side of every bridge of the integration (a gateway failure).
    fn record_gateway(&self, id: &str, outcome: &str) {
        let result = self.bridges(id).and_then(|bridges| {
            bridges.iter().try_for_each(|bridge| self.record(id, bridge, "import", None, None, outcome))
        });
        if let Err(err) = result {
            tracing::warn!("discord outcome could not be stored: {err}");
        }
    }

    /// Replace the integration's bridges. A bridge set again unchanged keeps its
    /// cursors; a new one starts now in both directions.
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

    fn channel_url(&self, discord_channel: &str) -> String {
        format!("{}/channels/{}/messages", self.provisioning.discord_api, discord_channel)
    }

    /// Deliver every bridge of every integration.
    async fn deliver_all(self: &Arc<Self>) {
        let pairs = self.bridged_integrations().map(|ids| {
            ids.into_iter()
                .flat_map(|id| self.bridges(&id).unwrap_or_default().into_iter().map(move |b| (id.clone(), b.discord_channel_id)))
                .collect::<Vec<_>>()
        });
        match pairs {
            Ok(pairs) => {
                for (id, discord_channel) in pairs {
                    self.deliver(&id, &discord_channel).await;
                }
            }
            Err(err) => tracing::warn!("discord bridges could not be read: {err}"),
        }
    }

    /// Deliver every bridge of the integration.
    async fn deliver_integration(self: &Arc<Self>, id: &str) {
        for bridge in self.bridges(id).unwrap_or_default() {
            self.deliver(id, &bridge.discord_channel_id).await;
        }
    }

    /// Deliver the bridges of one Ember channel (it has at most one per integration).
    async fn deliver_channel(self: &Arc<Self>, channel: &str) {
        let pairs: rusqlite::Result<Vec<(String, String)>> = (|| {
            let conn = self.store.conn();
            let mut stmt = conn.prepare("SELECT integration, discord_channel FROM discord_bridges WHERE channel = ?1")?;
            let rows = stmt.query_map([channel], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })();
        for (id, discord_channel) in pairs.unwrap_or_default() {
            self.deliver(&id, &discord_channel).await;
        }
    }

    async fn deliver(self: &Arc<Self>, id: &str, discord_channel: &str) {
        let _delivering = self.delivering.lock().await;
        if let Err(err) = self.deliver_locked(id, discord_channel).await {
            tracing::warn!("discord delivery failed: {err:#}");
        }
    }

    /// [`Self::deliver`] behind a box, so the delayed retry it schedules for itself has a finite type.
    fn deliver_boxed(self: Arc<Self>, id: String, discord_channel: String) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move { self.deliver(&id, &discord_channel).await })
    }

    async fn deliver_locked(self: &Arc<Self>, id: &str, discord_channel: &str) -> anyhow::Result<()> {
        let Some(Some(credentials)) = self.credentials(id)? else { return Ok(()) };
        // A channel no longer provisioned is no longer granted to Ember.
        if !credentials.channels.iter().any(|c| c == discord_channel) {
            return Ok(());
        }
        let Some(bridge) = self.bridge(id, discord_channel)? else { return Ok(()) };
        let read = self.store.channel_messages_after(&bridge.channel, bridge.delivered_seq, Some(MAX_DELIVERIES), false);
        let (messages, owner_name): (Vec<Message>, String) = match (read, crate::owner::profile::load(&self.store)) {
            (Ok(messages), Ok(owner)) => (messages, owner.name.unwrap_or_else(|| UNNAMED_OWNER.to_owned())),
            _ => {
                self.record(id, &bridge, "deliver", None, None, "channel_failed")?;
                return Ok(());
            }
        };
        for message in messages {
            // The server's own notes and messages an integration brought in are not sent out.
            let send = message.from != SYSTEM && !message.from.starts_with(INTEGRATION_PREFIX);
            if send {
                let author = if message.from == USER { owner_name.as_str() } else { message.author_name.as_str() };
                let content = cut(&format!("{author}: {}", message.text), MAX_CONTENT_CHARS);
                let request = discord_request(self.provisioning.http.post(self.channel_url(discord_channel)), &credentials.auth)
                    .json(&json!({ "content": content, "allowed_mentions": { "parse": [] } }));
                let mut retry_after = None;
                let (outcome, sent) = match request.send().await {
                    Ok(response) if response.status().is_success() => {
                        match body(response).await.and_then(|b| serde_json::from_slice::<Created>(&b).ok()) {
                            Some(created) => ("delivered", Some(created.id)),
                            None => ("unavailable", None),
                        }
                    }
                    Ok(response) => {
                        let outcome = failure(response.status());
                        if outcome == "rate_limited" {
                            retry_after = body(response).await.and_then(|b| serde_json::from_slice::<RateLimited>(&b).ok()).map(|r| r.retry_after);
                        }
                        (outcome, None)
                    }
                    Err(_) => ("unavailable", None),
                };
                self.record(id, &bridge, "deliver", Some(message.seq), sent.as_deref(), outcome)?;
                if outcome != "delivered" && outcome != "rejected" {
                    if let Some(secs) = retry_after.filter(|s| s.is_finite() && *s >= 0.0) {
                        let wait = Duration::from_secs_f64(secs).min(MAX_RETRY_AFTER);
                        let (bridge_task, id, discord_channel) = (self.clone(), id.to_owned(), discord_channel.to_owned());
                        tokio::spawn(async move {
                            tokio::time::sleep(wait).await;
                            bridge_task.deliver_boxed(id, discord_channel).await;
                        });
                    }
                    return Ok(());
                }
            }
            self.store.conn().execute(
                "UPDATE discord_bridges SET delivered_seq = ?3 WHERE integration = ?1 AND discord_channel = ?2",
                params![id, discord_channel, message.seq],
            )?;
        }
        Ok(())
    }

    /// Bring one Discord message of a bridged channel into Ember (a gateway `MESSAGE_CREATE` or a
    /// message read after a fresh session). `bot` is the bridge's own Discord user.
    fn import(&self, id: &str, bridge: &Bridge, message: DiscordMessage, bot: Option<&str>) -> anyhow::Result<()> {
        let Some(number) = snowflake(&message.id) else { return Ok(()) };
        // Already handled: a replayed event or a message read twice.
        if snowflake(&bridge.imported_after).is_some_and(|after| number <= after) {
            return Ok(());
        }
        let own = bot == Some(message.author.id.as_str()) || self.sent_by_bridge(id, &message.id)?;
        if !own && TEXT_TYPES.contains(&message.kind) {
            if message.content.trim().is_empty() {
                self.record(id, bridge, "import", None, Some(&message.id), "skipped_empty")?;
            } else {
                let name = message.author.global_name.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&message.author.username);
                let text = format!("{name}: {}", message.content);
                match self.store.post_channel_integration_message(&bridge.channel, id, &text) {
                    Ok(posted) => {
                        let seq = posted.seq;
                        self.sessions.publish(Push::ChannelMessage { channel_id: bridge.channel.clone(), message: posted });
                        self.record(id, bridge, "import", Some(seq), Some(&message.id), "imported")?;
                    }
                    Err(_) => {
                        self.record(id, bridge, "import", None, Some(&message.id), "channel_failed")?;
                        return Ok(());
                    }
                }
            }
        }
        self.store.conn().execute(
            "UPDATE discord_bridges SET imported_after = ?3 WHERE integration = ?1 AND discord_channel = ?2",
            params![id, bridge.discord_channel_id, message.id],
        )?;
        Ok(())
    }

    /// A gateway `MESSAGE_CREATE`: imported when its channel is bridged and provisioned.
    fn on_message(&self, id: &str, data: &serde_json::Value, bot: Option<&str>) -> anyhow::Result<()> {
        let Some(discord_channel) = data["channel_id"].as_str() else { return Ok(()) };
        let Some(Some(credentials)) = self.credentials(id)? else { return Ok(()) };
        if !credentials.channels.iter().any(|c| c == discord_channel) {
            return Ok(());
        }
        let Some(bridge) = self.bridge(id, discord_channel)? else { return Ok(()) };
        let Ok(message) = serde_json::from_value::<DiscordMessage>(data.clone()) else { return Ok(()) };
        self.import(id, &bridge, message, bot)
    }

    /// After a fresh gateway session, read each bridge's messages after its cursor once, oldest
    /// first, because Discord replays missed events only on a resume.
    async fn catch_up(&self, id: &str, bot: Option<&str>) -> anyhow::Result<()> {
        let Some(Some(credentials)) = self.credentials(id)? else { return Ok(()) };
        for start in self.bridges(id)? {
            if !credentials.channels.contains(&start.discord_channel_id) {
                continue;
            }
            for _ in 0..MAX_PAGES {
                let Some(bridge) = self.bridge(id, &start.discord_channel_id)? else { break };
                let request = discord_request(self.provisioning.http.get(self.channel_url(&bridge.discord_channel_id)), &credentials.auth)
                    .query(&[("after", bridge.imported_after.as_str()), ("limit", "100")]);
                let page: Vec<DiscordMessage> = match request.send().await {
                    Ok(response) if response.status().is_success() => {
                        match body(response).await.and_then(|b| serde_json::from_slice(&b).ok()) {
                            Some(page) => page,
                            None => {
                                self.record(id, &bridge, "import", None, None, "unavailable")?;
                                break;
                            }
                        }
                    }
                    Ok(response) => {
                        let outcome = match failure(response.status()) {
                            "rejected" => "unavailable",
                            other => other,
                        };
                        self.record(id, &bridge, "import", None, None, outcome)?;
                        break;
                    }
                    Err(_) => {
                        self.record(id, &bridge, "import", None, None, "unavailable")?;
                        break;
                    }
                };
                let full = page.len() >= PAGE;
                // Discord returns newest first; ids are snowflakes, so their numbers order them.
                let mut page: Vec<DiscordMessage> = page.into_iter().filter(|m| snowflake(&m.id).is_some()).collect();
                page.sort_by_key(|m| snowflake(&m.id).unwrap_or(0));
                for message in page {
                    let Some(bridge) = self.bridge(id, &start.discord_channel_id)? else { break };
                    self.import(id, &bridge, message, bot)?;
                }
                if !full {
                    break;
                }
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

    #[expect(clippy::result_large_err, reason = "return the Axum error response directly without boxing it")]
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
    match bridge.credentials(&id) {
        Ok(None) => not_found(),
        Ok(Some(_)) => bridge.listing(&id).unwrap_or_else(|e| e),
        Err(e) => storage(e),
    }
}

async fn set_route(State(bridge): State<Arc<DiscordBridge>>, Path(id): Path<String>, Json(body): Json<BridgesBody>) -> Response {
    let provisioned = match bridge.credentials(&id) {
        Ok(None) => return not_found(),
        Ok(Some(credentials)) => credentials.map(|c| c.channels).unwrap_or_default(),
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
    {
        // Wait for a running delivery, so it does not move a cursor of a bridge being replaced.
        let _delivering = bridge.delivering.lock().await;
        if let Err(e) = bridge.set(&id, &specs) {
            return storage(e);
        }
    }
    if !specs.is_empty() {
        bridge.ensure_gateway(&id);
    }
    bridge.listing(&id).unwrap_or_else(|e| e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l38a_snowflake_of_a_time_orders_after_earlier_messages() {
        assert_eq!(snowflake_at(DISCORD_EPOCH_MS), "0");
        assert_eq!(snowflake_at(DISCORD_EPOCH_MS + 1), (1u64 << 22).to_string());
        assert_eq!(snowflake("175928847299117063"), Some(175_928_847_299_117_063));
        assert_eq!(snowflake("12a"), None);
    }

    #[test]
    fn fr_l38a_failures_name_the_discord_status() {
        for (code, outcome) in [(400, "rejected"), (401, "reauth_required"), (403, "forbidden"), (404, "not_found"), (429, "rate_limited"), (500, "unavailable")] {
            assert_eq!(failure(StatusCode::from_u16(code).unwrap()), outcome);
        }
        assert_eq!(cut(&"x".repeat(2500), MAX_CONTENT_CHARS).chars().count(), 2000);
    }

    /// The profile after a server with these bridge names, and this owner profile, is updated.
    fn updated(names: &[&str], profile: Option<(&str, &str)>) -> crate::owner::profile::OwnerProfile {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ember.db");
        let before = crate::store::migration_position(OWNER_NAME_MIGRATION).unwrap();
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            crate::store::migrate_up_to(&mut conn, before).unwrap();
            for (i, name) in names.iter().enumerate() {
                conn.execute(
                    "INSERT INTO discord_bridge_settings (integration, owner_name) VALUES (?1, ?2)",
                    params![format!("discord-{i}"), name],
                )
                .unwrap();
            }
            if let Some((name, source)) = profile {
                conn.execute("INSERT INTO owner_profile (id, name, source) VALUES (1, ?1, ?2)", [name, source]).unwrap();
            }
        }
        let store = Store::open(&path).unwrap();
        let left: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'discord_bridge_settings'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "the bridge keeps no name of its own");
        crate::owner::profile::load(&store).unwrap()
    }

    #[test]
    fn fr_l38a_the_bridges_own_name_becomes_the_owner_name_once() {
        use crate::owner::profile::{OwnerProfile, Source, NAME_MAX_CHARS};
        let set = |name: &str| OwnerProfile { name: Some(name.to_owned()), source: Some(Source::Set) };
        assert_eq!(updated(&[], None), OwnerProfile::default());
        assert_eq!(updated(&["Brew"], None), set("Brew"));
        assert_eq!(updated(&["First", "Second"], None), set("First"));
        assert_eq!(updated(&["Brew"], Some(("octocat", "hub"))), set("Brew"), "a person typed it");
        assert_eq!(updated(&["Brew"], Some(("이름", "set"))), set("이름"), "a set name stays");
        assert_eq!(updated(&["가".repeat(100).as_str()], None), set(&"가".repeat(NAME_MAX_CHARS)));
    }
}
