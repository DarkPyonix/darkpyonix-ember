//! Pure view models: what the screens show, computed from the client's [`State`] (which the
//! main server keeps current, including pins, archive marks, titles and computer assignments)
//! and the few server answers the client does not hold (accounts, search hits). No UI types
//! and no I/O here, so all of it is unit-tested.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::app::a2ui::plain_text;
use crate::core::state::{Computer, ConnectionState, Reachability, State};
use crate::core::transcript::{Transcript, TranscriptItem};
use crate::core::wire::{ForkInfo, ForkOrigin, MentionCandidate, TurnOutcome, SearchHit, SessionStatus, TaskStatus, TeamRole, TeamTask, TeamView};
use crate::core::LauncherStatus;

use crate::core::api::{Account, ChatGptAccount, ComputerStatus};

// ---- status ------------------------------------------------------------------------------------

/// How urgent a status is when several sessions are summarised into one project badge
/// (FR-L2: waiting-for-approval outranks running).
pub fn status_rank(s: LauncherStatus) -> u8 {
    match s {
        LauncherStatus::WaitingForApproval => 6,
        LauncherStatus::Running => 5,
        LauncherStatus::Failed => 4,
        LauncherStatus::FinishedUnread => 3,
        LauncherStatus::Finished => 2,
        LauncherStatus::Idle => 1,
        LauncherStatus::Unknown => 0,
    }
}

pub fn status_label(s: LauncherStatus) -> &'static str {
    match s {
        LauncherStatus::Idle => "대기 중",
        LauncherStatus::Running => "실행 중",
        LauncherStatus::WaitingForApproval => "승인 대기",
        LauncherStatus::FinishedUnread => "읽지 않음",
        LauncherStatus::Finished => "완료",
        LauncherStatus::Failed => "실패",
        LauncherStatus::Unknown => "알 수 없음",
    }
}

/// The agent is working: a new message would be queued (FR-L6), the interrupt button shows.
pub fn is_busy(s: LauncherStatus) -> bool {
    matches!(s, LauncherStatus::Running | LauncherStatus::WaitingForApproval)
}

/// Banner shown on a conversation while its approve-everything mode is on (FR-A5); `None` when
/// off, so the indicator is visible exactly while the mode is active.
pub fn approve_all_banner(on: bool) -> Option<&'static str> {
    on.then_some("모든 요청 자동 승인이 켜져 있습니다: 이 세션의 도구 요청을 묻지 않고 허용합니다.")
}

/// Menu entry that flips the mode.
pub fn approve_all_menu_label(on: bool) -> &'static str {
    if on { "도구 실행 전 다시 묻기" } else { "모두 자동 승인" }
}

/// Menu entry that forks from the last completed turn (FR-S5).
pub const FORK_MENU_LABEL: &str = "마지막 턴에서 포크";

/// Button under a completed turn.
pub const FORK_TURN_LABEL: &str = "여기서 포크";

/// Whether the menu entry is enabled: the server reports a completed turn, or the transcript
/// already shows one (the fork facts are fetched when the view opens, so a turn that ended
/// since is only in the transcript). Disabled, not failing, otherwise (FR-S5).
pub fn fork_menu_enabled(info: &ForkInfo, transcript_has_completed_turn: bool) -> bool {
    info.can_fork || transcript_has_completed_turn
}

/// Whether the "여기서 포크" button under the turn that ended at `seq` with `outcome` is
/// enabled. Only completed turns can be forked from; when the server listed its turns, `seq`
/// must be one of them.
pub fn fork_turn_enabled(info: &ForkInfo, outcome: TurnOutcome, seq: i64) -> bool {
    outcome == TurnOutcome::Completed && (info.turns.is_empty() || info.turns.contains(&seq))
}

/// "<parent>에서 포크됨" line of a forked session; the parent's title when known, else its id.
pub fn fork_origin_label(origin: &ForkOrigin, parent_title: Option<&str>) -> String {
    let name = parent_title.filter(|t| !t.is_empty()).unwrap_or(&origin.parent_id);
    format!("{name}에서 포크됨")
}

/// Badge tone; the UI maps it to colour roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Warning,
    Error,
    Success,
}

/// Per-project counts for the project card's badges (FR-L2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSummary {
    pub total: usize,
    pub running: usize,
    pub waiting: usize,
    pub unread: usize,
    pub failed: usize,
    /// The most urgent status in the project.
    pub top: Option<LauncherStatus>,
}

impl ProjectSummary {
    pub fn add(&mut self, s: LauncherStatus) {
        self.total += 1;
        match s {
            LauncherStatus::Running => self.running += 1,
            LauncherStatus::WaitingForApproval => self.waiting += 1,
            LauncherStatus::FinishedUnread => self.unread += 1,
            LauncherStatus::Failed => self.failed += 1,
            _ => {}
        }
        if self.top.is_none_or(|t| status_rank(s) > status_rank(t)) {
            self.top = Some(s);
        }
    }

    /// Badges in urgency order: approval first, then running, failed, unread.
    pub fn badges(&self) -> Vec<(String, Tone)> {
        let mut out = Vec::new();
        if self.waiting > 0 {
            out.push((format!("승인 대기 {}", self.waiting), Tone::Warning));
        }
        if self.running > 0 {
            out.push((format!("실행 중 {}", self.running), Tone::Accent));
        }
        if self.failed > 0 {
            out.push((format!("실패 {}", self.failed), Tone::Error));
        }
        if self.unread > 0 {
            out.push((format!("읽지 않음 {}", self.unread), Tone::Success));
        }
        out
    }
}

// ---- time --------------------------------------------------------------------------------------

pub fn now_ms() -> i64 {
    crate::app::clock::now_ms()
}

/// `방금`, `5분`, `3시간`, `2일`, `5주`; timestamps are unix milliseconds.
pub fn relative_time(now: i64, at: i64) -> String {
    if at <= 0 {
        return String::new();
    }
    let secs = (now - at).max(0) / 1000;
    match secs {
        0..=44 => "방금".into(),
        45..=3599 => format!("{}분", (secs / 60).max(1)),
        3600..=86_399 => format!("{}시간", secs / 3600),
        86_400..=604_799 => format!("{}일", secs / 86_400),
        _ => format!("{}주", secs / 604_800),
    }
}

// ---- text helpers ------------------------------------------------------------------------------

/// First non-empty line, at most `max` characters (an ellipsis marks the cut).
pub fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let more_lines = text.lines().filter(|l| !l.trim().is_empty()).count() > 1;
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max || more_lines {
        out.push('\u{2026}');
    }
    out
}

