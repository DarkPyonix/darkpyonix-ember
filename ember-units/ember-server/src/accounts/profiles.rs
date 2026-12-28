//! Profiles: an account bundle and its switching rules, assigned to a harness (SPEC FR-L17,
//! FR-L20d). Stored on the main server so every client sees the same ones (PR-1).
//!
//! The router ([`crate::accounts::Accounts::route`]) follows the harness's default profile (the
//! `default_profile` harness setting, else the harness's first profile) when a new session names no
//! account.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::agents::AgentKind;
use crate::computers::without_userinfo;
use crate::session::DEFAULT_PROFILE_KEY;
use crate::store::{now_ms, Store};

/// Store migration (appended to `store::MIGRATIONS`). `body` is the profile as JSON without its
/// id; `harness` is repeated as a column so a harness's profiles are found without parsing.
pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS agent_profiles (
    id         TEXT PRIMARY KEY,
    harness    TEXT NOT NULL,
    body       TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
";

pub const THRESHOLD_MIN: u32 = 10;
pub const THRESHOLD_MAX: u32 = 100;
const NAME_MAX: usize = 80;
const PROXY_MAX: usize = 256;
const ID_MAX: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMode {
    /// One account only.
    Fixed,
    /// An ordered list, switched by the rules.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// The profile's order.
    Order,
    /// Fewest tokens today first: the only usage the server measures (FR-U3).
    MostLeft,
}

/// What a new session does when the account it would take first is limited or logged out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnFail {
    NextAccount,
    Wait,
    Stop,
}

/// The `PUT /api/agents/profiles/{id}` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileBody {
    pub name: String,
    pub harness: String,
    pub mode: AccountMode,
    pub accounts: Vec<String>,
    pub threshold: u32,
    pub policy: Policy,
    pub on_fail: OnFail,
    /// The base URL of the model proxy the harness runs through (FR-U6).
    pub proxy: Option<String>,
    /// The API-key provider (FR-U5) whose key the proxy takes: its id, never the key.
    #[serde(default)]
    pub proxy_provider: Option<String>,
}

/// A stored profile: its id and its body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Profile {
    pub id: String,
    #[serde(flatten)]
    pub body: ProfileBody,
}

/// Whether `id` may name a profile: 1 to 64 of `A-Za-z0-9_-`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_MAX
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Check a body against the store (accounts exist and belong to the harness). The error is the
/// 400 message.
pub(crate) fn validate(conn: &Connection, body: &ProfileBody) -> Result<(), String> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(format!("name must be 1 to {NAME_MAX} characters without control characters"));
    }
    let agent = match AgentKind::parse(&body.harness) {
        Some(k) if !k.is_scripted() => k,
        _ => return Err(format!("unknown harness {}", body.harness)),
    };
    // A harness Ember cannot give an account of its own runs on the server's login.
    if body.accounts.is_empty() && super::isolation(agent).is_ok() {
        return Err("a profile needs at least one account".into());
    }
    if body.mode == AccountMode::Fixed && body.accounts.len() > 1 {
        return Err("a fixed profile has exactly one account".into());
    }
    for (i, id) in body.accounts.iter().enumerate() {
        if body.accounts[..i].contains(id) {
            return Err(format!("account {id} is listed twice"));
        }
        let agent: Option<String> = conn
            .query_row("SELECT agent FROM accounts WHERE id = ?1", [id], |r| r.get(0))
            .optional()
            .map_err(|e| format!("{e:#}"))?;
        match agent {
            None => return Err(format!("account {id} does not exist")),
            Some(a) if a != body.harness => {
                return Err(format!("account {id} belongs to {a}, not {}", body.harness))
            }
            Some(_) => {}
        }
    }
    if !(THRESHOLD_MIN..=THRESHOLD_MAX).contains(&body.threshold) {
        return Err(format!("threshold must be between {THRESHOLD_MIN} and {THRESHOLD_MAX}"));
    }
    if body.mode == AccountMode::Fixed && body.on_fail == OnFail::NextAccount {
        return Err("next_account needs an automatic profile".into());
    }
    if let Some(id) = &body.proxy_provider {
        if body.proxy.is_none() {
            return Err("proxy_provider needs a proxy".into());
        }
        if !super::secrets::provider_exists(conn, id).map_err(|e| format!("{e:#}"))? {
            return Err(format!("provider {id} does not exist"));
        }
    }
    if let Some(p) = &body.proxy {
        if p.chars().count() > PROXY_MAX || p.chars().any(char::is_control) {
            return Err(format!("proxy must be at most {PROXY_MAX} characters without control characters"));
        }
        // Every reader of the profile gets this value back, a read_only device included. Checked
        // before the address itself, whose error repeats it.
        if without_userinfo(p) != *p {
            return Err("proxy must not contain a user name or password".into());
        }
        crate::members::proxy_env_with(agent, p, None).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn row_to_profile(id: String, body: &str) -> Option<Profile> {
    match serde_json::from_str::<ProfileBody>(body) {
        Ok(mut body) => {
            // A row from before the check above may hold a password.
            body.proxy = body.proxy.as_deref().map(without_userinfo);
            Some(Profile { id, body })
        }
        Err(e) => {
            tracing::warn!(profile = %id, "stored profile ignored: {e}");
            None
        }
    }
}

/// Every profile, in creation order.
pub fn list(store: &Store) -> anyhow::Result<Vec<Profile>> {
    let conn = store.conn();
    let mut stmt = conn.prepare("SELECT id, body FROM agent_profiles ORDER BY created_ms, rowid")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows.into_iter().filter_map(|(id, body)| row_to_profile(id, &body)).collect())
}

