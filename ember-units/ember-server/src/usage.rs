//! Tokens per session and per day (SPEC FR-U7), and the median approval wait (FR-U7a).
//!
//! Every `usage` event an agent adapter emits is already stored in `events`, so the totals are
//! queries over that table and nothing is recorded twice. A turn's counts are what the harness
//! itself reported (`AgentEvent::Usage`); a session whose harness reported none has
//! `reported: false` and its zeros mean "unknown", not "none used".
//!
//! Cost is always `null`. No price table is specified in SPEC FR-U7, and Ember does not guess
//! prices: a cost shown as a number would be an estimate presented as a fact. [`COST_NOTE`] says
//! why, and the client shows it where it shows the cost tile.
//!
//! Per-member efficiency (SPEC FR-L23.2) is a query over the same table: each session's ended
//! turns by outcome and its reported tokens over the last N days in the user's time zone
//! ([`Store::member_usage`]).
//!
//! Not recorded yet: cache read and write tokens (the `Usage` event carries input and output
//! only), and the account and model per turn beyond what the session record holds.

use std::collections::BTreeMap;

use rusqlite::params;
use serde::Serialize;

use crate::store::Store;

/// Why `cost_usd` is `null`.
pub const COST_NOTE: &str = "cost is not computed: FR-U7 specifies no price table and Ember does not estimate prices";

/// Token counts for one scope (a session, a day, or one harness on a day).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Tokens {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `input_tokens + output_tokens`.
    pub total_tokens: u64,
    /// Number of `usage` reports (about one per turn).
    pub turns: u64,
    /// Always `None` (serialised `null`), see [`COST_NOTE`].
    pub cost_usd: Option<f64>,
}

impl Tokens {
    fn add(&mut self, input: u64, output: u64, turns: u64) {
        self.input_tokens += input;
        self.output_tokens += output;
        self.total_tokens += input + output;
        self.turns += turns;
    }
}

/// One session's totals.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionUsage {
    pub session_id: String,
    #[serde(flatten)]
    pub tokens: Tokens,
    /// `false` when no usage event was stored: the counts are unknown, not zero.
    pub reported: bool,
    pub cost_note: &'static str,
}

/// One harness's totals on one day.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentUsage {
    pub agent: String,
    #[serde(flatten)]
    pub tokens: Tokens,
}

/// One session's totals on one day: a member's tokens of the day.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionDayUsage {
    pub session_id: String,
    /// The session's harness (`claude-code`, `codex`, ...).
    pub agent: String,
    #[serde(flatten)]
    pub tokens: Tokens,
}

/// One UTC day's totals, with the split by harness and by session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayUsage {
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    #[serde(flatten)]
    pub tokens: Tokens,
    /// Sessions that reported usage on this day.
    pub sessions: u64,
    pub by_agent: Vec<AgentUsage>,
    /// Every session that reported usage on this day, most tokens first. A session that
    /// reported nothing that day is absent, never listed with zeros.
    pub by_session: Vec<SessionDayUsage>,
}

/// Totals over a run of days.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageSummary {
    pub from: String,
    pub to: String,
    /// Oldest first, every day in the range present (zeros for days with no report).
    pub days: Vec<DayUsage>,
    #[serde(flatten)]
    pub totals: Tokens,
    pub by_agent: Vec<AgentUsage>,
    pub cost_note: &'static str,
    /// Approvals answered inside the window (FR-U7a).
    pub approvals_answered: u64,
    /// Median time from an approval request to its answer, in ms, over the approvals answered
    /// inside the window; `None` (serialised `null`) when none was answered (FR-U7a).
    pub approval_wait_median_ms: Option<u64>,
}

/// The median of `waits` (the mean of the two middle values, rounded down, for an even count);
/// `None` for no value. Sorts `waits` in place.
pub fn median_ms(waits: &mut [u64]) -> Option<u64> {
    if waits.is_empty() {
        return None;
    }
    waits.sort_unstable();
    let mid = waits.len() / 2;
    Some(if waits.len() % 2 == 1 { waits[mid] } else { (waits[mid - 1] + waits[mid]) / 2 })
}

