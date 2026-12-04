//! The weekly usage summary sent through a Gmail connection (SPEC FR-S14g).
//!
//! The schedule belongs to the operator's provisioning file. Each attempt is recorded with the
//! integration's Tools ID, its slot and its outcome; the record never holds the recipient, the
//! subject or the body, so the Tools card can show the history without the message.

use std::fmt::Write as _;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use chrono::{DateTime, Datelike, Days, NaiveDate, TimeDelta, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use reqwest::{Client, StatusCode};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{Provider, ProvisionedConnection, State, READ_DEADLINE};
use crate::api::integration_cards::{self as cards, Provisioning, RegisteredIntegration};
use crate::store::Store;
use crate::usage::{UsageSummary, COST_NOTE};

pub(crate) const MIGRATION: &str = "
CREATE TABLE gmail_summary_deliveries (
    id             INTEGER PRIMARY KEY,
    integration_id TEXT NOT NULL,
    slot_at        INTEGER NOT NULL,
    attempted_at   INTEGER NOT NULL,
    outcome        TEXT NOT NULL CHECK (outcome IN ('sent', 'failed')),
    code           TEXT CHECK (code IN ('reauth_required', 'unavailable'))
);
CREATE INDEX gmail_summary_deliveries_by_slot
    ON gmail_summary_deliveries (integration_id, slot_at);
";

const SEND_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/send";
const DAY_MS: i64 = 86_400_000;
/// A failed slot waits this long before the next attempt, so a provider outage is not hammered.
const RETRY_AFTER_MS: i64 = 15 * 60_000;
/// A slot that failed this many times waits for the next week.
const MAX_ATTEMPTS: i64 = 4;
/// A slot older than this is skipped, so a server that was down does not send old weeks.
const STALE_AFTER_MS: i64 = DAY_MS;
const TICK: Duration = Duration::from_secs(60);
/// Bytes of UTF-8 text per encoded word, which keeps each header line under 78 characters.
const SUBJECT_CHUNK: usize = 39;

/// When and to whom the weekly summary goes.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct WeeklySummary {
    to: Recipient,
    #[serde(deserialize_with = "parse_weekday")]
    weekday: Weekday,
    #[serde(deserialize_with = "parse_hour")]
    hour: u32,
    #[serde(deserialize_with = "parse_time_zone")]
    time_zone: Tz,
}

/// One plain address. Header syntax characters are refused so the address cannot add headers.
#[derive(Clone, Deserialize)]
#[serde(try_from = "String")]
struct Recipient(String);

impl TryFrom<String> for Recipient {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let valid = value.len() <= 254
            && value.bytes().all(|b| b.is_ascii_graphic() && !b"<>()[]\\,;:\"".contains(&b))
            && matches!(value.split_once('@'), Some((local, domain))
                if !local.is_empty() && !domain.is_empty() && !domain.contains('@'));
        if valid {
            Ok(Self(value))
        } else {
            Err("invalid weekly summary recipient")
        }
    }
}

fn parse_weekday<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Weekday, D::Error> {
    match String::deserialize(deserializer)?.as_str() {
        "mon" => Ok(Weekday::Mon),
        "tue" => Ok(Weekday::Tue),
        "wed" => Ok(Weekday::Wed),
        "thu" => Ok(Weekday::Thu),
        "fri" => Ok(Weekday::Fri),
        "sat" => Ok(Weekday::Sat),
        "sun" => Ok(Weekday::Sun),
        _ => Err(serde::de::Error::custom("invalid weekly summary weekday")),
    }
}

fn weekday_name(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "mon",
        Weekday::Tue => "tue",
        Weekday::Wed => "wed",
        Weekday::Thu => "thu",
        Weekday::Fri => "fri",
        Weekday::Sat => "sat",
        Weekday::Sun => "sun",
    }
}

fn parse_hour<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let hour = u32::deserialize(deserializer)?;
    if hour < 24 {
        Ok(hour)
    } else {
        Err(serde::de::Error::custom("invalid weekly summary hour"))
    }
}

fn parse_time_zone<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Tz, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(|_| serde::de::Error::custom("invalid weekly summary time zone"))
}

impl WeeklySummary {
    /// The send time on `date`. A slot in a DST gap moves to the first valid local minute.
    fn slot_on(&self, date: NaiveDate) -> Option<DateTime<Utc>> {
        let local = date.and_hms_opt(self.hour, 0, 0)?;
        (0..=180).find_map(|minute| {
            let shifted = local.checked_add_signed(TimeDelta::minutes(minute))?;
            self.time_zone
                .from_local_datetime(&shifted)
                .earliest()
                .map(|at| at.with_timezone(&Utc))
        })
    }

    fn today(&self, now: DateTime<Utc>) -> NaiveDate {
        now.with_timezone(&self.time_zone).date_naive()
    }

