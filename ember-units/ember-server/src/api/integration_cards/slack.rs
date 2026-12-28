//! Slack approvals and their activity, through Socket Mode (SPEC `FR-S14d`).
//!
//! For every provisioned Slack connection with `approvals`, the server dials Slack's Socket Mode
//! WebSocket and acknowledges each envelope. An approval raised in a session is posted with two
//! buttons to each registered Slack integration's approval channel; a press by an approver answers
//! it once, anyone else gets an ephemeral refusal. When the approval ends, wherever it was
//! answered, the message is edited to show the result without buttons. Deliveries and approvals
//! are recorded per provisioned connection, and the Slack card counts the last 7 days.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Days, Utc};
use chrono_tz::Tz;
use futures::{SinkExt, StreamExt};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::providers::{self, ProviderToken, ProvisionedConnection, SlackActivity, SlackApprovals};
use super::{Provider, Provisioning};
use crate::events::{AgentEvent, ApprovalDecision, NO_ALLOW_ONCE};
use crate::session::Sessions;
use crate::store::{Store, StoredEvent};

pub(crate) const MIGRATION: &str = "
CREATE TABLE slack_deliveries (
    connection    TEXT NOT NULL,
    channel       TEXT NOT NULL,
    ts            TEXT NOT NULL,
    session       TEXT NOT NULL,
    approval      TEXT NOT NULL,
    text          TEXT NOT NULL,
    delivered_at  INTEGER NOT NULL,
    closed        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (connection, channel, ts)
);
CREATE INDEX slack_deliveries_approval ON slack_deliveries (session, approval);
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

const ALLOW_ONCE: &str = "ember_allow_once";
const DENY: &str = "ember_deny";
const ALLOWED: &str = "허용됨";
const DENIED: &str = "거부됨";
const WITHDRAWN: &str = "취소됨";
const REFUSAL: &str = "이 승인에 답할 권한이 없습니다. Ember 소유자에게 문의하세요.";
const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// The counts the Slack card shows for `connection`, from `since` (Unix milliseconds).
pub(in crate::api) fn activity(
    conn: &Connection,
    connection: &str,
    since: i64,
) -> rusqlite::Result<SlackActivity> {
    let count = |sql: &str| {
        conn.query_row(sql, params![connection, since], |row| row.get::<_, i64>(0))
    };
    Ok(SlackActivity {
        notifications_delivered: count(
            "SELECT COUNT(*) FROM slack_deliveries WHERE connection = ?1 AND delivered_at >= ?2",
        )?
        .unsigned_abs(),
        approvals_completed: count(
            "SELECT COUNT(*) FROM slack_approvals WHERE connection = ?1 AND completed_at >= ?2",
        )?
        .unsigned_abs(),
    })
}

/// The start of the card's window: local midnight six days before `now`'s day in `time_zone`,
/// so the window holds today and the six days before it.
pub(in crate::api) fn window_start(now: DateTime<Utc>, time_zone: Tz) -> i64 {
    now.with_timezone(&time_zone)
        .date_naive()
        .checked_sub_days(Days::new(6))
        .and_then(|day| providers::day_start(day, time_zone))
        .map_or_else(
            || (now - chrono::TimeDelta::days(7)).timestamp_millis(),
            |start| start.timestamp_millis(),
        )
}

/// What an approval's buttons show once it has ended.
fn result_of(decision: ApprovalDecision) -> &'static str {
    match decision {
        ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => ALLOWED,
        ApprovalDecision::Deny => DENIED,
    }
}

/// The message of a waiting approval. An agent that cannot be allowed once gets no allow button,
/// and the message says why: allowing for good is chosen in Ember.
fn approval_blocks(text: &str, no_allow_once: bool) -> Value {
    let button = |action: &str, label: &str, style: &str| {
        json!({
            "type": "button",
            "action_id": action,
            "style": style,
            "text": {"type": "plain_text", "text": label},
        })
    };
    if no_allow_once {
        return json!([
            {"type": "section", "text": {"type": "plain_text", "text": text}},
            {"type": "context", "elements": [{"type": "plain_text", "text": NO_ALLOW_ONCE}]},
            {"type": "actions", "elements": [button(DENY, "거부", "danger")]},
        ]);
    }
    json!([
        {"type": "section", "text": {"type": "plain_text", "text": text}},
        {"type": "actions", "elements": [
            button(ALLOW_ONCE, "한 번 허용", "primary"),
            button(DENY, "거부", "danger"),
        ]},
    ])
}

