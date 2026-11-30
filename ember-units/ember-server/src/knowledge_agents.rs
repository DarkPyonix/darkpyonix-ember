//! Agents made from a 지식 conversation (SPEC FR-S19 (3), FR-L42; INTENT D59).
//!
//! 에이전트 만들기 on a 지식 conversation creates an agent profile in its project: a name and
//! instructions the person edits, the harness of the conversation, and the conversation itself as
//! the agent's reference. Each press makes another profile, and the conversation lists them.
//!
//! This is its own table, not a row of `agent_profiles` (FR-L20d): that table is an account bundle
//! the router follows (`profiles::effective` takes a harness's first profile), so an agent with
//! instructions there would change which account every new session uses.
//!
//! The reference is the whole conversation (user and assistant messages), written to a reference
//! file at every start of a session of the agent ([`prepare_reference`]); the agent's instructions
//! name the file.

use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::events::AgentEvent;
use crate::store::{now_ms, ChatMode, Store};

/// Store migration (appended to `store::MIGRATIONS`).
pub const MIGRATION: &str = "
CREATE TABLE knowledge_agents (
    id             TEXT PRIMARY KEY,
    project        TEXT NOT NULL,
    source_session TEXT NOT NULL,
    name           TEXT NOT NULL,
    instructions   TEXT NOT NULL,
    harness        TEXT NOT NULL,
    created_ms     INTEGER NOT NULL
);
CREATE INDEX idx_knowledge_agents_source ON knowledge_agents (source_session, created_ms);
CREATE TABLE session_knowledge_agent (
    session_id TEXT PRIMARY KEY,
    agent_id   TEXT NOT NULL
);
";

pub const NAME_MAX: usize = 80;
pub const INSTRUCTIONS_MAX: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KnowledgeAgent {
    pub id: String,
    pub project: String,
    /// The 지식 conversation it was made from.
    pub source_session: String,
    pub name: String,
    pub instructions: String,
    /// The harness of the source conversation; sessions of this agent run on it.
    pub harness: String,
    pub created_ms: i64,
    /// The title of the source conversation, to show where the agent came from.
    pub source_title: String,
}

#[derive(Debug, thiserror::Error)]
pub enum MakeError {
    #[error("session {0} not found")]
    NotFound(String),
    #[error("only a 지식 conversation makes agents")]
    NotKnowledge,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

const COLUMNS: &str = "id, project, source_session, name, instructions, harness, created_ms, COALESCE((SELECT title FROM sessions WHERE sessions.id = knowledge_agents.source_session), '')";
const INSERT_COLUMNS: &str = "id, project, source_session, name, instructions, harness, created_ms";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<KnowledgeAgent> {
    Ok(KnowledgeAgent {
        id: r.get(0)?,
        project: r.get(1)?,
        source_session: r.get(2)?,
        name: r.get(3)?,
        instructions: r.get(4)?,
        harness: r.get(5)?,
        created_ms: r.get(6)?,
        source_title: r.get(7)?,
    })
}

/// Make an agent from the 지식 conversation `source`.
pub fn make(store: &Store, source: &str, name: &str, instructions: &str) -> Result<KnowledgeAgent, MakeError> {
    let rec = store.session(source)?.ok_or_else(|| MakeError::NotFound(source.into()))?;
    if rec.chat_mode != ChatMode::Knowledge {
        return Err(MakeError::NotKnowledge);
    }
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(MakeError::Invalid(format!("name must be 1 to {NAME_MAX} characters without control characters")));
    }
    if instructions.chars().count() > INSTRUCTIONS_MAX {
        return Err(MakeError::Invalid(format!("instructions must be at most {INSTRUCTIONS_MAX} characters")));
    }
    let agent = KnowledgeAgent {
        id: uuid::Uuid::new_v4().to_string(),
        project: rec.project,
        source_session: rec.id,
        name: name.to_string(),
        instructions: instructions.to_string(),
        harness: rec.agent.as_str().to_string(),
        created_ms: now_ms(),
        source_title: rec.title,
    };
    store
        .conn()
        .execute(
            &format!("INSERT INTO knowledge_agents ({INSERT_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"),
            params![agent.id, agent.project, agent.source_session, agent.name, agent.instructions, agent.harness, agent.created_ms],
        )
        .map_err(anyhow::Error::from)?;
    Ok(agent)
}