/// One session's (member's) ended turns and reported tokens over a window (FR-L23.2).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemberUsage {
    pub session_id: String,
    /// The session's harness (`claude-code`, `codex`, ...).
    pub agent: String,
    /// Turns that ended with outcome `completed`: the tasks.
    pub completed: u64,
    /// Turns that ended with outcome `failed`.
    pub failed: u64,
    /// Turns that ended with outcome `interrupted`; they count as neither success nor failure.
    pub interrupted: u64,
    /// Tokens the harness reported in the window (`input + output`).
    pub total_tokens: u64,
    /// `false` when the harness reported no usage in the window: `total_tokens` is unknown, not 0.
    pub reported: bool,
}

/// Every member that ended a turn in the window, most completed turns first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MembersUsage {
    /// First local day of the window (`YYYY-MM-DD` in the requested zone).
    pub from: String,
    /// Last local day of the window: the day of `now` in the requested zone.
    pub to: String,
    pub members: Vec<MemberUsage>,
}

/// The last `days` local days ending at `now`, in one time zone.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalWindow {
    /// Unix ms of the first local day's start.
    pub start_ms: i64,
    /// Unix ms of `now`; the window includes it.
    pub end_ms: i64,
    pub from: String,
    pub to: String,
}

/// The window of `days` local days (clamped to 1..=366) that ends at `now_ms` in the IANA zone
/// `tz`. `Err` names the zone when it is not a known IANA name.
pub fn local_window(now_ms: i64, days: i64, tz: &str) -> Result<LocalWindow, String> {
    use chrono::{DateTime, Days, TimeZone};
    let zone: chrono_tz::Tz = tz
        .parse()
        .map_err(|_| format!("unknown time zone {tz:?} (use an IANA name like \"Asia/Seoul\" or \"UTC\")"))?;
    let days = days.clamp(1, 366);
    let now = DateTime::from_timestamp_millis(now_ms).ok_or_else(|| format!("time {now_ms} is out of range"))?;
    let today = now.with_timezone(&zone).date_naive();
    let first = today
        .checked_sub_days(Days::new((days - 1) as u64))
        .ok_or_else(|| format!("{days} days before {today} is out of range"))?;
    // A zone that skips midnight on a daylight-saving change starts that day at the first hour
    // that exists.
    let start = (0..24)
        .filter_map(|h| first.and_hms_opt(h, 0, 0))
        .find_map(|t| zone.from_local_datetime(&t).earliest())
        .ok_or_else(|| format!("{first} has no start in {tz}"))?;
    Ok(LocalWindow {
        start_ms: start.timestamp_millis(),
        end_ms: now_ms,
        from: first.format("%Y-%m-%d").to_string(),
        to: today.format("%Y-%m-%d").to_string(),
    })
}

const DAY_MS: i64 = 86_400_000;

/// `true` for the shape `YYYY-MM-DD`; [`Store::day_start_ms`] then rejects impossible dates.
pub fn valid_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

impl Store {
    /// Unix milliseconds at the start of the UTC day `day` (`YYYY-MM-DD`); `None` when it is not
    /// a real date.
    pub fn day_start_ms(&self, day: &str) -> anyhow::Result<Option<i64>> {
        if !valid_day(day) {
            return Ok(None);
        }
        // SQLite rolls 2026-02-31 over to March, so a date that does not survive `date()` unchanged
        // is refused.
        let secs: Option<String> = self.conn().query_row(
            "SELECT CASE WHEN date(?1) = ?1 THEN strftime('%s', ?1) END",
            params![day],
            |r| r.get(0),
        )?;
        Ok(secs.and_then(|s| s.parse::<i64>().ok()).map(|s| s * 1000))
    }

