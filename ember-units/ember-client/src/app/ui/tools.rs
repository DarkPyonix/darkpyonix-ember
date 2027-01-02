//! The Tools screen (FR-L38, #1181, INTENT D58, mockup `tools.html`, `tools.js`, `toolacc.js`):
//! the server's Tools section (`FR-S14`, `GET /api/tools`) by kind, each tool with its access per
//! project, per agent kind and per session, and the access sheet that edits one scoped mode
//! (`PUT /api/tools/{kind}/{id}/access`, owner only). The GitHub card of `FR-L35` sits on the
//! GitHub row (`ui::github_card`). The same access is also set from the project settings
//! (도구 접근, one project's level) and from a conversation session (its own level), owner
//! 2026-11-29.
//!
//! The rule (the strictest set level wins, unset levels skipped, the default only when all three
//! are unset) is [`crate::core::api::effective_mode`]. The decisions built on it (sections,
//! labels, captions, the reason of an effective mode, the summary counts, what a press sends, the
//! read-only view, the project and session lists) are plain functions here, tested without a
//! renderer. `ui::cr::tools` draws them.

use crate::app::ui::github_card::{CiResult, GithubCard};
pub use crate::core::api::{
    CliWeb,
    access_cap, effective_mode, AccessLevel, AccessScope, EffectiveMode, ToolAccess, ToolAccessEdit, ToolEntry, ToolKind,
    IntegrationMetrics, RegisterIntegration, RegisterMcp, ToolMode, ToolsCatalog,
};

pub const TITLE: &str = "도구";
pub const SUBTITLE: &str = "ember-server에 등록한 연동, MCP 서버, CLI와 스킬 · 프로젝트, 에이전트, 세션마다 쓸 수 있는지 정합니다";
pub const RULE_NOTE: &str = "세션에는 프로젝트, 에이전트, 세션 설정 가운데 가장 엄격한 값이 적용됩니다. 하나라도 차단이면 쓸 수 없고, 확인은 허용보다 앞섭니다. 요청 시 확인은 쓸 때마다 승인 대기로 묻습니다.";
pub const SHEET_RULE: &str = "세션에는 세 단계 가운데 가장 엄격한 값이 적용됩니다. 하나라도 차단이면 차단, 확인은 허용보다 앞섭니다. 설정하지 않은 단계는 빠집니다.";
/// The server card's note (mockup `.tl-srv-note`, FR-X8).
pub const SERVER_NOTE: &str = "서버에 등록한 CLI는 서버에서 실행됩니다. 노드 터미널에서 그 이름을 부르면 서버의 설치와 로그인으로 실행하고, 입력과 출력을 노드 터미널로 중계합니다.";
/// A CLI row's mark (mockup `.tl-relay`, FR-X8).
pub const RELAY_NOTE: &str = "서버에서 실행 · 노드 터미널로 중계";
pub const ACCESS: &str = "접근 권한";
pub const DEFAULT_ROW: &str = "기본값";
pub const DEFAULT_HINT: &str = "프로젝트, 에이전트, 세션 어디에도 설정이 없을 때 적용";
pub const DEFAULT_CLOSED_HINT: &str = "프로젝트, 에이전트, 세션에서 허용해야 사용할 수 있습니다";
pub const PROJECTS_HEAD: &str = "프로젝트";
pub const AGENTS_HEAD: &str = "에이전트";
pub const AGENTS_HINT: &str = "에이전트 종류마다 정합니다. 모든 프로젝트의 그 에이전트 세션에 적용됩니다.";
pub const SESSIONS_HEAD: &str = "세션";
pub const SESSIONS_HINT: &str = "대화 하나에만 적용합니다. 프로젝트나 에이전트보다 느슨하게 풀 수는 없습니다.";
pub const READ_ONLY_NOTE: &str = "소유자만 접근 권한을 바꿀 수 있습니다. 지금은 보기만 합니다.";
pub const EMPTY_SECTION: &str = "등록된 도구가 없습니다";
pub const NO_SESSIONS: &str = "이 프로젝트에는 세션이 없습니다";
pub const LOADING: &str = "도구를 불러오는 중입니다";
pub const LOAD_FAILED: &str = "도구 목록을 불러오지 못했습니다";
pub const SAVE_FAILED: &str = "접근 권한을 바꾸지 못했습니다";
pub const SAMPLE_MARK: &str = "(예시)";
/// The project settings section and the session card and sheet (mockup `psSection("도구 접근")`,
/// `rpSec("tools")`, `taOpen`).
pub const SCOPE_TITLE: &str = "도구 접근";
pub const PROJECT_SCOPE_HINT: &str = "이 프로젝트의 세션이 쓰는 연동, MCP 서버, CLI와 스킬. 에이전트와 세션 설정 가운데 가장 엄격한 값이 함께 적용됩니다";
pub const PROJECT_SCOPE_INTRO: &str = "누르면 바로 적용됩니다. 같은 값을 다시 누르면 설정을 지우고 기본값을 따릅니다. 에이전트와 세션별 설정은 도구 화면에서 봅니다.";
pub const SESSION_SCOPE_INTRO: &str = "이 대화에만 적용합니다. 실제 적용 값은 프로젝트, 에이전트, 이 세션 설정 가운데 가장 엄격한 값입니다. 프로젝트나 에이전트가 차단하거나 확인으로 정한 도구는 여기서 더 느슨하게 풀 수 없습니다. 같은 값을 다시 누르면 설정을 지웁니다.";
pub const SESSION_FOLLOWS: &str = "이 세션은 프로젝트와 에이전트 설정을 따릅니다";
pub const SESSION_OPEN: &str = "설정";
/// The conversation top bar's shield button (mockup `data-act="tasheet"`).
pub const SESSION_TOOLS_BUTTON: &str = "이 세션의 도구 접근";
pub const OPEN_IN_TOOLS: &str = "도구 화면에서 보기";
/// The header's primary action (mockup `data-tladd`): it opens the CLI or Skill register sheet
/// (`POST /api/tools/clis`, FR-S18a). Each section has its own add button for its kind.
pub const ADD_TOOL: &str = "도구 추가";
/// The CLI row's line in the access sheet's subtitle (mockup `tlDraw`: `CLI & Skill · 2.62.0 ·
/// 서버에서 실행`, FR-X8).
pub const RUNS_ON_SERVER: &str = "서버에서 실행";
/// A recommended skill that is already registered on this server, or one that is not (FR-S18a).
pub const REC_REGISTERED: &str = "등록됨";
pub const REC_NOT_REGISTERED: &str = "등록 안 됨";
pub const REC_NONE: &str = "이 CLI를 등록할 때 받은 추천 스킬이 없습니다";
/// The integration card's 규칙 (mockup `data-intmanage`): GitHub's rule is the routine's CI
/// trigger, so it opens 루틴.
pub const RULES: &str = "규칙";
/// The server card's line under its name (mockup `.tl-srv-l`).
pub const SERVER_SUB: &str = "모든 에이전트 CLI가 여기서 실행됩니다";

/// The CLI & Skill section's title (FR-S18, INTENT D59), the same in both languages.
pub const KIND_CLI_SKILL: &str = "CLI & Skill";
/// The kind pills on a CLI & Skill row (mockup `.tl-kind`).
pub const PILL_CLI: &str = "CLI";
pub const PILL_SKILL: &str = "Skill";
/// The register button and its sheet's title, the CLI / Skill switch and its fields (mockup
/// `tlAddOpen`).
pub const ADD_LABEL: &str = "CLI 또는 Skill 등록";
pub const ADD_SUBTITLE: &str = "ember-server";
pub const FIELD_COMMAND: &str = "명령 이름";
pub const FIELD_PATH: &str = "서버의 경로";
/// Where a CLI serves its page (FR-S21.1): the field and the 웹 화면 box of its access sheet.
pub const FIELD_WEB: &str = "웹 화면 주소 (선택)";
pub const FIELD_WEB_EXAMPLE: &str = "8888/lab";
pub const WEB_HEAD: &str = "웹 화면";
pub const WEB_NOTE: &str = "이 CLI가 서버에서 여는 웹 화면의 포트와 경로입니다. 포트가 열려 있는 동안 Ember 창으로 열 수 있습니다.";
pub const WEB_BAD: &str = "서버 자신의 http 주소만 쓸 수 있습니다. 예: 8888, 8888/lab, http://localhost:8888/lab";
pub const WEB_NONE: &str = "정해진 웹 화면 주소가 없습니다";
pub const WEB_IDLE: &str = "지금은 이 포트가 열려 있지 않습니다. 서버에서 CLI의 웹 화면을 켠 뒤 다시 확인을 누르세요.";
pub const WEB_CHECK: &str = "다시 확인";
/// Under the emptied field of a set address, before 저장.
pub const WEB_REMOVES: &str = "비운 채 저장하면 주소와 함께 이 CLI의 웹 화면 기록도 지워집니다.";
pub const WEB_SAVE: &str = "저장";
pub const WEB_SAVE_FAILED: &str = "웹 화면 주소를 저장하지 못했습니다";
pub const FIELD_SKILL_DIR: &str = "스킬 폴더 (SKILL.md)";
pub const ADD_CLI_INTRO: &str = "서버의 설치와 로그인으로 실행합니다. 노드 터미널에서 이 이름을 부르면 서버에서 실행하고 입력과 출력을 중계합니다.";
pub const ADD_SKILL_INTRO: &str = "스킬은 서버에 한 번 등록하고, 허용된 세션의 에이전트에 전달합니다. 노드 터미널로 중계하지 않습니다.";
pub const REGISTER: &str = "등록";
pub const CANCEL: &str = "취소";
pub const REGISTER_FAILED: &str = "등록하지 못했습니다";
/// The skill row's access sheet intro (mockup `tlAccessBody`).
pub const SKILL_INTRO: &str = "ember-server에 등록한 스킬입니다. 허용된 세션의 에이전트에만 전달하고, 노드 터미널로 중계하지 않습니다.";
/// The recommended-skill box of a CLI's access sheet (FR-S18b): the list the CLI's installer
/// reported when it was registered.
pub const REC_SKILLS_HEAD: &str = "추천 스킬";
pub const REC_SKILLS_NOTE: &str = "이 CLI를 등록할 때 설치 도구가 알려 준 스킬입니다. 추천은 권한을 바꾸지 않고, 등록하기 전에는 아무것도 등록하지 않습니다.";
/// The owner's one click on a recommendation that is not registered (FR-S18b).
pub const REC_REGISTER: &str = "스킬 등록";
/// The register sheet's line when a recommendation opened it (FR-S18b).
pub const PREFILL_INTRO: &str = "추천 스킬을 등록합니다. 서버에 있는 그 스킬의 폴더를 정하고 등록을 누르면 등록됩니다.";
/// 연동 추가 (mockup `data-intadd`): the button and its sheet (`POST /api/tools/integrations`). The
/// server only accepts a connection its operator provisioned, so the sheet names one; credentials
/// never pass through the client.
pub const INT_ADD_LABEL: &str = "연동 추가";
pub const FIELD_INT_NAME: &str = "이름";
pub const FIELD_INT_CONNECTION: &str = "서버의 연결 이름";
pub const INT_ADD_INTRO: &str = "서버 관리자가 ember-server에 준비한 연결을 이름으로 고릅니다. 토큰과 계정은 서버에만 있고 클라이언트로 오지 않습니다.";
/// The providers the server knows, as (request value, label).
pub const INT_PROVIDERS: [(&str, &str); 5] = [("github", "GitHub"), ("calendar", "Google 캘린더"), ("slack", "Slack"), ("discord", "Discord"), ("gmail", "Gmail")];
/// MCP 서버 추가 (mockup `data-tladd="mcp"`, `POST /api/mcp`, FR-A7): stdio or HTTP.
pub const MCP_ADD_LABEL: &str = "MCP 서버 추가";
pub const MCP_STDIO: &str = "stdio";
pub const MCP_HTTP: &str = "HTTP";
pub const FIELD_MCP_NAME: &str = "이름";
pub const FIELD_MCP_COMMAND: &str = "명령과 인수";
pub const FIELD_MCP_URL: &str = "엔드포인트 URL";
pub const MCP_ADD_INTRO: &str = "ember-server가 띄우고 허용된 세션의 에이전트 CLI에 붙입니다. 바뀐 설정은 각 에이전트가 다음에 시작할 때 적용됩니다.";
/// An integration card's line while its numbers load or when they fail.
pub const METRICS_LOADING: &str = "상태를 확인하는 중입니다";
pub const METRICS_FAILED: &str = "상태를 읽지 못했습니다";