fn closed_blocks(text: &str, result: &str) -> Value {
    json!([
        {"type": "section", "text": {"type": "plain_text", "text": text}},
        {"type": "context", "elements": [{"type": "plain_text", "text": result}]},
    ])
}

struct Bridge {
    store: Arc<Store>,
    provisioning: Arc<Provisioning>,
    sessions: Arc<Sessions>,
}

/// One open approval message: its connection, channel, `ts`, approval and text.
struct OpenMessage {
    connection: String,
    channel: String,
    ts: String,
    approval: String,
    text: String,
}

enum SocketEnd {
    /// Open a new socket at once (`refresh_requested`, or a socket that had said `hello`).
    Reconnect,
    /// Wait before the next attempt.
    Failed,
    /// Socket Mode is switched off for the app (`link_disabled`): stop until the server restarts.
    Disabled,
}

/// Start the Slack bridge: one Socket Mode connection per provisioned Slack connection with
/// `approvals`, and the worker that posts and closes approval messages as sessions record them.
pub fn start(store: Arc<Store>, provisioning: Arc<Provisioning>, sessions: Arc<Sessions>) {
    let bridge = Arc::new(Bridge {
        store,
        provisioning,
        sessions: sessions.clone(),
    });
    let (tx, rx) = mpsc::unbounded_channel::<(String, AgentEvent)>();
    sessions.add_event_hook(Arc::new(move |stored: &StoredEvent| {
        if matches!(
            stored.event,
            AgentEvent::ApprovalRequested { .. }
                | AgentEvent::ApprovalResolved { .. }
                | AgentEvent::PromptWithdrawn { .. }
                | AgentEvent::TurnEnded { .. }
        ) {
            let _ = tx.send((stored.session_id.clone(), stored.event.clone()));
        }
    }));
    tokio::spawn(bridge.clone().notices(rx));
    for (alias, connection) in &bridge.provisioning.connections {
        if let ProvisionedConnection::Slack {
            approvals: Some(_), ..
        } = connection
        {
            tokio::spawn(bridge.clone().socket(alias.clone()));
        }
    }
}

impl Bridge {
    /// The bot token and approval settings of Slack connection `alias`.
    fn slack(&self, alias: &str) -> Option<(&ProviderToken, &SlackApprovals)> {
        match self.provisioning.connections.get(alias) {
            Some(ProvisionedConnection::Slack {
                token,
                approvals: Some(approvals),
                ..
            }) => Some((token, approvals)),
            _ => None,
        }
    }

    /// Call Slack Web API `method`; `None` when it failed or Slack did not answer `ok`.
    async fn web(&self, token: &str, method: &str, body: Value) -> Option<Value> {
        let url = self.provisioning.slack_api.join(method).ok()?;
        let request = self
            .provisioning
            .http
            .post(url)
            .bearer_auth(token)
            .json(&body);
        let answer: Value = match providers::read_json(request).await {
            Ok(answer) => answer,
            Err(state) => {
                tracing::warn!(method, ?state, "Slack Web API call failed");
                return None;
            }
        };
        if answer["ok"] == true {
            Some(answer)
        } else {
            tracing::warn!(method, error = %answer["error"], "Slack refused the call");
            None
        }
    }

    async fn notices(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<(String, AgentEvent)>) {
        while let Some((session, event)) = rx.recv().await {
            match event {
                AgentEvent::ApprovalRequested {
                    approval_id, tool, no_allow_once, ..
                } => self.post(&session, &approval_id, &tool, no_allow_once).await,
                AgentEvent::ApprovalResolved {
                    approval_id,
                    decision,
                    ..
                } => self.close(&session, Some(&approval_id), result_of(decision)).await,
                AgentEvent::PromptWithdrawn { prompt_id } => {
                    self.close(&session, Some(&prompt_id), WITHDRAWN).await
                }
                AgentEvent::TurnEnded { .. } => self.close(&session, None, WITHDRAWN).await,
                _ => {}
            }
        }
    }

