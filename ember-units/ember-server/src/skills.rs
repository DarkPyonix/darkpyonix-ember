//! Agent skills of the Tools section's CLI & Skill kind (SPEC FR-S18, #1242).
//!
//! A skill is registered once on the server (`POST /api/tools/clis` with `kind_detail: skill`,
//! its folder in `server_path`) and its access is set per project, agent and session like a
//! CLI's (FR-S14). At each agent start the skills whose effective access is not deny reach the
//! agent in the harness's own format where there is one:
//!
//! - **Claude Code** gets a real skills directory. The server stages a per-session plugin
//!   directory `<runtime>/skills/<session>/` (a `.claude-plugin/plugin.json` named
//!   [`PLUGIN_NAME`] and `skills/<name>/` holding a copy of each skill's folder) and starts the
//!   agent with `--plugin-dir`. A plugin directory is the one place Claude Code reads skills
//!   from that is per session: the user's `CLAUDE_CONFIG_DIR/skills` belongs to the account
//!   (shared by every session and by the user's own use of `claude`), and the project's
//!   `.claude/skills` would write into the user's repository. A copy, not a symlink, so the
//!   agent's sandbox never has to follow a link out of the staged directory and a later edit of
//!   the source folder changes nothing under a running session. The directory is rebuilt at
//!   every start, so a change of access applies from the next start.
//! - **A harness with no native format** (Codex, Antigravity and the other ACP agents have no
//!   skills directory Ember writes today) gets a list of skill names and folders in the
//!   session's instructions, and only as that fallback.
//!
//! A skill set to ask is never treated as deny. Claude Code calls a skill through its `Skill`
//! tool, which a `PreToolUse` hook (`ember-a2a skill gate`) sends to
//! `POST /api/a2a/skills/calls`. The hook is in every Claude Code session that has a skill,
//! allow or ask: each call is decided from the session's effective access at that moment (allow
//! proceeds, ask is held as an approval exactly like an MCP call's, `crate::mcp::calls`, deny is
//! refused), so a change mid-session applies on the next call. Only a fallback harness, where a
//! use cannot be gated, lists a skill set to ask with a note to ask the person first.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::a2a::A2a;
use crate::agents::{AgentKind, StartRequest};
use crate::api::tools::access::{self, AccessMode, ToolKind};
use crate::events::ApprovalDecision;
use crate::mcp::gateway::{sentence_for_code, UNREACHABLE};
use crate::mcp::GatewayEnv;
use crate::mcp::McpRegistry;
use crate::session::{HoldError, Sessions};
use crate::store::{SessionRecord, Store};

/// The name of the per-session plugin Claude Code loads; its skills are called
/// `ember-skills:<name>`.
pub const PLUGIN_NAME: &str = "ember-skills";
/// The route that decides one `Skill` call (runtime token).
pub const CALLS_PATH: &str = "/api/a2a/skills/calls";
/// `ember-a2a skill gate`.
pub const SUBCOMMAND: &str = "skill";

/// One registered skill as a session sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillEntry {
    pub id: String,
    pub name: String,
    /// The name the agent calls it by, and its folder's name under the plugin.
    pub command: String,
    pub path: PathBuf,
    /// The session's effective mode (FR-S14).
    pub mode: AccessMode,
}

/// Every registered skill with its effective mode for `rec`, deny included.
pub(crate) fn for_session(store: &Store, rec: &SessionRecord) -> anyhow::Result<Vec<SkillEntry>> {
    let conn = store.conn();
    let mut query = conn.prepare(
        "SELECT id, name, command, server_path FROM tool_clis WHERE kind_detail = 'skill' ORDER BY id",
    )?;
    let rows = query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for (id, name, command, path) in rows {
        let Some(path) = path else { continue };
        let mode = access::read(&conn, ToolKind::Cli, &id)?.effective(&rec.project, rec.agent.as_str(), &rec.id);
        out.push(SkillEntry { id, name, command, path: PathBuf::from(path), mode });
    }
    Ok(out)
}

/// The effective mode of the skill called `command` for `rec`, `None` when none is registered.
pub(crate) fn current_mode(store: &Store, rec: &SessionRecord, command: &str) -> anyhow::Result<Option<AccessMode>> {
    Ok(for_session(store, rec)?.into_iter().find(|s| s.command == command).map(|s| s.mode))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
        // A link is left out: a skill folder never reaches outside itself.
    }
    Ok(())
}

