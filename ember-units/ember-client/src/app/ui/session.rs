//! The Session screen (FR-L5 to FR-L7, FR-L15, FR-L16, FR-L18, FR-L24;
//! `docs/DESIGN.md` section 6.3). The shell's 세션 menu: the inside of one project.
//!
//! Left, the side list (search, one section per project, the leader first); on the right a top
//! bar (project, view switcher, new member, version control, web page, IDE) over one of three
//! views: **멀티** (panes side by side, pane tabs per project), **싱글** (one member's
//! conversation plus a right panel) and **상태** (kanban).
//!
//! The decisions (view persistence, the multi view's strip and side list by width, section order, kanban
//! bucketing, pane rows and tabs, the IDE list, which leases a view opens) are plain
//! functions and types at the top of this file, tested without a renderer. The components
//! below draw them. Dragging a pane to swap or split (FR-L18.2) is `pane_drag`.
//!
//! The Terminal toggle shows the member session's newest agent run, read-only, from the server's
//! run record (`term_pane`, `terminal_stream::start_run_view`, FR-L18.11, #1404), and says so when
//! the session has no run yet. The single view's right panel draws only the cards whose data the
//! server serves (환경, 도구 접근); 컨텍스트, 결과물 and 변경 사항 come with their server APIs
//! (#1403, FR-L18.6).
//! The status view's timeline is drawn from the server's timeline API (FR-L18.5, #1391), the PR
//! card from `git/prs` (FR-L18.4) and the 웹 페이지 list from the node's ports.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::core::LauncherStatus;
use crate::core::wire::SessionRecord;

use crate::app::ide::IdeKind;
use crate::app::ui::home::{Harness, PermMode, default_option, model_catalog, modes_for};
use crate::app::ui::project::{
    Member, MemberFilter, ProjectBox, display_name, filter_members,
};
use crate::app::ui::theme::{RAIL_W, SIDE_W};

/// Shown wherever something is not built yet.
pub use crate::app::ui::project::SOON;

// ---------------------------------------------------------------------------------------------
// Texts (합니다체, NFR-L4)
// ---------------------------------------------------------------------------------------------

const NO_PROJECT: &str = "프로젝트가 없습니다";
const NO_MEMBERS: &str = "표시할 팀원이 없습니다";
const PICK_FROM_LIST: &str = "목록에서 팀원을 고르면 이 탭에 추가됩니다";
const NO_CONVERSATION: &str = "아직 대화가 없습니다";
const MODEL_LOCKED: &str = "실행 중인 세션의 모델은 바꿀 수 없습니다";
const WEB_LOADING: &str = "불러오는 중입니다";
const WEB_EMPTY: &str = "열려 있는 웹 포트가 없습니다";
const WEB_UNSUPPORTED: &str = "이 컴퓨터는 포트 목록을 지원하지 않습니다";
const WEB_LOOPBACK_ONLY: &str = "이 컴퓨터 안에서만 열 수 있습니다";
const WEB_NO_HOST: &str = "주소를 알 수 없어 열 수 없습니다";
const WEB_PEER_COMPUTER: &str = "피어로만 연결된 컴퓨터라 열 수 있는 주소가 없습니다";
const WEB_PEER_SERVER: &str = "서버에 피어로 연결되어 있어 열 수 있는 주소가 없습니다";
const WEB_UNVERIFIED: &str =
    "확인되지 않은 주소입니다. 프록시나 터널 뒤에 있거나 다른 네트워크에 있으면 열리지 않습니다";
const WEB_UNVERIFIED_MARK: &str = "추정 주소";
const WEB_FAILED: &str = "포트 목록을 불러오지 못했습니다";
const COMPUTER_LOADING: &str = "확인하는 중입니다";
const NO_SESSION: &str = "세션이 없습니다";
const PR_TITLE: &str = "PR과 CI";
const SUBAGENT_TITLE: &str = "서브 에이전트 스레드";
const LOAD_TITLE: &str = "부하";
const NONE_YET: &str = "아직 없습니다";
const REPO_UNSET: &str = "프로젝트 설정에 저장소가 없습니다";
const BRANCH_NOT_REPO: &str = "git 저장소가 아닙니다";
const BRANCH_FAILED: &str = "확인하지 못했습니다";
const PR_LOADING: &str = "불러오는 중입니다";
const PR_NONE_OPEN: &str = "열린 풀 리퀘스트가 없습니다";

// ---- agent communication timeline (FR-L18.5) ----------------------------------------------------

/// While the timeline is read.
pub const TIMELINE_LOADING: &str = "불러오는 중입니다";
/// No lane in the window.
pub const TIMELINE_EMPTY: &str = "최근 60분 동안 기록된 활동이 없습니다";
/// The read failed; the cause goes to the debug log.
pub const TIMELINE_FAILED: &str = "타임라인을 불러오지 못했습니다";

/// What a stretch of a lane was, as the server named it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineKind {
    Think,
    Tool,
    Wait,
    Fail,
}

impl TimelineKind {
    /// `None` for a kind this client does not know; such a span is not drawn.
    pub fn parse(s: &str) -> Option<TimelineKind> {
        match s {
            "think" => Some(TimelineKind::Think),
            "tool" => Some(TimelineKind::Tool),
            "wait" => Some(TimelineKind::Wait),
            "fail" => Some(TimelineKind::Fail),
            _ => None,
        }
    }
}

/// After a read: the new timeline, except that a failed refresh keeps one already read.
pub fn settle_timeline(
    old: &crate::app::ui::usage::Load<crate::core::api::ProjectTimeline>,
    got: Result<crate::core::api::ProjectTimeline, String>,
) -> crate::app::ui::usage::Load<crate::core::api::ProjectTimeline> {
    use crate::app::ui::usage::Load;
    match (old, got) {
        (_, Ok(t)) => Load::Ready(t),
        (Load::Ready(_), Err(e)) => {
            tracing::debug!("timeline refresh failed: {e}");
            old.clone()
        }
        (_, Err(e)) => {
            tracing::debug!("timeline read failed: {e}");
            Load::Failed(e)
        }
    }
}

/// The line the card shows instead of lanes; `None` when there are lanes. A failure never shows
/// the transport's text.
pub fn timeline_empty_text(load: &crate::app::ui::usage::Load<crate::core::api::ProjectTimeline>) -> Option<&'static str> {
    use crate::app::ui::usage::Load;
    match load {
        Load::Loading => Some(TIMELINE_LOADING),
        Load::Failed(_) => Some(TIMELINE_FAILED),
        Load::Ready(t) if t.lanes.is_empty() => Some(TIMELINE_EMPTY),
        Load::Ready(_) => None,
    }
}

/// The window's length in whole minutes (at least 1).
pub fn timeline_minutes(t: &crate::core::api::ProjectTimeline) -> i64 {
    ((t.to - t.from + 30_000) / 60_000).max(1)
}

/// The card's summary: members, hand-offs and the window, "2명 · 핸드오프 3번 · 최근 60분".
pub fn timeline_summary(t: &crate::core::api::ProjectTimeline) -> String {
    format!("{}명 · 핸드오프 {}번 · 최근 {}분", t.lanes.len(), t.handoffs.len(), timeline_minutes(t))
}

/// The axis under the plot: the window in quarters, "-60분" ... "-15분", then "지금".
pub fn timeline_axis(t: &crate::core::api::ProjectTimeline) -> Vec<String> {
    let mins = timeline_minutes(t);
    (0..5).map(|i| if i == 4 { "지금".to_string() } else { format!("-{}분", mins * (4 - i) / 4) }).collect()
}

/// Where time `at` (Unix ms) falls on a plot `width` wide, clamped to the plot.
pub fn timeline_x(t: &crate::core::api::ProjectTimeline, at: i64, width: f32) -> f32 {
    let span = (t.to - t.from).max(1) as f32;
    (((at - t.from) as f32 / span) * width).clamp(0.0, width)
}

/// One span placed on the plot: its kind and its left and right edge. An open span runs to the
/// window's end.
pub fn timeline_bars(t: &crate::core::api::ProjectTimeline, lane: usize, width: f32) -> Vec<(TimelineKind, f32, f32)> {
    let Some(l) = t.lanes.get(lane) else {
        return Vec::new();
    };
    l.spans
        .iter()
        .filter_map(|s| {
            let kind = TimelineKind::parse(&s.kind)?;
            let x0 = timeline_x(t, s.start, width);
            let x1 = timeline_x(t, s.end.unwrap_or(t.to), width);
            Some((kind, x0, x1.max(x0)))
        })
        .collect()
}

/// The lanes a hand-off joins, `(sender, recipient)`; `None` when one of them has no lane.
pub fn handoff_lanes(t: &crate::core::api::ProjectTimeline, index: usize) -> Option<(usize, usize)> {
    let h = t.handoffs.get(index)?;
    let at = |id: &str| t.lanes.iter().position(|l| l.session_id == id);
    Some((at(&h.from_session)?, at(&h.to_session)?))
}

/// The pill on the lead's lane.
pub const LEADER_PILL: &str = "오케스트레이터";
/// The pill on an archived member's lane, drawn muted.
pub const ARCHIVED_PILL: &str = "보관됨";

/// The pills beside a lane's name: the leader's mark, and the archived mark.
pub fn lane_pills(lane: &crate::core::api::TimelineLane) -> Vec<&'static str> {
    let mut out = Vec::new();
    if lane.leader {
        out.push(LEADER_PILL);
    }
    if lane.archived {
        out.push(ARCHIVED_PILL);
    }
    out
}

/// The playback position, "k/M" (hand-offs), "0/0" when there are none.
pub fn playback_label(pb: &TimelinePlayback, total: usize) -> String {
    format!("{}/{}", pb.active_index(total).map(|i| i + 1).unwrap_or(0), total)
}

/// Playback state for the agent communication timeline (FR-L18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimelinePlayback {
    pub playing: bool,
    pub cursor: usize,
}

impl TimelinePlayback {
    pub fn new() -> Self {
        Self { playing: false, cursor: 0 }
    }

    /// The highlighted event/lane index clamped to `total`, or `None` when empty.
    pub fn active_index(&self, total: usize) -> Option<usize> {
        if total == 0 {
            None
        } else {
            Some(self.cursor.min(total - 1))
        }
    }

    /// The Korean label for the play/pause control.
    pub fn action_label(&self) -> &'static str {
        if self.playing {
            "일시 정지"
        } else {
            "재생"
        }
    }

    /// Toggles playing state. Starting from the last event rewinds to index 0 first.
    pub fn toggle_play(&mut self, total: usize) {
        if total == 0 {
            self.playing = false;
            self.cursor = 0;
            return;
        }
        if self.playing {
            self.playing = false;
        } else {
            if self.cursor + 1 >= total {
                self.cursor = 0;
            }
            self.playing = true;
        }
    }

    /// Advances the cursor by one event, stopping automatically at the last event (`total - 1`).
    /// Returns `true` while playback remains active after the step.
    pub fn step_next(&mut self, total: usize) -> bool {
        if total == 0 {
            self.playing = false;
            self.cursor = 0;
            return false;
        }
        if self.cursor + 1 < total {
            self.cursor += 1;
            if self.cursor + 1 >= total {
                self.playing = false;
            }
        } else {
            self.cursor = total - 1;
            self.playing = false;
        }
        self.playing
    }

    /// Resets the cursor to 0 and pauses playback.
    pub fn restart(&mut self) {
        self.playing = false;
        self.cursor = 0;
    }
}

/// Every sentence this screen shows, checked for plain "~다" endings (NFR-L4).
pub const UI_STRINGS: &[&str] = &[
    TIMELINE_LOADING,
    TIMELINE_EMPTY,
    TIMELINE_FAILED,
    crate::app::ui::question::WITHDRAWN_LINE,
    crate::app::ui::question::CARD_TITLE,
    crate::app::ui::question::NEEDS_ANSWER,
    crate::app::ui::question::SEND_LABEL,
    crate::app::ui::question::SKIP_LABEL,
    crate::app::ui::question::SKIP_CONFIRM_LABEL,
    crate::app::ui::question::SKIP_CONFIRM_NOTE,
    crate::app::ui::question::SECRET_ON_TERMINAL,
    crate::app::ui::question::SECRET_ONLY_SKIP,
    crate::app::ui::question::SAMPLE_NOTE,
    crate::app::ui::question::SENT_WAITING,
    crate::app::ui::question::ABANDONED_LINE,
    crate::app::ui::usage::LEGEND_COST,
    crate::app::ui::usage::LEGEND_TOKENS,
    crate::app::ui::enrol_flow::NAME_HELP,
    crate::app::ui::enrol_flow::STDIN_NOTE,
    crate::app::ui::enrol_flow::STDIN_FORM_NOTE,
    crate::app::ui::enrol_flow::ARG_LABEL,
    crate::app::ui::enrol_flow::CANCEL_FAILED,
    crate::app::ui::enrol_flow::ARG_WARNING,
    crate::app::ui::enrol_flow::ADDED_NOTICE,
    crate::app::ui::enrol_flow::CONFIRM_FAILED_LATE,
    crate::app::ui::enrol_flow::CONFIRM_UNKNOWN,
    crate::app::ui::enrol_flow::WAITING_LINE,
    crate::app::ui::enrol_flow::CODE_ONCE,
    crate::app::ui::enrol_flow::DOOR_OFF,
    crate::app::ui::enrol_flow::DOOR_URL_UNKNOWN,
    crate::app::ui::enrol_flow::NO_COMMAND,
    crate::app::ui::enrol_flow::HTTP_WARNING,
    crate::app::ui::enrol_flow::CONFIRM_QUESTION,
    crate::app::ui::enrol_flow::CONFIRM_CHECK,
    crate::app::ui::enrol_flow::CONFIRMED_WAIT,
    crate::app::ui::enrol_flow::JOINED_LINE,
    crate::app::ui::enrol_flow::JOINED_NEXT,
    crate::app::ui::enrol_flow::NODE_CMD_NOTE,
    crate::app::ui::enrol_flow::ZSH_QUOTE_NOTE,
    crate::app::ui::enrol_flow::DENIED_LINE,
    crate::app::ui::enrol_flow::EXPIRED_LINE,
    crate::app::ui::enrol_flow::GONE_LINE,
    crate::app::ui::enrol_flow::DEMO_LINE,
    crate::app::ui::enrol_flow::WARN_ADDR_DIFFERS,
    crate::app::ui::enrol_flow::WARN_NAME_DIFFERS,
    crate::app::ui::enrol_flow::WARN_PUBLIC_ADDR,
    crate::app::ui::enrol_flow::WARN_INFORMS,
    crate::app::ui::enrol_flow::PEER_ONLY_NOTE,
    crate::app::ui::enrol_flow::TYPED_FINGERPRINT_HELP,
    crate::app::ui::enrol_flow::FINGERPRINT_MISMATCH,
    crate::app::ui::enrol_flow::FINGERPRINT_REQUIRED,
    crate::app::ui::enrol_flow::FINGERPRINT_PENDING_HINT,
    crate::app::ui::enrol_flow::UNKNOWN_STATE,
    crate::app::ui::add_computer::ENROL_NOTE,
    crate::app::ui::github_card::GITHUB_NO_INFO,
    crate::app::ui::github_card::GITHUB_UNKNOWN,
    crate::app::ui::github_card::GITHUB_SAMPLE_MARK,
    crate::app::ui::github_card::GITHUB_NO_ACTIVITY,
    crate::app::ui::github_card::GITHUB_LOGIN_HINT,
    crate::app::ui::github_card::GITHUB_UNAVAILABLE_HINT,
    crate::app::ui::github_card::GITHUB_INSTALL_HINT,
    crate::app::ui::github_card::GITHUB_SAMPLE_WARN_REASON,
    crate::app::ui::github_card::GITHUB_SAMPLE_OFF_REASON,
    crate::app::ui::github_card::GITHUB_HOW,
    crate::app::ui::home::ATTACH_EMPTY,
    crate::app::ui::home::ATTACH_INVALID,
    crate::app::ui::home::ATTACH_HINT,
    SOON,
    PANEL_LOADING,
    PANEL_FAILED,
    CONTEXT_NOT_REPORTED_BY_HARNESS,
    CONTEXT_NOT_REPORTED_YET,
    CHANGES_EMPTY,
    CHANGES_NOT_REPO,
    CHANGES_NO_BASE,
    crate::app::ui::agents::NOT_CHOSEN,
    crate::app::ui::agents::NO_ACCOUNTS,
    crate::app::ui::agents::ADD_ACCOUNT_FIRST,
    crate::app::ui::agents::DEFAULTS_STORAGE_NOTE,
    crate::app::ui::agents::NOT_INSTALLED_REASON,
    crate::app::ui::agents::HARNESS_SOON_REASON,
    crate::app::ui::agents::NO_LOGIN_WINDOW_NOTE,
    crate::app::ui::agents::DEMO_ADD_NOTE,
    crate::app::ui::agents::DEMO_CHOICE_NOTE,
    crate::app::ui::agents::ADD_FAILED,
    crate::app::ui::agents::CHECK_FAILED,
    NO_PROJECT,
    NO_MEMBERS,
    PICK_FROM_LIST,
    NO_CONVERSATION,
    crate::app::ui::term_pane::CONNECTING,
    crate::app::ui::term_pane::NO_TERMINAL,
    crate::app::ui::term_pane::FAILED,
    MODEL_LOCKED,
    WEB_LOADING,
    WEB_EMPTY,
    WEB_UNSUPPORTED,
    WEB_LOOPBACK_ONLY,
    WEB_NO_HOST,
    WEB_PEER_COMPUTER,
    WEB_PEER_SERVER,
    WEB_UNVERIFIED,
    WEB_UNVERIFIED_MARK,
    WEB_FAILED,
    COMPUTER_LOADING,
    NO_SESSION,
    NONE_YET,
    REPO_UNSET,
    BRANCH_NOT_REPO,
    BRANCH_FAILED,
    PR_LOADING,
    PR_NONE_OPEN,
];

// ---------------------------------------------------------------------------------------------
// Web pages (FR-L18, FR-P7, #326)
// ---------------------------------------------------------------------------------------------

/// Why a computer has no host to open a port on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoHost {
    /// Nothing says where it is.
    #[default]
    Unknown,
    /// The computer is registered by peer only (reached over the transport).
    PeerComputer,
    /// It is the server's own computer and the app reaches the server as a peer (FR-N9).
    PeerServer,
}

/// Where a session's computer can be reached from this app: `local` when its loopback is this
/// machine's loopback, otherwise the `host` its ports are served on. `unverified` marks a host
/// that is a guess (a server address that may be a reverse proxy or a tunnel); `no_host` says
/// why `host` is None on a computer that is not local.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComputerHost {
    pub local: bool,
    pub host: Option<String>,
    pub unverified: bool,
    pub no_host: NoHost,
}

/// One row of the 웹 페이지 list. `url` is None when the page cannot be opened from here, and
/// `note` then says why. An `unverified` row has a `url` that may not open, a mark in its
/// `label`, and a `note` that says why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPage {
    pub label: String,
    pub url: Option<String>,
    pub note: Option<&'static str>,
    pub unverified: bool,
    /// The address shown (`url`, or `:port` when it cannot be opened).
    pub address: String,
    /// The listening process, empty when the node did not name it.
    pub process: String,
}

/// The state of the 웹 페이지 list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WebPagesLoad {
    #[default]
    Loading,
    Ready(Vec<WebPage>),
    Empty,
    Unsupported,
    Failed(String),
}

/// The host part of an `http(s)://host[:port][/path]` address; None for any other form
/// (a peer address, an empty string).
fn url_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))?;
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit('@').next().unwrap_or("");
    let host = if let Some(v6) = auth.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        auth.split(':').next().unwrap_or("")
    };
    (!host.is_empty()).then(|| host.to_string())
}

fn is_loopback_host(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// True when a server host can be taken as the machine's own address on a local network: a
/// private, link-local or carrier-grade NAT (100.64.0.0/10, used by mesh VPNs) IPv4 address, a
/// unique local or link-local IPv6 address, a name with no dot, or a name under `.local`,
/// `.lan`, `.internal` or `.home.arpa`. Any other host (a public IP address, a public name) may
/// be a reverse proxy or a tunnel in front of the server: the server does not know its own
/// public address, so the app cannot tell and treats it as a guess (FR-L18, #519).
fn is_lan_host(host: &str) -> bool {
    use std::net::IpAddr;
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let o = v4.octets();
            v4.is_private() || v4.is_link_local() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        Ok(IpAddr::V6(v6)) => {
            let first = v6.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            !name.contains('.')
                || [".local", ".lan", ".internal", ".home.arpa"].iter().any(|suffix| name.ends_with(suffix))
        }
    }
}

/// The server machine as seen from this app, from the app's server address: this machine when
/// the address is loopback, no host when the server is reached as a peer (`peer:<id>`, FR-N9),
/// otherwise the address's host, marked unverified unless it is a local-network address.
fn server_machine_host(server_url: &str) -> ComputerHost {
    if server_url.starts_with("peer:") {
        return ComputerHost { no_host: NoHost::PeerServer, ..Default::default() };
    }
    match url_host(server_url) {
        Some(h) if is_loopback_host(&h) => ComputerHost { local: true, ..Default::default() },
        Some(h) => ComputerHost { unverified: !is_lan_host(&h), host: Some(h), ..Default::default() },
        None => ComputerHost::default(),
    }
}

/// How to reach the session's computer. The server's own computer is the server machine
/// ([`server_machine_host`]): on another machine its loopback ports stay closed and its other
/// ports use the server's host. A registered computer uses the host the server reports in
/// `address`; a loopback host there is the server machine again, never this device. A computer
/// registered by peer only has no host, and neither has one the server cannot place.
pub fn computer_host(computer: &crate::core::api::ComputerView, server_url: &str) -> ComputerHost {
    use crate::core::api::ComputerAddress;
    if computer.local || computer.address == ComputerAddress::Server {
        return server_machine_host(server_url);
    }
    match &computer.address {
        ComputerAddress::Host { host } if is_loopback_host(host) => server_machine_host(server_url),
        ComputerAddress::Host { host } if !host.is_empty() => ComputerHost { host: Some(host.clone()), ..Default::default() },
        ComputerAddress::Peer => ComputerHost { no_host: NoHost::PeerComputer, ..Default::default() },
        _ => ComputerHost::default(),
    }
}

