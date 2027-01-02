//! Several accounts per agent, usage and routing (SPEC FR-U1, FR-U2, FR-U3, FR-U5).
//!
//! ChatGPT accounts (Sign in with ChatGPT, FR-U4) are a separate kind in [`crate::chatgpt`]: they
//! hold OAuth tokens rather than an agent CLI's config directory, are never routed to agent
//! sessions, and their per-day usage is merged into [`Accounts::usage_since`].
//!
//! # Isolation without patching the agent (E2, FR-U1)
//!
//! Each account is a directory under `<data dir>/accounts/<id>` (mode `0700`) that the agent CLI
//! is pointed at through its own, documented configuration-root variable. Everything the CLI keeps
//! per user (credentials, settings, native session files) then lives there, so two accounts of
//! one agent never share credentials or settings, and the vendor binary is unchanged.
//!
//! | Agent | Variable | Sources | Verified (2026-10-03) |
//! | ----- | -------- | ------- | --------------------- |
//! | Claude Code | `CLAUDE_CONFIG_DIR` | Claude Code docs, "Environment variables" (code.claude.com/docs/en/env-vars): where Claude Code keeps its configuration and data files; the 2.1.288 binary also validates it (it must be an absolute path). | `CLAUDE_CONFIG_DIR=<empty tmp> claude auth status` (2.1.288) printed `"loggedIn": false`, `"authMethod": "none"`, `"configDirectory": <tmp>`, `"projectsDirectory": <tmp>/projects`, and wrote only `<tmp>/.claude.json` and `<tmp>/backups/`; the same command without the variable reports the real login as `"loggedIn": true`. So the macOS keychain login of the default config is not picked up by another config dir. |
//! | Codex | `CODEX_HOME` | Codex docs (github.com/openai/codex `docs/config.md`, developers.openai.com/codex/config): defaults to `~/.codex`, holds `config.toml`, `auth.json` and `sessions/`; `codex login --help` (0.155.1) refers to `~/.codex/config.toml`; `cli_auth_credentials_store` (file/keyring) is read from that config. | `CODEX_HOME=<empty tmp> codex login status` (0.155.1) printed `Not logged in` (exit 1) and created only `<tmp>/tmp/`; without the variable it prints `Logged in using ChatGPT`. |
//! | Gemini CLI (ACP `gemini`) | `GEMINI_CLI_HOME`, plus `GEMINI_FORCE_FILE_STORAGE=true` | Read from source at google-gemini/gemini-cli v0.70.0 (also present in v0.40.0), not run: `packages/core/src/utils/paths.ts` `homedir()` returns `GEMINI_CLI_HOME` when set, and `Storage` (`config/storage.ts`) puts `.gemini/` (settings, `oauth_creds.json`) under it; `docs/reference/configuration.md` documents the variable ("keeping CLI state isolated"). A key or token kept through `HybridTokenStorage` (the API key entered in the CLI, `apiKeyCredentialStorage.ts`; OAuth with `GEMINI_FORCE_ENCRYPTED_FILE_STORAGE`) goes to the OS keychain under a fixed service name, which every account would share; `GEMINI_FORCE_FILE_STORAGE=true` (`services/keychainService.ts`) sends it to `FileKeychain`, `<GEMINI_CLI_HOME>/.gemini/gemini-credentials.json` (`services/fileKeychain.ts`). | Not run: the CLI is not installed here. |
//! | OMP (ACP `omp`) | `PI_CODING_AGENT_DIR`, plus `OMP_PROFILE=default` | Read from source at can1357/oh-my-pi v19.1.0 (same code in v18.5.0), not run: `packages/utils/src/dirs.ts` takes the agent directory from `PI_CODING_AGENT_DIR` (default `~/.omp/agent`), only in the default profile (`OMP_PROFILE` wins over `PI_PROFILE`; `default` means the default profile), and with an overridden agent dir the XDG data paths are not used; `agent.db`, the SQLite store of API keys and OAuth logins (`commands/auth.ts`, `getAgentDbPath`), lives in the agent dir. `docs/environment-variables.md` documents the override. | Not run: OMP is not installed here. |
//!
//! Any other ACP agent has no isolation Ember knows of, so [`Accounts::create`] refuses its
//! accounts with the reason, and an older row of such an agent is never routed: a session must not
//! run under a label that suggests a separate login while it shares the server's.
//!
//! Neither check logged anything in or out. Login is never automated here: the API returns the
//! exact command (the agent's own login, run with the account's variable) for the user to run on
//! the server, and [`Accounts::check_login`] runs the agent's read-only status command.
//!
//! Consequences: the account's native session files live in its directory, so resuming an Ember
//! session from the agent's own CLI needs the same variable set (FR-A4). Variables in the server's
//! own environment that override login (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CODEX_API_KEY`)
//! still reach every agent process and would defeat the separation; [`Accounts::install`] warns.
//!
//! # Routing (FR-U2, FR-U3)
//!
//! A session's account is chosen once, at creation, and stored on the session with the reason.
//! An explicitly requested account is used as is. Otherwise the router picks, among the agent's
//! accounts that are neither rate-limited nor known to be logged out, the one with the fewest
//! tokens used today (UTC), preferring the default account on ties, then the oldest. With no
//! accounts for an agent the session uses the server's own login (`account_id` = `None`); when
//! accounts exist but none is available, creation fails with the reason instead of falling back.
//!
//! # Rate limits
//!
//! Adapters emit [`AgentEvent::RateLimited`] from the agents' structured signals (Claude Code's
//! `rate_limit_event` with status `rejected`; Codex's `account/rateLimits/updated` and `error`
//! with `codexErrorInfo` `usageLimitExceeded` / `rateLimitExceeded`). As a fallback, an `Error`
//! whose text looks like a limit ([`limit_in_message`]) also marks the account. Without a reset
//! time the account is held back for [`DEFAULT_COOLDOWN_MS`]. A turn that completes on the
//! account clears the mark.

pub mod api;
pub mod profiles;
pub mod schema;
pub mod secrets;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::agents::AgentKind;
use crate::events::{AgentEvent, TurnOutcome};
use crate::session::{AccountChoice, Sessions};
use crate::store::{now_ms, Store, StoredEvent};
use secrets::SecretBox;

/// How long an account is held back after a limit with no known reset time.
pub const DEFAULT_COOLDOWN_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// How an agent is pointed at an account's directory (see the table in the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Isolation {
    /// The agent's own variable for its configuration root; set to the account's directory.
    pub dir_var: &'static str,
    /// Fixed variables that make the agent keep its credentials under that root.
    pub fixed: &'static [(&'static str, &'static str)],
}

