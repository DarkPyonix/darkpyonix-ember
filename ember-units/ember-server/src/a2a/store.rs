//! A2A tables (SPEC FR-T2, FR-T4–FR-T6): runtime tokens, the durable message queue and the
//! on/off switches; and the node jobs started for sessions, whose end is reported through that
//! queue (FR-X4).
//!
//! They live in the same SQLite file as the session store but on their own connection, so the
//! session schema is untouched. Message rows double as the sliding-window history for loop
//! protection, so the limits also survive a restart.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// `origin_channel` and `origin_label` of `a2a_messages` mark a message that a person typed in a
/// channel (FR-T12): `from_session` then holds `channel:<channel id>`, which is never a session id.
///
/// `origin_guest_until` marks the message as a guest's (FR-T17): the guest's allowance end in Unix
/// milliseconds, with `origin_label` holding the guest's display name.
///
/// `kind` is `report` for an FR-T8 report the server built (#995) and `job` for the report of a node
/// job's end (FR-X4); `NULL` for every other message.
const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS a2a_messages (
    id                  TEXT PRIMARY KEY,
    from_session        TEXT NOT NULL,
    to_session          TEXT NOT NULL,
    reply_to            TEXT,
    text                TEXT NOT NULL,
    created_at          INTEGER NOT NULL,
    delivered_at        INTEGER,
    origin_channel      TEXT,
    origin_label        TEXT,
    origin_guest_until  INTEGER,
    kind                TEXT
);
CREATE INDEX IF NOT EXISTS a2a_messages_pending ON a2a_messages (to_session, delivered_at);
CREATE INDEX IF NOT EXISTS a2a_messages_from ON a2a_messages (from_session, created_at);
CREATE INDEX IF NOT EXISTS a2a_messages_created ON a2a_messages (created_at);
CREATE TABLE IF NOT EXISTS a2a_terminal_grants (
    reader      TEXT NOT NULL,
    target      TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (reader, target)
);
CREATE TABLE IF NOT EXISTS a2a_switches (
    scope    TEXT PRIMARY KEY,
    enabled  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS session_jobs (
    computer_id    TEXT NOT NULL,
    job_id         TEXT NOT NULL,
    session_id     TEXT NOT NULL,
    computer_name  TEXT NOT NULL,
    label          TEXT,
    command        TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    started_at     INTEGER NOT NULL,
    reported_at    INTEGER,
    PRIMARY KEY (computer_id, job_id)
);
CREATE INDEX IF NOT EXISTS session_jobs_open ON session_jobs (computer_id, reported_at);
CREATE INDEX IF NOT EXISTS session_jobs_session ON session_jobs (session_id, started_at);
CREATE TABLE IF NOT EXISTS job_event_offsets (
    computer_id  TEXT PRIMARY KEY,
    boot_id      TEXT NOT NULL,
    seq          INTEGER NOT NULL
);
";

/// Runtime tokens (FR-T2, FR-T2a). Keyed by the token's hash, so a session may hold more than one:
/// an agent rejoined after a server restart keeps the token in its environment while the rejoining
/// start mints one for the run's later processes. `last_seen_at` is the last authenticated use or
/// liveness refresh (idle lifetime); `expires_at` is the absolute end, pushed back only while the
/// session's agent run is mid-turn ([`A2aStore::hold_session_tokens`]).
const TOKENS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS a2a_tokens (
    token_hash    TEXT PRIMARY KEY,
    session_id    TEXT NOT NULL,
    created_at    INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS a2a_tokens_session ON a2a_tokens (session_id);
";

/// How long a runtime token lives (FR-T2a, #102). Server config: [`TokenTimes::from_env`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenTimes {
    /// A token unused for this long is refused, unless its session's agent run is alive: the
    /// liveness check refreshes it every [`TokenTimes::check`]. Default 24 h
    /// (`EMBER_A2A_TOKEN_IDLE_SECS`).
    pub idle: Duration,
    /// Absolute lifetime from minting. A run past it is released at its next idle moment, so the
    /// next start mints a fresh token; a run mid-turn keeps its token until the turn ends.
    /// Default 7 days (`EMBER_A2A_TOKEN_MAX_SECS`).
    pub max: Duration,
    /// How often live runs refresh their tokens and the absolute lifetime is applied. Default
    /// 60 s (`EMBER_A2A_TOKEN_CHECK_SECS`), never more than a third of `idle`.
    pub check: Duration,
}

impl Default for TokenTimes {
    fn default() -> TokenTimes {
        TokenTimes {
            idle: Duration::from_secs(24 * 60 * 60),
            max: Duration::from_secs(7 * 24 * 60 * 60),
            check: Duration::from_secs(60),
        }
    }
}

impl TokenTimes {
    /// The defaults with the `EMBER_A2A_TOKEN_*_SECS` overrides applied. A value that is not a
    /// positive integer is ignored.
    pub fn from_env() -> TokenTimes {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_lookup(get: impl Fn(&str) -> Option<String>) -> TokenTimes {
        let secs = |name: &str| {
            get(name).and_then(|v| v.trim().parse::<u64>().ok()).filter(|s| *s > 0).map(Duration::from_secs)
        };
        let d = TokenTimes::default();
        TokenTimes {
            idle: secs("EMBER_A2A_TOKEN_IDLE_SECS").unwrap_or(d.idle),
            max: secs("EMBER_A2A_TOKEN_MAX_SECS").unwrap_or(d.max),
            check: secs("EMBER_A2A_TOKEN_CHECK_SECS").unwrap_or(d.check),
        }
        .settled()
    }

    /// `check` at most a third of `idle` (and at least 10 ms), so a live run is refreshed several
    /// times within one idle lifetime even when one check is late.
    pub fn settled(mut self) -> TokenTimes {
        self.check = self.check.min(self.idle / 3).max(Duration::from_millis(10));
        self
    }

    fn idle_ms(&self) -> i64 {
        self.idle.as_millis().min(i64::MAX as u128) as i64
    }

    fn max_ms(&self) -> i64 {
        self.max.as_millis().min(i64::MAX as u128) as i64
    }
}

/// A session's tokens as the liveness check sees them: the oldest mint time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTokens {
    pub session_id: String,
    pub oldest_created_at: i64,
}

/// [`A2aMessage::kind`] of an FR-T8 report.
pub const KIND_REPORT: &str = "report";

/// Prefix of `from_session` for a message from a person in a channel.
pub const CHANNEL_SENDER_PREFIX: &str = "channel:";

/// [`A2aMessage::kind`] of the report of a node job's end (FR-X4).
pub const KIND_JOB: &str = "job";

/// Prefix of `from_session` for a job report: `job:<computer id>:<job id>`, never a session id.
pub const JOB_SENDER_PREFIX: &str = "job:";

/// A node job the server started for a session (FR-X4). The job belongs to the computer it
/// started on, whatever the session's current computer is later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionJob {
    /// The node's job id.
    pub id: String,
    /// The computer the job runs on ([`crate::computers::LOCAL`] for this server).
    pub computer: String,
    /// The computer's name when the job started.
    pub computer_name: String,
    pub session_id: String,
    pub label: Option<String>,
    /// The shell command, or the argv joined by spaces.
    pub command: String,
    pub cwd: String,
    /// Unix ms.
    pub started_at: i64,
    /// When its report was stored (Unix ms); `None` while the server still follows the job.
    pub reported_at: Option<i64>,
}

