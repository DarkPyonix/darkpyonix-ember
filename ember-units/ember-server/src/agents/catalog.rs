//! What each agent offers the pickers: its models, efforts and permission modes (SPEC FR-L20e,
//! FR-L16a).
//!
//! Codex's models are asked from the CLI (`model/list` on a short-lived `codex app-server`, schema
//! from `codex app-server generate-json-schema`, codex-cli 0.167.0). Claude Code has no list
//! command: its entries are the aliases `claude --help` names for `--model` (claude 2.1.332), which
//! always follow the newest model of that family. Antigravity and ACP agents report none: the agent
//! then runs its own default model.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, Context};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use super::AgentKind;

/// Ember's effort levels, the ones settings and pickers store (FR-L20).
pub const EFFORTS: [&str; 3] = ["Low", "Medium", "High"];

/// How long the one-off `codex app-server` may take to answer `model/list`.
pub const CODEX_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CODEX_MODEL_PAGES: i64 = 20;

/// One model a picker offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelInfo {
    /// What the agent is started with (`--model`, `thread/start` `model`).
    pub id: String,
    pub name: String,
    /// The Ember efforts the model takes, highest first; empty when the agent has none.
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

/// One agent's entry in `GET /api/agents/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentModels {
    pub agent: String,
    pub models: Vec<ModelInfo>,
    pub modes: Vec<&'static str>,
    /// Why the list is empty when it could not be read (Codex); absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The permission modes an agent supports, in menu order (FR-L16, FR-L16a). `edits` needs the
/// agent's file-edit approvals to be told apart ([`is_file_edit`]); `plan` needs a CLI flag, which
/// only Claude Code has. The test agent takes every mode.
pub fn modes(kind: AgentKind) -> &'static [&'static str] {
    match kind {
        AgentKind::ClaudeCode => &["ask", "edits", "plan", "bypass"],
        #[cfg(any(test, feature = "scripted-agent"))]
        AgentKind::Scripted => &["ask", "edits", "plan", "bypass"],
        AgentKind::Codex | AgentKind::Acp(_) => &["ask", "edits", "bypass"],
        AgentKind::Antigravity => &["ask", "bypass"],
        AgentKind::Unknown(_) => &[],
    }
}

/// Whether the agent takes an effort (FR-L16a): Claude Code `--effort` (claude 2.1.332
/// `--help`), Codex `turn/start` `effort` (`TurnStartParams`, codex-cli 0.167.0). Antigravity and
/// ACP agents have none. The test agent takes one.
pub fn takes_effort(kind: AgentKind) -> bool {
    matches!(kind, AgentKind::ClaudeCode | AgentKind::Codex) || kind.is_scripted()
}

/// Whether `mode` is one `kind` supports.
pub fn supports_mode(kind: AgentKind, mode: &str) -> bool {
    modes(kind).contains(&mode)
}

/// Whether an approval request is a file edit, which `edits` mode answers itself (FR-L16a).
/// Claude Code (and the test agent) name their edit tools; Codex sends `file_change`
/// (`item/fileChange/requestApproval`); an ACP tool call carries `kind: "edit"`. Antigravity's are
/// not classified, so it has no `edits` mode.
pub fn is_file_edit(kind: AgentKind, tool: &str, input: &Value) -> bool {
    match kind {
        AgentKind::ClaudeCode => matches!(tool, "Write" | "Edit" | "MultiEdit" | "NotebookEdit"),
        #[cfg(any(test, feature = "scripted-agent"))]
        AgentKind::Scripted => matches!(tool, "Write" | "Edit" | "MultiEdit" | "NotebookEdit"),
        AgentKind::Codex => tool == "file_change",
        AgentKind::Acp(_) => input.get("kind").and_then(Value::as_str) == Some("edit"),
        AgentKind::Antigravity | AgentKind::Unknown(_) => false,
    }
}

/// Claude Code's models: the `--model` aliases of claude 2.1.332 `--help` (`opus`, `fable`,
/// `sonnet`) and `haiku`. Its `--effort` takes `low`, `medium` and `high` among others.
pub fn claude_models() -> Vec<ModelInfo> {
    [("opus", "Opus"), ("fable", "Fable"), ("sonnet", "Sonnet"), ("haiku", "Haiku")]
        .into_iter()
        .map(|(id, name)| ModelInfo {
            id: id.into(),
            name: name.into(),
            efforts: EFFORTS.iter().rev().map(|e| e.to_string()).collect(),
            default_effort: Some("High".into()),
        })
        .collect()
}