    /// The most recent send time at or before `now`.
    fn latest_slot(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let today = self.today(now);
        (0..=7)
            .filter_map(|back| today.checked_sub_days(Days::new(back)))
            .filter(|date| date.weekday() == self.weekday)
            .filter_map(|date| self.slot_on(date))
            .find(|slot| *slot <= now)
    }

    /// The first send time after `now`.
    fn next_slot(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let today = self.today(now);
        (0..=7)
            .filter_map(|ahead| today.checked_add_days(Days::new(ahead)))
            .filter(|date| date.weekday() == self.weekday)
            .filter_map(|date| self.slot_on(date))
            .find(|slot| *slot > now)
    }
}

/// What the records say about one slot.
#[derive(Debug, Default, PartialEq, Eq)]
struct SlotHistory {
    sent: bool,
    failures: i64,
    last_failure_at: Option<i64>,
}

fn due(slot_ms: i64, now_ms: i64, history: &SlotHistory) -> bool {
    !history.sent
        && now_ms - slot_ms <= STALE_AFTER_MS
        && history.failures < MAX_ATTEMPTS
        && !matches!(history.last_failure_at, Some(at) if now_ms - at < RETRY_AFTER_MS)
}

fn slot_history(conn: &Connection, id: &str, slot_ms: i64) -> rusqlite::Result<SlotHistory> {
    conn.query_row(
        "SELECT COALESCE(SUM(outcome = 'sent'), 0), COALESCE(SUM(outcome = 'failed'), 0),
                MAX(CASE WHEN outcome = 'failed' THEN attempted_at END)
         FROM gmail_summary_deliveries WHERE integration_id = ?1 AND slot_at = ?2",
        params![id, slot_ms],
        |row| {
            Ok(SlotHistory {
                sent: row.get::<_, i64>(0)? > 0,
                failures: row.get(1)?,
                last_failure_at: row.get(2)?,
            })
        },
    )
}

fn failure_code(state: State) -> &'static str {
    match state {
        State::ReauthRequired => "reauth_required",
        _ => "unavailable",
    }
}

fn record(
    conn: &Connection,
    id: &str,
    slot_ms: i64,
    attempted_ms: i64,
    result: Result<(), State>,
) -> rusqlite::Result<()> {
    let (outcome, code) = match result {
        Ok(()) => ("sent", None),
        Err(state) => ("failed", Some(failure_code(state))),
    };
    conn.execute(
        "INSERT INTO gmail_summary_deliveries (integration_id, slot_at, attempted_at, outcome, code)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, slot_ms, attempted_ms, outcome, code],
    )
    .map(drop)
}

/// The Gmail card's schedule and delivery history. It never holds the recipient or the message.
#[derive(Debug, Serialize)]
pub(in crate::api) struct SummaryCard {
    weekday: &'static str,
    hour: u32,
    time_zone: String,
    next_at: Option<i64>,
    last_sent_at: Option<i64>,
    last_failure: Option<Failure>,
}

#[derive(Debug, Serialize)]
struct Failure {
    at: i64,
    code: String,
}

fn summary_card(
    conn: &Connection,
    id: &str,
    schedule: &WeeklySummary,
    now: DateTime<Utc>,
) -> rusqlite::Result<SummaryCard> {
    let last_sent_at = conn.query_row(
        "SELECT MAX(attempted_at) FROM gmail_summary_deliveries
         WHERE integration_id = ?1 AND outcome = 'sent'",
        [id],
        |row| row.get(0),
    )?;
    // A failure counts only while it is the latest attempt; a later success clears it.
    let last_failure = conn
        .query_row(
            "SELECT attempted_at, outcome, code FROM gmail_summary_deliveries
             WHERE integration_id = ?1 ORDER BY attempted_at DESC, id DESC LIMIT 1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
        .and_then(|(at, outcome, code)| {
            (outcome == "failed").then(|| Failure {
                at,
                code: code.unwrap_or_else(|| "unavailable".to_owned()),
            })
        });
    Ok(SummaryCard {
        weekday: weekday_name(schedule.weekday),
        hour: schedule.hour,
        time_zone: schedule.time_zone.name().to_owned(),
        next_at: schedule.next_slot(now).map(|at| at.timestamp_millis()),
        last_sent_at,
        last_failure,
    })
}

impl Provisioning {
    /// The card's `summary` for a Gmail integration whose connection has a weekly summary.
    pub(in crate::api) fn summary_card(
        &self,
        conn: &Connection,
        row: &RegisteredIntegration,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<Option<SummaryCard>> {
        match self.connections.get(&row.connection) {
            Some(ProvisionedConnection::Gmail {
                weekly_summary: Some(schedule),
                ..
            }) if row.provider == Provider::Gmail => {
                summary_card(conn, &row.id, schedule, now).map(Some)
            }
            _ => Ok(None),
        }
    }
}

fn encode_subject(subject: &str) -> String {
    let mut words = Vec::new();
    let mut chunk = String::new();
    for ch in subject.chars() {
        if chunk.len() + ch.len_utf8() > SUBJECT_CHUNK {
            words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&chunk)));
            chunk.clear();
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", STANDARD.encode(&chunk)));
    }
    words.join("\r\n ")
}

