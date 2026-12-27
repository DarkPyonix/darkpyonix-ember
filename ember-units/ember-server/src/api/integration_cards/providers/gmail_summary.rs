//! The weekly usage summary sent through a Gmail connection (SPEC FR-S14g).
//!
//! The recipient, weekday and hour belong to the operator's provisioning file; the time zone and
//! the mail's language are the owner's preferences (`crate::owner::preferences`). Each attempt is recorded with the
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

use super::google::{GoogleApi, GoogleAuth};
use super::{Provider, ProvisionedConnection, State, READ_DEADLINE};
use crate::api::integration_cards::{self as cards, Provisioning, RegisteredIntegration};
use crate::store::Store;
use crate::owner::preferences::{self, Language, Preferences};
use crate::usage::{AgentUsage, Tokens, COST_NOTE};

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
            Err("invalid mail recipient")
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

/// The first valid local instant at or after `local` (a DST gap moves it forward).
fn local_instant(tz: Tz, local: chrono::NaiveDateTime) -> Option<DateTime<Utc>> {
    (0..=180).find_map(|minute| {
        let shifted = local.checked_add_signed(TimeDelta::minutes(minute))?;
        tz.from_local_datetime(&shifted)
            .earliest()
            .map(|at| at.with_timezone(&Utc))
    })
}

impl WeeklySummary {
    /// The send time on `date` in the owner's zone.
    fn slot_on(&self, tz: Tz, date: NaiveDate) -> Option<DateTime<Utc>> {
        local_instant(tz, date.and_hms_opt(self.hour, 0, 0)?)
    }

    /// The most recent send time at or before `now`.
    fn latest_slot(&self, tz: Tz, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let today = now.with_timezone(&tz).date_naive();
        (0..=7)
            .filter_map(|back| today.checked_sub_days(Days::new(back)))
            .filter(|date| date.weekday() == self.weekday)
            .filter_map(|date| self.slot_on(tz, date))
            .find(|slot| *slot <= now)
    }

    /// The first send time after `now`.
    fn next_slot(&self, tz: Tz, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let today = now.with_timezone(&tz).date_naive();
        (0..=7)
            .filter_map(|ahead| today.checked_add_days(Days::new(ahead)))
            .filter(|date| date.weekday() == self.weekday)
            .filter_map(|date| self.slot_on(tz, date))
            .find(|slot| *slot > now)
    }
}

/// The 7 local days before a slot's local day, in the owner's zone.
#[derive(Debug, Clone, PartialEq)]
struct Week {
    from: NaiveDate,
    to: NaiveDate,
    start_ms: i64,
    end_ms: i64,
}

impl Week {
    fn before(tz: Tz, slot: DateTime<Utc>) -> Option<Self> {
        let day = slot.with_timezone(&tz).date_naive();
        let from = day.checked_sub_days(Days::new(7))?;
        Some(Self {
            from,
            to: day.checked_sub_days(Days::new(1))?,
            start_ms: local_instant(tz, from.and_hms_opt(0, 0, 0)?)?.timestamp_millis(),
            end_ms: local_instant(tz, day.and_hms_opt(0, 0, 0)?)?.timestamp_millis(),
        })
    }
}

/// The tokens harnesses reported in a week (FR-U7's `usage` events, by instant, not by UTC day).
#[derive(Debug, Clone, PartialEq)]
struct WeekUsage {
    week: Week,
    totals: Tokens,
    by_agent: Vec<AgentUsage>,
}

