//! Central MCP server registry (SPEC FR-A7).
//!
//! The user adds an MCP server once (`/api/mcp`, [`api`]); every agent session that supports
//! MCP gets it at process start, through [`StartRequest::mcp_servers`], the same path as the
//! project browser (FR-R3, `crate::browser::agent`), so Claude Code receives it in
//! `--mcp-config`, Codex as `-c mcp_servers.<name>.…` overrides and Antigravity in its session
//! root's `mcp_config.json`. A server applies to every project (`scope: "all"`) or to one
//! (`"project:<name>"`), and can be switched off without deleting it. Within its scope, a session
//! gets it behind the Ember MCP gateway ([`gateway`], `ember-a2a mcp gateway`), whatever its
//! Tools access (FR-S14, `crate::api::tools::access`): the gateway asks the server ([`calls`])
//! before each tool call, which reads the access for the session's project, agent kind and
//! session at that moment, so any access change reaches a running agent's next call.
//!
//! # Secrets
//!
//! A server's environment is usually where its credentials go (`GITHUB_TOKEN`, …), so every
//! value is treated as a secret:
//! - sealed at rest with the server key (`accounts::secrets::SecretBox`), bound to the row;
//! - never returned: [`McpEntry`] carries the variable names only (`env_keys`);
//! - never on an agent's command line: the gateway gets it in its environment and passes it to the
//!   server it starts; Claude Code reads it from a private `0600` config file,
//!   Codex from its process environment through `env_vars`, Antigravity from a private `0600`
//!   `mcp_config.json` in its `0700` session root (see the adapters);
//! - never logged (the `Debug` of [`McpServer`] and [`McpEntry`] prints the names, and only the number
//!   of arguments, which may be secrets too) and never an event, so it cannot
//!   reach a transcript or the push channel.

pub mod api;
pub mod calls;
pub mod gateway;
mod http;
pub mod schema;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::accounts::secrets::SecretBox;
use crate::agents::{McpServer, StartRequest};
use crate::session::{StartConfigHook, Sessions};
use crate::store::{now_ms, SessionRecord, Store};

const AAD_PREFIX: &str = "ember/mcp-env/v1:";

/// Names the registry may not use: the project browser's server (FR-R3).
pub const RESERVED_NAMES: &[&str] = &[crate::browser::agent::MCP_NAME];

/// Which sessions a registry server applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpScope {
    All,
    Project(String),
}

impl McpScope {
    pub fn parse(s: &str) -> Result<McpScope, McpError> {
        let s = s.trim();
        if s == "all" {
            return Ok(McpScope::All);
        }
        match s.strip_prefix("project:") {
            Some(p) if !p.trim().is_empty() => Ok(McpScope::Project(p.to_string())),
            _ => Err(McpError::BadRequest(format!(
                "scope must be \"all\" or \"project:<name>\" (got {s:?})"
            ))),
        }
    }

    pub fn as_string(&self) -> String {
        match self {
            McpScope::All => "all".into(),
            McpScope::Project(p) => format!("project:{p}"),
        }
    }

    pub fn applies_to(&self, project: &str) -> bool {
        match self {
            McpScope::All => true,
            McpScope::Project(p) => p == project,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    #[default]
    Stdio,
    Http,
}

impl McpTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }
}

/// A registry entry as clients see it: no environment values, only their names.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct McpEntry {
    pub id: String,
    pub name: String,
    pub command: String,
    pub transport: McpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip)]
    http_revision: Option<String>,
    pub args: Vec<String>,
    /// Names of the environment variables set for the server (values are never returned).
    pub env_keys: Vec<String>,
    pub enabled: bool,
    /// `all` or `project:<name>`.
    pub scope: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// An argument may be a secret and a URL may carry one: the arguments show as their number, the
/// URL as clients see it.
impl std::fmt::Debug for McpEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpEntry")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("command", &self.command)
            .field("transport", &self.transport)
            .field("url", &self.url.as_deref().map(crate::computers::url_for_clients))
            .field("http_revision", &self.http_revision)
            .field("arg_count", &self.args.len())
            .field("env_keys", &self.env_keys)
            .field("enabled", &self.enabled)
            .field("scope", &self.scope)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// `POST /api/mcp`. No `Debug`: `env` holds secrets.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMcp {
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub transport: McpTransport,
    pub url: Option<String>,
    pub credential: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "all_scope")]
    pub scope: String,
}

