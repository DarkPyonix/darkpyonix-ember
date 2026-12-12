//! The GitHub tool set (FR-S14c): its tools, and the REST calls the server makes for them with the
//! connection it holds (`api::integration_cards`, provider `github`).
//!
//! | Tool | Write | GitHub REST call |
//! | ---- | ----- | ---------------- |
//! | `list_pull_requests` `{owner, repo, state?}` | no | `GET /repos/{owner}/{repo}/pulls?state=` |
//! | `create_issue_comment` `{owner, repo, number, body}` | yes | `POST /repos/{owner}/{repo}/issues/{number}/comments` |

use reqwest::Method;
use serde_json::{json, Value};

use crate::api::integration_cards::{github_request, read_body};

/// One tool of the set.
pub(crate) struct Tool {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    /// Changes something on GitHub: refused unless a project, agent or session level of the
    /// integration's access allows it (the default alone never does).
    pub(crate) write: bool,
    input_schema: fn() -> Value,
}

impl Tool {
    /// The tool as `tools/list` and `GET /api/a2a/integrations/{id}/tools` give it.
    pub(crate) fn listing(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "write": self.write,
            "inputSchema": (self.input_schema)(),
        })
    }
}

fn repo_properties() -> serde_json::Map<String, Value> {
    let mut props = serde_json::Map::new();
    props.insert("owner".into(), json!({"type": "string", "description": "Repository owner (user or organization)"}));
    props.insert("repo".into(), json!({"type": "string", "description": "Repository name"}));
    props
}

fn list_pull_requests_schema() -> Value {
    let mut props = repo_properties();
    props.insert("state".into(), json!({"type": "string", "enum": ["open", "closed", "all"]}));
    json!({"type": "object", "properties": props, "required": ["owner", "repo"]})
}

fn create_issue_comment_schema() -> Value {
    let mut props = repo_properties();
    props.insert("number".into(), json!({"type": "integer", "minimum": 1}));
    props.insert("body".into(), json!({"type": "string"}));
    json!({"type": "object", "properties": props, "required": ["owner", "repo", "number", "body"]})
}

pub(crate) static TOOLS: [Tool; 2] = [
    Tool {
        name: "list_pull_requests",
        description: "List a repository's pull requests.",
        write: false,
        input_schema: list_pull_requests_schema,
    },
    Tool {
        name: "create_issue_comment",
        description: "Comment on an issue or pull request.",
        write: true,
        input_schema: create_issue_comment_schema,
    },
];

pub(crate) fn tool(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

/// Why a call did not give a result; each is a fixed sentence for the agent, never GitHub's text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Arguments,
    Provider(u16),
    Unreachable,
}

impl Failure {
    pub(crate) fn sentence(&self) -> String {
        match self {
            Self::Arguments => "The arguments of this GitHub tool are missing or invalid.".into(),
            Self::Provider(status) => format!("GitHub answered this call with HTTP {status}."),
            Self::Unreachable => "Could not reach GitHub for this call.".into(),
        }
    }
}

/// An owner or repository name: letters, digits, `-`, `_`, `.`, at most 100, never `.` or `..`.
fn segment<'a>(args: &'a Value, key: &str) -> Result<&'a str, Failure> {
    let s = args.get(key).and_then(Value::as_str).ok_or(Failure::Arguments)?;
    let ok = (1..=100).contains(&s.len())
        && s != "."
        && s != ".."
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then_some(s).ok_or(Failure::Arguments)
}

/// The REST call of `tool` with `args`: method, path and body.
fn request_for(tool: &str, args: &Value) -> Result<(Method, String, Option<Value>), Failure> {
    let owner = segment(args, "owner")?;
    let repo = segment(args, "repo")?;
    match tool {
        "list_pull_requests" => {
            let state = match args.get("state") {
                None | Some(Value::Null) => "open",
                Some(v) => v.as_str().filter(|s| matches!(*s, "open" | "closed" | "all")).ok_or(Failure::Arguments)?,
            };
            Ok((Method::GET, format!("/repos/{owner}/{repo}/pulls?state={state}"), None))
        }
        "create_issue_comment" => {
            let number = args.get("number").and_then(Value::as_u64).filter(|n| *n > 0).ok_or(Failure::Arguments)?;
            let body = args
                .get("body")
                .and_then(Value::as_str)
                .filter(|b| !b.trim().is_empty() && b.len() <= 65_536)
                .ok_or(Failure::Arguments)?;
            Ok((Method::POST, format!("/repos/{owner}/{repo}/issues/{number}/comments"), Some(json!({ "body": body }))))
        }
        _ => Err(Failure::Arguments),
    }
}

/// Call GitHub for `tool` with the server-held connection (`api_url`, `token`); the answer is
/// GitHub's JSON.
pub(crate) async fn call(http: &reqwest::Client, api_url: &str, token: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    let (method, path, body) = request_for(tool, args)?;
    let mut request = github_request(http, method, api_url, &path, token).ok_or(Failure::Unreachable)?;
    if let Some(body) = body {
        request = request.json(&body);
    }
    let mut response = request.send().await.map_err(|_| Failure::Unreachable)?;
    let status = response.status();
    if !status.is_success() {
        return Err(Failure::Provider(status.as_u16()));
    }
    let bytes = read_body(&mut response).await.ok_or(Failure::Unreachable)?;
    serde_json::from_slice(&bytes).map_err(|_| Failure::Unreachable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_s14c_github_tools_mark_reads_and_writes() {
        assert!(!tool("list_pull_requests").unwrap().write);
        assert!(tool("create_issue_comment").unwrap().write);
        assert!(tool("delete_repo").is_none());
    }

    #[test]
    fn fr_s14c_github_arguments_build_only_the_named_paths() {
        let (m, p, b) = request_for("list_pull_requests", &json!({"owner": "acme", "repo": "app"})).unwrap();
        assert_eq!((m, p.as_str(), b), (Method::GET, "/repos/acme/app/pulls?state=open", None));
        let (m, p, b) =
            request_for("create_issue_comment", &json!({"owner": "acme", "repo": "app", "number": 7, "body": "hi"})).unwrap();
        assert_eq!((m, p.as_str(), b), (Method::POST, "/repos/acme/app/issues/7/comments", Some(json!({"body": "hi"}))));
        for bad in [
            json!({"owner": "..", "repo": "app"}),
            json!({"owner": "acme/x", "repo": "app"}),
            json!({"owner": "acme", "repo": "app?x=1"}),
            json!({"owner": "acme", "repo": "app", "state": "merged"}),
        ] {
            assert_eq!(request_for("list_pull_requests", &bad), Err(Failure::Arguments), "{bad}");
        }
        assert_eq!(
            request_for("create_issue_comment", &json!({"owner": "acme", "repo": "app", "number": 0, "body": "x"})),
            Err(Failure::Arguments)
        );
    }
}