const JOB_COLUMNS: &str = "job_id, computer_id, computer_name, session_id, label, command, cwd, started_at, reported_at";

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionJob> {
    Ok(SessionJob {
        id: r.get(0)?,
        computer: r.get(1)?,
        computer_name: r.get(2)?,
        session_id: r.get(3)?,
        label: r.get(4)?,
        command: r.get(5)?,
        cwd: r.get(6)?,
        started_at: r.get(7)?,
        reported_at: r.get(8)?,
    })
}

const MESSAGE_COLUMNS: &str = "id, from_session, to_session, reply_to, text, created_at, delivered_at, \
     origin_channel, origin_label, origin_guest_until, kind";

/// Idempotent: rebuilds an `a2a_tokens` table of the one-token-per-session shape into
/// [`TOKENS_SCHEMA`], keeping its tokens (FR-T2a). A kept token counts as just seen and gets the
/// default absolute lifetime from now. Only v0.1.x wrote the old shape. Removal date 2027-06-30
/// (recorded in the SPEC row FR-T2a).
fn migrate_tokens(conn: &mut Connection) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let cols: Vec<String> = {
        let mut stmt = tx.prepare("PRAGMA table_info(a2a_tokens)")?;
        let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
        names.collect::<rusqlite::Result<_>>()?
    };
    let old = !cols.is_empty() && !cols.iter().any(|c| c == "expires_at");
    if old {
        tx.execute_batch("ALTER TABLE a2a_tokens RENAME TO a2a_tokens_v1;")?;
    }
    tx.execute_batch(TOKENS_SCHEMA)?;
    if old {
        let now = now_ms();
        tx.execute(
            "INSERT OR IGNORE INTO a2a_tokens (token_hash, session_id, created_at, last_seen_at, expires_at)
             SELECT token_hash, session_id, created_at, ?1, ?2 FROM a2a_tokens_v1",
            params![now, now.saturating_add(TokenTimes::default().max_ms())],
        )?;
        tx.execute_batch("DROP TABLE a2a_tokens_v1;")?;
    }
    tx.commit()?;
    Ok(())
}