/// An effort level of a CLI (`low`, `medium`, `high`, ...) as Ember's, when Ember has it.
fn ember_effort(cli: &str) -> Option<&'static str> {
    EFFORTS.into_iter().find(|e| e.eq_ignore_ascii_case(cli))
}

/// The models of a `model/list` result (`ModelListResponse`): hidden ones left out, the default
/// first, efforts limited to Ember's three, highest first.
pub fn parse_codex_model_list(result: &Value) -> anyhow::Result<Vec<ModelInfo>> {
    Ok(order_codex_models(parse_codex_model_page(result)?))
}

fn parse_codex_model_page(result: &Value) -> anyhow::Result<Vec<(bool, ModelInfo)>> {
    let data = result.get("data").and_then(Value::as_array).context("model/list: no data array")?;
    let mut out: Vec<(bool, ModelInfo)> = Vec::new();
    for m in data {
        if m.get("hidden").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let Some(id) = m.get("model").or_else(|| m.get("id")).and_then(Value::as_str) else { continue };
        let name = m.get("displayName").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or(id);
        let supported: Vec<&str> = m
            .get("supportedReasoningEfforts")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|e| e.get("reasoningEffort").and_then(Value::as_str)).collect())
            .unwrap_or_default();
        let efforts: Vec<String> = EFFORTS
            .iter()
            .rev()
            .filter(|e| supported.iter().any(|s| s.eq_ignore_ascii_case(e)))
            .map(|e| e.to_string())
            .collect();
        let default_effort = m
            .get("defaultReasoningEffort")
            .and_then(Value::as_str)
            .and_then(ember_effort)
            .filter(|e| efforts.iter().any(|x| x == e))
            .map(str::to_string);
        let is_default = m.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
        out.push((is_default, ModelInfo { id: id.into(), name: name.into(), efforts, default_effort }));
    }
    Ok(out)
}

fn order_codex_models(mut models: Vec<(bool, ModelInfo)>) -> Vec<ModelInfo> {
    // Keep the CLI's order across pages for models with the same default status.
    models.sort_by_key(|(is_default, _)| !*is_default);
    models.into_iter().map(|(_, model)| model).collect()
}

/// Ask `codex app-server` for its models: `initialize`, `initialized`, then `model/list` (every
/// page), within [`CODEX_LIST_TIMEOUT`]. The process is killed afterwards.
pub async fn codex_model_list(bin: &Path) -> anyhow::Result<Vec<ModelInfo>> {
    tokio::time::timeout(CODEX_LIST_TIMEOUT, codex_model_list_inner(bin))
        .await
        .map_err(|_| anyhow!("codex model/list timed out"))?
}