fn yes() -> bool {
    true
}

fn all_scope() -> String {
    "all".into()
}

/// `PATCH /api/mcp/{id}`: `None` leaves a field alone. `env` is merged: a string sets that
/// variable, `null` removes it, unnamed variables stay. No `Debug`: `env` holds secrets.
#[derive(Default, Deserialize)]
pub struct McpPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    pub url: Option<String>,
    #[serde(default, deserialize_with = "credential_change")]
    pub credential: Option<Option<String>>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, Option<String>>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub scope: Option<String>,
}

fn credential_change<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("MCP server {0} not found")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("an MCP server named {0:?} already exists")]
    Conflict(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<rusqlite::Error> for McpError {
    fn from(e: rusqlite::Error) -> Self {
        McpError::Other(e.into())
    }
}

/// A name the agents can use as an MCP server name and Codex as a TOML bare key.
pub fn validate_name(name: &str) -> Result<(), McpError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err(McpError::BadRequest(format!(
            "MCP server name {name:?} must be 1-64 letters, digits, '-' or '_'"
        )));
    }
    if RESERVED_NAMES.contains(&name) {
        return Err(McpError::BadRequest(format!("MCP server name {name:?} is reserved")));
    }
    Ok(())
}

/// A portable environment variable name, and not one the gateway owns
/// ([`gateway::GATEWAY_ENV`]). The error never contains a value.
pub fn validate_env_key(key: &str) -> Result<(), McpError> {
    let mut chars = key.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        return Err(McpError::BadRequest(format!("environment variable name {key:?} is not valid")));
    }
    if gateway::GATEWAY_ENV.contains(&key) {
        return Err(McpError::BadRequest(format!("environment variable name {key:?} is reserved for Ember")));
    }
    Ok(())
}

/// What a session's agent needs to run the gateway, from its start request's environment: the
/// `ember-a2a` binary, the server's URL and the session's runtime token (made by the A2A start
/// hook, `crate::a2a`). No `Debug`: the token is a secret.
pub struct GatewayEnv {
    pub cli: String,
    pub url: String,
    pub token: String,
}

impl GatewayEnv {
    /// `EMBER_A2A_BIN`, `EMBER_URL` and `EMBER_RUNTIME_TOKEN` of `env` (the last non-empty value
    /// of each), or `None` when one is missing.
    pub fn from_start_env(env: &[(String, String)]) -> Option<GatewayEnv> {
        let value = |name: &str| env.iter().rev().find(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.clone());
        Some(GatewayEnv { cli: value("EMBER_A2A_BIN")?, url: value("EMBER_URL")?, token: value("EMBER_RUNTIME_TOKEN")? })
    }
}

fn validate_command(command: &str) -> Result<(), McpError> {
    if command.trim().is_empty() {
        return Err(McpError::BadRequest("command must not be empty".into()));
    }
    Ok(())
}

fn aad(id: &str) -> Vec<u8> {
    format!("{AAD_PREFIX}{id}").into_bytes()
}

/// The registry: the `mcp_servers` table plus the key that seals environments.
pub struct McpRegistry {
    store: Arc<Store>,
    secrets: SecretBox,
    http_credentials: BTreeMap<String, Zeroizing<String>>,
}

const COLUMNS: &str = "id, name, command, args, env_keys, enabled, scope, created_at, updated_at, http_url, http_revision";