fn web_host_text(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// The address a port is bound to, when the node reports one that can be opened as it is: an
/// IP address that is not unspecified and not IPv6 link-local (that needs a zone this app does
/// not have). Anything else, a name included, is ignored.
fn usable_bound_address(address: Option<&str>) -> Option<String> {
    use std::net::IpAddr;
    let ip = address?.parse::<IpAddr>().ok()?;
    let link_local_v6 = matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80);
    (!ip.is_unspecified() && !link_local_v6).then(|| ip.to_string())
}

/// The 웹 페이지 list from the node's listening ports: sorted by port, one row per
/// (port, address). A loopback port opens only on the local computer. A port bound to one
/// specific address opens on that address, because it does not answer on loopback or on the
/// computer's other addresses (#519). A row whose address is a guess is marked unverified.
/// A failed load is one fixed sentence; the error text is not shown.
pub fn web_pages_from(
    result: Result<crate::core::api::Ports, String>,
    computer: &ComputerHost,
) -> WebPagesLoad {
    use crate::core::api::PortScope;
    let ports = match result {
        Ok(p) => p,
        Err(_) => return WebPagesLoad::Failed(WEB_FAILED.to_string()),
    };
    if !ports.supported {
        return WebPagesLoad::Unsupported;
    }
    let no_host_note = match computer.no_host {
        NoHost::Unknown => WEB_NO_HOST,
        NoHost::PeerComputer => WEB_PEER_COMPUTER,
        NoHost::PeerServer => WEB_PEER_SERVER,
    };
    // Nothing says this device can reach the computer's addresses when its own host is absent
    // or a guess.
    let host_is_a_guess = !computer.local && (computer.host.is_none() || computer.unverified);
    let mut rows: Vec<(u16, WebPage)> = Vec::new();
    for lp in &ports.ports {
        let port = lp.port;
        let bound = match lp.scope {
            PortScope::Any => None,
            _ => usable_bound_address(lp.address.as_deref()),
        };
        let at = |host: &str| Some(format!("http://{}:{port}", web_host_text(host)));
        // (url, why it cannot open, whether the url is a guess)
        let (url, note, unverified) = match (lp.scope, bound) {
            (PortScope::Loopback, Some(b)) if computer.local => (at(&b), None, false),
            (PortScope::Loopback, None) if computer.local => (at("127.0.0.1"), None, false),
            (PortScope::Loopback, _) => (None, Some(WEB_LOOPBACK_ONLY), false),
            (_, Some(b)) => (at(&b), None, host_is_a_guess),
            (_, None) => match (&computer.host, computer.local) {
                (Some(h), _) => (at(h), None, computer.unverified),
                (None, true) => (at("127.0.0.1"), None, false),
                (None, false) => (None, Some(no_host_note), false),
            },
        };
        let note = if unverified { Some(WEB_UNVERIFIED) } else { note };
        let shown = url.clone().unwrap_or_else(|| format!(":{port}"));
        let mut label = if lp.process.is_empty() { shown.clone() } else { format!("{shown} ({})", lp.process) };
        if unverified {
            label = format!("{label} · {WEB_UNVERIFIED_MARK}");
        }
        rows.push((port, WebPage { label, url, note, unverified, address: shown, process: lp.process.clone() }));
    }
    rows.sort_by(|a, b| (a.0, &a.1.url, &a.1.label).cmp(&(b.0, &b.1.url, &b.1.label)));
    rows.dedup_by(|b, a| a.0 == b.0 && a.1.url == b.1.url);
    if rows.is_empty() {
        return WebPagesLoad::Empty;
    }
    WebPagesLoad::Ready(rows.into_iter().map(|(_, w)| w).collect())
}

/// The sentence of the loading row, which is drawn with a spinner; None in every other state.
pub fn web_menu_loading(load: &WebPagesLoad) -> Option<&'static str> {
    matches!(load, WebPagesLoad::Loading).then_some(WEB_LOADING)
}

/// The OptionSheet lines of a load state: one per page, or the single state line.
pub fn web_menu_lines(load: &WebPagesLoad) -> Vec<String> {
    match load {
        WebPagesLoad::Loading => vec![WEB_LOADING.to_string()],
        WebPagesLoad::Ready(pages) => pages.iter().map(|w| w.label.clone()).collect(),
        WebPagesLoad::Empty => vec![WEB_EMPTY.to_string()],
        WebPagesLoad::Unsupported => vec![WEB_UNSUPPORTED.to_string()],
        WebPagesLoad::Failed(e) => vec![e.clone()],
    }
}

/// The head of the 웹 페이지 menu (mockup `webMenu` `.sdrop-h b`).
pub const WEB_MENU_HEAD: &str = "웹 페이지 열기";

/// The line under the 웹 페이지 menu's head (mockup `webMenu` `.sdrop-h span`, `computer · ip`):
/// the session's computer and the host its ports are served on. A local computer's host is
/// this machine's loopback; a host that is not known is left out, and so is a name that was
/// not read. Nothing when neither is known.
pub fn web_menu_subtitle(computer: Option<&str>, host: &ComputerHost) -> Option<String> {
    let name = computer.map(str::trim).filter(|c| !c.is_empty());
    let addr = match (&host.host, host.local) {
        (Some(h), _) => Some(web_host_text(h)),
        (None, true) => Some("127.0.0.1".to_string()),
        (None, false) => None,
    };
    match (name, addr) {
        (Some(n), Some(a)) => Some(format!("{n} \u{b7} {a}")),
        (Some(n), None) => Some(n.to_string()),
        (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// One row of the 웹 페이지 menu (FR-L10.4, #888): the address in the mono face, the process and
/// why it cannot be opened below it, and whether it opens (the green 감지됨 pill). `loading` marks
/// the loading row, drawn with the app's spinner (FR-L18, #519).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMenuItem {
    pub title: String,
    pub detail: Option<String>,
    pub detected: bool,
    pub mono: bool,
    pub loading: bool,
}

/// The menu's rows, in the order of [`web_menu_lines`], so [`web_tap`] answers for row `idx`.
/// A row whose address is a guess has "추정 주소" at the end of its line.
pub fn web_menu_items(load: &WebPagesLoad) -> Vec<WebMenuItem> {
    match load {
        WebPagesLoad::Ready(pages) => pages
            .iter()
            .map(|w| {
                let parts: Vec<&str> = [w.process.as_str(), w.note.unwrap_or("")].into_iter().filter(|t| !t.is_empty()).collect();
                let title =
                    if w.unverified { format!("{} \u{b7} {WEB_UNVERIFIED_MARK}", w.address) } else { w.address.clone() };
                WebMenuItem {
                    title,
                    detail: (!parts.is_empty()).then(|| parts.join(" \u{b7} ")),
                    detected: w.url.is_some(),
                    mono: true,
                    loading: false,
                }
            })
            .collect(),
        other => web_menu_lines(other)
            .into_iter()
            .map(|title| WebMenuItem { title, detail: None, detected: false, mono: false, loading: matches!(other, WebPagesLoad::Loading) })
            .collect(),
    }
}

/// What a tap on line `idx` does: open a url, open a url whose address is a guess and say so,
/// or post a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebTap {
    Open(String),
    OpenSaying(String, String),
    Say(String),
    Nothing,
}

pub fn web_tap(load: &WebPagesLoad, idx: usize) -> WebTap {
    match load {
        WebPagesLoad::Ready(pages) => match pages.get(idx) {
            Some(WebPage { url: Some(u), unverified: true, note: Some(n), .. }) => {
                WebTap::OpenSaying(u.clone(), (*n).to_string())
            }
            Some(WebPage { url: Some(u), .. }) => WebTap::Open(u.clone()),
            Some(WebPage { note: Some(n), .. }) => WebTap::Say((*n).to_string()),
            _ => WebTap::Nothing,
        },
        WebPagesLoad::Loading => WebTap::Nothing,
        other => web_menu_lines(other).into_iter().next().map(WebTap::Say).unwrap_or(WebTap::Nothing),
    }
}

/// Caption under the direct-port input in the 웹 페이지 menu (FR-L18, #1076). The mockup's line
/// (`같은 네트워크가 아니면 Ember 터널로 엽니다`) promises a tunnel the app does not have yet: a
/// typed port opens at the computer's address directly, so the caption says only that.
pub const WEB_MENU_TUNNEL_HINT: &str = "같은 네트워크에 있을 때 열립니다. Ember 터널로 여는 기능은 아직 없습니다.";

/// Why a typed port cannot be opened: the computer's address is not known here.
pub const DIRECT_PORT_NO_HOST: &str = "이 컴퓨터의 주소를 알 수 없어 포트를 열 수 없습니다";

/// Parses a direct port input (`1..=65535`, trimmed) for the 웹 페이지 menu (FR-L18, #1076).
pub fn parse_direct_port(input: &str) -> Result<u16, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("포트 번호를 입력해 주세요");
    }
    match trimmed.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err("1부터 65535 사이의 포트 번호를 입력해 주세요"),
    }
}

/// The browser address for a typed port on the session's computer (FR-L18, #1076): its `host`
/// when known, loopback when the computer is this machine, otherwise [`DIRECT_PORT_NO_HOST`]
/// (never this machine's loopback for another computer's port).
pub fn direct_port_url(computer: &ComputerHost, port: u16) -> Result<String, &'static str> {
    match (&computer.host, computer.local) {
        (Some(h), _) => Ok(format!("http://{}:{port}", web_host_text(h))),
        (None, true) => Ok(format!("http://127.0.0.1:{port}")),
        (None, false) => Err(DIRECT_PORT_NO_HOST),
    }
}

// ---------------------------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------------------------

/// The three views of the header switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionView {
    Multi,
    Single,
    Status,
}

impl SessionView {
    pub const ALL: [SessionView; 3] =
        [SessionView::Multi, SessionView::Single, SessionView::Status];

    pub fn label(self) -> &'static str {
        match self {
            SessionView::Multi => "멀티",
            SessionView::Single => "싱글",
            SessionView::Status => "상태",
        }
    }

    /// The key saved in the prefs.
    pub fn key(self) -> &'static str {
        match self {
            SessionView::Multi => "multi",
            SessionView::Single => "single",
            SessionView::Status => "status",
        }
    }

    pub fn from_key(k: &str) -> Option<SessionView> {
        SessionView::ALL.into_iter().find(|v| v.key() == k)
    }
}

/// The view to start in: the saved one, else multi.
pub fn view_from_saved(saved: Option<&str>) -> SessionView {
    saved
        .and_then(SessionView::from_key)
        .unwrap_or(SessionView::Multi)
}

// ---------------------------------------------------------------------------------------------
// Layout per size class
// ---------------------------------------------------------------------------------------------

/// The page after a previous or next press, never past either end.
pub fn page_step(current: usize, count: usize, forward: bool) -> usize {
    if count == 0 {
        return 0;
    }
    let cur = current.min(count - 1);
    if forward {
        (cur + 1).min(count - 1)
    } else {
        cur.saturating_sub(1)
    }
}

/// Whether the multi view is the sideways strip, one pane per screen width (mockup
/// `session.css` at 560 px: `.mv` scrolls sideways, `.mvrow` is `display:contents`). Above
/// 560 dp the tab's saved rows are the layout at every width (FR-L18.2); no width changes how
/// many panes a row holds. The window reports its width in dp on every change (`window_chrome`),
/// so the width decides, not the toolkit's three size classes; before any report it is 0, the
/// strip.
pub fn multi_view_paged(window_dp: f32) -> bool {
    window_dp <= 560.0
}

/// Padding on each side of the multi view's column (`SpaceRole::Sm`).
pub const SWIPE_COLUMN_PAD: f32 = 8.0;
/// Gap between panes in the swipe strip (`SP[1]`, mockup `.mv` gap `--sp2`). Each pane slot
/// carries half of it on either side, so two panes are a gap apart and a snapped pane sits half a
/// gap in from both edges of the strip.
pub const SWIPE_GAP: f32 = 8.0;

/// Width of one pane slot in the swipe strip that replaces the one-pane-at-a-time layout
/// (mockup `session.css` at 560 px: `.mv` scrolls sideways with `scroll-snap-type:x mandatory`).
/// A slot is as wide as the strip, so the strip snaps (`Snap::ItemStart`, compose-rust#547) to one
/// whole pane per screen and a swipe never stops between two panes. The pane inside is the slot
/// less `SWIPE_GAP`, the mockup's `calc(100% - 8px)`. An unreported width (0 dp in the first
/// frame) is treated as 390 dp, the phone width of the design.
pub fn swipe_pane_width(window_dp: f32) -> f32 {
    let w = if window_dp > 0.0 { window_dp } else { 390.0 };
    (w - 2.0 * SWIPE_COLUMN_PAD).max(120.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideListMode {
    /// A column beside the content.
    Column,
    /// The 64 dp rail; the list opens as a drawer beside it.
    Rail,
    /// No rail: the list is a drawer opened from the top bar (phone width).
    Drawer,
}

/// The session side list for a window width (mockup `session.css`): a drawer at 560 dp and
/// below, the rail from 561 to 900 dp, a column above 900 dp unless the user collapsed it to the
/// rail. The window reports its width in dp on every change, so the width decides, not the
/// toolkit's three size classes.
pub fn side_list_mode(window_dp: f32, collapsed: bool) -> SideListMode {
    if window_dp <= 560.0 {
        SideListMode::Drawer
    } else if window_dp <= 900.0 || collapsed {
        SideListMode::Rail
    } else {
        SideListMode::Column
    }
}

/// The width the session toolbar really has: the window minus the navigation column (the full
/// sidebar from 1280 dp, the rail below), minus the side list when it is a column, and minus
/// the 목록 button when the list is a drawer. Folding on the window width instead made IDE 열기
/// run off the right edge at 1200 dp (#195).
pub fn toolbar_width(window_dp: f32, list_is_column: bool) -> f32 {
    let nav = if window_dp >= 1280.0 { SIDE_W } else { RAIL_W };
    let list = if list_is_column { SIDE_LIST_W } else { 90.0 };
    window_dp - nav - list
}

/// How many of 웹 페이지, 버전 관리 and 새 팀원 (in that order) fold into ⋯ at a toolbar width:
/// 0 shows all three, 1 folds 웹 페이지, 2 also 버전 관리, 3 also 새 팀원. The widths are the
/// space the project, the view chips, the buttons and IDE 열기 need (about 945 dp for all).
pub fn toolbar_fold_level(toolbar_dp: f32) -> usize {
    if toolbar_dp >= 980.0 {
        0
    } else if toolbar_dp >= 900.0 {
        1
    } else if toolbar_dp >= 790.0 {
        2
    } else {
        3
    }
}

/// Width of the left session drawer (mockup `.sside`, #582): `min(300, 86% of the window)` at
/// phone width, 290 between 561 and 900 where the 64 px rail stays and the drawer opens beside it (the list column's place).
pub fn drawer_width(window_dp: f32) -> f32 {
    // The window size reads 0 until the renderer reports it: the widest phone drawer then.
    if window_dp <= 0.0 {
        300.0
    } else if window_dp > 560.0 {
        290.0
    } else {
        (window_dp * 0.86).min(300.0)
    }
}

/// Whether the session list opens as an overlay drawer rather than sitting as a column (the
/// column shows only above 900 dp, FR-L18).
pub fn drawer_is_overlay(window_dp: f32) -> bool {
    window_dp <= 900.0
}

/// Whether the drawer is open for the overlay decision: it counts only while the list is not a
/// column, so widening past 900 dp and shrinking again does not reopen it (FR-L18).
pub fn drawer_open_effective(show_column: bool, drawer_open: bool) -> bool {
    !show_column && drawer_open
}

/// Whether the 멀티/싱글/상태 chips move to their own row: at the bottom-bar width (mockup
/// `max-width:560px`) the toolbar has no room for them beside the project and IDE 열기 (#218).
pub fn view_chips_below(window_dp: f32) -> bool {
    window_dp <= crate::app::ui::shell::BAR_MAX_DP
}

/// Whether the 멀티/싱글/상태 chips show only their icons (mockup `.viewseg`: icons below the
/// desktop width, including the full-width row at phone width, FR-L18, #512).
pub fn view_seg_icon_only(window_dp: f32) -> bool {
    window_dp < 1280.0
}

/// 264 dp at 1440 in the design.
pub const SIDE_LIST_W: f32 = 264.0;
/// A pane's height in the grid (a scroll column cannot give a list a bounded height).
pub const PANE_H: f32 = 560.0;
/// The right panel of the single view.
pub const INFO_PANEL_W: f32 = 312.0;

// ---------------------------------------------------------------------------------------------
// Side list
// ---------------------------------------------------------------------------------------------

/// One section of the side list.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub project: String,
    pub name: String,
    pub members: Vec<Member>,
}

/// Sections for the side list: the current project first, the rest in the given order; inside a
/// section the leader first, then the order the project gives (waiting first). A search
/// matches a member's name, task or harness, or a project's name (which keeps the whole
/// section); sections with no match drop out.
pub fn side_sections(boxes: &[ProjectBox], current: &str, query: &str) -> Vec<Section> {
    let q = query.trim().to_lowercase();
    let mut idx: Vec<usize> = (0..boxes.len()).collect();
    idx.sort_by_key(|&i| boxes[i].id != current);
    idx.into_iter()
        .filter_map(|i| {
            let b = &boxes[i];
            let name = display_name(&b.id);
            let project_match = !q.is_empty()
                && (name.to_lowercase().contains(&q) || b.id.to_lowercase().contains(&q));
            let mut members = if q.is_empty() || project_match {
                b.members.clone()
            } else {
                filter_members(&b.members, MemberFilter::All, &q)
            };
            if members.is_empty() && !q.is_empty() {
                return None;
            }
            members.sort_by_key(|m| !m.leader);
            Some(Section {
                project: b.id.clone(),
                name,
                members,
            })
        })
        .collect()
}

/// The project the screen shows: the focused session's, else the chosen one, else the first.
pub fn resolve_project(
    focus: Option<&str>,
    choice: Option<&str>,
    boxes: &[ProjectBox],
) -> Option<String> {
    [focus, choice]
        .into_iter()
        .flatten()
        .find(|p| boxes.iter().any(|b| b.id == *p))
        .map(String::from)
        .or_else(|| boxes.first().map(|b| b.id.clone()))
}

/// The member the single view shows: the focused one, else the leader, else the first.
pub fn single_target(members: &[Member], focus: Option<&str>) -> Option<String> {
    focus
        .and_then(|f| members.iter().find(|m| m.session_id == f))
        .or_else(|| members.iter().find(|m| m.leader))
        .or_else(|| members.first())
        .map(|m| m.session_id.clone())
}

// ---------------------------------------------------------------------------------------------
// Kanban
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KanbanColumn {
    Waiting,
    Running,
    Approval,
    Review,
    Done,
}

impl KanbanColumn {
    pub const ALL: [KanbanColumn; 5] = [
        KanbanColumn::Waiting,
        KanbanColumn::Running,
        KanbanColumn::Approval,
        KanbanColumn::Review,
        KanbanColumn::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KanbanColumn::Waiting => "대기",
            KanbanColumn::Running => "실행",
            KanbanColumn::Approval => "승인 대기",
            KanbanColumn::Review => "검토",
            KanbanColumn::Done => "완료",
        }
    }
}

/// The column a status belongs to. A new result and a failure both wait for a person to look at
/// them, so both are in 검토.
pub fn kanban_column(s: LauncherStatus) -> KanbanColumn {
    match s {
        LauncherStatus::Idle | LauncherStatus::Unknown => KanbanColumn::Waiting,
        LauncherStatus::Running => KanbanColumn::Running,
        LauncherStatus::WaitingForApproval => KanbanColumn::Approval,
        LauncherStatus::FinishedUnread | LauncherStatus::Failed => KanbanColumn::Review,
        LauncherStatus::Finished => KanbanColumn::Done,
    }
}

/// All five columns, each with its members in the given order.
pub fn kanban(members: &[Member]) -> Vec<(KanbanColumn, Vec<Member>)> {
    KanbanColumn::ALL
        .into_iter()
        .map(|c| {
            (
                c,
                members
                    .iter()
                    .filter(|m| kanban_column(m.status) == c)
                    .cloned()
                    .collect(),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// IDE chooser (FR-L7, D32)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdeChoice {
    pub kind: IdeKind,
    pub label: &'static str,
}

fn ide_label(kind: IdeKind) -> &'static str {
    match kind {
        IdeKind::Ember => "Ember 에디터",
        IdeKind::VsCode => "VS Code",
        IdeKind::Gateway => "JetBrains Gateway",
    }
}

/// The head of the IDE menu (mockup `ideMenu` `.sdrop-h b`).
pub const IDE_MENU_HEAD: &str = "어느 IDE로 열까요";

/// A session folder as the IDE menu shows it: a folder under a home directory (`/Users/<name>/`,
/// `/home/<name>/`, `/root/`, `C:\Users\<name>\`) starts at `~`, as the mockup's `~/project`;
/// any other absolute folder is cut to its last part after an ellipsis, so the line does not
/// spend its width on mount points. The home is recognised by its form, because the client does
/// not know the home directory of the session's computer.
pub fn ide_menu_folder(cwd: &str) -> String {
    let path = cwd.trim().replace('\\', "/");
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = path.split('/').collect();
    let under_home = |skip: usize| {
        let rest = parts[skip..].join("/");
        if rest.is_empty() { "~".to_string() } else { format!("~/{rest}") }
    };
    match parts.as_slice() {
        ["", "Users" | "home", _, ..] => under_home(3),
        ["", "root", ..] => under_home(2),
        [drive, "Users", _, ..] if drive.ends_with(':') => under_home(3),
        _ => match parts.last() {
            Some(last) if parts.len() > 2 => format!("\u{2026}/{last}"),
            _ => path.to_string(),
        },
    }
}

/// The line under the IDE menu's head (mockup `ideMenu` `.sdrop-h span`, `computer:~/project`):
/// the session's computer and its folder. Without a computer name (not read yet) the folder
/// alone; without a folder nothing. Review r8 found the raw folder
/// (`/Volumes/macMini/darkpyonix/darkpyonix-ember/.scrat...`) there.
/// The computer the IDE chooser's head names: the computer the server routes this session's IDE
/// to (the IDE answer's `computer_name`, e.g. a node), once that answer has arrived; before that,
/// the session's own computer. A session with no computer of its own runs on the server, but its
/// IDE may go to the default computer, so the session's name ("this server") would be wrong.
pub fn ide_menu_computer(launch: Option<&Result<crate::core::api::IdeLaunch, String>>, session_computer: Option<&str>) -> Option<String> {
    let routed = launch.and_then(|r| r.as_ref().ok()).and_then(|l| {
        let c = &l.computer;
        c.computer_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string)
    });
    routed.or_else(|| session_computer.map(str::to_string))
}

pub fn ide_menu_subtitle(computer: Option<&str>, cwd: &str) -> Option<String> {
    let folder = ide_menu_folder(cwd);
    if folder.is_empty() {
        return None;
    }
    Some(match computer.map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => format!("{c}:{folder}"),
        None => folder,
    })
}