/// The latest thing said in a transcript, for the session row (FR-L1 preview).
pub fn preview(t: &Transcript) -> Option<String> {
    t.items.iter().rev().find_map(|i| match i {
        TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => {
            Some(one_line(&plain_text(text, false), 120))
        }
        TranscriptItem::User { text, .. } if !text.trim().is_empty() => Some(one_line(&plain_text(text, true), 120)),
        TranscriptItem::ToolCall { name, .. } if !name.is_empty() => Some(format!("도구: {name}")),
        TranscriptItem::Approval { tool, .. } => Some(format!("승인 요청: {tool}")),
        TranscriptItem::Question { questions, .. } => {
            questions.first().map(|q| format!("질문: {}", one_line(&q.text, 60)))
        }
        TranscriptItem::Error { message, .. } => Some(one_line(message, 120)),
        _ => None,
    })
}

/// A compact one-line rendering of a tool input (`{"command":"ls"}` → `command: ls`).
pub fn json_summary(v: &serde_json::Value, max: usize) -> String {
    let s = match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(m) => m
            .iter()
            .map(|(k, v)| match v {
                serde_json::Value::String(s) => format!("{k}: {s}"),
                other => format!("{k}: {other}"),
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    };
    one_line(&s, max)
}

pub fn json_pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

// ---- launcher rows -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectCard {
    pub name: String,
    pub summary: ProjectSummary,
    /// Latest activity in the project, unix ms.
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub id: String,
    pub project: String,
    pub title: String,
    pub agent: String,
    pub model: Option<String>,
    pub account: Option<String>,
    pub cwd: String,
    pub updated_at: i64,
    pub preview: Option<String>,
    pub status: LauncherStatus,
    pub pinned: bool,
    pub archived: bool,
    /// 지식 or 에이전트 (FR-S19); the list shows it (FR-L42).
    pub chat_mode: crate::core::wire::ChatMode,
}

/// Labels for account ids (`label (agent)`), from `GET /accounts`.
pub fn account_labels(accounts: &[Account]) -> HashMap<String, String> {
    accounts.iter().map(|a| (a.id.clone(), a.label.clone())).collect()
}

/// One line of the usage view for a ChatGPT plan account (FR-U4): tokens today, the weekly
/// cap (which OpenAI does not report, so the line says where it is set) and a limit notice.
pub fn chatgpt_usage_line(a: &ChatGptAccount) -> String {
    let mut parts = vec![format!("오늘 {} 토큰", a.tokens_today)];
    match &a.weekly_cap {
        Some(c) if c.known => parts.push("주간 한도 확인됨".to_string()),
        Some(_) => parts.push("주간 한도는 ChatGPT 설정에서 확인하실 수 있습니다".to_string()),
        None => {}
    }
    if a.limited {
        let reason = a.limit_reason.as_deref().unwrap_or("한도 도달");
        parts.push(format!("제한됨: {reason}"));
    }
    parts.join(" | ")
}

/// The strip under the top bar of a 지식 conversation (FR-L42, mockup `kstrip`).
pub const KNOWLEDGE_STRIP: &str = "지식 대화: 프로젝트의 지식으로 쌓이고, 프로젝트 검색이 RAG처럼 찾아 줍니다.";

/// What a session row needs from the outside world besides [`State`].
pub struct RowContext<'a> {
    /// account id → label.
    pub account_labels: &'a HashMap<String, String>,
}

/// The label of a session's account, or `None` for the server's own login.
pub fn account_label(account_id: Option<&str>, labels: &HashMap<String, String>) -> Option<String> {
    account_id.map(|aid| labels.get(aid).cloned().unwrap_or_else(|| aid.to_string()))
}

pub fn session_row(state: &State, id: &str, cx: &RowContext<'_>) -> Option<SessionRow> {
    let v = state.session(id)?;
    let r = v.record;
    Some(SessionRow {
        id: r.id.clone(),
        project: r.project.clone(),
        title: r.title.clone(),
        agent: r.agent.clone(),
        model: r.model.clone(),
        account: account_label(r.account_id.as_deref(), cx.account_labels),
        cwd: r.cwd.clone(),
        updated_at: r.updated_at,
        preview: state.transcript(id).and_then(preview),
        status: v.status,
        pinned: r.pinned,
        archived: r.archived,
        chat_mode: r.chat_mode,
    })
}

/// One row of the project screen's 지식 card (FR-L42): the conversation and its last message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeRow {
    pub id: String,
    pub title: String,
    pub last: String,
}

/// The 지식 conversations of `project`, newest first, each with its last message.
pub fn knowledge_rows(state: &State, project: &str) -> Vec<KnowledgeRow> {
    state
        .knowledge(project)
        .into_iter()
        .map(|r| KnowledgeRow {
            id: r.id.clone(),
            title: r.title.clone(),
            last: state.transcript(&r.id).and_then(preview).unwrap_or_default(),
        })
        .collect()
}

/// The 지식 card's empty text (mockup `projKnowledge`).
pub const KNOWLEDGE_EMPTY: &str = "아직 지식 대화가 없습니다. 홈에서 지식으로 시작하면 여기에 쌓입니다.";

/// All active (non-archived) projects, most recently active first, with their status summary.
/// Archived sessions do not count toward a project's badges.
pub fn project_cards(state: &State) -> Vec<ProjectCard> {
    let mut cards: Vec<ProjectCard> = state
        .projects()
        .into_iter()
        .filter(|p| !state.project(&p.name).is_some_and(|pr| pr.archived))
        .map(|p| {
            let mut summary = ProjectSummary::default();
            let mut updated_at = 0;
            for id in &p.sessions {
                if let Some(v) = state.session(id).filter(|v| !v.record.archived) {
                    summary.add(v.status);
                    updated_at = updated_at.max(v.record.updated_at);
                }
            }
            ProjectCard { name: p.name, summary, updated_at }
        })
        .collect();
    cards.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.name.cmp(&b.name)));
    cards
}

/// One project's sessions: pinned first, then most recently active; archived ones only when
/// asked for.
pub fn project_sessions(state: &State, project: &str, cx: &RowContext<'_>, show_archived: bool) -> Vec<SessionRow> {
    let Some(p) = state.projects().into_iter().find(|p| p.name == project) else { return Vec::new() };
    let mut rows: Vec<SessionRow> = p
        .sessions
        .iter()
        .filter_map(|id| session_row(state, id, cx))
        .filter(|r| show_archived || !r.archived)
        .collect();
    // `projects()` is already most-recent-first; a stable sort keeps that within each group.
    rows.sort_by_key(|r| !r.pinned);
    rows
}