/// The integration sheet's request, or `None` while a field is empty or the provider is unknown.
/// The id is the name in lowercase with other characters as `-`, or the provider and connection
/// when the name has no such character.
pub fn integration_registration(provider: &str, name: &str, connection: &str) -> Option<RegisterIntegration> {
    let (name, connection) = (name.trim(), connection.trim());
    if name.is_empty() || connection.is_empty() || !INT_PROVIDERS.iter().any(|(p, _)| *p == provider) {
        return None;
    }
    let slug = |s: &str| -> String {
        let id: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
        id.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
    };
    let mut id = slug(name);
    if id.is_empty() {
        id = slug(&format!("{provider}-{connection}"));
    }
    Some(RegisterIntegration { id, name: name.into(), provider: provider.into(), connection: connection.into() })
}

/// The MCP sheet's request, or `None` while a field is empty. A stdio command is split on
/// whitespace into the command and its arguments; an HTTP endpoint must be an http(s) URL.
pub fn mcp_registration(http: bool, name: &str, target: &str) -> Option<RegisterMcp> {
    let (name, target) = (name.trim(), target.trim());
    if name.is_empty() || target.is_empty() {
        return None;
    }
    if http {
        return (target.starts_with("https://") || target.starts_with("http://")).then(|| RegisterMcp::http(name, target));
    }
    let mut words = target.split_whitespace();
    let command = words.next()?;
    Some(RegisterMcp::stdio(name, command, words.map(str::to_string).collect()))
}

/// Whether a row's `status_path` is the server's metrics route (GitHub has its own card).
pub fn has_metrics(status_path: Option<&str>) -> bool {
    status_path.is_some_and(|p| p.starts_with("/api/tools/integrations/") && p.ends_with("/metrics"))
}

/// An integration card's state pill from its metrics (mockup `INT_ST`).
pub fn metrics_pill(m: &IntegrationMetrics) -> (&'static str, StateTone) {
    match m.state.as_str() {
        "connected" => ("연결됨", StateTone::Green),
        "reauth_required" => ("다시 연결 필요", StateTone::Orange),
        "disconnected" => ("연결 안 됨", StateTone::Grey),
        _ => ("확인 불가", StateTone::Orange),
    }
}

/// An integration card's big numbers (mockup `.int-stats`).
pub fn metrics_stats(m: &IntegrationMetrics) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(n) = m.meeting_count {
        out.push(("오늘 회의", n.to_string()));
    }
    if let Some(f) = m.focus_minutes {
        out.push(("집중 시간", format!("{}h {:02}m", f / 60, f % 60)));
    }
    if let Some(n) = m.approvals_completed {
        out.push(("Slack에서 승인", n.to_string()));
    }
    if let Some(n) = m.notifications_delivered {
        out.push(("보낸 알림", n.to_string()));
    }
    // Slack's channels are in the lines under its name; its numbers are the two above.
    if !m.channels.is_empty() && m.notifications_delivered.is_none() {
        out.push(("채널", m.channels.len().to_string()));
    }
    if let Some((s, day)) = m.summary.as_ref().and_then(|s| Some((s, summary_weekday(&s.weekday)?))) {
        out.push(("주간 요약", format!("{day} {:02}:00", s.hour)));
    }
    out
}

/// The day of a weekly summary (`mon` to `sun`).
fn summary_weekday(day: &str) -> Option<&'static str> {
    Some(match day {
        "mon" => "월",
        "tue" => "화",
        "wed" => "수",
        "thu" => "목",
        "fri" => "금",
        "sat" => "토",
        "sun" => "일",
        _ => return None,
    })
}

/// What Slack's two numbers cover.
pub const SLACK_WINDOW_NOTE: &str = "최근 7일";

/// The lines under an integration card's numbers: what Slack's cover, and when Gmail's weekly
/// summary goes out, last went out and failed, in the summary's time zone.
pub fn metrics_notes(m: &IntegrationMetrics) -> Vec<String> {
    let mut out = Vec::new();
    if m.notifications_delivered.is_some() || m.approvals_completed.is_some() {
        out.push(SLACK_WINDOW_NOTE.to_string());
    }
    let Some((s, tz)) = m.summary.as_ref().and_then(|s| Some((s, s.time_zone.parse::<chrono_tz::Tz>().ok()?))) else {
        return out;
    };
    let at = |ms: i64| {
        use chrono::{Datelike, Timelike};
        let t = chrono::DateTime::from_timestamp_millis(ms)?.with_timezone(&tz);
        Some(format!("{}월 {}일 {:02}:{:02}", t.month(), t.day(), t.hour(), t.minute()))
    };
    if let Some(t) = s.next_at.and_then(at) {
        out.push(format!("다음 발송 {t}"));
    }
    if let Some(t) = s.last_sent_at.and_then(at) {
        out.push(format!("마지막 발송 {t}"));
    }
    if let Some((f, t)) = s.last_failure.as_ref().and_then(|f| Some((f, at(f.at)?))) {
        let why = if f.code == "reauth_required" { "다시 연결해야 합니다" } else { "Gmail에 연결하지 못했습니다" };
        out.push(format!("발송 실패 {t}: {why}"));
    }
    out
}

/// The lines under an integration's name from its metrics: the account, then the channels.
pub fn metrics_lines(m: &IntegrationMetrics) -> Vec<String> {
    let mut out: Vec<String> = m.account.iter().cloned().collect();
    if !m.channels.is_empty() {
        out.push(m.channels.join(" · "));
    }
    out
}

/// The section title of a kind (mockup `TL_KIND`).
pub fn kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Integration => "연동",
        ToolKind::McpServer => "MCP 서버",
        ToolKind::Cli => KIND_CLI_SKILL,
    }
}

/// The pill of a CLI & Skill row: `CLI` or `Skill`; none for another kind.
pub fn kind_pill(kind: ToolKind, e: &ToolEntry) -> Option<&'static str> {
    (kind == ToolKind::Cli).then(|| if is_skill(kind, e) { PILL_SKILL } else { PILL_CLI })
}

/// The access sheet's subtitle (mockup `TL_KIND[kind][0] + " · " + t.sub`): for a CLI its version
/// and that it runs on the server (`CLI & Skill · 2.62.0 · 서버에서 실행`), for a skill its pill and
/// version (`CLI & Skill · Skill · 1.0.0`), for another kind the kind and the server's detail line.
pub fn sheet_subtitle(kind: ToolKind, e: &ToolEntry) -> String {
    let version = e.version.as_deref().map(str::trim).filter(|v| !v.is_empty());
    let parts: Vec<&str> = match kind_pill(kind, e) {
        Some(PILL_SKILL) => [Some(KIND_CLI_SKILL), Some(PILL_SKILL), version].into_iter().flatten().collect(),
        Some(_) => [Some(KIND_CLI_SKILL), version, Some(RUNS_ON_SERVER)].into_iter().flatten().collect(),
        None => [Some(kind_label(kind)), e.detail.as_deref().map(str::trim).filter(|d| !d.is_empty())].into_iter().flatten().collect(),
    };
    parts.join(" · ")
}

/// One recommended skill of a CLI (FR-S18a): its display name and whether a skill of that id or
/// name is registered on this server (a recommendation may name one that is not).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecSkill {
    /// The id the installer reported; a skill registered from it keeps this id (FR-S18b).
    pub id: String,
    pub name: String,
    pub registered: bool,
}

/// The recommended skills the server keeps for a CLI row, in its order, each checked against the
/// catalogue's registered skills.
pub fn rec_skills(c: &ToolsCatalog, e: &ToolEntry) -> Vec<RecSkill> {
    let skills: Vec<&ToolEntry> = c.clis.iter().filter(|t| is_skill(ToolKind::Cli, t)).collect();
    e.recommended_skills
        .iter()
        .map(|r| RecSkill {
            id: r.id.clone(),
            name: if r.name.is_empty() { r.id.clone() } else { r.name.clone() },
            registered: skills.iter().any(|t| t.id == r.id || t.id == format!("{}-skill", r.id) || (!r.name.is_empty() && t.name == r.name)),
        })
        .collect()
}

/// A recommendation the owner chose to register (FR-S18b): the register sheet opens on Skill with
/// its id and name, and the CLI it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPrefill {
    pub id: String,
    pub name: String,
    pub cli: String,
}

impl SkillPrefill {
    /// The prefill for recommendation `rec` of the CLI row `cli`.
    pub fn of(rec: &RecSkill, cli: &ToolEntry) -> SkillPrefill {
        SkillPrefill { id: rec.id.clone(), name: rec.name.clone(), cli: tool_name(cli) }
    }

    /// The register sheet's head line for it: the skill's name and the CLI that recommended it.
    pub fn line(&self) -> String {
        format!("{} · {} {REC_SKILLS_HEAD}", self.name, self.cli)
    }
}

/// What 등록 sends for a prefilled recommendation, or `None` while the folder is empty: the
/// recommendation's id as both `id` and `command`, so the CLI's row then reads it as registered
/// ([`rec_skills`]), its name, and the folder (FR-S18b).
pub fn skill_registration(prefill: &SkillPrefill, path: &str) -> Option<crate::core::api::RegisterCli> {
    let path = path.trim();
    if path.is_empty() || prefill.id.is_empty() {
        return None;
    }
    Some(crate::core::api::RegisterCli {
        id: prefill.id.clone(),
        name: if prefill.name.is_empty() { prefill.id.clone() } else { prefill.name.clone() },
        command: prefill.id.clone(),
        server_path: Some(path.to_string()),
        kind_detail: "skill",
        web: None,
    })
}

/// The access sheet's first line for a row: a skill has its own, otherwise the kind's.
pub fn entry_intro(kind: ToolKind, e: &ToolEntry) -> &'static str {
    if is_skill(kind, e) { SKILL_INTRO } else { kind_intro(kind) }
}

/// Whether the access sheet carries the recommended-skill notice: a CLI row, not a skill.
pub fn shows_rec_skills(kind: ToolKind, e: &ToolEntry) -> bool {
    kind == ToolKind::Cli && !is_skill(kind, e)
}

/// The CLI & Skill section's line (mockup `tlCliSection`): the counts, then what registering does.
pub fn cli_section_hint(rows: &[ToolEntry]) -> String {
    let skills = rows.iter().filter(|e| is_skill(ToolKind::Cli, e)).count();
    format!(
        "CLI {}개 · Skill {}개 · ember-server에 한 번 등록하고, 프로젝트, 에이전트, 세션마다 쓸 수 있는지 정합니다",
        rows.len() - skills,
        skills
    )
}

/// An address that is not a page on the server's own loopback ([`WEB_BAD`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadWebAddress;

/// The page `text` names (FR-S21.1 (1)): `None` when it is empty. A port, a port and a path, or
/// an `http` address of this server's loopback.
pub fn web_address(text: &str) -> Result<Option<CliWeb>, BadWebAddress> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let scheme = text.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"));
    let rest = if scheme { &text[7..] } else { text };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (at, path) = rest.split_at(end);
    let port = match at.rsplit_once(':') {
        Some((host, port)) if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" => port,
        // `http://8888/` names a host, not a port.
        None if !scheme => at,
        _ => return Err(BadWebAddress),
    };
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BadWebAddress);
    }
    let port = port.parse::<u16>().ok().filter(|p| *p != 0).ok_or(BadWebAddress)?;
    // A fragment stays in the browser and is no part of a request.
    let path = path.split('#').next().unwrap_or("");
    let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    if path.len() > 1024 || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(BadWebAddress);
    }
    Ok(Some(CliWeb { port, path, screen: None }))
}

/// Whether saving `text` removes the address `set` and the CLI's web screen ([`WEB_REMOVES`]).
pub fn removes_web(set: Option<&CliWeb>, text: &str) -> bool {
    set.is_some() && web_address(text) == Ok(None)
}

/// The field's text for a set address.
pub fn web_address_text(web: &CliWeb) -> String {
    format!("{}{}", web.port, web.path)
}

/// What the register sheet sends (mockup `tlAddOpen`), or `None` while a field is empty or `web`
/// is no address of the server's ([`web_address`]). A CLI
/// is its command name and optional server path; a skill is its folder, named by the folder's
/// last part. The id is that name in lowercase with other characters as `-`; a skill's has
/// `-skill` after it so a CLI and a skill of one name stay apart.
pub fn registration(skill: bool, command: &str, path: &str, web: &str) -> Option<crate::core::api::RegisterCli> {
    let web = if skill { None } else { web_address(web).ok()? };
    let (command, path) = (command.trim(), path.trim());
    let name = if skill {
        path.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string()
    } else {
        command.to_string()
    };
    let mut id: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    id = id.trim_matches('-').to_string();
    if id.is_empty() || (skill && path.is_empty()) {
        return None;
    }
    if skill {
        id.push_str("-skill");
    }
    Some(crate::core::api::RegisterCli {
        id,
        command: name.clone(),
        name,
        server_path: (!path.is_empty()).then(|| path.to_string()),
        kind_detail: if skill { "skill" } else { "cli" },
        web,
    })
}

/// The line under a section title (mockup `tlSecHead`).
pub fn kind_hint(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Integration => "외부 신호가 팀원의 일이 됩니다",
        ToolKind::McpServer => "ember-server가 띄우고 허용된 세션의 에이전트 CLI에 붙입니다",
        ToolKind::Cli => "서버에 설치하고 로그인한 CLI와 에이전트 스킬 · CLI는 노드 터미널에서 부르면 서버에서 실행합니다",
    }
}

