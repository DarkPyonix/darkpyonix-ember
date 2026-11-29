//! The GitHub card of `FR-L35` and the integration constants of the former Home 연동 area
//! (`FR-L23`, #498). Moved here from `ui::home` unchanged (FR-L38, #1181): the card is drawn on
//! the Tools screen's GitHub row (`ui::cr::tools`), and Home no longer has a 연동 area. `ui::home`
//! re-exports these names so its older callers keep working.

use std::time::Duration;

use crate::ui::home::UNAVAILABLE;

/// The Home integrations area (FR-L23, #498). Owner decision (2026-11-06): GitHub is the one
/// integration in scope for November, its auth reuses the session computer's `gh` (Ember stores
/// no token). Slack, Discord, Linear, calendar and mail come in December or later.
pub const INTEGRATIONS_TITLE: &str = "연동";
pub const GITHUB_NAME: &str = "GitHub";
pub const GITHUB_NO_INFO: &str = "아직 정보가 없습니다";
/// A value the server gave as null while GitHub is connected (FR-L35): asked, not known.
pub const GITHUB_UNKNOWN: &str = "알 수 없음";
/// Appended to the card header in the demo, whose numbers are a fixed sample (FR-L35).
pub const GITHUB_SAMPLE_MARK: &str = "(예시)";
pub const GITHUB_NO_ACTIVITY: &str = "연동이 만든 일이 아직 없습니다";
pub const GITHUB_LOGIN_HINT: &str = "이 컴퓨터의 터미널에서 gh auth login을 실행하십시오";
pub const GITHUB_INSTALL_HINT: &str = "gh를 설치하고 로그인하십시오";
pub const GITHUB_UNAVAILABLE_HINT: &str = "연결 상태를 확인할 수 없습니다";
/// The control only reveals the `gh auth login` guidance, so it does not say 연결 or 다시 로그인.
pub const GITHUB_HOW: &str = "방법 보기";
/// Minimum gap between two timer reads of the GitHub card (the server caches for 90 s).
pub const GITHUB_MIN_GAP: Duration = Duration::from_secs(90);
pub const GITHUB_SAMPLE_WARN_REASON: &str = "로그인이 만료되어 재인증이 필요합니다";
pub const GITHUB_SAMPLE_OFF_REASON: &str = "gh에 로그인되어 있지 않습니다";
/// Repositories listed on the card; the server may send more.
pub const GITHUB_MAX_REPOS: usize = 3;
/// CI cells per repository, newest first.
pub const GITHUB_MAX_CI: usize = 14;
pub const LATER_PILL: &str = "준비 중입니다";
pub const LATER_LINE: &str = "12월 이후에 지원합니다";
/// The services that come after GitHub, in the mockup order.
pub const LATER_INTEGRATIONS: [&str; 5] = ["Slack", "Discord", "Linear", "캘린더", "메일"];

/// How the 연동 area is laid out at a window width (mockup `.int-grid`, FR-L23, #498).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntegrationsLayout {
    /// Above 1279: the wide GitHub card (span 6, two rows) beside the small cards (span 3 each),
    /// three columns in all. At 1279 and below the GitHub card takes the whole width.
    pub github_beside: bool,
    /// Columns of the small 준비 중 cards: two (span 6) above 560, one at 560 and below.
    pub later_cols: usize,
}

pub fn integrations_layout(width_dp: f32) -> IntegrationsLayout {
    IntegrationsLayout { github_beside: width_dp > 1279.0, later_cols: if width_dp > 560.0 { 2 } else { 1 } }
}

/// The GitHub card's rule row (mockup `.int-rule`, data `develop CI 실패 -> 루틴 'CI 고치기'`).
/// Event routines (`ScheduleKind::Event { on: EventOn::CiFailed, repository, branch }`) run on a
/// connected server when a GitHub workflow run fails for the configured repository and branch (not
/// in demo mode or while offline), and the row links to 루틴 where an event routine is set up
/// (FR-L23, #498, #759).
pub const CI_RULE_WHEN: &str = "CI 실패";
pub const CI_RULE_THEN: &str = "루틴이 받아 팀원에게 맡깁니다";
pub const CI_RULE_NOTE: &str = "서버에 연결된 상태에서 루틴의 이벤트 트리거로 저장소와 브랜치를 지정하면 CI 실패 시 실행됩니다";
pub const CI_RULE_LINK: &str = "루틴 보기";

/// `GET /api/integrations/github` `state` (INTENT D41, FR-L35).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GithubConn {
    /// Connected.
    On,
    /// Connected before, needs a new login.
    Warn,
    /// Not connected (no `gh`, or not logged in).
    #[default]
    Off,
}

/// One CI run result of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CiResult {
    Success,
    Failure,
    Cancelled,
    #[serde(other)]
    Pending,
}

