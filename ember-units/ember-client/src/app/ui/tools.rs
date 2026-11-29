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

    fn entry(id: &str, name: &str, def: ToolMode, projects: &[(&str, ToolMode)], agents: &[(&str, ToolMode)]) -> ToolEntry {
        ToolEntry {
            id: id.into(),
            name: name.into(),
            access: ToolAccess {
                default: def,
                projects: projects.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>(),
                agents: agents.iter().map(|(k, v)| (k.to_string(), *v)).collect::<BTreeMap<_, _>>(),
            },
            ..Default::default()
        }
    }

    fn dir() -> Directory {
        Directory {
            projects: vec!["ember".into(), "core".into(), "site".into()],
            members: vec![
                Member { id: "s1".into(), name: "ember-리더".into(), project: "ember".into() },
                Member { id: "s2".into(), name: "core-구현".into(), project: "core".into() },
                Member { id: "s3".into(), name: "site-배포".into(), project: "site".into() },
            ],
        }
    }

    fn catalog() -> ToolsCatalog {
        ToolsCatalog {
            integrations: vec![
                ToolEntry { status_path: Some("/api/integrations/github".into()), ..entry("github", "GitHub", ToolMode::Ask, &[("ember", ToolMode::Allow), ("site", ToolMode::Deny)], &[("s2", ToolMode::Deny)]) },
                entry("slack", "Slack", ToolMode::Deny, &[], &[]),
            ],
            mcp_servers: vec![entry("playwright", "Playwright", ToolMode::Ask, &[("ember", ToolMode::Allow)], &[])],
            clis: vec![entry("gh", "gh", ToolMode::Allow, &[], &[("s3", ToolMode::Ask)])],
        }
    }

    #[test]
    fn fr_l38_sections_group_rows_by_kind_in_screen_order() {
        let s = sections(&catalog(), &dir(), Filter::All);
        let kinds: Vec<_> = s.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, [ToolKind::Integration, ToolKind::McpServer, ToolKind::Cli]);
        let titles: Vec<_> = s.iter().map(|x| x.title).collect();
        assert_eq!(titles, ["연동", "MCP 서버", "서버 CLI"]);
        // The server's order within a kind.
        let ids: Vec<_> = s[0].rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["github", "slack"]);
        assert!(s.iter().all(|sec| sec.rows.iter().all(|r| r.kind == sec.kind)));
        // The filter shows one kind.
        let only = sections(&catalog(), &dir(), Filter::Only(ToolKind::Cli));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].rows[0].id, "gh");
        // An empty kind keeps its section under 전체.
        let empty = sections(&ToolsCatalog::default(), &dir(), Filter::All);
        assert_eq!(empty.len(), 3);
        assert!(empty.iter().all(|s| s.rows.is_empty()));
    }

    #[test]
    fn fr_l38_a_row_shows_its_default_and_its_project_and_agent_exceptions() {
        let s = sections(&catalog(), &dir(), Filter::All);
        let gh = &s[0].rows[0];
        assert_eq!(gh.default_line, "기본값 요청 시 확인");
        assert_eq!(gh.project_exceptions, vec![("ember".to_string(), ToolMode::Allow), ("site".to_string(), ToolMode::Deny)]);
        assert_eq!(gh.agent_exceptions, vec![("core-구현".to_string(), ToolMode::Deny)], "an agent shows by name");
        assert!(gh.github_card, "the GitHub row carries the FR-L35 card");
        assert!(!s[0].rows[1].github_card);
        assert!(!s[2].rows[0].github_card, "the gh CLI is not the integration");
        // Summary: ember allow, core follows ask, site deny; one agent exception.
        let sum = project_summary(&gh.access, &dir().projects);
        assert_eq!(sum, AccessSummary { allow: 1, ask: 1, deny: 1, exceptions: 1 });
        assert_eq!(sum.line(), "허용 1 · 확인 1 · 차단 1");
    }

    #[test]
    fn fr_l38_filter_chips_count_each_kind() {
        let chips: Vec<String> = filter_chips(&catalog()).into_iter().map(|(_, l)| l).collect();
        assert_eq!(chips, ["전체", "연동 2", "MCP 서버 1", "서버 CLI 1"]);
    }

    #[test]
    fn fr_l38_member_rule_project_deny_blocks_and_own_setting_comes_first() {
        let a = catalog().integrations[0].access.clone();
        let d = dir();
        assert_eq!(agent_mode(&a, "ember", "s1"), ToolMode::Allow, "follows its project");
        assert_eq!(agent_mode(&a, "core", "s2"), ToolMode::Deny, "its own setting");
        assert_eq!(agent_mode(&a, "site", "s3"), ToolMode::Deny, "the project blocks");
        let t = agent_tri(&a, &d.members[2]);
        assert!(t.locked && t.explicit.is_none());
        assert_eq!(tri_caption(&t), "프로젝트에서 차단");
        assert_eq!(tri_caption(&project_tri(&a, "core")), "기본값 따름: 요청 시 확인");
        assert_eq!(tri_caption(&agent_tri(&a, &d.members[0])), "프로젝트 따름: 허용");
        assert_eq!(member_summary(&a, &d.members), AccessSummary { allow: 1, ask: 0, deny: 2, exceptions: 0 });
    }

    #[test]
    fn fr_l38_access_sheet_press_produces_the_scoped_request() {
        let a = catalog().integrations[0].access.clone();
        let d = dir();
        // The default takes a new mode; pressing its own mode sends nothing.
        assert_eq!(
            press(true, &default_tri(&a), ToolMode::Deny),
            Some(ToolAccessEdit { scope: AccessScope::Default, id: None, mode: Some(ToolMode::Deny) })
        );
        assert_eq!(press(true, &default_tri(&a), ToolMode::Ask), None);
        // A project that follows the default gets its own mode.
        assert_eq!(
            press(true, &project_tri(&a, "core"), ToolMode::Allow),
            Some(ToolAccessEdit { scope: AccessScope::Project, id: Some("core".into()), mode: Some(ToolMode::Allow) })
        );
        // Pressed on its own mode it resets (null).
        assert_eq!(
            press(true, &project_tri(&a, "ember"), ToolMode::Allow),
            Some(ToolAccessEdit { scope: AccessScope::Project, id: Some("ember".into()), mode: None })
        );
        // An agent.
        assert_eq!(
            press(true, &agent_tri(&a, &d.members[0]), ToolMode::Deny),
            Some(ToolAccessEdit { scope: AccessScope::Agent, id: Some("s1".into()), mode: Some(ToolMode::Deny) })
        );
        assert_eq!(
            press(true, &agent_tri(&a, &d.members[1]), ToolMode::Deny),
            Some(ToolAccessEdit { scope: AccessScope::Agent, id: Some("s2".into()), mode: None })
        );
        // A member of a blocked project sends nothing.
        assert_eq!(press(true, &agent_tri(&a, &d.members[2]), ToolMode::Allow), None);
        // The edit applied to the held catalog matches what the server keeps.
        let mut c = catalog();
        let target = SheetTarget { kind: ToolKind::Integration, id: "github".into() };
        apply_to(&mut c, &target, &press(true, &project_tri(&a, "ember"), ToolMode::Allow).unwrap());
        assert!(!c.integrations[0].access.projects.contains_key("ember"));
        apply_to(&mut c, &target, &press(true, &default_tri(&a), ToolMode::Deny).unwrap());
        assert_eq!(c.integrations[0].access.default, ToolMode::Deny);
        apply_to(&mut c, &target, &ToolAccessEdit { scope: AccessScope::Agent, id: Some("s9".into()), mode: Some(ToolMode::Allow) });
        assert_eq!(c.integrations[0].access.agents.get("s9"), Some(&ToolMode::Allow));
    }

    #[test]
    fn fr_l38_read_only_view_sends_nothing_for_non_owners() {
        let a = catalog().integrations[0].access.clone();
        let d = dir();
        for m in MODES {
            assert_eq!(press(false, &default_tri(&a), m), None);
            for p in &d.projects {
                assert_eq!(press(false, &project_tri(&a, p), m), None);
            }
            for mem in &d.members {
                assert_eq!(press(false, &agent_tri(&a, mem), m), None);
            }
        }
        assert!(READ_ONLY_NOTE.contains("소유자"));
    }

    #[test]
    fn fr_l38_directory_keeps_ids_the_client_does_not_know() {
        let a = catalog().clis[0].access.clone();
        let d = Directory { projects: vec!["ember".into()], members: Vec::new() }.with_access(&ToolAccess {
            projects: [("zeta".to_string(), ToolMode::Deny)].into_iter().collect(),
            ..a
        });
        assert_eq!(d.projects, ["ember", "zeta"]);
        assert_eq!(d.members.len(), 1);
        assert_eq!(d.members[0].id, "s3");
        let shown = members_shown(&dir(), Some("core"));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, "s2");
        assert_eq!(members_shown(&dir(), None).len(), 3);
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
        assert_eq!(gh.access.default, ToolMode::Ask);
        assert_eq!(c.clis.iter().find(|t| t.id == "uv").unwrap().access.default, ToolMode::Allow);
    }

    #[test]
    fn nfr_l4_tools_text_has_no_em_dash_and_no_plain_da_endings() {
        let mut all: Vec<&str> = vec![
            TITLE, SUBTITLE, RULE_NOTE, ACCESS, DEFAULT_ROW, DEFAULT_HINT, PROJECTS_HEAD, AGENTS_HEAD, AGENTS_HINT,
            READ_ONLY_NOTE, EMPTY_SECTION, NO_MEMBERS, LOADING, LOAD_FAILED, SAVE_FAILED,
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
