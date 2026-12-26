//! FR-L18.14: the `head` and `numstat` git work of a session folder, on repositories under
//! `.scratch/`.
use std::path::{Path, PathBuf};
use std::process::Command;
use ember_node::{api::Node, config::NodeConfig};
mod git_support;
use serde_json::{json, Value};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C").output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

async fn setup() -> (tempfile::TempDir, PathBuf, ember_network::work::client::WorkClient) {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/git-changes-tests");
    std::fs::create_dir_all(&scratch).unwrap();
    std::env::set_var("GIT_CEILING_DIRECTORIES", scratch.canonicalize().unwrap());
    let dir = tempfile::Builder::new().prefix("c").tempdir_in(scratch).unwrap();
    std::fs::create_dir_all(dir.path().join("repo")).unwrap();
    std::fs::create_dir_all(dir.path().join("plain")).unwrap();
    let repo = dir.path().join("repo").canonicalize().unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Tester"]);
    git(&repo, &["config", "user.email", "tester@example.com"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    let node = Node::new(NodeConfig::new("token", vec![dir.path().canonicalize().unwrap()])).unwrap();
    (dir, repo, ember_network::work::client::WorkClient::in_process(ember_node::work::handler(node)))
}

fn commit(repo: &Path, file: &str, content: &str, subject: &str) -> String {
    std::fs::write(repo.join(file), content).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", subject]);
    git(repo, &["rev-parse", "HEAD"])
}

async fn call(client: &ember_network::work::client::WorkClient, op: &str, body: Value) -> (u16, Value) {
    git_support::call(client, op, body).await
}

#[tokio::test]
async fn fr_g4_head_returns_the_checked_out_commit() {
    let (dir, repo, client) = setup().await;
    let (st, v) = call(&client, "head", json!({ "repo": repo })).await;
    assert_eq!((st, v), (200, json!({ "sha": null })), "a repository without a commit");
    let sha = commit(&repo, "a", "1\n", "root");
    let (st, v) = call(&client, "head", json!({ "repo": repo })).await;
    assert_eq!((st, v), (200, json!({ "sha": sha })));
    let (st, v) = call(&client, "head", json!({ "repo": dir.path().join("plain").canonicalize().unwrap() })).await;
    assert_eq!((st, v["code"].clone()), (404, json!("not_a_repo")));
}

#[tokio::test]
async fn fr_g4_numstat_joins_status_and_counts_against_the_base() {
    let (_dir, repo, client) = setup().await;
    commit(&repo, "keep", "1\n2\n3\n", "root");
    std::fs::write(repo.join("gone"), "bye\n").unwrap();
    let base = commit(&repo, "old.txt", "a\nb\nc\nd\n", "start");
    // The agent's own commit stays in the list.
    commit(&repo, "committed", "x\ny\n", "agent work");
    git(&repo, &["mv", "old.txt", "new.txt"]);
    std::fs::remove_file(repo.join("gone")).unwrap();
    std::fs::write(repo.join("keep"), "1\n2\n3\n4\n").unwrap();
    std::fs::write(repo.join("staged"), "s\n").unwrap();
    git(&repo, &["add", "staged"]);
    let (st, v) = call(&client, "numstat", json!({ "repo": repo, "base": base })).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["base"], base);
    let files = v["files"].as_array().unwrap();
    let find = |p: &str| files.iter().find(|f| f["path"] == p).unwrap_or_else(|| panic!("{p} in {files:?}")).clone();
    assert_eq!(find("committed"), json!({ "path": "committed", "status": "added", "additions": 2, "deletions": 0 }));
    assert_eq!(find("keep"), json!({ "path": "keep", "status": "modified", "additions": 1, "deletions": 0 }));
    assert_eq!(find("gone")["status"], "deleted");
    assert_eq!(find("staged")["status"], "added");
    let renamed = find("new.txt");
    assert_eq!((renamed["status"].clone(), renamed["old_path"].clone()), (json!("renamed"), json!("old.txt")));
    let sum = |k: &str| files.iter().filter_map(|f| f[k].as_u64()).sum::<u64>();
    assert_eq!((v["additions"].as_u64().unwrap(), v["deletions"].as_u64().unwrap()), (sum("additions"), sum("deletions")));
}

#[tokio::test]
async fn fr_g4_numstat_counts_untracked_and_skips_binary_counts() {
    let (_dir, repo, client) = setup().await;
    let base = commit(&repo, "bin", "a\n", "root");
    std::fs::write(repo.join("bin"), b"a\0b\n").unwrap();
    std::fs::write(repo.join("fresh.txt"), "one\ntwo\nthree").unwrap();
    let (st, v) = call(&client, "numstat", json!({ "repo": repo, "base": base })).await;
    assert_eq!(st, 200, "{v}");
    let files = v["files"].as_array().unwrap();
    assert_eq!(files[0], json!({ "path": "bin", "status": "modified" }), "a binary file has no counts");
    assert_eq!(files[1], json!({ "path": "fresh.txt", "status": "untracked", "additions": 3, "deletions": 0 }));
    assert_eq!((v["additions"].clone(), v["deletions"].clone()), (json!(3), json!(0)));
}

#[tokio::test]
async fn fr_g4_numstat_reports_a_missing_base() {
    let (_dir, repo, client) = setup().await;
    commit(&repo, "a", "1\n", "root");
    let (st, v) = call(&client, "numstat", json!({ "repo": repo, "base": "0123456789abcdef0123456789abcdef01234567" })).await;
    assert_eq!((st, v["code"].clone()), (404, json!("not_found")));
    let (st, _) = call(&client, "numstat", json!({ "repo": repo, "base": "--output=x" })).await;
    assert_eq!(st, 400, "a base that is not a commit id is refused");
}