/// One repository of the body. A null number is unknown; `error` replaces the numbers.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct GithubRepo {
    pub name_with_owner: String,
    pub default_branch: String,
    pub open_prs: Option<u32>,
    pub review_requested: Option<u32>,
    /// Newest first, up to 14.
    pub ci: Option<Vec<CiResult>>,
    pub error: Option<String>,
    /// `open_prs` stopped at the server's 100 limit: the real number is at least that.
    pub capped: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct GithubTotals {
    pub repos: Option<u32>,
    pub open_prs: Option<u32>,
    pub review_requested: Option<u32>,
    /// Percent, 0 to 100; null when no run is known.
    pub ci_pass_percent: Option<f32>,
}

/// Mirror of the `GET /api/integrations/github` body. The server gives no activity list.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct GithubState {
    pub state: GithubConn,
    /// Korean sentence, set for `warn` and `off`.
    pub reason: Option<String>,
    pub account: Option<String>,
    pub repos: Vec<GithubRepo>,
    pub totals: GithubTotals,
    /// Epoch seconds.
    pub checked_at: Option<i64>,
}

/// The live slot of the GitHub card: nothing asked yet, the last good answer, or a first call
/// that failed (a later failure keeps the last answer).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum GithubFetch {
    #[default]
    NotAsked,
    Loaded(GithubState),
    Failed,
}

impl GithubFetch {
    /// What the card draws from: `None` until the server answered.
    pub fn state(&self) -> Option<&GithubState> {
        match self {
            GithubFetch::Loaded(g) => Some(g),
            _ => None,
        }
    }

    /// The slot after a call: a failure keeps a held answer, else becomes `Failed`.
    pub fn settle(old: &GithubFetch, got: Result<GithubState, String>) -> GithubFetch {
        match got {
            Ok(g) => GithubFetch::Loaded(g),
            Err(_) if matches!(old, GithubFetch::Loaded(_)) => old.clone(),
            Err(_) => GithubFetch::Failed,
        }
    }
}

/// The card header line in the demo: the sample is marked, never shown as real.
pub fn sample_header(line: &str) -> String {
    format!("{line} {GITHUB_SAMPLE_MARK}")
}

/// The sample GitHub card state selected by a capture hook (FR-L35, #621).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GithubSampleKind {
    Ok,
    Warn,
    Off,
}

/// Pure parse of the `EMBER_CR_GITHUB` environment hook value.
pub fn parse_github_sample_hook(value: Option<&str>, active: bool) -> Option<GithubSampleKind> {
    if !active {
        return None;
    }
    match value? {
        "ok" | "on" => Some(GithubSampleKind::Ok),
        "warn" => Some(GithubSampleKind::Warn),
        "off" => Some(GithubSampleKind::Off),
        _ => None,
    }
}

/// The deterministic sample `GithubState` for capture hooks and demo mode (FR-L35, #621).
pub fn sample_github_state(kind: GithubSampleKind) -> GithubState {
    let repo = |name: &str, branch: &str, prs, rev, ci: Vec<CiResult>| GithubRepo {
        name_with_owner: name.into(),
        default_branch: branch.into(),
        open_prs: Some(prs),
        review_requested: Some(rev),
        ci: Some(ci),
        error: None,
        capped: false,
    };
    match kind {
        GithubSampleKind::Ok => GithubState {
            state: GithubConn::On,
            reason: None,
            account: Some("데모 계정".into()),
            repos: vec![
                repo("demo/ember", "develop", 4, 1, vec![CiResult::Success, CiResult::Success, CiResult::Failure, CiResult::Success]),
                repo("demo/notes", "main", 1, 0, vec![CiResult::Success, CiResult::Success, CiResult::Success]),
            ],
            totals: GithubTotals {
                repos: Some(2),
                open_prs: Some(5),
                review_requested: Some(1),
                ci_pass_percent: Some(86.0),
            },
            checked_at: None,
        },
        GithubSampleKind::Warn => GithubState {
            state: GithubConn::Warn,
            reason: Some(GITHUB_SAMPLE_WARN_REASON.into()),
            account: Some("데모 계정".into()),
            repos: vec![
                repo("demo/ember", "develop", 4, 1, vec![CiResult::Success, CiResult::Success, CiResult::Failure, CiResult::Success]),
                repo("demo/notes", "main", 1, 0, vec![CiResult::Success, CiResult::Success, CiResult::Success]),
            ],
            totals: GithubTotals {
                repos: Some(2),
                open_prs: Some(5),
                review_requested: Some(1),
                ci_pass_percent: Some(86.0),
            },
            checked_at: None,
        },
        GithubSampleKind::Off => GithubState {
            state: GithubConn::Off,
            reason: Some(GITHUB_SAMPLE_OFF_REASON.into()),
            account: None,
            repos: Vec::new(),
            totals: GithubTotals::default(),
            checked_at: None,
        },
    }
}

/// Pure helper to resolve the sample state for captures and demo.
pub fn github_sample_hook_with(value: Option<&str>, active: bool) -> Option<GithubState> {
    parse_github_sample_hook(value, active).map(sample_github_state)
}