fn body(usage: &UsageSummary) -> String {
    let totals = &usage.totals;
    let mut text = String::new();
    let _ = writeln!(text, "{} ~ {} (UTC) Ember 사용량입니다.", usage.from, usage.to);
    let _ = writeln!(text);
    let _ = writeln!(text, "전체 토큰: {}", totals.total_tokens);
    let _ = writeln!(text, "입력 토큰: {}", totals.input_tokens);
    let _ = writeln!(text, "출력 토큰: {}", totals.output_tokens);
    let _ = writeln!(text, "턴: {}", totals.turns);
    let _ = writeln!(text);
    let _ = writeln!(text, "하네스별 토큰:");
    if usage.by_agent.is_empty() {
        let _ = writeln!(text, "- 보고된 사용량이 없습니다.");
    }
    for agent in &usage.by_agent {
        let _ = writeln!(
            text,
            "- {}: {} (입력 {}, 출력 {})",
            agent.agent,
            agent.tokens.total_tokens,
            agent.tokens.input_tokens,
            agent.tokens.output_tokens
        );
    }
    let _ = writeln!(text);
    let _ = writeln!(text, "비용: 알 수 없음 ({COST_NOTE})");
    text
}

/// The RFC 5322 message. Gmail sets the sender from the authenticated account.
fn message(to: &str, usage: &UsageSummary) -> String {
    let subject = format!("Ember 주간 사용량 요약 ({} ~ {})", usage.from, usage.to);
    let encoded = STANDARD.encode(body(usage));
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(76)
        .map(|line| std::str::from_utf8(line).unwrap_or_default())
        .collect();
    format!(
        "To: {to}\r\nSubject: {}\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
        encode_subject(&subject),
        lines.join("\r\n")
    )
}

/// A 403 means the token lacks `gmail.send`; reconnecting grants it, so it reads as reauth.
fn send_outcome(status: StatusCode) -> Result<(), State> {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(State::ReauthRequired),
        status if status.is_success() => Ok(()),
        _ => Err(State::Unavailable),
    }
}

async fn send_message(client: &Client, token: &str, message: String) -> Result<(), State> {
    let request = client
        .post(SEND_URL)
        .bearer_auth(token)
        .json(&serde_json::json!({ "raw": URL_SAFE_NO_PAD.encode(message) }))
        .send();
    match tokio::time::timeout(READ_DEADLINE, request).await {
        Ok(Ok(response)) => send_outcome(response.status()),
        Ok(Err(_)) | Err(_) => Err(State::Unavailable),
    }
}

/// Sends the latest slot's summary if it is due, and records the outcome. `true` when it tried.
async fn deliver_due<F, Fut>(
    store: &Store,
    id: &str,
    schedule: &WeeklySummary,
    now: DateTime<Utc>,
    send: F,
) -> anyhow::Result<bool>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<(), State>>,
{
    let Some(slot) = schedule.latest_slot(now) else {
        return Ok(false);
    };
    let (slot_ms, now_ms) = (slot.timestamp_millis(), now.timestamp_millis());
    let history = slot_history(&store.conn(), id, slot_ms)?;
    if !due(slot_ms, now_ms, &history) {
        return Ok(false);
    }
    // The 7 UTC days before the slot's UTC day.
    let usage = store.usage_summary(slot_ms - DAY_MS, 7, None)?;
    let result = send(message(&schedule.to.0, &usage)).await;
    record(&store.conn(), id, slot_ms, now_ms, result)?;
    Ok(true)
}

async fn run_once(provisioning: &Provisioning, store: &Store, now: DateTime<Utc>) {
    let rows = cards::list(&store.conn());
    let rows = match rows {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(%err, "Could not read the Gmail integrations for the weekly summary");
            return;
        }
    };
    for row in rows.into_iter().filter(|row| row.provider == Provider::Gmail) {
        let Some(ProvisionedConnection::Gmail {
            token,
            weekly_summary: Some(schedule),
        }) = provisioning.connections.get(&row.connection)
        else {
            continue;
        };
        let sent = deliver_due(store, &row.id, schedule, now, |message| {
            send_message(&provisioning.http, token.as_str(), message)
        })
        .await;
        if let Err(err) = sent {
            tracing::warn!(integration = %row.id, %err, "Could not record the Gmail weekly summary");
        }
    }
}

/// Starts the weekly summary scheduler when some Gmail connection has a schedule.
pub(in crate::api) fn spawn(
    provisioning: Arc<Provisioning>,
    store: Arc<Store>,
) -> Option<tokio::task::JoinHandle<()>> {
    let scheduled = provisioning.connections.values().any(|connection| {
        matches!(
            connection,
            ProvisionedConnection::Gmail {
                weekly_summary: Some(_),
                ..
            }
        )
    });
    scheduled.then(|| {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                run_once(&provisioning, &store, Utc::now()).await;
            }
        })
    })
}

#[cfg(test)]
mod tests;
