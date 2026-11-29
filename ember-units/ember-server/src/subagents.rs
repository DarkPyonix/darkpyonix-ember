//! A session's sub-agent threads (SPEC FR-S16), folded from its stored `sub_agent` events.
//!
//! The harness reports a thread when it starts (with its type and description) and each time its
//! status changes. [`fold`] keeps one [`Thread`] per `task_id` in the order they started; an
//! update for a thread that never started is ignored. Claude Code is the only harness whose
//! adapter reports sub-agents today, so `supported` is false for every other one and the client
//! says so instead of drawing an empty tree.

use rusqlite::params;
use serde::Serialize;

use crate::agents::AgentKind;
use crate::events::AgentEvent;
use crate::store::Store;

/// One sub-agent thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Thread {
    pub task_id: String,
    /// The tool call that started it.
    pub call_id: Option<String>,
    /// The harness's sub-agent type (`general-purpose`, `Explore`, ...).
    pub agent_type: Option<String>,
    /// What the thread was asked to do.
    pub description: Option<String>,
    /// The harness's latest word for it (`running`, `completed`, `failed`, ...).
    pub status: String,
    pub started_at: i64,
    pub updated_at: i64,
}

/// `GET /api/sessions/{id}/subagents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubAgents {
    pub session_id: String,
    /// The session's harness reports sub-agents.
    pub supported: bool,
    pub threads: Vec<Thread>,
}

/// Whether the adapter of `agent` reports sub-agent threads.
pub fn reports_sub_agents(agent: AgentKind) -> bool {
    matches!(agent, AgentKind::ClaudeCode)
}

/// One thread per `task_id`, in the order they started, from `(at, event)` oldest first.
pub fn fold<'a>(events: impl IntoIterator<Item = (i64, &'a AgentEvent)>) -> Vec<Thread> {
    let mut threads: Vec<Thread> = Vec::new();
    for (at, event) in events {
        let AgentEvent::SubAgent { task_id, call_id, agent_type, description, status } = event else {
            continue;
        };
        match threads.iter_mut().find(|t| t.task_id == *task_id) {
            Some(t) => {
                t.status = status.clone();
                t.updated_at = at;
                if t.call_id.is_none() {
                    t.call_id = call_id.clone();
                }
            }
            // Only a start names the thread's type; an update for an unknown thread is dropped.
            None if agent_type.is_some() => threads.push(Thread {
                task_id: task_id.clone(),
                call_id: call_id.clone(),
                agent_type: agent_type.clone(),
                description: description.clone(),
                status: status.clone(),
                started_at: at,
                updated_at: at,
            }),
            None => {}
        }
    }
    threads
}

impl Store {
    /// The sub-agent threads of `session_id`; `None` when the session does not exist.
    pub fn subagents(&self, session_id: &str) -> anyhow::Result<Option<SubAgents>> {
        let Some(rec) = self.session(session_id)? else {
            return Ok(None);
        };
        let mut events: Vec<(i64, AgentEvent)> = Vec::new();
        {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT at, event FROM events
                 WHERE session_id = ?1 AND json_extract(event, '$.kind') = 'sub_agent' ORDER BY seq",
            )?;
            let rows = stmt.query_map(params![session_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (at, json) = row?;
                if let Ok(event) = serde_json::from_str::<AgentEvent>(&json) {
                    events.push((at, event));
                }
            }
        }
        Ok(Some(SubAgents {
            session_id: rec.id,
            supported: reports_sub_agents(rec.agent),
            threads: fold(events.iter().map(|(at, e)| (*at, e))),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(task: &str, agent_type: Option<&str>, status: &str) -> AgentEvent {
        AgentEvent::SubAgent {
            task_id: task.into(),
            call_id: agent_type.map(|_| format!("call-{task}")),
            agent_type: agent_type.map(str::to_string),
            description: agent_type.map(|t| format!("{t} work")),
            status: status.into(),
        }
    }

    #[test]
    fn fr_s16_fold_keeps_one_thread_per_task_in_start_order() {
        let events = [
            (1, sub("a", Some("Explore"), "running")),
            (2, sub("b", Some("general-purpose"), "running")),
            (3, AgentEvent::Notice { message: "x".into() }),
            (4, sub("a", None, "completed")),
            (5, sub("ghost", None, "completed")),
            (6, sub("b", None, "failed")),
        ];
        let t = fold(events.iter().map(|(at, e)| (*at, e)));
        assert_eq!(t.len(), 2, "an update for a thread that never started is dropped");
        assert_eq!((t[0].task_id.as_str(), t[0].status.as_str(), t[0].started_at, t[0].updated_at), ("a", "completed", 1, 4));
        assert_eq!(t[0].agent_type.as_deref(), Some("Explore"));
        assert_eq!(t[0].description.as_deref(), Some("Explore work"));
        assert_eq!(t[0].call_id.as_deref(), Some("call-a"));
        assert_eq!((t[1].task_id.as_str(), t[1].status.as_str()), ("b", "failed"));
    }

    #[test]
    fn fr_s16_only_claude_code_reports_sub_agents() {
        assert!(reports_sub_agents(AgentKind::ClaudeCode));
        assert!(!reports_sub_agents(AgentKind::Codex));
        assert!(!reports_sub_agents(AgentKind::Antigravity));
        assert!(!reports_sub_agents(AgentKind::Scripted));
    }

    #[test]
    fn fr_s16_store_reads_a_sessions_threads() {
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("p", AgentKind::ClaudeCode, "/", None, "t").unwrap();
        store.append(&s.id, &sub("a", Some("Explore"), "running")).unwrap();
        store.append(&s.id, &AgentEvent::AssistantMessage { text: "hi".into() }).unwrap();
        store.append(&s.id, &sub("a", None, "completed")).unwrap();
        let got = store.subagents(&s.id).unwrap().unwrap();
        assert!(got.supported);
        assert_eq!(got.threads.len(), 1);
        assert_eq!(got.threads[0].status, "completed");
        assert_eq!(store.subagents("nope").unwrap(), None);
        // A sub-agent event leaves the session status alone.
        assert_eq!(store.session(&s.id).unwrap().unwrap().status, crate::events::SessionStatus::Idle);
    }
}