/// Read the `EMBER_CR_GITHUB` environment variable for capture hooks.
pub fn github_sample_from_env() -> Option<GithubState> {
    github_sample_hook_with(
        std::env::var("EMBER_CR_GITHUB").ok().as_deref(),
        cfg!(debug_assertions),
    )
}

/// Whether to fetch the GitHub card (FR-L35, FR-G13, #621).
///
/// When `force` is true (Home screen mounts or is shown again), the fetch runs at once,
/// ignoring `last_fetch_age` (`GITHUB_LAST`).
/// When `force` is false (the periodic timer), the fetch only runs while Home is shown
/// and at least `min_gap` (90 s) has elapsed since the previous fetch.
/// In demo mode, neither fetches.
pub fn should_fetch_github(
    force: bool,
    route_is_home: bool,
    last_fetch_age: Option<Duration>,
    min_gap: Duration,
    demo: bool,
) -> bool {
    if demo {
        return false;
    }
    if force {
        return true;
    }
    route_is_home && last_fetch_age.is_none_or(|a| a >= min_gap)
}

/// Periodic timer check for GitHub card refresh (FR-G13).
pub fn should_poll_github(route_is_home: bool, last_fetch_age: Option<Duration>, min_gap: Duration, demo: bool) -> bool {
    should_fetch_github(false, route_is_home, last_fetch_age, min_gap, demo)
}

/// Server text shown on the card: control and bidi characters removed, whitespace collapsed,
/// capped at `max` characters with an ellipsis (FR-L35).
pub fn clean_text(s: &str, max: usize) -> String {
    let kept: String = s
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF)
                || c.is_whitespace() && *c != '\u{85}'
        })
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let one = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let mut cut: String = one.chars().take(max.saturating_sub(1)).collect();
        cut.push('\u{2026}');
        cut
    }
}

