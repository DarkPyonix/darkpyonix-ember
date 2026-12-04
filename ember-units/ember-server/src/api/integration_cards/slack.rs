//! Slack delivery and approval activity of a registered Slack integration (SPEC `FR-S14c`).
//!
//! The owner sends a notification through the connection's token; only a post Slack accepted is
//! recorded. A message may offer a pending approval with two buttons, and Slack's signed
//! interactivity callback answers it once. Both records are keyed by the provisioned connection,
//! and the Slack card counts them.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::providers::{self, ProvisionedConnection, SlackActivity, State as ConnectionState};
use super::{Provider, Provisioning};
use crate::events::ApprovalDecision;
use crate::session::Sessions;
use crate::store::Store;

pub(crate) const MIGRATION: &str = "
CREATE TABLE slack_deliveries (
    connection    TEXT NOT NULL,
    channel       TEXT NOT NULL,
    ts            TEXT NOT NULL,
    session       TEXT,
    approval      TEXT,
    delivered_at  INTEGER NOT NULL,
    PRIMARY KEY (connection, channel, ts)
);
CREATE TABLE slack_approvals (
    connection    TEXT NOT NULL,
    session       TEXT NOT NULL,
    approval      TEXT NOT NULL,
    decision      TEXT NOT NULL,
    slack_user    TEXT NOT NULL,
    completed_at  INTEGER NOT NULL,
    PRIMARY KEY (connection, session, approval)
);
";

/// The longest notification text, in characters.
const MAX_TEXT_CHARS: usize = 3000;
/// How old a callback's timestamp may be, in seconds, as Slack's request signing guide advises.
const MAX_CALLBACK_AGE_SECS: i64 = 300;
const ALLOW_ONCE: &str = "ember_allow_once";
const DENY: &str = "ember_deny";

#[derive(Clone)]
struct Slack {
    store: Arc<Store>,
    provisioning: Arc<Provisioning>,
    sessions: Arc<Sessions>,
}

pub fn router(store: Arc<Store>, provisioning: Arc<Provisioning>, sessions: Arc<Sessions>) -> Router {
    Router::new()
        .route("/api/tools/integrations/{id}/slack/messages", post(send_message))
        .route("/api/tools/integrations/{id}/slack/interactions", post(interaction))
        .with_state(Slack {
            store,
            provisioning,
            sessions,
        })
}