fn week_usage(conn: &Connection, week: Week) -> rusqlite::Result<WeekUsage> {
    let mut query = conn.prepare(
        "SELECT s.agent,
                COALESCE(SUM(json_extract(e.event, '$.input_tokens')), 0),
                COALESCE(SUM(json_extract(e.event, '$.output_tokens')), 0),
                COUNT(*)
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE json_extract(e.event, '$.kind') = 'usage' AND e.at >= ?1 AND e.at < ?2
         GROUP BY s.agent ORDER BY s.agent",
    )?;
    let tokens = |input: i64, output: i64, turns: i64| Tokens {
        input_tokens: input as u64,
        output_tokens: output as u64,
        total_tokens: (input + output) as u64,
        turns: turns as u64,
        cost_usd: None,
    };
    let by_agent = query
        .query_map(params![week.start_ms, week.end_ms], |row| {
            Ok(AgentUsage {
                agent: row.get(0)?,
                tokens: tokens(row.get(1)?, row.get(2)?, row.get(3)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut totals = tokens(0, 0, 0);
    for agent in &by_agent {
        totals.input_tokens += agent.tokens.input_tokens;
        totals.output_tokens += agent.tokens.output_tokens;
        totals.total_tokens += agent.tokens.total_tokens;
        totals.turns += agent.tokens.turns;
    }
    Ok(WeekUsage {
        week,
        totals,
        by_agent,
    })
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
    tz: Tz,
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
        time_zone: tz.name().to_owned(),
        next_at: schedule.next_slot(tz, now).map(|at| at.timestamp_millis()),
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
        tz: Tz,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<Option<SummaryCard>> {
        match self.connections.get(&row.connection) {
            Some(ProvisionedConnection::Gmail {
                weekly_summary: Some(schedule),
                ..
            }) if row.provider == Provider::Gmail => {
                summary_card(conn, &row.id, schedule, tz, now).map(Some)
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

/// The mail's fixed words in each language.
struct Words {
    subject: &'static str,
    intro: &'static str,
    total: &'static str,
    input: &'static str,
    output: &'static str,
    turns: &'static str,
    per_agent: &'static str,
    none: &'static str,
    agent_split: (&'static str, &'static str),
    cost: &'static str,
}

const KO: Words = Words {
    subject: "Ember 주간 사용량 요약",
    intro: "Ember 사용량입니다.",
    total: "전체 토큰",
    input: "입력 토큰",
    output: "출력 토큰",
    turns: "턴",
    per_agent: "하네스별 토큰:",
    none: "보고된 사용량이 없습니다.",
    agent_split: ("입력", "출력"),
    cost: "비용: 알 수 없음",
};

const EN: Words = Words {
    subject: "Ember weekly usage summary",
    intro: "Ember usage.",
    total: "Total tokens",
    input: "Input tokens",
    output: "Output tokens",
    turns: "Turns",
    per_agent: "Tokens per harness:",
    none: "No usage was reported.",
    agent_split: ("input", "output"),
    cost: "Cost: unknown",
};

fn words(language: Language) -> &'static Words {
    match language {
        Language::Ko => &KO,
        Language::En => &EN,
    }
}

fn body(usage: &WeekUsage, tz: Tz, language: Language) -> String {
    let w = words(language);
    let totals = &usage.totals;
    let mut text = String::new();
    let _ = writeln!(text, "{} ~ {} ({tz}) {}", usage.week.from, usage.week.to, w.intro);
    let _ = writeln!(text);
    let _ = writeln!(text, "{}: {}", w.total, totals.total_tokens);
    let _ = writeln!(text, "{}: {}", w.input, totals.input_tokens);
    let _ = writeln!(text, "{}: {}", w.output, totals.output_tokens);
    let _ = writeln!(text, "{}: {}", w.turns, totals.turns);
    let _ = writeln!(text);
    let _ = writeln!(text, "{}", w.per_agent);
    if usage.by_agent.is_empty() {
        let _ = writeln!(text, "- {}", w.none);
    }
    for agent in &usage.by_agent {
        let _ = writeln!(
            text,
            "- {}: {} ({} {}, {} {})",
            agent.agent,
            agent.tokens.total_tokens,
            w.agent_split.0,
            agent.tokens.input_tokens,
            w.agent_split.1,
            agent.tokens.output_tokens
        );
    }
    let _ = writeln!(text);
    let _ = writeln!(text, "{} ({COST_NOTE})", w.cost);
    text
}

/// The summary's mail.
fn message(to: &Recipient, usage: &WeekUsage, tz: Tz, language: Language) -> String {
    let subject = format!(
        "{} ({} ~ {})",
        words(language).subject,
        usage.week.from,
        usage.week.to
    );
    mail(to, &subject, &body(usage, tz, language))
}

/// A plain text mail to one address, or `None` when the address or the subject could add a header.
pub(crate) fn plain_mail(to: &str, subject: &str, text: &str) -> Option<String> {
    let to = Recipient::try_from(to.to_owned()).ok()?;
    (!subject.chars().any(char::is_control)).then(|| mail(&to, subject, text))
}

/// The RFC 5322 message. Gmail sets the sender from the authenticated account.
fn mail(to: &Recipient, subject: &str, text: &str) -> String {
    let encoded = STANDARD.encode(text);
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(76)
        .map(|line| std::str::from_utf8(line).unwrap_or_default())
        .collect();
    format!(
        "To: {}\r\nSubject: {}\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
        to.0,
        encode_subject(subject),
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

async fn send_message(client: &Client, google: &GoogleApi, refresh: &GoogleAuth, message: String) -> Result<(), State> {
    let url = format!("{}/users/me/messages/send", google.gmail);
    let body = serde_json::json!({ "raw": URL_SAFE_NO_PAD.encode(message) });
    let request = refresh.send(client, google, || client.post(&url).json(&body));
    match tokio::time::timeout(READ_DEADLINE, request).await {
        Ok(response) => send_outcome(response?.status()),
        Err(_) => Err(State::Unavailable),
    }
}

/// Sends the latest slot's summary if it is due, and records the outcome. `true` when it tried.
async fn deliver_due<F, Fut>(
    store: &Store,
    id: &str,
    schedule: &WeeklySummary,
    owner: &Preferences,
    now: DateTime<Utc>,
    send: F,
) -> anyhow::Result<bool>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<(), State>>,
{
    let tz = owner.time_zone;
    let Some(slot) = schedule.latest_slot(tz, now) else {
        return Ok(false);
    };
    let (slot_ms, now_ms) = (slot.timestamp_millis(), now.timestamp_millis());
    let history = slot_history(&store.conn(), id, slot_ms)?;
    if !due(slot_ms, now_ms, &history) {
        return Ok(false);
    }
    let week = Week::before(tz, slot).ok_or_else(|| anyhow::anyhow!("no week before the slot"))?;
    let usage = week_usage(&store.conn(), week)?;
    let result = send(message(&schedule.to, &usage, tz, owner.language)).await;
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
    let owner = preferences::effective(store);
    for row in rows.into_iter().filter(|row| row.provider == Provider::Gmail) {
        let Some(ProvisionedConnection::Gmail {
            refresh,
            weekly_summary: Some(schedule),
        }) = provisioning.connections.get(&row.connection)
        else {
            continue;
        };
        let sent = deliver_due(store, &row.id, schedule, &owner, now, |message| {
            send_message(&provisioning.http, &provisioning.google, refresh, message)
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