/// One search result (FR-L9): a session, and the message that matched when the match was in
/// the conversation (FR-S4).
#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    pub row: SessionRow,
    /// The matching message's sequence number (`None`: the session's details matched).
    pub seq: Option<i64>,
    /// Text around the match, without markers.
    pub snippet: Option<String>,
}

/// Search results: the main server's full-text hits across every session's messages (FR-S4),
/// best first, then sessions whose details (title, project, agent, account, folder) contain
/// every word of `query`, case-insensitively, most recent first. A hit whose session this
/// client does not hold (yet) is skipped; the next session list load brings it.
pub fn search_results(state: &State, query: &str, hits: &[SearchHit], cx: &RowContext<'_>) -> Vec<SearchResult> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<SearchResult> = hits
        .iter()
        .filter_map(|h| {
            let row = session_row(state, &h.session_id, cx)?;
            if state.project(&row.project).is_some_and(|p| p.archived) {
                return None;
            }
            Some(SearchResult { row, seq: Some(h.seq), snippet: Some(one_line(&h.plain_snippet(), 200)) })
        })
        .collect();
    let with_hits: HashSet<String> = out.iter().map(|r| r.row.id.clone()).collect();
    let mut by_details: Vec<SessionRow> = state
        .projects()
        .into_iter()
        .filter(|p| !state.project(&p.name).is_some_and(|pr| pr.archived))
        .flat_map(|p| p.sessions)
        .filter(|id| !with_hits.contains(id))
        .filter_map(|id| session_row(state, &id, cx))
        .filter(|row| {
            let hay = format!(
                "{} {} {} {} {}",
                row.title,
                row.project,
                row.agent,
                row.account.as_deref().unwrap_or(""),
                row.cwd
            )
            .to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect();
    by_details.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    out.extend(by_details.into_iter().map(|row| SearchResult { row, seq: None, snippet: None }));
    out
}

/// Sessions for the navigation's "Conversations" section: pinned and recently active,
/// not archived, at most `n`.
pub fn recent_sessions(state: &State, cx: &RowContext<'_>, n: usize) -> Vec<SessionRow> {
    let mut rows: Vec<SessionRow> = state
        .projects()
        .into_iter()
        .filter(|p| !state.project(&p.name).is_some_and(|pr| pr.archived))
        .flat_map(|p| p.sessions)
        .filter_map(|id| session_row(state, &id, cx))
        .filter(|r| !r.archived)
        .collect();
    rows.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.updated_at.cmp(&a.updated_at)));
    rows.truncate(n);
    rows
}

// ---- computers ---------------------------------------------------------------------------------

/// Turn `GET /computers` into the client's computer list (FR-L3). A probe that did not run
/// (`reachable: None`) keeps the last-known reachability instead of forgetting it; an
/// offline computer stays listed. `projects` is kept from the previous list; the client state
/// re-derives it from the server's project assignments (FR-L4) when it takes the list.
pub fn merge_computers(previous: &[Computer], fresh: &[ComputerStatus]) -> Vec<Computer> {
    let prev: HashMap<&str, &Computer> = previous.iter().map(|c| (c.id.as_str(), c)).collect();
    fresh
        .iter()
        .map(|c| {
            let old = prev.get(c.id.as_str());
            let reachability = match c.reachable {
                Some(true) => Reachability::Online,
                Some(false) => Reachability::Offline,
                None => old.map(|o| o.reachability).unwrap_or(Reachability::Unknown),
            };
            // A probe that answered carries what the node announced (FR-X10a); otherwise the
            // last answer stays.
            let probed = c.reachable == Some(true);
            Computer {
                id: c.id.clone(),
                name: c.name.clone(),
                reachability,
                projects: old.map(|o| o.projects.clone()).unwrap_or_default(),
                os: if probed { c.os_text() } else { old.and_then(|o| o.os.clone()) },
                kinds: if probed { c.kinds.clone() } else { old.map(|o| o.kinds.clone()).unwrap_or_default() },
            }
        })
        .collect()
}

pub fn reachability_label(r: Reachability) -> &'static str {
    match r {
        Reachability::Online => "온라인",
        Reachability::Offline => "오프라인",
        Reachability::Unknown => "확인 중\u{2026}",
    }
}

/// `None` when connected (nothing to say).
pub fn connection_banner(c: &ConnectionState) -> Option<(String, Tone)> {
    match c {
        ConnectionState::Connected => None,
        ConnectionState::Offline => Some(("오프라인: 저장된 데이터를 보여주는 중입니다".into(), Tone::Neutral)),
        ConnectionState::Connecting { .. } => Some(("메인 서버에 연결하는 중입니다\u{2026}".into(), Tone::Neutral)),
        ConnectionState::Reconnecting { retry_in_ms, error, .. } => Some((
            format!("연결이 끊어졌습니다({error}). {}초 후 다시 시도합니다", retry_in_ms.div_ceil(1000)),
            Tone::Warning,
        )),
        // FR-S11, #982: no retry loop; say where the token was looked for.
        ConnectionState::Unauthorized { error, looked_in } => {
            let mut text = format!("서버가 토큰을 거부했습니다({error}).");
            if !looked_in.is_empty() {
                text.push_str(&format!(" 토큰을 찾은 곳: {}.", looked_in.join(", ")));
            }
            text.push_str(
                " 서버의 server-token 파일을 이 중 한 곳에 두거나 EMBER_SERVER_TOKEN을 설정한 뒤 앱을 다시 시작해 주세요.",
            );
            Some((text, Tone::Error))
        }
    }
}

// ---- message queue (FR-L6) ---------------------------------------------------------------------

/// Messages typed while the agent is busy, delivered one per turn boundary, in order.
///
/// Every send goes through here, so a message typed while idle is delivered at once and the
/// next one waits for that turn to finish. A message counts as delivered once the session is
/// seen busy, or once its sequence number has moved past where it was when the message was
/// sent (a turn so short that no busy status was observed).
#[derive(Debug, Default)]
pub struct Outbox {
    queues: HashMap<String, VecDeque<String>>,
    /// session → `last_seq` when the in-flight message was sent.
    in_flight: HashMap<String, i64>,
    errors: HashMap<String, String>,
}

impl Outbox {
    pub fn push(&mut self, id: &str, text: String) {
        self.errors.remove(id);
        self.queues.entry(id.to_string()).or_default().push_back(text);
    }

    /// Messages waiting (not counting one already sent).
    pub fn queued(&self, id: &str) -> usize {
        self.queues.get(id).map_or(0, VecDeque::len)
    }

