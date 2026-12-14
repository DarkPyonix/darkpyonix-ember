//! FR-G8 when `gh` is not installed: a separate test binary, because `EMBER_GH_BIN` is read
//! from the process environment.
use std::path::{Path, PathBuf};
use ember_node::{api::Node, config::NodeConfig};
mod git_support;
use serde_json::json;

#[tokio::test]
async fn fr_g8_gh_missing_answers_409_in_korean() {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/git-prs-tests");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::Builder::new().prefix("m").tempdir_in(&scratch).unwrap();
    let repo: PathBuf = dir.path().canonicalize().unwrap();
    let init = std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).status().unwrap();
    assert!(init.success());
    std::env::set_var("EMBER_GH_BIN", scratch.join("no-such-gh"));
    let node = Node::new(NodeConfig::new("token", vec![repo.clone()])).unwrap();
    let work = ember_network::work::client::WorkClient::in_process(ember_node::work::handler(node));
    let operation = "prs";
    let (status, body) = git_support::call(&work, operation, json!({"repo": repo})).await;
    assert_eq!(status, 409);
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("gh") && message.contains("설치"), "{message}");
}

#[tokio::test]
async fn fr_g10_gh_missing_answers_409_for_the_detail() {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/git-prs-tests");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::Builder::new().prefix("d").tempdir_in(&scratch).unwrap();
    let repo: PathBuf = dir.path().canonicalize().unwrap();
    let init = std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).status().unwrap();
    assert!(init.success());
    std::env::set_var("EMBER_GH_BIN", scratch.join("no-such-gh"));
    let node = Node::new(NodeConfig::new("token", vec![repo.clone()])).unwrap();
    let work = ember_network::work::client::WorkClient::in_process(ember_node::work::handler(node));
    let operation = "pr";
    let (status, body) = git_support::call(&work, operation, json!({"repo": repo, "number": 3})).await;
    assert_eq!(status, 409);
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("gh") && message.contains("설치"), "{message}");
}