/// The sheet's first line for a kind (mockup `tlAccessBody`). A server CLI runs on the server
/// with its I/O relayed to the node terminal (FR-X8).
pub fn kind_intro(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Integration => "ember-server가 이 연동의 토큰을 갖고 있고, 허용된 세션만 씁니다.",
        ToolKind::McpServer => "ember-server가 이 MCP 서버를 띄우고, 허용된 세션의 에이전트 CLI에만 붙입니다.",
        ToolKind::Cli => "ember-server에 설치하고 로그인한 명령입니다. 노드 터미널에서 이 이름을 부르면 서버에서 실행하고, 입력과 출력을 노드 터미널로 중계합니다. 노드마다 설치하거나 로그인하지 않습니다.",
    }
}

/// The long name of a mode (mockup `TL_ST`).
pub fn mode_label(m: ToolMode) -> &'static str {
    match m {
        ToolMode::Allow => "허용",
        ToolMode::Ask => "요청 시 확인",
        ToolMode::Deny => "차단",
    }
}

/// The short name on a three-way control and a summary chip (mockup `TL_SHORT`).
pub fn mode_short(m: ToolMode) -> &'static str {
    match m {
        ToolMode::Allow => "허용",
        ToolMode::Ask => "확인",
        ToolMode::Deny => "차단",
    }
}

pub const MODES: [ToolMode; 3] = [ToolMode::Allow, ToolMode::Ask, ToolMode::Deny];

/// The name of a level (mockup `TL_LVL`).
pub fn level_label(l: AccessLevel) -> &'static str {
    match l {
        AccessLevel::Default => "기본값",
        AccessLevel::Project => "프로젝트",
        AccessLevel::Agent => "에이전트",
        AccessLevel::Session => "세션",
    }
}

/// The reason beside an effective mode (mockup `tlWhy`): `프로젝트 차단`, `에이전트에서 확인`,
/// `세션 허용`, or `기본값 따름`.
pub fn why(e: EffectiveMode) -> String {
    let n = level_label(e.level);
    match (e.level, e.mode) {
        (AccessLevel::Default, _) => "기본값 따름".to_string(),
        (_, ToolMode::Deny) => format!("{n} 차단"),
        (_, ToolMode::Ask) => format!("{n}에서 확인"),
        (_, ToolMode::Allow) => format!("{n} 허용"),
    }
}

/// The harness name of an agent kind.
pub fn agent_name(kind: &str) -> String {
    crate::app::ui::usage::agent_label(kind)
}

/// The pill of a tool's `state` (mockup `TL_STATE`, and `INT_ST` for an integration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateTone {
    Green,
    Orange,
    Blue,
    Grey,
}

pub fn state_pill(kind: ToolKind, state: Option<&str>) -> Option<(&'static str, StateTone)> {
    let int = kind == ToolKind::Integration;
    Some(match state? {
        "on" => (if int { "연결됨" } else { "사용 가능" }, StateTone::Green),
        "warn" => (if int { "재인증 필요" } else { "확인 필요" }, StateTone::Orange),
        "off" => (if int { "연결 안 됨" } else { "꺼짐" }, StateTone::Grey),
        "busy" => ("연결 중", StateTone::Blue),
        _ => return None,
    })
}

/// The picture on a tool's tile (mockup `tlGlyph` for an integration, `I("server-stack")` for an
/// MCP server, `I("cmd")` for a CLI, `I("spark")` for a skill).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Git,
    Calendar,
    Hash,
    Chats,
    Mail,
    Linear,
    Globe,
    ServerStack,
    Cmd,
    Spark,
}

pub fn glyph(kind: ToolKind, e: &ToolEntry) -> Glyph {
    let id = e.id.as_str();
    match kind {
        ToolKind::McpServer => Glyph::ServerStack,
        ToolKind::Cli if is_skill(kind, e) => Glyph::Spark,
        ToolKind::Cli => Glyph::Cmd,
        ToolKind::Integration => match id.to_ascii_lowercase().as_str() {
            "github" => Glyph::Git,
            "calendar" | "google-calendar" | "gcal" => Glyph::Calendar,
            "slack" => Glyph::Hash,
            "discord" => Glyph::Chats,
            "mail" | "gmail" => Glyph::Mail,
            "linear" => Glyph::Linear,
            _ => Glyph::Globe,
        },
    }
}

/// An integration card's lines under its name (mockup `.int-acct` and the sync line): the
/// server's one detail line split at its first ` · `, the account first.
pub fn detail_lines(detail: Option<&str>) -> Vec<String> {
    let Some(d) = detail.map(str::trim).filter(|d| !d.is_empty()) else {
        return Vec::new();
    };
    match d.split_once(" · ") {
        Some((a, rest)) => vec![a.to_string(), rest.to_string()],
        None => vec![d.to_string()],
    }
}

/// A section head's line (mockup `tlSecHead`): the integrations count what is connected and what
/// needs attention before the kind's line (`3개 연결 · 1개 주의 · 외부 신호가 ...`); the CLI &
/// Skill section's line counts its CLIs and skills ([`cli_section_hint`]).
pub fn section_line(s: &ToolSection) -> String {
    if s.kind != ToolKind::Integration {
        return s.hint.clone();
    }
    let count = |st: &str| s.rows.iter().filter(|r| r.state.as_deref() == Some(st)).count();
    let warn = count("warn");
    let warn = if warn > 0 { format!("{warn}개 주의 · ") } else { String::new() };
    format!("{}개 연결 · {warn}{}", count("on"), s.hint)
}

/// The server card's three numbers (mockup `.tl-srv-k`): the number, its total (drawn small after
/// a slash) and its label.
pub fn server_numbers(c: &ToolsCatalog) -> [(String, Option<String>, &'static str); 3] {
    let on = |v: &[ToolEntry]| v.iter().filter(|t| t.state.as_deref() == Some("on")).count();
    [
        (on(&c.integrations).to_string(), Some(c.integrations.len().to_string()), "연동 연결"),
        (on(&c.mcp_servers).to_string(), Some(c.mcp_servers.len().to_string()), "MCP 사용 가능"),
        (c.clis.len().to_string(), None, kind_label(ToolKind::Cli)),
    ]
}

/// One chip of a tool's access summary (mockup `.tl-c`): a mode with its dot, or the individual
/// settings (`개별 N`, no mode) when there are any. A zero count is drawn faint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessChip {
    pub mode: Option<ToolMode>,
    pub label: String,
    pub zero: bool,
}

pub fn access_chips(s: &AccessSummary) -> Vec<AccessChip> {
    let mut v: Vec<AccessChip> = MODES
        .iter()
        .map(|m| AccessChip { mode: Some(*m), label: format!("{} {}", mode_short(*m), s.count(*m)), zero: s.count(*m) == 0 })
        .collect();
    if s.exceptions > 0 {
        v.push(AccessChip { mode: None, label: format!("개별 {}", s.exceptions), zero: false });
    }
    v
}

/// One of the sheet's three summary tiles (mockup `.tl-meta`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaTile {
    pub head: String,
    pub line: String,
}

/// 프로젝트 N, 에이전트 N with their explicit settings and unset count, and 세션 N (실제 적용) with
/// what applies to every session.
pub fn meta_tiles(a: &ToolAccess, d: &Directory) -> [MetaTile; 3] {
    [
        MetaTile {
            head: format!("{PROJECTS_HEAD} {}", d.projects.len()),
            line: level_line(d.projects.iter().map(|id| a.projects.get(id).copied())),
        },
        MetaTile {
            head: format!("{AGENTS_HEAD} {}", d.agents.len()),
            line: level_line(d.agents.iter().map(|g| a.agents.get(g).copied())),
        },
        MetaTile { head: format!("{SESSIONS_HEAD} {} (실제 적용)", d.sessions.len()), line: session_summary(a, &d.sessions).line() },
    ]
}

/// Whether a metric reads as a number (`6`, `88%`, `100+`) and takes the big type; a word such as
/// 알 수 없음 takes the smaller one.
pub fn metric_is_number(v: &str) -> bool {
    let t = v.trim().trim_end_matches(['%', '+']);
    !t.is_empty() && t.parse::<f64>().is_ok()
}

/// The GitHub card's big numbers (mockup `.int-stats`: 열린 PR, 리뷰 대기, CI 통과율), from the
/// `FR-L35` card. The repository count is in the CI line and the repository rows, so it is left out.
pub fn github_metrics(card: &GithubCard) -> Vec<(&'static str, String)> {
    card.kpis.iter().skip(1).cloned().collect()
}

/// The GitHub card's CI strip (mockup `.int-ci`, `최근 CI 14회 · develop`): the first repository
/// that has runs, newest first, and its line.
pub fn ci_strip(card: &GithubCard) -> Option<(Vec<CiResult>, String)> {
    let r = card.repos.iter().find(|r| r.error.is_none() && !r.ci.is_empty())?;
    Some((r.ci.clone(), format!("최근 CI {}회 · {}", r.ci.len(), r.name)))
}

// ---------------------------------------------------------------------------------------------
// Who the access is about
// ---------------------------------------------------------------------------------------------

/// A conversation session with its project and agent kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub project: String,
    /// The agent kind (`claude-code`, `codex`, ...), the agent level's key.
    pub agent: String,
}

/// The projects, agent kinds and sessions a sheet lists: the ones the client knows, and any the
/// server names in the access map that the client does not know (shown by id), so no setting is
/// hidden.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Directory {
    /// Project ids, in the client's order.
    pub projects: Vec<String>,
    /// Agent kinds, in the order the sessions first name them.
    pub agents: Vec<String>,
    pub sessions: Vec<Member>,
}

/// The agent kinds of `sessions`, in the order they first appear (mockup `tlAgents`).
pub fn agents_of(sessions: &[Member]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for s in sessions {
        if !s.agent.is_empty() && !v.contains(&s.agent) {
            v.push(s.agent.clone());
        }
    }
    v
}

impl Directory {
    pub fn with_access(&self, a: &ToolAccess) -> Directory {
        let mut d = self.clone();
        for p in a.projects.keys() {
            if !d.projects.contains(p) {
                d.projects.push(p.clone());
            }
        }
        for g in a.agents.keys() {
            if !d.agents.contains(g) {
                d.agents.push(g.clone());
            }
        }
        for id in a.sessions.keys() {
            if !d.sessions.iter().any(|m| &m.id == id) {
                d.sessions.push(Member { id: id.clone(), name: id.clone(), project: String::new(), agent: String::new() });
            }
        }
        d
    }

    pub fn session_name(&self, id: &str) -> String {
        self.sessions.iter().find(|m| m.id == id).map_or_else(|| id.to_string(), |m| m.name.clone())
    }
}

// ---------------------------------------------------------------------------------------------
// Access rules on top of `effective_mode`
// ---------------------------------------------------------------------------------------------

/// The mode that applies to one session.
pub fn session_effective(a: &ToolAccess, s: &Member) -> EffectiveMode {
    a.effective(&s.project, &s.agent, &s.id)
}

/// What one session's own setting cannot loosen (its project's and agent's setting).
pub fn session_cap(a: &ToolAccess, s: &Member) -> Option<EffectiveMode> {
    a.cap(&s.project, &s.agent)
}

/// Counts per mode, and the number of individual settings (mockup `tlSum`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccessSummary {
    pub allow: usize,
    pub ask: usize,
    pub deny: usize,
    pub exceptions: usize,
}

impl AccessSummary {
    pub fn count(&self, m: ToolMode) -> usize {
        match m {
            ToolMode::Allow => self.allow,
            ToolMode::Ask => self.ask,
            ToolMode::Deny => self.deny,
        }
    }

    /// `허용 3 · 확인 1 · 차단 1`.
    pub fn line(&self) -> String {
        MODES.iter().map(|m| format!("{} {}", mode_short(*m), self.count(*m))).collect::<Vec<_>>().join(" · ")
    }
}

fn tally(modes: impl Iterator<Item = ToolMode>) -> AccessSummary {
    let mut s = AccessSummary::default();
    for m in modes {
        match m {
            ToolMode::Allow => s.allow += 1,
            ToolMode::Ask => s.ask += 1,
            ToolMode::Deny => s.deny += 1,
        }
    }
    s
}

/// A tool's row summary: what applies to each known session, and how many agent and session
/// settings it holds (`개별 N`).
pub fn session_summary(a: &ToolAccess, sessions: &[Member]) -> AccessSummary {
    AccessSummary { exceptions: a.agents.len() + a.sessions.len(), ..tally(sessions.iter().map(|s| session_effective(a, s).mode)) }
}

/// The sheet's `.tl-meta` line for the explicit settings of one level, with the unset count.
pub fn level_line(set: impl Iterator<Item = Option<ToolMode>>) -> String {
    let all: Vec<Option<ToolMode>> = set.collect();
    let unset = all.iter().filter(|m| m.is_none()).count();
    let line = tally(all.into_iter().flatten()).line();
    if unset > 0 {
        format!("{line} · 설정 안 함 {unset}")
    } else {
        line
    }
}

