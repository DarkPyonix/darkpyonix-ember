//! A session's latest activity for the member rows (SPEC FR-S17): the pending approval's request
//! line while one is open in the current turn, else a preview of the last message (the person's
//! or the agent's), with the time of its event. Read from the stored events, and pushed with each
//! session event that can change it ([`crate::session::Push::Event`]'s `activity`).

use rusqlite::params;
use serde::Serialize;

use crate::events::AgentEvent;
use crate::store::Store;

/// The longest preview, in characters; a longer text is cut and ends with `...`.
pub const PREVIEW_CHARS: usize = 120;

/// What the activity is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// An approval is waiting; `text` is its request line.
    Approval,
    /// The person's last message.
    UserMessage,
    /// The agent's last message.
    AgentMessage,
}

/// One session's latest activity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionActivity {
    pub session_id: String,
    pub kind: ActivityKind,
    pub text: String,
    /// When the event was stored, Unix milliseconds.
    pub at: i64,
}

/// `text` on one line (whitespace runs become one space), cut to [`PREVIEW_CHARS`].
pub fn preview(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= PREVIEW_CHARS {
        return flat;
    }
    let cut: String = flat.chars().take(PREVIEW_CHARS - 3).collect();
    format!("{}...", cut.trim_end())
}

/// The request line of an approval: the command for a shell tool (`input.command`), the tool and
/// its path for a file tool (`input.file_path` or `input.path`), else the tool's name.
pub fn request_line(tool: &str, input: &serde_json::Value) -> String {
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).filter(|v| !v.trim().is_empty());
    let line = if let Some(cmd) = s("command") {
        cmd.to_string()
    } else if let Some(path) = s("file_path").or_else(|| s("path")) {
        format!("{tool} {path}")
    } else {
        tool.to_string()
    };
    preview(&line)
}

/// Whether `event` can change a session's activity, so its push carries the new one.
pub fn changes_activity(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::UserMessage { .. }
            | AgentEvent::AssistantMessage { .. }
            | AgentEvent::ApprovalRequested { .. }
            | AgentEvent::ApprovalResolved { .. }
            | AgentEvent::PromptWithdrawn { .. }
            | AgentEvent::TurnEnded { .. }
    )
}

/// The activity from `events` (newest first, `(at, event)`): the newest approval of the current
/// turn (before the newest `turn_ended`) that is neither resolved nor withdrawn, else the newest
/// message.
pub fn pick<'a>(session_id: &str, newest_first: impl IntoIterator<Item = (i64, &'a AgentEvent)>) -> Option<SessionActivity> {
    let mut closed: Vec<&str> = Vec::new();
    let mut in_turn = true;
    let mut message: Option<SessionActivity> = None;
    let make = |kind, text: String, at| SessionActivity { session_id: session_id.to_string(), kind, text, at };
    for (at, event) in newest_first {
        match event {
            AgentEvent::TurnEnded { .. } => in_turn = false,
            AgentEvent::ApprovalResolved { approval_id, .. } => closed.push(approval_id),
            AgentEvent::PromptWithdrawn { prompt_id } => closed.push(prompt_id),
            AgentEvent::ApprovalRequested { approval_id, tool, input, .. } if in_turn && !closed.contains(&approval_id.as_str()) => {
                return Some(make(ActivityKind::Approval, request_line(tool, input), at));
            }
            AgentEvent::UserMessage { text } if message.is_none() => message = Some(make(ActivityKind::UserMessage, preview(text), at)),
            AgentEvent::AssistantMessage { text } if message.is_none() => {
                message = Some(make(ActivityKind::AgentMessage, preview(text), at))
            }
            _ => {}
        }
        // Past the current turn with a message in hand: nothing older can win.
        if !in_turn && message.is_some() {
            break;
        }
    }
    message
}