/// The line under an IDE's name in the menu: what this client does with it.
/// The Ember editor opens its own window, VS Code opens the server's web IDE address in the
/// standalone IDE window, and Gateway gets a `jetbrains-gateway://` link through the OS
/// (`crate::app::ide::plan`).
pub fn ide_description(kind: IdeKind) -> &'static str {
    match kind {
        IdeKind::Ember => "Ember 자체 에디터 창으로 엽니다",
        IdeKind::VsCode => "그 컴퓨터의 VS Code 웹 IDE를 전용 창으로 엽니다",
        IdeKind::Gateway => "JetBrains Gateway에 열기 링크를 보냅니다",
    }
}

/// What the chooser says under the Ember entry before it is picked, when the editor server the
/// session's computer runs is not one Ember's editor supports: the editor window would only show
/// its fallback and offer VS Code. `None` when the launch is not loaded, failed, has no Ember
/// target, or reports no commit (an older server leaves it out; unknown is not unsupported, and the
/// window handles that case itself).
pub fn ember_ide_notice(launch: Option<&Result<crate::core::api::IdeLaunch, String>>) -> Option<String> {
    let commit = launch?
        .as_ref()
        .ok()?
        .target(IdeKind::Ember.key())?
        .launch
        .as_ref()?
        .ose
        .as_ref()?
        .ose_commit
        .as_deref()?;
    if crate::editor_conn::is_supported_commit(commit) {
        return None;
    }
    let short: String = commit.trim().chars().take(12).collect();
    Some(format!(
        "이 컴퓨터의 편집기 서버(Code-OSS {short})는 지원하지 않는 버전이라 VS Code에서 열기를 안내합니다."
    ))
}

/// The IDE the menu marks as current: the remembered one, else Ember's own editor, which the
/// mockup names on the button and checks in the menu before anything is chosen (`ideMenu`,
/// `on = s.ide || "ember"`; review r8: a fresh profile showed no current row).
pub fn current_ide(remembered: Option<IdeKind>) -> IdeKind {
    remembered.unwrap_or(IdeKind::Ember)
}

/// Exactly the three IDEs of D32, the remembered one first.
pub fn ide_choices(remembered: Option<IdeKind>) -> Vec<IdeChoice> {
    let platform = crate::app::mobile_ide::IdePlatform::current();
    let mut kinds: Vec<IdeKind> = IdeKind::ALL.into_iter().filter(|k| crate::app::mobile_ide::offered(platform, *k)).collect();
    if let Some(k) = remembered.filter(|k| crate::app::mobile_ide::offered(platform, *k)) {
        kinds.retain(|x| *x != k);
        kinds.insert(0, k);
    }
    kinds
        .into_iter()
        .map(|kind| IdeChoice {
            kind,
            label: ide_label(kind),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Panes and tabs (FR-L18)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneMove {
    Left,
    Right,
}

/// Swap `id` with its neighbour. False when it is at that end or not in the list.
pub fn move_pane(order: &mut [String], id: &str, dir: PaneMove) -> bool {
    let Some(i) = order.iter().position(|x| x == id) else {
        return false;
    };
    let j = match dir {
        PaneMove::Left if i > 0 => i - 1,
        PaneMove::Right if i + 1 < order.len() => i + 1,
        _ => return false,
    };
    order.swap(i, j);
    true
}

pub fn can_move(order: &[String], id: &str, dir: PaneMove) -> bool {
    match (order.iter().position(|x| x == id), dir) {
        (Some(i), PaneMove::Left) => i > 0,
        (Some(i), PaneMove::Right) => i + 1 < order.len(),
        _ => false,
    }
}

/// One tab of panes. `rows: None` shows every member of the project, `AUTO_PER_ROW` to a row;
/// the first edit pins the layout as rows, which a drag can then swap and split. The rows are
/// the layout at every width above 560 dp (FR-L18.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedPaneTab")]
pub struct PaneTab {
    pub name: String,
    #[serde(default)]
    pub rows: Option<Vec<Vec<String>>>,
}

/// A tab as the prefs file holds it. Before FR-L18.2 a tab saved one flat `members` list; it is
/// read once as rows of `AUTO_PER_ROW` and written back as `rows`. The `members` field is read
/// until the removal date in SPEC FR-L18.2 (2026-12-31).
#[derive(Deserialize)]
struct SavedPaneTab {
    name: String,
    #[serde(default)]
    rows: Option<Vec<Vec<String>>>,
    #[serde(default)]
    members: Option<Vec<String>>,
}

/// Panes to a row of an automatic tab, and of an old flat list read as rows (the two the
/// expanded layout showed before FR-L18.2).
pub const AUTO_PER_ROW: usize = 2;

impl From<SavedPaneTab> for PaneTab {
    fn from(saved: SavedPaneTab) -> PaneTab {
        let rows = saved
            .rows
            .or_else(|| saved.members.map(|m| chunk_rows(&m, AUTO_PER_ROW)));
        PaneTab { name: saved.name, rows }
    }
}

impl PaneTab {
    pub fn all(name: impl Into<String>) -> PaneTab {
        PaneTab {
            name: name.into(),
            rows: None,
        }
    }
}

fn chunk_rows(ids: &[String], per_row: usize) -> Vec<Vec<String>> {
    ids.chunks(per_row.max(1)).map(<[String]>::to_vec).collect()
}

/// Members past which an automatic tab stops fitting 3 rows and scrolls instead.
pub const AUTO_FIT_MAX: usize = crate::app::ui::pane_drag::MAX_ROWS * crate::app::ui::pane_drag::MAX_PER_ROW;

/// Panes to a row in an automatic tab above `AUTO_FIT_MAX` members: the row limit a drop holds.
pub const AUTO_SCROLL_PER_ROW: usize = crate::app::ui::pane_drag::MAX_PER_ROW;

/// The rows of an automatic tab: `AUTO_PER_ROW` to a row while that fits in the 3 rows a drop
/// can make, and past that as few to a row as keeps it at 3 rows (7 to 9 members go 3 to a row,
/// 10 to 12 go 4). Above 12 members a row still holds 4 and the rows run on; the grid then scrolls
/// (`grid_scrolls`) rather than squeezing or clipping a pane.
pub fn automatic_rows(all: &[String]) -> Vec<Vec<String>> {
    let max_rows = crate::app::ui::pane_drag::MAX_ROWS;
    let per_row = if all.len() > AUTO_FIT_MAX {
        AUTO_SCROLL_PER_ROW
    } else {
        AUTO_PER_ROW.max(all.len().div_ceil(max_rows))
    };
    chunk_rows(all, per_row)
}

/// Whether the multi view's grid scrolls: past 3 rows each row takes the fixed pane height
/// (`PANE_H`) and the grid scrolls vertically; up to 3 rows they share the height.
pub fn grid_scrolls(rows: &[Vec<String>]) -> bool {
    rows.len() > crate::app::ui::pane_drag::MAX_ROWS
}

/// The rows a tab shows now: members that still exist, in the tab's rows, with rows left empty
/// dropped. An automatic tab is laid out by `automatic_rows`.
pub fn tab_rows(tab: &PaneTab, all: &[String]) -> Vec<Vec<String>> {
    match &tab.rows {
        None => automatic_rows(all),
        Some(rows) => rows
            .iter()
            .map(|r| r.iter().filter(|id| all.contains(id)).cloned().collect::<Vec<_>>())
            .filter(|r| !r.is_empty())
            .collect(),
    }
}

/// The panes a tab shows now, row by row.
pub fn visible_panes(tab: &PaneTab, all: &[String]) -> Vec<String> {
    tab_rows(tab, all).into_iter().flatten().collect()
}

pub fn close_pane(tab: &mut PaneTab, all: &[String], id: &str) {
    let mut rows = tab_rows(tab, all);
    for r in &mut rows {
        r.retain(|x| x != id);
    }
    rows.retain(|r| !r.is_empty());
    tab.rows = Some(rows);
}

/// Adds `id` at the end: to the last row while it has room (`MAX_PER_ROW`), else in a new row.
pub fn add_pane(tab: &mut PaneTab, all: &[String], id: &str) {
    if !all.iter().any(|x| x == id) {
        return;
    }
    let mut rows = tab_rows(tab, all);
    if !rows.iter().flatten().any(|x| x == id) {
        match rows.last_mut() {
            Some(last) if last.len() < crate::app::ui::pane_drag::MAX_PER_ROW => last.push(id.to_string()),
            _ => rows.push(vec![id.to_string()]),
        }
    }
    tab.rows = Some(rows);
}

/// Swaps `id` with the pane before or after it in reading order; the rows keep their shape.
pub fn reorder_pane(tab: &mut PaneTab, all: &[String], id: &str, dir: PaneMove) -> bool {
    let rows = tab_rows(tab, all);
    let mut flat: Vec<String> = rows.iter().flatten().cloned().collect();
    if !move_pane(&mut flat, id, dir) {
        return false;
    }
    let mut it = flat.into_iter();
    let rows = rows
        .iter()
        .map(|r| it.by_ref().take(r.len()).collect())
        .collect();
    tab.rows = Some(rows);
    true
}

/// Drops `source` on `zone` of `target` in the tab's rows (FR-L18.2) and pins them.
pub fn drop_pane(
    tab: &mut PaneTab,
    all: &[String],
    source: &str,
    target: &str,
    zone: crate::app::ui::pane_drag::DropZone,
) -> Result<(), crate::app::ui::pane_drag::DropRefused> {
    let rows = tab_rows(tab, all);
    tab.rows = Some(crate::app::ui::pane_drag::apply_drop(&rows, source, target, zone)?);
    Ok(())
}

/// The tabs of one project and the selected one. Saved per project in the prefs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPanes {
    pub tabs: Vec<PaneTab>,
    #[serde(default)]
    pub active: usize,
}

impl Default for ProjectPanes {
    fn default() -> Self {
        ProjectPanes {
            tabs: vec![PaneTab::all("탭 1")],
            active: 0,
        }
    }
}

impl ProjectPanes {
    /// Repair a value read from disk: at least one tab, a valid selection.
    pub fn normalized(mut self) -> ProjectPanes {
        if self.tabs.is_empty() {
            return ProjectPanes::default();
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self
    }

    pub fn active_tab(&self) -> &PaneTab {
        &self.tabs[self.active.min(self.tabs.len() - 1)]
    }

    pub fn active_tab_mut(&mut self) -> &mut PaneTab {
        let i = self.active.min(self.tabs.len() - 1);
        &mut self.tabs[i]
    }

    /// A new tab holding the panes shown now, in their rows, selected.
    pub fn add_tab(&mut self, current: &[Vec<String>]) {
        let mut n = self.tabs.len() + 1;
        let name = loop {
            let candidate = format!("탭 {n}");
            if !self.tabs.iter().any(|t| t.name == candidate) {
                break candidate;
            }
            n += 1;
        };
        self.tabs.push(PaneTab {
            name,
            rows: Some(current.to_vec()),
        });
        self.active = self.tabs.len() - 1;
    }

    pub fn select(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
        }
    }

    /// Remove a tab; the last one stays.
    pub fn remove_tab(&mut self, i: usize) {
        if self.tabs.len() <= 1 || i >= self.tabs.len() {
            return;
        }
        self.tabs.remove(i);
        if self.active > i {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len() - 1);
    }
}

// ---------------------------------------------------------------------------------------------
// Leases
// ---------------------------------------------------------------------------------------------

/// Which sessions a view opens and closes. The client keeps one lease per open session, so a
/// view opens what it shows and is not open yet, and closes only what it opened itself and
/// no longer shows; never the session the route has open (the shell closes that one).
pub fn lease_plan(
    wanted: &[String],
    is_open: impl Fn(&str) -> bool,
    mine: &HashSet<String>,
    focus: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let mut open: Vec<String> = Vec::new();
    for id in wanted {
        if !is_open(id) && !open.contains(id) {
            open.push(id.clone());
        }
    }
    let mut close: Vec<String> = mine
        .iter()
        .filter(|id| !wanted.contains(id) && Some(id.as_str()) != focus)
        .cloned()
        .collect();
    close.sort();
    (open, close)
}

// ---------------------------------------------------------------------------------------------
// Composer chips, pane header, right panel
// ---------------------------------------------------------------------------------------------

/// The chip text of a running session, with the labels of Home's picker (FR-L15): the harness
/// label and the model's display name from the shared catalog. An existing session's model
/// cannot be changed, so the chip is read-only.
pub fn model_chip_label(agent: &str, model: Option<&str>) -> String {
    let harness = Harness::from_kind(agent);
    let name = model.filter(|m| !m.is_empty()).map(|m| {
        model_catalog()
            .into_iter()
            .find(|o| o.model == m)
            .map(|o| o.name.to_string())
            .unwrap_or_else(|| m.to_string())
    });
    // The model only, without the harness name (FR-L42).
    match (harness, name) {
        (_, Some(n)) => n,
        (Some(h), None) => default_option(h).name.to_string(),
        (None, None) => "기본 모델".to_string(),
    }
}

/// The mode a running session is in. The client only knows approve-everything (FR-A5), which
/// is bypass; every other session asks for each command.
pub fn current_mode(approve_all: bool) -> PermMode {
    if approve_all {
        PermMode::Bypass
    } else {
        PermMode::Ask
    }
}

pub fn mode_chip_label(approve_all: bool) -> &'static str {
    current_mode(approve_all).label()
}

/// Bypass is drawn selected, as Home does (FR-L16).
pub fn mode_chip_warns(approve_all: bool) -> bool {
    current_mode(approve_all).is_bypass()
}

/// The modes the harness supports (Home's list), each with whether a running session can be
/// switched to it now. Only ask and bypass can: edits-only and plan need CLI flags that are
/// set when a session starts. An unknown harness offers ask and bypass.
pub fn mode_rows(agent: &str) -> Vec<(PermMode, bool)> {
    let modes: &[PermMode] = match Harness::from_kind(agent) {
        Some(h) => modes_for(h),
        None => &[PermMode::Ask, PermMode::Bypass],
    };
    modes
        .iter()
        .map(|m| (*m, matches!(m, PermMode::Ask | PermMode::Bypass)))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneToggle {
    Conversation,
    Terminal,
}

impl PaneToggle {
    pub const ALL: [PaneToggle; 2] = [PaneToggle::Conversation, PaneToggle::Terminal];

    pub fn label(self) -> &'static str {
        match self {
            PaneToggle::Conversation => "대화",
            PaneToggle::Terminal => "터미널",
        }
    }

    /// The view the pane header's single icon button switches to (`.ph-mode`, FR-L18).
    pub fn other(self) -> PaneToggle {
        match self {
            PaneToggle::Conversation => PaneToggle::Terminal,
            PaneToggle::Terminal => PaneToggle::Conversation,
        }
    }

    /// Label of that icon button: it names the view it opens, not the current one.
    pub fn switch_label(self) -> &'static str {
        match self {
            PaneToggle::Conversation => "터미널로 보기",
            PaneToggle::Terminal => "대화로 보기",
        }
    }
}

/// The cards of the single view's right panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoCard {
    Environment,
    /// The session's 도구 접근 (FR-L38, owner 2026-11-29): its effective tool access and the sheet
    /// that sets its own level.
    Tools,
    /// The context use the harness reported (FR-L18.12).
    Context,
    /// The pull requests the session made (FR-L18.13).
    Outputs,
    /// The files changed since the session's start commit (FR-L18.14).
    Changes,
}

impl InfoCard {
    /// Only cards the server has data for (FR-L18.6), in the mockup's order.
    pub const ALL: [InfoCard; 5] =
        [InfoCard::Environment, InfoCard::Tools, InfoCard::Context, InfoCard::Outputs, InfoCard::Changes];

    pub fn label(self) -> &'static str {
        match self {
            InfoCard::Environment => "환경",
            InfoCard::Tools => "도구 접근",
            InfoCard::Context => "컨텍스트",
            InfoCard::Outputs => "결과물",
            InfoCard::Changes => "변경 사항",
        }
    }
}

/// The right panel's loading line (FR-L18.12 to FR-L18.14).
pub const PANEL_LOADING: &str = "불러오는 중입니다";
/// The right panel's failure line; the cause goes to the debug log only.
pub const PANEL_FAILED: &str = "불러오지 못했습니다";
pub const CONTEXT_NOT_REPORTED_BY_HARNESS: &str = "이 에이전트는 컨텍스트 사용량을 알려 주지 않습니다";
pub const CONTEXT_NOT_REPORTED_YET: &str = "아직 보고된 컨텍스트 사용량이 없습니다";
pub const OUTPUTS_EMPTY: &str = "아직 결과물이 없습니다";
pub const CHANGES_EMPTY: &str = "변경된 파일이 없습니다";
pub const CHANGES_NOT_REPO: &str = "git 저장소가 아닙니다";
pub const CHANGES_NO_BASE: &str = "세션 시작 시점의 커밋이 없어 비교할 수 없습니다";

/// The 컨텍스트 card (FR-L18.12), drawn only from `GET /sessions/{id}/context`.
#[derive(Debug, Clone, PartialEq)]
pub enum ContextCard {
    Loading,
    /// A line instead of figures: the harness does not report it, or has not yet.
    Note(&'static str),
    Ready { used: u64, window: u64 },
    Failed,
}

impl ContextCard {
    pub fn from_result(r: Result<crate::core::api::SessionContext, crate::core::api::ApiError>) -> Self {
        match r {
            Ok(c) => match (c.supported, c.used_tokens, c.window_tokens) {
                (true, Some(used), Some(window)) if window > 0 => ContextCard::Ready { used, window },
                (true, _, _) => ContextCard::Failed,
                (false, _, _) if c.reason.as_deref() == Some("not_reported_yet") => ContextCard::Note(CONTEXT_NOT_REPORTED_YET),
                (false, _, _) => ContextCard::Note(CONTEXT_NOT_REPORTED_BY_HARNESS),
            },
            Err(e) => {
                tracing::debug!("session context: {e}");
                ContextCard::Failed
            }
        }
    }

    /// The bar's filled fraction, 0 to 1.
    pub fn fraction(&self) -> Option<f32> {
        match self {
            ContextCard::Ready { used, window } => Some((*used as f64 / *window as f64).min(1.0) as f32),
            _ => None,
        }
    }

    /// The headline (`27.3% 사용됨`) and the figures (`27k / 200k`), as the mockup's `ctx-top`.
    pub fn lines(&self) -> Option<(String, String)> {
        let ContextCard::Ready { used, window } = self else {
            return None;
        };
        let pct = *used as f64 * 100.0 / *window as f64;
        let k = |n: u64| (n as f64 / 1000.0).round() as u64;
        let cap = if *window >= 1_000_000 { "1M".to_string() } else { format!("{}k", k(*window)) };
        Some((format!("{pct:.1}% 사용됨"), format!("{}k / {cap}", k(*used))))
    }

    /// The line drawn instead of figures, if any.
    pub fn note(&self) -> Option<&'static str> {
        match self {
            ContextCard::Loading => Some(PANEL_LOADING),
            ContextCard::Note(t) => Some(t),
            ContextCard::Failed => Some(PANEL_FAILED),
            ContextCard::Ready { .. } => None,
        }
    }
}

/// One row of the 결과물 card: `#7 title`, the state when it is known, and the page a press opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputRow {
    pub text: String,
    pub state: Option<&'static str>,
    /// `None` when the server's address is not a web page's, so the row takes no press.
    pub url: Option<String>,
}

/// The 결과물 card (FR-L18.13), drawn only from `GET /sessions/{id}/outputs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputsCard {
    Loading,
    Note(&'static str),
    Ready(Vec<OutputRow>),
}

impl OutputsCard {
    pub fn from_result(r: Result<crate::core::api::SessionOutputs, crate::core::api::ApiError>) -> Self {
        match r {
            Ok(o) if o.outputs.is_empty() => OutputsCard::Note(OUTPUTS_EMPTY),
            Ok(o) => OutputsCard::Ready(
                o.outputs
                    .into_iter()
                    .map(|pr| OutputRow {
                        text: format!("#{} {}", pr.number, pr.title),
                        state: match pr.state.as_deref() {
                            Some("open") => Some("열림"),
                            Some("closed") => Some("닫힘"),
                            Some("merged") => Some("병합됨"),
                            _ => None,
                        },
                        url: (pr.url.starts_with("https://") || pr.url.starts_with("http://")).then_some(pr.url),
                    })
                    .collect(),
            ),
            Err(e) => {
                tracing::debug!("session outputs: {e}");
                OutputsCard::Note(PANEL_FAILED)
            }
        }
    }

    /// The header's number of rows; none while it is not known.
    pub fn count(&self) -> Option<usize> {
        match self {
            OutputsCard::Ready(rows) => Some(rows.len()),
            OutputsCard::Note(OUTPUTS_EMPTY) => Some(0),
            _ => None,
        }
    }
}

/// One row of the 변경 사항 card: the path and `+a -d`, empty for a file without counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    pub path: String,
    pub counts: Option<(u64, u64)>,
}

/// The 변경 사항 card (FR-L18.14), drawn only from `GET /sessions/{id}/changes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesCard {
    Loading,
    Note(&'static str),
    Ready { rows: Vec<ChangeRow>, additions: u64, deletions: u64 },
}

impl ChangesCard {
    pub fn from_result(r: Result<crate::core::api::SessionChanges, crate::core::api::ApiError>) -> Self {
        match r {
            Ok(c) if c.files.is_empty() => ChangesCard::Note(CHANGES_EMPTY),
            Ok(c) => ChangesCard::Ready {
                rows: c
                    .files
                    .into_iter()
                    .map(|f| ChangeRow { counts: f.additions.zip(f.deletions), path: f.path })
                    .collect(),
                additions: c.additions,
                deletions: c.deletions,
            },
            Err(e) if e.code() == Some("not_a_repo") => ChangesCard::Note(CHANGES_NOT_REPO),
            Err(e) if matches!(e.code(), Some("no_start_commit" | "start_commit_gone")) => ChangesCard::Note(CHANGES_NO_BASE),
            Err(e) => {
                tracing::debug!("session changes: {e}");
                ChangesCard::Note(PANEL_FAILED)
            }
        }
    }

