//! Pull requests a session made through the git relay (SPEC FR-L18.13).
//!
//! The relay's `pr/create` (FR-G12) called with `?session=<id>` records the pull request the
//! node created, when the node answers success. The 결과물 card reads these rows when the server
//! has no GitHub connection; nothing is guessed from tool-call text or terminal output.

use rusqlite::params;
use serde::Serialize;

use crate::store::{now_ms, Store};

/// Migration: the pull requests each session made through the relay.
pub const MIGRATION: &str = "
CREATE TABLE session_prs (
    session_id  TEXT NOT NULL REFERENCES sessions(id),
    number      INTEGER NOT NULL,
    title       TEXT NOT NULL,
    url         TEXT NOT NULL,
    head        TEXT,
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (session_id, number)
);
";

/// One pull request a session made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionPr {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub head: Option<String>,
    pub created_at: i64,
}

impl Store {
    /// Record a pull request `session_id` made; a second record of the same number replaces it.
    pub fn record_session_pr(&self, session_id: &str, number: u64, title: &str, url: &str, head: Option<&str>) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO session_prs (session_id, number, title, url, head, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, number as i64, title, url, head, now_ms()],
        )?;
        Ok(())
    }

    /// The pull requests `session_id` made through the relay, newest first.
    pub fn session_prs(&self, session_id: &str) -> anyhow::Result<Vec<SessionPr>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT number, title, url, head, created_at FROM session_prs
             WHERE session_id = ?1 ORDER BY created_at DESC, number DESC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(SessionPr {
                number: r.get::<_, i64>(0)? as u64,
                title: r.get(1)?,
                url: r.get(2)?,
                head: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
