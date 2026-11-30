use std::process::Command;

use ember_network::work::git::{GitOperation, Request};
use ember_node::{api::Node, config::NodeConfig};
use serde_json::json;

#[tokio::test]
async fn fr_x9k_work_reports_git_status_and_rejects_outside_roots() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let repo = dir.path().canonicalize().unwrap();
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let node = Node::new(NodeConfig::new("test-token", vec![repo.clone()])).unwrap();
    let client = ember_network::work::client::WorkClient::in_process(ember_node::work::handler(node));
    let request = |path: &std::path::Path| {
        Request::new(
            GitOperation::Status,
            path.to_string_lossy().into_owned(),
            json!({}),
        )
        .unwrap()
    };
    let status = client.git(request(&repo)).await.unwrap();
    assert_eq!(
        status,
        (
            200,
            json!({"branch":"main","upstream":null,"ahead":0,"behind":0,
        "fetched_age_secs":null,"branches":[],"files":[]})
        )
    );
    let (code, result) = client.git(request(repo.parent().unwrap())).await.unwrap();
    assert_eq!(code, 403);
    assert_eq!(result["code"], "forbidden_path");
}

#[tokio::test]
async fn fr_x9k_git_carries_a_patch_larger_than_one_work_frame_in_both_directions() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let repo = dir.path().canonicalize().unwrap();
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let name = "large.txt";
    std::fs::write(
        repo.join(name),
        "abcdefghijklmnopqrstuvwxyz\n".repeat(48_000),
    )
    .unwrap();
    let node = Node::new(NodeConfig::new("test-token", vec![repo.clone()])).unwrap();
    let client = ember_network::work::client::WorkClient::in_process(ember_node::work::handler(node));
    let req = |operation, body| {
        Request::new(operation, repo.to_string_lossy().into_owned(), body).unwrap()
    };
    let (status, result) = client
        .git(req(GitOperation::Diff, json!({"include_untracked":true})))
        .await
        .unwrap();
    assert_eq!(status, 200, "{result}");
    let patch = result["patch"].as_str().unwrap();
    assert!(patch.len() > ember_network::work::MAX_FRAME);
    let result = client
        .git(req(GitOperation::Apply, json!({"patch":patch})))
        .await
        .unwrap();
    assert_eq!(result, (204, serde_json::Value::Null));
    let (status, result) = client
        .git(req(GitOperation::Status, json!({})))
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(result["files"][0]["index"], "A");
}

#[tokio::test]
async fn fr_x9k_node_router_has_no_git_http_route() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::new(NodeConfig::new("test-token", vec![dir.path().canonicalize().unwrap()])).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(ember_node::api::serve(listener, node));
    let response = reqwest::Client::new()
        .post(format!("http://{address}/git/status"))
        .bearer_auth("test-token")
        .json(&json!({"repo":"/"}))
        .send()
        .await
        .unwrap();
    server.abort();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}