    /// The header's totals (`+12 -3`), only for a list.
    pub fn totals(&self) -> Option<(String, String)> {
        match self {
            ChangesCard::Ready { additions, deletions, .. } => Some((format!("+{additions}"), format!("-{deletions}"))),
            _ => None,
        }
    }
}

/// Label and value rows of the environment card, from what the client knows.
/// The branch checked out in a session's own folder, as the 환경 card shows it (FR-L18.3). It is
/// read with `git/status?session=<id>`, so a member in its own worktree shows its own branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionBranch {
    Loading,
    Ready(String),
    /// The session's folder is not a git repository (the relay answered 404).
    NotRepo,
    /// Any other failure; the screen shows a fixed sentence, never the error.
    Failed,
}

impl SessionBranch {
    pub fn from_result(r: Result<String, crate::core::api::ApiError>) -> Self {
        match r {
            Ok(b) => SessionBranch::Ready(b),
            Err(e) if e.status() == Some(404) => SessionBranch::NotRepo,
            Err(e) => {
                tracing::debug!("session branch: {e}");
                SessionBranch::Failed
            }
        }
    }

    pub fn text(&self) -> String {
        match self {
            SessionBranch::Loading => COMPUTER_LOADING.to_string(),
            SessionBranch::Ready(b) => b.clone(),
            SessionBranch::NotRepo => BRANCH_NOT_REPO.to_string(),
            SessionBranch::Failed => BRANCH_FAILED.to_string(),
        }
    }
}

/// The 저장소 row: the project record's `repository` (FR-L26), or a line saying it is not set.
pub fn repository_text(repository: Option<&str>) -> String {
    match repository.map(str::trim) {
        Some(r) if !r.is_empty() => r.to_string(),
        _ => REPO_UNSET.to_string(),
    }
}

pub fn environment_rows(
    rec: &SessionRecord,
    computer: Option<&str>,
    approve_all: bool,
    repository: Option<&str>,
    branch: &SessionBranch,
) -> Vec<(&'static str, String)> {
    vec![
        (
            "컴퓨터",
            computer
                .map(String::from)
                .unwrap_or_else(|| COMPUTER_LOADING.to_string()),
        ),
        ("하네스", rec.agent_display()),
        (
            "모델",
            rec.model
                .clone()
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "기본 모델".to_string()),
        ),
        ("권한 모드", mode_chip_label(approve_all).to_string()),
        ("프로젝트", display_name(&rec.project)),
        ("작업 폴더", rec.cwd.clone()),
        ("저장소", repository_text(repository)),
        ("브랜치", branch.text()),
    ]
}

// ---------------------------------------------------------------------------------------------
// Status view cards (FR-L18, #324, #349)
// ---------------------------------------------------------------------------------------------

/// The 오늘 토큰 tile: (value, sub line), today's tokens of the project on the UTC day (FR-U7,
/// #332). Loading, failed and nothing-reported each say so; the cost is unknown, so no dollar
/// figure is shown. In demo mode the load holds sample numbers from `demo.rs`.
pub fn token_tile(load: &crate::app::ui::usage::Load<crate::core::api::UsageSummary>, today: &str) -> (String, String) {
    let t = crate::app::ui::usage::today_tile(load, today);
    (t.value, t.sub)
}

/// Card titles and empty states, in grid order.
pub const PR_CARD_TITLE: &str = PR_TITLE;
pub const SUBAGENT_CARD_TITLE: &str = SUBAGENT_TITLE;
pub const LOAD_CARD_TITLE: &str = LOAD_TITLE;
pub const SUBAGENT_EMPTY: &str = "서브 에이전트가 없습니다";
pub const TOKENS_CAPTION: &str = "팀원별 오늘 토큰";
pub const COMPUTERS_CAPTION: &str = "컴퓨터";
pub const TOKENS_EMPTY: &str = NONE_YET;
pub const COMPUTERS_EMPTY: &str = "컴퓨터가 없습니다";

/// The CI state of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiState {
    Pass,
    Fail,
    Run,
    /// The pull request has no checks.
    None,
}

/// The colour family of a pill, without the toolkit type so the model stays pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Green,
    Red,
    Blue,
    Orange,
    Sky,
    Grey,
}

impl CiState {
    /// From the FR-G8 checks summary: any failed, else any pending, else any passed.
    pub fn from_checks(passed: u32, failed: u32, pending: u32) -> Self {
        if failed > 0 {
            CiState::Fail
        } else if pending > 0 {
            CiState::Run
        } else if passed > 0 {
            CiState::Pass
        } else {
            CiState::None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CiState::Pass => "CI 통과",
            CiState::Fail => "CI 실패",
            CiState::Run => "CI 실행 중",
            CiState::None => "CI 없음",
        }
    }

    pub fn tone(self) -> StatusTone {
        match self {
            CiState::Pass => StatusTone::Green,
            CiState::Fail => StatusTone::Red,
            CiState::Run => StatusTone::Blue,
            CiState::None => StatusTone::Grey,
        }
    }
}

/// One pull request row of the PR과 CI card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRow {
    pub num: u64,
    pub title: String,
    /// The author's GitHub login; `None` when `gh` gave none.
    pub author: Option<String>,
    pub branch: String,
    pub ci: CiState,
    pub review: String,
}

impl PrRow {
    /// `#num title`.
    pub fn headline(&self) -> String {
        format!("#{} {}", self.num, self.title)
    }

    /// `<author> · <branch>`, or the branch alone.
    pub fn sub_line(&self) -> String {
        match &self.author {
            Some(m) => format!("{m} \u{00b7} {}", self.branch),
            None => self.branch.clone(),
        }
    }
}

/// A row of the PR과 CI card from one pull request of `git/prs` (FR-L18.4, FR-G8).
pub fn pr_row(pr: &crate::core::api::GitPr) -> PrRow {
    PrRow {
        num: pr.number,
        title: pr.title.clone(),
        author: Some(pr.author.trim().to_string()).filter(|a| !a.is_empty()),
        branch: pr.head.clone(),
        ci: CiState::from_checks(pr.checks.passed, pr.checks.failed, pr.checks.pending),
        review: crate::app::ui::vcs::pr_review_text(pr.review).to_string(),
    }
}

/// What the PR과 CI card shows (FR-L18.4): the project's open pull requests as the server read
/// them with the computer's own `gh`, while loading, or the failure line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PrList {
    #[default]
    Loading,
    Ready(Vec<PrRow>),
    Failed(String),
}

impl PrList {
    pub fn from_result(r: Result<crate::core::api::GitPrs, crate::core::api::ApiError>) -> Self {
        match r {
            Ok(list) => PrList::Ready(list.prs.iter().map(pr_row).collect()),
            Err(e) => PrList::Failed(crate::app::ui::vcs::failure_text("풀 리퀘스트 목록을 확인", &e)),
        }
    }

    /// After a refresh: the new answer, except that a failed refresh keeps rows already read.
    pub fn settle(&self, new: PrList) -> PrList {
        match (self, new) {
            (PrList::Ready(_), PrList::Failed(e)) => {
                tracing::debug!("pull request refresh failed: {e}");
                self.clone()
            }
            (_, n) => n,
        }
    }

    pub fn rows(&self) -> &[PrRow] {
        match self {
            PrList::Ready(rows) => rows,
            _ => &[],
        }
    }

    /// The line the card shows instead of rows; `None` when there are rows.
    pub fn empty_text(&self) -> Option<String> {
        match self {
            PrList::Loading => Some(PR_LOADING.to_string()),
            PrList::Ready(rows) if rows.is_empty() => Some(PR_NONE_OPEN.to_string()),
            PrList::Ready(_) => None,
            PrList::Failed(t) => Some(t.clone()),
        }
    }
}

/// The count pill text of the PR card header.
pub fn pr_count_text(rows: &[PrRow]) -> String {
    rows.len().to_string()
}

/// The state of a sub-agent thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStatus {
    Run,
    Wait,
    Done,
    Fail,
    Unknown,
}

impl NodeStatus {
    /// The colour of the status marker.
    pub fn dot_tone(self) -> Option<StatusTone> {
        match self {
            NodeStatus::Run => Some(StatusTone::Blue),
            NodeStatus::Wait => Some(StatusTone::Orange),
            NodeStatus::Done => Some(StatusTone::Green),
            NodeStatus::Fail => Some(StatusTone::Red),
            NodeStatus::Unknown => None,
        }
    }

    /// The status as text, so the marker's colour is not the only carrier (FR-L18).
    pub fn label(self) -> &'static str {
        match self {
            NodeStatus::Run => "실행 중",
            NodeStatus::Wait => "대기",
            NodeStatus::Done => "완료",
            NodeStatus::Fail => "실패",
            NodeStatus::Unknown => "",
        }
    }
}

/// Side padding of the status page: 12 dp up to 560 dp, 20 dp above.
pub fn status_page_pad(width_dp: f32) -> f32 {
    if width_dp <= 560.0 { 12.0 } else { 20.0 }
}

/// Columns of the status cards grid: three from 1280 dp, two from 900 dp, one below.
pub fn status_grid_columns(width_dp: f32) -> usize {
    if width_dp >= 1280.0 {
        3
    } else if width_dp >= 900.0 {
        2
    } else {
        1
    }
}

/// Width of one status card when the grid has `columns` columns and `gap` between them: the
/// whole page row (window minus both paddings) shared equally, as the stat tiles do.
pub fn status_card_width(window_dp: f32, columns: usize, gap: f32) -> f32 {
    let row = window_dp - 2.0 * status_page_pad(window_dp);
    let n = columns.max(1) as f32;
    (row - gap * (n - 1.0)) / n
}

/// One node of the sub-agent tree: a team member that has threads (`member` set), or a thread.
#[derive(Debug, Clone, PartialEq)]
pub struct SubNode {
    pub name: String,
    pub task: String,
    pub status: NodeStatus,
    pub member: Option<Member>,
    pub children: Vec<SubNode>,
}

impl SubNode {
    pub fn depth(&self) -> usize {
        1 + self.children.iter().map(SubNode::depth).max().unwrap_or(0)
    }
}

/// A thread's status from the harness's word (FR-S16): running or pending runs, completed is
/// done, failed fails; anything else (stopped, killed) is shown without a colour.
pub fn thread_status(status: &str) -> NodeStatus {
    match status {
        "running" | "pending" => NodeStatus::Run,
        "completed" => NodeStatus::Done,
        "failed" => NodeStatus::Fail,
        _ => NodeStatus::Unknown,
    }
}

/// The sub-agent tree (FR-S16): each member whose session reported threads, with its threads
/// under it (the server gives no nesting below a member). A member without threads is not listed.
pub fn subagent_tree(
    members: &[Member],
    loads: &std::collections::HashMap<String, crate::app::ui::usage::Load<crate::core::api::SubAgents>>,
) -> Vec<SubNode> {
    use crate::app::ui::usage::Load;
    members
        .iter()
        .filter_map(|m| {
            let Some(Load::Ready(s)) = loads.get(&m.session_id) else { return None };
            if s.threads.is_empty() {
                return None;
            }
            let children = s
                .threads
                .iter()
                .map(|t| SubNode {
                    name: t.agent_type.clone().unwrap_or_else(|| "sub-agent".into()),
                    task: t.description.clone().unwrap_or_default(),
                    status: thread_status(&t.status),
                    member: None,
                    children: Vec::new(),
                })
                .collect();
            Some(SubNode { name: m.name.clone(), task: m.task.clone(), status: NodeStatus::Run, member: Some(m.clone()), children })
        })
        .collect()
}

/// Shown when the tree is empty and no member's harness reports sub-agents (FR-S16).
pub const SUBAGENT_UNSUPPORTED: &str = "이 팀원들의 하네스는 서브 에이전트를 알려주지 않습니다";

/// What the sub-agent card says when [`subagent_tree`] is empty: still loading, failed, no
/// harness that reports them, or none.
pub fn subagent_empty_text(
    members: &[Member],
    loads: &std::collections::HashMap<String, crate::app::ui::usage::Load<crate::core::api::SubAgents>>,
) -> &'static str {
    use crate::app::ui::usage::Load;
    let got: Vec<Option<&Load<crate::core::api::SubAgents>>> = members.iter().map(|m| loads.get(&m.session_id)).collect();
    if got.iter().any(|l| matches!(l, Some(Load::Ready(s)) if s.supported)) {
        SUBAGENT_EMPTY
    } else if got.iter().any(|l| matches!(l, None | Some(Load::Loading))) {
        "불러오는 중입니다"
    } else if got.iter().any(|l| matches!(l, Some(Load::Failed(_)))) {
        "불러오지 못했습니다"
    } else if members.is_empty() {
        SUBAGENT_EMPTY
    } else {
        SUBAGENT_UNSUPPORTED
    }
}

/// The vendor of a harness, as the mockup's `vendorOf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Claude,
    Codex,
    Gemini,
}

pub fn vendor_of(agent: &str) -> Vendor {
    let a = agent.to_lowercase();
    if a.contains("codex") {
        Vendor::Codex
    } else if a.contains("gemini") {
        Vendor::Gemini
    } else {
        Vendor::Claude
    }
}

/// The bar colour of a vendor: claude orange, codex blue, gemini sky (`--v-*`).
pub fn vendor_accent(agent: &str) -> StatusTone {
    match vendor_of(agent) {
        Vendor::Claude => StatusTone::Orange,
        Vendor::Codex => StatusTone::Blue,
        Vendor::Gemini => StatusTone::Sky,
    }
}

/// One member row of the token block.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenRow {
    pub member: Member,
    /// Tokens the member's harness reported today (UTC day), input and output together.
    pub tokens: u64,
}

/// The 팀원별 오늘 토큰 rows (FR-U7): every member of the project whose harness reported tokens
/// today, from the day summary's `by_session` (`GET /api/usage/summary?day=&project=`), biggest
/// first. A member that reported nothing today is left out rather than drawn as 0, because no
/// report is unknown, not none used. Nothing while the summary loads or after it failed.
pub fn token_rows(
    load: &crate::app::ui::usage::Load<crate::core::api::UsageSummary>,
    today: &str,
    members: &[Member],
) -> Vec<TokenRow> {
    use crate::app::ui::usage::Load;
    let Load::Ready(summary) = load else {
        return Vec::new();
    };
    let Some(day) = summary.days.iter().find(|d| d.day == today) else {
        return Vec::new();
    };
    let mut rows: Vec<TokenRow> = members
        .iter()
        .filter_map(|m| {
            let r = day.by_session.iter().find(|r| r.session_id == m.session_id && r.turns > 0)?;
            Some(TokenRow { member: m.clone(), tokens: r.total_tokens })
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.tokens));
    rows
}

/// What the token block says when [`token_rows`] is empty: still loading, failed, or no member
/// reported tokens today.
pub fn tokens_empty_text(load: &crate::app::ui::usage::Load<crate::core::api::UsageSummary>) -> &'static str {
    use crate::app::ui::usage::{Load, FAILED, LOADING};
    match load {
        Load::Loading => LOADING,
        Load::Failed(_) => FAILED,
        Load::Ready(_) => TOKENS_EMPTY,
    }
}

/// The caption over the token block: "today" is the UTC day, and the demo's figures are marked
/// as samples.
pub fn tokens_caption(demo: bool) -> String {
    use crate::app::ui::usage::UTC_NOTE;
    if demo {
        format!("{TOKENS_CAPTION} ({UTC_NOTE} · 예시)")
    } else {
        format!("{TOKENS_CAPTION} ({UTC_NOTE})")
    }
}

/// The bar fill width in percent, relative to the biggest value; 0 when there is none.
pub fn token_width_pct(tokens: u64, max: u64) -> f32 {
    if max == 0 { 0.0 } else { (tokens.min(max) as f64 / max as f64 * 100.0) as f32 }
}

/// The text at the right of a token row: "360.0K", "1.2M", or the plain count below 1000.
pub fn token_value_text(tokens: u64) -> String {
    crate::app::ui::usage::format_compact(tokens)
}

/// One computer row of the 컴퓨터 block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerRow {
    pub name: String,
    pub ip: Option<String>,
    pub online: bool,
    /// CPU load in percent from the server's load read (FR-X7a); `None` before it answers or
    /// when the node does not report it.
    pub cpu: Option<u8>,
    /// Running members of the project whose session runs on it (FR-X7b).
    pub running: Option<u32>,
}

/// The computers assigned to `project`, with each one's CPU load (FR-X7a) and the project's
/// running members placed on it (`running`, by computer id, FR-X7b).
pub fn computer_rows(
    computers: &[crate::core::state::Computer],
    project: &str,
    load: &crate::app::ui::usage::Load<Vec<crate::core::api::ComputerLoad>>,
    running: &std::collections::HashMap<String, u32>,
) -> Vec<ComputerRow> {
    use crate::app::ui::usage::Load;
    use crate::core::state::Reachability;
    computers
        .iter()
        .filter(|c| c.projects.iter().any(|p| p == project))
        .map(|c| {
            let online = c.reachability == Reachability::Online;
            let cpu = match load {
                Load::Ready(rows) => rows
                    .iter()
                    .find(|l| l.computer_id == c.id && l.reachable)
                    .and_then(|l| l.cpu_percent)
                    .filter(|v| v.is_finite())
                    .map(|v| v.round().clamp(0.0, 100.0) as u8),
                _ => None,
            };
            ComputerRow {
                name: c.name.clone(),
                ip: None,
                online,
                cpu: if online { cpu } else { None },
                running: online.then(|| running.get(&c.id).copied().unwrap_or(0)),
            }
        })
        .collect()
}

/// The project's running members per computer id (FR-X7b), for [`computer_rows`].
pub fn running_by_computer(state: &crate::core::State, members: &[Member]) -> std::collections::HashMap<String, u32> {
    let mut out = std::collections::HashMap::new();
    for m in members.iter().filter(|m| m.status == LauncherStatus::Running) {
        *out.entry(state.session_computer(&m.session_id).to_string()).or_insert(0) += 1;
    }
    out
}

/// The fill colour of a computer's bar: orange above 75 percent, else green.
pub fn cpu_fill_tone(cpu: u8) -> StatusTone {
    if cpu > 75 { StatusTone::Orange } else { StatusTone::Green }
}

/// The bar fill in percent: 0 when offline or without a metric.
pub fn computer_fill_pct(c: &ComputerRow) -> f32 {
    match (c.online, c.cpu) {
        (true, Some(p)) => p.min(100) as f32,
        _ => 0.0,
    }
}

/// The text at the right of a computer row. Never a number without a metric.
pub fn computer_value_text(c: &ComputerRow) -> String {
    if !c.online {
        return "오프라인".to_string();
    }
    match (c.cpu, c.running) {
        (Some(p), Some(n)) if n > 0 => format!("{p}% \u{00b7} {n}실행"),
        (Some(p), _) => format!("{p}%"),
        (None, Some(n)) if n > 0 => format!("온라인 \u{00b7} {n}실행"),
        _ => "온라인".to_string(),
    }
}

/// The real session counts of the 부하 card (not in the mockup, kept because they are real).
pub fn session_count_rows(members: &[Member]) -> Vec<String> {
    if members.is_empty() {
        return Vec::new();
    }
    let n = |s: LauncherStatus| members.iter().filter(|m| m.status == s).count();
    vec![
        format!("실행 중 세션 {}개", n(LauncherStatus::Running)),
        format!("승인 대기 세션 {}개", n(LauncherStatus::WaitingForApproval)),
    ]
}

/// Whether the session screen is a full-screen detail view: the 싱글 view of a member at phone
/// width (`session.js` setView adds `view-detail` below 560 px), which hides the phone tab bar
/// and the top-right menu (FR-L28, #885).
pub fn is_detail_view(width_dp: f32, view: SessionView, has_member: bool) -> bool {
    width_dp <= 560.0 && view == SessionView::Single && has_member
}

/// What the session screen does with the shell's shared detail flag on a composition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailSync {
    /// The flag already says what the screen shows.
    Keep,
    /// Set the flag to this value (the screen entered or left its detail view).
    Write(bool),
    /// The screen had set the flag and something else cleared it (the system back, which
    /// takes `BackStep::CloseDetail`): leave the 싱글 view, as the mockup's back does.
    Back,
}

