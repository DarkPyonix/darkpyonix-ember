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
    access_cap, effective_mode, AccessLevel, AccessScope, EffectiveMode, ToolAccess, ToolAccessEdit, ToolEntry, ToolKind,
    ToolMode, ToolsCatalog,
};

pub const TITLE: &str = "도구";
pub const SUBTITLE: &str = "ember-server에 등록한 연동, MCP 서버, CLI · 프로젝트, 에이전트, 세션마다 쓸 수 있는지 정합니다";
pub const RULE_NOTE: &str = "세션에는 프로젝트, 에이전트, 세션 설정 가운데 가장 엄격한 값이 적용됩니다. 하나라도 차단이면 쓸 수 없고, 확인은 허용보다 앞섭니다. 요청 시 확인은 쓸 때마다 승인 대기로 묻습니다.";
pub const SHEET_RULE: &str = "세션에는 세 단계 가운데 가장 엄격한 값이 적용됩니다. 하나라도 차단이면 차단, 확인은 허용보다 앞섭니다. 설정하지 않은 단계는 빠집니다.";
/// The server card's note (mockup `.tl-srv-note`, FR-X8).
pub const SERVER_NOTE: &str = "서버에 등록한 CLI는 서버에서 실행됩니다. 노드 터미널에서 그 이름을 부르면 서버의 설치와 로그인으로 실행하고, 입력과 출력을 노드 터미널로 중계합니다.";
/// A CLI row's mark (mockup `.tl-relay`, FR-X8).
pub const RELAY_NOTE: &str = "서버에서 실행 · 노드 터미널로 중계";
pub const ACCESS: &str = "접근 권한";
pub const DEFAULT_ROW: &str = "기본값";
pub const DEFAULT_HINT: &str = "프로젝트, 에이전트, 세션 어디에도 설정이 없을 때 적용";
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
pub const PROJECT_SCOPE_HINT: &str = "이 프로젝트의 세션이 쓰는 연동, MCP 서버, 서버 CLI. 에이전트와 세션 설정 가운데 가장 엄격한 값이 함께 적용됩니다";
pub const PROJECT_SCOPE_INTRO: &str = "누르면 바로 적용됩니다. 같은 값을 다시 누르면 설정을 지우고 기본값을 따릅니다. 에이전트와 세션별 설정은 도구 화면에서 봅니다.";
pub const SESSION_SCOPE_INTRO: &str = "이 대화에만 적용합니다. 실제 적용 값은 프로젝트, 에이전트, 이 세션 설정 가운데 가장 엄격한 값입니다. 프로젝트나 에이전트가 차단하거나 확인으로 정한 도구는 여기서 더 느슨하게 풀 수 없습니다. 같은 값을 다시 누르면 설정을 지웁니다.";
pub const SESSION_FOLLOWS: &str = "이 세션은 프로젝트와 에이전트 설정을 따릅니다";
pub const SESSION_OPEN: &str = "설정";
/// The conversation top bar's shield button (mockup `data-act="tasheet"`).
pub const SESSION_TOOLS_BUTTON: &str = "이 세션의 도구 접근";
pub const OPEN_IN_TOOLS: &str = "도구 화면에서 보기";
/// The header's primary action and the section heads' add actions (mockup `data-tladd`,
/// `data-intadd`). The client has no call that registers an integration or an MCP server, so they
/// are drawn and not pressable (CLI registration comes with the CLI & Skill step, #1242).
pub const ADD_TOOL: &str = "도구 추가";
pub const ADD_INTEGRATION: &str = "연동 추가";
pub const ADD_MCP: &str = "MCP 서버 추가";
/// The integration card's 규칙 (mockup `data-intmanage`): GitHub's rule is the routine's CI
/// trigger, so it opens 루틴.
pub const RULES: &str = "규칙";
/// The server card's line under its name (mockup `.tl-srv-l`).
pub const SERVER_SUB: &str = "모든 에이전트 CLI가 여기서 실행됩니다";

/// The section title of a kind (mockup `TL_KIND`).
pub fn kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Integration => "연동",
        ToolKind::McpServer => "MCP 서버",
        ToolKind::Cli => "서버 CLI",
    }
}

/// The line under a section title (mockup `tlSecHead`).
pub fn kind_hint(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Integration => "외부 신호가 팀원의 일이 됩니다",
        ToolKind::McpServer => "ember-server가 띄우고 허용된 세션의 에이전트 CLI에 붙입니다",
        ToolKind::Cli => "ember-server에 설치하고 로그인한 명령 · 노드 터미널에서 부르면 서버에서 실행합니다",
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
/// MCP server, `I("cmd")` for a CLI).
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
}