    /// Tokens the harness reported for `session_id`. `None` when the session does not exist.
    pub fn session_usage(&self, session_id: &str) -> anyhow::Result<Option<SessionUsage>> {
        if self.session(session_id)?.is_none() {
            return Ok(None);
        }
        let conn = self.conn();
        let (input, output, turns): (Option<i64>, Option<i64>, i64) = conn.query_row(
            "SELECT SUM(json_extract(event, '$.input_tokens')),
                    SUM(json_extract(event, '$.output_tokens')),
                    COUNT(*)
             FROM events WHERE session_id = ?1 AND json_extract(event, '$.kind') = 'usage'",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut tokens = Tokens::default();
        tokens.add(input.unwrap_or(0) as u64, output.unwrap_or(0) as u64, turns as u64);
        Ok(Some(SessionUsage {
            session_id: session_id.to_string(),
            tokens,
            reported: turns > 0,
            cost_note: COST_NOTE,
        }))
    }

    /// Per-day totals for the `days` UTC days ending on the day of `now`, oldest first. With
    /// `project`, only that project's sessions count.
    pub fn usage_summary(&self, now: i64, days: i64, project: Option<&str>) -> anyhow::Result<UsageSummary> {
        let days = days.clamp(1, 366);
        let today = now - now.rem_euclid(DAY_MS);
        let first = today - (days - 1) * DAY_MS;
        let conn = self.conn();
        let day_of = |ms: i64| -> rusqlite::Result<String> {
            conn.query_row("SELECT date(?1 / 1000, 'unixepoch')", params![ms], |r| r.get(0))
        };
        let mut by_day: BTreeMap<String, DayUsage> = BTreeMap::new();
        for i in 0..days {
            let day = day_of(first + i * DAY_MS)?;
            by_day.insert(
                day.clone(),
                DayUsage { day, tokens: Tokens::default(), sessions: 0, by_agent: Vec::new(), by_session: Vec::new() },
            );
        }
        let mut stmt = conn.prepare(
            "SELECT date(e.at / 1000, 'unixepoch') AS day, s.agent,
                    SUM(json_extract(e.event, '$.input_tokens')),
                    SUM(json_extract(e.event, '$.output_tokens')),
                    COUNT(*), COUNT(DISTINCT e.session_id)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE json_extract(e.event, '$.kind') = 'usage'
               AND e.at >= ?1 AND e.at < ?2 AND (?3 IS NULL OR s.project = ?3)
             GROUP BY day, s.agent ORDER BY day, s.agent",
        )?;
        let rows = stmt.query_map(params![first, today + DAY_MS, project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u64,
                r.get::<_, Option<i64>>(3)?.unwrap_or(0) as u64,
                r.get::<_, i64>(4)? as u64,
                r.get::<_, i64>(5)? as u64,
            ))
        })?;
        let mut totals = Tokens::default();
        let mut agents: BTreeMap<String, Tokens> = BTreeMap::new();
        for row in rows {
            let (day, agent, input, output, turns, sessions) = row?;
            let Some(d) = by_day.get_mut(&day) else { continue };
            d.tokens.add(input, output, turns);
            // Sessions are counted per (day, agent); a session has one agent, so the sum is exact.
            d.sessions += sessions;
            let mut a = Tokens::default();
            a.add(input, output, turns);
            d.by_agent.push(AgentUsage { agent: agent.clone(), tokens: a });
            totals.add(input, output, turns);
            agents.entry(agent).or_default().add(input, output, turns);
        }
        drop(stmt);
        let mut stmt = conn.prepare(
            "SELECT date(e.at / 1000, 'unixepoch') AS day, e.session_id, s.agent,
                    SUM(json_extract(e.event, '$.input_tokens')),
                    SUM(json_extract(e.event, '$.output_tokens')),
                    COUNT(*)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE json_extract(e.event, '$.kind') = 'usage'
               AND e.at >= ?1 AND e.at < ?2 AND (?3 IS NULL OR s.project = ?3)
             GROUP BY day, e.session_id ORDER BY day, e.session_id",
        )?;
        let rows = stmt.query_map(params![first, today + DAY_MS, project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?.unwrap_or(0) as u64,
                r.get::<_, Option<i64>>(4)?.unwrap_or(0) as u64,
                r.get::<_, i64>(5)? as u64,
            ))
        })?;
        for row in rows {
            let (day, session_id, agent, input, output, turns) = row?;
            let Some(d) = by_day.get_mut(&day) else { continue };
            let mut t = Tokens::default();
            t.add(input, output, turns);
            d.by_session.push(SessionDayUsage { session_id, agent, tokens: t });
        }
        drop(stmt);
        for d in by_day.values_mut() {
            d.by_session.sort_by(|a, b| {
                b.tokens.total_tokens.cmp(&a.tokens.total_tokens).then_with(|| a.session_id.cmp(&b.session_id))
            });
        }
        // FR-U7a: each request's wait is the time to the first answer with its id in its session,
        // counted when a person sent that first answer and it falls inside the window.
        let mut waits: Vec<u64> = {
            let mut stmt = conn.prepare(
                "SELECT a.at - r.at
                 FROM events r
                 JOIN sessions s ON s.id = r.session_id
                 JOIN events a ON a.session_id = r.session_id
                   AND a.seq = (SELECT MIN(f.seq) FROM events f
                                WHERE f.session_id = r.session_id AND f.seq > r.seq
                                  AND json_extract(f.event, '$.kind') = 'approval_resolved'
                                  AND json_extract(f.event, '$.approval_id') = json_extract(r.event, '$.approval_id'))
                 WHERE json_extract(r.event, '$.kind') = 'approval_requested'
                   AND json_extract(a.event, '$.by_person') = 1
                   AND (?3 IS NULL OR s.project = ?3)
                   AND a.at >= ?1 AND a.at < ?2",
            )?;
            let rows = stmt.query_map(params![first, today + DAY_MS, project], |r| r.get::<_, i64>(0))?;
            rows.map(|w| w.map(|w| w.max(0) as u64)).collect::<rusqlite::Result<_>>()?
        };
        let approvals_answered = waits.len() as u64;
        let approval_wait_median_ms = median_ms(&mut waits);
        let days: Vec<DayUsage> = by_day.into_values().collect();
        Ok(UsageSummary {
            approvals_answered,
            approval_wait_median_ms,
            from: days.first().map(|d| d.day.clone()).unwrap_or_default(),
            to: days.last().map(|d| d.day.clone()).unwrap_or_default(),
            days,
            totals,
            by_agent: agents.into_iter().map(|(agent, tokens)| AgentUsage { agent, tokens }).collect(),
            cost_note: COST_NOTE,
        })
    }
}