/// The agents made from `source`, in creation order.
pub fn of_conversation(store: &Store, source: &str) -> anyhow::Result<Vec<KnowledgeAgent>> {
    let conn = store.conn();
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM knowledge_agents WHERE source_session = ?1 ORDER BY created_ms, rowid"
    ))?;
    let rows = stmt.query_map(params![source], row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The made agents of `project` (every project when `None`), in creation order: what the project
/// screen and the Agents screen list (FR-S19 (3)).
pub fn listed(store: &Store, project: Option<&str>) -> anyhow::Result<Vec<KnowledgeAgent>> {
    let conn = store.conn();
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM knowledge_agents WHERE (?1 IS NULL OR project = ?1) ORDER BY created_ms, rowid"
    ))?;
    let rows = stmt.query_map(params![project], row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn get(store: &Store, id: &str) -> anyhow::Result<Option<KnowledgeAgent>> {
    Ok(store
        .conn()
        .query_row(&format!("SELECT {COLUMNS} FROM knowledge_agents WHERE id = ?1"), params![id], row)
        .optional()?)
}

/// Record that `session` was started with `agent`.
pub fn link_session(store: &Store, session: &str, agent: &str) -> anyhow::Result<()> {
    store.conn().execute(
        "INSERT OR REPLACE INTO session_knowledge_agent (session_id, agent_id) VALUES (?1, ?2)",
        params![session, agent],
    )?;
    Ok(())
}

/// The agent `session` was started with, if any.
pub fn of_session(store: &Store, session: &str) -> anyhow::Result<Option<KnowledgeAgent>> {
    let id: Option<String> = store
        .conn()
        .query_row("SELECT agent_id FROM session_knowledge_agent WHERE session_id = ?1", params![session], |r| r.get(0))
        .optional()?;
    match id {
        Some(id) => get(store, &id),
        None => Ok(None),
    }
}

/// The conversation as plain text: all of its user and assistant messages, whole.
pub fn transcript_text(store: &Store, source: &str) -> anyhow::Result<String> {
    let parts: Vec<String> = store
        .events_after(source, 0)?
        .into_iter()
        .filter_map(|e| match e.event {
            AgentEvent::UserMessage { text } => Some(format!("User: {text}")),
            AgentEvent::AssistantMessage { text } => Some(format!("Assistant: {text}")),
            _ => None,
        })
        .collect();
    Ok(parts.join("\n\n"))
}

/// Where the reference file of `session` is written under `dir`.
pub fn reference_path(dir: &Path, session: &str) -> PathBuf {
    dir.join(session).join("knowledge.md")
}

/// At a session start: write the whole 지식 conversation of the session's agent to its reference
/// file under `dir` (regenerated every start, so messages added since are in it) and give back
/// the instructions that name the file. `None` for a session with no agent.
pub fn prepare_reference(store: &Store, session: &str, dir: &Path) -> anyhow::Result<Option<String>> {
    let Some(agent) = of_session(store, session)? else { return Ok(None) };
    let title = store.session(&agent.source_session)?.map(|r| r.title).unwrap_or_default();
    let path = reference_path(dir, session);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, transcript_text(store, &agent.source_session)?)?;
    let mut out = String::new();
    if !agent.instructions.trim().is_empty() {
        out.push_str(agent.instructions.trim());
        out.push_str("\n\n");
    }
    out.push_str(&format!(
        "Reference: the 지식 conversation \"{title}\" of this project is written, whole, in the file {}. Read it as background knowledge and answer from it where it applies. The file is regenerated every time this agent starts.",
        path.display()
    ));
    Ok(Some(out))
}