pub fn glyph(kind: ToolKind, id: &str) -> Glyph {
    match kind {
        ToolKind::McpServer => Glyph::ServerStack,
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

/// The access sheet's line under the tool's name (mockup `tlDraw`: `CLI & Skill · 2.62.0 · 서버에서
/// 실행`): the kind, then the server's detail line.
pub fn sheet_subtitle(kind: ToolKind, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => format!("{} · {d}", kind_label(kind)),
        None => kind_label(kind).to_string(),
    }
}

/// A section head's line (mockup `tlSecHead`): the integrations count what is connected and what
/// needs attention before the kind's line (`3개 연결 · 1개 주의 · 외부 신호가 ...`).
pub fn section_line(kind: ToolKind, rows: &[ToolRow]) -> String {
    if kind != ToolKind::Integration {
        return kind_hint(kind).to_string();
    }
    let count = |s: &str| rows.iter().filter(|r| r.state.as_deref() == Some(s)).count();
    let warn = count("warn");
    let warn = if warn > 0 { format!("{warn}개 주의 · ") } else { String::new() };
    format!("{}개 연결 · {warn}{}", count("on"), kind_hint(kind))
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
}

/// Whether a row is the GitHub integration (its id, or the status path the server gives it).
pub fn is_github(kind: ToolKind, e: &ToolEntry) -> bool {
    kind == ToolKind::Integration && (e.id.eq_ignore_ascii_case("github") || e.status_path.is_some())
}

pub fn tool_name(e: &ToolEntry) -> String {
    if e.name.is_empty() { e.id.clone() } else { e.name.clone() }
}

pub fn row(kind: ToolKind, e: &ToolEntry, dir: &Directory) -> ToolRow {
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
        relayed: kind == ToolKind::Cli,
    }
}

/// One section of the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSection {
    pub kind: ToolKind,
    pub title: &'static str,
    pub hint: &'static str,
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