// ---------------------------------------------------------------------------------------------
// Rows and sections
// ---------------------------------------------------------------------------------------------

/// One tool on the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRow {
    pub kind: ToolKind,
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
    pub pill: Option<(&'static str, StateTone)>,
    /// The server's `state` (`on`, `warn`, `off`, `busy`), for the section line and an off card.
    pub state: Option<String>,
    pub access: ToolAccess,
    /// The default mode, as the row's first chip.
    pub default_line: String,
    /// `프로젝트 · 허용` per project setting, in the access map's order.
    pub project_exceptions: Vec<(String, ToolMode)>,
    /// Per agent kind setting, by the harness name.
    pub agent_exceptions: Vec<(String, ToolMode)>,
    /// Per session setting, by the session's name.
    pub session_exceptions: Vec<(String, ToolMode)>,
    /// The GitHub integration carries the `FR-L35` card.
    pub github_card: bool,
    /// A server CLI runs on the server, its I/O relayed to the node terminal (FR-X8).
    pub relayed: bool,
    /// An agent skill, not a command (FR-S18): it is handed to the agent, never relayed.
    pub skill: bool,
    /// The `CLI` or `Skill` pill of a CLI & Skill row.
    pub pill_kind: Option<&'static str>,
    /// The version the server recorded for a CLI or a skill, beside the pill (mockup `c.ver`).
    pub version: Option<String>,
    /// The tile's picture.
    pub glyph: Glyph,
    /// An integration the server reports numbers for (`GET /api/tools/integrations/{id}/metrics`).
    pub metrics: bool,
}

/// The card's heading over an integration's latest agent uses (FR-S14c).
pub const ACTIVITY_TITLE: &str = "최근 에이전트 사용";
/// How many uses the card shows.
pub const ACTIVITY_SHOWN: usize = 3;

/// The card's word for a use's outcome.
pub fn outcome_label(outcome: &str) -> &'static str {
    match outcome {
        "allowed" => "허용됨",
        "held" => "확인 대기",
        "refused" => "거부됨",
        _ => "실패",
    }
}

/// The card's lines for an integration's latest uses: `<tool> · <outcome> · <session name>`, at
/// most [`ACTIVITY_SHOWN`], newest first as the server sends them; none when there are none.
pub fn activity_lines(uses: &[crate::core::api::IntegrationUse], dir: &Directory) -> Vec<String> {
    uses.iter()
        .take(ACTIVITY_SHOWN)
        .map(|u| format!("{} · {} · {}", u.tool, outcome_label(&u.outcome), dir.session_name(&u.session_id)))
        .collect()
}

/// Whether a row is the GitHub integration (its id, or the GitHub status path).
pub fn is_github(kind: ToolKind, e: &ToolEntry) -> bool {
    kind == ToolKind::Integration
        && (e.id.eq_ignore_ascii_case("github")
            || e.status_path.as_deref() == Some("/api/integrations/github"))
}

pub fn tool_name(e: &ToolEntry) -> String {
    if e.name.is_empty() { e.id.clone() } else { e.name.clone() }
}

/// Whether a CLI & Skill row is a skill (`kind_detail` is `skill`).
pub fn is_skill(kind: ToolKind, e: &ToolEntry) -> bool {
    kind == ToolKind::Cli && e.kind_detail.as_deref() == Some("skill")
}

pub fn row(kind: ToolKind, e: &ToolEntry, dir: &Directory) -> ToolRow {
    let skill = is_skill(kind, e);
    ToolRow {
        kind,
        id: e.id.clone(),
        name: tool_name(e),
        detail: e.detail.clone(),
        pill: state_pill(kind, e.state.as_deref()),
        state: e.state.clone(),
        access: e.access.clone(),
        default_line: format!("{DEFAULT_ROW} {}", mode_label(e.access.default)),
        project_exceptions: e.access.projects.iter().map(|(p, m)| (p.clone(), *m)).collect(),
        agent_exceptions: e.access.agents.iter().map(|(g, m)| (agent_name(g), *m)).collect(),
        session_exceptions: e.access.sessions.iter().map(|(s, m)| (dir.session_name(s), *m)).collect(),
        github_card: is_github(kind, e),
        relayed: kind == ToolKind::Cli && !skill,
        skill,
        pill_kind: kind_pill(kind, e),
        version: e.version.clone().filter(|v| !v.trim().is_empty()),
        glyph: glyph(kind, e),
        metrics: kind == ToolKind::Integration && has_metrics(e.status_path.as_deref()),
    }
}

/// One section of the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSection {
    pub kind: ToolKind,
    pub title: &'static str,
    pub hint: String,
    pub rows: Vec<ToolRow>,
}

/// What the kind filter shows (mockup `.tl-filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Only(ToolKind),
}

impl Filter {
    pub fn shows(self, kind: ToolKind) -> bool {
        match self {
            Filter::All => true,
            Filter::Only(k) => k == kind,
        }
    }
}

/// The filter chips: 전체, then each kind with its count.
pub fn filter_chips(c: &ToolsCatalog) -> Vec<(Filter, String)> {
    let mut v = vec![(Filter::All, "전체".to_string())];
    for k in ToolKind::ALL {
        v.push((Filter::Only(k), format!("{} {}", kind_label(k), c.of(k).len())));
    }
    v
}

/// The sections in the screen's order (연동, MCP 서버, CLI & Skill), each with the server's rows in
/// the server's order. Every section is shown under 전체, even an empty one, so the kinds stay
/// where the reader expects them.
pub fn sections(c: &ToolsCatalog, dir: &Directory, filter: Filter) -> Vec<ToolSection> {
    ToolKind::ALL
        .into_iter()
        .filter(|k| filter.shows(*k))
        .map(|kind| ToolSection {
            kind,
            title: kind_label(kind),
            hint: if kind == ToolKind::Cli { cli_section_hint(c.of(kind)) } else { kind_hint(kind).to_string() },
            rows: c.of(kind).iter().map(|e| row(kind, e, dir)).collect(),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The three-way control (mockup `tlTri`)
// ---------------------------------------------------------------------------------------------

/// The tool an open sheet edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetTarget {
    pub kind: ToolKind,
    pub id: String,
}

/// One three-way control: which scope, which mode is set explicitly (`None`: unset), which
/// mode it follows while unset (drawn outlined), the cap a session cannot loosen, and whether
/// the whole control is locked (a session whose project or agent denies the tool).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tri {
    pub scope: AccessScope,
    pub id: Option<String>,
    pub explicit: Option<ToolMode>,
    pub follow: Option<ToolMode>,
    pub cap: Option<EffectiveMode>,
    pub locked: bool,
    /// The caption under the row's name.
    pub caption: String,
}

impl Tri {
    /// Whether `m` can be pressed: not on a locked row, and never looser than the cap.
    pub fn offers(&self, m: ToolMode) -> bool {
        !self.locked && self.cap.is_none_or(|c| !c.mode.is_stricter_than(m))
    }
}

/// The default's control. It is locked at 차단 for an integration that reads a calendar, a chat or
/// a mailbox (FR-S14h): the server opens those at a project, an agent or a session only.
pub fn default_tri(entry: &ToolEntry, a: &ToolAccess) -> Tri {
    let closed = matches!(entry.provider.as_deref(), Some("calendar" | "slack" | "discord" | "gmail"));
    Tri {
        scope: AccessScope::Default,
        id: None,
        explicit: Some(a.default),
        follow: Some(a.default),
        cap: None,
        locked: closed,
        caption: if closed { DEFAULT_CLOSED_HINT } else { DEFAULT_HINT }.to_string(),
    }
}

/// `세션 N개에 차단`, `최소 확인` or `허용` (mockup `tlAccessBody` project and agent rows).
fn reach(n: usize, m: ToolMode) -> String {
    let what = match m {
        ToolMode::Deny => "차단",
        ToolMode::Ask => "최소 확인",
        ToolMode::Allow => "허용",
    };
    format!("세션 {n}개에 {what}")
}

pub fn project_tri(a: &ToolAccess, project: &str, dir: &Directory) -> Tri {
    let own = a.projects.get(project).copied();
    let n = dir.sessions.iter().filter(|s| s.project == project).count();
    Tri {
        scope: AccessScope::Project,
        id: Some(project.to_string()),
        explicit: own,
        follow: None,
        cap: None,
        locked: false,
        caption: match own {
            Some(m) => reach(n, m),
            None => format!("설정 안 함 · 기본값 {}", mode_label(a.default)),
        },
    }
}

pub fn agent_tri(a: &ToolAccess, agent: &str, dir: &Directory) -> Tri {
    let own = a.agents.get(agent).copied();
    let n = dir.sessions.iter().filter(|s| s.agent == agent).count();
    Tri {
        scope: AccessScope::Agent,
        id: Some(agent.to_string()),
        explicit: own,
        follow: None,
        cap: None,
        locked: false,
        caption: match own {
            Some(m) => format!("이 에이전트의 {}", reach(n, m)),
            None => format!("설정 안 함 · 세션 {n}개"),
        },
    }
}

/// A session's control: a project or agent deny locks it at 차단; otherwise the modes looser than
/// its cap are not offered, and while unset it follows the cap or the default.
pub fn session_tri(a: &ToolAccess, s: &Member) -> Tri {
    let cap = session_cap(a, s);
    let locked = cap.is_some_and(|c| c.mode == ToolMode::Deny);
    let own = a.sessions.get(&s.id).copied();
    let follow = if locked { ToolMode::Deny } else { cap.map_or(a.default, |c| c.mode) };
    Tri {
        scope: AccessScope::Session,
        id: Some(s.id.clone()),
        explicit: if locked { None } else { own },
        follow: Some(follow),
        cap,
        locked,
        caption: match (cap, own) {
            (Some(c), _) if locked => why(c),
            (_, Some(m)) => format!("세션 {}", mode_label(m)),
            (Some(c), None) => format!("{} 따름: {}", level_label(c.level), mode_label(c.mode)),
            (None, None) => format!("기본값 따름: {}", mode_label(a.default)),
        },
    }
}

/// What pressing `pressed` on a control sends, or `None` when nothing changes. The default takes
/// a new mode only; a project, agent or session pressed on its own mode resets it to unset
/// (mockup `tlSetLevel`: the same value again clears it). A read-only view, a locked row and a
/// mode looser than the session's cap send nothing.
pub fn press(editable: bool, t: &Tri, pressed: ToolMode) -> Option<ToolAccessEdit> {
    if !editable || !t.offers(pressed) {
        return None;
    }
    let mode = match t.scope {
        AccessScope::Default if t.explicit == Some(pressed) => return None,
        AccessScope::Default => Some(pressed),
        _ if t.explicit == Some(pressed) => None,
        _ => Some(pressed),
    };
    Some(ToolAccessEdit { scope: t.scope, id: t.id.clone(), mode })
}

/// Apply an edit to the held access, as the server will (the screen shows it at once and reads
/// the list again if the call fails).
pub fn apply(a: &mut ToolAccess, e: &ToolAccessEdit) {
    let map = match e.scope {
        AccessScope::Default => {
            if let Some(m) = e.mode {
                a.default = m;
            }
            return;
        }
        AccessScope::Project => &mut a.projects,
        AccessScope::Agent => &mut a.agents,
        AccessScope::Session => &mut a.sessions,
    };
    let Some(id) = e.id.clone() else { return };
    match e.mode {
        Some(m) => {
            map.insert(id, m);
        }
        None => {
            map.remove(&id);
        }
    }
}

/// Apply an edit to the tool it names in a held catalog.
pub fn apply_to(c: &mut ToolsCatalog, target: &SheetTarget, e: &ToolAccessEdit) {
    if let Some(t) = c.of_mut(target.kind).iter_mut().find(|t| t.id == target.id) {
        apply(&mut t.access, e);
    }
}

/// The session filter of the sheet: every session, or one project's, sorted by project then
/// name (mockup `tl-pf`, and its sort by project).
pub fn sessions_shown<'a>(d: &'a Directory, project: Option<&str>) -> Vec<&'a Member> {
    let mut v: Vec<&Member> = d.sessions.iter().filter(|m| project.is_none_or(|p| m.project == p)).collect();
    v.sort_by(|a, b| a.project.cmp(&b.project).then_with(|| a.name.cmp(&b.name)));
    v
}

// ---------------------------------------------------------------------------------------------
// One project's or one session's list (mockup `tlScopeList`)
// ---------------------------------------------------------------------------------------------

/// Whose level a list edits: a project (the project settings' 도구 접근) or a session (the
/// conversation's 도구 접근 sheet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Project(String),
    Session(Member),
}