    /// The aliases of the registered Slack integrations.
    fn registered(&self) -> rusqlite::Result<Vec<String>> {
        Ok(super::list(&self.store.conn())?
            .into_iter()
            .filter(|entry| entry.provider == Provider::Slack)
            .map(|entry| entry.connection)
            .collect())
    }

    async fn post(&self, session: &str, approval: &str, tool: &str, no_allow_once: bool) {
        // Approve-everything may have answered it already.
        if !self.sessions.approval_pending(session, approval).unwrap_or(false) {
            return;
        }
        let Ok(Some(record)) = self.store.session(session) else {
            return;
        };
        let text = format!("{} · {}: {tool} 승인 요청", record.project, record.title);
        let aliases = match self.registered() {
            Ok(aliases) => aliases,
            Err(err) => {
                tracing::error!(%err, "Slack integrations could not be read");
                return;
            }
        };
        for alias in aliases {
            let Some((token, approvals)) = self.slack(&alias) else {
                continue;
            };
            let body = json!({
                "channel": approvals.channel,
                "text": text,
                "blocks": approval_blocks(&text, no_allow_once),
                "unfurl_links": false,
            });
            let Some(posted) = self.web(token.as_str(), "chat.postMessage", body).await else {
                continue;
            };
            let (Some(channel), Some(ts)) = (posted["channel"].as_str(), posted["ts"].as_str())
            else {
                continue;
            };
            let recorded = self.store.conn().execute(
                "INSERT INTO slack_deliveries (connection, channel, ts, session, approval, text, delivered_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
                params![alias, channel, ts, session, approval, text, Utc::now().timestamp_millis()],
            );
            if let Err(err) = recorded {
                tracing::error!(%err, "A delivered Slack approval could not be recorded");
            }
        }
    }