/// Build the session's plugin directory under `root` holding `skills`; returns its path. Any
/// earlier one of the session is removed first. A skill whose folder is gone is left out.
pub(crate) fn stage(root: &Path, session: &str, skills: &[&SkillEntry]) -> std::io::Result<PathBuf> {
    let dir = root.join("skills").join(session);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(dir.join(".claude-plugin"))?;
    let manifest = json!({ "name": PLUGIN_NAME, "description": "Skills registered on ember-server (Tools, CLI & Skill)" });
    std::fs::write(dir.join(".claude-plugin").join("plugin.json"), manifest.to_string())?;
    for skill in skills {
        if let Err(e) = copy_dir(&skill.path, &dir.join("skills").join(&skill.command)) {
            tracing::warn!(skill = %skill.command, "skill folder not staged: {e}");
        }
    }
    Ok(dir)
}

/// The Claude Code `--settings` JSON that gates every `Skill` call (`hook` is the command).
pub fn gate_settings(hook: &str) -> Value {
    json!({ "hooks": { "PreToolUse": [ { "matcher": "Skill", "hooks": [ { "type": "command", "command": hook } ] } ] } })
}

/// The fallback instruction text: each skill's name and folder, with the ask-first note where a
/// use cannot be gated.
pub(crate) fn instruction_list(skills: &[&SkillEntry]) -> String {
    let mut text = String::from("Agent skills available in this session (read a skill's SKILL.md before using it):");
    for s in skills {
        text.push_str(&format!("\n- {}: {}", s.name, s.path.display()));
        if s.mode == AccessMode::Ask {
            text.push_str(" (ask the person before using it)");
        }
    }
    text
}

fn configure(store: &Store, runtime: &Path, rec: &SessionRecord, req: &mut StartRequest) -> anyhow::Result<()> {
    let skills: Vec<SkillEntry> = for_session(store, rec)?.into_iter().filter(|s| s.mode != AccessMode::Deny).collect();
    if skills.is_empty() {
        return Ok(());
    }
    if rec.agent == AgentKind::ClaudeCode {
        // Every Claude Code session with a skill gets the hook, allow or ask, so a change of
        // access applies on the next call. The A2A start hook always gives the session the
        // gateway environment; without it nothing is handed over (an ungated skill never is).
        let gate = GatewayEnv::from_start_env(&req.env)
            .ok_or_else(|| anyhow::anyhow!("the session has no gateway environment (EMBER_A2A_BIN, EMBER_URL, EMBER_RUNTIME_TOKEN)"))?;
        let all: Vec<&SkillEntry> = skills.iter().collect();
        req.plugin_dirs.push(stage(runtime, &rec.id, &all)?);
        req.skill_gate = Some(format!("\"{}\" {SUBCOMMAND} gate", gate.cli));
        return Ok(());
    }
    // A harness with no native format: the list, with the note where a use cannot be gated.
    let listed: Vec<&SkillEntry> = skills.iter().collect();
    let text = instruction_list(&listed);
    req.instructions = Some(match req.instructions.take() {
        Some(existing) => format!("{existing}\n\n{text}"),
        None => text,
    });
    Ok(())
}

/// Hand each session's agent the skills its access allows (a start-config hook). `runtime` is
/// the runtime dir ([`crate::runtime_dir`]).
pub fn install(store: Arc<Store>, sessions: &Sessions, runtime: PathBuf) {
    sessions.add_start_config_hook(Arc::new(move |rec, req| {
        // A broken catalogue must not stop the agent: log and start without skills.
        if let Err(e) = configure(&store, &runtime, rec, req) {
            tracing::warn!(session = %rec.id, "skills unavailable for this start: {e:#}");
        }
        Ok(())
    }));
}

// ---------------------------------------------------------------------------------------------
// The gate: `ember-a2a skill gate` (the hook) and its route
// ---------------------------------------------------------------------------------------------

