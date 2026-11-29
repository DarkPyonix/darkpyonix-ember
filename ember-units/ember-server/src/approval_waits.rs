//! How long approvals wait for an answer (SPEC FR-S15).
//!
//! Every approval is already stored as events (`FR-A5`): an `approval_requested` and, when it is
//! answered, the later `approval_resolved` with the same id in the same session. A wait is the
//! time between those two rows. A withdrawn prompt (`prompt_withdrawn`) and a request that is
//! still open are not waits. An answer given by approve-everything counts, because the approval
//! did wait that long. Nothing is recorded twice: the figures are read from `events`.
//!
//! The window is the `days` days ending now; the previous window is the same length before it.
//! A request belongs to the window it was asked in.

use std::collections::HashMap;

use rusqlite::params;
use serde::Serialize;

use crate::events::{AgentEvent, SessionStatus};
use crate::store::Store;

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

/// The upper edges of the wait buckets: under 1 min, 1 to 3 min, 3 to 10 min, 10 to 30 min; a
/// last bucket holds 30 min or more.
pub const BUCKET_EDGES_MS: [i64; 4] = [60_000, 180_000, 600_000, 1_800_000];

/// One wait bucket: waits below `max_ms` (and at or above the previous edge); `None` for the last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Bucket {
    pub max_ms: Option<i64>,
    pub count: u64,
}

/// `GET /api/approvals/waits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalWaits {
    /// The window length in days.
    pub days: i64,
    /// Approvals asked in the window and answered.
    pub answered: u64,
    /// The median wait of those, `None` with none.
    pub median_ms: Option<i64>,
    pub prev_answered: u64,
    pub prev_median_ms: Option<i64>,
    pub buckets: Vec<Bucket>,
    /// Requests asked in the window, by the hour of the day at the client's offset.
    pub hours: Vec<u64>,
    /// Approvals open now.
    pub pending: u64,
}

/// One answered approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wait {
    pub asked_at: i64,
    pub waited_ms: i64,
}

/// What one session's events say: the answered waits and when each request was asked.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Paired {
    pub waits: Vec<Wait>,
    pub asked: Vec<i64>,
}

/// Pair the approval events of one session, oldest first (`(at, event)`). A resolution pairs with
/// the open request of the same id; a withdrawal closes it unpaired. A request still open at the
/// end is not a wait. A late answer (after its turn ended) still pairs.
pub fn pair<'a>(events: impl IntoIterator<Item = (i64, &'a AgentEvent)>) -> Paired {
    let mut open: HashMap<&'a str, i64> = HashMap::new();
    let mut out = Paired::default();
    for (at, event) in events {
        match event {
            AgentEvent::ApprovalRequested { approval_id, .. } => {
                open.insert(approval_id.as_str(), at);
                out.asked.push(at);
            }
            AgentEvent::ApprovalResolved { approval_id, .. } => {
                if let Some(asked_at) = open.remove(approval_id.as_str()) {
                    out.waits.push(Wait { asked_at, waited_ms: (at - asked_at).max(0) });
                }
            }
            AgentEvent::PromptWithdrawn { prompt_id } => {
                open.remove(prompt_id.as_str());
            }
            _ => {}
        }
    }
    out
}

/// The median of `waits` (sorted here); for an even count the mean of the two middle values,
/// rounded down. `None` for none.
pub fn median(waits: &mut [i64]) -> Option<i64> {
    if waits.is_empty() {
        return None;
    }
    waits.sort_unstable();
    let n = waits.len();
    Some(if n % 2 == 1 { waits[n / 2] } else { (waits[n / 2 - 1] + waits[n / 2]).div_euclid(2) })
}

/// The waits counted into [`BUCKET_EDGES_MS`] and a last open bucket.
pub fn buckets(waits: &[i64]) -> Vec<Bucket> {
    let mut out: Vec<Bucket> = BUCKET_EDGES_MS.iter().map(|e| Bucket { max_ms: Some(*e), count: 0 }).collect();
    out.push(Bucket { max_ms: None, count: 0 });
    for w in waits {
        let i = BUCKET_EDGES_MS.iter().position(|e| w < e).unwrap_or(BUCKET_EDGES_MS.len());
        out[i].count += 1;
    }
    out
}

/// The hour of the day (0 to 23) of `at_ms` at `tz_offset_min` minutes east of UTC.
pub fn hour_of(at_ms: i64, tz_offset_min: i64) -> usize {
    ((at_ms + tz_offset_min * 60_000).rem_euclid(DAY_MS) / HOUR_MS) as usize
}