    /// The open approval messages of `session`, of `approval` or of all its approvals.
    fn open_messages(&self, session: &str, approval: Option<&str>) -> rusqlite::Result<Vec<OpenMessage>> {
        let conn = self.store.conn();
        let mut query = conn.prepare(
            "SELECT connection, channel, ts, approval, text FROM slack_deliveries
             WHERE session = ?1 AND closed = 0 AND (?2 IS NULL OR approval = ?2)",
        )?;
        let rows = query.query_map(params![session, approval], |row| {
            Ok(OpenMessage {
                connection: row.get(0)?,
                channel: row.get(1)?,
                ts: row.get(2)?,
                approval: row.get(3)?,
                text: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// Mark one message closed; false when it already was.
    fn mark_closed(&self, message: &OpenMessage) -> rusqlite::Result<bool> {
        self.store
            .conn()
            .execute(
                "UPDATE slack_deliveries SET closed = 1
                 WHERE connection = ?1 AND channel = ?2 AND ts = ?3 AND closed = 0",
                params![message.connection, message.channel, message.ts],
            )
            .map(|rows| rows == 1)
    }

    /// Edit the open messages of an ended approval (all of `session`'s that are no longer pending
    /// when `approval` is `None`, at the end of a turn) to show `result` without buttons.
    async fn close(&self, session: &str, approval: Option<&str>, result: &str) {
        let messages = match self.open_messages(session, approval) {
            Ok(messages) => messages,
            Err(err) => {
                tracing::error!(%err, "Open Slack approvals could not be read");
                return;
            }
        };
        for message in messages {
            if approval.is_none()
                && self
                    .sessions
                    .approval_pending(session, &message.approval)
                    .unwrap_or(true)
            {
                continue;
            }
            match self.mark_closed(&message) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(err) => {
                    tracing::error!(%err, "A Slack approval could not be closed");
                    continue;
                }
            }
            let Some((token, _)) = self.slack(&message.connection) else {
                continue;
            };
            let text = format!("{}: {result}", message.text);
            let body = json!({
                "channel": message.channel,
                "ts": message.ts,
                "text": text,
                "blocks": closed_blocks(&message.text, result),
            });
            self.web(token.as_str(), "chat.update", body).await;
        }
    }

    async fn socket(self: Arc<Self>, alias: String) {
        let mut retry = FIRST_RETRY;
        loop {
            match self.socket_once(&alias, &mut retry).await {
                SocketEnd::Reconnect => {}
                SocketEnd::Failed => {
                    tokio::time::sleep(retry).await;
                    retry = (retry * 2).min(MAX_RETRY);
                }
                SocketEnd::Disabled => {
                    tracing::warn!(connection = %alias, "Slack Socket Mode is disabled for this app");
                    return;
                }
            }
        }
    }

    /// One Socket Mode connection: open a URL, acknowledge every envelope, and say how it ended.
    async fn socket_once(&self, alias: &str, retry: &mut Duration) -> SocketEnd {
        let Some((_, approvals)) = self.slack(alias) else {
            return SocketEnd::Disabled;
        };
        let Some(opened) = self
            .web(approvals.app_token.as_str(), "apps.connections.open", json!({}))
            .await
        else {
            return SocketEnd::Failed;
        };
        let Some(url) = opened["url"].as_str() else {
            return SocketEnd::Failed;
        };
        let mut socket = match tokio_tungstenite::connect_async(url).await {
            Ok((socket, _)) => socket,
            Err(err) => {
                tracing::warn!(connection = %alias, %err, "Slack Socket Mode connect failed");
                return SocketEnd::Failed;
            }
        };
        let mut greeted = false;
        while let Some(frame) = socket.next().await {
            let text = match frame {
                Ok(Message::Text(text)) => text,
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            let Ok(envelope) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            // Acknowledge first: Slack retries an envelope that is not acknowledged quickly.
            if let Some(id) = envelope["envelope_id"].as_str() {
                let ack = json!({ "envelope_id": id }).to_string();
                if socket.send(Message::text(ack)).await.is_err() {
                    break;
                }
            }
            match envelope["type"].as_str() {
                Some("hello") => {
                    greeted = true;
                    *retry = FIRST_RETRY;
                }
                Some("disconnect") => match envelope["reason"].as_str() {
                    Some("link_disabled") => return SocketEnd::Disabled,
                    // Slack closes the socket about 10 seconds later; read until then.
                    Some("warning") => {}
                    _ => return SocketEnd::Reconnect,
                },
                Some("interactive") => self.interaction(alias, &envelope["payload"]).await,
                _ => {}
            }
        }
        if greeted {
            SocketEnd::Reconnect
        } else {
            SocketEnd::Failed
        }
    }

    /// The open approval message `channel`/`ts` this connection delivered: `(session, approval)`.
    fn delivered(&self, alias: &str, channel: &str, ts: &str) -> rusqlite::Result<Option<(String, String)>> {
        self.store
            .conn()
            .query_row(
                "SELECT session, approval FROM slack_deliveries
                 WHERE connection = ?1 AND channel = ?2 AND ts = ?3 AND closed = 0",
                params![alias, channel, ts],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
    }

    /// Claim the approval for this connection; false when it was claimed before.
    fn claim(&self, alias: &str, session: &str, approval: &str, decision: ApprovalDecision, user: &str) -> rusqlite::Result<bool> {
        let decision = match decision {
            ApprovalDecision::Deny => "deny",
            _ => "allow_once",
        };
        self.store
            .conn()
            .execute(
                "INSERT INTO slack_approvals (connection, session, approval, decision, slack_user, completed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
                params![alias, session, approval, decision, user, Utc::now().timestamp_millis()],
            )
            .map(|rows| rows == 1)
    }

    fn release(&self, alias: &str, session: &str, approval: &str) -> rusqlite::Result<usize> {
        self.store.conn().execute(
            "DELETE FROM slack_approvals WHERE connection = ?1 AND session = ?2 AND approval = ?3",
            params![alias, session, approval],
        )
    }

    /// A `block_actions` press on connection `alias`.
    async fn interaction(&self, alias: &str, payload: &Value) {
        if payload["type"] != "block_actions" {
            return;
        }
        let (Some(user), Some(channel), Some(ts), Some(action)) = (
            payload["user"]["id"].as_str(),
            payload["container"]["channel_id"].as_str(),
            payload["container"]["message_ts"].as_str(),
            payload["actions"][0]["action_id"].as_str(),
        ) else {
            return;
        };
        let decision = match action {
            ALLOW_ONCE => ApprovalDecision::AllowOnce,
            DENY => ApprovalDecision::Deny,
            _ => return,
        };
        let Some((token, approvals)) = self.slack(alias) else {
            return;
        };
        let (session, approval) = match self.delivered(alias, channel, ts) {
            Ok(Some(found)) => found,
            Ok(None) => return,
            Err(err) => {
                tracing::error!(%err, "Slack approval messages could not be read");
                return;
            }
        };
        if !approvals.approvers.iter().any(|approver| approver == user) {
            let body = json!({"channel": channel, "user": user, "text": REFUSAL});
            self.web(token.as_str(), "chat.postEphemeral", body).await;
            return;
        }
        match self.claim(alias, &session, &approval, decision, user) {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                tracing::error!(%err, "A Slack approval could not be claimed");
                return;
            }
        }
        let answered = match self.sessions.approval_pending(&session, &approval) {
            Ok(true) => self.sessions.answer(&session, &approval, decision).await.is_ok(),
            Ok(false) => false,
            Err(err) => {
                tracing::warn!(%session, "Slack approval check failed: {err:#}");
                false
            }
        };
        if !answered {
            if let Err(err) = self.release(alias, &session, &approval) {
                tracing::error!(%err, "A failed Slack approval claim could not be removed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn fr_s14d_activity_counts_only_its_connection_and_window() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATION).unwrap();
        for (connection, ts, at) in [("a", "1", 100), ("a", "2", 5), ("b", "3", 100)] {
            conn.execute(
                "INSERT INTO slack_deliveries (connection, channel, ts, session, approval, text, delivered_at)
                 VALUES (?1, 'C1', ?2, 's', ?2, 't', ?3)",
                params![connection, ts, at],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO slack_approvals VALUES ('a', 's', '1', 'deny', 'U1', 100)",
            [],
        )
        .unwrap();
        assert_eq!(
            activity(&conn, "a", 50).unwrap(),
            SlackActivity { notifications_delivered: 1, approvals_completed: 1 }
        );
        assert_eq!(activity(&conn, "a", 0).unwrap().notifications_delivered, 2);
        assert_eq!(activity(&conn, "c", 0).unwrap(), SlackActivity::default());
    }

    #[test]
    fn fr_s14d_the_window_starts_at_local_midnight_six_days_back() {
        // 2026-12-04 01:00 in Seoul is 2026-12-03 16:00 UTC.
        let now = Utc.with_ymd_and_hms(2026, 12, 3, 16, 0, 0).unwrap();
        let seoul: Tz = "Asia/Seoul".parse().unwrap();
        let start = Utc.with_ymd_and_hms(2026, 11, 27, 15, 0, 0).unwrap();
        assert_eq!(window_start(now, seoul), start.timestamp_millis());
        let utc: Tz = "UTC".parse().unwrap();
        let start = Utc.with_ymd_and_hms(2026, 11, 27, 0, 0, 0).unwrap();
        assert_eq!(window_start(now, utc), start.timestamp_millis());
    }

    #[test]
    fn fr_s14d_results_name_the_decision() {
        assert_eq!(result_of(ApprovalDecision::AllowOnce), ALLOWED);
        assert_eq!(result_of(ApprovalDecision::AllowAlways), ALLOWED);
        assert_eq!(result_of(ApprovalDecision::Deny), DENIED);
        assert!(!closed_blocks("t", DENIED).to_string().contains(ALLOW_ONCE));
        assert!(approval_blocks("t", false).to_string().contains(DENY));
        // FR-A5: nothing in Slack allows for good, so an agent that offers only that is denied
        // here or answered in Ember, and the message says why.
        let blocks = approval_blocks("t", true).to_string();
        assert!(!blocks.contains(ALLOW_ONCE) && blocks.contains(DENY) && blocks.contains(NO_ALLOW_ONCE));
    }
}