/// One tool in a project's or a session's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeRow {
    pub kind: ToolKind,
    pub id: String,
    pub name: String,
    /// Under the name: the project's setting and its sessions, or a session's project and agent.
    pub caption: String,
    pub tri: Tri,
    /// The session list shows the effective mode and its reason beside the control.
    pub effective: Option<EffectiveMode>,
    /// The row's tile picture (a skill's spark, a CLI's prompt, ...).
    pub glyph: Glyph,
}

fn short_or_unset(m: Option<ToolMode>) -> &'static str {
    m.map_or("미설정", mode_short)
}

pub fn scope_row(kind: ToolKind, e: &ToolEntry, dir: &Directory, scope: &Scope) -> ScopeRow {
    let a = &e.access;
    let (caption, tri, effective) = match scope {
        Scope::Project(pid) => {
            let own = a.projects.get(pid).copied();
            let mine: Vec<&Member> = dir.sessions.iter().filter(|s| &s.project == pid).collect();
            let allowed = mine.iter().filter(|s| session_effective(a, s).mode == ToolMode::Allow).count();
            let head = match own {
                Some(m) => format!("{} 설정", mode_label(m)),
                None => format!("설정 안 함 · 기본값 {}", mode_label(a.default)),
            };
            let caption = if mine.is_empty() { head } else { format!("{head} · 세션 {}개 중 허용 {allowed}", mine.len()) };
            (caption, project_tri(a, pid, dir), None)
        }
        Scope::Session(s) => {
            let caption = format!(
                "프로젝트 {} · {} {}",
                short_or_unset(a.projects.get(&s.project).copied()),
                agent_name(&s.agent),
                short_or_unset(a.agents.get(&s.agent).copied())
            );
            (caption, session_tri(a, s), Some(session_effective(a, s)))
        }
    };
    ScopeRow { kind, id: e.id.clone(), name: tool_name(e), caption, tri, effective, glyph: glyph(kind, e) }
}

/// Every tool of the catalog by kind, in the screen's order, for one project or one session.
pub fn scope_groups(c: &ToolsCatalog, dir: &Directory, scope: &Scope) -> Vec<(ToolKind, Vec<ScopeRow>)> {
    ToolKind::ALL.into_iter().map(|k| (k, c.of(k).iter().map(|e| scope_row(k, e, dir, scope)).collect())).collect()
}

/// A session's effective modes over every tool, and how many tools it sets itself (the right
/// panel's 도구 접근 card, mockup `tlSessCounts`).
pub fn session_counts(c: &ToolsCatalog, s: &Member) -> AccessSummary {
    let all: Vec<&ToolEntry> = ToolKind::ALL.iter().flat_map(|k| c.of(*k)).collect();
    AccessSummary {
        exceptions: all.iter().filter(|e| e.access.sessions.contains_key(&s.id)).count(),
        ..tally(all.iter().map(|e| session_effective(&e.access, s).mode))
    }
}

/// The card's line: how many tools this session sets, or that it follows its project and agent.
pub fn session_card_line(counts: &AccessSummary) -> String {
    if counts.exceptions > 0 {
        format!("이 세션에서 정한 도구 {}개", counts.exceptions)
    } else {
        SESSION_FOLLOWS.to_string()
    }
}

// ---------------------------------------------------------------------------------------------
// Capture hooks
// ---------------------------------------------------------------------------------------------

/// `EMBER_CR_TOOLS_FILTER=int|mcp|cli` (mockup `tools.html#int`).
pub fn parse_filter(v: Option<&str>) -> Filter {
    match v {
        Some("int") | Some("integrations") => Filter::Only(ToolKind::Integration),
        Some("mcp") | Some("mcp_servers") => Filter::Only(ToolKind::McpServer),
        Some("cli") | Some("clis") => Filter::Only(ToolKind::Cli),
        _ => Filter::All,
    }
}

/// `EMBER_CR_TOOLS_SHEET=int:github|mcp:playwright|cli:gh` opens that tool's access sheet
/// (mockup `tools.html#int:github`).
pub fn parse_sheet(v: Option<&str>) -> Option<SheetTarget> {
    let (k, id) = v?.split_once(':')?;
    let kind = match k {
        "int" | "integration" | "integrations" => ToolKind::Integration,
        "mcp" | "mcp_servers" => ToolKind::McpServer,
        "cli" | "clis" => ToolKind::Cli,
        _ => return None,
    };
    (!id.is_empty()).then(|| SheetTarget { kind, id: id.to_string() })
}

pub fn filter_from_env() -> Filter {
    parse_filter(crate::app::capture::env("EMBER_CR_TOOLS_FILTER").as_deref())
}

pub fn sheet_from_env() -> Option<SheetTarget> {
    parse_sheet(crate::app::capture::env("EMBER_CR_TOOLS_SHEET").as_deref())
}

/// `EMBER_CR_TOOLS_READONLY=1` shows the view another member sees.
pub fn read_only_from_env() -> bool {
    crate::app::capture::is("EMBER_CR_TOOLS_READONLY", "1")
}