/// True for exactly `POST /api/tools/integrations/<id>/slack/interactions` with a non-empty `<id>`:
/// Slack cannot present the server token, so the handler checks Slack's signature instead.
pub fn interactions_path(path: &str) -> bool {
    path.strip_prefix("/api/tools/integrations/")
        .and_then(|rest| rest.strip_suffix("/slack/interactions"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// The counts the Slack card shows for `connection`.
pub(in crate::api) fn activity(conn: &Connection, connection: &str) -> rusqlite::Result<SlackActivity> {
    let count = |sql: &str| conn.query_row(sql, [connection], |row| row.get::<_, i64>(0));
    Ok(SlackActivity {
        notifications_delivered: count("SELECT COUNT(*) FROM slack_deliveries WHERE connection = ?1")?
            .unsigned_abs(),
        approvals_completed: count("SELECT COUNT(*) FROM slack_approvals WHERE connection = ?1")?
            .unsigned_abs(),
    })
}

/// Slack's request signature, `v0=<hex HMAC-SHA256 of "v0:{timestamp}:{body}">`.
pub fn signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let mac = hmac_sha256(secret.as_bytes(), &[b"v0:", timestamp.as_bytes(), b":", body]);
    let mut out = String::with_capacity(3 + 64);
    out.push_str("v0=");
    for byte in mac {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hmac_sha256(key: &[u8], message: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in message {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

/// The decoded value of `key` in an `application/x-www-form-urlencoded` body.
fn form_value(body: &[u8], key: &str) -> Option<String> {
    body.split(|b| *b == b'&').find_map(|pair| {
        let mut parts = pair.splitn(2, |b| *b == b'=');
        let name = decode(parts.next()?)?;
        (name == key).then(|| decode(parts.next().unwrap_or_default())).flatten()
    })
}

fn decode(text: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.iter();
    while let Some(&b) = bytes.next() {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let hi = (*bytes.next()? as char).to_digit(16)?;
                let lo = (*bytes.next()? as char).to_digit(16)?;
                out.push((hi * 16 + lo) as u8);
            }
            _ => out.push(b),
        }
    }
    String::from_utf8(out).ok()
}

fn refuse(status: StatusCode, code: &'static str, msg: &'static str) -> Response {
    (status, Json(json!({ "code": code, "error": msg }))).into_response()
}

fn storage_error(err: impl std::fmt::Display) -> Response {
    tracing::error!(%err, "Slack activity storage failed");
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "Could not read or record Slack activity",
    )
}

/// The provisioned Slack connection behind catalogue entry `id`, with its alias; `None` when `id`
/// is not a registered Slack integration with a provisioned Slack connection.
fn connection<'a>(
    slack: &'a Slack,
    id: &str,
) -> rusqlite::Result<Option<(String, &'a ProvisionedConnection)>> {
    let Some(entry) = super::get(&slack.store.conn(), id)? else {
        return Ok(None);
    };
    Ok(slack
        .provisioning
        .connections
        .get(&entry.connection)
        .filter(|c| entry.provider == Provider::Slack && c.provider() == Provider::Slack)
        .map(|c| (entry.connection.clone(), c)))
}

fn not_found() -> Response {
    refuse(StatusCode::NOT_FOUND, "not_found", "Slack integration not found")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMessage {
    channel: String,
    text: String,
    approval: Option<ApprovalRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalRef {
    session: String,
    approval_id: String,
}

#[derive(Deserialize)]
struct PostMessage {
    ok: bool,
    channel: Option<String>,
    ts: Option<String>,
    error: Option<String>,
}

fn approval_blocks(text: &str) -> serde_json::Value {
    let button = |action: &str, label: &str, style: &str| {
        json!({
            "type": "button",
            "action_id": action,
            "style": style,
            "text": {"type": "plain_text", "text": label},
        })
    };
    json!([
        {"type": "section", "text": {"type": "plain_text", "text": text}},
        {"type": "actions", "elements": [
            button(ALLOW_ONCE, "한 번 허용", "primary"),
            button(DENY, "거부", "danger"),
        ]},
    ])
}

async fn send_message(
    State(slack): State<Slack>,
    Path(id): Path<String>,
    Json(message): Json<NewMessage>,
) -> Response {
    let (alias, provisioned) = match connection(&slack, &id) {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(err) => return storage_error(err),
    };
    let ProvisionedConnection::Slack { token, channels, .. } = provisioned else {
        return not_found();
    };
    let text_chars = message.text.chars().count();
    if !channels.contains(&message.channel) || !(1..=MAX_TEXT_CHARS).contains(&text_chars) {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Unknown channel or invalid text",
        );
    }
    if let Some(approval) = &message.approval {
        let pending = match slack.sessions.approval_pending(&approval.session, &approval.approval_id) {
            Ok(pending) => pending,
            Err(err) => return storage_error(err),
        };
        let offered = match slack
            .store
            .conn()
            .query_row(
                "SELECT 1 FROM slack_deliveries WHERE connection = ?1 AND session = ?2 AND approval = ?3",
                params![alias, approval.session, approval.approval_id],
                |_| Ok(()),
            )
            .optional()
        {
            Ok(row) => row.is_some(),
            Err(err) => return storage_error(err),
        };
        if !pending || offered {
            return refuse(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "The approval is not pending or was already sent",
            );
        }
    }

    let mut body = json!({"channel": message.channel, "text": message.text, "unfurl_links": false});
    if message.approval.is_some() {
        body["blocks"] = approval_blocks(&message.text);
    }
    let url = match slack.provisioning.slack_api.join("chat.postMessage") {
        Ok(url) => url,
        Err(err) => return storage_error(err),
    };
    let request = slack
        .provisioning
        .http
        .post(url)
        .bearer_auth(token.as_str())
        .json(&body);
    let posted = match providers::read_json::<PostMessage>(request).await {
        Ok(posted) => posted,
        Err(state) => return delivery_failed(state),
    };
    let (true, Some(channel), Some(ts)) = (posted.ok, posted.channel, posted.ts) else {
        let state = posted
            .error
            .as_deref()
            .map_or(ConnectionState::Unavailable, providers::slack_error_state);
        return delivery_failed(state);
    };
    let (session, approval) = match message.approval {
        Some(a) => (Some(a.session), Some(a.approval_id)),
        None => (None, None),
    };
    let recorded = slack.store.conn().execute(
        "INSERT INTO slack_deliveries (connection, channel, ts, session, approval, delivered_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
        params![alias, channel, ts, session, approval, chrono::Utc::now().timestamp_millis()],
    );
    if let Err(err) = recorded {
        return storage_error(err);
    }
    (StatusCode::CREATED, Json(json!({"channel": channel, "ts": ts}))).into_response()
}

fn delivery_failed(state: ConnectionState) -> Response {
    let code = match state {
        ConnectionState::ReauthRequired => "reauth_required",
        _ => "delivery_failed",
    };
    refuse(StatusCode::BAD_GATEWAY, code, "Slack did not accept the message")
}

#[derive(Deserialize)]
struct Interaction {
    #[serde(rename = "type")]
    kind: String,
    user: SlackUser,
    container: Container,
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Deserialize)]
struct SlackUser {
    id: String,
}

#[derive(Deserialize)]
struct Container {
    channel_id: Option<String>,
    message_ts: Option<String>,
}

#[derive(Deserialize)]
struct Action {
    action_id: String,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

async fn interaction(
    State(slack): State<Slack>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (alias, provisioned) = match connection(&slack, &id) {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(err) => return storage_error(err),
    };
    let ProvisionedConnection::Slack {
        signing_secret: Some(secret),
        ..
    } = provisioned
    else {
        return not_found();
    };
    let unsigned = || refuse(StatusCode::UNAUTHORIZED, "unauthorized", "Invalid Slack signature");
    let (Some(timestamp), Some(presented)) = (
        header(&headers, "x-slack-request-timestamp"),
        header(&headers, "x-slack-signature"),
    ) else {
        return unsigned();
    };
    let fresh = timestamp
        .parse::<i64>()
        .is_ok_and(|at| (chrono::Utc::now().timestamp() - at).abs() <= MAX_CALLBACK_AGE_SECS);
    if !fresh || !crate::auth::token_eq(&signature(secret.as_str(), timestamp, &body), presented) {
        return unsigned();
    }

    let bad = || refuse(StatusCode::BAD_REQUEST, "bad_request", "Unsupported Slack interaction");
    let Some(payload) = form_value(&body, "payload") else {
        return bad();
    };
    let Ok(interaction) = serde_json::from_str::<Interaction>(&payload) else {
        return bad();
    };
    let decision = match interaction.actions.first().map(|a| a.action_id.as_str()) {
        Some(ALLOW_ONCE) => ApprovalDecision::AllowOnce,
        Some(DENY) => ApprovalDecision::Deny,
        _ => return bad(),
    };
    let (Some(channel), Some(ts)) = (interaction.container.channel_id, interaction.container.message_ts)
    else {
        return bad();
    };
    if interaction.kind != "block_actions" {
        return bad();
    }

    // Only a message this connection delivered carries an approval it may answer.
    let delivered = slack
        .store
        .conn()
        .query_row(
            "SELECT session, approval FROM slack_deliveries
             WHERE connection = ?1 AND channel = ?2 AND ts = ?3
               AND session IS NOT NULL AND approval IS NOT NULL",
            params![alias, channel, ts],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional();
    let (session, approval) = match delivered {
        Ok(Some(row)) => row,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "not_found", "No approval on this message"),
        Err(err) => return storage_error(err),
    };

    // The claim makes Slack's retries and second presses answer nothing more.
    let decision_name = match decision {
        ApprovalDecision::Deny => "deny",
        _ => "allow_once",
    };
    let claimed = slack.store.conn().execute(
        "INSERT INTO slack_approvals (connection, session, approval, decision, slack_user, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
        params![
            alias,
            session,
            approval,
            decision_name,
            interaction.user.id,
            chrono::Utc::now().timestamp_millis()
        ],
    );
    match claimed {
        Ok(0) => return StatusCode::OK.into_response(),
        Ok(_) => {}
        Err(err) => return storage_error(err),
    }
    let answered = match slack.sessions.approval_pending(&session, &approval) {
        Ok(true) => slack.sessions.answer(&session, &approval, decision).await.is_ok(),
        Ok(false) => false,
        Err(err) => {
            tracing::warn!(%session, "Slack approval check failed: {err:#}");
            false
        }
    };
    if answered {
        return StatusCode::OK.into_response();
    }
    if let Err(err) = slack.store.conn().execute(
        "DELETE FROM slack_approvals WHERE connection = ?1 AND session = ?2 AND approval = ?3",
        params![alias, session, approval],
    ) {
        return storage_error(err);
    }
    refuse(
        StatusCode::CONFLICT,
        "not_pending",
        "The approval is no longer waiting",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// RFC 4231, test cases 2 and 6 (a key longer than the block is hashed first).
    #[test]
    fn fr_s14c_hmac_matches_rfc_4231() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", &[b"what do ya want ", b"for nothing?"])),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn fr_s14c_signature_is_v0_hex() {
        let sig = signature("secret", "1", b"payload=x");
        assert!(sig.starts_with("v0="));
        assert_eq!(sig.len(), 67);
        assert_ne!(sig, signature("secret", "2", b"payload=x"));
    }

    #[test]
    fn fr_s14c_form_values_are_decoded() {
        let body = b"token=t&payload=%7B%22a%22%3A+1%7D&x=%ZZ";
        assert_eq!(form_value(body, "payload").as_deref(), Some("{\"a\": 1}"));
        assert_eq!(form_value(body, "missing"), None);
        assert_eq!(form_value(body, "x"), None);
    }

    #[test]
    fn fr_s14c_only_the_interactions_path_matches() {
        assert!(interactions_path("/api/tools/integrations/slack-a/slack/interactions"));
        for path in [
            "/api/tools/integrations//slack/interactions",
            "/api/tools/integrations/a/b/slack/interactions",
            "/api/tools/integrations/slack-a/slack/messages",
            "/api/tools/integrations/slack-a/slack/interactions/x",
        ] {
            assert!(!interactions_path(path), "{path}");
        }
    }

    #[test]
    fn fr_s14c_activity_counts_only_its_connection() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATION).unwrap();
        for (connection, ts) in [("a", "1"), ("a", "2"), ("b", "3")] {
            conn.execute(
                "INSERT INTO slack_deliveries (connection, channel, ts, delivered_at) VALUES (?1, 'C1', ?2, 0)",
                params![connection, ts],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO slack_approvals VALUES ('a', 's', 'p', 'deny', 'U1', 0)",
            [],
        )
        .unwrap();
        assert_eq!(
            activity(&conn, "a").unwrap(),
            SlackActivity { notifications_delivered: 2, approvals_completed: 1 }
        );
        assert_eq!(activity(&conn, "c").unwrap(), SlackActivity::default());
    }
}
