//! SPEC FR-D1 (#1386): the scripted test agent is compiled only into test builds. A release build
//! (default features) has no scripted agent and no switch turns it on.

const MANIFEST: &str = include_str!("../Cargo.toml");
const MAIN: &str = include_str!("../src/main.rs");
const AGENTS: &str = include_str!("../src/agents/mod.rs");

/// The value of `key` in the `[features]` table, as written.
fn feature(key: &str) -> Option<&'static str> {
    let table = MANIFEST.split("\n[features]\n").nth(1)?.split("\n[").next()?;
    table.lines().find_map(|l| l.strip_prefix(&format!("{key} = ")))
}

#[test]
fn fr_d1_scripted_agent_is_a_feature_off_by_default() {
    assert_eq!(feature("scripted-agent"), Some("[]"));
    let default = feature("default").expect("a default feature set");
    assert!(!default.contains("scripted-agent"), "default features: {default}");
}

#[test]
fn fr_d1_integration_tests_turn_the_feature_on() {
    let dev = MANIFEST.split("\n[dev-dependencies]\n").nth(1).expect("[dev-dependencies]");
    let dev = dev.split("\n[").next().unwrap();
    assert!(
        dev.lines().any(|l| l.starts_with("ember-server = ") && l.contains("path = \".\"") && l.contains("\"scripted-agent\"")),
        "the crate names itself with scripted-agent as a dev-dependency"
    );
}

#[test]
fn fr_d1_the_module_and_the_binary_need_the_feature() {
    assert!(AGENTS.contains("#[cfg(any(test, feature = \"scripted-agent\"))]\npub mod scripted;"));
    assert!(!MAIN.contains("EMBER_SCRIPTED_AGENT"), "no runtime switch");
    assert!(!MAIN.contains("use ember_server::agents::scripted"), "the import would need the feature too");
    assert!(
        MAIN.contains("    #[cfg(feature = \"scripted-agent\")]\n    adapters.push(Arc::new(ember_server::agents::scripted::ScriptedAdapter));"),
        "the binary registers the agent only with the feature"
    );
}