    pub fn queued_texts(&self, id: &str) -> Vec<String> {
        self.queues.get(id).map(|q| q.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn clear(&mut self, id: &str) {
        self.queues.remove(id);
    }

    pub fn error(&self, id: &str) -> Option<&str> {
        self.errors.get(id).map(String::as_str)
    }

    /// Given the session's current status, the message to send now, if any.
    pub fn next(&mut self, id: &str, busy: bool, last_seq: i64) -> Option<String> {
        if busy {
            self.in_flight.remove(id);
            return None;
        }
        if let Some(&at) = self.in_flight.get(id) {
            if last_seq <= at {
                return None;
            }
            self.in_flight.remove(id);
        }
        let q = self.queues.get_mut(id)?;
        let text = q.pop_front()?;
        if q.is_empty() {
            self.queues.remove(id);
        }
        self.in_flight.insert(id.to_string(), last_seq);
        Some(text)
    }

    /// The send failed: put the message back at the front and remember why.
    pub fn failed(&mut self, id: &str, text: String, error: String) {
        self.in_flight.remove(id);
        self.queues.entry(id.to_string()).or_default().push_front(text);
        self.errors.insert(id.to_string(), error);
    }
}

// ---- new-session defaults (FR-L8) --------------------------------------------------------------

/// The folder a new session in `project` starts in when nothing was remembered: the most
/// recent session's.
pub fn latest_cwd(state: &State, project: &str) -> Option<String> {
    let p = state.projects().into_iter().find(|p| p.name == project)?;
    p.sessions.first().and_then(|id| state.session(id)).map(|v| v.record.cwd.clone())
}

/// Index of `value` in `options`, else 0.
pub fn index_of(options: &[String], value: Option<&str>) -> usize {
    value.and_then(|v| options.iter().position(|o| o == v)).unwrap_or(0)
}

/// Deduplicate preserving order.
pub fn dedup(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|s| seen.insert(s.clone())).collect()
}

/// A computer's assignment to the selected project, for the computer list's toggle (FR-L4).
pub fn is_assigned(state: &State, project: &str, computer_id: &str) -> bool {
    state.project_computers(project).iter().any(|c| c == computer_id)
}

/// Group names for the computers list ("p1, p2").
pub fn join_projects(projects: &[String]) -> String {
    let set: BTreeMap<&str, ()> = projects.iter().map(|p| (p.as_str(), ())).collect();
    set.keys().copied().collect::<Vec<_>>().join(", ")
}

// ---- composer mentions (FR-T6) --------------------------------------------------------------

/// A mention being typed at the end of the draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedMention {
    /// Exactly as typed, `@@` included (`@@bet`, `@@"beta te`).
    pub raw: String,
    /// What to filter candidates by (`bet`, `beta te`).
    pub query: String,
}

/// The `@@` mention the draft ends with, if any. `@@` counts at the start or after whitespace
/// or an opening bracket. An unquoted mention ends at whitespace; a quoted one at its closing
/// quote. A finished mention (followed by a space, or closed) is not "being typed".
pub fn typed_mention(draft: &str) -> Option<TypedMention> {
    let at = draft.rfind("@@")?;
    let before = draft[..at].chars().last();
    if !before.is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{')) {
        return None;
    }
    let rest = &draft[at + 2..];
    let query = match rest.strip_prefix('"') {
        Some(q) if !q.contains('"') && !q.contains('\n') => q,
        Some(_) => return None,
        None if rest.chars().any(char::is_whitespace) => return None,
        None => rest,
    };
    Some(TypedMention { raw: draft[at..].to_string(), query: query.to_string() })
}

/// Candidates matching `query` (title substring or id prefix, case-insensitive), at most `n`.
pub fn filter_mentions<'a>(all: &'a [MentionCandidate], query: &str, n: usize) -> Vec<&'a MentionCandidate> {
    let q = query.trim().to_lowercase();
    all.iter()
        .filter(|c| q.is_empty() || c.id.starts_with(&q) || c.title.to_lowercase().contains(&q))
        .take(n)
        .collect()
}

/// What a picked candidate becomes in the sent text: `@@Title` (one word), `@@"Title"` (with
/// spaces), or `@@<id>` when the title is ambiguous among `all`, empty or holds a quote. The
/// server resolves all three the same way.
pub fn mention_token(c: &MentionCandidate, all: &[MentionCandidate]) -> String {
    let title = c.title.trim();
    let unique = all.iter().filter(|o| o.title.trim().eq_ignore_ascii_case(title)).count() == 1;
    if title.is_empty() || title.contains('"') || !unique {
        format!("@@{}", c.id)
    } else if title.chars().any(char::is_whitespace) {
        format!("@@\"{title}\"")
    } else {
        format!("@@{title}")
    }
}

/// Replace each picked mention (`(raw as typed, token)`) in `text`. The text field cannot be
/// edited from code, so a pick is applied when the message is sent; a raw fragment the user
/// typed on from (`@@bet` became `@@beta`) is left for the server to resolve as typed.
pub fn apply_mentions(text: &str, picks: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (raw, token) in picks {
        let mut from = 0;
        while let Some(i) = out[from..].find(raw.as_str()).map(|i| i + from) {
            let end = i + raw.len();
            let ends_cleanly = out[end..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}'));
            if ends_cleanly {
                out.replace_range(i..end, token);
                break;
            }
            from = end;
        }
    }
    out
}

/// One row of the conversation's team panel (FR-T7).
#[derive(Debug, Clone, PartialEq)]
pub struct TeamMemberRow {
    pub session_id: String,
    pub name: String,
    pub leader: bool,
    pub agent: String,
    /// Live status from the session record when the client has it, else the team's snapshot.
    pub status: &'static str,
    pub ended: bool,
    /// This conversation.
    pub this: bool,
    /// Tasks assigned to this member that are not done or cancelled.
    pub open_tasks: usize,
}

/// The team panel's member rows: leader first, then active teammates, then ended ones.
pub fn team_member_rows(state: &State, team: &TeamView, this: &str) -> Vec<TeamMemberRow> {
    let mut rows: Vec<TeamMemberRow> = team
        .members
        .iter()
        .map(|m| {
            let status = match state.session(&m.session_id) {
                Some(v) => status_label(v.status),
                None => match m.status {
                    Some(SessionStatus::Running) => status_label(LauncherStatus::Running),
                    Some(SessionStatus::WaitingForApproval) => status_label(LauncherStatus::WaitingForApproval),
                    Some(SessionStatus::Failed) => status_label(LauncherStatus::Failed),
                    Some(SessionStatus::Finished) => status_label(LauncherStatus::Finished),
                    _ => status_label(LauncherStatus::Idle),
                },
            };
            TeamMemberRow {
                session_id: m.session_id.clone(),
                name: m.name.clone(),
                leader: m.role == TeamRole::Leader,
                agent: m.agent.clone(),
                status,
                ended: !m.active(),
                this: m.session_id == this,
                open_tasks: team
                    .tasks
                    .iter()
                    .filter(|t| {
                        t.assignee.as_deref() == Some(m.session_id.as_str())
                            && !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled)
                    })
                    .count(),
            }
        })
        .collect();
    rows.sort_by_key(|r| (!r.leader, r.ended));
    rows
}

