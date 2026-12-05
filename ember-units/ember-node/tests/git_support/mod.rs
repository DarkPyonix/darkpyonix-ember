use ember_network::work::client::WorkClient;
use ember_network::work::git::{GitOperation, Request};
use serde::Serialize;
use serde_json::Value;

pub async fn call(client: &WorkClient, operation: &str, body: impl Serialize) -> (u16, Value) {
    let Value::Object(mut body) = serde_json::to_value(body).unwrap() else {
        panic!("expected a Git argument object");
    };
    let repo = body
        .remove("repo")
        .and_then(|r| r.as_str().map(String::from))
        .unwrap();
    let operation = GitOperation::from_path(operation).unwrap();
    client
        .git(Request::new(operation, repo, Value::Object(body)).unwrap())
        .await
        .unwrap()
}

#[allow(dead_code)]
pub fn response_text(status: u16, body: &Value) -> String {
    if status == 204 {
        String::new()
    } else {
        body.to_string()
    }
}
