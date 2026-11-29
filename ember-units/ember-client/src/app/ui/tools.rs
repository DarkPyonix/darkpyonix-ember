//! The Tools screen (FR-L38, #1181, INTENT D58, mockup `tools.html`, `tools.js`): the server's
//! Tools section (`FR-S14`, `GET /api/tools`) by kind, each tool with its access per project and
//! per agent, and the access sheet that edits one scoped mode (`PUT /api/tools/{kind}/{id}/access`,
//! owner only). The GitHub card of `FR-L35` sits on the GitHub row (`ui::github_card`).
//!
//! The decisions (sections, labels, the effective mode of a project or an agent, the summary
//! counts, what a press in the sheet sends, the read-only view) are plain functions here, tested
//! without a renderer. `ui::cr::tools` draws them.

pub use crate::core::api::{AccessScope, ToolAccess, ToolAccessEdit, ToolEntry, ToolKind, ToolMode, ToolsCatalog};

pub const TITLE: &str = "도구";
pub const SUBTITLE: &str = "ember-server에 등록한 연동, MCP 서버, CLI · 프로젝트와 팀원마다 쓸 수 있는지 정합니다";
pub const RULE_NOTE: &str =
    "팀원 설정이 프로젝트 설정보다 앞섭니다. 프로젝트가 차단이면 그 프로젝트의 팀원은 쓸 수 없습니다. 요청 시 확인은 쓸 때마다 승인 대기로 묻습니다.";
pub const ACCESS: &str = "접근 권한";
pub const DEFAULT_ROW: &str = "기본값";
pub const DEFAULT_HINT: &str = "따로 정하지 않은 프로젝트에 적용";
pub const PROJECTS_HEAD: &str = "프로젝트";
pub const AGENTS_HEAD: &str = "팀원 (에이전트)";
pub const AGENTS_HINT: &str = "팀원 설정이 프로젝트 설정보다 앞섭니다. 비워 두면 프로젝트를 따릅니다.";
pub const READ_ONLY_NOTE: &str = "소유자만 접근 권한을 바꿀 수 있습니다. 지금은 보기만 합니다.";
pub const EMPTY_SECTION: &str = "등록된 도구가 없습니다";
pub const NO_MEMBERS: &str = "이 프로젝트에는 팀원이 없습니다";
pub const LOADING: &str = "도구를 불러오는 중입니다";
pub const LOAD_FAILED: &str = "도구 목록을 불러오지 못했습니다";
pub const SAVE_FAILED: &str = "접근 권한을 바꾸지 못했습니다";
pub const SAMPLE_MARK: &str = "(예시)";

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
        ToolKind::McpServer => "ember-server가 띄우고 팀원의 에이전트 CLI에 붙입니다",
        ToolKind::Cli => "ember-server에 설치하고 등록한 명령 · 노드는 터미널 환경에서 찾습니다",
    }
}

/// The sheet's first line for a kind (mockup `tlAccessBody`).
pub fn kind_intro(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Integration => "ember-server가 이 연동의 토큰을 갖고 있고, 허용된 프로젝트와 팀원만 씁니다.",
        ToolKind::McpServer => "ember-server가 이 MCP 서버를 띄우고, 허용된 팀원의 에이전트 CLI에만 붙입니다.",
        ToolKind::Cli => "ember-server에 등록한 명령입니다. 노드에서 작업할 때는 노드의 터미널 환경에서 찾습니다(환경 변수 먼저, 그다음 PATH).",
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

// ---------------------------------------------------------------------------------------------
// Access rules
// ---------------------------------------------------------------------------------------------

/// A project's mode: its own entry, else the tool's default.
pub fn project_mode(a: &ToolAccess, project: &str) -> ToolMode {
    a.projects.get(project).copied().unwrap_or(a.default)
}

/// An agent's mode as it applies (mockup `tlMember`): a project set to 차단 blocks every member
/// in it; otherwise the member's own entry comes before its project's.
pub fn agent_mode(a: &ToolAccess, project: &str, agent: &str) -> ToolMode {
    let p = project_mode(a, project);
    if p == ToolMode::Deny {
        return ToolMode::Deny;
    }
    a.agents.get(agent).copied().unwrap_or(p)
}

/// Counts per mode, and the number of agent exceptions (mockup `tlSum`).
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

/// The row's summary: every known project's mode, and the agent exceptions.
pub fn project_summary(a: &ToolAccess, projects: &[String]) -> AccessSummary {
    AccessSummary { exceptions: a.agents.len(), ..tally(projects.iter().map(|p| project_mode(a, p))) }
}

/// The modes that apply to every known member (`팀원 (실제 적용)`).
pub fn member_summary(a: &ToolAccess, members: &[Member]) -> AccessSummary {
    tally(members.iter().map(|m| agent_mode(a, &m.project, &m.id)))
}

/// The projects and agents a sheet lists: the ones the client knows, and any the server names in
/// the access map that the client does not know (shown by id), so no setting is hidden.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Directory {
    /// Project ids, in the client's order.
    pub projects: Vec<String>,
    pub members: Vec<Member>,
}