/// The `(call id, skill name)` of a `PreToolUse` hook input for the `Skill` tool, or `None` when
/// the call is not one of Ember's skills (another tool, or a skill outside [`PLUGIN_NAME`]).
pub fn parse_hook_input(input: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(input).ok()?;
    if v.get("tool_name").and_then(Value::as_str) != Some("Skill") {
        return None;
    }
    let skill = v.pointer("/tool_input/skill").and_then(Value::as_str)?;
    let name = skill.strip_prefix(PLUGIN_NAME)?.strip_prefix(':')?;
    let call = v.get("tool_use_id").and_then(Value::as_str).map(str::to_string);
    Some((call.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()), name.to_string()))
}

fn hook_output(decision: &str, reason: Option<&str>) -> Value {
    let mut out = json!({ "hookEventName": "PreToolUse", "permissionDecision": decision });
    if let Some(r) = reason {
        out["permissionDecisionReason"] = json!(r);
    }
    json!({ "hookSpecificOutput": out })
}

/// The gateway's fixed sentences name an MCP tool; a skill reads them as its own.
fn skill_sentence(sentence: &str) -> String {
    sentence.replace("MCP tool call", "skill call").replace("MCP tool", "skill").replace("MCP server", "skill")
}

/// What the hook prints for the route's answer; `None` prints nothing (Claude Code decides as
/// it would without the hook). Only `decision` and `code` are read.
pub fn gate_output(status: u16, body: &Value) -> Option<Value> {
    let code = body.get("code").and_then(Value::as_str);
    let denied = |sentence: &str| Some(hook_output("deny", Some(&skill_sentence(sentence))));
    if !(200..300).contains(&status) {
        return denied(if status >= 500 { UNREACHABLE } else { sentence_for_code(code) });
    }
    match body.get("decision").and_then(Value::as_str) {
        Some("allow") => Some(hook_output("allow", None)),
        Some("unmanaged") => None,
        Some("deny") => denied(sentence_for_code(code)),
        _ => denied(UNREACHABLE),
    }
}

/// `ember-a2a skill gate`: read a `PreToolUse` hook input on stdin, ask the server, print the
/// hook output. Returns the exit code.
pub fn run_gate(args: &[String]) -> i32 {
    if args != ["gate"] {
        eprintln!("usage: ember-a2a skill gate (a Claude Code PreToolUse hook)");
        return 2;
    }
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return 2;
    }
    let Some((call, skill)) = parse_hook_input(&input) else { return 0 };
    let output = match crate::a2a::client::Client::from_env() {
        // No read timeout: an ask waits for a person.
        Ok(client) => match client.request_waiting("POST", CALLS_PATH, Some(&json!({ "call": call, "skill": skill })), None) {
            Ok((status, body)) => gate_output(status, &body),
            Err(_) => gate_output(599, &Value::Null),
        },
        Err(_) => gate_output(599, &Value::Null),
    };
    if let Some(out) = output {
        let _ = writeln!(std::io::stdout(), "{out}");
    }
    0
}

#[derive(Clone)]
struct Calls {
    a2a: Arc<A2a>,
    sessions: Arc<Sessions>,
    registry: Arc<McpRegistry>,
}

/// `POST /api/a2a/skills/calls`: `{call, skill}` to `{decision: allow | deny | unmanaged}`. The
/// session's runtime token names the caller; served on the local listener only (FR-A12).
pub fn calls_router(a2a: Arc<A2a>, sessions: Arc<Sessions>, registry: Arc<McpRegistry>) -> Router {
    Router::new().route(CALLS_PATH, post(decide)).with_state(Calls { a2a, sessions, registry })
}

#[derive(Deserialize)]
struct CallBody {
    call: String,
    skill: String,
}

fn error(status: StatusCode, code: &'static str, msg: &'static str) -> Response {
    (status, Json(json!({ "error": msg, "code": code }))).into_response()
}

fn deny(code: &'static str) -> Response {
    Json(json!({ "decision": "deny", "code": code })).into_response()
}

