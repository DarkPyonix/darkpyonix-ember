//! A project's agent communication timeline (SPEC FR-L18.5): one lane per session of the project,
//! its activity spans folded from the stored events, and the hand-offs between those sessions,
//! which are the A2A messages one session sent another.
//!
//! Everything here is read from what the server already records: the time of every stored event
//! (`events.at`) and every A2A message (`a2a_messages.created_at`, `delivered_at`). Nothing is
//! estimated; a span still open has no end.

use std::collections::{HashMap, HashSet};

use rusqlite::params;
use serde::Serialize;

use crate::a2a::store::{A2aMessage, A2aStore};
use crate::events::{AgentEvent, SessionStatus, TurnOutcome};
use crate::store::Store;

/// Store migration (FR-L18.5): the timeline reads a session's events from a time onward, so the
/// events of one session are indexed by time and a window read never walks the whole history.
pub const EVENTS_AT_INDEX_MIGRATION: &str = "
CREATE INDEX IF NOT EXISTS idx_events_session_at ON events (session_id, at);
";

/// The window when the client names none: the last 60 minutes.
pub const DEFAULT_WINDOW_MS: i64 = 60 * 60 * 1000;
/// The longest window served: 24 hours.
pub const MAX_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// Spans kept per lane, the most recent.
pub const MAX_SPANS: usize = 500;
/// Hand-offs kept per answer, the most recent.
pub const MAX_HANDOFFS: usize = 500;

/// What a lane was doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanKind {
    /// In a turn, between tool calls and prompts.
    Think,
    /// From a tool call to its last result.
    Tool,
    /// An approval or a question waits for its answer.
    Wait,
    /// The span that was open when the turn failed.
    Fail,
}

/// One stretch of a lane, Unix milliseconds. `end` is `None` while it is still open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Span {
    pub kind: SpanKind,
    pub start: i64,
    pub end: Option<i64>,
}

/// One session of the project.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Lane {
    pub session_id: String,
    pub title: String,
    pub agent: String,
    pub status: SessionStatus,
    /// The project's leader (`leader_session`, FR-L26).
    pub leader: bool,
    /// The session was archived; its lane stays so the history does not vanish.
    pub archived: bool,
    pub spans: Vec<Span>,
}

/// An A2A message from one session of the project to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Handoff {
    pub id: String,
    pub from_session: String,
    pub to_session: String,
    /// When the server stored it.
    pub at: i64,
    /// When it went into the recipient's conversation; `None` while queued.
    pub delivered_at: Option<i64>,
    /// An FR-T8 report the server built.
    pub report: bool,
}

/// `GET /api/projects/{name}/timeline`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Timeline {
    pub project: String,
    pub from: i64,
    pub to: i64,
    pub lanes: Vec<Lane>,
    pub handoffs: Vec<Handoff>,
}

/// The window `[from, now]` for a requested `since`: 60 minutes when absent, never longer than
/// 24 hours, never after `now`.
pub fn window(since: Option<i64>, now: i64) -> (i64, i64) {
    let from = since.unwrap_or(now - DEFAULT_WINDOW_MS).clamp(now - MAX_WINDOW_MS, now);
    (from, now)
}

/// The event kinds the fold reads; the rest (deltas, usage, notices) never change a span.
const SPAN_KINDS: &str = "'user_message', 'system_notice', 'assistant_message', 'tool_call', 'tool_result', \
     'approval_requested', 'approval_resolved', 'question_asked', 'question_answered', 'prompt_withdrawn', \
     'turn_ended'";