/// `EMBER_CR_SESSION_TOOLS=1` opens the conversation's 도구 접근 sheet (mockup
/// `conversation.html#s1/tools`).
pub fn session_sheet_from_env() -> bool {
    crate::app::capture::is("EMBER_CR_SESSION_TOOLS", "1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use ToolMode::{Allow, Ask, Deny};

    #[test]
    fn fr_s14c_the_card_lists_the_latest_agent_uses() {
        use crate::core::api::IntegrationUse;
        let dir = Directory {
            sessions: vec![Member { id: "s1".into(), name: "README 정리".into(), project: "p".into(), agent: "codex".into() }],
            ..Default::default()
        };
        let u = |tool: &str, outcome: &str, session: &str| IntegrationUse {
            session_id: session.into(),
            tool: tool.into(),
            outcome: outcome.into(),
            at: 1,
        };
        assert!(activity_lines(&[], &dir).is_empty(), "no uses, no lines");
        let uses = [
            u("create_issue_comment", "refused", "s1"),
            u("list_pull_requests", "allowed", "s1"),
            u("list_pull_requests", "held", "gone"),
            u("list_pull_requests", "failed", "s1"),
        ];
        assert_eq!(
            activity_lines(&uses, &dir),
            [
                "create_issue_comment · 거부됨 · README 정리",
                "list_pull_requests · 허용됨 · README 정리",
                "list_pull_requests · 확인 대기 · gone",
            ]
        );
        assert_eq!(outcome_label("failed"), "실패");
    }

    fn map(v: &[(&str, ToolMode)]) -> BTreeMap<String, ToolMode> {
        v.iter().map(|(k, m)| (k.to_string(), *m)).collect()
    }

    fn entry(id: &str, name: &str, def: ToolMode, projects: &[(&str, ToolMode)], agents: &[(&str, ToolMode)], sessions: &[(&str, ToolMode)]) -> ToolEntry {
        ToolEntry {
            id: id.into(),
            name: name.into(),
            access: ToolAccess { default: def, projects: map(projects), agents: map(agents), sessions: map(sessions) },
            ..Default::default()
        }
    }

    fn sess(id: &str, name: &str, project: &str, agent: &str) -> Member {
        Member { id: id.into(), name: name.into(), project: project.into(), agent: agent.into() }
    }

    fn dir() -> Directory {
        Directory {
            projects: vec!["ember".into(), "core".into(), "site".into()],
            agents: vec!["claude-code".into(), "codex".into()],
            sessions: vec![
                sess("s1", "ember-리더", "ember", "claude-code"),
                sess("s2", "core-구현", "core", "codex"),
                sess("s3", "site-배포", "site", "claude-code"),
            ],
        }
    }

    fn catalog() -> ToolsCatalog {
        ToolsCatalog {
            integrations: vec![
                ToolEntry {
                    status_path: Some("/api/integrations/github".into()),
                    ..entry("github", "GitHub", Ask, &[("ember", Allow), ("site", Deny)], &[("codex", Ask)], &[("s1", Deny)])
                },
                ToolEntry {
                    status_path: Some("/api/tools/integrations/slack/metrics".into()),
                    ..entry("slack", "Slack", Deny, &[], &[], &[])
                },
            ],
            mcp_servers: vec![entry("playwright", "Playwright", Ask, &[("ember", Allow)], &[], &[])],
            clis: vec![entry("gh", "gh", Allow, &[], &[("claude-code", Ask)], &[("s2", Deny)])],
        }
    }

    fn github() -> ToolAccess {
        catalog().integrations[0].access.clone()
    }

    #[test]
    fn fr_l38_sections_group_rows_by_kind_in_screen_order() {
        let s = sections(&catalog(), &dir(), Filter::All);
        let kinds: Vec<_> = s.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, [ToolKind::Integration, ToolKind::McpServer, ToolKind::Cli]);
        let titles: Vec<_> = s.iter().map(|x| x.title).collect();
        assert_eq!(titles, ["연동", "MCP 서버", "CLI & Skill"]);
        let ids: Vec<_> = s[0].rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["github", "slack"]);
        assert!(s.iter().all(|sec| sec.rows.iter().all(|r| r.kind == sec.kind)));
        let only = sections(&catalog(), &dir(), Filter::Only(ToolKind::Cli));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].rows[0].id, "gh");
        let empty = sections(&ToolsCatalog::default(), &dir(), Filter::All);
        assert_eq!(empty.len(), 3);
        assert!(empty.iter().all(|s| s.rows.is_empty()));
    }

    #[test]
    fn fr_l38_a_row_shows_its_default_and_its_project_agent_and_session_settings() {
        let s = sections(&catalog(), &dir(), Filter::All);
        let gh = &s[0].rows[0];
        assert_eq!(gh.default_line, "기본값 요청 시 확인");
        assert_eq!(gh.project_exceptions, vec![("ember".to_string(), Allow), ("site".to_string(), Deny)]);
        assert_eq!(gh.agent_exceptions, vec![("Codex".to_string(), Ask)], "an agent kind shows by its label");
        assert_eq!(gh.session_exceptions, vec![("ember-리더".to_string(), Deny)], "a session shows by name");
        assert!(gh.github_card);
        assert!(!s[0].rows[1].github_card);
        assert!(!s[2].rows[0].github_card, "the gh CLI is not the integration");
        // What applies to each session: s1 deny (its own), s2 ask (default, codex ask), s3 deny (site).
        let sum = session_summary(&gh.access, &dir().sessions);
        assert_eq!(sum, AccessSummary { allow: 0, ask: 1, deny: 2, exceptions: 2 });
        assert_eq!(sum.line(), "허용 0 · 확인 1 · 차단 2");
    }

    #[test]
    fn fr_l38_cli_rows_say_they_run_on_the_server_and_relay_to_the_node_terminal() {
        // FR-X8: a registered CLI is never installed or logged in per node.
        let s = sections(&catalog(), &dir(), Filter::Only(ToolKind::Cli));
        assert!(s[0].rows[0].relayed);
        assert!(!sections(&catalog(), &dir(), Filter::All)[0].rows[0].relayed);
        assert!(kind_hint(ToolKind::Cli).contains("서버에서 실행"));
        assert!(kind_intro(ToolKind::Cli).contains("중계"));
        assert!(kind_intro(ToolKind::Cli).contains("노드마다 설치하거나 로그인하지 않습니다"));
        assert!(!kind_intro(ToolKind::Cli).contains("PATH"), "the node's PATH no longer finds a server CLI");
        assert!(SERVER_NOTE.contains("중계"));
    }

    #[test]
    fn fr_s18_the_cli_kind_is_titled_cli_and_skill_and_skill_rows_are_not_relayed() {
        assert_eq!(kind_label(ToolKind::Cli), "CLI & Skill");
        let mut c = catalog();
        c.clis.push(ToolEntry { kind_detail: Some("skill".into()), ..entry("pdf", "pdf", Ask, &[], &[], &[]) });
        let s = sections(&c, &dir(), Filter::Only(ToolKind::Cli));
        assert_eq!(s[0].title, "CLI & Skill");
        let ids: Vec<_> = s[0].rows.iter().map(|r| (r.id.as_str(), r.skill, r.relayed)).collect();
        assert_eq!(ids, [("gh", false, true), ("pdf", true, false)], "a skill has access like a CLI but is not run on the server");
        assert_eq!(s[0].rows[1].default_line, "기본값 요청 시 확인");
        assert!(chips_of(&c).contains(&"CLI & Skill 2".to_string()));
    }

    #[test]
    fn fr_s18_pills_subtitle_and_section_line_follow_the_mockup() {
        let mut c = catalog();
        c.clis.push(ToolEntry { kind_detail: Some("skill".into()), version: Some("1.0.0".into()), ..entry("pdf", "pdf", Ask, &[], &[], &[]) });
        let s = sections(&c, &dir(), Filter::Only(ToolKind::Cli));
        assert_eq!(s[0].rows[0].pill_kind, Some("CLI"));
        assert_eq!(s[0].rows[1].pill_kind, Some("Skill"));
        assert_eq!(sections(&c, &dir(), Filter::All)[0].rows[0].pill_kind, None);
        assert!(s[0].hint.starts_with("CLI 1개 · Skill 1개 · ember-server에 한 번 등록하고"));
        assert_eq!(sheet_subtitle(ToolKind::Cli, &c.clis[1]), "CLI & Skill · Skill · 1.0.0");
        assert_eq!(sheet_subtitle(ToolKind::McpServer, &c.mcp_servers[0]), "MCP 서버");
        assert!(shows_rec_skills(ToolKind::Cli, &c.clis[0]) && !shows_rec_skills(ToolKind::Cli, &c.clis[1]));
        assert_eq!(entry_intro(ToolKind::Cli, &c.clis[1]), SKILL_INTRO);
        assert_eq!((ADD_LABEL, FIELD_COMMAND, FIELD_PATH, FIELD_SKILL_DIR), ("CLI 또는 Skill 등록", "명령 이름", "서버의 경로", "스킬 폴더 (SKILL.md)"));
    }

    #[test]
    fn fr_s18_registration_maps_the_sheet_fields_to_the_request() {
        let cli = registration(false, " gh ", "/opt/homebrew/bin/gh", "").unwrap();
        assert_eq!((cli.id.as_str(), cli.command.as_str(), cli.kind_detail), ("gh", "gh", "cli"));
        assert_eq!(cli.server_path.as_deref(), Some("/opt/homebrew/bin/gh"));
        assert_eq!(registration(false, "gh", "", "").unwrap().server_path, None);
        let skill = registration(true, "", "~/.ember/skills/pr-review/", "").unwrap();
        assert_eq!((skill.id.as_str(), skill.name.as_str(), skill.kind_detail), ("pr-review-skill", "pr-review", "skill"));
        assert!(registration(false, "  ", "/x", "").is_none());
        assert!(registration(true, "", "", "").is_none());
    }

    #[test]
    fn fr_s21_1_an_address_of_the_servers_own_page_is_taken() {
        let web = |port, path: &str| Ok(Some(CliWeb { port, path: path.into(), screen: None }));
        assert_eq!(web_address("  "), Ok(None));
        for (text, want) in [
            ("8888", web(8888, "/")),
            (" 8888/lab ", web(8888, "/lab")),
            ("8888/lab?token=a:b", web(8888, "/lab?token=a:b")),
            ("8888/go?to=http://localhost/x", web(8888, "/go?to=http://localhost/x")),
            ("8888?x=1", web(8888, "/?x=1")),
            ("localhost:8888/lab#top", web(8888, "/lab")),
            ("http://127.0.0.1:8501", web(8501, "/")),
            ("HTTP://LocalHost:8888/lab/", web(8888, "/lab/")),
        ] {
            assert_eq!(web_address(text), want, "{text}");
        }
        assert_eq!(web_address_text(&CliWeb { port: 8888, path: "/lab".into(), screen: None }), "8888/lab");
    }

    #[test]
    fn fr_s21_1_any_other_address_is_refused() {
        for text in [
            "0", "65536", "+80", "lab", "/lab", "8888 /lab", "8888/a b", "https://localhost:8888", "http://localhost", "http://8888/lab",
            "http://10.0.0.5:8888", "example.com:80", "localhost.example.com:80", "http://a@localhost:80", "localhost:", "ftp://localhost:21",
        ] {
            assert_eq!(web_address(text), Err(BadWebAddress), "{text}");
        }
        let long = format!("8888/{}", "a".repeat(1024));
        assert_eq!(web_address(&long), Err(BadWebAddress));
    }

    #[test]
    fn fr_s21_1_saving_an_emptied_field_is_told_to_remove_the_screen() {
        let set = CliWeb { port: 8888, path: "/lab".into(), screen: Some("cli-jupyter".into()) };
        assert!(removes_web(Some(&set), " "));
        for text in ["8888/lab", "9000", "https://x"] {
            assert!(!removes_web(Some(&set), text), "{text}");
        }
        assert!(!removes_web(None, ""), "nothing is set, so nothing is removed");
    }

    #[test]
    fn fr_s21_1_a_cli_registers_with_its_page_and_a_skill_without() {
        let cli = registration(false, "jupyter", "", "8888/lab").unwrap();
        assert_eq!(cli.web, Some(CliWeb { port: 8888, path: "/lab".into(), screen: None }));
        assert_eq!(registration(false, "gh", "", " ").unwrap().web, None);
        assert!(registration(false, "jupyter", "", "https://example.com").is_none(), "a refused address sends nothing");
        // Text typed before the switch to Skill is not sent.
        assert_eq!(registration(true, "", "/srv/skills/pdf", "nonsense").unwrap().web, None);
    }

    #[test]
    fn fr_s18b_a_prefilled_registration_keeps_the_recommendations_id() {
        use crate::core::api::RecommendedSkill;
        let gh = ToolEntry { recommended_skills: vec![RecommendedSkill { id: "pr-review".into(), name: "PR 리뷰".into() }], ..entry("gh", "gh", Allow, &[], &[], &[]) };
        let c = catalog();
        let rec = &rec_skills(&c, &gh)[0];
        let prefill = SkillPrefill::of(rec, &gh);
        assert_eq!(prefill, SkillPrefill { id: "pr-review".into(), name: "PR 리뷰".into(), cli: "gh".into() });
        assert_eq!(prefill.line(), "PR 리뷰 · gh 추천 스킬");
        // No folder yet: nothing is sent.
        assert!(skill_registration(&prefill, "  ").is_none());
        let body = skill_registration(&prefill, " /srv/skills/pr-review ").unwrap();
        assert_eq!((body.id.as_str(), body.command.as_str(), body.name.as_str(), body.kind_detail), ("pr-review", "pr-review", "PR 리뷰", "skill"));
        assert_eq!(body.server_path.as_deref(), Some("/srv/skills/pr-review"));
        // Once registered with that id, the CLI's row reads the recommendation as registered.
        let mut after = catalog();
        after.clis.push(ToolEntry { kind_detail: Some("skill".into()), ..entry(&body.id, &body.name, Ask, &[], &[], &[]) });
        assert!(rec_skills(&after, &gh)[0].registered);
        // A recommendation with no name registers under its id.
        let bare = SkillPrefill { id: "pdf".into(), name: String::new(), cli: "gh".into() };
        assert_eq!(skill_registration(&bare, "/srv/skills/pdf").unwrap().name, "pdf");
    }

    #[test]
    fn fr_l38_integration_registration_maps_the_sheet_fields_to_the_request() {
        let r = integration_registration("calendar", " 팀 캘린더 ", "team").unwrap();
        assert_eq!((r.id.as_str(), r.name.as_str(), r.provider.as_str(), r.connection.as_str()), ("calendar-team", "팀 캘린더", "calendar", "team"));
        assert_eq!(integration_registration("slack", "Ops Slack", "ops").unwrap().id, "ops-slack");
        assert!(integration_registration("slack", "", "ops").is_none());
        assert!(integration_registration("slack", "x", " ").is_none());
        assert!(integration_registration("teams", "x", "y").is_none());
    }

    #[test]
    fn fr_l38_mcp_registration_splits_a_command_or_takes_a_url() {
        let s = mcp_registration(false, "Playwright", "npx  @playwright/mcp --headless").unwrap();
        assert_eq!((s.transport, s.command.as_str()), ("stdio", "npx"));
        assert_eq!(s.args, vec!["@playwright/mcp".to_string(), "--headless".to_string()]);
        let h = mcp_registration(true, "Docs", "https://mcp.example.com/mcp").unwrap();
        assert_eq!((h.transport, h.url.as_deref()), ("http", Some("https://mcp.example.com/mcp")));
        assert!(mcp_registration(true, "Docs", "ftp://x").is_none());
        assert!(mcp_registration(false, "", "npx").is_none());
        assert!(mcp_registration(false, "x", "  ").is_none());
    }

    #[test]
    fn fr_l38_integration_metrics_give_the_cards_pill_numbers_and_lines() {
        assert!(has_metrics(Some("/api/tools/integrations/slack/metrics")));
        assert!(!has_metrics(Some("/api/integrations/github")) && !has_metrics(None));
        let cal = IntegrationMetrics {
            provider: "calendar".into(),
            state: "connected".into(),
            account: Some("team@example.com".into()),
            meeting_count: Some(3),
            focus_minutes: Some(150),
            ..Default::default()
        };
        assert_eq!(metrics_pill(&cal).0, "연결됨");
        assert_eq!(metrics_stats(&cal), vec![("오늘 회의", "3".to_string()), ("집중 시간", "2h 30m".to_string())]);
        assert_eq!(metrics_lines(&cal), vec!["team@example.com".to_string()]);
        let slack = IntegrationMetrics { state: "reauth_required".into(), channels: vec!["#ops".into(), "#ci".into()], ..Default::default() };
        assert_eq!(metrics_pill(&slack).0, "다시 연결 필요");
        assert_eq!(metrics_stats(&slack), vec![("채널", "2".to_string())]);
        assert_eq!(metrics_lines(&slack), vec!["#ops · #ci".to_string()]);
        assert_eq!(metrics_pill(&IntegrationMetrics { state: "unavailable".into(), ..Default::default() }).0, "확인 불가");
    }

    #[test]
    fn fr_l38_slack_card_shows_its_seven_day_counts() {
        let slack = IntegrationMetrics {
            provider: "slack".into(),
            state: "unavailable".into(),
            channels: vec!["#ops".into()],
            notifications_delivered: Some(41),
            approvals_completed: Some(0),
            ..Default::default()
        };
        assert_eq!(metrics_stats(&slack), vec![("Slack에서 승인", "0".to_string()), ("보낸 알림", "41".to_string())]);
        assert_eq!(metrics_notes(&slack), vec![SLACK_WINDOW_NOTE.to_string()]);
        assert!(metrics_notes(&IntegrationMetrics::default()).is_empty());
    }

    #[test]
    fn fr_l38_gmail_card_shows_its_weekly_summary() {
        use crate::core::api::{SummaryFailure, WeeklySummary};
        // Monday 2026-12-28 00:00 UTC is 09:00 in Seoul.
        let monday = 1_798_416_000_000;
        let summary = WeeklySummary { weekday: "mon".into(), hour: 9, time_zone: "Asia/Seoul".into(), next_at: Some(monday), ..Default::default() };
        let card = |summary| IntegrationMetrics { provider: "gmail".into(), summary: Some(summary), ..Default::default() };
        let waiting = card(summary.clone());
        assert_eq!(metrics_stats(&waiting), vec![("주간 요약", "월 09:00".to_string())]);
        assert_eq!(metrics_notes(&waiting), vec!["다음 발송 12월 28일 09:00".to_string()]);
        let failed = |code: &str| {
            card(WeeklySummary {
                last_sent_at: Some(monday - 14 * 86_400_000),
                last_failure: Some(SummaryFailure { at: monday - 7 * 86_400_000, code: code.into() }),
                ..summary.clone()
            })
        };
        assert_eq!(
            metrics_notes(&failed("reauth_required")),
            ["다음 발송 12월 28일 09:00", "마지막 발송 12월 14일 09:00", "발송 실패 12월 21일 09:00: 다시 연결해야 합니다"]
        );
        assert_eq!(metrics_notes(&failed("unavailable"))[2], "발송 실패 12월 21일 09:00: Gmail에 연결하지 못했습니다");
        assert!(metrics_stats(&IntegrationMetrics { provider: "gmail".into(), ..Default::default() }).is_empty(), "no schedule, no number");
    }

    fn chips_of(c: &ToolsCatalog) -> Vec<String> {
        filter_chips(c).into_iter().map(|(_, l)| l).collect()
    }

    #[test]
    fn fr_l38_filter_chips_count_each_kind() {
        let chips: Vec<String> = filter_chips(&catalog()).into_iter().map(|(_, l)| l).collect();
        assert_eq!(chips, ["전체", "연동 2", "MCP 서버 1", "CLI & Skill 1"]);
    }

    #[test]
    fn fr_s14_session_effective_mode_and_reason_follow_the_strictest_set_level() {
        let a = github();
        let d = dir();
        // s1: project allow, own deny -> deny from the session.
        let e1 = session_effective(&a, &d.sessions[0]);
        assert_eq!((e1.mode, e1.level), (Deny, AccessLevel::Session));
        assert_eq!(why(e1), "세션 차단");
        // s2: core unset, codex ask, own unset -> ask from the agent (the default takes no part).
        let e2 = session_effective(&a, &d.sessions[1]);
        assert_eq!((e2.mode, e2.level), (Ask, AccessLevel::Agent));
        assert_eq!(why(e2), "에이전트에서 확인");
        // s3: site deny.
        assert_eq!(why(session_effective(&a, &d.sessions[2])), "프로젝트 차단");
        // Nothing set: the default.
        let held = catalog();
        let slack = &held.integrations[1].access;
        assert_eq!(why(session_effective(slack, &d.sessions[0])), "기본값 따름");
        assert_eq!(why(EffectiveMode { mode: Allow, level: AccessLevel::Project }), "프로젝트 허용");
    }

    #[test]
    fn fr_l38_sheet_rows_show_explicit_or_unset_per_level() {
        let a = github();
        let d = dir();
        let core = project_tri(&a, "core", &d);
        assert_eq!(core.explicit, None);
        assert_eq!(core.caption, "설정 안 함 · 기본값 요청 시 확인");
        let ember = project_tri(&a, "ember", &d);
        assert_eq!(ember.explicit, Some(Allow));
        assert_eq!(ember.caption, "세션 1개에 허용");
        assert_eq!(project_tri(&a, "site", &d).caption, "세션 1개에 차단");
        let codex = agent_tri(&a, "codex", &d);
        assert_eq!(codex.explicit, Some(Ask));
        assert_eq!(codex.caption, "이 에이전트의 세션 1개에 최소 확인");
        assert_eq!(agent_tri(&a, "claude-code", &d).caption, "설정 안 함 · 세션 2개");
        assert_eq!(default_tri(&ToolEntry::default(), &a).caption, DEFAULT_HINT);
    }

    #[test]
    fn fr_l38_a_session_cannot_loosen_its_project_or_agent() {
        let a = github();
        let d = dir();
        // s3 is in site (deny): the row is locked and shows deny.
        let t3 = session_tri(&a, &d.sessions[2]);
        assert!(t3.locked);
        assert_eq!(t3.explicit, None);
        assert_eq!(t3.follow, Some(Deny));
        assert_eq!(press(true, &t3, Deny), None);
        assert_eq!(t3.caption, "프로젝트 차단");
        // s2 has an agent ask: allow is not offered, ask and deny are.
        let t2 = session_tri(&a, &d.sessions[1]);
        assert!(!t2.locked);
        assert!(!t2.offers(Allow) && t2.offers(Ask) && t2.offers(Deny));
        assert_eq!(press(true, &t2, Allow), None);
        assert_eq!(
            press(true, &t2, Deny),
            Some(ToolAccessEdit { scope: AccessScope::Session, id: Some("s2".into()), mode: Some(Deny) })
        );
        // s1 holds its own deny: pressing deny again resets it.
        let t1 = session_tri(&a, &d.sessions[0]);
        assert_eq!(t1.explicit, Some(Deny));
        assert_eq!(press(true, &t1, Deny), Some(ToolAccessEdit { scope: AccessScope::Session, id: Some("s1".into()), mode: None }));
        // With no project or agent setting every mode is offered, and it follows the default.
        let held = catalog();
        let slack = &held.integrations[1].access;
        let free = session_tri(slack, &d.sessions[0]);
        assert!(MODES.iter().all(|m| free.offers(*m)));
        assert_eq!(free.follow, Some(Deny));
    }

    #[test]
    fn fr_l38_access_sheet_press_produces_the_scoped_request() {
        let a = github();
        let d = dir();
        assert_eq!(press(true, &default_tri(&ToolEntry::default(), &a), Deny), Some(ToolAccessEdit { scope: AccessScope::Default, id: None, mode: Some(Deny) }));
        assert_eq!(press(true, &default_tri(&ToolEntry::default(), &a), Ask), None);
        assert_eq!(
            press(true, &project_tri(&a, "core", &d), Allow),
            Some(ToolAccessEdit { scope: AccessScope::Project, id: Some("core".into()), mode: Some(Allow) })
        );
        assert_eq!(press(true, &project_tri(&a, "ember", &d), Allow), Some(ToolAccessEdit { scope: AccessScope::Project, id: Some("ember".into()), mode: None }));
        assert_eq!(
            press(true, &agent_tri(&a, "claude-code", &d), Deny),
            Some(ToolAccessEdit { scope: AccessScope::Agent, id: Some("claude-code".into()), mode: Some(Deny) })
        );
        assert_eq!(press(true, &agent_tri(&a, "codex", &d), Ask), Some(ToolAccessEdit { scope: AccessScope::Agent, id: Some("codex".into()), mode: None }));
        // Applied to the held catalog as the server keeps it.
        let mut c = catalog();
        let target = SheetTarget { kind: ToolKind::Integration, id: "github".into() };
        apply_to(&mut c, &target, &press(true, &project_tri(&a, "ember", &d), Allow).unwrap());
        assert!(!c.integrations[0].access.projects.contains_key("ember"));
        apply_to(&mut c, &target, &press(true, &default_tri(&ToolEntry::default(), &a), Deny).unwrap());
        assert_eq!(c.integrations[0].access.default, Deny);
        apply_to(&mut c, &target, &ToolAccessEdit { scope: AccessScope::Session, id: Some("s9".into()), mode: Some(Ask) });
        assert_eq!(c.integrations[0].access.sessions.get("s9"), Some(&Ask));
        apply_to(&mut c, &target, &ToolAccessEdit { scope: AccessScope::Session, id: Some("s9".into()), mode: None });
        assert!(!c.integrations[0].access.sessions.contains_key("s9"));
    }

    #[test]
    fn fr_s14h_the_default_of_private_integrations_is_locked_closed() {
        for provider in ["calendar", "slack", "discord", "gmail"] {
            let mut e = entry("team", "Team", Deny, &[], &[], &[]);
            e.provider = Some(provider.into());
            let row = default_tri(&e, &e.access);
            assert_eq!((row.explicit, row.caption.as_str()), (Some(Deny), DEFAULT_CLOSED_HINT));
            for m in MODES {
                assert_eq!(press(true, &row, m), None, "{provider}");
            }
            // The owner opens it at a level.
            assert!(press(true, &project_tri(&e.access, "ember", &dir()), Allow).is_some());
        }
        let mut github = entry("acme", "Acme", Ask, &[], &[], &[]);
        github.provider = Some("github".into());
        assert!(press(true, &default_tri(&github, &github.access), Allow).is_some());
    }

    #[test]
    fn fr_l38_read_only_view_sends_nothing_for_non_owners() {
        let a = github();
        let d = dir();
        for m in MODES {
            assert_eq!(press(false, &default_tri(&ToolEntry::default(), &a), m), None);
            for p in &d.projects {
                assert_eq!(press(false, &project_tri(&a, p, &d), m), None);
            }
            for g in &d.agents {
                assert_eq!(press(false, &agent_tri(&a, g, &d), m), None);
            }
            for s in &d.sessions {
                assert_eq!(press(false, &session_tri(&a, s), m), None);
            }
        }
        assert!(READ_ONLY_NOTE.contains("소유자"));
    }

    #[test]
    fn fr_l38_project_screen_lists_every_tool_with_the_projects_own_setting() {
        let c = catalog();
        let d = dir();
        let groups = scope_groups(&c, &d, &Scope::Project("ember".into()));
        let kinds: Vec<_> = groups.iter().map(|g| g.0).collect();
        assert_eq!(kinds, ToolKind::ALL);
        let gh = &groups[0].1[0];
        assert_eq!((gh.id.as_str(), gh.tri.scope, gh.tri.explicit), ("github", AccessScope::Project, Some(Allow)));
        // ember's one session (s1) holds its own deny, so none of its sessions is allowed.
        assert_eq!(gh.caption, "허용 설정 · 세션 1개 중 허용 0");
        assert!(gh.effective.is_none(), "the project list shows no per-session result chip");
        let slack = &groups[0].1[1];
        assert_eq!(slack.tri.explicit, None);
        assert_eq!(slack.caption, "설정 안 함 · 기본값 차단 · 세션 1개 중 허용 0");
        // A press sends the project scope.
        assert_eq!(
            press(true, &slack.tri, Allow),
            Some(ToolAccessEdit { scope: AccessScope::Project, id: Some("ember".into()), mode: Some(Allow) })
        );
        // A project with no session leaves the count out.
        let none = scope_groups(&c, &Directory { sessions: Vec::new(), ..dir() }, &Scope::Project("core".into()));
        assert_eq!(none[2].1[0].caption, "설정 안 함 · 기본값 허용");
    }

    #[test]
    fn fr_l38_session_sheet_shows_its_setting_beside_the_effective_mode_and_reason() {
        let c = catalog();
        let d = dir();
        let groups = scope_groups(&c, &d, &Scope::Session(d.sessions[1].clone()));
        let gh = &groups[0].1[0];
        assert_eq!(gh.tri.scope, AccessScope::Session);
        assert_eq!(gh.caption, "프로젝트 미설정 · Codex 확인");
        let e = gh.effective.expect("the session list shows the effective chip");
        assert_eq!((e.mode, why(e).as_str()), (Ask, "에이전트에서 확인"));
        let cli = &groups[2].1[0];
        assert_eq!(cli.tri.explicit, Some(Deny));
        assert_eq!(why(cli.effective.unwrap()), "세션 차단");
        // The right panel's counts and line.
        let counts = session_counts(&c, &d.sessions[1]);
        assert_eq!(counts, AccessSummary { allow: 0, ask: 2, deny: 2, exceptions: 1 });
        assert_eq!(session_card_line(&counts), "이 세션에서 정한 도구 1개");
        assert_eq!(session_card_line(&session_counts(&c, &d.sessions[2])), SESSION_FOLLOWS);
    }

    #[test]
    fn fr_l38_directory_keeps_ids_the_client_does_not_know() {
        let d = Directory { projects: vec!["ember".into()], ..Default::default() }.with_access(&ToolAccess {
            projects: map(&[("zeta", Deny)]),
            agents: map(&[("gemini", Ask)]),
            sessions: map(&[("s7", Allow)]),
            ..Default::default()
        });
        assert_eq!(d.projects, ["ember", "zeta"]);
        assert_eq!(d.agents, ["gemini"]);
        assert_eq!(d.sessions.len(), 1);
        assert_eq!(d.sessions[0].id, "s7");
        let all = dir();
        let shown = sessions_shown(&all, Some("core"));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, "s2");
        assert_eq!(sessions_shown(&dir(), None).len(), 3);
        // Agent kinds come from the sessions, in the order they first appear.
        assert_eq!(agents_of(&dir().sessions), ["claude-code", "codex"]);
    }

    #[test]
    fn fr_l38_capture_hooks_parse() {
        assert_eq!(parse_filter(Some("mcp")), Filter::Only(ToolKind::McpServer));
        assert_eq!(parse_filter(None), Filter::All);
        assert_eq!(parse_sheet(Some("int:github")), Some(SheetTarget { kind: ToolKind::Integration, id: "github".into() }));
        assert_eq!(parse_sheet(Some("cli:gh")), Some(SheetTarget { kind: ToolKind::Cli, id: "gh".into() }));
        assert_eq!(parse_sheet(Some("mcp:")), None);
        assert_eq!(parse_sheet(Some("x:y")), None);
        assert_eq!(parse_sheet(None), None);
    }

    #[test]
    fn fr_l38_state_pills_follow_the_mockup() {
        assert_eq!(state_pill(ToolKind::Integration, Some("warn")), Some(("재인증 필요", StateTone::Orange)));
        assert_eq!(state_pill(ToolKind::McpServer, Some("off")), Some(("꺼짐", StateTone::Grey)));
        assert_eq!(state_pill(ToolKind::Cli, Some("on")), Some(("사용 가능", StateTone::Green)));
        assert_eq!(state_pill(ToolKind::Cli, None), None);
        assert_eq!(state_pill(ToolKind::Cli, Some("later")), None);
    }

    #[test]
    fn fr_l38_tiles_take_the_mockups_glyph_per_tool() {
        let e = |id: &str| entry(id, id, Allow, &[], &[], &[]);
        assert_eq!(glyph(ToolKind::Integration, &e("github")), Glyph::Git);
        assert_eq!(glyph(ToolKind::Integration, &e("calendar")), Glyph::Calendar);
        assert_eq!(glyph(ToolKind::Integration, &e("slack")), Glyph::Hash);
        assert_eq!(glyph(ToolKind::Integration, &e("discord")), Glyph::Chats);
        assert_eq!(glyph(ToolKind::Integration, &e("mail")), Glyph::Mail);
        assert_eq!(glyph(ToolKind::Integration, &e("linear")), Glyph::Linear);
        assert_eq!(glyph(ToolKind::Integration, &e("jira")), Glyph::Globe, "an integration the client does not know");
        assert_eq!(glyph(ToolKind::McpServer, &e("github-mcp")), Glyph::ServerStack, "the kind decides, not the id");
        assert_eq!(glyph(ToolKind::Cli, &e("gh")), Glyph::Cmd);
        // FR-S18: a skill in the CLI & Skill kind takes the spark (mockup `I("spark")`).
        let skill = ToolEntry { kind_detail: Some("skill".into()), ..e("pdf") };
        assert_eq!(glyph(ToolKind::Cli, &skill), Glyph::Spark);
        assert_eq!(row(ToolKind::Cli, &skill, &dir()).glyph, Glyph::Spark);
    }

    #[test]
    fn fr_l38_card_lines_come_from_the_servers_detail() {
        assert_eq!(detail_lines(Some("DarkPyonix · 1분 전 동기화")), ["DarkPyonix", "1분 전 동기화"]);
        assert_eq!(detail_lines(Some("연결 안 됨")), ["연결 안 됨"]);
        assert_eq!(detail_lines(Some("a · b · c")), ["a", "b · c"]);
        assert!(detail_lines(Some("  ")).is_empty());
        assert!(detail_lines(None).is_empty());
        // The sheet's subtitle (mockup `tlDraw`): a CLI's version and that it runs on the server,
        // the kind and the detail for another kind.
        let gh = ToolEntry { version: Some("2.62.0".into()), detail: Some("/opt/homebrew/bin/gh".into()), ..entry("gh", "gh", Allow, &[], &[], &[]) };
        assert_eq!(sheet_subtitle(ToolKind::Cli, &gh), "CLI & Skill · 2.62.0 · 서버에서 실행");
        assert_eq!(sheet_subtitle(ToolKind::Cli, &ToolEntry { version: None, ..gh.clone() }), "CLI & Skill · 서버에서 실행");
        let pw = ToolEntry { detail: Some("stdio · npx @playwright/mcp".into()), ..entry("playwright", "Playwright", Ask, &[], &[], &[]) };
        assert_eq!(sheet_subtitle(ToolKind::McpServer, &pw), "MCP 서버 · stdio · npx @playwright/mcp");
        let github = ToolEntry { detail: Some("DarkPyonix · 1분 전 동기화".into()), ..entry("github", "GitHub", Ask, &[], &[], &[]) };
        assert_eq!(sheet_subtitle(ToolKind::Integration, &github), "연동 · DarkPyonix · 1분 전 동기화");
    }

    #[test]
    fn fr_s18a_a_clis_recommended_skills_are_checked_against_the_registered_skills() {
        use crate::core::api::RecommendedSkill;
        let rec = |id: &str, name: &str| RecommendedSkill { id: id.into(), name: name.into() };
        let gh = ToolEntry {
            recommended_skills: vec![rec("gh-pr", "gh-pr"), rec("pr-review", "PR 리뷰"), rec("pdf", "")],
            ..entry("gh", "gh", Allow, &[], &[], &[])
        };
        let mut c = catalog();
        c.clis.push(ToolEntry { kind_detail: Some("skill".into()), ..entry("gh-pr", "gh-pr", Ask, &[], &[], &[]) });
        // Registered from the sheet: the id carries `-skill` (`registration`).
        c.clis.push(ToolEntry { kind_detail: Some("skill".into()), ..entry("pdf-skill", "pdf", Ask, &[], &[], &[]) });
        let got = rec_skills(&c, &gh);
        assert_eq!(
            got,
            vec![
                RecSkill { id: "gh-pr".into(), name: "gh-pr".into(), registered: true },
                RecSkill { id: "pr-review".into(), name: "PR 리뷰".into(), registered: false },
                RecSkill { id: "pdf".into(), name: "pdf".into(), registered: true },
            ]
        );
        // A CLI is not a skill: one named like a recommendation does not count.
        let mut only_cli = catalog();
        only_cli.clis.push(entry("pr-review", "pr-review", Ask, &[], &[], &[]));
        assert!(!rec_skills(&only_cli, &gh)[1].registered);
        assert!(rec_skills(&c, &entry("uv", "uv", Allow, &[], &[], &[])).is_empty(), "none sent, none shown");
        // The demo's gh carries the mockup's recommendations.
        let demo = crate::app::demo::tools_catalog();
        let demo_gh = demo.clis.iter().find(|t| t.id == "gh").unwrap();
        assert!(rec_skills(&demo, demo_gh).iter().any(|r| r.registered) && rec_skills(&demo, demo_gh).iter().any(|r| !r.registered));
    }

    #[test]
    fn fr_s14c_a_registered_integration_whose_connection_is_gone_shows_off_and_is_not_counted() {
        // The server states each registered integration from its connection (FR-S14c).
        let mut c = catalog();
        c.integrations.push(ToolEntry { state: Some("on".into()), ..entry("work-calendar", "Work calendar", Ask, &[], &[], &[]) });
        c.integrations.push(ToolEntry { state: Some("off".into()), ..entry("team-slack", "Team Slack", Ask, &[], &[], &[]) });
        let s = sections(&c, &dir(), Filter::All);
        let card = |id: &str| s[0].rows.iter().find(|r| r.id == id).unwrap().pill;
        assert_eq!(card("team-slack"), Some(("연결 안 됨", StateTone::Grey)));
        assert_eq!(card("work-calendar"), Some(("연결됨", StateTone::Green)));
        assert_eq!(section_line(&s[0]), "1개 연결 · 외부 신호가 팀원의 일이 됩니다");
        let n = server_numbers(&c);
        assert_eq!((n[0].0.as_str(), n[0].1.as_deref()), ("1", Some(c.integrations.len().to_string().as_str())));
        // The built-in GitHub entry carries the state of its cached status: connected, it counts.
        assert!(is_github(ToolKind::Integration, &c.integrations[0]));
        c.integrations[0].state = Some("on".into());
        let s = sections(&c, &dir(), Filter::All);
        assert_eq!(section_line(&s[0]), "2개 연결 · 외부 신호가 팀원의 일이 됩니다");
        assert_eq!(server_numbers(&c)[0].0, "2");
        c.integrations[0].state = Some("warn".into());
        let s = sections(&c, &dir(), Filter::All);
        assert_eq!(section_line(&s[0]), "1개 연결 · 1개 주의 · 외부 신호가 팀원의 일이 됩니다");
    }

    #[test]
    fn fr_l38_section_line_counts_connected_and_warned_integrations() {
        let c = crate::app::demo::tools_catalog();
        let s = sections(&c, &dir(), Filter::All);
        assert_eq!(section_line(&s[0]), "3개 연결 · 1개 주의 · 외부 신호가 팀원의 일이 됩니다");
        assert_eq!(section_line(&s[1]), kind_hint(ToolKind::McpServer));
        // FR-S18: the CLI & Skill section counts its CLIs and skills (mockup `tlCliSection`).
        assert!(section_line(&s[2]).starts_with("CLI 5개 · Skill 2개 · ember-server에 한 번 등록하고"), "{}", section_line(&s[2]));
        // Nothing to warn about: the warn part is left out.
        let none = sections(&catalog(), &dir(), Filter::All);
        assert_eq!(section_line(&none[0]), "0개 연결 · 외부 신호가 팀원의 일이 됩니다");
        let n = server_numbers(&c);
        assert_eq!((n[0].0.as_str(), n[0].1.as_deref(), n[0].2), ("3", Some("6"), "연동 연결"));
        assert_eq!((n[1].0.as_str(), n[1].1.as_deref()), ("2", Some("4")));
        assert_eq!((n[2].0.as_str(), n[2].1.as_deref(), n[2].2), ("7", None, "CLI & Skill"));
    }

    #[test]
    fn fr_l38_access_chips_count_each_mode_and_the_individual_settings() {
        let chips = access_chips(&AccessSummary { allow: 16, ask: 4, deny: 0, exceptions: 3 });
        let labels: Vec<&str> = chips.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["허용 16", "확인 4", "차단 0", "개별 3"]);
        assert_eq!(chips.iter().map(|c| c.mode).collect::<Vec<_>>(), [Some(Allow), Some(Ask), Some(Deny), None]);
        assert_eq!(chips.iter().map(|c| c.zero).collect::<Vec<_>>(), [false, false, true, false], "a zero count is faint");
        // No agent or session setting: no 개별 chip.
        assert_eq!(access_chips(&AccessSummary { allow: 1, ask: 0, deny: 0, exceptions: 0 }).len(), 3);
    }

    #[test]
    fn fr_l38_sheet_meta_tiles_sum_each_level() {
        let t = meta_tiles(&github(), &dir());
        assert_eq!(t[0], MetaTile { head: "프로젝트 3".into(), line: "허용 1 · 확인 0 · 차단 1 · 설정 안 함 1".into() });
        assert_eq!(t[1], MetaTile { head: "에이전트 2".into(), line: "허용 0 · 확인 1 · 차단 0 · 설정 안 함 1".into() });
        assert_eq!(t[2], MetaTile { head: "세션 3 (실제 적용)".into(), line: "허용 0 · 확인 1 · 차단 2".into() });
    }

    #[test]
    fn fr_l38_github_metrics_and_ci_strip_come_from_the_fr_l35_card() {
        use crate::app::ui::github_card::{sample_github_state, GithubSampleKind};
        let ok = GithubCard::from_state(Some(&sample_github_state(GithubSampleKind::Ok)));
        let m = github_metrics(&ok);
        assert_eq!(m, vec![("열린 PR", "5".to_string()), ("리뷰 요청", "1".to_string()), ("CI 통과율", "86%".to_string())]);
        let (runs, line) = ci_strip(&ok).expect("the sample has runs");
        assert_eq!(runs.len(), 4);
        assert_eq!(line, "최근 CI 4회 · demo/ember");
        // Not connected: no strip, and the numbers are words.
        let off = GithubCard::from_state(Some(&sample_github_state(GithubSampleKind::Off)));
        assert!(ci_strip(&off).is_none());
        assert!(github_metrics(&off).iter().all(|(_, v)| !metric_is_number(v)));
        assert!(ci_strip(&GithubCard::from_state(None)).is_none());
        for n in ["6", "88%", "100+", "3.5"] {
            assert!(metric_is_number(n), "{n}");
        }
        for w in ["알 수 없음", "", "%"] {
            assert!(!metric_is_number(w), "{w}");
        }
    }

    #[test]
    fn fr_l38_demo_catalog_follows_the_mockup_data() {
        let c = crate::app::demo::tools_catalog();
        assert_eq!(c.integrations.len(), 6);
        assert_eq!(c.mcp_servers.len(), 4);
        assert_eq!(c.clis.len(), 7);
        let gh = &c.integrations[0];
        assert_eq!(gh.id, "github");
        assert!(gh.status_path.is_some());
        assert_eq!(gh.access.default, Ask);
        assert_eq!(c.clis.iter().find(|t| t.id == "uv").unwrap().access.default, Allow);
        // FR-S14h: the four private services are 차단 by default and locked there, as on a server.
        let locked: Vec<&str> = c.integrations.iter().filter(|t| default_tri(t, &t.access).locked).map(|t| t.id.as_str()).collect();
        assert_eq!(locked, ["calendar", "slack", "discord", "mail"]);
        assert!(c.integrations.iter().filter(|t| default_tri(t, &t.access).locked).all(|t| t.access.default == Deny));
        // Agents are keyed by agent kind and sessions by the demo's session ids.
        for t in ToolKind::ALL.iter().flat_map(|k| c.of(*k)) {
            assert!(t.access.agents.keys().all(|k| k == "claude-code" || k == "codex"), "{}", t.id);
            assert!(t.access.sessions.keys().all(|k| k.starts_with("demo-s")), "{}", t.id);
        }
        assert!(ToolKind::ALL.iter().flat_map(|k| c.of(*k)).any(|t| !t.access.sessions.is_empty()));
    }

    #[test]
    fn nfr_l4_tools_text_has_no_em_dash_and_no_plain_da_endings() {
        let mut all: Vec<&str> = vec![
            TITLE, SUBTITLE, RULE_NOTE, SHEET_RULE, SERVER_NOTE, RELAY_NOTE, SKILL_INTRO, ADD_LABEL, ADD_CLI_INTRO, ADD_SKILL_INTRO, REC_SKILLS_HEAD, REC_SKILLS_NOTE, REC_REGISTER, PREFILL_INTRO, REGISTER_FAILED, FIELD_WEB, WEB_HEAD, WEB_NOTE, WEB_BAD, WEB_NONE, WEB_IDLE, WEB_CHECK, WEB_REMOVES, WEB_SAVE, WEB_SAVE_FAILED, ACCESS, DEFAULT_ROW, DEFAULT_HINT, PROJECTS_HEAD,
            AGENTS_HEAD, AGENTS_HINT, SESSIONS_HEAD, SESSIONS_HINT, READ_ONLY_NOTE, EMPTY_SECTION, NO_SESSIONS, LOADING,
            LOAD_FAILED, SAVE_FAILED, SCOPE_TITLE, PROJECT_SCOPE_HINT, PROJECT_SCOPE_INTRO, SESSION_SCOPE_INTRO,
            SESSION_FOLLOWS, OPEN_IN_TOOLS, SESSION_OPEN, SESSION_TOOLS_BUTTON, ADD_TOOL, RULES, RUNS_ON_SERVER, REC_REGISTERED, REC_NOT_REGISTERED, REC_NONE,
            SERVER_SUB,
        ];
        for k in ToolKind::ALL {
            all.extend([kind_label(k), kind_hint(k), kind_intro(k)]);
        }
        for s in all {
            assert!(!s.contains('\u{2014}'), "{s}");
            for sentence in s.split(['.', '·']) {
                let t = sentence.trim();
                assert!(!t.ends_with('다') || t.ends_with("니다"), "{s}");
            }
        }
    }
}