/// Map the client's `GET /api/integrations/github` body to the card's state. Nulls stay null.
pub fn github_state_from(s: &ember_client::api::GithubSummary) -> GithubState {
    use ember_client::api::GithubState as Conn;
    let n = |v: Option<u64>| v.map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    GithubState {
        state: match s.state {
            Conn::On => GithubConn::On,
            Conn::Warn => GithubConn::Warn,
            Conn::Off => GithubConn::Off,
        },
        reason: s.reason.as_deref().map(|r| clean_text(r, 120)),
        account: s.account.as_deref().map(|a| clean_text(a, 80)),
        repos: s
            .repos
            .iter()
            .map(|r| GithubRepo {
                name_with_owner: clean_text(r.name_with_owner.as_deref().unwrap_or_default(), 80),
                default_branch: clean_text(r.default_branch.as_deref().unwrap_or_default(), 80),
                open_prs: n(r.open_prs),
                review_requested: n(r.review_requested),
                ci: r.ci.as_ref().map(|v| {
                    v.iter()
                        .map(|c| match c.as_str() {
                            "success" => CiResult::Success,
                            "failure" => CiResult::Failure,
                            "cancelled" => CiResult::Cancelled,
                            _ => CiResult::Pending,
                        })
                        .collect()
                }),
                error: r.error.as_deref().map(|e| clean_text(e, 120)),
                capped: r.capped,
            })
            .collect(),
        totals: GithubTotals {
            repos: n(s.totals.repos),
            open_prs: n(s.totals.open_prs),
            review_requested: n(s.totals.review_requested),
            ci_pass_percent: s.totals.ci_pass_percent.map(|p| p as f32),
        },
        checked_at: (s.checked_at > 0).then_some(s.checked_at),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GithubPill {
    /// Grey: the server cannot say yet.
    Soon,
    /// Grey: not connected.
    Off,
    /// Orange: needs a new login.
    Warn,
    /// Green: connected.
    On,
}

/// One repository row: either numbers and CI cells, or the server's error.
#[derive(Clone, Debug, PartialEq)]
pub struct GithubRepoRow {
    pub name: String,
    pub open_prs: String,
    pub review_requested: String,
    /// At most [`GITHUB_MAX_CI`], newest first.
    pub ci: Vec<CiResult>,
    pub error: Option<String>,
}

/// The 방법 보기 control. Pressing it only shows `guidance`; Ember never logs in itself.
#[derive(Clone, Debug, PartialEq)]
pub struct GithubAction {
    pub label: &'static str,
    pub guidance: String,
}

/// What the GitHub card draws. Pure, so the honest states are testable.
#[derive(Clone, Debug, PartialEq)]
pub struct GithubCard {
    pub pill: &'static str,
    pub tone: GithubPill,
    /// The count line under the area header.
    pub header_line: String,
    /// The server's reason under the title (warn and off).
    pub note: Option<String>,
    pub account: Option<String>,
    pub action: Option<GithubAction>,
    /// Repositories, open PRs, review requests, CI pass rate.
    pub kpis: [(&'static str, String); 4],
    pub repos: Vec<GithubRepoRow>,
    /// "외 N개" under the listed rows when the server sent more than are shown.
    pub more_repos: Option<String>,
    pub activity_empty: &'static str,
}

/// "외 N개" when `total` repositories exist and only `shown` are listed. `total` is the
/// server's count when known, else the length of the list it sent.
pub fn more_repos_text(shown: usize, total: Option<usize>) -> Option<String> {
    let extra = total?.checked_sub(shown).filter(|n| *n > 0)?;
    Some(format!("외 {extra}개"))
}

impl GithubCard {
    pub fn from_state(state: Option<&GithubState>) -> GithubCard {
        let labels = ["저장소", "열린 PR", "리뷰 요청", "CI 통과율"];
        let none = || GITHUB_NO_INFO.to_string();
        let Some(g) = state else {
            return GithubCard {
                pill: UNAVAILABLE,
                tone: GithubPill::Soon,
                header_line: "GitHub 연결 확인 전".to_string(),
                note: None,
                account: None,
                action: None,
                kpis: labels.map(|l| (l, none())),
                repos: Vec::new(),
                more_repos: None,
                activity_empty: GITHUB_NO_ACTIVITY,
            };
        };
        let (pill, tone, header_line, label) = match g.state {
            GithubConn::On => ("연결됨", GithubPill::On, "GitHub 연결됨", None),
            GithubConn::Warn => ("재인증 필요", GithubPill::Warn, "GitHub 재인증 필요", Some(GITHUB_HOW)),
            GithubConn::Off => ("연결 안 됨", GithubPill::Off, "GitHub 연결 안 됨", Some(GITHUB_HOW)),
        };
        let note = (g.state != GithubConn::On)
            .then(|| g.reason.clone().unwrap_or_else(|| GITHUB_UNAVAILABLE_HINT.to_string()));
        let action = label.map(|label| GithubAction {
            label,
            guidance: if g.reason.as_deref().is_some_and(|r| r.contains("설치")) {
                GITHUB_INSTALL_HINT.to_string()
            } else {
                GITHUB_LOGIN_HINT.to_string()
            },
        });
        let shows_numbers = g.state != GithubConn::Off;
        // Connected: a null is asked and not known (알 수 없음). Not connected: nothing was read.
        let unknown = || if shows_numbers { GITHUB_UNKNOWN.to_string() } else { none() };
        let count = |v: Option<u32>| match v {
            Some(n) if shows_numbers => n.to_string(),
            _ => unknown(),
        };
        let any_capped = g.repos.iter().any(|r| r.capped);
        let prs = |v: Option<u32>, capped: bool| match v {
            Some(n) if shows_numbers && capped => format!("{n}+"),
            other => count(other),
        };
        let t = &g.totals;
        let rate = match t.ci_pass_percent {
            Some(r) if shows_numbers => format!("{}%", r.round() as i64),
            _ => unknown(),
        };
        let repos = if shows_numbers {
            g.repos
                .iter()
                .take(GITHUB_MAX_REPOS)
                .map(|r| GithubRepoRow {
                    name: clean_text(&r.name_with_owner, 80),
                    open_prs: prs(r.open_prs, r.capped),
                    review_requested: count(r.review_requested),
                    ci: r.ci.iter().flatten().take(GITHUB_MAX_CI).copied().collect(),
                    error: r.error.as_deref().map(|e| clean_text(e, 120)),
                })
                .collect()
        } else {
            Vec::new()
        };
        let more_repos = if shows_numbers { more_repos_text(repos.len(), t.repos.map(|n| n as usize).or(Some(g.repos.len()))) } else { None };
        GithubCard {
            pill,
            tone,
            header_line: header_line.to_string(),
            note,
            account: g.account.as_deref().map(|a| clean_text(a, 80)),
            action,
            kpis: [
                (labels[0], count(t.repos)),
                (labels[1], prs(t.open_prs, any_capped)),
                (labels[2], count(t.review_requested)),
                (labels[3], rate),
            ],
            repos,
            more_repos,
            activity_empty: GITHUB_NO_ACTIVITY,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str) -> GithubRepo {
        GithubRepo {
            name_with_owner: name.into(),
            default_branch: "main".into(),
            open_prs: Some(2),
            review_requested: Some(0),
            ci: Some(vec![CiResult::Success, CiResult::Failure]),
            error: None,
            capped: false,
        }
    }

    fn ready_github() -> GithubState {
        GithubState {
            state: GithubConn::On,
            reason: None,
            account: Some("octo".into()),
            repos: vec![repo("octo/a")],
            totals: GithubTotals {
                repos: Some(3),
                open_prs: None,
                review_requested: Some(0),
                ci_pass_percent: None,
            },
            checked_at: Some(1_700_000_000),
        }
    }

    #[test]
    fn fr_l35_github_card_without_server_is_coming_soon() {
        let c = GithubCard::from_state(None);
        assert_eq!(c.pill, "준비 중입니다");
        assert_eq!(c.tone, GithubPill::Soon);
        assert_eq!(c.header_line, "GitHub 연결 확인 전");
        assert!(!c.header_line.chars().any(|ch| ch.is_ascii_digit()), "no count");
        assert!(c.kpis.iter().all(|(_, v)| v == "아직 정보가 없습니다"));
        assert!(c.repos.is_empty() && c.action.is_none());
        assert_eq!(c.activity_empty, "연동이 만든 일이 아직 없습니다");
    }

    #[test]
    fn fr_l35_github_card_on_shows_numbers_and_null_is_no_information() {
        let g = ready_github();
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.pill, "연결됨");
        assert_eq!(c.tone, GithubPill::On);
        assert_eq!(c.account.as_deref(), Some("octo"));
        assert!(c.note.is_none() && c.action.is_none());
        assert_eq!(c.kpis[0].1, "3");
        assert_eq!(c.kpis[1].1, "알 수 없음", "null is not 0");
        assert_eq!(c.kpis[2].1, "0", "a real zero is shown as 0");
        assert_eq!(c.kpis[3].1, "알 수 없음");
        let mut g = ready_github();
        g.totals.ci_pass_percent = Some(87.6);
        assert_eq!(GithubCard::from_state(Some(&g)).kpis[3].1, "88%");
    }

    #[test]
    fn fr_l35_github_card_warn_shows_relogin_and_the_hint() {
        let mut g = ready_github();
        g.state = GithubConn::Warn;
        g.reason = Some("로그인이 만료되었습니다".into());
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.pill, "재인증 필요");
        assert_eq!(c.tone, GithubPill::Warn);
        assert_eq!(c.note.as_deref(), Some("로그인이 만료되었습니다"));
        let a = c.action.unwrap();
        assert_eq!(a.label, "방법 보기");
        assert_eq!(a.guidance, "이 컴퓨터의 터미널에서 gh auth login을 실행하십시오");
    }

    #[test]
    fn fr_l35_github_card_warn_kpis_read_unknown() {
        let mut g = ready_github();
        g.state = GithubConn::Warn;
        g.totals = GithubTotals::default();
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.pill, "재인증 필요");
        assert!(c.kpis.iter().all(|(_, v)| v == "알 수 없음"));
    }

    #[test]
    fn fr_l35_github_text_is_cleaned_and_capped() {
        assert_eq!(clean_text("a\u{202E}b\u{0007}c\n\t d", 80), "abc d");
        assert_eq!(clean_text("  x   y ", 80), "x y");
        let long = "가".repeat(200);
        let r = clean_text(&long, 120);
        assert_eq!(r.chars().count(), 120);
        assert!(r.ends_with('\u{2026}'));
        assert_eq!(clean_text(&"n".repeat(80), 80).chars().count(), 80);
        assert_eq!(clean_text(&"n".repeat(81), 80).chars().count(), 80);
    }

    #[test]
    fn fr_l35_github_card_off_says_how_and_shows_no_numbers() {
        let mut g = ready_github();
        g.state = GithubConn::Off;
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.pill, "연결 안 됨");
        assert_eq!(c.action.as_ref().unwrap().label, "방법 보기");
        assert!(c.action.as_ref().unwrap().guidance.contains("gh auth login"));
        assert!(c.kpis.iter().all(|(_, v)| v == "아직 정보가 없습니다"));
        assert!(c.repos.is_empty());
        assert!(!c.header_line.contains("연결됨"));
        g.reason = Some("gh가 설치되어 있지 않습니다. 설치해 주십시오".into());
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.action.unwrap().guidance, "gh를 설치하고 로그인하십시오");
        assert_eq!(c.note.as_deref(), Some("gh가 설치되어 있지 않습니다. 설치해 주십시오"));
    }

    #[test]
    fn fr_l35_github_card_repo_error_row_replaces_numbers() {
        let mut g = ready_github();
        g.repos[0].error = Some("저장소를 읽지 못했습니다".into());
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.repos[0].error.as_deref(), Some("저장소를 읽지 못했습니다"));
        assert_eq!(c.repos[0].name, "octo/a");
    }

    #[test]
    fn fr_l35_github_card_ci_cells_newest_first_and_at_most_14() {
        let mut g = ready_github();
        g.repos[0].ci = Some((0..20).map(|i| if i == 0 { CiResult::Failure } else { CiResult::Success }).collect());
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.repos[0].ci.len(), 14);
        assert_eq!(c.repos[0].ci[0], CiResult::Failure, "newest first");
        g.repos[0].ci = None;
        assert!(GithubCard::from_state(Some(&g)).repos[0].ci.is_empty());
    }

    #[test]
    fn fr_l35_github_card_lists_at_most_three_repos() {
        let mut g = ready_github();
        g.repos = (0..5).map(|i| repo(&format!("octo/r{i}"))).collect();
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.repos.len(), 3);
        assert_eq!(c.repos[2].name, "octo/r2");
        assert_eq!(c.repos[0].open_prs, "2");
    }

    #[test]
    fn fr_l35_github_card_says_how_many_more_repos() {
        assert_eq!(more_repos_text(3, Some(8)).as_deref(), Some("외 5개"));
        assert_eq!(more_repos_text(3, Some(3)), None);
        assert_eq!(more_repos_text(2, None), None);
        let mut g = ready_github();
        g.repos = (0..5).map(|i| repo(&format!("octo/r{i}"))).collect();
        g.totals.repos = Some(9);
        assert_eq!(GithubCard::from_state(Some(&g)).more_repos.as_deref(), Some("외 6개"));
        g.totals.repos = None;
        assert_eq!(GithubCard::from_state(Some(&g)).more_repos.as_deref(), Some("외 2개"));
        g.repos.truncate(2);
        assert_eq!(GithubCard::from_state(Some(&g)).more_repos, None);
    }

    fn summary() -> ember_client::api::GithubSummary {
        use ember_client::api as a;
        a::GithubSummary {
            state: a::GithubState::Warn,
            reason: Some("재로그인".into()),
            account: Some("octo".into()),
            repos: vec![a::GithubRepo {
                name_with_owner: Some("o/r".into()),
                default_branch: Some("main".into()),
                open_prs: Some(100),
                review_requested: None,
                capped: true,
                ci: Some(vec!["success".into(), "failure".into(), "cancelled".into(), "queued".into()]),
                error: None,
                projects: vec![],
            }],
            totals: a::GithubTotals { repos: Some(1), open_prs: Some(100), review_requested: None, ci_pass_percent: None },
            checked_at: 1_700_000_000,
        }
    }

    #[test]
    fn fr_l35_github_mapping_keeps_state_ci_and_nulls() {
        let g = github_state_from(&summary());
        assert_eq!(g.state, GithubConn::Warn);
        assert_eq!(g.reason.as_deref(), Some("재로그인"));
        assert_eq!(g.repos[0].name_with_owner, "o/r");
        assert_eq!(g.repos[0].review_requested, None);
        assert_eq!(
            g.repos[0].ci.as_deref(),
            Some(&[CiResult::Success, CiResult::Failure, CiResult::Cancelled, CiResult::Pending][..])
        );
        assert_eq!(g.totals.ci_pass_percent, None);
        assert_eq!(g.checked_at, Some(1_700_000_000));
    }

    #[test]
    fn fr_l35_github_mapping_capped_reads_100_plus_and_null_reads_unknown() {
        let g = github_state_from(&summary());
        let c = GithubCard::from_state(Some(&g));
        assert_eq!(c.repos[0].open_prs, "100+");
        assert_eq!(c.kpis[1].1, "100+");
        assert_eq!(c.repos[0].review_requested, "알 수 없음");
        assert_eq!(c.kpis[3].1, "알 수 없음");
    }

    #[test]
    fn fr_l35_github_mapping_off_keeps_no_information() {
        let mut s = summary();
        s.state = ember_client::api::GithubState::Off;
        s.repos.clear();
        s.totals = Default::default();
        let c = GithubCard::from_state(Some(&github_state_from(&s)));
        assert!(c.kpis.iter().all(|(_, v)| v == "아직 정보가 없습니다"));
    }

    #[test]
    fn fr_l35_github_fetch_failure_keeps_the_last_value() {
        let held = GithubFetch::Loaded(ready_github());
        assert_eq!(GithubFetch::settle(&held, Err("x".into())), held);
        assert_eq!(GithubFetch::settle(&GithubFetch::NotAsked, Err("x".into())), GithubFetch::Failed);
        assert!(GithubFetch::Failed.state().is_none());
        assert!(GithubCard::from_state(GithubFetch::Failed.state()).kpis.iter().all(|(_, v)| v == "아직 정보가 없습니다"));
    }

    #[test]
    fn fr_l35_github_sample_header_is_marked() {
        assert_eq!(sample_header("GitHub 연결됨"), "GitHub 연결됨 (예시)");
    }

    #[test]
    fn fr_l35_github_fetch_force_on_mount_ignores_cooldown_while_timer_respects_gap() {
        let gap = Duration::from_secs(90);
        // Force on mount / shown again: always fetches at once, ignoring GITHUB_LAST age.
        assert!(should_fetch_github(true, true, Some(Duration::from_secs(10)), gap, false));
        assert!(should_fetch_github(true, true, Some(Duration::ZERO), gap, false));
        assert!(should_fetch_github(true, true, None, gap, false));
        assert!(should_fetch_github(true, false, Some(Duration::from_secs(10)), gap, false));
        // Demo never fetches from network, even with force.
        assert!(!should_fetch_github(true, true, Some(Duration::from_secs(10)), gap, true));

        // Periodic timer (force = false): only fetches on Home, after 90 s gap, not in demo.
        assert!(!should_fetch_github(false, true, Some(Duration::from_secs(10)), gap, false));
        assert!(should_fetch_github(false, true, Some(Duration::from_secs(90)), gap, false));
        assert!(should_fetch_github(false, true, Some(Duration::from_secs(100)), gap, false));
        assert!(should_fetch_github(false, true, None, gap, false));
        assert!(!should_fetch_github(false, false, Some(Duration::from_secs(100)), gap, false));
        assert!(!should_fetch_github(false, true, Some(Duration::from_secs(100)), gap, true));
    }

    #[test]
    fn fr_l35_github_account_default_branch_and_error_are_cleaned_and_capped() {
        use ember_client::api as a;
        let dirty_account = "  octo\u{202E}user\t \n name  ";
        let long_account = "a".repeat(100);
        let dirty_branch = "  feature/\u{0007}branch\n ";
        let long_branch = "b".repeat(100);
        let dirty_error = " 오류:\u{202A} 실패했습니다 \t";
        let long_error = "오류: ".to_string() + &"가".repeat(200);

        let mut s = summary();
        s.account = Some(dirty_account.into());
        s.repos[0].default_branch = Some(dirty_branch.into());
        s.repos[0].error = Some(dirty_error.into());

        let g = github_state_from(&s);
        assert_eq!(g.account.as_deref(), Some("octouser name"));
        assert_eq!(g.repos[0].default_branch, "feature/branch");
        assert_eq!(g.repos[0].error.as_deref(), Some("오류: 실패했습니다"));

        let card = GithubCard::from_state(Some(&g));
        assert_eq!(card.account.as_deref(), Some("octouser name"));
        assert_eq!(card.repos[0].error.as_deref(), Some("오류: 실패했습니다"));

        // Long text is capped with an ellipsis (80 for account and branch, 120 for error).
        s.account = Some(long_account);
        s.repos[0].default_branch = Some(long_branch);
        s.repos[0].error = Some(long_error);

        let g2 = github_state_from(&s);
        assert_eq!(g2.account.as_deref().unwrap().chars().count(), 80);
        assert!(g2.account.as_deref().unwrap().ends_with('\u{2026}'));
        assert_eq!(g2.repos[0].default_branch.chars().count(), 80);
        assert!(g2.repos[0].default_branch.ends_with('\u{2026}'));
        assert_eq!(g2.repos[0].error.as_deref().unwrap().chars().count(), 120);
        assert!(g2.repos[0].error.as_deref().unwrap().ends_with('\u{2026}'));

        let card2 = GithubCard::from_state(Some(&g2));
        assert_eq!(card2.account.as_deref().unwrap().chars().count(), 80);
        assert!(card2.account.as_deref().unwrap().ends_with('\u{2026}'));
        assert_eq!(card2.repos[0].error.as_deref().unwrap().chars().count(), 120);
        assert!(card2.repos[0].error.as_deref().unwrap().ends_with('\u{2026}'));
    }

    #[test]
    fn fr_l35_github_sample_hook_selects_ok_warn_off_states() {
        assert_eq!(parse_github_sample_hook(Some("ok"), true), Some(GithubSampleKind::Ok));
        assert_eq!(parse_github_sample_hook(Some("on"), true), Some(GithubSampleKind::Ok));
        assert_eq!(parse_github_sample_hook(Some("warn"), true), Some(GithubSampleKind::Warn));
        assert_eq!(parse_github_sample_hook(Some("off"), true), Some(GithubSampleKind::Off));
        assert_eq!(parse_github_sample_hook(Some("other"), true), None);
        assert_eq!(parse_github_sample_hook(None, true), None);
        assert_eq!(parse_github_sample_hook(Some("ok"), false), None);
        assert_eq!(parse_github_sample_hook(Some("warn"), false), None);
        assert!(github_sample_hook_with(Some("ok"), false).is_none());
        assert!(github_sample_hook_with(Some("warn"), false).is_none());
        assert!(github_sample_hook_with(Some("off"), false).is_none());

        // Ok sample state: connected, numbers shown, no action note.
        let ok = sample_github_state(GithubSampleKind::Ok);
        assert_eq!(ok.state, GithubConn::On);
        assert_eq!(ok.account.as_deref(), Some("데모 계정"));
        assert_eq!(ok.repos.len(), 2);
        let card_ok = GithubCard::from_state(Some(&ok));
        assert_eq!(card_ok.pill, "연결됨");
        assert_eq!(card_ok.tone, GithubPill::On);
        assert_eq!(card_ok.note, None);
        assert_eq!(card_ok.action, None);
        assert_eq!(sample_header(&card_ok.header_line), "GitHub 연결됨 (예시)");

        // Warn sample state: reauth needed, shows note and 방법 보기 action.
        let warn = sample_github_state(GithubSampleKind::Warn);
        assert_eq!(warn.state, GithubConn::Warn);
        assert_eq!(warn.account.as_deref(), Some("데모 계정"));
        assert!(warn.reason.is_some());
        let card_warn = GithubCard::from_state(Some(&warn));
        assert_eq!(card_warn.pill, "재인증 필요");
        assert_eq!(card_warn.tone, GithubPill::Warn);
        assert_eq!(card_warn.note.as_deref(), Some(GITHUB_SAMPLE_WARN_REASON));
        assert_eq!(card_warn.action.as_ref().unwrap().label, "방법 보기");
        assert_eq!(sample_header(&card_warn.header_line), "GitHub 재인증 필요 (예시)");

        // Off sample state: not connected, no repos, kpis unread, shows note and guidance.
        let off = sample_github_state(GithubSampleKind::Off);
        assert_eq!(off.state, GithubConn::Off);
        assert_eq!(off.account, None);
        assert!(off.repos.is_empty());
        let card_off = GithubCard::from_state(Some(&off));
        assert_eq!(card_off.pill, "연결 안 됨");
        assert_eq!(card_off.tone, GithubPill::Off);
        assert_eq!(card_off.note.as_deref(), Some(GITHUB_SAMPLE_OFF_REASON));
        assert_eq!(card_off.action.as_ref().unwrap().label, "방법 보기");
        assert!(card_off.kpis.iter().all(|(_, v)| v == "아직 정보가 없습니다"));
        assert!(card_off.repos.is_empty());
        assert_eq!(sample_header(&card_off.header_line), "GitHub 연결 안 됨 (예시)");
    }

    #[test]
    fn fr_l35_github_state_decodes_the_server_body() {
        let g: GithubState = serde_json::from_str(
            r#"{"state":"warn","reason":"재로그인","account":null,
            "repos":[{"name_with_owner":"o/r","default_branch":"main","open_prs":null,
            "review_requested":1,"ci":["success","failure","cancelled","pending"],"error":null}],
            "totals":{"repos":1,"open_prs":0,"review_requested":1,"ci_pass_percent":null},
            "checked_at":1700000000}"#,
        )
        .unwrap();
        assert_eq!(g.state, GithubConn::Warn);
        assert_eq!(g.repos[0].open_prs, None);
        assert_eq!(
            g.repos[0].ci.as_deref(),
            Some(&[CiResult::Success, CiResult::Failure, CiResult::Cancelled, CiResult::Pending][..])
        );
        assert_eq!(g.totals.ci_pass_percent, None);
        assert_eq!(g.checked_at, Some(1_700_000_000));
    }

    #[test]
    fn fr_l23_integrations_grid_follows_the_mockup_breakpoints() {
        assert_eq!(integrations_layout(1440.0), IntegrationsLayout { github_beside: true, later_cols: 2 });
        assert_eq!(integrations_layout(1280.0).github_beside, true);
        assert_eq!(integrations_layout(1279.0), IntegrationsLayout { github_beside: false, later_cols: 2 });
        assert_eq!(integrations_layout(1024.0), IntegrationsLayout { github_beside: false, later_cols: 2 });
        assert_eq!(integrations_layout(768.0), IntegrationsLayout { github_beside: false, later_cols: 2 });
        assert_eq!(integrations_layout(560.0), IntegrationsLayout { github_beside: false, later_cols: 1 });
        assert_eq!(integrations_layout(390.0), IntegrationsLayout { github_beside: false, later_cols: 1 });
    }

    #[test]
    fn fr_l23_ci_rule_links_to_routines_and_states_it_runs_on_ci_failure() {
        assert_eq!(CI_RULE_WHEN, "CI 실패");
        assert_eq!(CI_RULE_LINK, "루틴 보기");
        assert!(CI_RULE_NOTE.contains("CI 실패"));
        assert!(CI_RULE_NOTE.contains("루틴"));
        assert!(CI_RULE_NOTE.contains("서버에 연결된"));
        assert!(!CI_RULE_NOTE.contains("준비 중"));
        for s in [CI_RULE_WHEN, CI_RULE_THEN, CI_RULE_NOTE, CI_RULE_LINK] {
            assert!(!s.contains('\u{2014}'));
        }
    }

    #[test]
    fn fr_l23_other_integrations_are_coming_soon() {
        assert_eq!(LATER_INTEGRATIONS, ["Slack", "Discord", "Linear", "캘린더", "메일"]);
        assert_eq!(LATER_PILL, "준비 중입니다");
        assert_eq!(LATER_LINE, "12월 이후에 지원합니다");
        assert_eq!(INTEGRATIONS_TITLE, "연동");
        for s in [LATER_LINE, GITHUB_LOGIN_HINT, GITHUB_INSTALL_HINT, GITHUB_NO_INFO, GITHUB_NO_ACTIVITY] {
            assert!(!s.contains('\u{2014}'));
        }
    }
}
