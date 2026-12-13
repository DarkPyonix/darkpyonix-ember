//! Schema for computers and each session's current computer (store migrations 3, 5 and later).

/// Migration from `user_version` 2 to 3. See [`crate::store`] for the mechanism.
///
/// `IF NOT EXISTS` because development databases from the first interception branch already
/// have these tables (it created them on its own connection, outside the migration list).
/// `session_computer` has no foreign key to `sessions`, so the registry can be used on its own.
pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS computers (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    url         TEXT NOT NULL,
    -- Bearer token for the node API. Never returned to clients.
    token       TEXT NOT NULL,
    created_at  INTEGER NOT NULL
);

-- FR-X3: a session's current computer. No row = never switched (local, no environment block).
CREATE TABLE IF NOT EXISTS session_computer (
    session_id  TEXT PRIMARY KEY,
    computer_id TEXT NOT NULL,
    -- The computer's /env at the time of the switch (JSON).
    env_json    TEXT,
    -- FR-S7 v0 notice still to be delivered with the next message.
    notice      TEXT,
    switched_at INTEGER NOT NULL
);
";

/// Migration from `user_version` 4 to 5: a computer may be addressed by transport peer
/// (`FR-N1`) instead of an HTTP URL. `peer_json` is an `ember_network::transport::PeerAddr` as JSON;
/// such rows have an empty `url`.
pub const PEER_MIGRATION: &str = "
ALTER TABLE computers ADD COLUMN peer_json TEXT;
";

/// Migration for FR-C2c (#633, #640): extracted transport peer id column with a partial UNIQUE index,
/// so duplicate peer ids are refused by an O(log n) index lookup and enforced by SQLite.
/// Backfilling parses `peer_json` via [`crate::computers::backfill_peer_ids`] so unparsable or
/// non-canonical rows are skipped and pre-existing duplicate peer ids are logged rather than
/// aborting the migration.
pub const PEER_ID_UNIQUE_MIGRATION: &str = "
ALTER TABLE computers ADD COLUMN peer_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS computers_peer_id_idx
ON computers(peer_id)
WHERE peer_id IS NOT NULL;
";

/// Migration for FR-X3: the computer a user designated for a session. The session falls back to
/// the main server when it is lost and returns when it is detected again.
pub const DESIGNATED_MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS session_designated (
    session_id  TEXT PRIMARY KEY,
    computer_id TEXT NOT NULL
);
";

/// Migration for FR-X9h (#1171): a computer is registered by its peer id only and reached over the
/// transport, never by an HTTP URL. A row registered by URL alone (no `peer_json`) cannot be
/// reached, so it is deleted with every record that names it (current and designated computer of
/// a session, project assignment, editor settings, browser egress), and the `url` column goes.
/// Such a computer is enrolled again.
pub const URL_DROP_MIGRATION: &str = "
DELETE FROM session_computer
 WHERE computer_id IN (SELECT id FROM computers WHERE peer_json IS NULL);
DELETE FROM session_designated
 WHERE computer_id IN (SELECT id FROM computers WHERE peer_json IS NULL);
DELETE FROM project_computers
 WHERE computer_id IN (SELECT id FROM computers WHERE peer_json IS NULL);
DELETE FROM computer_editor_settings
 WHERE computer_id IN (SELECT id FROM computers WHERE peer_json IS NULL);
DELETE FROM browser_egress
 WHERE kind = 'computer' AND value IN (SELECT id FROM computers WHERE peer_json IS NULL);
DELETE FROM computers WHERE peer_json IS NULL;
ALTER TABLE computers DROP COLUMN url;
";

/// Migration for FR-X9h (#1171): the server sends a node no bearer token (the node admits it by
/// its peer id alone), so the registry keeps none.
pub const TOKEN_DROP_MIGRATION: &str = "
ALTER TABLE computers DROP COLUMN token;
";
