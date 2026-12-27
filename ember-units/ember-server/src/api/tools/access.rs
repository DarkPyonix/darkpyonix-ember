//! Project and agent policies for the server's Tools catalogue.

use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::store::Store;

pub(crate) const MIGRATION: &str = "
CREATE TABLE tool_access (
    kind        TEXT NOT NULL,
    tool_id     TEXT NOT NULL,
    policy_json TEXT NOT NULL,
    PRIMARY KEY (kind, tool_id)
);
CREATE TABLE tool_access_audit (
    id          INTEGER PRIMARY KEY,
    kind        TEXT NOT NULL,
    tool_id     TEXT NOT NULL,
    actor       TEXT NOT NULL,
    before_json TEXT NOT NULL,
    after_json  TEXT NOT NULL,
    changed_at  INTEGER NOT NULL DEFAULT (unixepoch())
);
";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessMode {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccessPolicy {
    pub default: AccessMode,
    pub projects: BTreeMap<String, AccessMode>,
    pub agents: BTreeMap<String, AccessMode>,
    pub sessions: BTreeMap<String, AccessMode>,
}

impl AccessPolicy {
    fn new(default: AccessMode) -> Self {
        Self {
            default,
            projects: BTreeMap::new(),
            agents: BTreeMap::new(),
            sessions: BTreeMap::new(),
        }
    }

    /// The mode for a session: the most restrictive of the levels set for its project, agent
    /// kind and session, else the default.
    pub fn effective(&self, project: &str, agent: &str, session: &str) -> AccessMode {
        self.set_levels(project, agent, session).unwrap_or(self.default)
    }

