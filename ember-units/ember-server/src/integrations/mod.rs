//! Integrations as a session's agent tools (SPEC FR-S14c, #1371, INTENT D68).
//!
//! Each registered GitHub integration (`tool_integrations`, FR-S14) is attached to every agent at
//! its start as one MCP tool set, `ember-<integration id>`, run by the
//! Ember MCP gateway in its integration mode (`ember-a2a mcp gateway --integration <id>`,
//! [`crate::mcp::gateway`]). The gateway starts no server of its own: it lists the tools and
//! forwards each call to ember-server ([`calls`]), which decides it on the gateway's one path
//! (`crate::mcp::calls::settle`) and calls the provider with the connection it holds. So the
//! credential never reaches the agent's start request, environment, arguments or tool results.
//! When the server no longer holds the integration's connection, its calls answer
//! `not_connected`; the session computer's `gh` login is never a fallback (INTENT D68).
//!
//! GitHub is the one provider with tools ([`github`]); the other providers' connections feed
//! their cards only.

pub mod calls;
mod github;

use std::sync::Arc;

use crate::agents::{McpServer, StartRequest};
use crate::api::integration_cards::{self, Provider, Provisioning, RegisteredIntegration};
use crate::mcp::{gateway, GatewayEnv};
use crate::session::{Sessions, StartConfigHook};
use crate::store::{SessionRecord, Store};

/// The registered integrations offered to agents, with the connections the server holds.
pub struct AgentIntegrations {
    store: Arc<Store>,
    provisioning: Arc<Provisioning>,
}

/// The MCP server name of an integration's tool set.
pub fn tool_set_name(id: &str) -> String {
    format!("ember-{id}")
}

impl AgentIntegrations {
    pub fn new(store: Arc<Store>, provisioning: Arc<Provisioning>) -> Arc<AgentIntegrations> {
        Arc::new(AgentIntegrations { store, provisioning })
    }

    /// Give every agent process the tool sets (a start-config hook, after the registry's).
    pub fn install(self: &Arc<Self>, sessions: &Sessions) {
        sessions.add_start_config_hook(self.start_config_hook());
    }

    /// Whether `entry` has tools for agents: a GitHub integration. It stays offered when its
    /// connection is gone, so the agent hears `not_connected` instead of losing the tool set.
    fn offered(&self, entry: &RegisteredIntegration) -> bool {
        entry.provider == Provider::Github
    }

    /// The API root and token of `entry`'s connection when the server holds it.
    fn connection(&self, entry: &RegisteredIntegration) -> Option<(&str, &str)> {
        self.provisioning.github(&entry.connection)
    }

    /// The registered integration `id` when it is offered to agents.
    pub(crate) fn find(&self, id: &str) -> anyhow::Result<Option<RegisteredIntegration>> {
        let entry = integration_cards::get(&self.store.conn(), id)?;
        Ok(entry.filter(|e| self.offered(e)))
    }

    fn offered_all(&self) -> anyhow::Result<Vec<RegisteredIntegration>> {
        let all = integration_cards::list(&self.store.conn())?;
        Ok(all.into_iter().filter(|e| self.offered(e)).collect())
    }

    /// The tool sets a session starts with: each offered integration behind the gateway, with only
    /// the gateway's `EMBER_URL` and `EMBER_RUNTIME_TOKEN` in its environment. Its access is not
    /// read here: the server applies it at each call, so a change reaches the running agent.
    fn servers(&self, gateway: &GatewayEnv) -> anyhow::Result<Vec<McpServer>> {
        Ok(self
            .offered_all()?
            .into_iter()
            .map(|e| McpServer {
                name: tool_set_name(&e.id),
                command: gateway.cli.clone(),
                args: vec!["mcp".into(), gateway::SUBCOMMAND.into(), gateway::INTEGRATION_FLAG.into(), e.id],
                startup_timeout_secs: None,
                always_load: false,
                env: vec![
                    ("EMBER_URL".to_string(), gateway.url.clone()),
                    ("EMBER_RUNTIME_TOKEN".to_string(), gateway.token.clone()),
                ],
            })
            .collect())
    }

    /// Add the tool sets to `req` the way the registry adds its servers
    /// (`McpRegistry::configure_start`): a name already present is skipped, and each added one
    /// gets the allow rule `mcp__<name>__*`, since Ember decides every call. Without the
    /// gateway's environment nothing is added.
    pub fn configure_start(&self, rec: &SessionRecord, req: &mut StartRequest) -> anyhow::Result<()> {
        let Some(gateway) = GatewayEnv::from_start_env(&req.env) else {
            return Ok(());
        };
        for server in self.servers(&gateway)? {
            if req.mcp_servers.iter().any(|s| s.name == server.name) {
                tracing::warn!(mcp = %server.name, session = %rec.id, "MCP server name already in use for this session; integration tool set skipped");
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

    fn start_config_hook(self: &Arc<Self>) -> StartConfigHook {
        let weak = Arc::downgrade(self);
        Arc::new(move |rec: &SessionRecord, req: &mut StartRequest| {
            if let Some(this) = weak.upgrade() {
                // A broken catalogue must not stop the agent: log and start without the tool sets.
                if let Err(e) = this.configure_start(rec, req) {
                    tracing::warn!(session = %rec.id, "integration tool sets unavailable for this start: {e:#}");
                }
            }
            Ok(())
        })
    }

    /// Record one use of an integration's tool set for its card (FR-S14c, FR-L38).
    fn record(&self, integration: &str, session: &str, tool: &str, outcome: Outcome) {
        let result = self.store.conn().execute(
            "INSERT INTO tool_integration_activity (integration, session_id, tool, outcome, at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![integration, session, tool, outcome.as_str(), crate::store::now_ms()],
        );
        if let Err(e) = result {
            tracing::warn!(integration, "recording an integration tool use failed: {e}");
        }
    }
}

/// What became of one tool use.
#[derive(Clone, Copy)]
enum Outcome {
    Allowed,
    Held,
    Refused,
    Failed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Held => "held",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }
}
