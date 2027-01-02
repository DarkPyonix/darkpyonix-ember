//! What a team member takes (SPEC FR-A9, FR-U6; INTENT D30): a harness, and nothing of its own.
//! The accounts, their switching and the model proxy are the harness's profile's
//! (`crate::accounts::profiles`), or the account its project names (FR-L26).
//!
//! A model proxy (opencodex style) points the harness at another endpoint, so it runs a model from
//! another source. Claude Code (`ANTHROPIC_BASE_URL`), Codex (a custom model provider set by `-c`, see
//! `agents::codex::proxy_config_args`) and Antigravity (`agy`: `GOOGLE_GEMINI_BASE_URL` plus `GEMINI_API_KEY`, with
//! `modelProvider: "gemini"` set by the adapter) support it today; the other harnesses are rejected with an
//! error rather than guessed at, because their proxy behaviour is not verified (AGENTS.md rule 4).
//! The proxy server itself is not part of Ember.

use crate::agents::AgentKind;

/// Store migration (appended to `store::MIGRATIONS`): the proxy endpoint of one session.
/// [`DROP_MIGRATION`] removes it.
pub const MIGRATION: &str = "
CREATE TABLE session_proxy (
    session_id  TEXT PRIMARY KEY,
    endpoint    TEXT NOT NULL,
    key_env     TEXT
);
";

/// Store migration: no member has a proxy of its own (D30). A session that had one follows its
/// profile from its next start.
pub const DROP_MIGRATION: &str = "DROP TABLE session_proxy;";

/// Placeholder credential when the proxy needs none, so the harness still starts.
pub const PLACEHOLDER_KEY: &str = "ember-proxy";

/// Why a proxy cannot be used.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProxyError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Unsupported(String),
}

/// Map a harness label to an agent.
pub fn parse_harness(s: &str) -> Option<AgentKind> {
    let k = s.trim().to_ascii_lowercase().replace([' ', '_'], "-");
    match k.as_str() {
        "claude-code" | "claude" | "claudecode" => Some(AgentKind::ClaudeCode),
        "agy" | "antigravity" => Some(AgentKind::Antigravity),
        _ => AgentKind::parse(&k),
    }
}

/// The environment that points `agent` at the proxy at `endpoint`, with `key` when it needs one.
pub fn proxy_env(agent: AgentKind, endpoint: &str, key: Option<String>) -> Result<Vec<(String, String)>, ProxyError> {
    let endpoint = endpoint.trim();
    let has_host = reqwest::Url::parse(endpoint)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host());
    if !has_host {
        return Err(ProxyError::Invalid(format!(
            "proxy endpoint {endpoint:?} must start with http:// or https:// and name a host"
        )));
    }
    let key = key.unwrap_or_else(|| PLACEHOLDER_KEY.to_string());
    match agent {
        AgentKind::ClaudeCode => {
            Ok(vec![
                ("ANTHROPIC_BASE_URL".into(), endpoint.to_string()),
                ("ANTHROPIC_AUTH_TOKEN".into(), key),
            ])
        }
        AgentKind::Codex => {
            // `OPENAI_BASE_URL` is ignored by Codex; the adapter maps these to `-c` overrides.
            Ok(vec![
                (crate::agents::codex::PROXY_BASE_ENV.into(), endpoint.to_string()),
                (crate::agents::codex::PROXY_KEY_ENV.into(), key),
            ])
        }
        AgentKind::Antigravity => {
            // agy talks to the Gemini API (`<base>/v1beta/models/<m>:streamGenerateContent`) with
            // the key in `x-goog-api-key`, so the proxy must speak that wire format. The adapter
            // adds `--settings {"modelProvider":"gemini"}` when it sees the base URL variable.
            // agy gives `GOOGLE_API_KEY` precedence over `GEMINI_API_KEY`, so both are set to the
            // proxy's key so an ambient `GOOGLE_API_KEY` on the server never overrides it.
            Ok(vec![
                (crate::agents::antigravity::PROXY_BASE_ENV.into(), endpoint.to_string()),
                (crate::agents::antigravity::PROXY_KEY_ENV.into(), key.clone()),
                (crate::agents::antigravity::PROXY_ALT_KEY_ENV.into(), key),
            ])
        }
        other => Err(ProxyError::Unsupported(format!(
            "the model proxy path is supported for claude-code, codex and agy only; {} has no verified \
             proxy setting",
            other.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDPOINT: &str = "http://127.0.0.1:9000";

    fn env(agent: AgentKind) -> Vec<(String, String)> {
        proxy_env(agent, ENDPOINT, Some("sekret".into())).unwrap()
    }

    #[test]
    fn fr_a9_harness_labels_map_to_agents() {
        assert_eq!(parse_harness("Claude Code"), Some(AgentKind::ClaudeCode));
        assert_eq!(parse_harness("agy"), Some(AgentKind::Antigravity));
        assert_eq!(parse_harness("codex"), Some(AgentKind::Codex));
        assert_eq!(parse_harness("nope"), None);
    }

    #[test]
    fn fr_u6_claude_code_proxy_sets_anthropic_base_url() {
        let env = env(AgentKind::ClaudeCode);
        assert!(env.contains(&("ANTHROPIC_BASE_URL".into(), ENDPOINT.into())));
        assert!(env.contains(&("ANTHROPIC_AUTH_TOKEN".into(), "sekret".into())));
    }

    #[test]
    fn fr_u6_unsupported_harness_with_proxy_errors() {
        let e = proxy_env(AgentKind::Scripted, "http://x", None).unwrap_err();
        assert!(matches!(e, ProxyError::Unsupported(_)));
        assert!(e.to_string().contains("claude-code, codex and agy only"), "{e}");
    }

    #[test]
    fn fr_u6_codex_proxy_sets_base_and_key_markers() {
        let env = env(AgentKind::Codex);
        assert!(env.contains(&("EMBER_CODEX_PROXY_BASE_URL".into(), ENDPOINT.into())));
        assert!(env.contains(&("EMBER_CODEX_PROXY_KEY".into(), "sekret".into())));
    }

    #[test]
    fn fr_u6_agy_proxy_sets_gemini_base_and_key() {
        let env = env(AgentKind::Antigravity);
        assert!(env.contains(&("GOOGLE_GEMINI_BASE_URL".into(), ENDPOINT.into())));
        assert!(env.contains(&("GEMINI_API_KEY".into(), "sekret".into())));
        assert!(env.contains(&("GOOGLE_API_KEY".into(), "sekret".into())));
    }
}
