//! One Discord Gateway connection per bridged integration (SPEC FR-L38a), written against
//! Discord's Gateway documentation (API v10, JSON encoding):
//!
//! - The URL comes from Get Gateway Bot (`GET /gateway/bot`, field `url`), with `?v=10&encoding=json`.
//! - Hello (op 10) gives `heartbeat_interval` in milliseconds. The first Heartbeat (op 1, `d` the
//!   last sequence or null) waits `heartbeat_interval * jitter` (jitter in 0..1), the next ones the
//!   full interval. Discord's op 1 asks for a heartbeat at once. A heartbeat without a Heartbeat
//!   ACK (op 11) before the next one means a zombied connection: it is closed with a code other
//!   than 1000/1001 (so the session stays resumable) and resumed.
//! - A new session sends Identify (op 2: `token`, `intents`, `properties {os, browser, device}`).
//!   `READY` (op 0) carries `session_id`, `resume_gateway_url` and the bot `user`.
//! - Every Dispatch (op 0) `s` is kept. A lost connection, Reconnect (op 7) or a resumable close
//!   connects to `resume_gateway_url` and sends Resume (op 6: `token`, `session_id`, `seq`);
//!   `RESUMED` follows the replayed events.
//! - Invalid Session (op 9) with `d: true` resumes; with `d: false` the session is dropped and,
//!   after a random 1 to 5 seconds, a fresh connection from Get Gateway Bot sends Identify.
//! - Close codes 4007 (invalid seq) and 4009 (session timed out) start a new session. 4004
//!   (authentication failed), 4010 (invalid shard), 4011 (sharding required), 4012 (invalid API
//!   version), 4013 (invalid intents) and 4014 (disallowed intents) are not reconnected: the
//!   integration's bridges record the failure and the connection stops until the server restarts
//!   or the owner sets the bridges again. Any other close or network error resumes, with a
//!   backoff from 1 to 60 seconds when connecting fails.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message as Frame;

use super::{body, discord_request, DiscordBridge};

/// GUILDS (1 << 0), GUILD_MESSAGES (1 << 9) and the privileged MESSAGE_CONTENT (1 << 15).
pub(super) const INTENTS: u64 = (1 << 0) | (1 << 9) | (1 << 15);
/// Close codes Discord documents as not to be reconnected.
const FATAL_CLOSE: [u16; 6] = [4004, 4010, 4011, 4012, 4013, 4014];
/// Close codes after which a new session is needed.
const NEW_SESSION_CLOSE: [u16; 2] = [4007, 4009];
/// The code Ember closes a zombied or reconnect-requested connection with: not 1000 or 1001, so
/// Discord keeps the session for a resume.
const RESUME_CLOSE: u16 = 4900;
const HELLO_DEADLINE: Duration = Duration::from_secs(20);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

struct Session {
    id: String,
    resume_url: String,
    /// The bridge's own Discord user, whose messages are never imported.
    bot: Option<String>,
}

enum End {
    /// Reconnect and resume when a session is kept, else identify.
    Reconnect,
    /// Drop the session; `wait` the documented 1 to 5 seconds first.
    NewSession { wait: bool },
    /// A close code Discord says not to reconnect after.
    Fatal(u16),
}

/// A random fraction in 0..1 from the OS random source (UUIDv4).
fn jitter() -> f64 {
    (uuid::Uuid::new_v4().as_u128() % 1_000_000) as f64 / 1_000_000.0
}

fn with_query(url: &str) -> String {
    format!("{}/?v=10&encoding=json", url.trim_end_matches('/'))
}

fn fatal_outcome(code: u16) -> &'static str {
    match code {
        4004 => "reauth_required",
        4013 | 4014 => "forbidden",
        _ => "unavailable",
    }
}