/// `want`: whether the screen shows its detail view now; `wrote`: the value the screen last
/// wrote or saw; `now`: the flag's value.
pub fn detail_sync(want: bool, wrote: bool, now: bool) -> DetailSync {
    if now == want {
        DetailSync::Keep
    } else if want && wrote && !now {
        DetailSync::Back
    } else {
        DetailSync::Write(want)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fr_l28_session_single_view_at_phone_width_is_a_detail_view() {
        use super::{is_detail_view, SessionView};
        assert!(is_detail_view(390.0, SessionView::Single, true));
        assert!(is_detail_view(560.0, SessionView::Single, true));
        assert!(!is_detail_view(561.0, SessionView::Single, true));
        assert!(!is_detail_view(1440.0, SessionView::Single, true));
        assert!(!is_detail_view(390.0, SessionView::Multi, true));
        assert!(!is_detail_view(390.0, SessionView::Status, true));
        assert!(!is_detail_view(390.0, SessionView::Single, false), "no member: nothing to go back from");
    }

    #[test]
    fn fr_l28_session_detail_flag_follows_the_view_and_the_system_back() {
        use super::{detail_sync, DetailSync};
        // Entering the 싱글 view at 390 sets the flag; leaving it clears it.
        assert_eq!(detail_sync(true, false, false), DetailSync::Write(true));
        assert_eq!(detail_sync(false, true, true), DetailSync::Write(false));
        // Nothing to do when the flag already agrees.
        assert_eq!(detail_sync(true, true, true), DetailSync::Keep);
        assert_eq!(detail_sync(false, false, false), DetailSync::Keep);
        // The system back cleared the flag the screen had set: go back to the list view.
        assert_eq!(detail_sync(true, true, false), DetailSync::Back);
        // A flag left by another screen (a room) is cleared, not taken as a back.
        assert_eq!(detail_sync(false, false, true), DetailSync::Write(false));
    }

    #[test]
    fn fr_l18_2_saved_rows_show_above_560_and_the_strip_at_phone_width() {
        assert!(!super::multi_view_paged(600.0));
        assert!(!super::multi_view_paged(561.0));
        assert!(super::multi_view_paged(560.0));
        assert!(super::multi_view_paged(390.0));
        assert!(!super::multi_view_paged(1024.0));
        // Before any report the width is 0: the strip.
        assert!(super::multi_view_paged(0.0));
    }

    #[test]
    fn fr_l18_swipe_pane_slot_is_the_whole_strip_width() {
        // compose-rust#547: the strip snaps to each slot's start, so a slot as wide as the strip
        // shows exactly one pane and nothing of the next one peeks in.
        for w in [0.0_f32, 360.0, 390.0, 560.0] {
            let window = if w > 0.0 { w } else { 390.0 };
            let column = window - 2.0 * super::SWIPE_COLUMN_PAD;
            assert_eq!(super::swipe_pane_width(w), column, "slot at {w}");
        }
        assert_eq!(super::swipe_pane_width(390.0), 374.0);
        assert_eq!(super::swipe_pane_width(100.0), 120.0);
        assert!(!include_str!("session.rs").contains(concat!("SWIPE_", "PEEK")));
    }

    use super::*;
    use crate::app::ide::IdeKind;
    use crate::app::ui::project::{Member, ProjectBox};
    use crate::core::LauncherStatus;

    fn member(id: &str, status: LauncherStatus, leader: bool, at: i64) -> Member {
        Member {
            session_id: id.into(),
            name: format!("m-{id}"),
            task: format!("task {id}"),
            agent: "claude-code".into(),
            status,
            leader,
            updated_at: at,
        }
    }

    fn project(id: &str, members: Vec<Member>) -> ProjectBox {
        ProjectBox {
            id: id.into(),
            name: id.into(),
            members,
            running: 0,
            waiting: 0,
            computers: vec![],
            top: None,
            repo: None,
            branch: None,
        }
    }

    fn ids(v: &[Member]) -> Vec<&str> {
        v.iter().map(|m| m.session_id.as_str()).collect()
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // ---- FR-L18: views -----------------------------------------------------------------------

    #[test]
    fn fr_l18_view_switcher_has_multi_single_status() {
        let labels: Vec<_> = SessionView::ALL.iter().map(|v| v.label()).collect();
        assert_eq!(labels, ["멀티", "싱글", "상태"]);
        for v in SessionView::ALL {
            assert_eq!(SessionView::from_key(v.key()), Some(v));
        }
        assert_eq!(SessionView::from_key("nope"), None);
    }

    #[test]
    fn fr_l18_unknown_or_missing_saved_view_falls_back_to_multi() {
        assert_eq!(view_from_saved(None), SessionView::Multi);
        assert_eq!(view_from_saved(Some("bogus")), SessionView::Multi);
        assert_eq!(view_from_saved(Some("status")), SessionView::Status);
    }

    #[test]
    fn fr_l18_view_and_pane_tabs_survive_a_restart() {
        use crate::app::prefs::{Prefs, load, save};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.json");
        let mut p = Prefs {
            session_view: Some(SessionView::Single.key().to_string()),
            ..Default::default()
        };
        let mut panes = ProjectPanes::default();
        panes.add_tab(&[strings(&["a", "b"])]);
        panes.select(1);
        p.panes.insert("ember".into(), panes.clone());
        save(&path, &p).unwrap();
        let back = load(&path);
        assert_eq!(
            view_from_saved(back.session_view.as_deref()),
            SessionView::Single
        );
        assert_eq!(back.panes.get("ember"), Some(&panes));
        // An older prefs file has neither.
        std::fs::write(&path, br#"{"format":1}"#).unwrap();
        let old = load(&path);
        assert!(old.session_view.is_none() && old.panes.is_empty());
    }

    #[test]
    fn fr_l18_2_automatic_tab_rows_are_two_to_a_row() {
        let t = PaneTab::all("탭");
        let all = strings(&["a", "b", "c", "d", "e"]);
        assert_eq!(tab_rows(&t, &all), vec![strings(&["a", "b"]), strings(&["c", "d"]), strings(&["e"])]);
        assert_eq!(tab_rows(&t, &[]), Vec::<Vec<String>>::new());
        assert_eq!(AUTO_PER_ROW, 2, "no window width changes it");
    }

    #[test]
    fn fr_l18_2_automatic_tab_caps_at_three_rows_from_five_to_nine_members() {
        let t = PaneTab::all("탭");
        let ids = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
        let shape = |n: usize| -> Vec<usize> { tab_rows(&t, &strings(&ids[..n])).iter().map(Vec::len).collect() };
        assert_eq!(shape(5), vec![2, 2, 1]);
        assert_eq!(shape(6), vec![2, 2, 2]);
        assert_eq!(shape(7), vec![3, 3, 1]);
        assert_eq!(shape(8), vec![3, 3, 2]);
        assert_eq!(shape(9), vec![3, 3, 3]);
        for n in 5..=9 {
            let rows = tab_rows(&t, &strings(&ids[..n]));
            assert!(rows.len() <= crate::app::ui::pane_drag::MAX_ROWS, "{n} members");
            assert_eq!(rows.concat(), strings(&ids[..n]), "every member, in order");
        }
    }

    #[test]
    fn fr_l18_2_automatic_tab_above_twelve_keeps_four_to_a_row_and_scrolls() {
        let t = PaneTab::all("탭");
        let ids: Vec<String> = (0..30).map(|i| format!("m{i}")).collect();
        // 12 still fits 3 rows, 4 to a row, and does not scroll.
        let twelve = tab_rows(&t, &ids[..12]);
        assert_eq!(twelve.iter().map(Vec::len).collect::<Vec<_>>(), vec![4, 4, 4]);
        assert!(!grid_scrolls(&twelve));
        for (n, shape) in [(13, vec![4, 4, 4, 1]), (30, vec![4, 4, 4, 4, 4, 4, 4, 2])] {
            let rows = tab_rows(&t, &ids[..n]);
            assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), shape, "{n} members");
            // Nothing is dropped or reordered, and no row is wider than a drop allows.
            assert_eq!(rows.concat(), ids[..n].to_vec(), "{n} members");
            assert_eq!(AUTO_SCROLL_PER_ROW, 4);
            assert!(rows.iter().all(|r| r.len() <= crate::app::ui::pane_drag::MAX_PER_ROW), "{n} members");
            // The grid scrolls, so every row keeps the full pane height instead of sharing it.
            assert!(grid_scrolls(&rows), "{n} members");
            let rects = crate::app::ui::pane_drag::grid_rects(
                &rows,
                900.0,
                crate::app::ui::pane_drag::RowHeight::Fixed(PANE_H),
                8.0,
            );
            assert_eq!(rects.len(), n, "{n} members: every pane is laid out");
            assert!(rects.iter().all(|(_, r)| r.h == PANE_H && r.w > 0.0), "{n} members: none shrunk");
        }
    }

    #[test]
    fn fr_l18_paging_stops_at_both_ends() {
        assert_eq!(page_step(0, 3, false), 0);
        assert_eq!(page_step(0, 3, true), 1);
        assert_eq!(page_step(2, 3, true), 2);
        assert_eq!(
            page_step(5, 3, false),
            1,
            "an out-of-range page is clamped first"
        );
        assert_eq!(page_step(0, 0, true), 0);
    }

    #[test]
    fn fr_l_toolbar_folds_in_stages_so_ide_open_stays_visible() {
        let level = |w: f32| toolbar_fold_level(toolbar_width(w, w >= 840.0));
        assert_eq!(level(800.0), 3);
        assert_eq!(level(1000.0), 3);
        assert_eq!(level(1200.0), 2);
        assert_eq!(level(1500.0), 0);
        assert_eq!(toolbar_width(1200.0, true), 864.0);
    }

    #[test]
    fn view_chips_get_their_own_row_at_phone_width() {
        assert!(view_chips_below(390.0));
        assert!(view_chips_below(560.0));
        assert!(!view_chips_below(768.0));
    }

    #[test]
    fn fr_l18_drawer_width_is_86_percent_capped_at_300_then_290() {
        assert_eq!(drawer_width(0.0), 300.0);
        assert_eq!(drawer_width(300.0), 300.0 * 0.86);
        assert_eq!(drawer_width(360.0), 300.0);
        assert_eq!(drawer_width(390.0), 300.0);
        assert_eq!(drawer_width(560.0), 300.0);
        assert_eq!(drawer_width(561.0), 290.0);
        assert_eq!(drawer_width(900.0), 290.0);
    }

    #[test]
    fn fr_l18_drawer_is_an_overlay_unless_the_list_is_a_column() {
        assert!(drawer_is_overlay(390.0));
        assert!(drawer_is_overlay(561.0));
        assert!(drawer_is_overlay(900.0));
        assert!(!drawer_is_overlay(901.0));
    }

    #[test]
    fn fr_l18_drawer_open_effective_resets_when_the_list_is_a_column() {
        assert!(drawer_open_effective(false, true));
        assert!(!drawer_open_effective(false, false));
        assert!(!drawer_open_effective(true, true));
        assert!(!drawer_open_effective(true, false));
    }

    #[test]
    fn fr_l18_side_list_is_a_drawer_to_560_a_rail_to_900_and_a_column_above() {
        for w in [0.0, 390.0, 560.0] {
            assert_eq!(side_list_mode(w, false), SideListMode::Drawer, "{w}");
            assert_eq!(side_list_mode(w, true), SideListMode::Drawer, "{w}");
        }
        for w in [561.0, 600.0, 840.0, 900.0] {
            assert_eq!(side_list_mode(w, false), SideListMode::Rail, "{w}");
        }
        for w in [901.0, 1024.0, 1440.0] {
            assert_eq!(side_list_mode(w, false), SideListMode::Column, "{w}");
            assert_eq!(side_list_mode(w, true), SideListMode::Rail, "collapsed at {w}");
        }
    }

    // ---- FR-L18, FR-L24: member grouping and order -------------------------------------------

    #[test]
    fn fr_l18_side_list_groups_by_project_current_first_leader_first() {
        let boxes = vec![
            project("a", vec![member("a1", LauncherStatus::Running, false, 5)]),
            project(
                "b",
                vec![
                    member("b1", LauncherStatus::WaitingForApproval, false, 9),
                    member("b2", LauncherStatus::Idle, true, 1),
                ],
            ),
        ];
        let s = side_sections(&boxes, "b", "");
        assert_eq!(
            s.iter().map(|x| x.project.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        // The leader comes first even though another member is waiting for approval.
        assert_eq!(ids(&s[0].members), ["b2", "b1"]);
        assert!(s[0].members[0].leader);
    }

    #[test]
    fn fr_l24_default_project_has_no_leader_first_rule_to_apply() {
        let boxes = vec![project(
            "unsorted",
            vec![
                member("u1", LauncherStatus::Idle, false, 1),
                member("u2", LauncherStatus::Running, false, 2),
            ],
        )];
        let s = side_sections(&boxes, "unsorted", "");
        assert_eq!(s[0].name, "기본 프로젝트");
        assert_eq!(ids(&s[0].members), ["u1", "u2"], "the given order is kept");
    }

    #[test]
    fn fr_l18_session_search_matches_member_task_harness_or_project() {
        let boxes = vec![
            project("alpha", vec![member("a1", LauncherStatus::Idle, false, 1)]),
            project(
                "beta",
                vec![
                    member("b1", LauncherStatus::Idle, false, 1),
                    member("b2", LauncherStatus::Idle, false, 2),
                ],
            ),
        ];
        let by_task = side_sections(&boxes, "alpha", "task b2");
        assert_eq!(by_task.len(), 1);
        assert_eq!(ids(&by_task[0].members), ["b2"]);
        // A project name match keeps the whole section.
        let by_project = side_sections(&boxes, "alpha", "BETA");
        assert_eq!(by_project.len(), 1);
        assert_eq!(by_project[0].members.len(), 2);
        assert!(side_sections(&boxes, "alpha", "zzz").is_empty());
    }

    #[test]
    fn fr_l18_project_resolves_from_focus_then_choice_then_first() {
        let boxes = vec![project("a", vec![]), project("b", vec![])];
        assert_eq!(
            resolve_project(Some("b"), Some("a"), &boxes).as_deref(),
            Some("b")
        );
        assert_eq!(
            resolve_project(None, Some("b"), &boxes).as_deref(),
            Some("b")
        );
        assert_eq!(
            resolve_project(None, Some("gone"), &boxes).as_deref(),
            Some("a")
        );
        assert_eq!(resolve_project(None, None, &boxes).as_deref(), Some("a"));
        assert_eq!(resolve_project(None, None, &[]), None);
    }

    #[test]
    fn fr_l18_single_view_target_is_focus_then_leader_then_first() {
        let ms = vec![
            member("x", LauncherStatus::Idle, false, 1),
            member("l", LauncherStatus::Idle, true, 1),
        ];
        assert_eq!(single_target(&ms, Some("x")).as_deref(), Some("x"));
        assert_eq!(single_target(&ms, Some("elsewhere")).as_deref(), Some("l"));
        assert_eq!(single_target(&ms, None).as_deref(), Some("l"));
        assert_eq!(single_target(&ms[..1], None).as_deref(), Some("x"));
        assert_eq!(single_target(&[], None), None);
    }

    // ---- FR-L18: kanban ----------------------------------------------------------------------

    #[test]
    fn fr_l18_kanban_columns_in_design_order() {
        let labels: Vec<_> = KanbanColumn::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(labels, ["대기", "실행", "승인 대기", "검토", "완료"]);
    }

    #[test]
    fn fr_l18_kanban_buckets_every_status() {
        use KanbanColumn::*;
        use LauncherStatus as S;
        assert_eq!(kanban_column(S::Idle), Waiting);
        assert_eq!(kanban_column(S::Unknown), Waiting);
        assert_eq!(kanban_column(S::Running), Running);
        assert_eq!(kanban_column(S::WaitingForApproval), Approval);
        assert_eq!(kanban_column(S::FinishedUnread), Review);
        assert_eq!(kanban_column(S::Failed), Review);
        assert_eq!(kanban_column(S::Finished), Done);
    }

    #[test]
    fn fr_l18_kanban_always_has_five_columns_and_keeps_member_order() {
        let ms = vec![
            member("1", LauncherStatus::Running, false, 3),
            member("2", LauncherStatus::Running, false, 2),
            member("3", LauncherStatus::Finished, false, 1),
        ];
        let k = kanban(&ms);
        assert_eq!(k.len(), 5);
        assert_eq!(k[1].0, KanbanColumn::Running);
        assert_eq!(ids(&k[1].1), ["1", "2"]);
        assert_eq!(ids(&k[4].1), ["3"]);
        assert!(k[0].1.is_empty() && k[2].1.is_empty() && k[3].1.is_empty());
    }

    // ---- FR-L7: IDE chooser ------------------------------------------------------------------

    #[test]
    fn fr_l7_ide_chooser_lists_exactly_three() {
        let c = ide_choices(None);
        let labels: Vec<_> = c.iter().map(|x| x.label).collect();
        assert_eq!(labels, ["Ember 에디터", "VS Code", "JetBrains Gateway"]);
        for l in labels {
            for banned in ["Cursor", "Zed", "SSH"] {
                assert!(!l.contains(banned));
            }
        }
    }

    fn launch_with_commit(commit: Option<&str>) -> crate::core::api::IdeLaunch {
        crate::app::demo::ide_launch_with(
            "s",
            "p",
            "/w",
            Some(crate::core::wire::EmberOseConnection {
                endpoint: "http://127.0.0.1:9000".into(),
                relay: None,
                path: String::new(),
                ticket: String::new(),
                ose_commit: commit.map(String::from),
            }),
        )
    }

    #[test]
    fn fr_e10_chooser_notes_an_unsupported_ose_commit_in_advance() {
        let other = "0036dcb6c18a603d2168c00fa578be600987ac7b";
        let unsupported = Ok(launch_with_commit(Some(other)));
        let n = ember_ide_notice(Some(&unsupported)).expect("an unsupported commit is noted");
        assert!(n.contains(&other[..12]) && !n.contains(&other[..13]) && n.contains("VS Code"));
        let pinned = Ok(launch_with_commit(Some(crate::editor_conn::PINNED_COMMIT)));
        assert_eq!(ember_ide_notice(Some(&pinned)), None);
        let unknown = Ok(launch_with_commit(None));
        assert_eq!(ember_ide_notice(Some(&unknown)), None);
        let failed: Result<crate::core::api::IdeLaunch, String> = Err("down".into());
        assert_eq!(ember_ide_notice(Some(&failed)), None);
        assert_eq!(ember_ide_notice(None), None);
        let mut no_ember = launch_with_commit(Some(other));
        no_ember.targets.retain(|t| t.kind != "ember");
        assert_eq!(ember_ide_notice(Some(&Ok(no_ember))), None);
    }

    #[test]
    fn fr_l7_remembered_ide_is_listed_first_and_nothing_is_added() {
        let c = ide_choices(Some(IdeKind::Gateway));
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].kind, IdeKind::Gateway);
        let kinds: Vec<_> = c.iter().map(|x| x.kind).collect();
        assert!(kinds.contains(&IdeKind::Ember) && kinds.contains(&IdeKind::VsCode));
    }

    #[test]
    fn fr_l10_4_ide_menu_subtitle_is_the_computer_and_the_folder_from_home() {
        // Review r8: the raw folder stood under the head, where the mockup has `computer:~/project`.
        assert_eq!(ide_menu_folder("/Users/brew/work/ember"), "~/work/ember");
        assert_eq!(ide_menu_folder("/home/dev/ember/"), "~/ember");
        assert_eq!(ide_menu_folder("/Users/brew"), "~");
        assert_eq!(ide_menu_folder("/root/ember"), "~/ember");
        assert_eq!(ide_menu_folder("C:\\Users\\dev\\ember"), "~/ember");
        // Outside a home the last part only, never the mount points.
        assert_eq!(ide_menu_folder("/Volumes/macMini/darkpyonix/darkpyonix-ember/.scratch/demo-project"), "\u{2026}/demo-project");
        assert_eq!(ide_menu_folder("/srv"), "/srv");
        assert_eq!(ide_menu_folder("project"), "project");
        assert_eq!(ide_menu_folder("  "), "");
        assert_eq!(ide_menu_subtitle(Some("mac-mini"), "/Users/brew/ember").as_deref(), Some("mac-mini:~/ember"));
        assert_eq!(ide_menu_subtitle(Some("gpu-box"), "/data/repos/ember").as_deref(), Some("gpu-box:\u{2026}/ember"));
        // The computer's name is read from the server; until it arrives the folder stands alone.
        assert_eq!(ide_menu_subtitle(None, "/Users/brew/ember").as_deref(), Some("~/ember"));
        assert_eq!(ide_menu_subtitle(Some(" "), "/Users/brew/ember").as_deref(), Some("~/ember"));
        assert_eq!(ide_menu_subtitle(Some("mac-mini"), ""), None);
        // #1064: the head names the computer the IDE is routed to (a node), not the session's
        // "this server", once the IDE answer is in; before it, the session's computer.
        let launch = |computer_name: Option<&str>| {
            Ok(crate::core::api::IdeLaunch {
                session: "s".into(),
                project: "p".into(),
                folder: "/w/demo".into(),
                computer: crate::core::api::IdeComputer { name: "3759f352".into(), local: false, computer_name: computer_name.map(str::to_string) },
                targets: vec![],
                default_ide: crate::core::api::EditorDefaultIde::Ember,
            })
        };
        assert_eq!(ide_menu_computer(Some(&launch(Some("mac-node"))), Some("this server")).as_deref(), Some("mac-node"));
        assert_eq!(ide_menu_computer(Some(&launch(None)), Some("this server")).as_deref(), Some("this server"));
        assert_eq!(ide_menu_computer(None, Some("this server")).as_deref(), Some("this server"));
        assert_eq!(ide_menu_computer(Some(&Err("down".into())), None), None);
        for (file, src) in [("cr/session.rs", include_str!("cr/session.rs")), ("cr/project.rs", include_str!("cr/project.rs"))] {
            let production = src.split("#[cfg(test)]").next().unwrap();
            assert!(production.contains("sub: ide_sub.as_deref(),"), "{file}");
            assert!(!production.contains("sub: (!cwd.is_empty()).then_some(cwd.as_str()),"), "{file}: the raw folder");
            assert!(production.contains("load_session_computer("), "{file}");
            assert!(production.contains("ide_menu_computer(ide.get().as_ref(), computer.get().as_deref())"), "{file}");
        }
    }

    #[test]
    fn fr_l10_4_ide_menu_head_and_one_honest_line_per_ide() {
        assert_eq!(IDE_MENU_HEAD, "어느 IDE로 열까요");
        for k in IdeKind::ALL {
            assert!(!ide_description(k).is_empty(), "{k:?}");
        }
        // What each one does in this client, not the mockup's wording where the client differs.
        assert_eq!(ide_description(IdeKind::VsCode), "그 컴퓨터의 VS Code 웹 IDE를 전용 창으로 엽니다");
        assert_eq!(ide_description(IdeKind::Gateway), "JetBrains Gateway에 열기 링크를 보냅니다");
    }

    // ---- FR-L18: panes, tabs and the reorder menu --------------------------------------------

    #[test]
    fn fr_l18_move_pane_swaps_with_its_neighbour_and_stops_at_the_ends() {
        let mut o = strings(&["a", "b", "c"]);
        assert!(move_pane(&mut o, "b", PaneMove::Left));
        assert_eq!(o, ["b", "a", "c"]);
        assert!(!move_pane(&mut o, "b", PaneMove::Left), "already first");
        assert!(move_pane(&mut o, "a", PaneMove::Right));
        assert_eq!(o, ["b", "c", "a"]);
        assert!(!move_pane(&mut o, "a", PaneMove::Right), "already last");
        assert!(!move_pane(&mut o, "zz", PaneMove::Left), "unknown pane");
    }

    #[test]
    fn fr_l18_move_availability_matches_position() {
        let o = strings(&["a", "b", "c"]);
        assert_eq!(
            (
                can_move(&o, "a", PaneMove::Left),
                can_move(&o, "a", PaneMove::Right)
            ),
            (false, true)
        );
        assert_eq!(
            (
                can_move(&o, "c", PaneMove::Left),
                can_move(&o, "c", PaneMove::Right)
            ),
            (true, false)
        );
    }

    #[test]
    fn fr_l18_new_tab_shows_all_members_until_edited() {
        let t = PaneTab::all("탭");
        let all = strings(&["a", "b"]);
        assert_eq!(visible_panes(&t, &all), all);
    }

    #[test]
    fn fr_l18_closing_a_pane_in_an_automatic_tab_pins_the_rest() {
        let all = strings(&["a", "b", "c"]);
        let mut t = PaneTab::all("탭");
        close_pane(&mut t, &all, "b");
        assert_eq!(visible_panes(&t, &all), ["a", "c"]);
        assert_eq!(t.rows, Some(vec![strings(&["a"]), strings(&["c"])]), "the rows shown are pinned");
        // A member created later is not forced into a tab that was edited.
        let later = strings(&["a", "b", "c", "d"]);
        assert_eq!(visible_panes(&t, &later), ["a", "c"]);
    }

    #[test]
    fn fr_l18_adding_from_the_side_list_appends_once() {
        let all = strings(&["a", "b", "c"]);
        let mut t = PaneTab {
            name: "탭".into(),
            rows: Some(vec![strings(&["a"])]),
        };
        add_pane(&mut t, &all, "c");
        add_pane(&mut t, &all, "c");
        add_pane(&mut t, &all, "gone");
        assert_eq!(visible_panes(&t, &all), ["a", "c"]);
        assert_eq!(t.rows, Some(vec![strings(&["a", "c"])]), "into the last row while it has room");
        let all = strings(&["a", "b", "c", "d", "e"]);
        let mut full = PaneTab { name: "탭".into(), rows: Some(vec![strings(&["a", "b", "c", "d"])]) };
        add_pane(&mut full, &all, "e");
        assert_eq!(full.rows, Some(vec![strings(&["a", "b", "c", "d"]), strings(&["e"])]), "a full row starts a new one");
    }

    #[test]
    fn fr_l18_removed_members_drop_out_of_a_saved_tab() {
        let t = PaneTab {
            name: "탭".into(),
            rows: Some(vec![strings(&["a", "x"]), strings(&["y"]), strings(&["b"])]),
        };
        assert_eq!(visible_panes(&t, &strings(&["a", "b"])), ["a", "b"]);
        assert_eq!(tab_rows(&t, &strings(&["a", "b"])), vec![strings(&["a"]), strings(&["b"])], "an emptied row goes");
    }

    #[test]
    fn fr_l18_reordering_an_automatic_tab_saves_the_order() {
        let all = strings(&["a", "b", "c"]);
        let mut t = PaneTab::all("탭");
        assert!(reorder_pane(&mut t, &all, "c", PaneMove::Left));
        assert_eq!(visible_panes(&t, &all), ["a", "c", "b"]);
        assert_eq!(t.rows, Some(vec![strings(&["a", "c"]), strings(&["b"])]), "the rows keep their shape");
        assert!(!reorder_pane(&mut t, &all, "a", PaneMove::Left));
    }

    #[test]
    fn fr_l18_2_a_drop_pins_the_rows_and_a_refused_one_keeps_them() {
        use crate::app::ui::pane_drag::{DropRefused, DropZone};
        let all = strings(&["a", "b", "c"]);
        let mut t = PaneTab::all("탭");
        assert_eq!(drop_pane(&mut t, &all, "c", "a", DropZone::Right), Ok(()));
        assert_eq!(t.rows, Some(vec![strings(&["a", "c", "b"])]));
        assert_eq!(drop_pane(&mut t, &all, "b", "a", DropZone::Bottom), Ok(()));
        assert_eq!(t.rows, Some(vec![strings(&["a", "c"]), strings(&["b"])]));
        assert_eq!(drop_pane(&mut t, &all, "a", "b", DropZone::Center), Ok(()));
        assert_eq!(t.rows, Some(vec![strings(&["b", "c"]), strings(&["a"])]));
        let all = strings(&["a", "b", "c", "d"]);
        let mut three = PaneTab { name: "탭".into(), rows: Some(vec![strings(&["a", "b"]), strings(&["c"]), strings(&["d"])]) };
        let before = three.clone();
        assert_eq!(drop_pane(&mut three, &all, "a", "b", DropZone::Top), Err(DropRefused::TooManyRows));
        assert_eq!(three, before);
    }

    #[test]
    fn fr_l18_2_a_flat_members_list_is_read_once_as_rows() {
        let old: PaneTab = serde_json::from_str(r#"{"name":"탭 1","members":["a","b","c"]}"#).unwrap();
        assert_eq!(old.rows, Some(vec![strings(&["a", "b"]), strings(&["c"])]));
        let saved = serde_json::to_string(&old).unwrap();
        assert!(!saved.contains("members"), "written back as rows: {saved}");
        let again: PaneTab = serde_json::from_str(&saved).unwrap();
        assert_eq!(again, old);
        let auto: PaneTab = serde_json::from_str(r#"{"name":"탭 1"}"#).unwrap();
        assert_eq!(auto.rows, None, "an automatic tab stays automatic");
        let both: PaneTab = serde_json::from_str(r#"{"name":"t","rows":[["x"]],"members":["a"]}"#).unwrap();
        assert_eq!(both.rows, Some(vec![strings(&["x"])]), "rows win over the old list");
    }

    #[test]
    fn fr_l18_tabs_add_select_remove_and_always_keep_one() {
        let mut p = ProjectPanes::default();
        assert_eq!(p.tabs.len(), 1);
        assert_eq!(p.active, 0);
        p.add_tab(&[strings(&["a"])]);
        assert_eq!((p.tabs.len(), p.active), (2, 1), "a new tab is selected");
        assert_eq!(
            p.tabs[1].rows,
            Some(vec![strings(&["a"])]),
            "it saves the panes shown now"
        );
        p.select(9);
        assert_eq!(p.active, 1, "out of range is ignored");
        p.select(0);
        p.remove_tab(0);
        assert_eq!(p.tabs.len(), 1);
        p.remove_tab(0);
        assert_eq!(p.tabs.len(), 1, "the last tab stays");
        assert!(p.active < p.tabs.len());
    }

    #[test]
    fn fr_l18_removing_the_active_tab_selects_a_valid_one() {
        let mut p = ProjectPanes::default();
        p.add_tab(&[]);
        p.add_tab(&[]);
        p.select(2);
        p.remove_tab(2);
        assert_eq!(p.active, 1);
        assert_eq!(p.active_tab().name, p.tabs[1].name);
    }

    #[test]
    fn fr_l18_tab_names_are_numbered_and_unique() {
        let mut p = ProjectPanes::default();
        p.add_tab(&[]);
        p.add_tab(&[]);
        let mut names: Vec<_> = p.tabs.iter().map(|t| t.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 3);
    }

    // ---- FR-L5: leases of the panes ----------------------------------------------------------

    #[test]
    fn fr_l5_panes_open_what_is_missing_and_close_only_their_own() {
        let mine: std::collections::HashSet<String> =
            strings(&["old", "kept"]).into_iter().collect();
        let wanted = strings(&["kept", "new", "focus"]);
        let (open, close) = lease_plan(
            &wanted,
            |id| id == "kept" || id == "focus",
            &mine,
            Some("focus"),
        );
        assert_eq!(open, ["new"]);
        assert_eq!(close, ["old"]);
        // The route's own session is never closed by a pane.
        let mine2: std::collections::HashSet<String> = strings(&["focus"]).into_iter().collect();
        let (_, close2) = lease_plan(&[], |_| true, &mine2, Some("focus"));
        assert!(close2.is_empty());
    }

    // ---- FR-L5, FR-L6, FR-L15, FR-L16: composer chips and the pane header -------------------

    #[test]
    fn fr_l15_model_chip_reads_the_model_without_the_harness() {
        assert_eq!(model_chip_label("claude-code", Some("opus")), "Opus 5.5");
        assert_eq!(model_chip_label("codex", None), "GPT-5");
        assert_eq!(model_chip_label("codex", Some("")), "GPT-5");
        assert_eq!(model_chip_label("codex", Some("custom")), "custom");
        assert_eq!(model_chip_label("omp", None), "기본 모델");
    }

    #[test]
    fn fr_l16_mode_chip_follows_approve_everything() {
        assert_eq!(mode_chip_label(false), PermMode::Ask.label());
        assert_eq!(mode_chip_label(true), PermMode::Bypass.label());
        assert!(
            mode_chip_warns(true) && !mode_chip_warns(false),
            "bypass is drawn in the warning colour"
        );
    }

    #[test]
    fn fr_l16_mode_rows_follow_the_harness_and_only_ask_and_bypass_can_be_set() {
        let claude = mode_rows("claude-code");
        assert_eq!(claude.len(), 4);
        let codex = mode_rows("codex");
        assert_eq!(codex.len(), 3);
        assert!(!codex.iter().any(|(m, _)| *m == PermMode::Plan));
        for (m, settable) in claude {
            assert_eq!(settable, matches!(m, PermMode::Ask | PermMode::Bypass));
        }
        assert_eq!(mode_rows("omp").len(), 2);
    }

    #[test]
    fn fr_l18_pane_toggle_has_conversation_and_terminal() {
        let l: Vec<_> = PaneToggle::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(l, ["대화", "터미널"]);
    }

    #[test]
    fn fr_l18_pane_header_has_one_icon_toggle_that_names_the_other_view() {
        assert_eq!(PaneToggle::Conversation.other(), PaneToggle::Terminal);
        assert_eq!(PaneToggle::Terminal.other(), PaneToggle::Conversation);
        assert_eq!(PaneToggle::Conversation.switch_label(), "터미널로 보기");
        assert_eq!(PaneToggle::Terminal.switch_label(), "대화로 보기");
    }

    #[test]
    fn fr_l18_view_segment_is_icon_only_below_desktop_width() {
        assert!(view_seg_icon_only(390.0));
        assert!(view_seg_icon_only(1024.0));
        assert!(!view_seg_icon_only(1280.0));
        assert!(!view_seg_icon_only(1440.0));
    }

    #[test]
    fn fr_l18_6_right_panel_draws_only_cards_with_server_data() {
        // FR-L38: 도구 접근 sits after 환경, as the mockup's right panel (`rpSec("tools")`).
        // FR-L18.6: no card is drawn without its server API (#1403).
        let l: Vec<_> = InfoCard::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(l, ["환경", "도구 접근", "컨텍스트", "결과물", "변경 사항"]);
    }

    fn api_status(status: u16, code: &str) -> crate::core::api::ApiError {
        crate::core::api::ApiError::Status { status, message: "raw text".into(), code: Some(code.into()) }
    }

    #[test]
    fn fr_l18_12_context_card_states() {
        use crate::core::api::SessionContext;
        let ready = ContextCard::from_result(Ok(SessionContext {
            supported: true,
            used_tokens: Some(27_260),
            window_tokens: Some(200_000),
            ..Default::default()
        }));
        assert_eq!(ready, ContextCard::Ready { used: 27_260, window: 200_000 });
        assert_eq!(ready.lines(), Some(("13.6% 사용됨".to_string(), "27k / 200k".to_string())));
        assert!((ready.fraction().unwrap() - 0.1363).abs() < 0.001);
        assert_eq!(ready.note(), None);
        let big = ContextCard::Ready { used: 500_000, window: 1_000_000 };
        assert_eq!(big.lines().unwrap().1, "500k / 1M");
        let harness = ContextCard::from_result(Ok(SessionContext { reason: Some("harness".into()), ..Default::default() }));
        assert_eq!(harness.note(), Some(CONTEXT_NOT_REPORTED_BY_HARNESS));
        let not_yet = ContextCard::from_result(Ok(SessionContext { reason: Some("not_reported_yet".into()), ..Default::default() }));
        assert_eq!(not_yet.note(), Some(CONTEXT_NOT_REPORTED_YET));
        assert_eq!(ContextCard::Loading.note(), Some(PANEL_LOADING));
        let failed = ContextCard::from_result(Err(api_status(500, "internal")));
        assert_eq!(failed.note(), Some(PANEL_FAILED), "never the error's text");
        // A supported answer without both figures is not drawn as a guess.
        let partial = ContextCard::from_result(Ok(SessionContext { supported: true, used_tokens: Some(1), ..Default::default() }));
        assert_eq!(partial, ContextCard::Failed);
    }

    #[test]
    fn fr_l18_13_outputs_card_states() {
        use crate::core::api::{SessionOutput, SessionOutputs};
        let pr = |number, state: Option<&str>, url: &str| SessionOutput {
            number,
            title: "Add a card".into(),
            url: url.into(),
            state: state.map(Into::into),
            ..Default::default()
        };
        let page = "https://github.com/o/r/pull/7";
        let list = OutputsCard::from_result(Ok(SessionOutputs {
            outputs: vec![pr(9, Some("open"), page), pr(8, Some("merged"), page), pr(7, Some("closed"), page), pr(6, None, "file:///etc")],
            ..Default::default()
        }));
        assert_eq!(list.count(), Some(4));
        let OutputsCard::Ready(rows) = &list else { panic!("{list:?}") };
        assert_eq!(rows[0], OutputRow { text: "#9 Add a card".into(), state: Some("열림"), url: Some(page.into()) });
        assert_eq!((rows[1].state, rows[2].state, rows[3].state), (Some("병합됨"), Some("닫힘"), None));
        assert_eq!(rows[3].url, None, "only a web page is opened");
        let empty = OutputsCard::from_result(Ok(SessionOutputs::default()));
        assert_eq!((&empty, empty.count()), (&OutputsCard::Note(OUTPUTS_EMPTY), Some(0)));
        let failed = OutputsCard::from_result(Err(api_status(502, "github_unavailable")));
        assert_eq!((&failed, failed.count()), (&OutputsCard::Note(PANEL_FAILED), None), "never the error's text");
        assert_eq!(OutputsCard::Loading.count(), None);
    }

    #[test]
    fn fr_l18_14_changes_card_states() {
        use crate::core::api::{SessionChange, SessionChanges};
        let list = ChangesCard::from_result(Ok(SessionChanges {
            files: vec![
                SessionChange { path: "a.rs".into(), status: "modified".into(), additions: Some(2), deletions: Some(1), ..Default::default() },
                SessionChange { path: "logo.png".into(), status: "added".into(), ..Default::default() },
            ],
            additions: 2,
            deletions: 1,
            ..Default::default()
        }));
        let ChangesCard::Ready { rows, .. } = &list else { panic!("{list:?}") };
        assert_eq!(rows[0], ChangeRow { path: "a.rs".into(), counts: Some((2, 1)) });
        assert_eq!(rows[1], ChangeRow { path: "logo.png".into(), counts: None });
        assert_eq!(list.totals(), Some(("+2".to_string(), "-1".to_string())));
        assert_eq!(ChangesCard::from_result(Ok(SessionChanges::default())), ChangesCard::Note(CHANGES_EMPTY));
        assert_eq!(ChangesCard::from_result(Err(api_status(404, "not_a_repo"))), ChangesCard::Note(CHANGES_NOT_REPO));
        assert_eq!(ChangesCard::from_result(Err(api_status(409, "no_start_commit"))), ChangesCard::Note(CHANGES_NO_BASE));
        assert_eq!(ChangesCard::from_result(Err(api_status(409, "start_commit_gone"))), ChangesCard::Note(CHANGES_NO_BASE));
        assert_eq!(ChangesCard::from_result(Err(api_status(502, "bad_gateway"))), ChangesCard::Note(PANEL_FAILED));
        assert_eq!(ChangesCard::Loading.totals(), None);
    }

    #[test]
    fn fr_l5_environment_rows_come_from_the_record() {
        let rec: crate::core::wire::SessionRecord = serde_json::from_value(serde_json::json!({
            "id": "s1", "project": "ember", "agent": "codex", "cwd": "/w/ember",
            "model": "o3", "status": "idle", "title": "t",
            "created_at": 1, "updated_at": 2, "chat_mode":"agent","last_seq":3
        }))
        .unwrap();
        let rows = environment_rows(&rec, Some("mac-mini"), true, Some("github.com/o/ember"), &SessionBranch::Ready("feat/x".into()));
        let get = |k: &str| rows.iter().find(|(a, _)| *a == k).map(|(_, v)| v.clone());
        assert_eq!(get("컴퓨터").as_deref(), Some("mac-mini"));
        assert_eq!(get("하네스").as_deref(), Some("codex"));
        assert_eq!(get("모델").as_deref(), Some("o3"));
        assert_eq!(get("권한 모드").as_deref(), Some(PermMode::Bypass.label()));
        assert_eq!(get("작업 폴더").as_deref(), Some("/w/ember"));
        assert_eq!(get("저장소").as_deref(), Some("github.com/o/ember"));
        assert_eq!(get("브랜치").as_deref(), Some("feat/x"));
        let none = environment_rows(&rec, None, false, None, &SessionBranch::Loading);
        assert_eq!(
            none.iter().find(|(a, _)| *a == "컴퓨터").unwrap().1,
            "확인하는 중입니다"
        );
    }

    #[test]
    fn fr_l18_3_repository_row_comes_from_the_project() {
        assert_eq!(repository_text(Some("github.com/o/r")), "github.com/o/r");
        assert_eq!(repository_text(Some("  ")), "프로젝트 설정에 저장소가 없습니다");
        assert_eq!(repository_text(None), "프로젝트 설정에 저장소가 없습니다");
    }

    #[test]
    fn fr_l18_3_branch_row_states() {
        use crate::core::api::ApiError;
        assert_eq!(SessionBranch::Loading.text(), "확인하는 중입니다");
        assert_eq!(SessionBranch::from_result(Ok("main".into())).text(), "main");
        let not_repo = ApiError::Status { status: 404, message: "not_a_repo".into(), code: None };
        assert_eq!(SessionBranch::from_result(Err(not_repo)), SessionBranch::NotRepo);
        assert_eq!(SessionBranch::NotRepo.text(), "git 저장소가 아닙니다");
        let down = SessionBranch::from_result(Err(ApiError::Peer("refused at 10.0.0.2".into())));
        assert_eq!(down, SessionBranch::Failed);
        assert_eq!(down.text(), "확인하지 못했습니다", "never the raw error");
    }

    // ---- FR-L18 web pages (#326) -------------------------------------------------------------

    fn lp(port: u16, scope: crate::core::api::PortScope, process: &str) -> crate::core::api::ListeningPort {
        crate::core::api::ListeningPort { port, scope, process: process.into(), ..Default::default() }
    }

    fn ports_of(v: Vec<crate::core::api::ListeningPort>) -> crate::core::api::Ports {
        crate::core::api::Ports { ports: v, supported: true }
    }

    fn remote(host: &str) -> ComputerHost {
        ComputerHost { host: Some(host.into()), ..Default::default() }
    }

    fn local_host() -> ComputerHost {
        ComputerHost { local: true, ..Default::default() }
    }

    fn no_host(why: NoHost) -> ComputerHost {
        ComputerHost { no_host: why, ..Default::default() }
    }

    fn guessed(host: &str) -> ComputerHost {
        ComputerHost { host: Some(host.into()), unverified: true, ..Default::default() }
    }

    /// A port bound to one specific address.
    fn bound(port: u16, scope: crate::core::api::PortScope, address: &str) -> crate::core::api::ListeningPort {
        crate::core::api::ListeningPort { port, scope, address: Some(address.into()), ..Default::default() }
    }

    fn ready(l: WebPagesLoad) -> Vec<WebPage> {
        match l {
            WebPagesLoad::Ready(v) => v,
            other => panic!("not ready: {other:?}"),
        }
    }

    use crate::core::api::{ComputerAddress, ComputerView};

    fn view(local: bool, address: ComputerAddress) -> ComputerView {
        ComputerView { id: "c1".into(), name: "box".into(), local, peer: None, address }
    }

    fn server_view() -> ComputerView {
        view(true, ComputerAddress::Server)
    }

    fn host_view(host: &str) -> ComputerView {
        view(false, ComputerAddress::Host { host: host.into() })
    }

    #[test]
    fn fr_l18_web_lan_port_opens_on_the_computer_host() {
        use crate::core::api::PortScope::*;
        let pages = ready(web_pages_from(Ok(ports_of(vec![lp(3000, Lan, "node"), lp(80, Any, "nginx")])), &remote("192.168.0.10")));
        assert_eq!(pages[0].url.as_deref(), Some("http://192.168.0.10:80"));
        assert_eq!(pages[0].label, "http://192.168.0.10:80 (nginx)");
        assert_eq!(pages[1].url.as_deref(), Some("http://192.168.0.10:3000"));
        assert_eq!(pages[1].note, None);
    }

    #[test]
    fn fr_l18_web_loopback_opens_only_on_the_local_computer() {
        use crate::core::api::PortScope::*;
        let l = ready(web_pages_from(Ok(ports_of(vec![lp(5173, Loopback, "vite")])), &local_host()));
        assert_eq!(l[0].url.as_deref(), Some("http://127.0.0.1:5173"));
        assert_eq!(l[0].label, "http://127.0.0.1:5173 (vite)");
        let r = ready(web_pages_from(Ok(ports_of(vec![lp(5173, Loopback, "vite")])), &remote("192.168.0.10")));
        assert_eq!(r[0].url, None);
        assert_eq!(r[0].note, Some("이 컴퓨터 안에서만 열 수 있습니다"));
        assert_eq!(r[0].label, ":5173 (vite)");
    }

    #[test]
    fn fr_l18_web_lan_port_on_the_local_computer_uses_loopback() {
        use crate::core::api::PortScope::*;
        let l = ready(web_pages_from(Ok(ports_of(vec![lp(3000, Lan, "node")])), &local_host()));
        assert_eq!(l[0].url.as_deref(), Some("http://127.0.0.1:3000"));
    }

    #[test]
    fn fr_l18_web_peer_addressed_computer_has_no_url() {
        use crate::core::api::PortScope::*;
        let none = no_host(NoHost::Unknown);
        let l = ready(web_pages_from(Ok(ports_of(vec![lp(3000, Any, ""), lp(4000, Lan, "bun")])), &none));
        assert_eq!(l[0].url, None);
        assert_eq!(l[0].note, Some("주소를 알 수 없어 열 수 없습니다"));
        assert_eq!(l[0].label, ":3000");
        assert_eq!(l[1].label, ":4000 (bun)");
    }

    #[test]
    fn fr_l18_web_ipv6_host_is_bracketed() {
        use crate::core::api::PortScope::*;
        let l = ready(web_pages_from(Ok(ports_of(vec![lp(3000, Lan, "node")])), &remote("fd00::1")));
        assert_eq!(l[0].url.as_deref(), Some("http://[fd00::1]:3000"));
    }

    #[test]
    fn fr_l18_web_sorts_by_port_and_drops_duplicates() {
        use crate::core::api::PortScope::*;
        let v = vec![lp(6006, Lan, "a"), lp(3000, Lan, "node"), lp(3000, Any, "node"), lp(80, Lan, "n")];
        let l = ready(web_pages_from(Ok(ports_of(v)), &remote("h")));
        let ports: Vec<_> = l.iter().map(|w| w.url.clone().unwrap()).collect();
        assert_eq!(ports, ["http://h:80", "http://h:3000", "http://h:6006"]);
    }

    #[test]
    fn fr_l18_web_unsupported_empty_and_failed() {
        let h = remote("h");
        let unsupported = crate::core::api::Ports { ports: Vec::new(), supported: false };
        assert_eq!(web_pages_from(Ok(unsupported), &h), WebPagesLoad::Unsupported);
        assert_eq!(web_pages_from(Ok(ports_of(Vec::new())), &h), WebPagesLoad::Empty);
        assert_eq!(
            web_pages_from(Err("timeout".into()), &h),
            WebPagesLoad::Failed("포트 목록을 불러오지 못했습니다".into())
        );
    }

    /// #519 (4): a failed load is one fixed Korean sentence; the transport's English text never
    /// reaches the list.
    #[test]
    fn fr_l18_web_failed_line_has_no_transport_text() {
        let load = web_pages_from(
            Err("error sending request for url (http://127.0.0.1:8740/api/computers/c1/ports): connection refused".into()),
            &remote("h"),
        );
        let lines = web_menu_lines(&load);
        assert_eq!(lines, ["포트 목록을 불러오지 못했습니다"]);
        assert!(!lines[0].chars().any(|c| c.is_ascii_alphabetic()), "{}", lines[0]);
        assert_eq!(web_tap(&load, 0), WebTap::Say("포트 목록을 불러오지 못했습니다".into()));
    }

    /// #519 (4): only the loading state draws the spinner row, with the loading sentence.
    #[test]
    fn fr_l18_web_loading_row_has_a_spinner_and_no_other_state_does() {
        assert_eq!(web_menu_loading(&WebPagesLoad::Loading), Some("불러오는 중입니다"));
        assert_eq!(web_tap(&WebPagesLoad::Loading, 0), WebTap::Nothing);
        let ready = web_pages_from(Ok(ports_of(vec![lp(3000, crate::core::api::PortScope::Lan, "node")])), &remote("h"));
        for other in [WebPagesLoad::Empty, WebPagesLoad::Unsupported, WebPagesLoad::Failed("x".into()), ready] {
            assert_eq!(web_menu_loading(&other), None, "{other:?}");
        }
    }

    #[test]
    fn fr_l18_web_menu_lines_and_taps() {
        use crate::core::api::PortScope::*;
        let load = web_pages_from(Ok(ports_of(vec![lp(3000, Lan, "node"), lp(5173, Loopback, "vite")])), &remote("h"));
        assert_eq!(web_menu_lines(&load), ["http://h:3000 (node)", ":5173 (vite)"]);
        assert_eq!(web_tap(&load, 0), WebTap::Open("http://h:3000".into()));
        assert_eq!(web_tap(&load, 1), WebTap::Say("이 컴퓨터 안에서만 열 수 있습니다".into()));
        assert_eq!(web_tap(&load, 9), WebTap::Nothing);
        assert_eq!(web_menu_lines(&WebPagesLoad::Loading), ["불러오는 중입니다"]);
        assert_eq!(web_tap(&WebPagesLoad::Loading, 0), WebTap::Nothing);
        assert_eq!(web_menu_lines(&WebPagesLoad::Empty), ["열려 있는 웹 포트가 없습니다"]);
        assert_eq!(web_tap(&WebPagesLoad::Empty, 0), WebTap::Say("열려 있는 웹 포트가 없습니다".into()));
        assert_eq!(
            web_menu_lines(&WebPagesLoad::Unsupported),
            ["이 컴퓨터는 포트 목록을 지원하지 않습니다"]
        );
        assert_eq!(
            web_tap(&WebPagesLoad::Unsupported, 0),
            WebTap::Say("이 컴퓨터는 포트 목록을 지원하지 않습니다".into())
        );
    }

    #[test]
    fn fr_l10_4_web_menu_subtitle_is_the_computer_and_its_address() {
        // Mockup `webMenu`: `esc(s.computer)+' · '+ip`.
        let remote = ComputerHost { host: Some("192.168.0.10".into()), ..Default::default() };
        assert_eq!(web_menu_subtitle(Some("mac-mini"), &remote).as_deref(), Some("mac-mini \u{b7} 192.168.0.10"));
        let local = ComputerHost { local: true, ..Default::default() };
        assert_eq!(web_menu_subtitle(Some("이 컴퓨터"), &local).as_deref(), Some("이 컴퓨터 \u{b7} 127.0.0.1"));
        let unknown = ComputerHost::default();
        assert_eq!(web_menu_subtitle(Some("studio"), &unknown).as_deref(), Some("studio"));
        assert_eq!(web_menu_subtitle(Some("  "), &remote).as_deref(), Some("192.168.0.10"));
        assert_eq!(web_menu_subtitle(None, &unknown), None);
        let v6 = ComputerHost { host: Some("fe80::1".into()), ..Default::default() };
        assert_eq!(web_menu_subtitle(Some("a"), &v6).as_deref(), Some("a \u{b7} [fe80::1]"));
    }

    #[test]
    fn fr_l10_4_web_menu_rows_split_the_address_from_the_process_and_mark_detected_ones() {
        use crate::core::api::PortScope::*;
        assert_eq!(WEB_MENU_HEAD, "웹 페이지 열기");
        let load = web_pages_from(Ok(ports_of(vec![lp(3000, Lan, "node"), lp(5173, Loopback, "vite")])), &remote("h"));
        let rows = web_menu_items(&load);
        assert_eq!(rows[0], WebMenuItem { title: "http://h:3000".into(), detail: Some("node".into()), detected: true, mono: true, loading: false });
        assert_eq!(
            rows[1],
            WebMenuItem { title: ":5173".into(), detail: Some("vite \u{b7} 이 컴퓨터 안에서만 열 수 있습니다".into()), detected: false, mono: true, loading: false }
        );
        // A state line is one plain row, so a tap still says it.
        assert_eq!(
            web_menu_items(&WebPagesLoad::Empty),
            [WebMenuItem { title: "열려 있는 웹 포트가 없습니다".into(), detail: None, detected: false, mono: false, loading: false }]
        );
        assert_eq!(web_menu_items(&WebPagesLoad::Loading).len(), web_menu_lines(&WebPagesLoad::Loading).len());
        assert!(web_menu_items(&WebPagesLoad::Loading)[0].loading, "the loading row carries the spinner");
    }

    #[test]
    fn fr_l18_parse_direct_port_accepts_valid_ports_and_rejects_invalid_ones() {
        assert_eq!(parse_direct_port("80"), Ok(80));
        assert_eq!(parse_direct_port(" 3000 "), Ok(3000));
        assert_eq!(parse_direct_port("65535"), Ok(65535));
        for bad in ["", "   ", "0", "65536", "abc", "-1"] {
            let err = parse_direct_port(bad).expect_err(&format!("expected error for {bad:?}"));
            assert!(!err.is_empty(), "error message must not be empty for {bad:?}");
            assert!(!err.contains('\u{2014}'), "no em-dash in error message");
        }
    }

    #[test]
    fn fr_l18_direct_port_url_uses_the_computer_host_or_loopback_only_when_local() {
        assert_eq!(direct_port_url(&remote("192.168.0.10"), 8080), Ok("http://192.168.0.10:8080".to_string()));
        assert_eq!(direct_port_url(&remote("fd00::2"), 5173), Ok("http://[fd00::2]:5173".to_string()));
        assert_eq!(direct_port_url(&local_host(), 4000), Ok("http://127.0.0.1:4000".to_string()));
        // Another computer with no known address: never this machine's loopback.
        assert_eq!(direct_port_url(&no_host(NoHost::PeerComputer), 3000), Err(DIRECT_PORT_NO_HOST));
        assert_eq!(direct_port_url(&ComputerHost::default(), 3000), Err(DIRECT_PORT_NO_HOST));
        assert!(!WEB_MENU_TUNNEL_HINT.contains('\u{2014}'));
    }

    #[test]
    fn fr_l18_web_computer_host_from_the_address() {
        // The server's own computer: the host of the app's server address.
        assert_eq!(computer_host(&server_view(), "http://127.0.0.1:8740"), local_host());
        assert_eq!(computer_host(&server_view(), "http://localhost:8740"), local_host());
        assert_eq!(computer_host(&server_view(), "http://mini.local:8740"), remote("mini.local"));
        // A registered computer: the host the server reports.
        assert_eq!(computer_host(&host_view("192.168.0.20"), "http://127.0.0.1:8740"), remote("192.168.0.20"));
        assert_eq!(computer_host(&host_view("fd00::2"), ""), remote("fd00::2"));
        // A registered computer is never this machine's loopback by itself.
        assert!(!computer_host(&host_view("192.168.0.20"), "http://127.0.0.1:8740").local);
        // Nothing known: no host, and not the peer wording.
        assert_eq!(computer_host(&view(false, ComputerAddress::Unknown), "http://127.0.0.1:8740"), no_host(NoHost::Unknown));
    }

    /// The host is the one the server reports in `address`, never one read from `peer`:
    /// a computer the server cannot place has no host, and a peer-only one is peer-only.
    #[test]
    fn fr_l18_web_computer_host_is_the_reported_address() {
        let mut lost = view(false, ComputerAddress::Unknown);
        lost.peer = Some("abcd".into());
        assert_eq!(computer_host(&lost, ""), no_host(NoHost::Unknown));
        assert_eq!(computer_host(&view(false, ComputerAddress::Peer), ""), no_host(NoHost::PeerComputer));
    }

    /// A node registered on the server machine's own loopback is the server machine: its host is
    /// the server's, never this device's loopback.
    #[test]
    fn fr_l18_web_loopback_node_url_means_the_server_machine() {
        assert_eq!(computer_host(&host_view("127.0.0.1"), "http://192.168.0.5:8740"), remote("192.168.0.5"));
        assert_eq!(computer_host(&host_view("localhost"), "http://127.0.0.1:8740"), local_host());
        assert_eq!(computer_host(&host_view("::1"), "https://ember.example.com"), guessed("ember.example.com"));
        assert_eq!(computer_host(&host_view("127.0.0.1"), "peer:abcd"), no_host(NoHost::PeerServer));
    }

    /// #519 (2): which server hosts are taken as they are, and which are a guess.
    #[test]
    fn fr_l18_web_server_host_is_unverified_unless_it_is_a_lan_address() {
        for lan in [
            "http://192.168.0.5:8740",
            "http://10.1.2.3:8740",
            "http://172.16.0.9:8740",
            "http://172.31.255.1:8740",
            "http://169.254.10.1:8740",
            "http://100.100.1.2:8740",
            "http://[fd00::5]:8740",
            "http://mini:8740",
            "http://mini.local:8740",
            "http://Mini.LAN:8740",
            "http://box.home.arpa:8740",
            "http://ember.internal:8740",
        ] {
            let h = computer_host(&server_view(), lan);
            assert!(h.host.is_some() && !h.unverified && !h.local, "{lan}: {h:?}");
        }
        for guess in [
            "https://ember.example.com",
            "http://ember.example.com:8740",
            "http://203.0.113.7:8740",
            "http://172.32.0.1:8740",
            "http://100.128.0.1:8740",
            "http://[2001:db8::1]:8740",
            "https://abc123.trycloudflare.com",
        ] {
            let h = computer_host(&server_view(), guess);
            assert!(h.host.is_some() && h.unverified && !h.local, "{guess}: {h:?}");
        }
    }

    /// #519 (2), state "address unverified": the row is still offered, its label carries the
    /// mark, and the tap opens it and says why it may not open.
    #[test]
    fn fr_l18_web_unverified_address_is_marked_and_still_opens() {
        use crate::core::api::PortScope::*;
        let host = computer_host(&server_view(), "https://ember.example.com");
        let load = web_pages_from(Ok(ports_of(vec![lp(3000, Any, "node"), lp(5173, Loopback, "vite")])), &host);
        let pages = ready(load.clone());
        assert_eq!(pages[0].url.as_deref(), Some("http://ember.example.com:3000"));
        assert!(pages[0].unverified);
        assert_eq!(pages[0].label, "http://ember.example.com:3000 (node) · 추정 주소");
        assert_eq!(
            pages[0].note,
            Some("확인되지 않은 주소입니다. 프록시나 터널 뒤에 있거나 다른 네트워크에 있으면 열리지 않습니다")
        );
        assert_eq!(
            web_tap(&load, 0),
            WebTap::OpenSaying(
                "http://ember.example.com:3000".into(),
                "확인되지 않은 주소입니다. 프록시나 터널 뒤에 있거나 다른 네트워크에 있으면 열리지 않습니다".into()
            )
        );
        // The server machine's loopback is not this device's: closed, as for any other computer.
        assert_eq!(pages[1].url, None);
        assert!(!pages[1].unverified);
        // A LAN server address carries no mark.
        let lan = ready(web_pages_from(Ok(ports_of(vec![lp(3000, Any, "node")])), &remote("192.168.0.5")));
        assert!(!lan[0].unverified);
        assert_eq!(lan[0].label, "http://192.168.0.5:3000 (node)");
        assert_eq!(lan[0].note, None);
    }

    /// #519 (1), state "no host for a peer-only computer": its own sentence, not "unknown".
    #[test]
    fn fr_l18_web_peer_only_computer_says_it_has_no_host() {
        use crate::core::api::PortScope::*;
        let host = computer_host(&view(false, ComputerAddress::Peer), "http://192.168.0.5:8740");
        assert_eq!(host, no_host(NoHost::PeerComputer));
        let load = web_pages_from(Ok(ports_of(vec![lp(3000, Any, "node")])), &host);
        let pages = ready(load.clone());
        assert_eq!(pages[0].url, None);
        assert_eq!(pages[0].label, ":3000 (node)");
        assert_eq!(pages[0].note, Some("피어로만 연결된 컴퓨터라 열 수 있는 주소가 없습니다"));
        assert_ne!(pages[0].note, Some("주소를 알 수 없어 열 수 없습니다"));
        assert_eq!(web_tap(&load, 0), WebTap::Say("피어로만 연결된 컴퓨터라 열 수 있는 주소가 없습니다".into()));
    }

    /// #519 (2): a server reached as a peer (`peer:<id>`, FR-N9) has no host either.
    #[test]
    fn fr_l18_web_server_reached_as_a_peer_has_no_host() {
        use crate::core::api::PortScope::*;
        let host = computer_host(&server_view(), "peer:abcd1234");
        assert_eq!(host, no_host(NoHost::PeerServer));
        let pages = ready(web_pages_from(Ok(ports_of(vec![lp(3000, Lan, "node"), lp(5173, Loopback, "vite")])), &host));
        assert_eq!(pages[0].url, None);
        assert_eq!(pages[0].note, Some("서버에 피어로 연결되어 있어 열 수 있는 주소가 없습니다"));
        assert_eq!(pages[1].note, Some("이 컴퓨터 안에서만 열 수 있습니다"), "loopback keeps its own reason");
    }

    /// #519 (3): a port bound to one specific address opens on that address.
    #[test]
    fn fr_l18_web_bound_address_is_used_instead_of_loopback_or_the_host() {
        use crate::core::api::PortScope::*;
        // On this machine: not 127.0.0.1, which a specific bind does not answer on.
        let l = ready(web_pages_from(
            Ok(ports_of(vec![bound(3000, Lan, "192.168.0.7"), bound(4000, Loopback, "::1"), bound(5000, Loopback, "127.0.0.2")])),
            &local_host(),
        ));
        assert_eq!(l[0].url.as_deref(), Some("http://192.168.0.7:3000"));
        assert_eq!(l[1].url.as_deref(), Some("http://[::1]:4000"));
        assert_eq!(l[2].url.as_deref(), Some("http://127.0.0.2:5000"));
        assert!(l.iter().all(|w| !w.unverified));
        // On another computer: the bound address, not the address its node is registered by.
        let r = ready(web_pages_from(
            Ok(ports_of(vec![bound(3000, Lan, "10.8.0.5"), bound(4000, Loopback, "127.0.0.1")])),
            &remote("192.168.0.20"),
        ));
        assert_eq!(r[0].url.as_deref(), Some("http://10.8.0.5:3000"));
        assert!(!r[0].unverified);
        assert_eq!(r[1].url, None, "another computer's loopback stays closed");
        assert_eq!(r[1].note, Some("이 컴퓨터 안에서만 열 수 있습니다"));
    }

    /// A bound address that cannot be used as it is falls back to the computer's host.
    #[test]
    fn fr_l18_web_bound_address_that_is_not_usable_is_ignored() {
        use crate::core::api::PortScope::*;
        let v = vec![
            bound(3000, Lan, "fe80::1"),
            bound(3001, Lan, "evil.example/x"),
            bound(3002, Any, "0.0.0.0"),
            bound(3003, Lan, ""),
        ];
        let r = ready(web_pages_from(Ok(ports_of(v)), &remote("192.168.0.20")));
        let urls: Vec<_> = r.iter().map(|w| w.url.clone().unwrap()).collect();
        assert_eq!(
            urls,
            [
                "http://192.168.0.20:3000",
                "http://192.168.0.20:3001",
                "http://192.168.0.20:3002",
                "http://192.168.0.20:3003"
            ]
        );
    }

    /// A bound address of a computer whose own host is absent or a guess is offered with the mark:
    /// nothing says this device can reach it.
    #[test]
    fn fr_l18_web_bound_address_is_unverified_when_the_computer_host_is_not_known() {
        use crate::core::api::PortScope::*;
        for host in [no_host(NoHost::PeerComputer), no_host(NoHost::PeerServer), guessed("ember.example.com")] {
            let r = ready(web_pages_from(Ok(ports_of(vec![bound(3000, Lan, "192.168.0.7")])), &host));
            assert_eq!(r[0].url.as_deref(), Some("http://192.168.0.7:3000"), "{host:?}");
            assert!(r[0].unverified, "{host:?}");
            assert_eq!(r[0].label, "http://192.168.0.7:3000 · 추정 주소");
        }
    }

    #[test]
    fn fr_l18_web_texts_are_in_the_checked_list() {
        for t in [
            "불러오는 중입니다",
            "열려 있는 웹 포트가 없습니다",
            "이 컴퓨터는 포트 목록을 지원하지 않습니다",
            "이 컴퓨터 안에서만 열 수 있습니다",
            "주소를 알 수 없어 열 수 없습니다",
            "피어로만 연결된 컴퓨터라 열 수 있는 주소가 없습니다",
            "서버에 피어로 연결되어 있어 열 수 있는 주소가 없습니다",
            "확인되지 않은 주소입니다. 프록시나 터널 뒤에 있거나 다른 네트워크에 있으면 열리지 않습니다",
            "추정 주소",
            "포트 목록을 불러오지 못했습니다",
        ] {
            assert!(UI_STRINGS.contains(&t), "{t}");
        }
    }

    // ---- NFR-L4 ------------------------------------------------------------------------------

    #[test]
    fn nfr_l4_session_text_has_no_plain_da_endings() {
        for s in UI_STRINGS {
            let t = s.trim();
            assert!(
                !t.ends_with('다')
                    || t.ends_with("입니다")
                    || t.ends_with("합니다")
                    || t.ends_with("습니다")
                    || t.ends_with("됩니다")
                    // 아니다 in 합니다체 (FR-L18.2's "git 저장소가 아닙니다").
                    || t.ends_with("아닙니다"),
                "{t}"
            );
            assert!(!t.contains('\u{2014}'), "no em-dash: {t}");
        }
        assert!(UI_STRINGS.contains(&"준비 중입니다"));
    }

    use crate::core::state::{Computer, Reachability};

    fn comp(name: &str, projects: &[&str], r: Reachability) -> Computer {
        Computer {
            id: name.into(),
            name: name.into(),
            reachability: r,
            projects: projects.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn two_members() -> Vec<Member> {
        vec![
            member("a", LauncherStatus::Running, true, 1),
            member("b", LauncherStatus::WaitingForApproval, false, 2),
        ]
    }

    fn timeline() -> crate::core::api::ProjectTimeline {
        use crate::core::api::{ProjectTimeline, TimelineHandoff, TimelineLane, TimelineSpan};
        let span = |kind: &str, start: i64, end: Option<i64>| TimelineSpan { kind: kind.into(), start, end };
        let lane = |id: &str, leader: bool, spans: Vec<TimelineSpan>| TimelineLane {
            session_id: id.into(),
            title: id.into(),
            agent: "codex".into(),
            leader,
            archived: false,
            spans,
        };
        let handoff = |id: &str, from: &str, to: &str, at: i64| TimelineHandoff {
            id: id.into(),
            from_session: from.into(),
            to_session: to.into(),
            at,
            delivered_at: Some(at),
            report: false,
        };
        ProjectTimeline {
            project: "acme".into(),
            from: 0,
            to: 3_600_000,
            lanes: vec![
                lane("lead", true, vec![span("think", 0, Some(900_000)), span("odd", 900_000, Some(1_000_000))]),
                lane("dev", false, vec![span("tool", 1_800_000, None), span("fail", 3_600_000, Some(3_600_000))]),
            ],
            handoffs: vec![handoff("m1", "lead", "dev", 900_000), handoff("m2", "dev", "gone", 1_000_000)],
        }
    }

    #[test]
    fn fr_l18_5_summary_axis_and_positions_come_from_the_timeline() {
        let t = timeline();
        assert_eq!(timeline_summary(&t), "2명 · 핸드오프 2번 · 최근 60분");
        assert!(!timeline_summary(&t).contains('$'), "cost is never invented (FR-U7)");
        assert_eq!(timeline_axis(&t), ["-60분", "-45분", "-30분", "-15분", "지금"]);
        assert_eq!(timeline_x(&t, 1_800_000, 400.0), 200.0);
        assert_eq!(timeline_x(&t, -5, 400.0), 0.0);
        assert_eq!(timeline_x(&t, 9_999_999, 400.0), 400.0);
        assert_eq!(timeline_bars(&t, 0, 400.0), vec![(TimelineKind::Think, 0.0, 100.0)], "an unknown kind is not drawn");
        assert_eq!(
            timeline_bars(&t, 1, 400.0),
            vec![(TimelineKind::Tool, 200.0, 400.0), (TimelineKind::Fail, 400.0, 400.0)],
            "an open span runs to the window's end"
        );
        assert!(timeline_bars(&t, 5, 400.0).is_empty());
    }

    #[test]
    fn fr_l18_5_handoffs_join_their_lanes_and_drive_playback() {
        let t = timeline();
        assert_eq!(handoff_lanes(&t, 0), Some((0, 1)));
        assert_eq!(handoff_lanes(&t, 1), None, "a recipient without a lane joins nothing");
        assert_eq!(handoff_lanes(&t, 9), None);
        let mut pb = TimelinePlayback::new();
        assert_eq!(playback_label(&pb, t.handoffs.len()), "1/2");
        pb.toggle_play(t.handoffs.len());
        pb.step_next(t.handoffs.len());
        assert_eq!(playback_label(&pb, t.handoffs.len()), "2/2");
        assert!(!pb.playing, "playback stops at the last hand-off");
        assert_eq!(playback_label(&TimelinePlayback::new(), 0), "0/0");
    }

    #[test]
    fn fr_l18_5_an_archived_lane_is_marked() {
        let mut t = timeline();
        assert_eq!(lane_pills(&t.lanes[0]), [LEADER_PILL]);
        assert!(lane_pills(&t.lanes[1]).is_empty());
        t.lanes[1].archived = true;
        assert_eq!(lane_pills(&t.lanes[1]), [ARCHIVED_PILL]);
        assert_eq!(ARCHIVED_PILL, "보관됨");
    }

    #[test]
    fn fr_l18_5_card_states() {
        use crate::app::ui::usage::Load;
        let t = timeline();
        assert_eq!(timeline_empty_text(&Load::Loading), Some(TIMELINE_LOADING));
        assert_eq!(timeline_empty_text(&Load::Failed("connection refused".into())), Some(TIMELINE_FAILED));
        let empty = crate::core::api::ProjectTimeline { lanes: vec![], ..t.clone() };
        assert_eq!(timeline_empty_text(&Load::Ready(empty)), Some(TIMELINE_EMPTY));
        assert_eq!(timeline_empty_text(&Load::Ready(t.clone())), None);
        // A failed refresh keeps a timeline already read; a first failure is a failure.
        let ready = Load::Ready(t.clone());
        assert_eq!(settle_timeline(&ready, Err("x".into())), ready);
        assert_eq!(settle_timeline(&Load::Loading, Err("x".into())), Load::Failed("x".into()));
        assert_eq!(settle_timeline(&Load::Failed("x".into()), Ok(t.clone())), Load::Ready(t));
        for line in [TIMELINE_LOADING, TIMELINE_EMPTY, TIMELINE_FAILED] {
            assert!(line.ends_with('다'), "{line}");
        }
    }

    #[test]
    fn fr_l18_status_data_present() {
        let ms = vec![
            member("a", LauncherStatus::Running, true, 1),
            member("b", LauncherStatus::WaitingForApproval, false, 2),
            member("c", LauncherStatus::Running, false, 3),
        ];
        assert_eq!(session_count_rows(&ms), vec!["실행 중 세션 2개", "승인 대기 세션 1개"]);
        assert!(session_count_rows(&[]).is_empty());
    }

    #[test]
    fn fr_l18_status_no_data_is_honest() {
        let ms = two_members();
        assert!(subagent_tree(&ms, &Default::default()).is_empty());
        assert!(token_rows(&Default::default(), "2026-11-06", &ms).is_empty());
        assert_eq!(TOKENS_EMPTY, "아직 없습니다");
        use crate::app::ui::usage::Load;
        assert_eq!(token_tile(&Load::Loading, "2026-11-06"), ("-".to_string(), "불러오는 중입니다".to_string()));
        assert_eq!(token_tile(&Load::Failed("x".into()), "2026-11-06").1, "불러오지 못했습니다");
        let empty = Load::Ready(crate::core::api::UsageSummary::default());
        assert_eq!(token_tile(&empty, "2026-11-06"), ("-".to_string(), "보고된 사용량이 없습니다".to_string()));
    }

    #[test]
    fn fr_l18_status_demo_mode_shows_samples() {
        let ms = two_members();
        let now = crate::app::demo::now_ms();
        let ids: Vec<(String, String)> = ms.iter().map(|m| (m.session_id.clone(), m.agent.clone())).collect();
        let demo_day = crate::app::ui::usage::Load::Ready(crate::app::demo::project_day(now, &ids));
        assert_eq!(token_rows(&demo_day, &crate::app::demo::day_string(now), &ms).len(), 2);
        assert!(tokens_caption(true).contains("예시"));
        assert!(!tokens_caption(false).contains("예시"));
        let mut sample = crate::app::demo::usage_summary(now);
        let today = crate::app::demo::day_string(now);
        sample.days.retain(|d| d.day == today);
        let (value, sub) = token_tile(&crate::app::ui::usage::Load::Ready(sample), &today);
        assert_ne!(value, "-");
        assert!(sub.contains("UTC 기준") && !sub.contains('$'));
    }

    #[test]
    fn fr_l18_status_ci_pill_label_and_tone() {
        assert_eq!(CiState::Pass.label(), "CI 통과");
        assert_eq!(CiState::Fail.label(), "CI 실패");
        assert_eq!(CiState::Run.label(), "CI 실행 중");
        assert_eq!(CiState::Pass.tone(), StatusTone::Green);
        assert_eq!(CiState::Fail.tone(), StatusTone::Red);
        assert_eq!(CiState::Run.tone(), StatusTone::Blue);
        assert_eq!(CiState::None.label(), "CI 없음");
        assert_eq!(CiState::None.tone(), StatusTone::Grey);
    }

    fn git_pr(v: serde_json::Value) -> crate::core::api::GitPr {
        let mut base = serde_json::json!({
            "number": 7, "title": "Add the pull request list", "state": "open", "draft": false, "author": "octo",
            "head": "feat/prs", "base": "develop", "updated_at": "2026-11-05T10:00:00Z", "review": "approved",
            "checks": {"passed": 3, "failed": 0, "pending": 0},
            "merge": {"can_merge": true, "reason": ""}, "url": "https://github.com/o/r/pull/7"
        });
        for (k, val) in v.as_object().unwrap() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn fr_l18_4_pr_row_from_the_list() {
        let row = pr_row(&git_pr(serde_json::json!({})));
        assert_eq!(row.headline(), "#7 Add the pull request list");
        assert_eq!(row.sub_line(), "octo \u{00b7} feat/prs");
        assert_eq!(row.ci, CiState::Pass);
        assert_eq!(row.review, crate::app::ui::vcs::pr_review_text(crate::core::api::GitPrReview::Approved));
        let anon = pr_row(&git_pr(serde_json::json!({ "author": " " })));
        assert_eq!(anon.sub_line(), "feat/prs");
    }

    #[test]
    fn fr_l18_4_ci_state_from_checks() {
        assert_eq!(CiState::from_checks(3, 1, 1), CiState::Fail);
        assert_eq!(CiState::from_checks(3, 0, 1), CiState::Run);
        assert_eq!(CiState::from_checks(3, 0, 0), CiState::Pass);
        assert_eq!(CiState::from_checks(0, 0, 0), CiState::None);
        let failing = pr_row(&git_pr(serde_json::json!({ "checks": {"passed": 1, "failed": 2, "pending": 0} })));
        assert_eq!(failing.ci, CiState::Fail);
    }

    #[test]
    fn fr_l18_4_card_states() {
        use crate::core::api::{ApiError, GitPrs};
        assert_eq!(PrList::default().empty_text().as_deref(), Some("불러오는 중입니다"));
        assert!(PrList::default().rows().is_empty());
        let none = PrList::from_result(Ok(GitPrs { prs: vec![] }));
        assert_eq!(none.empty_text().as_deref(), Some("열린 풀 리퀘스트가 없습니다"));
        let two = PrList::from_result(Ok(GitPrs { prs: vec![git_pr(serde_json::json!({})), git_pr(serde_json::json!({ "number": 8 }))] }));
        assert_eq!(two.empty_text(), None);
        assert_eq!(pr_count_text(two.rows()), "2");
        let gh = ApiError::Status { status: 409, message: "GitHub에 로그인되어 있지 않습니다.".into(), code: None };
        let failed = PrList::from_result(Err(gh));
        assert!(failed.rows().is_empty());
        assert!(failed.empty_text().unwrap().contains("GitHub에 로그인되어 있지 않습니다"), "{failed:?}");
        // A failed refresh keeps rows already read; a first failure shows the line.
        assert_eq!(two.settle(failed.clone()), two);
        assert_eq!(PrList::Loading.settle(failed.clone()), failed);
        assert_eq!(failed.settle(none.clone()), none);
        // No row is written in the client: the demo answers through its git source (FR-L18.4).
        let src = include_str!("session.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(!production.contains("센터 시트와 스크림"));
    }

    fn loads(entries: &[(&str, crate::app::ui::usage::Load<crate::core::api::SubAgents>)]) -> std::collections::HashMap<String, crate::app::ui::usage::Load<crate::core::api::SubAgents>> {
        entries.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    fn reported(id: &str, supported: bool, threads: &[(&str, &str, &str)]) -> crate::app::ui::usage::Load<crate::core::api::SubAgents> {
        crate::app::ui::usage::Load::Ready(crate::core::api::SubAgents {
            session_id: id.into(),
            supported,
            threads: threads
                .iter()
                .map(|(kind, what, status)| crate::core::api::SubAgentThread {
                    task_id: format!("{kind}-{what}"),
                    agent_type: Some(kind.to_string()),
                    description: Some(what.to_string()),
                    status: status.to_string(),
                    ..Default::default()
                })
                .collect(),
        })
    }

    #[test]
    fn fr_s16_tree_lists_members_with_threads_and_never_members_as_threads() {
        let ms = two_members();
        let (a, b) = (ms[0].session_id.clone(), ms[1].session_id.clone());
        let l = loads(&[
            (&a, reported(&a, true, &[("Explore", "proxy router", "completed"), ("general-purpose", "tests", "running"), ("x", "y", "killed")])),
            (&b, reported(&b, true, &[])),
        ]);
        let tree = subagent_tree(&ms, &l);
        assert_eq!(tree.len(), 1, "a member without threads is not listed");
        assert_eq!(tree[0].member.as_ref().unwrap().session_id, a);
        let kids: Vec<(&str, &str, NodeStatus)> = tree[0].children.iter().map(|c| (c.name.as_str(), c.task.as_str(), c.status)).collect();
        assert_eq!(kids, [("Explore", "proxy router", NodeStatus::Done), ("general-purpose", "tests", NodeStatus::Run), ("x", "y", NodeStatus::Unknown)]);
        assert!(tree[0].children.iter().all(|c| c.member.is_none() && c.children.is_empty()));
        assert_eq!(tree[0].depth(), 2);
        assert_eq!(NodeStatus::Run.dot_tone(), Some(StatusTone::Blue));
        assert_eq!(NodeStatus::Done.dot_tone(), Some(StatusTone::Green));
        assert_eq!(NodeStatus::Fail.dot_tone(), Some(StatusTone::Red));
        assert_eq!(thread_status("failed"), NodeStatus::Fail);
    }

    #[test]
    fn fr_s16_empty_tree_says_why() {
        use crate::app::ui::usage::Load;
        let ms = two_members();
        let (a, b) = (ms[0].session_id.clone(), ms[1].session_id.clone());
        assert_eq!(subagent_empty_text(&ms, &loads(&[])), "불러오는 중입니다");
        assert_eq!(subagent_empty_text(&ms, &loads(&[(&a, Load::Failed("x".into())), (&b, reported(&b, false, &[]))])), "불러오지 못했습니다");
        assert_eq!(subagent_empty_text(&ms, &loads(&[(&a, reported(&a, false, &[])), (&b, reported(&b, false, &[]))])), SUBAGENT_UNSUPPORTED);
        assert_eq!(subagent_empty_text(&ms, &loads(&[(&a, reported(&a, true, &[])), (&b, reported(&b, false, &[]))])), SUBAGENT_EMPTY);
    }

    #[test]
    fn fr_l18_status_vendor_of_harness_name() {
        assert_eq!(vendor_of("claude-code"), Vendor::Claude);
        assert_eq!(vendor_of("Codex"), Vendor::Codex);
        assert_eq!(vendor_of("gemini-cli"), Vendor::Gemini);
        assert_eq!(vendor_of("other"), Vendor::Claude);
    }

    #[test]
    fn fr_l18_status_vendor_colours_claude_orange_codex_blue_gemini_sky() {
        assert_eq!(vendor_accent("claude-code"), StatusTone::Orange);
        assert_eq!(vendor_accent("codex"), StatusTone::Blue);
        assert_eq!(vendor_accent("gemini"), StatusTone::Sky);
    }

    fn day_with(day: &str, rows: &[(&str, u64)]) -> crate::app::ui::usage::Load<crate::core::api::UsageSummary> {
        use crate::core::api::{SessionDayRow, UsageDayRow, UsageSummary};
        let by_session: Vec<SessionDayRow> = rows
            .iter()
            .map(|(id, t)| SessionDayRow {
                session_id: (*id).into(),
                agent: "claude-code".into(),
                total_tokens: *t,
                turns: 1,
                ..Default::default()
            })
            .collect();
        crate::app::ui::usage::Load::Ready(UsageSummary {
            days: vec![UsageDayRow {
                day: day.into(),
                total_tokens: rows.iter().map(|(_, t)| t).sum(),
                turns: rows.len() as u64,
                by_session,
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    #[test]
    fn fr_u7_member_tokens_come_from_the_day_summary_biggest_first() {
        let mut ms = two_members();
        ms.push(member("c", LauncherStatus::Idle, false, 3));
        let load = day_with("2026-11-06", &[("a", 1_200), ("c", 360_000), ("b", 90_000)]);
        let rows = token_rows(&load, "2026-11-06", &ms);
        let ids: Vec<&str> = rows.iter().map(|r| r.member.session_id.as_str()).collect();
        assert_eq!(ids, ["c", "b", "a"]);
        assert_eq!(rows[0].tokens, 360_000);
        assert_eq!(token_value_text(rows[0].tokens), "360.0K");
        assert_eq!(token_value_text(rows[2].tokens), "1.2K");
    }

    #[test]
    fn fr_u7_member_without_a_report_today_is_left_out_not_zero() {
        let ms = two_members();
        // Only "a" reported today; "x" is a session of another project.
        let load = day_with("2026-11-06", &[("a", 500), ("x", 9_000)]);
        let rows = token_rows(&load, "2026-11-06", &ms);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].member.session_id, "a");
        assert_eq!(token_value_text(rows[0].tokens), "500");
        // A summary of another day gives no row for today.
        assert!(token_rows(&load, "2026-11-07", &ms).is_empty());
    }

    #[test]
    fn fr_u7_member_tokens_empty_state_says_why() {
        use crate::app::ui::usage::Load;
        assert_eq!(tokens_empty_text(&Load::Loading), "불러오는 중입니다");
        assert_eq!(tokens_empty_text(&Load::Failed("x".into())), "불러오지 못했습니다");
        assert_eq!(tokens_empty_text(&day_with("2026-11-06", &[])), "아직 없습니다");
        assert!(token_rows(&Load::Failed("x".into()), "2026-11-06", &two_members()).is_empty());
        assert!(tokens_caption(false).contains("UTC 기준"));
    }

    #[test]
    fn fr_l18_status_token_bar_width_is_relative_to_max() {
        assert_eq!(token_width_pct(50, 100), 50.0);
        assert_eq!(token_width_pct(100, 100), 100.0);
        assert_eq!(token_width_pct(5, 0), 0.0);
        assert_eq!(token_value_text(360), "360");
    }

    #[test]
    fn fr_u7_member_tokens_have_no_server_todo_or_demo_stand_in() {
        let src = include_str!("session.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(concat!("TODO(server)", ": FR-U7")));
        assert!(!production.contains("pub fn token_rows(demo: bool"));
        assert!(production.contains("by_session"));
    }

    #[test]
    fn fr_l18_status_computer_rows_only_project_computers() {
        let cs = vec![
            comp("a", &["p1"], Reachability::Online),
            comp("b", &["p2"], Reachability::Online),
        ];
        let rows = computer_rows(&cs, "p1", &Default::default(), &Default::default());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "a");
    }

    #[test]
    fn fr_l18_status_cpu_over_75_is_orange() {
        assert_eq!(cpu_fill_tone(75), StatusTone::Green);
        assert_eq!(cpu_fill_tone(76), StatusTone::Orange);
    }

    #[test]
    fn fr_l18_status_computer_without_metrics_shows_no_percent() {
        let cs = vec![comp("a", &["p1"], Reachability::Online)];
        let r = &computer_rows(&cs, "p1", &Default::default(), &Default::default())[0];
        assert_eq!(r.cpu, None);
        assert_eq!(computer_value_text(r), "온라인");
        assert_eq!(computer_fill_pct(r), 0.0);
    }

    #[test]
    fn fr_x7a_computer_rows_take_the_load_and_the_placed_members() {
        use crate::app::ui::usage::Load;
        use crate::core::api::ComputerLoad;
        let cs = vec![comp("a", &["p1"], Reachability::Online)];
        let load = Load::Ready(vec![ComputerLoad { computer_id: "a".into(), reachable: true, cpu_percent: Some(61.6), memory_percent: Some(40.0), error: None }]);
        let running = std::collections::HashMap::from([("a".to_string(), 2u32)]);
        let r = &computer_rows(&cs, "p1", &load, &running)[0];
        assert_eq!((r.cpu, r.running), (Some(62), Some(2)));
        assert_eq!(computer_value_text(r), "62% \u{00b7} 2실행");
        assert_eq!(computer_fill_pct(r), 62.0);
        let unreachable = Load::Ready(vec![ComputerLoad { computer_id: "a".into(), reachable: false, ..Default::default() }]);
        let r = &computer_rows(&cs, "p1", &unreachable, &running)[0];
        assert_eq!(computer_value_text(r), "온라인 \u{00b7} 2실행");
    }

    #[test]
    fn fr_l18_status_offline_computer_has_empty_bar() {
        let cs = vec![comp("a", &["p1"], Reachability::Offline)];
        let r = &computer_rows(&cs, "p1", &Default::default(), &Default::default())[0];
        assert_eq!(computer_value_text(r), "오프라인");
        assert_eq!(computer_fill_pct(r), 0.0);
    }

    #[test]
    fn fr_l18_status_texts_have_no_plain_da_endings() {
        for t in [PR_LOADING, PR_NONE_OPEN, SUBAGENT_EMPTY, TOKENS_EMPTY, COMPUTERS_EMPTY, TOKENS_CAPTION] {
            assert!(
                !t.ends_with('다')
                    || t.ends_with("입니다")
                    || t.ends_with("합니다")
                    || t.ends_with("습니다")
                    || t.ends_with("됩니다")
                    || t.ends_with("없다"),
                "{t}"
            );
            assert!(!t.contains('\u{2014}'), "no em-dash: {t}");
        }
    }

    #[test]
    fn fr_l18_status_cards_fill_the_page_width_per_column_count() {
        assert_eq!(status_grid_columns(390.0), 1);
        assert_eq!(status_grid_columns(900.0), 2);
        assert_eq!(status_grid_columns(1440.0), 3);
        // 390 dp: one card as wide as the stat tiles row, window minus both paddings.
        assert_eq!(status_card_width(390.0, 1, 20.0), 390.0 - 2.0 * status_page_pad(390.0));
        // 1440 dp: three cards and two gaps fill the row exactly.
        let w = status_card_width(1440.0, 3, 20.0);
        assert!((3.0 * w + 40.0 - (1440.0 - 40.0)).abs() < 0.01);
    }

    #[test]
    fn fr_l18_tree_status_has_a_text_label_besides_the_colour() {
        assert_eq!(NodeStatus::Run.label(), "실행 중");
        assert_eq!(NodeStatus::Wait.label(), "대기");
        assert_eq!(NodeStatus::Done.label(), "완료");
        assert_eq!(NodeStatus::Fail.label(), "실패");
        assert_eq!(NodeStatus::Unknown.label(), "");
    }

    #[test]
    fn fr_l18_timeline_playback_steps_through_events_and_restarts() {
        let mut pb = TimelinePlayback::new();
        assert!(!pb.playing);
        assert_eq!(pb.cursor, 0);
        assert_eq!(pb.active_index(5), Some(0));
        assert_eq!(pb.active_index(0), None);
        assert_eq!(pb.action_label(), "재생");

        // Starting playback switches to playing ("일시 정지").
        pb.toggle_play(5);
        assert!(pb.playing);
        assert_eq!(pb.action_label(), "일시 정지");
        assert_eq!(pb.active_index(5), Some(0));

        // Stepping advances cursor through events and stops at the last event (index 4).
        assert!(pb.step_next(5));
        assert_eq!(pb.active_index(5), Some(1));
        assert!(pb.step_next(5));
        assert_eq!(pb.active_index(5), Some(2));
        assert!(pb.step_next(5));
        assert_eq!(pb.active_index(5), Some(3));
        assert!(!pb.step_next(5));
        assert_eq!(pb.active_index(5), Some(4));
        assert!(!pb.playing);
        assert_eq!(pb.action_label(), "재생");

        // Toggling play at the end rewinds to 0 and resumes playing.
        pb.toggle_play(5);
        assert!(pb.playing);
        assert_eq!(pb.active_index(5), Some(0));

        // Stepping once then toggling play pauses at current cursor.
        assert!(pb.step_next(5));
        assert_eq!(pb.active_index(5), Some(1));
        pb.toggle_play(5);
        assert!(!pb.playing);
        assert_eq!(pb.active_index(5), Some(1));

        // Restart resets cursor to 0 and stops playback.
        pb.toggle_play(5);
        assert!(pb.step_next(5));
        assert_eq!(pb.active_index(5), Some(2));
        pb.restart();
        assert!(!pb.playing);
        assert_eq!(pb.cursor, 0);
        assert_eq!(pb.active_index(5), Some(0));

        // Empty timeline stays paused with no active index.
        pb.toggle_play(0);
        assert!(!pb.playing);
        assert_eq!(pb.active_index(0), None);
        assert!(!pb.step_next(0));
    }
}
