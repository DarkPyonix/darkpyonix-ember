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
}

impl AccessPolicy {
    fn new(default: AccessMode) -> Self {
        Self {
            default,
            projects: BTreeMap::new(),
            agents: BTreeMap::new(),
        }
    }

    pub fn effective(&self, project: &str, agent: &str, member: &str) -> AccessMode {
        let project = self.projects.get(project).copied().unwrap_or(self.default);
        let agent = self
            .agents
            .get(agent)
            .into_iter()
            .chain(self.agents.get(member))
            .copied()
            .max()
            .unwrap_or(self.default);
        project.max(agent)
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

    // Existing MCP registrations already have a separate per-project scope. Preserve it until
    // the operator sets a Tools rule. New kinds require an explicit grant or approval.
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
}

// JSON null resets an override. An omitted field is an invalid request.
fn required_mode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<AccessMode>, D::Error> {
    Option::deserialize(d)
}

impl AccessChange {
    pub fn valid(&self) -> bool {
        let subject = match self {
            Self::Default { .. } => return true,
            Self::Project { id, .. } | Self::Agent { id, .. } => id,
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
    match policy {
        Some(json) => Ok(serde_json::from_str(&json)?),
        None => Ok(AccessPolicy::new(kind.default_mode())),
    }
}

pub(crate) fn update(
    store: &Store,
    kind: ToolKind,
    id: &str,
    change: AccessChange,
    actor: &str,
) -> anyhow::Result<AccessPolicy> {
    let mut conn = store.conn();
    let tx = conn.transaction()?;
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
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::{AccessMode, AccessPolicy};

    #[test]
    fn fr_s14_the_most_restrictive_explicit_mode_wins() {
        use AccessMode::{Allow, Ask, Deny};
        for (project, agent, expected) in [
            (Allow, Allow, Allow),
            (Allow, Ask, Ask),
            (Allow, Deny, Deny),
            (Ask, Allow, Ask),
            (Ask, Ask, Ask),
            (Ask, Deny, Deny),
            (Deny, Allow, Deny),
            (Deny, Ask, Deny),
            (Deny, Deny, Deny),
        ] {
            let mut policy = AccessPolicy::new(Ask);
            policy.projects.insert("alpha".into(), project);
            policy.agents.insert("codex".into(), agent);
            assert_eq!(policy.effective("alpha", "codex", "member-a"), expected);
        }
    }

    #[test]
    fn fr_s14_a_member_deny_does_not_block_other_members_of_the_same_agent_kind() {
        use AccessMode::{Allow, Deny};
        let mut policy = AccessPolicy::new(Allow);
        policy.agents.insert("member-a".into(), Deny);
        assert_eq!(policy.effective("alpha", "codex", "member-a"), Deny);
        assert_eq!(policy.effective("alpha", "codex", "member-b"), Allow);

        policy.agents.insert("codex".into(), Deny);
        policy.agents.insert("member-a".into(), Allow);
        assert_eq!(policy.effective("alpha", "codex", "member-a"), Deny);
    }
}