impl Store {
    /// The latest activity of `session_id`; `None` without any message or approval.
    pub fn session_activity(&self, session_id: &str) -> anyhow::Result<Option<SessionActivity>> {
        let mut events: Vec<(i64, AgentEvent)> = Vec::new();
        {
            let conn = self.conn();
            // Newest first; a turn's approvals and its last message are near the end.
            let mut stmt = conn.prepare(
                "SELECT at, event FROM events
                 WHERE session_id = ?1 AND json_extract(event, '$.kind') IN
                       ('user_message', 'assistant_message', 'approval_requested', 'approval_resolved',
                        'prompt_withdrawn', 'turn_ended')
                 ORDER BY seq DESC LIMIT 500",
            )?;
            let rows = stmt.query_map(params![session_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (at, json) = row?;
                if let Ok(event) = serde_json::from_str::<AgentEvent>(&json) {
                    events.push((at, event));
                }
            }
        }
        Ok(pick(session_id, events.iter().map(|(at, e)| (*at, e))))
    }

    /// The latest activity of every session (of `project` when given) that has one.
    pub fn activities(&self, project: Option<&str>) -> anyhow::Result<Vec<SessionActivity>> {
        let mut out = Vec::new();
        for rec in self.sessions(project)? {
            if let Some(a) = self.session_activity(&rec.id)? {
                out.push(a);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{ApprovalDecision, TurnOutcome};
    use serde_json::json;

    fn req(id: &str, tool: &str, input: serde_json::Value) -> AgentEvent {
        AgentEvent::ApprovalRequested { approval_id: id.into(), tool: tool.into(), input, needs_person: false, no_allow_once: false }
    }

    fn pick_from(events: &[(i64, AgentEvent)]) -> Option<SessionActivity> {
        // `events` oldest first, as stored.
        pick("s", events.iter().rev().map(|(at, e)| (*at, e)))
    }

    #[test]
    fn fr_s17_an_open_approval_wins_with_its_request_line() {
        let events = [
            (1, AgentEvent::UserMessage { text: "fix the build".into() }),
            (2, AgentEvent::AssistantMessage { text: "running it".into() }),
            (3, req("a1", "Bash", json!({"command": "cargo   test\n--locked"}))),
        ];
        let a = pick_from(&events).unwrap();
        assert_eq!((a.kind, a.text.as_str(), a.at), (ActivityKind::Approval, "cargo test --locked", 3));
    }

    #[test]
    fn fr_s17_a_resolved_or_withdrawn_approval_gives_way_to_the_last_message() {
        let mut events = vec![
            (1, AgentEvent::UserMessage { text: "fix it".into() }),
            (2, req("a1", "Edit", json!({"file_path": "/w/src/main.rs"}))),
            (3, AgentEvent::ApprovalResolved { approval_id: "a1".into(), decision: ApprovalDecision::AllowOnce, by_person: true }),
        ];
        let a = pick_from(&events).unwrap();
        assert_eq!((a.kind, a.text.as_str(), a.at), (ActivityKind::UserMessage, "fix it", 1));
        events.push((4, req("a2", "Write", json!({"path": "/w/x"}))));
        assert_eq!(pick_from(&events).unwrap().text, "Write /w/x");
        events.push((5, AgentEvent::PromptWithdrawn { prompt_id: "a2".into() }));
        events.push((6, AgentEvent::AssistantMessage { text: "done".into() }));
        let a = pick_from(&events).unwrap();
        assert_eq!((a.kind, a.text.as_str()), (ActivityKind::AgentMessage, "done"));
    }

    #[test]
    fn fr_s17_an_approval_of_an_ended_turn_is_not_pending() {
        let events = [
            (1, AgentEvent::AssistantMessage { text: "hi".into() }),
            (2, req("a1", "Bash", json!({"command": "ls"}))),
            (3, AgentEvent::TurnEnded { outcome: TurnOutcome::Interrupted }),
        ];
        assert_eq!(pick_from(&events).unwrap().kind, ActivityKind::AgentMessage);
        assert_eq!(pick_from(&[]), None);
    }

    #[test]
    fn fr_s17_preview_is_one_line_and_cut() {
        assert_eq!(preview("a\n\n  b\tc"), "a b c");
        let long = "x".repeat(300);
        let p = preview(&long);
        assert_eq!(p.chars().count(), PREVIEW_CHARS);
        assert!(p.ends_with("..."));
        assert_eq!(preview(&"가".repeat(200)).chars().count(), PREVIEW_CHARS);
        assert_eq!(request_line("WebFetch", &json!({"url": "https://x"})), "WebFetch");
    }

    #[test]
    fn fr_s17_store_reads_the_latest_activity_per_session() {
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "t").unwrap();
        let quiet = store.create_session("p", crate::agents::AgentKind::Scripted, "/", None, "q").unwrap();
        store.append(&s.id, &AgentEvent::UserMessage { text: "hello".into() }).unwrap();
        store.append(&s.id, &req("a1", "Bash", json!({"command": "rm -rf build"}))).unwrap();
        let a = store.session_activity(&s.id).unwrap().unwrap();
        assert_eq!((a.kind, a.text.as_str()), (ActivityKind::Approval, "rm -rf build"));
        assert_eq!(store.session_activity(&quiet.id).unwrap(), None);
        let all = store.activities(Some("p")).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].session_id, s.id);
    }
}