/// Keep the integration's gateway connected until a fatal close or until it has no Discord
/// connection any more.
pub(super) async fn run(bridge: Arc<DiscordBridge>, id: String) {
    let mut session: Option<Session> = None;
    let mut seq: Option<u64> = None;
    let mut backoff = Duration::from_secs(1);
    loop {
        let credentials = match bridge.credentials(&id) {
            Ok(Some(Some(credentials))) => credentials,
            Ok(_) => return,
            Err(err) => {
                tracing::warn!("discord gateway {id}: {err}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };
        let url = match &session {
            Some(session) => Ok(session.resume_url.clone()),
            None => gateway_url(&bridge, &credentials.auth).await,
        };
        let end = match url {
            Ok(url) => connection(&bridge, &id, credentials.token.as_str(), &with_query(&url), &mut session, &mut seq).await,
            Err(outcome) => {
                if outcome == "reauth_required" {
                    bridge.record_gateway(&id, outcome);
                    return;
                }
                Err(anyhow::anyhow!("Get Gateway Bot: {outcome}"))
            }
        };
        match end {
            Ok(End::Reconnect) => backoff = Duration::from_secs(1),
            Ok(End::NewSession { wait }) => {
                session = None;
                seq = None;
                if wait {
                    tokio::time::sleep(Duration::from_millis(1000 + (4000.0 * jitter()) as u64)).await;
                }
            }
            Ok(End::Fatal(code)) => {
                tracing::warn!("discord gateway {id}: closed with {code}, not reconnecting");
                bridge.record_gateway(&id, fatal_outcome(code));
                return;
            }
            Err(err) => {
                tracing::debug!("discord gateway {id}: {err:#}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// Get Gateway Bot's `url`; the error names the outcome.
async fn gateway_url(bridge: &DiscordBridge, auth: &reqwest::header::HeaderValue) -> Result<String, &'static str> {
    let url = format!("{}/gateway/bot", bridge.provisioning.discord_api);
    let response = discord_request(bridge.provisioning.http.get(url), auth).send().await.map_err(|_| "unavailable")?;
    if !response.status().is_success() {
        return Err(super::failure(response.status()));
    }
    let value: Value = body(response).await.and_then(|b| serde_json::from_slice(&b).ok()).ok_or("unavailable")?;
    value["url"].as_str().map(String::from).ok_or("unavailable")
}

async fn connection(
    bridge: &Arc<DiscordBridge>,
    id: &str,
    token: &str,
    url: &str,
    session: &mut Option<Session>,
    seq: &mut Option<u64>,
) -> anyhow::Result<End> {
    let (socket, _) = tokio_tungstenite::connect_async(url).await?;
    let (mut tx, mut rx) = socket.split();

    let hello = tokio::time::timeout(HELLO_DEADLINE, async {
        while let Some(frame) = rx.next().await {
            if let Frame::Text(text) = frame? {
                let value: Value = serde_json::from_str(text.as_str())?;
                if value["op"] == 10 {
                    return Ok::<_, anyhow::Error>(Some(value));
                }
            }
        }
        Ok(None)
    })
    .await??;
    let Some(hello) = hello else { return Ok(End::Reconnect) };
    let interval = Duration::from_millis(hello["d"]["heartbeat_interval"].as_u64().filter(|ms| *ms > 0).ok_or_else(|| anyhow::anyhow!("Hello without heartbeat_interval"))?);

    let start = match session {
        Some(s) => json!({ "op": 6, "d": { "token": token, "session_id": s.id, "seq": *seq } }),
        None => json!({ "op": 2, "d": {
            "token": token,
            "intents": INTENTS,
            "properties": { "os": std::env::consts::OS, "browser": "ember", "device": "ember" },
        } }),
    };
    tx.send(Frame::Text(start.to_string().into())).await?;

    let mut next_beat = Instant::now() + interval.mul_f64(jitter());
    let mut acked = true;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(next_beat) => {
                if !acked {
                    let _ = tx.send(Frame::Close(Some(CloseFrame { code: CloseCode::from(RESUME_CLOSE), reason: "heartbeat not acknowledged".into() }))).await;
                    return Ok(End::Reconnect);
                }
                tx.send(Frame::Text(json!({ "op": 1, "d": *seq }).to_string().into())).await?;
                acked = false;
                next_beat = Instant::now() + interval;
            }
            frame = rx.next() => {
                let Some(frame) = frame else { return Ok(End::Reconnect) };
                match frame? {
                    Frame::Text(text) => {
                        let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                        match value["op"].as_u64() {
                            Some(0) => {
                                if let Some(s) = value["s"].as_u64() {
                                    *seq = Some(s);
                                }
                                let data = &value["d"];
                                match value["t"].as_str() {
                                    Some("READY") => {
                                        let (Some(session_id), Some(resume_url)) = (data["session_id"].as_str(), data["resume_gateway_url"].as_str()) else {
                                            return Ok(End::NewSession { wait: false });
                                        };
                                        let bot = data["user"]["id"].as_str().map(String::from);
                                        *session = Some(Session { id: session_id.to_owned(), resume_url: resume_url.to_owned(), bot: bot.clone() });
                                        if let Err(err) = bridge.catch_up(id, bot.as_deref()).await {
                                            tracing::warn!("discord catch-up {id}: {err:#}");
                                        }
                                        bridge.deliver_integration(id).await;
                                    }
                                    Some("RESUMED") => bridge.deliver_integration(id).await,
                                    Some("MESSAGE_CREATE") => {
                                        let bot = session.as_ref().and_then(|s| s.bot.clone());
                                        if let Err(err) = bridge.on_message(id, data, bot.as_deref()) {
                                            tracing::warn!("discord import {id}: {err:#}");
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Some(1) => {
                                tx.send(Frame::Text(json!({ "op": 1, "d": *seq }).to_string().into())).await?;
                            }
                            Some(7) => {
                                let _ = tx.send(Frame::Close(Some(CloseFrame { code: CloseCode::from(RESUME_CLOSE), reason: "reconnect requested".into() }))).await;
                                return Ok(End::Reconnect);
                            }
                            Some(9) => {
                                return Ok(if value["d"] == true { End::Reconnect } else { End::NewSession { wait: true } });
                            }
                            Some(11) => acked = true,
                            _ => {}
                        }
                    }
                    Frame::Close(close) => {
                        let code = close.map(|c| u16::from(c.code));
                        return Ok(match code {
                            Some(code) if FATAL_CLOSE.contains(&code) => End::Fatal(code),
                            Some(code) if NEW_SESSION_CLOSE.contains(&code) => End::NewSession { wait: false },
                            _ => End::Reconnect,
                        });
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l38a_intents_are_guilds_guild_messages_and_message_content() {
        assert_eq!(INTENTS, 1 + 512 + 32768);
        assert_eq!(with_query("wss://gateway.discord.gg"), "wss://gateway.discord.gg/?v=10&encoding=json");
        assert_eq!(with_query("ws://127.0.0.1:9/resume/"), "ws://127.0.0.1:9/resume/?v=10&encoding=json");
        assert_eq!(fatal_outcome(4004), "reauth_required");
        assert_eq!(fatal_outcome(4014), "forbidden");
        assert!((0.0..1.0).contains(&jitter()));
    }
}