pub fn get(store: &Store, id: &str) -> anyhow::Result<Option<Profile>> {
    get_from(&store.conn(), id)
}

pub(crate) fn get_from(conn: &Connection, id: &str) -> anyhow::Result<Option<Profile>> {
    let row: Option<String> = conn
        .query_row("SELECT body FROM agent_profiles WHERE id = ?1", params![id], |r| r.get(0))
        .optional()?;
    Ok(row.and_then(|body| row_to_profile(id.to_string(), &body)))
}

/// Create or replace a profile; a replaced one keeps its place in the order. The caller
/// validated it.
pub fn put(store: &Store, profile: &Profile) -> anyhow::Result<()> {
    put_into(&store.conn(), profile)
}

pub(crate) fn put_into(conn: &Connection, profile: &Profile) -> anyhow::Result<()> {
    let mut body = profile.body.clone();
    body.name = body.name.trim().to_string();
    let now = now_ms();
    conn.execute(
        "INSERT INTO agent_profiles (id, harness, body, created_ms, updated_ms) VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT (id) DO UPDATE SET harness = excluded.harness, body = excluded.body, updated_ms = excluded.updated_ms",
        params![profile.id, body.harness, serde_json::to_string(&body)?, now],
    )?;
    Ok(())
}

/// Delete a profile; `false` when there was none.
pub fn delete(store: &Store, id: &str) -> anyhow::Result<bool> {
    delete_from(&store.conn(), id)
}

pub(crate) fn delete_from(conn: &Connection, id: &str) -> anyhow::Result<bool> {
    Ok(conn.execute("DELETE FROM agent_profiles WHERE id = ?1", [id])? > 0)
}

/// The harnesses whose `default_profile` setting names `id`.
pub(crate) fn default_of_harnesses(conn: &Connection, id: &str) -> anyhow::Result<Vec<String>> {
    let mut query = conn.prepare(
        "SELECT harness FROM harness_settings WHERE key = ?1 AND value = ?2 ORDER BY harness",
    )?;
    let rows = query.query_map(params![DEFAULT_PROFILE_KEY, id], |row| row.get(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The profile a new session of `agent` follows: the `default_profile` setting when it names a
/// profile of that harness, else the harness's first profile, else none (FR-L17).
pub fn effective(store: &Store, agent: AgentKind) -> anyhow::Result<Option<Profile>> {
    let harness = agent.as_str();
    let all = list(store)?;
    let set = store.harness_setting(harness, DEFAULT_PROFILE_KEY)?;
    let mine = |p: &&Profile| p.body.harness == harness;
    Ok(set
        .and_then(|id| all.iter().filter(mine).find(|p| p.id == id).cloned())
        .or_else(|| all.iter().find(mine).cloned()))
}

/// The profile a session of `agent` on `account` follows when its agent starts (FR-L17): the one
/// new sessions follow ([`effective`]) when it holds the account, else the harness's first that
/// does. `None` for a session on the server's own login or on an account no profile holds. Found
/// from the account, so a project's override and an account the user chose are followed too. A
/// harness that cannot have accounts (Antigravity) always follows its default one.
pub fn followed(store: &Store, agent: AgentKind, account: Option<&str>) -> anyhow::Result<Option<Profile>> {
    if super::isolation(agent).is_err() {
        return effective(store, agent);
    }
    let Some(account) = account else { return Ok(None) };
    let holds = |p: &Profile| p.body.harness == agent.as_str() && p.body.accounts.iter().any(|a| a == account);
    if let Some(p) = effective(store, agent)?.filter(holds) {
        return Ok(Some(p));
    }
    Ok(list(store)?.into_iter().find(holds))
}

/// The kind of an API-key provider that was made for a profile's proxy alone.
pub const PROXY_KEY_KIND: &str = "model-proxy";

/// Delete the key `old` named for its proxy, when it was made for that and no profile names it any
/// more: no screen shows such a key, so nobody could delete it later.
pub(crate) fn drop_unused_key(conn: &Connection, old: Option<&Profile>) -> anyhow::Result<()> {
    if let Some(id) = old.and_then(|p| p.body.proxy_provider.as_deref()) {
        conn.execute(
            "DELETE FROM api_providers WHERE id = ?1 AND kind = ?2
             AND NOT EXISTS (SELECT 1 FROM agent_profiles WHERE json_extract(body, '$.proxy_provider') = ?1)",
            params![id, PROXY_KEY_KIND],
        )?;
    }
    Ok(())
}

/// The names of the profiles whose proxy takes its key from provider `id`.
pub(crate) fn using_provider(store: &Store, id: &str) -> anyhow::Result<Vec<String>> {
    let mine = |p: &Profile| p.body.proxy_provider.as_deref() == Some(id);
    Ok(list(store)?.into_iter().filter(mine).map(|p| p.body.name).collect())
}