/// An agent (a team member, a session) with the project it works in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub project: String,
}

impl Directory {
    pub fn with_access(&self, a: &ToolAccess) -> Directory {
        let mut d = self.clone();
        for p in a.projects.keys() {
            if !d.projects.contains(p) {
                d.projects.push(p.clone());
            }
        }
        for id in a.agents.keys() {
            if !d.members.iter().any(|m| &m.id == id) {
                d.members.push(Member { id: id.clone(), name: id.clone(), project: String::new() });
            }
        }
        d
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
    pub access: ToolAccess,
    /// The default mode, as the row's first chip.
    pub default_line: String,
    /// `프로젝트 이름 · 허용` per project exception, in the access map's order.
    pub project_exceptions: Vec<(String, ToolMode)>,
    /// `팀원 이름 · 차단` per agent exception.
    pub agent_exceptions: Vec<(String, ToolMode)>,
    /// The GitHub integration carries the `FR-L35` card.
    pub github_card: bool,
}

/// Whether a row is the GitHub integration (its id, or the status path the server gives it).
pub fn is_github(kind: ToolKind, e: &ToolEntry) -> bool {
    kind == ToolKind::Integration && (e.id.eq_ignore_ascii_case("github") || e.status_path.is_some())
}

pub fn row(kind: ToolKind, e: &ToolEntry, dir: &Directory) -> ToolRow {
    let project_name = |id: &str| id.to_string();
    let member_name = |id: &str| dir.members.iter().find(|m| m.id == id).map_or_else(|| id.to_string(), |m| m.name.clone());
    ToolRow {
        kind,
        id: e.id.clone(),
        name: if e.name.is_empty() { e.id.clone() } else { e.name.clone() },
        detail: e.detail.clone(),
        pill: state_pill(kind, e.state.as_deref()),
        access: e.access.clone(),
        default_line: format!("{DEFAULT_ROW} {}", mode_label(e.access.default)),
        project_exceptions: e.access.projects.iter().map(|(p, m)| (project_name(p), *m)).collect(),
        agent_exceptions: e.access.agents.iter().map(|(a, m)| (member_name(a), *m)).collect(),
        github_card: is_github(kind, e),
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
// The access sheet
// ---------------------------------------------------------------------------------------------

/// The tool an open sheet edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetTarget {
    pub kind: ToolKind,
    pub id: String,
}

/// One three-way control of the sheet: which scope, which mode is set explicitly (`None`: it
/// follows the level above), and which mode applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tri {
    pub scope: AccessScope,
    pub id: Option<String>,
    pub explicit: Option<ToolMode>,
    pub effective: ToolMode,
    /// A member of a project set to 차단 cannot be changed (mockup `tl-arow.blocked`).
    pub locked: bool,
}

pub fn default_tri(a: &ToolAccess) -> Tri {
    Tri { scope: AccessScope::Default, id: None, explicit: Some(a.default), effective: a.default, locked: false }
}

pub fn project_tri(a: &ToolAccess, project: &str) -> Tri {
    Tri {
        scope: AccessScope::Project,
        id: Some(project.to_string()),
        explicit: a.projects.get(project).copied(),
        effective: project_mode(a, project),
        locked: false,
    }
}

pub fn agent_tri(a: &ToolAccess, m: &Member) -> Tri {
    let locked = !m.project.is_empty() && project_mode(a, &m.project) == ToolMode::Deny;
    Tri {
        scope: AccessScope::Agent,
        id: Some(m.id.clone()),
        explicit: if locked { None } else { a.agents.get(&m.id).copied() },
        effective: if m.project.is_empty() { a.agents.get(&m.id).copied().unwrap_or(a.default) } else { agent_mode(a, &m.project, &m.id) },
        locked,
    }
}

/// The caption under a project or member row (mockup `tlAccessBody`).
pub fn tri_caption(t: &Tri) -> String {
    match (t.scope, t.explicit) {
        (_, _) if t.locked => "프로젝트에서 차단".to_string(),
        (AccessScope::Project, None) => format!("기본값 따름: {}", mode_label(t.effective)),
        (AccessScope::Agent, None) => format!("프로젝트 따름: {}", mode_label(t.effective)),
        (_, Some(m)) => format!("직접 정함: {}", mode_label(m)),
        (AccessScope::Default, None) => DEFAULT_HINT.to_string(),
    }
}

/// What pressing `pressed` on a control sends, or `None` when nothing changes. The default takes
/// a new mode only; a project or member pressed on its own mode resets to the level above
/// (mockup `tlSetState`: "다시 누르면 기본값으로"). A read-only view and a locked row send nothing.
pub fn press(editable: bool, t: &Tri, pressed: ToolMode) -> Option<ToolAccessEdit> {
    if !editable || t.locked {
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

/// The member filter of the sheet: everyone, or one project's members, sorted by project then
/// name (mockup `tl-pf`, and its sort by project).
pub fn members_shown<'a>(d: &'a Directory, project: Option<&str>) -> Vec<&'a Member> {
    let mut v: Vec<&Member> = d.members.iter().filter(|m| project.is_none_or(|p| m.project == p)).collect();
    v.sort_by(|a, b| a.project.cmp(&b.project).then_with(|| a.name.cmp(&b.name)));
    v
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
        let slack = &catalog().integrations[1].access;
        assert_eq!(why(session_effective(slack, &d.sessions[0])), "기본값 따름");
        assert_eq!(why(EffectiveMode { mode: Allow, level: AccessLevel::Project }), "프로젝트 허용");
    }

