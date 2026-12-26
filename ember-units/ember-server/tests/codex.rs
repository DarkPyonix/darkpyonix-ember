//! Codex adapter: a missing binary is reported as not installed. The end-to-end run and the
//! model list against the real `codex` are `tests/composed/live_codex.rs` (feature `live-cli`, SPEC FR-A2
//! and FR-L20e release runs).

use ember_server::agents::codex::CodexAdapter;
use ember_server::agents::AgentAdapter;

#[tokio::test]
async fn missing_binary_is_reported_not_installed() {
    let d = CodexAdapter::new("/nonexistent/codex-for-ember-test").detect().await;
    assert!(!d.installed);
    assert_eq!(d.version, None);
}