/// Idempotent: adds `kind` to the `a2a_messages` table of a v0.1.x database, which has every other
/// column. Removal date 2027-06-30, as for [`migrate_tokens`] (recorded in the SPEC row FR-T2a).
fn migrate_messages(conn: &mut Connection) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_kind = {
        let mut stmt = tx.prepare("PRAGMA table_info(a2a_messages)")?;
        let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
        names.collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|c| c == "kind")
    };
    if !has_kind {
        tx.execute_batch("ALTER TABLE a2a_messages ADD COLUMN kind TEXT;")?;
    }
    tx.commit()?;
    Ok(())
}

const GLOBAL_SCOPE: &str = "global";

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn session_scope(id: &str) -> String {
    format!("session:{id}")
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct A2aMessage {
    pub id: String,
    pub from_session: String,
    pub to_session: String,
    pub reply_to: Option<String>,
    pub text: String,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
    /// The channel a person typed this message in; `None` for a message from a session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_channel: Option<String>,
    /// The person's name at send time (e.g. `나`); set with `origin_channel`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_label: Option<String>,
    /// Set for a message from a guest (FR-T17): the end of the allowance it was delivered under,
    /// Unix milliseconds. `origin_label` is then the guest's display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_guest_until: Option<i64>,
    /// `Some("report")` for an FR-T8 report built by the server (#995), `Some("job")` for the
    /// report of a node job's end (FR-X4); `None` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl A2aMessage {
    pub fn is_report(&self) -> bool {
        self.kind.as_deref() == Some(KIND_REPORT)
    }

    /// The report of a node job's end (FR-X4).
    pub fn is_job_report(&self) -> bool {
        self.kind.as_deref() == Some(KIND_JOB)
    }
}

pub struct A2aStore {
    conn: Mutex<Connection>,
    /// Token lifetimes (FR-T2a); [`TokenTimes::default`] until [`A2aStore::set_token_times`].
    times: Mutex<TokenTimes>,
}

impl A2aStore {
    /// Open the A2A tables in the server's database file (`ember.db`).
    pub fn open(path: &Path) -> anyhow::Result<A2aStore> {
        let mut conn = Connection::open(path)?;
        // The file has a second connection (`crate::store`). A transaction that reads before it takes
        // the write lock fails at once when the other one writes; one that begins with the lock waits.
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        migrate_messages(&mut conn)?;
        migrate_tokens(&mut conn)?;
        Ok(A2aStore {
            conn: Mutex::new(conn),
            times: Mutex::new(TokenTimes::default()),
        })
    }

    pub fn open_in_memory() -> anyhow::Result<A2aStore> {
        let mut conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        migrate_messages(&mut conn)?;
        migrate_tokens(&mut conn)?;
        Ok(A2aStore {
            conn: Mutex::new(conn),
            times: Mutex::new(TokenTimes::default()),
        })
    }

    /// Set the token lifetimes (FR-T2a). Applies to tokens minted afterwards (absolute) and to
    /// every check from now on (idle).
    pub fn set_token_times(&self, times: TokenTimes) {
        *self.times.lock().unwrap() = times.settled();
    }

    pub fn token_times(&self) -> TokenTimes {
        *self.times.lock().unwrap()
    }

    /// Issue a fresh runtime token for `session_id`, replacing (revoking) any earlier one. Only
    /// its hash is stored.
    pub fn issue_token(&self, session_id: &str) -> anyhow::Result<String> {
        self.issue_token_at(session_id, now_ms())
    }

    /// [`A2aStore::issue_token`] at the clock time `now` (Unix ms).
    pub fn issue_token_at(&self, session_id: &str, now: i64) -> anyhow::Result<String> {
        self.mint(session_id, now, true)
    }

    /// Issue a fresh token for `session_id` and keep its earlier ones (FR-T2a): for a start that
    /// may rejoin an agent which outlived the server and still holds an earlier token.
    pub fn issue_token_beside(&self, session_id: &str) -> anyhow::Result<String> {
        self.mint(session_id, now_ms(), false)
    }

    fn mint(&self, session_id: &str, now: i64, replace: bool) -> anyhow::Result<String> {
        let token = format!(
            "ember_rt_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let expires_at = now.saturating_add(self.token_times().max_ms());
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if replace {
            tx.execute("DELETE FROM a2a_tokens WHERE session_id = ?1", params![session_id])?;
        }
        tx.execute(
            "INSERT INTO a2a_tokens (token_hash, session_id, created_at, last_seen_at, expires_at)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            params![hash_token(&token), session_id, now, expires_at],
        )?;
        tx.commit()?;
        Ok(token)
    }

    /// The session a runtime token belongs to, if the token is valid now. A use refreshes its
    /// idle lifetime.
    pub fn session_for_token(&self, token: &str) -> anyhow::Result<Option<String>> {
        self.session_for_token_at(token, now_ms())
    }

    /// [`A2aStore::session_for_token`] at the clock time `now` (Unix ms). A token past its
    /// absolute end, or unused for longer than the idle lifetime, is deleted and `None`.
    pub fn session_for_token_at(&self, token: &str, now: i64) -> anyhow::Result<Option<String>> {
        let idle = self.token_times().idle_ms();
        let hash = hash_token(token);
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, i64, i64)> = conn
            .query_row(
                "SELECT session_id, last_seen_at, expires_at FROM a2a_tokens WHERE token_hash = ?1",
                params![hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((session, last_seen, expires_at)) = row else { return Ok(None) };
        if now > expires_at || now.saturating_sub(last_seen) > idle {
            conn.execute("DELETE FROM a2a_tokens WHERE token_hash = ?1", params![hash])?;
            return Ok(None);
        }
        if now > last_seen {
            conn.execute("UPDATE a2a_tokens SET last_seen_at = ?2 WHERE token_hash = ?1", params![hash, now])?;
        }
        Ok(Some(session))
    }

    /// Revoke every token of `session_id` (its agent run ended, or the session did). Returns how
    /// many were removed.
    pub fn revoke_session_tokens(&self, session_id: &str) -> anyhow::Result<usize> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .execute("DELETE FROM a2a_tokens WHERE session_id = ?1", params![session_id])?)
    }

    /// Revoke the tokens of every session not in `keep` (server start: only agents that
    /// outlived the previous server can hold one). Returns how many were removed.
    pub fn revoke_tokens_except(&self, keep: &[String]) -> anyhow::Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut sessions: Vec<String> = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT DISTINCT session_id FROM a2a_tokens")?;
            for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
                sessions.push(id?);
            }
        }
        let mut removed = 0;
        for id in sessions.iter().filter(|id| !keep.contains(id)) {
            removed += tx.execute("DELETE FROM a2a_tokens WHERE session_id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Mark every token of `session_id` as seen at `now`: its agent run is alive (FR-T2a).
    pub fn touch_session_tokens(&self, session_id: &str, now: i64) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE a2a_tokens SET last_seen_at = ?2 WHERE session_id = ?1 AND last_seen_at < ?2",
            params![session_id, now],
        )?;
        Ok(())
    }

    /// Keep every token of `session_id` valid until at least `until` (Unix ms): its run is
    /// mid-turn past the absolute lifetime, and a turn is never cut off (FR-T2a).
    pub fn hold_session_tokens(&self, session_id: &str, until: i64) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE a2a_tokens SET expires_at = ?2 WHERE session_id = ?1 AND expires_at < ?2",
            params![session_id, until],
        )?;
        Ok(())
    }

    /// Every session that holds a token, with its oldest mint time.
    pub fn token_sessions(&self) -> anyhow::Result<Vec<SessionTokens>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT session_id, MIN(created_at) FROM a2a_tokens GROUP BY session_id")?;
        let rows = stmt.query_map([], |r| Ok(SessionTokens { session_id: r.get(0)?, oldest_created_at: r.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Delete the tokens that can no longer pass [`A2aStore::session_for_token_at`] at `now`.
    pub fn sweep_expired_tokens(&self, now: i64) -> anyhow::Result<usize> {
        let idle = self.token_times().idle_ms();
        Ok(self.conn.lock().unwrap().execute(
            "DELETE FROM a2a_tokens WHERE expires_at < ?1 OR last_seen_at < ?1 - ?2",
            params![now, idle],
        )?)
    }

    pub fn insert_message(
        &self,
        from: &str,
        to: &str,
        reply_to: Option<&str>,
        text: &str,
    ) -> anyhow::Result<A2aMessage> {
        let msg = A2aMessage {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            from_session: from.into(),
            to_session: to.into(),
            reply_to: reply_to.map(String::from),
            text: text.into(),
            created_at: now_ms(),
            delivered_at: None,
            origin_channel: None,
            origin_label: None,
            origin_guest_until: None,
            kind: None,
        };
        self.insert(&msg)?;
        Ok(msg)
    }

    /// Store an FR-T8 report from session `from` to its delegator `to` (#995).
    pub fn insert_report(&self, from: &str, to: &str, text: &str) -> anyhow::Result<A2aMessage> {
        let msg = A2aMessage {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            from_session: from.into(),
            to_session: to.into(),
            reply_to: None,
            text: text.into(),
            created_at: now_ms(),
            delivered_at: None,
            origin_channel: None,
            origin_label: None,
            origin_guest_until: None,
            kind: Some(KIND_REPORT.into()),
        };
        self.insert(&msg)?;
        Ok(msg)
    }

    /// Put delivered messages back in the queue (an FR-T8 report whose receiving turn failed).
    pub fn mark_undelivered(&self, ids: &[String]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for id in ids {
            tx.execute("UPDATE a2a_messages SET delivered_at = NULL WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Store a message a person typed in `channel_id` (FR-T12). `from_session` becomes
    /// `channel:<id>`, so it never collides with a session id in the loop-limit counts.
    pub fn insert_channel_message(
        &self,
        channel_id: &str,
        label: &str,
        to: &str,
        text: &str,
    ) -> anyhow::Result<A2aMessage> {
        self.insert_origin(channel_id, label, None, to, text)
    }

    /// Store a message a guest typed in `channel_id` (FR-T17), delivered under an allowance that
    /// ends at `allow_until` (Unix ms). Same sender form as a person's message.
    pub fn insert_guest_message(
        &self,
        channel_id: &str,
        guest_name: &str,
        allow_until: i64,
        to: &str,
        text: &str,
    ) -> anyhow::Result<A2aMessage> {
        self.insert_origin(channel_id, guest_name, Some(allow_until), to, text)
    }

    fn insert_origin(
        &self,
        channel_id: &str,
        label: &str,
        guest_until: Option<i64>,
        to: &str,
        text: &str,
    ) -> anyhow::Result<A2aMessage> {
        let msg = A2aMessage {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            from_session: format!("{CHANNEL_SENDER_PREFIX}{channel_id}"),
            to_session: to.into(),
            reply_to: None,
            text: text.into(),
            created_at: now_ms(),
            delivered_at: None,
            origin_channel: Some(channel_id.into()),
            origin_label: Some(label.into()),
            origin_guest_until: guest_until,
            kind: None,
        };
        self.insert(&msg)?;
        Ok(msg)
    }

    fn insert(&self, msg: &A2aMessage) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO a2a_messages
                 (id, from_session, to_session, reply_to, text, created_at, origin_channel, origin_label,
                  origin_guest_until, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                msg.id,
                msg.from_session,
                msg.to_session,
                msg.reply_to,
                msg.text,
                msg.created_at,
                msg.origin_channel,
                msg.origin_label,
                msg.origin_guest_until,
                msg.kind
            ],
        )?;
        Ok(())
    }

    pub fn message(&self, id: &str) -> anyhow::Result<Option<A2aMessage>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                &format!("SELECT {MESSAGE_COLUMNS} FROM a2a_messages WHERE id = ?1"),
                params![id],
                row_to_message,
            )
            .optional()?)
    }

    /// Messages between sessions stored at or after `from`, oldest first (the hand-offs of the
    /// timeline, FR-L18.5). A message a person typed in a channel is left out.
    pub fn messages_since(&self, from: i64) -> anyhow::Result<Vec<A2aMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM a2a_messages WHERE created_at >= ?1 AND origin_channel IS NULL
             ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map(params![from], row_to_message)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Undelivered messages to `to`, oldest first.
    pub fn pending_for(&self, to: &str) -> anyhow::Result<Vec<A2aMessage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM a2a_messages WHERE to_session = ?1 AND delivered_at IS NULL
             ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map(params![to], row_to_message)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Sessions with at least one undelivered message.
    pub fn sessions_with_pending(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT DISTINCT to_session FROM a2a_messages WHERE delivered_at IS NULL")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn mark_delivered(&self, ids: &[String]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = now_ms();
        for id in ids {
            tx.execute(
                "UPDATE a2a_messages SET delivered_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records a job the server started for a session (FR-X4).
    pub fn insert_session_job(&self, job: &SessionJob) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            &format!("INSERT INTO session_jobs ({JOB_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"),
            params![
                job.id,
                job.computer,
                job.computer_name,
                job.session_id,
                job.label,
                job.command,
                job.cwd,
                job.started_at,
                job.reported_at
            ],
        )?;
        Ok(())
    }

    /// The jobs of `computer` whose report is not stored yet, oldest first.
    pub fn open_jobs(&self, computer: &str) -> anyhow::Result<Vec<SessionJob>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM session_jobs WHERE computer_id = ?1 AND reported_at IS NULL
             ORDER BY started_at, rowid"
        ))?;
        let rows = stmt.query_map(params![computer], row_to_job)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The computers that have a job whose report is not stored yet.
    pub fn computers_with_open_jobs(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT DISTINCT computer_id FROM session_jobs WHERE reported_at IS NULL")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The jobs started for `session`, oldest first.
    pub fn session_jobs(&self, session: &str) -> anyhow::Result<Vec<SessionJob>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM session_jobs WHERE session_id = ?1 ORDER BY started_at, rowid"
        ))?;
        let rows = stmt.query_map(params![session], row_to_job)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The `boot_id` and `seq` of the last node event of `computer` the server handled.
    pub fn job_event_offset(&self, computer: &str) -> anyhow::Result<Option<(String, u64)>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT boot_id, seq FROM job_event_offsets WHERE computer_id = ?1",
                params![computer],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()?)
    }

    pub fn set_job_event_offset(&self, computer: &str, boot_id: &str, seq: u64) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO job_event_offsets (computer_id, boot_id, seq) VALUES (?1, ?2, ?3)
             ON CONFLICT (computer_id) DO UPDATE SET boot_id = excluded.boot_id, seq = excluded.seq",
            params![computer, boot_id, seq.min(i64::MAX as u64) as i64],
        )?;
        Ok(())
    }

    /// Marks job `job` of `computer` reported and stores `text` as its report to the job's session,
    /// in one transaction, so a job is reported exactly once (FR-X4). `None` when the server did
    /// not start that job or its report is already stored.
    pub fn insert_job_report(&self, computer: &str, job: &str, text: &str) -> anyhow::Result<Option<A2aMessage>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let session: Option<String> = tx
            .query_row(
                "SELECT session_id FROM session_jobs
                 WHERE computer_id = ?1 AND job_id = ?2 AND reported_at IS NULL",
                params![computer, job],
                |r| r.get(0),
            )
            .optional()?;
        let Some(session) = session else { return Ok(None) };
        let now = now_ms();
        tx.execute(
            "UPDATE session_jobs SET reported_at = ?3 WHERE computer_id = ?1 AND job_id = ?2",
            params![computer, job, now],
        )?;
        let msg = A2aMessage {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            from_session: format!("{JOB_SENDER_PREFIX}{computer}:{job}"),
            to_session: session,
            reply_to: None,
            text: text.into(),
            created_at: now,
            delivered_at: None,
            origin_channel: None,
            origin_label: None,
            origin_guest_until: None,
            kind: Some(KIND_JOB.into()),
        };
        tx.execute(
            "INSERT INTO a2a_messages
                 (id, from_session, to_session, reply_to, text, created_at, origin_channel, origin_label,
                  origin_guest_until, kind)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, NULL, NULL, NULL, ?6)",
            params![msg.id, msg.from_session, msg.to_session, msg.text, msg.created_at, msg.kind],
        )?;
        tx.commit()?;
        Ok(Some(msg))
    }

    /// Messages sent by `from` since `since_ms`.
    pub fn sent_since(&self, from: &str, since_ms: i64) -> anyhow::Result<u32> {
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM a2a_messages WHERE from_session = ?1 AND created_at >= ?2",
            params![from, since_ms],
            |r| r.get(0),
        )?)
    }

    /// True when a person's mention of `to` in `channel` was stored at or after `since_ms`.
    pub fn channel_mention_since(&self, to: &str, channel: &str, since_ms: i64) -> anyhow::Result<bool> {
        let n: i64 = self.conn.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM a2a_messages
             WHERE to_session = ?1 AND origin_channel = ?2 AND created_at >= ?3",
            params![to, channel, since_ms],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// The time of the latest mention of `to` in `channel` (a person's or a guest's), if any
    /// (FR-T12, the open mention thread).
    pub fn latest_channel_mention(&self, to: &str, channel: &str) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT MAX(created_at) FROM a2a_messages WHERE to_session = ?1 AND origin_channel = ?2",
            params![to, channel],
            |r| r.get(0),
        )?)
    }

    /// Messages between `a` and `b`, in either direction, since `since_ms`.
    pub fn pair_since(&self, a: &str, b: &str, since_ms: i64) -> anyhow::Result<u32> {
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM a2a_messages
             WHERE ((from_session = ?1 AND to_session = ?2) OR (from_session = ?2 AND to_session = ?1))
               AND created_at >= ?3",
            params![a, b, since_ms],
            |r| r.get(0),
        )?)
    }

    fn switch(&self, scope: &str) -> anyhow::Result<Option<bool>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT enabled FROM a2a_switches WHERE scope = ?1",
                params![scope],
                |r| r.get::<_, bool>(0),
            )
            .optional()?)
    }

    fn set_switch(&self, scope: &str, enabled: bool) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO a2a_switches (scope, enabled) VALUES (?1, ?2)
             ON CONFLICT (scope) DO UPDATE SET enabled = ?2",
            params![scope, enabled],
        )?;
        Ok(())
    }

    /// The server-wide switch; `None` when never set.
    pub fn global_enabled(&self) -> anyhow::Result<Option<bool>> {
        self.switch(GLOBAL_SCOPE)
    }

    pub fn set_global_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        self.set_switch(GLOBAL_SCOPE, enabled)
    }

    /// A session's switch; sessions are on unless turned off.
    pub fn session_enabled(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.switch(&session_scope(id))?.unwrap_or(true))
    }

    pub fn set_session_enabled(&self, id: &str, enabled: bool) -> anyhow::Result<()> {
        self.set_switch(&session_scope(id), enabled)
    }

    /// Whether the user granted `reader` terminal access to `target` (FR-T9).
    pub fn terminal_granted(&self, reader: &str, target: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT 1 FROM a2a_terminal_grants WHERE reader = ?1 AND target = ?2",
                params![reader, target],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Grant or revoke (FR-T9).
    pub fn set_terminal_grant(&self, reader: &str, target: &str, allowed: bool) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        if allowed {
            conn.execute(
                "INSERT OR IGNORE INTO a2a_terminal_grants (reader, target, created_at) VALUES (?1, ?2, ?3)",
                params![reader, target, now_ms()],
            )?;
        } else {
            conn.execute(
                "DELETE FROM a2a_terminal_grants WHERE reader = ?1 AND target = ?2",
                params![reader, target],
            )?;
        }
        Ok(())
    }

    /// Targets `reader` was granted, sorted.
    pub fn terminal_grants(&self, reader: &str) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT target FROM a2a_terminal_grants WHERE reader = ?1 ORDER BY target")?;
        let rows = stmt.query_map(params![reader], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<A2aMessage> {
    Ok(A2aMessage {
        id: r.get(0)?,
        from_session: r.get(1)?,
        to_session: r.get(2)?,
        reply_to: r.get(3)?,
        text: r.get(4)?,
        created_at: r.get(5)?,
        delivered_at: r.get(6)?,
        origin_channel: r.get(7)?,
        origin_label: r.get(8)?,
        origin_guest_until: r.get(9)?,
        kind: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_stored_hashed_and_replaced_on_reissue() {
        let s = A2aStore::open_in_memory().unwrap();
        let t1 = s.issue_token("s1").unwrap();
        assert_eq!(s.session_for_token(&t1).unwrap().as_deref(), Some("s1"));
        let stored: String = s
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT token_hash FROM a2a_tokens", [], |r| r.get(0))
            .unwrap();
        assert_ne!(stored, t1);
        let t2 = s.issue_token("s1").unwrap();
        assert_ne!(t1, t2);
        assert_eq!(s.session_for_token(&t1).unwrap(), None);
        assert_eq!(s.session_for_token(&t2).unwrap().as_deref(), Some("s1"));
    }

    #[test]
    fn queue_and_counts() {
        let s = A2aStore::open_in_memory().unwrap();
        let m1 = s.insert_message("a", "b", None, "one").unwrap();
        let m2 = s.insert_message("b", "a", Some(&m1.id), "two").unwrap();
        s.insert_message("a", "c", None, "three").unwrap();
        assert_eq!(s.pending_for("b").unwrap(), vec![m1.clone()]);
        assert_eq!(s.sent_since("a", 0).unwrap(), 2);
        assert_eq!(s.pair_since("a", "b", 0).unwrap(), 2);
        assert_eq!(s.pair_since("b", "a", 0).unwrap(), 2);
        s.mark_delivered(std::slice::from_ref(&m1.id)).unwrap();
        assert!(s.pending_for("b").unwrap().is_empty());
        assert_eq!(s.message(&m2.id).unwrap().unwrap().reply_to, Some(m1.id));
        let mut pending = s.sessions_with_pending().unwrap();
        pending.sort();
        assert_eq!(pending, vec!["a".to_string(), "c".to_string()]);
    }

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let names = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
        names.collect::<rusqlite::Result<_>>().unwrap()
    }

    /// FR-T2a: a new database is made in today's shape. The migration is for old databases only.
    #[test]
    fn fr_t2a_a_new_message_table_has_every_column() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let messages = columns(&conn, "a2a_messages");
        for name in MESSAGE_COLUMNS.split(',').map(str::trim) {
            assert!(messages.iter().any(|c| c == name), "a2a_messages has no {name}: {messages:?}");
        }
    }

    #[test]
    fn fr_t2a_the_message_table_of_v0_1_gains_kind_and_keeps_its_rows() {
        let dir = std::env::temp_dir().join(format!("ember-a2a-mig-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ember.db");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE a2a_messages (id TEXT PRIMARY KEY, from_session TEXT NOT NULL,
                 to_session TEXT NOT NULL, reply_to TEXT, text TEXT NOT NULL,
                 created_at INTEGER NOT NULL, delivered_at INTEGER, origin_channel TEXT,
                 origin_label TEXT, origin_guest_until INTEGER);
                 INSERT INTO a2a_messages VALUES ('m0','a','b',NULL,'old',1,NULL,NULL,NULL,NULL);",
            )
            .unwrap();
        }
        let s = A2aStore::open(&path).unwrap();
        let again = A2aStore::open(&path).unwrap();
        let old = s.message("m0").unwrap().unwrap();
        assert_eq!((old.text.as_str(), old.origin_channel, old.kind), ("old", None, None));
        assert!(columns(&Connection::open(&path).unwrap(), "a2a_messages").iter().any(|c| c == "kind"));
        let m = again.insert_channel_message("c1", "나", "b", "hi").unwrap();
        assert_eq!(m.from_session, "channel:c1");
        let got = s.message(&m.id).unwrap().unwrap();
        assert_eq!(got.origin_channel.as_deref(), Some("c1"));
        assert_eq!(got.origin_label.as_deref(), Some("나"));
        assert_eq!(s.sent_since("a", 0).unwrap(), 1, "a channel sender never counts as a session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FR-T2a (#102): a database from before token lifetimes (one row per session, keyed by the
    /// session) is rebuilt so a session may hold more than one token; its tokens keep working.
    #[test]
    fn fr_t2a_the_one_token_per_session_table_is_migrated_and_keeps_its_tokens() {
        let dir = std::env::temp_dir().join(format!("ember-a2a-tok-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ember.db");
        let token = "ember_rt_old";
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE a2a_tokens (session_id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL);",
            )
            .unwrap();
            old.execute(
                "INSERT INTO a2a_tokens VALUES ('s1', ?1, ?2)",
                params![hash_token(token), now_ms()],
            )
            .unwrap();
        }
        let s = A2aStore::open(&path).unwrap();
        let again = A2aStore::open(&path).unwrap();
        assert_eq!(s.session_for_token(token).unwrap().as_deref(), Some("s1"));
        // Two tokens of one session side by side (a rejoined agent and its run's next process).
        let beside = again.issue_token_beside("s1").unwrap();
        assert_eq!(s.session_for_token(token).unwrap().as_deref(), Some("s1"));
        assert_eq!(s.session_for_token(&beside).unwrap().as_deref(), Some("s1"));
        assert_eq!(s.revoke_session_tokens("s1").unwrap(), 2);
        assert_eq!(s.session_for_token(token).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn job(id: &str, computer: &str, session: &str) -> SessionJob {
        SessionJob {
            id: id.into(),
            computer: computer.into(),
            computer_name: "pi".into(),
            session_id: session.into(),
            label: Some("build".into()),
            command: "make all".into(),
            cwd: "/w".into(),
            started_at: 1,
            reported_at: None,
        }
    }

    /// FR-X4: a job's report is stored once, with the job sender and kind, and the job leaves the
    /// open list; a job the server did not start gets none.
    #[test]
    fn fr_x4_a_job_report_is_stored_once() {
        let s = A2aStore::open_in_memory().unwrap();
        s.insert_session_job(&job("j1", "pi-1", "s1")).unwrap();
        s.insert_session_job(&job("j2", "pi-1", "s1")).unwrap();
        assert_eq!(s.computers_with_open_jobs().unwrap(), vec!["pi-1".to_string()]);
        let m = s.insert_job_report("pi-1", "j1", "ended").unwrap().expect("the first report");
        assert_eq!((m.from_session.as_str(), m.to_session.as_str()), ("job:pi-1:j1", "s1"));
        assert!(m.is_job_report() && !m.is_report());
        assert_eq!(s.pending_for("s1").unwrap(), vec![m]);
        assert_eq!(s.insert_job_report("pi-1", "j1", "again").unwrap(), None);
        assert_eq!(s.insert_job_report("pi-1", "other", "x").unwrap(), None);
        assert_eq!(s.insert_job_report("local", "j2", "x").unwrap(), None, "the job id is per computer");
        assert_eq!(s.pending_for("s1").unwrap().len(), 1);
        let open: Vec<String> = s.open_jobs("pi-1").unwrap().into_iter().map(|j| j.id).collect();
        assert_eq!(open, vec!["j2".to_string()]);
        let listed = s.session_jobs("s1").unwrap();
        assert!(listed[0].reported_at.is_some() && listed[1].reported_at.is_none());
        assert_eq!(s.sent_since("s1", 0).unwrap(), 0, "a job sender never counts as the session");
        assert_eq!(s.job_event_offset("pi-1").unwrap(), None);
        s.set_job_event_offset("pi-1", "b1", 7).unwrap();
        s.set_job_event_offset("pi-1", "b2", 3).unwrap();
        assert_eq!(s.job_event_offset("pi-1").unwrap(), Some(("b2".into(), 3)));
    }

    #[test]
    fn switches_default_on() {
        let s = A2aStore::open_in_memory().unwrap();
        assert_eq!(s.global_enabled().unwrap(), None);
        assert!(s.session_enabled("x").unwrap());
        s.set_session_enabled("x", false).unwrap();
        assert!(!s.session_enabled("x").unwrap());
        s.set_global_enabled(false).unwrap();
        assert_eq!(s.global_enabled().unwrap(), Some(false));
    }
}