    #[test]
    fn fr_l38_sheet_rows_show_explicit_or_unset_per_level() {
        let a = github();
        let d = dir();
        let core = project_tri(&a, "core", &d);
        assert_eq!(core.explicit, None);
        assert_eq!(tri_caption(&core), "설정 안 함 · 기본값 요청 시 확인");
        let ember = project_tri(&a, "ember", &d);
        assert_eq!(ember.explicit, Some(Allow));
        assert_eq!(tri_caption(&ember), "세션 1개에 허용");
        assert_eq!(tri_caption(&project_tri(&a, "site", &d)), "세션 1개에 차단");
        let codex = agent_tri(&a, "codex", &d);
        assert_eq!(codex.explicit, Some(Ask));
        assert_eq!(tri_caption(&codex), "이 에이전트의 세션 1개에 최소 확인");
        assert_eq!(tri_caption(&agent_tri(&a, "claude-code", &d)), "설정 안 함 · 세션 2개");
        assert_eq!(tri_caption(&default_tri(&a)), DEFAULT_HINT);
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
        assert_eq!(tri_caption(&t3), "프로젝트 차단");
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
        let slack = &catalog().integrations[1].access;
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
        let shown = sessions_shown(&dir(), Some("core"));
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
            SESSION_FOLLOWS, OPEN_IN_TOOLS, SESSION_OPEN,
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
