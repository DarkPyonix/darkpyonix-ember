//! The commit a session's folder had checked out when the session started (SPEC FR-L18.14).
//!
//! The 변경 사항 card compares the work tree with this commit, so the agent's own commits stay in
//! the list. A row with no `sha` means the folder was a repository with no commit yet.

use rusqlite::{params, OptionalExtension};

use crate::store::{now_ms, Store};

/// Migration: one start commit per session.
pub const MIGRATION: &str = "
CREATE TABLE session_start_commit (
    session_id   TEXT PRIMARY KEY REFERENCES sessions(id),
    sha          TEXT,
    recorded_at  INTEGER NOT NULL
);
";

/// What is stored for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartCommit {
    /// Nothing yet: the folder was not a repository or the node was not reached.
    Unknown,
    /// The folder was a repository with no commit.
    NoCommit,
    Sha(String),
}

impl Store {
    /// Store the start commit of `session_id` unless one is stored already; answers what is
    /// stored afterwards.
    pub fn record_start_commit(&self, session_id: &str, sha: Option<&str>) -> anyhow::Result<StartCommit> {
        self.conn().execute(
            "INSERT OR IGNORE INTO session_start_commit (session_id, sha, recorded_at) VALUES (?1, ?2, ?3)",
            params![session_id, sha, now_ms()],
        )?;
        self.start_commit(session_id)
    }

    pub fn start_commit(&self, session_id: &str) -> anyhow::Result<StartCommit> {
        let row: Option<Option<String>> = self
            .conn()
            .query_row("SELECT sha FROM session_start_commit WHERE session_id = ?1", params![session_id], |r| r.get(0))
            .optional()?;
        Ok(match row {
            None => StartCommit::Unknown,
            Some(None) => StartCommit::NoCommit,
            Some(Some(sha)) => StartCommit::Sha(sha),
        })
    }
}