fn row_to_entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpEntry> {
    let args: String = r.get(3)?;
    let keys: String = r.get(4)?;
    let url: Option<String> = r.get(9)?;
    Ok(McpEntry {
        id: r.get(0)?,
        name: r.get(1)?,
        command: r.get(2)?,
        transport: if url.is_some() { McpTransport::Http } else { McpTransport::Stdio },
        url,
        http_revision: r.get(10)?,
        args: serde_json::from_str(&args).unwrap_or_default(),
        env_keys: serde_json::from_str(&keys).unwrap_or_default(),
        enabled: r.get(5)?,
        scope: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

type SealedEnvironment = (String, Option<Vec<u8>>, Option<Vec<u8>>);

impl McpRegistry {
    /// The registry in `store`, sealing with `<data dir>/secret.key` (created if missing; the same
    /// key as API-provider keys, FR-U5).
    pub fn open(store: Arc<Store>, data_dir: &Path) -> anyhow::Result<Arc<McpRegistry>> {
        let secrets = SecretBox::open_or_create(&data_dir.join("secret.key"))?;
        let http_credentials = http::load_credentials(&data_dir.join("mcp-http-credentials.json"))?;
        Ok(Self::with_http_credentials(store, secrets, http_credentials))
    }

    pub fn with_secrets(store: Arc<Store>, secrets: SecretBox) -> Arc<McpRegistry> {
        Self::with_http_credentials(store, secrets, BTreeMap::new())
    }

    fn with_http_credentials(
        store: Arc<Store>,
        secrets: SecretBox,
        http_credentials: BTreeMap<String, Zeroizing<String>>,
    ) -> Arc<McpRegistry> {
        Arc::new(McpRegistry {
            store,
            secrets,
            http_credentials,
        })
    }

    fn validate_http_credential(&self, alias: Option<&str>) -> Result<(), McpError> {
        if alias.is_some_and(|alias| !self.http_credentials.contains_key(alias)) {
            return Err(McpError::BadRequest("Unknown provisioned MCP credential".into()));
        }
        Ok(())
    }

    fn http_credential(&self, id: &str, revision: &str) -> anyhow::Result<Option<&str>> {
        let alias: Option<String> = self.store.conn().query_row(
            "SELECT http_credential FROM mcp_servers WHERE id = ?1 AND http_revision = ?2 AND enabled = 1",
            params![id, revision],
            |r| r.get(0),
        )?;
        alias
            .map(|alias| self.http_credentials.get(&alias).map(|value| value.as_str())
                .context("Provisioned MCP credential is unavailable"))
            .transpose()
    }

    /// Something that can change a tool's mode for a session changed: the Tools access of any
    /// tool (`crate::api::tools`), or this registry's switch, scope or entries. The signal is the
    /// store's ([`Store::tool_access_changed`]), so a call held behind an integration tool set
    /// (FR-S14c) wakes too: a call held for approval reads the mode again ([`calls`], FR-S14).
    pub fn access_changed(&self) {
        self.store.tool_access_changed();
    }

    /// Wakes on each [`McpRegistry::access_changed`] after this call.
    pub fn watch_access(&self) -> tokio::sync::watch::Receiver<u64> {
        self.store.watch_tool_access()
    }

    /// Give every agent process this registry's servers (a start-config hook).
    pub fn install(self: &Arc<Self>, sessions: &Sessions) {
        sessions.add_start_config_hook(self.start_config_hook());
    }

    pub fn list(&self) -> anyhow::Result<Vec<McpEntry>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM mcp_servers ORDER BY name"))?;
        let rows = stmt.query_map([], row_to_entry)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get(&self, id: &str) -> Result<McpEntry, McpError> {
        self.store
            .conn()
            .query_row(&format!("SELECT {COLUMNS} FROM mcp_servers WHERE id = ?1"), params![id], row_to_entry)
            .optional()?
            .ok_or_else(|| McpError::NotFound(id.to_string()))
    }

    fn name_taken(&self, name: &str, except: Option<&str>) -> anyhow::Result<bool> {
        Ok(self
            .store
            .conn()
            .query_row(
                "SELECT 1 FROM mcp_servers WHERE name = ?1 AND (?2 IS NULL OR id != ?2)",
                params![name, except],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Seal `env` for row `id`: `(keys JSON, nonce, ciphertext)`, nonce/ciphertext `None` when
    /// empty.
    fn seal_env(
        &self,
        id: &str,
        env: &BTreeMap<String, String>,
    ) -> anyhow::Result<SealedEnvironment> {
        let keys: Vec<&String> = env.keys().collect();
        let keys_json = serde_json::to_string(&keys)?;
        if env.is_empty() {
            return Ok((keys_json, None, None));
        }
        let plain = Zeroizing::new(serde_json::to_vec(env)?);
        let (nonce, ct) = self.secrets.seal(&plain, &aad(id));
        Ok((keys_json, Some(nonce), Some(ct)))
    }

    /// The decrypted environment of server `id` (empty when it has none). For the start hook
    /// only; never send it to a client.
    fn env_of(&self, id: &str) -> anyhow::Result<BTreeMap<String, String>> {
        type EncryptedEnvironmentRow = (Option<Vec<u8>>, Option<Vec<u8>>);
        let row: Option<EncryptedEnvironmentRow> = self
            .store
            .conn()
            .query_row(
                "SELECT env_nonce, env_ciphertext FROM mcp_servers WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((Some(nonce), Some(ct))) = row else {
            return Ok(BTreeMap::new());
        };
        let plain = self
            .secrets
            .open(&nonce, &ct, &aad(id))
            .map_err(|_| anyhow::anyhow!("MCP server environment failed to decrypt (wrong secret.key or tampered row)"))?;
        serde_json::from_slice(&plain).context("stored MCP environment is not a JSON object")
    }

    pub fn add(&self, new: NewMcp) -> Result<McpEntry, McpError> {
        let name = new.name.trim().to_string();
        validate_name(&name)?;
        match new.transport {
            McpTransport::Stdio => {
                validate_command(&new.command)?;
                if new.url.is_some() || new.credential.is_some() {
                    return Err(McpError::BadRequest("Stdio MCP accepts a command and environment".into()));
                }
                for key in new.env.keys() {
                    validate_env_key(key)?;
                }
            }
            McpTransport::Http => {
                if !new.command.is_empty() || !new.args.is_empty() || !new.env.is_empty() {
                    return Err(McpError::BadRequest("HTTP MCP accepts a URL and provisioned credential".into()));
                }
                http::validate_url(new.url.as_deref().unwrap_or_default())?;
                self.validate_http_credential(new.credential.as_deref())?;
            }
        }
        let scope = McpScope::parse(&new.scope)?;
        if self.name_taken(&name, None)? {
            return Err(McpError::Conflict(name));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (keys, nonce, ct) = self.seal_env(&id, &new.env)?;
        let http_revision = (new.transport == McpTransport::Http).then(|| uuid::Uuid::new_v4().to_string());
        let now = now_ms();
        self.store.conn().execute(
            "INSERT INTO mcp_servers (id, name, command, args, env_keys, env_nonce, env_ciphertext, enabled, scope, created_at, updated_at, http_url, http_credential, http_revision)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11, ?12, ?13)",
            params![
                id,
                name,
                new.command,
                serde_json::to_string(&new.args).map_err(anyhow::Error::from)?,
                keys,
                nonce,
                ct,
                new.enabled,
                scope.as_string(),
                now,
                new.url,
                new.credential,
                http_revision,
            ],
        )?;
        self.get(&id)
    }

    pub fn update(&self, id: &str, patch: McpPatch) -> Result<McpEntry, McpError> {
        let current = self.get(id)?;
        let name = match &patch.name {
            Some(n) => {
                let n = n.trim().to_string();
                validate_name(&n)?;
                if self.name_taken(&n, Some(id))? {
                    return Err(McpError::Conflict(n));
                }
                n
            }
            None => current.name.clone(),
        };
        match current.transport {
            McpTransport::Stdio => {
                if patch.url.is_some() || patch.credential.is_some() {
                    return Err(McpError::BadRequest("Stdio MCP accepts a command and environment".into()));
                }
                if let Some(command) = &patch.command {
                    validate_command(command)?;
                }
            }
            McpTransport::Http => {
                if patch.command.is_some() || patch.args.is_some() || patch.env.is_some() {
                    return Err(McpError::BadRequest("HTTP MCP accepts a URL and provisioned credential".into()));
                }
                if let Some(url) = &patch.url {
                    http::validate_url(url)?;
                }
                if let Some(alias) = &patch.credential {
                    self.validate_http_credential(alias.as_deref())?;
                }
            }
        }
        let scope = match &patch.scope {
            Some(s) => McpScope::parse(s)?.as_string(),
            None => current.scope.clone(),
        };
        let now = now_ms();
        let conn_args = patch.args.as_ref().map(serde_json::to_string).transpose().map_err(anyhow::Error::from)?;
        if let Some(changes) = &patch.env {
            for key in changes.keys() {
                validate_env_key(key)?;
            }
            let mut env = self.env_of(id)?;
            for (k, v) in changes {
                match v {
                    Some(v) => {
                        env.insert(k.clone(), v.clone());
                    }
                    None => {
                        env.remove(k);
                    }
                }
            }
            let (keys, nonce, ct) = self.seal_env(id, &env)?;
            self.store.conn().execute(
                "UPDATE mcp_servers SET env_keys = ?2, env_nonce = ?3, env_ciphertext = ?4 WHERE id = ?1",
                params![id, keys, nonce, ct],
            )?;
        }
        let http_revision = (patch.url.is_some() || patch.credential.is_some()).then(|| uuid::Uuid::new_v4().to_string());
        self.store.conn().execute(
            "UPDATE mcp_servers SET name = ?2, command = COALESCE(?3, command), args = COALESCE(?4, args),
                 enabled = COALESCE(?5, enabled), scope = ?6, updated_at = ?7,
                 http_url = COALESCE(?8, http_url),
                 http_credential = CASE WHEN ?9 THEN ?10 ELSE http_credential END,
                 http_revision = COALESCE(?11, http_revision)
             WHERE id = ?1",
            params![id, name, patch.command, conn_args, patch.enabled, scope, now,
                patch.url, patch.credential.is_some(), patch.credential.flatten(), http_revision],
        )?;
        self.access_changed();
        self.get(id)
    }

    pub fn delete(&self, id: &str) -> Result<(), McpError> {
        let n = self.store.conn().execute("DELETE FROM mcp_servers WHERE id = ?1", params![id])?;
        if n == 0 {
            return Err(McpError::NotFound(id.to_string()));
        }
        self.access_changed();
        Ok(())
    }

    /// The enabled registry entry `id` and its effective mode for the session `rec`, when its
    /// `scope` covers the session's project; `None` when it is gone, off or out of scope. Read at
    /// each start and at each tool call (FR-S14), so a change applies to the next one.
    pub(crate) fn mode_for(
        &self,
        id: &str,
        rec: &SessionRecord,
    ) -> anyhow::Result<Option<(McpEntry, crate::api::tools::access::AccessMode)>> {
        use crate::api::tools::access::{self, ToolKind};

        let entry = match self.get(id) {
            Ok(e) => e,
            Err(McpError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(anyhow::anyhow!("{e:#}")),
        };
        let applies = McpScope::parse(&entry.scope).map(|s| s.applies_to(&rec.project)).unwrap_or(false);
        if !entry.enabled || !applies {
            return Ok(None);
        }
        let policy = access::read(&self.store.conn(), ToolKind::Mcp, &entry.id)?;
        let mode = policy.effective(&rec.project, rec.agent.as_str(), &rec.id);
        Ok(Some((entry, mode)))
    }

    /// The servers a session starts with, as the adapters take them: each enabled server whose
    /// `scope` covers the session's project, behind the gateway
    /// (`<ember-a2a> mcp gateway <id> -- <command> <args...>`) under the server's own name, with
    /// the server's environment and the gateway's `EMBER_URL` and `EMBER_RUNTIME_TOKEN`. Its Tools
    /// access (FR-S14) is not read here: deny included, the gateway applies it at each call, so a
    /// change from deny to allow reaches the running agent too. A server whose environment cannot
    /// be decrypted is left out (logged by name).
    pub fn servers_for(&self, rec: &SessionRecord, gateway: &GatewayEnv) -> anyhow::Result<Vec<McpServer>> {
        let mut out = Vec::new();
        for e in self.list()? {
            if self.mode_for(&e.id, rec)?.is_none() {
                continue;
            }
            let mut args = vec!["mcp".to_string(), gateway::SUBCOMMAND.to_string(), e.id.clone()];
            let mut env = Vec::new();
            match e.transport {
                McpTransport::Stdio => {
                    let stored_env = match self.env_of(&e.id) {
                        Ok(env) => env,
                        Err(err) => {
                            tracing::warn!(mcp = %e.name, "MCP server left out: {err:#}");
                            continue;
                        }
                    };
                    env.extend(stored_env);
                    args.push("--".to_string());
                    args.push(e.command);
                    args.extend(e.args);
                }
                McpTransport::Http => args.push("--http".to_string()),
            }
            env.push(("EMBER_URL".to_string(), gateway.url.clone()));
            env.push(("EMBER_RUNTIME_TOKEN".to_string(), gateway.token.clone()));
            out.push(McpServer {
                name: e.name,
                command: gateway.cli.clone(),
                args,
                startup_timeout_secs: None,
                always_load: false,
                env,
            });
        }
        Ok(out)
    }

    /// Add the registry's servers for the session (`servers_for`) to `req`, after whatever
    /// earlier hooks added (the project browser). A name already present is not added twice.
    /// Each added server gets the allow rule `mcp__<name>__*`: Ember decides every call of it, so
    /// a harness that asks for MCP tools by itself (Claude Code's `--allowedTools`) does not ask
    /// a second time.
    /// Without the gateway's environment (no `ember-a2a`, no runtime token) nothing is added: a
    /// server attached without the gateway would escape the session's Tools access.
    pub fn configure_start(&self, rec: &SessionRecord, req: &mut StartRequest) -> anyhow::Result<()> {
        let Some(gateway) = GatewayEnv::from_start_env(&req.env) else {
            if !self.list()?.is_empty() {
                tracing::warn!(session = %rec.id, "registry MCP servers not attached: the MCP gateway needs ember-a2a and a runtime token for this session");
            }
            return Ok(());
        };
        for server in self.servers_for(rec, &gateway)? {
            if req.mcp_servers.iter().any(|s| s.name == server.name) {
                tracing::warn!(mcp = %server.name, session = %rec.id, "MCP server name already in use for this session; registry entry skipped");
                continue;
            }
            let rule = format!("mcp__{}__*", server.name);
            if !req.allowed_tools.contains(&rule) {
                req.allowed_tools.push(rule);
            }
            req.mcp_servers.push(server);
        }
        Ok(())
    }

    pub fn start_config_hook(self: &Arc<Self>) -> StartConfigHook {
        let weak = Arc::downgrade(self);
        Arc::new(move |rec: &SessionRecord, req: &mut StartRequest| match weak.upgrade() {
            Some(reg) => {
                // A broken registry must not stop the agent: log and start without it.
                if let Err(e) = reg.configure_start(rec, req) {
                    tracing::warn!(session = %rec.id, "MCP registry unavailable for this start: {e:#}");
                }
                Ok(())
            }
            None => Ok(()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentKind;

    fn registry() -> (Arc<Store>, Arc<McpRegistry>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let reg = McpRegistry::with_secrets(store.clone(), SecretBox::ephemeral());
        (store, reg)
    }

    fn new(name: &str, scope: &str, env: &[(&str, &str)]) -> NewMcp {
        NewMcp {
            name: name.into(),
            command: "/usr/local/bin/mcp".into(),
            transport: McpTransport::Stdio,
            url: None,
            credential: None,
            args: vec!["--stdio".into()],
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            enabled: true,
            scope: scope.into(),
        }
    }

    /// An argument (`--api-key ...`) is as secret as a variable (FR-A7): no `{:?}` of what carries
    /// it shows it.
    #[test]
    fn no_debug_shows_an_argument() {
        let args = || vec!["--api-key".to_string(), "sk_SECRET".to_string()];
        let (_, reg) = registry();
        let entry = reg.add(NewMcp { args: args(), ..new("github", "all", &[]) }).unwrap();
        let server = McpServer { name: "github".into(), args: args(), ..Default::default() };
        let mut acp = crate::agents::acp::AcpConfig::preset("omp", None).unwrap();
        acp.args = args();
        let shim = crate::session_shim::ShimSpec {
            session: "s".into(),
            program: "codex".into(),
            args: args(),
            cwd: "/w".into(),
            env: Vec::new(),
            mem_limit_bytes: None,
            mem_poll_ms: None,
            linger_secs: None,
        };
        for shown in [format!("{entry:?}"), format!("{server:?}"), format!("{acp:?}"), format!("{shim:?}")] {
            assert!(!shown.contains("SECRET"), "{shown}");
            assert!(shown.contains("arg_count: 2"), "{shown}");
        }
        let http = McpEntry { url: Some("https://user:pw_SECRET@mcp.example/x".into()), ..entry };
        assert!(!format!("{http:?}").contains("SECRET"), "{http:?}");
    }

    #[test]
    fn env_is_sealed_listed_by_name_and_merged_on_update() {
        let (store, reg) = registry();
        let e = reg.add(new("github", "all", &[("GITHUB_TOKEN", "ghp_SECRET_1"), ("LOG", "debug")])).unwrap();
        assert_eq!(e.env_keys, ["GITHUB_TOKEN", "LOG"]);
        let json = serde_json::to_string(&reg.list().unwrap()).unwrap();
        assert!(!json.contains("SECRET"), "{json}");
        assert!(!json.contains("debug"), "{json}");

        // Not in the database in the clear.
        let ct: Vec<u8> = store
            .conn()
            .query_row("SELECT env_ciphertext FROM mcp_servers WHERE id = ?1", [&e.id], |r| r.get(0))
            .unwrap();
        assert!(!ct.windows(6).any(|w| w == b"SECRET"));

        let mut changes = BTreeMap::new();
        changes.insert("LOG".to_string(), None);
        changes.insert("EXTRA".to_string(), Some("x".to_string()));
        let e2 = reg.update(&e.id, McpPatch { env: Some(changes), enabled: Some(false), ..Default::default() }).unwrap();
        assert_eq!(e2.env_keys, ["EXTRA", "GITHUB_TOKEN"]);
        assert!(!e2.enabled);
        let env = reg.env_of(&e.id).unwrap();
        assert_eq!(env.get("GITHUB_TOKEN").map(String::as_str), Some("ghp_SECRET_1"));
        assert!(!env.contains_key("LOG"));
    }

    #[test]
    fn validation_and_conflicts() {
        let (_, reg) = registry();
        assert!(matches!(reg.add(new("bad name", "all", &[])), Err(McpError::BadRequest(_))));
        assert!(matches!(reg.add(new("ember-browser", "all", &[])), Err(McpError::BadRequest(_))));
        assert!(matches!(reg.add(new("x", "everyone", &[])), Err(McpError::BadRequest(_))));
        assert!(matches!(reg.add(new("x", "project:", &[])), Err(McpError::BadRequest(_))));
        let err = reg.add(new("x", "all", &[("1BAD", "sekrit-value")])).err().unwrap();
        assert!(!err.to_string().contains("sekrit"), "errors never echo values");
        reg.add(new("x", "all", &[])).unwrap();
        assert!(matches!(reg.add(new("x", "all", &[])), Err(McpError::Conflict(_))));
        assert!(matches!(reg.delete("nope"), Err(McpError::NotFound(_))));
    }

    #[test]
    fn start_requests_get_enabled_servers_in_scope_after_the_browser() {
        let (store, reg) = registry();
        reg.add(new("everywhere", "all", &[("TOKEN", "t-1")])).unwrap();
        reg.add(new("acme-only", "project:acme", &[])).unwrap();
        reg.add(new("other-only", "project:other", &[])).unwrap();
        let off = reg.add(new("off", "all", &[])).unwrap();
        reg.update(&off.id, McpPatch { enabled: Some(false), ..Default::default() }).unwrap();

        let rec = store.create_session("acme", AgentKind::ClaudeCode, "/tmp", None, "t").unwrap();
        let mut req = StartRequest::default();
        req.mcp_servers.push(McpServer { name: "ember-browser".into(), command: "npx".into(), ..Default::default() });
        // No gateway environment: nothing from the registry is attached.
        reg.start_config_hook()(&rec, &mut req).unwrap();
        assert_eq!(req.mcp_servers.len(), 1);

        req.env = vec![
            ("EMBER_A2A_BIN".into(), "/opt/ember/ember-a2a".into()),
            ("EMBER_URL".into(), "http://127.0.0.1:8740".into()),
            ("EMBER_RUNTIME_TOKEN".into(), "rt-1".into()),
        ];
        reg.start_config_hook()(&rec, &mut req).unwrap();
        let names: Vec<&str> = req.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["ember-browser", "acme-only", "everywhere"]);
        let every = req.mcp_servers.iter().find(|s| s.name == "everywhere").unwrap();
        let id = reg.list().unwrap().into_iter().find(|e| e.name == "everywhere").unwrap().id;
        assert_eq!(every.command, "/opt/ember/ember-a2a");
        assert_eq!(every.args, ["mcp", "gateway", id.as_str(), "--", "/usr/local/bin/mcp", "--stdio"]);
        assert_eq!(
            every.env,
            [
                ("TOKEN".to_string(), "t-1".to_string()),
                ("EMBER_URL".to_string(), "http://127.0.0.1:8740".to_string()),
                ("EMBER_RUNTIME_TOKEN".to_string(), "rt-1".to_string()),
            ]
        );
        assert!(!format!("{req:?}").contains("t-1"), "Debug never prints values");
        // Ember decides every call of these servers: the harness gets one allow rule per server.
        assert_eq!(req.allowed_tools, ["mcp__acme-only__*", "mcp__everywhere__*"]);
    }

    #[test]
    fn fr_s14_the_gateway_variables_are_reserved() {
        let (_, reg) = registry();
        for key in crate::mcp::gateway::GATEWAY_ENV {
            let err = reg.add(new("x", "all", &[(key, "v")])).err().unwrap();
            assert!(matches!(err, McpError::BadRequest(_)), "{key}");
        }
    }
}