/// The figures of [`ApprovalWaits`] from every session's [`Paired`] and the open count.
pub fn summarize(now: i64, days: i64, tz_offset_min: i64, sessions: &[Paired], pending: u64) -> ApprovalWaits {
    let start = now - days * DAY_MS;
    let prev_start = start - days * DAY_MS;
    let mut current: Vec<i64> = Vec::new();
    let mut previous: Vec<i64> = Vec::new();
    let mut hours = vec![0u64; 24];
    for p in sessions {
        for w in &p.waits {
            if (start..=now).contains(&w.asked_at) {
                current.push(w.waited_ms);
            } else if (prev_start..start).contains(&w.asked_at) {
                previous.push(w.waited_ms);
            }
        }
        for at in p.asked.iter().filter(|at| (start..=now).contains(*at)) {
            hours[hour_of(*at, tz_offset_min)] += 1;
        }
    }
    let buckets = buckets(&current);
    ApprovalWaits {
        days,
        answered: current.len() as u64,
        median_ms: median(&mut current),
        prev_answered: previous.len() as u64,
        prev_median_ms: median(&mut previous),
        buckets,
        hours,
        pending,
    }
}

impl Store {
    /// FR-S15 over the `days` days ending at `now` (clamped to 1..=90), optionally of one project.
    pub fn approval_waits(
        &self,
        now: i64,
        days: i64,
        project: Option<&str>,
        tz_offset_min: i64,
    ) -> anyhow::Result<ApprovalWaits> {
        let days = days.clamp(1, 90);
        let since = now - 2 * days * DAY_MS;
        let mut by_session: Vec<(String, Vec<(i64, AgentEvent)>)> = Vec::new();
        {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT e.session_id, e.at, e.event
                 FROM events e JOIN sessions s ON s.id = e.session_id
                 WHERE json_extract(e.event, '$.kind') IN
                       ('approval_requested', 'approval_resolved', 'prompt_withdrawn')
                   AND e.at >= ?1 AND (?2 IS NULL OR s.project = ?2)
                 ORDER BY e.session_id, e.seq",
            )?;
            let rows = stmt.query_map(params![since, project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
            })?;
            for row in rows {
                let (session, at, json) = row?;
                // A row this build cannot read is skipped, not fatal for the whole figure.
                let Ok(event) = serde_json::from_str::<AgentEvent>(&json) else { continue };
                match by_session.last_mut() {
                    Some((s, list)) if *s == session => list.push((at, event)),
                    _ => by_session.push((session, vec![(at, event)])),
                }
            }
        }
        let paired: Vec<Paired> =
            by_session.iter().map(|(_, list)| pair(list.iter().map(|(at, e)| (*at, e)))).collect();
        // Open now: the approvals still unanswered in the current turn of each waiting session.
        let mut pending = 0u64;
        for rec in self.sessions(project)? {
            if rec.status != SessionStatus::WaitingForApproval {
                continue;
            }
            let events = self.current_turn_prompt_events(&rec.id)?;
            let mut open: Vec<&str> = Vec::new();
            for e in &events {
                match e {
                    AgentEvent::ApprovalRequested { approval_id, .. } => open.push(approval_id),
                    AgentEvent::ApprovalResolved { approval_id, .. } => open.retain(|id| *id != approval_id.as_str()),
                    AgentEvent::PromptWithdrawn { prompt_id } => open.retain(|id| *id != prompt_id.as_str()),
                    _ => {}
                }
            }
            pending += open.len() as u64;
        }
        Ok(summarize(now, days, tz_offset_min, &paired, pending))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ApprovalDecision;

    fn req(id: &str) -> AgentEvent {
        AgentEvent::ApprovalRequested { approval_id: id.into(), tool: "Bash".into(), input: serde_json::json!({}), needs_person: false }
    }

    fn res(id: &str) -> AgentEvent {
        AgentEvent::ApprovalResolved { approval_id: id.into(), decision: ApprovalDecision::AllowOnce }
    }