/// Korean label for a team task's status.
pub fn task_status_label(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Open => "열림",
        TaskStatus::InProgress => "진행 중",
        TaskStatus::Blocked => "차단됨",
        TaskStatus::Done => "완료",
        TaskStatus::Cancelled => "취소됨",
        TaskStatus::Unknown => "알 수 없음",
    }
}

/// One task line: `#3 [진행 중] Write tests · alice`.
pub fn task_line(t: &TeamTask) -> String {
    let who = t.assignee_name.as_deref().unwrap_or(if t.assignee.is_some() { "팀원" } else { "미배정" });
    format!("#{} [{}] {} \u{00b7} {who}", t.number, task_status_label(t.status), t.title)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-L42: the project's 지식 card rows are its 지식 conversations, newest first, none of
    /// the 에이전트 ones.
    #[test]
    fn fr_l42_knowledge_rows_are_the_projects_knowledge_conversations() {
        use crate::core::wire::ChatMode;
        let mut k = rec("k1", "p", SessionStatus::Idle, 7);
        k.chat_mode = ChatMode::Knowledge;
        k.title = "릴리스 노트".into();
        let mut state = State::new();
        state.apply(Input::SessionsLoaded(vec![rec("a1", "p", SessionStatus::Idle, 9), k]));
        let rows = knowledge_rows(&state, "p");
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id.as_str(), rows[0].title.as_str()), ("k1", "릴리스 노트"));
        assert!(knowledge_rows(&state, "other").is_empty());
        assert_eq!(KNOWLEDGE_EMPTY, "아직 지식 대화가 없습니다. 홈에서 지식으로 시작하면 여기에 쌓입니다.");
    }
    use crate::core::state::Input;
    use crate::core::wire::{AgentEvent, Project, Push, SessionRecord, SessionStatus, StoredEvent, TurnOutcome};
    use serde_json::json;

    fn rec(id: &str, project: &str, status: SessionStatus, at: i64) -> SessionRecord {
        SessionRecord {
            id: id.into(),
            project: project.into(),
            agent: "claude-code".into(),
            agent_unknown: false,
            cwd: format!("/w/{project}"),
            model: None,
            native_id: None,
            status,
            title: format!("title {id}"),
            created_at: 0,
            updated_at: at,
            last_seq: at,
            account_id: None,
            account_reason: None,
            pinned: false,
            archived: false,
            chat_mode: crate::core::wire::ChatMode::Agent,
            resumed: false,
        }
    }

    /// Apply a server metadata push (what a PATCH by any client produces).
    fn meta(s: &mut State, id: &str, f: impl FnOnce(&mut SessionRecord)) {
        let mut r = s.session(id).unwrap().record.clone();
        f(&mut r);
        s.apply(Input::Push(Push::SessionUpdated { session: r }));
    }

    fn state(recs: Vec<SessionRecord>) -> State {
        let mut s = State::new();
        s.apply(Input::SessionsLoaded(recs));
        s
    }

    fn cx(al: &HashMap<String, String>) -> RowContext<'_> {
        RowContext { account_labels: al }
    }

    #[test]
    fn fr_l2_waiting_outranks_running_in_project_summary() {
        let mut sum = ProjectSummary::default();
        sum.add(LauncherStatus::Running);
        sum.add(LauncherStatus::WaitingForApproval);
        sum.add(LauncherStatus::Running);
        sum.add(LauncherStatus::FinishedUnread);
        assert_eq!(sum.top, Some(LauncherStatus::WaitingForApproval));
        let badges = sum.badges();
        assert_eq!(badges[0], ("승인 대기 1".to_string(), Tone::Warning));
        assert_eq!(badges[1], ("실행 중 2".to_string(), Tone::Accent));
        assert_eq!(badges[2], ("읽지 않음 1".to_string(), Tone::Success));
        assert!(status_rank(LauncherStatus::WaitingForApproval) > status_rank(LauncherStatus::Running));
    }

    #[test]
    fn fr_u4_usage_line_shows_the_weekly_cap() {
        use crate::core::api::WeeklyCap;
        let mut a = ChatGptAccount {
            id: "g".into(),
            label: "me".into(),
            email: None,
            status: "signed_in".into(),
            limited: false,
            limited_until: None,
            limit_reason: None,
            tokens_today: 15,
            weekly_cap: Some(WeeklyCap { known: false, manage_url: String::new(), note: String::new() }),
        };
        let line = chatgpt_usage_line(&a);
        assert!(line.contains("오늘 15 토큰") && line.contains("주간 한도"), "{line}");
        a.limited = true;
        a.limit_reason = Some("subscription_sharing_usage_limit_exceeded".into());
        assert!(chatgpt_usage_line(&a).contains("제한됨: subscription_sharing_usage_limit_exceeded"));
    }

    #[test]
    fn relative_times() {
        let now = 10_000_000_000;
        assert_eq!(relative_time(now, now - 1000), "방금");
        assert_eq!(relative_time(now, now - 5 * 60_000), "5분");
        assert_eq!(relative_time(now, now - 3 * 3_600_000), "3시간");
        assert_eq!(relative_time(now, now - 2 * 86_400_000), "2일");
        assert_eq!(relative_time(now, now - 15 * 86_400_000), "2주");
        assert_eq!(relative_time(now, 0), "");
        assert_eq!(relative_time(now, now + 5000), "방금");
    }

    #[test]
    fn previews_and_summaries() {
        assert_eq!(one_line("  \nhello world\nsecond", 5), "hello\u{2026}");
        assert_eq!(one_line("short", 10), "short");
        let mut t = Transcript::new();
        t.apply_seq(1, &AgentEvent::UserMessage { text: "fix it".into() });
        t.apply_seq(2, &AgentEvent::AssistantDelta { text: "Done.".into() });
        assert_eq!(preview(&t).as_deref(), Some("Done."));
        // FR-L43 (A8): a surface is not its JSON in the session list.
        let mut ui = Transcript::new();
        ui.apply_seq(1, &AgentEvent::AssistantMessage { text: "```a2ui\n{\"version\":\"1.0\"}\n```".into() });
        assert_eq!(preview(&ui).as_deref(), Some("UI"));
        assert_eq!(json_summary(&json!({ "command": "ls -la" }), 40), "command: ls -la");
        assert_eq!(json_summary(&json!(null), 40), "");
    }

    #[test]
    fn fr_l1_project_cards_and_rows() {
        let mut a = rec("a", "alpha", SessionStatus::Running, 10);
        a.account_id = Some("acc1".into());
        let mut s = state(vec![
            a,
            rec("b", "alpha", SessionStatus::Finished, 30),
            rec("c", "beta", SessionStatus::WaitingForApproval, 20),
        ]);
        meta(&mut s, "a", |r| r.pinned = true);
        let al = HashMap::from([("acc1".to_string(), "work".to_string())]);
        let cards = project_cards(&s);
        assert_eq!(cards.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["alpha", "beta"]);
        assert_eq!(cards[1].summary.top, Some(LauncherStatus::WaitingForApproval));
        let rows = project_sessions(&s, "alpha", &cx(&al), false);
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec!["a", "b"], "pinned first");
        assert_eq!(rows[0].account.as_deref(), Some("work"), "account from the session record");
        assert_eq!(rows[1].account, None);

        meta(&mut s, "b", |r| r.archived = true);
        assert_eq!(project_sessions(&s, "alpha", &cx(&al), false).len(), 1);
        assert_eq!(project_sessions(&s, "alpha", &cx(&al), true).len(), 2);
        assert_eq!(project_cards(&s)[0].summary.total, 1);

        meta(&mut s, "c", |r| r.title = "Renamed".into());
        assert_eq!(latest_cwd(&s, "alpha").as_deref(), Some("/w/alpha"));
        let recent = recent_sessions(&s, &cx(&al), 5);
        assert_eq!(recent[0].id, "a", "pinned first");
        assert!(recent.iter().all(|r| r.id != "b"), "archived sessions are not recent");
    }

    #[test]
    fn fr_l9_search_shows_server_hits_then_detail_matches() {
        let mut s = state(vec![
            rec("a", "alpha", SessionStatus::Finished, 10),
            rec("b", "beta", SessionStatus::Finished, 30),
            rec("c", "beta", SessionStatus::Finished, 20),
        ]);
        meta(&mut s, "c", |r| r.title = "Deploy notes".into());
        let al = HashMap::new();
        let hit = |id: &str, seq: i64, snippet: &str| SearchHit {
            session_id: id.into(),
            seq,
            kind: "user_message".into(),
            snippet: snippet.into(),
            title: String::new(),
            project: String::new(),
            archived: false,
        };
        let hits = vec![
            hit("a", 4, "the \u{ab}deploy\u{bb} failed"),
            hit("ghost", 1, "a session this client has not loaded"),
        ];
        let found = search_results(&s, "DEPLOY", &hits, &cx(&al));
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].row.id.as_str(), found[0].seq), ("a", Some(4)));
        assert_eq!(found[0].snippet.as_deref(), Some("the deploy failed"));
        assert_eq!((found[1].row.id.as_str(), found[1].seq, found[1].row.title.as_str()), ("c", None, "Deploy notes"));
        // A session with a message hit is not listed again for its details.
        let found = search_results(&s, "alpha", &[hit("a", 1, "x")], &cx(&al));
        assert_eq!(found.len(), 1);
        assert!(search_results(&s, "  ", &hits, &cx(&al)).is_empty());
    }

    #[test]
    fn fr_l4_assignment_comes_from_the_server_projects() {
        let mut s = state(vec![rec("a", "alpha", SessionStatus::Idle, 1)]);
        s.apply(Input::ProjectsLoaded(vec![Project { name: "alpha".into(), created_at: 0, computers: vec!["local".into()], ..Default::default() }]));
        assert!(is_assigned(&s, "alpha", "local"));
        assert!(!is_assigned(&s, "alpha", "studio"));
        assert!(!is_assigned(&s, "nope", "local"));
    }

    #[test]
    fn fr_l2_unread_shows_until_opened() {
        let mut s = state(vec![]);
        s.apply(Input::Push(Push::SessionCreated { session: rec("a", "p", SessionStatus::Idle, 0) }));
        s.apply(Input::Push(Push::Event {
            status: SessionStatus::Finished,
            event: StoredEvent { session_id: "a".into(), seq: 1, at: 1, event: AgentEvent::TurnEnded { outcome: TurnOutcome::Completed } },
            activity: None,
        }));
        let al = HashMap::new();
        assert_eq!(project_cards(&s)[0].summary.unread, 1);
        s.apply(Input::Opened("a".into()));
        s.apply(Input::Closed("a".into()));
        assert_eq!(project_sessions(&s, "p", &cx(&al), false)[0].status, LauncherStatus::Finished);
    }

    #[test]
    fn fr_l3_computers_keep_last_known_reachability() {
        let fresh = |r: Option<bool>| ComputerStatus {
            id: "c1".into(),
            name: "studio".into(),
            local: false,
            peer: None,
            reachable: r,
            error: None,
            os: None,
            os_name: None,
            os_version: None,
            kinds: Vec::new(),
        };
        let first = merge_computers(&[], &[fresh(None)]);
        assert_eq!(first[0].reachability, Reachability::Unknown);
        let probed = merge_computers(&first, &[fresh(Some(false))]);
        assert_eq!(probed[0].reachability, Reachability::Offline);
        let unprobed = merge_computers(&probed, &[fresh(None)]);
        assert_eq!(unprobed[0].reachability, Reachability::Offline, "an offline computer keeps its last-known state");
    }

    #[test]
    fn fr_x10a_a_probe_brings_the_os_and_kinds_and_an_unanswered_one_keeps_them() {
        let status = |reachable: Option<bool>, name: Option<&str>| -> ComputerStatus {
            serde_json::from_value(serde_json::json!({
                "id": "c1", "name": "pi", "url": "", "local": false, "reachable": reachable,
                "os": "linux", "os_name": name, "os_version": "24.04", "kinds": ["common_agent"]
            }))
            .unwrap()
        };
        let up = merge_computers(&[], &[status(Some(true), Some("Ubuntu"))]);
        assert_eq!(up[0].os.as_deref(), Some("Ubuntu 24.04"));
        assert_eq!(up[0].kinds, vec!["common_agent".to_string()]);
        let quiet: ComputerStatus =
            serde_json::from_value(serde_json::json!({"id": "c1", "name": "pi", "url": "", "local": false, "reachable": null})).unwrap();
        let kept = merge_computers(&up, &[quiet]);
        assert_eq!(kept[0].os.as_deref(), Some("Ubuntu 24.04"), "an unprobed list keeps the last answer");
        assert_eq!(status(Some(true), None).os_text().as_deref(), Some("linux"));
    }

    #[test]
    fn fr_l6_outbox_delivers_one_per_turn_in_order() {
        let mut o = Outbox::default();
        o.push("s", "one".into());
        o.push("s", "two".into());
        // Busy: nothing goes out.
        assert_eq!(o.next("s", true, 5), None);
        // Idle: the first goes out; the second waits for that turn.
        assert_eq!(o.next("s", false, 5).as_deref(), Some("one"));
        assert_eq!(o.queued("s"), 1);
        assert_eq!(o.next("s", false, 5), None, "still waiting for the turn to start");
        assert_eq!(o.next("s", true, 6), None);
        assert_eq!(o.next("s", false, 9).as_deref(), Some("two"));
        // A turn too quick to be seen busy still releases the queue once seq moves.
        o.push("s", "three".into());
        assert_eq!(o.next("s", false, 9), None);
        assert_eq!(o.next("s", false, 12).as_deref(), Some("three"));
        // A failed send goes back to the front.
        o.push("s", "four".into());
        o.failed("s", "three".into(), "boom".into());
        assert_eq!(o.queued_texts("s"), vec!["three".to_string(), "four".to_string()]);
        assert_eq!(o.error("s"), Some("boom"));
        o.clear("s");
        assert_eq!(o.queued("s"), 0);
    }

    #[test]
    fn helpers() {
        let opts = vec!["a".to_string(), "b".to_string()];
        assert_eq!(index_of(&opts, Some("b")), 1);
        assert_eq!(index_of(&opts, Some("z")), 0);
        assert_eq!(dedup(vec!["a".into(), "b".into(), "a".into()]), opts);
        assert_eq!(join_projects(&["b".into(), "a".into(), "b".into()]), "a, b");
        assert!(connection_banner(&ConnectionState::Connected).is_none());
        assert_eq!(
            connection_banner(&ConnectionState::Reconnecting { attempt: 1, retry_in_ms: 1500, error: "x".into() }).unwrap().1,
            Tone::Warning
        );
    }

    #[test]
    fn fr_s11_an_unauthorized_push_says_where_the_token_was_looked_for() {
        let c = ConnectionState::Unauthorized {
            error: "missing or invalid server token".into(),
            looked_in: vec!["EMBER_SERVER_TOKEN".into(), "/h/.ember/server-token".into()],
        };
        let (text, tone) = connection_banner(&c).unwrap();
        assert_eq!(tone, Tone::Error);
        assert!(text.starts_with("서버가 토큰을 거부했습니다(missing or invalid server token)."), "{text}");
        assert!(text.contains("토큰을 찾은 곳: EMBER_SERVER_TOKEN, /h/.ember/server-token."), "{text}");
        assert!(text.ends_with("다시 시작해 주세요."), "{text}");
        assert!(!text.contains("다시 시도합니다"), "no retry loop: {text}");
    }

    fn cand(id: &str, title: &str) -> MentionCandidate {
        MentionCandidate { id: id.into(), title: title.into(), project: "p".into(), agent: "codex".into(), status: SessionStatus::Idle }
    }

    #[test]
    fn typed_mentions_at_the_end_of_the_draft() {
        let t = |d: &str| typed_mention(d).map(|m| (m.raw, m.query));
        assert_eq!(t("ask @@bet"), Some(("@@bet".into(), "bet".into())));
        assert_eq!(t("@@"), Some(("@@".into(), String::new())));
        assert_eq!(t("ask (@@\"beta te"), Some(("@@\"beta te".into(), "beta te".into())));
        assert_eq!(t("ask @@beta "), None, "finished by a space");
        assert_eq!(t("ask @@\"beta\""), None, "closed quote");
        assert_eq!(t("mail a@@b"), None);
        assert_eq!(t("no mention"), None);
    }

    #[test]
    fn mention_tokens_and_replacement() {
        let all = vec![cand("id-1", "Beta Tests"), cand("id-2", "gamma"), cand("id-3", "dup"), cand("id-4", "Dup"), cand("id-5", "say \"hi\"")];
        assert_eq!(mention_token(&all[0], &all), "@@\"Beta Tests\"");
        assert_eq!(mention_token(&all[1], &all), "@@gamma");
        assert_eq!(mention_token(&all[2], &all), "@@id-3", "ambiguous titles use the id");
        assert_eq!(mention_token(&all[4], &all), "@@id-5");
        assert_eq!(filter_mentions(&all, "TEST", 5).len(), 1);
        assert_eq!(filter_mentions(&all, "id-", 2).len(), 2);
        assert_eq!(filter_mentions(&all, "", 10).len(), 5);

        let picks = vec![("@@bet".to_string(), "@@\"Beta Tests\"".to_string()), ("@@gam".to_string(), "@@gamma".to_string())];
        assert_eq!(apply_mentions("hi @@bet, and @@gam", &picks), "hi @@\"Beta Tests\", and @@gamma");
        // Typed on after picking: left as typed.
        assert_eq!(apply_mentions("hi @@betamax", &picks[..1]), "hi @@betamax");
        assert_eq!(apply_mentions("plain", &picks), "plain");
    }

    #[test]
    fn team_rows_put_the_leader_first_and_count_open_tasks() {
        use crate::core::wire::{TeamMember, TeamTask};
        let m = |sid: &str, name: &str, role: TeamRole, ended: Option<i64>| TeamMember {
            session_id: sid.into(),
            name: name.into(),
            role,
            joined_at: 0,
            ended_at: ended,
            title: name.into(),
            agent: "codex".into(),
            status: Some(SessionStatus::Running),
        };
        let task = |n: i64, status: TaskStatus, who: Option<&str>, name: Option<&str>| TeamTask {
            id: format!("t{n}"),
            team_id: "team".into(),
            number: n,
            title: format!("task {n}"),
            detail: String::new(),
            status,
            assignee: who.map(String::from),
            assignee_name: name.map(String::from),
            created_by: "l".into(),
            created_at: 0,
            updated_at: 0,
        };
        let team = TeamView {
            id: "team".into(),
            project: "p".into(),
            leader: "l".into(),
            created_at: 0,
            members: vec![m("old", "old", TeamRole::Teammate, Some(1)), m("a", "alice", TeamRole::Teammate, None), m("l", "lead", TeamRole::Leader, None)],
            tasks: vec![
                task(1, TaskStatus::InProgress, Some("a"), Some("alice")),
                task(2, TaskStatus::Done, Some("a"), Some("alice")),
                task(3, TaskStatus::Open, None, None),
            ],
        };
        let rows = team_member_rows(&State::new(), &team, "a");
        assert_eq!(rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), vec!["lead", "alice", "old"]);
        assert!(rows[1].this && !rows[0].this && rows[2].ended);
        assert_eq!((rows[1].open_tasks, rows[1].status), (1, "실행 중"));
        assert_eq!(task_line(&team.tasks[0]), "#1 [진행 중] task 1 \u{b7} alice");
        assert_eq!(task_line(&team.tasks[2]), "#3 [열림] task 3 \u{b7} 미배정");
    }

    #[test]
    fn fr_a5_indicator_shows_only_while_approve_all_is_on() {
        assert!(approve_all_banner(false).is_none());
        assert!(approve_all_banner(true).unwrap().contains("모든 요청 자동 승인이 켜져 있습니다"));
        assert_eq!(approve_all_menu_label(false), "모두 자동 승인");
        assert_eq!(approve_all_menu_label(true), "도구 실행 전 다시 묻기");
    }

    #[test]
    fn fr_a5_indicator_follows_the_client_state() {
        let mut s = State::new();
        s.apply(Input::SessionsLoaded(vec![rec("a", "p", SessionStatus::Idle, 0)]));
        assert!(approve_all_banner(s.approve_all("a")).is_none());
        s.apply(Input::Push(Push::ApproveAll { session_id: "a".into(), enabled: true }));
        assert!(approve_all_banner(s.approve_all("a")).is_some());
    }

    #[test]
    fn fr_s5_fork_actions_are_disabled_not_failing() {
        let none = ForkInfo::default();
        assert!(!fork_menu_enabled(&none, false));
        assert!(fork_menu_enabled(&none, true));
        let some = ForkInfo { can_fork: true, turns: vec![3, 8], origin: None };
        assert!(fork_menu_enabled(&some, false));
        assert!(fork_turn_enabled(&some, TurnOutcome::Completed, 8));
        assert!(!fork_turn_enabled(&some, TurnOutcome::Completed, 5));
        assert!(!fork_turn_enabled(&some, TurnOutcome::Interrupted, 3));
        assert!(!fork_turn_enabled(&some, TurnOutcome::Failed, 3));
        // Facts not loaded yet: a completed turn in the transcript may be forked.
        assert!(fork_turn_enabled(&none, TurnOutcome::Completed, 3));
    }

    #[test]
    fn fr_s5_forked_session_names_its_parent() {
        let o = ForkOrigin { parent_id: "abc".into(), turn_seq: 4, forked_at: 1 };
        assert_eq!(fork_origin_label(&o, Some("Fix login")), "Fix login에서 포크됨");
        assert_eq!(fork_origin_label(&o, Some("")), "abc에서 포크됨");
        assert_eq!(fork_origin_label(&o, None), "abc에서 포크됨");
    }

    #[test]
    fn nfr_l4_model_user_facing_strings_are_korean() {
        assert_eq!(status_label(LauncherStatus::WaitingForApproval), "승인 대기");
        assert_eq!(status_label(LauncherStatus::Running), "실행 중");
        assert_eq!(status_label(LauncherStatus::Finished), "완료");
        assert_eq!(reachability_label(Reachability::Online), "온라인");
        assert_eq!(reachability_label(Reachability::Offline), "오프라인");
        assert_eq!(reachability_label(Reachability::Unknown), "확인 중\u{2026}");
        assert_eq!(FORK_MENU_LABEL, "마지막 턴에서 포크");
        assert_eq!(FORK_TURN_LABEL, "여기서 포크");
        for state in [
            ConnectionState::Offline,
            ConnectionState::Connecting { attempt: 1 },
            ConnectionState::Reconnecting { attempt: 1, retry_in_ms: 2000, error: "err".into() },
            ConnectionState::Unauthorized { error: "err".into(), looked_in: vec!["a".into()] },
        ] {
            let (text, _) = connection_banner(&state).expect("banner");
            assert!(!text.contains("하십시오"), "must use 합니다체, not 하십시오체: {text}");
        }
    }

    #[test]
    fn fr_l26_project_cards_exclude_archived_projects() {
        let mut s = state(vec![
            rec("a", "alpha", SessionStatus::Running, 30),
            rec("b", "beta", SessionStatus::WaitingForApproval, 20),
            rec("g", "gamma", SessionStatus::Idle, 10),
        ]);
        s.apply(Input::ProjectsLoaded(vec![
            Project { name: "alpha".into(), archived: false, ..Default::default() },
            Project { name: "beta".into(), archived: true, ..Default::default() },
        ]));
        let names: Vec<String> = project_cards(&s).into_iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["alpha", "gamma"]);

        // Restoring an archived project brings its card back.
        s.apply(Input::ProjectsLoaded(vec![
            Project { name: "alpha".into(), archived: false, ..Default::default() },
            Project { name: "beta".into(), archived: false, ..Default::default() },
        ]));
        let restored: Vec<String> = project_cards(&s).into_iter().map(|c| c.name).collect();
        assert_eq!(restored, vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn fr_l26_search_excludes_archived_projects() {
        let mut s = state(vec![
            rec("a", "alpha", SessionStatus::Running, 30),
            rec("b", "beta", SessionStatus::Idle, 20),
        ]);
        s.apply(Input::ProjectsLoaded(vec![
            Project { name: "alpha".into(), archived: false, ..Default::default() },
            Project { name: "beta".into(), archived: true, ..Default::default() },
        ]));
        let labels = HashMap::new();
        let cx = RowContext { account_labels: &labels };
        let hit = |id: &str, seq: i64| SearchHit {
            session_id: id.into(),
            seq,
            kind: "user_message".into(),
            snippet: "deploy".into(),
            title: String::new(),
            project: String::new(),
            archived: false,
        };

        // Server hits for sessions in archived projects are excluded.
        let with_hits = search_results(&s, "deploy", &[hit("a", 1), hit("b", 2)], &cx);
        let hit_ids: Vec<&str> = with_hits.iter().map(|r| r.row.id.as_str()).collect();
        assert_eq!(hit_ids, vec!["a"]);

        // Local detail scan excludes sessions in archived projects.
        let local = search_results(&s, "claude-code", &[], &cx);
        let local_ids: Vec<&str> = local.iter().map(|r| r.row.id.as_str()).collect();
        assert_eq!(local_ids, vec!["a"]);

        // Recent sessions also exclude archived projects.
        let recent = recent_sessions(&s, &cx, 10);
        let recent_ids: Vec<&str> = recent.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(recent_ids, vec!["a"]);
    }
}