/// Folds `(at, event)`, oldest first, into spans.
///
/// A message opens a turn as `think`. A tool call switches to `tool` until its last open call has
/// a result; an approval or question switches to `wait` until every open one is answered or
/// withdrawn. `turn_ended` closes the open span, as `fail` when the turn failed. A span of no
/// length is dropped unless it is a failure.
pub fn fold_spans<'a>(events: impl IntoIterator<Item = (i64, &'a AgentEvent)>) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let mut open: Option<Span> = None;
    let mut tools: Vec<&str> = Vec::new();
    let mut waits: Vec<&str> = Vec::new();

    fn close(spans: &mut Vec<Span>, open: &mut Option<Span>, at: i64, kind: Option<SpanKind>) {
        if let Some(mut s) = open.take() {
            if let Some(k) = kind {
                s.kind = k;
            }
            let end = at.max(s.start);
            if end > s.start || s.kind == SpanKind::Fail {
                spans.push(Span { end: Some(end), ..s });
            }
        }
    }
    fn switch(spans: &mut Vec<Span>, open: &mut Option<Span>, at: i64, kind: SpanKind) {
        if open.is_some_and(|s| s.kind == kind) {
            return;
        }
        close(spans, open, at, None);
        *open = Some(Span { kind, start: at, end: None });
    }

    for (at, event) in events {
        let after = |tools: &Vec<&str>| if tools.is_empty() { SpanKind::Think } else { SpanKind::Tool };
        match event {
            AgentEvent::UserMessage { .. } | AgentEvent::SystemNotice { .. } | AgentEvent::AssistantMessage { .. } => {
                if open.is_none() {
                    open = Some(Span { kind: SpanKind::Think, start: at, end: None });
                }
            }
            AgentEvent::ToolCall { call_id, .. } => {
                tools.push(call_id.as_str());
                if waits.is_empty() {
                    switch(&mut spans, &mut open, at, SpanKind::Tool);
                }
            }
            AgentEvent::ToolResult { call_id, .. } => {
                tools.retain(|c| *c != call_id.as_str());
                if waits.is_empty() {
                    switch(&mut spans, &mut open, at, after(&tools));
                }
            }
            AgentEvent::ApprovalRequested { approval_id: id, .. } | AgentEvent::QuestionAsked { question_id: id, .. } => {
                waits.push(id.as_str());
                switch(&mut spans, &mut open, at, SpanKind::Wait);
            }
            AgentEvent::ApprovalResolved { approval_id: id, .. }
            | AgentEvent::QuestionAnswered { question_id: id, .. }
            | AgentEvent::PromptWithdrawn { prompt_id: id } => {
                let before = waits.len();
                waits.retain(|w| *w != id.as_str());
                if waits.is_empty() && before > 0 {
                    switch(&mut spans, &mut open, at, after(&tools));
                }
            }
            AgentEvent::TurnEnded { outcome } => {
                let kind = (*outcome == TurnOutcome::Failed).then_some(SpanKind::Fail);
                if kind.is_some() && open.is_none() {
                    open = Some(Span { kind: SpanKind::Fail, start: at, end: None });
                }
                close(&mut spans, &mut open, at, kind);
                tools.clear();
                waits.clear();
            }
            _ => {}
        }
    }
    spans.extend(open);
    if spans.len() > MAX_SPANS {
        spans.drain(..spans.len() - MAX_SPANS);
    }
    spans
}

/// The hand-offs among `sessions`, oldest first: messages from one of them to another, not typed
/// by a person in a channel, at or after `from`.
pub fn handoffs(messages: &[A2aMessage], sessions: &HashSet<&str>, from: i64) -> Vec<Handoff> {
    let mut out: Vec<Handoff> = messages
        .iter()
        .filter(|m| m.origin_channel.is_none() && m.created_at >= from)
        .filter(|m| m.from_session != m.to_session)
        .filter(|m| sessions.contains(m.from_session.as_str()) && sessions.contains(m.to_session.as_str()))
        .map(|m| Handoff {
            id: m.id.clone(),
            from_session: m.from_session.clone(),
            to_session: m.to_session.clone(),
            at: m.created_at,
            delivered_at: m.delivered_at,
            report: m.is_report(),
        })
        .collect();
    out.sort_by_key(|h| h.at);
    if out.len() > MAX_HANDOFFS {
        out.drain(..out.len() - MAX_HANDOFFS);
    }
    out
}