    /// The most restrictive of the levels set for the session, without the default; `None` when
    /// none is set. An integration's write tool needs an allow (or ask) here: the default alone
    /// never opens a write (FR-S14c).
    pub fn set_levels(&self, project: &str, agent: &str, session: &str) -> Option<AccessMode> {
        [
            self.projects.get(project),
            self.agents.get(agent),
            self.sessions.get(session),
        ]
        .into_iter()
        .flatten()
        .copied()
        .max()
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) enum ToolKind {
    #[serde(rename = "integrations")]
    Integration,
    #[serde(rename = "mcp_servers")]
    Mcp,
    #[serde(rename = "clis")]
    Cli,
}

impl ToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Integration => "integration",
            Self::Mcp => "mcp",
            Self::Cli => "cli",
        }
    }

    /// The default of a tool with no stored policy (FR-S14): allow for an MCP server, which the
    /// owner added to the registry to hand to sessions (FR-A7), and ask for an integration or a
    /// CLI, which hold the server's credentials and logins.
    fn default_mode(self) -> AccessMode {
        match self {
            Self::Mcp => AccessMode::Allow,
            Self::Integration | Self::Cli => AccessMode::Ask,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AccessChange {
    Default {
        mode: AccessMode,
    },
    Project {
        id: String,
        #[serde(deserialize_with = "required_mode")]
        mode: Option<AccessMode>,
    },
    Agent {
        id: String,
        #[serde(deserialize_with = "required_mode")]
        mode: Option<AccessMode>,
    },
    Session {
        id: String,
        #[serde(deserialize_with = "required_mode")]
        mode: Option<AccessMode>,
    },
}

// JSON null resets an override. An omitted field is an invalid request.
fn required_mode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<AccessMode>, D::Error> {
    Option::deserialize(d)
}

impl AccessChange {
    pub fn valid(&self) -> bool {
        let subject = match self {
            Self::Default { .. } => return true,
            Self::Project { id, .. } | Self::Agent { id, .. } | Self::Session { id, .. } => id,
        };
        !subject.trim().is_empty() && subject.len() <= 256 && !subject.chars().any(char::is_control)
    }

    fn apply(self, policy: &mut AccessPolicy) {
        fn set(rules: &mut BTreeMap<String, AccessMode>, id: String, mode: Option<AccessMode>) {
            if let Some(mode) = mode {
                rules.insert(id, mode);
            } else {
                rules.remove(&id);
            }
        }
        match self {
            Self::Default { mode } => policy.default = mode,
            Self::Project { id, mode } => set(&mut policy.projects, id, mode),
            Self::Agent { id, mode } => set(&mut policy.agents, id, mode),
            Self::Session { id, mode } => set(&mut policy.sessions, id, mode),
        }
    }
}

pub(crate) fn read(
    conn: &rusqlite::Connection,
    kind: ToolKind,
    id: &str,
) -> anyhow::Result<AccessPolicy> {
    let policy: Option<String> = conn
        .query_row(
            "SELECT policy_json FROM tool_access WHERE kind = ?1 AND tool_id = ?2",
            params![kind.as_str(), id],
            |row| row.get(0),
        )
        .optional()?;
    let mut policy = match policy {
        Some(json) => serde_json::from_str(&json)?,
        None => AccessPolicy::new(kind.default_mode()),
    };
    if default_is_closed(conn, kind, id)? {
        policy.default = AccessMode::Deny;
    }
    Ok(policy)
}

/// Whether the tool's default is deny and stays so: an integration that reads a calendar, a chat or
/// a mailbox opens at a project, agent or session level only (FR-S14h).
pub(crate) fn default_is_closed(conn: &rusqlite::Connection, kind: ToolKind, id: &str) -> rusqlite::Result<bool> {
    if !matches!(kind, ToolKind::Integration) {
        return Ok(false);
    }
    Ok(crate::api::integration_cards::get(conn, id)?.is_some_and(|entry| entry.provider.closed_by_default()))
}

pub(crate) fn update(
    store: &Store,
    kind: ToolKind,
    id: &str,
    change: AccessChange,
    actor: &str,
) -> anyhow::Result<Option<AccessPolicy>> {
    let mut conn = store.conn();
    let tx = conn.transaction()?;
    if let AccessChange::Session { id, .. } = &change {
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1)",
            [id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
    }
    let mut policy = read(&tx, kind, id)?;
    let before = serde_json::to_string(&policy)?;
    change.apply(&mut policy);
    let after = serde_json::to_string(&policy)?;
    if before != after {
        tx.execute(
            "INSERT INTO tool_access (kind, tool_id, policy_json) VALUES (?1, ?2, ?3)
             ON CONFLICT(kind, tool_id) DO UPDATE SET policy_json = excluded.policy_json",
            params![kind.as_str(), id, after],
        )?;
        tx.execute(
            "INSERT INTO tool_access_audit (kind, tool_id, actor, before_json, after_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![kind.as_str(), id, actor, before, after],
        )?;
    }
    tx.commit()?;
    Ok(Some(policy))
}

#[cfg(test)]
mod tests {
    use super::{AccessMode, AccessPolicy, ToolKind};

    #[test]
    fn fr_s14_a_tool_with_no_policy_defaults_by_kind() {
        assert_eq!(ToolKind::Mcp.default_mode(), AccessMode::Allow);
        assert_eq!(ToolKind::Integration.default_mode(), AccessMode::Ask);
        assert_eq!(ToolKind::Cli.default_mode(), AccessMode::Ask);
    }

    #[test]
    fn fr_s14_a_stored_policy_names_all_three_levels() {
        let missing = r#"{"default":"ask","projects":{},"agents":{}}"#;
        assert!(serde_json::from_str::<AccessPolicy>(missing).is_err());
    }

    #[test]
    fn fr_s14_the_most_restrictive_of_all_three_levels_wins() {
        use AccessMode::{Allow, Ask, Deny};
        for (project, agent, session, expected) in [
            (Allow, Allow, Allow, Allow),
            (Ask, Allow, Allow, Ask),
            (Allow, Ask, Allow, Ask),
            (Allow, Allow, Ask, Ask),
            (Deny, Allow, Allow, Deny),
            (Allow, Deny, Ask, Deny),
            (Allow, Allow, Deny, Deny),
        ] {
            let mut policy = AccessPolicy::new(Ask);
            policy.projects.insert("alpha".into(), project);
            policy.agents.insert("codex".into(), agent);
            policy.sessions.insert("conversation-a".into(), session);
            assert_eq!(
                policy.effective("alpha", "codex", "conversation-a"),
                expected
            );
        }
    }

    #[test]
    fn fr_s14_only_a_fully_unset_policy_uses_the_default() {
        use AccessMode::{Allow, Ask, Deny};
        let mut policy: AccessPolicy = serde_json::from_str(
            r#"{"default":"ask","projects":{"alpha":"allow"},"agents":{},"sessions":{}}"#,
        )
        .unwrap();
        assert_eq!(policy.effective("alpha", "codex", "conversation-a"), Allow);
        assert_eq!(policy.effective("beta", "codex", "conversation-a"), Ask);
        policy.sessions.insert("conversation-a".into(), Deny);
        assert_eq!(policy.effective("alpha", "codex", "conversation-a"), Deny);
        assert_eq!(policy.effective("alpha", "codex", "conversation-b"), Allow);
        policy.projects.clear();
        policy.agents.insert("codex".into(), Allow);
        assert_eq!(policy.effective("beta", "codex", "conversation-b"), Allow);
        policy.agents.clear();
        policy.sessions.insert("conversation-b".into(), Allow);
        assert_eq!(policy.effective("beta", "codex", "conversation-b"), Allow);
    }

    #[test]
    fn fr_s14c_set_levels_ignore_the_default() {
        use AccessMode::{Allow, Deny};
        let mut policy = AccessPolicy::new(Allow);
        assert_eq!(policy.set_levels("alpha", "codex", "conversation-a"), None);
        policy.sessions.insert("conversation-a".into(), Allow);
        assert_eq!(policy.set_levels("alpha", "codex", "conversation-a"), Some(Allow));
        policy.agents.insert("codex".into(), Deny);
        assert_eq!(policy.set_levels("alpha", "codex", "conversation-a"), Some(Deny));
    }
}