fn allow() -> Response {
    Json(json!({ "decision": "allow" })).into_response()
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn decide(State(c): State<Calls>, headers: HeaderMap, Json(body): Json<CallBody>) -> Response {
    let session = match crate::a2a::api::caller(&c.a2a, &headers) {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    // Before the mode is read, so no change between the read and the wait is missed.
    let mut changes = c.registry.watch_access();
    if !valid_id(&body.call) || body.skill.trim().is_empty() || body.skill.len() > 256 {
        return error(StatusCode::BAD_REQUEST, "bad_request", "Invalid skill call");
    }
    let store = c.sessions.store();
    let rec = match store.session(&session) {
        Ok(Some(rec)) => rec,
        Ok(None) => return deny("unavailable"),
        Err(e) => return internal(e),
    };
    let mode = match current_mode(store, &rec, &body.skill) {
        Ok(Some(m)) => m,
        Ok(None) => return Json(json!({ "decision": "unmanaged" })).into_response(),
        Err(e) => return internal(e),
    };
    match mode {
        AccessMode::Allow => return allow(),
        AccessMode::Deny => return deny("access"),
        AccessMode::Ask => {}
    }
    let input = json!({
        "skill": body.skill,
        "note": format!("스킬 {}을(를) 사용하려고 합니다. 도구 접근이 '요청 시 확인'이라 한 번씩 승인이 필요합니다.", body.skill),
        "allow_always": false,
    });
    let key = format!("skill-{}", body.call);
    let mut prompt = match c.sessions.hold_approval(&session, &key, "Skill".to_string(), input, crate::session::HoldEnds::WithRun) {
        Ok(p) => p,
        Err(HoldError::Taken(_)) => return error(StatusCode::CONFLICT, "conflict", "This skill call is already waiting"),
        Err(HoldError::NoSession(_)) => return deny("unavailable"),
        Err(HoldError::Other(e)) => return internal(e),
    };
    // As an MCP ask: held until answered, withdrawn (the hook went away) or the access changes.
    loop {
        let decision = tokio::select! {
            d = prompt.decision() => Some(d),
            changed = changes.changed() => if changed.is_err() { Some(prompt.decision().await) } else { None },
        };
        let now = match current_mode(store, &rec, &body.skill) {
            Ok(found) => found,
            Err(e) => return internal(e),
        };
        return match (now, decision) {
            (None, _) => deny("unavailable"),
            (Some(AccessMode::Deny), _) => deny("access"),
            (Some(AccessMode::Allow), None) => allow(),
            (Some(AccessMode::Ask), None) => continue,
            (_, Some(Some(ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways))) => allow(),
            (_, Some(Some(ApprovalDecision::Deny))) => deny("person"),
            (_, Some(None)) => deny("unavailable"),
        };
    }
}

fn internal(err: impl std::fmt::Display) -> Response {
    tracing::error!("skill call check failed: {err}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Could not check the skill call")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_s18_the_hook_input_names_only_embers_skills() {
        let input = |tool: &str, skill: &str| {
            json!({ "tool_name": tool, "tool_input": { "skill": skill }, "tool_use_id": "toolu_01" }).to_string()
        };
        assert_eq!(parse_hook_input(&input("Skill", "ember-skills:pdf")), Some(("toolu_01".into(), "pdf".into())));
        assert_eq!(parse_hook_input(&input("Skill", "pdf")), None, "a skill of the user's own is not gated");
        assert_eq!(parse_hook_input(&input("Bash", "ember-skills:pdf")), None);
        assert_eq!(parse_hook_input("not json"), None);
    }

    #[test]
    fn fr_s18_the_hook_prints_allow_deny_or_nothing() {
        let decision = |v: Option<Value>| v.map(|v| v["hookSpecificOutput"]["permissionDecision"].as_str().unwrap().to_string());
        assert_eq!(decision(gate_output(200, &json!({"decision": "allow"}))).as_deref(), Some("allow"));
        assert_eq!(decision(gate_output(200, &json!({"decision": "unmanaged"}))), None);
        let denied = gate_output(200, &json!({"decision": "deny", "code": "person"})).unwrap();
        assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(!denied["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("MCP"));
        assert_eq!(decision(gate_output(500, &Value::Null)).as_deref(), Some("deny"), "an unreachable server never allows");
        assert_eq!(decision(gate_output(200, &json!({"decision": "other"}))).as_deref(), Some("deny"));
    }

    #[test]
    fn fr_s18_the_gate_settings_match_the_skill_tool_with_the_hook_command() {
        let s = gate_settings("\"/bin/ember-a2a\" skill gate");
        let hook = &s["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"], "Skill");
        assert_eq!(hook["hooks"][0]["command"], "\"/bin/ember-a2a\" skill gate");
    }
}