async fn codex_model_list_inner(bin: &Path) -> anyhow::Result<Vec<ModelInfo>> {
    let mut child = Command::new(bin)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {} app-server", bin.display()))?;
    let mut stdin = child.stdin.take().context("codex stdin")?;
    let mut lines = BufReader::new(child.stdout.take().context("codex stdout")?).lines();
    let send = |v: Value| {
        let mut line = serde_json::to_vec(&v).expect("json");
        line.push(b'\n');
        line
    };
    let init = json!({
        "id": 0,
        "method": "initialize",
        "params": { "clientInfo": { "name": "ember", "title": null, "version": env!("CARGO_PKG_VERSION") }, "capabilities": null },
    });
    stdin.write_all(&send(init)).await?;
    wait_for(&mut lines, 0).await?;
    stdin.write_all(&send(json!({ "method": "initialized" }))).await?;
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    for id in 1..=MAX_CODEX_MODEL_PAGES {
        stdin
            .write_all(&send(json!({ "id": id, "method": "model/list", "params": { "cursor": cursor } })))
            .await?;
        let result = wait_for(&mut lines, id).await?;
        models.extend(parse_codex_model_page(&result)?);
        cursor = result.get("nextCursor").and_then(Value::as_str).map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    drop(stdin);
    let _ = child.kill().await;
    anyhow::ensure!(
        cursor.is_none(),
        "codex model/list did not finish within {MAX_CODEX_MODEL_PAGES} pages"
    );
    Ok(order_codex_models(models))
}

/// Read lines until the response with `id`; its `result`, or the error it carries.
async fn wait_for(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    id: i64,
) -> anyhow::Result<Value> {
    while let Some(line) = lines.next_line().await? {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v.get("id").and_then(Value::as_i64) != Some(id) || v.get("method").is_some() {
            continue;
        }
        if let Some(e) = v.get("error") {
            let message = e.get("message").and_then(Value::as_str).unwrap_or("error");
            return Err(anyhow!("codex answered {message}"));
        }
        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
    }
    Err(anyhow!("codex app-server exited before answering"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l20e_parse_codex_model_list() {
        // The shape of `ModelListResponse` (codex-cli 0.167.0 schema), trimmed.
        let result = json!({
            "data": [
                { "id": "a", "model": "gpt-a", "displayName": "GPT A", "hidden": false, "isDefault": false,
                  "supportedReasoningEfforts": [
                      { "reasoningEffort": "low", "description": "" },
                      { "reasoningEffort": "medium", "description": "" },
                      { "reasoningEffort": "xhigh", "description": "" }
                  ],
                  "defaultReasoningEffort": "xhigh", "description": "" },
                { "id": "h", "model": "gpt-hidden", "displayName": "Hidden", "hidden": true, "isDefault": false,
                  "supportedReasoningEfforts": [], "defaultReasoningEffort": "low", "description": "" },
                { "id": "b", "model": "gpt-b", "displayName": "", "hidden": false, "isDefault": true,
                  "supportedReasoningEfforts": [
                      { "reasoningEffort": "high", "description": "" },
                      { "reasoningEffort": "medium", "description": "" }
                  ],
                  "defaultReasoningEffort": "medium", "description": "" }
            ],
            "nextCursor": null
        });
        let got = parse_codex_model_list(&result).unwrap();
        assert_eq!(
            got,
            vec![
                ModelInfo {
                    id: "gpt-b".into(),
                    name: "gpt-b".into(),
                    efforts: vec!["High".into(), "Medium".into()],
                    default_effort: Some("Medium".into()),
                },
                ModelInfo {
                    id: "gpt-a".into(),
                    name: "GPT A".into(),
                    efforts: vec!["Medium".into(), "Low".into()],
                    default_effort: None,
                },
            ],
            "the default first, hidden left out, only Ember's efforts, an unknown default dropped"
        );
        assert!(parse_codex_model_list(&json!({})).is_err());
    }

    #[tokio::test]
    async fn fr_l20e_codex_failure_is_empty_with_error() {
        let err = codex_model_list(Path::new("/nonexistent/codex-for-ember-tests")).await.unwrap_err();
        assert!(format!("{err:#}").contains("app-server"), "{err:#}");
    }

    #[test]
    fn fr_l16a_modes_and_edit_tools() {
        assert_eq!(modes(AgentKind::ClaudeCode), ["ask", "edits", "plan", "bypass"]);
        assert_eq!(modes(AgentKind::Codex), ["ask", "edits", "bypass"]);
        assert_eq!(modes(AgentKind::Antigravity), ["ask", "bypass"]);
        assert!(supports_mode(AgentKind::ClaudeCode, "plan"));
        assert!(!supports_mode(AgentKind::Codex, "plan"));
        assert!(!supports_mode(AgentKind::Codex, "nope"));
        let none = Value::Null;
        assert!(is_file_edit(AgentKind::ClaudeCode, "Edit", &none));
        assert!(!is_file_edit(AgentKind::ClaudeCode, "Bash", &none));
        assert!(is_file_edit(AgentKind::Codex, "file_change", &none));
        assert!(!is_file_edit(AgentKind::Codex, "command", &none));
        assert!(!is_file_edit(AgentKind::Antigravity, "write_to_file", &none));
    }

    #[test]
    fn fr_l20e_claude_models_are_the_help_aliases() {
        let ids: Vec<String> = claude_models().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["opus", "fable", "sonnet", "haiku"]);
        assert!(claude_models().iter().all(|m| m.efforts == ["High", "Medium", "Low"]));
    }
}
