//! A session's context use (SPEC FR-L18.7), from the newest `context` event its adapter stored.
//!
//! Only an adapter whose harness reports both the tokens in the context and the model's window
//! emits [`AgentEvent::Context`]: Claude Code (the `result` line's last `usage.iterations` entry
//! and `modelUsage.<model>.contextWindow`) and Codex (`thread/tokenUsage/updated`'s
//! `last.totalTokens` and `modelContextWindow`). Every other harness answers `supported: false`;
//! nothing is estimated.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::agents::AgentKind;
use crate::events::AgentEvent;
use crate::store::Store;

/// One part of the context, when a harness reports the split. No harness does today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextItem {
    pub name: String,
    pub tokens: u64,
}

/// `GET /api/sessions/{id}/context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionContext {
    pub session_id: String,
    pub supported: bool,
    /// `harness` (the harness does not report it) or `not_reported_yet`; absent when supported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub items: Vec<ContextItem>,
    /// Unix milliseconds of the report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_at: Option<i64>,
}

/// Whether the adapter of `agent` reports context use.
pub fn reports_context(agent: AgentKind) -> bool {
    matches!(agent, AgentKind::ClaudeCode | AgentKind::Codex)
}

impl Store {
    /// The context use of `session_id`; `None` when the session does not exist.
    pub fn session_context(&self, session_id: &str) -> anyhow::Result<Option<SessionContext>> {
        let Some(rec) = self.session(session_id)? else {
            return Ok(None);
        };
        let unsupported = |reason| SessionContext {
            session_id: rec.id.clone(),
            supported: false,
            reason: Some(reason),
            used_tokens: None,
            window_tokens: None,
            model: None,
            items: Vec::new(),
            reported_at: None,
        };
        if !reports_context(rec.agent) {
            return Ok(Some(unsupported("harness")));
        }
        let newest: Option<(i64, String)> = self
            .conn()
            .query_row(
                "SELECT at, event FROM events
                 WHERE session_id = ?1 AND json_extract(event, '$.kind') = 'context'
                 ORDER BY seq DESC LIMIT 1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let report = newest.and_then(|(at, json)| match serde_json::from_str::<AgentEvent>(&json) {
            Ok(AgentEvent::Context { used_tokens, window_tokens, model }) => Some((at, used_tokens, window_tokens, model)),
            _ => None,
        });
        Ok(Some(match report {
            Some((at, used, window, model)) => SessionContext {
                session_id: rec.id.clone(),
                supported: true,
                reason: None,
                used_tokens: Some(used),
                window_tokens: Some(window),
                model,
                items: Vec::new(),
                reported_at: Some(at),
            },
            None => unsupported("not_reported_yet"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l18_7_acp_and_antigravity_report_no_context() {
        assert!(reports_context(AgentKind::ClaudeCode));
        assert!(reports_context(AgentKind::Codex));
        assert!(!reports_context(AgentKind::Antigravity));
        assert!(!reports_context(AgentKind::Scripted));
        assert!(!reports_context(AgentKind::from_stored("some-acp-agent").unwrap()));
    }
}