/// The sections in the screen's order (연동, MCP 서버, 서버 CLI), each with the server's rows in
/// the server's order. Every section is shown under 전체, even an empty one, so the kinds stay
/// where the reader expects them.
pub fn sections(c: &ToolsCatalog, dir: &Directory, filter: Filter) -> Vec<ToolSection> {
    ToolKind::ALL
        .into_iter()
        .filter(|k| filter.shows(*k))
        .map(|kind| ToolSection {
            kind,
            title: kind_label(kind),
            hint: kind_hint(kind),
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

pub fn default_tri(a: &ToolAccess) -> Tri {
    Tri {
        scope: AccessScope::Default,
        id: None,
        explicit: Some(a.default),
        follow: Some(a.default),
        cap: None,
        locked: false,
        caption: DEFAULT_HINT.to_string(),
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
    ScopeRow { kind, id: e.id.clone(), name: tool_name(e), caption, tri, effective }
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
    parse_filter(std::env::var("EMBER_CR_TOOLS_FILTER").ok().as_deref())
}

pub fn sheet_from_env() -> Option<SheetTarget> {
    parse_sheet(std::env::var("EMBER_CR_TOOLS_SHEET").ok().as_deref())
}

/// `EMBER_CR_TOOLS_READONLY=1` shows the view another member sees.
pub fn read_only_from_env() -> bool {
    std::env::var("EMBER_CR_TOOLS_READONLY").as_deref() == Ok("1")
}

/// `EMBER_CR_SESSION_TOOLS=1` opens the conversation's 도구 접근 sheet (mockup
/// `conversation.html#s1/tools`).
pub fn session_sheet_from_env() -> bool {
    std::env::var("EMBER_CR_SESSION_TOOLS").as_deref() == Ok("1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use ToolMode::{Allow, Ask, Deny};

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
                entry("slack", "Slack", Deny, &[], &[], &[]),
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
        assert_eq!(titles, ["연동", "MCP 서버", "서버 CLI"]);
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
    fn fr_l38_filter_chips_count_each_kind() {
        let chips: Vec<String> = filter_chips(&catalog()).into_iter().map(|(_, l)| l).collect();
        assert_eq!(chips, ["전체", "연동 2", "MCP 서버 1", "서버 CLI 1"]);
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
        assert_eq!(default_tri(&a).caption, DEFAULT_HINT);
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
        assert_eq!(press(true, &default_tri(&a), Deny), Some(ToolAccessEdit { scope: AccessScope::Default, id: None, mode: Some(Deny) }));
        assert_eq!(press(true, &default_tri(&a), Ask), None);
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
        apply_to(&mut c, &target, &press(true, &default_tri(&a), Deny).unwrap());
        assert_eq!(c.integrations[0].access.default, Deny);
        apply_to(&mut c, &target, &ToolAccessEdit { scope: AccessScope::Session, id: Some("s9".into()), mode: Some(Ask) });
        assert_eq!(c.integrations[0].access.sessions.get("s9"), Some(&Ask));
        apply_to(&mut c, &target, &ToolAccessEdit { scope: AccessScope::Session, id: Some("s9".into()), mode: None });
        assert!(!c.integrations[0].access.sessions.contains_key("s9"));
    }

    #[test]
    fn fr_l38_read_only_view_sends_nothing_for_non_owners() {
        let a = github();
        let d = dir();
        for m in MODES {
            assert_eq!(press(false, &default_tri(&a), m), None);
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
        assert_eq!(glyph(ToolKind::Integration, "github"), Glyph::Git);
        assert_eq!(glyph(ToolKind::Integration, "calendar"), Glyph::Calendar);
        assert_eq!(glyph(ToolKind::Integration, "slack"), Glyph::Hash);
        assert_eq!(glyph(ToolKind::Integration, "discord"), Glyph::Chats);
        assert_eq!(glyph(ToolKind::Integration, "mail"), Glyph::Mail);
        assert_eq!(glyph(ToolKind::Integration, "linear"), Glyph::Linear);
        assert_eq!(glyph(ToolKind::Integration, "jira"), Glyph::Globe, "an integration the client does not know");
        assert_eq!(glyph(ToolKind::McpServer, "github-mcp"), Glyph::ServerStack, "the kind decides, not the id");
        assert_eq!(glyph(ToolKind::Cli, "gh"), Glyph::Cmd);
    }

    #[test]
    fn fr_l38_card_lines_come_from_the_servers_detail() {
        assert_eq!(detail_lines(Some("DarkPyonix · 1분 전 동기화")), ["DarkPyonix", "1분 전 동기화"]);
        assert_eq!(detail_lines(Some("연결 안 됨")), ["연결 안 됨"]);
        assert_eq!(detail_lines(Some("a · b · c")), ["a", "b · c"]);
        assert!(detail_lines(Some("  ")).is_empty());
        assert!(detail_lines(None).is_empty());
        assert_eq!(sheet_subtitle(ToolKind::Cli, Some("2.62.0 · /opt/homebrew/bin/gh")), "서버 CLI · 2.62.0 · /opt/homebrew/bin/gh");
        assert_eq!(sheet_subtitle(ToolKind::McpServer, None), "MCP 서버");
    }

    #[test]
    fn fr_l38_section_line_counts_connected_and_warned_integrations() {
        let c = crate::app::demo::tools_catalog();
        let s = sections(&c, &dir(), Filter::All);
        assert_eq!(section_line(ToolKind::Integration, &s[0].rows), "3개 연결 · 1개 주의 · 외부 신호가 팀원의 일이 됩니다");
        assert_eq!(section_line(ToolKind::McpServer, &s[1].rows), kind_hint(ToolKind::McpServer));
        // Nothing to warn about: the warn part is left out.
        let none = sections(&catalog(), &dir(), Filter::All);
        assert_eq!(section_line(ToolKind::Integration, &none[0].rows), "0개 연결 · 외부 신호가 팀원의 일이 됩니다");
        let n = server_numbers(&c);
        assert_eq!((n[0].0.as_str(), n[0].1.as_deref(), n[0].2), ("3", Some("6"), "연동 연결"));
        assert_eq!((n[1].0.as_str(), n[1].1.as_deref()), ("2", Some("4")));
        assert_eq!((n[2].0.as_str(), n[2].1.as_deref(), n[2].2), ("5", None, "서버 CLI"));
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
        assert_eq!(c.clis.len(), 5);
        let gh = &c.integrations[0];
        assert_eq!(gh.id, "github");
        assert!(gh.status_path.is_some());
        assert_eq!(gh.access.default, Ask);
        assert_eq!(c.clis.iter().find(|t| t.id == "uv").unwrap().access.default, Allow);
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
            TITLE, SUBTITLE, RULE_NOTE, SHEET_RULE, SERVER_NOTE, RELAY_NOTE, ACCESS, DEFAULT_ROW, DEFAULT_HINT, PROJECTS_HEAD,
            AGENTS_HEAD, AGENTS_HINT, SESSIONS_HEAD, SESSIONS_HINT, READ_ONLY_NOTE, EMPTY_SECTION, NO_SESSIONS, LOADING,
            LOAD_FAILED, SAVE_FAILED, SCOPE_TITLE, PROJECT_SCOPE_HINT, PROJECT_SCOPE_INTRO, SESSION_SCOPE_INTRO,
            SESSION_FOLLOWS, OPEN_IN_TOOLS, SESSION_OPEN, SESSION_TOOLS_BUTTON, ADD_TOOL, ADD_INTEGRATION, ADD_MCP, RULES,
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