    #[test]
    fn fr_s15_pairs_by_id_and_leaves_out_withdrawn_and_open_requests() {
        let events = [
            (1_000, req("a")),
            (2_000, req("b")),
            (3_000, req("c")),
            (61_000, res("a")),
            (4_000, AgentEvent::PromptWithdrawn { prompt_id: "b".into() }),
            (70_000, res("b")),
            (90_000, AgentEvent::TurnEnded { outcome: crate::events::TurnOutcome::Completed }),
            // A late answer after the turn ended still pairs.
            (95_000, res("c")),
            (99_000, req("d")),
        ];
        let p = pair(events.iter().map(|(at, e)| (*at, e)));
        assert_eq!(p.waits, [Wait { asked_at: 1_000, waited_ms: 60_000 }, Wait { asked_at: 3_000, waited_ms: 92_000 }]);
        assert_eq!(p.asked, [1_000, 2_000, 3_000, 99_000]);
    }

    #[test]
    fn fr_s15_median_of_odd_and_even_counts() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [30, 10, 20]), Some(20));
        assert_eq!(median(&mut [40, 10, 20, 31]), Some(25));
    }

    #[test]
    fn fr_s15_bucket_edges() {
        let b = buckets(&[0, 59_999, 60_000, 179_999, 180_000, 600_000, 1_799_999, 1_800_000, 9_000_000]);
        let counts: Vec<u64> = b.iter().map(|b| b.count).collect();
        assert_eq!(counts, [2, 2, 1, 2, 2]);
        assert_eq!(b.last().unwrap().max_ms, None);
        assert_eq!(b[0].max_ms, Some(60_000));
    }

    #[test]
    fn fr_s15_hour_by_offset() {
        // 2026-11-05 00:30 UTC is 09:30 in Seoul (+540) and 19:30 the day before at -300.
        let at = 1_793_836_800_000 + 30 * 60_000;
        assert_eq!(hour_of(at, 0), 0);
        assert_eq!(hour_of(at, 540), 9);
        assert_eq!(hour_of(at, -300), 19);
    }

    #[test]
    fn fr_s15_current_and_previous_windows() {
        let now = 1_793_880_000_000;
        let day = DAY_MS;
        let s = Paired {
            waits: vec![
                Wait { asked_at: now - day, waited_ms: 120_000 },
                Wait { asked_at: now - 2 * day, waited_ms: 30_000 },
                Wait { asked_at: now - 8 * day, waited_ms: 600_000 },
                Wait { asked_at: now - 20 * day, waited_ms: 1 },
            ],
            asked: vec![now - day, now - 2 * day, now - 3 * day, now - 8 * day],
        };
        let w = summarize(now, 7, 0, &[s], 2);
        assert_eq!((w.answered, w.median_ms), (2, Some(75_000)));
        assert_eq!((w.prev_answered, w.prev_median_ms), (1, Some(600_000)));
        assert_eq!(w.hours.iter().sum::<u64>(), 3, "requests asked in the window, answered or not");
        assert_eq!(w.hours[12], 3);
        assert_eq!(w.buckets.iter().map(|b| b.count).sum::<u64>(), 2);
        assert_eq!(w.pending, 2);
        let empty = summarize(now, 7, 0, &[], 0);
        assert_eq!((empty.answered, empty.median_ms, empty.prev_median_ms), (0, None, None));
        assert_eq!(empty.hours.len(), 24);
    }

    #[test]
    fn fr_s15_store_reads_stored_events_by_project() {
        use crate::agents::AgentKind;
        let store = Store::open_in_memory().unwrap();
        let a = store.create_session("p", AgentKind::Scripted, "/", None, "a").unwrap();
        let b = store.create_session("q", AgentKind::Scripted, "/", None, "b").unwrap();
        store.append(&a.id, &req("x")).unwrap();
        store.append(&a.id, &res("x")).unwrap();
        store.append(&b.id, &req("y")).unwrap();
        let now = 1_793_880_000_000;
        let set = |s: &str, seq: i64, at: i64| {
            store.conn().execute("UPDATE events SET at = ?3 WHERE session_id = ?1 AND seq = ?2", params![s, seq, at]).unwrap();
        };
        set(&a.id, 1, now - 100_000);
        set(&a.id, 2, now - 40_000);
        set(&b.id, 1, now - 1_000);
        let all = store.approval_waits(now, 7, None, 0).unwrap();
        assert_eq!((all.answered, all.median_ms), (1, Some(60_000)));
        assert_eq!(all.pending, 1, "b waits on y");
        assert_eq!(all.hours.iter().sum::<u64>(), 2);
        let p = store.approval_waits(now, 7, Some("p"), 0).unwrap();
        assert_eq!((p.answered, p.pending), (1, 0));
        let q = store.approval_waits(now, 7, Some("q"), 0).unwrap();
        assert_eq!((q.answered, q.pending, q.median_ms), (0, 1, None));
    }
}