impl Store {
    /// The span events of `session_id` stored at or after `from`, oldest first.
    fn span_events(&self, session_id: &str, from: i64) -> anyhow::Result<Vec<(i64, AgentEvent)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT at, event FROM events
             WHERE session_id = ?1 AND at >= ?2 AND json_extract(event, '$.kind') IN ({SPAN_KINDS})
             ORDER BY seq"
        ))?;
        let rows = stmt.query_map(params![session_id, from], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (at, json) = row?;
            if let Ok(event) = serde_json::from_str::<AgentEvent>(&json) {
                out.push((at, event));
            }
        }
        Ok(out)
    }
}

/// The timeline of `project` over `[from, to]`. Lanes are the project's sessions, archived ones
/// included and marked, that have a span or a hand-off in the window: the leader first, then by
/// first activity.
pub fn timeline(store: &Store, a2a: &A2aStore, project: &str, from: i64, to: i64) -> anyhow::Result<Timeline> {
    let leader = store.project(project)?.and_then(|p| p.leader_session);
    let sessions = store.sessions(Some(project))?;
    let ids: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let handoffs = handoffs(&a2a.messages_since(from)?, &ids, from);

    let mut first_handoff: HashMap<&str, i64> = HashMap::new();
    for h in &handoffs {
        for id in [h.from_session.as_str(), h.to_session.as_str()] {
            first_handoff.entry(id).or_insert(h.at);
        }
    }
    let mut lanes: Vec<(i64, Lane)> = Vec::new();
    for s in &sessions {
        let events = store.span_events(&s.id, from)?;
        let spans = fold_spans(events.iter().map(|(at, e)| (*at, e)));
        let first_span = spans.first().map(|sp| sp.start);
        let first = match (first_span, first_handoff.get(s.id.as_str()).copied()) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => continue,
        };
        lanes.push((
            first,
            Lane {
                session_id: s.id.clone(),
                title: s.title.clone(),
                agent: s.agent.as_str().to_string(),
                status: s.status,
                leader: leader.as_deref() == Some(s.id.as_str()),
                archived: s.archived,
                spans,
            },
        ));
    }
    lanes.sort_by(|(a_at, a), (b_at, b)| b.leader.cmp(&a.leader).then(a_at.cmp(b_at)).then(a.session_id.cmp(&b.session_id)));
    Ok(Timeline { project: project.to_string(), from, to, lanes: lanes.into_iter().map(|(_, l)| l).collect(), handoffs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ApprovalDecision;

    fn msg(text: &str) -> AgentEvent {
        AgentEvent::UserMessage { text: text.into() }
    }
    fn call(id: &str) -> AgentEvent {
        AgentEvent::ToolCall { call_id: id.into(), name: "Bash".into(), input: serde_json::Value::Null }
    }
    fn result(id: &str) -> AgentEvent {
        AgentEvent::ToolResult { call_id: id.into(), output: String::new(), is_error: false }
    }
    fn ended(outcome: TurnOutcome) -> AgentEvent {
        AgentEvent::TurnEnded { outcome }
    }
    fn span(kind: SpanKind, start: i64, end: Option<i64>) -> Span {
        Span { kind, start, end }
    }
    fn fold(events: &[(i64, AgentEvent)]) -> Vec<Span> {
        fold_spans(events.iter().map(|(at, e)| (*at, e)))
    }

    #[test]
    fn fr_l18_5_a_turn_folds_into_think_tool_think() {
        let events = [(10, msg("go")), (12, call("a")), (15, result("a")), (20, ended(TurnOutcome::Completed))];
        assert_eq!(
            fold(&events),
            vec![span(SpanKind::Think, 10, Some(12)), span(SpanKind::Tool, 12, Some(15)), span(SpanKind::Think, 15, Some(20))]
        );
    }

    #[test]
    fn fr_l18_5_overlapping_tools_are_one_tool_span() {
        let events = [(1, msg("go")), (2, call("a")), (3, call("b")), (4, result("a")), (6, result("b")), (7, ended(TurnOutcome::Completed))];
        assert_eq!(
            fold(&events),
            vec![span(SpanKind::Think, 1, Some(2)), span(SpanKind::Tool, 2, Some(6)), span(SpanKind::Think, 6, Some(7))]
        );
    }

    #[test]
    fn fr_l18_5_an_approval_is_a_wait_until_answered() {
        let events = [
            (1, msg("go")),
            (2, call("a")),
            (3, AgentEvent::ApprovalRequested { approval_id: "p".into(), tool: "Bash".into(), input: serde_json::Value::Null, needs_person: false, no_allow_once: false }),
            (9, AgentEvent::ApprovalResolved { approval_id: "p".into(), decision: ApprovalDecision::AllowOnce, by_person: true }),
            (11, result("a")),
            (12, ended(TurnOutcome::Completed)),
        ];
        assert_eq!(
            fold(&events),
            vec![
                span(SpanKind::Think, 1, Some(2)),
                span(SpanKind::Tool, 2, Some(3)),
                span(SpanKind::Wait, 3, Some(9)),
                span(SpanKind::Tool, 9, Some(11)),
                span(SpanKind::Think, 11, Some(12)),
            ]
        );
        let withdrawn = [
            (1, msg("go")),
            (2, AgentEvent::QuestionAsked { question_id: "q".into(), questions: vec![] }),
            (5, AgentEvent::PromptWithdrawn { prompt_id: "q".into() }),
            (6, ended(TurnOutcome::Completed)),
        ];
        assert_eq!(
            fold(&withdrawn),
            vec![span(SpanKind::Think, 1, Some(2)), span(SpanKind::Wait, 2, Some(5)), span(SpanKind::Think, 5, Some(6))]
        );
    }

    #[test]
    fn fr_l18_5_a_failed_turn_marks_the_open_span_failed() {
        let events = [(1, msg("go")), (2, call("a")), (4, ended(TurnOutcome::Failed))];
        assert_eq!(fold(&events), vec![span(SpanKind::Think, 1, Some(2)), span(SpanKind::Fail, 2, Some(4))]);
        // A failure with nothing open is still drawn, as a point.
        assert_eq!(fold(&[(7, ended(TurnOutcome::Failed))]), vec![span(SpanKind::Fail, 7, Some(7))]);
    }

    #[test]
    fn fr_l18_5_a_running_turn_leaves_its_span_open_and_empty_spans_go() {
        let events = [(1, msg("go")), (1, call("a"))];
        assert_eq!(fold(&events), vec![span(SpanKind::Tool, 1, None)], "the zero-length think is dropped");
        assert_eq!(fold(&[(3, ended(TurnOutcome::Completed))]), vec![], "an end with nothing open draws nothing");
    }

    #[test]
    fn fr_l18_5_window_defaults_to_an_hour_and_caps_at_a_day() {
        let now = 100 * MAX_WINDOW_MS;
        assert_eq!(window(None, now), (now - DEFAULT_WINDOW_MS, now));
        assert_eq!(window(Some(0), now), (now - MAX_WINDOW_MS, now));
        assert_eq!(window(Some(now + 5), now), (now, now));
        assert_eq!(window(Some(now - 10), now), (now - 10, now));
    }

    fn a2a(id: &str, from: &str, to: &str, at: i64, channel: Option<&str>) -> A2aMessage {
        A2aMessage {
            id: id.into(),
            from_session: from.into(),
            to_session: to.into(),
            reply_to: None,
            text: "x".into(),
            created_at: at,
            delivered_at: Some(at + 1),
            origin_channel: channel.map(str::to_string),
            origin_label: None,
            origin_guest_until: None,
            kind: None,
        }
    }

    #[test]
    fn fr_l18_5_handoffs_are_messages_between_the_projects_sessions() {
        let ids: HashSet<&str> = ["lead", "dev"].into_iter().collect();
        let msgs = [
            a2a("m2", "dev", "lead", 30, None),
            a2a("m1", "lead", "dev", 20, None),
            a2a("old", "lead", "dev", 5, None),
            a2a("other", "lead", "elsewhere", 25, None),
            a2a("person", "channel:c1", "dev", 26, Some("c1")),
        ];
        let h = handoffs(&msgs, &ids, 10);
        assert_eq!(h.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["m1", "m2"]);
        assert_eq!((h[0].from_session.as_str(), h[0].to_session.as_str(), h[0].at, h[0].delivered_at), ("lead", "dev", 20, Some(21)));
        assert!(!h[0].report);
    }
}