impl Store {
    /// Each unarchived session that ended at least one turn in `window`: its turns by outcome and
    /// the tokens its harness reported there. Ordered by completed turns, most first, then by id;
    /// every such session is listed, so the success rate over all of them can be taken from the
    /// same answer.
    pub fn member_usage(&self, window: &LocalWindow) -> anyhow::Result<MembersUsage> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.agent,
                    SUM(CASE WHEN json_extract(e.event, '$.kind') = 'turn_ended'
                              AND json_extract(e.event, '$.outcome') = 'completed' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN json_extract(e.event, '$.kind') = 'turn_ended'
                              AND json_extract(e.event, '$.outcome') = 'failed' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN json_extract(e.event, '$.kind') = 'turn_ended'
                              AND json_extract(e.event, '$.outcome') = 'interrupted' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN json_extract(e.event, '$.kind') = 'usage'
                             THEN COALESCE(json_extract(e.event, '$.input_tokens'), 0)
                                + COALESCE(json_extract(e.event, '$.output_tokens'), 0)
                             ELSE 0 END),
                    SUM(CASE WHEN json_extract(e.event, '$.kind') = 'usage' THEN 1 ELSE 0 END)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE e.at >= ?1 AND e.at <= ?2 AND s.archived = 0
               AND json_extract(e.event, '$.kind') IN ('turn_ended', 'usage')
             GROUP BY s.id",
        )?;
        let rows = stmt.query_map(params![window.start_ms, window.end_ms], |r| {
            Ok(MemberUsage {
                session_id: r.get(0)?,
                agent: r.get(1)?,
                completed: r.get::<_, i64>(2)? as u64,
                failed: r.get::<_, i64>(3)? as u64,
                interrupted: r.get::<_, i64>(4)? as u64,
                total_tokens: r.get::<_, i64>(5)? as u64,
                reported: r.get::<_, i64>(6)? > 0,
            })
        })?;
        let mut members = Vec::new();
        for row in rows {
            let m = row?;
            if m.completed + m.failed + m.interrupted > 0 {
                members.push(m);
            }
        }
        members.sort_by(|a, b| b.completed.cmp(&a.completed).then_with(|| a.session_id.cmp(&b.session_id)));
        Ok(MembersUsage { from: window.from.clone(), to: window.to.clone(), members })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(i: u64, o: u64) -> crate::events::AgentEvent {
        crate::events::AgentEvent::Usage { input_tokens: i, output_tokens: o }
    }

    /// Move every event of `session` to `at` (Unix ms), to place reports on past days.
    fn set_at(store: &Store, session: &str, seq: i64, at: i64) {
        store
            .conn()
            .execute("UPDATE events SET at = ?3 WHERE session_id = ?1 AND seq = ?2", params![session, seq, at])
            .unwrap();
    }

    #[test]
    fn fr_u7_days_split_at_utc_midnight_and_empty_days_are_zero() {
        let store = Store::open_in_memory().unwrap();
        let a = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "a").unwrap();
        // 2026-11-04 23:59:59.999 UTC and 2026-11-05 00:00:00.000 UTC.
        let d4_end = 1_793_836_799_999;
        let d5_start = 1_793_836_800_000;
        store.append(&a.id, &usage(100, 10)).unwrap();
        store.append(&a.id, &usage(200, 20)).unwrap();
        set_at(&store, &a.id, 1, d4_end);
        set_at(&store, &a.id, 2, d5_start);
        let s = store.usage_summary(d5_start + 5_000, 3, None).unwrap();
        assert_eq!(s.days.iter().map(|d| d.day.as_str()).collect::<Vec<_>>(), ["2026-11-03", "2026-11-04", "2026-11-05"]);
        assert_eq!(s.days[0].tokens.total_tokens, 0);
        assert_eq!(s.days[1].tokens.input_tokens, 100);
        assert_eq!(s.days[2].tokens.input_tokens, 200);
        assert_eq!(s.totals.total_tokens, 330);
        assert_eq!(s.totals.turns, 2);
        assert_eq!(s.totals.cost_usd, None);
        assert_eq!(store.day_start_ms("2026-11-05").unwrap(), Some(d5_start));
        assert_eq!(store.day_start_ms("2026-02-31").unwrap(), None);
    }

    fn asked(id: &str) -> crate::events::AgentEvent {
        crate::events::AgentEvent::ApprovalRequested {
            approval_id: id.into(),
            tool: "Bash".into(),
            input: serde_json::json!({}),
            needs_person: false,
            no_allow_once: false,
        }
    }

    fn answered(id: &str) -> crate::events::AgentEvent {
        crate::events::AgentEvent::ApprovalResolved {
            approval_id: id.into(),
            decision: crate::events::ApprovalDecision::AllowOnce,
            by_person: true,
        }
    }

    fn auto_resolved(id: &str) -> crate::events::AgentEvent {
        crate::events::AgentEvent::ApprovalResolved {
            approval_id: id.into(),
            decision: crate::events::ApprovalDecision::AllowOnce,
            by_person: false,
        }
    }

    #[test]
    fn fr_u7a_automatic_resolutions_do_not_move_the_median() {
        let store = Store::open_in_memory().unwrap();
        let a = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "a").unwrap();
        let day = 1_793_836_800_000; // 2026-11-05 00:00 UTC
        // A person answers after 30 s; approve-all resolves one at once; a timeout after 600 s;
        // a row stored before `by_person` existed (no field) counts as automatic.
        for (seq, ev, at) in [
            (1, asked("p1"), day + 1_000),
            (2, answered("p1"), day + 31_000),
            (3, asked("x1"), day + 40_000),
            (4, auto_resolved("x1"), day + 40_000),
            (5, asked("x2"), day + 50_000),
            (6, auto_resolved("x2"), day + 650_000),
            (7, asked("x3"), day + 700_000),
        ] {
            store.append(&a.id, &ev).unwrap();
            set_at(&store, &a.id, seq, at);
        }
        let old: crate::events::AgentEvent =
            serde_json::from_value(serde_json::json!({"kind": "approval_resolved", "approval_id": "x3", "decision": "allow_once"})).unwrap();
        assert_eq!(old, auto_resolved("x3"), "a stored row without by_person reads as automatic");
        store.append(&a.id, &old).unwrap();
        set_at(&store, &a.id, 8, day + 710_000);
        let s = store.usage_summary(day + 800_000, 1, None).unwrap();
        assert_eq!(s.approvals_answered, 1);
        assert_eq!(s.approval_wait_median_ms, Some(30_000));
    }

    #[test]
    fn fr_u7a_no_answered_approval_is_none_not_zero() {
        let store = Store::open_in_memory().unwrap();
        let a = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "a").unwrap();
        // Asked, never answered.
        store.append(&a.id, &asked("x")).unwrap();
        let s = store.usage_summary(crate::store::now_ms(), 7, None).unwrap();
        assert_eq!(s.approval_wait_median_ms, None);
        assert_eq!(s.approvals_answered, 0);
    }

    #[test]
    fn fr_u7a_median_of_answered_waits_inside_the_window() {
        let store = Store::open_in_memory().unwrap();
        let a = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "a").unwrap();
        let b = store.create_session("q", crate::agents::AgentKind::Scripted, "/", None, "b").unwrap();
        let day = 1_793_836_800_000; // 2026-11-05 00:00 UTC
        // Session a: waits of 10 s and 40 s; an unanswered request.
        for (seq, ev, at) in [
            (1, asked("a1"), day + 1_000),
            (2, answered("a1"), day + 11_000),
            (3, asked("a2"), day + 20_000),
            (4, answered("a2"), day + 60_000),
            (5, asked("a3"), day + 70_000),
        ] {
            store.append(&a.id, &ev).unwrap();
            set_at(&store, &a.id, seq, at);
        }
        // Session b (project q): waits of 20 s and 30 s, and one answered the day before the
        // window, which does not count.
        for (seq, ev, at) in [
            (1, asked("b0"), day - 3 * DAY_MS),
            (2, answered("b0"), day - 3 * DAY_MS + 999_000),
            (3, asked("b1"), day + 100_000),
            (4, answered("b1"), day + 120_000),
            (5, asked("b2"), day + 200_000),
            (6, answered("b2"), day + 230_000),
        ] {
            store.append(&b.id, &ev).unwrap();
            set_at(&store, &b.id, seq, at);
        }
        let s = store.usage_summary(day + 300_000, 2, None).unwrap();
        assert_eq!(s.approvals_answered, 4);
        // 10, 20, 30, 40 s: the mean of the two middle values.
        assert_eq!(s.approval_wait_median_ms, Some(25_000));
        let q = store.usage_summary(day + 300_000, 2, Some("q")).unwrap();
        assert_eq!(q.approvals_answered, 2);
        assert_eq!(q.approval_wait_median_ms, Some(25_000));
        let p = store.usage_summary(day + 300_000, 2, Some("p")).unwrap();
        assert_eq!(p.approval_wait_median_ms, Some(25_000));
        let one = store.usage_summary(day + 300_000, 1, Some("q")).unwrap();
        assert_eq!(one.approvals_answered, 2);
        assert_eq!(median_ms(&mut [30_000]), Some(30_000));
        assert_eq!(median_ms(&mut []), None);
        assert_eq!(median_ms(&mut [3, 1, 2]), Some(2));
    }

    #[test]
    fn fr_u7_day_lists_each_session_that_reported_most_tokens_first() {
        let store = Store::open_in_memory().unwrap();
        let a = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "a").unwrap();
        let b = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "b").unwrap();
        let c = store.create_session("q", crate::agents::AgentKind::Scripted, "/", None, "c").unwrap();
        let silent = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "s").unwrap();
        let d4_noon = 1_793_793_600_000; // 2026-11-04 12:00 UTC
        let d5_noon = d4_noon + DAY_MS;
        store.append(&a.id, &usage(10, 5)).unwrap();
        store.append(&a.id, &usage(1, 1)).unwrap();
        store.append(&b.id, &usage(100, 50)).unwrap();
        store.append(&c.id, &usage(7, 7)).unwrap();
        set_at(&store, &a.id, 1, d4_noon);
        set_at(&store, &a.id, 2, d5_noon);
        set_at(&store, &b.id, 1, d5_noon);
        set_at(&store, &c.id, 1, d5_noon);

        let s = store.usage_summary(d5_noon, 2, Some("p")).unwrap();
        let yesterday = &s.days[0];
        assert_eq!(yesterday.by_session.len(), 1);
        assert_eq!(yesterday.by_session[0].session_id, a.id);
        assert_eq!(yesterday.by_session[0].tokens.total_tokens, 15);

        let today = &s.days[1];
        let ids: Vec<&str> = today.by_session.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(ids, [b.id.as_str(), a.id.as_str()], "most tokens first; other projects and silent sessions absent");
        assert!(!ids.contains(&silent.id.as_str()));
        assert_eq!(today.by_session[0].agent, "scripted");
        assert_eq!(today.by_session[0].tokens.input_tokens, 100);
        assert_eq!(today.by_session[0].tokens.output_tokens, 50);
        assert_eq!(today.by_session[1].tokens.total_tokens, 2);
        assert_eq!(today.by_session[1].tokens.turns, 1);
        // The members of a day add up to the day.
        assert_eq!(today.by_session.iter().map(|r| r.tokens.total_tokens).sum::<u64>(), today.tokens.total_tokens);
    }

    fn ended(outcome: crate::events::TurnOutcome) -> crate::events::AgentEvent {
        crate::events::AgentEvent::TurnEnded { outcome }
    }

    /// Append `event` to `session` and move it to `at` (Unix ms).
    fn put(store: &Store, session: &str, event: &crate::events::AgentEvent, at: i64) {
        let (stored, _) = store.append(session, event).unwrap();
        set_at(store, session, stored.seq, at);
    }

    fn member<'a>(m: &'a MembersUsage, id: &str) -> Option<&'a MemberUsage> {
        m.members.iter().find(|r| r.session_id == id)
    }

    #[test]
    fn fr_l23_eff_window_is_seven_local_days_in_the_users_zone() {
        use crate::events::TurnOutcome::{Completed, Failed, Interrupted};
        let store = Store::open_in_memory().unwrap();
        let kind = crate::agents::AgentKind::Scripted;
        let a = store.create_session("p", kind, "/", None, "a").unwrap();
        let b = store.create_session("p", kind, "/", None, "b").unwrap();
        // 2026-11-03 00:00 UTC.
        let base = 1_793_664_000_000;
        let h = 3_600_000;
        // 2026-11-10 06:00 UTC: 15:00 on the 10th in Seoul, 22:00 on the 9th in Los Angeles (PST).
        let now = base + 7 * DAY_MS + 6 * h;
        // Seoul's window starts 2026-11-04 00:00 KST = 2026-11-03 15:00 UTC; Los Angeles's
        // starts 2026-11-03 00:00 PST = 2026-11-03 08:00 UTC.
        put(&store, &a.id, &ended(Completed), base + 7 * h); // before both windows
        put(&store, &a.id, &usage(30, 10), base + 10 * h); // Los Angeles only
        put(&store, &a.id, &ended(Completed), base + 10 * h); // Los Angeles only
        put(&store, &a.id, &ended(Interrupted), base + 12 * h); // Los Angeles only
        put(&store, &a.id, &usage(100, 20), base + 20 * h); // both
        put(&store, &a.id, &ended(Completed), base + 20 * h); // both
        put(&store, &a.id, &ended(Failed), base + 2 * DAY_MS); // both
        put(&store, &a.id, &ended(Completed), now + h); // after now: neither
        put(&store, &b.id, &ended(Completed), base + 11 * h); // Los Angeles only

        let seoul = local_window(now, 7, "Asia/Seoul").unwrap();
        assert_eq!((seoul.from.as_str(), seoul.to.as_str()), ("2026-11-04", "2026-11-10"));
        assert_eq!(seoul.start_ms, base + 15 * h);
        let m = store.member_usage(&seoul).unwrap();
        assert_eq!((m.from.as_str(), m.to.as_str()), ("2026-11-04", "2026-11-10"));
        let ra = member(&m, &a.id).unwrap();
        assert_eq!((ra.completed, ra.failed, ra.interrupted), (1, 1, 0));
        assert_eq!(ra.total_tokens, 120);
        assert!(ra.reported);
        assert_eq!(ra.agent, "scripted");
        assert!(member(&m, &b.id).is_none(), "a session without an ended turn in the window is not a row");

        let la = local_window(now, 7, "America/Los_Angeles").unwrap();
        assert_eq!((la.from.as_str(), la.to.as_str()), ("2026-11-03", "2026-11-09"));
        assert_eq!(la.start_ms, base + 8 * h);
        let m = store.member_usage(&la).unwrap();
        let ra = member(&m, &a.id).unwrap();
        assert_eq!((ra.completed, ra.failed, ra.interrupted), (2, 1, 1));
        assert_eq!(ra.total_tokens, 160);
        let rb = member(&m, &b.id).unwrap();
        assert_eq!((rb.completed, rb.failed, rb.interrupted), (1, 0, 0));
        assert!(!rb.reported, "no usage in the window: unknown, not zero");
        assert_eq!(m.members[0].session_id, a.id, "most completed turns first");
    }

    #[test]
    fn fr_l23_eff_interrupted_only_session_has_neither_successes_nor_failures() {
        use crate::events::TurnOutcome::Interrupted;
        let store = Store::open_in_memory().unwrap();
        let c = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "c").unwrap();
        let now = 1_793_664_000_000 + 3 * DAY_MS;
        put(&store, &c.id, &ended(Interrupted), now - DAY_MS);
        put(&store, &c.id, &ended(Interrupted), now - 1_000);
        let m = store.member_usage(&local_window(now, 7, "UTC").unwrap()).unwrap();
        let rc = member(&m, &c.id).unwrap();
        assert_eq!((rc.completed, rc.failed, rc.interrupted), (0, 0, 2));
    }

    #[test]
    fn fr_l23_eff_archived_sessions_are_left_out() {
        use crate::events::TurnOutcome::Completed;
        let store = Store::open_in_memory().unwrap();
        let kind = crate::agents::AgentKind::Scripted;
        let kept = store.create_session("p", kind, "/", None, "kept").unwrap();
        let gone = store.create_session("p", kind, "/", None, "gone").unwrap();
        let now = 1_793_664_000_000 + 3 * DAY_MS;
        put(&store, &kept.id, &ended(Completed), now - 1_000);
        put(&store, &gone.id, &ended(Completed), now - 1_000);
        put(&store, &gone.id, &ended(Completed), now - 2_000);
        store
            .update_session_meta(&gone.id, &crate::store::SessionPatch { archived: Some(true), ..Default::default() })
            .unwrap();
        let m = store.member_usage(&local_window(now, 7, "UTC").unwrap()).unwrap();
        let ids: Vec<&str> = m.members.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(ids, [kept.id.as_str()]);
    }

    #[test]
    fn fr_l23_eff_members_are_ordered_by_completed_turns_and_all_listed() {
        use crate::events::TurnOutcome::{Completed, Failed};
        let store = Store::open_in_memory().unwrap();
        let now = 1_793_664_000_000 + 3 * DAY_MS;
        let mut ids = Vec::new();
        // Eight members with 1..=8 completed turns, created in ascending order.
        for n in 1..=8 {
            let s = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "m").unwrap();
            for i in 0..n {
                put(&store, &s.id, &ended(Completed), now - 1_000 - i);
            }
            put(&store, &s.id, &ended(Failed), now - 10_000);
            ids.push(s.id);
        }
        let m = store.member_usage(&local_window(now, 7, "UTC").unwrap()).unwrap();
        // Every member is listed (the success rate over all of them needs each); the client
        // shows the first six.
        assert_eq!(m.members.len(), 8);
        let got: Vec<u64> = m.members.iter().map(|r| r.completed).collect();
        assert_eq!(got, [8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(m.members[0].session_id, ids[7]);
        assert!(m.members.iter().all(|r| r.failed == 1));
    }

    #[test]
    fn fr_l23_eff_unknown_zone_is_refused_and_a_midnight_gap_still_has_a_start() {
        let now = 1_793_664_000_000;
        let e = local_window(now, 7, "Mars/Olympus").unwrap_err();
        assert!(e.contains("Mars/Olympus"), "{e}");
        assert!(local_window(now, 7, "").is_err());
        // America/Santiago moves its clocks at midnight (2026-09-06 00:00 does not exist there).
        let w = local_window(1_788_696_000_000, 1, "America/Santiago").unwrap();
        assert_eq!(w.from, "2026-09-06");
        // The day starts at 01:00 -03, the instant midnight -04 would have been.
        assert_eq!(w.start_ms, 1_788_667_200_000);
    }

    #[test]
    fn day_format_is_checked() {
        assert!(valid_day("2026-11-06"));
        assert!(!valid_day("2026-1-06"));
        assert!(!valid_day("2026/11/06"));
        assert!(!valid_day("abcd-ef-gh"));
    }
}