impl Isolation {
    /// The variables for an account whose directory is `dir`: the directory variable first.
    pub fn env(&self, dir: &str) -> Vec<(String, String)> {
        let mut env = vec![(self.dir_var.to_string(), dir.to_string())];
        env.extend(self.fixed.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        env
    }
}

/// How accounts of `agent` are isolated, or why they cannot be (the reason for the user).
pub fn isolation(agent: AgentKind) -> Result<Isolation, String> {
    let dir = |dir_var: &'static str| -> Result<Isolation, String> { Ok(Isolation { dir_var, fixed: &[] }) };
    match agent {
        AgentKind::ClaudeCode => dir("CLAUDE_CONFIG_DIR"),
        AgentKind::Codex => dir("CODEX_HOME"),
        #[cfg(any(test, feature = "scripted-agent"))]
        AgentKind::Scripted => dir("EMBER_SCRIPTED_HOME"),
        AgentKind::Unknown(name) => Err(format!("unknown agent {}", name.as_str())),
        // agy has no configuration-directory variable (`~/.gemini` is fixed, agy 1.2.10).
        AgentKind::Antigravity => Err("Antigravity accounts are not supported yet: agy keeps its \
             login in ~/.gemini and has no variable to point it at another directory"
            .to_string()),
        AgentKind::Acp(name) => match name.as_str() {
            "gemini" => Ok(Isolation {
                dir_var: "GEMINI_CLI_HOME",
                fixed: &[("GEMINI_FORCE_FILE_STORAGE", "true")],
            }),
            "omp" => Ok(Isolation { dir_var: "PI_CODING_AGENT_DIR", fixed: &[("OMP_PROFILE", "default")] }),
            other => Err(format!(
                "accounts are not supported for the ACP agent {other}: Ember knows no variable or \
                 flag that makes it keep its credentials in another directory, so an account would \
                 silently share the server's login (supported ACP agents: gemini, omp)"
            )),
        },
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Account {
    pub id: String,
    pub agent: AgentKind,
    pub label: String,
    pub config_dir: String,
    /// `unknown` | `logged_in` | `logged_out`, as last checked.
    pub status: String,
    pub is_default: bool,
    /// Unix ms; the account is limited while this is in the future.
    pub limited_until: Option<i64>,
    pub limit_reason: Option<String>,
    pub created_at: i64,
    /// The latest usage the agent reported, in percent of the fullest window (FR-L20d).
    pub used_percent: Option<u8>,
    /// When that window resets (Unix ms); the figure no longer counts after it.
    pub usage_resets_at: Option<i64>,
}

impl Account {
    pub fn limited_at(&self, now: i64) -> bool {
        self.limited_until.is_some_and(|t| t > now)
    }

    /// The reported usage that still counts at `now`: none once its window has reset.
    pub fn used_at(&self, now: i64) -> Option<u8> {
        self.used_percent.filter(|_| self.usage_resets_at.is_none_or(|r| r > now))
    }
}

/// Tokens reported by agents for one account (or the server's own login) on one UTC day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DailyUsage {
    pub account_id: Option<String>,
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Number of `usage` events (≈ turns).
    pub reports: u64,
}

/// How the user logs an account in: the agent's own commands, with the account's variable.
#[derive(Debug, Clone, Serialize)]
pub struct LoginInstructions {
    pub env: HashMap<&'static str, String>,
    pub login: String,
    pub status: String,
    pub logout: String,
    pub note: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("account {0} not found")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub struct Accounts {
    store: Arc<Store>,
    root: PathBuf,
    secrets: SecretBox,
    bins: HashMap<AgentKind, PathBuf>,
}

const ACCOUNT_COLUMNS: &str = "id, agent, label, config_dir, status, is_default, limited_until, limit_reason, \
     created_at, used_percent, usage_resets_at";

fn row_to_account(r: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    let agent: String = r.get(1)?;
    Ok(Account {
        id: r.get(0)?,
        agent: AgentKind::from_stored(&agent),
        label: r.get(2)?,
        config_dir: r.get(3)?,
        status: r.get(4)?,
        is_default: r.get(5)?,
        limited_until: r.get(6)?,
        limit_reason: r.get(7)?,
        created_at: r.get(8)?,
        used_percent: r.get::<_, Option<i64>>(9)?.map(|p| p.clamp(0, 100) as u8),
        usage_resets_at: r.get(10)?,
    })
}

impl Accounts {
    /// `data_dir` holds `accounts/` and `secret.key`.
    pub fn open(store: Arc<Store>, data_dir: &Path) -> anyhow::Result<Arc<Accounts>> {
        let secrets = SecretBox::open_or_create(&data_dir.join("secret.key"))?;
        Self::with_secrets(store, &data_dir.join("accounts"), secrets)
    }

    pub fn with_secrets(
        store: Arc<Store>,
        root: &Path,
        secrets: SecretBox,
    ) -> anyhow::Result<Arc<Accounts>> {
        make_private_dir(root)?;
        let bins = HashMap::from([
            (
                AgentKind::ClaudeCode,
                bin_from_env("EMBER_CLAUDE_BIN", "claude"),
            ),
            (AgentKind::Codex, bin_from_env("EMBER_CODEX_BIN", "codex")),
        ]);
        Ok(Arc::new(Accounts {
            store,
            root: root.to_path_buf(),
            secrets,
            bins,
        }))
    }

    /// Override the CLI used for login checks and instructions (tests, custom installs).
    pub fn set_bin(self: &mut Arc<Self>, agent: AgentKind, bin: PathBuf) {
        Arc::get_mut(self)
            .expect("set_bin before sharing")
            .bins
            .insert(agent, bin);
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn secrets(&self) -> &SecretBox {
        &self.secrets
    }

    /// Apply accounts to `sessions`: the env of each agent start, the router, limit detection.
    pub fn install(self: &Arc<Self>, sessions: &Sessions) {
        for var in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "OMP_AUTH_BROKER_URL",
        ] {
            if std::env::var_os(var).is_some() {
                tracing::warn!(
                    "{var} is set in the server's environment; it reaches every agent process and \
                     may override per-account logins"
                );
            }
        }
        let this = self.clone();
        sessions.add_start_hook(Arc::new(move |rec| this.start_env(rec.agent, rec.account_id.as_deref())));
        let this = self.clone();
        // An error fails the start: on the harness's own provider the conversation would go to a
        // place the profile does not name.
        sessions.add_start_config_hook(Arc::new(move |rec, req| {
            req.env.extend(this.profile_proxy_env(rec)?);
            Ok(())
        }));
        let this = self.clone();
        sessions.add_event_hook(Arc::new(move |ev| {
            if let Err(e) = this.on_event(ev) {
                tracing::warn!(session = %ev.session_id, "account limit tracking failed: {e:#}");
            }
        }));
        let this = self.clone();
        sessions.set_account_router(Arc::new(move |agent, requested| {
            this.route(agent, requested)
        }));
    }

    /// The environment that isolates a session of `agent` on `account_id` (FR-U1). Empty for the
    /// server's own login (`None`), and for an agent without isolation: [`Accounts::route`] never
    /// picks such an account, so this only covers a session stored before that rule.
    pub fn start_env(&self, agent: AgentKind, account_id: Option<&str>) -> Vec<(String, String)> {
        match (account_id, isolation(agent)) {
            (Some(id), Ok(iso)) => iso.env(&self.dir_of(id)),
            _ => Vec::new(),
        }
    }

    /// The environment that sends the session's agent through the model proxy of the profile it
    /// follows (FR-L17, FR-U6). Read at every start, so a changed profile holds from the next one.
    /// Empty without a proxy.
    fn profile_proxy_env(&self, rec: &crate::store::SessionRecord) -> anyhow::Result<Vec<(String, String)>> {
        let Some(profile) = profiles::followed(&self.store, rec.agent, rec.account_id.as_deref())? else {
            return Ok(Vec::new());
        };
        let Some(endpoint) = &profile.body.proxy else { return Ok(Vec::new()) };
        let name = &profile.body.name;
        let key = match &profile.body.proxy_provider {
            Some(id) => {
                let key = secrets::provider_key(&self.store, &self.secrets, id)?
                    .ok_or_else(|| anyhow::anyhow!("the key of the model proxy of profile {name} was deleted"))?;
                Some(key.expose().to_string())
            }
            None => None,
        };
        crate::members::proxy_env(rec.agent, endpoint, key)
            .map_err(|e| anyhow::anyhow!("the model proxy of profile {name}: {e}"))
    }

    /// The account's directory. Derived from the id when the row is gone, so a session never
    /// silently runs under another login (FR-U2): the agent then reports not-logged-in.
    fn dir_of(&self, id: &str) -> String {
        match self.get(id) {
            Ok(Some(a)) => a.config_dir,
            _ => self.root.join(id).to_string_lossy().into_owned(),
        }
    }

    pub fn create(&self, agent: AgentKind, label: &str) -> anyhow::Result<Account> {
        if let Err(reason) = isolation(agent) {
            anyhow::bail!(reason);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let dir = self.root.join(&id);
        make_private_dir(&dir)?;
        let dir_str = dir.to_string_lossy().into_owned();
        self.store.conn().execute(
            "INSERT INTO accounts (id, agent, label, config_dir, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, agent.as_str(), label, dir_str, now_ms()],
        )?;
        Ok(self.get(&id)?.expect("just inserted"))
    }

    pub fn get(&self, id: &str) -> anyhow::Result<Option<Account>> {
        Ok(self
            .store
            .conn()
            .query_row(
                &format!("SELECT {ACCOUNT_COLUMNS} FROM accounts WHERE id = ?1"),
                params![id],
                row_to_account,
            )
            .optional()?)
    }

    pub fn list(&self, agent: Option<AgentKind>) -> anyhow::Result<Vec<Account>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM accounts WHERE (?1 IS NULL OR agent = ?1) ORDER BY created_at, rowid"
        ))?;
        let rows = stmt.query_map(params![agent.map(AgentKind::as_str)], row_to_account)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Delete an account and its directory (credentials included). Refused while sessions use
    /// it, since their account must not change (FR-U2).
    pub fn delete(&self, id: &str) -> Result<(), AccountError> {
        let acc = self
            .get(id)?
            .ok_or_else(|| AccountError::NotFound(id.into()))?;
        {
            let conn = self.store.conn();
            let used: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE account_id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .map_err(anyhow::Error::from)?;
            if used > 0 {
                return Err(AccountError::Conflict(format!(
                    "account {id} is used by {used} session(s); its sessions cannot change account"
                )));
            }
            // A project's choice holds for each of its new sessions (FR-L17): with the account gone
            // none of them could start.
            let project: Option<String> = conn
                .query_row(
                    "SELECT p.name FROM projects p, json_each(p.profile_overrides) o
                     WHERE p.profile_overrides IS NOT NULL AND o.value = ?1 ORDER BY p.name LIMIT 1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(anyhow::Error::from)?;
            if let Some(project) = project {
                return Err(AccountError::Conflict(format!("account {id} is the choice of project {project}; change it there first")));
            }
            conn.execute("DELETE FROM accounts WHERE id = ?1", params![id])
                .map_err(anyhow::Error::from)?;
        }
        let dir = PathBuf::from(&acc.config_dir);
        if dir.starts_with(&self.root) && dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
        }
        Ok(())
    }

    /// Make `id` its agent's default account (preferred by the router on ties).
    pub fn set_default(&self, id: &str) -> Result<Account, AccountError> {
        let acc = self
            .get(id)?
            .ok_or_else(|| AccountError::NotFound(id.into()))?;
        {
            let mut conn = self.store.conn();
            let tx = conn.transaction().map_err(anyhow::Error::from)?;
            tx.execute(
                "UPDATE accounts SET is_default = 0 WHERE agent = ?1",
                params![acc.agent.as_str()],
            )
            .map_err(anyhow::Error::from)?;
            tx.execute(
                "UPDATE accounts SET is_default = 1 WHERE id = ?1",
                params![id],
            )
            .map_err(anyhow::Error::from)?;
            tx.commit().map_err(anyhow::Error::from)?;
        }
        Ok(self.get(id)?.expect("exists"))
    }

    pub fn set_limit(&self, id: &str, until: i64, reason: &str) -> anyhow::Result<()> {
        self.store.conn().execute(
            "UPDATE accounts SET limited_until = ?2, limit_reason = ?3 WHERE id = ?1",
            params![id, until, reason],
        )?;
        Ok(())
    }

    pub fn clear_limit(&self, id: &str) -> anyhow::Result<()> {
        self.store.conn().execute(
            "UPDATE accounts SET limited_until = NULL, limit_reason = NULL WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    fn set_status(&self, id: &str, status: &str) -> anyhow::Result<()> {
        self.store.conn().execute(
            "UPDATE accounts SET status = ?2 WHERE id = ?1",
            params![id, status],
        )?;
        Ok(())
    }

    /// The agent's own login/status/logout commands for this account.
    pub fn login_instructions(&self, acc: &Account) -> LoginInstructions {
        let env = isolation(acc.agent).map(|iso| iso.env(&acc.config_dir)).unwrap_or_default();
        let bin = match (self.bins.get(&acc.agent), acc.agent) {
            (Some(b), _) => b.clone(),
            (None, AgentKind::Acp(name)) if name.as_str() == "gemini" => {
                bin_from_env("EMBER_GEMINI_BIN", "gemini")
            }
            (None, AgentKind::Acp(name)) if name.as_str() == "omp" => bin_from_env("EMBER_OMP_BIN", "omp"),
            (None, agent) => agent.as_str().into(),
        };
        let mut prefix: String = env
            .iter()
            .map(|(k, v)| format!("{k}={} ", shell_quote(v)))
            .collect();
        prefix.push_str(&shell_quote(&bin.to_string_lossy()));
        let (login, status, logout, note) = match acc.agent {
            AgentKind::ClaudeCode => (
                format!("{prefix} auth login"),
                format!("{prefix} auth status"),
                format!("{prefix} auth logout"),
                "Run on the server as the user ember runs as. Log out before deleting the account: \
                 on macOS Claude Code keeps the credential in the login keychain.",
            ),
            AgentKind::Codex => (
                format!("{prefix} login"),
                format!("{prefix} login status"),
                format!("{prefix} logout"),
                "Run on the server as the user ember runs as. On a headless server add \
                 --device-auth to the login command.",
            ),
            AgentKind::Antigravity => (
                String::new(),
                String::new(),
                String::new(),
                "Antigravity accounts are not supported yet.",
            ),
            #[cfg(any(test, feature = "scripted-agent"))]
            AgentKind::Scripted => (String::new(), String::new(), String::new(), "test agent"),
            AgentKind::Unknown(_) => (String::new(), String::new(), String::new(), "unknown agent"),
            // Neither CLI has a non-interactive login or status command: the login is the CLI's
            // own interactive one, started with the account's variables.
            AgentKind::Acp(name) if name.as_str() == "gemini" => (
                prefix,
                String::new(),
                String::new(),
                "Run on the server as the user ember runs as, then sign in with /auth (or enter an \
                 API key there). GEMINI_API_KEY or GOOGLE_API_KEY in the server's environment \
                 overrides the account's login.",
            ),
            AgentKind::Acp(name) if name.as_str() == "omp" => (
                prefix,
                String::new(),
                String::new(),
                "Run on the server as the user ember runs as, then sign in with /login. Provider \
                 keys in the server's environment (ANTHROPIC_API_KEY, OPENAI_API_KEY, ...) \
                 override the account's login.",
            ),
            AgentKind::Acp(_) => (
                String::new(),
                String::new(),
                String::new(),
                "ACP agent: Ember knows no way to keep this agent's credentials apart, so it has no \
                 accounts. Log in with the agent's own CLI on the server.",
            ),
        };
        let env = match isolation(acc.agent) {
            Ok(iso) => {
                let mut env = HashMap::from([(iso.dir_var, acc.config_dir.clone())]);
                env.extend(iso.fixed.iter().map(|(k, v)| (*k, v.to_string())));
                env
            }
            Err(_) => HashMap::new(),
        };
        LoginInstructions {
            env,
            login,
            status,
            logout,
            note,
        }
    }

    /// Run the agent's read-only login status command for the account and record the result.
    pub async fn check_login(&self, id: &str) -> Result<Account, AccountError> {
        let acc = self
            .get(id)?
            .ok_or_else(|| AccountError::NotFound(id.into()))?;
        let status = match acc.agent {
            #[cfg(any(test, feature = "scripted-agent"))]
            AgentKind::Scripted => "logged_in",
            AgentKind::Antigravity | AgentKind::Unknown(_) => "unknown",
            // No portable login-status command exists for ACP agents.
            AgentKind::Acp(_) => "unknown",
            agent => {
                let bin = self
                    .bins
                    .get(&agent)
                    .cloned()
                    .unwrap_or_else(|| agent.as_str().into());
                let args: &[&str] = match agent {
                    AgentKind::ClaudeCode => &["auth", "status", "--json"],
                    _ => &["login", "status"],
                };
                let out = tokio::process::Command::new(&bin)
                    .args(args)
                    .envs(isolation(agent).map(|iso| iso.env(&acc.config_dir)).unwrap_or_default())
                    .stdin(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .output();
                let out = tokio::time::timeout(Duration::from_secs(20), out)
                    .await
                    .context("login status check timed out")?
                    .with_context(|| format!("running {}", bin.display()))?;
                let logged_in = match agent {
                    AgentKind::ClaudeCode => {
                        serde_json::from_slice::<serde_json::Value>(&out.stdout)
                            .ok()
                            .and_then(|v| v["loggedIn"].as_bool())
                            .context("unexpected `claude auth status` output")?
                    }
                    _ => out.status.success(),
                };
                if logged_in {
                    "logged_in"
                } else {
                    "logged_out"
                }
            }
        };
        self.set_status(id, status)?;
        Ok(self.get(id)?.expect("exists"))
    }

    /// Per-day usage since `since_ms`, grouped by account (`None` = the server's own login).
    pub fn usage_since(&self, since_ms: i64) -> anyhow::Result<Vec<DailyUsage>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare(
            "SELECT s.account_id, date(e.at / 1000, 'unixepoch') AS day,
                    SUM(json_extract(e.event, '$.input_tokens')),
                    SUM(json_extract(e.event, '$.output_tokens')),
                    COUNT(*)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE json_extract(e.event, '$.kind') = 'usage' AND e.at >= ?1
             GROUP BY s.account_id, day
             ORDER BY day, s.account_id",
        )?;
        let rows = stmt.query_map(params![since_ms], |r| {
            Ok(DailyUsage {
                account_id: r.get(0)?,
                day: r.get(1)?,
                input_tokens: r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u64,
                output_tokens: r.get::<_, Option<i64>>(3)?.unwrap_or(0) as u64,
                reports: r.get::<_, i64>(4)? as u64,
            })
        })?;
        let mut out: Vec<DailyUsage> = rows.collect::<Result<_, _>>()?;
        drop(stmt);
        drop(conn);
        // ChatGPT plan usage (FR-U4) sits next to the agent accounts, keyed by its account id.
        out.extend(crate::chatgpt::store::usage_since(&self.store, since_ms)?);
        out.sort_by(|a, b| (&a.day, &a.account_id).cmp(&(&b.day, &b.account_id)));
        Ok(out)
    }

    /// Total tokens per account today (UTC).
    pub fn tokens_today(&self) -> anyhow::Result<HashMap<String, u64>> {
        let start = now_ms() - now_ms().rem_euclid(DAY_MS);
        Ok(self
            .usage_since(start)?
            .into_iter()
            .filter_map(|u| {
                u.account_id
                    .map(|id| (id, u.input_tokens + u.output_tokens))
            })
            .fold(HashMap::new(), |mut m, (id, t)| {
                *m.entry(id).or_default() += t;
                m
            }))
    }

    /// The routing decision for a new `agent` session (see the module docs).
    pub fn route(
        &self,
        agent: AgentKind,
        requested: Option<&str>,
    ) -> Result<Option<AccountChoice>, String> {
        let now = now_ms();
        if let Err(reason) = isolation(agent) {
            // Accounts of such an agent can only be rows from before the rule (FR-U1).
            let has_accounts = requested.is_some() || !self.list(Some(agent)).map_err(|e| format!("{e:#}"))?.is_empty();
            return if has_accounts { Err(reason) } else { Ok(None) };
        }
        if let Some(id) = requested {
            let acc = self
                .get(id)
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| format!("account {id} not found"))?;
            if acc.agent != agent {
                return Err(format!(
                    "account {id} belongs to {}, not {}",
                    acc.agent.as_str(),
                    agent.as_str()
                ));
            }
            let mut reason = format!("chosen by the user: {}", acc.label);
            if acc.limited_at(now) {
                reason += &format!(" (warning: {})", limited_text(&acc));
            }
            return Ok(Some((acc.id, reason)));
        }
        // The harness's profile decides when it has one (FR-L17, FR-L20d).
        if let Some(profile) = profiles::effective(&self.store, agent).map_err(|e| format!("{e:#}"))? {
            return self.route_profile(agent, &profile, now).map(Some);
        }
        let accounts = self.list(Some(agent)).map_err(|e| format!("{e:#}"))?;
        if accounts.is_empty() {
            return Ok(None);
        }
        let used = self.tokens_today().map_err(|e| format!("{e:#}"))?;
        let mut skipped = Vec::new();
        let mut candidates = Vec::new();
        for acc in accounts {
            if acc.limited_at(now) {
                skipped.push(format!("{} ({})", acc.label, limited_text(&acc)));
            } else if acc.status == "logged_out" {
                skipped.push(format!("{} (not logged in)", acc.label));
            } else {
                candidates.push(acc);
            }
        }
        let tokens = |a: &Account| used.get(&a.id).copied().unwrap_or(0);
        candidates.sort_by_key(|a| (tokens(a), !a.is_default, a.created_at));
        let Some(best) = candidates.first() else {
            return Err(format!(
                "no {} account is available: {}",
                agent.as_str(),
                skipped.join("; ")
            ));
        };
        let mut reason = format!(
            "router: least used today ({} tokens) among {} available {} account(s){}: {}",
            tokens(best),
            candidates.len(),
            agent.as_str(),
            if best.is_default { ", default" } else { "" },
            best.label
        );
        if !skipped.is_empty() {
            reason += &format!("; skipped {}", skipped.join("; "));
        }
        Ok(Some((best.id.clone(), reason)))
    }

    /// The account a profile gives a new session (FR-L20d): its accounts in its order (`most_left`:
    /// fewest tokens today first), skipping deleted, logged-out and limited ones. When the account
    /// it would take first cannot be used, `wait` and `stop` refuse instead of going on.
    fn route_profile(
        &self,
        agent: AgentKind,
        profile: &profiles::Profile,
        now: i64,
    ) -> Result<AccountChoice, String> {
        let used = self.tokens_today().map_err(|e| format!("{e:#}"))?;
        let mut order: Vec<(String, Option<Account>)> = profile
            .body
            .accounts
            .iter()
            .map(|id| (id.clone(), self.get(id).ok().flatten().filter(|a| a.agent == agent)))
            .collect();
        let most_left = profile.body.policy == profiles::Policy::MostLeft;
        if most_left {
            // Stable: ties keep the profile's order; a deleted account goes last.
            order.sort_by_key(|(_, a)| a.as_ref().map_or(u64::MAX, |a| used.get(&a.id).copied().unwrap_or(0)));
        }
        let name = &profile.body.name;
        let mut skipped: Vec<String> = Vec::new();
        let mut first = true;
        for (id, acc) in order {
            let Some(acc) = acc else {
                skipped.push(format!("{id} (deleted)"));
                continue;
            };
            let why = if acc.limited_at(now) {
                Some(limited_text(&acc))
            } else if acc.status == "logged_out" {
                Some("not logged in".to_string())
            } else {
                None
            };
            // The threshold (FR-L20d): an automatic profile moves past an account whose reported
            // usage reached it. Not a failure, so `on_fail` does not apply.
            let threshold = profile.body.threshold.min(100) as u8;
            if why.is_none() && profile.body.mode == profiles::AccountMode::Auto {
                if let Some(used) = acc.used_at(now).filter(|u| *u >= threshold) {
                    skipped.push(format!("{} (used {used}%, threshold {threshold}%)", acc.label));
                    first = false;
                    continue;
                }
            }
            match why {
                None => {
                    let how = if most_left {
                        format!("fewest tokens today ({})", used.get(&acc.id).copied().unwrap_or(0))
                    } else {
                        "first available in its order".to_string()
                    };
                    let mut reason = format!("profile {name}: {how}: {}", acc.label);
                    if !skipped.is_empty() {
                        reason += &format!("; skipped {}", skipped.join("; "));
                    }
                    return Ok((acc.id, reason));
                }
                Some(why) if first && profile.body.on_fail != profiles::OnFail::NextAccount => {
                    let what = match profile.body.on_fail {
                        profiles::OnFail::Wait => "waits for it",
                        _ => "stops",
                    };
                    return Err(format!("profile {name}: {} is {why}; the profile {what}", acc.label));
                }
                Some(why) => skipped.push(format!("{} ({why})", acc.label)),
            }
            first = false;
        }
        Err(format!("profile {name}: no {} account is available: {}", agent.as_str(), skipped.join("; ")))
    }

    /// Track limits from a stored event of an account's session.
    pub fn on_event(&self, ev: &StoredEvent) -> anyhow::Result<()> {
        let relevant = matches!(
            ev.event,
            AgentEvent::RateLimited { .. }
                | AgentEvent::AccountUsage { .. }
                | AgentEvent::Error { .. }
                | AgentEvent::TurnEnded {
                    outcome: TurnOutcome::Completed
                }
        );
        if !relevant {
            return Ok(());
        }
        let account: Option<String> = self
            .store
            .conn()
            .query_row(
                "SELECT account_id FROM sessions WHERE id = ?1",
                params![ev.session_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let Some(id) = account else {
            return Ok(());
        };
        let now = now_ms();
        match &ev.event {
            AgentEvent::RateLimited { resets_at, message } => {
                let until = resets_at.unwrap_or(now + DEFAULT_COOLDOWN_MS);
                self.set_limit(&id, until, message)?;
            }
            AgentEvent::AccountUsage { used_percent, resets_at } => {
                self.store.conn().execute(
                    "UPDATE accounts SET used_percent = ?2, usage_resets_at = ?3 WHERE id = ?1",
                    params![id, i64::from(*used_percent), resets_at],
                )?;
            }
            AgentEvent::Error { message } => {
                if let Some(reset) = limit_in_message(message) {
                    // A structured `RateLimited` (which may carry the reset) wins.
                    let already = self.get(&id)?.is_some_and(|a| a.limited_at(now));
                    if !already {
                        self.set_limit(&id, reset.unwrap_or(now + DEFAULT_COOLDOWN_MS), message)?;
                    }
                }
            }
            AgentEvent::TurnEnded { .. }
                if self.get(&id)?.is_some_and(|a| a.limited_until.is_some()) =>
            {
                self.clear_limit(&id)?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Does an agent error message report a rate or usage limit? `Some(reset)` if so, with the reset
/// time (Unix ms) when the message carries one.
///
/// Shapes recognised: Claude Code's `Claude AI usage limit reached|<unix s>` (older CLIs) and
/// `You've hit your limit · resets …`, Claude API `rate_limit_error` / `429` errors, and Codex's
/// `You've hit your usage limit…` and `exceeded retry limit, last status: 429 Too Many Requests`.
pub fn limit_in_message(message: &str) -> Option<Option<i64>> {
    let lower = message.to_ascii_lowercase();
    let hit = [
        "usage limit",
        "rate limit",
        "rate_limit",
        "hit your limit",
        "limit reached",
        "quota",
        "too many requests",
        "api error: 429",
    ]
    .iter()
    .any(|p| lower.contains(p));
    if !hit {
        return None;
    }
    let reset = message.rsplit_once('|').and_then(|(_, t)| {
        let t = t.trim();
        let n: i64 = t.parse().ok()?;
        match t.len() {
            10 => Some(n * 1000),
            13 => Some(n),
            _ => None,
        }
    });
    Some(reset)
}

fn limited_text(acc: &Account) -> String {
    let until = acc.limited_until.map(format_utc).unwrap_or_default();
    match &acc.limit_reason {
        Some(r) => format!("rate-limited until {until}: {r}"),
        None => format!("rate-limited until {until}"),
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a Unix time in ms.
pub fn format_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn bin_from_env(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| default.into())
}

fn make_private_dir(dir: &Path) -> anyhow::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::TurnOutcome;

    fn setup() -> (tempfile::TempDir, Arc<Accounts>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let acc =
            Accounts::with_secrets(store, &dir.path().join("accounts"), SecretBox::ephemeral())
                .unwrap();
        (dir, acc)
    }

    fn session_on(a: &Accounts, account: &str) -> String {
        a.store()
            .create_session_with_account(
                "p",
                AgentKind::Codex,
                "/tmp",
                None,
                "t",
                crate::store::SessionPlacement {
                    account: Some((account, "test")),
                    chat_mode: crate::store::ChatMode::Agent,
                },
            )
            .unwrap()
            .id
    }

    fn emit(a: &Accounts, session: &str, event: AgentEvent) {
        let (stored, _) = a.store().append(session, &event).unwrap();
        a.on_event(&stored).unwrap();
    }

    #[test]
    fn create_makes_a_private_isolated_dir_and_delete_removes_it() {
        let (_d, a) = setup();
        let x = a.create(AgentKind::Codex, "work").unwrap();
        let y = a.create(AgentKind::Codex, "home").unwrap();
        assert_ne!(x.config_dir, y.config_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&x.config_dir)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let how = a.login_instructions(&x);
        assert_eq!(how.env["CODEX_HOME"], x.config_dir);
        assert!(how.login.starts_with("CODEX_HOME="), "{}", how.login);
        assert!(how.login.ends_with(" login"), "{}", how.login);

        // In use: refused, so the session's account cannot change.
        let s = session_on(&a, &x.id);
        assert!(matches!(a.delete(&x.id), Err(AccountError::Conflict(_))));
        let _ = s;
        a.delete(&y.id).unwrap();
        assert!(!Path::new(&y.config_dir).exists());
        assert!(a.get(&y.id).unwrap().is_none());
    }

    #[test]
    fn one_default_per_agent() {
        let (_d, a) = setup();
        let x = a.create(AgentKind::Codex, "x").unwrap();
        let y = a.create(AgentKind::Codex, "y").unwrap();
        let c = a.create(AgentKind::ClaudeCode, "c").unwrap();
        a.set_default(&x.id).unwrap();
        a.set_default(&c.id).unwrap();
        a.set_default(&y.id).unwrap();
        assert!(!a.get(&x.id).unwrap().unwrap().is_default);
        assert!(a.get(&y.id).unwrap().unwrap().is_default);
        assert!(a.get(&c.id).unwrap().unwrap().is_default);
    }

    #[test]
    fn router_prefers_least_used_then_default_and_skips_limited_with_reason() {
        let (_d, a) = setup();
        // No accounts: the server's own login.
        assert_eq!(a.route(AgentKind::Codex, None).unwrap(), None);

        let x = a.create(AgentKind::Codex, "x").unwrap();
        let y = a.create(AgentKind::Codex, "y").unwrap();
        // Tie at 0 tokens: oldest first, unless another is the default.
        assert_eq!(a.route(AgentKind::Codex, None).unwrap().unwrap().0, x.id);
        a.set_default(&y.id).unwrap();
        let (id, why) = a.route(AgentKind::Codex, None).unwrap().unwrap();
        assert_eq!(id, y.id);
        assert!(why.contains("default"), "{why}");

        // y used more today: x wins.
        let sy = session_on(&a, &y.id);
        emit(
            &a,
            &sy,
            AgentEvent::Usage {
                input_tokens: 100,
                output_tokens: 10,
            },
        );
        assert_eq!(a.route(AgentKind::Codex, None).unwrap().unwrap().0, x.id);

        // x hits its limit: skipped, and the reason says why.
        let sx = session_on(&a, &x.id);
        let reset = now_ms() + 3_600_000;
        emit(
            &a,
            &sx,
            AgentEvent::RateLimited {
                resets_at: Some(reset),
                message: "Codex rate_limit_reached".into(),
            },
        );
        let (id, why) = a.route(AgentKind::Codex, None).unwrap().unwrap();
        assert_eq!(id, y.id);
        assert!(why.contains("skipped x (rate-limited until"), "{why}");
        assert!(why.contains(&format_utc(reset)), "{why}");

        // Both limited: no silent fallback.
        emit(
            &a,
            &sy,
            AgentEvent::Error {
                message: "You've hit your usage limit.".into(),
            },
        );
        let err = a.route(AgentKind::Codex, None).unwrap_err();
        assert!(err.contains("no codex account is available"), "{err}");

        // A completed turn clears the mark; an explicit choice is always honoured.
        emit(
            &a,
            &sx,
            AgentEvent::TurnEnded {
                outcome: TurnOutcome::Completed,
            },
        );
        assert_eq!(a.route(AgentKind::Codex, None).unwrap().unwrap().0, x.id);
        let (id, why) = a.route(AgentKind::Codex, Some(&y.id)).unwrap().unwrap();
        assert_eq!(id, y.id);
        assert!(
            why.starts_with("chosen by the user") && why.contains("warning"),
            "{why}"
        );
        // Wrong agent or unknown id: refused.
        assert!(a.route(AgentKind::ClaudeCode, Some(&y.id)).is_err());
        assert!(a.route(AgentKind::Codex, Some("nope")).is_err());
    }

    #[test]
    fn expired_limit_and_logged_out_accounts() {
        let (_d, a) = setup();
        let x = a.create(AgentKind::Codex, "x").unwrap();
        a.set_limit(&x.id, now_ms() - 1, "old").unwrap();
        assert_eq!(a.route(AgentKind::Codex, None).unwrap().unwrap().0, x.id);
        a.set_status(&x.id, "logged_out").unwrap();
        assert!(a
            .route(AgentKind::Codex, None)
            .unwrap_err()
            .contains("not logged in"));
    }

    #[test]
    fn usage_is_aggregated_per_account_and_day() {
        let (_d, a) = setup();
        let x = a.create(AgentKind::Codex, "x").unwrap();
        let s1 = session_on(&a, &x.id);
        let s2 = session_on(&a, &x.id);
        let own = a
            .store()
            .create_session("p", AgentKind::Codex, "/tmp", None, "t")
            .unwrap()
            .id;
        emit(
            &a,
            &s1,
            AgentEvent::Usage {
                input_tokens: 10,
                output_tokens: 1,
            },
        );
        emit(
            &a,
            &s2,
            AgentEvent::Usage {
                input_tokens: 20,
                output_tokens: 2,
            },
        );
        emit(
            &a,
            &s2,
            AgentEvent::AssistantMessage {
                text: "not usage".into(),
            },
        );
        emit(
            &a,
            &own,
            AgentEvent::Usage {
                input_tokens: 5,
                output_tokens: 5,
            },
        );
        // An old event, two days back, lands on its own day.
        a.store()
            .conn()
            .execute(
                "INSERT INTO events (session_id, seq, at, event) VALUES (?1, 99, ?2, ?3)",
                params![
                    s1,
                    now_ms() - 2 * DAY_MS,
                    r#"{"kind":"usage","input_tokens":7,"output_tokens":0}"#
                ],
            )
            .unwrap();
        let today = format_utc(now_ms())[..10].to_string();
        let rows = a.usage_since(now_ms() - 7 * DAY_MS).unwrap();
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows.contains(&DailyUsage {
            account_id: Some(x.id.clone()),
            day: today.clone(),
            input_tokens: 30,
            output_tokens: 3,
            reports: 2
        }));
        assert!(rows.contains(&DailyUsage {
            account_id: None,
            day: today,
            input_tokens: 5,
            output_tokens: 5,
            reports: 1
        }));
        assert_eq!(a.tokens_today().unwrap()[&x.id], 33);
    }

    #[test]
    fn limit_messages() {
        assert_eq!(
            limit_in_message("Claude AI usage limit reached|1790982600"),
            Some(Some(1_790_982_600_000))
        );
        assert_eq!(
            limit_in_message("You've hit your limit · resets 3pm"),
            Some(None)
        );
        assert_eq!(
            limit_in_message("exceeded retry limit, last status: 429 Too Many Requests"),
            Some(None)
        );
        assert_eq!(limit_in_message("claude exited during a turn"), None);
        assert_eq!(limit_in_message("file not found: 429.txt"), None);
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_790_982_600_000), "2026-10-02T23:10:00Z");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn login_check_runs_the_agent_status_command_with_the_account_dir() {
        let (d, mut a) = setup();
        // A stand-in `claude` that is logged in only in dirs containing a marker file.
        let bin = d.path().join("fake-claude");
        crate::test_exec::write_exec_ready(
            &bin,
            "#!/bin/sh\nif [ -f \"$CLAUDE_CONFIG_DIR/marker\" ]; then echo '{\"loggedIn\": true}'; \
             else echo '{\"loggedIn\": false}'; fi\n",
        );
        a.set_bin(AgentKind::ClaudeCode, bin);
        let x = a.create(AgentKind::ClaudeCode, "x").unwrap();
        let y = a.create(AgentKind::ClaudeCode, "y").unwrap();
        std::fs::write(Path::new(&x.config_dir).join("marker"), "").unwrap();
        assert_eq!(a.check_login(&x.id).await.unwrap().status, "logged_in");
        assert_eq!(a.check_login(&y.id).await.unwrap().status, "logged_out");
    }

    // ---- FR-U1: ACP accounts ------------------------------------------------------------------

    /// An ACP agent kind as stored, without registering it as a configured agent (the registry is
    /// process-wide and other tests check what is offered).
    fn acp(name: &str) -> AgentKind {
        AgentKind::from_stored(name)
    }

    fn lookup<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    #[test]
    fn fr_u1_an_omp_account_process_gets_pi_coding_agent_dir_at_the_account_dir() {
        let (_d, a) = setup();
        let x = a.create(acp("omp"), "work").unwrap();
        let env = a.start_env(acp("omp"), Some(&x.id));
        assert_eq!(lookup(&env, "PI_CODING_AGENT_DIR"), Some(x.config_dir.as_str()), "{env:?}");
        // omp honours PI_CODING_AGENT_DIR only in its default profile, so a profile set in the
        // server's environment is overridden.
        assert_eq!(lookup(&env, "OMP_PROFILE"), Some("default"), "{env:?}");
        assert_eq!(lookup(&env, "EMBER_ACP_HOME"), None);
    }

    #[test]
    fn fr_u1_a_gemini_account_process_gets_gemini_cli_home_at_the_account_dir() {
        let (_d, a) = setup();
        let x = a.create(acp("gemini"), "work").unwrap();
        let env = a.start_env(acp("gemini"), Some(&x.id));
        assert_eq!(lookup(&env, "GEMINI_CLI_HOME"), Some(x.config_dir.as_str()), "{env:?}");
        assert_eq!(lookup(&env, "GEMINI_FORCE_FILE_STORAGE"), Some("true"), "{env:?}");
        assert_eq!(lookup(&env, "EMBER_ACP_HOME"), None);
    }

    #[test]
    fn fr_u1_two_acp_accounts_get_different_dirs() {
        let (_d, a) = setup();
        for (agent, var) in [("omp", "PI_CODING_AGENT_DIR"), ("gemini", "GEMINI_CLI_HOME")] {
            let x = a.create(acp(agent), "x").unwrap();
            let y = a.create(acp(agent), "y").unwrap();
            let ex = a.start_env(acp(agent), Some(&x.id));
            let ey = a.start_env(acp(agent), Some(&y.id));
            assert_ne!(lookup(&ex, var), lookup(&ey, var), "{agent}");
            assert_eq!(lookup(&ex, var), Some(x.config_dir.as_str()));
            assert_eq!(lookup(&ey, var), Some(y.config_dir.as_str()));
        }
    }

    #[test]
    fn fr_u1_an_acp_agent_without_isolation_is_refused_with_the_reason() {
        let (d, a) = setup();
        let err = a.create(acp("acp-noiso"), "x").unwrap_err().to_string();
        assert!(err.contains("acp-noiso"), "{err}");
        assert!(err.contains("credentials"), "{err}");
        assert!(isolation(acp("acp-noiso")).is_err());
        assert!(a.list(None).unwrap().is_empty());
        // No directory was made for the refused account.
        let made = std::fs::read_dir(d.path().join("accounts")).unwrap().count();
        assert_eq!(made, 0);
        // Antigravity stays refused, for its own reason.
        let err = a.create(AgentKind::Antigravity, "x").unwrap_err().to_string();
        assert!(err.contains("Antigravity"), "{err}");
    }

    #[test]
    fn fr_u1_an_old_account_of_an_acp_agent_without_isolation_is_never_routed() {
        let (_d, a) = setup();
        // A row made before accounts were refused for such agents.
        a.store()
            .conn()
            .execute(
                "INSERT INTO accounts (id, agent, label, config_dir, created_at) VALUES ('old', 'acp-noiso', 'old', '/x/old', 1)",
                [],
            )
            .unwrap();
        let err = a.route(acp("acp-noiso"), None).unwrap_err();
        assert!(err.contains("credentials"), "{err}");
        let err = a.route(acp("acp-noiso"), Some("old")).unwrap_err();
        assert!(err.contains("credentials"), "{err}");
        assert!(a.start_env(acp("acp-noiso"), Some("old")).is_empty());
    }

    #[test]
    fn fr_u1_the_default_login_and_the_existing_agents_are_unchanged() {
        let (_d, a) = setup();
        // No account (the server's own login): no isolation variable for any agent.
        for agent in [acp("omp"), acp("gemini"), AgentKind::ClaudeCode, AgentKind::Codex] {
            assert!(a.start_env(agent, None).is_empty(), "{}", agent.as_str());
        }
        // Claude Code and Codex accounts get exactly the one variable they had.
        let c = a.create(AgentKind::ClaudeCode, "c").unwrap();
        let x = a.create(AgentKind::Codex, "x").unwrap();
        assert_eq!(
            a.start_env(AgentKind::ClaudeCode, Some(&c.id)),
            vec![("CLAUDE_CONFIG_DIR".to_string(), c.config_dir.clone())]
        );
        assert_eq!(
            a.start_env(AgentKind::Codex, Some(&x.id)),
            vec![("CODEX_HOME".to_string(), x.config_dir.clone())]
        );
        // The default account of an ACP agent is isolated like any other of its accounts.
        let g = a.create(acp("gemini"), "g").unwrap();
        a.set_default(&g.id).unwrap();
        let env = a.start_env(acp("gemini"), Some(&g.id));
        assert_eq!(lookup(&env, "GEMINI_CLI_HOME"), Some(g.config_dir.as_str()));
    }

    #[test]
    fn fr_u1_acp_login_instructions_carry_the_isolation_variables() {
        let (_d, a) = setup();
        let g = a.create(acp("gemini"), "g").unwrap();
        let how = a.login_instructions(&g);
        assert_eq!(how.env["GEMINI_CLI_HOME"], g.config_dir);
        assert_eq!(how.env["GEMINI_FORCE_FILE_STORAGE"], "true");
        assert!(how.login.starts_with("GEMINI_CLI_HOME="), "{}", how.login);
        assert!(how.login.contains("GEMINI_FORCE_FILE_STORAGE=true"), "{}", how.login);
        let o = a.create(acp("omp"), "o").unwrap();
        let how = a.login_instructions(&o);
        assert_eq!(how.env["PI_CODING_AGENT_DIR"], o.config_dir);
        assert_eq!(how.env["OMP_PROFILE"], "default");
        assert!(how.login.starts_with("PI_CODING_AGENT_DIR="), "{}", how.login);
        assert!(how.login.contains("OMP_PROFILE=default"), "{}", how.login);
    }

    #[test]
    fn fr_u1_every_account_dir_variable_is_carved_out_of_the_agent_sandbox() {
        let (d, a) = setup();
        let denied = vec![d.path().to_path_buf()];
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, acp("omp"), acp("gemini")] {
            let x = a.create(agent, "x").unwrap();
            let env = a.start_env(agent, Some(&x.id));
            assert_eq!(
                crate::sandbox::allowed_for(&env, &denied),
                vec![PathBuf::from(&x.config_dir)],
                "{}",
                agent.as_str()
            );
        }
    }
}
